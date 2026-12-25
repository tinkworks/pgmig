//! Desired state from a command's output, and from several sources merged. The commands are Unix ones.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::{Error, Options, ShadowSpec, Source};

use crate::support::{TestDb, postgres_dsn};

/// A temporary directory of files (names may contain `/`), removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(files: &[(&str, &str)]) -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig-sources-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        for (name, text) in files {
            let f = path.join(name);
            std::fs::create_dir_all(f.parent().expect("parent")).expect("create dir");
            std::fs::write(f, text).expect("write file");
        }
        Dir(path)
    }

    fn sql(&self, name: &str) -> Source {
        Source::Sql(self.0.join(name))
    }

    /// A command that prints the file.
    fn cat(&self, name: &str) -> Source {
        command(&["cat", &self.0.join(name).to_string_lossy()])
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(argv: &[&str]) -> Source {
    Source::Command(argv.iter().map(|a| (*a).to_owned()).collect())
}

fn sh(script: &str) -> Source {
    command(&["sh", "-c", script])
}

fn shadow() -> (ShadowSpec, Option<TestDb>) {
    match postgres_dsn() {
        None => (ShadowSpec::Pgmem, None),
        Some(_) => {
            let db = TestDb::new();
            (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
        }
    }
}

fn tables(source: &Source) -> Vec<String> {
    let (spec, _db) = shadow();
    let model = pgmig::load_model(source, &spec).expect("load");
    model.tables.keys().map(|k| format!("{}.{}", k.schema, k.name)).collect()
}

fn error(source: &Source) -> Error {
    let (spec, _db) = shadow();
    pgmig::schema_validate(source, &spec).expect_err("an error")
}

const USERS: &str = "CREATE TABLE users (id int PRIMARY KEY);\n";
const POSTS: &str = "CREATE TABLE posts (author int REFERENCES users (id));\n";

#[test]
fn a_command_and_a_file_merge_into_one_plan() {
    let dir = Dir::new(&[("old.sql", USERS), ("orm.txt", USERS), ("extra.sql", POSTS)]);
    let to = Source::Merged(vec![dir.cat("orm.txt"), dir.sql("extra.sql")]);
    let (spec, _db) = shadow();
    let plan = pgmig::schema_diff(&dir.sql("old.sql"), &to, &spec, &Options::default()).expect("diff");
    assert!(plan.statements[0].starts_with("CREATE TABLE public.posts"), "{plan:?}");
    assert!(!plan.to_sql().contains("CREATE TABLE public.users"), "{plan:?}");
    // The plan makes the merged state: nothing is left to change.
    let target = TestDb::new();
    target.connect().batch(USERS).expect("old state");
    let apply = |plan| pgmig::apply(&target.conninfo, &plan).expect("apply");
    apply(pgmig::schema_plan_apply(&target.conninfo, &to, &spec, &Options::default()).expect("plan"));
    let left = pgmig::schema_plan_apply(&target.conninfo, &to, &spec, &Options::default()).expect("plan again");
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn sources_run_in_the_order_given() {
    let dir = Dir::new(&[("a_posts.sql", POSTS), ("b_users.sql", USERS)]);
    assert_eq!(tables(&Source::Merged(vec![dir.sql("b_users.sql"), dir.sql("a_posts.sql")])), ["public.posts", "public.users"]);
    let err = error(&Source::Merged(vec![dir.sql("a_posts.sql"), dir.sql("b_users.sql")]));
    let Error::Load { path, source, .. } = &err else { panic!("{err}") };
    assert_eq!((path, source.code.as_deref()), (&dir.0.join("a_posts.sql"), Some("42P01")));
}

#[test]
fn a_file_of_two_sources_runs_once() {
    let dir = Dir::new(&[
        ("users.sql", USERS),
        ("posts.sql", &format!("-- pgmig:import users.sql\n\n{POSTS}")),
        ("more/tags.sql", "-- pgmig:import ../users.sql\n\nCREATE TABLE tags (by int REFERENCES users (id));\n"),
    ]);
    let nested = Source::Merged(vec![dir.sql("more"), dir.sql("users.sql")]);
    assert_eq!(tables(&Source::Merged(vec![dir.sql("posts.sql"), nested])), ["public.posts", "public.tags", "public.users"]);
}

#[test]
fn an_object_of_two_sources_is_an_error_in_the_second() {
    let dir = Dir::new(&[("a.sql", USERS), ("orm.txt", USERS)]);
    let err = error(&Source::Merged(vec![dir.sql("a.sql"), dir.cat("orm.txt")]));
    let Error::Load { path, source, .. } = &err else { panic!("{err}") };
    assert_eq!((path.as_path(), source.code.as_deref()), (std::path::Path::new("exec:cat (source 2)"), Some("42P07")));
}

#[test]
fn session_settings_do_not_reach_the_next_source() {
    // As a schema dump starts: every name after it must be qualified.
    let dump = "SELECT pg_catalog.set_config('search_path', '', false);\nCREATE TABLE public.users (id int);\n";
    let dir = Dir::new(&[
        ("dump.txt", dump),
        ("app.sql", "CREATE SCHEMA app;\nSET search_path = app;\n"),
        ("t.sql", "CREATE TABLE t (id int);\n"),
    ]);
    assert_eq!(tables(&Source::Merged(vec![dir.cat("dump.txt"), dir.sql("app.sql"), dir.sql("t.sql")])), ["public.t", "public.users"]);
}

#[test]
fn a_shared_file_of_settings_is_refused() {
    let dir = Dir::new(&[
        ("settings.sql", "CREATE SCHEMA IF NOT EXISTS app;\nSET search_path = app;\n"),
        ("m1/t.sql", "-- pgmig:import ../settings.sql\n\nCREATE TABLE t1 (id int);\n"),
        ("m2/t.sql", "-- pgmig:import ../settings.sql\n\nCREATE TABLE t2 (id int);\n"),
    ]);
    assert_eq!(tables(&dir.sql("m2")), ["app.t2"]);
    // t2 would be made in public, without an error.
    let err = error(&Source::Merged(vec![dir.sql("m1"), dir.sql("m2")]));
    assert!(matches!(err, Error::Options(_)), "{err:?}");
    assert!(err.to_string().contains("settings.sql:2:1: ") && err.to_string().contains("t.sql would run without it"), "{err}");
    // Nothing of the second source runs after the file: nothing is lost.
    assert_eq!(tables(&Source::Merged(vec![dir.sql("m1"), dir.sql("settings.sql")])), ["app.t1"]);
}

/// The server's message would quote the statement.
#[test]
fn a_sensitive_statement_of_a_command_is_withheld() {
    let dir = Dir::new(&[("orm.txt", "-- pgmig:sensitive\nSELECT hunter2 hunter2 hunter2;\n"), ("users.sql", USERS)]);
    let err = error(&Source::Merged(vec![dir.sql("users.sql"), dir.cat("orm.txt")]));
    let Error::Load { source, .. } = &err else { panic!("{err}") };
    assert_eq!(source.code.as_deref(), Some("42601"));
    assert!(err.to_string().starts_with("exec:cat (source 2):2:") && !format!("{err} {err:?}").contains("hunter2"), "{err:?}");
}

#[test]
fn a_migration_directory_merges() {
    let dir = Dir::new(&[("m/1_users.sql", USERS), ("posts.sql", POSTS)]);
    pgmig::migrate_hash(&dir.0.join("m")).expect("hash");
    let merged = Source::Merged(vec![Source::Migrations(dir.0.join("m")), dir.sql("posts.sql")]);
    assert_eq!(tables(&merged), ["public.posts", "public.users"]);
}

#[test]
fn a_command_runs_once_for_a_diff() {
    // A rename that applies and a type change without an assignment cast: the desired state is made
    // twice in the shadow, from one run of the command.
    let dir = Dir::new(&[
        ("old.sql", "CREATE TABLE a (id int, v text);\n"),
        ("orm.txt", "-- pgmig:rename table public.a b\n\nCREATE TABLE b (id int, v int);\n"),
    ]);
    let d = dir.0.display();
    let to = sh(&format!("echo run >> '{d}/runs' && cat '{d}/orm.txt'"));
    let (spec, _db) = shadow();
    let plan = pgmig::schema_diff(&dir.sql("old.sql"), &to, &spec, &Options::default()).expect("diff");
    assert_eq!(plan.statements, ["ALTER TABLE public.a RENAME TO b", "ALTER TABLE public.b ALTER COLUMN v TYPE integer USING v::integer"]);
    assert_eq!(std::fs::read_to_string(dir.0.join("runs")).expect("runs"), "run\n");
}

#[test]
fn a_command_that_gives_no_schema_is_an_error() {
    let message = |source: &Source| match error(source) {
        e @ Error::Command { .. } => e.to_string(),
        e => panic!("expected a command error, got {e}"),
    };
    // It printed SQL before it failed: none of it is used.
    let failed = message(&sh("echo 'CREATE TABLE t (id int);'; exit 3"));
    assert_eq!(failed, "exec:sh: it failed (exit status: 3); its output was not used");
    assert_eq!(message(&sh("echo '-- nothing to do'")), "exec:sh: it printed no SQL statements");
    assert_eq!(message(&command(&["printf", "\\377"])), "exec:printf: its output is not UTF-8");
    let missing = message(&command(&["pgmig-no-such-program", "--password", "hunter2"]));
    assert!(missing.starts_with("exec:pgmig-no-such-program: ") && !missing.contains("hunter2"), "{missing}");
    let assignment = message(&command(&["PASSWORD=hunter2", "dump"]));
    assert!(assignment.starts_with("exec:PASSWORD=...: ") && assignment.contains("without a shell"), "{assignment}");
    assert!(!assignment.contains("hunter2"), "{assignment}");
}

#[test]
fn errors_in_the_output_name_the_command_and_the_line() {
    let err = error(&sh("echo 'CREATE TABLE a (id int);'; echo 'CREATE TABLE b (id nosuchtype);'"));
    assert_eq!(err.to_string(), "exec:sh:2:20: type \"nosuchtype\" does not exist (SQLSTATE 42704)");
    let err = error(&sh("echo '-- pgmig:import a.sql'; echo; echo 'CREATE TABLE a (id int);'"));
    assert!(matches!(err, Error::Directive { .. }), "{err}");
    assert!(err.to_string().starts_with("exec:sh:1:1: pgmig:import is not allowed in the output of a command"), "{err}");
}

#[test]
fn what_cannot_be_merged_is_refused_before_a_command_runs() {
    let dir = Dir::new(&[]);
    let touch = sh(&format!("touch '{}/ran'", dir.0.display()));
    let database = Source::Database("host=localhost password=hunter2".into());
    let err = error(&Source::Merged(vec![touch, database]));
    assert!(matches!(err, Error::Options(_)) && !err.to_string().contains("hunter2"), "{err}");
    assert!(!dir.0.join("ran").exists());
    assert!(matches!(error(&Source::Merged(vec![])), Error::Options(_)));
    assert!(matches!(error(&command(&[])), Error::Options(_)));
}
