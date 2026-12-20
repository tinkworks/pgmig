//! `migrate down`: the flags, the printed plan, the exit codes and the JSON.

use std::path::PathBuf;
use std::process::Output;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

use crate::support::{TestDb, pgmig, shadow_arg};

/// A temporary directory, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(files: &[(&str, &str)]) -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_cli_down_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        for (name, text) in files {
            std::fs::write(path.join(name), text).expect("write file");
        }
        Dir(path)
    }

    fn arg(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Two files: a table, then a table and a column dropped from the first.
const FILES: &[(&str, &str)] = &[
    ("1_users.sql", "CREATE TABLE users (id int PRIMARY KEY, name text, nick text);\n"),
    ("2_posts.sql", "CREATE TABLE posts (id int PRIMARY KEY);\nALTER TABLE users DROP COLUMN nick;\n"),
];

fn applied() -> (Dir, TestDb) {
    let d = Dir::new(FILES);
    let out = pgmig(&["migrate", "hash", "--dir", &d.arg()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let db = TestDb::new();
    let out = pgmig(&["migrate", "apply", "--url", &db.conninfo, "--dir", &d.arg()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    (d, db)
}

fn tables(db: &TestDb) -> Vec<String> {
    let rows = db
        .connect()
        .query("SELECT relname FROM pg_catalog.pg_class WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace ORDER BY 1")
        .expect("tables");
    rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect()
}

#[test]
fn an_irreversible_down_is_refused_until_it_is_accepted() {
    let (shadow, _keep) = shadow_arg();
    let (d, db) = applied();
    let dir = d.arg();
    let down = |extra: &[&str]| {
        let mut args = vec!["migrate", "down", "--url", &db.conninfo, "--dir", &dir, "--shadow", &shadow];
        args.extend_from_slice(extra);
        pgmig(&args)
    };

    // A dry run prints the plan with the step marked, says what it found and exits 1.
    let out = down(&["--dry-run"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let (sql, err) = (stdout(&out), stderr(&out));
    assert!(sql.starts_with("-- IRREVERSIBLE drop_column public.users.nick:"), "{sql}");
    assert!(sql.contains("DROP TABLE public.posts") && sql.contains("ADD COLUMN nick"), "{sql}");
    assert!(err.contains("undo 2_posts.sql") && err.contains("--allow-irreversible") && err.contains("dry run: nothing changed"), "{err}");
    assert_eq!(tables(&db), ["posts", "users"]);

    // Without the flag it changes nothing.
    let out = down(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("migrate down was not run"), "{}", stderr(&out));
    assert_eq!(tables(&db), ["posts", "users"]);

    // Accepted: the table goes, the column returns empty, the history steps back.
    let out = down(&["--allow-irreversible"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("history now ends at 1"), "{}", stderr(&out));
    assert_eq!(tables(&db), ["users"]);
    let out = pgmig(&["migrate", "status", "--url", &db.conninfo, "--dir", &dir, "--exit-code"]);
    assert_eq!(out.status.code(), Some(3), "file 2 is pending again: {}", stderr(&out));
}

#[test]
fn down_to_a_version_in_json() {
    let (shadow, _keep) = shadow_arg();
    let (d, db) = applied();
    let out = pgmig(&[
        "migrate",
        "down",
        "--to",
        "1",
        "--url",
        &db.conninfo,
        "--dir",
        &d.arg(),
        "--shadow",
        &shadow,
        "--allow-irreversible",
        "--format",
        "json",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(&out)));
    assert_eq!((v["from"].as_str(), v["to"].as_str(), v["applied"].as_bool()), (Some("2"), Some("1"), Some(true)), "{v}");
    assert_eq!(v["rolled_back"].as_array().map(Vec::len), Some(1));
    assert_eq!(v["irreversible"][0]["kind"], "drop_column");
    assert!(v["target"]["display"].is_string());
    assert_eq!(tables(&db), ["users"]);
    // N steps and --to exclude each other.
    let out = pgmig(&["migrate", "down", "2", "--to", "0", "--url", &db.conninfo, "--dir", &d.arg()]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn what_pgmig_does_not_model_needs_its_own_flag() {
    let (shadow, _keep) = shadow_arg();
    let d = Dir::new(&[("1_t.sql", "CREATE TABLE t (id int);\n"), ("2_rls.sql", "ALTER TABLE t ENABLE ROW LEVEL SECURITY;\n")]);
    let dir = d.arg();
    assert_eq!(pgmig(&["migrate", "hash", "--dir", &dir]).status.code(), Some(0));
    let db = TestDb::new();
    assert_eq!(pgmig(&["migrate", "apply", "--url", &db.conninfo, "--dir", &dir]).status.code(), Some(0));
    let down = |extra: &[&str]| {
        let mut args = vec!["migrate", "down", "--url", &db.conninfo, "--dir", &dir, "--shadow", &shadow];
        args.extend_from_slice(extra);
        pgmig(&args)
    };
    // Every other override together does not accept it.
    let out = down(&["--allow-irreversible", "--allow-drift", "--no-checks"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("2_rls.sql statement 1") && err.contains("not modelled") && err.contains("--allow-unmodelled"), "{err}");
    let out = down(&["--allow-unmodelled"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("history now ends at 1"), "{}", stderr(&out));
}
