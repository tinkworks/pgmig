//! Triggers: inspection, diff, plan and apply round-trips.

use std::path::PathBuf;

use pgmig::api::{self, PlanApplyRequest};
use pgmig::{Filter, Options, ShadowSpec, Source, apply, diff, inspect, load_model, schema_plan_apply, schema_verify};
use pgmig_model::{QualName, RoutineId, TriggerEnabled};

use crate::support::{TestDb, postgres_dsn};

struct SqlFile(PathBuf);

impl SqlFile {
    fn new(sql: &str) -> SqlFile {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "pgmig_triggers_{}_{}.sql",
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

fn function_id(name: QualName) -> RoutineId {
    RoutineId::new(name, vec![])
}

fn trigger_function() -> RoutineId {
    function_id(QualName::new("app", "trg"))
}

#[test]
fn inspect_reads_triggers_fields_events_columns_when_comments_and_enabled() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA app; \
         CREATE TABLE app.t (id integer, name text); \
         CREATE FUNCTION app.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg_row BEFORE INSERT OR UPDATE OF id, name ON app.t FOR EACH ROW WHEN (new.id > 0) EXECUTE FUNCTION app.trg(); \
         COMMENT ON TRIGGER trg_row ON app.t IS 'rows'; \
         CREATE TRIGGER trg_stmt AFTER DELETE OR TRUNCATE ON app.t FOR EACH STATEMENT EXECUTE FUNCTION app.trg(); \
         ALTER TABLE app.t ENABLE REPLICA TRIGGER trg_stmt; \
         CREATE TRIGGER trg_off BEFORE UPDATE ON app.t FOR EACH ROW EXECUTE FUNCTION app.trg(); \
         ALTER TABLE app.t DISABLE TRIGGER trg_off; \
         CREATE TRIGGER trg_always BEFORE DELETE ON app.t FOR EACH STATEMENT EXECUTE FUNCTION app.trg(); \
         ALTER TABLE app.t ENABLE ALWAYS TRIGGER trg_always;",
    )
    .expect("load");
    let model = inspect(&mut conn).expect("inspect");
    let table = &model.tables[&QualName::new("app", "t")];
    assert_eq!(
        table.triggers.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["trg_always", "trg_off", "trg_row", "trg_stmt"]
    );
    let row = table.trigger("trg_row").expect("trg_row");
    assert_eq!(
        row.definition,
        "CREATE TRIGGER trg_row BEFORE INSERT OR UPDATE OF id, name ON app.t FOR EACH ROW WHEN (new.id > 0) EXECUTE FUNCTION app.trg()"
    );
    assert_eq!(row.enabled, TriggerEnabled::Origin);
    assert_eq!(row.function, trigger_function());
    assert_eq!(row.comment.as_deref(), Some("rows"));
    let deps = row.dependencies.iter().find(|d| d.name == QualName::new("app", "t")).expect("own table dependency");
    assert!(deps.columns.contains(&"id".to_owned()) && deps.columns.contains(&"name".to_owned()), "{deps:?}");

    let stmt = table.trigger("trg_stmt").expect("trg_stmt");
    assert!(stmt.definition.contains("AFTER DELETE OR TRUNCATE"), "{}", stmt.definition);
    assert!(stmt.definition.contains("FOR EACH STATEMENT"), "{}", stmt.definition);
    assert_eq!(stmt.enabled, TriggerEnabled::Replica);
    assert_eq!(table.trigger("trg_off").expect("trg_off").enabled, TriggerEnabled::Disabled);
    assert_eq!(table.trigger("trg_always").expect("trg_always").enabled, TriggerEnabled::Always);
    assert!(model.functions.contains_key(&trigger_function()));
}

#[test]
fn trigger_changes_apply_and_leave_nothing() {
    let db = target(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg(); \
         CREATE TRIGGER gone AFTER DELETE ON public.t FOR EACH STATEMENT EXECUTE FUNCTION public.trg(); \
         CREATE TRIGGER keep BEFORE UPDATE ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg(); \
         COMMENT ON TRIGGER keep ON public.t IS 'old';",
    );
    let desired = SqlFile::new(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg AFTER UPDATE OF name ON public.t FOR EACH STATEMENT EXECUTE FUNCTION public.trg(); \
         ALTER TABLE public.t DISABLE TRIGGER trg; \
         CREATE TRIGGER keep BEFORE UPDATE ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg(); \
         ALTER TABLE public.t ENABLE ALWAYS TRIGGER keep; \
         COMMENT ON TRIGGER keep ON public.t IS 'new'; \
         CREATE TRIGGER fresh BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg(); \
         ALTER TABLE public.t ENABLE REPLICA TRIGGER fresh;",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.contains("DROP TRIGGER gone ON public.t"), "{sql}");
    let dropped = sql.find("DROP TRIGGER trg ON public.t").expect("drop trg");
    let created = sql.find("CREATE TRIGGER trg AFTER UPDATE OF name ON public.t FOR EACH STATEMENT EXECUTE FUNCTION public.trg()").expect("create trg");
    assert!(dropped < created, "{sql}");
    assert!(sql.contains("ALTER TABLE public.t DISABLE TRIGGER trg"), "{sql}");
    assert!(sql.contains("ALTER TABLE public.t ENABLE ALWAYS TRIGGER keep"), "{sql}");
    assert!(sql.contains("COMMENT ON TRIGGER keep ON public.t IS 'new'"), "{sql}");
    assert!(sql.contains("CREATE TRIGGER fresh BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg()"), "{sql}");
    assert!(sql.contains("ALTER TABLE public.t ENABLE REPLICA TRIGGER fresh"), "{sql}");
    let create_fresh = sql.find("CREATE TRIGGER fresh").expect("create fresh");
    let replica = sql.find("ALTER TABLE public.t ENABLE REPLICA TRIGGER fresh").expect("replica fresh");
    assert!(create_fresh < replica, "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());

    let mut conn = db.connect();
    let model = inspect(&mut conn).expect("inspect");
    let table = &model.tables[&QualName::new("public", "t")];
    assert_eq!(table.triggers.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["fresh", "keep", "trg"]);
    assert_eq!(table.trigger("trg").expect("trg").enabled, TriggerEnabled::Disabled);
    assert!(table.trigger("trg").expect("trg").definition.contains("AFTER UPDATE OF name"));
    assert_eq!(table.trigger("keep").expect("keep").enabled, TriggerEnabled::Always);
    assert_eq!(table.trigger("keep").expect("keep").comment.as_deref(), Some("new"));
    assert_eq!(table.trigger("fresh").expect("fresh").enabled, TriggerEnabled::Replica);
}

#[test]
fn triggers_are_ordered_around_tables_and_functions() {
    let (shadow, _shadow_db) = shadow_spec();
    let desired = SqlFile::new(
        "CREATE SCHEMA app; \
         CREATE FUNCTION app.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TABLE public.t (id integer); \
         CREATE TRIGGER trg AFTER INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION app.trg(); \
         ALTER TABLE public.t DISABLE TRIGGER trg;",
    );
    let model = load_model(&desired.source(), &shadow).expect("model");
    let plan = pgmig::plan(&diff(&pgmig::Model::empty_database(), &model)).expect("create plan");
    let sql = plan.to_sql();
    let function = sql.find("CREATE FUNCTION app.trg()").expect("function");
    let table = sql.find("CREATE TABLE public.t").expect("table");
    let trigger = sql.find("CREATE TRIGGER trg AFTER INSERT ON public.t").expect("trigger");
    let disable = sql.find("ALTER TABLE public.t DISABLE TRIGGER trg").expect("disable");
    assert!(function < trigger && table < trigger && trigger < disable, "{sql}");

    // A trigger removed with its function drops the trigger first.
    let db = target(
        "CREATE TABLE public.t (id integer); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg();",
    );
    let kept_table = SqlFile::new("CREATE TABLE public.t (id integer);");
    let plan = schema_plan_apply(&db.conninfo, &kept_table.source(), &shadow, &Options::default()).expect("drop plan");
    let sql = plan.to_sql();
    assert!(
        sql.find("DROP TRIGGER trg ON public.t").expect("trigger drop") < sql.find("DROP FUNCTION public.trg()").expect("function drop"),
        "{sql}"
    );
    apply(&db.conninfo, &plan).expect("apply drop");
    let again = schema_plan_apply(&db.conninfo, &kept_table.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());

    // Dropping the table drops its triggers with it, before the function.
    let db = target(
        "CREATE TABLE public.t (id integer); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg();",
    );
    let drop_all = SqlFile::new("");
    let plan = schema_plan_apply(&db.conninfo, &drop_all.source(), &shadow, &Options::default()).expect("plan all");
    let sql = plan.to_sql();
    assert!(!sql.contains("DROP TRIGGER"), "{sql}");
    assert!(sql.find("DROP TABLE public.t").expect("table drop") < sql.find("DROP FUNCTION public.trg()").expect("function drop"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply all");
}

#[test]
fn trigger_drops_honor_if_exists_and_cascade() {
    let db = target(
        "CREATE TABLE public.t (id integer); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg();",
    );
    let desired = SqlFile::new(
        "CREATE TABLE public.t (id integer); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let opts = Options { if_exists: true, cascade: true, ..Options::default() };
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &opts).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.contains("DROP TRIGGER IF EXISTS trg ON public.t CASCADE"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &opts).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}

#[test]
fn triggers_follow_table_column_and_schema_filters() {
    let from = SqlFile::new(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg BEFORE UPDATE OF name ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg();",
    );
    let to = SqlFile::new(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg AFTER UPDATE OF name ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg(); \
         COMMENT ON TRIGGER trg ON public.t IS 'changed';",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let full = pgmig::schema_diff(&from.source(), &to.source(), &shadow, &Options::default()).expect("diff");
    assert!(!full.is_empty(), "unfiltered trigger change is planned");

    // Excluding the table excludes its triggers too.
    let table = Options { filter: Filter::parse::<&str, _>(&[], &["table:public.t"]).expect("filter"), ..Options::default() };
    let filtered = pgmig::schema_diff(&from.source(), &to.source(), &shadow, &table).expect("filtered diff");
    assert!(filtered.is_empty(), "changes left with table excluded:\n{}", filtered.to_sql());

    // Excluding a column the trigger depends on excludes the trigger.
    let column =
        Options { filter: Filter::parse::<&str, _>(&[], &["table:public.t.name"]).expect("filter"), ..Options::default() };
    let filtered = pgmig::schema_diff(&from.source(), &to.source(), &shadow, &column).expect("filtered diff");
    assert!(filtered.is_empty(), "changes left with column excluded:\n{}", filtered.to_sql());

    // Schema scope on another schema excludes both objects; schema mode on app keeps app's triggers.
    let app = SqlFile::new(
        "CREATE SCHEMA app; \
         CREATE TABLE app.t (id integer); \
         CREATE FUNCTION app.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg BEFORE INSERT ON app.t FOR EACH ROW EXECUTE FUNCTION app.trg();",
    );
    let app_to = SqlFile::new(
        "CREATE SCHEMA app; \
         CREATE TABLE app.t (id integer); \
         CREATE FUNCTION app.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg AFTER INSERT ON app.t FOR EACH ROW EXECUTE FUNCTION app.trg();",
    );
    let scoped = Options { schema: Some("app".into()), ..Options::default() };
    let diffed = pgmig::schema_diff(&app.source(), &app_to.source(), &shadow, &scoped).expect("scoped diff");
    let sql = diffed.to_sql();
    assert!(sql.contains("DROP TRIGGER trg ON t"), "{sql}");
    assert!(sql.contains("CREATE TRIGGER trg AFTER INSERT ON app.t"), "{sql}");
    let scoped_public = Options { schema: Some("public".into()), ..Options::default() };
    let diffed = pgmig::schema_diff(&app.source(), &app_to.source(), &shadow, &scoped_public).expect("public diff");
    assert!(diffed.is_empty(), "{}", diffed.to_sql());
}

#[test]
fn clean_drops_triggers_with_tables_and_keeps_functions_of_kept_tables() {
    let db = target(
        "CREATE SCHEMA app; \
         CREATE TABLE public.keep (id integer); \
         CREATE TABLE public.gone (id integer); \
         CREATE FUNCTION app.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE FUNCTION app.gone_trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER keep_trg BEFORE INSERT ON public.keep FOR EACH ROW EXECUTE FUNCTION app.trg(); \
         CREATE TRIGGER gone_trg BEFORE INSERT ON public.gone FOR EACH ROW EXECUTE FUNCTION app.gone_trg();",
    );
    let opts = Options { filter: Filter::parse::<&str, _>(&[], &["table:public.keep"]).expect("filter"), ..Options::default() };
    let clean = pgmig::schema_plan_clean(&db.conninfo, &opts).expect("plan clean");
    apply(&db.conninfo, &clean.plan).expect("apply clean");
    let objects: Vec<&str> = clean.kept.iter().map(|k| k.object.as_str()).collect();
    assert!(objects.contains(&"function app.trg()"), "{objects:?}");
    assert!(objects.contains(&"schema app"), "{objects:?}");
    let mut conn = db.connect();
    let model = inspect(&mut conn).expect("inspect");
    assert_eq!(model.tables.keys().map(|n| n.to_string()).collect::<Vec<_>>(), ["public.keep"]);
    assert_eq!(model.tables[&QualName::new("public", "keep")].triggers.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["keep_trg"]);
    assert_eq!(model.functions.keys().map(|f| f.to_string()).collect::<Vec<_>>(), ["app.trg()"]);
    assert!(!model.functions.contains_key(&function_id(QualName::new("app", "gone_trg"))));
    let again = pgmig::schema_plan_clean(&db.conninfo, &opts).expect("plan again");
    assert!(again.plan.is_empty(), "{}", again.plan.to_sql());

    // Cleaning everything drops the table and its trigger without a separate DROP TRIGGER, and drops
    // the trigger function after the table.
    let all = pgmig::schema_plan_clean(&db.conninfo, &Options::default()).expect("plan all");
    let sql = all.plan.to_sql();
    assert!(!sql.contains("DROP TRIGGER"), "{sql}");
    assert!(sql.find("DROP TABLE public.keep").expect("table") <= sql.find("DROP FUNCTION app.trg()").expect("function"));
    apply(&db.conninfo, &all.plan).expect("apply all");
    assert!(pgmig::schema_plan_clean(&db.conninfo, &Options::default()).expect("plan empty").plan.is_empty());
}

#[test]
fn verify_copies_and_checks_triggers() {
    let db = target(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg();",
    );
    let desired = SqlFile::new(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE TRIGGER trg AFTER UPDATE ON public.t FOR EACH STATEMENT EXECUTE FUNCTION public.trg(); \
         ALTER TABLE public.t ENABLE REPLICA TRIGGER trg;",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    schema_verify(&db.conninfo, &desired.source(), &plan, &shadow, &Options::default()).expect("verifies");
    let req = PlanApplyRequest {
        target: db.conninfo.clone(),
        desired: desired.source(),
        shadow: shadow.clone(),
        options: Options::default(),
        verify: true,
    };
    api::schema_plan_apply(&req).expect("plan and verify");

    // A plan that drops and does not recreate or enable the trigger fails verification.
    let mut incomplete = plan.clone();
    incomplete.statements.retain(|s| !s.contains("CREATE TRIGGER trg AFTER UPDATE") && !s.contains("ENABLE REPLICA TRIGGER"));
    let err = schema_verify(&db.conninfo, &desired.source(), &incomplete, &shadow, &Options::default()).expect_err("misses trigger");
    assert!(err.to_string().contains("create_trigger"), "{err}");
}

/// Real Postgres only: pgmem drops transition tables (tinkworks/pgmem#393) and constraint-trigger
/// clauses (tinkworks/pgmem#394).
#[test]
fn constraint_and_transition_triggers_round_trip() {
    if postgres_dsn().is_none() {
        eprintln!("skipped: pgmem drops transition tables and constraint-trigger clauses (tinkworks/pgmem#393, #394)");
        return;
    }
    let db = target(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE TABLE public.ref (id integer PRIMARY KEY); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE CONSTRAINT TRIGGER trg_const AFTER INSERT ON public.t FROM public.ref DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (new.id > 0) EXECUTE FUNCTION public.trg(); \
         CREATE TRIGGER trg_trans AFTER UPDATE ON public.t REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION public.trg();",
    );
    let mut conn = db.connect();
    let model = inspect(&mut conn).expect("inspect");
    let table = &model.tables[&QualName::new("public", "t")];
    let constraint = table.trigger("trg_const").expect("trg_const");
    assert_eq!(
        constraint.definition,
        "CREATE CONSTRAINT TRIGGER trg_const AFTER INSERT ON public.t FROM public.ref DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (new.id > 0) EXECUTE FUNCTION public.trg()"
    );
    let from = constraint.dependencies.iter().find(|d| d.name == QualName::new("public", "ref")).expect("FROM dependency");
    assert!(from.columns.is_empty());
    let transition = table.trigger("trg_trans").expect("trg_trans");
    assert_eq!(
        transition.definition,
        "CREATE TRIGGER trg_trans AFTER UPDATE ON public.t REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION public.trg()"
    );

    let desired = SqlFile::new(
        "CREATE TABLE public.t (id integer, name text); \
         CREATE TABLE public.ref (id integer PRIMARY KEY); \
         CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
         CREATE CONSTRAINT TRIGGER trg_const AFTER UPDATE ON public.t FROM public.ref DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION public.trg(); \
         CREATE TRIGGER trg_trans AFTER DELETE ON public.t REFERENCING OLD TABLE AS deleted_rows FOR EACH STATEMENT EXECUTE FUNCTION public.trg();",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.contains("CREATE CONSTRAINT TRIGGER trg_const AFTER UPDATE ON public.t FROM public.ref DEFERRABLE INITIALLY IMMEDIATE"), "{sql}");
    assert!(sql.contains("REFERENCING OLD TABLE AS deleted_rows"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());
}
