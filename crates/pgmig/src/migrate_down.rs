//! `migrate down`: step a database's history back, running SQL computed from the database itself.
//!
//! A down is not written by hand. The migration directory is replayed in two fresh shadow databases:
//! up to what the revisions table says is applied (the state the up migrations made), and up to the
//! version the down ends at (the state to return to). The live database is compared with the first
//! and the plan is the diff from the live database to the second, so a file that stopped part way
//! is undone from exactly the statements that ran. The history rows after the target are deleted in
//! the plan's last transaction, so the history never says more than the schema has.
//!
//! A down destroys data, so it fails closed: it runs without a flag only when every statement of the
//! undone files, and every step of its plan, is on the short list in `down_statements`: it can run no
//! user code at all (no function, operator, cast, domain, index expression, default, check or generated
//! column of a user), it adopts nothing that existed before the up (`IF NOT EXISTS`, `OR REPLACE`), and
//! what it undoes is shown by the net difference of the two replays, stopped by a data check under a
//! lock, or holds no data (DESIGN.md gives the reason for each). What is not, it says, and nothing runs
//! until the caller has chosen:
//!
//! - **Irreversible** ([`Irreversible`]): what the migrations being undone destroyed or may have. A
//!   dropped table, column or sequence, a type changed with `USING`, to one that may hold less or more
//!   than once, a rename (two names swapped leave the data under the other), an identity position, an
//!   enum value removed, an attribute of a composite type, any `DROP ... CASCADE`, a data statement,
//!   and what may run code of a user (`DO`, `CALL`, `SELECT`, `CREATE TABLE AS`, any statement on a
//!   materialized view, an index over an expression, a default or check that is not a literal, a type
//!   change, `REINDEX`, `IF NOT EXISTS`, `OR REPLACE`). The plan
//!   recreates the structure, empty or with the default; the data is gone. Refused unless
//!   [`DownOptions::allow_irreversible`].
//! - **Unmodelled** ([`Unmodelled`]): a statement not on the list (a trigger, a policy, row security, a
//!   grant, a role, ...), what the replay of the applied files and the replay to return to hold
//!   differently (an owner, privileges, columns' too, triggers, policies, row security), an owner the
//!   plan cannot know, objects the options leave out, and a catalog that could not be read. The plan does not undo them. Refused unless
//!   [`DownOptions::allow_unmodelled`].
//! - **Data the plan would destroy** ([`DownCheck`]): before anything runs, each step that destroys
//!   data that is there now is checked with a query (with `row_security = off`, so hidden rows make
//!   the query fail, not pass): a table that is dropped holds no rows, a column that is dropped is
//!   all `NULL`, a column whose type changes converts back to the same value, an enum value that is
//!   removed is in no row. The transaction that runs the step locks the table and checks again, so a
//!   row inserted since is not lost. Refused unless [`DownOptions::no_checks`].
//! - **A database that is not as the history says** (drift): the live schema differs from the replay
//!   of the applied files, so the plan would also revert what the migrations never made. Refused
//!   unless [`DownOptions::allow_drift`]. A history with a problem `migrate status` reports (an
//!   applied file edited or missing, a row edited by hand, a statement left in flight, a directory
//!   not matching its sum file), or a newest version that changed while the down waited for the
//!   lock, is always refused: the replay cannot be trusted.
//!
//! The diff policy (`skip`) is not applied: a down must reach the target state exactly.
//!
//! The statements that cannot run in a transaction are in [`Plan::non_transactional`] (index builds
//! made `CONCURRENTLY`) and the commit point in [`Plan::commit_after`] (an enum value added back),
//! as for `schema apply`; `sql` shows them marked. A plan with several units is not atomic: a failure
//! leaves the earlier units committed and the history unchanged, so the database no longer matches
//! it; run the down again with `allow_drift` to finish from where it stopped.
//!
//! Not undone: the position of a sequence that is dropped and made again, the rows of a table that
//! is dropped by an `--no-checks` down, anything a hand-written statement did that the schema does
//! not show. The locks and repeated checks sit in the transaction of the step they guard; they are
//! not in [`MigrateDown::sql`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use pgmig_diff::Change;
use pgmig_migrate::compare_versions;
use pgmig_migrate::revisions::Stored;
use pgmig_model::{Model, QualName, quote_ident, quote_literal};
use serde::{Deserialize, Serialize};

use crate::StatementPolicy;
use crate::down_statements::{Effect, classify, classify_plan};
use crate::migrate_status::{IssueKind, status_with_conn};
use crate::{
    ApplyReport, Conn, Error, MigrationDir, Options, Plan, PlanOptions, Result, ShadowSpec, apply_conn, diff_with_casts, inspect,
    same_views, sequence_warnings,
};

/// How far back a down goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownTarget {
    /// The newest `n` rows of the history are undone, a failed or stopped file included (so from a
    /// dirty state one step restores the state before the file).
    Steps(u32),
    /// Every row after this version (an exact version or file name) is undone; `0` undoes all.
    Version(String),
}

/// How [`migrate_down`] runs. Every field may be left out of its JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DownOptions {
    /// How far to go back; one step by default.
    pub to: DownTarget,
    /// Compute the plan and run the checks, change nothing and take no lock.
    pub dry_run: bool,
    /// Run no data checks: rows the plan destroys are destroyed.
    pub no_checks: bool,
    /// Go on although the migrations being undone destroyed data that the plan cannot restore.
    pub allow_irreversible: bool,
    /// Go on although a migration being undone did something pgmig does not model (a trigger, a
    /// policy, row security, a grant, a role, ...): the plan does not undo it.
    pub allow_unmodelled: bool,
    /// Go on although the schema is not what the history says: the plan is from the live database.
    pub allow_drift: bool,
    /// Take `migrate apply`'s advisory lock (default true).
    pub lock: bool,
    /// The lock's name; `None` is `pgmig:<revisions_schema>`.
    pub lock_name: Option<String>,
    pub lock_mode: crate::LockMode,
    /// How long to wait for the lock; 0 tries once.
    pub lock_timeout_ms: u64,
    /// Rules the plan must pass before anything runs ([`crate::statement_rules`]): one that denies it
    /// is a blocker, with no flag to override it. pgmig's own statements (locks, data checks, the
    /// history) are not judged.
    #[serde(skip_serializing_if = "StatementPolicy::is_empty")]
    pub policy: StatementPolicy,
}

impl Default for DownOptions {
    fn default() -> DownOptions {
        DownOptions {
            to: DownTarget::Steps(1),
            dry_run: false,
            no_checks: false,
            allow_irreversible: false,
            allow_unmodelled: false,
            allow_drift: false,
            lock: true,
            lock_name: None,
            lock_mode: crate::LockMode::Pgmig,
            lock_timeout_ms: crate::migrate_apply::DEFAULT_LOCK_TIMEOUT_MS,
            policy: StatementPolicy::default(),
        }
    }
}

/// A history row a down undoes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolledBack {
    pub version: String,
    /// The file; null for a row without one (which is refused).
    pub file: Option<String>,
    /// The row was complete (`applied` of `total` statements ran; fewer for a file that stopped).
    pub complete: bool,
    pub applied: u32,
    pub total: u32,
}

/// Something the migrations being undone destroyed, which the plan cannot restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Irreversible {
    /// `drop_table`, `drop_column`, `alter_column_type`, `remove_enum_value` or `data_change`.
    pub kind: String,
    pub object: String,
    /// What is lost, and what the plan does instead.
    pub detail: String,
}

/// Something the migrations being undone did that pgmig does not model, so the plan does not undo it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unmodelled {
    /// The file and statement, or the table that comes back.
    pub object: String,
    /// What it is.
    pub detail: String,
}

/// A query run before the plan, and again in the transaction that destroys the data: does the plan
/// destroy data that is there now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownCheck {
    /// The kind of the plan's change (`drop_table`, `drop_column`, `alter_column_type`,
    /// `recreate_enum`).
    pub kind: String,
    pub object: String,
    /// What the check looks for.
    pub message: String,
    /// The query: true when there is something to lose.
    pub sql: String,
    pub passed: bool,
    /// The server's error when the query failed (a conversion that cannot be made fails the check).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What stops a down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerKind {
    /// The history has a problem the replay cannot be trusted with.
    History,
    /// The schema is not what the applied files make.
    Drift,
    /// The migrations destroyed data, or may have ([`Irreversible`]).
    Irreversible,
    /// The migrations did what pgmig does not model ([`Unmodelled`]).
    Unmodelled,
    /// The plan would destroy data ([`DownCheck`]).
    DataLoss,
    /// A rule of [`DownOptions::policy`] denies the plan.
    Policy,
}

/// A reason a down was not run, with the flag that overrides it (none for `History` and `Policy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub kind: BlockerKind,
    pub message: String,
    pub hint: String,
}

/// What [`migrate_down`] did, or with `dry_run` would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateDown {
    pub dry_run: bool,
    /// The newest version the history had; null when it was empty.
    pub from: Option<String>,
    /// The version the history ends at after the down; null for none.
    pub to: Option<String>,
    /// The rows undone, newest first.
    pub rolled_back: Vec<RolledBack>,
    /// The changes from the live database to the target state.
    pub changes: Vec<Change>,
    /// The plan, with the history rows' deletion left out.
    pub plan: Plan,
    /// The plan as a script, headed by a comment for each irreversible step.
    pub sql: String,
    pub irreversible: Vec<Irreversible>,
    pub unmodelled: Vec<Unmodelled>,
    pub checks: Vec<DownCheck>,
    /// Reasons it did not run; empty when it ran (or would).
    pub blockers: Vec<Blocker>,
    /// What was overridden, and what is left to look at.
    pub warnings: Vec<String>,
    pub applied: bool,
    pub report: Option<ApplyReport>,
}

impl MigrateDown {
    fn nothing(dry_run: bool, from: Option<String>) -> MigrateDown {
        MigrateDown {
            dry_run,
            to: from.clone(),
            from,
            rolled_back: Vec::new(),
            changes: Vec::new(),
            plan: Plan::default(),
            sql: String::new(),
            irreversible: Vec::new(),
            unmodelled: Vec::new(),
            checks: Vec::new(),
            blockers: Vec::new(),
            warnings: Vec::new(),
            applied: false,
            report: None,
        }
    }
}

/// `migrate down`: undo the newest migrations of the database at `target` as `down.to` says, for the
/// objects `opts` manages. See the module docs.
pub fn migrate_down(target: &str, dir: &Path, shadow: &ShadowSpec, opts: &Options, down: &DownOptions) -> Result<MigrateDown> {
    let d = crate::open_migrations(dir)?;
    let mut conn = Conn::connect(target)?;
    down_on_conn(&mut conn, &d, shadow, opts, down)
}

/// [`migrate_down`] on a connection the caller built, over a directory already opened (embedded or
/// read from disk), under the advisory lock on `conn`'s session unless `down.dry_run`.
pub(crate) fn down_on_conn(
    conn: &mut Conn,
    d: &MigrationDir,
    shadow: &ShadowSpec,
    opts: &Options,
    down: &DownOptions,
) -> Result<MigrateDown> {
    opts.validate()?;
    check_options(down)?;
    let identity = if down.lock && !down.dry_run {
        Some(crate::migrate_apply::lock_identity(conn, down.lock_mode, down.lock_name.as_deref(), &opts.revisions_schema)?)
    } else {
        None
    };
    // The newest version the caller saw before it waited: another down may run first.
    let seen = if identity.is_some() { Some(newest_version(conn, &opts.revisions_schema)?) } else { None };
    if let Some((name, key)) = &identity {
        crate::migrate_apply::lock(conn, name, *key, Duration::from_millis(down.lock_timeout_ms))?;
    }
    let res = locked(conn, d, shadow, opts, down, seen);
    if let Some((_, key)) = identity {
        let _ = conn.query(&format!("SELECT pg_advisory_unlock({key})"));
    }
    let out = res?;
    if !out.dry_run && !out.blockers.is_empty() {
        return Err(Error::DownBlocked { blockers: out.blockers });
    }
    Ok(out)
}

/// The newest version in the history; `None` when there is no revisions table or it is empty.
fn newest_version(conn: &mut Conn, schema: &str) -> Result<Option<String>> {
    let Some(table) = pgmig_migrate::revisions::Table::open(conn, schema)? else { return Ok(None) };
    let rows = table.read(conn)?;
    Ok(rows.into_iter().map(|r| r.version).max_by(|a, b| compare_versions(a, b)))
}

/// The blockers as one line, for [`Error::DownBlocked`].
pub(crate) fn blocker_messages(blockers: &[Blocker]) -> String {
    blockers.iter().map(|b| format!("{} ({})", b.message, b.hint)).collect::<Vec<_>>().join("; ")
}

fn check_options(down: &DownOptions) -> Result<()> {
    if down.lock_name.as_deref() == Some("") {
        return Err(Error::Options("the lock name must not be empty".into()));
    }
    if down.lock_mode == crate::LockMode::GolangMigrate && (down.lock_name.is_some() || !down.lock) {
        return Err(Error::Options(
            "lock_mode golang-migrate derives its advisory lock key from schema_migrations: it cannot be combined with lock_name or no_lock"
                .into(),
        ));
    }
    if down.to == DownTarget::Steps(0) {
        return Err(Error::Options("a down goes back at least one step".into()));
    }
    Ok(())
}

fn locked(
    conn: &mut Conn,
    d: &MigrationDir,
    shadow: &ShadowSpec,
    opts: &Options,
    down: &DownOptions,
    seen: Option<Option<String>>,
) -> Result<MigrateDown> {
    let (status, mut rows) = status_with_conn(conn, d, &opts.revisions_schema)?;
    rows.sort_by(|a, b| compare_versions(&a.revision.version, &b.revision.version));
    let from = rows.last().map(|r| r.revision.version.clone());
    let mut out = MigrateDown::nothing(down.dry_run, from.clone());
    if let Some(seen) = seen.filter(|seen| *seen != from) {
        let name = |v: &Option<String>| v.as_deref().map_or("none".to_owned(), |v| format!("version {v}"));
        out.blockers.push(Blocker {
            kind: BlockerKind::History,
            message: format!(
                "the history changed while this down waited for the lock: the newest was {}, now {}",
                name(&seen),
                name(&from)
            ),
            hint: "another migrate ran first; look at `pgmig migrate status` and run the down again".into(),
        });
        return Ok(out);
    }

    // The history must be one the replay can be trusted with.
    for issue in &status.issues {
        if matches!(issue.kind, IssueKind::Directory | IssueKind::Missing | IssueKind::Changed | IssueKind::Edited | IssueKind::InFlight) {
            out.blockers.push(Blocker { kind: BlockerKind::History, message: issue.message.clone(), hint: issue.hint.clone() });
        }
    }
    if !out.blockers.is_empty() {
        return Ok(out);
    }
    crate::check_no_imports(d)?;

    let kept = kept_rows(&rows, d, &down.to)?;
    let rolled: Vec<&Stored> = rows.iter().rev().filter(|r| !kept.contains(&r.revision.version)).collect();
    if rolled.is_empty() {
        return Ok(out);
    }
    out.to = rows.iter().rev().find(|r| kept.contains(&r.revision.version)).map(|r| r.revision.version.clone());
    out.rolled_back = rolled
        .iter()
        .map(|r| RolledBack {
            version: r.revision.version.clone(),
            file: d.files().iter().find(|f| compare_versions(&f.version, &r.revision.version).is_eq()).map(|f| f.name.clone()),
            complete: r.revision.is_complete(),
            applied: r.revision.applied,
            total: r.revision.total,
        })
        .collect();

    // The state the history says, and the state to return to.
    let live_all = inspect(conn)?;
    let live = opts.managed(&live_all);
    let schema = &opts.revisions_schema;
    let (_, _, mut current) = crate::drift::replay_rows(conn, d, &rows, &|_| true, shadow, schema)?;
    let expected_all = crate::without_schema(&inspect(current.conn())?, schema);
    let expected = opts.managed(&expected_all);
    let mut same = same_views(&live_all, &expected_all, &expected, shadow)?;
    // A database that was upgraded to Postgres 18 has other names than a replay. That is no reason to refuse;
    // the plan is from the live database, so it renames what is there.
    same.to.names_not_null = false;
    let mut uncompared = same.uncompared;
    let drift = diff_with_casts(&live, &same.to, current.conn());
    let mut catalog_errors = Vec::new();
    let expected_facts = facts(current.conn(), schema, &mut catalog_errors);
    drop(current);
    let (_, _, mut target) =
        crate::drift::replay_rows(conn, d, &rows, &|v| kept.iter().any(|k| compare_versions(k, v).is_eq()), shadow, schema)?;
    let wanted_all = crate::without_schema(&inspect(target.conn())?, schema);
    let wanted = opts.managed(&wanted_all);
    let same = same_views(&live_all, &wanted_all, &wanted, shadow)?;
    uncompared.extend(same.uncompared);
    let changes = diff_with_casts(&live, &same.to, target.conn());
    let target_facts = facts(target.conn(), schema, &mut catalog_errors);
    let live_facts = facts(conn, schema, &mut catalog_errors);
    let target_types = user_types(target.conn(), &mut catalog_errors);
    out.unmodelled = unrestored(&expected_facts, &target_facts, &target_types, &recreated(&changes), &live_facts, conn, catalog_errors);
    out.unmodelled.extend(left_out(&expected_all, &wanted_all, &expected, &wanted));
    drop(target);

    uncompared.sort_by(|x, y| x.view.cmp(&y.view));
    uncompared.dedup();
    out.warnings.extend(uncompared.iter().map(ToString::to_string));
    out.warnings.extend(sequence_warnings(&changes).iter().map(ToString::to_string));
    if !drift.is_empty() {
        let kinds: BTreeSet<_> = drift.iter().map(|c| c.kind().as_str()).collect();
        let message = format!(
            "the database is not as the history says: {} difference(s) from the files applied ({})",
            drift.len(),
            kinds.into_iter().collect::<Vec<_>>().join(", ")
        );
        if down.allow_drift {
            out.warnings.push(format!("{message}; the plan is from the live database and reverts them too"));
        } else {
            out.blockers.push(Blocker {
                kind: BlockerKind::Drift,
                message,
                hint: "see `pgmig drift check --dir`; pass --allow-drift to plan from the live database anyway (it also reverts what \
                       the migrations did not make)"
                    .into(),
            });
        }
    }

    let plan_options = PlanOptions { server_version: crate::server_version(conn)?, ..opts.qualified_plan_options() };
    out.plan = pgmig_plan::plan_with(&changes, &plan_options)?;
    out.changes = changes;
    let (irreversible, statements) = irreversible(d, &rolled, &wanted, &live)?;
    out.irreversible = irreversible;
    out.irreversible.extend(plan_runs_user_code(&out.plan));
    for c in &out.changes {
        if let Change::CreateMaterializedView(v) = c
            && !out.irreversible.iter().any(|i| i.kind == "unknown_effect" && i.object == v.name.to_string())
        {
            out.irreversible.push(Irreversible {
                kind: "unknown_effect".into(),
                object: v.name.to_string(),
                detail: "the plan makes the materialized view by running its query, which may change rows".into(),
            });
        }
    }
    out.unmodelled.extend(statements);
    if !out.irreversible.is_empty() {
        let list = out.irreversible.iter().map(|i| format!("{} {}", i.kind, i.object)).collect::<Vec<_>>().join(", ");
        if down.allow_irreversible {
            out.warnings.push(format!("irreversible steps accepted, the data they destroyed is not restored: {list}"));
        } else {
            out.blockers.push(Blocker {
                kind: BlockerKind::Irreversible,
                message: format!("undoing these migrations cannot restore what they destroyed: {list}"),
                hint: "the plan recreates the structure without the data; pass --allow-irreversible to accept that".into(),
            });
        }
    }
    if !out.unmodelled.is_empty() {
        let list = out.unmodelled.iter().map(|u| format!("{} ({})", u.object, u.detail)).collect::<Vec<_>>().join("; ");
        if down.allow_unmodelled {
            out.warnings.push(format!("unmodelled changes accepted, the plan does not undo them: {list}"));
        } else {
            out.blockers.push(Blocker {
                kind: BlockerKind::Unmodelled,
                message: format!("undoing these migrations would not undo what pgmig does not model: {list}"),
                hint: "undo them by hand; pass --allow-unmodelled to run the down without them".into(),
            });
        }
    }
    out.sql = script(&out.plan, &out.irreversible);

    let mut probes = Vec::new();
    if down.no_checks {
        out.warnings.push("data checks skipped (--no-checks): rows the plan destroys are destroyed".into());
    } else {
        probes = probes_for(&out.changes, &live, &wanted);
        out.checks = run_probes(conn, &probes);
        let failed: Vec<_> = out.checks.iter().filter(|c| !c.passed).map(|c| format!("{} ({})", c.object, c.message)).collect();
        if !failed.is_empty() {
            out.blockers.push(Blocker {
                kind: BlockerKind::DataLoss,
                message: format!("the plan would destroy data: {}", failed.join("; ")),
                hint: "empty them first, or pass --no-checks to destroy the data".into(),
            });
        }
    }
    match crate::check_plan_policy(&down.policy, &out.plan) {
        Ok(()) => {}
        Err(Error::PolicyDenied { violations }) => out.blockers.extend(violations.iter().map(|v| Blocker {
            kind: BlockerKind::Policy,
            message: v.to_string(),
            hint: "no flag overrides a policy rule; the rules are in `[policy.rules]` of pgmig.toml".into(),
        })),
        Err(e) => return Err(e),
    }
    if down.dry_run || !out.blockers.is_empty() {
        return Ok(out);
    }

    // Each step that destroys data locks its table and looks again in its own transaction, so a row
    // inserted since the checks is not lost; the history goes in the plan's last transaction.
    let mut full = guarded(&out.plan, &out.changes, &probes, opts);
    full.statements.extend(history_statements(conn, d, opts, &out.rolled_back, out.to.as_deref())?);
    out.report = Some(apply_conn(conn, &full)?);
    out.applied = true;
    Ok(out)
}

/// The versions the history keeps.
fn kept_rows(rows: &[Stored], d: &MigrationDir, to: &DownTarget) -> Result<BTreeSet<String>> {
    let n = match to {
        DownTarget::Steps(n) => {
            let n = *n as usize;
            if n > rows.len() {
                return Err(Error::Options(format!("cannot go back {n} steps: the history has {} row(s)", rows.len())));
            }
            rows.len() - n
        }
        DownTarget::Version(v) if !v.is_empty() && v.bytes().all(|b| b == b'0') => 0,
        DownTarget::Version(v) => {
            let f = crate::exact_file(d, v)?;
            rows.iter().take_while(|r| compare_versions(&r.revision.version, &f.version).is_le()).count()
        }
    };
    Ok(rows.iter().take(n).map(|r| r.revision.version.clone()).collect())
}

fn script(plan: &Plan, irreversible: &[Irreversible]) -> String {
    let mut out = String::new();
    for i in irreversible {
        out.push_str(&format!("-- IRREVERSIBLE {} {}: {}\n", i.kind, i.object, i.detail.replace('\n', " ")));
    }
    out.push_str(&plan.to_sql());
    out
}

/// What the rows being undone destroyed (the structure the plan brings back is empty), and what they
/// did that pgmig does not model. Every kind of change is decided here: a new one does not compile
/// until it is.
fn irreversible(d: &MigrationDir, rolled: &[&Stored], wanted: &Model, live: &Model) -> Result<(Vec<Irreversible>, Vec<Unmodelled>)> {
    let mut out = Vec::new();
    for c in pgmig_diff::diff(wanted, live) {
        match &c {
            Change::DropTable { table, .. } => out.push(Irreversible {
                kind: "drop_table".into(),
                object: table.name.to_string(),
                detail: "the table's rows were dropped with it; the plan recreates it empty".into(),
            }),
            Change::DropColumn { table, column, .. } => {
                let generated = wanted
                    .tables
                    .get(table)
                    .and_then(|t| t.columns.iter().find(|c| &c.name == column))
                    .is_some_and(|c| c.generated.is_some());
                if !generated {
                    out.push(Irreversible {
                        kind: "drop_column".into(),
                        object: format!("{table}.{}", quote_ident(column)),
                        detail: "the column's values were dropped with it; the plan adds it back with its default, or NULL".into(),
                    });
                }
            }
            Change::AlterColumnType { table, column, type_name, using, .. } => {
                let old = wanted.tables.get(table).and_then(|t| t.columns.iter().find(|c| &c.name == column)).map(|c| c.type_name.as_str());
                if let Some(old) = old.filter(|old| using.is_some() || !widens(old, type_name)) {
                    out.push(Irreversible {
                        kind: "alter_column_type".into(),
                        object: format!("{table}.{}", quote_ident(column)),
                        detail: format!("{old} became {type_name}, which may hold less; values it could not keep are not restored"),
                    });
                }
            }
            Change::RecreateEnum { name, from, to, .. } | Change::UnsupportedEnumChange { name, from, to, .. } => {
                let removed: Vec<_> = from.iter().filter(|l| !to.contains(l)).collect();
                if !removed.is_empty() {
                    out.push(Irreversible {
                        kind: "remove_enum_value".into(),
                        object: name.to_string(),
                        detail: format!("value(s) {} were removed; rows that held them were converted or lost", quoted(&removed)),
                    });
                }
            }
            // The stored values of a composite type change with its attributes, both ways.
            Change::AddAttribute { .. }
            | Change::DropAttribute { .. }
            | Change::AlterAttributeType { .. }
            | Change::UnsupportedCompositeChange { .. } => out.push(Irreversible {
                kind: "alter_attribute".into(),
                object: c.object(),
                detail: "an attribute of a composite type changed; the values stored in it are not restored".into(),
            }),
            // A sequence made again starts from its start, not where it was.
            Change::DropSequence(_) | Change::DropIdentity { .. } => out.push(Irreversible {
                kind: "drop_sequence".into(),
                object: c.object(),
                detail: "the sequence's position was dropped with it; the plan makes it again from its start".into(),
            }),
            Change::CreateSchema(..)
            | Change::DropSchema(..)
            | Change::CreateTable(..)
            | Change::CreateView(..)
            | Change::DropView(..)
            | Change::ReplaceView { .. }
            | Change::AlterViewOptions { .. }
            | Change::CreateMaterializedView(..)
            | Change::CreateFunction(..)
            | Change::DropFunction(..)
            | Change::ReplaceFunction { .. }
            | Change::CreateProcedure(..)
            | Change::DropProcedure(..)
            | Change::ReplaceProcedure { .. }
            | Change::AddColumn { .. }
            | Change::SetNotNull { .. }
            | Change::DropNotNull { .. }
            | Change::SetDefault { .. }
            | Change::DropDefault { .. }
            | Change::SetColumnStorage { .. }
            | Change::SetColumnCompression { .. }
            | Change::SetExpression { .. }
            | Change::DropExpression { .. }
            | Change::UnsupportedGeneratedChange { .. }
            | Change::SetTablePersistence { .. }
            | Change::AlterTableOptions { .. }
            | Change::AlterReplicaIdentity { .. }
            | Change::AddIdentity { .. }
            | Change::AlterIdentity { .. }
            | Change::CreateSequence(..)
            | Change::AlterSequence { .. }
            | Change::SetSequenceOwner { .. }
            | Change::CreateEnum(..)
            | Change::DropEnum(..)
            | Change::AddEnumValue { .. }
            | Change::RenameEnumValue { .. }
            | Change::CreateDomain(..)
            | Change::DropDomain(..)
            | Change::SetDomainDefault { .. }
            | Change::DropDomainDefault { .. }
            | Change::SetDomainNotNull { .. }
            | Change::DropDomainNotNull { .. }
            | Change::AddDomainConstraint { .. }
            | Change::DropDomainConstraint { .. }
            | Change::ValidateDomainConstraint { .. }
            | Change::UnsupportedDomainChange { .. }
            | Change::UnsupportedTypeChange { .. }
            | Change::CreateCompositeType(..)
            | Change::DropCompositeType(..)
            | Change::AddConstraint { .. }
            | Change::DropConstraint { .. }
            | Change::RenameConstraint { .. }
            | Change::RenameNotNull { .. }
            | Change::AlterConstraint { .. }
            | Change::CreateIndex { .. }
            | Change::DropIndex { .. }
            | Change::DetachPartition { .. }
            | Change::AttachPartition { .. }
            | Change::UnsupportedPartitionChange { .. }
            | Change::RenameTable { .. }
            | Change::RenameColumn { .. }
            | Change::RenameEnum { .. }
            | Change::RenameSequence { .. }
            | Change::RenameDomain { .. }
            | Change::RenameCompositeType { .. }
            | Change::RenameIndex { .. }
            | Change::SetComment { .. }
            | Change::CreateExtension(..)
            | Change::AlterExtension { .. } => {}
            // A down compares two replays' schemas, which hold no rows.
            Change::InsertRows { .. } | Change::UpdateRow { .. } | Change::DeleteRows { .. } => out.push(Irreversible {
                kind: "unknown_effect".into(),
                object: c.object(),
                detail: "the plan changes rows of the table".into(),
            }),
            // The plan makes it again by running its query, which may call a function that changes rows.
            Change::DropMaterializedView(v) => out.push(Irreversible {
                kind: "unknown_effect".into(),
                object: v.name.to_string(),
                detail: "the plan makes the materialized view again by running its query, which may change rows".into(),
            }),
            // The tables an extension owns went with it, with their rows.
            Change::DropExtension(e) => out.push(Irreversible {
                kind: "drop_extension".into(),
                object: e.name.clone(),
                detail: "the extension's own tables were dropped with it; the plan makes it again".into(),
            }),
        }
    }
    let net: Vec<&str> = out.iter().map(|o| o.kind.as_str()).collect::<Vec<_>>();
    let net: Vec<String> = net.into_iter().map(str::to_owned).collect();
    let mut unmodelled = Vec::new();
    let mut from_statements: Vec<Irreversible> = Vec::new();
    let mut repeats: std::collections::BTreeMap<String, Vec<Irreversible>> = std::collections::BTreeMap::new();
    for r in rolled {
        let Some(f) = d.files().iter().find(|f| compare_versions(&f.version, &r.revision.version).is_eq()) else { continue };
        let file = crate::split_migration(d, f)?;
        let ran = if r.revision.is_complete() { file.statements.len() } else { (r.revision.applied as usize).min(file.statements.len()) };
        for (i, s) in file.statements.iter().take(ran).enumerate() {
            let object = format!("{} statement {}", f.name, i + 1);
            for effect in classify(&s.sql) {
                match effect {
                    // It names words of the statement.
                    Effect::Unmodelled(_) if s.is_sensitive() => {
                        unmodelled.push(Unmodelled { object: object.clone(), detail: format!("`{}` is not modelled", s.shown()) })
                    }
                    Effect::Lossy { kind, detail } => from_statements.push(Irreversible {
                        kind: kind.into(),
                        object: object.clone(),
                        detail: format!("`{}` {detail}", excerpt(s.shown())),
                    }),
                    Effect::Repeat { kind, key, detail } => repeats.entry(key).or_default().push(Irreversible {
                        kind: kind.into(),
                        object: object.clone(),
                        detail: format!("`{}` is {detail}", excerpt(s.shown())),
                    }),
                    Effect::CommentOnColumn(relation) => {
                        // The model holds the comments of the columns of tables and composite types only.
                        let known =
                            |m: &Model| m.tables.keys().any(|n| n.name == relation) || m.composites.keys().any(|n| n.name == relation);
                        if !(known(wanted) || known(live)) {
                            let relation = if s.is_sensitive() { "a relation".to_owned() } else { format!("{relation:?}") };
                            unmodelled.push(Unmodelled {
                                object: object.clone(),
                                detail: format!(
                                    "`{}`: a comment on a column of {relation}, which is no table pgmig knows, is not modelled",
                                    excerpt(s.shown())
                                ),
                            });
                        }
                    }
                    Effect::Unmodelled(what) => unmodelled
                        .push(Unmodelled { object: object.clone(), detail: format!("`{}`: {what} is not modelled", excerpt(s.shown())) }),
                }
            }
        }
    }
    // Something that happens once is judged by the net difference between the two states; the second
    // time, each is marked: a type narrowed and changed back, names swapped.
    from_statements.extend(repeats.values().filter(|v| v.len() > 1).flatten().cloned());
    // The net difference may show a statement already (a dropped column); each statement beyond what
    // it shows is marked too, so the list a caller accepts is not shorter than what was done.
    let mut kinds: Vec<&str> = from_statements.iter().map(|i| i.kind.as_str()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    for kind in kinds {
        let marked: Vec<&Irreversible> = from_statements.iter().filter(|i| i.kind == kind).collect();
        if marked.len() > net.iter().filter(|k| *k == kind).count() {
            out.extend(marked.into_iter().cloned());
        }
    }
    Ok((out, unmodelled))
}

/// What the undone migrations changed that `--schema`, `--include` and `--exclude` leave out: the
/// plan is of the managed objects only, so the history row would go while these stay.
fn left_out(expected_all: &Model, wanted_all: &Model, expected: &Model, wanted: &Model) -> Option<Unmodelled> {
    // The managed model keeps the names of the objects it keeps, so its changes are among all of them.
    let mut left: Vec<Change> = pgmig_diff::diff(expected_all, wanted_all);
    for c in pgmig_diff::diff(expected, wanted) {
        if let Some(i) = left.iter().position(|x| *x == c) {
            left.remove(i);
        }
    }
    if left.is_empty() {
        return None;
    }
    let objects: Vec<String> = left.iter().map(|c| format!("{} {}", c.kind().as_str(), c.object())).collect();
    Some(Unmodelled {
        object: "objects outside the managed ones".into(),
        detail: format!(
            "{} change(s) to objects that --schema, --include or --exclude leave out ({}); the down would not undo them",
            left.len(),
            objects.join(", ")
        ),
    })
}

const VIEW_FACTS: &str = ", ' rules=', coalesce((SELECT string_agg(pg_get_ruledef(r.oid), ',' ORDER BY r.rulename) FROM pg_rewrite r
                      WHERE r.ev_class = c.oid AND c.relkind IN ('v', 'm') AND r.rulename <> '_RETURN'), '-')
                 , ' defaults=', coalesce((SELECT string_agg(a.attname || '=' || pg_get_expr(d.adbin, d.adrelid), ',' ORDER BY a.attname) FROM pg_attrdef d
                      JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum WHERE d.adrelid = c.oid AND c.relkind IN ('v', 'm')), '-')";

/// What pgmig does not model, of every relation, routine, type and schema, as the server holds it: the
/// owner (`<me>` for the role the session runs as, so two replays compare), privileges, columns'
/// privileges, row security, policies, triggers, and of a view its rules (but `_RETURN`) and column defaults. Keyed by kind and name.
pub(crate) fn facts(conn: &mut Conn, revisions_schema: &str, errors: &mut Vec<String>) -> BTreeMap<String, String> {
    let hidden = quote_literal(revisions_schema);
    let owner = |column: &str| {
        format!("'owner=' || CASE WHEN pg_get_userbyid({column}) = current_user THEN '<me>' ELSE pg_get_userbyid({column}) END")
    };
    let system = "NOT IN ('pg_catalog'::regnamespace, 'information_schema'::regnamespace, 'pg_toast'::regnamespace)";
    // pgmem has no `pg_get_ruledef` and no `CREATE RULE`: with nothing to read there is nothing to compare.
    let mut probe = Vec::new();
    rows(conn, "SELECT pg_get_ruledef(0::oid)", &mut probe);
    let view_facts = if probe.is_empty() { VIEW_FACTS } else { ", ' rules=-', ' defaults=-'" };
    let sql = format!(
        "SELECT 'relation ' || quote_ident(cn.nspname) || '.' || quote_ident(c.relname), concat({}, ' acl=', coalesce(c.relacl::text, '-')
             , ' rls=', c.relrowsecurity::text, c.relforcerowsecurity::text
             , ' columns=', coalesce((SELECT string_agg(a.attname || a.attacl::text, ',' ORDER BY a.attname) FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attacl IS NOT NULL), '-')
             , ' comments=', coalesce((SELECT string_agg(a.attname || '=' || col_description(a.attrelid, a.attnum), ',' ORDER BY a.attname) FROM pg_attribute a
                  WHERE a.attrelid = c.oid AND c.relkind IN ('v', 'm') AND a.attnum > 0 AND col_description(a.attrelid, a.attnum) IS NOT NULL), '-')
             , ' policies=', coalesce((SELECT string_agg(p.polname, ',' ORDER BY p.polname) FROM pg_policy p WHERE p.polrelid = c.oid), '-')
             , ' triggers=', coalesce((SELECT string_agg(pg_get_triggerdef(g.oid), ',' ORDER BY g.tgname) FROM pg_trigger g WHERE g.tgrelid = c.oid AND NOT g.tgisinternal), '-')
             {view_facts})
         FROM pg_class c JOIN pg_namespace cn ON cn.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S') AND c.relnamespace {system}
             AND c.relnamespace <> coalesce((SELECT oid FROM pg_namespace WHERE nspname = {hidden}), 0)
         UNION ALL SELECT 'routine ' || quote_ident(pn.nspname) || '.' || quote_ident(p.proname) || '(' || pg_get_function_identity_arguments(p.oid) || ')', {} || ' acl=' || coalesce(p.proacl::text, '-')
         FROM pg_proc p JOIN pg_namespace pn ON pn.oid = p.pronamespace WHERE p.pronamespace {system}
             AND p.pronamespace <> coalesce((SELECT oid FROM pg_namespace WHERE nspname = {hidden}), 0)
         UNION ALL SELECT 'type ' || quote_ident(tn.nspname) || '.' || quote_ident(t.typname), {} || ' acl=' || coalesce(t.typacl::text, '-')
         FROM pg_type t JOIN pg_namespace tn ON tn.oid = t.typnamespace WHERE (t.typtype IN ('e', 'd', 'r') OR (t.typtype = 'c' AND (SELECT relkind FROM pg_class WHERE oid = t.typrelid) = 'c')) AND t.typnamespace {system}
         UNION ALL SELECT 'schema ' || quote_ident(n.nspname), {} || ' acl=' || coalesce(n.nspacl::text, '-')
         FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema' AND n.nspname <> {hidden}",
        owner("c.relowner"),
        owner("p.proowner"),
        owner("t.typowner"),
        owner("n.nspowner"),
    );
    rows(conn, &sql, errors).into_iter().filter_map(|mut r| Some((r.get_mut(0)?.take()?, r.get_mut(1)?.take()?))).collect()
}

/// What the plan cannot restore, from what the two replays hold: an object the undone files made
/// again or changed (a view dropped and made again has none of its grants, its owner or its
/// `INSTEAD OF` trigger, with a plan that is empty because the definition is the same), and an object
/// the plan makes that had any of them. Then the owners the plan cannot know, a range or base type,
/// and a catalog that could not be read, which is never taken as nothing to report.
fn unrestored(
    expected: &BTreeMap<String, String>,
    target: &BTreeMap<String, String>,
    target_types: &BTreeSet<String>,
    recreated: &[String],
    live_facts: &BTreeMap<String, String>,
    live: &mut Conn,
    mut errors: Vec<String>,
) -> Vec<Unmodelled> {
    let default = |name: &str| {
        if name.starts_with("relation ") {
            "owner=<me> acl=- rls=falsefalse columns=- comments=- policies=- triggers=- rules=- defaults=-"
        } else {
            "owner=<me> acl=-"
        }
    };
    let mut out = Vec::new();
    for (name, had) in target {
        match expected.get(name) {
            Some(is) if is == had => {}
            Some(is) => out.push(Unmodelled {
                object: name.clone(),
                detail: format!(
                    "the undone files made it again or changed it; the plan restores none of: {is} (now) and {had} (to return to)"
                ),
            }),
            None if had != default(name) => {
                out.push(Unmodelled { object: name.clone(), detail: format!("the plan makes it again without what it had: {had}") })
            }
            None => {}
        }
    }
    // What the plan drops and makes again, though the two replays agree on it (a view replaced by one
    // with a column fewer is dropped and made again, with a new owner, no grants and no trigger).
    for (name, has) in live_facts {
        let again = recreated.iter().any(|r| name == r || (r.ends_with('(') && name.starts_with(r.as_str())));
        if again && has != default(name) && target.get(name) == expected.get(name) {
            out.push(Unmodelled {
                object: name.clone(),
                detail: format!("the plan drops it and makes it again without what it has: {has}"),
            });
        }
    }
    if target.keys().any(|n| !expected.contains_key(n)) {
        out.extend(owners(live, &mut errors));
    }
    let now = user_types(live, &mut errors);
    for t in target_types.difference(&now) {
        out.push(Unmodelled {
            object: format!("type {t}"),
            detail: "a range or base type is not modelled: the plan cannot make it again".into(),
        });
    }
    out.extend(errors.into_iter().map(|e| Unmodelled {
        object: "catalog".into(),
        detail: format!("what the objects had could not be read, so it cannot be said they come back whole: {e}"),
    }));
    out
}

/// The steps of the plan that may run user code over the rows that are there (an index over an
/// expression, a check validated, a type rewritten, a partition attached, ...): the down itself would
/// run them.
fn plan_runs_user_code(plan: &Plan) -> Vec<Irreversible> {
    let mut out = Vec::new();
    for (i, statement) in plan.statements.iter().enumerate() {
        for effect in classify_plan(statement) {
            if let Effect::Lossy { kind: "unknown_effect", detail } = effect {
                out.push(Irreversible {
                    kind: "unknown_effect".into(),
                    object: format!("plan statement {}", i + 1),
                    detail: format!("`{}` {detail}", excerpt(statement)),
                });
            }
        }
    }
    out
}

/// The objects the plan drops and makes again, as keys of [`facts`] (a routine's key ends before its
/// arguments).
fn recreated(changes: &[Change]) -> Vec<String> {
    let mut dropped = BTreeSet::new();
    let mut made = BTreeSet::new();
    for c in changes {
        match c {
            Change::DropTable { table, .. } => dropped.insert(format!("relation {}", table.name)),
            Change::CreateTable(t) => made.insert(format!("relation {}", t.name)),
            Change::DropView(v) => dropped.insert(format!("relation {}", v.name)),
            Change::CreateView(v) => made.insert(format!("relation {}", v.name)),
            Change::DropMaterializedView(v) => dropped.insert(format!("relation {}", v.name)),
            Change::CreateMaterializedView(v) => made.insert(format!("relation {}", v.name)),
            Change::DropSequence(v) => dropped.insert(format!("relation {}", v.name)),
            Change::CreateSequence(v) => made.insert(format!("relation {}", v.name)),
            Change::DropFunction(r) | Change::DropProcedure(r) => {
                dropped.insert(format!("routine {}.{}(", quote_ident(&r.name.schema), quote_ident(&r.name.name)))
            }
            Change::CreateFunction(r) | Change::CreateProcedure(r) => {
                made.insert(format!("routine {}.{}(", quote_ident(&r.name.schema), quote_ident(&r.name.name)))
            }
            Change::DropEnum(e) => dropped.insert(format!("type {}", e.name)),
            Change::CreateEnum(e) => made.insert(format!("type {}", e.name)),
            Change::DropDomain(e) => dropped.insert(format!("type {}", e.name)),
            Change::CreateDomain(e) => made.insert(format!("type {}", e.name)),
            Change::DropCompositeType(e) => dropped.insert(format!("type {}", e.name)),
            Change::CreateCompositeType(e) => made.insert(format!("type {}", e.name)),
            Change::DropSchema(n) => dropped.insert(format!("schema {}", quote_ident(n))),
            Change::CreateSchema(n) => made.insert(format!("schema {}", quote_ident(n))),
            Change::RecreateEnum { name, .. } => {
                dropped.insert(format!("type {name}"));
                made.insert(format!("type {name}"))
            }
            _ => false,
        };
    }
    dropped.intersection(&made).cloned().collect()
}

/// The range and base types of a database, which the model does not hold.
pub(crate) fn user_types(conn: &mut Conn, errors: &mut Vec<String>) -> BTreeSet<String> {
    let sql = "SELECT t.oid::regtype::text FROM pg_type t WHERE t.typtype IN ('r', 'b') AND t.typcategory <> 'A' \
               AND t.typnamespace NOT IN ('pg_catalog'::regnamespace, 'information_schema'::regnamespace) \
               AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = t.oid AND d.deptype = 'e')";
    rows(conn, sql, errors).into_iter().filter_map(|r| r.into_iter().next().flatten()).collect()
}

/// Objects the plan makes belong to the role that runs the down. When the database's objects belong
/// to others, the originals were probably theirs (a `SECURITY DEFINER` function of a weak role would
/// run as the stronger one): the owner of what was dropped is not recorded.
fn owners(live: &mut Conn, errors: &mut Vec<String>) -> Option<Unmodelled> {
    let me = conn_text(live, "SELECT current_user", errors);
    let sql = "SELECT DISTINCT pg_get_userbyid(o) FROM (
                 SELECT relowner AS o FROM pg_class WHERE relkind IN ('r', 'p', 'v', 'm', 'S')
                   AND relnamespace NOT IN ('pg_catalog'::regnamespace, 'information_schema'::regnamespace, 'pg_toast'::regnamespace)
                 UNION SELECT proowner FROM pg_proc
                   WHERE pronamespace NOT IN ('pg_catalog'::regnamespace, 'information_schema'::regnamespace)) x";
    let others: Vec<String> =
        rows(live, sql, errors).into_iter().filter_map(|r| r.into_iter().next().flatten()).filter(|o| *o != me).collect();
    if others.is_empty() {
        return None;
    }
    Some(Unmodelled {
        object: "owners".into(),
        detail: format!("what the plan makes is owned by {me}, and the database has objects owned by {}", others.join(", ")),
    })
}

/// The rows of a query; a failure is kept in `errors`, never taken as an empty answer.
fn rows(conn: &mut Conn, sql: &str, errors: &mut Vec<String>) -> Vec<Vec<Option<String>>> {
    match conn.query(sql) {
        Ok(rows) => rows,
        Err(e) => {
            errors.push(e.to_string());
            Vec::new()
        }
    }
}

fn conn_text(conn: &mut Conn, sql: &str, errors: &mut Vec<String>) -> String {
    rows(conn, sql, errors).into_iter().next().and_then(|r| r.into_iter().next()).flatten().unwrap_or_default()
}

fn quoted(labels: &[&String]) -> String {
    labels.iter().map(|l| quote_literal(l)).collect::<Vec<_>>().join(", ")
}

pub(crate) fn excerpt(sql: &str) -> String {
    let one: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 60 { format!("{}...", one.chars().take(60).collect::<String>()) } else { one }
}

/// Whether every value of type `old` converts to `new` without losing any (the types are the
/// server's `format_type` text). Anything not known to widen is taken to narrow.
fn widens(old: &str, new: &str) -> bool {
    let (old, new) = (old.trim(), new.trim());
    if old == new {
        return true;
    }
    let rank = |t: &str| match t {
        "smallint" => Some(1),
        "integer" => Some(2),
        "bigint" => Some(3),
        _ => None,
    };
    if let (Some(a), Some(b)) = (rank(old), rank(new)) {
        return a <= b;
    }
    if old == "real" && new == "double precision" {
        return true;
    }
    // `Some(None)` is unbounded text.
    let text = |t: &str| -> Option<Option<u64>> {
        match t {
            "text" | "character varying" => Some(None),
            _ => t.strip_prefix("character varying(")?.strip_suffix(')')?.parse().ok().map(Some),
        }
    };
    if let (Some(a), Some(b)) = (text(old), text(new)) {
        return match (a, b) {
            (_, None) => true,
            (Some(a), Some(b)) => a <= b,
            (None, Some(_)) => false,
        };
    }
    let numeric = |t: &str| -> Option<(u64, u64)> {
        let (p, s) = t.strip_prefix("numeric(")?.strip_suffix(')')?.split_once(',')?;
        Some((p.trim().parse().ok()?, s.trim().parse().ok()?))
    };
    if let (Some((p, s)), Some((p2, s2))) = (numeric(old), numeric(new)) {
        return s == s2 && p <= p2;
    }
    false
}

/// A step of the plan that destroys data if there is some: the question to ask, and the table to
/// lock while the step runs.
struct Probe {
    kind: &'static str,
    object: String,
    message: String,
    /// A boolean expression: true when there is something to lose.
    expr: String,
    /// The tables to lock before looking again.
    tables: Vec<QualName>,
    /// The index of the change in the plan's changes.
    change: usize,
}

/// The labels of the enum that a type of `m` is, or is an array or domain of, and whether it is an array.
fn enum_labels<'a>(m: &'a Model, type_name: &str, type_ref: Option<&QualName>) -> Option<(&'a [String], bool)> {
    let name = type_ref?;
    if let Some(d) = m.domains.get(name) {
        return enum_labels(m, &d.base_type, d.base_ref.as_ref());
    }
    Some((&m.enums.get(name)?.labels, type_name.ends_with("[]")))
}

/// The probes of `changes`, which take the database from `live` to `wanted`. They run before the plan
/// does, so they cannot name a type it creates.
fn probes_for(changes: &[Change], live: &Model, wanted: &Model) -> Vec<Probe> {
    let mut probes = Vec::new();
    let column_type = |t: &QualName, c: &str| live.tables.get(t).and_then(|t| t.columns.iter().find(|x| x.name == c));
    for (change, c) in changes.iter().enumerate() {
        match c {
            Change::DropTable { table, .. } => {
                let name = &table.name;
                probes.push(Probe {
                    kind: "drop_table",
                    object: name.to_string(),
                    message: "the table must be empty".into(),
                    expr: format!("EXISTS (SELECT 1 FROM {name})"),
                    tables: vec![name.clone()],
                    change,
                });
            }
            Change::DropColumn { table, column, .. } => {
                if column_type(table, column).is_some_and(|c| c.generated.is_none()) {
                    let q = quote_ident(column);
                    probes.push(Probe {
                        kind: "drop_column",
                        object: format!("{table}.{q}"),
                        message: "the column must be all NULL".into(),
                        expr: format!("EXISTS (SELECT 1 FROM {table} WHERE {q} IS NOT NULL)"),
                        tables: vec![table.clone()],
                        change,
                    });
                }
            }
            // Through text (`pgmig_diff::add_casts`) no value changes: one the new type lacks fails the
            // plan. For an enum the check says so first.
            Change::AlterColumnType { table, column, type_name, type_ref, using: Some(using), .. }
                if *using == format!("{}::text::{type_name}", quote_ident(column)) =>
            {
                let Some((labels, array)) = enum_labels(wanted, type_name, type_ref.as_ref()) else { continue };
                let q = quote_ident(column);
                let (from, value) = if array { (format!("{table}, unnest({q}) AS pgmig_v"), "pgmig_v") } else { (table.to_string(), &*q) };
                let lacks = if labels.is_empty() {
                    format!("{value} IS NOT NULL")
                } else {
                    format!("{value}::text NOT IN ({})", quoted(&labels.iter().collect::<Vec<_>>()))
                };
                probes.push(Probe {
                    kind: "alter_column_type",
                    object: format!("{table}.{q}"),
                    message: format!("every value must be one {type_name} has"),
                    expr: format!("EXISTS (SELECT 1 FROM {from} WHERE {lacks})"),
                    tables: vec![table.clone()],
                    change,
                });
            }
            Change::AlterColumnType { table, column, type_name, using, .. } => {
                let Some(old) = column_type(table, column).map(|c| c.type_name.clone()) else { continue };
                let q = quote_ident(column);
                let converted = using.clone().unwrap_or_else(|| format!("{q}::{type_name}"));
                probes.push(Probe {
                    kind: "alter_column_type",
                    object: format!("{table}.{q}"),
                    message: format!("every value must survive the conversion from {old} to {type_name} and back"),
                    expr: format!("EXISTS (SELECT 1 FROM {table} WHERE ({converted})::{old} IS DISTINCT FROM {q})"),
                    tables: vec![table.clone()],
                    change,
                });
            }
            Change::RecreateEnum { name, from, to, columns, .. } => {
                let removed: Vec<_> = from.iter().filter(|l| !to.contains(l)).collect();
                if removed.is_empty() {
                    continue;
                }
                let labels = quoted(&removed);
                for u in columns {
                    let q = quote_ident(&u.column);
                    let expr = if u.array {
                        format!("EXISTS (SELECT 1 FROM {t}, unnest({q}) AS pgmig_v WHERE pgmig_v::text IN ({labels}))", t = u.table)
                    } else {
                        format!("EXISTS (SELECT 1 FROM {t} WHERE {q}::text IN ({labels}))", t = u.table)
                    };
                    probes.push(Probe {
                        kind: "recreate_enum",
                        object: format!("{}.{q}", u.table),
                        message: format!("no row may hold the value(s) {labels} of {name}, which the plan removes"),
                        expr,
                        tables: vec![u.table.clone()],
                        change,
                    });
                }
            }
            // Dropping an extension drops the tables it owns.
            Change::DropExtension(e) => probes.push(Probe {
                kind: "drop_extension",
                object: e.name.clone(),
                message: "the extension must own no table".into(),
                expr: format!(
                    "EXISTS (SELECT 1 FROM pg_depend d JOIN pg_class c ON c.oid = d.objid WHERE d.classid = 'pg_class'::regclass \
                     AND d.refclassid = 'pg_extension'::regclass AND d.deptype = 'e' AND c.relkind IN ('r', 'p') \
                     AND d.refobjid = (SELECT oid FROM pg_extension WHERE extname = {}))",
                    quote_literal(&e.name)
                ),
                tables: Vec::new(),
                change,
            }),
            // The other steps destroy nothing a row holds (or are decided by `irreversible`).
            Change::CreateSchema(..)
            | Change::DropSchema(..)
            | Change::CreateTable(..)
            | Change::CreateView(..)
            | Change::DropView(..)
            | Change::ReplaceView { .. }
            | Change::AlterViewOptions { .. }
            | Change::CreateMaterializedView(..)
            | Change::DropMaterializedView(..)
            | Change::CreateFunction(..)
            | Change::DropFunction(..)
            | Change::ReplaceFunction { .. }
            | Change::CreateProcedure(..)
            | Change::DropProcedure(..)
            | Change::ReplaceProcedure { .. }
            | Change::AddColumn { .. }
            | Change::SetNotNull { .. }
            | Change::DropNotNull { .. }
            | Change::SetDefault { .. }
            | Change::DropDefault { .. }
            | Change::SetColumnStorage { .. }
            | Change::SetColumnCompression { .. }
            | Change::SetExpression { .. }
            | Change::DropExpression { .. }
            | Change::UnsupportedGeneratedChange { .. }
            | Change::SetTablePersistence { .. }
            | Change::AlterTableOptions { .. }
            | Change::AlterReplicaIdentity { .. }
            | Change::AddIdentity { .. }
            | Change::AlterIdentity { .. }
            | Change::DropIdentity { .. }
            | Change::InsertRows { .. }
            | Change::UpdateRow { .. }
            | Change::DeleteRows { .. }
            | Change::CreateSequence(..)
            | Change::DropSequence(..)
            | Change::AlterSequence { .. }
            | Change::SetSequenceOwner { .. }
            | Change::CreateEnum(..)
            | Change::DropEnum(..)
            | Change::AddEnumValue { .. }
            | Change::RenameEnumValue { .. }
            | Change::UnsupportedEnumChange { .. }
            | Change::CreateDomain(..)
            | Change::DropDomain(..)
            | Change::SetDomainDefault { .. }
            | Change::DropDomainDefault { .. }
            | Change::SetDomainNotNull { .. }
            | Change::DropDomainNotNull { .. }
            | Change::AddDomainConstraint { .. }
            | Change::DropDomainConstraint { .. }
            | Change::ValidateDomainConstraint { .. }
            | Change::UnsupportedDomainChange { .. }
            | Change::UnsupportedTypeChange { .. }
            | Change::CreateCompositeType(..)
            | Change::DropCompositeType(..)
            | Change::AddAttribute { .. }
            | Change::DropAttribute { .. }
            | Change::AlterAttributeType { .. }
            | Change::UnsupportedCompositeChange { .. }
            | Change::AddConstraint { .. }
            | Change::DropConstraint { .. }
            | Change::RenameConstraint { .. }
            | Change::RenameNotNull { .. }
            | Change::AlterConstraint { .. }
            | Change::CreateIndex { .. }
            | Change::DropIndex { .. }
            | Change::DetachPartition { .. }
            | Change::AttachPartition { .. }
            | Change::UnsupportedPartitionChange { .. }
            | Change::RenameTable { .. }
            | Change::RenameColumn { .. }
            | Change::RenameEnum { .. }
            | Change::RenameSequence { .. }
            | Change::RenameDomain { .. }
            | Change::RenameCompositeType { .. }
            | Change::RenameIndex { .. }
            | Change::SetComment { .. }
            | Change::CreateExtension(..)
            | Change::AlterExtension { .. } => {}
        }
    }
    probes
}

/// Runs each probe as the owner sees it with row security off, so a table whose policies would hide
/// rows from the check makes the server refuse the query and the check fail, never pass.
fn run_probes(conn: &mut Conn, probes: &[Probe]) -> Vec<DownCheck> {
    probes
        .iter()
        .map(|p| {
            let sql = format!("SELECT {}", p.expr);
            let outcome = conn.batch("BEGIN").and_then(|()| conn.batch("SET LOCAL row_security = off")).and_then(|()| conn.query(&sql));
            let _ = conn.batch("ROLLBACK");
            let (passed, error) = match outcome {
                Ok(rows) => (rows.first().and_then(|r| r.first()).and_then(Option::as_deref) == Some("f"), None),
                Err(e) => (false, Some(e.to_string())),
            };
            DownCheck { kind: p.kind.into(), object: p.object.clone(), message: p.message.clone(), sql, passed, error }
        })
        .collect()
}

/// `plan` with, at the start of the transaction that runs each probed step, a lock on the tables it
/// destroys data of and the probe again (it fails the statement when there is something to lose), so
/// a row inserted since the checks is not lost. A step is found by its own statements in the plan; one
/// that is not found is guarded in the first transaction.
fn guarded(plan: &Plan, changes: &[Change], probes: &[Probe], opts: &Options) -> Plan {
    let units = plan.units();
    let plan_options = opts.qualified_plan_options();
    let mut at_unit: Vec<Vec<&Probe>> = vec![Vec::new(); units.len()];
    for p in probes {
        let first =
            pgmig_plan::plan_with(&changes[p.change..=p.change], &plan_options).ok().and_then(|own| own.statements.into_iter().next());
        let index = first.and_then(|st| plan.statements.iter().position(|x| *x == st));
        let unit = index.and_then(|i| units.iter().position(|u| u.statements.contains(&i) && u.transactional));
        let unit = unit.or_else(|| units.iter().position(|u| u.transactional));
        if let Some(unit) = unit {
            at_unit[unit].push(p);
        }
    }
    let mut out = Plan::default();
    let mut moved = Vec::new();
    for (unit, probes) in units.iter().zip(&at_unit) {
        let before = out.statements.len();
        if !probes.is_empty() {
            out.statements.push("SET LOCAL row_security = off".into());
            let tables: BTreeSet<String> = probes.iter().flat_map(|p| p.tables.iter().map(ToString::to_string)).collect();
            for t in tables {
                out.statements.push(format!("LOCK TABLE {t} IN ACCESS EXCLUSIVE MODE"));
            }
            for p in probes {
                let message = quote_literal(&format!("{}: {}", p.object, p.message));
                out.statements.push(format!("SELECT CAST(CASE WHEN {} THEN {message} ELSE '0' END AS integer)", p.expr));
            }
        }
        let shift = out.statements.len() - before + before - unit.statements.start;
        moved.push((unit.statements.clone(), shift));
        out.statements.extend(plan.statements[unit.statements.clone()].iter().cloned());
    }
    let new_index = |old: usize| moved.iter().find(|(r, _)| r.contains(&old)).map(|(_, shift)| old + shift);
    out.commit_after = plan.commit_after.and_then(new_index);
    out.non_transactional = plan.non_transactional.iter().filter_map(|&i| new_index(i)).collect();
    out
}

/// The statements that make the history what the down leaves: delete the undone rows, and keep a
/// `schema_migrations` table of the other layout at the version the history ends at.
fn history_statements(conn: &mut Conn, d: &MigrationDir, opts: &Options, rolled: &[RolledBack], to: Option<&str>) -> Result<Vec<String>> {
    let table = pgmig_migrate::revisions::Table::open(conn, &opts.revisions_schema)?
        .ok_or_else(|| Error::Options(format!("no revisions table in {}", opts.revisions_schema)))?;
    let versions = rolled.iter().map(|r| quote_literal(&r.version)).collect::<Vec<_>>().join(", ");
    let mut out = vec![format!("DELETE FROM {} WHERE version IN ({versions})", table.name())];
    if let Some((layout, _)) = crate::schema_migrations::read(conn)? {
        let name = layout.name();
        out.push(format!("TRUNCATE {name}"));
        if let Some(v) = to {
            let f = crate::exact_file(d, v)?;
            let n = crate::schema_migrations::numeric_version(&f.version, &d.path.join(&f.name))?;
            out.push(format!("INSERT INTO {name} (version, dirty) VALUES ({n}, false)"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widening_is_only_what_keeps_every_value() {
        for (old, new) in [
            ("smallint", "bigint"),
            ("integer", "integer"),
            ("real", "double precision"),
            ("character varying(10)", "character varying(20)"),
            ("character varying(10)", "text"),
            ("text", "character varying"),
            ("numeric(10,2)", "numeric(12,2)"),
        ] {
            assert!(widens(old, new), "{old} -> {new}");
        }
        for (old, new) in [
            ("bigint", "integer"),
            ("text", "character varying(10)"),
            ("numeric(10,4)", "numeric(10,2)"),
            ("numeric(10,2)", "numeric(12,4)"),
            ("integer", "text"),
            ("double precision", "real"),
            ("timestamp without time zone", "date"),
        ] {
            assert!(!widens(old, new), "{old} -> {new}");
        }
    }
}
