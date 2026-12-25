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
