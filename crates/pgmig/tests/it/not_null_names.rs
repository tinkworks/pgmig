//! The names of `NOT NULL` constraints (Postgres 18) through the ways a plan is made: with a shadow that is not
//! the target's version, from a saved plan, and where Postgres cannot rename one. What is planned for each
//! kind of change is in the corpus.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::api::{self, ApplySavedRequest, DiffRequest, SchemaPlanRequest};
use pgmig::{ApplyOptions, ChangeKind, DownOptions, DownTarget, Expected, Options, ShadowSpec, Source};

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

/// `migrate diff` with the renames, for databases that ran every migration on Postgres 18.
fn renaming() -> Options {
    Options { rename_not_null: true, ..Options::default() }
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

/// Saves the plan (verified) and applies it, which compares the result with what the plan was to make.
fn apply_verified(db: &TestDb, to: &File, shadow: &ShadowSpec) -> Vec<String> {
    let plan = api::schema_plan(&SchemaPlanRequest {
        target: db.conninfo.clone(),
        desired: to.source(),
        shadow: shadow.clone(),
        options: Options::default(),
        verify: true,
    })
    .expect("plan");
    api::apply_saved(&ApplySavedRequest { target: db.conninfo.clone(), plan: plan.clone(), policy: Default::default() }).expect("apply");
    plan.plan.statements
}

/// [`apply_verified`], and expects nothing left to change.
fn save_and_apply(db: &TestDb, to: &File, shadow: &ShadowSpec) -> Vec<String> {
    let statements = apply_verified(db, to, shadow);
    let left = diff(db, to, shadow, Options::default()).changes;
    assert!(left.is_empty(), "{left:?}");
    statements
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
        let res = pgmig::migrate_diff(&dir, &format!("step{i}"), &to.source(), &ShadowSpec::Pgmem, &renaming()).expect("migrate diff");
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

/// A migration directory, removed on drop.
struct Migrations(PathBuf);

impl Migrations {
    fn new(files: &[(&str, &str)]) -> Migrations {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("pgmig-not-null-names-it-{}-migrations-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = Migrations(std::env::temp_dir().join(name));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).expect("create dir");
        for (name, sql) in files {
            std::fs::write(dir.0.join(name), sql).expect("write migration");
        }
        pgmig::migrate_hash(&dir.0).expect("hash");
        dir
    }

    fn apply(&self, db: &TestDb) {
        pgmig::migrate_apply(&db.conninfo, &self.0, &ApplyOptions::default()).expect("migrate apply");
    }
}

impl Drop for Migrations {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Migrations that leave names a new database would not give: `users_id_not_null` on `accounts`, and that of `p`
/// on its partition.
const HISTORY: [(&str, &str); 2] = [
    (
        "1_first.sql",
        "CREATE TABLE users (id int NOT NULL);\nCREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);\n\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n",
    ),
    ("2_second.sql", "ALTER TABLE users RENAME TO accounts;\n"),
];

/// Gives a database [`HISTORY`] ran on the names it has when that was before Postgres 18 and it was upgraded since:
/// `pg_upgrade` and a restored dump make every table by itself, with the default names, and attach the partitions.
fn upgraded(db: &TestDb) {
    if names(db, "%").0 {
        db.connect()
            .batch(
                "ALTER TABLE accounts RENAME CONSTRAINT users_id_not_null TO accounts_id_not_null;\n\
                 ALTER TABLE p DETACH PARTITION c;\nALTER TABLE c RENAME CONSTRAINT p_id_not_null TO c_id_not_null;\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);",
            )
            .expect("upgrade");
        assert_eq!(names(db, "c").1, ["c_id_not_null"]);
    }
}

/// What `migrate diff` writes runs on a database that was upgraded to Postgres 18 and on one that ran every
/// migration there, whose names differ: it renames none unless it is told to.
#[test]
fn a_migration_runs_on_an_upgraded_database() {
    let accounts = "CREATE TABLE accounts (id int NOT NULL);\n";
    let p = "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);\n";
    let c = "CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n";
    // Names the constraint of `id` has in one of the databases, for a new column.
    let held = "CREATE TABLE accounts (id int CONSTRAINT id_required NOT NULL, a int CONSTRAINT users_id_not_null NOT NULL, \
                b int CONSTRAINT accounts_id_not_null NOT NULL, n int CONSTRAINT n_required NOT NULL);\n";
    let held_by_partition = p.replace("NOT NULL)", "NOT NULL, a int CONSTRAINT c_id_not_null NOT NULL)");
    for (name, desired, plan) in [
        ("detach", format!("{accounts}{p}CREATE TABLE c (id int NOT NULL);\n"), &["ALTER TABLE public.p DETACH PARTITION public.c"][..]),
        (
            "hint",
            format!("-- pgmig:rename table public.p q\n{accounts}{}{}", p.replace("TABLE p", "TABLE q"), c.replace("OF p", "OF q")),
            &["ALTER TABLE public.p RENAME TO q"],
        ),
        ("written", format!("{}{p}{c}", accounts.replace("int", "int CONSTRAINT id_required")), &[]),
        (
            "added",
            format!("{held}{p}{c}"),
            &[
                "ALTER TABLE public.accounts ADD COLUMN a integer NOT NULL",
                "ALTER TABLE public.accounts ADD COLUMN b integer NOT NULL",
                "ALTER TABLE public.accounts ADD COLUMN n integer CONSTRAINT n_required NOT NULL",
            ],
        ),
        ("added to a parent", format!("{accounts}{held_by_partition}{c}"), &["ALTER TABLE public.p ADD COLUMN a integer NOT NULL"]),
    ] {
        let dir = Migrations::new(&HISTORY);
        let dbs = [TestDb::new(), TestDb::new()];
        dbs.iter().for_each(|db| dir.apply(db));
        upgraded(&dbs[1]);
        let (shadow, _keep) = shadow();
        let to = File::new(&desired);
        let res = pgmig::migrate_diff_with(&dir.0, "next", &to.source(), &shadow, &Options::default(), None, true)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        // An older server has no names, so none is held or left out there.
        if names(&dbs[0], "%").0 {
            assert_eq!(res.plan.statements, plan, "{name}");
        }
        for db in &dbs {
            pgmig::migrate_apply(&db.conninfo, &dir.0, &ApplyOptions::default()).unwrap_or_else(|e| panic!("{name}: {e}\n{}", res.sql));
        }
    }
}

/// An upgraded database is as its history says, whatever the names: `drift check` finds nothing, and `migrate
/// down` is not refused. What the plan of the down renames is there.
#[test]
fn an_upgraded_database_has_not_drifted_from_its_history() {
    let dir = Migrations::new(&HISTORY);
    let db = TestDb::new();
    dir.apply(&db);
    upgraded(&db);
    let (shadow, _keep) = shadow();
    let nothing = File::new("SELECT 1;\n");
    let merged = Source::Merged(vec![Source::Merged(vec![Source::Migrations(dir.0.clone())]), nothing.source()]);
    for expected in [Expected::Applied(dir.0.clone()), Expected::Source(Source::Migrations(dir.0.clone())), Expected::Source(merged)] {
        let found = pgmig::drift_check(&db.conninfo, &expected, &shadow, &Options::default()).expect("drift check");
        assert!(!found.drifted, "{found:?}");
    }
    let down = DownOptions { to: DownTarget::Steps(1), allow_irreversible: true, no_checks: true, ..DownOptions::default() };
    let done = pgmig::migrate_down(&db.conninfo, &dir.0, &shadow, &Options::default(), &down).expect("migrate down");
    assert!(done.applied && done.blockers.is_empty(), "{done:?}");
    // It can go up again.
    dir.apply(&db);
}

/// `schema diff` finds nothing between a directory and the schema its last `migrate diff` was written for, in
/// either direction and with the directory merged with another source, though the names differ. It finds them when
/// asked, and from a database, where the renames run.
#[test]
fn a_directory_matches_its_schema_after_a_rename() {
    for (name, first, desired) in [
        (
            "table",
            "CREATE TABLE users (id int NOT NULL);\n",
            "-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int NOT NULL);\n",
        ),
        (
            "column",
            "CREATE TABLE users (id int NOT NULL);\n",
            "-- pgmig:rename column public.users.id uid\nCREATE TABLE users (uid int NOT NULL);\n",
        ),
        (
            "detach",
            "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);\nCREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n",
            "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);\nCREATE TABLE c (id int NOT NULL);\n",
        ),
    ] {
        let dir = Migrations::new(&[("20260101000000_first.sql", first)]);
        let to = File::new(desired);
        let migrate = || {
            let (shadow, _keep) = shadow();
            pgmig::migrate_diff(&dir.0, "next", &to.source(), &shadow, &Options::default()).unwrap_or_else(|e| panic!("{name}: {e}"))
        };
        assert_eq!(migrate().plan.statements.len(), 1, "{name}");
        assert!(migrate().plan.is_empty(), "{name}");

        let schema_diff = |from: &Source, to: &Source, options: &Options| {
            let (shadow, _keep) = shadow();
            pgmig::schema_diff(from, to, &shadow, options).unwrap_or_else(|e| panic!("{name}: {e}")).to_sql()
        };
        let replay = Source::Migrations(dir.0.clone());
        let nothing = File::new("SELECT 1;\n");
        let merged = Source::Merged(vec![replay.clone(), nothing.source()]);
        for (from, to) in [(&replay, &to.source()), (&merged, &to.source()), (&to.source(), &replay)] {
            assert_eq!(schema_diff(from, to, &Options::default()), "", "{name}: {from:?}");
        }

        let db = TestDb::new();
        dir.apply(&db);
        let named = names(&db, "%").0;
        assert_eq!(schema_diff(&replay, &to.source(), &renaming()).contains(" RENAME CONSTRAINT "), named, "{name}");
        let live = Source::Database(db.conninfo.clone());
        let plan = schema_diff(&live, &to.source(), &Options::default());
        assert_eq!(plan.contains(" RENAME CONSTRAINT "), named, "{name}: {plan}");
        db.connect().batch(&plan).unwrap_or_else(|e| panic!("{name}: {e}\n{plan}"));
        assert_eq!(schema_diff(&live, &to.source(), &Options::default()), "", "{name}");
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

/// A sub-partition that has its grandparent's name while its parent has another: renaming the parent's in the copy
/// renames its partitions' too, and theirs are then to be put back.
#[test]
fn a_sub_partitions_name_is_not_lost_with_its_parents_in_the_copy() {
    let state = "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);\n\
                 CREATE TABLE g PARTITION OF p FOR VALUES FROM (1) TO (5);\n\
                 ALTER TABLE p DETACH PARTITION g;\n\
                 CREATE TABLE c (id int NOT NULL) PARTITION BY RANGE (id);\n\
                 ALTER TABLE c ATTACH PARTITION g FOR VALUES FROM (1) TO (5);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n";
    let detached = "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);\n\
                    CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10) PARTITION BY RANGE (id);\n\
                    CREATE TABLE g (id int NOT NULL);\n";
    for (users, desired) in
        [("", ""), ("CREATE TABLE users (id int);", "-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int);")]
    {
        let db = target(&format!("{state}{users}"));
        let (shadow, _keep) = shadow();
        save_and_apply(&db, &File::new(&format!("{detached}{desired}")), &shadow);
        let (named, names) = names(&db, "g");
        assert_eq!(names, if named { &["g_id_not_null"][..] } else { &[] });
    }
}

/// The baseline of a database makes the names its partitions have, so the migrations after it, which are written
/// against a replay of it, run on that database.
#[test]
fn migrations_after_a_baseline_find_the_names_of_the_database() {
    let state = "CREATE TABLE p (id int NOT NULL, w int) PARTITION BY RANGE (id);\n\
                 CREATE TABLE c (id int NOT NULL, w int CONSTRAINT w_required NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n";
    let detached = "CREATE TABLE p (id int NOT NULL, w int) PARTITION BY RANGE (id);\n\
                    CREATE TABLE c (id int NOT NULL, w int CONSTRAINT w_required NOT NULL);\n";
    let written = state.replacen("id int NOT NULL", "id int CONSTRAINT id_required NOT NULL", 1);
    for (case, desired) in [("detached", detached), ("written", &written), ("same", state)].into_iter().enumerate() {
        let (name, desired) = desired;
        let db = target(state);
        let dir = std::env::temp_dir().join(format!("pgmig-not-null-names-it-{}-baseline-{case}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        pgmig::migrate_baseline(&dir, "base", &db.conninfo, &Options::default()).expect("baseline");
        let (shadow, _keep) = shadow();
        let to = File::new(desired);
        let res = pgmig::migrate_diff(&dir, "next", &to.source(), &shadow, &renaming()).expect("migrate diff");
        std::fs::remove_dir_all(&dir).expect("remove dir");
        assert_eq!(res.plan.is_empty(), name != "detached", "{name}: {}", res.sql);
        db.connect().batch(&res.sql).unwrap_or_else(|e| panic!("{name}: {e}\n{}", res.sql));
        let (named, names) = names(&db, "c");
        assert_eq!(names, if named { &["c_id_not_null", "w_required"][..] } else { &[] }, "{name}");
    }
}

/// Keys and a replica identity on a partition's own `NOT NULL` columns, which cannot be dropped then: with a
/// partition under it that has the same name, and with the server's name on another table.
#[test]
fn a_partitions_own_key_keeps_its_not_null() {
    let states = [
        "CREATE TABLE p (id int, w int) PARTITION BY RANGE (id);\n\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10) PARTITION BY RANGE (w);\n\
         ALTER TABLE c ADD PRIMARY KEY (w);\n\
         CREATE TABLE g PARTITION OF c FOR VALUES FROM (1) TO (10);\n",
        "CREATE TABLE p (id int, w int) PARTITION BY RANGE (id);\n\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n\
         ALTER TABLE c ADD CONSTRAINT c_old_pkey PRIMARY KEY (w);\n\
         ALTER TABLE c RENAME TO c_old;\n\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (10) TO (20);\n\
         ALTER TABLE c ADD PRIMARY KEY (w);\n",
        "CREATE TABLE p (id int, w int) PARTITION BY RANGE (id);\n\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n\
         ALTER TABLE c ALTER w SET NOT NULL;\n\
         CREATE UNIQUE INDEX c_old_w ON c (w);\n\
         ALTER TABLE c REPLICA IDENTITY USING INDEX c_old_w;\n\
         ALTER TABLE c RENAME TO c_old;\n\
         CREATE TABLE c PARTITION OF p FOR VALUES FROM (10) TO (20);\n\
         ALTER TABLE c ALTER w SET NOT NULL;\n\
         CREATE UNIQUE INDEX c_w ON c (w);\n\
         ALTER TABLE c REPLICA IDENTITY USING INDEX c_w;\n",
    ];
    for (case, state) in states.into_iter().enumerate() {
        let db = target(&format!("{state}CREATE TABLE users (id int);"));
        let dir = std::env::temp_dir().join(format!("pgmig-not-null-names-it-{}-key-{case}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = pgmig::migrate_baseline(&dir, "base", &db.conninfo, &Options::default()).expect("baseline");
        let written = std::fs::read_to_string(&base.path).expect("read");
        let (replay, _keep) = shadow();
        let replayed = pgmig::load_model(&Source::Migrations(dir.clone()), &replay).unwrap_or_else(|e| panic!("{case}: {e}\n{written}"));
        std::fs::remove_dir_all(&dir).expect("remove dir");
        assert_eq!(replayed, pgmig::inspect(&mut db.connect()).expect("inspect"), "{case}:\n{written}");
        // The copy that hints and `--verify` use.
        let (copy, _keep) = shadow();
        let to = File::new(&format!("{state}-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int);\n"));
        assert_eq!(save_and_apply(&db, &to, &copy), ["ALTER TABLE public.users RENAME TO accounts"], "{case}");
    }
}

/// The server's name for a table's constraint that something else in the schema has too: the copy of the current
/// state and a baseline make the other one first, and the server would then pick another name for the table's.
#[test]
fn a_name_that_two_constraints_have_is_kept_by_both() {
    let states = [
        // As left by a table that was renamed without its constraint, and its replacement.
        "CREATE TABLE accounts (id int CONSTRAINT users_id_not_null NOT NULL);\n\
         CREATE TABLE users (id int CONSTRAINT users_id_not_null NOT NULL);\n",
        // The same with a partitioned table, whose constraint cannot be renamed.
        "CREATE TABLE archived_events (id int CONSTRAINT events_id_not_null NOT NULL) PARTITION BY RANGE (id);\n\
         CREATE TABLE c (id int NOT NULL);\n\
         ALTER TABLE archived_events ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n\
         CREATE TABLE events (id int CONSTRAINT events_id_not_null NOT NULL) PARTITION BY RANGE (id);\n\
         CREATE TABLE d PARTITION OF events FOR VALUES FROM (1) TO (10);\n",
        // Another kind of constraint, and another column of the table.
        "CREATE TABLE accounts (id int CONSTRAINT users_id_not_null CHECK (id > 0));\n\
         CREATE TABLE users (a int CONSTRAINT users_b_not_null NOT NULL, b int, id int CONSTRAINT users_id_not_null NOT NULL);\n",
        // A domain's, which Postgres names like a column's.
        "CREATE TABLE users (id int NOT NULL, n int NOT NULL);\n\
         CREATE DOMAIN users_id AS int NOT NULL;\n\
         CREATE DOMAIN positive AS int CONSTRAINT users_n_not_null CHECK (VALUE > 0);\n",
    ];
    for (case, state) in states.into_iter().enumerate() {
        let db = target(&format!("{state}CREATE TABLE posts (id int);"));
        let here = pgmig::inspect(&mut db.connect()).expect("inspect");
        let dir = std::env::temp_dir().join(format!("pgmig-not-null-names-it-{}-shared-{case}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = pgmig::migrate_baseline(&dir, "base", &db.conninfo, &Options::default()).expect("baseline");
        let written = std::fs::read_to_string(&base.path).expect("read");
        let (replay, _keep) = shadow();
        let replayed = pgmig::load_model(&Source::Migrations(dir.clone()), &replay).unwrap_or_else(|e| panic!("{case}: {e}\n{written}"));
        std::fs::remove_dir_all(&dir).expect("remove dir");
        assert_eq!(replayed, here, "{case}:\n{written}");
        // The copy that hints and `--verify` use, and `--verify` without a hint.
        for (posts, expected) in [
            ("CREATE TABLE posts (id int, n int);", "ALTER TABLE public.posts ADD COLUMN n integer"),
            ("-- pgmig:rename table public.posts notes\nCREATE TABLE notes (id int, n int);", "ALTER TABLE public.posts RENAME TO notes"),
        ] {
            let db = target(&format!("{state}CREATE TABLE posts (id int);"));
            let (copy, _keep) = shadow();
            let statements = save_and_apply(&db, &File::new(&format!("{state}{posts}\n")), &copy);
            assert_eq!(statements[0], expected, "{case}");
            assert!(!statements.iter().any(|s| s.contains("CONSTRAINT")), "{case}: {statements:?}");
        }
        // And the first plan into an empty database has them, but for `c`: a new partition has its parent's.
        let empty = TestDb::new();
        let (desired, _keep) = shadow();
        save_and_apply(&empty, &File::new(&format!("{state}CREATE TABLE posts (id int);\n")), &desired);
        assert_eq!(names(&empty, "%s"), names(&db, "%s"), "{case}");
    }
}

/// A partition's default that calls a function of its row type: the function waits for the table, which must not
/// wait for the function because it lists the column for its `NOT NULL`.
#[test]
fn a_partitions_default_does_not_hold_up_the_table() {
    let state = "CREATE TABLE p (id int, w int) PARTITION BY RANGE (id);\n\
                 CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n\
                 ALTER TABLE c ALTER w SET NOT NULL;\n\
                 CREATE FUNCTION pick(c) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 1';\n\
                 ALTER TABLE c ALTER w SET DEFAULT pick(NULL::c);\n";
    let db = target(&format!("{state}CREATE TABLE users (id int);"));
    let dir = std::env::temp_dir().join(format!("pgmig-not-null-names-it-{}-default", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    pgmig::migrate_baseline(&dir, "base", &db.conninfo, &Options::default()).expect("baseline");
    let (replay, _keep) = shadow();
    let replayed = pgmig::load_model(&Source::Migrations(dir.clone()), &replay).expect("replay");
    std::fs::remove_dir_all(&dir).expect("remove dir");
    assert_eq!(replayed, pgmig::inspect(&mut db.connect()).expect("inspect"));
    let (copy, _keep) = shadow();
    let to = File::new(&format!("{state}-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int);\n"));
    assert_eq!(save_and_apply(&db, &to, &copy), ["ALTER TABLE public.users RENAME TO accounts"]);
}

/// `CREATE TABLE ... PARTITION OF` lists a column once that has an expression and a `NOT NULL` name of its own.
#[test]
fn a_partitions_own_expression_and_name_are_written_together() {
    // Postgres 15 has no expression of a partition's own.
    if !names(&TestDb::new(), "%").0 {
        return;
    }
    let db = target(
        "CREATE TABLE p (id int, g int GENERATED ALWAYS AS (id * 2) STORED NOT NULL) PARTITION BY RANGE (id);\n\
         CREATE TABLE c (id int, g int GENERATED ALWAYS AS (id * 5) STORED CONSTRAINT own NOT NULL);\n\
         ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n",
    );
    let dir = Migrations::new(&[]);
    pgmig::migrate_baseline(&dir.0, "base", &db.conninfo, &Options::default()).expect("baseline");
    let (replay, _keep) = shadow();
    let replayed = pgmig::load_model(&Source::Migrations(dir.0.clone()), &replay).expect("replay");
    assert_eq!(replayed, pgmig::inspect(&mut db.connect()).expect("inspect"));
}

/// `ADD COLUMN` is refused with a name that a constraint of the table, a partition or a child keeps, and so is a
/// rename to one: the column gets the next name that is free, and an old one keeps its own.
#[test]
fn a_name_that_stays_is_not_given_to_another_column() {
    let attached = "CREATE TABLE p (id int, name text NOT NULL) PARTITION BY RANGE (id);\n\
                    CREATE TABLE c (id int, name text NOT NULL);\n\
                    ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n\
                    ALTER TABLE p RENAME COLUMN name TO full_name;\n";
    let child = "CREATE TABLE p (id int, name text NOT NULL);\nCREATE TABLE c (name text NOT NULL) INHERITS (p);\n\
                 ALTER TABLE p RENAME COLUMN name TO full_name;\n";
    let c = "CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n";
    let by = "PARTITION BY RANGE (id)";
    let held = |constraint: &str| {
        format!(
            "CREATE TABLE p (id int) {by};\nCREATE TABLE c (id int {constraint});\n\
             ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n"
        )
    };
    let with_x = |from: &str| format!("{from}ALTER TABLE p ADD COLUMN x int CONSTRAINT x_required NOT NULL;\n");
    // The state, the desired one, and the statement that names the constraint, if one does.
    let cases = [
        (
            "the table's, which an attached partition keeps",
            attached.to_owned(),
            format!("CREATE TABLE p (id int, full_name text NOT NULL, name text NOT NULL) {by};\n{c}"),
            Some("ALTER TABLE public.p ADD COLUMN name text CONSTRAINT p_name_not_null1 NOT NULL"),
        ),
        (
            "a written name that is the same",
            attached.replace("name text NOT NULL) PARTITION", "name text CONSTRAINT foo NOT NULL) PARTITION"),
            format!("CREATE TABLE p (id int, full_name text NOT NULL, other text CONSTRAINT foo NOT NULL) {by};\n{c}"),
            Some("ALTER TABLE public.p ADD COLUMN other text CONSTRAINT p_other_not_null NOT NULL"),
        ),
        (
            "the table's, which a child keeps",
            child.to_owned(),
            "CREATE TABLE p (id int, full_name text NOT NULL, name text NOT NULL);\nCREATE TABLE c (full_name text NOT NULL) INHERITS (p);"
                .to_owned(),
            Some("ALTER TABLE public.p ADD COLUMN name text CONSTRAINT p_name_not_null1 NOT NULL"),
        ),
        (
            "a partition's",
            held("CONSTRAINT foo NOT NULL"),
            format!(
                "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL) {by};\n\
                 CREATE TABLE c (id int CONSTRAINT foo NOT NULL, x int NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n"
            ),
            Some("ALTER TABLE public.p ADD COLUMN x integer CONSTRAINT p_x_not_null NOT NULL"),
        ),
        (
            "a partition's check",
            held("CONSTRAINT foo CHECK (id > 0)"),
            format!(
                "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL) {by};\n\
                 CREATE TABLE c (id int CONSTRAINT foo CHECK (id > 0), x int NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n"
            ),
            Some("ALTER TABLE public.p ADD COLUMN x integer CONSTRAINT p_x_not_null NOT NULL"),
        ),
        (
            "a partition's check, for a column that is there",
            with_x(&held("CONSTRAINT foo CHECK (id > 0)")),
            format!(
                "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL) {by};\n\
                 CREATE TABLE c (id int CONSTRAINT foo CHECK (id > 0), x int NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n"
            ),
            None,
        ),
        (
            "a child's",
            "CREATE TABLE p (id int);\nCREATE TABLE c (own int CONSTRAINT foo NOT NULL) INHERITS (p);\n".to_owned(),
            "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL);\nCREATE TABLE c (own int CONSTRAINT foo NOT NULL, x int NOT NULL) INHERITS (p);\n"
                .to_owned(),
            Some("ALTER TABLE public.p ADD COLUMN x integer CONSTRAINT p_x_not_null NOT NULL"),
        ),
        (
            "a child's, for a column that is there",
            "CREATE TABLE p (id int, x int NOT NULL);\nCREATE TABLE c (own int CONSTRAINT foo NOT NULL) INHERITS (p);\n".to_owned(),
            "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL);\nCREATE TABLE c (own int CONSTRAINT foo NOT NULL, x int NOT NULL) INHERITS (p);\n"
                .to_owned(),
            None,
        ),
        (
            "a check the plan gives a partition",
            held(""),
            format!(
                "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL) {by};\n\
                 CREATE TABLE c (id int CONSTRAINT foo CHECK (id > 0), x int NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n"
            ),
            Some("ALTER TABLE public.p ADD COLUMN x integer CONSTRAINT p_x_not_null NOT NULL"),
        ),
        (
            "a check the plan gives a partition, for a column that is there",
            with_x(&held("")),
            format!(
                "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL) {by};\n\
                 CREATE TABLE c (id int CONSTRAINT foo CHECK (id > 0), x int NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n"
            ),
            None,
        ),
        (
            "a check of a partition the plan makes, for a column that is there",
            format!("CREATE TABLE p (id int, x int CONSTRAINT x_required NOT NULL) {by};\n"),
            format!(
                "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL) {by};\n\
                 CREATE TABLE c (id int CONSTRAINT foo CHECK (id > 0), x int NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n"
            ),
            None,
        ),
        (
            "a constraint the plan gives a child",
            "CREATE TABLE p (id int, x int NOT NULL);\nCREATE TABLE c (own int) INHERITS (p);\n".to_owned(),
            "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL);\n\
             CREATE TABLE c (own int CONSTRAINT foo NOT NULL, x int NOT NULL) INHERITS (p);\n"
                .to_owned(),
            None,
        ),
    ];
    for (name, from, to, expected) in cases {
        println!("{name}");
        let db = target(&from);
        let (shadow, _keep) = shadow();
        // pgmem does not mark the child's constraint as its parent's too when both are given the column
        // (tinkworks/pgmem#542), so the result is not compared with the plan's there.
        if postgres_dsn().is_none() && from.contains("INHERITS") && expected.is_some() {
            let plan = diff(&db, &File::new(&to), &shadow, Options::default()).plan;
            assert!(plan.statements.iter().any(|s| Some(s.as_str()) == expected), "{name}: {plan:?}");
            pgmig::apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: {e}"));
            continue;
        }
        let statements = save_and_apply(&db, &File::new(&to), &shadow);
        if names(&db, "%").0 {
            let found: Vec<&String> =
                statements.iter().filter(|s| s.starts_with("ALTER TABLE public.p ") && s.contains("CONSTRAINT")).collect();
            assert_eq!(found, expected.iter().collect::<Vec<_>>(), "{name}: {statements:?}");
        }
    }
}

/// A column is replaced: a new one takes the name of the old one, which goes. A partition keeps the old one's
/// constraint from being renamed out of the way, so its name is only free once the column is dropped.
#[test]
fn a_name_is_not_taken_from_a_column_before_it_is_dropped() {
    let from = "CREATE TABLE p (id int, ref int NOT NULL) PARTITION BY RANGE (id);\nCREATE TABLE c (id int, ref int NOT NULL);\n\
                ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n\
                ALTER TABLE p RENAME COLUMN ref TO ref_old;\nALTER TABLE p ADD COLUMN ref_new bigint NOT NULL;\n";
    let to = "CREATE TABLE p (id int, ref bigint NOT NULL) PARTITION BY RANGE (id);\n\
              CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n";
    let hinted = format!("-- pgmig:rename column public.p.ref_new ref\n{to}");
    let renamed = format!("{from}ALTER TABLE p RENAME COLUMN ref_new TO ref;\n");
    let (rename, drop) = ("ALTER TABLE public.p RENAME COLUMN ref_new TO ref", "ALTER TABLE public.p DROP COLUMN ref_old");
    for (from, desired, expected) in [(from, hinted.as_str(), vec![rename, drop]), (&renamed, to, vec![drop])] {
        let db = target(from);
        let (copy, _keep) = shadow();
        assert_eq!(apply_verified(&db, &File::new(desired), &copy), expected);
        // The next plan gives it the name, which is free now.
        let (copy, _keep) = shadow();
        let next = save_and_apply(&db, &File::new(to), &copy);
        if names(&db, "%").0 {
            assert_eq!(next, ["ALTER TABLE public.p RENAME CONSTRAINT p_ref_new_not_null TO p_ref_not_null"]);
        }
        // `migrate diff --rename-not-null` writes the same.
        let dir = Migrations::new(&[("1_first.sql", from)]);
        let (copy, _keep) = shadow();
        let res =
            pgmig::migrate_diff_with(&dir.0, "next", &File::new(desired).source(), &copy, &renaming(), None, true).expect("migrate diff");
        assert_eq!(res.plan.statements, expected);
        dir.apply(&TestDb::new());
    }
}

/// A check that goes gives its name to a column of the parent, by the second plan at the latest.
#[test]
fn a_name_is_taken_from_a_check_of_a_partition_or_child_that_goes() {
    let partitions = |x: &str, check: &str| {
        format!("CREATE TABLE p (id int{x}) PARTITION BY RANGE (id);\nCREATE TABLE c PARTITION OF p {check} FOR VALUES FROM (1) TO (10);\n")
    };
    let children = |x: &str, check: &str| format!("CREATE TABLE p (id int{x});\nCREATE TABLE c {check} INHERITS (p);\n");
    let (foo, check) = (", x int CONSTRAINT foo NOT NULL", "(CONSTRAINT foo CHECK (id > 0))");
    for (from, to) in [
        (partitions("", check), partitions(foo, "")),
        (partitions(", x int NOT NULL", check), partitions(foo, "")),
        (children("", check), children(foo, "()")),
        (children(", x int NOT NULL", check), children(foo, "()")),
    ] {
        println!("{from}{to}");
        // tinkworks/pgmem#542: the names of a child's are not its parent's there.
        if postgres_dsn().is_none() && from.contains("INHERITS") {
            continue;
        }
        let db = target(&from);
        let (copy, _keep) = shadow();
        apply_verified(&db, &File::new(&to), &copy);
        let (copy, _keep) = shadow();
        save_and_apply(&db, &File::new(&to), &copy);
        // pgmem does not rename a partition's with its parent's (tinkworks/pgmem#528).
        if postgres_dsn().is_some() && names(&db, "%").0 {
            assert_eq!(names(&db, "%").1, ["foo", "foo"]);
        }
    }
}

/// A column that is added takes the name a renamed one has, while the same plan detaches, attaches or drops a
/// partition of the table: the rename still comes first.
#[test]
fn a_name_is_freed_for_a_new_column_while_partitions_come_and_go() {
    let table = |columns: &str| format!("CREATE TABLE p (id int{columns}) PARTITION BY RANGE (id);\n");
    let c1 = "CREATE TABLE c1 PARTITION OF p FOR VALUES FROM (1) TO (10);\n";
    let c2 = "CREATE TABLE c2 PARTITION OF p FOR VALUES FROM (10) TO (20);\n";
    let moved = c2.replace("(10) TO (20)", "(20) TO (30)");
    let rename = "ALTER TABLE p RENAME COLUMN name TO full_name;\n";
    let old = table(", name text NOT NULL");
    let new = table(", full_name text NOT NULL, name text NOT NULL");
    let alone = "CREATE TABLE c2 (id int, full_name text CONSTRAINT p_full_name_not_null NOT NULL);\n";
    let both = format!("{old}{c1}{c2}{rename}");
    for (name, from, to) in [
        ("dropped", both.clone(), format!("{new}{c1}")),
        ("detached", both.clone(), format!("{new}{c1}{alone}")),
        ("attached", format!("{old}{c1}{rename}{alone}"), format!("{new}{c1}{c2}")),
        ("bound again", both, format!("{new}{c1}{moved}")),
    ] {
        println!("{name}");
        let dir = Migrations::new(&[("1_first.sql", &from)]);
        let (copy, _keep) = shadow();
        let (server, to) = (names(&TestDb::new(), "%").0, File::new(&to));
        let res = pgmig::migrate_diff_with(&dir.0, "next", &to.source(), &copy, &renaming(), None, true).expect("migrate diff");
        if server {
            let statements = &res.plan.statements;
            let at =
                |sql: &str| statements.iter().position(|s| s.starts_with(sql)).unwrap_or_else(|| panic!("{name}: {sql}: {statements:?}"));
            let renamed = at("ALTER TABLE public.p RENAME CONSTRAINT p_name_not_null TO p_full_name_not_null");
            assert!(renamed < at("ALTER TABLE public.p ADD COLUMN name text"), "{name}: {statements:?}");
        }
        // A target on pgmem would still have the old name on the partitions (tinkworks/pgmem#528).
        if postgres_dsn().is_none() {
            continue;
        }
        dir.apply(&TestDb::new());
        let db = target(&from);
        let (copy, _keep) = shadow();
        assert_eq!(save_and_apply(&db, &to, &copy), res.plan.statements);
    }
}

/// A column that is added takes the name a renamed one has, and a new constraint uses both: the rename comes first,
/// then the column, then the constraint.
#[test]
fn a_new_constraint_uses_a_renamed_column_and_its_replacement() {
    let rename = "ALTER TABLE t RENAME COLUMN id TO old_id;\n";
    let plain = format!("CREATE TABLE t (id int NOT NULL);\n{rename}");
    let keyed = format!("CREATE TABLE t (id int PRIMARY KEY);\n{rename}");
    let by = " PARTITION BY RANGE (old_id)";
    let part = "CREATE TABLE c PARTITION OF t FOR VALUES FROM (1) TO (10);\n";
    let parts = format!("CREATE TABLE t (id int NOT NULL) PARTITION BY RANGE (id);\n{part}{rename}");
    for (name, from, constraint, partitioned) in [
        ("unique", &plain, "UNIQUE (id, old_id)", false),
        ("primary key", &plain, "PRIMARY KEY (id, old_id)", false),
        ("another primary key", &keyed, "PRIMARY KEY (id, old_id)", false),
        ("check", &plain, "CHECK (id > old_id)", false),
        ("unique, partitioned", &parts, "UNIQUE (id, old_id)", true),
        ("check, partitioned", &parts, "CHECK (id > old_id)", true),
    ] {
        println!("{name}");
        // A target on pgmem would still have the old name on the partitions (tinkworks/pgmem#528).
        if partitioned && postgres_dsn().is_none() {
            continue;
        }
        let (by, part) = if partitioned { (by, part) } else { ("", "") };
        let to = File::new(&format!("CREATE TABLE t (old_id int NOT NULL, id int NOT NULL, {constraint}){by};\n{part}"));
        let db = target(from);
        let (copy, _keep) = shadow();
        save_and_apply(&db, &to, &copy);
        if names(&db, "t").0 {
            assert_eq!(names(&db, "t").1, ["t_id_not_null", "t_old_id_not_null"], "{name}");
        }
    }
}

/// With `SET NOT NULL` or the column's rename skipped, the rename of the constraint is too: it would not be there, or
/// not be the renamed column's.
#[test]
fn a_rename_is_skipped_with_what_it_needs() {
    for (name, from, to, kind) in [
        ("set not null", "CREATE TABLE t (a int);", "CREATE TABLE t (a int CONSTRAINT x NOT NULL);", ChangeKind::SetNotNull),
        (
            "rename column",
            "CREATE TABLE t (a int NOT NULL);",
            "-- pgmig:rename column public.t.a b\nCREATE TABLE t (b int NOT NULL);",
            ChangeKind::RenameColumn,
        ),
    ] {
        let db = target(from);
        let (copy, _keep) = shadow();
        let options = Options { skip: [kind].into(), ..Options::default() };
        let plan = diff(&db, &File::new(to), &copy, options).plan;
        assert!(plan.statements.is_empty(), "{name}: {:?}", plan.statements);
    }
}

/// `SET NOT NULL` on a child or partition, or a partition that is made with what its parent still has, puts a name in
/// the way of a rename: the rename waits, and every statement runs.
#[test]
fn a_rename_waits_for_a_name_on_a_child_or_partition() {
    let q = |set: &str| format!("CREATE TABLE q (y int{set});\n");
    let required = " CONSTRAINT y_required NOT NULL";
    let p = |columns: &str| format!("CREATE TABLE p (id int{columns}) PARTITION BY RANGE (id);\n");
    let c = |columns: &str| format!("CREATE TABLE c PARTITION OF p{columns} FOR VALUES FROM (1) TO (10);\n");
    let k = "CREATE TABLE k (m int) INHERITS (q);\n";
    let z = "CREATE TABLE z (m int) INHERITS (q);\n";
    for (name, from, to) in [
        ("a child set before its parent", format!("{}{k}", q("")), format!("{}{k}", q(required))),
        ("a child set after its parent", format!("{}{z}", q("")), format!("{}{z}", q(required))),
        (
            "a grandchild",
            format!("{}{z}CREATE TABLE g () INHERITS (z);\n", q("")),
            format!("{}{z}CREATE TABLE g () INHERITS (z);\n", q(required)),
        ),
        ("a new child", q(""), format!("{}{k}", q(required))),
        ("a new partition has a column that goes", p(", x int, y int NOT NULL"), {
            format!("{}{}", p(", x int"), c(" (x CONSTRAINT p_y_not_null NOT NULL)"))
        }),
        (
            "a partition's own is given the name",
            format!("{}{}", p(", x int"), c("")),
            format!("{}{}", p(" CONSTRAINT c_x_not_null NOT NULL, x int"), c(" (x NOT NULL)")),
        ),
        (
            "a new partition's own is given the name",
            p(", x int"),
            format!("{}{}", p(" CONSTRAINT c_x_not_null NOT NULL, x int"), c(" (x NOT NULL)")),
        ),
    ] {
        println!("{name}");
        // tinkworks/pgmem#542, and tinkworks/pgmem#528: a child's or partition's names are not its parent's there.
        if postgres_dsn().is_none() {
            continue;
        }
        plans_converge(0, &from, &to, &target(&from));
    }
}

/// A column is to have the name that `SET NOT NULL` gives another one: it goes to that one first, and from there
/// to the name it is to have, or the column waits for the next plan.
#[test]
fn a_name_that_set_not_null_gives_is_passed_on() {
    let (a, b) = (" CONSTRAINT x NOT NULL", " CONSTRAINT t_a_not_null NOT NULL");
    let t = |a: &str, b: &str| format!("CREATE TABLE t (a int{a}, b int{b});\n");
    let traded = t(" CONSTRAINT t_b_not_null NOT NULL", b);
    let by = "PARTITION BY RANGE (id)";
    let c = "CREATE TABLE c PARTITION OF t FOR VALUES FROM (1) TO (10);\n";
    let parts = |a: &str, b: &str| format!("CREATE TABLE t (id int, a int{a}, b int{b}) {by};\n{c}");
    // A partition's own, which its parent's columns do not have.
    let own = |set: &str| {
        format!("CREATE TABLE p (id int, a int, b int) {by};\nCREATE TABLE t PARTITION OF p FOR VALUES FROM (1) TO (10);\n{set}")
    };
    let other = "CREATE TABLE a (n int CONSTRAINT t_a_not_null NOT NULL);\n";
    // The state, the desired one, and whether one plan is enough.
    for (name, from, to, once) in [
        ("one is set", t("", " NOT NULL"), t(a, b), true),
        ("both are set", t("", ""), t(a, b), true),
        ("they trade", t("", " NOT NULL"), traded.clone(), true),
        ("both are set and trade", t("", ""), traded, true),
        ("a partitioned table's", parts("", " NOT NULL"), parts(a, b), false),
        (
            "a partition's own",
            own("ALTER TABLE t ALTER b SET NOT NULL;\n"),
            own("ALTER TABLE t ADD CONSTRAINT x NOT NULL a;\nALTER TABLE t ADD CONSTRAINT t_a_not_null NOT NULL b;\n"),
            false,
        ),
        ("another table is given it", t("", " NOT NULL"), format!("{other}{}", t(a, b)), false),
        ("another table has it", format!("{other}{}", t("", " NOT NULL")), format!("{other}{}", t(a, b)), false),
        (
            "with a new column",
            t("", " NOT NULL"),
            "CREATE TABLE t (a int CONSTRAINT x NOT NULL, b int CONSTRAINT t_a_not_null NOT NULL, d int CONSTRAINT t_b_not_null NOT NULL);\n"
                .to_owned(),
            false,
        ),
    ] {
        println!("{name}");
        // Only Postgres 18 takes a `NOT NULL` as a table constraint.
        if to.contains("ADD CONSTRAINT") && !names(&TestDb::new(), "%").0 {
            continue;
        }
        let (db, to) = (target(&from), File::new(&to));
        if once {
            let (copy, _keep) = shadow();
            save_and_apply(&db, &to, &copy);
            continue;
        }
        for _ in 0..2 {
            let (copy, _keep) = shadow();
            let plan = diff(&db, &to, &copy, Options::default()).plan;
            pgmig::apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: {e}\n{plan:?}"));
        }
        let (copy, _keep) = shadow();
        let left = diff(&db, &to, &copy, Options::default()).changes;
        assert!(left.is_empty(), "{name}: {left:?}");
    }
}

/// The name `SET NOT NULL` would give a column is the default one of a column that the same plan makes, or sets `NOT
/// NULL`, in another table. That one may get it first, so the plan does not rename the constraint from that name.
#[test]
fn a_default_name_that_another_table_gets_is_not_renamed() {
    let user = |role: &str| format!("CREATE TABLE \"user\" (id int PRIMARY KEY, role_id int{role});\n");
    let numbered = " CONSTRAINT user_role_id_not_null1 NOT NULL";
    let role = "CREATE TABLE user_role (id int PRIMARY KEY);\n";
    let by = " PARTITION BY RANGE (id)";
    let part = "CREATE TABLE user_part PARTITION OF user_role FOR VALUES FROM (1) TO (10);\n";
    // The state, the desired one, and whether one plan is enough.
    for (name, from, to, once) in [
        ("a new table", user(""), format!("{role}{}", user(" NOT NULL REFERENCES user_role")), true),
        ("a new table, both names written", user(""), format!("{role}{}", user(numbered)), true),
        ("a new partitioned table", user(""), format!("CREATE TABLE user_role (id int NOT NULL){by};\n{part}{}", user(numbered)), true),
        (
            "a new column",
            format!("CREATE TABLE user_role (n int);\n{}", user("")),
            format!("CREATE TABLE user_role (n int, id int NOT NULL);\n{}", user(numbered)),
            true,
        ),
        (
            "a column that is set too",
            format!("CREATE TABLE user_role (id int);\n{}", user("")),
            format!("CREATE TABLE user_role (id int NOT NULL);\n{}", user(numbered)),
            false,
        ),
        (
            "a column of the table is to have it",
            "CREATE TABLE \"user\" (role_id int, b int NOT NULL);\n".to_owned(),
            format!("{role}CREATE TABLE \"user\" (role_id int CONSTRAINT x NOT NULL, b int CONSTRAINT user_role_id_not_null NOT NULL);\n"),
            false,
        ),
    ] {
        println!("{name}");
        let (db, to) = (target(&from), File::new(&to));
        if once {
            let (copy, _keep) = shadow();
            save_and_apply(&db, &to, &copy);
            continue;
        }
        for _ in 0..2 {
            let (copy, _keep) = shadow();
            let plan = diff(&db, &to, &copy, Options::default()).plan;
            pgmig::apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: {e}\n{plan:?}"));
        }
        let (copy, _keep) = shadow();
        let left = diff(&db, &to, &copy, Options::default()).changes;
        assert!(left.is_empty(), "{name}: {left:?}");
    }
}

/// A plan that leaves a name to the next one is verified, and applied as saved: the difference is not taken for a
/// mistake. So is the plan for the name.
#[test]
fn a_name_left_to_the_next_plan_is_not_a_failure() {
    let user = |role: &str| format!("CREATE TABLE \"user\" (id int PRIMARY KEY, role_id int{role});\n");
    let role = "CREATE TABLE user_role (id int PRIMARY KEY);\n";
    for (name, from, to) in [
        ("another table has it", format!("{role}{}", user("")), format!("{}{role}", user(" NOT NULL"))),
        (
            "two tables are given it",
            "CREATE TABLE t (x_y int);\nCREATE TABLE t_x (y int);\n".to_owned(),
            "CREATE TABLE t (x_y int CONSTRAINT n1 NOT NULL);\nCREATE TABLE t_x (y int CONSTRAINT n2 NOT NULL);\n".to_owned(),
        ),
        (
            "a column of the table is to have it",
            "CREATE TABLE t (a int, b int);\n".to_owned(),
            "CREATE TABLE t (a int CONSTRAINT n1 NOT NULL, b int CONSTRAINT t_a_not_null NOT NULL, d int);\n".to_owned(),
        ),
    ] {
        println!("{name}");
        let (db, desired) = (target(&from), File::new(&to));
        let (copy, _keep) = shadow();
        let plan = apply_verified(&db, &desired, &copy);
        assert!(!plan.is_empty());
        let next = apply_verified(&db, &desired, &copy);
        if names(&db, "%").0 {
            assert!(!next.is_empty() && next.iter().all(|s| s.contains("RENAME CONSTRAINT")), "{next:?}");
        }
        assert!(diff(&db, &desired, &copy, Options::default()).changes.is_empty());

        let dir = Migrations::new(&[("1_first.sql", &from)]);
        let written = |name| pgmig::migrate_diff_with(&dir.0, name, &desired.source(), &copy, &renaming(), None, true).expect(name).written;
        assert!(!written("second").is_empty());
        written("third");
        assert!(written("fourth").is_empty());
        dir.apply(&TestDb::new());
    }
}

/// The verification still finds a rename that is missing from a plan.
#[test]
fn a_rename_that_is_missing_fails_the_verification() {
    let db = target("CREATE TABLE t (a int, b int)");
    if !names(&db, "%").0 {
        return;
    }
    let to = File::new("CREATE TABLE t (a int CONSTRAINT n1 NOT NULL, b int);\n");
    let (copy, _keep) = shadow();
    let mut plan = diff(&db, &to, &copy, Options::default()).plan;
    assert!(plan.statements.pop().is_some_and(|s| s.contains("RENAME CONSTRAINT")));
    let err = pgmig::schema_verify(&db.conninfo, &to.source(), &plan, &copy, &Options::default()).expect_err("not renamed");
    assert!(err.to_string().contains("rename_not_null public.t.t_a_not_null"), "{err}");
}

/// A partition's own name for a column that the plan adds to its parent is in the first plan.
#[test]
fn a_partitions_own_name_for_a_new_column_is_planned() {
    let p = |b: &str| format!("CREATE TABLE p (id int{b}) PARTITION BY RANGE (id);\n");
    let c = |own: &str| format!("CREATE TABLE c1 PARTITION OF p {own}FOR VALUES FROM (0) TO (10);\n");
    let db = target(&format!("{}{}", p(""), c("")));
    let to = File::new(&format!("{}{}", p(", b int"), c("(b CONSTRAINT zz NOT NULL) ")));
    let (copy, _keep) = shadow();
    let plan = save_and_apply(&db, &to, &copy);
    let rename = "ALTER TABLE public.c1 RENAME CONSTRAINT c1_b_not_null TO zz";
    assert_eq!(plan.iter().any(|s| s == rename), names(&db, "%").0, "{plan:?}");
}

/// Plans that recreate the function a generated column of partitioned table `u` calls. Each case has the column's
/// `NOT NULL` and what partition `u1` has of its own, before and after; `at_once` when one plan is to be enough.
fn own_names_on_a_recreated_column(cases: &[[&str; 4]], at_once: bool) {
    let sql = |result: &str, g: &str, own: &str, under: bool| {
        let own = if own.is_empty() { String::new() } else { format!("({own}) ") };
        format!(
            "CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';\n\
             CREATE TABLE u (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED{g}) PARTITION BY RANGE (id);\n\
             CREATE TABLE u1 PARTITION OF u {own}FOR VALUES FROM (0) TO (10){};\n",
            if under { " PARTITION BY RANGE (id);\nCREATE TABLE u11 PARTITION OF u1 FOR VALUES FROM (0) TO (5)" } else { "" }
        )
    };
    // On pgmem a rename does not reach the partition's own partitions (tinkworks/pgmem#528).
    let trees = if postgres_dsn().is_some() { &[false, true][..] } else { &[false] };
    for (under, [g, own, new_g, new_own]) in trees.iter().flat_map(|under| cases.iter().map(|c| (*under, *c))) {
        let desired = sql("bigint", new_g, new_own, under);
        let db = target(&sql("int", g, own, under));
        let to = File::new(&desired);
        let (copy, _keep) = shadow();
        let plan = apply_verified(&db, &to, &copy);
        let left = diff(&db, &to, &copy, Options::default()).plan.statements;
        assert!(left.is_empty() || !at_once, "{own} -> {new_own}, {under}: {plan:#?} leaves {left:#?}");
        if !left.is_empty() {
            // Two names that trade places on a partition with partitions take one plan each.
            apply_verified(&db, &to, &copy);
            save_and_apply(&db, &to, &copy);
        }
        assert_eq!(names(&db, "u%"), names(&target(&desired), "u%"), "{own} -> {new_own}, {under}");
    }
}

/// The column is dropped and added again: a partition's own `NOT NULL` on it is set again, under the server's name,
/// and the same plan gives it its own.
#[test]
fn a_partitions_own_name_on_a_recreated_column_is_planned() {
    let (q, r) = ("g CONSTRAINT q NOT NULL", "g CONSTRAINT r NOT NULL");
    let default = "g CONSTRAINT u1_g_not_null NOT NULL";
    let cases = [
        ["", q, "", q],
        ["", q, "", r],
        ["", default, "", r],
        ["", q, "", default],
        // The table's own goes, and the partition's stays.
        [" CONSTRAINT q NOT NULL", "", "", q],
    ];
    own_names_on_a_recreated_column(&cases, true);
}

/// The name is another column's until its rename, or goes to another when the drop frees it, which may be after the
/// renames: what cannot have its name yet gets it from the next plan, and no plan fails.
#[test]
fn a_name_that_a_recreated_column_trades_is_left_to_the_next_plan() {
    let cases = [
        ["", "n CONSTRAINT q NOT NULL, g CONSTRAINT r NOT NULL", "", "n CONSTRAINT p NOT NULL, g CONSTRAINT q NOT NULL"],
        ["", "n CONSTRAINT p NOT NULL, g CONSTRAINT q NOT NULL", "", "n CONSTRAINT q NOT NULL, g CONSTRAINT p NOT NULL"],
        ["", "g CONSTRAINT q NOT NULL", "", "n CONSTRAINT q NOT NULL, g CONSTRAINT r NOT NULL"],
        ["", "n CONSTRAINT u1_g_not_null NOT NULL, g CONSTRAINT q NOT NULL", "", "n CONSTRAINT p NOT NULL, g CONSTRAINT q NOT NULL"],
    ];
    own_names_on_a_recreated_column(&cases, false);
}

/// A new child has a constraint with the default name of the one it has from its parent.
#[test]
fn a_new_table_is_not_given_one_name_twice() {
    let db = target("CREATE TABLE q (a int)");
    let to = File::new(
        "CREATE TABLE q (a int NOT NULL);\n\
         CREATE TABLE r (m int CONSTRAINT r_a_not_null NOT NULL) INHERITS (q);\n",
    );
    let (copy, _keep) = shadow();
    apply_verified(&db, &to, &copy);
    let (named, names) = names(&db, "r");
    if named {
        assert_eq!(names, ["r_a_not_null", "r_a_not_null1"]);
    }
}

/// `migrate diff` without the renames writes no name either that the same file gives to a partition's check.
#[test]
fn a_migration_does_not_give_a_name_twice() {
    let first = "CREATE TABLE p (id int) PARTITION BY RANGE (id);\nCREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n";
    let desired = "CREATE TABLE p (id int, x int CONSTRAINT foo NOT NULL) PARTITION BY RANGE (id);\n\
                   CREATE TABLE c (id int CONSTRAINT foo CHECK (id > 0), x int NOT NULL);\n\
                   ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\n";
    let dir = Migrations::new(&[("1_first.sql", first)]);
    let (copy, _keep) = shadow();
    let res = pgmig::migrate_diff_with(&dir.0, "next", &File::new(desired).source(), &copy, &Options::default(), None, true).expect("diff");
    let db = TestDb::new();
    if names(&db, "%").0 {
        assert!(res.plan.statements.iter().any(|s| s == "ALTER TABLE public.p ADD COLUMN x integer NOT NULL"), "{}", res.sql);
    }
    dir.apply(&db);
}

/// The copy that hints are tried on has the names of the replay, also when `migrate diff` does not compare them: a
/// new column is not given one that an attached partition has.
#[test]
fn a_hint_does_not_hide_the_name_a_partition_has() {
    let first = "CREATE TABLE p (id int NOT NULL) PARTITION BY RANGE (id);\nCREATE TABLE c (id int CONSTRAINT foo NOT NULL);\n\
                 ALTER TABLE p ATTACH PARTITION c FOR VALUES FROM (1) TO (10);\nCREATE TABLE users (id int);\n";
    let desired = "CREATE TABLE p (id int NOT NULL, x int CONSTRAINT foo NOT NULL) PARTITION BY RANGE (id);\n\
                   CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);\n";
    for users in ["CREATE TABLE users (id int);\n", "-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int);\n"] {
        let dir = Migrations::new(&[("1_first.sql", first)]);
        let to = File::new(&format!("{desired}{users}"));
        let (copy, _keep) = shadow();
        let res = pgmig::migrate_diff_with(&dir.0, "next", &to.source(), &copy, &Options::default(), None, true).expect("migrate diff");
        let db = TestDb::new();
        if names(&db, "%").0 {
            let add = "ALTER TABLE public.p ADD COLUMN x integer NOT NULL";
            assert!(res.plan.statements.iter().any(|s| s == add), "{}", res.sql);
        }
        dir.apply(&db);
        // The other plan that does not compare the names of a directory.
        let dir = Migrations::new(&[("1_first.sql", first)]);
        let (copy, _keep) = shadow();
        let plan = pgmig::schema_diff(&Source::Migrations(dir.0.clone()), &to.source(), &copy, &Options::default()).expect("diff");
        let db = TestDb::new();
        dir.apply(&db);
        db.connect().batch(&plan.to_sql()).unwrap_or_else(|e| panic!("{e}\n{}", plan.to_sql()));
    }
}

/// A partitioned table, tables under it and tables under those: each with its columns `NOT NULL` or not, under the
/// server's name or a written one, and made as a partition or attached. Names are few, so that they collide.
fn random_tree(seed: u64, keys: bool) -> String {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut pick = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    // Which columns the parent has `NOT NULL`: an attached table needs them.
    let mut table = |name: &str, parent: [bool; 2], partitioned: &str| {
        let mut names = vec!["n1", "n2", "p_a_not_null", "c1_b_not_null"];
        let mut not_null = parent;
        let mut columns = String::new();
        for (i, column) in ["a", "b"].into_iter().enumerate() {
            not_null[i] |= pick(2) == 0;
            let written = match pick(2) {
                0 => format!("CONSTRAINT {} ", names.remove(usize::try_from(pick(names.len() as u64)).expect("small"))),
                _ => String::new(),
            };
            columns += &if not_null[i] { format!(", {column} int {written}NOT NULL") } else { format!(", {column} int") };
        }
        (format!("CREATE TABLE {name} (id int{columns}){partitioned};\n"), not_null, pick(3) > 0)
    };
    let by = " PARTITION BY RANGE (id)";
    let (mut sql, root, _) = table("p", [false; 2], by);
    for i in 0..2 {
        let (child, bound) = (format!("c{i}"), format!("FOR VALUES FROM ({}) TO ({})", i * 10, i * 10 + 10));
        let (create, mut own, attached) = table(&child, root, by);
        if attached {
            sql += &create;
        } else {
            sql += &format!("CREATE TABLE {child} PARTITION OF p {bound}{by};\n");
            own = root;
        }
        let (leaf, _, leaf_attached) = table(&format!("g{i}"), own, "");
        if leaf_attached {
            sql += &format!("{leaf}ALTER TABLE {child} ATTACH PARTITION g{i} {bound};\n");
        } else {
            sql += &format!("CREATE TABLE g{i} PARTITION OF {child} {bound};\n");
        }
        if attached {
            sql += &format!("ALTER TABLE p ATTACH PARTITION {child} {bound};\n");
        }
    }
    // A table made before `p` in a plan, with the names that are the server's choice for `p`.
    if !seed.is_multiple_of(3) {
        sql += "CREATE TABLE a (a int CONSTRAINT p_a_not_null NOT NULL, b int CONSTRAINT p_b_not_null NOT NULL);\n";
    }
    if !keys {
        return sql;
    }
    // Keys, which need the `NOT NULL`s: of the whole tree, or of partitions.
    if pick(4) == 0 {
        return sql + "ALTER TABLE p ADD PRIMARY KEY (id, a);\n";
    }
    for i in 0..2 {
        match pick(4) {
            0 => sql += &format!("ALTER TABLE c{i} ADD PRIMARY KEY (id, b);\n"),
            1 => sql += &format!("ALTER TABLE g{i} ADD PRIMARY KEY (a);\n"),
            _ => {}
        }
    }
    sql
}

/// Changes to the columns of a tree from [`random_tree`]: those made on the database first, as a hint would or an
/// earlier plan did, and those in the SQL that makes the desired state. Names of columns that were there come back,
/// as do those of the constraints that stay.
fn random_columns(seed: u64) -> [(&'static str, &'static str); 2] {
    let one = [
        ("ALTER TABLE p RENAME COLUMN a TO z;\n", "ALTER TABLE p RENAME COLUMN a TO z;\nALTER TABLE p ADD COLUMN a int NOT NULL;\n"),
        (
            "ALTER TABLE p RENAME COLUMN b TO z;\n",
            "ALTER TABLE p RENAME COLUMN b TO z;\nALTER TABLE p ADD COLUMN b int CONSTRAINT n1 NOT NULL;\n",
        ),
        ("", "ALTER TABLE p DROP COLUMN a;\nALTER TABLE p ADD COLUMN y int CONSTRAINT n2 NOT NULL;\n"),
        ("", "ALTER TABLE p ADD COLUMN y int CONSTRAINT c1_b_not_null NOT NULL;\nALTER TABLE p ADD COLUMN z int CONSTRAINT n1 NOT NULL;\n"),
    ][usize::try_from(seed % 4).expect("small")];
    // A column replaced by a new one: only the drop of the old one is left.
    let replaced = (
        "ALTER TABLE p RENAME COLUMN a TO z;\nALTER TABLE p ADD COLUMN y int NOT NULL;\nALTER TABLE p RENAME COLUMN y TO a;\n",
        "ALTER TABLE p DROP COLUMN a;\nALTER TABLE p ADD COLUMN a int NOT NULL;\n",
    );
    [one, replaced]
}

/// Every statement of a plan runs, the plan makes what it says, and what it could not name the next ones do.
#[test]
fn added_columns_get_a_name_that_is_free() {
    for variant in 0..2 {
        for (seed, sql, db) in random_trees(false) {
            let (made, columns) = random_columns(seed)[variant];
            // Made apart, as a tree under other names.
            // Every other time the plan also detaches or drops a partition, or attaches one.
            let (before, after) = match seed % 8 {
                1 => ("", "ALTER TABLE p DETACH PARTITION c1;\n"),
                3 => ("", "DROP TABLE c1;\n"),
                5 => ("ALTER TABLE p DETACH PARTITION c1;\n", ""),
                7 => ("", "ALTER TABLE c1 DETACH PARTITION g1;\nDROP TABLE c0;\n"),
                _ => ("", ""),
            };
            let made = format!("{made}{before}");
            let wanted = format!("{}{columns}{after}", random_tree(seed + 2000, false));
            // A partition can have the name that a column added first would be given.
            if TestDb::new().connect().batch(&wanted).is_err() || db.connect().batch(&made).is_err() {
                continue;
            }
            plans_converge(seed, &format!("{sql}{made}"), &wanted, &db);
        }
    }
}

/// A table with three columns, `NOT NULL` or not, each with the server's name or one that can be another's, and in
/// some a table that has one of those names too, or one whose default name is that of a column of the first. Some have
/// a constraint over two of the columns.
fn random_table(seed: u64) -> String {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut pick = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % n as u64).expect("small")
    };
    let mut names = vec!["t_a_not_null", "t_b_not_null", "t_c_not_null", "t_d_not_null", "n1"];
    let mut columns = vec!["a", "b", "c", "d"];
    columns.remove(if pick(2) == 0 { 3 } else { pick(4) });
    let mut sql = Vec::new();
    for column in columns {
        sql.push(match pick(4) {
            0 => format!("{column} int"),
            1 => format!("{column} int NOT NULL"),
            _ => format!("{column} int CONSTRAINT {} NOT NULL", names.remove(pick(names.len()))),
        });
    }
    let other = match pick(6) {
        0 => "CREATE TABLE a (n int CONSTRAINT t_a_not_null NOT NULL);\n",
        1 => "CREATE TABLE z (n int CONSTRAINT t_b_not_null NOT NULL);\n",
        _ => "",
    };
    // The default names of `t.x_y` and `t_x.y` are the same.
    let column = ["x_y int", "x_y int NOT NULL", "x_y int CONSTRAINT n2 NOT NULL"][pick(3)];
    let same = ["", "CREATE TABLE t_x (n int);\n", "CREATE TABLE t_x (y int);\n", "CREATE TABLE t_x (y int NOT NULL);\n"][pick(4)];
    // A constraint over two columns.
    let over = [("a", "b"), ("b", "c"), ("c", "a")][pick(3)];
    let has = |c: &str| sql.iter().any(|s| s.starts_with(c));
    let constraint = match pick(5) {
        _ if !has(over.0) || !has(over.1) => String::new(),
        0 => format!(", UNIQUE ({}, {})", over.0, over.1),
        1 => format!(", PRIMARY KEY ({}, {})", over.0, over.1),
        2 => format!(", CHECK ({} > {})", over.0, over.1),
        _ => String::new(),
    };
    let t = format!("CREATE TABLE t ({}, {column}{constraint});\n", sql.join(", "));
    // The one that is made first has the name.
    if pick(2) == 0 { format!("{t}{other}{same}") } else { format!("{same}{t}{other}") }
}

/// `SET NOT NULL`, new columns and renames give each other's names: every statement runs.
#[test]
fn the_names_of_a_table_trade_places() {
    let count = std::env::var("PGMIG_NAMES_COUNT").ok().and_then(|n| n.parse().ok()).unwrap_or(20);
    // The last two found bugs.
    for seed in (1..=count).chain([31, 34]) {
        let (from, wanted) = (random_table(seed), random_table(seed + 100_000));
        let (db, desired) = (TestDb::new(), TestDb::new());
        // A name the server picks can be one that is written later.
        if db.connect().batch(&from).is_err() || desired.connect().batch(&wanted).is_err() {
            continue;
        }
        plans_converge(seed, &from, &wanted, &db);
    }
}

/// Plans `wanted` for `db`, made by `sql`, until nothing is left to change.
fn plans_converge(seed: u64, sql: &str, wanted: &str, db: &TestDb) {
    let to = File::new(wanted);
    let mut plans: Vec<Vec<String>> = Vec::new();
    for _ in 0..4 {
        let (shadow, _keep) = shadow();
        let request =
            SchemaPlanRequest { target: db.conninfo.clone(), desired: to.source(), shadow, options: Options::default(), verify: true };
        let plan = match api::schema_plan(&request) {
            Ok(plan) => plan,
            Err(e) if plans.is_empty() && !e.message.contains("cycle") && e.code != api::ErrorCode::VerifyFailed => {
                println!("seed {seed} is not planned: {e:?}");
                break;
            }
            Err(e) => panic!("seed {seed}: {e:?}\n{sql}\n{wanted}\n{plans:#?}"),
        };
        plans.push(plan.plan.statements.clone());
        if plan.plan.statements.is_empty() {
            break;
        }
        let request = ApplySavedRequest { target: db.conninfo.clone(), plan, policy: Default::default() };
        api::apply_saved(&request).unwrap_or_else(|e| panic!("seed {seed}: {e:?}\n{sql}\n{wanted}\n{plans:#?}"));
    }
    assert!(plans.last().is_none_or(Vec::is_empty), "seed {seed}:\n{sql}\n{wanted}\n{plans:#?}");
}

/// The trees the random tests use, and a database with each: those that Postgres can make.
fn random_trees(keys: bool) -> impl Iterator<Item = (u64, String, TestDb)> {
    let count = std::env::var("PGMIG_NAMES_COUNT").ok().and_then(|n| n.parse().ok()).unwrap_or(5);
    // The last four found bugs.
    (1..=count).chain([14, 30, 86, 115]).filter_map(move |seed| {
        let (sql, db) = (random_tree(seed, keys), TestDb::new());
        // Postgres refuses a few whose names meet when they are attached.
        db.connect().batch(&sql).ok()?;
        // pgmem gives two constraints of a table one name when a key makes the second (tinkworks/pgmem#531).
        let twice = "SELECT 1 FROM pg_constraint WHERE contype = 'n' AND connamespace = 'public'::regnamespace \
                     GROUP BY conrelid, conname HAVING count(*) > 1";
        let skipped = postgres_dsn().is_none() && !db.connect().query(twice).expect("names").is_empty();
        (!skipped).then_some((seed, sql, db))
    })
}

#[test]
fn a_replayed_baseline_has_every_name_of_the_database() {
    let dir = std::env::temp_dir().join(format!("pgmig-not-null-names-it-{}-random", std::process::id()));
    for (seed, sql, db) in random_trees(true) {
        let _ = std::fs::remove_dir_all(&dir);
        let base = pgmig::migrate_baseline(&dir, "base", &db.conninfo, &Options::default()).expect("baseline");
        let written = std::fs::read_to_string(&base.path).expect("read");
        let (shadow, _keep) = shadow();
        let replayed =
            pgmig::load_model(&Source::Migrations(dir.clone()), &shadow).unwrap_or_else(|e| panic!("seed {seed}: {e}\n{sql}\n{written}"));
        let here = pgmig::inspect(&mut db.connect()).expect("inspect");
        assert_eq!(replayed, here, "seed {seed}:\n{sql}\n{written}");
    }
    std::fs::remove_dir_all(&dir).expect("remove dir");
}

#[test]
fn a_hint_for_another_table_plans_no_names() {
    for (seed, sql, db) in random_trees(true) {
        db.connect().batch("CREATE TABLE users (id int)").expect("users");
        println!("seed {seed}:\n{sql}");
        let (shadow, _keep) = shadow();
        let to = File::new(&format!("{sql}-- pgmig:rename table public.users accounts\nCREATE TABLE accounts (id int);\n"));
        assert_eq!(save_and_apply(&db, &to, &shadow), ["ALTER TABLE public.users RENAME TO accounts"]);
    }
}

/// From one tree to another every statement runs, and what the first plan could not name the next ones do. Without
/// keys: a parent's `NOT NULL` that goes is refused while a partition's own key needs it.
#[test]
fn any_names_become_any_others() {
    for (seed, sql, db) in random_trees(false) {
        let wanted = random_tree(seed + 1000, false);
        if TestDb::new().connect().batch(&wanted).is_err() {
            continue;
        }
        plans_converge(seed, &sql, &wanted, &db);
    }
}
