//! Functions and procedures: inspection, diff, plan and apply round-trips.

use std::path::PathBuf;

use pgmig::{Filter, Options, ShadowSpec, Source, apply, diff, inspect, load_model, schema_plan_apply};
use pgmig_model::{ArgMode, ParallelSafety, QualName, RoutineId, Volatility};

use crate::support::{TestDb, postgres_dsn};

struct SqlFile(PathBuf);

impl SqlFile {
    fn new(sql: &str) -> SqlFile {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "pgmig_functions_{}_{}.sql",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&path, sql).expect("write sql");
        SqlFile(path)
    }

    fn source(&self) -> Source {
        Source::Sql(self.0.clone())
    }
}

impl Drop for SqlFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn shadow_spec() -> (ShadowSpec, Option<TestDb>) {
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

fn function_id(name: QualName, args: &[&str]) -> RoutineId {
    RoutineId::new(name, args.iter().map(|a| (*a).to_owned()).collect())
}

#[test]
fn inspect_reads_functions_procedures_attributes_and_overloads() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA app; \
         CREATE FUNCTION app.f(a integer, b text) RETURNS integer LANGUAGE sql IMMUTABLE STRICT SECURITY DEFINER PARALLEL SAFE COST 5 SET search_path = app, public AS 'SELECT 1'; \
         COMMENT ON FUNCTION app.f(integer, text) IS 'a function'; \
         CREATE FUNCTION app.f(x bigint) RETURNS bigint LANGUAGE sql AS 'SELECT x'; \
         CREATE PROCEDURE app.p(a integer, INOUT b text) LANGUAGE sql SECURITY DEFINER SET search_path = app AS 'SELECT 1'; \
         COMMENT ON PROCEDURE app.p(integer, text) IS 'a procedure';",
    )
    .expect("load");
    let model = inspect(&mut conn).expect("inspect");
    let f = &model.functions[&function_id(QualName::new("app", "f"), &["integer", "text"])];
    assert_eq!(f.result.as_deref(), Some("integer"));
    assert_eq!(f.language, "sql");
    assert_eq!(f.volatility, Volatility::Immutable);
    assert!(f.strict && f.security_definer && !f.leakproof);
    assert_eq!(f.parallel_safety, ParallelSafety::Safe);
    assert_eq!(f.cost, "5");
    assert_eq!(f.rows, "0");
    assert_eq!(f.config, ["search_path=app, public"]);
    assert_eq!(f.body, "SELECT 1");
    assert_eq!(f.comment.as_deref(), Some("a function"));
    assert_eq!(
        f.args.iter().map(|a| (a.mode, a.name.as_deref(), a.type_name.as_str())).collect::<Vec<_>>(),
        [(ArgMode::In, Some("a"), "integer"), (ArgMode::In, Some("b"), "text")]
    );
    // Overloads are distinct.
    let overload = &model.functions[&function_id(QualName::new("app", "f"), &["bigint"])];
    assert_eq!(overload.body, "SELECT x");
    assert_eq!(overload.volatility, Volatility::Volatile);
    assert_eq!(overload.parallel_safety, ParallelSafety::Unsafe);
    assert_eq!(model.functions.len(), 2);
    let p = &model.procedures[&function_id(QualName::new("app", "p"), &["integer", "text"])];
    assert_eq!(p.result, None);
    assert_eq!(p.comment.as_deref(), Some("a procedure"));
    assert!(p.security_definer);
    assert_eq!(p.config, ["search_path=app"]);
    assert_eq!(
        p.args.iter().map(|a| (a.mode, a.name.as_deref(), a.type_name.as_str())).collect::<Vec<_>>(),
        [(ArgMode::In, Some("a"), "integer"), (ArgMode::InOut, Some("b"), "text")]
    );
}

#[test]
fn function_and_procedure_changes_apply_and_leave_nothing() {
    let db = target(
        "CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a'; \
         CREATE FUNCTION public.gone(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a'; \
         CREATE PROCEDURE public.p(a integer) LANGUAGE sql AS 'SELECT 1';",
    );
    let desired = SqlFile::new(
        "CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql STABLE STRICT PARALLEL RESTRICTED COST 7 SET work_mem = '64MB' AS 'SELECT a + 1'; \
         COMMENT ON FUNCTION public.f(integer) IS 'changed'; \
         CREATE FUNCTION public.f(a bigint) RETURNS bigint LANGUAGE sql AS 'SELECT a + 1'; \
         CREATE PROCEDURE public.p(a integer) LANGUAGE sql SECURITY DEFINER AS 'SELECT 2'; \
         COMMENT ON PROCEDURE public.p(integer) IS 'a procedure';",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.contains("CREATE OR REPLACE FUNCTION public.f(a integer)"), "{sql}");
    assert!(sql.contains("CREATE OR REPLACE PROCEDURE public.p(a integer)"), "{sql}");
    assert!(sql.contains("CREATE FUNCTION public.f(a bigint)"), "{sql}");
    assert!(sql.contains("DROP FUNCTION public.gone(integer)"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
    let mut conn = db.connect();
    let model = inspect(&mut conn).expect("inspect");
    let f = &model.functions[&function_id(QualName::new("public", "f"), &["integer"])];
    assert_eq!(f.body, "SELECT a + 1");
    assert_eq!(f.cost, "7");
    assert_eq!(f.config, ["work_mem=64MB"]);
    assert_eq!(f.comment.as_deref(), Some("changed"));
    assert_eq!(f.volatility, Volatility::Stable);
    assert_eq!(f.parallel_safety, ParallelSafety::Restricted);
    let p = &model.procedures[&function_id(QualName::new("public", "p"), &["integer"])];
    assert_eq!(p.body, "SELECT 2");
    assert!(p.security_definer);
    assert_eq!(p.comment.as_deref(), Some("a procedure"));
}

#[test]
fn return_type_and_argument_changes_drop_and_recreate() {
    let db = target(
        "CREATE FUNCTION public.ret(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a'; \
         CREATE FUNCTION public.ren(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a';",
    );
    let desired = SqlFile::new(
        "CREATE FUNCTION public.ret(a integer) RETURNS bigint LANGUAGE sql AS 'SELECT a::bigint'; \
         CREATE FUNCTION public.ren(b integer) RETURNS integer LANGUAGE sql AS 'SELECT b';",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.contains("DROP FUNCTION public.ret(integer)"), "{sql}");
    assert!(sql.contains("CREATE FUNCTION public.ret(a integer)\n RETURNS bigint"), "{sql}");
    assert!(sql.contains("DROP FUNCTION public.ren(integer)"), "{sql}");
    assert!(sql.contains("CREATE FUNCTION public.ren(b integer)"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}

#[test]
fn functions_follow_filters_and_schema_scope() {
    let from = SqlFile::new(
        "CREATE TABLE public.t (id int); \
         CREATE FUNCTION public.f(a int) RETURNS int LANGUAGE sql AS 'SELECT a'; \
         CREATE PROCEDURE public.p(a int) LANGUAGE sql AS 'SELECT 1';",
    );
    let to = SqlFile::new(
        "CREATE TABLE public.t (id int); \
         CREATE FUNCTION public.f(a int) RETURNS int LANGUAGE sql AS 'SELECT a + 1'; \
         CREATE PROCEDURE public.p(a int) LANGUAGE sql AS 'SELECT 2';",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let opts = Options { filter: Filter::parse(&["function:public.f"], &[] as &[&str]).expect("filter"), ..Options::default() };
    let filtered = pgmig::schema_diff(&from.source(), &to.source(), &shadow, &opts).expect("diff");
    assert_eq!(filtered.statements.len(), 1, "{:?}", filtered.statements);
    assert!(filtered.statements[0].contains("CREATE OR REPLACE FUNCTION public.f"), "{:?}", filtered.statements);
    let app = Options { schema: Some("app".into()), ..Options::default() };
    let empty = SqlFile::new("");
    let diffed = pgmig::schema_diff(&from.source(), &empty.source(), &shadow, &app).expect("scoped diff");
    assert!(diffed.is_empty(), "{:?}", diffed.statements);
    let full = pgmig::schema_diff(&from.source(), &to.source(), &shadow, &Options::default()).expect("diff");
    assert_eq!(full.statements.len(), 2, "{:?}", full.statements);
}

#[test]
fn routine_argument_modes_and_set_returning_round_trip() {
    let db = target("CREATE FUNCTION public.old(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a';");
    let desired = SqlFile::new(
        "CREATE FUNCTION public.tf(a integer) RETURNS TABLE(x integer, y text) LANGUAGE sql ROWS 10 AS 'SELECT a, ''z''::text'; \
         CREATE FUNCTION public.of(OUT a integer, OUT b text) RETURNS record LANGUAGE sql AS 'SELECT 1, ''z''::text'; \
         CREATE FUNCTION public.vi(VARIADIC xs integer[]) RETURNS integer LANGUAGE sql AS 'SELECT 1'; \
         CREATE FUNCTION public.sr() RETURNS SETOF integer LANGUAGE sql ROWS 25 AS 'SELECT 1'; \
         CREATE PROCEDURE public.p(INOUT a integer) LANGUAGE sql AS 'SELECT 2';",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let planned = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    apply(&db.conninfo, &planned).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}

#[test]
fn routines_used_in_table_defaults_are_ordered_around_tables() {
    let (shadow, _shadow_db) = shadow_spec();
    let desired = SqlFile::new(
        "CREATE FUNCTION public.f() RETURNS integer LANGUAGE sql AS 'SELECT 1'; \
         CREATE TABLE public.t (id integer DEFAULT public.f());",
    );
    let model = load_model(&desired.source(), &shadow).expect("model");
    let id = function_id(QualName::new("public", "f"), &[]);
    assert_eq!(model.tables[&QualName::new("public", "t")].columns[0].default_functions, [id]);
    let created = pgmig::plan(&diff(&pgmig::Model::empty_database(), &model)).expect("create plan");
    let sql = created.to_sql();
    assert!(sql.find("CREATE FUNCTION public.f").expect("function") < sql.find("CREATE TABLE public.t").expect("table"), "{sql}");
    let dropped = pgmig::plan(&diff(&model, &pgmig::Model::empty_database())).expect("drop plan");
    let sql = dropped.to_sql();
    assert!(sql.find("DROP TABLE public.t").expect("table") < sql.find("DROP FUNCTION public.f").expect("function"), "{sql}");

    // A new default that calls a newly created function orders the function first.
    let db = target("CREATE TABLE public.t (id integer);");
    let desired = SqlFile::new(
        "CREATE FUNCTION public.g() RETURNS integer LANGUAGE sql AS 'SELECT 2'; \
         CREATE TABLE public.t (id integer DEFAULT public.g());",
    );
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.find("CREATE FUNCTION public.g").expect("function") < sql.find("SET DEFAULT").expect("default"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}

#[test]
fn a_function_becoming_a_procedure_is_dropped_and_created() {
    let db = target("CREATE FUNCTION public.f() RETURNS integer LANGUAGE sql AS 'SELECT 1';");
    let desired = SqlFile::new("CREATE PROCEDURE public.f() LANGUAGE sql AS 'SELECT 1';");
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.find("DROP FUNCTION public.f()").expect("drop") < sql.find("CREATE PROCEDURE public.f()").expect("create"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}

#[test]
fn routine_drops_honor_if_exists_and_cascade() {
    let db = target(
        "CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a'; \
         CREATE PROCEDURE public.p(a integer) LANGUAGE sql AS 'SELECT 1';",
    );
    let desired = SqlFile::new("");
    let (shadow, _shadow_db) = shadow_spec();
    let opts = Options { if_exists: true, cascade: true, ..Options::default() };
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &opts).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.contains("DROP FUNCTION IF EXISTS public.f(integer) CASCADE"), "{sql}");
    assert!(sql.contains("DROP PROCEDURE IF EXISTS public.p(integer) CASCADE"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
}

#[test]
fn routines_depend_on_their_types() {
    let desired = SqlFile::new(
        "CREATE SCHEMA app; \
         CREATE TYPE app.mood AS ENUM ('ok'); \
         CREATE FUNCTION app.f(m app.mood) RETURNS app.mood LANGUAGE sql AS 'SELECT m';",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let model = load_model(&desired.source(), &shadow).expect("model");
    let changes = diff(&pgmig::Model::empty_database(), &model);
    let planned = pgmig::plan(&changes).expect("plan");
    let sql = planned.to_sql();
    let enum_at = sql.find("CREATE TYPE app.mood").expect("enum create");
    let func_at = sql.find("CREATE FUNCTION app.f").expect("function create");
    assert!(enum_at < func_at, "{sql}");
    let reverse = pgmig::plan(&diff(&model, &pgmig::Model::empty_database())).expect("drop plan");
    let sql = reverse.to_sql();
    let func_at = sql.find("DROP FUNCTION app.f(app.mood)").expect("function drop");
    let enum_at = sql.find("DROP TYPE app.mood").expect("enum drop");
    assert!(func_at < enum_at, "{sql}");
}

/// Real Postgres only: pgmem rejects `CREATE AGGREGATE` (0A000, tinkworks/pgmem#117).
#[test]
fn aggregates_are_not_modeled_as_functions() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem rejects CREATE AGGREGATE");
        return;
    }
    let db = target(
        "CREATE FUNCTION public.agg_sfunc(integer, integer) RETURNS integer LANGUAGE sql AS 'SELECT $1 + $2'; \
         CREATE AGGREGATE public.agg(integer) (SFUNC = public.agg_sfunc, STYPE = integer); \
         CREATE FUNCTION public.win(integer) RETURNS integer LANGUAGE sql WINDOW AS 'SELECT 1';",
    );
    let mut conn = db.connect();
    let model = inspect(&mut conn).expect("inspect");
    assert!(model.functions.contains_key(&function_id(QualName::new("public", "agg_sfunc"), &["integer", "integer"])));
    assert!(!model.functions.contains_key(&function_id(QualName::new("public", "agg"), &["integer"])));
    assert!(!model.procedures.contains_key(&function_id(QualName::new("public", "agg"), &["integer"])));
    assert!(!model.functions.contains_key(&function_id(QualName::new("public", "win"), &["integer"])));
    let desired = SqlFile::new("");
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(!sql.contains("DROP FUNCTION public.agg(integer)"), "{sql}");
    assert!(sql.contains("DROP FUNCTION public.agg_sfunc(integer, integer)"), "{sql}");
}

/// Real Postgres only: pgmem keeps a `BEGIN ATOMIC` body as a string, with no record of what it uses
/// (tinkworks/pgmem#387).
#[test]
fn a_function_whose_sql_body_uses_a_changed_column_is_recreated_with_what_calls_it() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem has no SQL-standard bodies (tinkworks/pgmem#387)");
        return;
    }
    let schema = |ty: &str| {
        format!(
            "CREATE TYPE public.pair AS (a {ty}, b text); \
             CREATE TABLE public.t (id {ty}, name text); \
             CREATE FUNCTION public.make() RETURNS public.pair LANGUAGE sql AS 'SELECT NULL::public.pair'; \
             CREATE VIEW public.part AS SELECT (public.make()).a IS NULL AS missing; \
             CREATE FUNCTION public.named(n text) RETURNS bigint LANGUAGE sql \
               BEGIN ATOMIC SELECT count(*) FROM public.t WHERE id > 0 AND name = n; END; \
             CREATE FUNCTION public.calls() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT public.named('x'); END; \
             CREATE FUNCTION public.beside() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(name) FROM public.t; END; \
             CREATE VIEW public.v AS SELECT public.calls() AS n;"
        )
    };
    let db = target(&schema("integer"));
    let to = schema("bigint");
    let desired = SqlFile::new(&to);
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    for name in ["FUNCTION public.named(", "FUNCTION public.calls(", "VIEW public.v", "VIEW public.part"] {
        assert!(sql.contains(&format!("DROP {name}")) && sql.contains(&format!("CREATE {name}")), "{name}: {sql}");
    }
    assert!(!sql.contains("public.beside") && !sql.contains("public.make() RETURNS"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}

#[test]
fn sql_body_functions_and_procedures_round_trip() {
    let db = target(
        "CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT a + 1; END; \
         CREATE PROCEDURE public.p(a integer) LANGUAGE sql BEGIN ATOMIC SELECT 1; END;",
    );
    let desired = SqlFile::new(
        "CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql BEGIN ATOMIC SELECT a * 2; END; \
         CREATE PROCEDURE public.p(a integer) LANGUAGE sql BEGIN ATOMIC SELECT 2; END;",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let on_postgres = postgres_dsn().is_some();
    let model = load_model(&desired.source(), &shadow).expect("desired model");
    let f = &model.functions[&function_id(QualName::new("public", "f"), &["integer"])];
    let p = &model.procedures[&function_id(QualName::new("public", "p"), &["integer"])];
    if on_postgres {
        assert!(f.sql_body && p.sql_body, "sql_body flag");
        assert!(f.body.contains("BEGIN ATOMIC") && f.body.contains("a * 2"), "{}", f.body);
        assert!(p.body.contains("BEGIN ATOMIC") && p.body.contains("SELECT 2"), "{}", p.body);
    } else {
        assert!(!f.sql_body && !p.sql_body, "pgmem has no sql_body (#387)");
        assert!(!f.body.contains("BEGIN ATOMIC"), "{}", f.body);
    }
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    if on_postgres {
        assert!(sql.contains("BEGIN ATOMIC") && sql.contains("SELECT (a * 2)"), "{sql}");
        assert!(!sql.contains("AS $function$") && !sql.contains("AS $procedure$"), "{sql}");
    } else {
        assert!(!sql.contains("BEGIN ATOMIC"), "{sql}");
        assert!(sql.contains("AS $function$") && sql.contains("AS $procedure$"), "{sql}");
    }
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
    let mut conn = db.connect();
    let model = inspect(&mut conn).expect("inspect");
    let f = &model.functions[&function_id(QualName::new("public", "f"), &["integer"])];
    let p = &model.procedures[&function_id(QualName::new("public", "p"), &["integer"])];
    assert_eq!(f.sql_body, on_postgres, "{}", f.body);
    assert_eq!(p.sql_body, on_postgres, "{}", p.body);
    assert!(f.body.contains("a * 2"), "{}", f.body);
    assert!(p.body.contains("SELECT 2"), "{}", p.body);
}

#[test]
fn views_and_matviews_using_functions_are_ordered_around_them() {
    let db = target("CREATE TABLE public.t (id integer);");
    let desired = SqlFile::new(
        "CREATE TABLE public.t (id integer); \
         CREATE FUNCTION public.fn(x integer) RETURNS integer LANGUAGE sql AS 'SELECT x + 1'; \
         CREATE VIEW public.v AS SELECT public.fn(id) AS id FROM public.t; \
         CREATE MATERIALIZED VIEW public.mv AS SELECT public.fn(id) AS id FROM public.t WITH NO DATA;",
    );
    let fn_id = function_id(QualName::new("public", "fn"), &["integer"]);
    let (shadow, _shadow_db) = shadow_spec();
    let model = load_model(&desired.source(), &shadow).expect("model");
    assert_eq!(model.views[&QualName::new("public", "v")].routine_dependencies.as_slice(), std::slice::from_ref(&fn_id));
    assert_eq!(model.materialized_views[&QualName::new("public", "mv")].routine_dependencies.as_slice(), std::slice::from_ref(&fn_id));
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    let function = sql.find("CREATE FUNCTION public.fn").expect("function");
    assert!(function < sql.find("CREATE VIEW public.v").expect("view"), "{sql}");
    assert!(function < sql.find("CREATE MATERIALIZED VIEW public.mv").expect("matview"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());

    let empty = SqlFile::new("");
    let drops = schema_plan_apply(&db.conninfo, &empty.source(), &shadow, &Options::default()).expect("drop plan");
    let sql = drops.to_sql();
    let function = sql.find("DROP FUNCTION public.fn(integer)").expect("function drop");
    assert!(sql.find("DROP VIEW public.v").expect("view drop") < function, "{sql}");
    assert!(sql.find("DROP MATERIALIZED VIEW public.mv").expect("matview drop") < function, "{sql}");
    apply(&db.conninfo, &drops).expect("drop apply");
}

/// A dropped table and the dropped function its default calls, which uses the table: the default goes
/// first. Real Postgres only: pgmem records nothing of a `BEGIN ATOMIC` body (tinkworks/pgmem#387).
#[test]
fn a_table_is_dropped_with_the_function_its_default_calls_which_reads_the_table() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem has no SQL-standard bodies (tinkworks/pgmem#387)");
        return;
    }
    let pos = "CREATE TABLE public.pos (id integer, n integer); ";
    let cases = [
        (
            "directly",
            format!(
                "{pos}CREATE FUNCTION public.f() RETURNS integer LANGUAGE sql \
                   BEGIN ATOMIC SELECT coalesce(max(n), 0) + 1 FROM public.pos; END; \
                 ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
            ),
        ),
        (
            "through a view and another function",
            format!(
                "{pos}CREATE VIEW public.v AS SELECT n FROM public.pos; \
                 CREATE FUNCTION public.g() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM public.v; END; \
                 CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT public.g(); END; \
                 ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
            ),
        ),
        (
            "through a sequence the table owns",
            format!(
                "{pos}CREATE SEQUENCE public.s OWNED BY public.pos.id; \
                 CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT nextval('public.s'); END; \
                 ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
            ),
        ),
        (
            "through another table's default",
            format!(
                "{pos}CREATE TABLE public.other (id integer, n integer); \
                 CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM public.other; END; \
                 CREATE FUNCTION public.g() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM public.pos; END; \
                 ALTER TABLE public.pos ALTER n SET DEFAULT public.f(); \
                 ALTER TABLE public.other ALTER n SET DEFAULT public.g();"
            ),
        ),
        (
            "through a partition",
            "CREATE TABLE public.pos (id integer, n integer) PARTITION BY RANGE (id); \
             CREATE TABLE public.pos_1 PARTITION OF public.pos FOR VALUES FROM (0) TO (10); \
             CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM public.pos_1; END; \
             ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
                .to_owned(),
        ),
    ];
    let desired = SqlFile::new("");
    for (name, from) in &cases {
        for all in [false, true] {
            let db = target(from);
            let (shadow, _shadow_db) = shadow_spec();
            let options = Options { if_exists: all, cascade: all, ..Options::default() };
            let plan =
                schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).unwrap_or_else(|e| panic!("{name}: plan: {e}"));
            assert!(plan.to_sql().contains("ALTER COLUMN n DROP DEFAULT"), "{name}: {}", plan.to_sql());
            apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: apply: {e}\n{}", plan.to_sql()));
            let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).expect("plan again");
            assert!(again.is_empty(), "{name}: changes left after apply:\n{}", again.to_sql());
        }
    }
}

/// As above, where what the function reads is tied to the table by another table's sequence, by a
/// column of a table that stays, by the partitioned table the table is detached from, or by a view
/// that is created again. Real Postgres only (tinkworks/pgmem#387).
#[test]
fn a_default_is_dropped_first_when_its_function_reaches_the_table_through_other_changes() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem has no SQL-standard bodies (tinkworks/pgmem#387)");
        return;
    }
    let pos = "CREATE TABLE public.pos (id integer, n integer); ";
    let reads_c = "CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(c) FROM public.t; END; \
                   ALTER TABLE public.pos ALTER n SET DEFAULT public.f();";
    let cases = [
        (
            "a dropped table's default reads a sequence the table owns",
            "CREATE TABLE public.pos (id serial, n integer); \
             CREATE TABLE public.a (id integer DEFAULT nextval('public.pos_id_seq')); \
             CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM public.a; END; \
             ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
                .to_owned(),
            "",
        ),
        (
            "a dropped column has the table's row type",
            format!("{pos}CREATE TABLE public.t (id integer, c public.pos); {reads_c}"),
            "CREATE TABLE public.t (id integer);",
        ),
        (
            "a dropped column's default reads a sequence the table owns",
            format!(
                "{pos}CREATE SEQUENCE public.s OWNED BY public.pos.id; \
                 CREATE TABLE public.t (id integer, c bigint DEFAULT nextval('public.s')); {reads_c}"
            ),
            "CREATE TABLE public.t (id integer);",
        ),
        (
            "a dropped column owns a sequence the function reads",
            format!(
                "{pos}CREATE TABLE public.t (id integer, c public.pos); \
                 CREATE SEQUENCE public.s OWNED BY public.t.c; \
                 CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT nextval('public.s'); END; \
                 ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
            ),
            "CREATE TABLE public.t (id integer);",
        ),
        (
            "a column changes from the table's row type",
            format!("{pos}CREATE TABLE public.t (id integer, c public.pos); {reads_c}"),
            "CREATE TABLE public.t (id integer, c text);",
        ),
        (
            "a dropped column of the parent a dropped partition is detached from",
            "CREATE TABLE public.t (id integer PRIMARY KEY, c integer, n integer) PARTITION BY RANGE (id); \
             CREATE TABLE public.pos PARTITION OF public.t FOR VALUES FROM (0) TO (10); \
             CREATE TABLE public.r (id integer REFERENCES public.t (id)); \
             CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(c) FROM public.t; END; \
             ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
                .to_owned(),
            "CREATE TABLE public.t (id integer PRIMARY KEY, n integer) PARTITION BY RANGE (id); \
             CREATE TABLE public.r (id integer REFERENCES public.t (id));",
        ),
        (
            "a view moves from the table to a recreated view the function reads",
            format!(
                "{pos}CREATE VIEW public.v AS SELECT 1 AS id, 2 AS x; \
                 CREATE VIEW public.w AS SELECT id FROM public.pos; \
                 CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM public.v; END; \
                 ALTER TABLE public.pos ALTER n SET DEFAULT public.f();"
            ),
            "CREATE VIEW public.v AS SELECT 1 AS id; CREATE VIEW public.w AS SELECT id FROM public.v;",
        ),
    ];
    for (name, from, to) in &cases {
        let desired = SqlFile::new(to);
        for all in [false, true] {
            let db = target(from);
            let (shadow, _shadow_db) = shadow_spec();
            let options = Options { if_exists: all, cascade: all, ..Options::default() };
            let plan =
                schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).unwrap_or_else(|e| panic!("{name}: plan: {e}"));
            assert!(plan.to_sql().contains("ALTER COLUMN n DROP DEFAULT"), "{name}: {}", plan.to_sql());
            apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: apply: {e}\n{}", plan.to_sql()));
            let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).expect("plan again");
            assert!(again.is_empty(), "{name}: changes left after apply:\n{}", again.to_sql());
        }
    }
}

/// A generated column's expression cannot be dropped as a default, so only `CASCADE` can drop such a
/// table and function. Real Postgres only (tinkworks/pgmem#387).
#[test]
fn a_table_is_dropped_by_cascade_with_the_function_its_generated_column_calls_which_reads_the_table() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem has no SQL-standard bodies (tinkworks/pgmem#387)");
        return;
    }
    let generated = "ALTER TABLE public.pos ADD n bigint GENERATED ALWAYS AS (public.f()) STORED;";
    let cases = [
        (
            "directly",
            format!(
                "CREATE TABLE public.pos (id integer); \
                 CREATE FUNCTION public.f() RETURNS bigint IMMUTABLE LANGUAGE sql \
                   BEGIN ATOMIC SELECT count(*) FROM public.pos; END; \
                 {generated}"
            ),
            "",
        ),
        (
            "through a recreated view",
            format!(
                "CREATE TABLE public.pos (id integer); \
                 CREATE VIEW public.v AS SELECT 1 AS id, 2 AS x; \
                 CREATE VIEW public.w AS SELECT id FROM public.pos; \
                 CREATE FUNCTION public.f() RETURNS bigint IMMUTABLE LANGUAGE sql \
                   BEGIN ATOMIC SELECT count(*) FROM public.v; END; \
                 {generated}"
            ),
            "CREATE VIEW public.v AS SELECT 1 AS id; CREATE VIEW public.w AS SELECT id FROM public.v;",
        ),
    ];
    for (name, from, to) in &cases {
        let db = target(from);
        let desired = SqlFile::new(to);
        let (shadow, _shadow_db) = shadow_spec();
        let options = Options { if_exists: true, cascade: true, ..Options::default() };
        let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).unwrap_or_else(|e| panic!("{name}: plan: {e}"));
        apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: apply: {e}\n{}", plan.to_sql()));
        let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).expect("plan again");
        assert!(again.is_empty(), "{name}: changes left after apply:\n{}", again.to_sql());
    }
}

/// A generated column and the dropped function it calls, which uses something else: the table goes
/// first, as it must without `CASCADE`.
#[test]
fn a_table_is_dropped_before_the_function_its_generated_column_calls() {
    let db = target(
        "CREATE TYPE public.e AS ENUM ('a', 'b'); \
         CREATE FUNCTION public.f(x public.e) RETURNS integer IMMUTABLE LANGUAGE sql AS 'SELECT 1'; \
         CREATE TABLE public.pos (id integer, n integer GENERATED ALWAYS AS (public.f('a'::public.e)) STORED);",
    );
    let desired = SqlFile::new("");
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("apply: {e}\n{}", plan.to_sql()));
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}

/// A sequence replaced by another under its name, or under a new one, and the functions that use it.
/// Real Postgres only: pgmem records nothing of a `BEGIN ATOMIC` body (tinkworks/pgmem#387).
#[test]
fn functions_that_use_a_replaced_sequence_use_the_new_one() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem has no SQL-standard bodies (tinkworks/pgmem#387)");
        return;
    }
    let serial = "CREATE TABLE public.t (id serial); ";
    let identity = "CREATE TABLE public.t (id integer GENERATED BY DEFAULT AS IDENTITY); ";
    // `calls` is the default of a table that stays, so `f` can be replaced but not dropped.
    let function = |seq: &str, plus: &str| {
        format!(
            "CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT nextval('public.{seq}'){plus}; END; \
             CREATE TABLE public.calls (id bigint DEFAULT public.f()); "
        )
    };
    let procedure =
        |plus: &str| format!("CREATE PROCEDURE public.p() LANGUAGE sql BEGIN ATOMIC SELECT nextval('public.t_id_seq'){plus}; END; ");
    let own = "CREATE SEQUENCE public.own; CREATE TABLE public.t (id integer NOT NULL DEFAULT nextval('public.own')); \
               ALTER SEQUENCE public.own OWNED BY public.t.id; ";
    let down = "CREATE TABLE public.t (id integer GENERATED BY DEFAULT AS IDENTITY (INCREMENT BY -1)); ";
    let plain = "CREATE FUNCTION public.g() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT nextval('public.t_id_seq'); END; ";
    let cases = [
        ("serial to identity, changed", [serial, &function("t_id_seq", "")].concat(), [identity, &function("t_id_seq", " + 1")].concat()),
        ("serial to identity, unchanged", [serial, &function("t_id_seq", "")].concat(), [identity, &function("t_id_seq", "")].concat()),
        ("identity to serial, changed", [identity, &function("t_id_seq", "")].concat(), [serial, &function("t_id_seq", " + 1")].concat()),
        ("identity to serial, unchanged", [identity, &function("t_id_seq", "")].concat(), [serial, &function("t_id_seq", "")].concat()),
        ("a procedure, changed", [serial, &procedure("")].concat(), [identity, &procedure(" + 1")].concat()),
        ("a procedure, unchanged", [serial, &procedure("")].concat(), [identity, &procedure("")].concat()),
        ("a sequence of another name", [own, &function("own", "")].concat(), [identity, &function("t_id_seq", "")].concat()),
        ("an identity that does not go on from it", [serial, plain].concat(), [down, plain].concat()),
    ];
    for (name, from, to) in &cases {
        let desired = SqlFile::new(to);
        for all in [false, true] {
            let db = target(from);
            let (shadow, _shadow_db) = shadow_spec();
            let options = Options { if_exists: all, cascade: all, ..Options::default() };
            let plan =
                schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).unwrap_or_else(|e| panic!("{name}: plan: {e}"));
            apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: apply: {e}\n{}", plan.to_sql()));
            let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).expect("plan again");
            assert!(again.is_empty(), "{name}: changes left after apply:\n{}", again.to_sql());
        }
    }
}

/// A view or function that moves off something dropped for good, to something made only after that
/// drop, is dropped and created again; one that can be replaced first still is, and a view over a
/// partition that outlives its parent is left alone. The function cases need real Postgres: pgmem
/// records nothing of a `BEGIN ATOMIC` body (tinkworks/pgmem#387).
fn moves_off_dropped_objects(all: bool) {
    let e = |values: &str| format!("CREATE TYPE public.e AS ENUM ({values}); CREATE TABLE public.y (id integer, k public.e); ");
    let (old, new) = (e("'a', 'b'"), e("'a'"));
    let x = "CREATE TABLE public.x (id integer, k public.e); ";
    let of = |body: &str| format!("CREATE VIEW public.v AS {body}; ");
    let (of_x, of_y) = (of("SELECT id FROM public.x"), of("SELECT id FROM public.y WHERE k IS NOT NULL"));
    let f = |body: &str| format!("CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC {body}; END; ");
    let g = |ty: &str| format!("CREATE FUNCTION public.g() RETURNS {ty} LANGUAGE sql AS 'SELECT 1'; ");
    let parent = "CREATE TABLE public.p (id integer, k public.e) PARTITION BY LIST (id); ";
    let (domain, composite) = ("CREATE DOMAIN public.d AS integer; ", "CREATE TYPE public.c AS (n integer); ");
    let y_of = |ty: &str| format!("CREATE TABLE public.y (id integer, k {ty}); ");
    let at = "CREATE TABLE public.y (id integer, at timestamp); \
              CREATE MATERIALIZED VIEW public.vm AS SELECT id, at::pg_catalog.date AS d FROM public.y; ";
    let by_day = of("SELECT id, at::pg_catalog.date AS d FROM public.y");
    // A name, both states, and whether `v` (or `vm`) or `f` is dropped and created again.
    let cases = [
        ("a table", [&old[..], x, &of_x].concat(), [&new[..], &of_y].concat(), true),
        ("a table, to what is there", [&old[..], x, &of_x].concat(), [&new[..], &of("SELECT id FROM public.y")].concat(), false),
        (
            "a table, through a view that goes too",
            [&old[..], x, "CREATE VIEW public.u AS SELECT id FROM public.x; ", &of("SELECT id FROM public.u")].concat(),
            [&new[..], &of_y].concat(),
            true,
        ),
        (
            "a table of a composite type whose attribute changes type, by a function",
            ["CREATE TYPE public.c AS (n integer); CREATE TABLE public.x (id integer, k public.c); ", &f("SELECT count(id) FROM public.x")]
                .concat(),
            ["CREATE TYPE public.c AS (n bigint); ", &f("SELECT 1::bigint WHERE (NULL::public.c).n IS NULL")].concat(),
            true,
        ),
        (
            "a table whose default calls a recreated function",
            [&g("integer"), "CREATE TABLE public.x (id integer, n integer DEFAULT public.g()); ", &of_x].concat(),
            [&g("bigint")[..], &of("SELECT 1 AS id WHERE public.g() > 0")].concat(),
            true,
        ),
        (
            "a table whose sequence's name a table takes",
            ["CREATE TABLE public.x (id integer, n serial); ", &of_x].concat(),
            ["CREATE TABLE public.x_n_seq (id integer); ", &of("SELECT id FROM public.x_n_seq")].concat(),
            true,
        ),
        (
            "a partition of a table that is created again",
            [
                "CREATE TABLE public.p (id integer) PARTITION BY LIST (id); \
                 CREATE TABLE public.x PARTITION OF public.p FOR VALUES IN (1); ",
                &of_x,
            ]
            .concat(),
            ["CREATE VIEW public.p AS SELECT 1 AS id; ", &of("SELECT id FROM public.p")].concat(),
            true,
        ),
        (
            "a domain",
            [&old[..], "CREATE DOMAIN public.d AS public.e; ", &of("SELECT 1 AS id WHERE 'a'::public.d IS NOT NULL")].concat(),
            [&new[..], &of_y].concat(),
            true,
        ),
        (
            "a composite type",
            [&old[..], "CREATE TYPE public.c AS (n public.e); ", &of("SELECT 1 AS id WHERE NULL::public.c IS NULL")].concat(),
            [&new[..], &of_y].concat(),
            true,
        ),
        (
            "a table, to a column that stops using a dropped domain",
            [domain, "CREATE TABLE public.x (id integer, k public.d); ", &y_of("public.d"), &of_x].concat(),
            [&y_of("integer")[..], &of_y].concat(),
            false,
        ),
        (
            "a table, to a column that stops using a dropped composite type",
            [composite, "CREATE TABLE public.x (id integer, k public.c); ", &y_of("public.c[]"), &of_x].concat(),
            [&y_of("text")[..], &of_y].concat(),
            false,
        ),
        (
            "a table, to a column that stops using a recreated enum",
            [&old[..], x, &of_x].concat(),
            ["CREATE TYPE public.e AS ENUM ('a'); ", &y_of("text"), &of_y].concat(),
            false,
        ),
        (
            "a table, to a column that stops using a dropped domain over a recreated enum",
            [
                "CREATE TYPE public.e AS ENUM ('a', 'b'); CREATE DOMAIN public.d AS public.e; \
                 CREATE TABLE public.x (id integer, k public.d); ",
                &y_of("public.d"),
                &of_x,
            ]
            .concat(),
            ["CREATE TYPE public.e AS ENUM ('a'); ", &y_of("text"), &of_y].concat(),
            false,
        ),
        (
            "a domain, to a column that stops using it",
            [domain, &y_of("public.d"), &of("SELECT 1 AS id WHERE 1::public.d IS NOT NULL")].concat(),
            [&y_of("integer")[..], &of_y].concat(),
            false,
        ),
        (
            "a table, by a function, to a column that stops using a dropped domain",
            [domain, "CREATE TABLE public.x (id integer, k public.d); ", &y_of("public.d"), &f("SELECT count(id) FROM public.x")].concat(),
            [&y_of("integer")[..], &f("SELECT count(k) FROM public.y")].concat(),
            false,
        ),
        (
            "a table named like a built-in type, which others cast to",
            ["CREATE TABLE public.date (id integer); ", at, &by_day].concat(),
            [at, &by_day].concat(),
            false,
        ),
        (
            "a domain named like a built-in type, which others cast to",
            ["CREATE DOMAIN public.date AS text; ", at, &by_day].concat(),
            [at, &by_day].concat(),
            false,
        ),
        (
            "a composite type named like a built-in type, which others cast to",
            ["CREATE TYPE public.date AS (n integer); ", at, &by_day].concat(),
            [at, &by_day].concat(),
            false,
        ),
        (
            "a parent whose partition stays",
            [&old[..], parent, "CREATE TABLE public.x PARTITION OF public.p FOR VALUES IN (1); ", &of_x].concat(),
            [&new[..], x, &of_x].concat(),
            false,
        ),
        (
            "a table, by a function",
            [&old[..], x, &f("SELECT count(id) FROM public.x")].concat(),
            [&new[..], &f("SELECT count(k) FROM public.y")].concat(),
            true,
        ),
        (
            "a table, by a function, to what is there",
            [&old[..], x, &f("SELECT count(id) FROM public.x")].concat(),
            [&new[..], &f("SELECT count(id) FROM public.y")].concat(),
            false,
        ),
    ];
    let mut failed = Vec::new();
    for (name, from, to, recreated) in &cases {
        if from.contains("ATOMIC") && postgres_dsn().is_none() {
            eprintln!("skipped: {name}: pgmem has no SQL-standard bodies (tinkworks/pgmem#387)");
            continue;
        }
        let desired = SqlFile::new(to);
        let db = target(from);
        let (shadow, _shadow_db) = shadow_spec();
        let options = Options { if_exists: all, cascade: all, ..Options::default() };
        let plan = match schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options) {
            Ok(plan) => plan,
            Err(e) => {
                failed.push(format!("{name}: plan: {e}"));
                continue;
            }
        };
        let sql = plan.to_sql();
        if let Err(e) = apply(&db.conninfo, &plan) {
            failed.push(format!("{name}: apply: {e}\n{sql}"));
            continue;
        }
        let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).expect("plan again");
        if !again.is_empty() {
            failed.push(format!("{name}: changes left after apply:\n{}", again.to_sql()));
        }
        let dropped = sql.lines().any(|l| {
            ["DROP VIEW", "DROP MATERIALIZED VIEW", "DROP FUNCTION"].iter().any(|d| l.starts_with(d))
                && (l.contains("public.v") || l.contains("public.f("))
        });
        if dropped != *recreated {
            failed.push(format!("{name}: recreated: {dropped}\n{sql}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
}

#[test]
fn what_moves_off_a_dropped_object_waits_for_what_its_drop_makes_room_for() {
    moves_off_dropped_objects(false);
}

#[test]
fn what_moves_off_a_dropped_object_waits_with_if_exists_and_cascade() {
    moves_off_dropped_objects(true);
}

/// The cases of `a_function_that_stops_using_a_recreated_object_is_replaced` run as this many tests (case `i` in test
/// `i % REPLACED_SHARDS`), side by side: together they were one of the longest tests of the run.
const REPLACED_SHARDS: usize = 4;
const _: () = assert!(REPLACED_SHARDS == 4, "one test below per shard");

#[test]
fn a_function_that_stops_using_a_recreated_object_is_replaced_0() {
    a_function_that_stops_using_a_recreated_object_is_replaced(0);
}

#[test]
fn a_function_that_stops_using_a_recreated_object_is_replaced_1() {
    a_function_that_stops_using_a_recreated_object_is_replaced(1);
}

#[test]
fn a_function_that_stops_using_a_recreated_object_is_replaced_2() {
    a_function_that_stops_using_a_recreated_object_is_replaced(2);
}

#[test]
fn a_function_that_stops_using_a_recreated_object_is_replaced_3() {
    a_function_that_stops_using_a_recreated_object_is_replaced(3);
}

/// A function that stops using what is dropped and created again is replaced before the drop, so what
/// uses the function stays, and so do its grants. One that starts using something the plan makes only
/// after that drop is still dropped and created again. Real Postgres only: pgmem records nothing of a
/// `BEGIN ATOMIC` body (tinkworks/pgmem#387).
fn a_function_that_stops_using_a_recreated_object_is_replaced(shard: usize) {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem has no SQL-standard bodies (tinkworks/pgmem#387)");
        return;
    }
    let f = |body: &str| format!("CREATE FUNCTION public.f() RETURNS bigint LANGUAGE sql BEGIN ATOMIC {body}; END; ");
    let one = f("SELECT 1::bigint");
    let default = "CREATE TABLE public.calls (a bigint DEFAULT public.f()); ";
    let check = "CREATE TABLE public.calls (a bigint, CONSTRAINT calls_check CHECK (a > public.f())); ";
    let (v, v2) = ("CREATE VIEW public.v AS SELECT 1 AS id; ", "CREATE VIEW public.v AS SELECT 1 AS other; ");
    let of_v = f("SELECT count(id) FROM public.v");
    let g = |ty: &str| format!("CREATE FUNCTION public.g() RETURNS {ty} LANGUAGE sql AS 'SELECT 1'; ");
    let t = |ty: &str| format!("CREATE TABLE public.t (id {ty}, n integer); ");
    let of_t = f("SELECT count(id) FROM public.t");
    let p = |body: &str| format!("CREATE PROCEDURE public.p() LANGUAGE sql BEGIN ATOMIC {body}; END; ");
    let e = |values: &str| format!("CREATE TYPE public.e AS ENUM ({values}); CREATE TABLE public.t (m public.e); ");
    let made = "CREATE VIEW public.made AS SELECT other FROM public.v; ";
    let serial = "CREATE TABLE public.t (id serial); ";
    let identity = "CREATE TABLE public.t (id integer GENERATED BY DEFAULT AS IDENTITY); ";
    // A name, both states, and whether `f` (or `p`) stays, with its grants.
    let cases = [
        ("a view", [v, &of_v, default].concat(), [v2, &one, default].concat(), true),
        (
            "a materialized view",
            ["CREATE MATERIALIZED VIEW public.v AS SELECT 1 AS id; ", &of_v, default].concat(),
            ["CREATE MATERIALIZED VIEW public.v AS SELECT 1 AS other; ", &one, default].concat(),
            true,
        ),
        ("a function", [&g("integer"), &f("SELECT public.g()::bigint"), default].concat(), [&g("bigint"), &one, default].concat(), true),
        (
            "to another view",
            [v, "CREATE VIEW public.w AS SELECT 1 AS id; ", &of_v, default].concat(),
            [v2, "CREATE VIEW public.w AS SELECT 1 AS id; ", &f("SELECT count(id) FROM public.w"), default].concat(),
            true,
        ),
        (
            "to a new view",
            [v, &of_v, default].concat(),
            [v2, "CREATE VIEW public.w AS SELECT 1 AS id; ", &f("SELECT count(id) FROM public.w"), default].concat(),
            true,
        ),
        ("called by a check", [v, &of_v, check].concat(), [v2, &one, check].concat(), true),
        (
            "a column whose type changes",
            [&t("integer"), &of_t, default].concat(),
            [&t("bigint"), &f("SELECT count(n) FROM public.t"), default].concat(),
            true,
        ),
        (
            "an enum that is recreated",
            [&e("'a', 'b'"), &f("SELECT count(m) FROM public.t"), default].concat(),
            [&e("'b'"), &one, default].concat(),
            true,
        ),
        (
            "from a recreated view to a column whose type changes",
            [v, &t("integer"), &of_v, default].concat(),
            [v2, &t("bigint"), &of_t, default].concat(),
            true,
        ),
        (
            "to the column of the identity whose sequence it used, which changes type",
            [identity, &f("SELECT nextval('public.t_id_seq')")].concat(),
            t("bigint") + &of_t,
            false,
        ),
        (
            "to each other's recreated view",
            [v, "CREATE VIEW public.w AS SELECT 1 AS id; ", &of_v, &p("SELECT id FROM public.w")].concat(),
            [v2, "CREATE VIEW public.w AS SELECT 1 AS other; ", &f("SELECT count(other) FROM public.w"), &p("SELECT other FROM public.v")]
                .concat(),
            false,
        ),
        ("a procedure", [v, &p("SELECT count(id) FROM public.v")].concat(), [v2, &p("SELECT 1")].concat(), true),
        (
            "through a function that is replaced too",
            [
                v,
                "CREATE FUNCTION public.h() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(id) FROM public.v; END; ",
                &f("SELECT public.h()"),
                default,
            ]
            .concat(),
            [
                v2,
                "CREATE FUNCTION public.h() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT 2::bigint; END; ",
                &f("SELECT public.h()"),
                default,
            ]
            .concat(),
            true,
        ),
        ("still using it", [v, &of_v].concat(), [v2, &f("SELECT count(other) FROM public.v")].concat(), false),
        ("to a new view of it", [v, &of_v].concat(), [v2, made, &f("SELECT count(other) FROM public.made")].concat(), false),
        (
            "to a new function of it",
            [v, &of_v].concat(),
            [
                v2,
                "CREATE FUNCTION public.h() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(other) FROM public.v; END; ",
                &f("SELECT public.h()"),
            ]
            .concat(),
            false,
        ),
        (
            "to a new table of a recreated enum",
            [e("'a', 'b'"), f("SELECT count(m) FROM public.t")].concat(),
            [&e("'b'"), "CREATE TABLE public.made (x public.e); ", &f("SELECT count(x) FROM public.made")].concat(),
            false,
        ),
        (
            "to a new column of a recreated enum",
            [&e("'a', 'b'"), "CREATE TABLE public.made (id integer); ", &f("SELECT count(m) FROM public.t")].concat(),
            [&e("'b'"), "CREATE TABLE public.made (id integer, x public.e); ", &f("SELECT count(x) FROM public.made")].concat(),
            false,
        ),
        (
            "to a column a replaced view appends from it",
            [v, "CREATE VIEW public.made AS SELECT 1 AS a; ", &of_v].concat(),
            [v2, "CREATE VIEW public.made AS SELECT 1 AS a, other FROM public.v; ", &f("SELECT count(other) FROM public.made")].concat(),
            false,
        ),
        (
            "to the new sequence of a serial column, from a view of the old one",
            [serial, "CREATE VIEW public.v AS SELECT last_value AS id FROM public.t_id_seq; ", &of_v].concat(),
            [identity, v2, &f("SELECT nextval('public.t_id_seq')")].concat(),
            false,
        ),
        (
            "to the new sequence of a serial column, from a view of the old one that goes",
            [serial, "CREATE VIEW public.v AS SELECT last_value AS id FROM public.t_id_seq; ", &of_v].concat(),
            [identity, &f("SELECT nextval('public.t_id_seq')")].concat(),
            false,
        ),
        (
            "to the sequence of an identity added with a new type",
            ["CREATE TABLE public.t (id integer NOT NULL); ", &of_t].concat(),
            ["CREATE TABLE public.t (id bigint GENERATED BY DEFAULT AS IDENTITY); ", &f("SELECT nextval('public.t_id_seq')")].concat(),
            false,
        ),
    ];
    for (name, from, to, replaced) in cases.iter().skip(shard).step_by(REPLACED_SHARDS) {
        let desired = SqlFile::new(to);
        for all in [false, true] {
            let db = target(from);
            let grant = if from.contains("PROCEDURE") { "PROCEDURE public.p()" } else { "FUNCTION public.f()" };
            db.connect().batch(&format!("REVOKE EXECUTE ON {grant} FROM PUBLIC")).expect("revoke");
            let (shadow, _shadow_db) = shadow_spec();
            let options = Options { if_exists: all, cascade: all, ..Options::default() };
            let plan =
                schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).unwrap_or_else(|e| panic!("{name}: plan: {e}"));
            apply(&db.conninfo, &plan).unwrap_or_else(|e| panic!("{name}: apply: {e}\n{}", plan.to_sql()));
            let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &options).expect("plan again");
            assert!(again.is_empty(), "{name}: changes left after apply:\n{}", again.to_sql());
            if *replaced {
                let rows = db
                    .connect()
                    .query("SELECT count(*) FROM pg_proc WHERE proname IN ('f', 'p') AND pronamespace = 'public'::regnamespace AND proacl IS NOT NULL")
                    .expect("query");
                assert_eq!(rows[0][0].as_deref(), Some("1"), "{name}: the grants are lost:\n{}", plan.to_sql());
            }
        }
    }
}

/// Plans `to` for a target loaded with `from` and `rows`, applies it, and checks that nothing is left.
fn migrate(from: &str, rows: &str, to: &str, shadow: &ShadowSpec) -> (TestDb, String) {
    let db = target(from);
    db.connect().batch(rows).expect("rows");
    let desired = SqlFile::new(to);
    let plan = |what: &str| schema_plan_apply(&db.conninfo, &desired.source(), shadow, &Options::default()).expect(what);
    let planned = plan("plan");
    apply(&db.conninfo, &planned).unwrap_or_else(|e| panic!("{e}\n{}", planned.to_sql()));
    let left = plan("plan again");
    assert!(left.is_empty() || postgres_dsn().is_some() && *shadow == ShadowSpec::Pgmem, "left after apply:\n{}", left.to_sql());
    (db, planned.to_sql())
}

const INDEXED: &str = "CREATE TABLE t (id int PRIMARY KEY, n int); \
    CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
    CREATE INDEX t_f ON t (f(n)); CREATE INDEX t_n ON t (n) WHERE f(n) > 3;";

/// Also with a pgmem shadow of a Postgres target, whose index definitions pgmem prints in its own way
/// (tinkworks/pgmem#282).
#[test]
fn an_index_is_built_again_after_the_function_it_calls_changes() {
    let (own, _shadow_db) = shadow_spec();
    for shadow in [own, ShadowSpec::Pgmem] {
        let rows = "INSERT INTO t SELECT i, i FROM generate_series(1, 5000) i;";
        let (db, sql) = migrate(INDEXED, rows, &INDEXED.replace("x + 1", "x + 2"), &shadow);
        let replaced = sql.find("CREATE OR REPLACE FUNCTION public.f").expect("the function is replaced");
        for index in ["t_f", "t_n"] {
            assert!(sql.find(&format!("CREATE INDEX {index}")).is_some_and(|created| created > replaced), "{index}:\n{sql}");
        }
        let mut conn = db.connect();
        for scan in ["enable_seqscan", "enable_indexscan"] {
            let found = conn.query(&format!("SET {scan} = off; SELECT n FROM t WHERE f(n) = 12")).expect("query");
            assert_eq!(found, [[Some("10".to_owned())]], "with {scan} off");
            conn.batch(&format!("RESET {scan}")).expect("reset");
        }
    }
}

#[test]
fn inspect_reads_the_functions_and_columns_that_stored_values_come_from() {
    let db = target(&format!("{INDEXED} CREATE TABLE g (a int, b int, c int GENERATED ALWAYS AS (f(b)) STORED);"));
    let model = inspect(&mut db.connect()).expect("inspect");
    let f = function_id(QualName::new("public", "f"), &["integer"]);
    let t = &model.tables[&QualName::new("public", "t")];
    assert_eq!(t.indexes.iter().map(|i| i.functions.clone()).collect::<Vec<_>>(), [vec![f.clone()], vec![f.clone()]]);
    let c = &model.tables[&QualName::new("public", "g")].columns[2];
    assert_eq!((&c.default_functions, &c.generated_from), (&vec![f], &vec!["b".to_owned()]));
}

#[test]
fn a_stored_generated_column_that_no_update_computes_again_is_refused() {
    let from = "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
        CREATE TABLE t (n int, g int GENERATED ALWAYS AS (f(3)) STORED);";
    let (shadow, _shadow_db) = shadow_spec();
    let db = target(from);
    let desired = SqlFile::new(&from.replace("x + 1", "x + 2"));
    let err = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect_err("refused").to_string();
    assert!(err.contains("column public.t.g: function public.f(integer) changes"), "{err}");
    let skip = Options { skip: vec![pgmig::ChangeKind::RecomputeGenerated], ..Options::default() };
    let planned = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &skip).expect("plan");
    apply(&db.conninfo, &planned).expect("apply");
}

/// Real Postgres only, as pgmem has no publications: Postgres refuses to update a published table that has no
/// replica identity, so the corpus case must also apply when its tables are published.
#[test]
fn generated_columns_of_published_tables_are_computed_again() {
    if postgres_dsn().is_none() {
        return;
    }
    let case = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus/functions/generated_column_with_replica_identity");
    let read = |name: &str| std::fs::read_to_string(case.join(name)).expect("read the corpus case");
    let (shadow, _shadow_db) = shadow_spec();
    let db = target(&read("from.sql"));
    let mut conn = db.connect();
    publish_all(&mut conn);
    let update = |table: &str| format!("UPDATE {table} SET n = n");
    let err = conn.batch(&update("by_nothing")).expect_err("no replica identity").to_string();
    assert!(err.contains("does not have a replica identity"), "{err}");
    let desired = SqlFile::new(&read("to.sql"));
    let planned = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    apply(&db.conninfo, &planned).unwrap_or_else(|e| panic!("{e}\n{}", planned.to_sql()));
    conn.batch(&read("after.sql")).expect("new values");
    // Each has its own identity again.
    for table in ["by_index", "by_index_with_key", "by_index_with_deferrable_key", "by_key", "by_renamed_key", "p", "q", "r"] {
        conn.batch(&update(table)).unwrap_or_else(|e| panic!("{table}: {e}"));
    }
}

fn publish_all(conn: &mut pgmig::Conn) {
    // Postgres 18 refuses an identity with a generated column that isn't published.
    conn.batch(
        "DO $$ BEGIN EXECUTE 'CREATE PUBLICATION pub FOR ALL TABLES' || CASE WHEN current_setting('server_version_num')::int >= 180000 \
         THEN ' WITH (publish_generated_columns = stored)' ELSE '' END; END $$",
    )
    .expect("publish");
}

/// Real Postgres only, as above: a partition the plan drops, which has no replica identity, goes before the
/// `UPDATE`, and has one for it when the policy keeps the partition.
#[test]
fn generated_columns_are_computed_again_beside_a_dropped_partition_of_a_published_table() {
    if postgres_dsn().is_none() {
        return;
    }
    let to = "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 2'; \
        CREATE TABLE p (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id); \
        CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);";
    let from = format!(
        "{} CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (100) TO (200); \
         INSERT INTO p (id, n) SELECT i, i FROM generate_series(1, 150) i;",
        to.replace("x + 2", "x + 1")
    );
    for (skip, rows) in [(vec![], "99"), (vec![pgmig::ChangeKind::DropTable], "150")] {
        let (shadow, _shadow_db) = shadow_spec();
        let db = target(&from);
        let mut conn = db.connect();
        publish_all(&mut conn);
        let options = Options { skip, ..Options::default() };
        let planned = schema_plan_apply(&db.conninfo, &SqlFile::new(to).source(), &shadow, &options).expect("plan");
        apply(&db.conninfo, &planned).unwrap_or_else(|e| panic!("{e}\n{}", planned.to_sql()));
        let found = conn.query("SELECT count(*), count(*) FILTER (WHERE g = n + 2) FROM p").expect("query");
        assert_eq!(found, [[Some(rows.to_owned()), Some(rows.to_owned())]], "{}", planned.to_sql());
    }
}

/// Real Postgres only, as above: the corpus cases whose partitions are dropped only after the `UPDATE`, or are there
/// for it only since the plan created or attached them, also apply when their tables are published.
#[test]
fn partitions_that_come_or_go_with_a_recompute_can_be_published() {
    if postgres_dsn().is_none() {
        return;
    }
    let (create, attach, detach) = (pgmig::ChangeKind::CreateTable, pgmig::ChangeKind::AttachPartition, pgmig::ChangeKind::DetachPartition);
    let cases = [
        ("generated_column_with_dropped_partition_in_view", vec![]),
        ("generated_column_with_new_partitions", vec![]),
        ("generated_column_with_attached_partitions", vec![]),
        ("generated_column_with_attached_partitions_to_alter", vec![]),
        ("generated_column_with_attached_partition_and_rows", vec![]),
        ("generated_column_with_detached_partitions", vec![]),
        // One that the policy leaves out is given no identity.
        ("generated_column_with_new_partitions", vec![create]),
        ("generated_column_with_attached_partitions", vec![attach]),
        // Its partitions are still there for the `UPDATE` of their parent.
        ("generated_column_with_detached_partitions", vec![detach]),
    ];
    for (case, skip) in cases {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus/functions").join(case);
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).expect("read the corpus case");
        let (shadow, _shadow_db) = shadow_spec();
        let db = target(&read("from.sql"));
        let mut conn = db.connect();
        publish_all(&mut conn);
        let options = Options { skip: skip.clone(), ..Options::default() };
        let planned = schema_plan_apply(&db.conninfo, &SqlFile::new(&read("to.sql")).source(), &shadow, &options).expect("plan");
        apply(&db.conninfo, &planned).unwrap_or_else(|e| panic!("{case}, skip {skip:?}: {e}\n{}", planned.to_sql()));
        if skip.is_empty() {
            conn.batch(&read("after.sql")).unwrap_or_else(|e| panic!("{case}: {e}"));
        }
    }
}
