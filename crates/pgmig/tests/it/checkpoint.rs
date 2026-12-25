//! Checkpoints (`migrate checkpoint`, `migrate apply` on a new database) on the test backend.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::revisions::{DEFAULT_SCHEMA, Kind, Revision, Table};
use pgmig::{
    ApplyOptions, Error, FileStatus, Guard, MigrateApplyReport, MigrateCheckpoint, Options, ShadowSpec, TxMode, migrate_apply,
    migrate_checkpoint, migrate_ls, migrate_rebase, migrate_rm, migrate_status, migrate_validate,
};

use crate::support::{TestDb, postgres_dsn};

/// A shadow on the test backend; keep the database alive as long as the spec is used.
fn shadow_spec() -> (ShadowSpec, Option<TestDb>) {
    if postgres_dsn().is_none() {
        return (ShadowSpec::Pgmem, None);
    }
    let db = TestDb::new();
    (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
}

/// A migration directory in a temp directory, hashed after every change; removed on drop.
struct Migrations(PathBuf);

impl Migrations {
    fn new(files: &[(&str, &str)]) -> Migrations {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_checkpoint_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let m = Migrations(path);
        for (name, sql) in files {
            m.write(name, sql);
        }
        m
    }

    fn write(&self, name: &str, sql: &str) {
        std::fs::create_dir_all(&self.0).expect("create temp dir");
        std::fs::write(self.0.join(name), sql).expect("write migration");
        pgmig::migrate_hash(&self.0).expect("hash");
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn checkpoint(&self, version: Option<&str>) -> pgmig::Result<MigrateCheckpoint> {
        let (shadow, _db) = shadow_spec();
        migrate_checkpoint(&self.0, version, &shadow)
    }

    fn validate(&self) -> pgmig::Result<()> {
        let (shadow, _db) = shadow_spec();
        migrate_validate(&self.0, Some(&shadow))
    }
}

impl Drop for Migrations {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn apply(db: &TestDb, m: &Migrations, opts: &ApplyOptions) -> pgmig::Result<MigrateApplyReport> {
    migrate_apply(&db.conninfo, m.path(), opts)
}

fn from_scratch() -> ApplyOptions {
    ApplyOptions { checkpoints: false, ..ApplyOptions::default() }
}

fn rows(db: &TestDb) -> Vec<Revision> {
    let mut conn = db.connect();
    match Table::open(&mut conn, DEFAULT_SCHEMA).expect("open") {
        Some(t) => t.read(&mut conn).expect("read"),
        None => vec![],
    }
}

fn statuses(r: &MigrateApplyReport) -> Vec<FileStatus> {
    r.files.iter().map(|f| f.status).collect()
}

/// Both hold the same schema, the revisions schema aside.
fn assert_same_schema(a: &TestDb, b: &TestDb) {
    let model = |db: &TestDb| Options::default().managed(&pgmig::inspect(&mut db.connect()).expect("inspect"));
    let (a, b) = (model(a), model(b));
    assert_eq!(pgmig::fingerprint(&a), pgmig::fingerprint(&b));
    // Real Postgres only: the fingerprint leaves out the catalog dependencies of a view, and pgmem
    // does not record the one on an enum when the view was made with an uncast literal (`mood = 'ok'`, tinkworks/pgmem#502).
    if postgres_dsn().is_some() {
        assert_eq!(a, b);
    }
}

const A: &str = "1_a.sql";
const B: &str = "2_b.sql";
const C: &str = "3_c.sql";

/// Three migrations that rewrite each other's objects, so a replay and the net state differ in text.
const FILES: &[(&str, &str)] = &[
    (
        A,
        "CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('ok', 'sad');
CREATE TABLE app.users (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name varchar(20), gone int, mood app.mood DEFAULT 'ok');
CREATE TABLE scratch (id int);",
    ),
    (
        B,
        "ALTER TABLE app.users DROP COLUMN gone, ALTER COLUMN name TYPE text, ALTER COLUMN name SET NOT NULL;
DROP TABLE scratch;
CREATE TABLE notes (id serial PRIMARY KEY, user_id bigint REFERENCES app.users (id), body text CHECK (body <> ''));
CREATE INDEX notes_user ON notes (user_id);
CREATE VIEW app.names AS SELECT id, name FROM app.users WHERE mood = 'ok';
COMMENT ON TABLE notes IS 'it''s a note';",
    ),
    (C, "ALTER TABLE notes ADD COLUMN pinned boolean NOT NULL DEFAULT false;"),
];

/// Done when: a fresh database applied from a checkpoint equals one replayed from scratch.
#[test]
fn a_database_from_a_checkpoint_equals_a_replayed_one() {
    let m = Migrations::new(FILES);
    let made = m.checkpoint(Some("2")).expect("checkpoint");
    assert_eq!(made.file, m.path().join("2_b.checkpoint.sql"));
    assert_eq!((made.version.as_str(), made.covers.as_slice()), ("2", [A.to_owned(), B.to_owned()].as_slice()));
    m.validate().expect("valid");

    let (scratch, fresh) = (TestDb::new(), TestDb::new());
    let r = apply(&scratch, &m, &from_scratch()).expect("replay");
    assert_eq!((r.applied, &r.checkpoint, &r.checkpoint_skipped), (3, &None, &None));

    let dry = apply(&fresh, &m, &ApplyOptions { dry_run: true, ..ApplyOptions::default() }).expect("dry run");
    assert_eq!(statuses(&dry), [FileStatus::Checkpointed, FileStatus::Checkpointed, FileStatus::Pending]);
    assert_eq!(dry.checkpoint.as_ref().map(|c| c.status), Some(FileStatus::Pending));
    assert!(rows(&fresh).is_empty(), "a dry run writes nothing");

    let r = apply(&fresh, &m, &ApplyOptions::default()).expect("from the checkpoint");
    assert_eq!(r.pending, [A, B, C]);
    assert_eq!(statuses(&r), [FileStatus::Checkpointed, FileStatus::Checkpointed, FileStatus::Applied]);
    let c = r.checkpoint.as_ref().expect("checkpoint");
    assert_eq!((c.file.as_str(), c.status, c.statement_timings.len()), ("2_b.checkpoint.sql", FileStatus::Applied, made.statements));
    assert_eq!((r.applied, r.statements), (1, made.statements + 1));

    assert_same_schema(&fresh, &scratch);
    // The history is a replay's, but for the kind and the times.
    let (a, b) = (rows(&fresh), rows(&scratch));
    assert_eq!(a.iter().map(|r| r.kind).collect::<Vec<_>>(), [Kind::Checkpoint, Kind::Checkpoint, Kind::Normal]);
    let facts = |rows: &[Revision]| rows.iter().map(|r| (r.version.clone(), r.hash.clone(), r.total, r.is_complete())).collect::<Vec<_>>();
    assert_eq!(facts(&a), facts(&b));

    // Both take the next migration, and neither has anything left.
    m.write("4_d.sql", "INSERT INTO app.users (name) VALUES ('ann'); INSERT INTO notes (user_id, body) SELECT id, 'hi' FROM app.users;");
    for db in [&fresh, &scratch] {
        let r = apply(db, &m, &ApplyOptions::default()).expect("next");
        assert_eq!((r.applied, r.checkpoint), (1, None));
        assert_eq!(db.connect().query("SELECT id, user_id FROM notes").expect("rows"), [[Some("1".to_owned()), Some("1".to_owned())]]);
        let s = migrate_status(&db.conninfo, m.path(), DEFAULT_SCHEMA).expect("status");
        assert!(s.pending.is_empty() && s.issues.is_empty(), "{s:?}");
    }
}

#[test]
fn a_database_with_anything_in_it_replays() {
    let m = Migrations::new(FILES);
    m.checkpoint(None).expect("checkpoint");
    // History: nothing of the checkpoint is considered.
    let db = TestDb::new();
    apply(&db, &m, &ApplyOptions { limit: Some(1), ..from_scratch() }).expect("first");
    let r = apply(&db, &m, &ApplyOptions::default()).expect("rest");
    assert_eq!((r.applied, r.checkpoint, r.checkpoint_skipped), (2, None, None));

    // An empty schema is no object, but the checkpoint would create it again.
    let m = Migrations::new(&[(A, "CREATE SCHEMA IF NOT EXISTS app; CREATE TABLE app.t (id int);")]);
    m.checkpoint(None).expect("checkpoint");
    let db = TestDb::new();
    db.connect().batch("CREATE SCHEMA app").expect("schema");
    let r = apply(&db, &m, &ApplyOptions::default()).expect("replay");
    assert_eq!((statuses(&r), r.checkpoint), (vec![FileStatus::Applied], None));
    assert!(r.checkpoint_skipped.expect("why").contains("not like a new one"));

    // Objects, under --allow-dirty.
    let db = TestDb::new();
    db.connect().batch("CREATE TABLE other (id int)").expect("table");
    let r = apply(&db, &m, &ApplyOptions { allow_dirty: true, ..ApplyOptions::default() }).expect("dirty");
    assert_eq!((statuses(&r), r.checkpoint), (vec![FileStatus::Applied], None));
}

/// An empty `schema_migrations` table is no history and no object; the checkpoint's version goes in it.
#[test]
fn an_empty_schema_migrations_table_gets_the_checkpoints_version() {
    let m = Migrations::new(FILES);
    m.checkpoint(Some("2")).expect("checkpoint");
    let db = TestDb::new();
    db.connect().batch("CREATE TABLE schema_migrations (version bigint PRIMARY KEY, dirty boolean NOT NULL)").expect("table");
    let r = apply(&db, &m, &ApplyOptions { limit: Some(2), ..ApplyOptions::default() }).expect("apply");
    assert_eq!(r.checkpoint.map(|c| c.file).as_deref(), Some("2_b.checkpoint.sql"), "{:?}", r.checkpoint_skipped);
    let row = db.connect().query("SELECT version, dirty FROM schema_migrations").expect("row");
    assert_eq!(row, [[Some("2".to_owned()), Some("f".to_owned())]]);
    let r = apply(&db, &m, &ApplyOptions::default()).expect("the rest");
    assert_eq!((r.applied, r.checkpoint), (1, None));
}

#[test]
fn the_newest_checkpoint_within_the_limit_is_used() {
    let m = Migrations::new(FILES);
    m.checkpoint(Some("1")).expect("first");
    m.checkpoint(Some(C)).expect("third");
    m.validate().expect("both valid");
    let start = |limit| {
        let db = TestDb::new();
        let r = apply(&db, &m, &ApplyOptions { limit, ..ApplyOptions::default() }).expect("apply");
        (r.checkpoint.map(|c| c.version), statuses(&MigrateApplyReport { files: r.files, ..MigrateApplyReport::default() }))
    };
    use FileStatus::{Applied, Checkpointed, Pending};
    assert_eq!(start(None), (Some("3".into()), vec![Checkpointed; 3]));
    assert_eq!(start(Some(2)), (Some("1".into()), vec![Checkpointed, Applied, Pending]));
    assert_eq!(start(Some(0)), (None, vec![Pending; 3]));
}

#[test]
fn every_transaction_mode_starts_from_the_checkpoint() {
    let m = Migrations::new(FILES);
    m.checkpoint(Some("2")).expect("checkpoint");
    let want = TestDb::new();
    apply(&want, &m, &from_scratch()).expect("replay");
    for tx_mode in [TxMode::All, TxMode::None] {
        let db = TestDb::new();
        let r = apply(&db, &m, &ApplyOptions { tx_mode, ..ApplyOptions::default() }).expect("apply");
        assert_eq!(statuses(&r), [FileStatus::Checkpointed, FileStatus::Checkpointed, FileStatus::Applied]);
        assert_same_schema(&db, &want);
    }
}

#[test]
fn a_failed_checkpoint_leaves_nothing_behind() {
    let m = Migrations::new(FILES);
    m.checkpoint(Some("2")).expect("checkpoint");
    let db = TestDb::new();
    let opts = ApplyOptions { after_sql: Some("SELECT 1 / 0".into()), ..ApplyOptions::default() };
    let err = apply(&db, &m, &opts).expect_err("the hook fails");
    let Error::MigrationStep { report, .. } = &err else { panic!("{err}") };
    assert_eq!(statuses(report), [FileStatus::Pending; 3]);
    assert_eq!(report.checkpoint.as_ref().map(|c| c.status), Some(FileStatus::Failed));
    assert!(rows(&db).is_empty());
    // A later file failing in the one transaction of the run undoes the checkpoint too.
    m.write("4_bad.sql", "SELECT nope;");
    let err = apply(&db, &m, &ApplyOptions { tx_mode: TxMode::All, ..ApplyOptions::default() }).expect_err("4 fails");
    let Error::MigrationFailed { report, .. } = &err else { panic!("{err}") };
    assert_eq!(statuses(report)[..2], [FileStatus::RolledBack; 2]);
    assert_eq!(rows(&db).iter().map(|r| r.version.as_str()).collect::<Vec<_>>(), ["4"], "only the failure is recorded");
}

/// What a checkpoint cannot make is refused, and nothing is written.
#[test]
fn a_checkpoint_that_would_lose_something_is_refused() {
    let table = "CREATE TABLE t (id serial PRIMARY KEY, v text);";
    let cases = [
        ("INSERT INTO t (v) VALUES ('seed');", "table public.t (data)"),
        // No row is left, but the next id is 2.
        ("INSERT INTO t (v) VALUES ('x'); DELETE FROM t;", "sequence public.t_id_seq (data)"),
        ("GRANT SELECT ON t TO PUBLIC;", "is not modelled"),
        ("ALTER TABLE t ENABLE ROW LEVEL SECURITY;", "is not modelled"),
        // Hidden from the statements: the catalog shows it.
        ("DO $$ BEGIN GRANT SELECT ON t TO PUBLIC; END $$;", "relation public.t: owner="),
    ];
    for (sql, why) in cases {
        let m = Migrations::new(&[(A, table), (B, sql)]);
        let err = m.checkpoint(None).expect_err(sql);
        assert!(matches!(&err, Error::CheckpointMismatch { .. }) && err.to_string().contains(why), "{sql}: {err}");
        assert!(!m.path().join("2_b.checkpoint.sql").exists());
        // The state before it can still be a checkpoint.
        m.checkpoint(Some("1")).expect(sql);
    }
}

/// Refused with `why` for each case: a migration after `CREATE TABLE t`.
fn assert_refused(cases: &[(&str, &str)]) {
    for (sql, why) in cases {
        let m = Migrations::new(&[(A, "CREATE TABLE t (id int, v text);"), (B, sql)]);
        let err = m.checkpoint(None).expect_err(sql);
        assert!(matches!(&err, Error::CheckpointMismatch { .. }) && err.to_string().contains(why), "{sql}: {err}");
    }
}

/// `IF NOT EXISTS` and `OR REPLACE` do not hide the rest of the statement.
#[test]
fn adopting_statements_are_read_to_the_end() {
    assert_refused(&[(
        "CREATE TABLE IF NOT EXISTS child (extra int) INHERITS (t);",
        "INHERITS, TABLESPACE, USING or TOAST options is not modelled",
    )]);
    // pgmem does not parse the two actions in one statement (tinkworks/pgmem#195).
    if postgres_dsn().is_some() {
        assert_refused(&[(
            "ALTER TABLE t ADD COLUMN IF NOT EXISTS x int, ALTER COLUMN v SET STATISTICS 500;",
            "SET STATISTICS is not modelled",
        )]);
    }
    let m = Migrations::new(&[
        (A, "CREATE TABLE IF NOT EXISTS t (id int); ALTER TABLE t ADD COLUMN IF NOT EXISTS x int; CREATE SCHEMA IF NOT EXISTS app;"),
        (B, "CREATE OR REPLACE VIEW v AS SELECT id FROM t; CREATE INDEX IF NOT EXISTS i ON t (id);"),
        (C, "CREATE EXTENSION IF NOT EXISTS citext; ALTER TABLE t ADD COLUMN mail citext;"),
    ]);
    m.checkpoint(None).expect("nothing is lost");
    m.validate().expect("valid");
}

/// What only looks different: storage options in another order, and the settings PL/pgSQL adds to a
/// session that has run a `DO` block.
#[test]
fn a_checkpoint_is_not_refused_for_how_it_was_made() {
    let m = Migrations::new(&[
        (A, "CREATE TABLE t (id int) WITH (fillfactor = 90); ALTER TABLE t SET (autovacuum_enabled = true, fillfactor = 80);"),
        (
            B,
            "DO $$ BEGIN CREATE TYPE mood AS ENUM ('ok'); EXCEPTION WHEN duplicate_object THEN NULL; END $$; ALTER TABLE t ADD COLUMN m mood;",
        ),
        (C, "DO $$ BEGIN EXECUTE 'ALTER TABLE t ADD COLUMN x int'; END $$; SET statement_timeout = '5s'; RESET statement_timeout;"),
    ]);
    m.checkpoint(None).expect("nothing is lost");
    m.validate().expect("valid");
}

/// Roles and the database's settings are named by code that ran, whether or not they are there already.
#[test]
fn code_that_changes_roles_or_the_database_is_refused() {
    let why = "roles and database settings are not in a checkpoint";
    assert_refused(&[
        // Never true, so the server gets no role from the test.
        ("DO $$ BEGIN IF current_user = '' THEN CREATE ROLE pgmig_never; END IF; END $$;", why),
        (
            "DO $$ BEGIN IF current_user = '' THEN EXECUTE format('ALTER DATABASE %I SET timezone = 1', current_database()); END IF; END $$;",
            why,
        ),
        ("DO $$ BEGIN IF current_user = '' THEN GRANT pg_monitor TO pgmig_never; END IF; END $$;", why),
        (
            "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN IF current_user = '' THEN DROP ROLE pgmig_never; END IF; RETURN 1; END $$; SELECT f();",
            why,
        ),
    ]);
    // A function nothing called is only a function.
    let m =
        Migrations::new(&[(A, "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN CREATE ROLE pgmig_never; RETURN 1; END $$;")]);
    m.checkpoint(None).expect("not called");
}

/// The files after a checkpoint would run in another session than the one the covered files left.
#[test]
fn a_session_setting_left_behind_is_refused() {
    assert_refused(&[
        ("CREATE SCHEMA app; SET search_path TO app;", "session setting search_path"),
        ("SELECT set_config('search_path', 'pg_temp', false);", "session setting search_path"),
    ]);
    let m = Migrations::new(&[(A, "CREATE SCHEMA app; SET search_path TO app; CREATE TABLE t (id int); RESET search_path;")]);
    m.checkpoint(None).expect("set back");
    let m = Migrations::new(&[(A, "CREATE SCHEMA app; SET LOCAL search_path TO app; CREATE TABLE t (id int);")]);
    m.checkpoint(None).expect("local to the file");
}

/// The text of a sensitive statement is in no refusal, and what it made is marked in the checkpoint.
#[test]
fn a_sensitive_statement_stays_so() {
    let table = "CREATE TABLE t (id int);";
    for sql in [
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY, ALTER COLUMN id SET DEFAULT 2222",
        "SET search_path TO hunter2222",
        "DO $$ BEGIN IF current_user = 'hunter2222' THEN CREATE ROLE pgmig_never; END IF; END $$",
        "SET hunter2222.x = '2222'",
    ] {
        let m = Migrations::new(&[(A, table), (B, &format!("-- pgmig:sensitive\n{sql};"))]);
        let err = m.checkpoint(None).expect_err(sql);
        assert!(!err.to_string().contains("2222") && !format!("{err:?}").contains("2222"), "{sql}: {err}");
    }

    let secret = "CREATE FUNCTION f() RETURNS text LANGUAGE sql AS $$ SELECT 'hunter2222'::text $$;";
    let m = Migrations::new(&[(A, table), (B, &format!("-- pgmig:sensitive\n{secret}"))]);
    let made = m.checkpoint(None).expect("a function is modelled");
    m.validate().expect("valid");
    assert!(std::fs::read_to_string(&made.file).expect("read").contains("hunter2222"), "it has to make the function");
    let shown = pgmig::migrate_show(m.path(), "2_b.checkpoint.sql").expect("show").sql;
    assert!(!shown.contains("hunter2222") && shown.contains("<sensitive statement>"), "{shown}");
    let db = TestDb::new();
    let r = apply(&db, &m, &ApplyOptions::default()).expect("apply");
    assert_eq!(r.checkpoint.map(|c| c.statements), Some(made.statements));
    assert_eq!(db.connect().query("SELECT f()").expect("f"), [[Some("hunter2222".to_owned())]]);
    // Made on its own, the state before it has nothing to hide.
    let first = m.checkpoint(Some("1")).expect("first");
    assert!(!std::fs::read_to_string(&first.file).expect("read").contains("sensitive"));
}

/// Whether the test backend keeps the names of `NOT NULL` constraints: Postgres 18, and pgmem.
fn names_not_null(db: &TestDb) -> bool {
    let rows = db.connect().query("SELECT current_setting('server_version_num')::int >= 180000").expect("version");
    rows[0][0].as_deref() == Some("t")
}

/// A later file may drop or validate a `NOT NULL` constraint by a name that was written, or that is
/// the one of a table or column renamed since.
#[test]
fn not_null_constraints_keep_their_names() {
    let named = "CREATE TABLE t (id int CONSTRAINT id_set NOT NULL, v text);";
    if !names_not_null(&TestDb::new()) {
        // The name is lost on this shadow: a database of a newer version would get another.
        let err = Migrations::new(&[(A, named)]).checkpoint(None).expect_err("named");
        assert!(err.to_string().contains("does not keep the name of a NOT NULL constraint"), "{err}");
        return;
    }
    let m = Migrations::new(&[
        (A, named),
        (B, "CREATE TABLE a (id int PRIMARY KEY, x int NOT NULL); ALTER TABLE a RENAME TO b; ALTER TABLE b RENAME COLUMN x TO y;"),
    ]);
    m.checkpoint(None).expect("checkpoint");
    m.validate().expect("valid");
    m.write(C, "ALTER TABLE t DROP CONSTRAINT id_set; ALTER TABLE b DROP CONSTRAINT a_x_not_null;");
    let (scratch, fresh) = (TestDb::new(), TestDb::new());
    apply(&scratch, &m, &from_scratch()).expect("replay");
    let r = apply(&fresh, &m, &ApplyOptions::default()).expect("from the checkpoint");
    assert!(r.checkpoint.is_some(), "{:?}", r.checkpoint_skipped);
    assert_same_schema(&fresh, &scratch);

    // Not something `CREATE TABLE` can say.
    assert_refused(&[("ALTER TABLE t ADD CONSTRAINT v_set NOT NULL v NOT VALID;", "NOT NULL constraint public.t.v")]);
}

/// Unqualified names go to a schema earlier on the `search_path` than `public` as soon as it exists.
#[test]
fn a_schema_that_takes_the_unqualified_names_is_replayed() {
    let db = TestDb::new();
    let role = db.connect().query("SELECT current_user").expect("role")[0][0].clone().expect("role");
    let mut makes = vec![format!("CREATE SCHEMA {role};")];
    // pgmem does not run `CREATE SCHEMA` in a `DO` block (tinkworks/pgmem#505).
    if postgres_dsn().is_some() {
        makes.push("DO $$ BEGIN EXECUTE format('CREATE SCHEMA %I', current_user); END $$;".to_owned());
    }
    for make in makes {
        // Qualified for the shadow's sake, whose role may be the same.
        let m = Migrations::new(&[(A, &format!("{make} CREATE TABLE public.t (id int);"))]);
        m.checkpoint(None).expect("checkpoint");
        let db = TestDb::new();
        let r = apply(&db, &m, &ApplyOptions::default()).expect("replay");
        assert_eq!((statuses(&r), &r.checkpoint), (vec![FileStatus::Applied], &None));
        let why = r.checkpoint_skipped.expect("why");
        assert!(why.contains("comes before public on the session's search_path"), "{why}");
    }
    let m = Migrations::new(&[(A, "CREATE SCHEMA other; CREATE TABLE t (id int);")]);
    m.checkpoint(None).expect("checkpoint");
    assert!(apply(&TestDb::new(), &m, &ApplyOptions::default()).expect("apply").checkpoint.is_some());
}

/// The revisions schema is there before the first file runs.
#[test]
fn a_checkpoint_that_makes_the_revisions_schema_is_not_used() {
    let m = Migrations::new(&[(A, "CREATE SCHEMA IF NOT EXISTS app; CREATE TABLE app.t (id int);")]);
    m.checkpoint(None).expect("checkpoint");
    let opts = |schema: &str| ApplyOptions { revisions_schema: schema.into(), ..ApplyOptions::default() };
    let r = apply(&TestDb::new(), &m, &opts("app")).expect("replay");
    assert_eq!((statuses(&r), r.checkpoint), (vec![FileStatus::Applied], None));
    assert!(r.checkpoint_skipped.expect("why").contains("makes the revisions schema app"));
    assert!(apply(&TestDb::new(), &m, &opts("ops")).expect("apply").checkpoint.is_some());
}

/// Real Postgres only: pgmem does not parse `CREATE TABLE ... OF`.
#[test]
fn a_typed_table_is_refused() {
    if postgres_dsn().is_some() {
        assert_refused(&[("CREATE TYPE addr AS (z int); CREATE TABLE home OF addr;", "storage of public.home: row type addr")]);
    }
}

/// Real Postgres only: the catalogs show what a `DO` block hides. pgmem has none of these.
#[test]
fn what_a_do_block_hides_is_refused() {
    if postgres_dsn().is_none() {
        return;
    }
    let hidden = |sql: &str| format!("DO $$ BEGIN {sql} END $$;");
    let cases = [
        ("CREATE TABLE child (extra int) INHERITS (t);", "inheritance public.child from public.t"),
        ("ALTER TABLE t ALTER COLUMN v SET STATISTICS 500;", "column options of public.t.v"),
        ("ALTER TABLE t SET (toast.autovacuum_enabled = false);", "storage of public.t"),
        ("CREATE INDEX i ON t (id); ALTER TABLE t CLUSTER ON i;", "clustering of public.i"),
        ("SET search_path TO pg_temp;", "session setting search_path"),
        // In no schema, so the shadow's wipe leaves it.
        ("CREATE PUBLICATION pgmig_pub;", "publication pgmig_pub: made by the migrations"),
        ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC;", "default privilege r"),
        ("EXECUTE 'ALTER ' || 'DATA' || 'BASE ' || quote_ident(current_database()) || ' SET work_mem = 4097';", "database setting"),
        // The table of an extension, with a row in it.
        (
            "CREATE EXTENSION citext; CREATE TABLE jobs (id int); ALTER EXTENSION citext ADD TABLE jobs; INSERT INTO jobs VALUES (1);",
            "table public.jobs (data)",
        ),
    ];
    for (sql, why) in cases {
        assert_refused(&[(&hidden(sql), why)]);
    }

    // What is left in the shadow would hide itself the next time.
    let m = Migrations::new(&[(A, &hidden("CREATE PUBLICATION pgmig_pub;"))]);
    let db = TestDb::new();
    let shadow = ShadowSpec::Postgres(db.conninfo.clone());
    migrate_checkpoint(m.path(), None, &shadow).expect_err("made");
    let err = migrate_checkpoint(m.path(), None, &shadow).expect_err("left");
    assert!(matches!(&err, Error::CheckpointUnreadable(e) if e.contains("publication pgmig_pub")), "{err}");
}

#[test]
fn a_stale_checkpoint_is_reported_and_not_used() {
    let m = Migrations::new(FILES);
    m.checkpoint(Some("2")).expect("checkpoint");
    // Changed behind pgmig's back, then hashed.
    m.write(A, &format!("{}\nCREATE TABLE late (id int);", FILES[0].1));
    let err = migrate_validate(m.path(), None).expect_err("stale");
    assert!(matches!(&err, Error::CheckpointStale { path, .. } if path.ends_with("2_b.checkpoint.sql")), "{err}");
    assert!(migrate_ls(m.path(), None, DEFAULT_SCHEMA).expect("ls").checkpoints[0].stale.is_some());
    let db = TestDb::new();
    let r = apply(&db, &m, &ApplyOptions::default()).expect("replays");
    assert_eq!((r.applied, r.checkpoint), (3, None));
    assert!(r.checkpoint_skipped.expect("why").contains("2_b.checkpoint.sql is stale"));

    // A checkpoint edited by hand is found by comparing it.
    migrate_rm(m.path(), "2_b.checkpoint.sql", &Guard::default()).expect("rm");
    let c = m.checkpoint(Some("2")).expect("again");
    let sql = std::fs::read_to_string(&c.file).expect("read");
    m.write("2_b.checkpoint.sql", &format!("{sql}\nCREATE TABLE extra (id int);\n"));
    migrate_validate(m.path(), None).expect("the hashes match");
    let err = m.validate().expect_err("differs");
    assert!(matches!(&err, Error::CheckpointMismatch { .. }) && err.to_string().contains("public.extra"), "{err}");
}

#[test]
fn covered_migrations_stay_as_they_are() {
    let m = Migrations::new(FILES);
    m.checkpoint(Some("2")).expect("checkpoint");
    assert!(matches!(m.checkpoint(Some("2")), Err(Error::Migrate(_))), "never replaced");
    let covers = |r: pgmig::Result<()>| assert!(matches!(&r, Err(Error::CheckpointCovers { .. })), "{r:?}");
    covers(migrate_rm(m.path(), "1", &Guard::default()).map(drop));
    covers(migrate_rebase(m.path(), &["1".into()], &Guard::default()).map(drop));
    // A file merged in below the checkpoint moves after it, which makes the checkpoint good again.
    std::fs::write(m.path().join("0_merged.sql"), "CREATE TABLE merged (id int);").expect("write");
    migrate_rebase(m.path(), &["0_merged.sql".into()], &Guard::default()).expect("rebase");
    // The file after the checkpoint goes, and new ones come, with the checkpoint kept in the sum file.
    migrate_rm(m.path(), "3", &Guard::default()).expect("rm 3");
    pgmig::migrate_new(m.path(), "next").expect("new");
    m.validate().expect("valid");
    let sum = std::fs::read_to_string(m.path().join("pgmig.sum")).expect("sum");
    assert!(sum.contains("2_b.checkpoint.sql h1:"), "{sum}");
}

#[test]
fn a_policy_judges_the_checkpoint_instead_of_what_it_covers() {
    let m = Migrations::new(&[
        ("1_a.sql", "CREATE TABLE a (x int);\nCREATE TABLE gone (x int);\n"),
        ("2_b.sql", "DROP TABLE gone;\nCREATE TABLE b (x int);\n"),
    ]);
    m.checkpoint(None).expect("checkpoint");
    m.write("3_c.sql", "CREATE TABLE c (x int);\n");
    let with = |rule: pgmig::StatementRule, checkpoints: bool| {
        let policy = pgmig::StatementPolicy { rules: [("r".to_owned(), rule)].into() };
        ApplyOptions { policy, checkpoints, ..ApplyOptions::default() }
    };
    let no_drops = |checkpoints| with(pgmig::StatementRule { deny: Some(vec!["drop_*".into()]), ..Default::default() }, checkpoints);
    let cap = |n| with(pgmig::StatementRule { max_statements: Some(n), ..Default::default() }, true);

    let db = TestDb::new();
    // The replay drops a table, the checkpoint does not.
    assert!(matches!(apply(&db, &m, &no_drops(false)), Err(Error::PolicyDenied { .. })));
    // Two tables from the checkpoint and one from the file after it.
    let Err(Error::PolicyDenied { violations }) = apply(&db, &m, &cap(2)) else { panic!("expected a denied run") };
    assert_eq!(violations[0].message, "3 statements to run, more than the 2 allowed");
    assert_eq!(rows(&db), []);
    assert!(apply(&db, &m, &no_drops(true)).expect("apply").checkpoint.is_some());
}
