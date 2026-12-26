//! The serde surface (`pgmig::api`): the same results as the functions it wraps, and complete.

use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::api::{self, ErrorCode};
use pgmig::{Change, Options, ShadowSpec, Source};

use crate::support::{TestDb, postgres_dsn};

/// A temporary SQL file, removed on drop.
struct File(std::path::PathBuf);

impl File {
    fn new(sql: &str) -> File {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig-api-{}-{}.sql", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&path, sql).expect("write sql");
        File(path)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn shadow() -> (ShadowSpec, Option<TestDb>) {
    let db = postgres_dsn().map(|_| TestDb::new());
    (db.as_ref().map_or(ShadowSpec::Pgmem, |d| ShadowSpec::Postgres(d.conninfo.clone())), db)
}

#[test]
fn diff_returns_the_plan_and_its_changes() {
    let from = File::new("CREATE TABLE t (id int);\n");
    let to = File::new("CREATE TABLE t (id int NOT NULL);\n");
    let (spec, _db) = shadow();
    let req = api::DiffRequest {
        from: Source::Sql(from.0.clone()),
        to: Source::Sql(to.0.clone()),
        shadow: spec.clone(),
        options: Options::default(),
    };
    let res = api::schema_diff(&req).expect("diff");
    let plan = pgmig::schema_diff(&req.from, &req.to, &spec, &req.options).expect("diff");
    assert_eq!(res.plan, plan);
    assert_eq!(res.plan.to_sql(), "ALTER TABLE public.t ALTER COLUMN id SET NOT NULL;\n");
    assert!(matches!(res.changes.as_slice(), [Change::SetNotNull { column, .. }] if column == "id"), "{:?}", res.changes);
}

/// Two databases are compared by what their server prints, whatever the shadow setting: a pgmem shadow has
/// no part in it, so a build without one (CI's `no-shadow` job) compares them too.
#[test]
fn two_databases_are_compared_by_their_text() {
    let database = |x: &str| {
        let db = TestDb::new();
        let views =
            format!("CREATE TABLE t (s text); CREATE VIEW a AS SELECT s || s AS x FROM t; CREATE VIEW v AS SELECT {x} AS x FROM t;");
        db.connect().batch(&views).expect("views");
        db
    };
    let (from, to) = (database("s || (s COLLATE \"C\")"), database("(s || s) COLLATE \"C\""));
    let (from, to) = (Source::Database(from.conninfo.clone()), (Source::Database(to.conninfo.clone()), from, to));
    let (to, live, _wanted) = to;
    let diff = |to: &Source| {
        let req = api::DiffRequest { from: from.clone(), to: to.clone(), shadow: ShadowSpec::Pgmem, options: Options::default() };
        api::schema_diff(&req).expect("diff")
    };
    let changed = diff(&to);
    assert!(matches!(&changed.changes[..], [Change::ReplaceView { to, .. }] if to.name.name == "v"), "{:?}", changed.changes);
    assert_eq!(changed.uncompared_views, [], "they were compared on pgmem");
    let same = diff(&from);
    assert_eq!((same.changes, same.uncompared_views), (vec![], vec![]));

    let drift = pgmig::drift_check(&live.conninfo, &pgmig::Expected::Source(to), &ShadowSpec::Pgmem, &Options::default()).expect("drift");
    assert_eq!((drift.changes, drift.uncompared_views), (changed.changes, vec![]));
}

/// As above, for what pgmem prints alike: functions of one name (tinkworks/pgmem#282), and grouping sets, which it
/// leaves out. So only where the databases are Postgres'.
#[test]
fn two_postgres_databases_differ_where_pgmem_prints_alike() {
    if postgres_dsn().is_none() {
        return;
    }
    let database = |views: &str| {
        let db = TestDb::new();
        let functions = "CREATE SCHEMA s1; CREATE SCHEMA s2; CREATE TABLE t (id int, n int); \
                         CREATE FUNCTION s1.g(int) RETURNS int LANGUAGE sql AS 'SELECT $1'; \
                         CREATE FUNCTION s2.g(int) RETURNS int LANGUAGE sql AS 'SELECT $1 + 1';";
        db.connect().batch(&format!("{functions} {views}")).expect("views");
        db
    };
    let from = database(
        "CREATE VIEW calls AS SELECT s1.g(s2.g(id)) AS x FROM t; \
         CREATE VIEW sets AS SELECT id, n FROM t GROUP BY GROUPING SETS ((id, n), ()); \
         CREATE VIEW rolled AS SELECT id, n FROM t GROUP BY ROLLUP (id, n);",
    );
    let to = database(
        "CREATE VIEW calls AS SELECT s2.g(s1.g(id)) AS x FROM t; \
         CREATE VIEW sets AS SELECT id, n FROM t GROUP BY GROUPING SETS ((id), (n), ()); \
         CREATE VIEW rolled AS SELECT id, n FROM t GROUP BY ROLLUP ((id, n));",
    );
    let req = api::DiffRequest {
        from: Source::Database(from.conninfo.clone()),
        to: Source::Database(to.conninfo.clone()),
        shadow: ShadowSpec::Pgmem,
        options: Options::default(),
    };
    let changes = api::schema_diff(&req).expect("diff").changes;
    let views: Vec<_> =
        changes.iter().filter_map(|c| if let Change::ReplaceView { to, .. } = c { Some(to.name.name.as_str()) } else { None }).collect();
    assert_eq!(views, ["calls", "rolled", "sets"], "{changes:?}");
}

#[test]
fn inspect_returns_the_managed_model() {
    let file = File::new("CREATE SCHEMA app;\nCREATE TABLE app.t (id int);\nCREATE TABLE public.u (id int);\n");
    let (spec, _db) = shadow();
    let options = Options { schema: Some("app".into()), ..Options::default() };
    let res = api::schema_inspect(&api::InspectRequest { source: Source::Sql(file.0.clone()), shadow: spec, options }).expect("inspect");
    assert_eq!(res.plan.to_sql(), "CREATE TABLE t (\n    id integer\n);\n");
    let tables: Vec<String> = res.model.tables.keys().map(ToString::to_string).collect();
    assert_eq!(tables, ["app.t"]);
}

#[test]
fn validate_reports_diagnostics_with_their_position() {
    let file = File::new("CREATE TABLE a (id int);\n\nCREATE TABLE c (\n    id nosuchtype\n);\n");
    let (spec, _db) = shadow();
    let res = api::schema_validate(&api::ValidateRequest { source: Source::Sql(file.0.clone()), shadow: spec.clone() }).expect("checked");
    let [d] = res.diagnostics.as_slice() else { panic!("one diagnostic: {res:?}") };
    assert_eq!(d.code, ErrorCode::Load);
    assert_eq!(d.sqlstate.as_deref(), Some("42704"));
    assert_eq!(d.file.as_deref(), Some(file.0.as_path()));
    let want = (4, 8);
    assert_eq!((d.line, d.col), (Some(want.0), Some(want.1)), "{d}");

    let good = File::new("CREATE TABLE a (id int);\n");
    let res = api::schema_validate(&api::ValidateRequest { source: Source::Sql(good.0.clone()), shadow: spec.clone() }).expect("checked");
    assert!(res.is_valid(), "{res:?}");

    let err = api::schema_validate(&api::ValidateRequest { source: Source::Database("host=nowhere".into()), shadow: spec })
        .expect_err("database");
    assert_eq!(err.code, ErrorCode::NotSql);
}

#[test]
fn plan_apply_then_apply() {
    let db = TestDb::new();
    let desired = File::new("CREATE TABLE t (id int);\n");
    let (spec, _shadow_db) = shadow();
    let req = api::PlanApplyRequest {
        target: db.conninfo.clone(),
        desired: Source::Sql(desired.0.clone()),
        shadow: spec.clone(),
        options: Options::default(),
        verify: false,
    };
    let res = api::schema_plan_apply(&req).expect("plan");
    assert!(matches!(res.changes.as_slice(), [Change::CreateTable(_)]), "{:?}", res.changes);
    let report = api::apply(&api::ApplyRequest { target: db.conninfo.clone(), plan: res.plan, policy: Default::default() }).expect("apply");
    assert_eq!((report.batches, report.statements), (1, 1));
    assert!(api::schema_plan_apply(&req).expect("plan again").plan.is_empty());
}

#[test]
fn schema_diff_reports_column_order_warnings_without_planning_a_rewrite() {
    let from = File::new("CREATE TABLE public.t (a int, b text);\n");
    let to = File::new("CREATE TABLE public.t (b text, a int);\n");
    let (spec, _db) = shadow();
    let res = api::schema_diff(&api::DiffRequest {
        from: Source::Sql(from.0.clone()),
        to: Source::Sql(to.0.clone()),
        shadow: spec,
        options: Options::default(),
    })
    .expect("diff");
    assert!(res.plan.is_empty(), "{:?}", res.plan.statements);
    assert!(res.changes.is_empty(), "{:?}", res.changes);
    let [warning] = res.warnings.as_slice() else { panic!("one warning: {:?}", res.warnings) };
    assert_eq!(warning.table, pgmig_model::QualName::new("public", "t"));
    assert_eq!(warning.current, ["a", "b"]);
    assert_eq!(warning.desired, ["b", "a"]);
    assert!(warning.to_string().contains("desired column order (b, a)"), "{warning}");
}

#[test]
fn schema_diff_warns_when_a_sequence_does_not_go_on_from_an_identity() {
    let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/sequences");
    let warned = |case: &str| {
        let (spec, _db) = shadow();
        let res = api::schema_diff(&api::DiffRequest {
            from: Source::Sql(corpus.join(case).join("from.sql")),
            to: Source::Sql(corpus.join(case).join("to.sql")),
            shadow: spec,
            options: Options::default(),
        })
        .expect("diff");
        res.sequence_warnings
    };
    let warnings = warned("identity_to_other_sequences");
    let seen: Vec<_> = warnings.iter().map(|w| (w.table.name.as_str(), w.column.as_str(), w.sequence.name.as_str())).collect();
    assert_eq!(seen, [("a", "id", "kept"), ("b", "id", "shared"), ("c", "id", "shared")]);
    let message = warnings[0].to_string();
    assert!(message.starts_with("column public.a.id: sequence public.kept does not go on from the position"), "{message}");
    // Each new sequence goes on from its identity.
    assert_eq!(warned("identity_to_serial_with_rows"), []);
}
