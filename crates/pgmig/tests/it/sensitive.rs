//! `-- pgmig:sensitive`: the text of a marked statement is in no error, report, revisions row or log.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, Once};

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
struct Capture(Mutex<String>);

impl log::Log for Capture {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        ["tokio_postgres", "postgres", "pgmig"].iter().any(|t| m.target().starts_with(t))
    }
    fn log(&self, r: &log::Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let mut out = self.0.lock().expect("log");
        out.push_str(&r.args().to_string());
        out.push('\n');
    }
    fn flush(&self) {}
}

static LOG: Capture = Capture(Mutex::new(String::new()));

/// Its secret is its own: other tests of the binary may log theirs.
#[test]
fn the_driver_does_not_log_the_statement() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&LOG).expect("the only logger");
        log::set_max_level(log::LevelFilter::Trace);
    });
    let db = TestDb::new();
    let d = Dir::new(
        "SELECT 'logged_plain';\n-- pgmig:sensitive\nDO $$ BEGIN RAISE NOTICE 'logged_secret'; END $$;\n\
         -- pgmig:sensitive\nDROP TABLE IF EXISTS logged_secret;\n",
    );
    migrate_apply(&db.conninfo, &d.0, &ApplyOptions::default()).expect("apply");
    let log = LOG.0.lock().expect("log").clone();
    assert!(log.contains("logged_plain"), "the capture works: the driver logs other statements");
    assert!(!log.contains("logged_secret"), "{log}");
}
