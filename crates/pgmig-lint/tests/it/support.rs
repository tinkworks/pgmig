//! A temporary migration directory, removed on drop, and the shadow database to lint it in: pgmem by
//! default, real Postgres when `PGMIG_TEST_DSN` is set.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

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
        Conn::connect(&admin).and_then(|mut c| c.batch(&format!("CREATE DATABASE {name}"))).expect("create test database");
        ShadowDb { spec: format!("{admin} dbname={name}"), postgres: Some((admin, name)) }
    }
}

impl Drop for ShadowDb {
    fn drop(&mut self) {
        if let Some((admin, name)) = &self.postgres
            && let Ok(mut c) = Conn::connect(admin)
        {
            let _ = c.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        }
    }
}
