//! `data/*`: a statement that fails, or not, depending on the rows a table holds.
//!
//! Only tables from before the migration file count as existing: one the file made holds the rows
//! the file put there.

use pgmig_model::{Column, ConstraintKind, Index, Model, QualName, Table};

use crate::{Rule, StatementContext, fits};
use pgmig_inspect::{Identities, Oid};

/// `data/unique-on-existing`: a unique index (also a unique constraint's or a primary key's) is
/// added over columns an existing table already had: it fails when they hold duplicates.
pub struct UniqueOnExisting;

impl Rule for UniqueOnExisting {
    fn name(&self) -> &str {
        "data/unique-on-existing"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        for (name, relation) in relations(ctx.after) {
            let Some(oid) = ctx.after_ids.relation(name).filter(|oid| ctx.start_ids.relation_name(oid).is_some()) else { continue };
            let Some(before) = ctx.before_ids.relation_name(oid).and_then(|old| relation_named(ctx.before, old)) else { continue };
            for unique in relation.uniques() {
                if is_new(ctx, name, &unique, &before) && columns_existed(ctx, oid, unique.columns) {
                    out.push(format!(
                        "{} {name}.{} is added over existing columns ({}); it fails if they hold duplicates",
                        unique.kind,
                        unique.name,
                        unique.columns.join(", ")
                    ));
                }
            }
        }
        out
    }
}

/// Whether `unique` was built by the statement. An index attached as a constraint keeps its oid;
/// one a type change or `REINDEX CONCURRENTLY` builds again keeps its name and columns.
fn is_new(ctx: &StatementContext<'_>, table: &QualName, unique: &Unique<'_>, before: &Relation<'_>) -> bool {
    let index = QualName::new(&table.schema, unique.name);
    let existed = ctx.after_ids.relation(&index).is_none_or(|oid| ctx.before_ids.relation_name(oid).is_some());
    !existed && !before.uniques().any(|old| old.name == unique.name && old.columns == unique.columns)
}

fn columns_existed(ctx: &StatementContext<'_>, table: &Oid, columns: &[String]) -> bool {
    columns.iter().all(|name| ctx.after_ids.column(table, name).is_some_and(|id| ctx.before_ids.column_name(table, &id.number).is_some()))
}

/// `data/make-unique`: an index the table had before the file is replaced by a unique one, under
/// the same name or over the same columns. Postgres can't alter an index into a unique one, so
/// this takes several statements; it is reported on the one that completes the change.
pub struct MakeUnique;

impl Rule for MakeUnique {
    fn name(&self) -> &str {
        "data/make-unique"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        for (name, relation) in relations(ctx.start) {
            let Some(oid) = ctx.start_ids.relation(name) else { continue };
            for old in relation.indexes.iter().filter(|i| !i.unique) {
                let became = |model, ids| became_unique(ctx.start_ids, oid, name, old, model, ids);
                if became(ctx.after, ctx.after_ids) && !became(ctx.before, ctx.before_ids) {
                    out.push(format!("index {name}.{} becomes unique; it fails if the columns hold duplicates", old.name));
                }
            }
        }
        out
    }
}

/// Whether, in `model`, the non-unique index `old` of the relation `oid` (called `name` at the
/// start of the file) is gone and a unique index made since then stands in its place.
fn became_unique(start: &Identities, oid: &Oid, name: &QualName, old: &Index, model: &Model, ids: &Identities) -> bool {
    let old_oid = start.relation(&QualName::new(&name.schema, &old.name));
    let Some((now, relation)) = ids.relation_name(oid).and_then(|now| Some((now, relation_named(model, now)?))) else { return false };
    let gone = old_oid.is_some_and(|oid| ids.relation_name(oid).is_none());
    gone && !relation.indexes.iter().any(|i| !i.unique && i.name == old.name)
        && relation.uniques().any(|new| {
            let made_since = ids.relation(&QualName::new(&now.schema, new.name)).is_some_and(|oid| start.relation_name(oid).is_none());
            made_since && (new.name == old.name || new.definition.and_then(index_body) == index_body(&old.definition))
        })
}

/// An index definition from its method on (`btree (a, b) WHERE ...`): without its names.
fn index_body(definition: &str) -> Option<&str> {
    definition.split_once(" USING ").map(|(_, body)| body)
}

/// `data/not-null-no-default`: a `NOT NULL` column is added to an existing table with nothing to
/// fill it: it fails when the table has rows.
pub struct NotNullNoDefault;

impl Rule for NotNullNoDefault {
    fn name(&self) -> &str {
        "data/not-null-no-default"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        // A partition's columns are added with its parent's.
        for (name, table) in ctx.after.tables.iter().filter(|(_, t)| t.partition_of.is_none()) {
            let Some(oid) = ctx.after_ids.relation(name).filter(|oid| ctx.start_ids.relation_name(oid).is_some()) else { continue };
            for column in &table.columns {
                let added = ctx.after_ids.column(oid, &column.name).is_some_and(|id| ctx.before_ids.column_name(oid, &id.number).is_none());
                if added && refuses_nulls(ctx.after, column) && !is_filled(ctx.after, column) {
                    out.push(format!("column {name}.{} is added NOT NULL without a default; it fails if the table has rows", column.name));
                }
            }
        }
        out
    }
}

/// Whether `column` is `NOT NULL`, itself or through its domain.
pub(super) fn refuses_nulls(model: &Model, column: &Column) -> bool {
    column.not_null || fits::column_domains(model, column).iter().any(|d| d.not_null)
}

/// Whether a row that leaves `column` out gets a value for it: its default, or its domain's.
pub(super) fn is_filled(model: &Model, column: &Column) -> bool {
    column.default.is_some()
        || column.identity.is_some()
        || column.generated.is_some()
        || fits::column_domains(model, column).iter().any(|d| d.default.is_some())
}

/// `data/set-not-null`: a nullable column of an existing table becomes `NOT NULL`, also through a
/// primary key: it fails when the column holds nulls.
pub struct SetNotNull;

impl Rule for SetNotNull {
    fn name(&self) -> &str {
        "data/set-not-null"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        for (name, table) in &ctx.after.tables {
            let Some(oid) = ctx.after_ids.relation(name).filter(|oid| ctx.start_ids.relation_name(oid).is_some()) else { continue };
            let before = ctx.before_ids.relation_name(oid).and_then(|old| ctx.before.table_columns(old)).unwrap_or_default();
            for column in ctx.after.table_columns(name).unwrap_or_default().iter().filter(|c| c.not_null) {
                let Some(id) = ctx.after_ids.column(oid, &column.name) else { continue };
                let old = ctx.before_ids.column_name(oid, &id.number).and_then(|old| before.iter().find(|c| c.name == old));
                if old.is_some_and(|c| !c.not_null) && !parent_not_null(ctx.after, table, &column.name) {
                    out.push(format!("column {name}.{} becomes NOT NULL; it fails if the column holds nulls", column.name));
                }
            }
        }
        out
    }
}

/// Whether `table` is a partition whose parent has `column` as `NOT NULL`: the parent's change,
/// reported there.
fn parent_not_null(model: &Model, table: &Table, column: &str) -> bool {
    table
        .partition_of
        .as_ref()
        .and_then(|p| model.table_columns(&p.parent))
        .is_some_and(|columns| columns.iter().any(|c| c.name == column && c.not_null))
}

/// What a table and a materialized view have in common here: both have indexes.
struct Relation<'a> {
    indexes: &'a [Index],
    table: Option<&'a Table>,
}

/// A unique index, on its own or a constraint's.
struct Unique<'a> {
    kind: &'static str,
    name: &'a str,
    columns: &'a [String],
    /// `pg_get_indexdef`, when the model has it.
    definition: Option<&'a str>,
}

impl<'a> Relation<'a> {
    /// The unique indexes the relation has of its own: a partition's copies are its parent's.
    fn uniques(&self) -> impl Iterator<Item = Unique<'a>> + use<'a> {
        let indexes = self.indexes.iter().filter(|i| i.unique).map(|i| Unique {
            kind: "unique index",
            name: &i.name,
            columns: &i.columns,
            definition: Some(&i.definition),
        });
        let constraints = self.table.map(|t| t.constraints.as_slice()).unwrap_or_default().iter().filter_map(|c| {
            let kind = match c.kind {
                ConstraintKind::PrimaryKey => "primary key",
                ConstraintKind::Unique => "unique constraint",
                _ => return None,
            };
            Some(Unique { kind, name: &c.name, columns: &c.columns, definition: c.index_definition.as_deref() })
        });
        indexes.chain(constraints)
    }
}

fn relations(model: &Model) -> impl Iterator<Item = (&QualName, Relation<'_>)> {
    let tables = model.tables.iter().map(|(name, t)| (name, Relation { indexes: &t.indexes, table: Some(t) }));
    tables.chain(model.materialized_views.iter().map(|(name, v)| (name, Relation { indexes: &v.indexes, table: None })))
}

fn relation_named<'a>(model: &'a Model, name: &QualName) -> Option<Relation<'a>> {
    let table = model.tables.get(name).map(|t| Relation { indexes: &t.indexes, table: Some(t) });
    table.or_else(|| model.materialized_views.get(name).map(|v| Relation { indexes: &v.indexes, table: None }))
}
