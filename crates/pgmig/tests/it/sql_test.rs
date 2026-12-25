//! `schema test` and `migrate test`: `.test.sql` files on the test backend.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::{ApplyOptions, Error, Options, ShadowSpec, Source, SqlTestFailure, SqlTestOptions, SqlTestReport, migrate_test, schema_test};

use crate::support::{TestDb, postgres_dsn};

/// A shadow on the test backend; keep the database alive as long as the spec is used.
fn shadow_spec() -> (ShadowSpec, Option<TestDb>) {
    if postgres_dsn().is_none() {
        return (ShadowSpec::Pgmem, None);
    }
    let db = TestDb::new();
    (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
}

/// Files in a temp directory, removed on drop.
struct Files(PathBuf);

impl Files {
    fn new(files: &[(&str, &str)]) -> Files {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("pgmig_sql_test_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create temp dir");
            std::fs::write(path, text).expect("write file");
        }
        if dir.join("migrations").is_dir() {
            pgmig::migrate_hash(&dir.join("migrations")).expect("hash");
        }
        Files(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn schema(&self, opts: &SqlTestOptions) -> pgmig::Result<SqlTestReport> {
        let (shadow, _db) = shadow_spec();
        schema_test(&Source::Sql(self.path("schema")), &[self.path("schema")], &shadow, opts)
    }

    fn migrate(&self, apply: &ApplyOptions) -> pgmig::Result<SqlTestReport> {
        let (shadow, _db) = shadow_spec();
        migrate_test(&self.path("migrations"), &[self.path("t.test.sql")], &shadow, apply, &SqlTestOptions::default())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `<name>: ok`, or `<name>: <line>:<col> [<SQLSTATE>]`.
fn outcomes(report: &SqlTestReport) -> Vec<String> {
    let outcome = |f: &Option<SqlTestFailure>| match f {
        None => "ok".to_owned(),
        Some(f) => format!("{}:{} [{}]", f.line, f.col, f.sqlstate.as_deref().unwrap_or("")),
    };
    report.tests.iter().map(|t| format!("{}: {}", t.full_name(), outcome(&t.failure))).collect()
}

fn failure<'a>(report: &'a SqlTestReport, name: &str) -> &'a SqlTestFailure {
    report.tests.iter().find(|t| t.full_name() == name).and_then(|t| t.failure.as_ref()).expect(name)
}

#[test]
fn the_example_suite_passes() {
    let shop = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/shop");
    let desired = Source::Sql(shop.join("schema"));
    let migrations = shop.join("migrations");
    let opts = SqlTestOptions::default();
    let (shadow, _db) = shadow_spec();
    let schema = schema_test(&desired, &[shop.join("tests/schema")], &shadow, &opts).expect("schema tests");
    assert!(schema.is_success() && schema.passed == 10, "{schema:#?}");
    let migrate =
        migrate_test(&migrations, &[shop.join("tests/migrations")], &shadow, &ApplyOptions::default(), &opts).expect("migration tests");
    assert!(migrate.is_success() && migrate.passed == 4, "{migrate:#?}");
    // The two halves of the example describe one schema.
    let of = |source: &Source| pgmig::schema_fingerprint(source, &shadow, &Options::default()).expect("fingerprint");
    assert_eq!(of(&desired), of(&Source::Migrations(migrations)));
}

const COUNTERS: &str =
    "CREATE TABLE counters (id integer PRIMARY KEY, n integer NOT NULL CHECK (n >= 0));\nINSERT INTO counters VALUES (1, 0);\n";

#[test]
fn tests_commit_without_seeing_each_other() {
    // Every case makes the same change to the state's own row, and would see that of another.
    let mut test = "UPDATE counters SET n = n + 1;\n\n-- pgmig:test alone\n".to_owned();
    for i in 0..12 {
        test.push_str(&format!("-- pgmig:case {i}: id={}\n", i + 2));
    }
    test.push_str("BEGIN;\nINSERT INTO counters VALUES (${id}, 7);\nCOMMIT;\n-- pgmig:expect row 1 | 1\n-- pgmig:expect row ${id} | 7\nSELECT id, n FROM counters ORDER BY id;\n");
    // The tests lie next to the schema, which leaves them out of the desired state.
    let files = Files::new(&[("schema/a.sql", COUNTERS), ("schema/a.test.sql", &test)]);
    for parallel in [None, Some(1), Some(5)] {
        let report = files.schema(&SqlTestOptions { run: None, parallel }).expect("run");
        assert!(report.is_success(), "{report:#?}");
        let names: Vec<String> = report.tests.iter().map(|t| t.full_name()).collect();
        assert_eq!(names, (0..12).map(|i| format!("alone/{i}")).collect::<Vec<_>>());
    }
}

#[test]
fn a_statement_that_does_not_do_what_was_expected_fails_its_test() {
    let test = "\
-- pgmig:test fails
SELECT 1;
SELECT nope;
-- pgmig:test false
-- pgmig:expect true
SELECT n > 0 FROM counters;
-- pgmig:test null
-- pgmig:expect true
SELECT NULL::boolean;
-- pgmig:test not one row
-- pgmig:expect true
SELECT true FROM counters WHERE false;
-- pgmig:test not a boolean
-- pgmig:expect true
SELECT 5;
-- pgmig:test no error
-- pgmig:expect error 23514
SELECT 1;
-- pgmig:test another error
-- pgmig:expect error 23514
INSERT INTO counters VALUES (1, 1);
-- pgmig:test another message
-- pgmig:expect error 23505 frobnicate
INSERT INTO counters VALUES (1, 1);
-- pgmig:test other rows
-- pgmig:expect row 1 | NULL
SELECT id, 'a | b' FROM counters;
-- pgmig:test some rows
-- pgmig:expect no rows
SELECT id FROM counters;
-- pgmig:test filled in
-- pgmig:case x: column='nope nope'
SELECT 1,
  ${column} nope;
-- pgmig:test goes on after an expected error
-- pgmig:expect error
INSERT INTO counters VALUES (1, 1);
-- pgmig:expect row 1
SELECT count(*) FROM counters;
";
    let files = Files::new(&[("schema/a.sql", COUNTERS), ("schema/a.test.sql", test)]);
    let report = files.schema(&SqlTestOptions::default()).expect("run");
    assert_eq!(
        outcomes(&report),
        [
            "fails: 3:8 [42703]",
            "false: 6:1 []",
            "null: 9:1 []",
            "not one row: 12:1 []",
            "not a boolean: 15:1 []",
            "no error: 18:1 []",
            "another error: 21:1 [23505]",
            "another message: 24:1 [23505]",
            "other rows: 27:1 []",
            "some rows: 30:1 []",
            "filled in/x: ok",
            "goes on after an expected error: ok",
        ]
    );
    assert_eq!((report.passed, report.failed), (2, 10));
    assert_eq!(failure(&report, "false").message, "expected true, but it returned false");
    assert_eq!(failure(&report, "no error").message, "expected error 23514, but it succeeded");
    assert_eq!(failure(&report, "other rows").message, "expected 1 row:\n  1 | NULL\nbut it returned 1 row:\n  1 | 'a | b'");
    assert_eq!(failure(&report, "some rows").statement.as_deref(), Some("SELECT id FROM counters"));
}

#[test]
fn run_selects_by_test_and_case_name() {
    let test = "-- pgmig:test add\n-- pgmig:case one: n=1\n-- pgmig:case ten: n=10\nSELECT ${n};\n-- pgmig:test address\nSELECT 1;\n";
    let files = Files::new(&[("schema/a.sql", COUNTERS), ("schema/a.test.sql", test)]);
    let run = |pattern: &str| files.schema(&SqlTestOptions { run: Some(pattern.to_owned()), parallel: None });
    for (pattern, expected) in [("add", 3), ("^add/", 2), ("^add/ten$", 1), ("^address$", 1)] {
        assert_eq!(run(pattern).expect(pattern).tests.len(), expected, "{pattern}");
    }
    for (pattern, expected) in [("^nothing$", "no test has a name that matches"), ("(", "not valid")] {
        let e = run(pattern).expect_err(pattern);
        assert!(matches!(&e, Error::Options(m) if m.contains(expected)), "{pattern}: {e}");
    }
}

#[test]
fn what_cannot_be_run_is_an_error_not_a_failed_test() {
    let ok = "-- pgmig:test a\nSELECT 1;\n";
    let files = Files::new(&[
        ("schema/a.sql", COUNTERS),
        ("none/a.sql", COUNTERS),
        ("ok.test.sql", ok),
        ("bad.test.sql", "-- pgmig:test a\n-- pgmig:expect maybe\nSELECT 1;\n"),
        ("broken.sql", "CREATE TABLE t (x nope);\n"),
    ]);
    let (shadow, _db) = shadow_spec();
    let desired = Source::Sql(files.path("schema"));
    let test = |desired: &Source, tests: &[&str], opts: &SqlTestOptions| {
        let tests: Vec<PathBuf> = tests.iter().map(|t| files.path(t)).collect();
        schema_test(desired, &tests, &shadow, opts).expect_err("refused")
    };
    let all = SqlTestOptions::default();
    assert!(matches!(test(&desired, &["ok.test.sql", "bad.test.sql"], &all), Error::Directive { pos, .. } if pos.line == 2));
    // Also when the mistake is in a test that was not selected.
    let one = SqlTestOptions { run: Some("nothing".into()), parallel: None };
    assert!(matches!(test(&desired, &["ok.test.sql", "bad.test.sql"], &one), Error::Directive { .. }));
    assert!(matches!(test(&desired, &["missing.test.sql"], &all), Error::Io { .. }));
    assert!(matches!(test(&desired, &["none"], &all), Error::Options(m) if m.contains("no .test.sql files")));
    assert!(matches!(test(&desired, &[], &all), Error::Options(_)));
    assert!(matches!(test(&desired, &["ok.test.sql"], &SqlTestOptions { run: None, parallel: Some(0) }), Error::Options(_)));
    assert!(matches!(test(&Source::Sql(files.path("broken.sql")), &["ok.test.sql"], &all), Error::Load { .. }));
    assert!(matches!(test(&Source::Database("host=nowhere.invalid".into()), &["ok.test.sql"], &all), Error::Options(_)));
    // A file named twice runs once.
    let tests = [files.path("ok.test.sql"), files.path("schema/../ok.test.sql")];
    assert_eq!(schema_test(&desired, &tests, &shadow, &all).expect("run").tests.len(), 1);
}

#[test]
fn a_sensitive_statement_is_not_shown() {
    let test = "\
-- pgmig:test fails
-- pgmig:sensitive
SELECT 'hunter2'::integer;
-- pgmig:test not true
-- pgmig:sensitive
-- pgmig:expect true
SELECT 'hunter2';
-- pgmig:test not empty
-- pgmig:sensitive
-- pgmig:expect no rows
SELECT 'hunter2' UNION ALL SELECT 'hunter2';
-- pgmig:test no rows fails
-- pgmig:sensitive
-- pgmig:expect no rows
SELECT 'hunter2'::integer;
-- pgmig:test expected
-- pgmig:sensitive
-- pgmig:expect error 22P02
SELECT 'hunter2'::integer;
-- pgmig:sensitive
-- pgmig:expect true
SELECT 'hunter2' = 'hunter2';
-- pgmig:sensitive
-- pgmig:expect no rows
SELECT 'hunter2' WHERE false;
";
    let files = Files::new(&[("schema/a.sql", COUNTERS), ("schema/a.test.sql", test)]);
    let report = files.schema(&SqlTestOptions::default()).expect("run");
    let failed: Vec<bool> = report.tests.iter().map(|t| t.failure.is_some()).collect();
    assert_eq!(failed, [true, true, true, true, false], "{report:#?}");
    assert_eq!(failure(&report, "fails").sqlstate.as_deref(), Some("22P02"));
    assert_eq!(failure(&report, "not empty").message, "expected no rows, but it returned 2 row(s)");
    assert_eq!(failure(&report, "no rows fails").sqlstate.as_deref(), Some("22P02"));
    assert!(!format!("{report:?}").contains("hunter2"), "{report:#?}");
}

/// `2_b.sql` keeps only the first word of a name.
const LOSES: &[(&str, &str)] = &[
    ("migrations/1_a.sql", "CREATE TABLE people (id integer PRIMARY KEY, name text);\n"),
    ("migrations/2_b.sql", "UPDATE people SET name = split_part(name, ' ', 1);\n"),
    (
        "migrations/3_c.sql",
        "-- pgmig:assert\nSELECT count(*) = 0 FROM people WHERE name IS NULL;\nALTER TABLE people ALTER COLUMN name SET NOT NULL;\n",
    ),
];

fn with_test(test: &str) -> Files {
    let mut files = LOSES.to_vec();
    files.push(("t.test.sql", test));
    Files::new(&files)
}

#[test]
fn a_migration_test_finds_what_a_migration_does_to_data() {
    let files = with_test(
        "\
-- pgmig:migrate 1

-- pgmig:test keeps names
INSERT INTO people VALUES (1, 'Ada Lovelace');
-- pgmig:migrate 2
-- pgmig:expect row Ada Lovelace
SELECT name FROM people;
-- pgmig:test assertions see the data
INSERT INTO people VALUES (1, NULL);
-- pgmig:migrate latest
SELECT 1;
-- pgmig:test history is recorded
-- pgmig:migrate 3_c.sql
-- pgmig:expect row 1 | 1
-- pgmig:expect row 2 | 1
-- pgmig:expect row 3 | 1
SELECT version, applied FROM pgmig.pgmig_revisions ORDER BY version;
-- pgmig:expect error 23502
INSERT INTO people VALUES (1, NULL);
",
    );
    let report = files.migrate(&ApplyOptions::default()).expect("run");
    assert_eq!(outcomes(&report), ["keeps names: 7:1 []", "assertions see the data: 10:1 []", "history is recorded: ok"], "{report:#?}");
    assert!(failure(&report, "keeps names").message.contains("but it returned 1 row:\n  Ada"), "{report:#?}");
    let assertion = failure(&report, "assertions see the data");
    assert!(assertion.message.contains("3_c.sql:2: assertion failed") && assertion.statement.is_none(), "{assertion:#?}");
}

#[test]
fn a_migration_test_runs_the_migrations_a_checkpoint_covers() {
    let files = with_test(
        "\
-- pgmig:test every file runs
-- pgmig:migrate latest
-- pgmig:expect row 1 | 1
-- pgmig:expect row 2 | 1
-- pgmig:expect row 3 | 1
SELECT version, applied FROM pgmig.pgmig_revisions WHERE kind = 0 ORDER BY version;
",
    );
    let (shadow, _db) = shadow_spec();
    pgmig::migrate_checkpoint(&files.path("migrations"), None, &shadow).expect("checkpoint");
    let report = files.migrate(&ApplyOptions::default()).expect("run");
    assert!(report.is_success(), "{report:#?}");
}

#[test]
fn migrations_run_with_the_given_settings_in_a_clean_session() {
    let test = "\
-- pgmig:test t
CREATE SCHEMA elsewhere;
SET search_path = elsewhere;
-- pgmig:migrate 1
-- pgmig:expect row public | people
SELECT schemaname, tablename FROM pg_tables WHERE tablename = 'people';
-- pgmig:expect true
SELECT count(*) = 1 FROM hooks;
-- pgmig:expect true
SELECT count(*) = 1 FROM history.pgmig_revisions;
";
    let apply = ApplyOptions {
        before_sql: Some("CREATE TABLE IF NOT EXISTS public.hooks (x integer)".into()),
        after_sql: Some("INSERT INTO public.hooks VALUES (1)".into()),
        revisions_schema: "history".into(),
        // The test decides what is applied.
        dry_run: true,
        limit: Some(0),
        ..ApplyOptions::default()
    };
    let report = with_test(test).migrate(&apply).expect("run");
    assert!(report.is_success(), "{report:#?}");
}

#[test]
fn a_migration_directory_must_match_its_sum_file() {
    let files = with_test("-- pgmig:test t\n-- pgmig:migrate latest\nSELECT 1;\n");
    std::fs::write(files.path("migrations/3_c.sql"), "SELECT 1;\n").expect("edit");
    let e = files.migrate(&ApplyOptions::default()).expect_err("edited");
    assert!(matches!(e, Error::Checksum(_)), "{e}");
}
