//! `--verify`: before a plan runs for real, apply it in a fresh shadow database to a copy of the
//! current state and check that the result is the desired state.
//!
//! The copy is schema only: no rows. A change that fails or misbehaves only because of the data
//! (`SET NOT NULL` over NULLs, a unique index over duplicates, a `USING` cast a value does not
//! survive) is not caught. On a copy of a live database an `INSERT`, `UPDATE` or `DELETE` of the plan
//! (declared rows, or an edit) is not run: it may need rows the copy lacks. How the copy is made depends on the current state ([`Current`]):
//!
//! - A migration directory (`migrate diff`) is replayed, every file executed as written, so the
//!   copy is faithful: extensions, functions, views and anything else the files create are there.
//! - A live database (`schema apply`) can only be rebuilt from what pgmig models: the plan from a
//!   new database to a model of the objects the options manage, plus what they need (the closure
//!   `schema clean` keeps: schemas, foreign-key target tables, enums, domains, composites and
//!   sequences they use, transitively) and the unmanaged tables that hold a foreign key to a
//!   managed table, with what those need. Other unmanaged objects are not copied, so one that uses
//!   something pgmig does not model cannot break setup; and dropping a managed table an unmanaged
//!   table references fails verification as it fails for real. Objects pgmig does not model
//!   (policies, triggers, ...) are not copied; a statement that needs one fails setup
//!   ([`Error::VerifySetup`]).
//!
//! Then the plan under test runs as it would for real: a [`Plan`] unit by unit, a transactional one
//! in its own transaction and a non-transactional statement (`CREATE INDEX CONCURRENTLY`) outside
//! any (as [`crate::apply`]); a migration file as `migrate apply` runs it, in one
//! transaction committed at each `-- pgmig:commit`, or statement by statement with
//! `-- pgmig:txmode none`. The result, as the options manage it, is inspected and diffed against
//! the desired state. Changes the policy skips ([`Options::skip`]) are expected to remain, with
//! those that depend on them; any other change left is an error. The shadow is wiped (dropped)
//! before returning, whatever the outcome.
//!
//! Only the shadow database is changed, but statements that act outside any database
//! (`CREATE ROLE`, `ALTER SYSTEM`, ...) in an edited plan or in a migration really run there, on
//! the shadow's server: on a real Postgres shadow they take effect on that server.

use std::path::{Path, PathBuf};

use pgmig_model::{QualName, quote_ident, quote_literal};

use crate::{
    Change, Conn, Error, MigrationDir, Model, Options, Plan, PlanOptions, Rename, Result, Shadow, ShadowSpec, diff, inspect, plan_with,
};

/// The current state a plan under test starts from, copied into the shadow database.
#[derive(Debug, Clone, Copy)]
pub enum Current<'a> {
    /// A live database's model, rebuilt from what pgmig models: the managed objects, what they
    /// need and the unmanaged tables referencing them ([`crate::clean::with_needs`]).
    Model(&'a Model),
    /// A migration directory, replayed file by file; `None` is a directory that does not exist
    /// yet (an empty state).
    Migrations(Option<&'a MigrationDir>),
}

/// Statements run together: in one transaction, or each committing on its own.
struct Unit<'a> {
    statements: Vec<Step<'a>>,
    transaction: bool,
}

#[derive(Clone, Copy)]
struct Step<'a> {
    /// 0-based index in the plan or file.
    index: usize,
    sql: &'a str,
    /// `-- pgmig:sensitive` in the file: its text is not shown.
    sensitive: bool,
}

/// Check that `plan`, applied to a copy of `current`, reaches `to` (the desired state's model, as
/// `opts` manages it) but for the changes `opts` skips.
pub fn verify_plan(current: Current, plan: &Plan, to: &Model, shadow: &ShadowSpec, opts: &Options) -> Result<()> {
    verify_plan_with(current, plan, to, &[], shadow, opts)
}

/// [`verify_plan`] with the rename hints of the desired state (see [`crate::Rename`]). A hint the
/// plan did not carry out, because the policy skips its `rename_*` kind, is found again in what the
/// plan leaves, and is expected to remain with the changes that depend on it, as any skipped change.
pub fn verify_plan_with(current: Current, plan: &Plan, to: &Model, renames: &[Rename], shadow: &ShadowSpec, opts: &Options) -> Result<()> {
    let units = plan_units(plan);
    verify_units(current, &units, to, renames, shadow, opts)
}

/// The units of `plan` as verification runs them.
fn plan_units(plan: &Plan) -> Vec<Unit<'_>> {
    plan.units()
        .into_iter()
        .map(|u| Unit {
            statements: u.statements.map(|index| Step { index, sql: plan.statements[index].as_str(), sensitive: false }).collect(),
            transaction: u.transactional,
        })
        .collect()
}

/// [`verify_plan`] for the text of a migration file (what `--edit` saved): split, and run as
/// `migrate apply` runs a file, honouring its `-- pgmig:txmode` and `-- pgmig:commit` directives.
/// Errors in the text name it `label`.
pub fn verify_migration_sql(current: Current, sql: &str, label: &str, to: &Model, shadow: &ShadowSpec, opts: &Options) -> Result<()> {
    verify_migration_sql_with(current, sql, label, to, &[], shadow, opts)
}

/// [`verify_migration_sql`] with the rename hints of the desired state ([`verify_plan_with`]).
pub fn verify_migration_sql_with(
    current: Current,
    sql: &str,
    label: &str,
    to: &Model,
    renames: &[Rename],
    shadow: &ShadowSpec,
    opts: &Options,
) -> Result<()> {
    let path = PathBuf::from(label);
    let (file, _) = crate::migrate_apply::split_migration_text(&path, sql)?;
    let units = migration_units(&path, &file)?;
    verify_units(current, &units, to, renames, shadow, opts)
}

fn migration_units<'a>(path: &Path, file: &'a pgmig_sql::File) -> Result<Vec<Unit<'a>>> {
    // Assertions are not run: the shadow has no data.
    let (no_tx, commits) = crate::migrate_apply::check_directives(path, file)?;
    let step = |(index, s): (usize, &'a pgmig_sql::Statement)| Step { index, sql: s.sql.as_str(), sensitive: s.is_sensitive() };
    let all: Vec<Step> = file.statements.iter().enumerate().map(step).collect();
    let units = crate::migrate_apply::segments(no_tx, &commits, all.len())
        .into_iter()
        .map(|seg| Unit { statements: all[seg.range].to_vec(), transaction: seg.transaction })
        .collect();
    Ok(units)
}

fn verify_units(current: Current, units: &[Unit], to: &Model, renames: &[Rename], shadow: &ShadowSpec, opts: &Options) -> Result<()> {
    let sh = copy(current, shadow)?;
    let from = match current {
        Current::Migrations(_) => return verify_units_in(sh, units, to, renames, shadow, opts),
        Current::Model(from) => from,
    };
    // The copy's server may name `NOT NULL` constraints that the target's does not.
    let to = &pgmig_diff::with_reachable_names(from, to);
    // The copy has no rows: changing them there could only fail for want of the others.
    let schema_only: Vec<Unit> = units
        .iter()
        .map(|u| Unit { statements: u.statements.iter().copied().filter(|s| !changes_rows(s.sql)).collect(), transaction: u.transaction })
        .collect();
    verify_units_in(sh, &schema_only, to, renames, shadow, opts)
}

/// Whether a statement is an `INSERT`, `UPDATE` or `DELETE`.
fn changes_rows(sql: &str) -> bool {
    pgmig_sql::tokens(sql).first().is_some_and(|t| matches!(t.as_str(), "INSERT" | "UPDATE" | "DELETE"))
}

/// [`verify_units`] starting from a shadow that already holds the current state (a fork of it).
pub(crate) fn verify_plan_on_loaded(
    sh: Shadow,
    plan: &Plan,
    to: &Model,
    renames: &[Rename],
    shadow: &ShadowSpec,
    opts: &Options,
) -> Result<()> {
    let units = plan_units(plan);
    verify_units_in(sh, &units, to, renames, shadow, opts)
}

/// [`verify_migration_sql`] starting from a shadow that already holds the current state.
pub(crate) fn verify_migration_sql_on_loaded(
    sh: Shadow,
    sql: &str,
    label: &str,
    to: &Model,
    renames: &[Rename],
    shadow: &ShadowSpec,
    opts: &Options,
) -> Result<()> {
    let path = PathBuf::from(label);
    let (file, _) = crate::migrate_apply::split_migration_text(&path, sql)?;
    let units = migration_units(&path, &file)?;
    verify_units_in(sh, &units, to, renames, shadow, opts)
}

fn verify_units_in(mut sh: Shadow, units: &[Unit], to: &Model, renames: &[Rename], shadow: &ShadowSpec, opts: &Options) -> Result<()> {
    // Dropped on return: the shadow is wiped whatever happens.
    let conn = sh.conn();
    for unit in units {
        run_unit(conn, unit)?;
    }
    let full = inspect(conn)?;
    drop(sh);
    let after = opts.managed(&full);
    // A rename the plan left out is still to be made: it remains, as the change it is.
    let (mut left, after) = crate::hints::renamed_state(&full, after, to, renames, shadow, opts)?;
    // A view that cannot be compared stays among the changes left.
    let to = &crate::same_views(&after, to, to, shadow)?.to;
    left.extend(diff(&after, to));
    let names = PlanOptions::default();
    let (remaining, _expected) = opts.apply_policy(&left, &names);
    if remaining.is_empty() { Ok(()) } else { Err(Error::VerifyFailed { remaining }) }
}

/// A fresh shadow holding `current`.
fn copy(current: Current, shadow: &ShadowSpec) -> Result<Shadow> {
    match current {
        Current::Migrations(dir) => crate::replay_or_empty(dir, shadow),
        Current::Model(from) => {
            let mut sh = shadow.open()?;
            recreate(sh.conn(), from)?;
            Ok(sh)
        }
    }
}

/// Make the empty shadow hold `from`: the plan from a new database.
pub(crate) fn recreate(conn: &mut Conn, from: &Model) -> Result<()> {
    let setup = |statement: &str, source| Error::VerifySetup { statement: statement.to_owned(), source };
    let plan = plan_with(&diff(&Model::empty_database(), from), &PlanOptions::default())?;
    for unit in plan_units(&plan) {
        let transaction = unit.transaction;
        let mut statements =
            transaction.then_some("BEGIN").into_iter().chain(unit.statements.iter().map(|s| s.sql)).chain(transaction.then_some("COMMIT"));
        if let Some((statement, e)) = statements.find_map(|s| conn.batch(s).err().map(|e| (s, e))) {
            if transaction {
                let _ = conn.batch("ROLLBACK");
            }
            return Err(setup(statement, e));
        }
    }
    name_partitions(conn, from)
}

/// Gives the `NOT NULL` constraints of partitions the names they have in `from`, parents first. The plan made them
/// with the server's: `SET NOT NULL` writes no name, and one that is the parent's too has the parent's, also when
/// the partition was attached with another. Nothing on a server that does not name them.
fn name_partitions(conn: &mut Conn, from: &Model) -> Result<()> {
    if !from.names_not_null || from.tables.values().all(|t| t.partition_of.is_none()) {
        return Ok(());
    }
    let mut wrong: Vec<(&pgmig_model::Table, &pgmig_model::PartitionOf)> =
        from.tables.values().filter_map(|t| Some((t, t.partition_of.as_ref()?))).collect();
    let all = partitions_not_null(conn, None)?;
    wrong.retain(|(t, _)| all.iter().any(|n| n.table == t.name && n.wanted(from).is_some()));
    wrong.sort_by_key(|(t, _)| from.partition_ancestors(&t.name).len());
    for (t, p) in wrong {
        // Read again: Postgres renames a parent's on its partitions too.
        let renames: Vec<(NotNull, String)> = partitions_not_null(conn, Some(&t.name))?
            .into_iter()
            .filter_map(|n| {
                let wanted = n.wanted(from)?;
                Some((n, wanted))
            })
            .collect();
        // One that is the parent's too cannot be renamed on a partition.
        let detach = renames.iter().any(|(n, _)| n.inherited);
        let rename =
            |from: &str, to: &str| format!("ALTER TABLE {} RENAME CONSTRAINT {} TO {}", t.name, quote_ident(from), quote_ident(to));
        let mut statements = Vec::new();
        if detach {
            statements.push(format!("ALTER TABLE {} DETACH PARTITION {}", p.parent, t.name));
        }
        // By way of a temporary name, as one may have the name of another.
        let temporary = |n: &NotNull| pgmig_diff::temporary_not_null_name(&n.column);
        statements.extend(renames.iter().map(|(n, _)| rename(&n.name, &temporary(n))));
        statements.extend(renames.iter().map(|(n, wanted)| rename(&temporary(n), wanted)));
        if detach {
            statements.push(format!("ALTER TABLE {} ATTACH PARTITION {} {}", p.parent, t.name, p.bound));
        }
        for s in statements {
            conn.batch(&s).map_err(|source| Error::VerifySetup { statement: s.clone(), source })?;
        }
    }
    Ok(())
}

/// A partition's `NOT NULL` constraint in the copy.
struct NotNull {
    table: QualName,
    column: String,
    name: String,
    inherited: bool,
}

impl NotNull {
    /// The name it has in `from`, when that is another.
    fn wanted(&self, from: &Model) -> Option<String> {
        from.not_null_constraint(&self.table, &self.column).filter(|name| *name != self.name)
    }
}

/// The `NOT NULL` constraints of the partitions, or of one.
fn partitions_not_null(conn: &mut Conn, of: Option<&QualName>) -> Result<Vec<NotNull>> {
    let only = of.map_or_else(String::new, |t| format!(" AND c.oid = {}::regclass", quote_literal(&t.to_string())));
    let rows = conn.query(&format!(
        "SELECT n.nspname, c.relname, a.attname, x.conname, (x.coninhcount > 0)::text FROM pg_constraint x \
         JOIN pg_class c ON c.oid = x.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = x.conkey[1] WHERE x.contype = 'n' AND c.relispartition{only}"
    ))?;
    let read = |row: Vec<Option<String>>| {
        let [schema, table, column, name, inherited] = <[Option<String>; 5]>::try_from(row).ok()?.map(Option::unwrap_or_default);
        Some(NotNull { table: QualName::new(schema, table), column, name, inherited: inherited == "true" })
    };
    Ok(rows.into_iter().filter_map(read).collect())
}

fn run_unit(conn: &mut Conn, unit: &Unit) -> Result<()> {
    let fail = |conn: &mut Conn, statement_index, statement: &str, source| {
        if unit.transaction {
            let _ = conn.batch("ROLLBACK");
        }
        Error::VerifyStatement { statement_index, statement: statement.to_owned(), source }
    };
    if unit.transaction {
        conn.batch("BEGIN").map_err(|e| fail(conn, None, "BEGIN", e))?;
    }
    for s in &unit.statements {
        let (res, shown) = if s.sensitive { (conn.run_sensitive(s.sql), pgmig_sql::WITHHELD) } else { (conn.batch(s.sql), s.sql) };
        if let Err(e) = res {
            return Err(fail(conn, Some(s.index), shown, e));
        }
    }
    if unit.transaction {
        conn.batch("COMMIT").map_err(|e| fail(conn, None, "COMMIT", e))?;
    }
    Ok(())
}

/// The remaining changes as messages list them: `add_column public.t.c`.
pub(crate) fn remaining_message(remaining: &[Change]) -> String {
    let n = remaining.len();
    let list: String = remaining.iter().map(|c| format!("\n  {} {}", c.kind(), c.object())).collect();
    format!(
        "verification failed: applied to a copy of the current state in the shadow database, the plan leaves {n} change{} to make:{list}\nthe target was not changed and no migration was written",
        if n == 1 { "" } else { "s" }
    )
}

/// A plan statement that failed in the shadow database.
pub(crate) fn statement_message(index: &Option<usize>, statement: &str, source: &pgmig_conn::Error) -> String {
    let what = match index {
        Some(i) => format!("statement {} failed in the shadow database: {statement}", i + 1),
        None => format!("{statement} failed in the shadow database"),
    };
    format!("verification failed: {what}\n{source}\nthe target was not changed and no migration was written")
}
