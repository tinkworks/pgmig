//! The built-in rules the CLI runs by default.

use std::collections::BTreeSet;

use pgmig_model::Object;

use crate::{FileContext, Level, Rule, SchemaContext, SchemaRule, StatementContext, pattern};

mod compat;
mod constraint;
mod data;
mod destructive;
mod ops;
mod restrictive;
mod security;

pub use compat::{NarrowedType, RenameColumn, RenameTable};
pub use constraint::{DropCheck, DropForeignKey, DropPrimaryKey};
pub use data::{MakeUnique, NotNullNoDefault, SetNotNull, UniqueOnExisting};
pub use destructive::{DropColumn, DropSchema, DropTable};
pub use ops::{ColumnAlignment, IntKeyOverflow};
pub use restrictive::Restrictive;
pub use security::DynamicSql;

/// A `naming/*` rule: schema, table, column, index, foreign key or check names must match the rule's
/// configured `pattern` (a glob; see [`pattern`]). With no pattern configured the rule does
/// nothing. As a [`Rule`] it judges the objects a statement creates, as a [`SchemaRule`] all of
/// them.
pub(crate) struct NamingRule {
    name: &'static str,
    /// The [`Object::kind`] it judges.
    kind: &'static str,
}

impl NamingRule {
    fn mismatches(&self, objects: Vec<Object>, pattern: &str) -> Vec<(Object, String)> {
        objects
            .into_iter()
            .filter(|o| o.kind() == self.kind && !pattern::matches(pattern, o.name()))
            .map(|o| {
                let message = format!("{} {o} does not match naming pattern {pattern:?}", self.kind);
                (o, message)
            })
            .collect()
    }
}

impl Rule for NamingRule {
    fn name(&self) -> &str {
        self.name
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let Some(pattern) = ctx.pattern else { return Vec::new() };
        let before: BTreeSet<Object> = ctx.before.objects().into_iter().collect();
        let created = ctx.after.objects().into_iter().filter(|o| !before.contains(o)).collect();
        self.mismatches(created, pattern).into_iter().map(|(_, message)| message).collect()
    }
}

impl SchemaRule for NamingRule {
    fn name(&self) -> &str {
        self.name
    }

    fn check(&self, ctx: &SchemaContext<'_>) -> Vec<(Object, String)> {
        ctx.pattern.map(|pattern| self.mismatches(ctx.model.objects(), pattern)).unwrap_or_default()
    }
}

pub(crate) fn naming_rules() -> impl Iterator<Item = NamingRule> {
    [
        ("naming/schema", "schema"),
        ("naming/table", "table"),
        ("naming/column", "column"),
        ("naming/index", "index"),
        ("naming/foreign-key", "foreign key"),
        ("naming/check", "check"),
    ]
    .into_iter()
    .map(|(name, kind)| NamingRule { name, kind })
}

/// `history/non-linear`: a new migration not at the end relative to `--git-base`, or an edit to an
/// already-merged file. It is a file-level rule (its statement check is always empty).
pub struct HistoryNonLinear;

impl Rule for HistoryNonLinear {
    fn name(&self) -> &str {
        "history/non-linear"
    }

    fn default_level(&self) -> Level {
        Level::Error
    }

    fn check(&self, _ctx: &StatementContext<'_>) -> Vec<String> {
        Vec::new()
    }

    fn check_file(&self, ctx: &FileContext<'_>) -> Vec<String> {
        let Some(base) = ctx.git_base else { return Vec::new() };
        let file = ctx.file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let mut out = Vec::new();
        if ctx.git_edited {
            out.push(format!("already-merged migration {file} was edited (compared with {base}); add a new migration instead"));
        }
        if let Some(before) = ctx.git_out_of_order_before {
            out.push(format!(
                "new migration {file} sorts before already-merged migration {before} (compared with {base}); new migrations must sort after it"
            ));
        }
        out
    }
}

/// The rules `migrate lint` runs when the caller names none of its own.
pub fn default_rules() -> Vec<Box<dyn Rule>> {
    let mut rules: Vec<Box<dyn Rule>> = vec![
        Box::new(DropSchema),
        Box::new(DropTable),
        Box::new(DropColumn),
        Box::new(RenameTable),
        Box::new(RenameColumn),
        Box::new(NarrowedType),
        Box::new(Restrictive),
        Box::new(DropForeignKey),
        Box::new(DropCheck),
        Box::new(DropPrimaryKey),
        Box::new(UniqueOnExisting),
        Box::new(MakeUnique),
        Box::new(NotNullNoDefault),
        Box::new(SetNotNull),
        Box::new(IntKeyOverflow),
        Box::new(ColumnAlignment),
    ];
    rules.extend(naming_rules().map(|r| Box::new(r) as Box<dyn Rule>));
    rules.push(Box::new(DynamicSql));
    rules.push(Box::new(HistoryNonLinear));
    rules
}
