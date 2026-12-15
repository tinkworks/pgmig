//! `history/non-linear` with `--git-base`: new files only are linted, new files out of order and
//! edits to already-merged files are flagged.

use std::path::Path;
use std::process::Command;

use pgmig_lint::{Level, LintConfig, Options, lint_dir};

use crate::support::Dir;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=test@example.com", "-c", "user.name=Test", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn commit_all(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

fn git_options() -> Options {
    Options { git_base: Some("HEAD".to_owned()), ..Options::default() }
}

fn lint(dir: &Dir, options: &Options) -> pgmig_lint::Report {
    lint_dir(dir.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", options).expect("lint")
}

#[test]
fn a_new_migration_out_of_order_is_flagged_and_higher_new_ones_pass() {
    let d = Dir::new(&[("001_init.sql", "CREATE TABLE users (id int);\n")]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    std::fs::write(d.file("000_old.sql"), "CREATE TABLE old (id int);\n").expect("write");
    std::fs::write(d.file("002_more.sql"), "CREATE TABLE more (id int);\n").expect("write");
    let report = lint(&d, &git_options());
    assert_eq!(report.findings.len(), 1, "{report:?}");
    let f = &report.findings[0];
    assert_eq!((f.rule.as_str(), f.level), ("history/non-linear", Level::Error));
    assert_eq!((f.file.as_path(), f.line, f.col), (d.file("000_old.sql").as_path(), 1, 1));
    assert!(f.message.contains("000_old.sql") && f.message.contains("001_init.sql"), "{}", f.message);
}

#[test]
fn editing_a_merged_file_is_flagged_and_old_files_are_not_linted() {
    // The base already has a destructive statement; new-only linting must not report it.
    let d = Dir::new(&[("001_init.sql", "CREATE TABLE users (id int);\n"), ("002_drop.sql", "DROP TABLE users;\n")]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    std::fs::write(d.file("001_init.sql"), "CREATE TABLE users (id int, email text);\n").expect("edit");
    std::fs::write(d.file("003_orders.sql"), "CREATE TABLE orders (id int);\n").expect("write");
    let report = lint(&d, &git_options());
    assert_eq!(report.findings.len(), 1, "{report:?}");
    let f = &report.findings[0];
    assert_eq!((f.rule.as_str(), f.file.as_path()), ("history/non-linear", d.file("001_init.sql").as_path()));
    assert!(f.message.contains("already-merged migration 001_init.sql was edited"), "{}", f.message);

    // Without --git-base the old destructive finding is still reported as before.
    let all = lint(&d, &Options::default());
    assert!(all.findings.iter().any(|f| f.rule == "destructive/drop-table"), "{all:?}");
}

#[test]
fn unchanged_merged_files_and_new_files_at_the_end_are_clean() {
    let d = Dir::new(&[("001_init.sql", "CREATE TABLE users (id int);\n")]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    // Nothing changed: no new files, no findings.
    assert!(lint(&d, &git_options()).findings.is_empty());
    // A new file at the end passes.
    std::fs::write(d.file("002_orders.sql"), "CREATE TABLE orders (id int);\n").expect("write");
    assert!(lint(&d, &git_options()).findings.is_empty());
}

#[test]
fn history_findings_honour_levels_nolint_and_force() {
    let d = Dir::new(&[("001_init.sql", "CREATE TABLE users (id int);\n")]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    std::fs::write(d.file("000_old.sql"), "-- pgmig:nolint history/non-linear\n\nCREATE TABLE old (id int);\n").expect("write");
    let options = git_options();
    // File-level nolint suppresses it.
    let report = lint(&d, &options);
    assert!(report.findings.is_empty(), "{report:?}");
    // Off suppresses it even when forced elsewhere; forced overrides nolint.
    let rules = pgmig_lint::default_rules();
    let mut config = LintConfig::default();
    config.set("history/non-linear", pgmig_lint::RuleConfig::new(Level::Off));
    let off = lint_dir(d.path(), &config, &rules, "pgmem", &options).expect("lint");
    assert!(off.findings.is_empty());
    let mut config = LintConfig::default();
    config.set("history/non-linear", pgmig_lint::RuleConfig::new(Level::Warn).forced());
    let forced = lint_dir(d.path(), &config, &rules, "pgmem", &options).expect("lint");
    assert_eq!(forced.findings.len(), 1, "{forced:?}");
    assert_eq!((forced.findings[0].level, forced.findings[0].rule.as_str()), (Level::Warn, "history/non-linear"));
}

#[test]
fn a_bad_git_base_or_repository_is_a_clear_error() {
    let plain = Dir::new(&[("001_init.sql", "CREATE TABLE users (id int);\n")]);
    let err =
        lint_dir(plain.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &git_options()).expect_err("not a git repo");
    let message = err.to_string();
    assert!(message.contains("not a git repository") && message.contains("HEAD"), "{message}");

    let d = Dir::new(&[("001_init.sql", "CREATE TABLE users (id int);\n")]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    let options = Options { git_base: Some("no-such-ref".to_owned()), ..Options::default() };
    let err = lint_dir(d.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &options).expect_err("bad ref");
    let message = err.to_string();
    assert!(message.contains("cannot resolve --git-base \"no-such-ref\""), "{message}");
}
