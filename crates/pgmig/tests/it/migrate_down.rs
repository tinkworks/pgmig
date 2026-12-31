//! `migrate down` (#70): the plan back to an earlier version is computed from the database, never
//! written as if it undid what it cannot, and never run on a database that is not as the history
//! says. Each test runs on the test backend (pgmem, or real Postgres with `PGMIG_TEST_DSN`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::revisions::{DEFAULT_SCHEMA, Revision, Table};
use pgmig::{
    ApplyOptions, BlockerKind, DownOptions, DownTarget, Error, MigrateDown, Model, Options, ShadowSpec, migrate_apply, migrate_down,
};

use pgmig::Conn;

use crate::support::{TestDb, new_database, postgres_dsn};

/// A shadow on the test backend; keep the database alive as long as the spec is used.
fn shadow_spec() -> (ShadowSpec, Option<TestDb>) {
    if postgres_dsn().is_none() {
        return (ShadowSpec::Pgmem, None);
    }
    let db = TestDb::new();
    (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
}

/// A migration directory in a temp directory, hashed after every change; removed on drop.
struct Migrations(PathBuf);

impl Migrations {
    fn new(files: &[(String, String)]) -> Migrations {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_migrate_down_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let m = Migrations(path);
        for (name, sql) in files {
            m.write(name, sql);
        }
        m
    }

    fn write(&self, name: &str, sql: &str) {
        std::fs::create_dir_all(&self.0).expect("create temp dir");
        std::fs::write(self.0.join(name), sql).expect("write migration");
        pgmig::migrate_hash(&self.0).expect("hash");
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Migrations {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn named(files: &[&str]) -> Vec<(String, String)> {
    files.iter().enumerate().map(|(i, sql)| (format!("{}_m{}.sql", i + 1, i + 1), (*sql).to_owned())).collect()
}

/// A directory, a database it was applied to, and a shadow.
struct Env {
    m: Migrations,
    db: TestDb,
    shadow: ShadowSpec,
    _shadow_db: Option<TestDb>,
}

impl Env {
    /// `files` written, and applied when `apply` is true.
    fn new(files: &[&str], apply: bool) -> Env {
        let (shadow, _shadow_db) = shadow_spec();
        let env = Env { m: Migrations::new(&named(files)), db: TestDb::new(), shadow, _shadow_db };
        if apply {
            env.up();
        }
        env
    }

    /// Another directory, database and shadow, as this one is now: `files` are those applied to it.
    fn copy(&self, files: &[&str]) -> Env {
        let (shadow, _shadow_db) = shadow_spec();
        Env { m: Migrations::new(&named(files)), db: self.db.copy(), shadow, _shadow_db }
    }

    fn up(&self) {
        migrate_apply(&self.db.conninfo, self.m.path(), &ApplyOptions::default()).expect("apply");
    }

    fn down(&self, to: DownTarget, f: impl FnOnce(&mut DownOptions)) -> pgmig::Result<MigrateDown> {
        let mut down = DownOptions { to, ..DownOptions::default() };
        f(&mut down);
        migrate_down(&self.db.conninfo, self.m.path(), &self.shadow, &Options::default(), &down)
    }

    fn one(&self) -> pgmig::Result<MigrateDown> {
        self.down(DownTarget::Steps(1), |_| {})
    }

    fn schema(&self) -> Model {
        schema_of(&self.db)
    }

    fn versions(&self) -> Vec<String> {
        let mut conn = self.db.connect();
        match Table::open(&mut conn, DEFAULT_SCHEMA).expect("open") {
            Some(t) => t.read(&mut conn).expect("read").into_iter().map(|r: Revision| r.version).collect(),
            None => vec![],
        }
    }

    fn batch(&self, sql: &str) {
        self.db.connect().batch(sql).expect(sql);
    }
}

fn schema_of(db: &TestDb) -> Model {
    Options::default().managed(&pgmig::inspect(&mut db.connect()).expect("inspect"))
}

/// The schema after applying the first `n` of `files` to a new database.
fn schema_after(files: &[&str], n: usize) -> Model {
    let env = Env::new(&files[..n], true);
    env.schema()
}

fn blocked(err: Error) -> Vec<BlockerKind> {
    match err {
        Error::DownBlocked { blockers } => blockers.into_iter().map(|b| b.kind).collect(),
        other => panic!("expected the down to be refused: {other}"),
    }
}

fn kinds(report: &MigrateDown) -> Vec<BlockerKind> {
    report.blockers.iter().map(|b| b.kind).collect()
}

/// One kind of object, made and changed step by step.
struct Case {
    name: &'static str,
    steps: &'static [&'static str],
    /// Some step destroys data, so its undoing is irreversible and must be accepted.
    lossy: bool,
}

// The views name `public.t`: pgmem types the columns of a view over an unqualified table `text`,
// where Postgres has `integer` (found while writing these tests; the case would then differ between
// the replayed and the recreated view).
const CASES: &[Case] = &[
    Case {
        name: "tables, columns, defaults, constraints and indexes",
        steps: &[
            "CREATE SCHEMA app; CREATE TABLE app.users (id int PRIMARY KEY, name text NOT NULL DEFAULT 'x', CONSTRAINT pos CHECK (id > 0));",
            "ALTER TABLE app.users ADD COLUMN email text; CREATE INDEX users_name ON app.users (name);",
            "ALTER TABLE app.users ADD CONSTRAINT users_email UNIQUE (email); ALTER TABLE app.users ALTER COLUMN name DROP NOT NULL;",
            "CREATE TABLE app.posts (id int PRIMARY KEY, user_id int REFERENCES app.users (id), body text); COMMENT ON TABLE app.posts IS 'posts'; ALTER TABLE app.posts ALTER COLUMN body SET DEFAULT 'none';",
        ],
        lossy: false,
    },
    Case {
        name: "enums, domains and composite types",
        steps: &[
            "CREATE TYPE mood AS ENUM ('ok', 'sad'); CREATE DOMAIN positive AS int CHECK (VALUE > 0);",
            "ALTER TYPE mood ADD VALUE 'happy'; CREATE TYPE pair AS (a int, b text);",
            "CREATE TABLE t (id positive, m mood DEFAULT 'ok', p pair);",
            "ALTER DOMAIN positive ADD CONSTRAINT small CHECK (VALUE < 1000); ALTER TABLE t ADD COLUMN c pair;",
        ],
        lossy: true,
    },
    Case {
        name: "sequences and identity columns",
        steps: &[
            "CREATE SEQUENCE s START 10 INCREMENT 5;",
            "CREATE TABLE a (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, n int);",
            "CREATE TABLE b (id serial PRIMARY KEY, n int); ALTER SEQUENCE s MAXVALUE 1000;",
        ],
        lossy: false,
    },
    Case {
        name: "views, materialized views, functions and procedures",
        steps: &[
            "CREATE TABLE t (id int, n int);",
            "CREATE VIEW v AS SELECT id FROM public.t; CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql AS 'SELECT a + 1';",
            "CREATE INDEX t_n ON public.t (n); CREATE PROCEDURE p() LANGUAGE sql AS 'SELECT 1';",
            "CREATE OR REPLACE VIEW v AS SELECT id, n FROM public.t; CREATE OR REPLACE FUNCTION f(a int) RETURNS int LANGUAGE sql AS 'SELECT a + 2';",
        ],
        lossy: true,
    },
    Case {
        name: "partitioned tables",
        steps: &[
            "CREATE TABLE m (id int, at date) PARTITION BY RANGE (at);",
            "CREATE TABLE m_2026 PARTITION OF m FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');",
            "CREATE TABLE m_2027 PARTITION OF m FOR VALUES FROM ('2027-01-01') TO ('2028-01-01'); CREATE INDEX m_id ON m (id);",
        ],
        lossy: true,
    },
    Case {
        name: "drops: tables, columns, enum values, narrowed types",
        steps: &[
            "CREATE TYPE mood AS ENUM ('ok', 'sad', 'happy'); CREATE TABLE gone (id int); CREATE TABLE keep (id bigint, n text, price numeric(10,4), m mood, extra int);",
            "DROP TABLE gone;",
            "ALTER TABLE keep DROP COLUMN extra; ALTER TABLE keep ALTER COLUMN id TYPE integer;",
            "ALTER TABLE keep ALTER COLUMN m TYPE text; DROP TYPE mood; CREATE TYPE mood AS ENUM ('ok', 'sad'); ALTER TABLE keep ALTER COLUMN m TYPE mood USING m::mood;",
        ],
        lossy: true,
    },
];

/// The schema after each of the first `n` files of `steps` (index `n - 1`), from one database that
/// the files are applied to as they are written.
fn schemas_by_version(steps: &[&str]) -> Vec<Model> {
    let env = Env::new(&[], false);
    steps
        .iter()
        .enumerate()
        .map(|(i, sql)| {
            env.m.write(&format!("{}_m{}.sql", i + 1, i + 1), sql);
            env.up();
            env.schema()
        })
        .collect()
}

/// Done when: applying every file and then stepping back one version at a time leaves, at each
/// version, the schema a database that stopped there has.
fn round_trip(case: &Case) {
    let after = schemas_by_version(case.steps);
    let env = Env::new(case.steps, true);
    assert_eq!(env.schema(), after[after.len() - 1], "{}: applying the files in one run", case.name);
    for n in (0..case.steps.len()).rev() {
        let report = env
            .down(DownTarget::Steps(1), |d| d.allow_irreversible = case.lossy)
            .unwrap_or_else(|e| panic!("{}: down to {n}: {e}", case.name));
        assert!(report.applied, "{}", case.name);
        let expected = if n == 0 { Options::default().managed(&new_database()) } else { after[n - 1].clone() };
        if env.schema() != expected {
            let d = pgmig::diff(&env.schema(), &expected);
            panic!("{}: after down to {n} the schema differs from a database that stopped there: {d:?}", case.name);
        }
        assert_eq!(env.versions().len(), n, "{}: down to {n} left the history {:?}", case.name, env.versions());
    }
}

macro_rules! round_trips {
    ($($test:ident: $case:expr),* $(,)?) => {
        $(
            #[test]
            fn $test() {
                round_trip(&CASES[$case]);
            }
        )*
    };
}

round_trips! {
    up_then_down_returns_to_each_version_of_tables_columns_and_constraints: 0,
    up_then_down_returns_to_each_version_of_enums_domains_and_composites: 1,
    up_then_down_returns_to_each_version_of_sequences_and_identities: 2,
    up_then_down_returns_to_each_version_of_views_and_functions: 3,
    up_then_down_returns_to_each_version_of_partitioned_tables: 4,
    up_then_down_returns_to_each_version_of_drops_and_narrowed_types: 5,
}

/// Up, down, up: the same schema again (a template's round trip).
#[test]
fn up_down_up_gives_the_same_schema() {
    let env = Env::new(&CASES[0].steps[..2], true);
    let first = env.schema();
    env.down(DownTarget::Version("0".into()), |_| {}).expect("down to nothing");
    assert_eq!(env.versions(), Vec::<String>::new());
    env.up();
    assert_eq!(env.schema(), first);
}

#[test]
fn down_to_a_version_and_by_steps() {
    let steps = ["CREATE TABLE a (id int);", "CREATE TABLE b (id int);", "CREATE TABLE c (id int);"];
    let env = Env::new(&steps, true);
    let report = env.down(DownTarget::Version("1_m1.sql".into()), |_| {}).expect("down to 1");
    assert_eq!((report.from.as_deref(), report.to.as_deref()), (Some("3"), Some("1")));
    assert_eq!(report.rolled_back.iter().map(|r| r.version.as_str()).collect::<Vec<_>>(), ["3", "2"]);
    assert_eq!(env.versions(), ["1"]);
    assert_eq!(env.schema(), schema_after(&steps, 1));
    // Already there: nothing to do.
    let again = env.down(DownTarget::Version("1".into()), |_| {}).expect("again");
    assert!(again.rolled_back.is_empty() && !again.applied && again.plan.is_empty());
    // More steps than the history has.
    assert!(matches!(env.down(DownTarget::Steps(2), |_| {}), Err(Error::Options(m)) if m.contains("history has 1")));
    assert!(matches!(env.down(DownTarget::Steps(0), |_| {}), Err(Error::Options(_))));
    assert!(env.down(DownTarget::Version("9".into()), |_| {}).is_err());
}

/// A dry run changes nothing and reports the plan, the checks and what blocks it.
#[test]
fn a_dry_run_reports_and_changes_nothing() {
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);"], true);
    env.batch("INSERT INTO b VALUES (1)");
    let before = env.schema();
    let report = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry run");
    assert!(!report.applied && report.dry_run);
    assert!(report.sql.contains("DROP TABLE"), "{}", report.sql);
    assert_eq!(kinds(&report), [BlockerKind::DataLoss], "{:?}", report.checks);
    assert_eq!(env.schema(), before);
    assert_eq!(env.versions(), ["1", "2"]);
}

/// What a down says about a `-- pgmig:sensitive` statement does not quote it.
#[test]
fn a_sensitive_statement_is_not_quoted() {
    let files =
        ["CREATE TABLE a (t text);", "-- pgmig:sensitive\nINSERT INTO a VALUES ('hunter2');\n-- pgmig:sensitive\nSET hunter2.x = 'y';"];
    let env = Env::new(&files, true);
    let report = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry run");
    assert_eq!((report.irreversible.len(), report.unmodelled.len()), (1, 1), "{report:?}");
    assert!(report.irreversible[0].detail.contains("<sensitive statement>"), "{report:?}");
    let shown = format!("{report:?}").to_lowercase();
    assert!(!shown.contains("hunter2"), "{shown}");
}

/// A sensitive comment on a table's column is modelled like any other; on a view's column it is not, and
/// what is said about the statement leaves the view's name out.
#[test]
fn a_sensitive_column_comment_is_unmodelled_only_when_it_is() {
    let files = [
        "CREATE TABLE a (t text); CREATE VIEW hunter2 AS SELECT t FROM a;",
        "-- pgmig:sensitive\nCOMMENT ON COLUMN a.t IS 'x';",
        "-- pgmig:sensitive\nCOMMENT ON COLUMN hunter2.t IS 'x';",
    ];
    for (files, unmodelled) in [(&files[..2], 0), (&files[..], 1)] {
        let env = Env::new(files, true);
        let report = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry run");
        // What the catalog comparison reports about the relation is not about the statement's text.
        let of_statement: Vec<String> =
            report.unmodelled.iter().filter(|u| u.object.contains(" statement ")).map(|u| format!("{u:?}")).collect();
        assert_eq!(of_statement.len(), unmodelled, "{report:?}");
        assert!(of_statement.iter().all(|u| !u.contains("hunter2")), "{of_statement:?}");
    }
}

/// Done when: a table that holds rows is not dropped.
#[test]
fn a_table_with_rows_is_not_dropped() {
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);"], true);
    env.batch("INSERT INTO b VALUES (1)");
    let err = env.one().expect_err("a table with rows");
    assert_eq!(blocked(err), [BlockerKind::DataLoss]);
    assert_eq!(env.versions(), ["1", "2"]);
    // With the checks off, rows are destroyed.
    let report = env.down(DownTarget::Steps(1), |d| d.no_checks = true).expect("no checks");
    assert!(report.checks.is_empty() && report.warnings.iter().any(|w| w.contains("--no-checks")), "{:?}", report.warnings);
    assert_eq!(env.schema(), schema_after(&["CREATE TABLE a (id int);"], 1));
}

/// Done when: a column that holds values is not dropped, and one that is all NULL is.
#[test]
fn a_column_with_values_is_not_dropped() {
    let env = Env::new(&["CREATE TABLE a (id int);", "ALTER TABLE a ADD COLUMN n int;"], true);
    env.batch("INSERT INTO a (id, n) VALUES (1, 7)");
    let err = env.one().expect_err("a column with values").to_string();
    assert!(err.contains("the column must be all NULL") && err.contains("public.a.n"), "{err}");
    env.batch("UPDATE a SET n = NULL");
    env.one().expect("all NULL");
    assert_eq!(env.versions(), ["1"]);
}

#[test]
fn a_type_that_does_not_convert_back_stops_the_down() {
    let env = Env::new(&["CREATE TABLE t (id int, n int);", "ALTER TABLE t ALTER COLUMN n TYPE bigint;"], true);
    env.batch("INSERT INTO t VALUES (1, 5)");
    // A type change rewrites through casts and domain checks that may be code of a user: it needs the
    // flag, and the plan's own data check still stops a value that does not fit.
    let accept = |d: &mut DownOptions| d.allow_irreversible = true;
    let dry = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry");
    assert_eq!(kinds(&dry), [BlockerKind::Irreversible]);
    env.batch("UPDATE t SET n = 5000000000");
    let err = env.down(DownTarget::Steps(1), accept).expect_err("does not fit");
    assert_eq!(blocked(err), [BlockerKind::DataLoss]);
    assert_eq!(env.versions(), ["1", "2"]);
    env.batch("UPDATE t SET n = 6");
    env.down(DownTarget::Steps(1), accept).expect("fits");
    assert_eq!(env.schema(), schema_after(&["CREATE TABLE t (id int, n int);"], 1));
}

/// An enum moved to another schema converts back through `text`, to a type the plan makes again.
#[test]
fn a_moved_enum_moves_back() {
    let steps = [
        "CREATE SCHEMA app; CREATE TYPE app.e AS ENUM ('a', 'b'); CREATE TABLE t (id int, c app.e, l app.e[]);",
        "CREATE TYPE public.e AS ENUM ('a', 'b', 'new'); \
         ALTER TABLE t ALTER COLUMN c TYPE public.e USING c::text::public.e, ALTER COLUMN l TYPE public.e[] USING l::text::public.e[]; \
         DROP TYPE app.e;",
    ];
    let accept = |d: &mut DownOptions| d.allow_irreversible = true;
    let empty = Env::new(&steps, true);
    empty.down(DownTarget::Steps(1), accept).expect("an empty table");
    assert_eq!(empty.schema(), schema_after(&steps, 1));

    let env = Env::new(&steps, true);
    for (row, column) in [("'new', NULL", "public.t.c"), ("'a', '{b,new}'", "public.t.l")] {
        env.batch(&format!("DELETE FROM t; INSERT INTO t VALUES (1, {row})"));
        let err = env.down(DownTarget::Steps(1), accept).expect_err("a value app.e lacks");
        let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
        let [blocker] = blockers.as_slice() else { panic!("{blockers:?}") };
        assert!(blocker.kind == BlockerKind::DataLoss && blocker.message.contains(column), "{blocker:?}");
    }
    env.batch("DELETE FROM t; INSERT INTO t VALUES (1, 'b', '{a,b}'), (2, NULL, NULL)");
    env.down(DownTarget::Steps(1), accept).expect("app.e has every value");
    assert_eq!(env.schema(), schema_after(&steps, 1));
    let rows = env.db.connect().query("SELECT c::text, l::text FROM t ORDER BY id").expect("query");
    assert_eq!(rows, [[Some("b".to_owned()), Some("{a,b}".to_owned())], [None, None]]);
}

#[test]
fn a_moved_composite_type_moves_back() {
    let steps = [
        "CREATE SCHEMA app; CREATE TYPE app.pair AS (a int, b text); CREATE TABLE t (c app.pair);",
        "CREATE TYPE public.pair AS (a int, b text); \
         ALTER TABLE t ALTER COLUMN c TYPE public.pair USING c::text::public.pair; DROP TYPE app.pair;",
    ];
    let env = Env::new(&steps, true);
    env.batch("INSERT INTO t VALUES (ROW(1, 'x, y'))");
    env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect("down");
    assert_eq!(env.schema(), schema_after(&steps, 1));
    let rows = env.db.connect().query("SELECT (c).a::text, (c).b FROM t").expect("query");
    assert_eq!(rows, [[Some("1".to_owned()), Some("x, y".to_owned())]]);
}

#[test]
fn an_enum_value_in_use_stops_the_down() {
    let steps = ["CREATE TYPE mood AS ENUM ('ok', 'sad'); CREATE TABLE t (m mood);", "ALTER TYPE mood ADD VALUE 'happy';"];
    let env = Env::new(&steps, true);
    env.batch("INSERT INTO t VALUES ('happy')");
    // Removing a value rewrites the columns through casts: the flag, and then the data check.
    let accept = |d: &mut DownOptions| d.allow_irreversible = true;
    let err = env.down(DownTarget::Steps(1), accept).expect_err("value in use");
    assert_eq!(blocked(err), [BlockerKind::DataLoss]);
    env.batch("UPDATE t SET m = 'ok'");
    env.down(DownTarget::Steps(1), accept).expect("no row has it");
    assert_eq!(env.schema(), schema_after(&steps, 1));
}

/// Done when: what a migration destroyed is never presented as undone: the plan says so, the down
/// is refused, and it runs only when the caller accepts it.
fn destroyed(kind: &str, base: &str, change: &str) {
    let steps = [base, change];
    let env = Env::new(&steps, true);
    let before = env.schema();
    let err = env.one().expect_err("refused");
    assert!(blocked(err).contains(&BlockerKind::Irreversible), "{kind}");
    assert_eq!((env.schema(), env.versions().len()), (before, 2), "{kind}: a refused down changes nothing");
    // Accepted: the structure is back, the history steps back, and the report keeps saying so.
    let done = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect("accepted");
    assert!(done.irreversible.iter().any(|i| i.kind == kind), "{kind}: {:?}", done.irreversible);
    assert!(done.sql.contains("-- IRREVERSIBLE"), "the plan says so: {}", done.sql);
    assert!(done.applied && done.warnings.iter().any(|w| w.contains("irreversible")), "{kind}: {:?}", done.warnings);
    assert_eq!(env.schema(), schema_after(&steps, 1), "{kind}");
    assert_eq!(env.versions(), ["1"]);
}

macro_rules! destroyed {
    ($($test:ident: $kind:literal, $base:literal, $change:literal;)*) => {
        $(
            #[test]
            fn $test() {
                destroyed($kind, $base, $change);
            }
        )*
    };
}

destroyed! {
    a_dropped_table_is_irreversible: "drop_table", "CREATE TABLE a (id int); CREATE TABLE b (id int);", "DROP TABLE b;";
    a_dropped_column_is_irreversible: "drop_column", "CREATE TABLE a (id int, n int);", "ALTER TABLE a DROP COLUMN n;";
    a_narrowed_integer_is_irreversible: "alter_column_type", "CREATE TABLE a (n bigint);", "ALTER TABLE a ALTER COLUMN n TYPE integer;";
    a_rounded_numeric_is_irreversible: "alter_column_type", "CREATE TABLE a (n numeric(10,4));", "ALTER TABLE a ALTER COLUMN n TYPE numeric(10,2);";
    a_removed_enum_value_is_irreversible: "remove_enum_value", "CREATE TYPE mood AS ENUM ('ok', 'sad', 'happy');", "DROP TYPE mood; CREATE TYPE mood AS ENUM ('ok', 'sad');";
    an_insert_is_irreversible: "data_change", "CREATE TABLE a (id int);", "INSERT INTO a VALUES (1);";
    an_update_is_irreversible: "data_change", "CREATE TABLE a (id int);", "UPDATE a SET id = 2;";
    a_truncate_is_irreversible: "data_change", "CREATE TABLE a (id int);", "TRUNCATE a;";
    a_data_change_in_a_with_is_irreversible: "data_change", "CREATE TABLE a (id int);", "WITH x AS(DELETE FROM a RETURNING id) SELECT 1;";
    an_update_after_a_comment_is_irreversible: "data_change", "CREATE TABLE a (id int);", "UPDATE/**/a SET id = 2;";
    a_do_block_is_irreversible: "unknown_effect", "CREATE TABLE a (id int);", "DO $$ BEGIN DELETE FROM a; END $$;";
    a_function_call_is_irreversible: "unknown_effect", "CREATE TABLE a (id int);", "SELECT pg_sleep(0);";
    a_using_conversion_is_irreversible: "alter_column_type", "CREATE TABLE a (n int);", "ALTER TABLE a ALTER COLUMN n TYPE bigint USING n::bigint;";
    a_column_dropped_and_added_again_is_irreversible: "drop_column", "CREATE TABLE a (n int);", "ALTER TABLE a DROP COLUMN n; ALTER TABLE a ADD COLUMN n int;";
    a_table_dropped_and_made_again_is_irreversible: "drop_table", "CREATE TABLE a (n int);", "DROP TABLE a; CREATE TABLE a (n int);";
    an_added_attribute_is_irreversible: "alter_attribute", "CREATE TYPE pr AS (a int);", "ALTER TYPE pr ADD ATTRIBUTE b int;";
    a_dropped_attribute_is_irreversible: "alter_attribute", "CREATE TYPE pr AS (a int, b int);", "ALTER TYPE pr DROP ATTRIBUTE b;";
    a_changed_attribute_type_is_irreversible: "alter_attribute", "CREATE TYPE pr AS (a int);", "ALTER TYPE pr ALTER ATTRIBUTE a TYPE bigint;";
    a_type_narrowed_and_changed_back_is_irreversible: "unknown_effect", "CREATE TABLE a (ts timestamp);", "ALTER TABLE a ALTER ts TYPE date; ALTER TABLE a ALTER ts TYPE timestamp;";
    a_type_narrowed_and_changed_back_with_a_quoted_column_is_irreversible: "unknown_effect", "CREATE TABLE a (ts timestamp);", "ALTER TABLE a ALTER ts TYPE date; ALTER TABLE a ALTER \"ts\" TYPE timestamp;";
    a_type_narrowed_and_changed_back_with_a_quoted_table_is_irreversible: "unknown_effect", "CREATE TABLE a (ts timestamp);", "ALTER TABLE \"a\" ALTER ts TYPE date; ALTER TABLE a ALTER TS TYPE timestamp;";
    a_type_changed_between_two_renames_of_the_column_is_irreversible: "unknown_effect", "CREATE TABLE a (ts timestamp);", "ALTER TABLE a ALTER ts TYPE date; ALTER TABLE a RENAME COLUMN ts TO t2; ALTER TABLE a ALTER t2 TYPE timestamp; ALTER TABLE a RENAME COLUMN t2 TO ts;";
    a_type_changed_between_two_renames_of_the_table_is_irreversible: "unknown_effect", "CREATE TABLE a (ts timestamp);", "ALTER TABLE a ALTER ts TYPE date; ALTER TABLE a RENAME TO b; ALTER TABLE b ALTER ts TYPE timestamp; ALTER TABLE b RENAME TO a;";
    swapped_tables_are_irreversible: "rename", "CREATE TABLE a (id int); CREATE TABLE b (id int);", "ALTER TABLE a RENAME TO tmp; ALTER TABLE b RENAME TO a; ALTER TABLE tmp RENAME TO b;";
    swapped_enum_values_are_irreversible: "rename", "CREATE TYPE mood AS ENUM ('a', 'b');", "ALTER TYPE mood RENAME VALUE 'a' TO 'tmp'; ALTER TYPE mood RENAME VALUE 'b' TO 'a'; ALTER TYPE mood RENAME VALUE 'tmp' TO 'b';";
    a_dropped_and_added_identity_is_irreversible: "drop_sequence", "CREATE TABLE a (id int GENERATED ALWAYS AS IDENTITY);", "ALTER TABLE a ALTER COLUMN id DROP IDENTITY; ALTER TABLE a ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY;";
    an_identity_restarted_with_set_generated_is_irreversible: "sequence_position", "CREATE TABLE a (id int GENERATED ALWAYS AS IDENTITY);", "ALTER TABLE a ALTER COLUMN id SET GENERATED ALWAYS RESTART WITH 100;";
    an_identity_restarted_with_set_cache_is_irreversible: "sequence_position", "CREATE TABLE a (id int GENERATED ALWAYS AS IDENTITY);", "ALTER TABLE a ALTER COLUMN id SET CACHE 1 RESTART WITH 100;";
    a_materialized_view_with_data_is_irreversible: "unknown_effect", "CREATE TABLE a (id int);", "CREATE MATERIALIZED VIEW m AS SELECT id FROM public.a;";
    a_default_that_calls_a_function_is_irreversible: "unknown_effect", "CREATE TABLE a (id int); CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1';", "ALTER TABLE a ADD COLUMN c int DEFAULT f();";
    a_created_table_as_select_is_irreversible: "unknown_effect", "CREATE TABLE a (id int);", "CREATE TABLE w AS SELECT id FROM a;";
    an_identity_restart_is_irreversible: "sequence_position", "CREATE TABLE a (id int GENERATED ALWAYS AS IDENTITY);", "ALTER TABLE a ALTER COLUMN id RESTART WITH 10;";
    a_dropped_sequence_is_irreversible: "drop_sequence", "CREATE SEQUENCE s;", "DROP SEQUENCE s;";
}

/// What the plan cannot leave as it was even when accepted (the order of columns after a swap, a
/// materialized view that was refreshed): refused without the flag, and the history steps back with it.
fn refused(kind: &str, base: &str, change: &str) {
    let env = Env::new(&[base, change], true);
    let err = env.one().expect_err("refused");
    assert!(blocked(err).contains(&BlockerKind::Irreversible), "{kind}");
    assert_eq!(env.versions(), ["1", "2"], "{kind}: a refused down changes nothing");
    let done = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect("accepted");
    assert!(done.irreversible.iter().any(|i| i.kind == kind), "{kind}: {:?}", done.irreversible);
    assert_eq!(env.versions(), ["1"]);
}

#[test]
fn swapped_columns_and_a_refresh_are_irreversible() {
    refused(
        "rename",
        "CREATE TABLE a (x int, y int);",
        "ALTER TABLE a RENAME COLUMN x TO tmp; ALTER TABLE a RENAME COLUMN y TO x; ALTER TABLE a RENAME COLUMN tmp TO y;",
    );
    refused(
        "unknown_effect",
        "CREATE TABLE a (id int); CREATE MATERIALIZED VIEW m AS SELECT id FROM public.a WITH NO DATA;",
        "REFRESH MATERIALIZED VIEW m;",
    );
}

/// A dry run reports what blocks the down without refusing.
#[test]
fn a_dry_run_lists_the_irreversible_steps() {
    let env = Env::new(&["CREATE TABLE a (id int, n int);", "ALTER TABLE a DROP COLUMN n;"], true);
    let dry = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry run");
    assert_eq!(dry.irreversible.iter().map(|i| i.kind.as_str()).collect::<Vec<_>>(), ["drop_column"]);
    assert_eq!(kinds(&dry), [BlockerKind::Irreversible]);
    assert!(dry.sql.starts_with("-- IRREVERSIBLE drop_column public.a.n:") && dry.sql.contains("ADD COLUMN"), "{}", dry.sql);
}

#[test]
fn any_type_change_and_any_dropped_column_is_irreversible() {
    let base = "CREATE TABLE a (n int, g int GENERATED ALWAYS AS (n * 2) STORED, v varchar(10), s smallint);";
    // A widened type is still rewritten through casts that may be code: marked, with the net difference silent.
    let env = Env::new(&[base, "ALTER TABLE a ALTER COLUMN v TYPE varchar(20); ALTER TABLE a ALTER COLUMN s TYPE bigint;"], true);
    let dry = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry");
    assert!(dry.irreversible.iter().all(|i| i.kind == "unknown_effect"), "{:?}", dry.irreversible);
    assert!(!dry.irreversible.is_empty());
    // A statement is read, not the column: a generated column's drop is flagged too.
    let env = Env::new(&[base, "ALTER TABLE a DROP COLUMN g;"], true);
    let dry = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry");
    // (The plan adds the generated column again, which evaluates its expression: marked too.)
    assert_eq!(dry.irreversible.iter().map(|i| i.kind.as_str()).collect::<Vec<_>>(), ["drop_column", "unknown_effect"]);
}

/// Done when: a database that is not as the history says is refused.
#[test]
fn a_database_that_is_not_as_the_history_says_is_refused() {
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);"], true);
    env.batch("CREATE TABLE stray (id int)");
    let err = env.one().expect_err("drift");
    assert_eq!(blocked(err), [BlockerKind::Drift]);
    assert_eq!(env.versions(), ["1", "2"]);
    // The flag plans from the live database, so the stray table goes too.
    let report = env.down(DownTarget::Steps(1), |d| d.allow_drift = true).expect("allowed");
    assert!(report.warnings.iter().any(|w| w.contains("not as the history says")), "{:?}", report.warnings);
    assert_eq!(env.schema(), schema_after(&["CREATE TABLE a (id int);"], 1));
}

#[test]
fn a_history_that_cannot_be_trusted_is_refused() {
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);"], true);
    // An applied file edited since.
    env.m.write("2_m2.sql", "CREATE TABLE b (id int, extra int);");
    let err = env.one().expect_err("changed");
    assert_eq!(blocked(err), [BlockerKind::History]);
    // Even with every override.
    let err = env
        .down(DownTarget::Steps(1), |d| {
            d.allow_drift = true;
            d.allow_irreversible = true;
            d.no_checks = true;
        })
        .expect_err("still refused");
    assert_eq!(blocked(err), [BlockerKind::History]);
    // A row with no file.
    std::fs::remove_file(env.m.path().join("2_m2.sql")).expect("remove");
    pgmig::migrate_hash(env.m.path()).expect("hash");
    assert_eq!(blocked(env.one().expect_err("missing")), [BlockerKind::History]);
}

const PARTIAL: &str = "-- pgmig:txmode none\nCREATE TABLE x (id int);\nCREATE TABLE y (id int);\nINSERT INTO nope VALUES (1);\n";

/// Done when: down after a partial failure restores the earlier state.
#[test]
fn down_after_a_partial_failure_restores_the_earlier_state() {
    let env = Env::new(&["CREATE TABLE a (id int);"], false);
    env.m.write("2_m2.sql", PARTIAL);
    migrate_apply(&env.db.conninfo, env.m.path(), &ApplyOptions::default()).expect_err("the file fails part way");
    assert!(env.schema().tables.len() == 3, "x and y exist: {:?}", env.schema().tables.keys().collect::<Vec<_>>());
    assert_eq!(env.versions(), ["1", "2"]);
    // The statements that ran are undone (the INSERT never ran: it is not a data change that ran).
    let report = env.one().expect("down");
    assert!(report.rolled_back[0].applied == 2 && !report.rolled_back[0].complete, "{:?}", report.rolled_back);
    assert_eq!(env.schema(), schema_after(&["CREATE TABLE a (id int);"], 1));
    assert_eq!(env.versions(), ["1"]);
    // Fix the file and go up again.
    env.m.write("2_m2.sql", "CREATE TABLE x (id int); CREATE TABLE y (id int);");
    env.up();
    assert_eq!(env.versions(), ["1", "2"]);
}

#[test]
fn down_after_a_failed_transactional_file_drops_its_row_only() {
    let env = Env::new(&["CREATE TABLE a (id int);"], false);
    env.m.write("2_m2.sql", "CREATE TABLE x (id int);\nINSERT INTO nope VALUES (1);\n");
    migrate_apply(&env.db.conninfo, env.m.path(), &ApplyOptions::default()).expect_err("fails");
    assert_eq!(env.versions(), ["1", "2"]);
    let report = env.one().expect("down");
    assert!(report.plan.is_empty(), "{}", report.sql);
    assert_eq!(env.versions(), ["1"]);
}

#[test]
fn down_with_nothing_applied_does_nothing() {
    let env = Env::new(&["CREATE TABLE a (id int);"], false);
    let report = env.down(DownTarget::Version("0".into()), |_| {}).expect("nothing");
    assert!(report.rolled_back.is_empty() && !report.applied);
    assert!(matches!(env.one(), Err(Error::Options(_))), "no step to take");
}

/// Statements that cannot run in a transaction are marked in the plan.
#[test]
fn the_plan_marks_what_cannot_run_in_a_transaction() {
    let env = Env::new(&["CREATE TABLE a (id int, n int);", "ALTER TABLE a DROP COLUMN n; CREATE INDEX a_id ON a (id);"], true);
    let steps = ["CREATE TABLE a (id int, n int);", "ALTER TABLE a DROP COLUMN n; CREATE INDEX a_id ON a (id);"];
    let opts = Options { concurrent_indexes: true, ..Options::default() };
    let down = DownOptions { dry_run: true, allow_irreversible: true, ..DownOptions::default() };
    let report = migrate_down(&env.db.conninfo, env.m.path(), &env.shadow, &opts, &down).expect("dry");
    assert_eq!(report.plan.non_transactional.len(), 1, "{}", report.sql);
    assert!(report.sql.contains("pgmig:notx") && report.sql.contains("CONCURRENTLY"), "{}", report.sql);
    // Run, the history is deleted after the concurrent drop in a transaction of its own.
    let down = DownOptions { allow_irreversible: true, ..DownOptions::default() };
    let done = migrate_down(&env.db.conninfo, env.m.path(), &env.shadow, &opts, &down).expect("run");
    assert_eq!(done.report.map(|r| r.non_transactional), Some(1));
    assert_eq!(env.versions(), ["1"]);
    assert_eq!(env.schema(), schema_after(&steps, 1));
}

/// Re-adding an enum value is a commit point: it is said so.
#[test]
fn an_enum_value_added_back_is_a_commit_point() {
    let steps = ["CREATE TYPE mood AS ENUM ('ok', 'sad', 'happy');", "DROP TYPE mood; CREATE TYPE mood AS ENUM ('ok', 'sad');"];
    let env = Env::new(&steps, true);
    let report = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect("down");
    assert_eq!(env.schema(), schema_after(&steps, 1));
    assert!(report.sql.contains("ADD VALUE"), "{}", report.sql);
}

/// The history of a `schema_migrations` table follows the down.
#[test]
fn a_schema_migrations_table_follows_the_history() {
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);"], false);
    env.batch("CREATE TABLE public.schema_migrations (version bigint NOT NULL PRIMARY KEY, dirty boolean NOT NULL)");
    env.up();
    let version = || env.db.connect().query("SELECT version, dirty FROM public.schema_migrations").expect("query");
    assert_eq!(version()[0][0].as_deref(), Some("2"));
    env.one().expect("down");
    assert_eq!((version()[0][0].as_deref(), version()[0][1].as_deref()), (Some("1"), Some("f")));
    env.down(DownTarget::Steps(1), |_| {}).expect("down to nothing");
    assert!(version().is_empty());
}

#[test]
fn the_other_down_options_are_checked() {
    let env = Env::new(&["CREATE TABLE a (id int);"], true);
    let err = env.down(DownTarget::Steps(1), |d| d.lock_name = Some(String::new())).expect_err("empty lock name");
    assert!(matches!(err, Error::Options(_)));
}

#[test]
fn down_requests_read_from_json() {
    let req: pgmig::api::MigrateDownRequest =
        serde_json::from_str(r#"{"target":"h","dir":"m","down":{"to":{"version":"2"},"dry_run":true,"allow_irreversible":true}}"#)
            .expect("request");
    assert_eq!(req.down.to, DownTarget::Version("2".into()));
    assert!(req.down.dry_run && req.down.allow_irreversible && !req.down.no_checks && req.down.lock);
    assert_eq!(DownOptions::default().to, DownTarget::Steps(1));
    assert!(serde_json::from_str::<pgmig::api::MigrateDownRequest>(r#"{"target":"h","dir":"m","down":{"force":true}}"#).is_err());
}

/// What pgmig does not model is never reported as undone: its statement blocks the down under a flag of
/// its own, and the output names it.
fn unmodelled(base: &str, change: &str) {
    let steps = [base, change];
    let env = Env::new(&steps, true);
    let before = env.schema();
    let err = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect_err("refused");
    let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
    assert_eq!(blockers.iter().map(|b| b.kind).collect::<Vec<_>>(), [BlockerKind::Unmodelled], "{change}");
    assert!(blockers[0].message.contains("2_m2.sql statement"), "{change}: {}", blockers[0].message);
    assert!(blockers[0].hint.contains("--allow-unmodelled"));
    assert_eq!((env.schema(), env.versions().len()), (before, 2), "a refused down changes nothing");
    // Every other flag together does not override it.
    let all = |d: &mut DownOptions| {
        d.allow_irreversible = true;
        d.allow_drift = true;
        d.no_checks = true;
    };
    assert_eq!(blocked(env.down(DownTarget::Steps(1), all).expect_err("still refused")), [BlockerKind::Unmodelled]);
    let done = env.down(DownTarget::Steps(1), |d| d.allow_unmodelled = true).expect("accepted");
    assert!(done.applied && done.warnings.iter().any(|w| w.contains("unmodelled")), "{:?}", done.warnings);
    assert_eq!(env.versions(), ["1"]);
}

const TRIGGER_BASE: &str = "CREATE TABLE t (a int); CREATE FUNCTION trg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';";

macro_rules! unmodelled {
    ($($test:ident: $base:expr, $change:literal;)*) => {
        $(
            #[test]
            fn $test() {
                unmodelled($base, $change);
            }
        )*
    };
}

unmodelled! {
    a_created_trigger_is_unmodelled: TRIGGER_BASE, "CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION trg();";
    a_created_policy_is_unmodelled: "CREATE TABLE t (a int);", "CREATE POLICY p ON t USING (true);";
    row_security_enabled_is_unmodelled: "CREATE TABLE t (a int);", "ALTER TABLE t ENABLE ROW LEVEL SECURITY;";
    a_grant_is_unmodelled: "CREATE TABLE t (a int);", "GRANT SELECT ON t TO PUBLIC;";
    created_statistics_are_unmodelled: "CREATE TABLE t (a int, b int);", "CREATE STATISTICS st ON a, b FROM t;";
    column_statistics_are_unmodelled: "CREATE TABLE t (a int);", "ALTER TABLE t ALTER COLUMN a SET STATISTICS 100;";
}

/// Statements that undo something pgmig does not model, in a file that also has modelled ones.
#[test]
fn what_was_dropped_or_disabled_is_unmodelled_too() {
    let base = "CREATE TABLE t (a int); ALTER TABLE t ENABLE ROW LEVEL SECURITY;";
    unmodelled(base, "ALTER TABLE t DISABLE ROW LEVEL SECURITY;");
    unmodelled("CREATE TABLE t (a int); CREATE POLICY p ON t USING (true);", "DROP POLICY p ON t;");
    unmodelled(&format!("{TRIGGER_BASE} CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION trg();"), "DROP TRIGGER x ON t;");
    unmodelled("CREATE TABLE t (a int); GRANT SELECT ON t TO PUBLIC;", "REVOKE SELECT ON t FROM PUBLIC;");
}

/// A table made again by the down comes back without the row security it had.
#[test]
fn a_table_that_comes_back_without_its_row_security_says_so() {
    let env = Env::new(&["CREATE TABLE t (a int); ALTER TABLE t ENABLE ROW LEVEL SECURITY;", "DROP TABLE t;"], true);
    let err = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect_err("refused");
    let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
    assert_eq!(blockers.iter().map(|b| b.kind).collect::<Vec<_>>(), [BlockerKind::Unmodelled]);
    assert!(blockers[0].message.contains("public.t") && blockers[0].message.contains("rls=true"), "{}", blockers[0].message);
}

/// What the model covers and loses nothing is not blocked by any of this.
#[test]
fn covered_statements_run_without_a_flag() {
    let env = Env::new(
        &[
            "CREATE TABLE a (id int);",
            "ALTER TABLE a ADD COLUMN owner text; COMMENT ON TABLE a IS 'drop table'; CREATE INDEX a_id ON a (id);",
        ],
        true,
    );
    let report = env.one().expect("no flag needed");
    assert!(report.applied && report.blockers.is_empty() && report.irreversible.is_empty() && report.unmodelled.is_empty());
}

/// A role that owns its tables, so row security (forced on its own table) applies to it; real
/// Postgres only (pgmem has no roles).
struct Owner {
    name: String,
    conninfo: String,
}

fn owner_of(env: &Env) -> Owner {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!("pgmig_owner_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let db = env.db.connect().query("SELECT current_database()").expect("db")[0][0].clone().expect("name");
    let mut admin = Conn::connect(&postgres_dsn().expect("dsn")).expect("admin");
    admin.batch(&format!("CREATE ROLE {name} LOGIN")).expect("role");
    env.batch(&format!("GRANT ALL ON DATABASE {db} TO {name}; GRANT ALL ON SCHEMA public TO {name}"));
    Owner { conninfo: format!("{} user={name}", env.db.conninfo), name }
}

impl Drop for Owner {
    fn drop(&mut self) {
        if let Ok(mut admin) = Conn::connect(&postgres_dsn().expect("dsn")) {
            let _ = admin.batch(&format!("DROP ROLE IF EXISTS {}", self.name));
        }
    }
}

/// Done when: forced row security that hides every row from the table's owner does not make a table
/// with rows look empty: the check fails and the table is not dropped.
#[test]
fn forced_row_security_does_not_hide_rows_from_the_check() {
    if postgres_dsn().is_none() {
        return;
    }
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);"], false);
    let owner = owner_of(&env);
    migrate_apply(&owner.conninfo, env.m.path(), &ApplyOptions::default()).expect("apply as the owner");
    env.batch("ALTER TABLE b ENABLE ROW LEVEL SECURITY; ALTER TABLE b FORCE ROW LEVEL SECURITY; CREATE POLICY none ON b USING (false)");
    env.batch("INSERT INTO b VALUES (1), (2)");
    let down = DownOptions::default();
    let err = migrate_down(&owner.conninfo, env.m.path(), &env.shadow, &Options::default(), &down).expect_err("rows the owner cannot see");
    assert_eq!(blocked(err), [BlockerKind::DataLoss]);
    assert_eq!(env.db.connect().query("SELECT count(*) FROM b").expect("count")[0][0].as_deref(), Some("2"));
    assert_eq!(env.versions(), ["1", "2"]);
}

/// Done when: a row inserted after the checks and before the table is dropped is not lost: the step
/// locks the table and looks again in its own transaction.
#[test]
fn a_row_inserted_between_the_check_and_the_drop_is_kept() {
    if postgres_dsn().is_none() {
        return;
    }
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);"], true);
    let mut writer = env.db.connect();
    // An insert in flight: the check does not see its row, and the lock of the plan waits for it.
    writer.batch("BEGIN").expect("begin");
    writer.batch("INSERT INTO b VALUES (1)").expect("insert");
    let (conninfo, dir, shadow) = (env.db.conninfo.clone(), env.m.path().to_owned(), env.shadow.clone());
    let down = std::thread::spawn(move || migrate_down(&conninfo, &dir, &shadow, &Options::default(), &DownOptions::default()));
    let mut admin = env.db.connect();
    let mut waiting =
        || admin.query("SELECT count(*) FROM pg_locks WHERE NOT granted AND locktype = 'relation'").expect("locks")[0][0].clone();
    let start = std::time::Instant::now();
    while waiting().as_deref() == Some("0") {
        assert!(start.elapsed().as_secs() < 120, "the down never reached the table's lock");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    writer.batch("COMMIT").expect("commit");
    let err = down.join().expect("thread").expect_err("the row appeared");
    assert!(err.to_string().contains("the table must be empty"), "{err}");
    assert_eq!(env.db.connect().query("SELECT count(*) FROM b").expect("count")[0][0].as_deref(), Some("1"));
    assert_eq!(env.versions(), ["1", "2"]);
}

/// Done when: two downs at once undo one version, not two: the second sees that the newest version
/// changed while it waited for the lock, and refuses.
#[test]
fn a_down_that_waited_for_the_lock_refuses_when_the_history_moved() {
    let env = Env::new(&["CREATE TABLE a (id int);", "CREATE TABLE b (id int);", "CREATE TABLE c (id int);"], true);
    let key = pgmig_migrate::history::lock_key("down-test");
    let mut holder = env.db.connect();
    holder.query(&format!("SELECT pg_advisory_lock({key})")).expect("lock");
    let (conninfo, dir, shadow) = (env.db.conninfo.clone(), env.m.path().to_owned(), env.shadow.clone());
    let second = std::thread::spawn(move || {
        let down = DownOptions { lock_name: Some("down-test".into()), ..DownOptions::default() };
        migrate_down(&conninfo, &dir, &shadow, &Options::default(), &down)
    });
    // The other down: it ran while the second waited.
    std::thread::sleep(std::time::Duration::from_secs(2));
    env.batch("DROP TABLE c; DELETE FROM pgmig.pgmig_revisions WHERE version = '3'");
    holder.query(&format!("SELECT pg_advisory_unlock({key})")).expect("unlock");
    let err = second.join().expect("thread").expect_err("the history moved");
    assert_eq!(blocked(err), [BlockerKind::History]);
    assert_eq!(env.versions(), ["1", "2"]);
}

/// A numeric narrowed in one file and widened back in the next: each change is marked, though the
/// net difference is none.
#[test]
fn a_type_changed_in_two_files_is_irreversible() {
    let steps = [
        "CREATE TABLE a (n numeric(10,4));",
        "ALTER TABLE a ALTER COLUMN n TYPE numeric(10,2);",
        "ALTER TABLE a ALTER COLUMN n TYPE numeric(10,4);",
    ];
    let env = Env::new(&steps, true);
    let err = env.down(DownTarget::Steps(2), |_| {}).expect_err("refused");
    assert_eq!(blocked(err), [BlockerKind::Irreversible]);
    let dry = env.down(DownTarget::Steps(2), |d| d.dry_run = true).expect("dry");
    assert_eq!(dry.irreversible.len(), 2, "{:?}", dry.irreversible);
    assert_eq!(env.versions(), ["1", "2", "3"]);
}

/// Several statements of one kind are each marked, not hidden by the one the net difference shows.
#[test]
fn every_dropped_column_is_listed() {
    let env = Env::new(&["CREATE TABLE a (x int, y int, z int);", "ALTER TABLE a DROP COLUMN x; ALTER TABLE a DROP COLUMN y;"], true);
    let dry = env.down(DownTarget::Steps(1), |d| d.dry_run = true).expect("dry");
    assert!(dry.irreversible.len() >= 2, "{:?}", dry.irreversible);
}

/// What the down makes again comes back without its privileges: said for every kind of object.
fn comes_back(base: &str, change: &str, after_up: &str, needle: &str) {
    comes_back_with(base, change, after_up, needle, "acl=");
}

fn comes_back_with(base: &str, change: &str, after_up: &str, needle: &str, what: &str) {
    let env = Env::new(&[base, change], true);
    if !after_up.is_empty() {
        env.batch(after_up);
    }
    let err = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect_err("refused");
    let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
    assert_eq!(blockers.iter().map(|b| b.kind).collect::<Vec<_>>(), [BlockerKind::Unmodelled], "{needle}");
    assert!(blockers[0].message.contains(needle) && blockers[0].message.contains(what), "{needle}: {}", blockers[0].message);
}

macro_rules! comes_back {
    ($($test:ident: $base:literal, $change:literal, $after:literal, $needle:literal;)*) => {
        $(
            #[test]
            fn $test() {
                comes_back($base, $change, $after, $needle);
            }
        )*
    };
}

comes_back! {
    a_function_made_again_comes_back_without_its_revoke:
        "CREATE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 1'; REVOKE ALL ON FUNCTION f() FROM PUBLIC;",
        "DROP FUNCTION f();", "", "f()";
    a_function_replaced_in_place_keeps_the_live_privileges:
        "CREATE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 1'; REVOKE ALL ON FUNCTION f() FROM PUBLIC;",
        "DROP FUNCTION f(); CREATE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 2';", "", "f()";
    a_view_made_again_comes_back_without_its_grants:
        "CREATE TABLE t (a int, b int); CREATE VIEW v AS SELECT a FROM public.t; GRANT SELECT ON v TO PUBLIC;",
        "DROP VIEW v; CREATE VIEW v AS SELECT b FROM public.t;", "", "public.v";
    a_view_the_plan_replaces_keeps_nothing_of_the_live_grants:
        "CREATE TABLE t (a int, b int); CREATE VIEW v AS SELECT a FROM public.t;",
        "DROP VIEW v; CREATE VIEW v AS SELECT b FROM public.t;", "GRANT SELECT ON v TO PUBLIC", "public.v";
    a_sequence_made_again_comes_back_without_its_grants:
        "CREATE SEQUENCE q; GRANT USAGE ON SEQUENCE q TO PUBLIC;", "DROP SEQUENCE q;", "", "public.q";
    a_materialized_view_made_again_comes_back_without_its_grants:
        "CREATE TABLE t (a int); CREATE MATERIALIZED VIEW m AS SELECT a FROM public.t; GRANT SELECT ON m TO PUBLIC;",
        "DROP MATERIALIZED VIEW m;", "", "public.m";
}

/// Real Postgres only: pgmem does not record the privileges of schemas and types, nor take `SET (...)`
/// on a column or a range type (no issue filed on tinkworks/pgmem: this session files only in pgmig).
#[test]
fn schemas_types_and_column_options_need_real_postgres() {
    if postgres_dsn().is_none() {
        return;
    }
    comes_back("CREATE SCHEMA s; REVOKE ALL ON SCHEMA s FROM PUBLIC;", "DROP SCHEMA s;", "", "s");
    comes_back("CREATE DOMAIN d AS int; GRANT USAGE ON DOMAIN d TO PUBLIC;", "DROP DOMAIN d;", "", "public.d");
    unmodelled("CREATE TABLE t (a int);", "ALTER TABLE t ALTER COLUMN a SET (n_distinct = 5);");
    unmodelled("CREATE TABLE t (a int);", "ALTER TABLE t SET (toast.autovacuum_enabled = false);");
}

/// Done when: what the options leave out and the undone migrations changed is not forgotten: the
/// history row would go while the objects stay.
#[test]
fn objects_the_options_leave_out_are_refused() {
    let files = [
        "CREATE SCHEMA app; CREATE TABLE app.a (id int);",
        "CREATE SCHEMA other; CREATE TABLE other.b (id int); CREATE TABLE app.c (id int);",
    ];
    let down = |env: &Env, options: &Options, allow: bool| {
        migrate_down(
            &env.db.conninfo,
            env.m.path(),
            &env.shadow,
            options,
            &DownOptions { allow_unmodelled: allow, ..DownOptions::default() },
        )
    };
    let scoped = Options { schema: Some("app".into()), ..Options::default() };
    let filtered = Options { filter: pgmig::Filter::parse(&[] as &[&str], &["schema:other"]).expect("filter"), ..Options::default() };
    for options in [scoped, filtered] {
        let env = Env::new(&files, true);
        let err = down(&env, &options, false).expect_err("objects left out");
        let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
        assert_eq!(blockers.iter().map(|b| b.kind).collect::<Vec<_>>(), [BlockerKind::Unmodelled]);
        assert!(blockers[0].message.contains("leave out") && blockers[0].message.contains("other"), "{}", blockers[0].message);
        assert_eq!(env.versions(), ["1", "2"]);
        down(&env, &options, true).expect("accepted");
        assert_eq!(env.versions(), ["1"]);
    }
}

/// A small deterministic generator, so a failing case is named by its seed.
struct Rng(u64);

impl Rng {
    fn pick(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// The base migration: tables with rows' worth of structure, a view with table and column grants and an
/// `INSTEAD OF` trigger, a `SECURITY DEFINER` function with its `PUBLIC` execute revoked and a `SET`,
/// a trigger on a table, row security, an enum, an identity and comments. On real Postgres `{role}`
/// owns some of them: a weak role whose rights a function may run with.
const BASE: &str = "CREATE TABLE t (id int PRIMARY KEY, n int, k int, ts timestamp, price numeric(10,4));
CREATE TABLE u (x int);
CREATE SCHEMA s;
CREATE TABLE s.x (a int);
CREATE VIEW v AS SELECT id FROM public.t;
GRANT SELECT ON v TO PUBLIC;
GRANT SELECT (id) ON v TO PUBLIC;
GRANT SELECT (n) ON t TO PUBLIC;
CREATE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER SET search_path = public AS 'SELECT 1';
REVOKE ALL ON FUNCTION f() FROM PUBLIC;
CREATE FUNCTION trg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE TRIGGER tu BEFORE INSERT ON u FOR EACH ROW EXECUTE FUNCTION trg();
CREATE TRIGGER xv INSTEAD OF INSERT ON v FOR EACH ROW EXECUTE FUNCTION trg();
CREATE TYPE mood AS ENUM ('a', 'b');
CREATE TABLE e (m mood);
ALTER TABLE e ENABLE ROW LEVEL SECURITY;
CREATE TABLE i (id int GENERATED ALWAYS AS IDENTITY, v int);
ALTER TABLE u SET (fillfactor = 80);
COMMENT ON TABLE u IS 'u';
COMMENT ON COLUMN t.n IS 'n';
COMMENT ON FUNCTION f() IS 'f';
COMMENT ON VIEW v IS 'v';
CREATE VIEW vc AS SELECT id FROM public.t;
COMMENT ON COLUMN vc.id IS 'vc';
CREATE TABLE log (n int);
CREATE FUNCTION w(int) RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO public.log VALUES ($1); RETURN $1; END';
CREATE FUNCTION iw(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT public.w($1)';
CREATE FUNCTION w2(int, int) RETURNS int LANGUAGE sql AS 'SELECT public.w($1 + $2)';
CREATE DOMAIN dw AS int;
CREATE DOMAIN dd AS int DEFAULT public.w(1);
CREATE TABLE d (x dw);
CREATE INDEX ib ON u (public.iw(x));";

/// Made in the live database after the first migration, outside any migration (a first apply refuses a
/// database that is not empty): what `IF NOT EXISTS` and
/// `OR REPLACE` of the generated migration would adopt, and a down would drop or replace.
const PRE: &str = "CREATE SCHEMA pre;
CREATE SEQUENCE seq500;
SELECT setval('seq500', 500);
CREATE FUNCTION pf() RETURNS int LANGUAGE sql AS 'SELECT 1';
REVOKE ALL ON FUNCTION pf() FROM PUBLIC;
CREATE TABLE ptab (a int);
GRANT SELECT ON ptab TO PUBLIC;
INSERT INTO ptab VALUES (1);
CREATE VIEW pv AS SELECT a FROM public.ptab;
GRANT SELECT ON pv TO PUBLIC;
CREATE INDEX pidx ON ptab (a);";

/// What only real Postgres has: a range type, and roles that own things.
const PG_BASE: &str = "CREATE TYPE r AS RANGE (subtype = int);
CREATE OPERATOR public.=== (LEFTARG = int, RIGHTARG = int, FUNCTION = public.w2);
DO $$ BEGIN CREATE ROLE {role}; EXCEPTION WHEN duplicate_object THEN NULL; END $$;
GRANT ALL ON SCHEMA public TO {role};
ALTER FUNCTION f() OWNER TO {role};
GRANT SELECT ON t TO {role};
ALTER VIEW v OWNER TO {role};
ALTER TABLE e OWNER TO {role};
CREATE VIEW vr AS SELECT id FROM public.t;
CREATE RULE vr_nodelete AS ON DELETE TO vr DO INSTEAD NOTHING;
ALTER VIEW vr ALTER COLUMN id SET DEFAULT 7;
CREATE TYPE ct AS (a int, b text);
GRANT USAGE ON TYPE ct TO PUBLIC;";

const POOL: &[&str] = &[
    "ALTER TABLE t ALTER COLUMN ts TYPE date",
    "ALTER TABLE t ALTER COLUMN ts TYPE timestamp",
    "ALTER TABLE t ALTER ts TYPE date; ALTER TABLE \"t\" ALTER \"ts\" TYPE timestamp",
    "ALTER TABLE \"t\" ALTER COLUMN \"price\" TYPE numeric(10,2)",
    "ALTER TABLE T ALTER COLUMN PRICE TYPE numeric(10,4)",
    "ALTER TABLE t ALTER COLUMN price TYPE numeric(10,2)",
    "ALTER TABLE t ALTER COLUMN price TYPE numeric(10,4)",
    "ALTER TABLE t ALTER COLUMN n TYPE bigint",
    "ALTER TABLE t ALTER COLUMN n TYPE smallint",
    "ALTER TABLE t ADD COLUMN c int DEFAULT 1",
    "ALTER TABLE t DROP COLUMN price",
    "ALTER TABLE t DROP COLUMN ts",
    "ALTER TABLE t RENAME COLUMN n TO m",
    "ALTER TABLE t RENAME COLUMN m TO n",
    "ALTER TABLE t RENAME TO t2",
    "ALTER TABLE t2 RENAME TO t",
    "ALTER TABLE \"t\" RENAME TO \"t2\"",
    "ALTER TABLE t RENAME TO tmp; ALTER TABLE u RENAME TO t; ALTER TABLE tmp RENAME TO u",
    "ALTER TABLE t RENAME COLUMN n TO tmp; ALTER TABLE t RENAME COLUMN k TO n; ALTER TABLE t RENAME COLUMN tmp TO k",
    "ALTER TYPE mood RENAME VALUE 'a' TO 'tmp'; ALTER TYPE mood RENAME VALUE 'b' TO 'a'; ALTER TYPE mood RENAME VALUE 'tmp' TO 'b'",
    "ALTER TYPE mood RENAME VALUE 'a' TO 'z'",
    "ALTER TYPE mood ADD VALUE 'c'",
    "ALTER TABLE i ALTER COLUMN id DROP IDENTITY",
    "ALTER TABLE i ALTER COLUMN id DROP IDENTITY; ALTER TABLE i ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY",
    "ALTER TABLE i ALTER COLUMN id SET GENERATED ALWAYS RESTART WITH 100",
    "ALTER TABLE i ALTER COLUMN id SET CACHE 1 RESTART WITH 100",
    "ALTER TABLE i ALTER COLUMN id SET GENERATED BY DEFAULT",
    "INSERT INTO i (v) VALUES (3)",
    "DROP VIEW v; CREATE VIEW v AS SELECT id, n FROM public.t",
    "CREATE OR REPLACE VIEW v AS SELECT id, n FROM public.t",
    "GRANT SELECT (id) ON v TO PUBLIC",
    "REVOKE SELECT (id) ON v FROM PUBLIC",
    "DROP FUNCTION f(); CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 2'",
    "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 3'",
    "DROP SCHEMA s CASCADE",
    "DROP TABLE s.x",
    "DROP TABLE u",
    "DROP TABLE e",
    "CREATE TABLE w (y int)",
    "CREATE TABLE w AS SELECT id FROM t",
    "UPDATE t SET n = n + 1",
    "DELETE FROM u",
    "INSERT INTO u VALUES (9)",
    "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
    "ALTER TABLE t ALTER COLUMN n SET STATISTICS 100",
    "DROP TYPE r",
    "GRANT SELECT ON u TO PUBLIC",
    "REVOKE ALL ON v FROM PUBLIC",
    "CREATE INDEX t_n ON t (n)",
    "ALTER TABLE u ADD COLUMN z text",
    "ALTER TABLE u RENAME COLUMN x TO y",
    "COMMENT ON TABLE t IS 'c'",
    "CREATE SEQUENCE q",
    "ALTER DOMAIN dw ADD CONSTRAINT dwc CHECK (public.iw(VALUE) >= 0)",
    "ALTER DOMAIN dw ADD CONSTRAINT dwn CHECK (VALUE > -5) NOT VALID; ALTER DOMAIN dw VALIDATE CONSTRAINT dwn",
    "CREATE INDEX ie ON u (public.iw(x))",
    "CREATE INDEX ip ON u (x) WHERE public.iw(x) > 0",
    "CREATE INDEX iq ON u (x)",
    "ALTER TABLE u ADD CONSTRAINT uck CHECK (public.iw(x) >= 0)",
    "ALTER TABLE u ADD CONSTRAINT ukey UNIQUE (x)",
    "ALTER TABLE u ADD COLUMN y int DEFAULT public.w(1)",
    "ALTER TABLE u ADD COLUMN y int DEFAULT (1 OPERATOR(public.===) 1)",
    "ALTER TABLE u ADD COLUMN y dd",
    "ALTER TABLE u ADD COLUMN y dw",
    "ALTER TABLE u ADD COLUMN y int DEFAULT 7",
    "ALTER TABLE u ADD COLUMN y int GENERATED ALWAYS AS (public.iw(x)) STORED",
    "ALTER TABLE d ADD COLUMN z int DEFAULT 1 + public.w(1)",
    "ALTER TABLE e ADD COLUMN q int NOT NULL DEFAULT 3",
    "REINDEX TABLE u",
    "ANALYZE u",
    "ALTER TABLE u SET UNLOGGED",
    "DROP VIEW vc; CREATE VIEW vc AS SELECT id FROM public.t",
    "CREATE OR REPLACE VIEW vc AS SELECT id, n FROM public.t",
    "COMMENT ON COLUMN vc.id IS 'other'",
    "CREATE SCHEMA IF NOT EXISTS pre",
    "CREATE SEQUENCE IF NOT EXISTS seq500",
    "CREATE OR REPLACE FUNCTION pf() RETURNS int LANGUAGE sql AS 'SELECT 1'",
    "CREATE TABLE IF NOT EXISTS ptab (a int)",
    "CREATE OR REPLACE VIEW pv AS SELECT a FROM public.ptab",
    "CREATE INDEX IF NOT EXISTS pidx ON ptab (a)",
    "ALTER TABLE ptab ADD COLUMN IF NOT EXISTS a int",
    "ALTER TABLE t ADD CONSTRAINT pos CHECK (n > 0)",
    "DO $$ BEGIN DELETE FROM u; END $$",
    "CREATE MATERIALIZED VIEW mv AS SELECT id FROM t",
    "CREATE MATERIALIZED VIEW mv AS SELECT id FROM t WITH NO DATA",
    "DROP VIEW v",
    "DROP FUNCTION f()",
    "DROP FUNCTION f(); CREATE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 4'",
    "ALTER FUNCTION f() SET search_path = s",
    "ALTER FUNCTION f() RESET search_path",
    "ALTER FUNCTION f() SECURITY INVOKER",
    "ALTER VIEW v SET (security_barrier = true)",
    "ALTER TABLE u SET (fillfactor = 70)",
    "ALTER TABLE u RESET (fillfactor)",
    "COMMENT ON COLUMN u.x IS 'c'",
    "COMMENT ON FUNCTION f() IS 'g'",
    "COMMENT ON VIEW v IS 'w'",
    "COMMENT ON COLUMN v.id IS 'c'",
    "DROP TABLE t",
    "GRANT SELECT (k) ON t TO PUBLIC",
    "REVOKE SELECT (n) ON t FROM PUBLIC",
    "ALTER TABLE u DISABLE TRIGGER tu",
    "DROP TRIGGER tu ON u",
    "DROP TRIGGER xv ON v",
    "CREATE OR REPLACE VIEW v AS SELECT id, n, k FROM public.t",
    "DROP VIEW v; CREATE VIEW v AS SELECT id FROM public.t",
    "ALTER TABLE e DISABLE ROW LEVEL SECURITY",
    "DROP SEQUENCE q",
    "CREATE TABLE z (a int GENERATED ALWAYS AS IDENTITY); ALTER TABLE z ALTER COLUMN a RESTART WITH 5",
];

/// Everything the database holds that a down must give back, as text: the model, every row of every
/// table, view and materialized view, each sequence's `last_value` and `is_called`, the owner,
/// privileges (columns' too), reloptions and comment of each relation, the owner, privileges,
/// `SECURITY DEFINER`, `SET` options and comment of each routine, schemas, types, constraints,
/// policies, row security and the triggers that are not internal.
fn snapshot(env: &Env) -> String {
    let mut conn = env.db.connect();
    let user = "NOT IN ('pg_catalog', 'information_schema', 'pg_toast', 'pgmig')";
    let facts = [
        format!(
            "SELECT 'class ' || c.oid::regclass::text || ' ' || c.relkind::text || ' owner=' || pg_get_userbyid(c.relowner) || ' acl=' || coalesce(c.relacl::text, '-')
                 || ' rls=' || c.relrowsecurity::text || c.relforcerowsecurity::text || ' options=' || coalesce(c.reloptions::text, '-')
                 || ' comment=' || coalesce(obj_description(c.oid, 'pg_class'), '-')
             FROM pg_class c WHERE c.relkind IN ('r', 'v', 'm', 'S', 'p', 'i') AND c.relnamespace::regnamespace::text {user}"
        ),
        format!(
            "SELECT 'column ' || a.attrelid::regclass::text || '.' || a.attname || ' acl=' || coalesce(a.attacl::text, '-')
                 || ' comment=' || coalesce(col_description(a.attrelid, a.attnum), '-')
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid
             WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r', 'v', 'm', 'p') AND c.relnamespace::regnamespace::text {user}"
        ),
        format!(
            "SELECT 'routine ' || p.oid::regprocedure::text || ' owner=' || pg_get_userbyid(p.proowner) || ' acl=' || coalesce(p.proacl::text, '-')
                 || ' secdef=' || p.prosecdef::text || ' config=' || coalesce(p.proconfig::text, '-') || ' comment=' || coalesce(obj_description(p.oid, 'pg_proc'), '-')
             FROM pg_proc p WHERE p.pronamespace::regnamespace::text {user}"
        ),
        format!(
            "SELECT 'schema ' || nspname || ' owner=' || pg_get_userbyid(nspowner) || ' acl=' || coalesce(nspacl::text, '-')
                 || ' comment=' || coalesce(obj_description(oid, 'pg_namespace'), '-')
             FROM pg_namespace WHERE nspname {user} AND nspname NOT LIKE 'pg_%'"
        ),
        format!(
            "SELECT 'type ' || t.oid::regtype::text || ' ' || t.typtype::text || ' owner=' || pg_get_userbyid(t.typowner) || ' acl=' || coalesce(t.typacl::text, '-')
                 || ' comment=' || coalesce(obj_description(t.oid, 'pg_type'), '-')
             FROM pg_type t WHERE t.typtype IN ('e', 'd', 'r') AND t.typnamespace::regnamespace::text {user}"
        ),
        "SELECT 'enum ' || t.typname || ' ' || string_agg(l.enumlabel, ',' ORDER BY l.enumsortorder) FROM pg_enum l JOIN pg_type t ON t.oid = l.enumtypid GROUP BY t.typname"
            .to_owned(),
        format!(
            "SELECT 'constraint ' || conrelid::regclass::text || ' ' || conname || ' ' || pg_get_constraintdef(oid) || ' comment=' || coalesce(obj_description(oid, 'pg_constraint'), '-')
             FROM pg_constraint WHERE connamespace::regnamespace::text {user} AND conrelid <> 0"
        ),
        "SELECT 'policy ' || polrelid::regclass::text || ' ' || polname FROM pg_policy".to_owned(),
        "SELECT 'trigger ' || tgrelid::regclass::text || ' ' || pg_get_triggerdef(oid) || ' enabled=' || tgenabled::text FROM pg_trigger WHERE NOT tgisinternal".to_owned(),
    ];
    let mut lines = Vec::new();
    for sql in facts {
        for row in conn.query(&sql).unwrap_or_else(|e| panic!("{e}: {sql}")) {
            lines.push(row[0].clone().unwrap_or_default());
        }
    }
    lines.sort();
    let mut out = format!("{:?}\n{}\n", env.schema(), lines.join("\n"));
    let relations = conn
        .query(&format!(
            "SELECT c.oid::regclass::text, c.relkind::text, c.relispopulated::text FROM pg_class c WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S') AND c.relnamespace::regnamespace::text {user} ORDER BY 1"
        ))
        .expect("relations");
    for r in relations {
        let (name, kind) = (r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default());
        if kind == "m" && r[2].as_deref() != Some("true") {
            out.push_str(&format!("{name}: not populated\n"));
            continue;
        }
        let sql = if kind == "S" {
            format!("SELECT last_value::text || ' ' || is_called::text FROM {name}")
        } else {
            format!("SELECT x::text FROM {name} x ORDER BY 1")
        };
        match conn.query(&sql) {
            Ok(rows) => {
                for row in rows {
                    out.push_str(&format!("{name}: {}\n", row[0].clone().unwrap_or_default()));
                }
            }
            // A view that cannot be read (pgmem keeps one over a column that is gone, and says a materialized view
            // is populated when it is not) is the same
            // before and after, or it differs.
            Err(e) if kind == "v" || kind == "m" => out.push_str(&format!("{name}: unreadable: {e}\n")),
            Err(e) => panic!("{e}: {sql}"),
        }
    }
    out
}

/// Fails with the lines of `a` and `b` that are not in the other, not with both snapshots.
fn same(a: &str, b: &str, context: &str) {
    if a == b {
        return;
    }
    let (a_lines, b_lines): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let only =
        |x: &[&str], y: &[&str]| x.iter().filter(|l| !y.contains(l)).map(|l| l.chars().take(300).collect::<String>()).collect::<Vec<_>>();
    panic!("{context}\n  only after: {:#?}\n  only before: {:#?}", only(&a_lines, &b_lines), only(&b_lines, &a_lines));
}

/// Done when: for a generated migration, a down either refuses, or gives back everything `snapshot`
/// holds, exactly as it was before the migration, and applying the migration again gives the schema
/// the first apply gave; and a refused or failed one changes nothing. Case `i` runs in shard
/// `i % DOWN_SHARDS`, so nextest runs the shards side by side.
fn run_down_shard(shard: usize) {
    let (cases, wanted) = if postgres_dsn().is_some() { (160, 40) } else { (24, 4) };
    // More cases, or another seed, to look further: `PGMIG_DOWN_CASES=600 PGMIG_DOWN_SEED=7`.
    let env_number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let cases = env_number("PGMIG_DOWN_CASES").map_or(cases, |n| n as usize);
    let seed = env_number("PGMIG_DOWN_SEED").unwrap_or(0);
    // A role of the shard's own: under `cargo test` the shards share a process, and each drops its role at the end.
    let role = format!("pgmig_weak_{}_{shard}", std::process::id());
    let base = if postgres_dsn().is_some() { format!("{BASE}\n{}", PG_BASE.replace("{role}", &role)) } else { BASE.to_owned() };
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
    let (mut ran, mut refused) = (0, 0);
    // Every case starts from a copy of this one.
    let start = Env::new(&[&base], true);
    start.batch(PRE);
    start.batch("INSERT INTO t VALUES (1, 5, 6, '2024-05-06 07:08:09', 1.2345), (2, NULL, NULL, NULL, NULL); INSERT INTO u VALUES (1); INSERT INTO e VALUES ('a'), ('b'); INSERT INTO i (v) VALUES (1), (2)");
    let before = snapshot(&start);
    for case in 0..cases {
        // Every shard draws every case, so that a case is the same whatever the number of shards.
        let steps: Vec<&str> = (0..1 + rng.pick(4))
            .map(|_| POOL[rng.pick(POOL.len())])
            .filter(|s| postgres_dsn().is_some() || !(*s == "DROP TYPE r" || s.contains("OPERATOR(")))
            .collect();
        if case % DOWN_SHARDS != shard {
            continue;
        }
        let file2 = steps.iter().map(|s| format!("{s};")).collect::<Vec<_>>().join("\n");
        let env = start.copy(&[&base]);
        env.m.write("2_m2.sql", &file2);
        if migrate_apply(&env.db.conninfo, env.m.path(), &ApplyOptions::default()).is_err() {
            continue; // an impossible sequence (a column dropped and then used, ...)
        }
        let (after_up, schema_after_up) = (snapshot(&env), env.schema());
        ran += 1;
        match env.one() {
            Ok(report) => {
                assert!(report.applied, "case {case} {steps:?}");
                same(&snapshot(&env), &before, &format!("case {case} {steps:?}: the down ran and did not give back what was before"));
                env.up();
                assert_eq!(env.schema(), schema_after_up, "case {case} {steps:?}: the next apply gave another schema");
            }
            Err(e) => {
                refused += 1;
                same(
                    &snapshot(&env),
                    &after_up,
                    &format!("case {case} {steps:?}: the down was refused or failed ({e}) and changed something"),
                );
            }
        }
    }
    drop(start); // it has objects of the role
    if postgres_dsn().is_some()
        && let Ok(mut admin) = Conn::connect(&postgres_dsn().unwrap_or_default())
    {
        let _ = admin.batch(&format!("DROP ROLE IF EXISTS {role}"));
    }
    assert!(ran >= wanted / DOWN_SHARDS, "only {ran} of the shard's {} generated migrations applied", cases / DOWN_SHARDS);
    assert!(refused > 0, "no generated migration was refused: the generator is not reaching what a down cannot undo");
}

const DOWN_SHARDS: usize = 4;

macro_rules! down_shards {
    ($($name:ident = $n:expr),* $(,)?) => {
        $(#[test] fn $name() { run_down_shard($n); })*
        /// Fails if `DOWN_SHARDS` and the tests above disagree: a shard without a test would skip its cases.
        #[test]
        fn every_down_shard_has_a_test() {
            assert_eq!([$($n),*], std::array::from_fn::<usize, DOWN_SHARDS, _>(|i| i));
        }
    };
}

down_shards!(
    a_down_either_refuses_or_gives_back_what_was_before_0 = 0,
    a_down_either_refuses_or_gives_back_what_was_before_1 = 1,
    a_down_either_refuses_or_gives_back_what_was_before_2 = 2,
    a_down_either_refuses_or_gives_back_what_was_before_3 = 3,
);

/// What the undone files did to a view that the plan cannot see: they drop it and make it again with the
/// same definition (an empty plan), and the new one has no grants, no owner of the old one and no trigger.
#[test]
fn a_view_made_again_by_the_undone_files_with_the_same_definition_is_not_restored_unsaid() {
    let base = format!("{VIEW_WITH_TRIGGER} GRANT SELECT (a) ON v TO PUBLIC;");
    for change in [
        "DROP VIEW v; CREATE VIEW v AS SELECT a FROM public.t;",
        "CREATE OR REPLACE VIEW v AS SELECT a, b FROM public.t; DROP VIEW v; CREATE VIEW v AS SELECT a FROM public.t;",
        "CREATE OR REPLACE VIEW v AS SELECT a, b FROM public.t;",
    ] {
        let env = Env::new(&[&base, change], true);
        let err = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect_err("refused");
        let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
        assert_eq!(blockers.iter().map(|b| b.kind).collect::<Vec<_>>(), [BlockerKind::Unmodelled], "{change}");
        assert!(blockers[0].message.contains("relation public.v"), "{change}: {}", blockers[0].message);
        assert_eq!(env.versions(), ["1", "2"]);
    }
}

/// Real Postgres only (roles): a `SECURITY DEFINER` function and a view of a weak role come back, after
/// the undone files dropped them, owned by the role that runs the down.
#[test]
fn what_a_weak_role_owned_is_not_made_again_unsaid() {
    if postgres_dsn().is_none() {
        return;
    }
    let role = format!("pgmig_weak_named_{}", std::process::id());
    let base = format!(
        "DO $$ BEGIN CREATE ROLE {role}; EXCEPTION WHEN duplicate_object THEN NULL; END $$;
         GRANT ALL ON SCHEMA public TO {role};
         CREATE TABLE t (a int); GRANT SELECT ON t TO {role};
         CREATE FUNCTION f() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 1'; ALTER FUNCTION f() OWNER TO {role};
         CREATE VIEW v AS SELECT a FROM public.t; ALTER VIEW v OWNER TO {role};"
    );
    for (change, needle) in [("DROP FUNCTION f();", "routine public.f()"), ("DROP VIEW v;", "relation public.v")] {
        let env = Env::new(&[&base, change], true);
        let err = env.one().expect_err("refused");
        let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
        assert_eq!(blockers.iter().map(|b| b.kind).collect::<Vec<_>>(), [BlockerKind::Unmodelled], "{change}");
        assert!(
            blockers[0].message.contains(needle) && blockers[0].message.contains(&format!("owner={role}")),
            "{change}: {}",
            blockers[0].message
        );
        assert_eq!(env.versions(), ["1", "2"]);
    }
    if let Ok(mut admin) = Conn::connect(&postgres_dsn().unwrap_or_default()) {
        let _ = admin.batch(&format!("DROP ROLE IF EXISTS {role}"));
    }
}

const VIEW_WITH_TRIGGER: &str = "CREATE TABLE t (a int, b int); CREATE VIEW v AS SELECT a FROM public.t;
    CREATE FUNCTION trg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
    CREATE TRIGGER x INSTEAD OF INSERT ON v FOR EACH ROW EXECUTE FUNCTION trg();";

/// What a view or a table loses when the plan makes it again: its triggers and column grants.
#[test]
fn a_view_or_table_made_again_loses_no_trigger_or_grant_unsaid() {
    comes_back_with(VIEW_WITH_TRIGGER, "CREATE OR REPLACE VIEW v AS SELECT a, b FROM public.t;", "", "public.v", "triggers=CREATE TRIGGER");
    comes_back_with(VIEW_WITH_TRIGGER, "DROP VIEW v;", "", "public.v", "triggers=CREATE TRIGGER");
    comes_back_with("CREATE TABLE t (a int, b int); GRANT SELECT (a) ON t TO PUBLIC;", "DROP TABLE t;", "", "public.t", "columns=");
}

/// A materialized view runs its query when it is made, refreshed or made again, and the query may
/// delete rows: through a function, or through a view that calls one. Every such statement is marked,
/// with or without data.
#[test]
fn every_materialized_view_statement_is_unknown_effect() {
    let base = "CREATE TABLE a (id int); CREATE FUNCTION w() RETURNS int LANGUAGE plpgsql AS 'BEGIN DELETE FROM public.a; RETURN 1; END';
                CREATE VIEW vw AS SELECT w() AS x;";
    for change in [
        "CREATE MATERIALIZED VIEW m AS SELECT \"w\"() AS x;",
        "CREATE MATERIALIZED VIEW m AS SELECT x FROM public.vw;",
        "CREATE MATERIALIZED VIEW m AS SELECT x FROM public.vw WITH NO DATA;",
        "CREATE MATERIALIZED VIEW m AS SELECT 1 AS x;",
    ] {
        refused("unknown_effect", base, change);
    }
    let kept = format!("{base} CREATE MATERIALIZED VIEW m AS SELECT x FROM public.vw WITH NO DATA;");
    refused("unknown_effect", &kept, "REFRESH MATERIALIZED VIEW m;");
    refused("unknown_effect", &kept, "DROP MATERIALIZED VIEW m;");
}

/// A writer: `w` inserts into `log`, `iw` is an `IMMUTABLE` wrapper of it, `dd` is a domain whose default
/// writes, `===` an operator whose function writes. Each is reachable from a check, a default, an index
/// or a domain; the migrations being undone must not run any of them without the flag.
const WRITERS: &str = "CREATE TABLE a (x int); CREATE TABLE log (n int);
    CREATE FUNCTION w(int) RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO public.log VALUES ($1); RETURN $1; END';
    CREATE FUNCTION iw(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT public.w($1)';
    CREATE FUNCTION w2(int, int) RETURNS int LANGUAGE sql AS 'SELECT public.w($1 + $2)';
    CREATE DOMAIN dw AS int; CREATE DOMAIN dd AS int DEFAULT public.w(1); CREATE TABLE d (x dw);
    CREATE INDEX ib ON a (public.iw(x));";

fn log_rows(env: &Env) -> String {
    env.db.connect().query("SELECT count(*) FROM log").expect("count")[0][0].clone().unwrap_or_default()
}

/// A statement that would run a writer over the rows that are there is `unknown_effect`: the down is
/// refused, and nothing was written by it.
fn runs_user_code(change: &str) {
    // pgmem has no `CREATE OPERATOR`.
    if change.contains("OPERATOR(") && postgres_dsn().is_none() {
        return;
    }
    let writers = format!("{WRITERS} CREATE OPERATOR public.=== (LEFTARG = int, RIGHTARG = int, FUNCTION = public.w2);");
    let writers = if postgres_dsn().is_some() { writers } else { WRITERS.to_owned() };
    let env = Env::new(&[&writers], true);
    env.batch("INSERT INTO a VALUES (1), (2)");
    env.m.write("2_m2.sql", change);
    // The writes the up made are not the down's: count from here.
    env.up();
    let (rows, versions) = (log_rows(&env), env.versions());
    let err = env.one().expect_err("refused");
    assert!(blocked(err).contains(&BlockerKind::Irreversible), "{change}");
    assert_eq!((log_rows(&env), env.versions()), (rows, versions), "{change}: a refused down writes nothing");
}

#[test]
fn a_statement_that_runs_user_code_is_marked() {
    for change in [
        "ALTER DOMAIN dw ADD CONSTRAINT c CHECK (public.iw(VALUE) >= 0);",
        "ALTER DOMAIN dw ADD CONSTRAINT c CHECK (VALUE > -5) NOT VALID; ALTER DOMAIN dw VALIDATE CONSTRAINT c;",
        "CREATE INDEX ie ON a (public.iw(x));",
        "CREATE INDEX ip ON a (x) WHERE public.iw(x) > 0;",
        "ALTER TABLE a ADD CONSTRAINT ck CHECK (public.iw(x) >= 0);",
        "ALTER TABLE a ADD COLUMN y int DEFAULT public.w(1);",
        "ALTER TABLE a ADD COLUMN y int DEFAULT (1 OPERATOR(public.===) 1);",
        "ALTER TABLE a ADD COLUMN y int DEFAULT 1 + public.w(1);",
        "ALTER TABLE a ADD COLUMN y dd;",
        "ALTER TABLE a ADD COLUMN y int GENERATED ALWAYS AS (public.iw(x)) STORED;",
        "REINDEX TABLE a;",
        "ANALYZE a;",
        "ALTER TABLE a SET UNLOGGED;",
    ] {
        runs_user_code(change);
    }
}

/// The plan itself may run user code (an index over an expression made again): marked too.
#[test]
fn a_plan_that_makes_an_expression_index_again_is_marked() {
    let env = Env::new(&["CREATE TABLE a (x int); CREATE INDEX ib ON a (abs(x));", "DROP INDEX ib;"], true);
    let err = env.one().expect_err("refused");
    assert!(blocked(err).contains(&BlockerKind::Irreversible));
    assert_eq!(env.versions(), ["1", "2"]);
}

/// `IF NOT EXISTS` and `OR REPLACE` adopt what was there before the migration; the down would drop or
/// replace it: refused, and the object is as it was.
#[test]
fn what_if_not_exists_and_or_replace_adopt_is_not_dropped() {
    const PRE: &str = "CREATE SCHEMA pre; CREATE SEQUENCE seq500; SELECT setval('seq500', 500);
        CREATE FUNCTION pf() RETURNS int LANGUAGE sql AS 'SELECT 1'; REVOKE ALL ON FUNCTION pf() FROM PUBLIC;
        CREATE TABLE ptab (a int); GRANT SELECT ON ptab TO PUBLIC; INSERT INTO ptab VALUES (1);
        CREATE VIEW pv AS SELECT a FROM public.ptab; GRANT SELECT ON pv TO PUBLIC;
        CREATE INDEX pidx ON ptab (a);";
    for change in [
        "CREATE SCHEMA IF NOT EXISTS pre;",
        "CREATE SEQUENCE IF NOT EXISTS seq500;",
        "CREATE OR REPLACE FUNCTION pf() RETURNS int LANGUAGE sql AS 'SELECT 1';",
        "CREATE TABLE IF NOT EXISTS ptab (a int);",
        "CREATE OR REPLACE VIEW pv AS SELECT a FROM public.ptab;",
        "CREATE INDEX IF NOT EXISTS pidx ON ptab (a);",
        "ALTER TABLE ptab ADD COLUMN IF NOT EXISTS a int;",
    ] {
        let env = Env::new(&["CREATE TABLE t (id int);"], true);
        env.batch(PRE);
        env.m.write("2_m2.sql", change);
        env.up();
        let before = snapshot(&env);
        // Refused: or the replay of the files cannot run without the object that was there before.
        match env.one().expect_err("refused") {
            Error::DownBlocked { blockers } => assert!(blockers.iter().any(|b| b.kind == BlockerKind::Irreversible), "{change}"),
            other => assert!(change.contains("ptab") || change.contains("pv"), "{change}: {other}"),
        }
        same(&snapshot(&env), &before, change);
        assert_eq!(env.versions(), ["1", "2"], "{change}");
    }
}

/// The comment on a view's column is lost when the view is dropped and made again with the same
/// definition (an empty plan), and said.
#[test]
fn a_comment_on_a_views_column_is_not_lost_unsaid() {
    let base = "CREATE TABLE t (a int, b int); CREATE VIEW v AS SELECT a FROM public.t; COMMENT ON COLUMN v.a IS 'the a';";
    for change in ["DROP VIEW v; CREATE VIEW v AS SELECT a FROM public.t;", "DROP VIEW v;"] {
        let env = Env::new(&[base, change], true);
        let err = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect_err("refused");
        let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
        assert_eq!(blockers.iter().map(|b| b.kind).collect::<Vec<_>>(), [BlockerKind::Unmodelled], "{change}");
        assert!(
            blockers[0].message.contains("relation public.v") && blockers[0].message.contains("comments=a=the a"),
            "{change}: {}",
            blockers[0].message
        );
    }
}

/// Real Postgres only (pgmem has no `CREATE RULE`): a view's rules and column defaults are not in the
/// model, so a view dropped, or dropped and made again, comes back without them, said; so does the
/// privilege on a composite type.
#[test]
fn a_views_rules_defaults_and_a_composite_types_grants_are_not_lost_unsaid() {
    if postgres_dsn().is_none() {
        return;
    }
    let cases = [
        (
            "CREATE TABLE t (a int); CREATE VIEW v AS SELECT a FROM public.t; CREATE RULE nodelete AS ON DELETE TO v DO INSTEAD NOTHING;",
            "DROP VIEW v;",
            "rules=CREATE RULE nodelete",
        ),
        (
            "CREATE TABLE t (a int); CREATE VIEW v AS SELECT a FROM public.t; CREATE RULE nodelete AS ON DELETE TO v DO INSTEAD NOTHING;",
            "DROP VIEW v; CREATE VIEW v AS SELECT a FROM public.t;",
            "rules=CREATE RULE nodelete",
        ),
        (
            "CREATE TABLE t (a int); CREATE VIEW v AS SELECT a FROM public.t; ALTER VIEW v ALTER COLUMN a SET DEFAULT 5;",
            "DROP VIEW v;",
            "defaults=a=5",
        ),
        ("CREATE TYPE ct AS (a int); GRANT USAGE ON TYPE ct TO PUBLIC;", "DROP TYPE ct;", "type public.ct"),
    ];
    for (base, change, wanted) in cases {
        let env = Env::new(&[base, change], true);
        let err = env.down(DownTarget::Steps(1), |d| d.allow_irreversible = true).expect_err("refused");
        let Error::DownBlocked { blockers } = err else { panic!("expected a refusal") };
        assert!(blockers.iter().any(|b| b.kind == BlockerKind::Unmodelled && b.message.contains(wanted)), "{change}: {blockers:?}");
    }
}
