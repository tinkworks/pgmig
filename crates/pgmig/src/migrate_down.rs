//! `migrate down`: step a database's history back, running SQL computed from the database itself.
//!
//! A down is not written by hand. The migration directory is replayed in two fresh shadow databases:
//! up to what the revisions table says is applied (the state the up migrations made), and up to the
//! version the down ends at (the state to return to). The live database is compared with the first
//! and the plan is the diff from the live database to the second, so a file that stopped part way
//! is undone from exactly the statements that ran. The history rows after the target are deleted in
//! the plan's last transaction, so the history never says more than the schema has.
//!
//! What the computed plan cannot do, it says, and nothing runs until the caller has chosen:
//!
//! - **Irreversible** ([`Irreversible`]): what the migrations being undone destroyed. A dropped
//!   table or column, a type changed to one that may hold less, an enum value removed, a data
//!   statement (`INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`, `COPY`, `MERGE`, `CALL`, `DO`). The plan
//!   recreates the structure, empty or with the default; the data is gone. Refused unless
//!   [`DownOptions::allow_irreversible`].
//! - **Data the plan would destroy** ([`DownCheck`]): before anything runs, each step that destroys
//!   data that is there now is checked with a query: a table that is dropped holds no rows, a column
//!   that is dropped is all `NULL`, a column whose type changes converts back to the same value, an
//!   enum value that is removed is in no row. Refused unless [`DownOptions::no_checks`].
//! - **A database that is not as the history says** (drift): the live schema differs from the replay
//!   of the applied files, so the plan would also revert what the migrations never made. Refused
//!   unless [`DownOptions::allow_drift`]. A history with a problem `migrate status` reports (an
//!   applied file edited or missing, a row edited by hand, a statement left in flight, a directory
//!   not matching its sum file) is always refused: the replay cannot be trusted.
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
//! not show. A check and the plan are separate statements: a row inserted between them is not seen.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use pgmig_diff::Change;
use pgmig_migrate::compare_versions;
use pgmig_migrate::revisions::Stored;
use pgmig_model::{Model, QualName, quote_ident, quote_literal};
use serde::{Deserialize, Serialize};

use crate::migrate_status::{IssueKind, status_with_conn};
use crate::{ApplyReport, Conn, Error, MigrationDir, Options, Plan, Result, ShadowSpec, apply_conn, diff_with_casts, inspect};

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
    /// Go on although the schema is not what the history says: the plan is from the live database.
    pub allow_drift: bool,
    /// Take `migrate apply`'s advisory lock (default true).
    pub lock: bool,
    /// The lock's name; `None` is `pgmig:<revisions_schema>`.
    pub lock_name: Option<String>,
    pub lock_mode: crate::LockMode,
    /// How long to wait for the lock; 0 tries once.
    pub lock_timeout_ms: u64,
}

impl Default for DownOptions {
    fn default() -> DownOptions {
        DownOptions {
            to: DownTarget::Steps(1),
            dry_run: false,
            no_checks: false,
            allow_irreversible: false,
            allow_drift: false,
            lock: true,
            lock_name: None,
            lock_mode: crate::LockMode::Pgmig,
            lock_timeout_ms: crate::migrate_apply::DEFAULT_LOCK_TIMEOUT_MS,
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

/// A query run before the plan: does the plan destroy data that is there now.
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
    /// The migrations destroyed data ([`Irreversible`]).
    Irreversible,
    /// The plan would destroy data ([`DownCheck`]).
    DataLoss,
}

/// A reason a down was not run, with the flag that overrides it (none for `History`).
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
    let d = MigrationDir::open(dir)?;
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
    if let Some((name, key)) = &identity {
        crate::migrate_apply::lock(conn, name, *key, Duration::from_millis(down.lock_timeout_ms))?;
    }
    let res = locked(conn, d, shadow, opts, down);
    if let Some((_, key)) = identity {
        let _ = conn.query(&format!("SELECT pg_advisory_unlock({key})"));
    }
    let out = res?;
    if !out.dry_run && !out.blockers.is_empty() {
        return Err(Error::DownBlocked { blockers: out.blockers });
    }
    Ok(out)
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

fn locked(conn: &mut Conn, d: &MigrationDir, shadow: &ShadowSpec, opts: &Options, down: &DownOptions) -> Result<MigrateDown> {
    let (status, mut rows) = status_with_conn(conn, d, &opts.revisions_schema)?;
    rows.sort_by(|a, b| compare_versions(&a.revision.version, &b.revision.version));
    let from = rows.last().map(|r| r.revision.version.clone());
    let mut out = MigrateDown::nothing(down.dry_run, from);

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
    let live = opts.managed(&inspect(conn)?);
    let schema = &opts.revisions_schema;
    let (_, _, mut current) = crate::drift::replay_rows(conn, d, &rows, &|_| true, shadow, schema)?;
    let expected = opts.managed(&inspect(current.conn())?);
    let drift = diff_with_casts(&live, &expected, current.conn());
    drop(current);
    let (_, _, mut target) =
        crate::drift::replay_rows(conn, d, &rows, &|v| kept.iter().any(|k| compare_versions(k, v).is_eq()), shadow, schema)?;
    let wanted = opts.managed(&inspect(target.conn())?);
    let changes = diff_with_casts(&live, &wanted, target.conn());
    drop(target);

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

    out.plan = pgmig_plan::plan_with(&changes, &opts.qualified_plan_options())?;
    out.changes = changes;
    out.irreversible = irreversible(d, &rolled, &wanted, &live)?;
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
    out.sql = script(&out.plan, &out.irreversible);

    if down.no_checks {
        out.warnings.push("data checks skipped (--no-checks): rows the plan destroys are destroyed".into());
    } else {
        out.checks = run_checks(conn, &out.changes, &live);
        let failed: Vec<_> = out.checks.iter().filter(|c| !c.passed).map(|c| format!("{} ({})", c.object, c.message)).collect();
        if !failed.is_empty() {
            out.blockers.push(Blocker {
                kind: BlockerKind::DataLoss,
                message: format!("the plan would destroy data: {}", failed.join("; ")),
                hint: "empty them first, or pass --no-checks to destroy the data".into(),
            });
        }
    }
    if down.dry_run || !out.blockers.is_empty() {
        return Ok(out);
    }

    // The history goes in the plan's last transaction.
    let mut full = out.plan.clone();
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

/// What the rows being undone destroyed: the structure the plan brings back is empty.
fn irreversible(d: &MigrationDir, rolled: &[&Stored], wanted: &Model, live: &Model) -> Result<Vec<Irreversible>> {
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
            _ => {}
        }
    }
    for r in rolled {
        let Some(f) = d.files().iter().find(|f| compare_versions(&f.version, &r.revision.version).is_eq()) else { continue };
        let file = crate::split_migration(d, f)?;
        let ran = if r.revision.is_complete() { file.statements.len() } else { (r.revision.applied as usize).min(file.statements.len()) };
        for (i, s) in file.statements.iter().take(ran).enumerate() {
            if changes_data(&s.sql) {
                out.push(Irreversible {
                    kind: "data_change".into(),
                    object: format!("{} statement {}", f.name, i + 1),
                    detail: format!("`{}` changed rows; the plan cannot undo data changes", excerpt(&s.sql)),
                });
            }
        }
    }
    Ok(out)
}

fn quoted(labels: &[&String]) -> String {
    labels.iter().map(|l| quote_literal(l)).collect::<Vec<_>>().join(", ")
}

fn excerpt(sql: &str) -> String {
    let one: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 60 { format!("{}...", one.chars().take(60).collect::<String>()) } else { one }
}

/// Whether a statement changes rows, by its leading keyword (a statement is never parsed): `WITH`
/// counts when a data-changing keyword follows in it. `SELECT` calling a function with side effects
/// is not seen.
fn changes_data(sql: &str) -> bool {
    let mut words = sql.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_ascii_alphabetic()).to_ascii_uppercase());
    match words.next().as_deref() {
        Some("INSERT" | "UPDATE" | "DELETE" | "TRUNCATE" | "COPY" | "MERGE" | "CALL" | "DO") => true,
        Some("WITH") => words.any(|w| matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")),
        _ => false,
    }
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

/// The checks for the steps of `changes` that destroy data of `live`.
fn run_checks(conn: &mut Conn, changes: &[Change], live: &Model) -> Vec<DownCheck> {
    let mut checks = Vec::new();
    let mut check = |kind: &str, object: String, message: String, sql: String| {
        let (passed, error) = match conn.query(&sql) {
            Ok(rows) => (rows.first().and_then(|r| r.first()).and_then(Option::as_deref) != Some("t"), None),
            Err(e) => (false, Some(e.to_string())),
        };
        checks.push(DownCheck { kind: kind.into(), object, message, sql, passed, error });
    };
    let column_type = |t: &QualName, c: &str| live.tables.get(t).and_then(|t| t.columns.iter().find(|x| x.name == c));
    for c in changes {
        match c {
            Change::DropTable { table, .. } => {
                let name = &table.name;
                check("drop_table", name.to_string(), "the table must be empty".into(), format!("SELECT EXISTS (SELECT 1 FROM {name})"));
            }
            Change::DropColumn { table, column, .. } => {
                if column_type(table, column).is_some_and(|c| c.generated.is_none()) {
                    let q = quote_ident(column);
                    check(
                        "drop_column",
                        format!("{table}.{q}"),
                        "the column must be all NULL".into(),
                        format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE {q} IS NOT NULL)"),
                    );
                }
            }
            Change::AlterColumnType { table, column, type_name, using, .. } => {
                let Some(old) = column_type(table, column).map(|c| c.type_name.clone()) else { continue };
                let q = quote_ident(column);
                let converted = using.clone().unwrap_or_else(|| format!("{q}::{type_name}"));
                check(
                    "alter_column_type",
                    format!("{table}.{q}"),
                    format!("every value must survive the conversion from {old} to {type_name} and back"),
                    format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE ({converted})::{old} IS DISTINCT FROM {q})"),
                );
            }
            Change::RecreateEnum { name, from, to, columns, .. } => {
                let removed: Vec<_> = from.iter().filter(|l| !to.contains(l)).collect();
                if removed.is_empty() {
                    continue;
                }
                let labels = quoted(&removed);
                for u in columns {
                    let q = quote_ident(&u.column);
                    let sql = if u.array {
                        format!("SELECT EXISTS (SELECT 1 FROM {t}, unnest({q}) AS pgmig_v WHERE pgmig_v::text IN ({labels}))", t = u.table)
                    } else {
                        format!("SELECT EXISTS (SELECT 1 FROM {t} WHERE {q}::text IN ({labels}))", t = u.table)
                    };
                    check(
                        "recreate_enum",
                        format!("{}.{q}", u.table),
                        format!("no row may hold the value(s) {labels} of {name}, which the plan removes"),
                        sql,
                    );
                }
            }
            _ => {}
        }
    }
    checks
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

    #[test]
    fn data_statements_are_found_by_their_leading_keyword() {
        for sql in [
            "INSERT INTO t VALUES (1)",
            "update t set a = 1",
            "DELETE FROM t",
            "TRUNCATE t",
            "COPY t FROM stdin",
            "CALL p()",
            "DO $$ BEGIN END $$",
            "WITH x AS (DELETE FROM t RETURNING *) SELECT 1",
        ] {
            assert!(changes_data(sql), "{sql}");
        }
        for sql in ["CREATE TABLE t (a int)", "ALTER TABLE t ADD c int", "WITH x AS (SELECT 1) SELECT * FROM x", "SELECT 1", "DROP TABLE t"]
        {
            assert!(!changes_data(sql), "{sql}");
        }
    }
}
