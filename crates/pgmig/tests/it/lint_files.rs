//! `api::migrate_lint_files`: migrations held in memory get the report `migrate lint` gives for the
//! same directory, `--git-base` included, with no directory and no git.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::ShadowSpec;
use pgmig::api::{self, ApiError, ErrorCode, MigrateLintFilesRequest};
use pgmig::lint::{BaseFiles, Level, LintConfig, Options, Report, default_rules, lint_dir};

use crate::support::shadow_spec;

type Files = Vec<(String, Vec<u8>)>;

const INIT: (&str, &str) = ("001_init.sql", "CREATE TABLE users (id int, name text);\n");
const EMAIL: (&str, &str) = ("003_email.sql", "ALTER TABLE users ADD COLUMN email text;\n");

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_lint_files_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("mkdir");
        Dir(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn files(files: &[(&str, &str)]) -> Files {
    files.iter().map(|(name, text)| ((*name).to_owned(), text.as_bytes().to_vec())).collect()
}

fn write(dir: &Path, files: &Files) {
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).expect("write");
    }
}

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

/// [`api::migrate_lint_files`] with the shadow under test.
fn lint(req: &MigrateLintFilesRequest) -> Report {
    try_lint(req).expect("lint")
}

fn try_lint(req: &MigrateLintFilesRequest) -> Result<Report, ApiError> {
    let (shadow, _db) = shadow_spec();
    api::migrate_lint_files(&MigrateLintFilesRequest { shadow, ..req.clone() })
}

/// `migrate lint` of the directory `dir`, which is gone afterwards: the files in memory are linted
/// without it.
fn lint_on_disk(root: Dir, dir: &Path, options: &Options) -> Report {
    let (shadow, _db) = shadow_spec();
    let shadow = match &shadow {
        ShadowSpec::Pgmem => "pgmem",
        ShadowSpec::Postgres(dsn) => dsn,
    };
    let report = lint_dir(dir, &LintConfig::default(), &default_rules(), shadow, options).expect("lint the directory");
    drop(root);
    report
}

/// The files both ways: from memory, and from a directory holding them.
fn both_ways(files: &Files, last: Option<usize>) -> Report {
    let root = Dir::new();
    let dir = root.0.clone();
    write(&dir, files);
    let on_disk = lint_on_disk(root, &dir, &Options { last, ..Options::default() });
    let req = MigrateLintFilesRequest { dir, files: files.clone(), last, ..Default::default() };
    assert_eq!(lint(&req), on_disk);
    on_disk
}

fn rules(report: &Report) -> Vec<&str> {
    report.findings.iter().map(|f| f.rule.as_str()).collect()
}

#[test]
fn files_in_memory_get_the_report_of_the_directory() {
    let all = files(&[
        // Not in version order, with what reading a directory ignores.
        ("010_drop_table.sql", "DROP TABLE users;\n"),
        INIT,
        ("002_drop_name.sql", "SELECT 1;\n\nALTER TABLE users\n  DROP COLUMN name;\n"),
        ("001_init.down.sql", "DROP TABLE users;\n"),
        ("pgmig.sum", "not a sum file\n"),
        (".hidden.sql", "not SQL"),
        ("README.md", "# Migrations\n"),
    ]);
    assert_eq!(rules(&both_ways(&all, None)), ["destructive/drop-column", "destructive/drop-table"]);
    assert_eq!(rules(&both_ways(&all, Some(1))), ["destructive/drop-table"]);
}

#[test]
fn base_files_get_the_report_of_git_base() {
    let base = files(&[INIT, ("002_drop.sql", "ALTER TABLE users DROP COLUMN name;\n"), EMAIL]);
    let head = files(&[
        // New, before the newest merged one.
        ("000_late.sql", "CREATE TABLE late (id bigint PRIMARY KEY);\n"),
        // Edited.
        ("001_init.sql", "CREATE TABLE users (id int, name text, age int);\n"),
        // Merged: its finding is not reported.
        ("002_drop.sql", "ALTER TABLE users DROP COLUMN name;\n"),
        EMAIL,
        ("004_drop_email.sql", "ALTER TABLE users DROP COLUMN email;\n"),
    ]);
    let root = Dir::new();
    let migrations = root.0.join("db/migrations");
    std::fs::create_dir_all(&migrations).expect("mkdir");
    write(&migrations, &base);
    git(&root.0, &["init", "-q", "-b", "main"]);
    git(&root.0, &["add", "-A"]);
    git(&root.0, &["commit", "-q", "-m", "base"]);
    write(&migrations, &head);
    let options = Options { git_base: Some("main".to_owned()), ..Options::default() };
    let on_disk = lint_on_disk(root, &migrations, &options);

    let req = MigrateLintFilesRequest {
        dir: migrations,
        files: head,
        base: Some(BaseFiles { name: "main".to_owned(), files: base }),
        ..Default::default()
    };
    assert_eq!(lint(&req), on_disk);
    assert_eq!(rules(&on_disk), ["history/non-linear", "history/non-linear", "destructive/drop-column"]);
}

#[test]
fn an_empty_base_lints_every_file_and_an_equal_one_none() {
    let all = files(&[INIT, ("002_drop.sql", "DROP TABLE users;\n")]);
    let mut req = MigrateLintFilesRequest { dir: PathBuf::from("db"), files: all.clone(), ..Default::default() };
    req.base = Some(BaseFiles { name: "main".to_owned(), files: Vec::new() });
    let report = lint(&req);
    assert_eq!(report.to_text().lines().count(), 1);
    assert!(report.to_github().starts_with("::error file=db/002_drop.sql,line=1,col=1,"), "{}", report.to_github());
    req.base = Some(BaseFiles { name: "main".to_owned(), files: all });
    assert!(lint(&req).findings.is_empty());
}

#[test]
fn levels_come_from_a_pgmig_toml_in_memory() {
    let toml = "[lint.rules]\n\"destructive/*\" = \"warn\"\n\"statement/no-truncate\" = { level = \"error\", deny = \"TRUNCATE*\" }\n";
    let settings = pgmig::config::Config::parse(toml, "pgmig.toml")
        .and_then(|c| c.resolve(None, &pgmig::config::Vars::only(Default::default())))
        .expect("config");
    let req = MigrateLintFilesRequest {
        files: files(&[INIT, ("002_drop.sql", "TRUNCATE users;\nDROP TABLE users;\n")]),
        config: api::lint_config(&settings).expect("lint config"),
        ..Default::default()
    };
    let report = lint(&req);
    let found: Vec<_> = report.findings.iter().map(|f| (f.rule.as_str(), f.level, f.line)).collect();
    assert_eq!(found, [("statement/no-truncate", Level::Error, 1), ("destructive/drop-table", Level::Warn, 2)]);
}

#[test]
fn errors_name_the_file_and_paths_are_refused() {
    let err = |list: &[(&str, &str)], base: Option<&[(&str, &str)]>| {
        let base = base.map(|b| BaseFiles { name: "main".to_owned(), files: files(b) });
        let req = MigrateLintFilesRequest { dir: PathBuf::from("db"), files: files(list), base, ..Default::default() };
        try_lint(&req).expect_err("refused")
    };
    let e = err(&[INIT, ("002_bad.sql", "SELECT 1;\nDROP TABLE nope;\n")], None);
    assert_eq!((e.code, e.file.as_deref(), e.line), (ErrorCode::Load, Some(Path::new("db/002_bad.sql")), Some(2)), "{e:?}");
    assert_eq!(e.sqlstate.as_deref(), Some("42P01"));
    let e = err(&[("init.sql", "SELECT 1;\n")], None);
    assert_eq!((e.code, e.file.as_deref()), (ErrorCode::MigrationName, Some(Path::new("db/init.sql"))));
    let e = err(&[INIT, ("1_again.sql", "SELECT 1;\n")], None);
    assert_eq!(e.code, ErrorCode::MigrationName);
    // A path in the base would match no file and make every migration look new.
    assert_eq!(err(&[("db/001_init.sql", "SELECT 1;\n")], None).code, ErrorCode::Usage);
    assert_eq!(err(&[INIT], Some(&[("db/001_init.sql", "SELECT 1;\n")])).code, ErrorCode::Usage);
}
