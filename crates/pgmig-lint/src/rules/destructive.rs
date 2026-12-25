//! `destructive/*`: a statement drops data.

use pgmig_model::GeneratedKind;

use crate::{Level, Rule, StatementContext};

/// `destructive/drop-schema`: a schema that was there before the statement is gone after it.
/// A renamed schema is not dropped.
pub struct DropSchema;

impl Rule for DropSchema {
    fn name(&self) -> &str {
        "destructive/drop-schema"
    }

    fn default_level(&self) -> Level {
        Level::Error
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        ctx.before
            .schemas
            .keys()
            .filter(|name| ctx.before_ids.schema(name).is_some_and(|oid| !ctx.after_ids.has_schema(oid)))
            .map(|name| format!("schema {name} is dropped"))
            .collect()
    }
}

/// `destructive/drop-table`: a table that was there before the statement is gone after it. A
/// table renamed, or moved to another schema, is not dropped (see `compat/rename-table`).
pub struct DropTable;

impl Rule for DropTable {
    fn name(&self) -> &str {
        "destructive/drop-table"
    }

    fn default_level(&self) -> Level {
        Level::Error
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        ctx.before
            .tables
            .keys()
            .filter(|name| ctx.before_ids.relation(name).is_some_and(|oid| ctx.after_ids.relation_name(oid).is_none()))
            .map(|name| format!("table {name} is dropped"))
            .collect()
    }
}

/// `destructive/drop-column`: a column of a table that is still there is gone. A virtual
/// generated column stores nothing, so dropping one is fine; a partition's columns are its
/// parent's, which is where the drop is reported.
pub struct DropColumn;

impl Rule for DropColumn {
    fn name(&self) -> &str {
        "destructive/drop-column"
    }

    fn default_level(&self) -> Level {
        Level::Error
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        for (name, table) in ctx.before.tables.iter().filter(|(_, t)| t.partition_of.is_none()) {
            let Some(oid) = ctx.before_ids.relation(name).filter(|oid| ctx.after_ids.relation_name(oid).is_some()) else { continue };
            for column in &table.columns {
                let stored = column.generated.as_ref().is_none_or(|g| g.kind == GeneratedKind::Stored);
                let dropped =
                    ctx.before_ids.column(oid, &column.name).is_some_and(|id| ctx.after_ids.column_name(oid, &id.number).is_none());
                if stored && dropped {
                    out.push(format!("column {name}.{} is dropped", column.name));
                }
            }
        }
        out
    }
}
