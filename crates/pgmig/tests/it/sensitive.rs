//! `-- pgmig:sensitive`: the text of a marked statement is in no error, report, revisions row or log.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, Once};
use std::thread::{self, ThreadId};

use pgmig::revisions::{DEFAULT_SCHEMA, Table};
use pgmig::{ApplyOptions, Current, Error, Model, Options, ShadowSpec, Source, TxMode, migrate_apply, migrate_show, schema_validate};

use crate::support::TestDb;

const SECRET: &str = "hunter2";
const FILE: &str = "1_a.sql";
/// The server's message quotes the statement: `syntax error at or near "hunter2"`.
const SYNTAX: &str = "SELECT hunter2 hunter2 hunter2";

/// A migration directory in a temp directory, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(sql: &str) -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_sensitive_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        std::fs::write(path.join(FILE), sql).expect("write migration");
        pgmig::migrate_hash(&path).expect("hash");
        Dir(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every way an error is shown: its message, its `Debug` and the JSON of the library surface.
fn everything(e: &Error) -> String {
    format!("{e}\n{e:?}\n{}", serde_json::to_string(&pgmig::api::ApiError::from(e)).expect("json"))
}

fn assert_withheld(e: &Error, code: &str) {
    let shown = everything(e);
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(shown.contains(code), "the SQLSTATE stays: {shown}");
}

/// The whole revisions table as text.
fn revisions(db: &TestDb) -> String {
    let rows = db.connect().query(&format!("SELECT * FROM {DEFAULT_SCHEMA}.pgmig_revisions")).expect("revisions");
    format!("{rows:?}")
}

#[test]
fn a_failing_sensitive_statement_is_withheld_in_every_mode() {
    for tx_mode in [TxMode::File, TxMode::All, TxMode::None] {
        let db = TestDb::new();
        let d = Dir::new(&format!("CREATE TABLE a (id int);\n-- pgmig:sensitive\n{SYNTAX};\n"));
        let opts = ApplyOptions { tx_mode, ..ApplyOptions::default() };
        let e = migrate_apply(&db.conninfo, &d.0, &opts).expect_err("syntax error");
        assert_withheld(&e, "42601");
        assert!(e.to_string().contains(&format!("{FILE}:3:")), "the position stays: {e}");
        assert!(matches!(&e, Error::MigrationFailed { statement, .. } if statement == "<sensitive statement>"), "{e:?}");
        let rows = revisions(&db);
        assert!(!rows.contains(SECRET) && rows.contains("<sensitive statement>") && rows.contains("42601"), "{tx_mode:?}: {rows}");
        let status = pgmig::migrate_status(&db.conninfo, &d.0, DEFAULT_SCHEMA).expect("status");
        assert!(!format!("{status:?}").contains(SECRET), "{status:?}");
    }
}

/// The row that marks a statement in flight is written before the statement runs, so the statement
/// itself can read it.
#[test]
fn the_in_flight_mark_does_not_hold_the_text() {
    let db = TestDb::new();
    let d = Dir::new(&format!(
        "-- pgmig:txmode none\n\nCREATE TABLE seen (stmt text);\n\
         -- pgmig:sensitive\nINSERT INTO seen SELECT error_stmt FROM {DEFAULT_SCHEMA}.pgmig_revisions WHERE '{SECRET}' <> '';\n"
    ));
    let report = migrate_apply(&db.conninfo, &d.0, &ApplyOptions::default()).expect("apply");
    assert!(!format!("{report:?}").contains(SECRET));
    let mut conn = db.connect();
    assert_eq!(conn.query("SELECT stmt FROM seen").expect("seen"), [[Some("<sensitive statement>".to_owned())]]);
    let table = Table::open(&mut conn, DEFAULT_SCHEMA).expect("open").expect("table");
    assert!(table.read(&mut conn).expect("read")[0].is_complete());
    assert!(!revisions(&db).contains(SECRET));
}

/// The driver looks up an enum's type with a query of its own; in the aborted transaction that query's
/// 25P02 must not stand in for the statement's own error.
#[test]
fn a_failing_statement_that_returns_an_enum_keeps_its_sqlstate() {
    for tx_mode in [TxMode::File, TxMode::All, TxMode::None] {
        let db = TestDb::new();
        db.connect()
            .batch("CREATE TYPE k AS ENUM ('a'); CREATE TABLE t (id int PRIMARY KEY, k k); INSERT INTO t VALUES (1, 'a')")
            .expect("setup");
        let d = Dir::new("-- pgmig:sensitive\nINSERT INTO t VALUES (1, 'a') RETURNING k;\n");
        let opts = ApplyOptions { tx_mode, baseline: None, allow_dirty: true, ..ApplyOptions::default() };
        let e = migrate_apply(&db.conninfo, &d.0, &opts).expect_err("duplicate key");
        assert_withheld(&e, "23505");
        assert!(!everything(&e).contains("25P02"), "{e:?}");
        assert!(revisions(&db).contains("23505"), "{tx_mode:?}");
    }
}

/// An assertion's rows are needed, so there the lookup cannot be avoided: the error says that the cause
/// is lost and does not pass 25P02 off as it.
#[test]
fn a_query_that_loses_its_error_says_so() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch("CREATE TYPE k AS ENUM ('a'); BEGIN").expect("setup");
    let e = conn.query_sensitive("SELECT 'a'::k, 1 / (count(*) - 1) FROM (VALUES ('hunter2')) v").expect_err("division by zero");
    assert_eq!(e.code, None, "{e}");
    assert!(e.message.contains("cause is unknown"), "{e}");
    conn.batch("ROLLBACK").expect("rollback");
    let e = conn.query_sensitive("SELECT 1 / (count(*) - 1) FROM (VALUES ('hunter2')) v").expect_err("division by zero");
    assert_eq!(e.code.as_deref(), Some("22012"), "{e}");
}

/// Only Postgres has types without binary output here: pgmem may answer such a query.
#[test]
fn a_type_without_binary_output_is_explained() {
    if std::env::var_os("PGMIG_TEST_DSN").is_none() {
        return;
    }
    let e = TestDb::new().connect().run_sensitive("SELECT 'postgres=r/postgres'::aclitem").expect_err("no binary output");
    assert_eq!(e.code.as_deref(), Some("42883"), "{e}");
    assert!(e.message.contains("cast the column to text"), "{e}");
}

/// The hint about a leftover index stays, without the index's name.
#[test]
fn a_failed_sensitive_concurrent_index_still_warns() {
    let db = TestDb::new();
    db.connect().batch("CREATE TABLE t (a int); INSERT INTO t VALUES (7), (7)").expect("setup");
    let d = Dir::new("-- pgmig:txmode none\n\n-- pgmig:sensitive\nCREATE UNIQUE INDEX CONCURRENTLY hunter2 ON t (a);\n");
    let opts = ApplyOptions { allow_dirty: true, ..ApplyOptions::default() };
    let e = migrate_apply(&db.conninfo, &d.0, &opts).expect_err("duplicates");
    assert_withheld(&e, "23505");
    assert!(e.to_string().contains("INVALID index"), "{e}");
}

#[test]
fn a_sensitive_assertion_is_withheld() {
    for (query, says) in [
        ("SELECT 'hunter2' = 'x'", "returned false"),
        ("SELECT NULL::boolean AS hunter2", "returned NULL"),
        ("SELECT 'hunter2'::text", "must return a boolean"),
        (SYNTAX, "42601"),
    ] {
        let db = TestDb::new();
        let d = Dir::new(&format!("-- pgmig:sensitive\n-- pgmig:assert\n{query};\nCREATE TABLE a (id int);\n"));
        let e = migrate_apply(&db.conninfo, &d.0, &ApplyOptions::default()).expect_err("assertion");
        assert!(matches!(e, Error::AssertionFailed { .. }), "{e:?}");
        assert_withheld(&e, says);
    }
    let db = TestDb::new();
    let d = Dir::new("-- pgmig:assert\n-- pgmig:sensitive\nSELECT 'hunter2' <> 'x';\nCREATE TABLE a (id int);\n");
    assert_eq!(migrate_apply(&db.conninfo, &d.0, &ApplyOptions::default()).expect("a true one passes").applied, 1);
}

#[test]
fn the_shadow_database_withholds_too() {
    let sql = format!("-- pgmig:sensitive\n{SYNTAX};\n");
    let d = Dir::new(&sql);
    for source in [Source::Sql(d.0.join(FILE)), Source::Migrations(d.0.clone())] {
        let db = TestDb::new();
        let e = schema_validate(&source, &ShadowSpec::Postgres(db.conninfo.clone())).expect_err("syntax error");
        assert!(matches!(e, Error::Load { .. }), "{e:?}");
        assert_withheld(&e, "42601");
    }
    let db = TestDb::new();
    let shadow = ShadowSpec::Postgres(db.conninfo.clone());
    let empty = Model::empty_database();
    let e =
        pgmig::verify_migration_sql(Current::Migrations(None), &sql, "edited", &empty, &shadow, &Options::default()).expect_err("syntax");
    assert!(matches!(e, Error::VerifyStatement { .. }), "{e:?}");
    assert_withheld(&e, "42601");
}

#[test]
fn migrate_show_withholds_the_statement() {
    let d = Dir::new("CREATE TABLE a (id int);\n-- pgmig:sensitive\nALTER ROLE app PASSWORD 'hunter2';\nSELECT 1;\n");
    let shown = migrate_show(&d.0, "1").expect("show");
    assert_eq!(shown.sql, "CREATE TABLE a (id int);\n-- pgmig:sensitive\n<sensitive statement>;\nSELECT 1;\n");
}

#[test]
fn a_misplaced_mark_stops_the_run_before_anything_runs() {
    let db = TestDb::new();
    let d = Dir::new("CREATE TABLE a (id int);\n-- pgmig:sensitive\n\nSELECT 'hunter2';\n");
    let e = migrate_apply(&db.conninfo, &d.0, &ApplyOptions::default()).expect_err("misplaced");
    assert!(matches!(e, Error::Split { .. }), "{e:?}");
    assert_withheld(&e, "directly above its statement");
    assert_eq!(db.connect().query("SELECT count(*) FROM pg_class WHERE relname = 'a'").expect("count"), [[Some("0".to_owned())]]);
}

/// What the client side logs, at the most verbose level. The embedded pgmem server runs in this
/// process too, and its parser logs what it parses: that is the server's log, not pgmig's.
struct Capture(Mutex<Vec<(ThreadId, String)>>);

impl log::Log for Capture {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        ["tokio_postgres", "postgres", "pgmig"].iter().any(|t| m.target().starts_with(t))
    }
    fn log(&self, r: &log::Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        self.0.lock().expect("log").push((thread::current().id(), r.args().to_string()));
    }
    fn flush(&self) {}
}

static LOG: Capture = Capture(Mutex::new(Vec::new()));

/// Capture what the driver logs from here on, other tests' statements too.
fn start_log() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&LOG).expect("the only logger");
        log::set_max_level(log::LevelFilter::Trace);
    });
}

/// What the driver logged on this thread while `f` ran, and `f`'s result. The driver logs a statement on the
/// thread that runs it, so other tests of the process are left out.
pub fn logged<T>(f: impl FnOnce() -> T) -> (T, String) {
    start_log();
    let before = LOG.0.lock().expect("log").len();
    let out = f();
    let here = thread::current().id();
    let entries = LOG.0.lock().expect("log");
    let log = entries[before..].iter().filter(|(thread, _)| *thread == here).map(|(_, text)| format!("{text}\n")).collect();
    (out, log)
}

/// Its secret is its own: other tests of the binary may log theirs.
#[test]
fn the_driver_does_not_log_the_statement() {
    start_log();
    let db = TestDb::new();
    let d = Dir::new(
        "SELECT 'logged_plain';\n-- pgmig:sensitive\nDO $$ BEGIN RAISE NOTICE 'logged_secret'; END $$;\n\
         -- pgmig:sensitive\nDROP TABLE IF EXISTS logged_secret;\n",
    );
    migrate_apply(&db.conninfo, &d.0, &ApplyOptions::default()).expect("apply");
    let log: String = LOG.0.lock().expect("log").iter().map(|(_, text)| format!("{text}\n")).collect();
    assert!(log.contains("logged_plain"), "the capture works: the driver logs other statements");
    assert!(!log.contains("logged_secret"), "{log}");
}
