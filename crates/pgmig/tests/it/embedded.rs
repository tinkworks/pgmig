//! The library API for services (#165): migrations embedded in the binary as `(name, bytes)` pairs
//! and a caller-built `postgres::Client`, with no migration directory on disk. The client is made
//! here the way a service makes it (from pgmem's conninfo, over `NoTls` because pgmem has no TLS);
//! pgmig only wraps it ([`pgmig::Conn::from_client`]) and never parses a URL on this path.

use std::path::PathBuf;
use std::str::FromStr;

use pgmig::postgres;
use pgmig::revisions::DEFAULT_SCHEMA;
use pgmig::{ApplyOptions, Conn, Error, FileStatus, IssueKind, Migrator, Options, ShadowSpec, Source};

const CREATE_USERS: &str = include_str!("embedded_migrations/20260101000000_create_users.sql");
const CREATE_POSTS: &str = include_str!("embedded_migrations/20260102000000_create_posts.sql");
const SUM: &str = include_str!("embedded_migrations/pgmig.sum");

const A: &str = "20260101000000_create_users.sql";
const B: &str = "20260102000000_create_posts.sql";

/// A caller-made client for a fresh pgmem server, as a service would build its own.
fn caller_conn(server: &pgmem::Server) -> Conn {
    let client =
        postgres::Config::from_str(&server.conninfo()).expect("pgmem conninfo").connect(postgres::NoTls).expect("caller-made client");
    let mut conn = Conn::from_client(client);
    // As a new Postgres database has it (tinkworks/pgmem#178).
    conn.batch(pgmig::PUBLIC_SCHEMA_COMMENT_SQL).expect("comment public");
    conn
}

fn embedded(server: &pgmem::Server) -> Migrator {
    Migrator::embedded([(A, CREATE_USERS), (B, CREATE_POSTS)], Some(SUM.as_bytes()), caller_conn(server)).expect("embedded")
}

/// Done when (#165): a `Migrator` from `include_str!` files and a caller-made client applies and
/// reads status, with no directory on disk.
#[test]
fn migrator_applies_embedded_migrations_over_the_callers_client() {
    let server = pgmem::Server::start().expect("start pgmem");
    let mut migrator = embedded(&server);

    let before = migrator.status(DEFAULT_SCHEMA).expect("status before");
    assert_eq!(before.current, None);
    assert_eq!(before.pending, [A, B]);
    assert!(before.issues.is_empty(), "{before:?}");

    let report = migrator.apply(&ApplyOptions::default()).expect("apply");
    assert_eq!((report.applied, report.statements), (2, 3));
    assert_eq!(
        report.files.iter().map(|f| (f.file.as_str(), f.status)).collect::<Vec<_>>(),
        [(A, FileStatus::Applied), (B, FileStatus::Applied)]
    );

    let after = migrator.status(DEFAULT_SCHEMA).expect("status after");
    assert!(after.is_up_to_date(), "{after:?}");
    assert_eq!(after.current.as_deref(), Some("20260102000000"));

    // Again: nothing left to apply.
    assert_eq!(migrator.apply(&ApplyOptions::default()).expect("again").applied, 0);

    // The caller's session is handed back, with the schema applied on it.
    let mut conn = migrator.into_conn();
    let rows = conn.query("SELECT name FROM users; SELECT body FROM posts").expect("query");
    assert!(rows.is_empty(), "{rows:?}");
}

/// Embedded migrations get the directory's checks: names, duplicate versions, the sum file (missing,
/// malformed, edited) at apply, and `pgmig:import` refused. `status` reports a bad sum instead.
#[test]
fn embedded_migrations_get_the_directory_checks() {
    let server = pgmem::Server::start().expect("start pgmem");
    let mk = |files: Vec<(&str, &str)>, sum: Option<&[u8]>| Migrator::embedded(files, sum, caller_conn(&server));

    // A malformed sum file is refused when the migrator is built.
    let err = mk(vec![(A, CREATE_USERS)], Some(b"nonsense\n")).err().expect("malformed sum");
    assert!(matches!(err, Error::Checksum(_)), "{err}");
    assert!(err.to_string().contains("pgmig.sum:1"), "{err}");

    // A file name that is not a migration name.
    let err = mk(vec![("create_users.sql", CREATE_USERS)], Some(SUM.as_bytes())).err().expect("bad name");
    assert!(matches!(err, Error::Migrate(_)), "{err}");
    assert!(err.to_string().contains("migration file names are"), "{err}");

    // Two files with one version.
    let err = mk(vec![("1_a.sql", "SELECT 1;\n"), ("01_b.sql", "SELECT 1;\n")], None).err().expect("duplicate");
    assert!(matches!(err, Error::Migrate(_)), "{err}");
    assert!(err.to_string().contains("has the same version as"), "{err}");

    // No sum file at all: apply refuses, as it does a directory without one.
    let mut migrator = mk(vec![(A, CREATE_USERS)], None).expect("built");
    let err = migrator.apply(&ApplyOptions::default()).expect_err("missing sum");
    assert!(matches!(err, Error::Checksum(_)), "{err}");
    assert!(err.to_string().contains("no sum file"), "{err}");

    // A file edited after hashing: apply refuses and names it; status reports it instead.
    let edited = CREATE_USERS.replace("name text", "name varchar(9)");
    let mut migrator = mk(vec![(A, edited.as_str()), (B, CREATE_POSTS)], Some(SUM.as_bytes())).expect("built");
    let err = migrator.apply(&ApplyOptions::default()).expect_err("edited file");
    assert!(matches!(err, Error::Checksum(_)), "{err}");
    assert!(err.to_string().contains(A) && err.to_string().contains("edited after it was hashed"), "{err}");
    let status = migrator.status(DEFAULT_SCHEMA).expect("status reports");
    assert_eq!(status.issues.iter().map(|i| i.kind).collect::<Vec<_>>(), [IssueKind::Directory], "{status:?}");
}

/// Embedded migrations accept up/down pairs: down entries are ignored, the sum covers the up
/// files under their own names, and the report uses those names and descriptions.
#[test]
fn embedded_migrations_ignore_down_files() {
    let server = pgmem::Server::start().expect("start pgmem");
    let dir = std::env::temp_dir().join(format!("pgmig_embedded_updown_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let up_name = "000001_users.up.sql";
    let down_name = "000001_users.down.sql";
    std::fs::write(dir.join(up_name), "CREATE TABLE users (id int);\n").expect("write up");
    std::fs::write(dir.join(down_name), "DROP TABLE users;\n").expect("write down");
    let (sum, _) = pgmig::migrate_hash(&dir).expect("hash");
    let _ = std::fs::remove_dir_all(&dir);

    let files = [(up_name, "CREATE TABLE users (id int);\n"), (down_name, "DROP TABLE users;\n")];
    let mut migrator = Migrator::embedded(files, Some(sum.render().as_bytes()), caller_conn(&server)).expect("built");
    let report = migrator.apply(&ApplyOptions::default()).expect("apply");
    assert_eq!(report.files.len(), 1);
    assert_eq!((report.files[0].file.as_str(), report.files[0].version.as_str()), (up_name, "000001"));
    let status = migrator.status(DEFAULT_SCHEMA).expect("status");
    assert!(status.is_up_to_date(), "{status:?}");
    assert_eq!(status.files.len(), 1);
    assert_eq!(
        (status.files[0].file.as_str(), status.files[0].version.as_str(), status.files[0].description.as_str()),
        (up_name, "000001", "users")
    );
}

/// `-- pgmig:import` is refused in an embedded migration, as in a directory file. The sum for this
/// one file is hashed with a throwaway directory, only to build it: the migrator sees pairs.
#[test]
fn embedded_migrations_refuse_imports() {
    let server = pgmem::Server::start().expect("start pgmem");
    let sql = "-- pgmig:import \"other.sql\"\nCREATE TABLE t (id int);\n";
    let dir = std::env::temp_dir().join(format!("pgmig_embedded_import_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("1_a.sql"), sql).expect("write");
    let (sum, _) = pgmig::migrate_hash(&dir).expect("hash");
    let _ = std::fs::remove_dir_all(&dir);

    let mut migrator = Migrator::embedded([("1_a.sql", sql)], Some(sum.render().as_bytes()), caller_conn(&server)).expect("built");
    let err = migrator.apply(&ApplyOptions::default()).expect_err("import");
    assert!(matches!(err, Error::MigrationImport { .. }), "{err}");
}

/// Error precedence (#165 review): `migrate_apply` checks the files before it connects, so an
/// edited file is reported as a checksum error even when the target is unreachable.
#[test]
fn migrate_apply_checks_the_directory_before_connecting() {
    let dir = std::env::temp_dir().join(format!("pgmig_embedded_precedence_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("1_a.sql"), "CREATE TABLE a (id int);\n").expect("write");
    pgmig::migrate_hash(&dir).expect("hash");
    // Edited after hashing, without rehashing.
    std::fs::write(dir.join("1_a.sql"), "CREATE TABLE a (id bigint);\n").expect("edit");
    let err = pgmig::migrate_apply("host=127.0.0.1 port=1 user=pgmig dbname=pgmig", &dir, &ApplyOptions::default())
        .expect_err("checksum before connection");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(matches!(err, Error::Checksum(_)), "{err}");
    assert!(err.to_string().contains("edited after it was hashed"), "{err}");
}

/// Error precedence (#165 review): bad options are reported before the directory is read, so an
/// invalid `revisions_schema` (or lock name) with a nonexistent directory is an options error, not
/// an io error.
#[test]
fn migrate_apply_reports_bad_options_before_reading_the_directory() {
    let missing = std::env::temp_dir().join(format!("pgmig_embedded_missing_dir_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&missing);
    for (opts, want) in [
        (ApplyOptions { revisions_schema: String::new(), ..ApplyOptions::default() }, "revisions_schema must be a schema name"),
        (ApplyOptions { lock_name: Some(String::new()), ..ApplyOptions::default() }, "the lock name must not be empty"),
    ] {
        let err =
            pgmig::migrate_apply("host=127.0.0.1 port=1 user=pgmig dbname=pgmig", &missing, &opts).expect_err("options before directory");
        assert!(matches!(err, Error::Options(_)), "{err}");
        assert!(err.to_string().contains(want), "{err}");
    }
}

/// The declarative path over the caller's connection: plan against it and apply the plan on it,
/// still without pgmig parsing a target URL. The desired state here is the same fixture directory
/// read as SQL files.
#[test]
fn declarative_plan_and_apply_over_the_callers_client() {
    let server = pgmem::Server::start().expect("start pgmem");
    let mut conn = caller_conn(&server);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/it/embedded_migrations");
    let desired = Source::Sql(dir);

    let plan = pgmig::schema_plan_apply_conn(&mut conn, &desired, &ShadowSpec::Pgmem, &Options::default()).expect("plan");
    assert!(!plan.is_empty(), "{}", plan.to_sql());
    let report = pgmig::apply_conn(&mut conn, &plan).expect("apply");
    assert_eq!(report.statements, plan.statements.len());
    assert_eq!(report.statements, 4, "{}", plan.to_sql());

    let again = pgmig::schema_diff_conn(&mut conn, &desired, &ShadowSpec::Pgmem, &Options::default()).expect("diff");
    assert!(again.is_empty(), "{}", again.to_sql());
}

/// `Migrator::down` undoes the embedded files over the caller's client, and the plan it refuses is
/// refused there too.
#[test]
fn migrator_computes_a_down_over_the_callers_client() {
    let server = pgmem::Server::start().expect("start pgmem");
    let mut migrator = embedded(&server);
    migrator.apply(&ApplyOptions::default()).expect("apply");
    let down = pgmig::DownOptions::default();
    // The posts table is empty, so the default one step goes.
    let report = migrator.down(&ShadowSpec::Pgmem, &Options::default(), &down).expect("down");
    assert!(report.applied && report.rolled_back.len() == 1, "{report:?}");
    let status = migrator.status(DEFAULT_SCHEMA).expect("status");
    assert_eq!(status.pending, [B]);
    // Everything is undone, then there is nothing to step back over.
    migrator
        .down(&ShadowSpec::Pgmem, &Options::default(), &pgmig::DownOptions { to: pgmig::DownTarget::Version("0".into()), ..down })
        .expect("all");
    assert!(matches!(migrator.down(&ShadowSpec::Pgmem, &Options::default(), &pgmig::DownOptions::default()), Err(Error::Options(_))));
    migrator.apply(&ApplyOptions::default()).expect("up again");
}
