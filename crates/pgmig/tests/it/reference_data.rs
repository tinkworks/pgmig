//! `-- pgmig:data`: declared rows in `schema apply`, saved plans, `migrate diff`, `drift check` and
//! `schema validate`. What each mode plans is the diff corpus's (`corpus/data`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::api::{self, PlanApplyRequest};
use pgmig::{
    ApplyOptions, ChangeKind, Conn, Error, Expected, Filter, Options, ShadowSpec, Source, apply, apply_saved, drift_check, migrate_apply,
    migrate_diff_with, schema_diff, schema_diff_conn, schema_plan_apply, schema_plan_saved, schema_validate, schema_verify,
};

use crate::support::{TestDb, postgres_dsn};

/// A temporary directory, removed on drop.
struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Tmp {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig-data-it-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Tmp(path)
    }

    fn sql(&self, name: &str, sql: &str) -> Source {
        let path = self.0.join(name);
        std::fs::write(&path, sql).expect("write sql");
        Source::Sql(path)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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

const TABLES: &str = "CREATE TABLE regions (code text PRIMARY KEY, name text);
CREATE TABLE cities (id int PRIMARY KEY, region text REFERENCES regions (code));
";

fn names(conn: &mut Conn) -> String {
    let rows = conn.query("SELECT code || '=' || name FROM regions ORDER BY code").expect("query");
    rows.into_iter().map(|r| r[0].clone().expect("value")).collect::<Vec<_>>().join(",")
}

#[test]
fn apply_syncs_the_rows_and_then_has_nothing_to_do() {
    let (shadow, _keep) = shadow();
    let (tmp, db, opts) = (Tmp::new(), TestDb::new(), Options::default());
    let mut conn = db.connect();
    conn.batch(TABLES).expect("tables");
    conn.batch("INSERT INTO regions VALUES ('a', 'A'), ('b', 'old'), ('c', 'C'); INSERT INTO cities VALUES (1, 'a')").expect("rows");
    // City 2 needs region a, which exists only in the target: `--verify`'s copy has no rows.
    let to = tmp.sql(
        "to.sql",
        &format!(
            "-- pgmig:data sync public.regions\n-- pgmig:data upsert public.cities\n{TABLES}\
             INSERT INTO regions VALUES ('a', 'A'), ('b', 'B'), ('d', 'D'); INSERT INTO cities VALUES (2, 'a');"
        ),
    );
    let request =
        PlanApplyRequest { target: db.conninfo.clone(), desired: to.clone(), shadow: shadow.clone(), options: opts.clone(), verify: true };
    let planned = api::schema_plan_apply(&request).expect("plan with verify");
    let kinds: Vec<ChangeKind> = planned.changes.iter().map(pgmig::Change::kind).collect();
    assert_eq!(kinds, [ChangeKind::InsertRows, ChangeKind::UpdateRow, ChangeKind::InsertRows, ChangeKind::DeleteRows]);
    assert_eq!(names(&mut conn), "a=A,b=old,c=C", "planning changes nothing");

    let saved = schema_plan_saved(&db.conninfo, &to, &shadow, &opts, true).expect("save");
    assert_eq!(saved.plan, planned.plan);
    schema_verify(&db.conninfo, &to, &saved.plan, &shadow, &opts).expect("verify");
    apply_saved(&db.conninfo, &saved).expect("apply");
    assert_eq!(names(&mut conn), "a=A,b=B,d=D");
    let left = schema_plan_apply(&db.conninfo, &to, &shadow, &opts).expect("plan again");
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn rows_without_a_directive_are_not_looked_at() {
    let (shadow, _keep) = shadow();
    let tmp = Tmp::new();
    let from = tmp.sql("from.sql", TABLES);
    let to = tmp.sql("to.sql", &format!("{TABLES}INSERT INTO regions VALUES ('a', 'A');"));
    assert!(schema_diff(&from, &to, &shadow, &Options::default()).expect("diff").is_empty());
}

#[test]
fn migrate_diff_writes_the_rows_once() {
    let (shadow, _keep) = shadow();
    let (tmp, db, opts) = (Tmp::new(), TestDb::new(), Options::default());
    let dir = tmp.0.join("migrations");
    let state = |rows: &str| tmp.sql("to.sql", &format!("-- pgmig:data sync public.regions\n{TABLES}INSERT INTO regions VALUES {rows};"));
    let diff = |name: &str, to: &Source| migrate_diff_with(&dir, name, to, &shadow, &opts, None, true).expect("migrate diff");

    let first = diff("init", &state("('a', 'A'), ('b', 'it''s; -- pgmig:commit')"));
    assert_eq!(first.written.len(), 1);
    let second = state("('a', 'A2'), ('c', 'C')");
    assert_eq!(
        diff("rows", &second).sql,
        "INSERT INTO public.regions (code, name) VALUES\n    ('c', 'C');\n\
         UPDATE public.regions SET name = 'A2' WHERE code = 'a';\n\
         DELETE FROM public.regions WHERE code = 'b';\n"
    );
    assert!(diff("none", &second).written.is_empty());
    migrate_apply(&db.conninfo, &dir, &ApplyOptions::default()).expect("apply");
    assert_eq!(names(&mut db.connect()), "a=A2,c=C");
}

#[test]
fn drift_check_against_files_includes_declared_rows() {
    let (shadow, _keep) = shadow();
    let (tmp, db, opts) = (Tmp::new(), TestDb::new(), Options::default());
    let to = tmp.sql("to.sql", &format!("-- pgmig:data upsert public.regions\n{TABLES}INSERT INTO regions VALUES ('a', 'A');"));
    apply(&db.conninfo, &schema_plan_apply(&db.conninfo, &to, &shadow, &opts).expect("plan")).expect("apply");
    let check = || drift_check(&db.conninfo, &Expected::Source(to.clone()), &shadow, &opts).expect("drift check");
    assert!(!check().drifted);
    db.connect().batch("INSERT INTO regions VALUES ('z', 'Z')").expect("a row upsert leaves alone");
    assert!(!check().drifted);
    db.connect().batch("UPDATE regions SET name = 'by hand' WHERE code = 'a'").expect("update");
    let found = check();
    assert!(found.drifted);
    assert_eq!(found.sql, "UPDATE public.regions SET name = 'A' WHERE code = 'a';\n");
}

#[test]
fn the_policy_and_the_filter_leave_rows_alone() {
    let (shadow, _keep) = shadow();
    let tmp = Tmp::new();
    let from = tmp.sql("from.sql", &format!("{TABLES}INSERT INTO regions VALUES ('a', 'A'), ('b', 'B');"));
    let to = tmp.sql("to.sql", &format!("-- pgmig:data sync public.regions\n{TABLES}INSERT INTO regions VALUES ('a', 'A2');"));
    let diff = |opts: &Options| schema_diff(&from, &to, &shadow, opts).expect("diff").to_sql();
    let skip = Options { skip: vec![ChangeKind::DeleteRows], ..Options::default() };
    assert_eq!(diff(&skip), "UPDATE public.regions SET name = 'A2' WHERE code = 'a';\n");
    let schema = Options { schema: Some("public".into()), skip: vec![ChangeKind::UpdateRow], ..Options::default() };
    assert_eq!(diff(&schema), "DELETE FROM regions WHERE code = 'b';\n");
    let filter = Filter::parse::<&str, _>(&[], &["public.regions"]).expect("filter");
    assert_eq!(diff(&Options { filter, ..Options::default() }), "");
    // A row with an enum value that is not added waits for it.
    let from = tmp.sql("enum_from.sql", "CREATE TYPE e AS ENUM ('a'); CREATE TABLE t (v e PRIMARY KEY);");
    let grown = tmp.sql(
        "enum_to.sql",
        "-- pgmig:data sync public.t\nCREATE TYPE e AS ENUM ('a', 'b'); CREATE TABLE t (v e PRIMARY KEY); INSERT INTO t VALUES ('b');",
    );
    let skip = Options { skip: vec![ChangeKind::AddEnumValue], ..Options::default() };
    assert_eq!(schema_diff(&from, &grown, &shadow, &skip).expect("diff").to_sql(), "");
    // Rows of a table that is not made are not inserted.
    let none = tmp.sql("none.sql", "");
    let skip = Options { skip: vec![ChangeKind::CreateTable], ..Options::default() };
    assert_eq!(schema_diff(&none, &to, &shadow, &skip).expect("diff").to_sql(), "");
}

/// A declared row in a partition that is dropped is inserted again, but only when the policy lets the partition go.
#[test]
fn a_row_leaves_with_its_partition_unless_the_drop_is_skipped() {
    let (shadow, _keep) = shadow();
    let (tmp, db, opts) = (Tmp::new(), TestDb::new(), Options::default());
    let from = "CREATE TABLE t (id int PRIMARY KEY) PARTITION BY RANGE (id);
CREATE TABLE t_rest PARTITION OF t DEFAULT;
CREATE TABLE \"T 1\" PARTITION OF t FOR VALUES FROM (0) TO (100);
INSERT INTO t VALUES (1), (500);";
    db.connect().batch(from).expect("load");
    let to = tmp.sql(
        "to.sql",
        "-- pgmig:data sync public.t
CREATE TABLE t (id int PRIMARY KEY) PARTITION BY RANGE (id);
CREATE TABLE t_rest PARTITION OF t DEFAULT;
INSERT INTO t VALUES (1), (500);",
    );
    let skip = Options { skip: vec![ChangeKind::DropTable], ..Options::default() };
    let drift = |opts: &Options| drift_check(&db.conninfo, &Expected::Source(to.clone()), &shadow, opts).expect("drift check").sql;
    assert_eq!(schema_diff(&Source::Database(db.conninfo.clone()), &to, &shadow, &skip).expect("diff").to_sql(), "");
    assert_eq!(drift(&skip), "");
    let sql = "DROP TABLE public.\"T 1\";\nINSERT INTO public.t (id) VALUES\n    ('1');\n";
    assert_eq!(drift(&opts), sql);
    let planned = schema_plan_apply(&db.conninfo, &to, &shadow, &opts).expect("plan");
    apply(&db.conninfo, &planned).expect("apply");
    assert_eq!(db.connect().query("SELECT id FROM t_rest ORDER BY id").expect("rows").len(), 2);
    assert!(schema_plan_apply(&db.conninfo, &to, &shadow, &opts).expect("plan again").is_empty());
}

#[test]
fn values_do_not_depend_on_the_session() {
    let (shadow, _keep) = shadow();
    let (tmp, db) = (Tmp::new(), TestDb::new());
    let sql = "CREATE TABLE t (id int PRIMARY KEY, at timestamptz, d date, b bytea);
        INSERT INTO t VALUES (1, '2026-01-02 03:04:05+00', '2026-02-01', '\\x00ff');";
    let to = tmp
        .sql("to.sql", &format!("SET datestyle = 'SQL, DMY';\n-- pgmig:data sync public.t\n{}", sql.replace("2026-02-01", "01/02/2026")));
    let mut conn = db.connect();
    conn.batch(sql).expect("load");
    conn.batch("SET timezone = 'Asia/Tokyo'; SET datestyle = 'German'; SET bytea_output = 'escape'").expect("settings");
    let plan = schema_diff_conn(&mut conn, &to, &shadow, &Options::default()).expect("diff");
    assert!(plan.is_empty(), "{plan:?}");
    let zone = conn.query("SELECT current_setting('timezone'), current_setting('bytea_output')").expect("settings");
    assert_eq!(zone, [[Some("Asia/Tokyo".to_owned()), Some("escape".to_owned())]], "the caller's settings stay");
}

#[test]
fn a_directive_that_cannot_work_is_an_error_at_its_line() {
    let (shadow, _keep) = shadow();
    let tmp = Tmp::new();
    let error = |sql: &str| {
        let e = schema_validate(&tmp.sql("to.sql", sql), &shadow).expect_err(sql);
        assert!(matches!(e, Error::Directive { .. }), "{sql}: {e:?}");
        e.to_string()
    };
    for (sql, want) in [
        ("CREATE TABLE t (id int PRIMARY KEY);\n-- pgmig:data replace public.t\n", "to.sql:2:1: pgmig:data: unknown mode `replace`"),
        ("-- pgmig:data sync public.nope\nCREATE TABLE t (id int PRIMARY KEY);", "the desired state has no table public.nope"),
        ("-- pgmig:data sync public.t\nCREATE TABLE t (id int);", "table public.t has no primary key"),
        ("-- pgmig:data sync public.t (x)\nCREATE TABLE t (id int PRIMARY KEY);", "table public.t has no column x"),
        ("-- pgmig:data sync public.t\nCREATE TABLE t (id int PRIMARY KEY, at timestamptz DEFAULT now());", "list the columns to sync"),
        // Listing columns does not leave out the key: each load would make new ids, and each apply new rows.
        (
            "-- pgmig:data sync public.t (code)\nCREATE TABLE t (id uuid PRIMARY KEY DEFAULT gen_random_uuid(), code text);\n\
             INSERT INTO t (code) VALUES ('a');",
            "key column id's default `gen_random_uuid()` may give another value each time the desired state is loaded, so its rows would \
             match no current row: name other columns that identify a row with `key (<column>, ...)`",
        ),
        (
            "-- pgmig:data upsert public.t key (code)\nCREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, code text);",
            "column id is GENERATED ALWAYS AS IDENTITY, so an UPDATE cannot set it",
        ),
        (
            "-- pgmig:data sync public.t (g)\nCREATE TABLE t (id int PRIMARY KEY, g int GENERATED ALWAYS AS (id * 2) STORED);",
            "column g is generated from other columns",
        ),
        (
            "-- pgmig:data sync public.t\n-- pgmig:data insert public.t\nCREATE TABLE t (id int PRIMARY KEY);",
            "to.sql:2:1: pgmig:data: public.t is already declared at",
        ),
        (
            "-- pgmig:data sync public.t key (v)\nCREATE TABLE t (id int PRIMARY KEY, v text);\nINSERT INTO t VALUES (1, 'x'), (2, 'x');",
            "two declared rows of public.t have the same key (v)",
        ),
        (
            "-- pgmig:data sync public.t key (v)\nCREATE TABLE t (id int PRIMARY KEY, v text);\nINSERT INTO t VALUES (1, NULL);",
            "a declared row of public.t has a NULL in its key (v)",
        ),
        (
            "-- pgmig:data sync public.p1\nCREATE TABLE p (id int PRIMARY KEY) PARTITION BY RANGE (id);\n\
             CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (1) TO (9);",
            "public.p1 is a partition: name the partitioned table public.p",
        ),
    ] {
        let e = error(sql);
        assert!(e.contains(want), "{sql}\n{e}");
    }
    let secret = error(
        "-- pgmig:data sync public.t\nCREATE TABLE t (id int PRIMARY KEY, v text);\n-- pgmig:sensitive\nINSERT INTO t VALUES (1, 'hunter2');",
    );
    assert!(secret.contains("marked `-- pgmig:sensitive`") && !secret.contains("hunter2"), "{secret}");
    for ok in [
        "-- pgmig:data sync public.t\nCREATE TABLE t (id int PRIMARY KEY);",
        "-- pgmig:data sync public.t (code) key (code)\nCREATE TABLE t (id uuid PRIMARY KEY DEFAULT gen_random_uuid(), code text);",
        "-- pgmig:data sync public.t (code) key (code)\nCREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, code text);",
        "-- pgmig:data insert public.t key (code)\nCREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, code text);",
    ] {
        schema_validate(&tmp.sql("ok.sql", ok), &shadow).expect(ok);
    }
}

#[test]
fn an_enum_value_a_declared_row_holds_is_removed_in_two_steps() {
    let (shadow, _keep) = shadow();
    let (tmp, db) = (Tmp::new(), TestDb::new());
    let mut conn = db.connect();
    let tables = "CREATE TABLE moods (m mood PRIMARY KEY, near mood[]);";
    conn.batch(&format!(
        "CREATE TYPE mood AS ENUM ('ok', 'gone', 'bad'); {tables} INSERT INTO moods VALUES ('ok', '{{ok,gone}}'), ('gone', NULL)"
    ))
    .expect("tables");
    let to = |labels: &str| {
        let rows = "INSERT INTO moods VALUES ('ok', '{ok}')";
        tmp.sql("to.sql", &format!("-- pgmig:data sync public.moods\nCREATE TYPE mood AS ENUM ({labels});\n{tables}\n{rows};"))
    };
    let without = "'ok', 'bad'";
    let plan = |labels: &str, opts: &Options| schema_plan_apply(&db.conninfo, &to(labels), &shadow, opts);
    let e = plan(without, &Options::default()).expect_err("still held");
    assert!(matches!(e, Error::Directive { .. }), "{e:?}");
    assert!(e.to_string().contains("to.sql:1:1: pgmig:data: enum public.mood loses the value 'gone'"), "{e}");
    // Nothing removes the value when the change to the type is skipped.
    let skip = Options { skip: vec![ChangeKind::RecreateEnum], ..Options::default() };
    let sql = plan(without, &skip).expect("skipped").to_sql();
    assert!(sql.contains("DELETE FROM public.moods WHERE m = 'gone'") && !sql.contains("TYPE"), "{sql}");
    let drift = drift_check(&db.conninfo, &Expected::Source(to(without)), &shadow, &Options::default()).expect("drift is reported");
    assert!(drift.changes.iter().any(|c| c.kind() == ChangeKind::RecreateEnum), "{:?}", drift.changes);
    for labels in ["'ok', 'gone', 'bad'", without] {
        apply(&db.conninfo, &plan(labels, &Options::default()).expect(labels)).expect(labels);
    }
    assert!(plan(without, &Options::default()).expect("plan again").is_empty());
}

#[test]
fn drift_check_reports_a_missing_key_column_and_renamed_enum_values() {
    let (shadow, _keep) = shadow();
    let (tmp, db, opts) = (Tmp::new(), TestDb::new(), Options::default());
    let to = tmp.sql(
        "to.sql",
        "-- pgmig:data sync public.t\n-- pgmig:data sync public.moods\n-- pgmig:rename column public.t.old code\n\
         CREATE TABLE t (code text PRIMARY KEY); INSERT INTO t VALUES ('a');\n\
         CREATE TYPE mood AS ENUM ('fine'); CREATE TABLE moods (m mood PRIMARY KEY, n int); INSERT INTO moods VALUES ('fine', 2);",
    );
    let mut conn = db.connect();
    conn.batch("CREATE TABLE t (old text PRIMARY KEY); INSERT INTO t VALUES ('a')").expect("t");
    conn.batch("CREATE TYPE mood AS ENUM ('ok'); CREATE TABLE moods (m mood PRIMARY KEY, n int); INSERT INTO moods VALUES ('ok', 1)")
        .expect("moods");
    let found = drift_check(&db.conninfo, &Expected::Source(to), &shadow, &opts).expect("drift check");
    let rows: Vec<&pgmig::Change> = found.changes.iter().filter(|c| c.kind().as_str().contains("row")).collect();
    assert!(found.drifted && found.changes.iter().any(|c| c.kind() == ChangeKind::AddColumn), "{:?}", found.changes);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(found.sql.contains("UPDATE public.moods SET n = '2' WHERE m = 'fine';"), "{}", found.sql);
}

/// The row has to leave `p_1` before `p_1` is dropped, but its update waits for the new column, which waits for
/// that drop to free `f`: there is no plan, instead of one that drops the row too.
#[test]
fn a_row_that_cannot_leave_a_dropped_partition_first_is_not_dropped_with_it() {
    let (shadow, _keep) = shadow();
    let (tmp, db) = (Tmp::new(), TestDb::new());
    let mut conn = db.connect();
    conn.batch(
        "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
         CREATE TABLE p (id int NOT NULL, k int NOT NULL, note text) PARTITION BY RANGE (k);
         CREATE TABLE p_1 PARTITION OF p FOR VALUES FROM (0) TO (10);
         CREATE INDEX p_1_f ON p_1 (f(id));
         CREATE VIEW v AS SELECT count(*) AS n FROM p_1;
         INSERT INTO p VALUES (1, 5, 'kept');",
    )
    .expect("from");
    let to = tmp.sql(
        "to.sql",
        "-- pgmig:data upsert public.p (k) key (id)
         CREATE FUNCTION f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
         CREATE TABLE p (id int NOT NULL, k int NOT NULL, note text, c bigint DEFAULT f(1)) PARTITION BY RANGE (k);
         CREATE TABLE p_2 PARTITION OF p FOR VALUES FROM (10) TO (20);
         CREATE VIEW v AS SELECT count(*) AS n FROM p_2;
         INSERT INTO p (id, k) VALUES (1, 15);",
    );
    match schema_plan_apply(&db.conninfo, &to, &shadow, &Options::default()) {
        Err(e) => assert!(e.to_string().contains("the changes depend on each other in a cycle"), "{e}"),
        Ok(plan) => panic!("planned:\n{}", plan.to_sql()),
    }
}

/// As above, for a partition that no view holds, so that it is dropped without a detach.
#[test]
fn a_row_that_cannot_leave_a_partition_dropped_in_place_first_is_not_dropped_with_it() {
    let (shadow, _keep) = shadow();
    let (tmp, db) = (Tmp::new(), TestDb::new());
    db.connect()
        .batch(
            "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
             CREATE TABLE p (id int NOT NULL, k int NOT NULL, note text) PARTITION BY RANGE (k);
             CREATE TABLE p_1 PARTITION OF p FOR VALUES FROM (0) TO (10);
             CREATE INDEX p_1_f ON p_1 (f(id));
             INSERT INTO p VALUES (1, 5, 'kept');",
        )
        .expect("from");
    let to = tmp.sql(
        "to.sql",
        "-- pgmig:data upsert public.p (k) key (id)
         CREATE FUNCTION f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
         CREATE TABLE p (id int NOT NULL, k int NOT NULL, note text, c bigint DEFAULT f(1)) PARTITION BY RANGE (k);
         CREATE TABLE p_2 PARTITION OF p FOR VALUES FROM (10) TO (20);
         INSERT INTO p (id, k) VALUES (1, 15);",
    );
    match schema_plan_apply(&db.conninfo, &to, &shadow, &Options::default()) {
        Err(e) => assert!(e.to_string().contains("the changes depend on each other in a cycle"), "{e}"),
        Ok(plan) => panic!("planned:\n{}", plan.to_sql()),
    }
}

/// `t_1` has to go before the row of `x` that it references, and that before the rows of `t`: no plan may drop `t_1`
/// with the row that an update moves out of it, whether `t_1` is detached first (a key references `t`) or not.
#[test]
fn a_row_is_not_dropped_with_a_partition_that_a_row_it_references_waits_for() {
    let (shadow, _keep) = shadow();
    for referencing in ["CREATE TABLE o (id int PRIMARY KEY, t_k int REFERENCES t (k));", ""] {
        let (tmp, db) = (Tmp::new(), TestDb::new());
        let t = "CREATE TABLE x (id int PRIMARY KEY);
                 CREATE TABLE t (id int NOT NULL, k int PRIMARY KEY, note text) PARTITION BY RANGE (k);
                 CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);";
        let from = format!(
            "{t} {referencing}
             CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (0) TO (100);
             ALTER TABLE t_1 ADD FOREIGN KEY (id) REFERENCES x (id);
             INSERT INTO x VALUES (1);
             INSERT INTO t VALUES (1, 10, 'kept'), (2, 110, 'kept');"
        );
        db.connect().batch(&from).expect("from");
        let to = |rows: &str| {
            let data = "-- pgmig:data sync public.x\n-- pgmig:data upsert public.t (k) key (id)\n";
            tmp.sql("to.sql", &format!("{data}{t} {referencing} INSERT INTO x VALUES (5); INSERT INTO t (id, k) VALUES {rows};"))
        };
        // Row 1 is in `t_1`, row 2 is not.
        match schema_plan_apply(&db.conninfo, &to("(1, 120), (2, 130)"), &shadow, &Options::default()) {
            Err(e) => assert!(e.to_string().contains("the changes depend on each other in a cycle"), "{e}"),
            Ok(plan) => panic!("planned:\n{}", plan.to_sql()),
        }
        let plan = schema_plan_apply(&db.conninfo, &to("(2, 130)"), &shadow, &Options::default()).expect("plan");
        apply(&db.conninfo, &plan).expect("apply");
        assert_eq!(db.connect().query("SELECT note FROM t WHERE id = 2 AND k = 130").expect("rows").len(), 1);
    }
}
