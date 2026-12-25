//! `compat/*`: a statement breaks code written for the schema as it was. What the migration file
//! made itself is left alone: no running code uses it yet.

use crate::{Rule, StatementContext, fits};

/// `compat/rename-table`: a table has another qualified name after the statement: it was renamed
/// or moved to another schema, or its schema was renamed.
pub struct RenameTable;

impl Rule for RenameTable {
    fn name(&self) -> &str {
        "compat/rename-table"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        ctx.before
            .tables
            .keys()
            .filter_map(|old| {
                let oid = ctx.before_ids.relation(old).filter(|oid| ctx.start_ids.relation_name(oid).is_some())?;
                let new = ctx.after_ids.relation_name(oid).filter(|new| *new != old)?;
                Some(format!("table {old} is renamed to {new}"))
            })
            .collect()
    }
}

/// `compat/rename-column`: a column has another name after the statement. A partition's columns
/// are its parent's, which is where the rename is reported.
pub struct RenameColumn;

impl Rule for RenameColumn {
    fn name(&self) -> &str {
        "compat/rename-column"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        for (table, t) in ctx.before.tables.iter().filter(|(_, t)| t.partition_of.is_none()) {
            let Some(oid) = ctx.before_ids.relation(table) else { continue };
            for old in t.columns.iter().map(|c| &c.name) {
                let Some(id) = ctx.before_ids.column(oid, old) else { continue };
                if ctx.start_ids.column_name(oid, &id.number).is_none() {
                    continue;
                }
                if let Some(new) = ctx.after_ids.column_name(oid, &id.number).filter(|new| new != old) {
                    out.push(format!("column {table}.{old} is renamed to {new}"));
                }
            }
        }
        out
    }
}

/// `compat/narrowed-type`: a column's type changed to one that does not hold every value the old
/// type does. A type change not known to keep them all counts as narrowing.
pub struct NarrowedType;

impl Rule for NarrowedType {
    fn name(&self) -> &str {
        "compat/narrowed-type"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        for (name, table) in ctx.after.tables.iter().filter(|(_, t)| t.partition_of.is_none()) {
            let Some(oid) = ctx.after_ids.relation(name) else { continue };
            let Some(old_table) = ctx.before_ids.relation_name(oid).and_then(|old| ctx.before.tables.get(old)) else { continue };
            for new in &table.columns {
                let Some(id) = ctx.after_ids.column(oid, &new.name) else { continue };
                if ctx.start_ids.column_name(oid, &id.number).is_none() {
                    continue;
                }
                let Some(old) = ctx.before_ids.column_name(oid, &id.number).and_then(|old| old_table.column(old)) else { continue };
                // The same type under another name (it was renamed) is no change.
                let same_type = ctx.before_ids.column(oid, &old.name).is_some_and(|before| before.type_id == id.type_id);
                if !same_type && !fits::column_fits(ctx.before, old, ctx.after, new) {
                    out.push(format!("column {name}.{} is narrowed from {} to {}", new.name, old.type_name, new.type_name));
                }
            }
        }
        out
    }
}
