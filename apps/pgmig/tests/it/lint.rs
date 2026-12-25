//! `migrate lint`: text, JSON and GitHub output, exit codes, `[lint.rules]` config and
//! `nolint` suppression, end to end.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

use crate::support::{pgmig, shadow_arg};

/// A temporary migration directory, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(files: &[(&str, &str)]) -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_cli_lint_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        for (name, text) in files {
            std::fs::write(path.join(name), text).expect("write file");
        }
        Dir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn arg(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }

    /// A config file next to the migrations, for `--config`.
    fn config(&self, toml: &str) -> String {
        let path = self.0.join("pgmig.toml");
        std::fs::write(&path, toml).expect("write config");
        path.to_string_lossy().into_owned()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=test@example.com", "-c", "user.name=Test", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
}

fn commit_all(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

fn parse(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

const CREATE: &str = "CREATE TABLE users (id int);\n";
const DROP: &str = "DROP TABLE users;\n";

fn create_then_drop() -> Dir {
    Dir::new(&[("1_users.sql", CREATE), ("2_drop_users.sql", DROP)])
}

#[test]
fn text_finding_exits_1() {
    let (shadow, _keep) = shadow_arg();
    let d = create_then_drop();
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("{}:1:1: error [destructive/drop-table]: table public.users is dropped\n", d.file("2_drop_users.sql"))
    );
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));

    // The directory may also be given positionally.
    let out = pgmig(&["migrate", "lint", &d.arg(), "--shadow", &shadow]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("{}:1:1: error [destructive/drop-table]: table public.users is dropped\n", d.file("2_drop_users.sql"))
    );
}

#[test]
fn json_finding_exits_1_on_stdout_only() {
    let (shadow, _keep) = shadow_arg();
    let d = create_then_drop();
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--format", "json"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).is_empty());
    let v = parse(&out);
    assert_eq!((v["errors"].as_u64(), v["warnings"].as_u64()), (Some(1), Some(0)));
    let f = &v["findings"][0];
    assert_eq!(f["file"], d.file("2_drop_users.sql").as_str());
    assert_eq!(
        (f["line"].as_u64(), f["col"].as_u64(), f["rule"].as_str(), f["level"].as_str()),
        (Some(1), Some(1), Some("destructive/drop-table"), Some("error"))
    );
    assert_eq!(f["message"], "table public.users is dropped");
}

#[test]
fn github_annotation_exits_1() {
    let (shadow, _keep) = shadow_arg();
    let d = create_then_drop();
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--format", "github"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("::error file={},line=1,col=1,title=destructive/drop-table::table public.users is dropped\n", d.file("2_drop_users.sql"))
    );
    assert!(stderr(&out).is_empty());
}

#[test]
fn no_findings_exit_0_in_every_format() {
    let (shadow, _keep) = shadow_arg();
    let d = Dir::new(&[("1_users.sql", CREATE)]);
    for format in ["text", "github"] {
        let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--format", format]);
        assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{format}: {}", stderr(&out));
    }
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--format", "json"]);
    assert_eq!(out.status.code(), Some(0));
    let v = parse(&out);
    assert_eq!((v["findings"].as_array().map(Vec::len), v["errors"].as_u64(), v["warnings"].as_u64()), (Some(0), Some(0), Some(0)));
}

#[test]
fn last_lints_only_the_last_file_against_the_replayed_ones() {
    let (shadow, _keep) = shadow_arg();
    let d = create_then_drop();
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--last", "1", "--format", "json"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(parse(&out)["findings"][0]["file"], d.file("2_drop_users.sql").as_str());

    // The second file changes no table: with only it linted (users replayed), nothing fires.
    let d = Dir::new(&[("1_users.sql", CREATE), ("2_index.sql", "CREATE INDEX users_id_idx ON users (id);\n")]);
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--last", "1"]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));
}

#[test]
fn config_warn_and_off_change_the_outcome() {
    let (shadow, _keep) = shadow_arg();
    let d = create_then_drop();
    let config = d.config("[lint.rules]\n\"destructive/drop-table\" = \"warn\"\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--format", "json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let v = parse(&out);
    assert_eq!((v["errors"].as_u64(), v["warnings"].as_u64()), (Some(0), Some(1)));
    assert_eq!(v["findings"][0]["level"], "warn");

    let config = d.config("[lint.rules]\n\"destructive/drop-table\" = \"off\"\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));

    // A bare category covers every rule in it.
    let config = d.config("[lint.rules]\ndestructive = \"off\"\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));
}

#[test]
fn nolint_suppresses_until_the_rule_is_forced() {
    let (shadow, _keep) = shadow_arg();
    // Statement-level, naming the rule.
    let d = Dir::new(&[("1_users.sql", CREATE), ("2_drop_users.sql", "-- pgmig:nolint destructive/drop-table\nDROP TABLE users;\n")]);
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));

    // File-level (a blank line separates the directive from the statement).
    let d = Dir::new(&[("1_users.sql", CREATE), ("2_drop_users.sql", "-- pgmig:nolint\n\nDROP TABLE users;\n")]);
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));

    // Forced in the config file: the statement suppression no longer applies.
    let config = d.config("[lint.rules]\n\"destructive/drop-table\" = { level = \"error\", force = true }\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stdout(&out).contains("[destructive/drop-table]"), "{}", stdout(&out));
}

#[test]
fn a_failing_statement_and_an_unknown_configured_rule_are_errors() {
    let (shadow, _keep) = shadow_arg();
    let d = Dir::new(&[("1_bad.sql", "CREATE TABLE bad (id nosuchtype);\n")]);
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--format", "json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).is_empty());
    let v = parse(&out);
    assert_eq!((v["code"].as_str(), v["sqlstate"].as_str(), v["line"].as_u64()), (Some("load"), Some("42704"), Some(1)));
    assert_eq!(v["file"], d.file("1_bad.sql").as_str());

    let d = create_then_drop();
    let config = d.config("[lint.rules]\n\"destructive/no-such-rule\" = \"error\"\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("unknown lint rule \"destructive/no-such-rule\""), "{}", stderr(&out));
    assert!(stderr(&out).contains("destructive/drop-table"), "{}", stderr(&out));
}

#[test]
fn naming_pattern_from_config_flags_a_created_table() {
    let (shadow, _keep) = shadow_arg();
    let d = Dir::new(&[("1_bad.sql", "CREATE TABLE users (id int);\n")]);
    let config = d.config("[lint.rules]\n\"naming/table\" = { level = \"error\", pattern = \"t_*\" }\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("{}:1:1: error [naming/table]: table public.users does not match naming pattern \"t_*\"\n", d.file("1_bad.sql"))
    );
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));

    // Positive: a table matching the pattern passes, and nolint suppresses unless forced.
    let d = Dir::new(&[("1_good.sql", "CREATE TABLE t_users (id int);\n")]);
    let config = d.config("[lint.rules]\n\"naming/table\" = { level = \"error\", pattern = \"t_*\" }\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));

    let d = Dir::new(&[("1_bad.sql", "-- pgmig:nolint naming/table\nCREATE TABLE users (id int);\n")]);
    let config = d.config("[lint.rules]\n\"naming/table\" = { level = \"warn\", pattern = \"t_*\" }\n");
    let out = pgmig(&["--config", &config, "migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));
}

#[test]
fn git_base_flags_an_out_of_order_new_migration_in_a_subdirectory() {
    let (shadow, _keep) = shadow_arg();
    let repo = Dir::new(&[]);
    let dir = repo.path().join("migrations");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("001_init.sql"), CREATE).expect("write");
    git(repo.path(), &["init", "-q"]);
    commit_all(repo.path(), "base");
    std::fs::write(dir.join("000_old.sql"), "CREATE TABLE old (id int);\n").expect("write");

    let dir_arg = dir.to_string_lossy().into_owned();
    let out = pgmig(&["migrate", "lint", "--dir", &dir_arg, "--shadow", &shadow, "--git-base", "HEAD"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stdout(&out).contains("[history/non-linear]"), "{}", stdout(&out));
    assert!(stdout(&out).contains("000_old.sql"), "{}", stdout(&out));
    assert!(stdout(&out).contains("sorts before already-merged migration 001_init.sql"), "{}", stdout(&out));
    assert!(
        stdout(&out).starts_with(&format!("{}:1:1: error [history/non-linear]", dir.join("000_old.sql").display())),
        "{}",
        stdout(&out)
    );
    assert_eq!(stdout(&out).lines().count(), 1, "{}", stdout(&out));
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
}

#[test]
fn git_base_flags_edits_to_merged_files_and_skips_old_findings() {
    let (shadow, _keep) = shadow_arg();
    let d = Dir::new(&[("1_users.sql", CREATE), ("2_drop_users.sql", DROP)]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    // Edit the merged create and add a new migration at the end.
    std::fs::write(d.file("1_users.sql"), "CREATE TABLE users (id int, email text);\n").expect("edit");
    std::fs::write(d.file("3_orders.sql"), "CREATE TABLE orders (id int);\n").expect("write");

    // Without --git-base the merged drop is still linted.
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--git-base", "HEAD"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("[history/non-linear]"), "{text}");
    assert!(text.contains("already-merged migration 1_users.sql was edited"), "{text}");
    assert!(text.starts_with(&format!("{}:1:1: error [history/non-linear]", d.file("1_users.sql"))), "{text}");
    assert!(!text.contains("destructive/drop-table"), "old merged file was linted: {text}");

    // A new migration at the end with no findings passes.
    let clean = Dir::new(&[("1_users.sql", CREATE)]);
    git(clean.path(), &["init", "-q"]);
    commit_all(clean.path(), "base");
    std::fs::write(clean.file("2_orders.sql"), "CREATE TABLE orders (id int);\n").expect("write");
    let out = pgmig(&["migrate", "lint", "--dir", &clean.arg(), "--shadow", &shadow, "--git-base", "HEAD"]);
    assert_eq!((out.status.code(), stdout(&out).as_str()), (Some(0), ""), "{}", stderr(&out));
}

#[test]
fn git_base_errors_clearly_outside_a_repository_or_with_a_bad_ref() {
    let (shadow, _keep) = shadow_arg();
    let plain = Dir::new(&[("1_users.sql", CREATE)]);
    let out = pgmig(&["migrate", "lint", "--dir", &plain.arg(), "--shadow", &shadow, "--git-base", "HEAD"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("not a git repository"), "{}", stderr(&out));

    let d = Dir::new(&[("1_users.sql", CREATE)]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--git-base", "no-such-ref"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("cannot resolve --git-base \"no-such-ref\""), "{}", stderr(&out));

    // `--last` and `--git-base` are alternative scopes.
    let out = pgmig(&["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow, "--last", "1", "--git-base", "HEAD"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("cannot be used with"), "{}", stderr(&out));
}

#[test]
fn the_config_file_defines_statement_rules() {
    let (shadow, _keep) = shadow_arg();
    let d = Dir::new(&[("1_users.sql", "CREATE TABLE users (id bigint);\nALTER TABLE users ADD note text;\n")]);
    let rule = "\"statement/lock-timeout\" = { level = \"error\", deny = [\"ALTER *\", \"DROP *\"], \
                unless_before = \"SET lock_timeout*\", message = \"set lock_timeout first\" }\n";
    let config = d.config(&format!("[lint.rules]\n{rule}[env.dev.lint.rules]\n\"statement/lock-timeout\" = \"off\"\n"));
    let lint =
        |args: &[&str]| pgmig(&[&["--config", &config], args, &["migrate", "lint", "--dir", &d.arg(), "--shadow", &shadow]].concat());
    let out = lint(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().next(),
        Some(format!("{}:2:1: error [statement/lock-timeout]: set lock_timeout first", d.file("1_users.sql")).as_str())
    );
    let out = lint(&["--env", "dev"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", stdout(&out), stderr(&out));

    d.config("[lint.rules]\n\"statement/empty\" = { level = \"error\" }\n");
    let out = lint(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    assert!(stderr(&out).contains("needs `deny` or `allow`"), "{}", stderr(&out));
}
