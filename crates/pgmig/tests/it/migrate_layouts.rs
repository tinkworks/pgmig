//! Up/down pair layouts (`<version>_<name>.up.sql` / `.down.sql`), and `migrate import`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::api::{self, ErrorCode};
use pgmig::{
    ApplyOptions, Error, FileStatus, ImportLayout, Options, ShadowSpec, Source, migrate_apply, migrate_import, migrate_ls, migrate_rm,
    migrate_show,
};

use crate::support::{TestDb, postgres_dsn};

struct Dir(PathBuf);

impl Dir {
    fn new(files: &[(&str, &str)]) -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig-layouts-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        let d = Dir(path);
        for (name, text) in files {
            d.write(name, text);
        }
        d
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).expect("write file");
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).expect("read file")
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.0)
            .expect("read")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        v.sort();
        v
    }
}

impl Drop for Dir {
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

const USERS_UP: &str = "CREATE TABLE users (id int PRIMARY KEY);\n";
const USERS_DOWN: &str = "DROP TABLE IF EXISTS users;\n";
const JOBS_UP: &str = "CREATE TABLE jobs (id int PRIMARY KEY);\n";
const JOBS_DOWN: &str = "DROP TABLE IF EXISTS jobs;\n";

#[test]
fn up_and_down_pairs_are_read_as_their_up_files() {
    let d = Dir::new(&[
        ("000002_jobs.up.sql", JOBS_UP),
        ("000002_jobs.down.sql", JOBS_DOWN),
        ("000001_users.up.sql", USERS_UP),
        ("000001_users.down.sql", USERS_DOWN),
    ]);
    pgmig::migrate_hash(&d.0).expect("hash");
    let sum = d.read("pgmig.sum");
    assert!(
        sum.contains("000001_users.up.sql h1:") && sum.contains("000002_jobs.up.sql h1:"),
        "the original up-file names stay in the sum file: {sum}"
    );
    assert!(!sum.contains(".down.sql"), "{sum}");
    let dir = pgmig::MigrationDir::open(&d.0).expect("open");
    let rows: Vec<_> = dir.files().iter().map(|f| (f.name.as_str(), f.version.as_str(), f.description.as_str())).collect();
    assert_eq!(
        rows,
        [("000001_users.up.sql", "000001", "users"), ("000002_jobs.up.sql", "000002", "jobs")],
        "the up suffix is not part of the description"
    );
    pgmig::migrate_validate(&d.0, None).expect("checksum ok");

    let db = TestDb::new();
    let report = migrate_apply(&db.conninfo, &d.0, &ApplyOptions::default()).expect("apply");
    assert_eq!(
        report.files.iter().map(|f| (f.file.as_str(), f.status)).collect::<Vec<_>>(),
        [("000001_users.up.sql", FileStatus::Applied), ("000002_jobs.up.sql", FileStatus::Applied)]
    );
    assert_eq!(report.applied, 2);
    let tables: Vec<String> = db
        .connect()
        .query("SELECT relname FROM pg_catalog.pg_class WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace ORDER BY 1")
        .expect("tables")
        .into_iter()
        .map(|r| r[0].clone().unwrap_or_default())
        .collect();
    assert_eq!(tables, ["jobs", "users"]);

    // The directory validates with a shadow replay too.
    let (spec, _shadow_db) = shadow();
    pgmig::migrate_validate(&d.0, Some(&spec)).expect("replays");
}

#[test]
fn maintenance_commands_use_up_files_and_never_down_files() {
    let d = Dir::new(&[
        ("000001_users.up.sql", USERS_UP),
        ("000001_users.down.sql", USERS_DOWN),
        ("000002_jobs.up.sql", JOBS_UP),
        ("000002_jobs.down.sql", JOBS_DOWN),
    ]);
    pgmig::migrate_hash(&d.0).expect("hash");

    let ls = migrate_ls(&d.0, None, "pgmig").expect("ls");
    assert_eq!(
        ls.files.iter().map(|f| (f.file.as_str(), f.version.as_str(), f.description.as_str())).collect::<Vec<_>>(),
        [("000001_users.up.sql", "000001", "users"), ("000002_jobs.up.sql", "000002", "jobs")]
    );
    let shown = migrate_show(&d.0, "000001").expect("show by numeric version");
    assert_eq!((shown.file.as_path(), shown.description.as_str()), (d.0.join("000001_users.up.sql").as_path(), "users"));
    assert!(matches!(
        migrate_show(&d.0, "000001_users.down.sql").expect_err("down"),
        Error::Migrate(pgmig_migrate::Error::NotFound { .. })
    ));

    // Editing rehashes the up file and leaves the down file alone.
    let edit = pgmig::migrate_edit(&d.0, "000001", &["true".to_owned()]).expect("edit");
    assert_eq!(edit.file, d.0.join("000001_users.up.sql"));
    assert!(!edit.changed);
    assert_eq!(d.read("000001_users.down.sql"), USERS_DOWN);

    // Removing the migration deletes only the up file; the down file stays untouched.
    let rm = migrate_rm(&d.0, "000001", &pgmig::Guard::default()).expect("rm");
    assert_eq!(rm.file, d.0.join("000001_users.up.sql"));
    assert!(!d.0.join("000001_users.up.sql").exists());
    assert_eq!(d.read("000001_users.down.sql"), USERS_DOWN);
    assert_eq!(d.names(), ["000001_users.down.sql", "000002_jobs.down.sql", "000002_jobs.up.sql", "pgmig.sum"]);
    pgmig::migrate_validate(&d.0, None).expect("still valid");
}

#[test]
fn import_converts_the_up_down_layout_in_place_and_matches_the_desired_state() {
    let files = [
        ("000001_users.up.sql", include_str!("../fixtures/up_down_migrations/000001_users.up.sql")),
        ("000001_users.down.sql", include_str!("../fixtures/up_down_migrations/000001_users.down.sql")),
        ("000002_jobs.up.sql", include_str!("../fixtures/up_down_migrations/000002_jobs.up.sql")),
        ("000002_jobs.down.sql", include_str!("../fixtures/up_down_migrations/000002_jobs.down.sql")),
    ];
    let d = Dir::new(&files);

    // A dry run only reports what it would do.
    let dry = migrate_import(&d.0, ImportLayout::GolangMigrate, true).expect("dry run");
    assert!(dry.dry_run && !dry.sum_written);
    assert_eq!(dry.renamed.len(), 2);
    assert_eq!(d.names(), ["000001_users.down.sql", "000001_users.up.sql", "000002_jobs.down.sql", "000002_jobs.up.sql"]);

    let res = migrate_import(&d.0, ImportLayout::GolangMigrate, false).expect("import");
    assert!(res.sum_written);
    assert_eq!(res.sum_file, d.0.join("pgmig.sum"));
    assert_eq!(
        res.renamed.iter().map(|r| (r.version.as_str(), r.description.as_str())).collect::<Vec<_>>(),
        [("000001", "users"), ("000002", "jobs")]
    );
    assert_eq!(res.down_files.len(), 2);
    assert_eq!(d.names(), ["000001_users.down.sql", "000001_users.sql", "000002_jobs.down.sql", "000002_jobs.sql", "pgmig.sum"]);
    // Down files stay untouched.
    for (name, text) in files.iter().filter(|(n, _)| n.ends_with(".down.sql")) {
        assert_eq!(&d.read(name), text, "{name}");
    }
    let dir = pgmig::MigrationDir::open(&d.0).expect("open imported");
    assert_eq!(
        dir.files().iter().map(|f| (f.name.as_str(), f.version.as_str(), f.description.as_str())).collect::<Vec<_>>(),
        [("000001_users.sql", "000001", "users"), ("000002_jobs.sql", "000002", "jobs")]
    );
    pgmig::migrate_validate(&d.0, None).expect("sum valid");

    // The imported directory models the same schema as the original desired-state SQL.
    let desired = Dir::new(&[(
        "schema.sql",
        &format!(
            "{}{}",
            include_str!("../fixtures/up_down_migrations/000001_users.up.sql"),
            include_str!("../fixtures/up_down_migrations/000002_jobs.up.sql")
        ),
    )]);
    let (spec, _shadow_db) = shadow();
    let sql_model = pgmig::load_model(&Source::Sql(desired.0.join("schema.sql")), &spec).expect("sql model");
    let migrations_model = pgmig::load_model(&Source::Migrations(d.0.clone()), &spec).expect("migrations model");
    assert_eq!(migrations_model, sql_model);
    let diff = pgmig::schema_diff(&Source::Migrations(d.0.clone()), &Source::Sql(desired.0.join("schema.sql")), &spec, &Options::default())
        .expect("diff");
    assert!(diff.is_empty(), "{}", diff.to_sql());
}

#[test]
fn import_refuses_targets_and_invalid_files_before_changing_anything() {
    // Target already exists: the second migration must not be renamed either.
    let d = Dir::new(&[("000001_users.up.sql", USERS_UP), ("000001_users.sql", USERS_UP), ("000002_jobs.up.sql", JOBS_UP)]);
    let err = migrate_import(&d.0, ImportLayout::GolangMigrate, false).expect_err("target exists");
    assert!(err.to_string().contains("000001_users.sql") && err.to_string().contains("already exists"), "{err}");
    assert_eq!(d.names(), ["000001_users.sql", "000001_users.up.sql", "000002_jobs.up.sql"]);

    // Duplicate version across up files.
    let d = Dir::new(&[("000001_a.up.sql", "SELECT 1;\n"), ("000001_b.up.sql", "SELECT 2;\n")]);
    let err = migrate_import(&d.0, ImportLayout::GolangMigrate, false).expect_err("duplicate");
    assert!(matches!(err, Error::Migrate(pgmig_migrate::Error::DuplicateVersion { .. })), "{err}");
    assert_eq!(d.names(), ["000001_a.up.sql", "000001_b.up.sql"]);

    // Invalid file name.
    let d = Dir::new(&[("000001_a.up.sql", "SELECT 1;\n"), ("notes.sql", "x")]);
    let err = migrate_import(&d.0, ImportLayout::GolangMigrate, false).expect_err("bad name");
    assert!(matches!(err, Error::Migrate(pgmig_migrate::Error::Name { .. })), "{err}");
    assert_eq!(d.names(), ["000001_a.up.sql", "notes.sql"]);

    // No up files.
    let d = Dir::new(&[("000001_a.down.sql", "x")]);
    let err = migrate_import(&d.0, ImportLayout::GolangMigrate, false).expect_err("none");
    let api = api::ApiError::from(&err);
    assert_eq!(api.code, ErrorCode::NoMigrations);
    assert!(api.message.contains("no <version>_<name>.up.sql files"), "{}", api.message);
}

#[test]
fn api_import_request_round_trips_and_runs() {
    let d = Dir::new(&[("000001_users.up.sql", USERS_UP), ("000001_users.down.sql", USERS_DOWN)]);
    let req = api::MigrateImportRequest { dir: d.0.clone(), from: ImportLayout::GolangMigrate, dry_run: false };
    let json = serde_json::to_string(&req).expect("json");
    assert!(json.contains(r#""from":"golang-migrate""#), "{json}");
    let back: api::MigrateImportRequest = serde_json::from_str(&json).expect("parse");
    assert_eq!(back, req);
    let res = api::migrate_import(&req).expect("import");
    assert_eq!(res.from, ImportLayout::GolangMigrate);
    assert_eq!(res.renamed[0].to, d.0.join("000001_users.sql"));
    let round = serde_json::to_string(&res).expect("json");
    assert!(round.contains(r#""sum_file""#) && round.contains(r#""down_files""#), "{round}");
}

#[test]
fn prefixed_import_normalizes_separators_without_changing_version_width() {
    let d = Dir::new(&[("1_init.sql", USERS_UP), ("0002-add_jobs.sql", JOBS_UP), ("20240101_extra.sql", "CREATE TABLE extra (id int);\n")]);
    let dry = migrate_import(&d.0, ImportLayout::Prefixed, true).expect("dry run");
    assert_eq!(dry.renamed.len(), 1);
    assert_eq!(d.names(), ["0002-add_jobs.sql", "1_init.sql", "20240101_extra.sql"]);

    let res = migrate_import(&d.0, ImportLayout::Prefixed, false).expect("import");
    assert!(res.sum_written);
    assert_eq!(
        res.renamed
            .iter()
            .map(|r| (
                r.version.as_str(),
                r.description.as_str(),
                r.to.file_name().expect("target file name").to_string_lossy().into_owned()
            ))
            .collect::<Vec<_>>(),
        [("0002", "add_jobs", "0002_add_jobs.sql".to_owned())]
    );
    assert_eq!(d.names(), ["0002_add_jobs.sql", "1_init.sql", "20240101_extra.sql", "pgmig.sum"]);
    let dir = pgmig::MigrationDir::open(&d.0).expect("open");
    assert_eq!(
        dir.files().iter().map(|f| (f.version.as_str(), f.description.as_str())).collect::<Vec<_>>(),
        [("1", "init"), ("0002", "add_jobs"), ("20240101", "extra")]
    );
    pgmig::migrate_validate(&d.0, None).expect("valid sum");

    // Both layouts serialize and parse through the request type.
    let req = api::MigrateImportRequest { dir: d.0.clone(), from: ImportLayout::Prefixed, dry_run: true };
    let json = serde_json::to_string(&req).expect("json");
    assert!(json.contains(r#""from":"prefixed""#), "{json}");
    assert_eq!(serde_json::from_str::<api::MigrateImportRequest>(&json).expect("parse"), req);
}
