//! Test databases: pgmem by default, real Postgres when `PGMIG_TEST_DSN` is set.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use pgmig::{Conn, Shadow, ShadowSpec};

pub fn postgres_dsn() -> Option<String> {
    std::env::var("PGMIG_TEST_DSN").ok().filter(|s| !s.is_empty())
}

/// What inspection says of a new database on this backend.
pub fn new_database() -> pgmig::Model {
    pgmig::inspect(&mut TestDb::new().connect()).expect("inspect")
}

/// Plan statements, or changes as skipped ones print, without the renames of `NOT NULL` constraints: whether
/// they are there depends on the server's version. The corpus and `not_null_names` test them.
pub fn without_not_null_names(lines: &[String]) -> Vec<&str> {
    let renames = |s: &str| s.starts_with("rename_not_null ") || (s.contains(" RENAME CONSTRAINT ") && s.ends_with("_not_null"));
    lines.iter().map(String::as_str).filter(|s| !renames(s)).collect()
}

pub fn backend_name() -> &'static str {
    if postgres_dsn().is_some() { "postgres" } else { "pgmem" }
}

/// A new, empty database, dropped with the value.
pub struct TestDb {
    pub conninfo: String,
    keep: Keep,
}

enum Keep {
    #[cfg(feature = "shadow")]
    Pgmem {
        server: pgmem::Server,
    },
    Postgres {
        admin: String,
        name: String,
    },
}

/// No database to use: neither `PGMIG_TEST_DSN` nor the pgmem test harness (the `shadow` feature).
#[cfg(not(feature = "shadow"))]
fn no_database() -> ! {
    panic!("no test database: set PGMIG_TEST_DSN or build the tests with --features shadow")
}

impl TestDb {
    pub fn new() -> TestDb {
        match postgres_dsn() {
            None => {
                #[cfg(feature = "shadow")]
                {
                    let server = pgmem::Server::start().expect("start pgmem");
                    TestDb { conninfo: server.conninfo(), keep: Keep::Pgmem { server } }
                }
                #[cfg(not(feature = "shadow"))]
                no_database()
            }
            Some(admin) => TestDb::on_postgres(admin, None),
        }
    }

    /// A new database on the server `admin` connects to: empty, or a copy of the database `template`.
    fn on_postgres(admin: String, template: Option<&str>) -> TestDb {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("pgmig_test_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        create_database(&admin, &name, template);
        TestDb { conninfo: format!("{admin} dbname={name}"), keep: Keep::Postgres { admin, name } }
    }

    /// A new database that holds what this one holds now. Postgres copies only a database nobody is connected
    /// to, so this ends every session on this one.
    pub fn copy(&self) -> TestDb {
        match &self.keep {
            #[cfg(feature = "shadow")]
            Keep::Pgmem { server } => {
                let server = server.fork().expect("fork pgmem");
                TestDb { conninfo: server.conninfo(), keep: Keep::Pgmem { server } }
            }
            Keep::Postgres { admin, name } => TestDb::on_postgres(admin.clone(), Some(name)),
        }
    }

    pub fn connect(&self) -> Conn {
        Conn::connect(&self.conninfo).expect("connect to test database")
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        match &self.keep {
            #[cfg(feature = "shadow")]
            Keep::Pgmem { .. } => {}
            Keep::Postgres { admin, name } => drop_database(admin, name),
        }
    }
}

/// Runs `f` on an idle admin session, or a new one, and keeps the session for the next call: a test makes and
/// drops several databases, and opening a session for each step costs the server more than most of the steps. A
/// session whose statement failed is not kept. The process ends the others when it exits.
fn with_admin(admin: &str, f: impl FnOnce(&mut Conn) -> pgmig_conn::Result<()>) -> pgmig_conn::Result<()> {
    static IDLE: Mutex<Vec<Conn>> = Mutex::new(Vec::new());
    let idle = IDLE.lock().unwrap_or_else(PoisonError::into_inner).pop();
    let mut conn = match idle {
        Some(conn) => conn,
        None => Conn::connect(admin)?,
    };
    f(&mut conn)?;
    IDLE.lock().unwrap_or_else(PoisonError::into_inner).push(conn);
    Ok(())
}

/// Creates a test database, empty or a copy of `template`. Copying files takes about half the time of writing
/// their pages to the WAL, but waits for two checkpoints: only on a server that never waits for the disk (`fsync`
/// off, as in CI) is it the faster way.
fn create_database(admin: &str, name: &str, template: Option<&str>) {
    with_admin(admin, |c| {
        let mut from = String::new();
        if let Some(template) = template {
            end_sessions(c, template);
            from = format!(" TEMPLATE {template}");
        }
        let fsync = c.query("SHOW fsync")?.remove(0).remove(0);
        let strategy = if fsync.as_deref() == Some("off") { "FILE_COPY" } else { "WAL_LOG" };
        c.batch(&format!("CREATE DATABASE {name}{from} STRATEGY {strategy}"))
    })
    .expect("create test database");
}

/// Drops a test database. `DROP DATABASE` sleeps 100 ms when it finds a session still connected, `FORCE` or
/// not, and a test's own connection can be one: end the sessions first and look again every millisecond.
fn drop_database(admin: &str, name: &str) {
    let _ = with_admin(admin, |c| {
        end_sessions(c, name);
        c.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
    });
}

/// Ends every session on database `name` and waits, for a few seconds at most, until they are gone.
pub fn end_sessions(admin: &mut Conn, name: &str) {
    let _ = admin.batch(&format!(
        "DO $$ BEGIN FOR i IN 1..1000 LOOP
            PERFORM pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}';
            EXIT WHEN NOT FOUND;
            PERFORM pg_sleep(0.001);
            PERFORM pg_stat_clear_snapshot();
        END LOOP; END $$"
    ));
}

/// A shadow database on the test backend. Keep the `TestDb` alive as long as the shadow.
pub fn shadow() -> (Shadow, Option<TestDb>) {
    if postgres_dsn().is_none() {
        #[cfg(feature = "shadow")]
        return (Shadow::pgmem().expect("pgmem shadow"), None);
        #[cfg(not(feature = "shadow"))]
        no_database()
    }
    let db = TestDb::new();
    (Shadow::postgres(&db.conninfo).expect("postgres shadow"), Some(db))
}

/// Where SQL sources are loaded on the test backend. Keep the `TestDb` alive as long as it is used.
pub fn shadow_spec() -> (ShadowSpec, Option<TestDb>) {
    if postgres_dsn().is_none() {
        return (ShadowSpec::Pgmem, None);
    }
    let db = TestDb::new();
    (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
}

#[test]
fn a_test_database_has_no_sessions_left_when_it_is_dropped() {
    let Some(admin) = postgres_dsn() else {
        eprintln!("skipped: a pgmem test database is a server of its own, dropped with it");
        return;
    };
    let db = TestDb::new();
    let mut open = [db.connect(), db.connect()];
    let name = open[0].query("SELECT current_database()").expect("name").remove(0).remove(0).expect("a database name");
    let mut admin = Conn::connect(&admin).expect("connect");
    let sessions =
        |admin: &mut Conn| admin.query(&format!("SELECT count(*) FROM pg_stat_activity WHERE datname = '{name}'")).expect("count");
    assert_eq!(sessions(&mut admin), [[Some("2".to_owned())]]);
    end_sessions(&mut admin, &name);
    assert_eq!(sessions(&mut admin), [[Some("0".to_owned())]]);
}

#[test]
fn a_copy_of_a_test_database_holds_its_contents_and_is_independent() {
    let db = TestDb::new();
    let mut open = db.connect();
    open.batch("CREATE TABLE t (id int); INSERT INTO t VALUES (1)").expect("fill");
    let copy = db.copy();
    let count = |db: &TestDb| db.connect().query("SELECT count(*) FROM t").expect("count").remove(0).remove(0);
    assert_eq!(count(&copy).as_deref(), Some("1"));
    copy.connect().batch("INSERT INTO t VALUES (2)").expect("insert");
    assert_eq!((count(&db).as_deref(), count(&copy).as_deref()), (Some("1"), Some("2")));
}
