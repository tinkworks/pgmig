//! `compat/restrictive`: rows the previous version of an app writes are refused.

use pgmig_inspect::{Identities, Oid};
use pgmig_model::{Column, Constraint, ConstraintKind, Domain, Model, QualName};

use super::data::{is_filled, refuses_nulls};
use crate::{Level, Rule, StatementContext};

/// `compat/restrictive`: a table or domain from before the migration file refuses a write that it
/// accepted then: a column is `NOT NULL` that was not, or that the previous version leaves out and
/// nothing fills, or there is a new check. Off unless configured: it matters when both versions run at once.
pub struct Restrictive;

impl Rule for Restrictive {
    fn name(&self) -> &str {
        "compat/restrictive"
    }

    fn default_level(&self) -> Level {
        Level::Off
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        for name in ctx.after.tables.keys() {
            let Some(oid) = ctx.after_ids.relation(name).filter(|oid| ctx.start_ids.relation_name(oid).is_some()) else { continue };
            check_columns(ctx, name, oid, &mut out);
            check_table_checks(ctx, name, oid, &mut out);
        }
        check_domains(ctx, &mut out);
        out
    }
}

/// The rows a column refuses.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Refuses {
    null: bool,
    left_out: bool,
}

impl Refuses {
    fn of(model: &Model, column: &Column) -> Refuses {
        let null = refuses_nulls(model, column);
        Refuses { null, left_out: null && !is_filled(model, column) }
    }

    /// Those of the column numbered `number` of table `oid`; `None` when there is no such column.
    fn at(model: &Model, ids: &Identities, oid: &Oid, number: &str) -> Option<Refuses> {
        let columns = model.table_columns(ids.relation_name(oid)?)?;
        let name = ids.column_name(oid, number)?;
        columns.iter().find(|c| c.name == name).map(|c| Refuses::of(model, c))
    }
}

fn check_columns(ctx: &StatementContext<'_>, table: &QualName, oid: &Oid, out: &mut Vec<String>) {
    let parent = ctx.after.tables.get(table).and_then(|t| t.partition_of.as_ref());
    let parent_columns = parent.and_then(|p| ctx.after.table_columns(&p.parent)).unwrap_or_default();
    for column in ctx.after.table_columns(table).unwrap_or_default() {
        let now = Refuses::of(ctx.after, &column);
        // The parent's change is reported there.
        if !now.null || parent_columns.iter().any(|c| c.name == column.name && Refuses::of(ctx.after, c) == now) {
            continue;
        }
        let Some(id) = ctx.after_ids.column(oid, &column.name) else { continue };
        let before = Refuses::at(ctx.before, ctx.before_ids, oid, &id.number).unwrap_or_default();
        let start = Refuses::at(ctx.start, ctx.start_ids, oid, &id.number);
        let is_new = |refuses: fn(&Refuses) -> bool| refuses(&now) && !refuses(&before) && !start.is_some_and(|s| refuses(&s));
        let what = if start.is_some() && is_new(|r| r.null) {
            "becomes NOT NULL; a null the previous app version writes is refused"
        } else if is_new(|r| r.left_out) {
            "is NOT NULL without a default; a row the previous app version writes without it is refused"
        } else {
            continue;
        };
        out.push(format!("column {table}.{} {what}", column.name));
    }
}

fn check_table_checks(ctx: &StatementContext<'_>, name: &QualName, oid: &Oid, out: &mut Vec<String>) {
    let checks = |model: &Model, ids: &Identities| -> Vec<Constraint> {
        let table = ids.relation_name(oid).and_then(|name| model.tables.get(name));
        table.map(|t| t.constraints.iter().filter(|c| c.kind == ConstraintKind::Check).cloned().collect()).unwrap_or_default()
    };
    let (start, before) = (checks(ctx.start, ctx.start_ids), checks(ctx.before, ctx.before_ids));
    for check in checks(ctx.after, ctx.after_ids) {
        let made = ctx.after_ids.constraint(oid, &check.name).is_some_and(|id| !ctx.before_ids.has_constraint(id));
        let known = start.iter().chain(&before).any(|old| enforces(&old.definition) == enforces(&check.definition));
        // A type change makes its columns' checks again.
        let made_again = before.iter().any(|old| old.name == check.name) && check.columns.iter().any(|c| type_changed(ctx, oid, c));
        let columns_added = !check.columns.is_empty() && check.columns.iter().all(|c| !was_at_start(ctx, oid, c));
        if made && !known && !made_again && !columns_added && enforces(&check.definition).is_some() {
            out.push(new_check(name, &check.name));
        }
    }
}

fn check_domains(ctx: &StatementContext<'_>, out: &mut Vec<String>) {
    for (name, domain) in &ctx.after.domains {
        let Some(oid) = ctx.after_ids.domain(name) else { continue };
        let Some(start) = domain_at(ctx.start, ctx.start_ids, oid) else { continue };
        for check in &domain.constraints {
            let made = ctx.after_ids.constraint(oid, &check.name).is_some_and(|id| !ctx.before_ids.has_constraint(id));
            if made && !start.constraints.iter().any(|old| enforces(&old.definition) == enforces(&check.definition)) {
                out.push(new_check(name, &check.name));
            }
        }
    }
}

fn new_check(owner: &QualName, check: &str) -> String {
    format!("check {owner}.{check} is new; a value the previous app version writes may be refused")
}

/// What a check's definition makes new rows pass, validated or not; `None` when it is not enforced.
fn enforces(definition: &str) -> Option<&str> {
    let definition = definition.strip_suffix(" NOT VALID").unwrap_or(definition);
    (!definition.ends_with(" NOT ENFORCED")).then_some(definition)
}

fn type_changed(ctx: &StatementContext<'_>, table: &Oid, column: &str) -> bool {
    let Some(now) = ctx.after_ids.column(table, column) else { return false };
    let before = ctx.before_ids.column_name(table, &now.number).and_then(|old| ctx.before_ids.column(table, old));
    before.is_some_and(|before| before.type_id != now.type_id)
}

fn was_at_start(ctx: &StatementContext<'_>, table: &Oid, column: &str) -> bool {
    ctx.after_ids.column(table, column).is_some_and(|id| ctx.start_ids.column_name(table, &id.number).is_some())
}

fn domain_at<'a>(model: &'a Model, ids: &Identities, oid: &Oid) -> Option<&'a Domain> {
    model.domains.iter().find(|(name, _)| ids.domain(name) == Some(oid)).map(|(_, domain)| domain)
}
