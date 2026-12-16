//! The `schema_migrations(version bigint, dirty boolean)` history layout: never a managed object,
//! read for baseline and dirty checks, updated as pgmig applies files, and its advisory lock mode.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::revisions::{DEFAULT_SCHEMA, Kind, Revision, Table};
use pgmig::{
    ApplyOptions, Error, FileStatus, LockMode, MigrateApplyReport, Options, SetOptions, ShadowSpec, Source, apply, inspect, migrate_apply,
    migrate_set, schema_fingerprint, schema_plan_clean,
};

use crate::support::{TestDb, postgres_dsn};

struct Migrations(PathBuf);

impl Migrations {
    fn new(files: &[(&str, &str)]) -> Migrations {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig-sm-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        let m = Migrations(path);
        for (name, sql) in files {
            m.write(name, sql);
        }
        m
    }

    fn write(&self, name: &str, sql: &str) {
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

fn shadow() -> (ShadowSpec, Option<TestDb>) {
    match postgres_dsn() {
        None => (ShadowSpec::Pgmem, None),
        Some(_) => {
            let db = TestDb::new();
            (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
        }
    }
}

fn has_table(db: &TestDb, schema: &str, name: &str) -> bool {
    let rows = db
        .connect()
        .query(&format!(
            "SELECT count(*) FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{schema}' AND c.relname = '{name}' AND c.relkind = 'r'"
        ))
        .expect("query");
    rows[0][0].as_deref() == Some("1")
}

fn create_sm(db: &TestDb, schema: &str, row: Option<(i64, bool)>) {
    let mut conn = db.connect();
    if schema != "public" {
        conn.batch(&format!("CREATE SCHEMA {schema}")).expect("schema");
    }
    conn.batch(&format!("CREATE TABLE {schema}.schema_migrations (version bigint NOT NULL PRIMARY KEY, dirty boolean NOT NULL)"))
        .expect("schema_migrations");
    if let Some((version, dirty)) = row {
        conn.batch(&format!("INSERT INTO {schema}.schema_migrations (version, dirty) VALUES ({version}, {dirty})")).expect("row");
    }
}

fn sm_row(db: &TestDb, schema: &str) -> Vec<(String, bool)> {
    db.connect()
        .query(&format!("SELECT version, dirty FROM {schema}.schema_migrations ORDER BY version"))
        .expect("read schema_migrations")
        .into_iter()
        .map(|r| (r[0].clone().unwrap_or_default(), r[1].as_deref() == Some("t")))
        .collect()
}

fn statuses(r: &MigrateApplyReport) -> Vec<(&str, FileStatus)> {
    r.files.iter().map(|f| (f.file.as_str(), f.status)).collect()
}

fn rows(db: &TestDb) -> Vec<Revision> {
    let mut conn = db.connect();
    match Table::open(&mut conn, DEFAULT_SCHEMA).expect("open") {
        Some(t) => t.read(&mut conn).expect("read"),
        None => vec![],
    }
}

const USERS: &str = "CREATE TABLE users (id int);\n";
const POSTS: &str = "CREATE TABLE posts (id int);\n";

#[test]
fn schema_migrations_table_is_never_managed_and_clean_keeps_it() {
    let db = TestDb::new();
    db.connect()
        .batch(
            "CREATE TABLE public.schema_migrations (version bigint NOT NULL PRIMARY KEY, dirty boolean NOT NULL);
             INSERT INTO public.schema_migrations (version, dirty) VALUES (1, false);
             CREATE TABLE public.users (id int);",
        )
        .expect("target");
    let opts = Options::default();
    let model = inspect(&mut db.connect()).expect("inspect");
    assert!(!model.tables.keys().any(|n| n.name == "schema_migrations"), "{:?}", model.tables.keys().collect::<Vec<_>>());
    assert!(model.tables.keys().any(|n| n.name == "users"));

    let (spec, _shadow_db) = shadow();
    // Same schema as the desired SQL without schema_migrations.
    let sql_path = std::env::temp_dir().join(format!("pgmig-sm-desired-{}.sql", std::process::id()));
    std::fs::write(&sql_path, USERS).expect("write");
    let sql = Source::Sql(sql_path.clone());
    let diff = pgmig::schema_diff(&Source::Database(db.conninfo.clone()), &sql, &spec, &opts).expect("diff");
    assert!(diff.is_empty(), "{}", diff.to_sql());
    assert_eq!(
        schema_fingerprint(&Source::Database(db.conninfo.clone()), &spec, &opts).expect("fingerprint"),
        schema_fingerprint(&sql, &spec, &opts).expect("fingerprint sql")
    );

    // Clean leaves the table (and its row) alone, drops the managed table.
    let clean = schema_plan_clean(&db.conninfo, &opts).expect("clean plan");
    assert!(!clean.plan.to_sql().contains("schema_migrations"), "{}", clean.plan.to_sql());
    apply(&db.conninfo, &clean.plan).expect("clean");
    assert!(has_table(&db, "public", "schema_migrations"));
    assert!(!has_table(&db, "public", "users"));
    assert_eq!(sm_row(&db, "public"), [("1".to_owned(), false)]);
    let _ = std::fs::remove_file(&sql_path);

    // A table named schema_migrations with another shape is still an ordinary managed table.
    let db = TestDb::new();
    db.connect().batch("CREATE TABLE public.schema_migrations (id int)").expect("odd table");
    let model = inspect(&mut db.connect()).expect("inspect");
    assert!(model.tables.keys().any(|n| n.name == "schema_migrations"));
}

#[test]
fn schema_migrations_in_another_schema_is_excluded_and_clean_keeps_it() {
    let db = TestDb::new();
    db.connect()
        .batch(
            "CREATE SCHEMA ops;
             CREATE TABLE ops.schema_migrations (version bigint NOT NULL PRIMARY KEY, dirty boolean NOT NULL);
             INSERT INTO ops.schema_migrations (version, dirty) VALUES (1, false);
             CREATE TABLE ops.users (id int);",
        )
        .expect("target");
    let opts = Options::default();
    let model = inspect(&mut db.connect()).expect("inspect");
    assert!(!model.tables.keys().any(|n| n.name == "schema_migrations"), "{:?}", model.tables.keys().collect::<Vec<_>>());
    let (spec, _shadow_db) = shadow();
    let empty = std::env::temp_dir().join(format!("pgmig-sm-empty-{}.sql", std::process::id()));
    std::fs::write(&empty, "CREATE TABLE users (id int);\n").expect("write");
    let diff = pgmig::schema_diff(&Source::Database(db.conninfo.clone()), &Source::Sql(empty.clone()), &spec, &opts).expect("diff");
    assert!(!diff.to_sql().contains("schema_migrations"), "{}", diff.to_sql());
    let clean = schema_plan_clean(&db.conninfo, &opts).expect("clean");
    assert!(!clean.plan.to_sql().contains("schema_migrations"), "{}", clean.plan.to_sql());
    assert!(!clean.plan.to_sql().contains("DROP SCHEMA"), "{}", clean.plan.to_sql());
    apply(&db.conninfo, &clean.plan).expect("clean");
    assert!(has_table(&db, "ops", "schema_migrations"));
    assert!(!has_table(&db, "ops", "users"));
    let _ = std::fs::remove_file(&empty);
}

#[test]
fn clean_schema_migrations_version_baselines_up_to_it_and_then_applies_later_files() {
    let db = TestDb::new();
    create_sm(&db, "public", Some((1, false)));
    db.connect().batch("CREATE TABLE users (id int)").expect("existing users");
    let m = Migrations::new(&[("000001_users.up.sql", USERS), ("000002_posts.up.sql", POSTS)]);
    let r = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect("apply");
    assert_eq!(statuses(&r), [("000001_users.up.sql", FileStatus::Baselined), ("000002_posts.up.sql", FileStatus::Applied)]);
    assert_eq!((r.applied, r.statements, r.baseline_skipped), (1, 1, false));
    let stored = rows(&db);
    assert_eq!(stored.iter().map(|r| r.kind).collect::<Vec<_>>(), [Kind::Baseline, Kind::Normal]);
    assert!(stored.iter().all(Revision::is_complete));
    assert!(has_table(&db, "public", "posts"));
    assert_eq!(sm_row(&db, "public"), [("2".to_owned(), false)]);

    // Nothing pending on a second run; the row stays (2, false).
    let again = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect("again");
    assert_eq!(again.applied, 0);
    assert_eq!(
        statuses(&again),
        [("000001_users.up.sql", FileStatus::AlreadyApplied), ("000002_posts.up.sql", FileStatus::AlreadyApplied)]
    );
    assert_eq!(sm_row(&db, "public"), [("2".to_owned(), false)]);

    // A manually dirty row is refused, naming the version, and nothing new is applied.
    m.write("000003_more.sql", "CREATE TABLE more (id int);\n");
    db.connect().batch("UPDATE schema_migrations SET dirty = true").expect("dirty");
    let err = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect_err("dirty");
    assert!(matches!(&err, Error::SchemaMigrationsDirty { version: 2 }), "{err}");
    assert!(err.to_string().contains("2"), "{err}");
    assert!(!has_table(&db, "public", "more"));
}

#[test]
fn schema_migrations_baseline_is_trusted_without_other_objects_and_dry_run_writes_nothing() {
    let db = TestDb::new();
    create_sm(&db, "public", Some((1, false)));
    let m = Migrations::new(&[("1_users.sql", USERS), ("2_posts.sql", POSTS)]);

    let dry = migrate_apply(&db.conninfo, m.path(), &ApplyOptions { dry_run: true, ..ApplyOptions::default() }).expect("dry run");
    assert_eq!(statuses(&dry), [("1_users.sql", FileStatus::Baselined), ("2_posts.sql", FileStatus::Pending)]);
    assert!(!has_table(&db, "public", "pgmig_revisions"), "a dry run does not create the revisions table");
    assert!(!has_table(&db, "public", "users") && !has_table(&db, "public", "posts"));
    assert_eq!(sm_row(&db, "public"), [("1".to_owned(), false)]);

    // The schema_migrations table alone is enough history: not baseline_skipped, no DirtyDatabase.
    let r = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect("apply");
    assert!(!r.baseline_skipped);
    assert_eq!(statuses(&r), [("1_users.sql", FileStatus::Baselined), ("2_posts.sql", FileStatus::Applied)]);
    assert!(has_table(&db, "public", "posts"));
    assert_eq!(sm_row(&db, "public"), [("2".to_owned(), false)]);
}

#[test]
fn schema_migrations_dirty_and_missing_versions_are_refused_without_applying() {
    let db = TestDb::new();
    create_sm(&db, "public", Some((1, true)));
    let m = Migrations::new(&[("1_users.sql", USERS)]);
    let err = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect_err("dirty");
    assert!(matches!(&err, Error::SchemaMigrationsDirty { version: 1 }), "{err}");
    assert!(!has_table(&db, "public", "users"));
    assert!(!has_table(&db, "public", "pgmig_revisions"));

    let db = TestDb::new();
    create_sm(&db, "public", Some((7, false)));
    let err = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect_err("no file");
    assert!(matches!(&err, Error::SchemaMigrationsMissingVersion { version: 7, .. }), "{err}");
    assert!(err.to_string().contains("7"), "{err}");
    assert!(!has_table(&db, "public", "users"));
    assert!(!has_table(&db, "public", "pgmig_revisions"));
}

#[test]
fn schema_migrations_in_another_schema_is_discovered_and_updated() {
    let db = TestDb::new();
    create_sm(&db, "ops", Some((1, false)));
    let m = Migrations::new(&[("000001_users.up.sql", USERS), ("000002_posts.up.sql", POSTS)]);
    let r = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect("apply");
    assert_eq!(statuses(&r), [("000001_users.up.sql", FileStatus::Baselined), ("000002_posts.up.sql", FileStatus::Applied)]);
    assert_eq!(sm_row(&db, "ops"), [("2".to_owned(), false)]);
    assert!(has_table(&db, "public", "posts"));
    assert!(!has_table(&db, "public", "schema_migrations"));
}

#[test]
fn pgmig_revisions_inconsistent_or_ahead_of_schema_migrations_is_refused() {
    let db = TestDb::new();
    create_sm(&db, "public", Some((1, false)));
    let m = Migrations::new(&[("1_users.sql", USERS), ("2_posts.sql", POSTS)]);
    migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect("apply to 2");
    assert_eq!(sm_row(&db, "public"), [("2".to_owned(), false)]);

    // Roll schema_migrations back: pgmig's revisions table is now ahead.
    db.connect().batch("UPDATE schema_migrations SET version = 1").expect("rollback");
    let err = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect_err("ahead");
    assert!(matches!(&err, Error::SchemaMigrationsConflict { version: 1, .. }), "{err}");
    assert!(err.to_string().contains("newer than schema_migrations") && err.to_string().contains("2"), "{err}");

    // An incomplete pgmig row at or before the clean version conflicts.
    let db = TestDb::new();
    create_sm(&db, "public", Some((1, false)));
    let m = Migrations::new(&[("1_users.sql", USERS)]);
    let mut conn = db.connect();
    let table = Table::ensure(&mut conn, DEFAULT_SCHEMA).expect("table");
    let file = pgmig::MigrationDir::open(m.path()).expect("open");
    let hash = file.files()[0].hash();
    let mut rev = Revision::start("1", "users", Kind::Normal, 1, &hash);
    rev.fail("boom", "SELECT 1");
    table.insert(&mut conn, &rev).expect("incomplete row");
    let err = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect_err("inconsistent");
    assert!(matches!(&err, Error::SchemaMigrationsConflict { version: 1, .. }), "{err}");
    assert!(err.to_string().contains("not complete"), "{err}");
}

#[test]
fn a_failed_file_does_not_advance_schema_migrations() {
    let db = TestDb::new();
    create_sm(&db, "public", Some((1, false)));
    let m = Migrations::new(&[
        ("000001_users.up.sql", USERS),
        ("000002_posts.up.sql", "CREATE TABLE posts (id int);\nINSERT INTO nope VALUES (1);\n"),
    ]);
    let err = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect_err("fails");
    assert!(matches!(&err, Error::MigrationFailed { .. }), "{err}");
    assert_eq!(sm_row(&db, "public"), [("1".to_owned(), false)], "failure leaves the previous clean version");

    // Fixed, the run resumes/applies file 2 and advances the shared row.
    m.write("000002_posts.up.sql", POSTS);
    let r = migrate_apply(&db.conninfo, m.path(), &ApplyOptions::default()).expect("fixed");
    assert_eq!(statuses(&r), [("000001_users.up.sql", FileStatus::AlreadyApplied), ("000002_posts.up.sql", FileStatus::Applied)]);
    assert_eq!(sm_row(&db, "public"), [("2".to_owned(), false)]);
}

#[test]
fn lock_mode_golang_migrate_uses_the_layout_key_and_excludes_set() {
    let db = TestDb::new();
    let m = Migrations::new(&[("1_users.sql", USERS)]);
    let mut holder = db.connect();
    let first = |conn: &mut pgmig::Conn, sql: &str| conn.query(sql).expect("query")[0][0].clone().unwrap_or_default();
    let database = first(&mut holder, "SELECT current_database()");
    let schema = first(&mut holder, "SELECT current_schema()");
    let key = pgmig::history::schema_migrations_lock_key(&schema, &database);
    holder.query(&format!("SELECT pg_advisory_lock({key})")).expect("lock");

    let err = migrate_apply(
        &db.conninfo,
        m.path(),
        &ApplyOptions { lock_mode: LockMode::GolangMigrate, lock_timeout_ms: 200, ..ApplyOptions::default() },
    )
    .expect_err("held");
    assert!(matches!(&err, Error::LockTimeout { key: k, .. } if *k == key), "{err}");
    assert!(err.to_string().contains("schema_migrations"), "{err}");

    // The default pgmig lock does not conflict with the held layout key.
    let dry = migrate_apply(&db.conninfo, m.path(), &ApplyOptions { dry_run: true, ..ApplyOptions::default() }).expect("other lock");
    assert_eq!(dry.files[0].status, FileStatus::Pending);

    // migrate set with the layout lock is excluded too.
    let err = migrate_set(
        &db.conninfo,
        m.path(),
        "1",
        &SetOptions { lock_mode: LockMode::GolangMigrate, lock_timeout_ms: 200, ..SetOptions::default() },
    )
    .expect_err("set held");
    assert!(matches!(&err, Error::LockTimeout { key: k, .. } if *k == key), "{err}");

    holder.query(&format!("SELECT pg_advisory_unlock({key})")).expect("unlock");
    let dry = migrate_apply(
        &db.conninfo,
        m.path(),
        &ApplyOptions { lock_mode: LockMode::GolangMigrate, dry_run: true, ..ApplyOptions::default() },
    )
    .expect("free");
    assert_eq!(dry.files[0].status, FileStatus::Pending);

    // The mode conflicts with a lock name and with no lock.
    for opts in [
        ApplyOptions { lock_mode: LockMode::GolangMigrate, lock_name: Some("x".into()), ..ApplyOptions::default() },
        ApplyOptions { lock_mode: LockMode::GolangMigrate, lock: false, ..ApplyOptions::default() },
    ] {
        let err = migrate_apply(&db.conninfo, m.path(), &opts).expect_err("conflict");
        assert!(matches!(err, Error::Options(_)), "{err}");
    }
}
