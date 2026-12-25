//! `constraint/*`: a statement drops a constraint the data relied on.
//!
//! A constraint that goes with its table is not reported (the table is), and one that the same
//! statement replaces is not dropped.

use pgmig_model::{Constraint, ConstraintKind, QualName, Table};

use crate::{Rule, StatementContext};

/// `constraint/drop-foreign-key`: a foreign key is gone after the statement.
pub struct DropForeignKey;

impl Rule for DropForeignKey {
    fn name(&self) -> &str {
        "constraint/drop-foreign-key"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        dropped(ctx, ConstraintKind::ForeignKey, "foreign key")
    }
}

/// `constraint/drop-check`: a check constraint of a table or a domain is gone after the statement.
pub struct DropCheck;

impl Rule for DropCheck {
    fn name(&self) -> &str {
        "constraint/drop-check"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = dropped(ctx, ConstraintKind::Check, "check");
        for (name, domain) in &ctx.before.domains {
            let Some(oid) = ctx.before_ids.domain(name) else { continue };
            // The domain under the name it has now; one that is gone took its checks along.
            let Some(after) = ctx.after.domains.iter().find(|(now, _)| ctx.after_ids.domain(now) == Some(oid)).map(|(_, d)| d) else {
                continue;
            };
            for check in &domain.constraints {
                let kept = ctx.before_ids.constraint(oid, &check.name).is_none_or(|id| ctx.after_ids.has_constraint(id));
                if !kept && !after.constraints.iter().any(|c| c.name == check.name || c.definition == check.definition) {
                    out.push(format!("check {name}.{} is dropped", check.name));
                }
            }
        }
        out
    }
}

/// `constraint/drop-primary-key`: a table that had a primary key has none after the statement.
pub struct DropPrimaryKey;

impl Rule for DropPrimaryKey {
    fn name(&self) -> &str {
        "constraint/drop-primary-key"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        dropped(ctx, ConstraintKind::PrimaryKey, "primary key")
    }
}

fn dropped(ctx: &StatementContext<'_>, kind: ConstraintKind, label: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (name, table) in &ctx.before.tables {
        let Some(oid) = ctx.before_ids.relation(name) else { continue };
        let Some(after) = ctx.after_ids.relation_name(oid).and_then(|now| ctx.after.tables.get(now)) else { continue };
        for constraint in table.constraints.iter().filter(|c| c.kind == kind) {
            let kept = ctx.before_ids.constraint(oid, &constraint.name).is_none_or(|id| ctx.after_ids.has_constraint(id));
            if !kept && !replaced(constraint, after) {
                out.push(message(label, name, &constraint.name));
            }
        }
    }
    out
}

/// Whether `table` has a constraint in the place of `old`, whose own is gone: any primary key for
/// a primary key, else one of the same name (a type change makes its column's constraints again)
/// or of the same definition.
fn replaced(old: &Constraint, table: &Table) -> bool {
    table.constraints.iter().chain(&table.inherited.constraints).filter(|c| c.kind == old.kind).any(|new| {
        old.kind == ConstraintKind::PrimaryKey
            || new.name == old.name
            || new.definition_without_deferrability() == old.definition_without_deferrability()
    })
}

fn message(label: &str, table: &QualName, name: &str) -> String {
    format!("{label} {table}.{name} is dropped")
}
