//! The commands as serde types: one request and one response per command, and [`ApiError`] for
//! failures. The CLI, JSON output and language packages call these; each wraps the function of the
//! same name at the crate root, which does the work.
//!
//! Requests may leave out `shadow` (pgmem) and `options` (manage everything, database mode).
//! Responses hold everything a caller prints: the plan, and the changes or model it was made from.
//!
//! A request's `target`/`dir` are strings, so this serde surface cannot carry a caller's
//! connection or embedded migrations: those go through the crate root ([`crate::Migrator`],
//! [`crate::Conn::from_client`], [`crate::apply_conn`]), which take a built client instead of a
//! conninfo. The responses and errors here are the same either way. [`migrate_lint_files`] is the
//! exception: it is here, but takes files in memory, so its request is not a serde type.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    ApplyOptions, ApplyReport, Change, ChecksumError, ColumnOrderWarning, DiagramSyntax, DownOptions, DriftCheck, Error, Expected, Guard,
    ImportLayout, ImportedMigration, Kept, MigrateApplyReport, MigrateCheckpoint, MigrateDown, MigrateEdit, MigrateImport, MigrateLs,
    MigrateRebase, MigrateRm, MigrateSet, MigrateShow, MigrateStatus, MigrationOutcome, Model, Options, Plan, SavedApplied, SavedPlan,
    SchemaFmt, SchemaStats, SequenceWarning, SetOptions, ShadowSpec, Skipped, Source, SqlTestOptions, SqlTestReport, StatementPolicy,
    Suggestion, SumFile, UncomparedView, UnusedHint, filter::PatternError,
};

/// `schema diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffRequest {
    pub from: Source,
    pub to: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffResponse {
    /// The SQL that turns `from` into `to`.
    pub plan: Plan,
    /// The changes the plan makes, for the objects the options manage.
    pub changes: Vec<Change>,
    /// The changes the options' policy (`skip`) left out of the plan.
    #[serde(default)]
    pub skipped: Vec<Skipped>,
    /// Rename hints to consider: the diff drops something and adds something that looks like it.
    /// Never planned as a rename without the hint (`-- pgmig:rename`, see [`crate::Rename`]).
    #[serde(default)]
    pub hints: Vec<Suggestion>,
    /// `-- pgmig:rename` hints of the desired state that did not apply (the object is already
    /// renamed, or is not there): reported, not an error.
    #[serde(default)]
    pub unused_hints: Vec<UnusedHint>,
    /// Tables whose desired column order differs from the order Postgres can give them (columns
    /// cannot be reordered, so no change is planned).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ColumnOrderWarning>,
    /// Views planned as changed because they could not be compared ([`crate::same_views`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncompared_views: Vec<UncomparedView>,
    /// Identities replaced by a sequence that does not go on from their position ([`crate::SequenceWarning`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequence_warnings: Vec<SequenceWarning>,
    /// `plan` rendered as a SQL script ([`Plan::to_sql`]).
    pub sql: String,
}

/// `schema inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectRequest {
    pub source: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectResponse {
    /// SQL that recreates the managed objects in a new database.
    pub plan: Plan,
    /// The managed objects.
    pub model: Model,
    /// `plan` rendered as a SQL script ([`Plan::to_sql`]).
    pub sql: String,
}

/// `schema fingerprint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FingerprintRequest {
    pub source: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintResponse {
    /// `h1:<base64 SHA-256>` of the managed objects' canonical form ([`pgmig_model::canonical`]).
    pub fingerprint: String,
}

/// `schema stats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatsRequest {
    pub source: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsResponse {
    #[serde(flatten)]
    pub stats: SchemaStats,
    /// `stats` as OpenMetrics text ([`SchemaStats::to_openmetrics`]).
    pub openmetrics: String,
}

/// `schema diagram`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagramRequest {
    pub source: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
    #[serde(default)]
    pub syntax: DiagramSyntax,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramResponse {
    pub syntax: DiagramSyntax,
    /// The diagram's source text.
    pub diagram: String,
}

/// `schema validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateRequest {
    pub source: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateResponse {
    /// What is wrong with the files; empty when they load. Loading stops at the first error, so
    /// there is at most one for now.
    pub diagnostics: Vec<Diagnostic>,
}

impl ValidateResponse {
    pub fn is_valid(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// `schema test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaTestRequest {
    /// The state each test gets a copy of; not a database.
    pub desired: Source,
    /// `.test.sql` files, or directories holding them.
    pub tests: Vec<PathBuf>,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: SqlTestOptions,
}

/// Failing tests are in the report, not an error.
pub type SchemaTestResponse = SqlTestReport;

/// `schema fmt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FmtRequest {
    /// SQL files, or several of them merged; other sources are a `usage` error.
    pub source: Source,
    /// Write nothing: only report the files that are not in the canonical format.
    #[serde(default)]
    pub check: bool,
}

pub type FmtResponse = SchemaFmt;

/// `schema apply`, first half: what would change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanApplyRequest {
    /// The database to change.
    pub target: String,
    pub desired: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
    /// Check the plan before returning it ([`crate::verify_plan`]): applied in a fresh shadow
    /// database to a copy of the target, it must make the desired state but for the changes the
    /// policy skips. A failure is a `verify_failed` error.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verify: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanApplyResponse {
    /// The plan to pass to [`apply`]: schema-qualified, whatever the options' schema mode.
    pub plan: Plan,
    pub changes: Vec<Change>,
    /// The changes the options' policy (`skip`) left out of the plan.
    #[serde(default)]
    pub skipped: Vec<Skipped>,
    /// Rename hints to consider: the diff drops something and adds something that looks like it.
    /// Never planned as a rename without the hint (`-- pgmig:rename`, see [`crate::Rename`]).
    #[serde(default)]
    pub hints: Vec<Suggestion>,
    /// `-- pgmig:rename` hints of the desired state that did not apply (the object is already
    /// renamed, or is not there): reported, not an error.
    #[serde(default)]
    pub unused_hints: Vec<UnusedHint>,
    /// Tables whose desired column order differs from the order Postgres can give them (columns
    /// cannot be reordered, so no change is planned).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ColumnOrderWarning>,
    /// Views planned as changed because they could not be compared ([`crate::same_views`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncompared_views: Vec<UncomparedView>,
    /// Identities replaced by a sequence that does not go on from their position ([`crate::SequenceWarning`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequence_warnings: Vec<SequenceWarning>,
    /// `plan` rendered as a SQL script ([`Plan::to_sql`]).
    pub sql: String,
}

/// `schema apply --edit`: open a plan in an editor and read back the plan it saves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditPlanRequest {
    pub plan: Plan,
    /// The editor and its arguments; the temp file's path is added last. Run without a shell, and
    /// it needs a terminal.
    pub editor: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditPlanResponse {
    /// The saved text as a plan ([`crate::plan_from_sql`]): exactly what [`apply`] runs, with no
    /// new diff. Empty when every statement was deleted.
    pub plan: Plan,
    /// The text the editor saved.
    pub sql: String,
}

/// `schema clean`, first half: the plan that drops every managed object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanPlanRequest {
    /// The database to clean.
    pub target: String,
    /// What is managed; `skip` does not apply.
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanPlanResponse {
    /// `current_database()` of the target, which the CLI asks to be typed to confirm.
    pub database: String,
    /// The address the server accepted the connection on; absent over a Unix socket.
    #[serde(default)]
    pub server_address: Option<String>,
    /// Whether the server is on this machine (a Unix socket or a loopback address). The CLI warns
    /// before cleaning a database that is not.
    #[serde(default)]
    pub local: bool,
    /// The plan to pass to [`apply`]: schema-qualified.
    pub plan: Plan,
    pub changes: Vec<Change>,
    /// Managed objects left in place because an object that stays needs them.
    #[serde(default)]
    pub kept: Vec<Kept>,
    /// `plan` rendered as a SQL script ([`Plan::to_sql`]).
    pub sql: String,
}

/// `schema apply`, second half: run a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyRequest {
    pub target: String,
    pub plan: Plan,
    /// Rules the plan must pass before anything runs; one that denies it is a `policy_denied` error.
    #[serde(default, skip_serializing_if = "StatementPolicy::is_empty")]
    pub policy: StatementPolicy,
}

/// Check a plan against a policy as [`apply`] would now, and run nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckPolicyRequest {
    pub plan: Plan,
    pub policy: StatementPolicy,
}

pub type ApplyResponse = ApplyReport;

/// `schema plan`: the plan `schema apply` would run, as a [`SavedPlan`] that remembers what it was
/// made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaPlanRequest {
    /// The database to plan for (only read).
    pub target: String,
    pub desired: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
    /// Check the plan before saving it, as [`PlanApplyRequest::verify`] does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verify: bool,
}

/// `schema apply --plan`: run a saved plan if `target` still matches it. The plan's own options say
/// what is managed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplySavedRequest {
    pub target: String,
    pub plan: SavedPlan,
    /// As [`ApplyRequest::policy`].
    #[serde(default, skip_serializing_if = "StatementPolicy::is_empty")]
    pub policy: StatementPolicy,
}

pub type ApplySavedResponse = SavedApplied;

/// `schema apply --verify` of a plan the caller has (an edited one, say): applied in a fresh shadow
/// database to a copy of `target` (only read), it must make `desired` but for the changes the
/// policy skips ([`crate::schema_verify`]). A failure is a `verify_failed` error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyRequest {
    pub target: String,
    pub desired: Source,
    pub plan: Plan,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
}

/// `migrate hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateHashRequest {
    /// The migration directory.
    pub dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateHashResponse {
    /// The sum file's path.
    pub sum_file: PathBuf,
    /// Whether the sum file was written; `false` when it already matched.
    pub written: bool,
    /// Line one, `h1:<base64>`.
    pub dir_hash: String,
    /// One entry per migration, in order.
    pub files: Vec<HashedFile>,
}

/// A line of the sum file after the first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashedFile {
    /// The migration's file name.
    pub file: String,
    /// `h1:<base64>`, chaining every earlier file.
    pub hash: String,
}

impl MigrateHashResponse {
    fn new(sum_file: PathBuf, sum: &SumFile, written: bool) -> MigrateHashResponse {
        MigrateHashResponse {
            sum_file,
            written,
            dir_hash: format!("h1:{}", sum.dir_hash),
            files: sum.lines.iter().map(|l| HashedFile { file: l.file.clone(), hash: format!("h1:{}", l.hash) }).collect(),
        }
    }
}

/// `migrate validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateValidateRequest {
    /// The migration directory.
    pub dir: PathBuf,
    /// Also replay every migration in order into this shadow database, and compare each checkpoint
    /// with the replay. `None` checks only the sum file and that no checkpoint is stale.
    #[serde(default)]
    pub shadow: Option<ShadowSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateValidateResponse {
    /// What is wrong with the directory; empty when it is valid. Checking stops at the first
    /// problem, so there is at most one for now.
    pub diagnostics: Vec<Diagnostic>,
    /// Whether every migration was replayed into the shadow database without error.
    pub replayed: bool,
}

impl MigrateValidateResponse {
    pub fn is_valid(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// `migrate lint` over files in memory: no directory, no git and, with the default `shadow`, no
/// database server. For a pull request whose files were read through an API, say. Not a serde type:
/// it holds files' bytes and rules as Rust values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrateLintFilesRequest {
    /// What stands for the directory in findings and errors (`crates/db/migrations`). It is never
    /// opened. Empty names a file by itself.
    pub dir: PathBuf,
    /// `(file name, bytes)` of every file directly in the directory, in any order: the earlier
    /// migrations too, since they are replayed. What a directory's reader ignores is ignored here
    /// (`pgmig.sum`, down files, ...). A name with a `/` is a `usage` error.
    pub files: Vec<(String, Vec<u8>)>,
    /// The same directory's files at the base, in place of `--git-base`: only files that are not in it
    /// are linted, and `history/non-linear` runs. Without it every file is linted.
    pub base: Option<crate::lint::BaseFiles>,
    /// `--last`: lint only the last `n` files.
    pub last: Option<usize>,
    /// The rules' levels and options; [`lint_config`] reads them from a `pgmig.toml`.
    pub config: crate::lint::LintConfig,
    pub shadow: ShadowSpec,
}

/// Findings are in the report, not an error.
pub type MigrateLintFilesResponse = crate::lint::Report;

/// `migrate test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateTestRequest {
    /// The migration directory.
    pub dir: PathBuf,
    /// `.test.sql` files, or directories holding them.
    pub tests: Vec<PathBuf>,
    #[serde(default)]
    pub shadow: ShadowSpec,
    /// How migrations are applied: [`crate::migrate_test`] says which of these count.
    #[serde(default)]
    pub apply: ApplyOptions,
    #[serde(default)]
    pub options: SqlTestOptions,
}

/// Failing tests are in the report, not an error.
pub type MigrateTestResponse = SqlTestReport;

/// `migrate diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateDiffRequest {
    /// The migration directory; created when a file is written to a directory that does not exist.
    pub dir: PathBuf,
    /// The new migration's description, sanitized to `[a-z0-9_]`.
    pub name: String,
    /// The desired state.
    pub to: Source,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
    /// Open the plan in this editor (a program and its arguments; the file's path is added last,
    /// no shell) before writing it, and write what it saves ([`crate::migrate_diff_edited`]). It
    /// needs a terminal: null (the default) never runs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<Vec<String>>,
    /// Check the file before writing it ([`crate::migrate_diff_with`]): applied in a fresh shadow
    /// database to the replayed directory, it must make the desired state but for the changes the
    /// policy skips. On failure (a `verify_failed` error) nothing is written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verify: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateDiffResponse {
    /// The migration written (the first, when there are several: see `files`); null when there
    /// were no changes and nothing was written.
    pub file: Option<PathBuf>,
    /// Its version; null when nothing was written.
    pub version: Option<String>,
    /// Every migration written, in version order. More than one when the plan has statements that
    /// cannot run in a transaction (`concurrent_indexes`): one file per unit of the plan. Empty
    /// when nothing was written.
    #[serde(default)]
    pub files: Vec<crate::NewMigration>,
    /// The plan from the replayed directory to the desired state (schema-qualified).
    pub plan: Plan,
    pub changes: Vec<Change>,
    /// The changes the options' policy (`skip`) left out of the file.
    #[serde(default)]
    pub skipped: Vec<Skipped>,
    /// Rename hints to consider: the diff drops something and adds something that looks like it.
    /// Never planned as a rename without the hint (`-- pgmig:rename`, see [`crate::Rename`]).
    #[serde(default)]
    pub hints: Vec<Suggestion>,
    /// `-- pgmig:rename` hints of the desired state that did not apply (the object is already
    /// renamed, or is not there): reported, not an error.
    #[serde(default)]
    pub unused_hints: Vec<UnusedHint>,
    /// Tables whose desired column order differs from the order Postgres can give them (columns
    /// cannot be reordered, so no change is planned).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ColumnOrderWarning>,
    /// Views planned as changed because they could not be compared ([`crate::same_views`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncompared_views: Vec<UncomparedView>,
    /// Identities replaced by a sequence that does not go on from their position ([`crate::SequenceWarning`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequence_warnings: Vec<SequenceWarning>,
    /// The new file's contents: `plan` rendered as a SQL script ([`Plan::to_sql`]), or with
    /// `editor`, what the editor saved. With several files, the plan as one script; the files hold
    /// its units.
    pub sql: String,
    /// Whether the editor was run (only with `editor`, and changes to edit).
    #[serde(default)]
    pub edited: bool,
}

/// `migrate new`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateNewRequest {
    /// The migration directory; created when it does not exist.
    pub dir: PathBuf,
    /// The new migration's description, sanitized to `[a-z0-9_]`.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateNewResponse {
    /// The empty migration written.
    pub file: PathBuf,
    pub version: String,
}

/// `migrate import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateImportRequest {
    /// The migration directory, converted in place.
    pub dir: PathBuf,
    /// The layout to convert from: `golang-migrate` (up/down pairs).
    pub from: ImportLayout,
    /// Report the renames and sum file only; change nothing.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateImportResponse {
    pub dir: PathBuf,
    pub from: ImportLayout,
    pub dry_run: bool,
    pub renamed: Vec<ImportedMigration>,
    pub down_files: Vec<PathBuf>,
    pub sum_file: PathBuf,
    pub sum_written: bool,
}

impl From<MigrateImport> for MigrateImportResponse {
    fn from(r: MigrateImport) -> MigrateImportResponse {
        MigrateImportResponse {
            dir: r.dir,
            from: r.from,
            dry_run: r.dry_run,
            renamed: r.renamed,
            down_files: r.down_files,
            sum_file: r.sum_file,
            sum_written: r.sum_written,
        }
    }
}

/// `migrate apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateApplyRequest {
    /// The database to migrate.
    pub target: String,
    /// The migration directory.
    pub dir: PathBuf,
    #[serde(default)]
    pub options: ApplyOptions,
}

/// Every file of the directory with its status, and what this run applied.
pub type MigrateApplyResponse = MigrateApplyReport;

/// `migrate apply --rollout`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateRolloutRequest {
    /// In the order they run.
    pub stages: Vec<crate::RolloutStage>,
}

/// Every stage with its databases' results. A database that failed is in here, not an error:
/// check `succeeded`.
pub type MigrateRolloutResponse = crate::MigrateRollout;

fn default_revisions_schema() -> String {
    crate::revisions::DEFAULT_SCHEMA.to_owned()
}

/// `migrate ls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateLsRequest {
    /// The migration directory.
    pub dir: PathBuf,
    /// Also read this database's revisions table (never written) for each file's status.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default = "default_revisions_schema")]
    pub revisions_schema: String,
}

/// The files in order, with their status in the target when one was given.
pub type MigrateLsResponse = MigrateLs;

/// `migrate show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateShowRequest {
    pub dir: PathBuf,
    /// A file name, a version, or the start of exactly one file's version.
    pub migration: String,
}

pub type MigrateShowResponse = MigrateShow;

/// `migrate edit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateEditRequest {
    pub dir: PathBuf,
    /// A file name, a version, or the start of exactly one file's version.
    pub migration: String,
    /// The editor and its arguments; the file's path is added last. Run without a shell.
    pub editor: Vec<String>,
}

pub type MigrateEditResponse = MigrateEdit;

/// `migrate rm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateRmRequest {
    pub dir: PathBuf,
    /// A file name, a version, or the start of exactly one file's version.
    pub migration: String,
    /// Refuse a file a target's revisions table records; left out, nothing is checked.
    #[serde(default)]
    pub guard: Guard,
}

pub type MigrateRmResponse = MigrateRm;

/// `migrate rebase`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateRebaseRequest {
    pub dir: PathBuf,
    /// The files to move to the end: file names, versions, or unique version prefixes.
    pub migrations: Vec<String>,
    #[serde(default)]
    pub guard: Guard,
}

pub type MigrateRebaseResponse = MigrateRebase;

/// `migrate checkpoint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateCheckpointRequest {
    /// The migration directory.
    pub dir: PathBuf,
    /// The last migration to cover: its version or file name, exactly. `None` is the newest.
    #[serde(default)]
    pub version: Option<String>,
    /// Where the migrations are replayed and the checkpoint is compared with them.
    #[serde(default)]
    pub shadow: ShadowSpec,
}

pub type MigrateCheckpointResponse = MigrateCheckpoint;

/// `migrate baseline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateBaselineRequest {
    /// The migration directory: missing, or without migrations.
    pub dir: PathBuf,
    /// The baseline's description, sanitized to `[a-z0-9_]`.
    pub name: String,
    /// The live database whose schema the file recreates.
    pub target: String,
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateBaselineResponse {
    /// The file written.
    pub file: PathBuf,
    pub version: String,
}

/// `migrate status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateStatusRequest {
    /// The database whose revisions table is read (never written).
    pub target: String,
    pub dir: PathBuf,
    #[serde(default = "default_revisions_schema")]
    pub revisions_schema: String,
}

pub type MigrateStatusResponse = MigrateStatus;

/// `migrate set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateSetRequest {
    pub target: String,
    pub dir: PathBuf,
    /// The exact version or file name the history ends at; `0` clears it.
    pub version: String,
    #[serde(default)]
    pub options: SetOptions,
}

pub type MigrateSetResponse = MigrateSet;

/// `migrate down`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateDownRequest {
    pub target: String,
    pub dir: PathBuf,
    /// Replays the directory; a fresh embedded or real Postgres shadow database.
    #[serde(default)]
    pub shadow: ShadowSpec,
    /// Which objects are managed, and the revisions schema.
    #[serde(default)]
    pub options: Options,
    #[serde(default)]
    pub down: DownOptions,
}

pub type MigrateDownResponse = MigrateDown;

/// `drift check`: `target` compared with exactly one of `dir` (the migration directory at the
/// version the target's revisions table records, in `options.revisions_schema`) and `to` (any
/// state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriftCheckRequest {
    /// The database to check (only read).
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Source>,
    #[serde(default)]
    pub shadow: ShadowSpec,
    #[serde(default)]
    pub options: Options,
}

impl DriftCheckRequest {
    /// What the target is compared with: exactly one of `dir` and `to`.
    pub fn expected(&self) -> Result<Expected, Error> {
        match (&self.dir, &self.to) {
            (Some(dir), None) => Ok(Expected::Applied(dir.clone())),
            (None, Some(to)) => Ok(Expected::Source(to.clone())),
            (Some(_), Some(_)) => Err(Error::Options("drift check takes a migration directory (dir) or a state (to), not both".into())),
            (None, None) => Err(Error::Options("drift check needs a migration directory (dir) or a state (to) to compare with".into())),
        }
    }
}

pub type DriftCheckResponse = DriftCheck;

/// `config validate`. `Debug` shows the `vars` names only: their values may be secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigValidateRequest {
    /// The `pgmig.toml` to check.
    pub path: PathBuf,
    /// Also check that this `[env.<name>]` section exists and resolves; `None` checks the top level.
    #[serde(default)]
    pub env: Option<String>,
    /// `--var` values for `${NAME}` placeholders; names not here come from the environment.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
}

impl std::fmt::Debug for ConfigValidateRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigValidateRequest")
            .field("path", &self.path)
            .field("env", &self.env)
            .field("vars", &self.vars.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigValidateResponse {
    /// Everything wrong with the file; empty when it is valid. Messages name keys, never values.
    pub diagnostics: Vec<Diagnostic>,
}

impl ConfigValidateResponse {
    pub fn is_valid(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// A stable identifier for each kind of failure, serialized in snake_case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// A file or directory could not be read.
    Io,
    /// `schema validate` was given a database.
    NotSql,
    /// A directory holds no `.sql` files.
    NoSql,
    /// A file could not be split into statements (an unterminated string, say).
    Split,
    /// A statement failed in the shadow database.
    Load,
    /// `-- pgmig:import` without a path.
    ImportArgs,
    /// `-- pgmig:import` after the first statement.
    ImportPlacement,
    /// `-- pgmig:import` of a path that does not exist.
    ImportMissing,
    /// `-- pgmig:import` of a directory without `.sql` files.
    ImportEmpty,
    ImportCycle,
    /// `-- pgmig:import` in a migration file.
    MigrationImport,
    /// Connecting to, or querying, a database failed.
    Conn,
    /// The shadow database could not be started or is not empty.
    Shadow,
    /// Reading the catalog failed.
    Inspect,
    /// The changes cannot be planned (a dependency cycle, an unsupported change).
    Plan,
    /// A statement of an applied plan failed.
    Apply,
    /// An `--include` / `--exclude` pattern is invalid.
    Pattern,
    /// The command line asks for something that cannot be done (applying without approval).
    Usage,
    /// A `.sql` file in a migration directory is not named `<version>_<description>.sql`, or two
    /// files have the same version.
    MigrationName,
    /// `migrate import` found no files of the layout it was asked to convert.
    NoMigrations,
    /// The migration directory has no sum file.
    SumMissing,
    /// The sum file cannot be parsed.
    SumMalformed,
    /// The sum file's directory hash does not match its lines: it was edited by hand.
    SumEdited,
    /// A migration file changed after it was hashed.
    FileEdited,
    /// A migration file was added before files already in the sum file.
    FileInserted,
    /// A file in the sum file is missing from the directory.
    FileDeleted,
    /// A migration file was added after the last hashed one and the sum file not updated.
    FileNotHashed,
    /// The files in the directory are in a different order than in the sum file.
    FileReordered,
    /// `pgmig.toml` is invalid: a syntax error, an unknown key, an undefined `${NAME}`, an unknown
    /// `--env`.
    Config,
    /// A `-- pgmig:<name>` directive is misplaced or has bad arguments.
    Directive,
    /// A rename hint applies, but the current schema could not be copied and renamed in the shadow
    /// database to diff what is left.
    RenameHint,
    /// The revisions table cannot be used (a newer format, a table pgmig did not create).
    Revisions,
    /// A row of the revisions table was edited by hand.
    RevisionEdited,
    /// An applied version has no file in the directory.
    HistoryMissing,
    /// An applied file was edited after it was applied.
    HistoryChanged,
    /// A pending file is older than the newest applied one under the linear order.
    OutOfOrder,
    /// Another `migrate apply` held the advisory lock past the timeout.
    LockTimeout,
    /// `--tx-mode all` with a file that runs without a transaction.
    TxModeConflict,
    /// A partly applied file cannot resume: its applied statements changed.
    Resume,
    /// A pre-migration assertion (`-- pgmig:assert`) of a pending file was not true; nothing of the
    /// file ran.
    AssertionFailed,
    /// A migration failed: a statement, a hook, `BEGIN` or `COMMIT`.
    Migration,
    /// No migration has the version or file name given.
    MigrationNotFound,
    /// A version prefix matches more than one migration.
    MigrationAmbiguous,
    /// `migrate rm` or `rebase` of a file the target's revisions table records, without `force`.
    MigrationApplied,
    /// `migrate validate`: a migration a checkpoint covers was edited, added or removed since.
    CheckpointStale,
    /// A checkpoint would not make, or does not make, what replaying its migrations makes.
    CheckpointMismatch,
    /// `migrate edit`, `rm` or `rebase` of a migration a checkpoint covers.
    CheckpointCovers,
    /// The editor of `migrate edit` could not be run or failed.
    Editor,
    /// A command source could not be run, failed, or printed no SQL.
    Command,
    /// A remote migration directory could not be fetched, or holds no migrations.
    Remote,
    /// A drift report could not be posted to its webhook.
    Webhook,
    /// `migrate apply` onto a database without history that already holds objects, without
    /// `--baseline` or `--allow-dirty`.
    DirtyDatabase,
    /// A `schema_migrations` table records a dirty version; nothing was applied.
    SchemaMigrationsDirty,
    /// A `schema_migrations` table records a version with no migration file.
    SchemaMigrationsMissing,
    /// A `schema_migrations` table and pgmig's revisions table disagree.
    SchemaMigrationsConflict,
    /// A migration version does not fit the `bigint` of a `schema_migrations` table.
    SchemaMigrationsVersion,
    /// `migrate set` would drop or overwrite a complete migration's history without `force`.
    NeedsForce,
    /// `migrate down` was not run: irreversible steps, data it would destroy, a database that is not
    /// as the history says, or a history it cannot trust. Nothing was changed.
    DownBlocked,
    /// A policy rule denies the statements about to run (their number, their kinds, the time); nothing
    /// was run. `migrate down` reports it as a blocker of its `down_blocked`.
    PolicyDenied,
    /// `verify`: the plan, applied in a shadow database to a copy of the current state, failed or
    /// did not make the desired state; the target was not changed and no migration was written. `verify` says which.
    VerifyFailed,
    /// A saved plan file cannot be used: it is not a plan file, has a format this version does not
    /// read, or its `sql` is not its plan's statements.
    SavedPlan,
    /// `schema apply --plan`: the target's managed schema changed since the plan was made; nothing
    /// was applied.
    PlanStale,
    /// `schema apply --plan`: the plan was applied, but the target's managed schema is not the
    /// planned one; the changes stay applied.
    PlanDiverged,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Io => "io",
            ErrorCode::NotSql => "not_sql",
            ErrorCode::NoSql => "no_sql",
            ErrorCode::Split => "split",
            ErrorCode::Load => "load",
            ErrorCode::ImportArgs => "import_args",
            ErrorCode::ImportPlacement => "import_placement",
            ErrorCode::ImportMissing => "import_missing",
            ErrorCode::ImportEmpty => "import_empty",
            ErrorCode::ImportCycle => "import_cycle",
            ErrorCode::MigrationImport => "migration_import",
            ErrorCode::Conn => "conn",
            ErrorCode::Shadow => "shadow",
            ErrorCode::Inspect => "inspect",
            ErrorCode::Plan => "plan",
            ErrorCode::Apply => "apply",
            ErrorCode::Pattern => "pattern",
            ErrorCode::Usage => "usage",
            ErrorCode::MigrationName => "migration_name",
            ErrorCode::NoMigrations => "no_migrations",
            ErrorCode::SumMissing => "sum_missing",
            ErrorCode::SumMalformed => "sum_malformed",
            ErrorCode::SumEdited => "sum_edited",
            ErrorCode::FileEdited => "file_edited",
            ErrorCode::FileInserted => "file_inserted",
            ErrorCode::FileDeleted => "file_deleted",
            ErrorCode::FileNotHashed => "file_not_hashed",
            ErrorCode::FileReordered => "file_reordered",
            ErrorCode::Config => "config",
            ErrorCode::Directive => "directive",
            ErrorCode::RenameHint => "rename_hint",
            ErrorCode::Revisions => "revisions",
            ErrorCode::RevisionEdited => "revision_edited",
            ErrorCode::HistoryMissing => "history_missing",
            ErrorCode::HistoryChanged => "history_changed",
            ErrorCode::OutOfOrder => "out_of_order",
            ErrorCode::LockTimeout => "lock_timeout",
            ErrorCode::TxModeConflict => "tx_mode_conflict",
            ErrorCode::Resume => "resume",
            ErrorCode::AssertionFailed => "assertion_failed",
            ErrorCode::Migration => "migration",
            ErrorCode::MigrationNotFound => "migration_not_found",
            ErrorCode::MigrationAmbiguous => "migration_ambiguous",
            ErrorCode::MigrationApplied => "migration_applied",
            ErrorCode::CheckpointStale => "checkpoint_stale",
            ErrorCode::CheckpointMismatch => "checkpoint_mismatch",
            ErrorCode::CheckpointCovers => "checkpoint_covers",
            ErrorCode::Editor => "editor",
            ErrorCode::Command => "command",
            ErrorCode::Remote => "remote",
            ErrorCode::Webhook => "webhook",
            ErrorCode::DirtyDatabase => "dirty_database",
            ErrorCode::SchemaMigrationsDirty => "schema_migrations_dirty",
            ErrorCode::SchemaMigrationsMissing => "schema_migrations_missing",
            ErrorCode::SchemaMigrationsConflict => "schema_migrations_conflict",
            ErrorCode::SchemaMigrationsVersion => "schema_migrations_version",
            ErrorCode::NeedsForce => "needs_force",
            ErrorCode::DownBlocked => "down_blocked",
            ErrorCode::PolicyDenied => "policy_denied",
            ErrorCode::VerifyFailed => "verify_failed",
            ErrorCode::SavedPlan => "saved_plan",
            ErrorCode::PlanStale => "plan_stale",
            ErrorCode::PlanDiverged => "plan_diverged",
        }
    }
}

/// A failure as callers see it. `message` is the error as the CLI prints it (with the file and
/// position, and the server's SQLSTATE, when there are any); the other fields repeat its parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    /// The server's SQLSTATE, verbatim.
    pub sqlstate: Option<String>,
    /// The SQL file the error is in.
    pub file: Option<PathBuf>,
    /// 1-based line and column in `file`.
    pub line: Option<u32>,
    pub col: Option<u32>,
    /// Set for `apply` failures.
    pub apply: Option<Box<ApplyFailure>>,
    /// Set for `migration` failures; left out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<Box<MigrationFailure>>,
    /// Set for `verify_failed`; left out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<Box<VerifyFailure>>,
}

/// Why verification failed: changes left to make, or a statement that failed in the shadow
/// database (`statement`, with `sqlstate` on the error), or the current state could not be
/// recreated there (`setup`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyFailure {
    /// What is left between the result and the desired state; empty when a statement failed.
    #[serde(default)]
    pub remaining: Vec<Change>,
    /// 0-based index of the failing statement in the plan (or the migration); null for `BEGIN`,
    /// `COMMIT`, and when no statement failed.
    #[serde(default)]
    pub statement_index: Option<usize>,
    /// The failing statement; null when none failed.
    #[serde(default)]
    pub statement: Option<String>,
    /// Whether the failure was in recreating the current state, before the plan ran.
    #[serde(default)]
    pub setup: bool,
}

/// Where a `migrate apply` stopped and what became of the work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationFailure {
    /// 0-based index of the failing statement in its file; null when a hook, `BEGIN` or `COMMIT`
    /// failed.
    pub statement_index: Option<usize>,
    /// The failing statement, or `before_sql`, `after_sql`, `BEGIN`, `COMMIT`.
    pub statement: String,
    /// Files of this run committed before the failure.
    pub applied_files: usize,
    pub outcome: MigrationOutcome,
    /// The run as far as it got: `pending` before it, and each file with its status and the
    /// timings of the statements that ran.
    pub report: MigrateApplyReport,
}

/// Where an `apply` stopped and what became of the batch it was in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyFailure {
    /// 0-based index into the plan's statements; null when `BEGIN` or `COMMIT` itself failed.
    pub statement_index: Option<usize>,
    /// The failing statement (`BEGIN` or `COMMIT` included).
    pub statement: String,
    /// Transactions committed before the failing statement; their changes stay applied.
    pub committed_batches: usize,
    /// Statements that ran outside a transaction before it and committed by themselves; their
    /// changes stay applied too. Left out of the JSON when none did.
    #[serde(default, skip_serializing_if = "crate::is_zero")]
    pub committed_outside_transaction: usize,
    pub outcome: ApplyOutcome,
}

/// What became of the batch an `apply` failure interrupted, serialized in snake_case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyOutcome {
    /// The batch's transaction was rolled back.
    RolledBack,
    /// `BEGIN` failed: the batch never started.
    NotStarted,
    /// A statement that runs outside a transaction failed: it committed nothing, but a failed
    /// `CREATE INDEX CONCURRENTLY` may have left an `INVALID` index behind.
    StatementFailed,
    /// The connection failed during `COMMIT`: the batch may or may not be applied.
    Unknown,
}

/// An error in the files `schema validate` loads.
pub type Diagnostic = ApiError;

impl ApiError {
    fn new(code: ErrorCode, e: &impl std::fmt::Display) -> ApiError {
        ApiError {
            code,
            message: e.to_string(),
            sqlstate: None,
            file: None,
            line: None,
            col: None,
            apply: None,
            migration: None,
            verify: None,
        }
    }

    /// A command line that cannot be run as given.
    pub fn usage(message: impl Into<String>) -> ApiError {
        ApiError {
            code: ErrorCode::Usage,
            message: message.into(),
            sqlstate: None,
            file: None,
            line: None,
            col: None,
            apply: None,
            migration: None,
            verify: None,
        }
    }

    fn sqlstate(mut self, e: &pgmig_conn::Error) -> ApiError {
        self.sqlstate = e.code.clone();
        self
    }

    fn at(mut self, file: &std::path::Path, pos: Option<pgmig_sql::Pos>) -> ApiError {
        self.file = Some(file.to_owned());
        self.line = pos.map(|p| p.line);
        self.col = pos.map(|p| p.col);
        self
    }
}

impl From<&Error> for ApiError {
    fn from(e: &Error) -> ApiError {
        let err = |code| ApiError::new(code, e);
        match e {
            Error::Io { path, .. } => err(ErrorCode::Io).at(path, None),
            Error::NotSql => err(ErrorCode::NotSql),
            Error::NoSql { path } => err(ErrorCode::NoSql).at(path, None),
            Error::Split { path, source } => err(ErrorCode::Split).at(path, Some(source.pos)),
            Error::Load { path, pos, source } => err(ErrorCode::Load).at(path, Some(*pos)).sqlstate(source),
            Error::ImportArgs { path, pos } => err(ErrorCode::ImportArgs).at(path, Some(*pos)),
            Error::ImportPlacement { path, pos } => err(ErrorCode::ImportPlacement).at(path, Some(*pos)),
            Error::ImportMissing { path, pos, .. } => err(ErrorCode::ImportMissing).at(path, Some(*pos)),
            Error::ImportEmpty { path, pos, .. } => err(ErrorCode::ImportEmpty).at(path, Some(*pos)),
            Error::ImportCycle { .. } => err(ErrorCode::ImportCycle),
            Error::MigrationDescription { .. } => err(ErrorCode::Usage),
            Error::MigrationDirChanged { path } => err(ErrorCode::Io).at(path, None),
            Error::Options(_) => err(ErrorCode::Usage),
            Error::MigrationImport { path, pos } => err(ErrorCode::MigrationImport).at(path, Some(*pos)),
            Error::Migrate(m) => match m {
                pgmig_migrate::Error::Io { path, .. } => err(ErrorCode::Io).at(path, None),
                pgmig_migrate::Error::Name { path, .. } => err(ErrorCode::MigrationName).at(path, None),
                pgmig_migrate::Error::DuplicateVersion { second, .. } => err(ErrorCode::MigrationName).at(second, None),
                pgmig_migrate::Error::NotFound { .. } => err(ErrorCode::MigrationNotFound),
                pgmig_migrate::Error::Ambiguous { .. } => err(ErrorCode::MigrationAmbiguous),
                pgmig_migrate::Error::Exists { path } => err(ErrorCode::MigrationName).at(path, None),
                pgmig_migrate::Error::ImportTargetExists { to, .. } => err(ErrorCode::MigrationName).at(to, None),
                pgmig_migrate::Error::NoImports { .. } => err(ErrorCode::NoMigrations),
                pgmig_migrate::Error::InMemory { .. } => err(ErrorCode::Usage),
            },
            Error::MigrationApplied { path, .. } => err(ErrorCode::MigrationApplied).at(path, None),
            Error::CheckpointStale { path, .. } => err(ErrorCode::CheckpointStale).at(path, None),
            Error::CheckpointMismatch { path, .. } => err(ErrorCode::CheckpointMismatch).at(path, None),
            Error::CheckpointUnreadable(_) => err(ErrorCode::Shadow),
            Error::CheckpointCovers { path, .. } => err(ErrorCode::CheckpointCovers).at(path, None),
            Error::Editor { .. } => err(ErrorCode::Editor),
            Error::Command { .. } => err(ErrorCode::Command),
            Error::Remote { .. } => err(ErrorCode::Remote),
            Error::Webhook { .. } => err(ErrorCode::Webhook),
            Error::DirtyDatabase { .. } => err(ErrorCode::DirtyDatabase),
            Error::SchemaMigrationsDirty { .. } => err(ErrorCode::SchemaMigrationsDirty),
            Error::SchemaMigrationsMissingVersion { .. } => err(ErrorCode::SchemaMigrationsMissing),
            Error::SchemaMigrationsConflict { .. } => err(ErrorCode::SchemaMigrationsConflict),
            Error::SchemaMigrationsVersion { path, .. } => err(ErrorCode::SchemaMigrationsVersion).at(path, None),
            Error::NeedsForce { .. } => err(ErrorCode::NeedsForce),
            Error::DownBlocked { .. } => err(ErrorCode::DownBlocked),
            Error::PolicyDenied { .. } => err(ErrorCode::PolicyDenied),
            Error::VerifyFailed { remaining } => {
                let mut e = err(ErrorCode::VerifyFailed);
                e.verify =
                    Some(Box::new(VerifyFailure { remaining: remaining.clone(), statement_index: None, statement: None, setup: false }));
                e
            }
            Error::VerifyStatement { statement_index, statement, source } => {
                let mut e = err(ErrorCode::VerifyFailed).sqlstate(source);
                e.verify = Some(Box::new(VerifyFailure {
                    remaining: Vec::new(),
                    statement_index: *statement_index,
                    statement: Some(statement.clone()),
                    setup: false,
                }));
                e
            }
            Error::VerifySetup { statement, source } => {
                let mut e = err(ErrorCode::VerifyFailed).sqlstate(source);
                e.verify = Some(Box::new(VerifyFailure {
                    remaining: Vec::new(),
                    statement_index: None,
                    statement: Some(statement.clone()),
                    setup: true,
                }));
                e
            }
            Error::RenameSetup { source, .. } => err(ErrorCode::RenameHint).sqlstate(source),
            Error::SavedPlan(_) => err(ErrorCode::SavedPlan),
            Error::PlanStale { .. } | Error::PlanStaleCopy { .. } => err(ErrorCode::PlanStale),
            Error::PlanDiverged { .. } => err(ErrorCode::PlanDiverged),
            Error::Checksum(c) => {
                let code = match c {
                    ChecksumError::MissingSum { .. } => ErrorCode::SumMissing,
                    ChecksumError::Io { .. } => ErrorCode::Io,
                    ChecksumError::Malformed { .. } => ErrorCode::SumMalformed,
                    ChecksumError::SumEdited { .. } => ErrorCode::SumEdited,
                    ChecksumError::Deleted { .. } => ErrorCode::FileDeleted,
                    ChecksumError::Inserted { .. } => ErrorCode::FileInserted,
                    ChecksumError::NotHashed { .. } => ErrorCode::FileNotHashed,
                    ChecksumError::Reordered { .. } => ErrorCode::FileReordered,
                    ChecksumError::Edited { .. } => ErrorCode::FileEdited,
                };
                let mut e = err(code).at(c.path(), None);
                if let ChecksumError::Malformed { line, .. } = c {
                    e.line = Some(*line);
                }
                e
            }
            Error::Conn(c) => err(ErrorCode::Conn).sqlstate(c),
            Error::Shadow(pgmig_shadow::Error::Conn(c)) => err(ErrorCode::Shadow).sqlstate(c),
            Error::Shadow(_) => err(ErrorCode::Shadow),
            Error::Inspect(pgmig_inspect::Error::Query { source, .. }) => err(ErrorCode::Inspect).sqlstate(source),
            Error::Inspect(_) => err(ErrorCode::Inspect),
            Error::Plan(_) => err(ErrorCode::Plan),
            Error::Apply { statement_index, statement, source, committed_batches, committed_outside_transaction, outside_transaction } => {
                let outcome = match (statement_index, statement.as_str()) {
                    _ if *outside_transaction => ApplyOutcome::StatementFailed,
                    (None, "BEGIN") => ApplyOutcome::NotStarted,
                    (None, "COMMIT") if source.code.is_none() => ApplyOutcome::Unknown,
                    _ => ApplyOutcome::RolledBack,
                };
                let mut e = err(ErrorCode::Apply).sqlstate(source);
                e.apply = Some(Box::new(ApplyFailure {
                    statement_index: *statement_index,
                    statement: statement.clone(),
                    committed_batches: *committed_batches,
                    committed_outside_transaction: *committed_outside_transaction,
                    outcome,
                }));
                e
            }
            Error::Directive { path, pos, .. } => err(ErrorCode::Directive).at(path, Some(*pos)),
            Error::Revisions(r) => match r {
                pgmig_migrate::revisions::Error::Edited { .. } => err(ErrorCode::RevisionEdited),
                pgmig_migrate::revisions::Error::Conn(c) => err(ErrorCode::Revisions).sqlstate(c),
                _ => err(ErrorCode::Revisions),
            },
            Error::History(h) => match h {
                pgmig_migrate::history::HistoryError::Missing { .. } => err(ErrorCode::HistoryMissing),
                pgmig_migrate::history::HistoryError::Changed { file, .. } => err(ErrorCode::HistoryChanged).at(file, None),
                pgmig_migrate::history::HistoryError::OutOfOrder { file, .. } => err(ErrorCode::OutOfOrder).at(file, None),
            },
            Error::LockTimeout { .. } => err(ErrorCode::LockTimeout),
            Error::TxModeConflict { path, .. } => err(ErrorCode::TxModeConflict).at(path, None),
            Error::Resume { path, .. } => err(ErrorCode::Resume).at(path, None),
            Error::MigrationFailed { path, pos, statement_index, statement, source, outcome, applied_files, report } => {
                let mut e = err(ErrorCode::Migration).at(path, Some(*pos)).sqlstate(source);
                e.migration = Some(Box::new(MigrationFailure {
                    statement_index: Some(*statement_index),
                    statement: statement.clone(),
                    applied_files: *applied_files,
                    outcome: *outcome,
                    report: (**report).clone(),
                }));
                e
            }
            Error::AssertionFailed { path, failures, outcome, applied_files, report } => {
                let first = &failures[0];
                let pos = pgmig_sql::Pos { line: first.line, col: 1 };
                let mut e = err(ErrorCode::AssertionFailed).at(path, Some(pos));
                e.sqlstate = first.sqlstate.clone();
                e.migration = Some(Box::new(MigrationFailure {
                    statement_index: None,
                    statement: first.statement.clone(),
                    applied_files: *applied_files,
                    outcome: *outcome,
                    report: (**report).clone(),
                }));
                e
            }
            Error::MigrationRecord { path, statement_index, source, outcome, applied_files, report } => {
                let mut e = match source.as_ref() {
                    pgmig_migrate::revisions::Error::Conn(c) => err(ErrorCode::Revisions).sqlstate(c),
                    _ => err(ErrorCode::Revisions),
                }
                .at(path, None);
                e.migration = Some(Box::new(MigrationFailure {
                    statement_index: *statement_index,
                    statement: String::new(),
                    applied_files: *applied_files,
                    outcome: *outcome,
                    report: (**report).clone(),
                }));
                e
            }
            Error::MigrationStep { path, step, source, outcome, applied_files, report } => {
                let mut e = err(ErrorCode::Migration).sqlstate(source);
                if let Some(p) = path {
                    e = e.at(p, None);
                }
                e.migration = Some(Box::new(MigrationFailure {
                    statement_index: None,
                    statement: step.clone(),
                    applied_files: *applied_files,
                    outcome: *outcome,
                    report: (**report).clone(),
                }));
                e
            }
        }
    }
}

impl From<Error> for ApiError {
    fn from(e: Error) -> ApiError {
        ApiError::from(&e)
    }
}

impl ApiError {
    /// One problem of a `pgmig.toml`, as a diagnostic.
    pub fn config(path: &std::path::Path, problem: &crate::config::Problem) -> ApiError {
        let mut e = ApiError::new(ErrorCode::Config, &problem.in_file(path));
        e.file = Some(path.to_owned());
        (e.line, e.col) = (problem.line, problem.col);
        e
    }
}

/// An unreadable file is `io`, a bad `--var` is `usage`, the rest `config` (positioned at the first
/// problem; the message has them all).
/// A lint engine failure, with the codes the library's own errors get.
impl From<pgmig_lint::Error> for ApiError {
    fn from(e: pgmig_lint::Error) -> ApiError {
        use pgmig_lint::Error as Lint;
        let usage = ApiError::usage(e.to_string());
        let err = |code| ApiError { code, ..usage.clone() };
        match e {
            Lint::Io { path, .. } | Lint::Utf8 { path, .. } => err(ErrorCode::Io).at(&path, None),
            Lint::Split { path, source } => err(ErrorCode::Split).at(&path, Some(source.pos)),
            Lint::Load { path, pos, source } => err(ErrorCode::Load).at(&path, Some(pos)).sqlstate(&source),
            Lint::Migrate(e) => Error::Migrate(e).into(),
            Lint::Shadow(e) => Error::Shadow(e).into(),
            Lint::Inspect(e) => Error::Inspect(e).into(),
            Lint::Json(_) | Lint::UnknownRule { .. } | Lint::DuplicateRule { .. } | Lint::StatementRule { .. } | Lint::Git { .. } => usage,
        }
    }
}

impl From<&crate::config::ConfigError> for ApiError {
    fn from(e: &crate::config::ConfigError) -> ApiError {
        use crate::config::ConfigError;
        match e {
            ConfigError::Io { path, .. } => ApiError::new(ErrorCode::Io, e).at(path, None),
            ConfigError::Var { .. } | ConfigError::VarSyntax => ApiError::usage(e.to_string()),
            ConfigError::Invalid { path, problems } => {
                let mut err = ApiError::new(ErrorCode::Config, e).at(path, None);
                if let Some(p) = problems.first() {
                    (err.line, err.col) = (p.line, p.col);
                }
                err
            }
        }
    }
}

impl From<crate::config::ConfigError> for ApiError {
    fn from(e: crate::config::ConfigError) -> ApiError {
        ApiError::from(&e)
    }
}

impl From<&PatternError> for ApiError {
    fn from(e: &PatternError) -> ApiError {
        ApiError::new(ErrorCode::Pattern, e)
    }
}

impl From<PatternError> for ApiError {
    fn from(e: PatternError) -> ApiError {
        ApiError::from(&e)
    }
}

/// Whether `e` is about the files being loaded (a diagnostic) rather than about loading them
/// (a shadow that would not start, a request that names a database).
fn is_diagnostic(e: &Error) -> bool {
    match e {
        Error::Io { .. }
        | Error::NoSql { .. }
        | Error::Split { .. }
        | Error::Load { .. }
        | Error::ImportArgs { .. }
        | Error::ImportPlacement { .. }
        | Error::ImportMissing { .. }
        | Error::ImportEmpty { .. }
        | Error::ImportCycle { .. }
        | Error::MigrationImport { .. }
        | Error::Directive { .. }
        | Error::Command { .. }
        | Error::Remote { .. }
        | Error::Migrate(_)
        | Error::Checksum(_)
        | Error::CheckpointStale { .. }
        | Error::CheckpointMismatch { .. } => true,
        Error::NotSql
        | Error::MigrationDescription { .. }
        | Error::MigrationDirChanged { .. }
        | Error::Options(_)
        | Error::Webhook { .. }
        | Error::Conn(_)
        | Error::Shadow(_)
        | Error::Inspect(_)
        | Error::Plan(_)
        | Error::Apply { .. }
        | Error::Revisions(_)
        | Error::History(_)
        | Error::LockTimeout { .. }
        | Error::TxModeConflict { .. }
        | Error::Resume { .. }
        | Error::MigrationFailed { .. }
        | Error::AssertionFailed { .. }
        | Error::MigrationStep { .. }
        | Error::MigrationRecord { .. }
        | Error::MigrationApplied { .. }
        | Error::CheckpointUnreadable(_)
        | Error::CheckpointCovers { .. }
        | Error::Editor { .. }
        | Error::DirtyDatabase { .. }
        | Error::SchemaMigrationsDirty { .. }
        | Error::SchemaMigrationsMissingVersion { .. }
        | Error::SchemaMigrationsConflict { .. }
        | Error::SchemaMigrationsVersion { .. }
        | Error::NeedsForce { .. }
        | Error::DownBlocked { .. }
        | Error::PolicyDenied { .. }
        | Error::VerifyFailed { .. }
        | Error::VerifyStatement { .. }
        | Error::VerifySetup { .. }
        | Error::RenameSetup { .. }
        | Error::SavedPlan(_)
        | Error::PlanStale { .. }
        | Error::PlanStaleCopy { .. }
        | Error::PlanDiverged { .. } => false,
    }
}

/// [`crate::schema_diff`].
pub fn schema_diff(req: &DiffRequest) -> Result<DiffResponse, ApiError> {
    let d = crate::diff_sources(&req.from, &req.to, &req.shadow, &req.options, &req.options.plan_options())?;
    Ok(DiffResponse {
        sql: d.plan.to_sql(),
        plan: d.plan,
        changes: d.changes,
        skipped: d.skipped,
        hints: d.suggestions,
        unused_hints: d.unused_hints,
        warnings: d.warnings,
        uncompared_views: d.uncompared_views,
        sequence_warnings: d.sequence_warnings,
    })
}

/// [`crate::schema_inspect`].
pub fn schema_inspect(req: &InspectRequest) -> Result<InspectResponse, ApiError> {
    let (model, plan) = crate::inspect_source(&req.source, &req.shadow, &req.options)?;
    Ok(InspectResponse { sql: plan.to_sql(), plan, model })
}

/// [`crate::schema_fingerprint`].
pub fn schema_fingerprint(req: &FingerprintRequest) -> Result<FingerprintResponse, ApiError> {
    Ok(FingerprintResponse { fingerprint: crate::schema_fingerprint(&req.source, &req.shadow, &req.options)? })
}

/// [`crate::schema_stats`].
pub fn schema_stats(req: &StatsRequest) -> Result<StatsResponse, ApiError> {
    let stats = crate::schema_stats(&req.source, &req.shadow, &req.options)?;
    Ok(StatsResponse { openmetrics: stats.to_openmetrics(), stats })
}

/// [`crate::schema_diagram`].
pub fn schema_diagram(req: &DiagramRequest) -> Result<DiagramResponse, ApiError> {
    let diagram = crate::schema_diagram(&req.source, &req.shadow, &req.options, req.syntax)?;
    Ok(DiagramResponse { syntax: req.syntax, diagram })
}

/// [`crate::schema_validate`]: errors in the files are diagnostics; an `Err` means they could not
/// be checked.
pub fn schema_validate(req: &ValidateRequest) -> Result<ValidateResponse, ApiError> {
    match crate::schema_validate(&req.source, &req.shadow) {
        Ok(()) => Ok(ValidateResponse { diagnostics: vec![] }),
        Err(e) if is_diagnostic(&e) => Ok(ValidateResponse { diagnostics: vec![ApiError::from(&e)] }),
        Err(e) => Err(e.into()),
    }
}

/// [`crate::schema_test`].
pub fn schema_test(req: &SchemaTestRequest) -> Result<SchemaTestResponse, ApiError> {
    Ok(crate::schema_test(&req.desired, &req.tests, &req.shadow, &req.options)?)
}

/// [`crate::schema_fmt`].
pub fn schema_fmt(req: &FmtRequest) -> Result<FmtResponse, ApiError> {
    Ok(crate::schema_fmt(&req.source, req.check)?)
}

/// [`crate::migrate_hash`].
pub fn migrate_hash(req: &MigrateHashRequest) -> Result<MigrateHashResponse, ApiError> {
    let (sum, written) = crate::migrate_hash(&req.dir)?;
    Ok(MigrateHashResponse::new(req.dir.join(crate::SUM_FILE), &sum, written))
}

/// [`crate::migrate_validate`]: problems with the directory, its sum file or a migration are
/// diagnostics; an `Err` means they could not be checked (the shadow database would not start).
pub fn migrate_validate(req: &MigrateValidateRequest) -> Result<MigrateValidateResponse, ApiError> {
    match crate::migrate_validate(&req.dir, req.shadow.as_ref()) {
        Ok(()) => Ok(MigrateValidateResponse { diagnostics: vec![], replayed: req.shadow.is_some() }),
        Err(e) if is_diagnostic(&e) => Ok(MigrateValidateResponse { diagnostics: vec![ApiError::from(&e)], replayed: false }),
        Err(e) => Err(e.into()),
    }
}

/// `migrate lint` over files in memory: the report the command gives for a directory holding them.
/// Like it, this does not check the sum file, and a statement that fails in the shadow database is an
/// error.
///
/// Linting runs the migrations' SQL, and in pgmem that is this process: `COPY` reads and writes its
/// files, and nothing limits a statement's time or memory. Lint files you don't trust, such as a
/// stranger's pull request, only where they can do no harm.
pub fn migrate_lint_files(req: &MigrateLintFilesRequest) -> Result<MigrateLintFilesResponse, ApiError> {
    let base = req.base.iter().flat_map(|b| &b.files);
    if let Some((name, _)) = req.files.iter().chain(base).find(|(name, _)| name.contains('/')) {
        return Err(ApiError::usage(format!("{name:?} is a path: give the names of the files directly in the migration directory")));
    }
    let files = req
        .files
        .iter()
        .filter(|(name, _)| pgmig_migrate::is_read(name))
        .map(|(name, bytes)| {
            pgmig_migrate::File::new(name, bytes.as_slice())
                .map_err(|reason| Error::from(pgmig_migrate::Error::Name { path: req.dir.join(name), reason }))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let dir = crate::MigrationDir::in_memory(&req.dir, files, None).map_err(Error::from)?;
    let shadow = match &req.shadow {
        ShadowSpec::Pgmem => "pgmem",
        ShadowSpec::Postgres(dsn) => dsn,
    };
    Ok(crate::lint::lint_against(&dir, req.base.as_ref(), &req.config, &crate::lint::default_rules(), shadow, req.last)?)
}

/// `[lint.rules]` of a resolved `pgmig.toml` as the lint engine reads it. Levels were checked when
/// the file was read, so a bad one here is a `usage` error.
pub fn lint_config(settings: &crate::config::Settings) -> Result<crate::lint::LintConfig, ApiError> {
    use crate::lint::{Level, LintConfig, RuleConfig, StatementRule};
    let mut config = LintConfig::default();
    for (name, entry) in settings.lint_rules.iter().flatten() {
        let level =
            entry.level.as_deref().map(str::parse::<Level>).transpose().map_err(|e| ApiError::usage(format!("lint rule {name:?}: {e}")))?;
        config.set(name.clone(), RuleConfig { level, force: entry.force.unwrap_or(false), pattern: entry.pattern.clone() });
        let statement = &entry.statement;
        if *statement != crate::config::LintStatementSetting::default() {
            let patterns = |v: &Option<Vec<String>>| v.clone().unwrap_or_default();
            let rule = StatementRule {
                deny: patterns(&statement.deny),
                allow: patterns(&statement.allow),
                unless_before: patterns(&statement.unless_before),
                unless_after: patterns(&statement.unless_after),
                message: statement.message.clone(),
            };
            config.define(name.clone(), rule);
        }
    }
    Ok(config)
}

/// [`crate::migrate_test`].
pub fn migrate_test(req: &MigrateTestRequest) -> Result<MigrateTestResponse, ApiError> {
    Ok(crate::migrate_test(&req.dir, &req.tests, &req.shadow, &req.apply, &req.options)?)
}

/// [`crate::migrate_diff`].
pub fn migrate_diff(req: &MigrateDiffRequest) -> Result<MigrateDiffResponse, ApiError> {
    let res = crate::migrate_diff_with(&req.dir, &req.name, &req.to, &req.shadow, &req.options, req.editor.as_deref(), req.verify)?;
    let (file, version) = res.written.first().map(|w| (w.path.clone(), w.version.clone())).unzip();
    Ok(MigrateDiffResponse {
        file,
        version,
        files: res.written,
        sql: res.sql,
        plan: res.plan,
        changes: res.changes,
        skipped: res.skipped,
        hints: res.hints,
        unused_hints: res.unused_hints,
        warnings: res.warnings,
        uncompared_views: res.uncompared_views,
        sequence_warnings: res.sequence_warnings,
        edited: res.edited,
    })
}

/// [`crate::migrate_new`].
pub fn migrate_new(req: &MigrateNewRequest) -> Result<MigrateNewResponse, ApiError> {
    let new = crate::migrate_new(&req.dir, &req.name)?;
    Ok(MigrateNewResponse { file: new.path, version: new.version })
}

/// [`crate::migrate_import`].
pub fn migrate_import(req: &MigrateImportRequest) -> Result<MigrateImportResponse, ApiError> {
    Ok(crate::migrate_import(&req.dir, req.from, req.dry_run)?.into())
}

/// [`crate::migrate_apply`].
pub fn migrate_apply(req: &MigrateApplyRequest) -> Result<MigrateApplyResponse, ApiError> {
    Ok(crate::migrate_apply(&req.target, &req.dir, &req.options)?)
}

/// [`crate::migrate_rollout`]. Without a stage, or with one that has no database, a `usage` error.
pub fn migrate_rollout(req: &MigrateRolloutRequest) -> Result<MigrateRolloutResponse, ApiError> {
    if req.stages.is_empty() {
        return Err(ApiError::usage("a rollout needs at least one stage"));
    }
    if let Some(stage) = req.stages.iter().find(|s| s.databases.is_empty()) {
        return Err(ApiError::usage(format!("rollout stage {:?} has no database", stage.name)));
    }
    Ok(crate::migrate_rollout(&req.stages, &mut |_| {}))
}

/// [`crate::migrate_ls`].
pub fn migrate_ls(req: &MigrateLsRequest) -> Result<MigrateLsResponse, ApiError> {
    Ok(crate::migrate_ls(&req.dir, req.target.as_deref(), &req.revisions_schema)?)
}

/// [`crate::migrate_show`].
pub fn migrate_show(req: &MigrateShowRequest) -> Result<MigrateShowResponse, ApiError> {
    Ok(crate::migrate_show(&req.dir, &req.migration)?)
}

/// [`crate::migrate_edit`].
pub fn migrate_edit(req: &MigrateEditRequest) -> Result<MigrateEditResponse, ApiError> {
    Ok(crate::migrate_edit(&req.dir, &req.migration, &req.editor)?)
}

/// [`crate::migrate_rm`].
pub fn migrate_rm(req: &MigrateRmRequest) -> Result<MigrateRmResponse, ApiError> {
    Ok(crate::migrate_rm(&req.dir, &req.migration, &req.guard)?)
}

/// [`crate::migrate_rebase`].
pub fn migrate_rebase(req: &MigrateRebaseRequest) -> Result<MigrateRebaseResponse, ApiError> {
    Ok(crate::migrate_rebase(&req.dir, &req.migrations, &req.guard)?)
}

/// [`crate::migrate_checkpoint`].
pub fn migrate_checkpoint(req: &MigrateCheckpointRequest) -> Result<MigrateCheckpointResponse, ApiError> {
    Ok(crate::migrate_checkpoint(&req.dir, req.version.as_deref(), &req.shadow)?)
}

/// [`crate::migrate_baseline`].
pub fn migrate_baseline(req: &MigrateBaselineRequest) -> Result<MigrateBaselineResponse, ApiError> {
    let new = crate::migrate_baseline(&req.dir, &req.name, &req.target, &req.options)?;
    Ok(MigrateBaselineResponse { file: new.path, version: new.version })
}

/// [`crate::migrate_status`].
pub fn migrate_status(req: &MigrateStatusRequest) -> Result<MigrateStatusResponse, ApiError> {
    Ok(crate::migrate_status(&req.target, &req.dir, &req.revisions_schema)?)
}

/// [`crate::migrate_down`].
pub fn migrate_down(req: &MigrateDownRequest) -> Result<MigrateDownResponse, ApiError> {
    Ok(crate::migrate_down(&req.target, &req.dir, &req.shadow, &req.options, &req.down)?)
}

/// [`crate::migrate_set`].
pub fn migrate_set(req: &MigrateSetRequest) -> Result<MigrateSetResponse, ApiError> {
    Ok(crate::migrate_set(&req.target, &req.dir, &req.version, &req.options)?)
}

/// [`crate::drift_check`].
pub fn drift_check(req: &DriftCheckRequest) -> Result<DriftCheckResponse, ApiError> {
    Ok(crate::drift_check(&req.target, &req.expected()?, &req.shadow, &req.options)?)
}

/// [`crate::config::validate`]: problems with the file are diagnostics; an `Err` means it could
/// not be read.
pub fn config_validate(req: &ConfigValidateRequest) -> Result<ConfigValidateResponse, ApiError> {
    let vars = crate::config::Vars::new(req.vars.clone());
    let problems = crate::config::validate(&req.path, req.env.as_deref(), &vars)?;
    Ok(ConfigValidateResponse { diagnostics: problems.iter().map(|p| ApiError::config(&req.path, p)).collect() })
}

/// [`crate::schema_plan_apply`].
pub fn schema_plan_apply(req: &PlanApplyRequest) -> Result<PlanApplyResponse, ApiError> {
    let d = crate::plan_apply_changes(&req.target, &req.desired, &req.shadow, &req.options)?;
    if req.verify {
        crate::verify_plan_with(crate::Current::Model(&d.current), &d.plan, &d.to_full, &d.renames, &req.shadow, &req.options)?;
    }
    Ok(PlanApplyResponse {
        sql: d.plan.to_sql(),
        plan: d.plan,
        changes: d.changes,
        skipped: d.skipped,
        hints: d.suggestions,
        unused_hints: d.unused_hints,
        warnings: d.warnings,
        uncompared_views: d.uncompared_views,
        sequence_warnings: d.sequence_warnings,
    })
}

/// [`crate::schema_plan_clean`].
pub fn schema_plan_clean(req: &CleanPlanRequest) -> Result<CleanPlanResponse, ApiError> {
    let c = crate::schema_plan_clean(&req.target, &req.options)?;
    Ok(CleanPlanResponse {
        database: c.database,
        server_address: c.server_address,
        local: c.local,
        sql: c.plan.to_sql(),
        plan: c.plan,
        changes: c.changes,
        kept: c.kept,
    })
}

/// [`crate::edit_sql`] on the plan's SQL, then [`crate::plan_from_sql`] on what was saved.
pub fn edit_plan(req: &EditPlanRequest) -> Result<EditPlanResponse, ApiError> {
    let sql = crate::edit_sql(&req.plan.to_sql(), &req.editor)?;
    Ok(EditPlanResponse { plan: crate::plan_from_sql(&sql)?, sql })
}

/// [`crate::schema_plan_saved`].
pub fn schema_plan(req: &SchemaPlanRequest) -> Result<SavedPlan, ApiError> {
    Ok(crate::schema_plan_saved(&req.target, &req.desired, &req.shadow, &req.options, req.verify)?)
}

/// [`crate::check_plan_policy`].
pub fn check_policy(req: &CheckPolicyRequest) -> Result<(), ApiError> {
    Ok(crate::check_plan_policy(&req.policy, &req.plan)?)
}

/// [`crate::check_saved`]: refuses a plan that is malformed or stale, and changes nothing.
pub fn schema_check_saved(req: &ApplySavedRequest) -> Result<(), ApiError> {
    Ok(crate::check_saved(&req.target, &req.plan)?)
}

/// [`crate::check_plan_policy`], then [`crate::apply_saved`].
pub fn apply_saved(req: &ApplySavedRequest) -> Result<ApplySavedResponse, ApiError> {
    crate::check_plan_policy(&req.policy, &req.plan.plan)?;
    Ok(crate::apply_saved(&req.target, &req.plan)?)
}

/// [`crate::schema_verify`].
pub fn schema_verify(req: &VerifyRequest) -> Result<(), ApiError> {
    Ok(crate::schema_verify(&req.target, &req.desired, &req.plan, &req.shadow, &req.options)?)
}

/// [`crate::check_plan_policy`], then [`crate::apply`].
pub fn apply(req: &ApplyRequest) -> Result<ApplyResponse, ApiError> {
    crate::check_plan_policy(&req.policy, &req.plan)?;
    Ok(crate::apply(&req.target, &req.plan)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Filter;
    use pgmig_model::QualName;

    fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(v: &T) -> String {
        let json = serde_json::to_string(v).expect("serialize");
        let back: T = serde_json::from_str(&json).expect(&json);
        assert_eq!(&back, v, "{json}");
        json
    }

    fn options() -> Options {
        Options { filter: Filter::parse(&["app"], &["app.tmp_*"]).expect("patterns"), schema: Some("app".into()), ..Options::default() }
    }

    fn plan() -> Plan {
        Plan { statements: vec!["CREATE SCHEMA app".into()], ..Plan::default() }
    }

    #[test]
    fn requests_round_trip() {
        let sql = Source::Sql("schema/".into());
        let db = Source::Database("postgres://localhost/db".into());
        let pg = ShadowSpec::Postgres("host=localhost dbname=shadow".into());
        let merged = Source::Merged(vec![Source::Command(vec!["dump".into(), "--all".into()]), sql.clone()]);
        let json = round_trip(&ValidateRequest { source: merged, shadow: ShadowSpec::Pgmem });
        assert!(
            json.contains(r#"{"kind":"merged","data":[{"kind":"command","data":["dump","--all"]},{"kind":"sql","data":"schema/"}]}"#),
            "{json}"
        );
        round_trip(&DiffRequest { from: db.clone(), to: sql.clone(), shadow: pg.clone(), options: options() });
        round_trip(&InspectRequest { source: db.clone(), shadow: ShadowSpec::Pgmem, options: Options::default() });
        round_trip(&FingerprintRequest { source: db, shadow: pg.clone(), options: options() });
        let req: FingerprintRequest = serde_json::from_str(r#"{"source":{"kind":"sql","data":"s.sql"}}"#).expect("request");
        assert_eq!((req.shadow, req.options), (ShadowSpec::Pgmem, Options::default()));
        round_trip(&ValidateRequest { source: sql.clone(), shadow: pg.clone() });
        round_trip(&StatsRequest { source: sql.clone(), shadow: pg.clone(), options: options() });
        let diagram = DiagramRequest { source: sql.clone(), shadow: pg.clone(), options: options(), syntax: DiagramSyntax::Graphviz };
        let json = round_trip(&diagram);
        assert!(json.ends_with(r#""syntax":"graphviz"}"#), "{json}");
        let req: DiagramRequest = serde_json::from_str(r#"{"source":{"kind":"sql","data":"s.sql"}}"#).expect("request");
        assert_eq!(req.syntax, DiagramSyntax::Mermaid);
        round_trip(&FmtRequest { source: sql.clone(), check: true });
        let req: FmtRequest = serde_json::from_str(r#"{"source":{"kind":"sql","data":"s.sql"}}"#).expect("request");
        assert!(!req.check);
        round_trip(&PlanApplyRequest { target: "host=localhost".into(), desired: sql, shadow: pg, options: options(), verify: false });
        round_trip(&PlanApplyRequest {
            target: "t".into(),
            desired: Source::Sql("s.sql".into()),
            shadow: ShadowSpec::Pgmem,
            options: Options::default(),
            verify: true,
        });
        round_trip(&VerifyRequest {
            target: "t".into(),
            desired: Source::Sql("s.sql".into()),
            plan: plan(),
            shadow: ShadowSpec::Pgmem,
            options: Options::default(),
        });
        let json = round_trip(&ApplyRequest { target: "host=localhost".into(), plan: plan(), policy: StatementPolicy::default() });
        assert!(!json.contains("policy"), "{json}");
        let policy: StatementPolicy =
            serde_json::from_str(r#"{"rules":{"cap":{"max_statements":2,"between":"08:00-18:00"}}}"#).expect("policy");
        round_trip(&ApplyRequest { target: "host=localhost".into(), plan: plan(), policy: policy.clone() });
        round_trip(&CheckPolicyRequest { plan: plan(), policy });
        round_trip(&SchemaPlanRequest {
            target: "t".into(),
            desired: Source::Sql("s.sql".into()),
            shadow: ShadowSpec::Pgmem,
            options: options(),
            verify: true,
        });
        round_trip(&CleanPlanRequest { target: "host=localhost".into(), options: options() });
        let req: CleanPlanRequest = serde_json::from_str(r#"{"target":"host=localhost"}"#).expect("request");
        assert_eq!(req.options, Options::default());
        let test_options = SqlTestOptions { run: Some("^users".into()), parallel: Some(2) };
        round_trip(&SchemaTestRequest {
            desired: Source::Sql("s.sql".into()),
            tests: vec!["tests/".into()],
            shadow: pg_spec(),
            options: test_options.clone(),
        });
        round_trip(&MigrateTestRequest {
            dir: "migrations".into(),
            tests: vec!["tests/".into()],
            shadow: pg_spec(),
            apply: ApplyOptions::default(),
            options: test_options,
        });
        let req: MigrateTestRequest = serde_json::from_str(r#"{"dir":"m","tests":["t"]}"#).expect("request");
        assert_eq!((req.shadow, req.apply, req.options), (ShadowSpec::Pgmem, ApplyOptions::default(), SqlTestOptions::default()));
        round_trip(&MigrateHashRequest { dir: "migrations".into() });
        round_trip(&MigrateValidateRequest { dir: "migrations".into(), shadow: None });
        round_trip(&MigrateValidateRequest { dir: "migrations".into(), shadow: Some(pg_spec()) });
        let migrations = Source::Migrations("migrations".into());
        let json = round_trip(&MigrateDiffRequest {
            dir: "migrations".into(),
            name: "add_users".into(),
            to: migrations.clone(),
            shadow: pg_spec(),
            options: options(),
            editor: None,
            verify: false,
        });
        assert!(!json.contains("editor") && !json.contains("verify"), "{json}");
        round_trip(&MigrateDiffRequest {
            dir: "m".into(),
            name: "x".into(),
            to: migrations.clone(),
            shadow: ShadowSpec::Pgmem,
            options: Options::default(),
            editor: Some(vec!["code".into(), "-w".into()]),
            verify: true,
        });
        round_trip(&EditPlanRequest { plan: plan(), editor: vec!["vi".into()] });
        assert!(json.contains(r#""to":{"kind":"migrations","data":"migrations"}"#), "{json}");
        round_trip(&MigrateNewRequest { dir: "migrations".into(), name: "x".into() });
        let req: MigrateDiffRequest =
            serde_json::from_str(r#"{"dir":"m","name":"x","to":{"kind":"sql","data":"s.sql"}}"#).expect("request");
        assert_eq!((req.shadow, req.options), (ShadowSpec::Pgmem, Options::default()));
        assert!(serde_json::from_str::<MigrateNewRequest>(r#"{"dir":"m","name":"x","x":1}"#).is_err());
    }

    fn pg_spec() -> ShadowSpec {
        ShadowSpec::Postgres("host=localhost dbname=shadow".into())
    }

    #[test]
    fn migrate_requests_default_and_refuse_unknown_fields() {
        let req: MigrateValidateRequest = serde_json::from_str(r#"{"dir":"m"}"#).expect("request");
        assert_eq!(req, MigrateValidateRequest { dir: "m".into(), shadow: None });
        let req: MigrateValidateRequest = serde_json::from_str(r#"{"dir":"m","shadow":{"kind":"pgmem"}}"#).expect("request");
        assert_eq!(req.shadow, Some(ShadowSpec::Pgmem));
        assert!(serde_json::from_str::<MigrateValidateRequest>(r#"{"dir":"m","shadows":{"kind":"pgmem"}}"#).is_err());
        assert!(serde_json::from_str::<MigrateHashRequest>(r#"{"dir":"m","x":1}"#).is_err());
    }

    #[test]
    fn checksum_errors_name_their_file() {
        let e = ApiError::from(&Error::Checksum(ChecksumError::Edited { file: "m/2_b.sql".into() }));
        assert_eq!((e.code, e.file.as_deref()), (ErrorCode::FileEdited, Some(std::path::Path::new("m/2_b.sql"))));
        let malformed = ChecksumError::Malformed { path: "m/pgmig.sum".into(), line: 3, reason: "expected <file> h1:<hash>" };
        let e = ApiError::from(&Error::Checksum(malformed));
        assert_eq!((e.code, e.line), (ErrorCode::SumMalformed, Some(3)));
        assert_eq!(e.message, "m/pgmig.sum:3: expected <file> h1:<hash>");
        let name = pgmig_migrate::Error::Name { path: "m/x.sql".into(), reason: pgmig_migrate::NameError::NoVersion };
        let e = ApiError::from(&Error::Migrate(name));
        assert_eq!((e.code, e.file.as_deref()), (ErrorCode::MigrationName, Some(std::path::Path::new("m/x.sql"))));
        assert!(is_diagnostic(&Error::Checksum(ChecksumError::SumEdited { path: "m/pgmig.sum".into() })));
    }

    #[test]
    fn responses_round_trip() {
        let changes = vec![
            Change::CreateSchema("app".into()),
            Change::SetNotNull { table: QualName::new("app", "t"), column: "id".into(), ancestors: vec![] },
        ];
        let skipped = vec![Skipped {
            kind: crate::ChangeKind::DropSchema,
            object: "old".into(),
            statement: Some("DROP SCHEMA old".into()),
            because: Some(crate::SkipCause { kind: crate::ChangeKind::DropTable, object: "old.t".into() }),
        }];
        let hints = vec![Suggestion {
            directive: "-- pgmig:rename column public.t.a b".into(),
            message: "column public.t.a is dropped and column b of the same type (text) is added".into(),
        }];
        let unused_hints = vec![UnusedHint {
            directive: "-- pgmig:rename table public.old new".into(),
            file: "schema.sql".into(),
            line: 3,
            column: 1,
            reason: "table public.old does not exist in the current schema".into(),
        }];
        let json = round_trip(&DiffResponse {
            plan: plan(),
            sql: plan().to_sql(),
            changes: changes.clone(),
            skipped: skipped.clone(),
            hints: hints.clone(),
            unused_hints: unused_hints.clone(),
            warnings: vec![],
            uncompared_views: vec![],
            sequence_warnings: vec![],
        });
        assert!(
            json.contains(r#""hints":[{"directive":"-- pgmig:rename column public.t.a b","message":"column public.t.a is dropped"#)
                && json.contains(r#""unused_hints":[{"directive":"-- pgmig:rename table public.old new","file":"schema.sql","line":3,"column":1,"reason":"#),
            "{json}"
        );
        assert!(
            json.contains(r#""skipped":[{"kind":"drop_schema","object":"old","statement":"DROP SCHEMA old","because":{"kind":"drop_table","object":"old.t"}}]"#),
            "{json}"
        );
        round_trip(&InspectResponse { plan: plan(), sql: plan().to_sql(), model: Model::empty_database() });
        let fp = FingerprintResponse { fingerprint: crate::fingerprint(&Model::empty_database()) };
        assert_eq!(round_trip(&fp), format!(r#"{{"fingerprint":"{}"}}"#, fp.fingerprint));
        round_trip(&PlanApplyResponse {
            plan: plan(),
            sql: plan().to_sql(),
            changes,
            skipped,
            hints,
            unused_hints,
            warnings: vec![],
            uncompared_views: vec![],
            sequence_warnings: vec![],
        });
        round_trip(&ApplyReport { batches: 2, statements: 5, non_transactional: 1 });
        round_trip(&MigrateDiffResponse {
            file: Some("m/1_a.sql".into()),
            version: Some("1".into()),
            files: vec![crate::NewMigration { path: "m/1_a.sql".into(), version: "1".into() }],
            plan: plan(),
            sql: plan().to_sql(),
            changes: vec![],
            skipped: vec![],
            hints: vec![],
            unused_hints: vec![],
            warnings: vec![],
            uncompared_views: vec![],
            sequence_warnings: vec![],
            edited: true,
        });
        round_trip(&EditPlanResponse { plan: plan(), sql: plan().to_sql() });
        round_trip(&MigrateNewResponse { file: "m/1_a.sql".into(), version: "1".into() });
        let load = ApiError {
            code: ErrorCode::Load,
            message: "b.sql:3:1: type \"nosuchtype\" does not exist (SQLSTATE 42704)".into(),
            sqlstate: Some("42704".into()),
            file: Some("b.sql".into()),
            line: Some(3),
            col: Some(1),
            apply: None,
            migration: None,
            verify: None,
        };
        round_trip(&ValidateResponse { diagnostics: vec![load.clone()] });
        round_trip(&MigrateValidateResponse { diagnostics: vec![load.clone()], replayed: false });
        let sum = SumFile::from_lines(vec![crate::SumLine { file: "1_a.sql".into(), hash: "x".into() }]);
        let res = round_trip(&MigrateHashResponse::new("m/pgmig.sum".into(), &sum, true));
        assert!(res.contains(r#""files":[{"file":"1_a.sql","hash":"h1:x"}]"#), "{res}");
        round_trip(&load);
    }

    #[test]
    fn requests_default_their_shadow_and_options() {
        let req: DiffRequest =
            serde_json::from_str(r#"{"from":{"kind":"database","data":"host=a"},"to":{"kind":"sql","data":"s.sql"}}"#).expect("request");
        assert_eq!(req.shadow, ShadowSpec::Pgmem);
        assert_eq!(req.options, Options::default());
        let req: InspectRequest =
            serde_json::from_str(r#"{"source":{"kind":"sql","data":"s.sql"},"options":{"schema":"app"}}"#).expect("request");
        assert_eq!(req.options, Options { filter: Filter::default(), schema: Some("app".into()), ..Options::default() });
    }

    /// Request JSON is part of pgmig's interface: a change here must be deliberate.
    #[test]
    fn request_json_is_pinned() {
        let req = DiffRequest {
            from: Source::Database("host=a".into()),
            to: Source::Sql("s.sql".into()),
            shadow: ShadowSpec::Pgmem,
            options: options(),
        };
        assert_eq!(
            serde_json::to_string(&req).expect("serialize"),
            r#"{"from":{"kind":"database","data":"host=a"},"to":{"kind":"sql","data":"s.sql"},"shadow":{"kind":"pgmem"},"options":{"filter":{"include":["app"],"exclude":["app.tmp_*"]},"schema":"app"}}"#
        );
        let err = ApiError::from(&Error::NotSql);
        assert_eq!(
            serde_json::to_string(&err).expect("serialize"),
            r#"{"code":"not_sql","message":"this command takes SQL files or a directory, not a database","sqlstate":null,"file":null,"line":null,"col":null,"apply":null}"#
        );
    }

    #[test]
    fn error_codes_serialize_as_their_names() {
        use ErrorCode::*;
        for code in [
            Io,
            NotSql,
            NoSql,
            Split,
            Load,
            ImportArgs,
            ImportPlacement,
            ImportMissing,
            ImportEmpty,
            ImportCycle,
            MigrationImport,
            Conn,
            Shadow,
            Inspect,
            Plan,
            Apply,
            Pattern,
            Usage,
            MigrationName,
            NoMigrations,
            SumMissing,
            SumMalformed,
            SumEdited,
            FileEdited,
            FileInserted,
            FileDeleted,
            FileNotHashed,
            FileReordered,
            Config,
            Directive,
            RenameHint,
            Revisions,
            RevisionEdited,
            HistoryMissing,
            HistoryChanged,
            OutOfOrder,
            LockTimeout,
            TxModeConflict,
            Resume,
            AssertionFailed,
            Migration,
            MigrationNotFound,
            MigrationAmbiguous,
            MigrationApplied,
            CheckpointStale,
            CheckpointMismatch,
            CheckpointCovers,
            Editor,
            Command,
            Remote,
            Webhook,
            DirtyDatabase,
            SchemaMigrationsDirty,
            SchemaMigrationsMissing,
            SchemaMigrationsConflict,
            SchemaMigrationsVersion,
            NeedsForce,
            DownBlocked,
            PolicyDenied,
        ] {
            assert_eq!(serde_json::to_string(&code).expect("serialize"), format!("\"{}\"", code.as_str()));
        }
    }

    #[test]
    fn errors_carry_their_position_and_sqlstate() {
        let server = || pgmig_conn::Error { code: Some("42704".into()), message: "type \"x\" does not exist".into(), position: Some(9) };
        let load = Error::Load { path: "b.sql".into(), pos: pgmig_sql::Pos { line: 4, col: 8 }, source: server() };
        let e = ApiError::from(&load);
        assert_eq!((e.code, e.sqlstate.as_deref()), (ErrorCode::Load, Some("42704")));
        assert_eq!((e.file.as_deref(), e.line, e.col), (Some(std::path::Path::new("b.sql")), Some(4), Some(8)));
        assert_eq!(e.message, load.to_string());
        assert!(is_diagnostic(&load));
        let apply = Error::Apply {
            statement_index: Some(0),
            statement: "SELECT 1".into(),
            source: server(),
            committed_batches: 0,
            committed_outside_transaction: 0,
            outside_transaction: false,
        };
        let e = ApiError::from(&apply);
        assert_eq!((e.code, e.sqlstate.as_deref(), e.file), (ErrorCode::Apply, Some("42704"), None));
        assert!(!is_diagnostic(&apply));
        let pattern = Filter::parse(&["policy:x.v"], &[] as &[&str]).expect_err("bad pattern");
        assert_eq!(ApiError::from(&pattern).code, ErrorCode::Pattern);
    }

    #[test]
    fn apply_errors_are_structured() {
        let apply = |statement_index, statement: &str, code: Option<&str>| {
            let source = pgmig_conn::Error { code: code.map(Into::into), message: "boom".into(), position: None };
            let e = Error::Apply {
                statement_index,
                statement: statement.into(),
                source,
                committed_batches: 2,
                committed_outside_transaction: 0,
                outside_transaction: false,
            };
            serde_json::to_string(&ApiError::from(&e)).expect("serialize")
        };
        let tail = |index: &str, statement: &str, outcome: &str| {
            format!(r#""apply":{{"statement_index":{index},"statement":"{statement}","committed_batches":2,"outcome":"{outcome}"}}}}"#)
        };
        let json = apply(Some(3), "SELECT 1", Some("42P01"));
        assert!(json.contains(r#""code":"apply","#) && json.contains(r#""sqlstate":"42P01""#), "{json}");
        assert!(json.ends_with(&tail("3", "SELECT 1", "rolled_back")), "{json}");
        assert!(apply(None, "COMMIT", Some("40001")).ends_with(&tail("null", "COMMIT", "rolled_back")));
        assert!(apply(None, "COMMIT", None).ends_with(&tail("null", "COMMIT", "unknown")));
        assert!(apply(None, "BEGIN", None).ends_with(&tail("null", "BEGIN", "not_started")));
    }

    #[test]
    fn migrate_apply_requests_default_their_options() {
        let req: MigrateApplyRequest = serde_json::from_str(r#"{"target":"host=a","dir":"m"}"#).expect("request");
        assert_eq!(req.options, ApplyOptions::default());
        let req: MigrateApplyRequest =
            serde_json::from_str(r#"{"target":"host=a","dir":"m","options":{"tx_mode":"none","exec_order":"linear-skip","lock":false}}"#)
                .expect("request");
        assert_eq!(
            (req.options.tx_mode, req.options.exec_order, req.options.lock),
            (crate::TxMode::None, crate::ExecOrder::LinearSkip, false)
        );
        round_trip(&req);
        assert!(serde_json::from_str::<MigrateApplyRequest>(r#"{"target":"h","dir":"m","options":{"txmode":"none"}}"#).is_err());
        assert_eq!(ApplyOptions::default().lock_name(), "pgmig:pgmig");
    }

    #[test]
    fn a_rollout_needs_a_database_in_every_stage() {
        for stages in ["[]", r#"[{"name":"s","databases":[]}]"#] {
            let req: MigrateRolloutRequest = serde_json::from_str(&format!(r#"{{"stages":{stages}}}"#)).expect("request");
            assert_eq!(migrate_rollout(&req).expect_err("usage").code, ErrorCode::Usage);
        }
    }

    #[test]
    fn migration_errors_are_structured() {
        let source = pgmig_conn::Error { code: Some("42P01".into()), message: "boom".into(), position: None };
        let e = Error::MigrationFailed {
            path: "m/2_b.sql".into(),
            pos: pgmig_sql::Pos { line: 3, col: 1 },
            statement_index: 1,
            statement: "INSERT INTO nope VALUES (1)".into(),
            source: Box::new(source),
            outcome: MigrationOutcome::FileRolledBack,
            applied_files: 1,
            report: Box::default(),
        };
        let json = serde_json::to_value(ApiError::from(&e)).expect("serialize");
        assert_eq!((json["code"].as_str(), json["sqlstate"].as_str(), json["line"].as_u64()), (Some("migration"), Some("42P01"), Some(3)));
        assert_eq!(json["migration"]["outcome"], "file_rolled_back");
        assert_eq!(json["migration"]["statement_index"], 1);
        assert_eq!(
            e.to_string(),
            "m/2_b.sql:3:1: boom (SQLSTATE 42P01)\nthe file's transaction was rolled back; 1 earlier file of this run stays applied"
        );
        // Other errors leave the field out.
        assert!(serde_json::to_value(ApiError::from(&Error::NotSql)).expect("serialize").get("migration").is_none());
    }

    #[test]
    fn maintenance_requests_default_and_refuse_unknown_fields() {
        let req: MigrateLsRequest = serde_json::from_str(r#"{"dir":"m"}"#).expect("request");
        assert_eq!((req.target, req.revisions_schema.as_str()), (None, "pgmig"));
        let req: MigrateRmRequest = serde_json::from_str(r#"{"dir":"m","migration":"1"}"#).expect("request");
        assert_eq!(req.guard, Guard::default());
        let req: MigrateRebaseRequest =
            serde_json::from_str(r#"{"dir":"m","migrations":["1"],"guard":{"target":"host=a","force":true}}"#).expect("request");
        assert_eq!((req.guard.target.as_deref(), req.guard.force, req.guard.revisions_schema.as_str()), (Some("host=a"), true, "pgmig"));
        round_trip(&req);
        round_trip(&MigrateEditRequest { dir: "m".into(), migration: "1".into(), editor: vec!["code".into(), "-w".into()] });
        round_trip(&MigrateShowRequest { dir: "m".into(), migration: "1_a.sql".into() });
        assert!(serde_json::from_str::<MigrateRmRequest>(r#"{"dir":"m","migration":"1","force":true}"#).is_err());
        assert!(serde_json::from_str::<MigrateRmRequest>(r#"{"dir":"m","migration":"1","guard":{"forced":true}}"#).is_err());
        assert!(serde_json::from_str::<MigrateLsRequest>(r#"{"dir":"m","url":"x"}"#).is_err());
        let req: MigrateStatusRequest = serde_json::from_str(r#"{"target":"host=a","dir":"m"}"#).expect("request");
        assert_eq!(req.revisions_schema, "pgmig");
        let req: MigrateSetRequest =
            serde_json::from_str(r#"{"target":"host=a","dir":"m","version":"2","options":{"force":true}}"#).expect("request");
        assert_eq!(req.options, SetOptions { force: true, ..SetOptions::default() });
        round_trip(&req);
        assert!(serde_json::from_str::<MigrateSetRequest>(r#"{"target":"h","dir":"m","version":"2","force":true}"#).is_err());
        let req: MigrateCheckpointRequest = serde_json::from_str(r#"{"dir":"m"}"#).expect("request");
        assert_eq!((req.version.as_deref(), &req.shadow), (None, &ShadowSpec::Pgmem));
        round_trip(&req);
        assert!(ApplyOptions::default().checkpoints);
        let req: MigrateBaselineRequest = serde_json::from_str(r#"{"dir":"m","name":"base","target":"host=a"}"#).expect("request");
        assert_eq!(req.options, Options::default());
        round_trip(&req);
        let req: MigrateApplyRequest =
            serde_json::from_str(r#"{"target":"h","dir":"m","options":{"baseline":"1","allow_dirty":true}}"#).expect("request");
        assert_eq!((req.options.baseline.as_deref(), req.options.allow_dirty), (Some("1"), true));
        let e = ApiError::from(&Error::Migrate(pgmig_migrate::Error::NotFound { dir: "m".into(), key: "9".into() }));
        assert_eq!(e.code, ErrorCode::MigrationNotFound);
        let e =
            ApiError::from(&Error::MigrationApplied { path: "m/1_a.sql".into(), table: "pgmig.pgmig_revisions".into(), partial: false });
        assert_eq!((e.code, e.file.as_deref()), (ErrorCode::MigrationApplied, Some(std::path::Path::new("m/1_a.sql"))));
    }

    #[test]
    fn responses_carry_the_rendered_script() {
        let json = serde_json::to_value(DiffResponse {
            plan: plan(),
            sql: plan().to_sql(),
            changes: vec![],
            skipped: vec![],
            hints: vec![],
            unused_hints: vec![],
            warnings: vec![],
            uncompared_views: vec![],
            sequence_warnings: vec![],
        })
        .expect("serialize");
        assert_eq!(json["sql"], "CREATE SCHEMA app;\n");
    }

    #[test]
    fn options_name_the_kinds_they_skip() {
        let src = r#"{"kind":"sql","data":"s.sql"}"#;
        let json = format!(r#"{{"from":{src},"to":{src},"options":{{"skip":["drop_table","drop_column"]}}}}"#);
        let req: DiffRequest = serde_json::from_str(&json).expect("request");
        assert_eq!(req.options.skip, [crate::ChangeKind::DropTable, crate::ChangeKind::DropColumn]);
        assert!(round_trip(&req).contains(r#""skip":["drop_table","drop_column"]"#));
        let json = format!(r#"{{"from":{src},"to":{src},"options":{{"skip":["drop_tables"]}}}}"#);
        let err = serde_json::from_str::<DiffRequest>(&json).expect_err("unknown kind");
        assert!(err.to_string().contains("unknown variant `drop_tables`"), "{err}");
    }

    #[test]
    fn options_carry_if_exists_and_cascade_and_leave_them_out_when_false() {
        let src = r#"{"kind":"sql","data":"s.sql"}"#;
        let json = format!(r#"{{"from":{src},"to":{src},"options":{{"if_exists":true,"cascade":true}}}}"#);
        let req: DiffRequest = serde_json::from_str(&json).expect("request");
        assert!(req.options.if_exists && req.options.cascade && !req.options.concurrent_indexes);
        let plan = req.options.plan_options();
        assert!(plan.if_exists && plan.cascade);
        let out = round_trip(&req);
        assert!(out.contains(r#""if_exists":true"#) && out.contains(r#""cascade":true"#), "{out}");
        let plain = round_trip(&DiffRequest { options: Options::default(), ..req });
        assert!(!plain.contains("if_exists") && !plain.contains("cascade"), "{plain}");
    }

    /// A typo in a request must fail, not fall back to a default that manages everything.
    #[test]
    fn requests_refuse_unknown_fields() {
        let src = r#"{"kind":"sql","data":"s.sql"}"#;
        let cases = [
            format!(r#"{{"from":{src},"to":{src},"option":{{"schema":"app"}}}}"#),
            format!(r#"{{"from":{src},"to":{src},"options":{{"scheme":"app"}}}}"#),
            format!(r#"{{"from":{src},"to":{src},"options":{{"filter":{{"includes":["app"]}}}}}}"#),
            format!(r#"{{"from":{src},"to":{src},"shadow":{{"kind":"pgmem","extra":1}}}}"#),
            format!(r#"{{"from":{{"kind":"sql","data":"s.sql","extra":1}},"to":{src}}}"#),
        ];
        for json in &cases {
            let err = serde_json::from_str::<DiffRequest>(json).expect_err(json);
            let msg = err.to_string();
            assert!(msg.contains("unknown field") || msg.contains("expected \"kind\" or \"data\""), "{json}: {msg}");
        }
        let one = |json: &str| serde_json::from_str::<InspectRequest>(json).expect_err(json);
        one(&format!(r#"{{"source":{src},"shadows":"pgmem"}}"#));
        let json = format!(r#"{{"source":{src},"shadows":"pgmem"}}"#);
        assert!(serde_json::from_str::<ValidateRequest>(&json).is_err());
        let json = format!(r#"{{"target":"h=a","desired":{src},"option":{{}}}}"#);
        assert!(serde_json::from_str::<PlanApplyRequest>(&json).is_err());
        assert!(serde_json::from_str::<ApplyRequest>(r#"{"target":"h=a","plan":{"statements":[],"commit_after":null},"x":1}"#).is_err());
        assert!(serde_json::from_str::<ApplyRequest>(r#"{"target":"h=a","plan":{"statements":[],"commit_after":null,"x":1}}"#).is_err());
    }

    /// Without the `shadow` feature, asking for the embedded shadow is a `shadow` error that names
    /// the feature, and a Postgres shadow spec still parses.
    #[cfg(not(feature = "shadow"))]
    #[test]
    fn pgmem_shadow_without_the_feature_is_a_shadow_error() {
        let err = match crate::ShadowSpec::Pgmem.open() {
            Ok(_) => panic!("pgmem shadow without the feature must be refused"),
            Err(e) => e,
        };
        let api = ApiError::from(&err);
        assert_eq!(api.code, ErrorCode::Shadow);
        assert!(api.message.contains("not included in this build"), "{}", api.message);
        assert_eq!(crate::ShadowSpec::parse("host=db dbname=shadow"), crate::ShadowSpec::Postgres("host=db dbname=shadow".into()));
    }
}
