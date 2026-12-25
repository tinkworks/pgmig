//! The names of `NOT NULL` constraints (Postgres 18) through the ways a plan is made: with a shadow that is not
//! the target's version, from a saved plan, and where Postgres cannot rename one. What is planned for each
//! kind of change is in the corpus.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::api::{self, ApplySavedRequest, DiffRequest, SchemaPlanRequest};
use pgmig::{ChangeKind, Options, ShadowSpec, Source};

use crate::support::{TestDb, postgres_dsn};

/// A desired-state file, removed on drop.
struct File(PathBuf);

impl File {
    fn new(sql: &str) -> File {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("pgmig-not-null-names-it-{}-{}.sql", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, sql).expect("write sql");
        File(path)
    }

    fn source(&self) -> Source {
        Source::Sql(self.0.clone())
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The target's own server, or pgmem.
fn shadow() -> (ShadowSpec, Option<TestDb>) {
    match postgres_dsn() {
        None => (ShadowSpec::Pgmem, None),
        Some(_) => {
            let db = TestDb::new();
            (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
        }
    }
}

fn target(sql: &str) -> TestDb {
    let db = TestDb::new();
    db.connect().batch(sql).expect("load target");
    db
}

/// Whether the server of `db` names the constraints, and their names on the tables like `tables`.
fn names(db: &TestDb, tables: &str) -> (bool, Vec<String>) {
    let mut conn = db.connect();
    let version = conn.query("SELECT current_setting('server_version_num')::int >= 180000").expect("version");
    let sql = format!(
        "SELECT x.conname FROM pg_constraint x JOIN pg_class c ON c.oid = x.conrelid \
         WHERE x.contype = 'n' AND c.relkind IN ('r', 'p') AND c.relname LIKE '{tables}' AND c.relnamespace = 'public'::regnamespace ORDER BY 1"
    );
    let rows = conn.query(&sql).expect("names");
    (version[0][0].as_deref() == Some("t"), rows.into_iter().map(|mut r| r.remove(0).expect("name")).collect())
}

fn diff(db: &TestDb, to: &File, shadow: &ShadowSpec, options: Options) -> api::DiffResponse {
    let from = Source::Database(db.conninfo.clone());
    api::schema_diff(&DiffRequest { from, to: to.source(), shadow: shadow.clone(), options }).expect("diff")
}

/// Saves the plan (verified), applies it, which compares the result with what the plan was to make, and expects
/// nothing left to change.
fn save_and_apply(db: &TestDb, to: &File, shadow: &ShadowSpec) -> Vec<String> {
    let plan = api::schema_plan(&SchemaPlanRequest {
        target: db.conninfo.clone(),
        desired: to.source(),
        shadow: shadow.clone(),
        options: Options::default(),
        verify: true,
    })
    .expect("plan");
    api::apply_saved(&ApplySavedRequest { target: db.conninfo.clone(), plan: plan.clone(), policy: Default::default() }).expect("apply");
    let left = diff(db, to, shadow, Options::default()).changes;
    assert!(left.is_empty(), "{left:?}");
    plan.plan.statements
}

#[cfg(feature = "shadow")]
const RENAMED: &str = "-- pgmig:rename table public.users accounts\n\
                       CREATE TABLE accounts (id int NOT NULL, name text CONSTRAINT name_required NOT NULL, \
                       note text CONSTRAINT note_required NOT NULL);\n\
                       CREATE TABLE posts (id int CONSTRAINT id_required NOT NULL);\n";

/// pgmem names the constraints: against an older server, the names are neither planned nor missed.
#[cfg(feature = "shadow")]
#[test]
fn a_pgmem_shadow_plans_names_only_for_a_server_that_has_them() {
    let db = target("CREATE TABLE users (id int NOT NULL, name text NOT NULL, note text)");
    let statements = save_and_apply(&db, &File::new(RENAMED), &ShadowSpec::Pgmem);
    let (named, names) = names(&db, "%");
    assert_eq!(statements.iter().filter(|s| s.contains("RENAME CONSTRAINT")).count(), if named { 3 } else { 0 }, "{statements:?}");
    let expected: &[&str] = if named { &["accounts_id_not_null", "id_required", "name_required", "note_required"] } else { &[] };
    assert_eq!(names, expected);
}

#[test]
fn the_renames_can_be_skipped() {
    let db = target("CREATE TABLE users (id int PRIMARY KEY, name text NOT NULL)");
    let to = File::new("-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int PRIMARY KEY, name text NOT NULL);\n");
    let (shadow, _keep) = shadow();
    let kinds = |options| diff(&db, &to, &shadow, options).changes.iter().map(|c| c.kind()).collect::<Vec<_>>();
    let skip = Options { skip: vec![ChangeKind::RenameNotNull], ..Options::default() };
    assert_eq!(kinds(skip), [ChangeKind::RenameTable, ChangeKind::RenameConstraint]);
    if names(&db, "%").0 {
        assert_eq!(kinds(Options::default()).iter().filter(|k| **k == ChangeKind::RenameNotNull).count(), 2);
    }
}

/// Postgres cannot rename the parent's constraint while a partition has it under another name.
#[test]
fn a_partitioned_table_keeps_the_name_an_attached_partition_does_not_have() {
    let db = target(
        "CREATE TABLE p (id int NOT NULL, v text NOT NULL) PARTITION BY RANGE (id);\
         CREATE TABLE c (id int NOT NULL, v text CONSTRAINT p_v_not_null NOT NULL);\
         ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);",
    );
    let (shadow, _keep) = shadow();
    let to = File::new(
        "-- pgmig:rename table public.p q\n\
         CREATE TABLE q (id int NOT NULL, v text NOT NULL) PARTITION BY RANGE (id);\n\
         CREATE TABLE c PARTITION OF q FOR VALUES FROM (1) TO (10);\n",
    );
    save_and_apply(&db, &to, &shadow);
    if names(&db, "q").0 {
        assert_eq!(names(&db, "q").1, ["p_id_not_null", "q_v_not_null"]);
    }
    // Detached, it is a table like another, and then nothing keeps the parent's name.
    let to = File::new(
        "CREATE TABLE q (id int NOT NULL, v text NOT NULL) PARTITION BY RANGE (id);\n\
         CREATE TABLE c (id int NOT NULL, v text NOT NULL);\n",
    );
    save_and_apply(&db, &to, &shadow);
    if names(&db, "%").0 {
        assert_eq!(names(&db, "%").1, ["c_id_not_null", "c_v_not_null", "q_id_not_null", "q_v_not_null"]);
    }
}

/// Postgres renames a constraint that a table has through `INHERITS` with the parent's, on every child or not at
/// all. The model does not hold `INHERITS`, and the copy that hints are tried on is made without it.
#[test]
fn what_inherits_keeps_from_being_renamed_is_not_planned() {
    let cases = [
        (
            "child renamed",
            "CREATE TABLE p (id int NOT NULL); CREATE TABLE c () INHERITS (p);",
            "-- pgmig:rename table public.c d\nCREATE TABLE p (id int NOT NULL);\nCREATE TABLE d () INHERITS (p);",
            0,
        ),
        (
            "child with its own NOT NULL renamed",
            "CREATE TABLE p (id int NOT NULL); CREATE TABLE c (id int NOT NULL) INHERITS (p);",
            "-- pgmig:rename table public.c d\nCREATE TABLE p (id int NOT NULL);\nCREATE TABLE d (id int NOT NULL) INHERITS (p);",
            0,
        ),
        (
            "parent renamed, a grandchild has its own",
            "CREATE TABLE p (id int NOT NULL); CREATE TABLE c () INHERITS (p); CREATE TABLE g (id int NOT NULL) INHERITS (c);",
            "-- pgmig:rename table public.p q\nCREATE TABLE q (id int NOT NULL);\nCREATE TABLE c () INHERITS (q);\n\
             CREATE TABLE g (id int NOT NULL) INHERITS (c);",
            0,
        ),
        (
            "a written name on a parent",
            "CREATE TABLE p (id int NOT NULL); CREATE TABLE c (id int NOT NULL) INHERITS (p);",
            "CREATE TABLE p (id int CONSTRAINT x NOT NULL);\nCREATE TABLE c (id int NOT NULL) INHERITS (p);",
            0,
        ),
        (
            "a child of two parents",
            "CREATE TABLE p (id int CONSTRAINT n NOT NULL); CREATE TABLE o (id int CONSTRAINT n NOT NULL); CREATE TABLE c () INHERITS (p, o);",
            "CREATE TABLE p (id int CONSTRAINT x NOT NULL);\nCREATE TABLE o (id int CONSTRAINT x NOT NULL);\nCREATE TABLE c () INHERITS (p, o);",
            0,
        ),
        (
            "a parent set NOT NULL after its child",
            "CREATE TABLE p (id int); CREATE TABLE c (id int NOT NULL) INHERITS (p);",
            "CREATE TABLE p (id int CONSTRAINT x NOT NULL);\nCREATE TABLE c (id int NOT NULL) INHERITS (p);",
            0,
        ),
        (
            "a parent whose child has its name",
            "CREATE TABLE p (id int NOT NULL); CREATE TABLE c () INHERITS (p);",
            "CREATE TABLE p (id int CONSTRAINT x NOT NULL);\nCREATE TABLE c () INHERITS (p);",
            1,
        ),
    ];
    for (name, from, to, renames) in cases {
        let db = target(from);
        let (shadow, _keep) = shadow();
        println!("{name}");
        let statements = save_and_apply(&db, &File::new(to), &shadow);
        let planned = statements.iter().filter(|s| s.contains("RENAME CONSTRAINT")).count();
        assert_eq!(planned, if names(&db, "%").0 { renames } else { 0 }, "{name}: {statements:?}");
    }
}

/// A partition that is `NOT NULL` before its parent is keeps its name, so the parent keeps the one it is given.
#[test]
fn a_partitioned_table_set_not_null_after_its_partition_keeps_the_given_name() {
    let db = target(
        "CREATE TABLE p (id int, v text) PARTITION BY RANGE (id);\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\
         ALTER TABLE c ALTER COLUMN v SET NOT NULL;",
    );
    let (shadow, _keep) = shadow();
    let to = File::new(
        "CREATE TABLE p (id int, v text CONSTRAINT v_required NOT NULL) PARTITION BY RANGE (id);\n\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n",
    );
    save_and_apply(&db, &to, &shadow);
    if names(&db, "p").0 {
        assert_eq!(names(&db, "p").1, ["p_v_not_null"]);
    }
}

/// Migrations written one after the other with the default shadow run on Postgres 18: the replay of the first,
/// which renames a parent's constraint, has the names of its partitions that Postgres has (tinkworks/pgmem#528).
#[cfg(feature = "shadow")]
#[test]
fn a_migration_after_a_parents_rename_uses_the_partitions_new_names() {
    let dir = std::env::temp_dir().join(format!("pgmig-not-null-names-it-{}-dir", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create dir");
    let parent = |name: &str| format!("CREATE TABLE p (id int CONSTRAINT {name} NOT NULL) PARTITION BY RANGE (id);\n");
    let tree = "CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10) PARTITION BY RANGE (id);\n\
                CREATE TABLE g PARTITION OF c DEFAULT;\n";
    let steps = [
        (format!("{}{tree}", parent("first")), "PARTITION OF"),
        (format!("{}{tree}", parent("second")), "ALTER TABLE public.p RENAME CONSTRAINT first TO second"),
        (format!("{}{tree}", parent("third")), "ALTER TABLE public.p RENAME CONSTRAINT second TO third"),
        (
            format!(
                "{}CREATE TABLE c (id int NOT NULL) PARTITION BY RANGE (id);\nCREATE TABLE g PARTITION OF c DEFAULT;\n",
                parent("third")
            ),
            "ALTER TABLE public.c RENAME CONSTRAINT third TO c_id_not_null",
        ),
    ];
    let mut written = Vec::new();
    for (i, (sql, expected)) in steps.iter().enumerate() {
        let to = File::new(sql);
        let res =
            pgmig::migrate_diff(&dir, &format!("step{i}"), &to.source(), &ShadowSpec::Pgmem, &Options::default()).expect("migrate diff");
        assert!(res.sql.contains(expected), "step {i}: {}", res.sql);
        written.push(res.sql);
    }
    std::fs::remove_dir_all(&dir).expect("remove dir");
    // Not on pgmem, where the last one needs the name the second did not give (tinkworks/pgmem#528).
    let db = TestDb::new();
    if postgres_dsn().is_some() && names(&db, "%").0 {
        written.iter().for_each(|sql| db.connect().batch(sql).expect(sql));
        assert_eq!(names(&db, "g").1, ["c_id_not_null"]);
    }
}

/// Partitions with names of their own, by every way the copy of the current state has to make them.
const OWN: &str = "CREATE TABLE p (id int, w int, x int) PARTITION BY RANGE (id);\n\
                   CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10) PARTITION BY RANGE (id);\n\
                   CREATE TABLE g PARTITION OF c FOR VALUES FROM (1) TO (5);\n\
                   CREATE TABLE h (id int, w int CONSTRAINT h_required NOT NULL, x int);\n";

/// The rest of [`OWN`]: names on `c`, that its partition `g` has too and `h` has not. The two trade the server's.
fn own_names(named: bool) -> &'static str {
    if named {
        "ALTER TABLE c ADD CONSTRAINT c_x_not_null NOT NULL w;\n\
         ALTER TABLE c ADD CONSTRAINT x_required NOT NULL x;\n\
         ALTER TABLE c ATTACH PARTITION h FOR VALUES FROM (5) TO (10);\n"
    } else {
        "ALTER TABLE c ALTER w SET NOT NULL;\nALTER TABLE c ALTER x SET NOT NULL;\n"
    }
}

/// The copy of the current state has the names of a partition's own constraints, so a plan for another table
/// says nothing of them, and `--verify` finds none left.
#[test]
fn a_partitions_own_names_survive_the_copy_of_the_current_state() {
    let named = names(&TestDb::new(), "%").0;
    let h = if named { OWN.to_owned() } else { OWN.replace("CREATE TABLE h (id int, w int CONSTRAINT h_required NOT NULL, x int);\n", "") };
    // `h` needs the parent's `NOT NULL` on `x` to be attached.
    let own = format!("{h}{}", if named { "ALTER TABLE h ALTER x SET NOT NULL;\n" } else { "" }) + own_names(named);
    for (users, desired, expected) in [
        (
            "CREATE TABLE users (id int);",
            "-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int);",
            "ALTER TABLE public.users RENAME TO accounts",
        ),
        ("CREATE TABLE users (id int);", "CREATE TABLE users (id int, n int);", "ALTER TABLE public.users ADD COLUMN n integer"),
    ] {
        let db = target(&format!("{own}{users}"));
        let before = names(&db, "%");
        let (shadow, _keep) = shadow();
        assert_eq!(save_and_apply(&db, &File::new(&format!("{own}{desired}")), &shadow), [expected]);
        assert_eq!(names(&db, "%"), before);
    }
}

/// The first plan into an empty database gives a partition's own constraint its name, with no second diff.
#[test]
fn a_partitions_own_name_is_in_the_first_plan() {
    let db = TestDb::new();
    let to = File::new(
        "CREATE TABLE p (id int, w int) PARTITION BY RANGE (id);\n\
         CREATE TABLE c (id int, w int CONSTRAINT w_required NOT NULL);\n\
         ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n",
    );
    let (shadow, _keep) = shadow();
    save_and_apply(&db, &to, &shadow);
    let (named, names) = names(&db, "c");
    assert_eq!(names, if named { &["w_required"][..] } else { &[] });
}
