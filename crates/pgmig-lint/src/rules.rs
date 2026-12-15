//! The built-in rules the CLI runs by default.

use crate::{Level, Rule, StatementContext};

/// `destructive/drop-table`: a table that was there before the statement is gone after it.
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
            .filter(|name| !ctx.after.tables.contains_key(*name))
            .map(|name| format!("table {name} is dropped"))
            .collect()
    }
}

/// The rules `migrate lint` runs when the caller names none of its own.
pub fn default_rules() -> Vec<Box<dyn Rule>> {
    vec![Box::new(DropTable)]
}
