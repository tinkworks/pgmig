//! `drift check`: compare a live database with what it should be, and print the plan that brings it
//! back.
//!
//! What it should be is either a migration directory at the version the database's revisions table
//! records, or any [`Source`]: desired-state SQL, a migration directory replayed to its newest file,
//! or another database. With a migration directory, the directory is replayed in a fresh shadow
//! database exactly as far as the history says it was applied, in the order the files ran (the rows'
//! execution times, the version breaking ties; version order when a row has no time, as `migrate
//! apply --exec-order non-linear` can run an older file last): every file with a
//! complete row (baselines included: their file is the state they recorded), and of a file that
//! stopped part way only the statements its row records as applied. Files without a row are pending:
//! listed, not replayed, not drift. The history is checked as `migrate status` checks it; each
//! problem (an applied file edited or missing, a failed or interrupted file, a statement left in
//! flight, a row edited by hand, a file out of order, a directory that does not match its sum file)
//! is reported with how to recover, and counts as drift.
//!
//! The live database and the expected state are compared as `schema diff` compares them, for the
//! objects the options manage, under the diff policy (skipped changes are reported and are not
//! drift), the rows of tables declared with `-- pgmig:data` included when the expected state is
//! desired-state SQL. The names of `NOT NULL` constraints are not compared with a migration directory's: a
//! database that was upgraded to Postgres 18 has others than a replay. The plan turns the live database into the
//! expected state; it will be executed, so it is always schema-qualified. Changes the planner cannot plan are listed in
//! [`DriftCheck::unsupported`] instead of failing the command; the plan is then empty.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::migrate_status::{StatusIssue, read_status};
use crate::same_views::same_views_in;
use crate::{
    Change, Conn, Desired, MigrationDir, Opened, Options, Plan, PlanOptions, Result, Shadow, ShadowSpec, Skipped, Source, UncomparedView,
    check_no_imports, diff_with_casts, inspect, migrate_apply, plan_with, reference_data, split_migration,
};

/// What a live database is compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    /// A migration directory, at the version the database's revisions table records.
    Applied(PathBuf),
    /// Any state: SQL files, a migration directory replayed to its newest file, another database.
    Source(Source),
}

/// What [`drift_check`] found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftCheck {
    /// The database is not as expected: there are changes to make (not counting those the policy
    /// skips), or the history has problems.
    pub drifted: bool,
    /// The changes that turn the live database into the expected state.
    pub changes: Vec<Change>,
    /// The changes the policy (`skip`) left out of the plan.
    #[serde(default)]
    pub skipped: Vec<Skipped>,
    /// The plan that turns the live database into the expected state (schema-qualified). Empty
    /// when some change cannot be planned ([`DriftCheck::unsupported`]).
    pub plan: Plan,
    /// `plan` rendered as a SQL script ([`Plan::to_sql`]).
    pub sql: String,
    /// One message per change the planner cannot plan; they are in `changes` too.
    #[serde(default)]
    pub unsupported: Vec<String>,
    /// Views counted as changed because they could not be compared ([`crate::same_views`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncompared_views: Vec<UncomparedView>,
    /// With a migration directory: what its history says. Null for any other expected state.
    pub history: Option<DriftHistory>,
}

/// The history part of [`DriftCheck`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftHistory {
    pub dir: PathBuf,
    /// The revisions table; null when the database has none (nothing applied: the expected state is
    /// an empty database).
    pub revisions_table: Option<String>,
    /// The newest version recorded as complete; null when none is.
    pub current: Option<String>,
    /// The files replayed to build the expected state, in order.
    pub replayed: Vec<String>,
    /// The files of these that are replayed only in part: those their row records as applied.
    #[serde(default)]
    pub partial: Vec<String>,
    /// The files `migrate apply` would run, not counting those replayed in part. Not drift.
    pub pending: Vec<String>,
    /// Problems with the history, each with how to recover (as `migrate status` reports them). Each
    /// counts as drift.
    pub issues: Vec<StatusIssue>,
    /// What to know before running the plan: the history has problems, or has no revisions table.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// `drift check`: compare the database at `target` with `expected`, for the objects `opts` manages.
/// Only reads the target.
pub fn drift_check(target: &str, expected: &Expected, shadow: &ShadowSpec, opts: &Options) -> Result<DriftCheck> {
    opts.validate()?;
    let mut target_conn = Conn::connect(target)?;
    let live_full = inspect(&mut target_conn)?;
    let live = opts.managed(&live_full);
    // The declared rows of desired-state SQL are part of what is expected; migrations declare none.
    let mut declared_rows = None;
    let (history, (model, mut conn)) = match expected {
        Expected::Source(source) => {
            let desired = Desired::read(source)?;
            let rows = desired.current_rows(&mut target_conn, &live_full)?;
            let Opened { mut model, mut loaded, declared, .. } = desired.open(shadow)?;
            model.names_not_null &= !source.replays_migrations();
            let mut wanted = reference_data::read_wanted(loaded.conn(), &model, &declared, opts)?;
            // A live table without the key is drift of its columns, reported as such.
            wanted.retain_comparable(&rows);
            declared_rows = Some((wanted, rows, model.clone()));
            (None, (model, loaded))
        }
        Expected::Applied(dir) => {
            let (history, mut sh) = replay_applied(target, dir, shadow, &opts.revisions_schema)?;
            let mut model = inspect(sh.conn())?;
            model.names_not_null = false;
            (Some(history), (model, crate::Loaded::Shadow(sh)))
        }
    };
    let same = same_views_in(conn.read_from(), &live_full, &model, &opts.managed(&model), shadow)?;
    let model = same.to;
    let names = PlanOptions { server_version: crate::server_version(&mut target_conn)?, ..opts.qualified_plan_options() };
    let mut changes = diff_with_casts(&live, &model, conn.conn());
    if let Some((wanted, rows, full)) = declared_rows {
        // Rows that hold a removed enum value are drift to report, not a plan to refuse.
        let rows = reference_data::changes(&wanted, rows, &changes, &full, &opts.leaving_partitions(&changes, &names))?;
        changes.extend(rows.changes);
    }
    let (changes, skipped) = opts.apply_policy(&changes, &names);
    drop(conn);
    let (plan, unsupported) = match plan_with(&changes, &names) {
        Ok(plan) => (plan, Vec::new()),
        Err(pgmig_plan::Error::Unsupported(messages)) => (Plan::default(), messages),
        Err(e) => return Err(e.into()),
    };
    let drifted = !changes.is_empty() || history.as_ref().is_some_and(|h| !h.issues.is_empty());
    Ok(DriftCheck { drifted, sql: plan.to_sql(), changes, skipped, plan, unsupported, uncompared_views: same.uncompared, history })
}

/// The directory at `dir` replayed in a fresh shadow database as far as the revisions table of the
/// database at `target` records it applied, and the history as `migrate status` reads it.
fn replay_applied(target: &str, dir: &Path, shadow: &ShadowSpec, revisions_schema: &str) -> Result<(DriftHistory, Shadow)> {
    let (status, d, rows) = read_status(target, dir, revisions_schema)?;
    check_no_imports(&d)?;
    let mut conn = pgmig_conn::Conn::connect(target)?;
    let (replayed, partial, sh) = replay_rows(&mut conn, &d, &rows, &|_| true, shadow, revisions_schema)?;
    let mut warnings = Vec::new();
    if status.revisions_table.is_none() {
        warnings.push(format!("no revisions table in {revisions_schema}: the expected state is an empty database"));
    }
    if !status.issues.is_empty() {
        warnings.push(
            "the history has problems (listed above); the plan below brings the database to the directory as it is now and may drop \
             objects: resolve the problems first"
                .into(),
        );
    }
    let pending = status.pending.into_iter().filter(|f| !partial.contains(f)).collect();
    let history = DriftHistory {
        dir: status.dir,
        revisions_table: status.revisions_table,
        current: status.current,
        replayed,
        partial,
        pending,
        issues: status.issues,
        warnings,
    };
    Ok((history, sh))
}

/// The files of `d` with a row in `rows` whose version `keep` accepts, replayed in a fresh shadow
/// database in the order they ran on `conn`'s database: the names replayed, the names of those
/// replayed only in part, and the shadow. A file with a complete row is replayed whole; one that
/// stopped part way only up to the statements its row records as applied.
pub(crate) fn replay_rows(
    conn: &mut Conn,
    d: &MigrationDir,
    rows: &[pgmig_migrate::revisions::Stored],
    keep: &dyn Fn(&str) -> bool,
    shadow: &ShadowSpec,
    revisions_schema: &str,
) -> Result<(Vec<String>, Vec<String>, Shadow)> {
    let mut sh = shadow.open()?;
    let (mut replayed, mut partial) = (Vec::new(), Vec::new());
    // The files with a row, in the order they ran.
    let mut ran: Vec<_> = d
        .files()
        .iter()
        .filter_map(|f| rows.iter().find(|s| pgmig_migrate::compare_versions(&s.revision.version, &f.version).is_eq()).map(|row| (f, row)))
        .filter(|(f, _)| keep(&f.version))
        .collect();
    if !ran.is_empty()
        && let Some(table) = pgmig_migrate::revisions::Table::open(conn, revisions_schema)?
    {
        let order = table.versions_by_execution(conn)?;
        let position = |v: &str| order.iter().position(|o| pgmig_migrate::compare_versions(o, v).is_eq()).unwrap_or(usize::MAX);
        // Stable: ties keep version (directory) order.
        ran.sort_by_key(|(_, row)| position(&row.revision.version));
    }
    for (f, row) in ran {
        let r = &row.revision;
        let mut file = split_migration(d, f)?;
        if !r.is_complete() {
            if r.applied == 0 {
                continue;
            }
            file.statements.truncate(r.applied as usize);
            partial.push(f.name.clone());
        }
        migrate_apply::run_file(sh.conn(), &d.path.join(&f.name), &file)?;
        replayed.push(f.name.clone());
    }
    Ok((replayed, partial, sh))
}
