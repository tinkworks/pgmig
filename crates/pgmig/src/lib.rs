//! pgmig's library surface. Every CLI command is one function here, and one in [`api`] taking and
//! returning serde types (what the CLI, JSON output and language packages call).
//!
//! [`Source`] and [`ShadowSpec`] serialize adjacently tagged, like the changes of a plan:
//! `{"kind": "sql", "data": "schema/"}`, `{"kind": "migrations", "data": "migrations/"}`,
//! `{"kind": "database", "data": "postgres://..."}`, `{"kind": "command", "data": ["python",
//! "dump_schema.py"]}`, `{"kind": "merged", "data": [<source>, ...]}`, `{"kind": "pgmem"}`,
//! `{"kind": "postgres", "data": "host=..."}`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

pub mod api;
mod checkpoint;
pub mod clean;
mod down_statements;
pub mod drift;
#[cfg(feature = "remote")]
mod drift_webhook;
pub mod edit;
mod files;
pub mod filter;
mod hints;
pub mod migrate_apply;
pub mod migrate_down;
pub mod migrate_maintain;
pub mod migrate_status;
mod partition_names;
mod reference_data;
mod remote;
pub mod rollout;
pub mod same_views;
pub mod saved_plan;
mod schema_diagram;
mod schema_fmt;
mod schema_migrations;
mod schema_stats;
mod source;
pub mod sql_test;
mod test_file;
pub mod verify;

pub use checkpoint::{MigrateCheckpoint, migrate_checkpoint};
pub use clean::{Kept, SchemaClean, clean_confirmed, clean_desired, schema_plan_clean};
pub use drift::{DriftCheck, DriftHistory, Expected, drift_check};
#[cfg(feature = "remote")]
pub use drift_webhook::DriftWebhook;
pub use edit::{EDITED_PLAN, edit_sql, plan_from_sql};
pub use filter::{Filter, Pattern, PatternError, filter_model, scope_model, without_schema};
pub use hints::{UnusedHint, rename_hints, renamed_copy};
pub use migrate_apply::{
    ApplyOptions, ExecOrder, FailedAssertion, FileReport, FileStatus, LockMode, MigrateApplyReport, MigrationOutcome, StatementTiming,
    TxMode, migrate_apply,
};
pub use migrate_down::{
    Blocker, BlockerKind, DownCheck, DownOptions, DownTarget, Irreversible, MigrateDown, RolledBack, Unmodelled, migrate_down,
};
pub use migrate_maintain::{
    Guard, ListedCheckpoint, ListedMigration, MigrateEdit, MigrateLs, MigrateRebase, MigrateRm, MigrateShow, MissingRevision, RebasedFile,
    RevisionStatus, migrate_edit, migrate_ls, migrate_rebase, migrate_rm, migrate_show,
};
pub use migrate_status::{
    IssueKind, MigrateSet, MigrateStatus, SetAction, SetChange, SetOptions, StatusFile, StatusIssue, migrate_set, migrate_status,
};
/// `pgmig.toml`: project configuration.
pub use pgmig_config as config;
pub use pgmig_conn::Conn;
/// The `postgres` crate, as re-exported by `pgmig-conn`: build a caller client or config from it
/// (`pgmig::postgres::Config`, `pgmig::postgres::Client`) for [`Conn::from_client`] or
/// [`Conn::connect_with_tls`] without pinning a matching `postgres` version.
pub use pgmig_conn::postgres;
/// The `rustls` crate, as re-exported by `pgmig-conn`: build the `ClientConfig` for
/// [`Conn::connect_with_tls`] without pinning a matching `rustls` version.
#[cfg(feature = "tls")]
pub use pgmig_conn::rustls;
pub use pgmig_diff::{
    Cast, CastFrom, Change, ChangeKind, ColumnOrderWarning, DataMode, DataSync, Rename, Resolution, SequenceWarning, Suggestion,
    UnknownKind, column_order_warnings, diff, resolve, sequence_warnings, suggest, with_reachable_names,
};
pub use pgmig_inspect::inspect;
/// The lint engine: the types of [`api::migrate_lint_files`], its rules and reporters.
pub use pgmig_lint as lint;
/// What a database's history leaves to apply, lock keys and statement hashes.
pub use pgmig_migrate::history;
/// The revisions table in the target database.
pub use pgmig_migrate::revisions;
pub use pgmig_migrate::{Dir as MigrationDir, SUM_FILE, SumFile, SumLine, ValidateError as ChecksumError};
pub use pgmig_model::{Model, fingerprint};
/// What each kind of planned step locks, rewrites and scans.
pub use pgmig_plan::locks;
pub use pgmig_plan::{Cause as SkipCause, Plan, PlanOptions, Skipped, Unit as PlanUnit, plan, plan_with, plan_with_kinds};
pub use pgmig_plan::{Judged, StatementPolicy, StatementRule, Violation as PolicyViolation, statement_rules};
pub use pgmig_shadow::{PUBLIC_COMMENT as PUBLIC_SCHEMA_COMMENT_SQL, Shadow};
use reference_data::CurrentRows;
pub use reference_data::{DeclaredData, declared_data, reference_data_changes};
pub use remote::{is_remote, open_migrations};
pub use rollout::{DatabaseReport, MigrateRollout, RolloutDatabase, RolloutEvent, RolloutStage, StageReport, StageStatus, migrate_rollout};
pub use same_views::{SameViews, UncomparedView, same_views};
pub use saved_plan::{
    PartitionCopy, PartitionCopyKind, SavedApplied, SavedPlan, UnnamedNotNull, apply_saved, check_saved, schema_plan_saved,
};
pub use schema_diagram::{DiagramSyntax, schema_diagram};
pub use schema_fmt::{FormattedFile, SchemaFmt, schema_fmt};
pub use schema_stats::{IndexSize, ObjectCount, SchemaStats, Sizes, TableSize, schema_stats};
use source::Prepared;
pub use sql_test::{SqlTestFailure, SqlTestOptions, SqlTestReport, SqlTestResult, migrate_test, schema_test};
pub use verify::{Current, verify_migration_sql, verify_migration_sql_with, verify_plan, verify_plan_with};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("this command takes SQL files or a directory, not a database")]
    NotSql,
    #[error("{path}: no .sql files")]
    NoSql { path: PathBuf },
    #[error("{path}:{source}")]
    Split { path: PathBuf, source: pgmig_sql::Error },
    /// A statement failed in the shadow database; `pos` is where the server located the error.
    #[error("{path}:{pos}: {source}")]
    Load { path: PathBuf, pos: pgmig_sql::Pos, source: pgmig_conn::Error },
    #[error("{path}:{pos}: pgmig:import needs a path")]
    ImportArgs { path: PathBuf, pos: pgmig_sql::Pos },
    #[error("{path}:{pos}: pgmig:import must come before the first statement")]
    ImportPlacement { path: PathBuf, pos: pgmig_sql::Pos },
    #[error("{path}:{pos}: cannot import {target}: no such file or directory")]
    ImportMissing { path: PathBuf, pos: pgmig_sql::Pos, target: String },
    #[error("{path}:{pos}: cannot import {target}: no .sql files")]
    ImportEmpty { path: PathBuf, pos: pgmig_sql::Pos, target: String },
    #[error("{path}:{pos}: pgmig:import is not allowed in a migration: migrations are self-contained")]
    MigrationImport { path: PathBuf, pos: pgmig_sql::Pos },
    /// A `migrate diff` or `migrate new` name with no ASCII letters or digits.
    #[error("migration name {name:?} has no letters or digits; names are made of a-z, 0-9 and _")]
    MigrationDescription { name: String },
    /// A remote migration directory ([`open_migrations`]) could not be fetched or holds none. `dir`
    /// is its URL without user, password and query.
    #[error("{dir}: {reason}")]
    Remote { dir: String, reason: String },
    /// A drift report could not be posted (`DriftWebhook`, crate feature `remote`). `host` is the
    /// scheme and host of its URL: the rest may be a secret.
    #[error("the drift webhook at {host}: {reason}")]
    Webhook { host: String, reason: String },
    /// The migration directory changed between planning and writing: another run wrote to it.
    #[error("{} changed while planning (another run wrote to it); run again", path.display())]
    MigrationDirChanged { path: PathBuf },
    /// Options that cannot be used together or at all.
    #[error("{0}")]
    Options(String),
    #[error("import cycle: {cycle}")]
    ImportCycle { cycle: String },
    /// The migration directory cannot be read: a malformed file name, two files with one version.
    #[error(transparent)]
    Migrate(#[from] pgmig_migrate::Error),
    /// The migration directory does not match its sum file.
    #[error(transparent)]
    Checksum(#[from] pgmig_migrate::ValidateError),
    #[error(transparent)]
    Conn(#[from] pgmig_conn::Error),
    #[error(transparent)]
    Shadow(#[from] pgmig_shadow::Error),
    #[error(transparent)]
    Inspect(#[from] pgmig_inspect::Error),
    #[error(transparent)]
    Plan(#[from] pgmig_plan::Error),
    /// A statement of an applied plan failed; its transaction was rolled back (a statement outside
    /// a transaction committed nothing).
    #[error("{}", apply_message(.statement_index, .statement, .source, .committed_batches, .committed_outside_transaction, .outside_transaction))]
    Apply {
        /// 0-based index into [`Plan::statements`]; `None` when the `COMMIT` itself failed.
        statement_index: Option<usize>,
        /// The failing statement (or `COMMIT`).
        statement: String,
        /// The server's error, verbatim with its SQLSTATE.
        source: pgmig_conn::Error,
        /// Transactions committed before the failing statement: their changes stay applied.
        committed_batches: usize,
        /// Statements that ran outside a transaction ([`Plan::non_transactional`]) before it, and
        /// committed by themselves: their changes stay applied too.
        committed_outside_transaction: usize,
        /// The statement ran outside a transaction ([`Plan::non_transactional`]).
        outside_transaction: bool,
    },
    /// A `-- pgmig:<name>` directive that is misplaced or has bad arguments.
    #[error("{path}:{pos}: {message}")]
    Directive { path: PathBuf, pos: pgmig_sql::Pos, message: String },
    /// The revisions table cannot be read or written, or a row was edited by hand.
    #[error(transparent)]
    Revisions(#[from] pgmig_migrate::revisions::Error),
    /// The database's history does not match the migration directory.
    #[error(transparent)]
    History(#[from] pgmig_migrate::history::HistoryError),
    /// `migrate apply` could not take its advisory lock in time.
    #[error(
        "another migrate apply holds the advisory lock {name:?} (key {key}); gave up after {timeout_ms} ms: retry, raise --lock-timeout, or use another --lock-name"
    )]
    LockTimeout { name: String, key: i64, timeout_ms: u64 },
    /// `--tx-mode all` with a pending file that runs without a transaction or has a commit point.
    #[error("{path}: {reason}, so it cannot run inside the single transaction of --tx-mode all")]
    TxModeConflict { path: PathBuf, reason: String },
    /// A file an earlier run stopped part way through cannot resume.
    #[error("{path}: cannot resume after the statements an earlier run applied: {reason}")]
    Resume { path: PathBuf, reason: String },
    /// A migration statement failed; `pos` is where the server located the error.
    #[error("{path}:{pos}: {source}\n{}{}", migrate_apply::outcome_message(*.outcome, *.applied_files), migration_leftover_hint(.statement, .source, *.outcome))]
    MigrationFailed {
        path: PathBuf,
        pos: pgmig_sql::Pos,
        /// 0-based index of the statement in its file.
        statement_index: usize,
        /// Its text, or a placeholder when it is marked `-- pgmig:sensitive`.
        statement: String,
        /// The server's error, verbatim with its SQLSTATE (boxed: it keeps [`Error`] small). The
        /// message of a sensitive statement is withheld.
        source: Box<pgmig_conn::Error>,
        outcome: MigrationOutcome,
        /// Files of this run committed before the failing one.
        applied_files: usize,
        /// What became of each file of the run.
        report: Box<MigrateApplyReport>,
    },
    /// A pre-migration assertion (`-- pgmig:assert`) of a pending file was not true: nothing of the
    /// file ran and no revisions row was written.
    #[error("{}", migrate_apply::assertion_message(.path, .failures, *.outcome, *.applied_files))]
    AssertionFailed {
        path: PathBuf,
        /// The failing assertion; with `-- pgmig:assert any`, every assertion of the group.
        failures: Vec<FailedAssertion>,
        /// [`MigrationOutcome::FileRolledBack`], or [`MigrationOutcome::AllRolledBack`] with
        /// `--tx-mode all`.
        outcome: MigrationOutcome,
        /// Files of this run committed before the failing one.
        applied_files: usize,
        /// What became of each file of the run.
        report: Box<MigrateApplyReport>,
    },
    /// Something around a migration's statements failed: `BEGIN`, `COMMIT`, a hook.
    #[error("{}{step} failed: {source}\n{}", .path.as_ref().map(|p| format!("{}: ", p.display())).unwrap_or_default(), migrate_apply::outcome_message(*.outcome, *.applied_files))]
    MigrationStep {
        path: Option<PathBuf>,
        step: String,
        source: Box<pgmig_conn::Error>,
        outcome: MigrationOutcome,
        applied_files: usize,
        report: Box<MigrateApplyReport>,
    },
    /// Writing a migration's revisions row failed; `statement_index` is the statement that ran
    /// without a transaction and could not be recorded.
    #[error("{path}: recording progress in the revisions table failed{}: {source}\n{}", .statement_index.map(|i| format!(" after statement {}", i + 1)).unwrap_or_default(), migrate_apply::outcome_message(*.outcome, *.applied_files))]
    MigrationRecord {
        path: PathBuf,
        statement_index: Option<usize>,
        source: Box<pgmig_migrate::revisions::Error>,
        outcome: MigrationOutcome,
        applied_files: usize,
        report: Box<MigrateApplyReport>,
    },
    /// `migrate rm` or `migrate rebase` of a file the target's revisions table records.
    #[error(
        "{path}: {} in {table}; removing or renaming it leaves that history without its file (pass --force to do it anyway)",
        if *.partial { "started (not finished)" } else { "applied" }
    )]
    MigrationApplied { path: PathBuf, table: String, partial: bool },
    /// A checkpoint does not stand for the migrations up to its version as they are now.
    #[error(
        "{path}: stale checkpoint: {reason}; remove it with `pgmig migrate rm` and its file name, then write it again with `pgmig migrate checkpoint`"
    )]
    CheckpointStale { path: PathBuf, reason: pgmig_migrate::StaleCheckpoint },
    /// A checkpoint does not make what replaying the migrations it covers makes: rows, a sequence's
    /// position, or an object pgmig does not model. `migrate checkpoint` then writes nothing.
    #[error("{}", checkpoint::mismatch_message(.path, .reasons))]
    CheckpointMismatch { path: PathBuf, reasons: Vec<String> },
    /// The shadow database's catalogs could not be read, so a checkpoint cannot be compared.
    #[error("cannot compare the checkpoint with the migrations it covers: {0}")]
    CheckpointUnreadable(String),
    /// `migrate edit`, `rm` or `rebase` of a migration a checkpoint covers.
    #[error("{path}: covered by the checkpoint {checkpoint}, which would be stale; remove that first with `pgmig migrate rm {checkpoint}`")]
    CheckpointCovers { path: PathBuf, checkpoint: String },
    /// `migrate edit` or `--edit`: the editor could not be run or failed.
    #[error("editor `{command}`: {reason}")]
    Editor { command: String, reason: String },
    /// A [`Source::Command`] could not be run, failed, or printed no SQL. `command` names the
    /// program only: its arguments may hold a password.
    #[error("{command}: {reason}")]
    Command { command: String, reason: String },
    /// `migrate apply` onto a database without history that already holds objects.
    #[error(
        "the database has no migration history but already holds {count} object{} ({}{}): pass --baseline <version> to record the migrations up to that version as applied without running them (write a baseline file with `pgmig migrate baseline`), or --allow-dirty to apply every migration onto it anyway",
        if *.count == 1 { "" } else { "s" },
        .objects.join(", "),
        if *.count > .objects.len() { ", ..." } else { "" }
    )]
    DirtyDatabase {
        /// How many objects it holds.
        count: usize,
        /// The first few, as `table public.users`.
        objects: Vec<String>,
    },
    /// A `schema_migrations(version bigint, dirty boolean)` table records a dirty version; nothing
    /// was applied.
    #[error(
        "schema_migrations records dirty version {version}; fix the failed migration or repair its history before pgmig applies anything (nothing was applied)"
    )]
    SchemaMigrationsDirty { version: i64 },
    /// A `schema_migrations` table records a version no file in the directory has; nothing was
    /// applied.
    #[error(
        "schema_migrations records version {version}, but no migration file in {dir} has that version; restore the file or correct schema_migrations (nothing was applied)"
    )]
    SchemaMigrationsMissingVersion { version: i64, dir: PathBuf },
    /// A `schema_migrations` table and pgmig's revisions table disagree; nothing was applied.
    #[error("schema_migrations records version {version}, but pgmig's revisions table {table} {reason} (nothing was applied)")]
    SchemaMigrationsConflict { version: i64, table: String, reason: String },
    /// A migration version's digits do not fit the `bigint` of a `schema_migrations` table.
    #[error("{path}: migration version {version} does not fit the bigint of schema_migrations")]
    SchemaMigrationsVersion { path: PathBuf, version: String },
    /// `migrate set` would drop or overwrite history that records a complete migration.
    #[error("{table}: `migrate set {version}` would {}; pass --force to do it anyway", .reasons.join("; "))]
    NeedsForce { table: String, version: String, reasons: Vec<String> },
    /// `migrate down` was not run: the history, the database or the data stand in its way (see
    /// [`migrate_down`]); nothing was changed.
    #[error("migrate down was not run: {}", migrate_down::blocker_messages(.blockers))]
    DownBlocked { blockers: Vec<Blocker> },
    /// A rule of the [`StatementPolicy`] denies the statements about to run; nothing was run.
    #[error("{}\nnothing was run", .violations.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))]
    PolicyDenied { violations: Vec<PolicyViolation> },
    /// `--verify`: the plan, applied in a shadow database to a copy of the current state, leaves
    /// changes to make (other than those the policy skips).
    #[error("{}", verify::remaining_message(.remaining))]
    VerifyFailed {
        /// What is left between the result and the desired state, as the diff finds it.
        remaining: Vec<Change>,
    },
    /// `--verify`: a statement of the plan failed in the shadow database (its transaction was
    /// rolled back there; the target was not changed and no migration was written).
    #[error("{}", verify::statement_message(.statement_index, .statement, .source))]
    VerifyStatement {
        /// 0-based index into the plan's statements (or the migration's); `None` for `BEGIN` or
        /// `COMMIT`.
        statement_index: Option<usize>,
        statement: String,
        /// The server's error, verbatim with its SQLSTATE.
        source: pgmig_conn::Error,
    },
    /// `--verify`: the current state could not be rebuilt from pgmig's model in the shadow database
    /// ([`Current::Model`]), so the plan was not checked.
    #[error(
        "verification could not start: recreating the current state in the shadow database failed at: {statement}\n{source}\n\
         the copy is rebuilt from what pgmig models (tables, enums, sequences, domains, composite types, constraints, indexes, \
         views, functions, procedures, comments); objects outside that (policies, triggers, ...) are not copied, so a statement that needs one fails\n\
         the target was not changed"
    )]
    VerifySetup { statement: String, source: pgmig_conn::Error },
    /// A `-- pgmig:rename` hint applies, but the current schema could not be copied and renamed in
    /// the shadow database to diff what is left (see `hints`).
    #[error(
        "a rename hint applies, but the current schema could not be copied and renamed in the shadow database: {statement}\n{source}\n\
         the copy is rebuilt from what pgmig models (tables, enums, sequences, domains, composite types, constraints, indexes, \
         views, functions, procedures, comments); objects outside that (policies, triggers, ...) are not copied, so a statement that needs one fails\n\
         remove the hint, or rename the object some other way; nothing was changed"
    )]
    RenameSetup { statement: String, source: pgmig_conn::Error },
    /// A saved plan file that cannot be used: not a plan file, a format this version does not
    /// read, or SQL that is not the plan's statements.
    #[error("saved plan: {0}")]
    SavedPlan(String),
    /// `schema apply --plan`: the target's managed schema is not what the plan was made from.
    #[error(
        "the plan is stale: it was made from a schema with fingerprint {expected}, but the target's managed schema now has {actual}; \
         nothing was applied; plan again to review what would change now{note}"
    )]
    PlanStale {
        expected: String,
        actual: String,
        /// Empty, or why the fingerprint may differ without the schema changing: the plan was made
        /// by another version of pgmig.
        note: String,
    },
    /// `schema apply --plan`: a copy of a detached partition's parent's index or constraint that
    /// the plan names is no longer in the target under the name it was planned with. Its name is
    /// not in the schema fingerprint, so [`crate::Error::PlanStale`] cannot see it.
    #[error(
        "the plan is stale: it names {copy}, but the target no longer has it under that name; \
         nothing was applied; plan again to review what would change now{note}"
    )]
    PlanStaleCopy {
        /// The copy as a reader names it (`index public.t_2_v_idx`, say).
        copy: String,
        /// Empty, or that the plan was made by another version of pgmig.
        note: String,
    },
    /// `schema apply --plan`: the plan was applied, and the target's managed schema is not the one
    /// it was planned to make.
    #[error(
        "applied {statements} statements, but the target's managed schema now has fingerprint {actual}, not the planned {expected}; \
         the changes stay applied: compare the target with the desired state to see what differs"
    )]
    PlanDiverged { expected: String, actual: String, statements: usize },
}

fn apply_message(
    index: &Option<usize>,
    statement: &str,
    source: &pgmig_conn::Error,
    committed: &usize,
    committed_outside: &usize,
    outside: &bool,
) -> String {
    let what = match index {
        Some(i) => format!("statement {} failed", i + 1),
        None => format!("{statement} failed"),
    };
    let batch = match (index, statement) {
        _ if *outside => "it ran outside a transaction and committed nothing",
        // A COMMIT that lost the connection may or may not have committed.
        (None, "COMMIT") if source.code.is_none() => {
            "the connection failed during COMMIT, so this batch may or may not be applied; plan again to see what is left"
        }
        (None, "BEGIN") => "this batch did not start",
        _ => "its transaction was rolled back",
    };
    let committed = match (committed, committed_outside) {
        (0, 0) => "nothing was committed".to_owned(),
        (1, 0) => "1 earlier batch was committed and stays applied".to_owned(),
        (n, 0) => format!("{n} earlier batches were committed and stay applied"),
        (n, m) => {
            let plural = |n: &usize, one: &str, many: &str| match n {
                0 => None,
                1 => Some(format!("1 earlier {one}")),
                n => Some(format!("{n} earlier {many}")),
            };
            let parts: Vec<String> =
                [plural(n, "batch", "batches"), plural(m, "statement outside a transaction", "statements outside a transaction")]
                    .into_iter()
                    .flatten()
                    .collect();
            format!("{} committed and stay{} applied", parts.join(" and "), if *n == 0 && *m == 1 { "s" } else { "" })
        }
    };
    let leftover = match *outside {
        true if pgmig_plan::validates_constraint(statement) => failed_validate_hint("plan again"),
        true => leftover_index_hint(statement, source),
        false => String::new(),
    };
    format!("{what}: {statement}\n{source}\n{batch}; {committed}{leftover}")
}

/// What a `VALIDATE CONSTRAINT` that failed outside a transaction leaves, and what to do: `then`.
fn failed_validate_hint(then: &str) -> String {
    format!("\nthe constraint stays, NOT VALID, and new rows must satisfy it: mend the rows that do not, then {then}")
}

/// What a failed statement of a migration file leaves behind, when it ran outside a transaction.
fn migration_leftover_hint(statement: &str, source: &pgmig_conn::Error, outcome: MigrationOutcome) -> String {
    if outcome == MigrationOutcome::Partial && pgmig_plan::validates_constraint(statement) {
        return failed_validate_hint("run apply again");
    }
    leftover_index_hint(statement, source)
}

/// For a `CREATE INDEX CONCURRENTLY` that failed while it ran (not one the server refused in a
/// transaction block, SQLSTATE 25001, which builds nothing): a line that says an `INVALID` index may
/// be left behind and how to remove it. Empty for any other statement.
fn leftover_index_hint(statement: &str, source: &pgmig_conn::Error) -> String {
    match concurrent_index_name(statement) {
        Some(name) if source.code.as_deref() != Some("25001") => format!(
            "\na failed CREATE INDEX CONCURRENTLY can leave an INVALID index behind (`pg_index.indisvalid` is false): remove it with DROP INDEX CONCURRENTLY {name}, then try again"
        ),
        _ => String::new(),
    }
}

/// The name (schema-qualified when the statement says the table's schema) of the index a
/// `CREATE [UNIQUE] INDEX CONCURRENTLY [IF NOT EXISTS] <name> ON [ONLY] <table> ...` statement
/// builds. Only for the message that tells how to remove a leftover `INVALID` index.
fn concurrent_index_name(statement: &str) -> Option<String> {
    fn word(s: &str) -> Option<(&str, &str)> {
        let s = s.trim_start();
        let end = s.find(char::is_whitespace).unwrap_or(s.len());
        (end > 0).then(|| s.split_at(end))
    }
    // A possibly quoted identifier; `rest` starts at what follows it.
    fn ident(s: &str) -> Option<(&str, &str)> {
        let s = s.trim_start();
        if s.starts_with('"') {
            let mut i = 1;
            while let Some(at) = s[i..].find('"') {
                i += at + 1;
                if s[i..].starts_with('"') {
                    i += 1;
                } else {
                    return Some(s.split_at(i));
                }
            }
            return None;
        }
        let end = s.find(|c: char| c.is_whitespace() || c == '.' || c == '(').unwrap_or(s.len());
        (end > 0).then(|| s.split_at(end))
    }
    let mut rest = statement;
    for expected in ["CREATE", "UNIQUE", "INDEX", "CONCURRENTLY", "IF", "NOT", "EXISTS"] {
        let (w, r) = word(rest)?;
        if w.eq_ignore_ascii_case(expected) {
            rest = r;
        } else if !matches!(expected, "UNIQUE" | "IF" | "NOT" | "EXISTS") {
            return None;
        }
    }
    let (name, rest) = ident(rest)?;
    let (on, rest) = word(rest)?;
    if !on.eq_ignore_ascii_case("ON") {
        return None;
    }
    let (mut table, mut rest) = ident(rest)?;
    if table.eq_ignore_ascii_case("ONLY") {
        (table, rest) = ident(rest)?;
    }
    Some(match rest.strip_prefix('.') {
        Some(_) => format!("{table}.{name}"),
        None => name.to_owned(),
    })
}

pub type Result<T> = std::result::Result<T, Error>;

/// A schema state: SQL describing it (files, a command's output, or several of them merged), or a
/// live database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    /// A `.sql` file, or a directory of them loaded in lexical order, after the files they
    /// `-- pgmig:import`. The `.test.sql` files of a directory are left out: they are tests
    /// ([`sql_test`]).
    Sql(PathBuf),
    /// A migration directory: checked against its sum file, then every migration replayed in
    /// version order. A directory with no migrations and no sum file is an empty state. A remote
    /// directory too ([`open_migrations`]), where that is an error.
    Migrations(PathBuf),
    /// A connection string (URL or key/value).
    Database(String),
    /// A program and its arguments whose standard output is SQL (a schema dump of an ORM, say). It
    /// is run without a shell, in the current directory, with no standard input, each time a state
    /// is loaded from it. A program that fails or prints no statement is an error, never an empty
    /// state.
    Command(Vec<String>),
    /// Several sources executed in this order in one shadow database: SQL files, migration
    /// directories and commands, but no database. A file more than one of them names or imports is
    /// executed once, where it is first needed, and each source starts with the session's own
    /// settings (`search_path`, role), whatever the one before it set. A shared file that changes a
    /// setting is refused when a later source has files to run after it.
    Merged(Vec<Source>),
}

impl Source {
    /// `exec:<program> [argument ...]` is a command, split on whitespace outside single or double
    /// quotes (no escapes, no expansion: there is no shell); URLs and key/value connection strings
    /// are databases; `git+<url>`, `https://` and `oci://` are remote migration directories
    /// ([`open_migrations`]); a directory holding a sum file ([`SUM_FILE`]) is a migration directory;
    /// anything else is a path to SQL files (`./exec:x` for a file named like a command).
    pub fn parse(s: &str) -> Source {
        if let Some(command) = s.strip_prefix(source::EXEC_PREFIX) {
            Source::Command(source::split_words(command))
        } else if remote::is_remote(s) {
            Source::Migrations(PathBuf::from(s))
        } else if s.starts_with("postgres://") || s.starts_with("postgresql://") || s.contains('=') {
            Source::Database(s.to_owned())
        } else if Path::new(s).join(SUM_FILE).is_file() {
            Source::Migrations(PathBuf::from(s))
        } else {
            Source::Sql(PathBuf::from(s))
        }
    }

    /// Whether a migration directory is replayed for this state, alone or merged with others. The names
    /// its `NOT NULL` constraints then have need not be those of a database that ran the migrations
    /// ([`Options::rename_not_null`]).
    pub(crate) fn replays_migrations(&self) -> bool {
        match self {
            Source::Migrations(_) => true,
            Source::Merged(sources) => sources.iter().any(Source::replays_migrations),
            Source::Sql(_) | Source::Database(_) | Source::Command(_) => false,
        }
    }

    /// [`Source::parse`] of each string: one is that source, several are [`Source::Merged`].
    pub fn parse_all<S: AsRef<str>>(sources: &[S]) -> Source {
        match sources {
            [one] => Source::parse(one.as_ref()),
            many => Source::Merged(many.iter().map(|s| Source::parse(s.as_ref())).collect()),
        }
    }
}

/// Where desired-state SQL is executed. [`ShadowSpec::Pgmem`] needs the `shadow` feature of this
/// crate (on in `pgmig-cli`, off by default here): without it, opening it is an error naming the
/// feature, while [`ShadowSpec::Postgres`] works in every build.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShadowSpec {
    #[default]
    Pgmem,
    /// An empty real Postgres database.
    Postgres(String),
}

impl ShadowSpec {
    pub fn parse(s: &str) -> ShadowSpec {
        if s == "pgmem" { ShadowSpec::Pgmem } else { ShadowSpec::Postgres(s.to_owned()) }
    }

    pub fn open(&self) -> Result<Shadow> {
        Ok(match self {
            ShadowSpec::Pgmem => Shadow::pgmem()?,
            ShadowSpec::Postgres(dsn) => Shadow::postgres(dsn)?,
        })
    }
}

/// What pgmig manages, how it prints names, and which changes it never plans. Serialized as
/// `{"filter": {...}, "schema": ..., "revisions_schema": ..., "skip": [...], "concurrent_indexes":
/// ..., "if_exists": ..., "cascade": ..., "not_valid_constraints": ..., "set_not_null_via_check":
/// ..., "rename_not_null": ...}`; each may be left out, `revisions_schema` is left out when it is the
/// default, `skip` when it is empty and the booleans when they are false.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    /// Which objects are managed (see [`filter`]).
    pub filter: Filter,
    /// Schema mode: manage only this schema's objects, not the schema itself, and print their names
    /// unqualified in `schema inspect` and `schema diff`; SQL the server prints (types, defaults,
    /// constraint definitions) stays schema-qualified (see [`inspect`]). `None` is database mode: every schema is
    /// managed and names are qualified. Plans that are executed ([`schema_plan_apply`]) are always
    /// qualified: an unqualified name means whatever the target's `search_path` makes it mean.
    pub schema: Option<String>,
    /// The schema holding the revisions table ([`revisions`], default `pgmig`). It and everything
    /// in it are never managed, whatever the filter says, as if always `--exclude
    /// schema:<revisions_schema>` (matched exactly, not as a glob): otherwise `schema apply`
    /// would drop the table that records the applied migrations.
    #[serde(skip_serializing_if = "is_default_revisions_schema", deserialize_with = "revisions_schema_name")]
    pub revisions_schema: String,
    /// The diff policy: kinds of change `schema diff`, `schema apply` and `migrate diff` never
    /// plan, by name (`"drop_table"`; an unknown name is an error). They are left out with the
    /// changes that depend on them and reported as skipped (see [`pgmig_plan::policy`]). Other
    /// commands plan from an empty database, where the policy does not apply.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skip: Vec<ChangeKind>,
    /// The index policy: plans create and drop indexes `CONCURRENTLY`, each such statement outside
    /// a transaction (see [`pgmig_plan`]'s `Indexes` and `Units`). Applies where `skip` does, and
    /// is left out of the JSON when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub concurrent_indexes: bool,
    /// `IF NOT EXISTS` on generated creates and `IF EXISTS` on generated drops where Postgres has
    /// them (see [`PlanOptions::if_exists`]). Applies where `skip` does, and is left out of the
    /// JSON when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub if_exists: bool,
    /// `CASCADE` on generated drops (see [`PlanOptions::cascade`]): Postgres also drops what
    /// depends on the object, objects pgmig does not manage included, without listing them. Applies
    /// where `skip` does, and is left out of the JSON when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cascade: bool,
    /// Add `CHECK` and `FOREIGN KEY` constraints to existing tables as `NOT VALID`, then
    /// `VALIDATE CONSTRAINT` once that is committed (see [`PlanOptions::not_valid_constraints`]). Applies where `skip`
    /// does, and is left out of the JSON when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub not_valid_constraints: bool,
    /// Set `NOT NULL` via a validated temporary check constraint (see
    /// [`PlanOptions::set_not_null_via_check`]). Applies where `skip` does, and is left out of
    /// the JSON when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub set_not_null_via_check: bool,
    /// `migrate diff` plans the renames of `NOT NULL` constraints (`rename_not_null`) too. It names
    /// them as the replay does, and a database that was upgraded to Postgres 18, or restored from a
    /// dump of an older server, has others: there such a rename fails. Only for databases that ran
    /// every migration on Postgres 18 or later. `schema diff` with a migration directory on either side
    /// and no database as `from` follows this too, so that it finds nothing after `migrate diff`.
    /// Commands that plan from a database read the names there and always plan them. Left out of the
    /// JSON when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rename_not_null: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            filter: Filter::default(),
            schema: None,
            revisions_schema: revisions::DEFAULT_SCHEMA.to_owned(),
            skip: Vec::new(),
            concurrent_indexes: false,
            if_exists: false,
            cascade: false,
            not_valid_constraints: false,
            set_not_null_via_check: false,
            rename_not_null: false,
        }
    }
}

fn revisions_schema_name<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    let s = String::deserialize(d)?;
    if s.is_empty() {
        return Err(serde::de::Error::custom("revisions_schema: expected a schema name, not an empty string"));
    }
    Ok(s)
}

fn is_default_revisions_schema(s: &str) -> bool {
    s == revisions::DEFAULT_SCHEMA
}

impl Options {
    /// Refuse options that cannot work: an empty `revisions_schema`, or schema mode on the
    /// revisions schema itself (which is never managed, so nothing would be).
    pub fn validate(&self) -> Result<()> {
        if self.revisions_schema.is_empty() {
            return Err(Error::Options("revisions_schema must be a schema name, not an empty string".into()));
        }
        if self.schema.as_deref() == Some(self.revisions_schema.as_str()) {
            let s = &self.revisions_schema;
            return Err(Error::Options(format!(
                "schema `{s}` is the revisions schema, which holds pgmig's revisions table and is never managed; \
                 pick another schema or move the revisions table with `revisions_schema` under [migrations]"
            )));
        }
        Ok(())
    }

    /// The part of `model` these options manage: the model without the revisions schema, then
    /// [`filter_model`], then [`scope_model`] in schema mode. Applied to both sides of a diff.
    pub fn managed(&self, model: &Model) -> Model {
        let m = filter_model(&without_schema(model, &self.revisions_schema), &self.filter);
        match &self.schema {
            Some(s) => scope_model(&m, s),
            None => m,
        }
    }

    /// How printed plans name objects under these options.
    pub fn plan_options(&self) -> PlanOptions {
        PlanOptions {
            unqualified_schema: self.schema.clone(),
            concurrent_indexes: self.concurrent_indexes,
            if_exists: self.if_exists,
            cascade: self.cascade,
            not_valid_constraints: self.not_valid_constraints,
            set_not_null_via_check: self.set_not_null_via_check,
            matview_no_data: false,
            server_version: None,
        }
    }

    /// How plans that are executed name objects: always qualified (see [`schema_plan_apply`]).
    pub fn qualified_plan_options(&self) -> PlanOptions {
        PlanOptions {
            concurrent_indexes: self.concurrent_indexes,
            if_exists: self.if_exists,
            cascade: self.cascade,
            not_valid_constraints: self.not_valid_constraints,
            set_not_null_via_check: self.set_not_null_via_check,
            matview_no_data: false,
            ..PlanOptions::default()
        }
    }

    /// The changes of `changes` to plan under [`Options::skip`], and those left out, statements
    /// printed as `names` says.
    pub fn apply_policy(&self, changes: &[Change], names: &PlanOptions) -> (Vec<Change>, Vec<Skipped>) {
        pgmig_plan::skip(changes, &self.skip.iter().copied().collect(), names)
    }

    /// The partitions that a plan of `changes` takes from their tables: those whose drop or detach is skipped stay.
    fn leaving_partitions(&self, changes: &[Change], names: &PlanOptions) -> BTreeSet<pgmig_model::QualName> {
        pgmig_diff::rows::leaving_partitions(&self.apply_policy(changes, names).0)
    }

    /// What a new database holds, as these options see it, on a server like that of `m`.
    fn empty_database(&self, m: &Model) -> Model {
        Model { names_not_null: m.names_not_null, ..self.managed(&Model::empty_database()) }
    }
}

/// The model of a source: SQL is executed in a fresh shadow database, then inspected.
pub fn load_model(source: &Source, shadow: &ShadowSpec) -> Result<Model> {
    open_model(source, shadow).map(|(model, _)| model)
}

/// A connection holding a source's schema: its shadow database, or the database itself.
enum Loaded {
    Shadow(Shadow),
    Database(Conn),
}

/// Which kind of [`Loaded`] a model was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadFrom {
    Shadow,
    Database,
}

impl Loaded {
    fn read_from(&self) -> ReadFrom {
        match self {
            Loaded::Shadow(_) => ReadFrom::Shadow,
            Loaded::Database(_) => ReadFrom::Database,
        }
    }

    fn conn(&mut self) -> &mut Conn {
        match self {
            Loaded::Shadow(sh) => sh.conn(),
            Loaded::Database(conn) => conn,
        }
    }
}

/// [`load_model`], keeping the connection open.
fn open_model(source: &Source, shadow: &ShadowSpec) -> Result<(Model, Loaded)> {
    Prepared::new(source)?.open(shadow)
}

/// A desired state read from disk, its directives checked, with nothing executed yet.
struct Desired {
    prepared: Prepared,
    /// The rename hints of its files (none for a source that is not SQL files).
    hints: Vec<hints::Hint>,
    /// The tables whose rows its files declare (none for a source that is not SQL files).
    declared: Vec<DeclaredData>,
}

impl Desired {
    fn read(source: &Source) -> Result<Desired> {
        let prepared = Prepared::new(source)?;
        Ok(Desired { hints: prepared.hints()?, declared: prepared.declared_data()?, prepared })
    }

    /// Execute it in a fresh shadow database (or connect to the database it is).
    fn open(self, shadow: &ShadowSpec) -> Result<Opened> {
        let Desired { prepared, hints, declared } = self;
        let (model, loaded) = prepared.open(shadow)?;
        Ok(Opened { model, loaded, hints, declared, prepared })
    }

    /// The current rows of the declared tables, from the database `conn` with model `current`.
    fn current_rows(&self, conn: &mut Conn, current: &Model) -> Result<CurrentRows> {
        reference_data::read_current(conn, current, &self.declared, self.hints.iter().map(|h| &h.rename))
    }
}

/// What [`Desired::open`] opened.
struct Opened {
    model: Model,
    loaded: Loaded,
    /// The rename hints of its files, checked before anything ran.
    hints: Vec<hints::Hint>,
    declared: Vec<DeclaredData>,
    /// The source as read, to execute again without reading it (or running its commands) again.
    prepared: Prepared,
}

/// Execute a split file's statements one at a time, so an error points at its statement in `path`,
/// calling `after` with the index of each one that ran.
fn exec_file_stepwise(
    conn: &mut Conn,
    path: &Path,
    file: &pgmig_sql::File,
    after: &mut dyn FnMut(&mut Conn, usize) -> Result<()>,
) -> Result<()> {
    for (index, stmt) in file.statements.iter().enumerate() {
        partition_names::run_in_shadow(conn, stmt).map_err(|source| Error::Load {
            path: path.to_owned(),
            pos: source.position.map_or(stmt.pos, |n| stmt.locate(n)),
            source,
        })?;
        after(conn, index)?;
    }
    Ok(())
}

/// The migration directory layout `migrate import` converts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportLayout {
    /// Up/down pairs: `<version>_<description>.up.sql` and `<version>_<description>.down.sql`.
    /// Each up file is renamed to `<version>_<description>.sql`; down files stay untouched.
    #[serde(rename = "golang-migrate")]
    GolangMigrate,
    /// Single-file migrations with an all-digit version prefix and a `_` or `-` separator
    /// (`1_init.sql`, `0001-add.sql`, `20240101_x.sql`), normalized to
    /// `<version>_<description>.sql`.
    #[serde(rename = "prefixed")]
    Prefixed,
}

impl ImportLayout {
    pub fn parse(s: &str) -> Option<ImportLayout> {
        match s {
            "golang-migrate" => Some(ImportLayout::GolangMigrate),
            "prefixed" => Some(ImportLayout::Prefixed),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ImportLayout::GolangMigrate => "golang-migrate",
            ImportLayout::Prefixed => "prefixed",
        }
    }
}

/// One migration renamed by [`migrate_import`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedMigration {
    /// The original `.up.sql` or `-`-separated path.
    pub from: PathBuf,
    /// The new `.sql` path.
    pub to: PathBuf,
    pub version: String,
    pub description: String,
}

/// What [`migrate_import`] did, or with `dry_run` would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateImport {
    pub dir: PathBuf,
    pub from: ImportLayout,
    pub dry_run: bool,
    /// The files renamed (or to rename), in version order.
    pub renamed: Vec<ImportedMigration>,
    /// The `.down.sql` files left untouched.
    pub down_files: Vec<PathBuf>,
    /// The sum file over the resulting migrations.
    pub sum_file: PathBuf,
    /// Whether `sum_file` was written; false on a dry run or when it already matched.
    pub sum_written: bool,
}

/// `migrate import`: convert the migration directory at `dir` from `layout` to pgmig's
/// `<version>_<description>.sql` files and `pgmig.sum`, in place. Nothing changes when a target
/// file exists, a file name is invalid, or two migrations share a version. With `dry_run`, only
/// report the renames and sum file that would be made.
pub fn migrate_import(dir: &Path, layout: ImportLayout, dry_run: bool) -> Result<MigrateImport> {
    remote::on_disk(dir, "migrate import")?;
    let imported = match layout {
        ImportLayout::GolangMigrate => pgmig_migrate::import::up_down(dir, dry_run)?,
        ImportLayout::Prefixed => pgmig_migrate::import::prefixed(dir, dry_run)?,
    };
    Ok(MigrateImport {
        dir: dir.to_owned(),
        from: layout,
        dry_run,
        renamed: imported
            .renamed
            .into_iter()
            .map(|r| ImportedMigration { from: r.from, to: r.to, version: r.version, description: r.description })
            .collect(),
        down_files: imported.down_files,
        sum_file: dir.join(SUM_FILE),
        sum_written: imported.sum_written,
    })
}

/// `migrate hash`: write the sum file of the migration directory at `dir`. Returns it, and whether
/// the file changed (it is left alone when it already matches).
pub fn migrate_hash(dir: &Path) -> Result<(SumFile, bool)> {
    remote::on_disk(dir, "migrate hash")?;
    // A missing directory is left for `open` to report.
    let _lock = if dir.is_dir() { lock_dir(dir)? } else { None };
    Ok(MigrationDir::open(dir)?.write_sum()?)
}

/// `migrate validate`: check the migration directory at `dir` against its sum file and, with a
/// shadow database, replay every migration into it in order, statement by statement, and compare each
/// checkpoint with the replay. A stale checkpoint is an error either way. Reports the first problem.
pub fn migrate_validate(dir: &Path, shadow: Option<&ShadowSpec>) -> Result<()> {
    let dir = open_migrations(dir)?;
    pgmig_migrate::validate(&dir)?;
    check_no_imports(&dir)?;
    checkpoint::check_fresh(&dir)?;
    if let Some(spec) = shadow {
        checkpoint::validate(&dir, spec)?;
    }
    Ok(())
}

/// The migration directory at `path`, checked against its sum file and for imports, ready to
/// replay. A directory with no migrations and no sum file has nothing to check.
fn open_checked(path: &Path) -> Result<MigrationDir> {
    let dir = open_migrations(path)?;
    if !dir.files().is_empty() || dir.read_sum()?.is_some() {
        pgmig_migrate::validate(&dir)?;
    }
    check_no_imports(&dir)?;
    Ok(dir)
}

/// Migrations embedded in the caller's binary, applied over a connection the caller built: the
/// library path for a service, which ships its migrations with `include_str!`/`include_bytes!`
/// and keeps its own TLS, CA and `sslmode` for the database it already talks to.
///
/// ```text
/// let mut migrator = Migrator::embedded(
///     [("20260101000000_create_users.sql", include_str!("migrations/20260101000000_create_users.sql"))],
///     Some(include_str!("migrations/pgmig.sum").as_bytes()),
///     Conn::from_client(client),
/// )?;
/// migrator.apply(&ApplyOptions::default())?;
/// let status = migrator.status(pgmig::revisions::DEFAULT_SCHEMA)?;
/// ```
///
/// The checks are a directory's: file names and duplicate versions when the `Migrator` is built, then
/// the sum file (`sum`, the embedded `pgmig.sum` bytes: required, as [`migrate_apply`] requires a
/// directory's), `-- pgmig:import` refused, and the history checks of [`migrate_apply`]. No
/// directory is read or written, and files are named as they were given (`1_a.sql`).
///
/// Everything here is synchronous. From async code, run the `Migrator` on a blocking thread (for
/// example `spawn_blocking` in tokio): move it and its connection into the blocking task, apply
/// and read the status there, and await only the task's result. Never block an async runtime
/// thread on it. The README's "Library for services" section shows the pattern with a service's
/// own `postgres::Config` and `rustls::ClientConfig` ([`Conn::connect_with_tls`]).
///
/// The connection is one session, and the advisory lock is per session: use a direct connection,
/// or one a pooler pins to a single server session. A transaction-mode pooler must not be used
/// (for example Neon's pooler: use its separate direct URL there), because each transaction could
/// run on another server connection and the lock would not exclude other runs. See
/// [`Conn::from_client`].
pub struct Migrator {
    dir: MigrationDir,
    conn: Conn,
}

impl Migrator {
    /// Embedded migrations from `(name, bytes)` pairs, in any order: each name is a migration file
    /// name (`<version>_<description>.sql`, the same names a directory holds), each bytes its
    /// contents, `&str` from `include_str!` or `&[u8]` from `include_bytes!` alike. `sum` is the
    /// embedded sum file's bytes (`Some(include_str!("pgmig.sum").as_bytes())`), or `None` for
    /// none embedded, which [`Migrator::apply`] then refuses as it refuses a directory without
    /// one. `conn` is the caller's session ([`Conn::from_client`]); no conninfo is parsed.
    ///
    /// A malformed sum file, a bad file name and two files with one version are refused here; a
    /// sum file that does not match the files is refused by [`Migrator::apply`] and reported by
    /// [`Migrator::status`], as a directory's is. Down files of the up/down pair layout
    /// (`<version>_<description>.down.sql`) are ignored, as [`pgmig_migrate::Dir::open`] ignores
    /// them: pass only the up files, or pairs; the sum file covers the up files under their names.
    pub fn embedded<N, B>(files: impl IntoIterator<Item = (N, B)>, sum: Option<&[u8]>, conn: Conn) -> Result<Migrator>
    where
        N: AsRef<str>,
        B: AsRef<[u8]>,
    {
        let parsed = embedded_files(files)?;
        let sum = match sum {
            Some(bytes) => Some(parse_sum(bytes, Path::new(SUM_FILE))?),
            None => None,
        };
        Ok(Migrator { dir: MigrationDir::embedded(parsed, sum)?, conn })
    }

    /// Apply the pending embedded migrations on the caller's session: [`migrate_apply`] without a
    /// directory or a conninfo, lock included (see the type docs on the session).
    pub fn apply(&mut self, opts: &ApplyOptions) -> Result<MigrateApplyReport> {
        migrate_apply::apply_with_conn(&mut self.conn, &self.dir, opts)
    }

    /// The embedded migrations against the history in the caller's database: [`migrate_status`]
    /// without a directory or a conninfo. Only reads; takes no lock.
    pub fn status(&mut self, revisions_schema: &str) -> Result<MigrateStatus> {
        migrate_status::status_with_conn(&mut self.conn, &self.dir, revisions_schema).map(|(status, _)| status)
    }

    /// Fix the history by hand, running nothing: [`migrate_set`] without a directory or a
    /// conninfo, over the caller's session and under the same advisory lock. The history becomes
    /// exactly the embedded files up to and including `version` (an exact version or file name;
    /// `0` clears it). The embedded files must match their sum file, as for [`Migrator::apply`].
    ///
    /// - `SetOptions { force: true, .. }` with a later file's version records a row that did not
    ///   complete (a failure, a statement left in flight) as complete, once the caller has checked
    ///   and finished it by hand;
    /// - `set` to an earlier version is how a service steps its history back after undoing a
    ///   migration by hand (`down`): the later rows are deleted, which needs `force` for rows that
    ///   record a complete migration, and `apply` then runs those files again. [`Migrator::down`]
    ///   computes that undoing instead.
    pub fn set(&mut self, version: &str, opts: &SetOptions) -> Result<MigrateSet> {
        migrate_status::set_on_conn(&mut self.conn, &self.dir, version, opts)
    }

    /// Undo the newest embedded migrations with SQL computed from the database: [`migrate_down`]
    /// without a directory or a conninfo, over the caller's session. `shadow` replays the embedded
    /// files; `opts` says which objects are managed. A down that is refused (irreversible steps,
    /// data it would destroy, a database that is not as the history says) is
    /// [`Error::DownBlocked`]; `DownOptions { dry_run: true, .. }` reports instead of refusing.
    pub fn down(&mut self, shadow: &ShadowSpec, opts: &Options, down: &DownOptions) -> Result<MigrateDown> {
        migrate_down::down_on_conn(&mut self.conn, &self.dir, shadow, opts, down)
    }

    /// The caller's connection back, as it was given ([`Conn::into_client`] for the client itself).
    pub fn into_conn(self) -> Conn {
        self.conn
    }
}

/// The files of embedded migrations, as [`Migrator::embedded`] reads them: down files of the up/down
/// pair layout skipped, every other name checked.
fn embedded_files<N, B>(files: impl IntoIterator<Item = (N, B)>) -> Result<Vec<pgmig_migrate::File>>
where
    N: AsRef<str>,
    B: AsRef<[u8]>,
{
    let mut parsed = Vec::new();
    for (name, bytes) in files {
        let name = name.as_ref();
        if pgmig_migrate::is_down_file(name) {
            continue;
        }
        let file = pgmig_migrate::File::new(name, bytes.as_ref())
            .map_err(|reason| pgmig_migrate::Error::Name { path: PathBuf::from(name), reason })?;
        parsed.push(file);
    }
    Ok(parsed)
}

/// The sum file (`pgmig.sum`) of embedded migrations, computed from memory: what `migrate hash`
/// writes for a directory holding these files. A service generates its embedded sum with this, or
/// checks in a test that the one it embeds is current (`embedded_sum(FILES)?.render()` equals the
/// `pgmig.sum` it ships). `files` are `(name, bytes)` pairs as for [`Migrator::embedded`]; the
/// same name and duplicate-version checks apply.
pub fn embedded_sum<N, B>(files: impl IntoIterator<Item = (N, B)>) -> Result<SumFile>
where
    N: AsRef<str>,
    B: AsRef<[u8]>,
{
    Ok(MigrationDir::embedded(embedded_files(files)?, None)?.sum())
}

/// Parse embedded sum-file `bytes` as [`MigrationDir::read_sum`] reports a bad one on disk: not
/// UTF-8, or malformed, named `path`.
fn parse_sum(bytes: &[u8], path: &Path) -> Result<SumFile> {
    let path = path.to_owned();
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::Checksum(pgmig_migrate::ValidateError::Malformed { path: path.clone(), line: 1, reason: "not UTF-8" }))?;
    SumFile::parse(text).map_err(|e| Error::Checksum(pgmig_migrate::ValidateError::Malformed { path, line: e.line, reason: e.reason }))
}

/// A migration file written by [`migrate_diff`] or [`migrate_new`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewMigration {
    /// The file's path: the directory joined with `<version>_<description>.sql`.
    pub path: PathBuf,
    pub version: String,
}

/// What [`migrate_diff`] found and wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateDiff {
    /// The files written, in version order: one, or one per unit of a plan with non-transactional
    /// statements ([`Plan::units`]); none when there were no changes (or the edit left no
    /// statement).
    pub written: Vec<NewMigration>,
    /// The changes from the replayed directory to the desired state that the plan makes.
    pub changes: Vec<Change>,
    /// The changes the policy ([`Options::skip`]) left out of the plan.
    pub skipped: Vec<Skipped>,
    /// Rename hints to consider: drops and adds that look like renames.
    pub hints: Vec<Suggestion>,
    /// `-- pgmig:rename` hints of the desired state that did not apply.
    pub unused_hints: Vec<UnusedHint>,
    /// Orders the desired state asks of tables that Postgres cannot reorder (not planned).
    pub warnings: Vec<ColumnOrderWarning>,
    /// Views planned as changed because they could not be compared ([`same_views`]).
    pub uncompared_views: Vec<UncomparedView>,
    /// Identities replaced by a sequence that does not go on from their position ([`SequenceWarning`]).
    pub sequence_warnings: Vec<SequenceWarning>,
    /// The plan from the replayed directory to the desired state.
    pub plan: Plan,
    /// The file's contents: [`Plan::to_sql`], or what the editor saved. For several files, the plan
    /// as one script ([`Plan::to_sql`]); the files hold its units.
    pub sql: String,
    /// Whether the plan was edited ([`migrate_diff_edited`]).
    pub edited: bool,
}

/// The label errors give the text an editor saved for [`migrate_diff_edited`].
pub const EDITED_MIGRATION: &str = "edited migration";

/// `migrate diff`: the next migration of the directory at `dir`. The directory is checked against
/// its sum file (it may be missing or empty: nothing to check) and replayed in a fresh shadow
/// database, `to` is loaded in another, and the plan between them, for the objects `opts` manages,
/// is written as `<version>_<name>.sql` ([`Plan::to_sql`], commit points included) and the sum
/// file rehashed. With no changes nothing is written.
///
/// A plan with statements that cannot run in a transaction ([`Plan::non_transactional`], from
/// [`Options::concurrent_indexes`], or a `VALIDATE CONSTRAINT` from
/// [`Options::not_valid_constraints`] and [`Options::set_not_null_via_check`]) is written as one file per unit ([`Plan::units`]) with
/// consecutive versions, named `<name>.sql`, `<name>_2.sql`, ...: a transactional unit as it is,
/// a non-transactional statement after `-- pgmig:txmode none`. All are written under one lock and
/// hashed together. Such a plan cannot be edited ([`migrate_diff_edited`] refuses it): the
/// editor's text would have to be split again. Changes the policy skips
/// ([`Options::skip`]) are not in the file; with only those, nothing is written.
///
/// The file will be executed, so its names are schema-qualified in schema mode too (see
/// [`schema_plan_apply`]). The version is the UTC time, or one more than the newest file's when
/// that is not greater ([`pgmig_migrate::next_version`]); `name` is sanitized to `[a-z0-9_]`.
pub fn migrate_diff(dir: &Path, name: &str, to: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<MigrateDiff> {
    migrate_diff_at(dir, name, to, shadow, opts, None, false, SystemTime::now())
}

/// [`migrate_diff`], opening the plan in `editor` ([`edit_sql`]) before it is written: the file
/// holds exactly what the editor saved, once it splits and its directives are well placed (as
/// `migrate apply` reads them; errors name [`EDITED_MIGRATION`]). Text without a statement writes
/// nothing; so does an editor that fails. With no changes the editor is not run.
pub fn migrate_diff_edited(
    dir: &Path,
    name: &str,
    to: &Source,
    shadow: &ShadowSpec,
    opts: &Options,
    editor: &[String],
) -> Result<MigrateDiff> {
    migrate_diff_at(dir, name, to, shadow, opts, Some(editor), false, SystemTime::now())
}

/// [`migrate_diff`] ([`migrate_diff_edited`] with an `editor`), and with `verify`, `--verify`:
/// before the file is written, what it holds is applied in a fresh shadow database to the directory
/// replayed again ([`Current::Migrations`]) and checked to make the desired state but for the changes the policy skips (the plan
/// with [`verify_plan`]; an edited file with [`verify_migration_sql`], as `migrate apply` runs it).
/// On failure nothing is written.
pub fn migrate_diff_with(
    dir: &Path,
    name: &str,
    to: &Source,
    shadow: &ShadowSpec,
    opts: &Options,
    editor: Option<&[String]>,
    verify: bool,
) -> Result<MigrateDiff> {
    migrate_diff_at(dir, name, to, shadow, opts, editor, verify, SystemTime::now())
}

#[allow(clippy::too_many_arguments)]
fn migrate_diff_at(
    dir: &Path,
    name: &str,
    to: &Source,
    shadow: &ShadowSpec,
    opts: &Options,
    editor: Option<&[String]>,
    verify: bool,
    now: SystemTime,
) -> Result<MigrateDiff> {
    remote::on_disk(dir, "migrate diff")?;
    opts.validate()?;
    let description = description(name)?;
    if editor.is_some_and(<[String]>::is_empty) {
        return Err(Error::Options("no editor: set VISUAL or EDITOR".into()));
    }
    // A directory that does not exist yet is an empty one; it is created when a file is written.
    let (lock, existing) = open_locked(dir)?;
    let to = Desired::read(to)?;
    // The replay's shadow is wiped (dropped) before `to`'s opens: a real Postgres shadow must start
    // empty. Verification starts from a fork of the replayed state so it does not replay it again.
    let (current, a, rows, version, verify_shadow) = {
        let mut sh = replay_or_empty(existing.as_ref(), shadow)?;
        let full = inspect(sh.conn())?;
        // `current` keeps the names, for the copy that hints are tried on.
        let mut a = opts.managed(&full);
        let current = clean::with_needs(&full, &a);
        a.names_not_null &= opts.rename_not_null;
        let rows = to.current_rows(sh.conn(), &full)?;
        let version = if *shadow == ShadowSpec::Pgmem { None } else { server_version(sh.conn())? };
        let verify_shadow = if verify { Some(sh.fork()?) } else { None };
        (current, a, rows, version, verify_shadow)
    };
    let Opened { model: full, mut loaded, hints, declared, prepared } = to.open(shadow)?;
    let wanted = reference_data::read_wanted(loaded.conn(), &full, &declared, opts)?;
    let b = opts.managed(&full);
    let names = PlanOptions { server_version: version, ..opts.qualified_plan_options() };
    let desired = hints::Desired { source: &prepared, full: &full, shadow, opts };
    let mut found = hints::diff_hinted(&current, a, &b, loaded, &desired, &hints)?;
    let mut rows = reference_data::changes(&wanted, rows, &found.changes, &full, &opts.leaving_partitions(&found.changes, &names))?;
    found.changes.append(&mut rows.changes);
    let renames: Vec<Rename> = hints.into_iter().map(|h| h.rename).collect();
    let (changes, skipped) = opts.apply_policy(&found.changes, &names);
    rows.check_held(&changes)?;
    let sequence_warnings = sequence_warnings(&changes);
    let plan = plan_with(&changes, &names)?;
    if editor.is_some() && !plan.non_transactional.is_empty() {
        return Err(Error::Options(
            "--edit cannot be combined with concurrent_indexes, not_valid_constraints or set_not_null_via_check \
             when the plan has statements outside a transaction: \
             they are written as files of their own, and an edited script cannot be split again; \
             edit the migration files afterwards, or run without --edit"
                .into(),
        ));
    }
    let mut sql = plan.to_sql();
    let mut statements = plan.statements.len();
    let edited = editor.is_some() && !plan.is_empty();
    if let (Some(editor), true) = (editor, edited) {
        sql = edit_sql(&sql, editor)?;
        statements = edit::check_migration_sql(&sql, EDITED_MIGRATION)?;
    }
    // Verification runs on the fork of the replay made above, which holds what the files made,
    // unmodelled objects included, without replaying the directory again.
    if verify && statements > 0 {
        let sh = verify_shadow.expect("forked when verify is set");
        if edited {
            verify::verify_migration_sql_on_loaded(sh, &sql, EDITED_MIGRATION, &found.desired, &renames, shadow, opts)?;
        } else {
            verify::verify_plan_on_loaded(sh, &plan, &found.desired, &renames, shadow, opts)?;
        }
    }
    let written =
        if statements == 0 { Vec::new() } else { write_migrations(dir, lock, existing, migration_files(&plan, &description, &sql), now)? };
    Ok(MigrateDiff {
        written,
        changes,
        skipped,
        hints: found.suggestions,
        unused_hints: found.unused,
        warnings: found.warnings,
        uncompared_views: found.uncompared,
        sequence_warnings,
        plan,
        sql,
        edited,
    })
}

/// The files [`migrate_diff`] writes for `plan`, each a description and its contents: `sql` as one
/// file, or when the plan has statements outside a transaction one file per unit.
fn migration_files(plan: &Plan, description: &str, sql: &str) -> Vec<(String, String)> {
    if plan.non_transactional.is_empty() {
        return vec![(description.to_owned(), sql.to_owned())];
    }
    plan.units()
        .iter()
        .enumerate()
        .map(|(i, unit)| {
            let name = if i == 0 { description.to_owned() } else { format!("{description}_{}", i + 1) };
            let mut text = plan.unit_sql(unit);
            if !unit.transactional {
                let validates = pgmig_plan::validates_constraint(&plan.statements[unit.statements.start]);
                let header = if validates { VALIDATE_FILE_HEADER } else { NO_TRANSACTION_FILE_HEADER };
                text = format!("{header}{text}");
            }
            (name, text)
        })
        .collect()
}

/// Starts a migration file that holds one statement Postgres refuses inside a transaction.
const NO_TRANSACTION_FILE_HEADER: &str =
    "-- pgmig:txmode none\n-- Runs outside a transaction: Postgres refuses this statement inside one.\n";

/// Starts a migration file that holds one `VALIDATE CONSTRAINT`.
const VALIDATE_FILE_HEADER: &str =
    "-- pgmig:txmode none\n-- Runs outside a transaction: the scan must not hold the lock that added the constraint.\n";

/// `migrate new`: write an empty migration `<version>_<name>.sql` to the directory at `dir` (created
/// when missing) and rehash the sum file. The directory is checked against its sum file first.
pub fn migrate_new(dir: &Path, name: &str) -> Result<NewMigration> {
    migrate_new_at(dir, name, SystemTime::now())
}

fn migrate_new_at(dir: &Path, name: &str, now: SystemTime) -> Result<NewMigration> {
    remote::on_disk(dir, "migrate new")?;
    let description = description(name)?;
    // Nothing is planned from the directory's contents, so it is created first and read under the
    // lock: concurrent runs into a new directory all succeed.
    std::fs::create_dir_all(dir).map_err(|source| Error::Io { path: dir.to_owned(), source })?;
    let (lock, existing) = open_locked(dir)?;
    write_migration(dir, lock, existing, &description, String::new(), now)
}

fn description(name: &str) -> Result<String> {
    pgmig_migrate::sanitize_description(name).ok_or_else(|| Error::MigrationDescription { name: name.to_owned() })
}

/// Lock the directory `dir`, which must exist. `None` when the lock file cannot be created because
/// the directory is read-only: commands that only read go on without it, and one that writes locks
/// it again then ([`write_migration`]), where a failure is the real error.
fn lock_dir(dir: &Path) -> Result<Option<pgmig_migrate::DirLock>> {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    match pgmig_migrate::DirLock::acquire(dir) {
        Ok(l) => Ok(Some(l)),
        Err(pgmig_migrate::Error::Io { source, .. }) if matches!(source.kind(), PermissionDenied | ReadOnlyFilesystem) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Lock the migration directory `dir` (when it can be locked, see [`lock_dir`]) and open it
/// checked. A directory that does not exist yet is an empty one, left uncreated and unlocked until
/// a file is written ([`write_migration`] then locks it and reads it again).
fn open_locked(dir: &Path) -> Result<(Option<pgmig_migrate::DirLock>, Option<MigrationDir>)> {
    if !dir.exists() {
        return Ok((None, None));
    }
    let lock = lock_dir(dir)?;
    Ok((lock, Some(open_checked(dir)?)))
}

/// Write the next migration after the checked files of `existing`, then the sum file for those
/// files and the new one only: a file that appeared in the meantime is left unhashed, so the
/// next check reports it instead of hashing it unseen. `lock` is the lock `existing` was read
/// under (`None` for a missing directory). Without one the directory is created if needed, locked
/// and read again here, and the write is refused with [`Error::MigrationDirChanged`] when it holds
/// anything other than `existing` (`None` is an empty directory): the caller planned against
/// something else. The lock is held until the sum file is written, so concurrent runs get distinct
/// versions.
fn write_migration(
    path: &Path,
    lock: Option<pgmig_migrate::DirLock>,
    existing: Option<MigrationDir>,
    description: &str,
    sql: String,
    now: SystemTime,
) -> Result<NewMigration> {
    let mut written = write_migrations(path, lock, existing, vec![(description.to_owned(), sql)], now)?;
    Ok(written.remove(0))
}

/// [`write_migration`] for several files, each a description and its contents: written in order
/// with consecutive versions, all under the one lock and hashed into the sum file together. When a
/// write fails the files this call already wrote are removed again, so the directory is as it was.
fn write_migrations(
    path: &Path,
    lock: Option<pgmig_migrate::DirLock>,
    existing: Option<MigrationDir>,
    items: Vec<(String, String)>,
    now: SystemTime,
) -> Result<Vec<NewMigration>> {
    let (_lock, existing) = match lock {
        Some(l) => (l, existing),
        None => {
            std::fs::create_dir_all(path).map_err(|source| Error::Io { path: path.to_owned(), source })?;
            let lock = pgmig_migrate::DirLock::acquire(path)?;
            let fresh = open_checked(path)?;
            let planned = existing.as_ref().map(|d| d.all_files()).unwrap_or_default();
            if fresh.all_files() != planned {
                return Err(Error::MigrationDirChanged { path: path.to_owned() });
            }
            (lock, existing)
        }
    };
    let mut all: Vec<_> = existing.iter().flat_map(|d| d.all_files()).cloned().collect();
    let mut written: Vec<NewMigration> = Vec::new();
    for (description, sql) in items {
        let version = pgmig_migrate::next_version(all.last().map(|f| f.version.as_str()), now);
        let name = format!("{version}_{description}.sql");
        let file = path.join(&name);
        let result = if all.iter().any(|f| pgmig_migrate::compare_versions(&f.version, &version).is_eq()) {
            Err(pgmig_migrate::Error::Exists { path: file.clone() })
        } else {
            pgmig_migrate::write_new(&file, sql.as_bytes())
        };
        if let Err(e) = result {
            remove_files(&written);
            return Err(e.into());
        }
        written.push(NewMigration { path: file.clone(), version });
        match pgmig_migrate::File::new(&name, sql) {
            Ok(new) => all.push(new),
            Err(reason) => {
                remove_files(&written);
                return Err(pgmig_migrate::Error::Name { path: file, reason }.into());
            }
        }
    }
    if let Err(e) = MigrationDir::from_files(path, all).and_then(|d| d.write_sum()) {
        remove_files(&written);
        return Err(e.into());
    }
    Ok(written)
}

/// Remove files this process just created, ignoring errors: the caller is reporting a worse one.
fn remove_files(files: &[NewMigration]) {
    for f in files {
        let _ = std::fs::remove_file(&f.path);
    }
}

/// The file of `dir` whose name (a path is reduced to its last component) or version is exactly
/// `key`: unlike [`MigrationDir::find`], never a prefix, for commands that change history.
pub(crate) fn exact_file<'a>(dir: &'a MigrationDir, key: &str) -> Result<&'a pgmig_migrate::File> {
    let name = Path::new(key).file_name().and_then(|n| n.to_str()).unwrap_or(key);
    let digits = !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit());
    dir.files()
        .iter()
        .find(|f| f.name == name || (digits && pgmig_migrate::compare_versions(&f.version, key).is_eq()))
        .ok_or_else(|| Error::Migrate(pgmig_migrate::Error::NotFound { dir: dir.path.clone(), key: key.to_owned() }))
}

/// `migrate baseline`: write the schema of the live database at `target` (the objects `opts`
/// manages, never the revisions schema) as the first migration `<version>_<name>.sql` of the
/// directory at `dir` (created when missing), and rehash. It is `schema inspect` of the database,
/// schema-qualified because it will be executed; in schema mode the schema itself is not in it.
///
/// A directory that already holds migrations is refused: a fresh database replays every file in
/// order, so a file recreating the whole schema after them would fail. Mark the file applied on
/// the database it came from with `migrate apply --baseline <version>`.
pub fn migrate_baseline(dir: &Path, name: &str, target: &str, opts: &Options) -> Result<NewMigration> {
    migrate_baseline_at(dir, name, target, opts, SystemTime::now())
}

fn migrate_baseline_at(dir: &Path, name: &str, target: &str, opts: &Options, now: SystemTime) -> Result<NewMigration> {
    remote::on_disk(dir, "migrate baseline")?;
    opts.validate()?;
    let description = description(name)?;
    let (lock, existing) = open_locked(dir)?;
    if let Some(d) = existing.as_ref().filter(|d| !d.files().is_empty()) {
        return Err(Error::Options(format!(
            "{} already holds {} migration(s); a baseline must be the directory's first file (a fresh database replays every file in order)",
            d.path.display(),
            d.files().len()
        )));
    }
    let mut conn = Conn::connect(target)?;
    let model = opts.managed(&inspect(&mut conn)?);
    drop(conn);
    let mut changes = diff(&opts.managed(&Model::empty_database()), &model);
    // The file does not run on this database, so a later migration finds the names that are here.
    if model.names_not_null {
        partition_names::name_new(&model, &mut changes, partition_names::Write::Needed);
    }
    let plan = plan_with(&changes, &PlanOptions::default())?;
    write_migration(dir, lock, existing, &description, plan.to_sql(), now)
}

/// Reject any `-- pgmig:import` in a migration, file-level or on a statement: migrations are
/// self-contained. A file that is not UTF-8 or does not split is left to the replay to report.
pub(crate) fn check_no_imports(dir: &MigrationDir) -> Result<()> {
    for f in dir.files() {
        let Ok(text) = std::str::from_utf8(&f.bytes) else { continue };
        let Ok(file) = pgmig_sql::split(text) else { continue };
        let all = file.directives.iter().chain(file.statements.iter().flat_map(|s| &s.directives));
        if let Some(d) = all.filter(|d| d.name == "import").min_by_key(|d| d.pos) {
            return Err(Error::MigrationImport { path: dir.path.join(&f.name), pos: d.pos });
        }
    }
    Ok(())
}

/// Execute every migration of `dir` in order in a fresh shadow database, each file as `migrate apply`
/// runs it ([`migrate_apply::run_file`]).
fn replay(dir: &MigrationDir, shadow: &ShadowSpec) -> Result<Shadow> {
    let mut sh = shadow.open()?;
    replay_into(sh.conn(), dir)?;
    Ok(sh)
}

/// [`replay`] in a shadow database that is already open.
fn replay_into(conn: &mut Conn, dir: &MigrationDir) -> Result<()> {
    replay_stepwise(conn, dir, &mut |_, _, _, _| Ok(()))
}

/// [`replay_into`], calling `after` after each statement ([`migrate_apply::run_file_stepwise`]).
fn replay_stepwise(conn: &mut Conn, dir: &MigrationDir, after: &mut source::AfterStatement<'_>) -> Result<()> {
    for f in dir.files() {
        let (path, file) = (dir.path.join(&f.name), split_migration(dir, f)?);
        migrate_apply::run_file_stepwise(conn, &path, &file, &mut |conn, index| after(conn, &path, &file, index))?;
    }
    Ok(())
}

/// A migration file of `dir`, split into statements, without its assertions.
fn split_migration(dir: &MigrationDir, f: &pgmig_migrate::File) -> Result<pgmig_sql::File> {
    let path = dir.path.join(&f.name);
    let text = std::str::from_utf8(&f.bytes)
        .map_err(|e| Error::Io { path: path.clone(), source: std::io::Error::new(std::io::ErrorKind::InvalidData, e) })?;
    // Assertions (`-- pgmig:assert`) are not statements and the shadow has no data to check them
    // against: the replay leaves them out.
    migrate_apply::split_migration_text(&path, text).map(|(file, _)| file)
}

/// [`replay`] of `dir`, or a fresh shadow database for a directory that does not exist yet.
fn replay_or_empty(dir: Option<&MigrationDir>, shadow: &ShadowSpec) -> Result<Shadow> {
    match dir {
        Some(d) => replay(d, shadow),
        None => shadow.open(),
    }
}

/// `schema validate`: load SQL files (or any source but a database) into the shadow database and report the first error.
/// A database source has nothing to load and is rejected.
pub fn schema_validate(source: &Source, shadow: &ShadowSpec) -> Result<()> {
    if let Source::Database(_) = source {
        return Err(Error::NotSql);
    }
    let desired = Desired::read(source)?;
    if desired.declared.is_empty() {
        return desired.prepared.load(shadow).map(drop);
    }
    // Declared rows are checked as a diff with an empty database would.
    let Opened { model, mut loaded, declared, .. } = desired.open(shadow)?;
    let wanted = reference_data::read_wanted(loaded.conn(), &model, &declared, &Options::default())?;
    reference_data::changes(&wanted, CurrentRows::default(), &[], &model, &BTreeSet::new()).map(drop)
}

/// One statement of a source that ran in the shadow database (see [`schema_steps`]).
pub struct SchemaStep<'a> {
    /// The SQL or migration file the statement is in.
    pub path: &'a Path,
    /// The file, split into statements.
    pub file: &'a pgmig_sql::File,
    /// Which of the file's statements ran.
    pub index: usize,
    /// The objects there are after it (see `pgmig_inspect::object_names`).
    pub objects: Vec<pgmig_model::Object>,
}

/// Load a source into the shadow database, calling `step` after each statement with the objects
/// there are, and return the model it ends with: what `schema lint` reads to judge a schema and say
/// which statement created an object. Migrations run as `migrate apply` runs them, in their
/// transactions. A database source has no statements and is rejected.
pub fn schema_steps(source: &Source, shadow: &ShadowSpec, step: &mut dyn FnMut(SchemaStep<'_>)) -> Result<Model> {
    if let Source::Database(_) = source {
        return Err(Error::NotSql);
    }
    let prepared = Prepared::new(source)?;
    prepared.hints()?;
    let mut objects = Vec::new();
    let mut loaded = prepared.load_stepwise(shadow, &mut |conn, path, file, index| {
        // These create nothing, and a query after them would make Postgres refuse a
        // `SET TRANSACTION` that follows in the same transaction.
        let tokens = pgmig_sql::tokens(&file.statements[index].sql);
        if !tokens.first().is_some_and(|t| ["BEGIN", "START", "SET", "LOCK"].iter().any(|w| t == w)) {
            objects = pgmig_inspect::object_names(conn)?;
        }
        step(SchemaStep { path, file, index, objects: objects.clone() });
        Ok(())
    })?;
    Ok(inspect(loaded.conn())?)
}

/// `schema diff`: the plan that turns `from` into `to`, for the objects `opts` manages, without the
/// changes its policy skips ([`Options::skip`]).
pub fn schema_diff(from: &Source, to: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<Plan> {
    diff_sources(from, to, shadow, opts, &opts.plan_options()).map(|d| d.plan)
}

/// What [`diff_sources`] found.
struct Diffed {
    /// The changes the plan makes.
    changes: Vec<Change>,
    /// The changes the policy left out.
    skipped: Vec<Skipped>,
    plan: Plan,
    /// What `--verify` copies ([`Current::Model`]): `from`'s managed objects and what they need
    /// ([`clean::with_needs`]).
    current: Model,
    /// `to`'s model, unmanaged objects included: what `--verify` checks the result against.
    to_full: Model,
    /// The fingerprint of `from`'s managed objects, as inspected for this diff.
    from_fingerprint: String,
    /// The fingerprint of `to`, with the views `from` already has as `from`'s server prints them
    /// ([`same_views`]).
    to_fingerprint: String,
    /// The rename hints of `to`'s files (`--verify` looks for those a skipped rename leaves).
    renames: Vec<Rename>,
    /// Hints to consider: drops and adds that look like renames.
    suggestions: Vec<Suggestion>,
    /// Hints that did not apply.
    unused_hints: Vec<UnusedHint>,
    /// Tables whose desired column order differs (not planned; Postgres cannot reorder columns).
    warnings: Vec<ColumnOrderWarning>,
    /// Views planned as changed because they could not be compared.
    uncompared_views: Vec<UncomparedView>,
    /// Identities the plan replaces with a sequence that does not go on from their position.
    sequence_warnings: Vec<SequenceWarning>,
    /// The `NOT NULL` constraints whose name the plan leaves to the next one ([`with_reachable_names`]).
    unnamed_not_null: Vec<UnnamedNotNull>,
}

/// The changes that turn `from` into `to` for the objects `opts` manages, under its policy, and
/// their plan, naming them as `names` says.
fn diff_sources(from: &Source, to: &Source, shadow: &ShadowSpec, opts: &Options, names: &PlanOptions) -> Result<Diffed> {
    opts.validate()?;
    let (from_state, opened) = open_both(from, to, shadow)?;
    // As `migrate diff` does: the directory would never match its desired state after a rename.
    let replayed = !matches!(from, Source::Database(_)) && (from.replays_migrations() || to.replays_migrations());
    diff_opened(from_state, !replayed || opts.rename_not_null, opened, shadow, opts, names)
}

/// What a diff reads of the state it starts from.
struct Start {
    model: Model,
    /// Its rows of the tables the desired state declares.
    rows: CurrentRows,
    /// The Postgres version the plan is for ([`PlanOptions::server_version`]).
    version: Option<u32>,
}

/// The major version of the server `conn` is on; `None` for one that does not say it as Postgres does.
pub(crate) fn server_version(conn: &mut Conn) -> Result<Option<u32>> {
    let rows = conn.query("SHOW server_version_num")?;
    let number: Option<u32> = rows.first().and_then(|r| r.first()).and_then(|v| v.as_deref()).and_then(|v| v.parse().ok());
    Ok(number.map(|n| n / 10000))
}

/// The version a plan that starts from `loaded` is for: the database's own, or a Postgres shadow's, which is
/// to be one of the target's version. The embedded shadow says nothing about the target.
fn planned_version(loaded: &mut Loaded, shadow: &ShadowSpec) -> Result<Option<u32>> {
    match (loaded.read_from(), shadow) {
        (ReadFrom::Shadow, ShadowSpec::Pgmem) => Ok(None),
        _ => server_version(loaded.conn()),
    }
}

/// `from` read, with its rows of the tables `to` declares, and `to` opened. Two embedded shadows are two
/// databases, so they are loaded at the same time. When both sources fail, the error is `from`'s.
fn open_both(from: &Source, to: &Source, shadow: &ShadowSpec) -> Result<(Start, Opened)> {
    let embedded = matches!(shadow, ShadowSpec::Pgmem);
    let one_by_one = !embedded || matches!(from, Source::Database(_)) || matches!(to, Source::Database(_));
    // Read one after the other: a source can be a command.
    let from = Prepared::new(from)?;
    let to = Desired::read(to);
    if one_by_one {
        // `from`'s shadow is wiped before `to`'s opens: a real Postgres shadow must start empty.
        let (from, to) = {
            let (model, mut loaded) = from.open(shadow)?;
            let to = to?;
            let rows = to.current_rows(loaded.conn(), &model)?;
            (Start { model, rows, version: planned_version(&mut loaded, shadow)? }, to)
        };
        return Ok((from, to.open(shadow)?));
    }
    std::thread::scope(|s| {
        let from = s.spawn(|| from.open(shadow));
        let to = to.and_then(|to| to.open(shadow));
        let (model, mut loaded) = from.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        let to = to?;
        let rows = reference_data::read_current(loaded.conn(), &model, &to.declared, to.hints.iter().map(|h| &h.rename))?;
        Ok((Start { model, rows, version: planned_version(&mut loaded, shadow)? }, to))
    })
}

/// [`diff_sources`] from the database on the caller's connection, which is only read.
fn diff_from_conn(conn: &mut Conn, to: &Source, shadow: &ShadowSpec, opts: &Options, names: &PlanOptions) -> Result<Diffed> {
    opts.validate()?;
    let to = Desired::read(to)?;
    let model = inspect(conn)?;
    let rows = to.current_rows(conn, &model)?;
    let from = Start { model, rows, version: server_version(conn)? };
    diff_opened(from, true, to.open(shadow)?, shadow, opts, names)
}

/// [`diff_sources`] with `from` already read, and `to` open. The names of `NOT NULL` constraints are compared
/// with `compare_names`.
fn diff_opened(from: Start, compare_names: bool, to: Opened, shadow: &ShadowSpec, opts: &Options, names: &PlanOptions) -> Result<Diffed> {
    let Start { model: from_model, rows, version } = from;
    let names = &PlanOptions { server_version: version, ..names.clone() };
    let current = without_schema(&from_model, &opts.revisions_schema);
    let mut a = opts.managed(&current);
    let current = clean::with_needs(&current, &a);
    a.names_not_null &= compare_names;
    let Opened { model: full, mut loaded, hints, declared, prepared } = to;
    let wanted = reference_data::read_wanted(loaded.conn(), &full, &declared, opts)?;
    let b = opts.managed(&full);
    let from_fingerprint = pgmig_model::fingerprint(&a);
    let desired = hints::Desired { source: &prepared, full: &full, shadow, opts };
    let mut found = hints::diff_hinted(&current, a, &b, loaded, &desired, &hints)?;
    let mut rows = reference_data::changes(&wanted, rows, &found.changes, &full, &opts.leaving_partitions(&found.changes, names))?;
    found.changes.append(&mut rows.changes);
    let (changes, skipped) = opts.apply_policy(&found.changes, names);
    rows.check_held(&changes)?;
    let sequence_warnings = sequence_warnings(&changes);
    let plan = plan_with(&changes, names)?;
    let renames = hints.into_iter().map(|h| h.rename).collect();
    let unnamed_not_null = saved_plan::unnamed_not_null(&current, &found.to);
    Ok(Diffed {
        changes,
        skipped,
        plan,
        current,
        to_full: found.desired,
        from_fingerprint,
        to_fingerprint: pgmig_model::fingerprint(&found.to),
        renames,
        suggestions: found.suggestions,
        unused_hints: found.unused,
        warnings: found.warnings,
        uncompared_views: found.uncompared,
        sequence_warnings,
        unnamed_not_null,
    })
}

/// `diff(a, b)`, with each type change that has no assignment cast converting `USING` an explicit
/// cast, or refused when there is none (see [`pgmig_diff::add_casts`]). `conn` holds `b`'s schema, where the new types exist.
pub fn diff_with_casts(a: &Model, b: &Model, conn: &mut Conn) -> Vec<Change> {
    pgmig_diff::add_casts(diff(a, b), a, b, &mut |from, to| cast_between(conn, from, to))
}

/// How Postgres converts a column of type `from` to `to`: asked of the server with an empty
/// temporary table in a transaction that is rolled back. The server applies its own rules (casts in
/// `pg_cast`, binary coercion, I/O conversion to string types, arrays and domains), so pgmig keeps no
/// table of them. A temporary enum or composite type stands in for one `conn` does not have.
///
/// Only the server saying that there is no cast (42846) answers [`Cast::None`], except pgmem about a type
/// of an extension ([`pgmem_lacks_casts`]): that answers [`Cast::Explicit`]. An old type `conn`
/// does not have, in a schema it has (42704), answers [`Cast::Explicit`] too, since a cast may exist where
/// the plan runs, unless that cast could cut values ([`explicit_cast_cuts`]). Then, and when the probe
/// cannot start for any other reason (no `TEMP` privilege, a read-only transaction, or 3F000: the old
/// type's schema is not there either, as when a filter leaves it out), the answer is
/// [`Cast::Assignment`]: the plan then has no `USING`, and an impossible change fails loudly when applied
/// instead of an explicit cast silently truncating values (`varchar(40)` to `varchar(10)`).
pub fn cast_between(conn: &mut Conn, from: &CastFrom, to: &str) -> Cast {
    let suffix = |array: bool| if array { "[]" } else { "" };
    let (stand_in, from) = match from {
        CastFrom::Type(name) => ("", name.clone()),
        CastFrom::GoneEnum { array } => {
            ("CREATE TYPE pg_temp.pgmig_cast_from AS ENUM ();", format!("pg_temp.pgmig_cast_from{}", suffix(*array)))
        }
        CastFrom::GoneComposite { array } => {
            ("CREATE TYPE pg_temp.pgmig_cast_from AS ();", format!("pg_temp.pgmig_cast_from{}", suffix(*array)))
        }
    };
    let cast = match conn.batch(&format!("BEGIN; {stand_in} CREATE TEMPORARY TABLE pgmig_cast_probe (c {from}); SAVEPOINT pgmig_cast")) {
        Ok(()) if conn.batch(&format!("ALTER TABLE pg_temp.pgmig_cast_probe ALTER COLUMN c TYPE {to}")).is_ok() => Cast::Assignment,
        Ok(()) => match conn.batch(&format!("ROLLBACK TO SAVEPOINT pgmig_cast; SELECT c::{to} FROM pg_temp.pgmig_cast_probe")) {
            Err(e) if e.code.as_deref() == Some("42846") && !pgmem_lacks_casts(conn, to) => Cast::None,
            _ => Cast::Explicit,
        },
        Err(e) if e.code.as_deref() == Some("42704") && !explicit_cast_cuts(conn, to) => Cast::Explicit,
        Err(_) => Cast::Assignment,
    };
    // Also ends the transaction a failed statement left open.
    let _ = conn.batch("ROLLBACK");
    cast
}

/// Whether an explicit cast to type `to` cuts a value that is too long, where an assignment refuses it: `to` is a
/// character or bit string type with a length, or an array or domain of one. Also when `conn` does not say.
/// Asked in place of [`cast_between`]'s transaction, which has failed; the caller rolls this one back.
fn explicit_cast_cuts(conn: &mut Conn, to: &str) -> bool {
    let probe = format!("ROLLBACK; BEGIN; CREATE TEMPORARY TABLE pgmig_cast_probe (c {to})");
    let with_length = "WITH RECURSIVE types (oid, typmod) AS (
            SELECT atttypid, atttypmod FROM pg_attribute WHERE attrelid = 'pg_temp.pgmig_cast_probe'::regclass AND attnum > 0
            UNION
            SELECT CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.typelem END,
                   CASE WHEN t.typtype = 'd' THEN t.typtypmod ELSE types.typmod END
            FROM types JOIN pg_type t ON t.oid = types.oid
            WHERE t.typtype = 'd' OR t.typelem <> 0
        )
        SELECT 1 FROM types WHERE typmod <> -1
        AND oid IN ('bpchar'::regtype::oid, 'varchar'::regtype::oid, 'bit'::regtype::oid, 'varbit'::regtype::oid)";
    conn.batch(&probe).is_err() || conn.query(with_length).map_or(true, |rows| !rows.is_empty())
}

/// Whether `conn` is pgmem and the cast it just denied, in [`cast_between`]'s transaction, is from or to an
/// extension's type, or an array or domain of one. pgmem lacks most casts of `citext` and `hstore` that Postgres
/// has, and has no `pg_cast` rows for them (tinkworks/pgmem#543), so its answer does not say that Postgres has none.
///
/// pgmem does not record in `pg_depend` which types are an extension's (tinkworks/pgmem#342): they are its
/// only base types outside `pg_catalog`.
fn pgmem_lacks_casts(conn: &mut Conn, to: &str) -> bool {
    let add_new_type = format!("ROLLBACK TO SAVEPOINT pgmig_cast; ALTER TABLE pg_temp.pgmig_cast_probe ADD COLUMN new_type {to}");
    let of_extension = "WITH RECURSIVE types (oid) AS (
            SELECT atttypid FROM pg_attribute WHERE attrelid = 'pg_temp.pgmig_cast_probe'::regclass AND attnum > 0
            UNION
            SELECT CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.typelem END FROM types JOIN pg_type t ON t.oid = types.oid
            WHERE t.typtype = 'd' OR t.typelem <> 0
        )
        SELECT 1 FROM types JOIN pg_type t ON t.oid = types.oid JOIN pg_namespace n ON n.oid = t.typnamespace
        WHERE t.typtype = 'b' AND t.typelem = 0 AND n.nspname <> 'pg_catalog' AND version() LIKE '%(pgmem)%'";
    conn.batch(&add_new_type).is_ok() && conn.query(of_extension).is_ok_and(|rows| !rows.is_empty())
}

/// `schema inspect`: SQL that recreates the objects `opts` manages in a new database.
pub fn schema_inspect(source: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<Plan> {
    inspect_source(source, shadow, opts).map(|(_, plan)| plan)
}

/// `schema fingerprint`: the fingerprint ([`pgmig_model::fingerprint`]) of the objects `opts`
/// manages in `source`. A database and a shadow replay of the same schema give the same value, unless
/// the two servers print a view differently ([`same_views`]): the fingerprint is of what they print.
pub fn schema_fingerprint(source: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<String> {
    opts.validate()?;
    Ok(pgmig_model::fingerprint(&opts.managed(&load_model(source, shadow)?)))
}

/// The model of the objects `opts` manages in `source`, and the plan that recreates them.
fn inspect_source(source: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<(Model, Plan)> {
    opts.validate()?;
    let m = opts.managed(&load_model(source, shadow)?);
    let plan = plan_with(&diff(&opts.empty_database(&m), &m), &opts.plan_options())?;
    Ok((m, plan))
}

/// `schema apply`, first half: the plan that turns the database at `target` into `desired`.
///
/// The plan is executed, so its names are always schema-qualified, in schema mode too: there
/// `DROP TABLE x` would drop whichever `x` the target's `search_path` finds first, which need not
/// be the managed schema's. Schema mode still limits which objects are managed.
/// Changes the policy skips ([`Options::skip`]) are left out.
pub fn schema_plan_apply(target: &str, desired: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<Plan> {
    plan_apply_changes(target, desired, shadow, opts).map(|d| d.plan)
}

/// [`schema_plan_apply`], with the changes the plan makes and those it skips.
fn plan_apply_changes(target: &str, desired: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<Diffed> {
    opts.validate()?;
    diff_sources(&Source::Database(target.to_owned()), desired, shadow, opts, &opts.qualified_plan_options())
}

/// [`schema_plan_apply`] on a connection the caller built ([`Conn::from_client`]): the target is
/// inspected over `conn` and no target conninfo is parsed. `conn` is only read — but inspection sets
/// the session's `search_path` while it runs, so `conn` must be a direct session, or one a pooler
/// pins to a single server session: over a transaction-mode pooler (for example Neon's, which wants
/// its own direct URL here) the catalog queries can land on other backends, where the session
/// setting does not apply and objects print unqualified, silently yielding the wrong model. Pair it
/// with [`apply_conn`] to run the plan on the same session.
pub fn schema_plan_apply_conn(conn: &mut Conn, desired: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<Plan> {
    plan_apply_changes_conn(conn, desired, shadow, opts).map(|d| d.plan)
}

/// [`schema_plan_apply_conn`], with the changes the plan makes and those it skips.
fn plan_apply_changes_conn(conn: &mut Conn, desired: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<Diffed> {
    diff_from_conn(conn, desired, shadow, opts, &opts.qualified_plan_options())
}

/// [`schema_diff`] with `from` held by a connection the caller built ([`Conn::from_client`]): it
/// is inspected over `conn` (only read) and no conninfo for it is parsed. `to` is loaded as
/// [`schema_diff`] loads it. As in [`schema_plan_apply_conn`], `conn` must be a direct or
/// session-pinned session, not one a transaction-mode pooler (for example Neon's; use its separate
/// direct URL) can move between backends: inspection sets the session's `search_path`, and queries
/// landing elsewhere would silently yield an unqualified model.
pub fn schema_diff_conn(conn: &mut Conn, to: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<Plan> {
    diff_from_conn(conn, to, shadow, opts, &opts.plan_options()).map(|d| d.plan)
}

/// `schema apply --verify`: check that `plan` (as planned or edited), applied in a fresh shadow
/// database to a copy of the database at `target`, makes it `desired` but for the changes the policy
/// skips ([`verify_plan`]). The copy is the target's managed objects and what they need
/// ([`Current::Model`]). `target` is only read.
pub fn schema_verify(target: &str, desired: &Source, plan: &Plan, shadow: &ShadowSpec, opts: &Options) -> Result<()> {
    opts.validate()?;
    let mut conn = Conn::connect(target)?;
    let full = without_schema(&inspect(&mut conn)?, &opts.revisions_schema);
    drop(conn);
    let current = clean::with_needs(&full, &opts.managed(&full));
    let Opened { model: to, hints, .. } = Desired::read(desired)?.open(shadow)?;
    let renames: Vec<Rename> = hints.into_iter().map(|h| h.rename).collect();
    verify_plan_with(Current::Model(&current), plan, &to, &renames, shadow, opts)
}

/// Refuses ([`Error::PolicyDenied`]) when a rule of `policy` denies `statements` now, by the clock of
/// this machine. Runs nothing. A rule that cannot be used is an [`Error::Options`].
pub fn check_policy(policy: &StatementPolicy, statements: &[Judged]) -> Result<()> {
    check_policy_at(policy, statements, SystemTime::now())
}

/// [`check_policy`] as of `now`.
fn check_policy_at(policy: &StatementPolicy, statements: &[Judged], now: SystemTime) -> Result<()> {
    let violations = policy.check_at(statements, now).map_err(|e| Error::Options(e.to_string()))?;
    if violations.is_empty() { Ok(()) } else { Err(Error::PolicyDenied { violations }) }
}

/// [`check_policy`] on the statements of `plan`.
pub fn check_plan_policy(policy: &StatementPolicy, plan: &Plan) -> Result<()> {
    let places: Vec<String> = (1..=plan.statements.len()).map(|n| format!("statement {n}")).collect();
    let judged: Vec<Judged> = plan.statements.iter().zip(&places).map(|(sql, place)| Judged { sql, place, sensitive: false }).collect();
    check_policy(policy, &judged)
}

/// What [`apply`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    /// Transactions committed (one per transactional [`Plan::units`] entry).
    pub batches: usize,
    /// Statements run, in transactions and outside them.
    pub statements: usize,
    /// How many of `statements` ran outside a transaction ([`Plan::non_transactional`]). Left out of
    /// the JSON when none did.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub non_transactional: usize,
}

pub(crate) fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// `schema apply`, second half: run `plan` against the database at `target`.
///
/// Each unit of the plan ([`Plan::units`]) runs on its own. A transactional unit runs in one
/// transaction, so a plan with one unit is applied entirely or not at all; on failure the failing
/// transaction is rolled back and [`Error::Apply`] names the statement. A non-transactional unit is
/// one statement that runs without `BEGIN` (`CREATE INDEX CONCURRENTLY`, say) and commits by itself;
/// when it fails, nothing of it was committed, but a failed `CONCURRENTLY` build may leave an
/// `INVALID` index behind, which the error says how to remove. Earlier units stay committed.
pub fn apply(target: &str, plan: &Plan) -> Result<ApplyReport> {
    let mut conn = Conn::connect(target)?;
    apply_conn(&mut conn, plan)
}

/// [`apply`] on a connection the caller built ([`Conn::from_client`]): no conninfo is parsed, and
/// the plan runs on `conn`'s session (see [`Conn::from_client`] on why that session must be a
/// direct one).
pub fn apply_conn(conn: &mut Conn, plan: &Plan) -> Result<ApplyReport> {
    let mut report = ApplyReport::default();
    for unit in plan.units() {
        let (committed_batches, committed_outside_transaction) = (report.batches, report.non_transactional);
        let error = |statement_index, statement: &str, source, outside_transaction| Error::Apply {
            statement_index,
            statement: statement.to_owned(),
            source,
            committed_batches,
            committed_outside_transaction,
            outside_transaction,
        };
        if !unit.transactional {
            let i = unit.statements.start;
            conn.batch(&plan.statements[i]).map_err(|e| error(Some(i), &plan.statements[i], e, true))?;
            report.non_transactional += 1;
        } else {
            conn.batch("BEGIN").map_err(|e| error(None, "BEGIN", e, false))?;
            for i in unit.statements.clone() {
                let statement = &plan.statements[i];
                if let Err(e) = conn.batch(statement) {
                    // The server has aborted the transaction; a ROLLBACK error would only hide the
                    // one that matters.
                    let _ = conn.batch("ROLLBACK");
                    return Err(error(Some(i), statement, e, false));
                }
            }
            if let Err(e) = conn.batch("COMMIT") {
                // Ends the transaction a failed COMMIT may have left open.
                let _ = conn.batch("ROLLBACK");
                return Err(error(None, "COMMIT", e, false));
            }
            report.batches += 1;
        }
        report.statements += unit.statements.len();
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_messages_say_what_is_applied() {
        let lost = pgmig_conn::Error { code: None, message: "connection closed".into(), position: None };
        let server = pgmig_conn::Error { code: Some("23503".into()), message: "deferred fk".into(), position: None };
        assert!(apply_message(&None, "COMMIT", &lost, &0, &0, &false).contains("may or may not be applied"));
        assert!(apply_message(&None, "COMMIT", &server, &0, &0, &false).contains("rolled back; nothing was committed"));
        assert!(apply_message(&None, "BEGIN", &lost, &1, &0, &false).contains("did not start; 1 earlier batch was committed"));
        assert!(apply_message(&Some(2), "SELECT 1", &server, &0, &0, &false).starts_with("statement 3 failed: SELECT 1"));
        let build = "CREATE INDEX CONCURRENTLY t_x_idx ON public.t USING btree (x)";
        let msg = apply_message(&Some(1), build, &server, &1, &0, &true);
        assert!(msg.contains("ran outside a transaction and committed nothing; 1 earlier batch was committed and stays applied"), "{msg}");
        let both = |batches, outside| apply_message(&Some(1), build, &server, &batches, &outside, &true);
        assert!(both(1, 1).contains("1 earlier batch and 1 earlier statement outside a transaction committed and stay applied"));
        assert!(both(2, 3).contains("2 earlier batches and 3 earlier statements outside a transaction committed and stay applied"));
        assert!(both(0, 1).contains("1 earlier statement outside a transaction committed and stays applied"), "{}", both(0, 1));
        assert!(both(0, 2).contains("2 earlier statements outside a transaction committed and stay applied"), "{}", both(0, 2));
        assert!(msg.contains("INVALID index") && msg.contains("DROP INDEX CONCURRENTLY public.t_x_idx"), "{msg}");
        assert!(!apply_message(&Some(1), build, &server, &1, &0, &false).contains("INVALID"));
        let validate = "ALTER TABLE public.t VALIDATE CONSTRAINT t_x_check";
        assert!(apply_message(&Some(1), validate, &server, &1, &0, &true).contains("the constraint stays, NOT VALID"));
        assert!(!apply_message(&Some(1), validate, &server, &1, &0, &false).contains("NOT VALID"));
    }

    #[test]
    fn concurrent_migrate_new_gets_distinct_versions() {
        let dir = std::env::temp_dir().join(format!("pgmig-concurrent-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_795_689_000);
        let barrier = std::sync::Barrier::new(8);
        let results: Vec<Result<NewMigration>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let (dir, barrier) = (&dir, &barrier);
                    s.spawn(move || {
                        barrier.wait();
                        migrate_new_at(dir, &format!("m{i}"), now)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("thread")).collect()
        });
        let mut versions: Vec<String> = results.into_iter().map(|r| r.expect("migrate new").version).collect();
        versions.sort();
        versions.dedup();
        assert_eq!(versions.len(), 8);
        let opened = MigrationDir::open(&dir).expect("open");
        assert_eq!(opened.files().len(), 8);
        pgmig_migrate::validate(&opened).expect("sum matches");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_migrate_new_in_an_existing_directory() {
        let dir = std::env::temp_dir().join(format!("pgmig-concurrent-existing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("20200101000000_first.sql"), "SELECT 1;\n").expect("file");
        migrate_hash(&dir).expect("hash");
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_795_689_000);
        let barrier = std::sync::Barrier::new(8);
        let results: Vec<Result<NewMigration>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let (dir, barrier) = (&dir, &barrier);
                    s.spawn(move || {
                        barrier.wait();
                        migrate_new_at(dir, &format!("m{i}"), now)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("thread")).collect()
        });
        let mut versions: Vec<String> = results.into_iter().map(|r| r.expect("migrate new").version).collect();
        versions.sort();
        versions.dedup();
        assert_eq!(versions.len(), 8);
        let opened = MigrationDir::open(&dir).expect("open");
        assert_eq!(opened.files().len(), 9);
        pgmig_migrate::validate(&opened).expect("sum matches");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_migration_without_a_lock_refuses_a_changed_directory() {
        let dir = std::env::temp_dir().join(format!("pgmig-changed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_795_689_000);
        // Planned against a missing directory; another run wrote a file meanwhile.
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("20200101000000_other.sql"), "SELECT 1;\n").expect("file");
        migrate_hash(&dir).expect("hash");
        let err = write_migration(&dir, None, None, "mine", String::new(), now).expect_err("changed");
        assert!(matches!(err, Error::MigrationDirChanged { .. }), "{err}");
        assert!(err.to_string().contains("changed while planning"), "{err}");
        // Planned against one file; another appeared.
        std::fs::remove_file(dir.join("20200101000000_other.sql")).expect("rm");
        std::fs::write(dir.join("20200101000000_a.sql"), "SELECT 1;\n").expect("a");
        migrate_hash(&dir).expect("hash");
        let planned = MigrationDir::open(&dir).expect("open");
        std::fs::write(dir.join("20200102000000_b.sql"), "SELECT 2;\n").expect("b");
        migrate_hash(&dir).expect("hash");
        let err = write_migration(&dir, None, Some(planned), "mine", String::new(), now).expect_err("changed");
        assert!(matches!(err, Error::MigrationDirChanged { .. }), "{err}");
        // Unchanged: written.
        migrate_hash(&dir).expect("hash");
        let planned = MigrationDir::open(&dir).expect("open");
        write_migration(&dir, None, Some(planned), "mine", String::new(), now).expect("written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn open_locked_works_in_a_read_only_directory() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("pgmig-readonly-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("20200101000000_a.sql"), "SELECT 1;\n").expect("a");
        migrate_hash(&dir).expect("hash");
        // `migrate diff` and friends only read: the lock file need not exist.
        std::fs::remove_file(dir.join(pgmig_migrate::LOCK_FILE)).expect("rm lock");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let root = std::fs::write(dir.join("probe"), "").is_ok();
        if !root {
            let (lock, existing) = open_locked(&dir).expect("open_locked");
            assert!(lock.is_none());
            assert_eq!(existing.expect("dir").files().len(), 1);
            let err = write_migration(&dir, None, open_locked(&dir).expect("open").1, "x", String::new(), SystemTime::now());
            assert!(err.is_err());
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_parse() {
        assert_eq!(Source::parse("schema.sql"), Source::Sql("schema.sql".into()));
        assert_eq!(Source::parse("postgres://localhost/db"), Source::Database("postgres://localhost/db".into()));
        assert_eq!(Source::parse("host=localhost user=me"), Source::Database("host=localhost user=me".into()));
        let command = |words: &[&str]| Source::Command(words.iter().map(|w| (*w).to_owned()).collect());
        assert_eq!(Source::parse("exec:dump --url 'host=a user=b'"), command(&["dump", "--url", "host=a user=b"]));
        assert_eq!(Source::parse("./exec:dump"), Source::Sql("./exec:dump".into()));
        assert_eq!(Source::parse_all(&["a.sql"]), Source::Sql("a.sql".into()));
        assert_eq!(Source::parse_all(&["exec:dump", "a.sql"]), Source::Merged(vec![command(&["dump"]), Source::Sql("a.sql".into())]));
        // A directory without a sum file is SQL; with one it is a migration directory.
        let dir = std::env::temp_dir().join(format!("pgmig-source-parse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let s = dir.to_string_lossy().into_owned();
        assert_eq!(Source::parse(&s), Source::Sql(dir.clone()));
        std::fs::write(dir.join(SUM_FILE), "").expect("sum");
        assert_eq!(Source::parse(&s), Source::Migrations(dir.clone()));
        let _ = std::fs::remove_file(dir.join(SUM_FILE));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_failed_concurrent_build_names_the_index_to_drop() {
        let name = concurrent_index_name;
        assert_eq!(name("CREATE INDEX CONCURRENTLY t_x_idx ON public.t USING btree (x)").as_deref(), Some("public.t_x_idx"));
        assert_eq!(
            name("CREATE UNIQUE INDEX CONCURRENTLY \"Odd \"\"x\" ON app.\"T t\" USING btree (x)").as_deref(),
            Some("app.\"Odd \"\"x\"")
        );
        assert_eq!(name("create index concurrently if not exists i on t (x)").as_deref(), Some("i"));
        assert_eq!(name("CREATE INDEX CONCURRENTLY i ON ONLY app.t (x)").as_deref(), Some("app.i"));
        assert_eq!(name("CREATE INDEX i ON public.t USING btree (x)"), None);
        assert_eq!(name("DROP INDEX CONCURRENTLY i"), None);
        assert_eq!(name("SELECT 1"), None);
    }
}
