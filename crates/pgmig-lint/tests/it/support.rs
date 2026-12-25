//! A temporary migration directory, removed on drop, and the shadow database to lint it in: pgmem by
//! default, real Postgres when `PGMIG_TEST_DSN` is set.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use pgmig_conn::Conn;

pub struct Dir(PathBuf);

impl Dir {
    pub fn new(files: &[(&str, &str)]) -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_lint_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        for (name, text) in files {
            std::fs::write(path.join(name), text).expect("write file");
        }
        Dir(path)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn postgres_dsn() -> Option<String> {
    std::env::var("PGMIG_TEST_DSN").ok().filter(|s| !s.is_empty())
}

/// `server_version_num` of the real Postgres the tests run on; `None` on pgmem.
pub fn postgres_version() -> Option<u32> {
    let rows = Conn::connect(&postgres_dsn()?).and_then(|mut c| c.query("SHOW server_version_num")).expect("read server version");
    let version = rows.into_iter().flatten().next().flatten().expect("server version");
    Some(version.parse().expect("server version number"))
}

/// The shadow database of one lint run; a Postgres one is dropped with the value.
pub struct ShadowDb {
    pub spec: String,
    postgres: Option<(String, String)>,
}

impl ShadowDb {
    pub fn new() -> ShadowDb {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let Some(admin) = postgres_dsn() else {
            return ShadowDb { spec: "pgmem".to_owned(), postgres: None };
        };
        let name = format!("pgmig_lint_test_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        create_database(&admin, &name);
        ShadowDb { spec: format!("{admin} dbname={name}"), postgres: Some((admin, name)) }
    }
}

impl Drop for ShadowDb {
    fn drop(&mut self) {
        if let Some((admin, name)) = &self.postgres {
            drop_database(admin, name);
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

/// Creates a test database. Copying the template's files takes about half the time of writing its pages to the
/// WAL, but waits for two checkpoints: only on a server that never waits for the disk (`fsync` off, as in CI) is
/// it the faster way.
fn create_database(admin: &str, name: &str) {
    with_admin(admin, |c| {
        let fsync = c.query("SHOW fsync")?.remove(0).remove(0);
        let strategy = if fsync.as_deref() == Some("off") { "FILE_COPY" } else { "WAL_LOG" };
        c.batch(&format!("CREATE DATABASE {name} STRATEGY {strategy}"))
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
