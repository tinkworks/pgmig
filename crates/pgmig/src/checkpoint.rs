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
//! what pgmig does not model (owners, privileges, row security, policies, triggers, rules, and
//! [`UNMODELLED`]); the rows of every table and materialized view; the position of every sequence; and
//! the session's settings, which the files after a checkpoint would otherwise not find. What is in no
//! schema ([`LASTING`]) outlives a Postgres shadow, so it is compared before and after the replay.
//! Statements of a kind pgmig does not model are refused too, because a shadow need not show what they
//! did, and so is code that runs and names a role or a database setting ([`touches_shared`]): roles belong
//! to the server, so one that exists already hides that a migration makes it. Any difference refuses
//! the checkpoint ([`Error::CheckpointMismatch`]): a migration that inserts rows, or creates a trigger
//! or a grant, cannot be under a checkpoint. `migrate validate --shadow` makes the comparison again for
//! every checkpoint of the directory.
//!
//! # Used only on a new database
//!
//! `migrate apply` starts from the newest checkpoint that fits its limit when the database has no
//! history and holds what a new database holds. It runs the checkpoint in one transaction, which also
//! records every migration it covers as applied (kind `checkpoint`, the migration's own hash), so the
//! history afterwards is that of a replay. The covered files do not run, nor do their assertions. A
//! checkpoint that cannot be used is left out and the report says why
//! ([`crate::MigrateApplyReport::checkpoint_skipped`]): replaying every file is always correct.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pgmig_model::QualName;
use serde::{Deserialize, Serialize};

use crate::down_statements::{Effect, classify_plan, norm};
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
    crate::remote::on_disk(dir, "migrate checkpoint")?;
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

    let mut replay = Replay::start(shadow)?;
    covered.iter().try_for_each(|f| replay.run(&d, f))?;
    let (replayed, mut reasons) = replay.state()?;
    // A Postgres shadow is one database: wiped here, before the checkpoint runs in it.
    drop(replay);
    let names = PlanOptions { not_null_names: replayed.not_null_names.clone(), ..PlanOptions::default() };
    let plan = plan_with(&diff(&Model::empty_database(), &replayed.model), &names)?;
    let header = pgmig_migrate::checkpoint_header(&covered);
    let sql = if replayed.sensitive { mark_sensitive(&header, &split(&path, &plan.to_sql())?) } else { header + &plan.to_sql() };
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

/// The text of a checkpoint with every statement marked `-- pgmig:sensitive`: a covered migration has
/// one that is, and the schema does not say which part of it came from there (a function's body, a
/// default).
fn mark_sensitive(header: &str, file: &pgmig_sql::File) -> String {
    let marked = file.statements.iter().map(|s| format!("\n-- pgmig:{}\n{};\n", pgmig_sql::SENSITIVE, s.sql));
    std::iter::once(header.to_owned()).chain(marked).collect()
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
    if d.checkpoints().is_empty() {
        return crate::replay(d, shadow).map(drop);
    }
    let mut states = Vec::new();
    let mut replay = Replay::start(shadow)?;
    for f in d.files() {
        replay.run(d, f)?;
        let at = |c: &&pgmig_migrate::File| pgmig_migrate::compare_versions(&c.version, &f.version).is_eq();
        if let Some(c) = d.checkpoints().iter().find(at) {
            states.push((c, replay.state()?));
        }
    }
    drop(replay);
    for (c, (replayed, mut reasons)) in states {
        let path = d.path.join(&c.name);
        let file = split(&path, text(&path, c)?)?;
        reasons.extend(replayed.differences(&run(&path, &file, shadow)?, shadow)?);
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
    if let Some((c, covered)) = choice.start {
        let why = match revisions_schema_made(d, c, revisions_schema)? {
            Some(why) => Some(why),
            None => not_new(conn, d, covered, revisions_schema)?,
        };
        if why.is_some() {
            choice = Choice { start: None, skipped: why };
        }
    }
    Ok(choice)
}

/// Why `checkpoint` cannot run when it makes the revisions schema: that one is there by then, which a
/// migration's `IF NOT EXISTS` allows for and the checkpoint does not.
fn revisions_schema_made(d: &MigrationDir, checkpoint: &pgmig_migrate::File, revisions_schema: &str) -> Result<Option<String>> {
    let path = d.path.join(&checkpoint.name);
    let file = split(&path, text(&path, checkpoint)?)?;
    let made = file.statements.iter().any(|s| created_schema(&s.sql).is_some_and(|n| n == revisions_schema));
    Ok(made.then(|| format!("{} makes the revisions schema {revisions_schema}, which is there already", path.display())))
}

/// The schema a `CREATE SCHEMA` statement names.
fn created_schema(sql: &str) -> Option<String> {
    let t = pgmig_sql::tokens(sql);
    if t.len() < 3 || t[0] != "CREATE" || t[1] != "SCHEMA" {
        return None;
    }
    let at = if t[2] == "IF" { 5 } else { 2 };
    t.get(at).map(|name| norm(name))
}

/// Why the database is not like the empty one a checkpoint was made for: a schema or an extension that
/// is there already may be what a migration's `IF NOT EXISTS` allows for, and an unqualified name in
/// the migrations goes to the session's current schema where the checkpoint names `public`.
fn not_new(conn: &mut Conn, d: &MigrationDir, covered: &[pgmig_migrate::File], revisions_schema: &str) -> Result<Option<String>> {
    let model = crate::without_schema(&inspect(conn)?, revisions_schema);
    let found = diff(&Model::empty_database(), &model);
    if let Some(c) = found.first() {
        return Ok(Some(format!("the database is not like a new one ({} {})", c.kind().as_str(), c.object())));
    }
    let rows = conn.query("SELECT current_schema()")?;
    let schema = rows.into_iter().next().and_then(|r| r.into_iter().next()).flatten();
    if schema.as_deref() != Some("public") {
        return Ok(Some(format!("the session's current schema is {}, not public", schema.as_deref().unwrap_or("unset"))));
    }
    // A schema that comes before `public` on the path takes the unqualified names once a migration
    // makes it: by default one named like the role.
    let rows = conn.query("SELECT current_setting('search_path'), current_user")?;
    let mut row = rows.into_iter().next().unwrap_or_default().into_iter().map(Option::unwrap_or_default);
    let (search_path, role) = (row.next().unwrap_or_default(), row.next().unwrap_or_default());
    for entry in search_path.split(',').map(str::trim) {
        let name = match entry.strip_prefix('"').and_then(|e| e.strip_suffix('"')) {
            Some("$user") => role.clone(),
            Some(quoted) => quoted.replace("\"\"", "\""),
            None => entry.to_lowercase(),
        };
        if name == "public" {
            break;
        }
        for f in covered {
            if crate::split_migration(d, f)?.statements.iter().any(|s| may_create_schema(&s.sql, &name)) {
                return Ok(Some(format!(
                    "{} makes the schema {name}, which comes before public on the session's search_path",
                    d.path.join(&f.name).display()
                )));
            }
        }
    }
    Ok(None)
}

/// Whether a statement makes the schema `name`, or runs code that may.
fn may_create_schema(sql: &str, name: &str) -> bool {
    if let Some(made) = created_schema(sql) {
        return made == name;
    }
    let words = words(sql);
    let says = words.windows(2).any(|w| w[0] == "create" && w[1] == "schema");
    says && (sql.to_lowercase().contains(&name.to_lowercase()) || words.iter().any(|w| w == "current_user" || w == "session_user"))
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

/// The migrations of a directory run one by one in a fresh shadow database, with what they did that a
/// checkpoint cannot make again and the state need not show.
struct Replay {
    sh: Shadow,
    /// [`lasting`] before the first migration.
    before: BTreeSet<String>,
    reasons: Vec<String>,
    /// Statements that touch roles or the database from inside a function's body, which matter once
    /// something may have called it.
    bodies: Vec<String>,
    runs_code: bool,
    /// The server keeps the names of `NOT NULL` constraints (Postgres 18, pgmem).
    names_not_null: bool,
    /// A statement so far is marked `-- pgmig:sensitive`: no text or value it may have left is shown.
    sensitive: bool,
}

impl Replay {
    fn start(shadow: &ShadowSpec) -> Result<Replay> {
        let mut sh = shadow.open()?;
        let before = lasting(sh.conn())?;
        let rows = sh.conn().query("SELECT current_setting('server_version_num')::int >= 180000")?;
        let names_not_null = rows.first().and_then(|r| r.first()).and_then(Option::as_deref) == Some("t");
        // What an earlier run left would look like nothing new.
        if let Some(left) = before.iter().find(|name| !name.starts_with("database ")) {
            return Err(Error::CheckpointUnreadable(format!("the shadow database is not a new one, it has the {left}; drop it")));
        }
        Ok(Replay { sh, before, reasons: Vec::new(), bodies: Vec::new(), runs_code: false, names_not_null, sensitive: false })
    }

    fn run(&mut self, d: &MigrationDir, f: &pgmig_migrate::File) -> Result<()> {
        let file = crate::split_migration(d, f)?;
        for s in &file.statements {
            let at = |why: &str| format!("{}:{}: `{}`: {why}", f.name, s.pos.line, excerpt(s.shown()));
            self.sensitive |= s.is_sensitive();
            // As for a step of a plan: `IF NOT EXISTS` and `OR REPLACE` adopt nothing in a new
            // database, and must not hide what the rest of the statement says.
            for effect in classify_plan(&s.sql) {
                if let Effect::Unmodelled(what) = effect {
                    // What it is names words of the statement.
                    let what = if s.is_sensitive() { "it" } else { &what };
                    self.reasons.push(at(&format!("{what} is not modelled")));
                }
            }
            if !self.names_not_null && names_a_not_null(&s.sql) {
                self.reasons.push(at("this shadow does not keep the name of a NOT NULL constraint; use pgmem or Postgres 18"));
            }
            let words = words(&s.sql);
            let shared = touches_shared(&words);
            match words.first().map(String::as_str) {
                Some("do" | "select" | "call" | "execute" | "with") => {
                    self.runs_code = true;
                    self.reasons.extend(shared.then(|| at("roles and database settings are not in a checkpoint")));
                }
                Some("create") if shared => {
                    self.bodies.push(at("it may have run, and roles and database settings are not in a checkpoint"));
                }
                _ => {}
            }
        }
        migrate_apply::run_file(self.sh.conn(), &d.path.join(&f.name), &file)
    }

    /// The state now, and why a checkpoint cannot make it.
    fn state(&mut self) -> Result<(State, Vec<String>)> {
        let mut state = State::read(self.sh.conn())?;
        state.sensitive = self.sensitive;
        let mut reasons = self.reasons.clone();
        if self.runs_code {
            reasons.extend(self.bodies.iter().cloned());
        }
        let now = lasting(self.sh.conn())?;
        for name in now.difference(&self.before) {
            // A setting's value is part of its name here.
            let name = if self.sensitive { name.split('=').next().unwrap_or_default() } else { name };
            reasons.push(format!("{name}: made by the migrations, and not modelled"));
        }
        Ok((state, reasons))
    }
}

/// Whether a statement names a `NOT NULL` constraint.
fn names_a_not_null(sql: &str) -> bool {
    pgmig_sql::tokens(sql).windows(4).any(|t| t[0] == "CONSTRAINT" && t[2] == "NOT" && t[3] == "NULL")
}

/// The words of a statement, bodies and string literals included, in lower case.
fn words(sql: &str) -> Vec<String> {
    sql.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Whether a statement's text says, anywhere, that it changes a role, a membership or the settings of the
/// database or the server. A role outlives the shadow database, so one that is there already hides
/// that a migration makes it: only the text can tell.
fn touches_shared(words: &[String]) -> bool {
    let w = |i: usize| words.get(i).map_or("", String::as_str);
    (0..words.len()).any(|i| match (w(i), w(i + 1)) {
        ("create" | "alter" | "drop", "role" | "user" | "group") | ("alter", "database" | "system") => true,
        // `GRANT role TO role`: any other grant has an `ON`.
        ("grant", _) => w(i + 2) == "to",
        ("revoke", _) => w(i + 2) == "from",
        _ => false,
    })
}

/// Kinds of object pgmig does not model and that are in no schema, each with its catalog and an
/// expression naming one: wiping a Postgres shadow leaves them, so they are compared before and after
/// the replay, not with what the checkpoint makes in the same database.
const LASTING: &[(&str, &str, &str)] = &[
    ("event trigger", "pg_event_trigger", "x.evtname || ' on ' || x.evtevent || ' ' || x.evtenabled::text"),
    ("publication", "pg_publication", "x.pubname"),
    ("subscription", "pg_subscription", "x.subname"),
    ("foreign-data wrapper", "pg_foreign_data_wrapper", "x.fdwname"),
    ("foreign server", "pg_foreign_server", "x.srvname"),
    ("language", "pg_language", "x.lanname"),
    ("access method", "pg_am", "x.amname"),
    ("cast", "pg_cast", "format_type(x.castsource, NULL) || ' as ' || format_type(x.casttarget, NULL)"),
    ("default privilege", "pg_default_acl", "x.defaclobjtype::text || ' ' || x.defaclacl::text"),
    ("large object", "pg_largeobject_metadata", "x.oid::text"),
];

/// The objects of the [`LASTING`] kinds, those of extensions left out, and the settings and privileges
/// of the database itself (named `database ...`).
fn lasting(conn: &mut Conn) -> Result<BTreeSet<String>> {
    let mut queries: Vec<(&str, String)> = LASTING
        .iter()
        .map(|(kind, catalog, name)| {
            let sql = format!(
                "SELECT {name} FROM {catalog} x WHERE x.oid >= 16384 AND NOT EXISTS \
                 (SELECT 1 FROM pg_depend d WHERE d.classid = '{catalog}'::regclass AND d.objid = x.oid AND d.deptype = 'e')"
            );
            (*kind, sql)
        })
        .collect();
    let database = "(SELECT oid FROM pg_database WHERE datname = current_database())";
    queries.push((
        "database setting",
        format!("SELECT array_to_string(s.setconfig, ', ') FROM pg_db_role_setting s WHERE s.setdatabase = {database}"),
    ));
    queries.push(("database privileges", "SELECT datacl::text FROM pg_database WHERE datname = current_database()".to_owned()));
    let mut out = BTreeSet::new();
    for (kind, sql) in queries {
        out.extend(optional(conn, &sql)?.into_iter().filter_map(|r| r.into_iter().next().flatten()).map(|name| format!("{kind} {name}")));
    }
    Ok(out)
}

/// What else pgmig does not model, each kind with a query of an object's name and what is set on it: the
/// replay and the checkpoint must agree on them. They are for what no statement shows (a `DO` block, a
/// function call).
const UNMODELLED: &[(&str, &str)] = &[
    (
        "foreign table",
        "SELECT n.nspname || '.' || c.relname, '' FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'f'",
    ),
    ("statistics object", "SELECT n.nspname || '.' || x.stxname, '' FROM pg_statistic_ext x JOIN pg_namespace n ON n.oid = x.stxnamespace"),
    ("operator", "SELECT oid::regoperator::text, '' FROM pg_operator WHERE oid >= 16384"),
    (
        "operator class",
        "SELECT n.nspname || '.' || x.opcname, '' FROM pg_opclass x JOIN pg_namespace n ON n.oid = x.opcnamespace WHERE x.oid >= 16384",
    ),
    (
        "collation",
        "SELECT n.nspname || '.' || x.collname, '' FROM pg_collation x JOIN pg_namespace n ON n.oid = x.collnamespace WHERE x.oid >= 16384",
    ),
    (
        "conversion",
        "SELECT n.nspname || '.' || x.conname, '' FROM pg_conversion x JOIN pg_namespace n ON n.oid = x.connamespace WHERE x.oid >= 16384",
    ),
    (
        "text search configuration",
        "SELECT n.nspname || '.' || x.cfgname, '' FROM pg_ts_config x JOIN pg_namespace n ON n.oid = x.cfgnamespace WHERE x.oid >= 16384",
    ),
    (
        "text search dictionary",
        "SELECT n.nspname || '.' || x.dictname, '' FROM pg_ts_dict x JOIN pg_namespace n ON n.oid = x.dictnamespace WHERE x.oid >= 16384",
    ),
    (
        "rule",
        "SELECT n.nspname || '.' || c.relname || ' ' || r.rulename, r.ev_enabled::text FROM pg_rewrite r \
         JOIN pg_class c ON c.oid = r.ev_class JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND r.oid >= 16384",
    ),
    // A partition's parent is in the model.
    (
        "inheritance",
        "SELECT n.nspname || '.' || c.relname || ' from ' || pn.nspname || '.' || p.relname, i.inhseqno::text FROM pg_inherits i \
         JOIN pg_class c ON c.oid = i.inhrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_class p ON p.oid = i.inhparent JOIN pg_namespace pn ON pn.oid = p.relnamespace WHERE p.relkind = 'r'",
    ),
    (
        "storage of",
        "SELECT n.nspname || '.' || c.relname, 'row type ' || coalesce(y.typname, '-') || ', access method ' || coalesce(a.amname, '-') || ', tablespace ' || coalesce(s.spcname, '-') \
         || ', options ' || coalesce((SELECT string_agg(o, ', ' ORDER BY o) FROM unnest(c.reloptions) o), '-') \
         || ', TOAST options ' || coalesce((SELECT string_agg(o, ', ' ORDER BY o) FROM unnest(t.reloptions) o), '-') \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_am a ON a.oid = c.relam \
         LEFT JOIN pg_tablespace s ON s.oid = c.reltablespace LEFT JOIN pg_class t ON t.oid = c.reltoastrelid LEFT JOIN pg_type y ON y.oid = c.reloftype \
         WHERE c.relkind IN ('r', 'p', 'm', 'i', 'I') AND c.oid >= 16384 AND n.nspname <> 'pg_toast'",
    ),
    // Ubuntu's Postgres 16.16 stamps every column with an option of its own, `pg_attver`: the WAL position
    // of the statement that wrote it, different each time and set by no migration.
    (
        "column options of",
        "SELECT n.nspname || '.' || c.relname || '.' || a.attname, 'statistics ' || a.target || ', options ' || a.options FROM \
         (SELECT attrelid, attname, coalesce(attstattarget, -1) AS target, \
          coalesce((SELECT string_agg(o, ', ' ORDER BY o) FROM unnest(attoptions) o WHERE left(o, 10) <> 'pg_attver='), '-') AS options \
          FROM pg_attribute WHERE attnum > 0 AND NOT attisdropped) a \
         JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.oid >= 16384 AND (a.target <> -1 OR a.options <> '-')",
    ),
    // Postgres 18 and pgmem name them; before that there are none.
    (
        "NOT NULL constraint",
        "SELECT n.nspname || '.' || c.relname || '.' || a.attname, x.conname || ', validated ' || x.convalidated::text || ', no inherit ' \
         || x.connoinherit::text FROM pg_constraint x JOIN pg_class c ON c.oid = x.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = x.conkey[1] WHERE x.contype = 'n'",
    ),
    (
        "NOT NULL constraint of the domain",
        "SELECT n.nspname || '.' || y.typname, x.conname || ', validated ' || x.convalidated::text FROM pg_constraint x \
         JOIN pg_type y ON y.oid = x.contypid JOIN pg_namespace n ON n.oid = y.typnamespace WHERE x.contype = 'n'",
    ),
    (
        "clustering of",
        "SELECT n.nspname || '.' || c.relname, 'clustered' FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE i.indisclustered AND c.oid >= 16384",
    ),
    (
        "triggers switched off or changed on",
        "SELECT n.nspname || '.' || c.relname, count(*)::text FROM pg_trigger g JOIN pg_class c ON c.oid = g.tgrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE g.tgenabled <> 'O' GROUP BY 1",
    ),
    // The files after a checkpoint run in the session of the files before it.
    // Only what is not as the session began: a language adds settings of its own once it is loaded.
    ("session setting", "SELECT name, setting FROM pg_settings WHERE setting IS DISTINCT FROM reset_val"),
    ("session setting", "SELECT 'search_path', current_setting('search_path')"),
    ("session", "SELECT 'role', CASE WHEN current_user = session_user THEN '-' ELSE current_user::text END"),
];

/// Everything of a database that a checkpoint must make again.
struct State {
    model: Model,
    /// What the model does not hold, by object.
    facts: BTreeMap<String, String>,
    /// The rows of each table and materialized view (their number and digest), and the position of
    /// each sequence, by object.
    data: BTreeMap<String, String>,
    /// The `NOT NULL` constraints that do not have the name the server gives one.
    not_null_names: BTreeMap<(QualName, String), String>,
    /// [`Replay::sensitive`].
    sensitive: bool,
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
                let mut row = row.into_iter().map(Option::unwrap_or_default);
                if let (Some(name), Some(value)) = (row.next(), row.next()) {
                    found.insert(format!("{kind} {name}"), value);
                }
            }
        }
        Ok(State { model, facts: found, data: data(conn)?, not_null_names: not_null_names(conn)?, sensitive: false })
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
                    Some(_) if self.sensitive => out.push(format!("{name}{what}: differs from the checkpoint")),
                    None if self.sensitive => out.push(format!("{name}{what}: not made by the checkpoint")),
                    Some(has) => out.push(format!("{name}{what}: {had} when replayed, {has} from the checkpoint")),
                    None => out.push(format!("{name}{what}: not made by the checkpoint {had}").trim_end().to_owned()),
                }
            }
            out.extend(made.keys().filter(|n| !replayed.contains_key(*n)).map(|n| format!("{n}: only made by the checkpoint")));
        }
        Ok(out)
    }
}

/// The names of `NOT NULL` constraints (Postgres 18) that a new table's would not get by itself: one
/// that was written, or was made before its table or column was renamed.
fn not_null_names(conn: &mut Conn) -> Result<BTreeMap<(QualName, String), String>> {
    let rows = conn.query(
        "SELECT n.nspname, c.relname, a.attname, x.conname FROM pg_constraint x JOIN pg_class c ON c.oid = x.conrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = x.conkey[1] \
         WHERE x.contype = 'n' AND x.conname <> c.relname || '_' || a.attname || '_not_null'",
    )?;
    let mut out = BTreeMap::new();
    for row in rows {
        if let [Some(schema), Some(table), Some(column), Some(name)] = row.as_slice() {
            out.insert((QualName::new(schema, table), column.clone()), name.clone());
        }
    }
    Ok(out)
}

/// The rows of a query over a catalog the server may not have (pgmem).
fn optional(conn: &mut Conn, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
    match conn.query(sql) {
        // undefined_table, undefined_column, undefined_function, undefined_object, feature_not_supported
        Err(e) if e.code.as_deref().is_some_and(|c| ["42P01", "42703", "42883", "42704", "0A000"].contains(&c)) => Ok(Vec::new()),
        r => Ok(r?),
    }
}

/// The rows and sequence positions of a database. Those of an extension's tables are among them: what
/// its script put there is in both databases, and what a migration did is not.
fn data(conn: &mut Conn) -> Result<BTreeMap<String, String>> {
    let relations = conn.query(
        "SELECT n.nspname, c.relname, c.relkind::text, c.relispopulated::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'm', 'S') AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND left(n.nspname, 3) <> 'pg_'",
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
