//! The lock-safe policies (`Options::not_valid_constraints`, `Options::set_not_null_via_check`): each
//! `VALIDATE CONSTRAINT` runs once the `ADD ... NOT VALID` before it is committed, so its scan does not
//! hold the lock of the `ADD`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use pgmig::{ApplyOptions, Error, Options, Source, apply, migrate_apply, migrate_diff, schema_diff, schema_plan_apply};

use crate::support::{TestDb, postgres_dsn, shadow_spec};

const FROM: &str = "CREATE TABLE p (id int PRIMARY KEY);\nCREATE TABLE c (id int PRIMARY KEY, p_id int, n int);\n";
const TO: &str = "CREATE TABLE p (id int PRIMARY KEY);\n\
                  CREATE TABLE c (id int PRIMARY KEY, p_id int REFERENCES p(id), n int NOT NULL CHECK (n > 0));\n";

/// A temporary directory, removed on drop: desired-state files, and migrations in `migrations/`.
struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Tmp {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("pgmig-lock-safe-it-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Tmp(path)
    }

    fn sql(&self, sql: &str) -> Source {
        let path = self.0.join("schema.sql");
        std::fs::write(&path, sql).expect("write schema.sql");
        Source::Sql(path)
    }

    fn dir(&self) -> PathBuf {
        self.0.join("migrations")
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn target(sql: &str) -> TestDb {
    let db = TestDb::new();
    db.connect().batch(sql).expect("load target");
    db
}

fn lock_safe() -> Options {
    Options { not_valid_constraints: true, set_not_null_via_check: true, ..Options::default() }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read migration")
}

#[test]
fn migrate_diff_writes_each_validate_as_a_file_of_its_own() {
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    migrate_diff(&t.dir(), "init", &t.sql(FROM), &spec, &Options::default()).expect("init");
    let to = t.sql(TO);
    let res = pgmig::migrate_diff_with(&t.dir(), "safe", &to, &spec, &lock_safe(), None, true).expect("diff");

    let files: Vec<String> = res.written.iter().map(|w| read(&w.path)).collect();
    let validates: Vec<&String> = files.iter().filter(|f| f.contains("VALIDATE CONSTRAINT")).collect();
    assert_eq!(validates.len(), 3, "{files:#?}");
    for f in validates {
        let header = "-- pgmig:txmode none\n\
                      -- Runs outside a transaction: the scan must not hold the lock that added the constraint.\n\
                      ALTER TABLE public.c VALIDATE CONSTRAINT ";
        assert!(f.starts_with(header) && f.matches(';').count() == 1, "{f}");
    }

    let db = TestDb::new();
    let report = migrate_apply(&db.conninfo, &t.dir(), &ApplyOptions::default()).expect("migrate apply");
    assert_eq!(report.applied, 1 + files.len());
    assert!(schema_diff(&Source::Database(db.conninfo.clone()), &to, &spec, &Options::default()).expect("diff").is_empty());
}

#[test]
fn a_failed_validate_leaves_a_state_the_next_plan_finishes_from() {
    let cases = [
        ("CREATE TABLE t (id int, x int);", "CREATE TABLE t (id int, x int CHECK (x > 0));", "(1, 0)"),
        ("CREATE TABLE t (id int, x int);", "CREATE TABLE t (id int, x int NOT NULL);", "(1, NULL)"),
    ];
    for (from, to, row) in cases {
        let db = target(&format!("{from} INSERT INTO t VALUES {row};"));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let desired = t.sql(to);
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
        let err = apply(&db.conninfo, &plan).expect_err("a row breaks the check");
        let Error::Apply { statement_index, committed_batches, outside_transaction, .. } = &err else { panic!("{err}") };
        assert_eq!((*statement_index, *committed_batches, *outside_transaction), (Some(1), 1, true), "{err}");
        assert!(err.to_string().contains("the constraint stays, NOT VALID"), "{err}");

        db.connect().batch("UPDATE t SET x = 1").expect("mend the row");
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan again");
        apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{e}\n{}", plan.to_sql()));
        let left = schema_diff(&Source::Database(db.conninfo.clone()), &desired, &spec, &Options::default()).expect("diff");
        assert!(left.is_empty(), "{}", left.to_sql());
    }
}

#[test]
fn a_failed_plan_that_replaces_a_key_leaves_the_old_key() {
    let db = target("CREATE TABLE t (a int, b int, CONSTRAINT t_pkey PRIMARY KEY (a)); INSERT INTO t VALUES (1, NULL);");
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql("CREATE TABLE t (a int, b int, CONSTRAINT t_pkey PRIMARY KEY (a, b));");
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in the new key");
    let err = db.connect().batch("INSERT INTO t VALUES (1, 2)").expect_err("the old key is still there");
    assert_eq!(err.code.as_deref(), Some("23505"), "{err}");
}

#[test]
fn a_failed_plan_that_makes_a_serial_an_identity_leaves_the_default() {
    let db = target("CREATE TABLE t (id serial PRIMARY KEY, x int); INSERT INTO t (x) VALUES (NULL);");
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql("CREATE TABLE t (id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, x int NOT NULL);");
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in x");
    db.connect().batch("INSERT INTO t (x) VALUES (2)").expect("id still has its default");
}

#[test]
fn a_failed_plan_that_swaps_a_partition_leaves_the_old_one() {
    let db = target(
        "CREATE TABLE p (id int NOT NULL, v text) PARTITION BY RANGE (id);
         CREATE TABLE p_old PARTITION OF p FOR VALUES FROM (1) TO (100);
         CREATE TABLE p_new (id int NOT NULL, v text);
         CREATE TABLE t (x int);
         INSERT INTO t VALUES (NULL);",
    );
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql(
        "CREATE TABLE p (id int NOT NULL, v text) PARTITION BY RANGE (id);
         CREATE TABLE p_old (id int NOT NULL, v text);
         CREATE TABLE p_new PARTITION OF p FOR VALUES FROM (1) TO (100);
         CREATE TABLE t (x int NOT NULL);",
    );
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in x");
    db.connect().batch("INSERT INTO p VALUES (1, 'a')").expect("p still has its partition");
}

#[test]
fn a_failed_plan_that_replaces_a_check_by_not_null_leaves_the_check() {
    let db = target(
        "CREATE TABLE t (a int, b int, CONSTRAINT t_b_check CHECK (b IS NOT NULL));
         INSERT INTO t VALUES (NULL, 1);",
    );
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql("CREATE TABLE t (a int NOT NULL, b int NOT NULL);");
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in a");
    let err = db.connect().batch("INSERT INTO t VALUES (1, NULL)").expect_err("b still refuses nulls");
    assert_eq!(err.code.as_deref(), Some("23514"), "{err}");
}

#[test]
fn a_failed_plan_that_replaces_a_type_limit_by_a_check_leaves_the_limit() {
    let db = target("CREATE TABLE t (a int, v varchar(10)); INSERT INTO t VALUES (NULL, 'x');");
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql("CREATE TABLE t (a int NOT NULL, v text CONSTRAINT t_v_check CHECK (length(v) <= 10));");
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in a");
    let err = db.connect().batch("INSERT INTO t VALUES (1, 'longer than ten')").expect_err("v still has its limit");
    assert_eq!(err.code.as_deref(), Some("22001"), "{err}");
}

/// The view makes the enum wait until it is dropped, after the `SET NOT NULL` of `x`.
#[test]
fn a_failed_plan_that_replaces_a_check_by_an_enum_without_the_value_leaves_the_check() {
    let db = target(
        "CREATE TYPE mood AS ENUM ('a', 'b', 'c');
         CREATE TABLE t (m mood CONSTRAINT t_m_check CHECK (m <> 'c'), x int);
         CREATE VIEW v AS SELECT m FROM t;
         INSERT INTO t VALUES ('a', NULL);",
    );
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql(
        "CREATE TYPE mood AS ENUM ('a', 'b');
         CREATE TABLE t (m mood, x int NOT NULL);
         CREATE VIEW v AS SELECT m FROM t;",
    );
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in x");
    let err = db.connect().batch("INSERT INTO t VALUES ('c', 1)").expect_err(&plan.to_sql());
    assert_eq!(err.code.as_deref(), Some("23514"), "{err}");
}

/// `char(n)` ignores trailing spaces and `text` does not, so the unique constraint, which stays, allows more.
#[test]
fn a_failed_plan_that_replaces_the_uniqueness_of_a_type_by_an_index_leaves_the_type() {
    let db = target("CREATE TABLE t (v char(5) UNIQUE, x int); INSERT INTO t VALUES ('a', NULL);");
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql("CREATE TABLE t (v text UNIQUE, x int NOT NULL); CREATE UNIQUE INDEX t_v_trimmed ON t (rtrim(v));");
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in x");
    let err = db.connect().batch("INSERT INTO t VALUES ('a ', 1)").expect_err(&plan.to_sql());
    assert_eq!(err.code.as_deref(), Some("23505"), "{err}");
}

#[test]
fn a_failed_plan_that_replaces_a_check_by_a_foreign_key_or_the_reverse_leaves_the_old_one() {
    let tables = |status: &str, x: &str| {
        format!("CREATE TABLE statuses (name text PRIMARY KEY); CREATE TABLE t (status text CONSTRAINT {status}, x int{x});")
    };
    let check = "t_status_check CHECK (status IN ('a', 'b'))";
    let key = "t_status_fkey REFERENCES statuses (name)";
    for (from, to, code) in [(check, key, "23514"), (key, check, "23503")] {
        let db = target(&format!("{} INSERT INTO statuses VALUES ('a'); INSERT INTO t VALUES ('a', NULL);", tables(from, "")));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let desired = t.sql(&tables(to, " NOT NULL"));
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
        apply(&db.conninfo, &plan).expect_err("a null in x");
        let err = db.connect().batch("INSERT INTO t VALUES ('c', 1)").expect_err(&plan.to_sql());
        assert_eq!(err.code.as_deref(), Some(code), "{err}");
    }
}

/// The bound also refuses rows written to the partition itself.
#[test]
fn a_failed_plan_that_replaces_the_bound_of_a_partition_by_a_check_leaves_the_partition() {
    let db = target(
        "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (100);
         CREATE TABLE t (x int);
         INSERT INTO t VALUES (NULL);",
    );
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql(
        "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);
         CREATE TABLE c (id int NOT NULL CONSTRAINT c_id_check CHECK (id >= 1 AND id < 100));
         CREATE TABLE t (x int NOT NULL);",
    );
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in x");
    let err = db.connect().batch("INSERT INTO c VALUES (200)").expect_err(&plan.to_sql());
    assert_eq!(err.code.as_deref(), Some("23514"), "{err}");
}

/// The state between is stricter than both schemas: `y` is `NOT NULL`, and nothing fills it.
#[test]
fn a_failed_plan_leaves_no_column_not_null_without_what_fills_it() {
    const F: &str = "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1';";
    let cases = [
        // A default, identity or expression that goes with the NOT NULL.
        ("CREATE TABLE t (z int, x int, y int NOT NULL DEFAULT 0);", "CREATE TABLE t (z int, x int NOT NULL, y int);"),
        ("CREATE TABLE t (z int, x int, y int GENERATED BY DEFAULT AS IDENTITY);", "CREATE TABLE t (z int, x int NOT NULL, y int);"),
        (
            "CREATE TABLE t (z int, x int, y int NOT NULL GENERATED ALWAYS AS (coalesce(z, 0)) STORED);",
            "CREATE TABLE t (z int, x int NOT NULL, y int);",
        ),
        (
            "CREATE DOMAIN d AS int DEFAULT 0 NOT NULL; CREATE TABLE t (z int, x int, y d);",
            "CREATE DOMAIN d AS int; CREATE TABLE t (z int, x int NOT NULL, y d);",
        ),
        // A default whose function goes too, and the column with it.
        (&format!("{F} CREATE TABLE t (z int, x int, y int NOT NULL DEFAULT f());"), "CREATE TABLE t (z int, x int NOT NULL);"),
        // A default that becomes null: the server keeps an explicit one of a type with a modifier.
        (
            "CREATE TABLE t (z int, x int, y numeric(10,2) NOT NULL DEFAULT 0);",
            "CREATE TABLE t (z int, x int NOT NULL, y numeric(10,2) DEFAULT NULL);",
        ),
        (
            "CREATE TABLE t (z int, x int, y varchar(10) NOT NULL DEFAULT '');",
            "CREATE TABLE t (z int, x int NOT NULL, y varchar(10) DEFAULT NULL);",
        ),
        (
            "CREATE DOMAIN d AS numeric(10,2) DEFAULT 0 NOT NULL; CREATE TABLE t (z int, x int, y d);",
            "CREATE DOMAIN d AS numeric(10,2) DEFAULT NULL; CREATE TABLE t (z int, x int NOT NULL, y d);",
        ),
        // An identity, which needs the NOT NULL first.
        ("CREATE TABLE t (y int, z int, x int);", "CREATE TABLE t (y int GENERATED BY DEFAULT AS IDENTITY, z int, x int NOT NULL);"),
        // The scan that fails is that of `y`: the temporary check refuses nulls once it is added.
        ("CREATE TABLE t (y int, z int, x int);", "CREATE TABLE t (y int GENERATED BY DEFAULT AS IDENTITY, z int, x int);"),
        // A default that calls a new function.
        ("CREATE TABLE t (y int, z int, x int);", &format!("{F} CREATE TABLE t (y int DEFAULT f() NOT NULL, z int, x int NOT NULL);")),
        (
            "CREATE TABLE t (y int, z int, x int);",
            &format!("{F} CREATE TABLE t (y int DEFAULT f() CONSTRAINT t_y_check CHECK (y IS NOT NULL), z int, x int NOT NULL);"),
        ),
    ];
    for (from, to) in cases {
        let db = target(&format!("{from} INSERT INTO t (z) VALUES (1);"));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let plan = schema_plan_apply(&db.conninfo, &t.sql(to), &spec, &lock_safe()).expect("plan");
        apply(&db.conninfo, &plan).expect_err("a null");
        db.connect().batch("INSERT INTO t (z, x) VALUES (2, 2)").unwrap_or_else(|e| panic!("{e}\n{from}\n{}", plan.to_sql()));
    }
}

/// Each write is one that both the old and the new schema accept.
#[test]
fn a_failed_plan_leaves_no_default_without_its_row_and_no_old_name_without_its_view() {
    const STATUSES: &str = "CREATE TABLE statuses (name text PRIMARY KEY);";
    let rows = |rows: &str| format!("-- pgmig:data sync public.statuses\n{STATUSES} INSERT INTO statuses VALUES {rows};");
    let old_row = &format!("{STATUSES} INSERT INTO statuses VALUES ('a');");
    let o = |default: &str| format!("CREATE TABLE o (id int, status text NOT NULL DEFAULT {default} REFERENCES statuses);");
    let f = |value: &str| format!("CREATE FUNCTION f() RETURNS text LANGUAGE sql AS $$ SELECT '{value}'::text $$;");
    let count = |table: &str| {
        format!("CREATE FUNCTION f() RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT count(*) FROM {table}); END $$;")
    };
    let domain = |default: &str| {
        format!("CREATE DOMAIN d AS text DEFAULT '{default}'; CREATE TABLE o (id int, status d NOT NULL REFERENCES statuses);")
    };
    let write = "INSERT INTO o (id) VALUES (1)";
    let cases = [
        // A default, of the column or its domain, that refers to a new row.
        (format!("{old_row} {}", o("'a'")), format!("{} {}", rows("('a'), ('b')"), o("'b'")), write),
        (format!("{old_row} {}", domain("a")), format!("{} {}", rows("('a'), ('b')"), domain("b")), write),
        // The old default's row goes, and the new default waits for its function or is a replaced one's.
        (format!("{old_row} {}", o("'a'")), format!("{} {} {}", rows("('b')"), f("b"), o("f()")), write),
        (format!("{old_row} {} {}", f("a"), o("f()")), format!("{} {} {}", rows("('b')"), f("b"), o("f()")), write),
        // A view that keeps the old name of a table.
        (
            "CREATE TABLE users (id int);".to_owned(),
            "-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int); CREATE VIEW users AS SELECT id FROM accounts;"
                .to_owned(),
            "INSERT INTO users VALUES (1)",
        ),
        // A function whose body has the name of the table.
        (
            format!("CREATE TABLE users (id int); {} CREATE TABLE o (id int, n bigint DEFAULT f());", count("users")),
            format!(
                "-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int); {} \
                 CREATE TABLE o (id int, n bigint DEFAULT f());",
                count("accounts")
            ),
            write,
        ),
    ];
    for (from, to, write) in cases {
        let db = target(&format!("{from} CREATE TABLE t (x int); INSERT INTO t VALUES (NULL);"));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let desired = t.sql(&format!("{to}\nCREATE TABLE t (x int NOT NULL);"));
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
        apply(&db.conninfo, &plan).expect_err("a null in x");
        db.connect().batch(write).unwrap_or_else(|e| panic!("{e}\n{from}\n{}", plan.to_sql()));
    }
}

/// Each write is one that both the old and the new schema accept.
#[test]
fn a_failed_plan_leaves_no_column_without_the_function_or_view_it_waits_for() {
    let f = |value: &str| format!("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT {value}';");
    let ok = |values: &str| format!("CREATE FUNCTION ok(s text) RETURNS boolean LANGUAGE sql AS $$ SELECT s IN ({values}) $$;");
    let o = |default: &str, rest: &str| format!("CREATE TABLE o (id int, status text DEFAULT '{default}'{rest});");
    let view = |values: &str| format!("CREATE VIEW v AS SELECT id, status FROM o WHERE status = ANY (ARRAY[{values}]) WITH CHECK OPTION;");
    let nested = |values: &str| {
        format!(
            "CREATE VIEW w AS SELECT id, status FROM o WHERE status = ANY (ARRAY[{values}]);
             CREATE VIEW v AS SELECT id, status FROM w WITH CASCADED CHECK OPTION;"
        )
    };
    let write_o = "INSERT INTO o (id) VALUES (1)";
    let write_v = "INSERT INTO v (id) VALUES (1)";
    let cases = [
        // The function fills a column that becomes `NOT NULL` or gets a check.
        (
            format!("{} CREATE TABLE o (id int, y int DEFAULT f());", f("NULL::int")),
            format!("{} CREATE TABLE o (id int, y int NOT NULL DEFAULT f());", f("1")),
            write_o,
        ),
        (
            format!("{} CREATE TABLE o (id int, y int DEFAULT f());", f("0")),
            format!("{} CREATE TABLE o (id int, y int DEFAULT f() CHECK (y > 0));", f("1")),
            write_o,
        ),
        // The function checks the column that gets another default.
        (
            format!("{} {}", ok("'a'"), o("a", " CHECK (ok(status))")),
            format!("{} {}", ok("'a', 'b'"), o("b", " CHECK (ok(status))")),
            write_o,
        ),
        // The check option of a view, or of a view over it, refuses the new default.
        (format!("{} {}", o("a", ""), view("'a'")), format!("{} {}", o("b", ""), view("'a', 'b'")), write_v),
        (format!("{} {}", o("a", ""), nested("'a'")), format!("{} {}", o("b", ""), nested("'a', 'b'")), write_v),
        // The check option goes.
        (format!("{} {}", o("a", ""), view("'a'")), format!("{} {}", o("b", ""), view("'a'").replace(" WITH CHECK OPTION", "")), write_v),
    ];
    for (from, to, write) in cases {
        let db = target(&format!("{from} CREATE TABLE t (x int); INSERT INTO t VALUES (NULL);"));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let desired = t.sql(&format!("{to}\nCREATE TABLE t (x int NOT NULL);"));
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
        apply(&db.conninfo, &plan).expect_err("a null in x");
        db.connect().batch(write).unwrap_or_else(|e| panic!("{e}\n{from}\n{}", plan.to_sql()));
    }
}

/// The function fills the scanned column itself, and the old one left the rows that fail the scan.
#[test]
fn a_failed_not_null_waits_for_the_function_that_fills_its_column() {
    let f = |value: &str| format!("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT {value}';");
    let db = target(&format!("{} CREATE TABLE t (z int, x int DEFAULT f()); INSERT INTO t (z) VALUES (0);", f("NULL::int")));
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    let desired = t.sql(&format!("{} CREATE TABLE t (z int, x int NOT NULL DEFAULT f());", f("1")));
    let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
    apply(&db.conninfo, &plan).expect_err("a null in x");
    db.connect().batch("INSERT INTO t (z) VALUES (1)").unwrap_or_else(|e| panic!("{e}\n{}", plan.to_sql()));
}

/// The function, which stays, fills the scanned column from a row the plan inserts or updates.
#[test]
fn a_failed_not_null_waits_for_the_row_that_the_default_of_its_column_reads() {
    const SETTINGS: &str = "CREATE TABLE settings (k text PRIMARY KEY, v int);
        CREATE FUNCTION public.f() RETURNS int LANGUAGE plpgsql AS
        $$ BEGIN RETURN (SELECT v FROM public.settings WHERE k = 'dflt'); END $$;";
    let t_with = |x: &str| format!("CREATE TABLE t (z int, x int{x} DEFAULT public.f());");
    for old_row in ["", "INSERT INTO settings VALUES ('dflt', NULL);"] {
        let db = target(&format!("{SETTINGS} {old_row} {} INSERT INTO t (z) VALUES (0);", t_with("")));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let desired = t.sql(&format!(
            "-- pgmig:data sync public.settings\n{SETTINGS} INSERT INTO settings VALUES ('dflt', 1); {}",
            t_with(" NOT NULL")
        ));
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
        apply(&db.conninfo, &plan).expect_err("a null in x");
        db.connect().batch("INSERT INTO t (z) VALUES (1)").unwrap_or_else(|e| panic!("{e}\n{}", plan.to_sql()));
    }
}

/// The plan names only the table that has the constraint before and the one that has it after, not that one
/// is a partition of the other.
#[test]
fn a_failed_plan_that_moves_a_constraint_between_a_partition_and_its_parent_leaves_the_old_one() {
    let tables = |parent: &str, partition: &str, x: &str| {
        format!(
            "CREATE TABLE p (id int NOT NULL, v int{parent}) PARTITION BY RANGE (id);
             CREATE TABLE c PARTITION OF p{partition} FOR VALUES FROM (1) TO (100);
             CREATE TABLE t (x int{x});"
        )
    };
    let cases = [
        // Up: a key.
        (["", " (CONSTRAINT c_key UNIQUE (id))"], [", CONSTRAINT p_key UNIQUE (id)", ""], "INSERT INTO p VALUES (1, 1), (1, 1)", "23505"),
        // Down: a check.
        ([", CONSTRAINT p_check CHECK (v > 0)", ""], ["", " (CONSTRAINT c_check CHECK (v > 0))"], "INSERT INTO p VALUES (1, 0)", "23514"),
    ];
    for (from, to, write, code) in cases {
        let db = target(&format!("{} INSERT INTO t VALUES (NULL);", tables(from[0], from[1], "")));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let desired = t.sql(&tables(to[0], to[1], " NOT NULL"));
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
        apply(&db.conninfo, &plan).expect_err("a null in x");
        let err = db.connect().batch(write).expect_err(&plan.to_sql());
        assert_eq!(err.code.as_deref(), Some(code), "{err}");
    }
}

#[test]
fn a_failed_validate_file_resumes_once_the_rows_are_mended() {
    let t = Tmp::new();
    let (spec, _keep) = shadow_spec();
    migrate_diff(&t.dir(), "init", &t.sql("CREATE TABLE t (id int, x int);"), &spec, &Options::default()).expect("init");
    let db = TestDb::new();
    migrate_apply(&db.conninfo, &t.dir(), &ApplyOptions::default()).expect("init");
    db.connect().batch("INSERT INTO t VALUES (1, NULL)").expect("row");
    let to = t.sql("CREATE TABLE t (id int, x int NOT NULL);");
    migrate_diff(&t.dir(), "safe", &to, &spec, &lock_safe()).expect("diff");
    let err = migrate_apply(&db.conninfo, &t.dir(), &ApplyOptions::default()).expect_err("a null");
    assert!(err.to_string().contains("the constraint stays, NOT VALID") && err.to_string().contains("run apply again"), "{err}");
    db.connect().batch("UPDATE t SET x = 1").expect("mend the row");
    migrate_apply(&db.conninfo, &t.dir(), &ApplyOptions::default()).expect("resumes");
    assert!(schema_diff(&Source::Database(db.conninfo.clone()), &to, &spec, &Options::default()).expect("diff").is_empty());
}

/// An event trigger stops `VALIDATE CONSTRAINT` at its end, while it holds all the locks of its scan and of
/// its transaction. Another session then writes to both tables.
#[test]
fn writes_succeed_while_validate_holds_its_locks() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: needs event triggers and the lock waits of a real Postgres (PGMIG_TEST_DSN)");
        return;
    }
    const STOP: &str = "CREATE FUNCTION stop() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN
            IF current_query() LIKE '%VALIDATE CONSTRAINT%' THEN PERFORM pg_advisory_xact_lock(245); END IF;
        END $$;
        CREATE EVENT TRIGGER stop ON ddl_command_end EXECUTE FUNCTION stop();";
    const STOPPED: &str = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
        AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    for column in ["p_id int, n int CHECK (n > 0)", "p_id int REFERENCES p(id), n int", "p_id int, n int NOT NULL"] {
        let db = target(&format!("{FROM} INSERT INTO p VALUES (1); INSERT INTO c VALUES (1, 1, 1);"));
        let t = Tmp::new();
        let (spec, _keep) = shadow_spec();
        let desired = t.sql(&format!("CREATE TABLE p (id int PRIMARY KEY);\nCREATE TABLE c (id int PRIMARY KEY, {column});\n"));
        let plan = schema_plan_apply(&db.conninfo, &desired, &spec, &lock_safe()).expect("plan");
        assert_eq!(plan.to_sql().matches("VALIDATE CONSTRAINT").count(), 1, "{}", plan.to_sql());

        let mut holder = db.connect();
        holder.batch(STOP).expect("event trigger");
        holder.batch("SELECT pg_advisory_lock(245)").expect("hold");
        let mut writer = db.connect();
        writer.batch("SET lock_timeout = '2s'").expect("lock_timeout");
        std::thread::scope(|s| {
            let run = s.spawn(|| apply(&db.conninfo, &plan));
            let mut stopped = false;
            while !stopped && !run.is_finished() {
                stopped = holder.query(STOPPED).expect("pg_locks")[0][0].as_deref() == Some("1");
                std::thread::sleep(Duration::from_millis(5));
            }
            let wrote = writer.batch("INSERT INTO p VALUES (2); INSERT INTO c VALUES (2, 2, 2); UPDATE c SET n = 3 WHERE id = 1");
            // Let the plan finish before a failed assertion would wait for its thread.
            holder.batch("SELECT pg_advisory_unlock(245)").expect("release");
            run.join().expect("apply thread").expect("apply");
            assert!(stopped, "{column}: VALIDATE did not stop");
            wrote.unwrap_or_else(|e| panic!("{column}: the write waited for VALIDATE: {e}\n{}", plan.to_sql()));
        });
    }
}
