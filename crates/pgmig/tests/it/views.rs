//! Views and materialized views: inspection, diff, plan and apply round-trips.

use std::path::PathBuf;

use pgmig::{Filter, Options, PlanOptions, ShadowSpec, Source, apply, diff, inspect, load_model, plan_with, schema_plan_apply};
use pgmig_model::QualName;

use crate::support::{TestDb, postgres_dsn};

struct SqlFile(PathBuf);

impl SqlFile {
    fn new(sql: &str) -> SqlFile {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "pgmig_views_{}_{}.sql",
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

#[test]
fn inspect_reads_views_matviews_options_columns_and_dependencies() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA app; \
         CREATE TABLE app.t (id int, name text); \
         CREATE VIEW app.v AS SELECT id, name FROM app.t; \
         ALTER VIEW app.v SET (security_barrier = true, security_invoker = true, check_option = 'cascaded'); \
         COMMENT ON VIEW app.v IS 'view comment'; \
         CREATE VIEW app.v2 AS SELECT id FROM app.v; \
         CREATE MATERIALIZED VIEW app.mv WITH (fillfactor = 70) AS SELECT id FROM app.t WITH NO DATA; \
         CREATE INDEX mv_id_idx ON app.mv (id); \
         COMMENT ON INDEX app.mv_id_idx IS 'index comment';",
    )
    .expect("load");
    let model = inspect(&mut conn).expect("inspect");
    let v = &model.views[&QualName::new("app", "v")];
    assert!(v.definition.contains("FROM app.t;"), "{}", v.definition);
    assert_eq!(
        v.columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect::<Vec<_>>(),
        [("id", "integer"), ("name", "text")]
    );
    assert_eq!(v.comment.as_deref(), Some("view comment"));
    assert!(v.options.security_barrier && v.options.security_invoker);
    assert_eq!(v.options.check_option, Some(pgmig_model::CheckOption::Cascaded));
    let deps = &v.dependencies;
    assert_eq!(deps.iter().map(|d| d.name.to_string()).collect::<Vec<_>>(), ["app.t"]);
    assert_eq!(deps[0].columns, ["id", "name"]);

    let v2 = &model.views[&QualName::new("app", "v2")];
    assert_eq!(v2.dependencies.iter().map(|d| d.name.to_string()).collect::<Vec<_>>(), ["app.v"]);
    assert_eq!(v2.dependencies[0].columns, ["id"]);

    let mv = &model.materialized_views[&QualName::new("app", "mv")];
    assert!(mv.definition.contains("FROM app.t;"), "{}", mv.definition);
    assert!(!mv.populated, "WITH NO DATA is unpopulated");
    assert_eq!(mv.reloptions, ["fillfactor=70"]);
    assert_eq!(mv.columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect::<Vec<_>>(), [("id", "integer")]);
    assert_eq!(mv.dependencies[0].name.to_string(), "app.t");
    assert_eq!(mv.indexes.len(), 1);
    let idx = &mv.indexes[0];
    assert_eq!(idx.name, "mv_id_idx");
    assert_eq!(idx.definition, "CREATE INDEX mv_id_idx ON app.mv USING btree (id)");
    assert_eq!(idx.columns, ["id"]);
    assert_eq!(idx.comment.as_deref(), Some("index comment"));
    assert!(!idx.on_partitioned_table);
}

#[test]
fn view_and_matview_changes_apply_and_leave_nothing() {
    let db = target(
        "CREATE TABLE public.t (id int, name text); \
         CREATE VIEW public.v AS SELECT id, name FROM public.t; \
         CREATE VIEW public.gone AS SELECT id FROM public.t; \
         CREATE MATERIALIZED VIEW public.mv AS SELECT id FROM public.t WITH DATA; \
         CREATE INDEX mv_id_idx ON public.mv (id);",
    );
    let desired = SqlFile::new(
        "CREATE TABLE public.t (id int, name text); \
         CREATE VIEW public.v WITH (security_barrier = true, check_option = 'local') AS SELECT id, name, id + 1 AS extra FROM public.t WHERE id > 0; \
         COMMENT ON VIEW public.v IS 'changed'; \
         CREATE MATERIALIZED VIEW public.mv AS SELECT id, name FROM public.t WITH NO DATA; \
         CREATE INDEX mv_id_idx ON public.mv (id, name); \
         CREATE UNIQUE INDEX mv_name_idx ON public.mv (name);",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan");
    let sql = plan.to_sql();
    assert!(sql.contains("CREATE OR REPLACE VIEW public.v WITH (security_barrier=true, check_option=local) AS"), "{sql}");
    assert!(sql.contains("DROP INDEX public.mv_id_idx"), "{sql}");
    assert!(sql.contains("DROP MATERIALIZED VIEW public.mv"), "{sql}");
    assert!(sql.contains("CREATE MATERIALIZED VIEW public.mv AS"), "{sql}");
    assert!(sql.contains("WITH NO DATA"), "{sql}");
    assert!(sql.contains("DROP VIEW public.gone"), "{sql}");
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &shadow, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "changes left after apply:\n{}", again.to_sql());

    let mut conn = db.connect();
    let model = inspect(&mut conn).expect("inspect");
    let v = &model.views[&QualName::new("public", "v")];
    assert_eq!(v.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "name", "extra"]);
    assert!(v.options.security_barrier);
    assert_eq!(v.options.check_option, Some(pgmig_model::CheckOption::Local));
    assert_eq!(v.comment.as_deref(), Some("changed"));
    let mv = &model.materialized_views[&QualName::new("public", "mv")];
    assert!(!mv.populated);
    assert_eq!(mv.indexes.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["mv_id_idx", "mv_name_idx"]);
}

#[test]
fn matview_no_data_policy_creates_with_no_data() {
    let desired = SqlFile::new("CREATE TABLE public.t (id int); CREATE MATERIALIZED VIEW public.mv AS SELECT id FROM public.t WITH DATA;");
    let (shadow, _shadow_db) = shadow_spec();
    let model = load_model(&desired.source(), &shadow).expect("desired model");
    let changes = diff(&pgmig::Model::empty_database(), &model);
    let planned = plan_with(&changes, &PlanOptions { matview_no_data: true, ..PlanOptions::default() }).expect("plan");
    assert!(
        planned.statements.iter().any(|s| s.contains("CREATE MATERIALIZED VIEW public.mv") && s.ends_with("WITH NO DATA")),
        "{:?}",
        planned.statements
    );
}

#[test]
fn views_and_matviews_follow_filters_and_schema_scope() {
    let from = SqlFile::new(
        "CREATE TABLE public.t (id int); CREATE VIEW public.v AS SELECT id FROM public.t; \
         CREATE MATERIALIZED VIEW public.mv AS SELECT id FROM public.t WITH DATA;",
    );
    let to = SqlFile::new(
        "CREATE TABLE public.t (id int); CREATE VIEW public.v AS SELECT id + 1 AS id FROM public.t; \
         CREATE MATERIALIZED VIEW public.mv AS SELECT id FROM public.t WITH DATA; \
         CREATE UNIQUE INDEX mv_id_idx ON public.mv (id);",
    );
    let (shadow, _shadow_db) = shadow_spec();
    let opts = Options {
        filter: Filter::parse::<&str, _>(&[], &["view:public.v", "materialized_view:public.mv*"]).expect("filter"),
        ..Options::default()
    };
    assert!(pgmig::schema_diff(&from.source(), &to.source(), &shadow, &opts).expect("diff").is_empty());
    // A schema scope drops both from the other side of a diff.
    let app = Options { schema: Some("app".into()), ..Options::default() };
    let empty = SqlFile::new("");
    let diffed = pgmig::schema_diff(&from.source(), &empty.source(), &shadow, &app).expect("scoped diff");
    assert!(diffed.is_empty(), "{:?}", diffed.statements);
    // Unfiltered, the view change and the index creation are planned.
    let full = pgmig::schema_diff(&from.source(), &to.source(), &shadow, &Options::default()).expect("diff");
    assert_eq!(full.statements.len(), 2, "{:?}", full.statements);
}

/// The default setup, a pgmem shadow for a live target: an unchanged view is left alone, so its
/// grants stay. On pgmem as the target too: there the two sides are printed alike, and the test is
/// about the column types. Against Postgres (CI's `postgres` job) the two servers print the views.
#[cfg(feature = "shadow")]
#[test]
fn a_pgmem_shadow_leaves_unchanged_views_and_their_grants_alone() {
    let sql = "CREATE TYPE mood AS ENUM ('sad', 'ok'); \
               CREATE TABLE t (id int PRIMARY KEY, s text, price numeric(10,2), at timestamptz, m mood, tags text[]); \
               CREATE VIEW v AS SELECT id, s, price, at, m, tags FROM t; \
               CREATE VIEW joined AS SELECT a.id, b.price FROM t a JOIN t b ON a.id = b.id; \
               CREATE VIEW over AS SELECT price FROM joined; \
               CREATE VIEW computed AS SELECT count(*) AS n, sum(price) AS total, max(at) AS latest, id + 1 AS next FROM t GROUP BY id;";
    let db = target(sql);
    let mut conn = db.connect();
    conn.batch("GRANT SELECT ON v TO PUBLIC").expect("grant");
    let desired = SqlFile::new(sql);
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &ShadowSpec::Pgmem, &Options::default()).expect("plan");
    assert!(plan.is_empty(), "{:?}", plan.statements);

    // A new column at the end replaces the view in place, and then nothing is left.
    let desired = SqlFile::new(&sql.replace("m, tags FROM", "m, tags, id * 2 AS twice FROM"));
    let plan = schema_plan_apply(&db.conninfo, &desired.source(), &ShadowSpec::Pgmem, &Options::default()).expect("plan the change");
    assert_eq!(plan.statements.len(), 1, "{:?}", plan.statements);
    apply(&db.conninfo, &plan).expect("apply");
    let again = schema_plan_apply(&db.conninfo, &desired.source(), &ShadowSpec::Pgmem, &Options::default()).expect("plan again");
    assert!(again.is_empty(), "{:?}", again.statements);
    let granted = conn.query("SELECT count(*) FROM pg_class WHERE relname = 'v' AND relacl IS NOT NULL").expect("grants");
    assert_eq!(granted[0][0].as_deref(), Some("1"));
}

/// pgmem works out the types when they are read, on the reader's `search_path`: not the one the view was made on.
#[test]
fn view_column_types_are_those_of_the_relations_the_view_was_made_over() {
    let db = target(
        "CREATE SCHEMA app; CREATE SCHEMA zed; \
         CREATE TABLE public.t (id text, n text); CREATE TABLE app.t (id int, n numeric(10,2)); \
         CREATE TABLE public.u (id bigint); CREATE TABLE app.u (id text); \
         CREATE FUNCTION public.g(int) RETURNS text LANGUAGE sql AS 'SELECT $1::text'; \
         CREATE FUNCTION app.g(int) RETURNS int LANGUAGE sql AS 'SELECT $1'; \
         CREATE TABLE zed.only_here (id int); \
         SET search_path = app; \
         CREATE VIEW v AS SELECT id, n FROM t; \
         CREATE VIEW mixed AS SELECT t.id, u.id AS uid FROM t, public.u; \
         CREATE VIEW over_v AS SELECT id FROM v; \
         CREATE VIEW calls AS SELECT g(id) AS x FROM zed.only_here; \
         SET search_path = public; \
         CREATE VIEW public.unqualified AS SELECT id FROM t; \
         CREATE VIEW zed.unqualified AS SELECT id FROM t; \
         CREATE VIEW public.qualified AS SELECT id FROM app.t;",
    );
    let mut conn = db.connect();
    conn.batch("SET search_path = public").expect("set the path");
    let m = inspect(&mut conn).expect("inspect");
    let types = |schema: &str, view: &str| -> Vec<String> {
        m.views[&QualName::new(schema, view)].columns.iter().map(|c| c.type_name.clone()).collect()
    };
    assert_eq!(types("app", "v"), ["integer", "numeric(10,2)"]);
    assert_eq!(types("app", "mixed"), ["integer", "bigint"]);
    assert_eq!(types("app", "over_v"), ["integer"]);
    assert_eq!(types("app", "calls"), ["integer"]);
    assert_eq!(types("public", "unqualified"), ["text"]);
    assert_eq!(types("zed", "unqualified"), ["text"]);
    assert_eq!(types("public", "qualified"), ["integer"]);
    assert_eq!(conn.query("SHOW search_path").expect("show"), [[Some("public".to_owned())]]);
}
