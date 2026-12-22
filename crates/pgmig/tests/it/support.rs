//! Test databases: pgmem by default, real Postgres when `PGMIG_TEST_DSN` is set.

use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::{Conn, Shadow};

pub fn postgres_dsn() -> Option<String> {
    std::env::var("PGMIG_TEST_DSN").ok().filter(|s| !s.is_empty())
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
        _server: pgmem::Server,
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
                    TestDb { conninfo: server.conninfo(), keep: Keep::Pgmem { _server: server } }
                }
                #[cfg(not(feature = "shadow"))]
                no_database()
            }
            Some(admin) => {
                static NEXT: AtomicU32 = AtomicU32::new(0);
                let name = format!("pgmig_test_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
                Conn::connect(&admin).and_then(|mut c| c.batch(&format!("CREATE DATABASE {name}"))).expect("create test database");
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
        if let Keep::Postgres { admin, name } = &self.keep
            && let Ok(mut c) = Conn::connect(admin)
        {
            let _ = c.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        }
    }
}

/// Whether the test backend prints a view's definition as pgmem does: Postgres 15 qualifies the columns
/// of a view over one table, 16 and later do not.
#[cfg(feature = "shadow")]
pub fn prints_views_like_pgmem() -> bool {
    let rows = TestDb::new().connect().query("SELECT current_setting('server_version_num')").expect("server version");
    rows[0][0].as_deref().and_then(|v| v.parse::<u32>().ok()).expect("a version number") >= 160_000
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
