//! The library path for a service (#215): migrations in memory, a caller-built connection, `status`,
//! `apply` and `set`, and a golang-migrate history moved over without running any SQL. The
//! connection is made here the way a service makes its own (`postgres::Config::connect` with the
//! connector it already has; plaintext here, since the test servers have no TLS) and only wrapped
//! with `Conn::from_client`. Runs on pgmem, and on real Postgres with `PGMIG_TEST_DSN`.

use std::str::FromStr;

use pgmig::postgres;
use pgmig::revisions::{DEFAULT_SCHEMA, Kind};
use pgmig::{ApplyOptions, Conn, Error, FileStatus, Migrator, SetAction, SetOptions, embedded_sum};

use crate::support::TestDb;

const USERS: &str = "CREATE TABLE users (id int);\n";
const POSTS: &str = "CREATE TABLE posts (id int);\n";
const COMMENTS: &str = "CREATE TABLE comments (id int);\n";

/// The caller's own client for `db`.
fn caller_conn(db: &TestDb) -> Conn {
    let client = postgres::Config::from_str(&db.conninfo).expect("conninfo").connect(postgres::NoTls).expect("caller-made client");
    Conn::from_client(client)
}

/// `files` as a migrator over `db`, with the sum computed from memory: no directory anywhere.
fn migrator(db: &TestDb, files: &[(&str, &str)]) -> Migrator {
    let sum = embedded_sum(files.iter().copied()).expect("sum").render();
    Migrator::embedded(files.iter().copied(), Some(sum.as_bytes()), caller_conn(db)).expect("embedded")
}

fn tables(db: &TestDb) -> Vec<String> {
    db.connect()
        .query("SELECT tablename FROM pg_catalog.pg_tables WHERE schemaname = 'public' AND tablename NOT LIKE 'pgmig%' ORDER BY 1")
        .expect("tables")
        .into_iter()
        .map(|r| r[0].clone().unwrap_or_default())
        .collect()
}

const A: &str = "20260101000000_users.sql";
const B: &str = "20260102000000_posts.sql";
const C: &str = "20260103000000_comments.sql";

/// `embedded_sum` is `migrate hash` from memory: the sum a directory of the same files gets, down
/// files of the pair layout left out.
#[test]
fn embedded_sum_is_what_migrate_hash_writes() {
    let dir = std::env::temp_dir().join(format!("pgmig_library_sum_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join(A), USERS).expect("write");
    std::fs::write(dir.join(B), POSTS).expect("write");
    let (on_disk, _) = pgmig::migrate_hash(&dir).expect("hash");
    let _ = std::fs::remove_dir_all(&dir);

    let sum = embedded_sum([(A, USERS), (B, POSTS)]).expect("sum");
    assert_eq!(sum.render(), on_disk.render());
    // Order does not matter, and a down file is not in the sum.
    let pairs = embedded_sum([(B, POSTS), ("20260101000000_users.down.sql", "DROP TABLE users;\n"), (A, USERS)]).expect("pairs");
    assert_eq!(pairs.render(), on_disk.render());
    // The same checks as `Migrator::embedded`.
    let err = embedded_sum([("users.sql", USERS)]).expect_err("bad name");
    assert!(matches!(err, Error::Migrate(_)), "{err}");
}

/// `set` over the caller's connection: `--force` for what did not complete, and a step back to an
/// earlier version (`down`: the caller undoes the SQL, pgmig forgets the rows).
#[test]
fn set_force_and_down_over_the_callers_connection() {
    let db = TestDb::new();
    let files = [(A, USERS), (B, POSTS)];
    let mut m = migrator(&db, &files);
    assert_eq!(m.apply(&ApplyOptions::default()).expect("apply").applied, 2);

    // Stepping back drops a complete row: refused without force, and nothing changes.
    let err = m.set(A, &SetOptions::default()).expect_err("needs force");
    assert!(matches!(err, Error::NeedsForce { .. }), "{err}");
    assert!(m.status(DEFAULT_SCHEMA).expect("status").is_up_to_date());

    // A dry run says what it would do and writes nothing.
    let dry = m.set(A, &SetOptions { force: true, dry_run: true, ..SetOptions::default() }).expect("dry run");
    assert_eq!(dry.changes.iter().map(|c| (c.version.as_str(), c.action)).collect::<Vec<_>>(), [("20260102000000", SetAction::Delete)]);
    assert!(m.status(DEFAULT_SCHEMA).expect("status").is_up_to_date());

    // The caller undoes the migration, then sets the version before it; `apply` runs it again.
    db.connect().batch("DROP TABLE posts").expect("undo by hand");
    let set = m.set(A, &SetOptions { force: true, ..SetOptions::default() }).expect("down");
    assert_eq!((set.version.as_deref(), set.file.as_deref()), (Some("20260101000000"), Some(A)));
    let status = m.status(DEFAULT_SCHEMA).expect("status");
    assert_eq!(status.current.as_deref(), Some("20260101000000"));
    assert_eq!(status.pending, [B]);
    let again = m.apply(&ApplyOptions::default()).expect("apply again");
    assert_eq!((again.applied, again.statements), (1, 1));
    assert_eq!(tables(&db), ["posts", "users"]);

    // `0` clears the history; setting a version records its files without running them.
    m.set("0", &SetOptions { force: true, ..SetOptions::default() }).expect("clear");
    assert_eq!(m.status(DEFAULT_SCHEMA).expect("status").current, None);
    let up = m.set(B, &SetOptions::default()).expect("record");
    assert_eq!(up.changes.iter().map(|c| c.action).collect::<Vec<_>>(), [SetAction::Insert, SetAction::Insert]);
    assert!(m.status(DEFAULT_SCHEMA).expect("status").is_up_to_date());
}

/// A file that failed is recorded as complete only with `force`, once the caller has finished it by
/// hand: the recovery path of `migrate set --force`, over the caller's connection.
#[test]
fn set_force_resolves_a_failed_migration() {
    let db = TestDb::new();
    let broken = "CREATE TABLE comments (id int);\nINSERT INTO no_such_table VALUES (1);\n";
    let files = [(A, USERS), (C, broken)];
    let mut m = migrator(&db, &files);
    let err = m.apply(&ApplyOptions::default()).expect_err("second statement fails");
    assert!(err.to_string().contains("no_such_table"), "{err}");
    let status = m.status(DEFAULT_SCHEMA).expect("status");
    assert_eq!(status.current.as_deref(), Some("20260101000000"));
    assert!(status.last_error.is_some(), "{status:?}");

    let err = m.set(C, &SetOptions::default()).expect_err("not complete");
    assert!(matches!(err, Error::NeedsForce { .. }), "{err}");
    let set = m.set(C, &SetOptions { force: true, ..SetOptions::default() }).expect("force");
    assert_eq!(set.changes.iter().map(|c| c.action).collect::<Vec<_>>(), [SetAction::Resolve]);
    let status = m.status(DEFAULT_SCHEMA).expect("status");
    assert!(status.is_up_to_date(), "{status:?}");
    assert_eq!(status.current.as_deref(), Some("20260103000000"));
}

/// `set` takes the advisory lock on the caller's session, so a run holding it excludes `set`; the
/// lock is released when it returns.
#[test]
fn set_takes_the_advisory_lock() {
    let db = TestDb::new();
    let mut m = migrator(&db, &[(A, USERS)]);
    let key = pgmig::history::lock_key(&pgmig::history::default_lock_name(DEFAULT_SCHEMA));

    let mut holder = db.connect();
    holder.batch(&format!("SELECT pg_advisory_lock({key})")).expect("hold the lock");
    let opts = SetOptions { lock_timeout_ms: 0, ..SetOptions::default() };
    let err = m.set(A, &opts).expect_err("locked");
    assert!(err.to_string().to_lowercase().contains("lock"), "{err}");
    holder.batch(&format!("SELECT pg_advisory_unlock({key})")).expect("release");

    m.set(A, &opts).expect("set after release");
    // And `set` let go of it: a third session takes it at once.
    let rows = holder.query(&format!("SELECT pg_try_advisory_lock({key})")).expect("try");
    assert_eq!(rows[0][0].as_deref(), Some("t"));
}

/// `set` checks the embedded files against their sum, as `apply` does.
#[test]
fn set_refuses_files_that_do_not_match_the_sum() {
    let db = TestDb::new();
    let sum = embedded_sum([(A, USERS)]).expect("sum").render();
    let mut m = Migrator::embedded([(A, "CREATE TABLE users (id bigint);\n")], Some(sum.as_bytes()), caller_conn(&db)).expect("built");
    let err = m.set(A, &SetOptions::default()).expect_err("edited");
    assert!(matches!(err, Error::Checksum(_)), "{err}");
}

/// A database a golang-migrate run left at version N moves to pgmig on the caller's connection with
/// no SQL run: the files up to N are recorded as baseline (their SQL would fail, the tables exist),
/// `schema_migrations` is kept and followed, and the next file applies as usual. The embedded files
/// are golang-migrate's up/down pairs.
#[test]
fn a_golang_migrate_database_moves_to_pgmig_without_running_sql() {
    let db = TestDb::new();
    // What golang-migrate left: both migrations run, `schema_migrations` at version 2.
    db.connect()
        .batch(
            "CREATE TABLE users (id int); CREATE TABLE posts (id int);
             CREATE TABLE schema_migrations (version bigint NOT NULL PRIMARY KEY, dirty boolean NOT NULL);
             INSERT INTO schema_migrations (version, dirty) VALUES (2, false)",
        )
        .expect("golang-migrate's database");
    let pairs = |with_third: bool| {
        let mut files = vec![
            ("000001_users.up.sql", USERS),
            ("000001_users.down.sql", "DROP TABLE users;\n"),
            ("000002_posts.up.sql", POSTS),
            ("000002_posts.down.sql", "DROP TABLE posts;\n"),
        ];
        if with_third {
            files.extend([("000003_comments.up.sql", COMMENTS), ("000003_comments.down.sql", "DROP TABLE comments;\n")]);
        }
        files
    };

    // Status reads the foreign history without writing anything.
    let mut m = migrator(&db, &pairs(false));
    let before = m.status(DEFAULT_SCHEMA).expect("status");
    assert!(before.issues.is_empty(), "{before:?}");

    // Version 2 is the newest file: nothing to run, both files recorded as baseline.
    let report = m.apply(&ApplyOptions::default()).expect("apply");
    assert_eq!((report.applied, report.statements, report.baseline_skipped), (0, 0, false));
    assert_eq!(
        report.files.iter().map(|f| (f.file.as_str(), f.status)).collect::<Vec<_>>(),
        [("000001_users.up.sql", FileStatus::Baselined), ("000002_posts.up.sql", FileStatus::Baselined)]
    );
    let mut conn = db.connect();
    let table = pgmig::revisions::Table::open(&mut conn, DEFAULT_SCHEMA).expect("open").expect("revisions table");
    let kinds: Vec<Kind> = table.read(&mut conn).expect("rows").iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [Kind::Baseline, Kind::Baseline]);
    assert!(m.status(DEFAULT_SCHEMA).expect("status").is_up_to_date());

    // A later release adds a file: only it runs, and schema_migrations follows.
    let mut m = migrator(&db, &pairs(true));
    let report = m.apply(&ApplyOptions::default()).expect("apply third");
    assert_eq!((report.applied, report.statements), (1, 1));
    assert_eq!(tables(&db), ["comments", "posts", "schema_migrations", "users"]);
    let sm = db.connect().query("SELECT version, dirty FROM schema_migrations").expect("schema_migrations");
    assert_eq!((sm[0][0].as_deref(), sm[0][1].as_deref()), (Some("3"), Some("f")));
}

/// `ApplyOptions::baseline` through the same path: a database that holds the schema but has no
/// history at all is adopted up to the named version, and the later file runs.
#[test]
fn baseline_option_adopts_a_database_through_the_library() {
    let db = TestDb::new();
    db.connect().batch("CREATE TABLE users (id int); CREATE TABLE posts (id int)").expect("existing schema");
    let mut m = migrator(&db, &[(A, USERS), (B, POSTS), (C, COMMENTS)]);

    // Without a baseline a database with objects and no history is refused.
    let err = m.apply(&ApplyOptions::default()).expect_err("dirty");
    assert!(matches!(err, Error::DirtyDatabase { .. }), "{err}");

    let report = m.apply(&ApplyOptions { baseline: Some("20260102000000".into()), ..ApplyOptions::default() }).expect("baseline");
    assert_eq!(
        report.files.iter().map(|f| f.status).collect::<Vec<_>>(),
        [FileStatus::Baselined, FileStatus::Baselined, FileStatus::Applied]
    );
    assert_eq!((report.applied, report.statements), (1, 1));
}
