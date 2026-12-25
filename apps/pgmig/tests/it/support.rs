//! The CLI under test, and target databases: pgmem by default, real Postgres when
//! `PGMIG_TEST_DSN` is set.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use pgmig::Conn;

static NEXT: AtomicU32 = AtomicU32::new(0);

fn postgres_dsn() -> Option<String> {
    std::env::var("PGMIG_TEST_DSN").ok().filter(|s| !s.is_empty())
}

/// A new, empty database, dropped with the value.
pub struct TestDb {
    pub conninfo: String,
    keep: Keep,
}

enum Keep {
    Pgmem { _server: pgmem::Server },
    Postgres { admin: String, name: String },
}

impl TestDb {
    pub fn new() -> TestDb {
        match postgres_dsn() {
            None => {
                let server = pgmem::Server::start().expect("start pgmem");
                TestDb { conninfo: server.conninfo(), keep: Keep::Pgmem { _server: server } }
            }
            Some(admin) => {
                let name = format!("pgmig_cli_test_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
                create_database(&admin, &name);
                TestDb { conninfo: format!("{admin} dbname={name}"), keep: Keep::Postgres { admin, name } }
            }
        }
    }

    pub fn connect(&self) -> Conn {
        Conn::connect(&self.conninfo).expect("connect to test database")
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        if let Keep::Postgres { admin, name } = &self.keep {
            drop_database(admin, name);
        }
    }
}

/// Runs `f` on an idle admin session, or a new one, and keeps the session for the next call: a test makes and
/// drops several databases, and opening a session for each step costs the server more than most of the steps. A
/// session whose statement failed is not kept. The process ends the others when it exits.
fn with_admin(admin: &str, f: impl FnOnce(&mut Conn) -> anyhow::Result<()>) -> anyhow::Result<()> {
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

/// Creates a test database. Copying the template's files takes about half the time of writing its pages to the
/// WAL, but waits for two checkpoints: only on a server that never waits for the disk (`fsync` off, as in CI) is
/// it the faster way.
fn create_database(admin: &str, name: &str) {
    with_admin(admin, |c| {
        let fsync = c.query("SHOW fsync")?.remove(0).remove(0);
        let strategy = if fsync.as_deref() == Some("off") { "FILE_COPY" } else { "WAL_LOG" };
        Ok(c.batch(&format!("CREATE DATABASE {name} STRATEGY {strategy}"))?)
    })
    .expect("create test database");
}

/// Drops a test database. `DROP DATABASE` sleeps 100 ms when it finds a session still connected, `FORCE` or
/// not, and a test's own connection can be one: end the sessions first and look again every millisecond.
fn drop_database(admin: &str, name: &str) {
    let _ = with_admin(admin, |c| {
        end_sessions(c, name);
        Ok(c.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))?)
    });
}

/// Ends every session on database `name` and waits, for a few seconds at most, until they are gone.
fn end_sessions(admin: &mut Conn, name: &str) {
    let _ = admin.batch(&format!(
        "DO $$ BEGIN FOR i IN 1..1000 LOOP
            PERFORM pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}';
            EXIT WHEN NOT FOUND;
            PERFORM pg_sleep(0.001);
            PERFORM pg_stat_clear_snapshot();
        END LOOP; END $$"
    ));
}

/// The `--shadow` argument for the test backend; keep the `TestDb` alive while it is used.
pub fn shadow_arg() -> (String, Option<TestDb>) {
    match postgres_dsn() {
        None => ("pgmem".to_owned(), None),
        Some(_) => {
            let db = TestDb::new();
            (db.conninfo.clone(), Some(db))
        }
    }
}

/// A desired-state file in a fresh temp directory, removed with the value.
pub struct SqlFile {
    dir: PathBuf,
}

impl SqlFile {
    pub fn new(sql: &str) -> SqlFile {
        let dir = std::env::temp_dir().join(format!("pgmig_cli_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("schema.sql"), sql).expect("write schema.sql");
        SqlFile { dir }
    }

    pub fn path(&self) -> String {
        self.dir.join("schema.sql").to_string_lossy().into_owned()
    }
}

impl Drop for SqlFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join("schema.sql"));
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// Runs `pgmig` with `args` and stdin that is not a terminal.
pub fn pgmig(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pgmig")).args(args).stdin(Stdio::null()).output().expect("run pgmig")
}
