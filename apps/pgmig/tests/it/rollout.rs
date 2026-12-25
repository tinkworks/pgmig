//! `migrate apply --rollout`: the databases of `[[rollout.stages]]`, up to the first stage that fails.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

use crate::support::TestDb;

/// Three databases, each the only one of its stage unless a test writes its own stages, and one
/// migration directory. Removed on drop.
struct Fleet {
    path: PathBuf,
    dbs: [TestDb; 3],
}

const NAMES: [&str; 3] = ["a", "b", "c"];
const ONE_EACH: &str = "[[rollout.stages]]\nname = \"canary\"\nenvs = [\"a\"]\n[[rollout.stages]]\nname = \"early\"\nenvs = [\"b\"]\n\
                        [[rollout.stages]]\nname = \"rest\"\nenvs = [\"c\"]\n";
const PAIR_THEN_ONE: &str =
    "[[rollout.stages]]\nname = \"pair\"\nenvs = [\"a\", \"b\"]\n[[rollout.stages]]\nname = \"rest\"\nenvs = [\"c\"]\n";

impl Fleet {
    /// The first migration is applied everywhere; the second fails where `t` holds a value twice.
    fn new(stages: &str) -> Fleet {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_cli_rollout_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(path.join("m")).expect("create temp dir");
        let fleet = Fleet { path, dbs: [TestDb::new(), TestDb::new(), TestDb::new()] };
        let envs: String = NAMES.iter().map(|n| format!("[env.{n}]\nurl = \"${{DB_{n}}}\"\n")).collect();
        fleet.write("pgmig.toml", &format!("[migrations]\ndir = \"m\"\n{envs}{stages}"));
        fleet.write("m/1_t.sql", "CREATE TABLE t (a int);\n");
        fleet.ok(&["migrate", "hash"]);
        fleet.ok(&["migrate", "apply", "--rollout"]);
        fleet.write("m/2_unique.sql", "CREATE UNIQUE INDEX t_a ON t (a);\n");
        fleet.ok(&["migrate", "hash"]);
        fleet
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path.join(name), text).expect("write file");
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pgmig"));
        for (name, db) in NAMES.iter().zip(&self.dbs) {
            cmd.env(format!("DB_{name}"), &db.conninfo);
        }
        cmd.args(args).current_dir(&self.path).stdin(Stdio::null()).output().expect("run pgmig")
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(0), "{}\n{}", stderr(&out), stdout(&out));
        out
    }

    /// Makes the second migration fail in database `i`.
    fn break_db(&self, i: usize) {
        self.dbs[i].connect().batch("INSERT INTO t VALUES (1), (1)").expect("insert");
    }

    /// Which databases have the second migration.
    fn migrated(&self) -> [bool; 3] {
        let sql = "SELECT count(*) FROM pg_class WHERE relname = 't_a'";
        std::array::from_fn(|i| self.dbs[i].connect().query(sql).expect("query")[0][0].as_deref() == Some("1"))
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_rollout_stops_at_the_first_failing_stage_and_can_be_run_again() {
    let f = Fleet::new(ONE_EACH);
    f.break_db(1);
    let out = f.run(&["migrate", "apply", "--rollout"]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert_eq!(f.migrated(), [true, false, false]);
    assert!(stdout(&out).starts_with("a: 2_unique.sql (1 statement"), "{}", stdout(&out));
    assert!(err.contains("b: error: "), "{err}");
    assert!(err.ends_with("stage canary: succeeded (1 of 1)\nstage early: failed (1 of 1): b\nstage rest: not run\n"), "{err}");

    // Once fixed, the same command goes on where it stopped.
    f.dbs[1].connect().batch("DELETE FROM t").expect("delete");
    let out = f.ok(&["migrate", "apply", "--rollout"]);
    assert!(stderr(&out).contains("a: nothing to apply"), "{}", stderr(&out));
    assert_eq!(f.migrated(), [true, true, true]);
}

#[test]
fn every_database_of_a_failing_stage_is_tried_and_reported() {
    let f = Fleet::new(PAIR_THEN_ONE);
    f.break_db(0);
    let out = f.run(&["migrate", "apply", "--rollout", "--format", "json"]);
    assert_eq!((out.status.code(), stderr(&out).as_str()), (Some(1), ""));
    assert_eq!(f.migrated(), [false, true, false]);
    let json: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["succeeded"], false);
    let [pair, rest] = [&json["stages"][0], &json["stages"][1]];
    assert_eq!((&pair["name"], &pair["status"]), (&Value::from("pair"), &Value::from("failed")));
    let [a, b] = [&pair["databases"][0], &pair["databases"][1]];
    assert_eq!((&a["name"], &a["error"]["sqlstate"], &a["report"]), (&Value::from("a"), &Value::from("23505"), &Value::Null));
    assert_eq!((&b["name"], &b["report"]["applied"], &b["error"]), (&Value::from("b"), &Value::from(1), &Value::Null));
    assert_eq!(rest["status"], "not_run");
    assert_eq!((&rest["databases"][0]["report"], &rest["databases"][0]["error"]), (&Value::Null, &Value::Null));
}

#[test]
fn a_dry_run_checks_every_stage() {
    let f = Fleet::new(ONE_EACH);
    // Not a failure of the SQL, which a dry run does not see: the history no longer matches.
    f.dbs[0].connect().batch("DROP TABLE t; DROP SCHEMA pgmig CASCADE; CREATE TABLE other ()").expect("batch");
    let out = f.run(&["migrate", "apply", "--rollout", "--dry-run"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(stdout(&out), "b: 2_unique.sql\nc: 2_unique.sql\n");
    assert_eq!(f.migrated(), [false; 3]);
}

#[test]
fn a_wrong_setting_in_a_later_stage_stops_the_rollout_before_it_starts() {
    let f = Fleet::new(ONE_EACH);
    let config = std::fs::read_to_string(f.path.join("pgmig.toml")).expect("read");
    f.write("pgmig.toml", &config.replace("${DB_c}", "${NOT_SET_ANYWHERE}"));
    let out = f.run(&["migrate", "apply", "--rollout"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("env.c.url: undefined variable `NOT_SET_ANYWHERE`"), "{}", stderr(&out));
    assert_eq!(f.migrated(), [false; 3]);

    for (args, message) in
        [(&["--rollout", "--env", "a"][..], "does not take --env"), (&["--rollout", "--url", "postgres://x/y"][..], "cannot be used with")]
    {
        let out = f.run(&[&["migrate", "apply"], args].concat());
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        assert!(stderr(&out).contains(message), "{}", stderr(&out));
    }
    f.write("pgmig.toml", "[migrations]\ndir = \"m\"\n");
    let out = f.run(&["migrate", "apply", "--rollout"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("--rollout needs `[[rollout.stages]]`"), "{}", stderr(&out));
}

#[test]
fn the_top_level_is_read_only_as_far_as_an_environment_uses_it() {
    let f = Fleet::new(ONE_EACH);
    let config = std::fs::read_to_string(f.path.join("pgmig.toml")).expect("read");
    let top = "url = \"${NOT_SET_ANYWHERE}\"\nformat = \"${FORMAT}\"\n";
    f.write("pgmig.toml", &format!("{top}{config}"));
    // Every environment has its own `url`; `format` is the top level's.
    let out = f.ok(&["migrate", "apply", "--rollout", "--var", "FORMAT=json"]);
    let json: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["succeeded"], true);
    assert_eq!(f.migrated(), [true; 3]);

    // A setting that no environment replaces is needed.
    f.write("pgmig.toml", &format!("shadow = \"${{NOT_SET_ANYWHERE}}\"\n{config}"));
    let out = f.run(&["migrate", "apply", "--rollout"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("shadow: undefined variable `NOT_SET_ANYWHERE`"), "{}", stderr(&out));
}

#[test]
fn passwords_are_not_shown() {
    let f = Fleet::new(ONE_EACH);
    let config = std::fs::read_to_string(f.path.join("pgmig.toml")).expect("read");
    // Port 1: nothing listens there.
    f.write("pgmig.toml", &config.replace("${DB_a}", "postgres://me:hunter2@127.0.0.1:1/x"));
    for format in ["text", "json"] {
        let out = f.run(&["migrate", "apply", "--rollout", "--format", format]);
        assert_eq!(out.status.code(), Some(1));
        let all = stdout(&out) + &stderr(&out);
        assert!(all.contains("postgres://me:***@127.0.0.1:1/x") && !all.contains("hunter2"), "{all}");
    }
}

#[test]
fn tenants_can_be_schemas_of_one_database() {
    let f = Fleet::new(ONE_EACH);
    let db = TestDb::new();
    db.connect().batch("CREATE SCHEMA a; CREATE SCHEMA b").expect("schemas");
    let env = |n: &str| {
        format!(
            "[env.{n}]\nurl = \"{} options='-c search_path={n}'\"\nmigrations.revisions_schema = \"pgmig_{n}\"\n",
            db.conninfo.replace('"', "\\\"")
        )
    };
    let stages = "[[rollout.stages]]\nname = \"s\"\nenvs = [\"a\", \"b\"]\n";
    f.write("pgmig.toml", &format!("[migrations]\ndir = \"m\"\n{}{}{stages}", env("a"), env("b")));
    // The first run needs --allow-dirty: the second tenant's database holds the first one's tables.
    let out = f.run(&["migrate", "apply", "--rollout"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("stage s: failed (1 of 2): b"), "{}", stderr(&out));
    f.ok(&["migrate", "apply", "--rollout", "--allow-dirty"]);
    f.ok(&["migrate", "apply", "--rollout"]);
    let sql = "SELECT n.nspname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relname = 't' ORDER BY 1";
    let schemas: Vec<_> = db.connect().query(sql).expect("query").into_iter().map(|r| r[0].clone()).collect();
    assert_eq!(schemas, [Some("a".to_owned()), Some("b".to_owned())]);
}
