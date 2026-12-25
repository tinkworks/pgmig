//! `[policy.rules]`: a denied plan is refused with the rule's message, and nothing runs.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

use crate::support::{TestDb, shadow_arg};

/// A temporary project directory, removed on drop.
struct Project(PathBuf);

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_cli_rules_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(path.join("m")).expect("create temp dir");
        for (name, text) in files {
            std::fs::write(path.join(name), text).expect("write file");
        }
        Project(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pgmig"));
        cmd.args(args).current_dir(&self.0).stdin(Stdio::null()).output().expect("run pgmig")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn ok(out: &Output) {
    assert_eq!(out.status.code(), Some(0), "{}\n{}", stderr(out), String::from_utf8_lossy(&out.stdout));
}

fn count(db: &TestDb, sql: &str) -> String {
    db.connect().query(sql).expect("query")[0][0].clone().expect("a count")
}

const TABLES: &str = "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                      WHERE c.relkind = 'r' AND n.nspname NOT IN ('pg_catalog', 'information_schema')";
const INDEXES: &str = "SELECT count(*) FROM pg_indexes WHERE schemaname = 'public'";

/// `days` in which now is not, however long the test runs: three days from now.
fn another_day() -> &'static str {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("after 1970").as_secs();
    // 1970-01-01 was a Thursday.
    ["thu", "fri", "sat", "sun", "mon", "tue", "wed"][((now / 86_400 + 3) % 7) as usize]
}

#[test]
fn schema_apply_refuses_a_denied_plan_with_the_rules_message() {
    let (shadow, _keep) = shadow_arg();
    let db = TestDb::new();
    let config = "[policy.rules.quiet]\ndeny = [\"build_index\"]\nbetween = \"00:00-24:00\"\nmessage = \"index builds wait for the night\"\n\
                  [env.other.policy.rules.quiet]\ndeny = [\"build_index\"]\ndays = [\"DAY\"]\n[env.off.policy.rules]\nquiet = \"off\"\n";
    let p = Project::new(&[
        ("pgmig.toml", &config.replace("DAY", another_day())),
        ("s.sql", "CREATE TABLE t (a int);\nCREATE INDEX t_a ON t (a);\n"),
    ]);
    let apply = ["schema", "apply", "--url", &db.conninfo, "--to", "s.sql", "--shadow", &shadow];

    let out = p.run(&[&apply[..], &["--auto-approve"]].concat());
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains(
            "error: refused by policy rule \"quiet\": index builds wait for the night\n  statement 2: build_index: CREATE INDEX t_a"
        ),
        "{err}"
    );
    assert!(err.contains("nothing was run"), "{err}");
    assert_eq!(count(&db, TABLES), "0");

    // A dry run says so too, in JSON as an error with its own code.
    let out = p.run(&[&apply[..], &["--dry-run", "--format", "json"]].concat());
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let json: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["code"], "policy_denied");

    // Outside the window, and where the rule is off, the same plan runs.
    ok(&p.run(&[&apply[..], &["--dry-run", "--env", "other"]].concat()));
    ok(&p.run(&[&apply[..], &["--auto-approve", "--env", "off"]].concat()));
    assert_eq!((count(&db, TABLES), count(&db, INDEXES)), ("1".to_owned(), "1".to_owned()));
}

#[test]
fn saved_plans_and_schema_clean_are_refused_too() {
    let (shadow, _keep) = shadow_arg();
    let db = TestDb::new();
    let p = Project::new(&[
        ("pgmig.toml", "[policy.rules.cap]\nmax_statements = 1\n[env.off.policy.rules]\ncap = \"off\"\n"),
        ("s.sql", "CREATE TABLE t (a int);\nCREATE TABLE u (a int);\n"),
    ]);
    // Planning is not applying.
    ok(&p.run(&["schema", "plan", "--url", &db.conninfo, "--to", "s.sql", "--shadow", &shadow, "--out", "plan.json"]));
    let apply = ["schema", "apply", "--url", &db.conninfo, "--plan", "plan.json", "--auto-approve"];
    let out = p.run(&apply);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("policy rule \"cap\": 2 statements to run, more than the 1 allowed"), "{}", stderr(&out));
    assert_eq!(count(&db, TABLES), "0");
    ok(&p.run(&[&apply[..], &["--env", "off"]].concat()));

    let clean = ["schema", "clean", "--url", &db.conninfo, "--auto-approve"];
    let out = p.run(&clean);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("policy rule \"cap\""), "{}", stderr(&out));
    assert_eq!(count(&db, TABLES), "2");
}

#[test]
fn migrate_apply_judges_every_file_it_would_run_before_the_first() {
    let db = TestDb::new();
    let p = Project::new(&[
        (
            "pgmig.toml",
            "[migrations]\ndir = \"m\"\n[policy.rules.additive]\nallow = [\"create_*\", \"add_column\"]\nmessage = \"drops need a review\"\n\
             [env.off.policy.rules]\nadditive = \"off\"\n",
        ),
        ("m/1_t.sql", "CREATE TABLE t (a int, b int);\n"),
        ("m/2_drop.sql", "ALTER TABLE t ADD COLUMN c int;\n\nALTER TABLE t ADD COLUMN d int, DROP COLUMN b;\n"),
    ]);
    ok(&p.run(&["migrate", "hash"]));
    let out = p.run(&["migrate", "apply", "--url", &db.conninfo]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("policy rule \"additive\": drops need a review"), "{err}");
    assert!(err.contains("2_drop.sql:3:1: drop_column: ALTER TABLE t ADD COLUMN d int, DROP COLUMN b"), "{err}");
    // Neither the first file nor the revisions table.
    assert_eq!(count(&db, TABLES), "0");
    assert_eq!(p.run(&["migrate", "apply", "--url", &db.conninfo, "--dry-run"]).status.code(), Some(1));

    // Only the files of this run are judged: the first alone passes, and once the second is applied
    // nothing is left to deny.
    ok(&p.run(&["migrate", "apply", "1", "--url", &db.conninfo]));
    assert_eq!(p.run(&["migrate", "apply", "--url", &db.conninfo]).status.code(), Some(1));
    ok(&p.run(&["migrate", "apply", "--url", &db.conninfo, "--env", "off"]));
    ok(&p.run(&["migrate", "apply", "--url", &db.conninfo]));
}

#[test]
fn migrate_down_is_blocked_by_a_rule() {
    let (shadow, _keep) = shadow_arg();
    let db = TestDb::new();
    let p = Project::new(&[
        ("pgmig.toml", "[migrations]\ndir = \"m\"\n[policy.rules.keep]\ndeny = [\"drop_table\"]\nmessage = \"tables stay\"\n"),
        ("m/1_t.sql", "CREATE TABLE t (a int);\n"),
    ]);
    ok(&p.run(&["migrate", "hash"]));
    ok(&p.run(&["migrate", "apply", "--url", &db.conninfo]));
    let down = ["migrate", "down", "--url", &db.conninfo, "--shadow", &shadow];
    let out = p.run(&down);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("policy rule \"keep\": tables stay"), "{}", stderr(&out));
    assert_eq!(count(&db, "SELECT count(*) FROM pg_class WHERE relname = 't'"), "1");
    let out = p.run(&[&down[..], &["--dry-run", "--format", "json"]].concat());
    let json: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!((out.status.code(), json["blockers"][0]["kind"].as_str()), (Some(1), Some("policy")));
}
