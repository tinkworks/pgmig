//! `migrate checkpoint`: a file holding the full schema at a version, so a new database starts from it
//! instead of replaying every migration.
//!
//! A checkpoint is `<version>_<description>.checkpoint.sql` next to the migration of that version.
//! It is `schema inspect` of the directory replayed up to there, after a first line naming the
//! migrations it was made from ([`pgmig_migrate::Dir::checkpoint_covers`]). The migrations stay: a
//! database with history never reads a checkpoint, and `migrate diff`, `migrate down`, `drift check` and
//! `migrate lint` replay the migrations as before.
//!
//! # Written only when it is the same
//!
//! A database started from a checkpoint must equal one that replayed the migrations, so before it is
//! written the checkpoint is run in a fresh shadow database and compared with the replay: the model;
//! what pgmig does not model (owners, privileges, row security, policies, triggers, rules, and the
//! catalogs in [`UNMODELLED`]); the rows of every table and materialized view; and the position of
//! every sequence. Statements of a kind pgmig does not model are refused too, because a shadow need not
//! show what they did. Any difference refuses the checkpoint ([`Error::CheckpointMismatch`]): a
//! migration that inserts rows, or creates a trigger or a grant, cannot be under a checkpoint.
//! `migrate validate --shadow` makes the comparison again for every checkpoint of the directory.
//!
//! # Used only on a new database
//!
//! `migrate apply` starts from the newest checkpoint that fits its limit when the database has no
//! history and holds what a new database holds. It runs the checkpoint in one transaction, which also
//! records every migration it covers as applied (kind `checkpoint`, the migration's own hash), so the
//! history afterwards is that of a replay. The covered files do not run, nor do their assertions. A
//! checkpoint that cannot be used is left out and the report says why
//! ([`crate::MigrateApplyReport::checkpoint_skipped`]): replaying every file is always correct.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pgmig_model::QualName;
use serde::{Deserialize, Serialize};

use crate::down_statements::{Effect, classify};
use crate::migrate_down::{excerpt, facts, user_types};
use crate::{Conn, Error, MigrationDir, Model, PlanOptions, Result, Shadow, ShadowSpec, diff, inspect, migrate_apply, plan_with};

/// What [`migrate_checkpoint`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateCheckpoint {
    /// The checkpoint's path.
    pub file: PathBuf,
    /// The version of the last migration it covers.
    pub version: String,
    /// The migrations it covers, in version order.
    pub covers: Vec<String>,
    /// How many statements it runs.
    pub statements: usize,
    /// The sum file, rewritten with it.
    pub sum_file: PathBuf,
}

/// `migrate checkpoint`: write the schema that the migrations of the directory at `dir` make, up to and
/// including `version` (exact version or file name; `None` is the newest), as a checkpoint, and rehash.
/// The directory must match its sum file, and the checkpoint must make what the migrations make (see
/// the module docs); otherwise nothing is written. An existing checkpoint is never replaced.
pub fn migrate_checkpoint(dir: &Path, version: Option<&str>, shadow: &ShadowSpec) -> Result<MigrateCheckpoint> {
    // Held until the sum file is written.
    let _lock = if dir.is_dir() { Some(pgmig_migrate::DirLock::acquire(dir)?) } else { None };
    let d = crate::open_checked(dir)?;
    let last = match version {
        Some(key) => crate::exact_file(&d, key)?,
        None => d.files().last().ok_or_else(|| Error::Options(format!("{} holds no migrations to checkpoint", dir.display())))?,
    };
    let covered: Vec<pgmig_migrate::File> =
        d.files().iter().filter(|f| pgmig_migrate::compare_versions(&f.version, &last.version).is_le()).cloned().collect();
    let taken = d.checkpoints().iter().find(|c| pgmig_migrate::compare_versions(&c.version, &last.version).is_eq());
    let name = taken.map_or_else(|| pgmig_migrate::checkpoint_name(last), |c| c.name.clone());
    let path = d.path.join(&name);
    if taken.is_some() {
        return Err(pgmig_migrate::Error::Exists { path }.into());
    }

    let mut reasons = Vec::new();
    let mut sh = shadow.open()?;
    for f in &covered {
        let file = crate::split_migration(&d, f)?;
        reasons.extend(unmodelled_statements(f, &file));
        migrate_apply::run_file(sh.conn(), &d.path.join(&f.name), &file)?;
    }
    let replayed = State::read(sh.conn())?;
    // A Postgres shadow is one database: wiped here, before the checkpoint runs in it.
    drop(sh);
    let plan = plan_with(&diff(&Model::empty_database(), &replayed.model), &PlanOptions::default())?;
    let sql = format!("{}{}", pgmig_migrate::checkpoint_header(&covered), plan.to_sql());
    let file = split(&path, &sql)?;
    let made = run(&path, &file, shadow)?;
    reasons.extend(replayed.differences(&made, shadow)?);
    if !reasons.is_empty() {
        return Err(Error::CheckpointMismatch { path, reasons });
    }

    let new = pgmig_migrate::File::new(&name, sql).map_err(|reason| pgmig_migrate::Error::Name { path: path.clone(), reason })?;
    let mut all: Vec<_> = d.all_files().into_iter().cloned().collect();
    all.push(new.clone());
    pgmig_migrate::write_new(&path, &new.bytes)?;
    if let Err(e) = MigrationDir::from_files(&d.path, all).and_then(|d| d.write_sum()) {
        let _ = std::fs::remove_file(&path);
        return Err(e.into());
    }
    Ok(MigrateCheckpoint {
        file: path,
        version: last.version.clone(),
        covers: covered.into_iter().map(|f| f.name).collect(),
        statements: file.statements.len(),
        sum_file: d.sum_path(),
    })
}

/// Every checkpoint of `d` was made from the migrations that are there now.
pub(crate) fn check_fresh(d: &MigrationDir) -> Result<()> {
    for c in d.checkpoints() {
        if let Err(reason) = d.checkpoint_covers(c) {
            return Err(Error::CheckpointStale { path: d.path.join(&c.name), reason });
        }
    }
    Ok(())
}

/// Replay `d` in a fresh shadow database, and check that each of its checkpoints makes the state the
/// replay has at its version. The checkpoints are not stale ([`check_fresh`]).
pub(crate) fn validate(d: &MigrationDir, shadow: &ShadowSpec) -> Result<()> {
    let mut states = Vec::new();
    let mut sh = shadow.open()?;
    for f in d.files() {
        migrate_apply::run_file(sh.conn(), &d.path.join(&f.name), &crate::split_migration(d, f)?)?;
        let at = |c: &&pgmig_migrate::File| pgmig_migrate::compare_versions(&c.version, &f.version).is_eq();
        if let Some(c) = d.checkpoints().iter().find(at) {
            states.push((c, State::read(sh.conn())?));
        }
    }
    drop(sh);
    for (c, replayed) in states {
        let path = d.path.join(&c.name);
        let file = split(&path, text(&path, c)?)?;
        let reasons = replayed.differences(&run(&path, &file, shadow)?, shadow)?;
        if !reasons.is_empty() {
            return Err(Error::CheckpointMismatch { path, reasons });
        }
    }
    Ok(())
}

/// What `migrate apply` does with the directory's checkpoints on a database without history.
#[derive(Default)]
pub(crate) struct Choice<'a> {
    /// The checkpoint to start from, and the migrations it stands for.
    pub(crate) start: Option<(&'a pgmig_migrate::File, &'a [pgmig_migrate::File])>,
    /// Why a checkpoint that would have been used is not.
    pub(crate) skipped: Option<String>,
}

/// The checkpoint a run that may apply `limit` files starts from, on a database without history that
/// holds no objects ([`crate::migrate_apply`] checked both).
pub(crate) fn choose<'a>(conn: &mut Conn, d: &'a MigrationDir, limit: usize, revisions_schema: &str) -> Result<Choice<'a>> {
    let mut choice = Choice::default();
    for c in d.checkpoints().iter().rev() {
        match d.checkpoint_covers(c) {
            // Stopping at a version before the checkpoint's: only an older one can help.
            Ok(covered) if covered.len() > limit => {}
            Ok(covered) => {
                choice.start = Some((c, covered));
                break;
            }
            Err(reason) => {
                choice.skipped.get_or_insert_with(|| format!("{} is stale: {reason}", d.path.join(&c.name).display()));
            }
        }
    }
    if choice.start.is_some()
        && let Some(why) = not_new(conn, revisions_schema)?
    {
        choice.start = None;
        choice.skipped = Some(why);
    }
    Ok(choice)
}

/// Why the database is not like the empty one a checkpoint was made for: a schema or an extension that
/// is there already may be what a migration's `IF NOT EXISTS` allows for, and an unqualified name in
/// the migrations goes to the session's current schema where the checkpoint names `public`.
fn not_new(conn: &mut Conn, revisions_schema: &str) -> Result<Option<String>> {
    let model = crate::without_schema(&inspect(conn)?, revisions_schema);
    let found = diff(&Model::empty_database(), &model);
    if let Some(c) = found.first() {
        return Ok(Some(format!("the database is not like a new one ({} {})", c.kind().as_str(), c.object())));
    }
    let rows = conn.query("SELECT current_schema()")?;
    let schema = rows.into_iter().next().and_then(|r| r.into_iter().next()).flatten();
    Ok(match schema.as_deref() {
        Some("public") => None,
        other => Some(format!("the session's current schema is {}, not public", other.unwrap_or("unset"))),
    })
}

pub(crate) fn text<'a>(path: &Path, f: &'a pgmig_migrate::File) -> Result<&'a str> {
    std::str::from_utf8(&f.bytes)
        .map_err(|e| Error::Io { path: path.to_owned(), source: std::io::Error::new(std::io::ErrorKind::InvalidData, e) })
}

/// Split a checkpoint's text. It runs in one transaction and has nothing to assert or import, so the
/// directives that say otherwise are refused.
pub(crate) fn split(path: &Path, text: &str) -> Result<pgmig_sql::File> {
    let file = pgmig_sql::split(text).map_err(|source| Error::Split { path: path.to_owned(), source })?;
    let all = file.directives.iter().chain(file.statements.iter().flat_map(|s| &s.directives));
    let refused = all.filter(|d| ["txmode", "commit", "assert", "import", "notx"].contains(&d.name.as_str()));
    if let Some(d) = refused.min_by_key(|d| d.pos) {
        return Err(Error::Directive {
            path: path.to_owned(),
            pos: d.pos,
            message: format!("pgmig:{} is not allowed in a checkpoint, which runs in one transaction", d.name),
        });
    }
    Ok(file)
}

/// The state the checkpoint `file` makes in a fresh shadow database.
fn run(path: &Path, file: &pgmig_sql::File, shadow: &ShadowSpec) -> Result<State> {
    let mut sh: Shadow = shadow.open()?;
    migrate_apply::run_file(sh.conn(), path, file)?;
    State::read(sh.conn())
}

/// The statements of a migration that do what pgmig does not model.
fn unmodelled_statements(f: &pgmig_migrate::File, file: &pgmig_sql::File) -> Vec<String> {
    let mut out = Vec::new();
    for s in &file.statements {
        for effect in classify(&s.sql) {
            if let Effect::Unmodelled(what) = effect {
                out.push(format!("{}:{}: `{}`: {what} is not modelled", f.name, s.pos.line, excerpt(&s.sql)));
            }
        }
    }
    out
}

/// Kinds of object pgmig does not model, each with a query of their names (or definitions), for the
/// ones a statement hides (a `DO` block, a function call). A server without the catalog has none.
const UNMODELLED: &[(&str, &str)] = &[
    ("event trigger", "SELECT evtname || ' ' || evtevent || ' ' || evtenabled::text FROM pg_event_trigger"),
    ("publication", "SELECT pubname FROM pg_publication"),
    ("foreign-data wrapper", "SELECT fdwname FROM pg_foreign_data_wrapper"),
    ("foreign server", "SELECT srvname FROM pg_foreign_server"),
    ("foreign table", "SELECT oid::regclass::text FROM pg_class WHERE relkind = 'f'"),
    ("statistics object", "SELECT stxnamespace::regnamespace::text || '.' || stxname FROM pg_statistic_ext"),
    ("operator", "SELECT oid::regoperator::text FROM pg_operator WHERE oid >= 16384"),
    ("cast", "SELECT castsource::regtype::text || ' as ' || casttarget::regtype::text FROM pg_cast WHERE oid >= 16384"),
    ("operator class", "SELECT opcnamespace::regnamespace::text || '.' || opcname FROM pg_opclass WHERE oid >= 16384"),
    ("collation", "SELECT collnamespace::regnamespace::text || '.' || collname FROM pg_collation WHERE oid >= 16384"),
    ("conversion", "SELECT connamespace::regnamespace::text || '.' || conname FROM pg_conversion WHERE oid >= 16384"),
    ("language", "SELECT lanname FROM pg_language WHERE oid >= 16384"),
    ("text search configuration", "SELECT cfgnamespace::regnamespace::text || '.' || cfgname FROM pg_ts_config WHERE oid >= 16384"),
    ("text search dictionary", "SELECT dictnamespace::regnamespace::text || '.' || dictname FROM pg_ts_dict WHERE oid >= 16384"),
    ("default privilege", "SELECT defaclnamespace::text || ' ' || defaclobjtype::text || ' ' || defaclacl::text FROM pg_default_acl"),
    (
        "rule",
        "SELECT r.ev_class::regclass::text || ' ' || r.rulename FROM pg_rewrite r JOIN pg_class c ON c.oid = r.ev_class \
         WHERE c.relkind IN ('r', 'p') AND r.oid >= 16384",
    ),
    ("large object", "SELECT oid::text FROM pg_largeobject_metadata"),
];

/// Everything of a database that a checkpoint must make again.
struct State {
    model: Model,
    /// What the model does not hold, by object.
    facts: BTreeMap<String, String>,
    /// The rows of each table and materialized view (their number and digest), and the position of
    /// each sequence, by object.
    data: BTreeMap<String, String>,
}

impl State {
    /// Read the state of a shadow database. A catalog that cannot be read is an error, never taken
    /// as nothing there.
    fn read(conn: &mut Conn) -> Result<State> {
        let model = inspect(conn)?;
        let mut errors = Vec::new();
        // No schema is hidden: a checkpoint holds them all.
        let mut found = facts(conn, "", &mut errors);
        found.extend(user_types(conn, &mut errors).into_iter().map(|t| (format!("range or base type {t}"), String::new())));
        if let Some(e) = errors.into_iter().next() {
            return Err(Error::CheckpointUnreadable(e));
        }
        for (kind, sql) in UNMODELLED {
            for row in optional(conn, sql)? {
                if let Some(name) = row.into_iter().next().flatten() {
                    found.insert(format!("{kind} {name}"), String::new());
                }
            }
        }
        Ok(State { model, facts: found, data: data(conn)? })
    }

    /// What `made`, the state of a checkpoint, has that this one, of a replay, does not, and the
    /// reverse, each as a sentence.
    fn differences(&self, made: &State, shadow: &ShadowSpec) -> Result<Vec<String>> {
        // A view's definition need not print the same once it is made from its own printed text.
        let to = crate::same_views(&made.model, &self.model, &self.model, shadow)?.to;
        let mut out: Vec<String> =
            diff(&made.model, &to).iter().map(|c| format!("{} {}: the schema differs", c.kind().as_str(), c.object())).collect();
        for (what, replayed, made) in [("", &self.facts, &made.facts), (" (data)", &self.data, &made.data)] {
            for (name, had) in replayed {
                match made.get(name) {
                    Some(has) if has == had => {}
                    Some(has) => out.push(format!("{name}{what}: {had} when replayed, {has} from the checkpoint")),
                    None => out.push(format!("{name}{what}: not made by the checkpoint {had}").trim_end().to_owned()),
                }
            }
            out.extend(made.keys().filter(|n| !replayed.contains_key(*n)).map(|n| format!("{n}: only made by the checkpoint")));
        }
        Ok(out)
    }
}

/// The rows of a query over a catalog the server may not have (pgmem).
fn optional(conn: &mut Conn, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
    match conn.query(sql) {
        // undefined_table, undefined_column, undefined_function, undefined_object, feature_not_supported
        Err(e) if e.code.as_deref().is_some_and(|c| ["42P01", "42703", "42883", "42704", "0A000"].contains(&c)) => Ok(Vec::new()),
        r => Ok(r?),
    }
}

/// The rows and sequence positions of a database, those of extensions left out.
fn data(conn: &mut Conn) -> Result<BTreeMap<String, String>> {
    let relations = conn.query(
        "SELECT n.nspname, c.relname, c.relkind::text, c.relispopulated::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'm', 'S') AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND left(n.nspname, 3) <> 'pg_' \
         AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e')",
    )?;
    let mut out = BTreeMap::new();
    for r in relations {
        let col = |i: usize| r.get(i).cloned().flatten().unwrap_or_default();
        let name = QualName::new(col(0), col(1));
        let (kind, sql) = match (col(2).as_str(), col(3).as_str()) {
            ("S", _) => ("sequence", format!("SELECT 'last value ' || last_value || ', called ' || is_called FROM {name}")),
            ("m", "false" | "f") => {
                out.insert(format!("materialized view {name}"), "not populated".to_owned());
                continue;
            }
            (kind, _) => (
                if kind == "m" { "materialized view" } else { "table" },
                format!(
                    "SELECT count(*) || ' row(s) ' || coalesce(md5(string_agg(t::text, E'\\n' ORDER BY t::text)), '-') FROM ONLY {name} AS t"
                ),
            ),
        };
        let value = conn.query(&sql)?.into_iter().next().and_then(|r| r.into_iter().next()).flatten().unwrap_or_default();
        out.insert(format!("{kind} {name}"), value);
    }
    Ok(out)
}

/// The reasons as [`Error::CheckpointMismatch`] prints them.
pub(crate) fn mismatch_message(path: &Path, reasons: &[String]) -> String {
    let list: String = reasons.iter().map(|r| format!("\n  {r}")).collect();
    format!("{}: a checkpoint here would not equal the migrations it covers, replayed:{list}", path.display())
}

/// Refuse to change the migration `f` while a checkpoint stands for it as it is.
pub(crate) fn check_not_covered(d: &MigrationDir, f: &pgmig_migrate::File) -> Result<()> {
    match d.covering_checkpoint(f) {
        Some(c) => Err(Error::CheckpointCovers { path: d.path.join(&f.name), checkpoint: c.name.clone() }),
        None => Ok(()),
    }
}
