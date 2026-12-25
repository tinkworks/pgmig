//! The built-in rules the CLI runs by default.

use pgmig_model::ConstraintKind;

use crate::{FileContext, Level, Rule, StatementContext, pattern};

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

#[derive(Clone, Copy)]
enum NamingKind {
    Schema,
    Table,
    Column,
    Index,
    ForeignKey,
    Check,
}

/// A `naming/*` rule: created schema, table, column, index, foreign key or check names must match
/// the rule's configured `pattern` (a glob; see [`pattern`]). With no pattern configured the rule
/// does nothing.
struct NamingRule {
    name: &'static str,
    kind: NamingKind,
}

impl Rule for NamingRule {
    fn name(&self) -> &str {
        self.name
    }

    fn default_level(&self) -> Level {
        Level::Warn
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let Some(pattern) = ctx.pattern else { return Vec::new() };
        let mut out = Vec::new();
        match self.kind {
            NamingKind::Schema => check_schemas(ctx, pattern, &mut out),
            NamingKind::Table => check_tables(ctx, pattern, &mut out),
            NamingKind::Column => check_columns(ctx, pattern, &mut out),
            NamingKind::Index => check_indexes(ctx, pattern, &mut out),
            NamingKind::ForeignKey => check_constraints(ctx, pattern, ConstraintKind::ForeignKey, "foreign key", &mut out),
            NamingKind::Check => check_constraints(ctx, pattern, ConstraintKind::Check, "check", &mut out),
        }
        out
    }
}

fn mismatch(out: &mut Vec<String>, kind: &str, display: String, name: &str, pattern: &str) {
    if !pattern::matches(pattern, name) {
        out.push(format!("{kind} {display} does not match naming pattern {pattern:?}"));
    }
}

fn check_schemas(ctx: &StatementContext<'_>, pattern: &str, out: &mut Vec<String>) {
    for name in ctx.after.schemas.keys() {
        if !ctx.before.schemas.contains_key(name) {
            mismatch(out, "schema", name.clone(), name, pattern);
        }
    }
}

fn check_tables(ctx: &StatementContext<'_>, pattern: &str, out: &mut Vec<String>) {
    for name in ctx.after.tables.keys() {
        if !ctx.before.tables.contains_key(name) {
            mismatch(out, "table", name.to_string(), &name.name, pattern);
        }
    }
}

fn check_columns(ctx: &StatementContext<'_>, pattern: &str, out: &mut Vec<String>) {
    for (qual, table) in &ctx.after.tables {
        let before = ctx.before.tables.get(qual);
        for column in &table.columns {
            if before.is_none_or(|t| t.column(&column.name).is_none()) {
                mismatch(out, "column", format!("{qual}.{}", column.name), &column.name, pattern);
            }
        }
    }
}

fn check_indexes(ctx: &StatementContext<'_>, pattern: &str, out: &mut Vec<String>) {
    for (qual, table) in &ctx.after.tables {
        let before = ctx.before.tables.get(qual);
        for index in &table.indexes {
            if before.is_none_or(|t| t.index(&index.name).is_none()) {
                mismatch(out, "index", format!("{qual}.{}", index.name), &index.name, pattern);
            }
        }
    }
}

fn check_constraints(ctx: &StatementContext<'_>, pattern: &str, kind: ConstraintKind, label: &str, out: &mut Vec<String>) {
    for (qual, table) in &ctx.after.tables {
        let before = ctx.before.tables.get(qual);
        for constraint in table.constraints.iter().filter(|c| c.kind == kind) {
            if before.is_none_or(|t| t.constraint(&constraint.name).is_none()) {
                mismatch(out, label, format!("{qual}.{}", constraint.name), &constraint.name, pattern);
            }
        }
    }
    if kind == ConstraintKind::Check {
        check_domain_checks(ctx, pattern, out);
    }
}

fn check_domain_checks(ctx: &StatementContext<'_>, pattern: &str, out: &mut Vec<String>) {
    for (qual, domain) in &ctx.after.domains {
        let before = ctx.before.domains.get(qual);
        for constraint in &domain.constraints {
            if before.is_none_or(|d| d.constraint(&constraint.name).is_none()) {
                mismatch(out, "check", format!("{qual}.{}", constraint.name), &constraint.name, pattern);
            }
        }
    }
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
    vec![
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
        Box::new(NamingRule { name: "naming/schema", kind: NamingKind::Schema }),
        Box::new(NamingRule { name: "naming/table", kind: NamingKind::Table }),
        Box::new(NamingRule { name: "naming/column", kind: NamingKind::Column }),
        Box::new(NamingRule { name: "naming/index", kind: NamingKind::Index }),
        Box::new(NamingRule { name: "naming/foreign-key", kind: NamingKind::ForeignKey }),
        Box::new(NamingRule { name: "naming/check", kind: NamingKind::Check }),
        Box::new(DynamicSql),
        Box::new(HistoryNonLinear),
    ]
}
