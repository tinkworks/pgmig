//! Domains and composite types: what inspection reads, and the changes the planner refuses.

use pgmig::{Change, diff, inspect, plan};
use pgmig_model::QualName;

use crate::support::{TestDb, shadow};

#[test]
fn domains_and_composite_types_are_inspected_with_what_they_use() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA app; \
         CREATE TYPE app.mood AS ENUM ('sad', 'happy'); \
         CREATE DOMAIN app.posint AS integer NOT NULL DEFAULT 1 CONSTRAINT posint_check CHECK (VALUE > 0); \
         ALTER DOMAIN app.posint ADD CONSTRAINT posint_small CHECK (VALUE < 100) NOT VALID; \
         CREATE DOMAIN public.moods AS app.mood[]; \
         CREATE TYPE public.reading AS (n app.posint, ms public.moods, at timestamp with time zone); \
         CREATE TABLE public.readings (r public.reading, rs public.reading[]); \
         COMMENT ON TYPE app.posint IS 'positive';",
    )
    .expect("load");
    let model = inspect(&mut conn).expect("inspect");

    let posint = &model.domains[&QualName::new("app", "posint")];
    assert_eq!((posint.base_type.as_str(), &posint.base_ref, &posint.collation), ("integer", &None, &None));
    assert_eq!((posint.default.as_deref(), posint.not_null, posint.comment.as_deref()), (Some("1"), true, Some("positive")));
    // NOT NULL is the flag, not a constraint (Postgres 17 records one).
    let checks: Vec<(&str, &str, bool)> = posint.constraints.iter().map(|c| (c.name.as_str(), c.body(), c.validated)).collect();
    assert_eq!(checks, [("posint_check", "CHECK ((VALUE > 0))", true), ("posint_small", "CHECK ((VALUE < 100))", false)]);

    let moods = &model.domains[&QualName::new("public", "moods")];
    assert_eq!((moods.base_type.as_str(), &moods.base_ref), ("app.mood[]", &Some(QualName::new("app", "mood"))));

    // Only the composite type made with CREATE TYPE: the table's row type is the table's.
    assert_eq!(model.composites.keys().collect::<Vec<_>>(), [&QualName::new("public", "reading")]);
    let reading = &model.composites[&QualName::new("public", "reading")];
    let attributes: Vec<(&str, &str, Option<&QualName>)> =
        reading.attributes.iter().map(|a| (a.name.as_str(), a.type_name.as_str(), a.type_ref.as_ref())).collect();
    assert_eq!(
        attributes,
        [
            ("n", "app.posint", Some(&QualName::new("app", "posint"))),
            ("ms", "public.moods", Some(&QualName::new("public", "moods"))),
            ("at", "timestamp with time zone", None),
        ]
    );
    let columns: Vec<Option<&QualName>> =
        model.tables[&QualName::new("public", "readings")].columns.iter().map(|c| c.type_ref.as_ref()).collect();
    assert_eq!(columns, [Some(&QualName::new("public", "reading")); 2]);
}

/// The plan of the changes from `from` (loaded into a target) to `to` (loaded into a shadow).
fn changes(from: &str, to: &str) -> Vec<Change> {
    let target = TestDb::new();
    let mut conn = target.connect();
    conn.batch(from).expect("load from");
    let a = inspect(&mut conn).expect("inspect target");
    let (mut sh, _db) = shadow();
    sh.load(to).expect("load to");
    let b = inspect(sh.conn()).expect("inspect shadow");
    diff(&a, &b)
}

#[test]
fn a_new_base_type_for_a_domain_a_column_keeps_using_is_refused() {
    let changes = changes(
        "CREATE DOMAIN public.amount AS integer; CREATE TABLE public.t (a public.amount);",
        "CREATE DOMAIN public.amount AS bigint; CREATE TABLE public.t (a public.amount);",
    );
    let err = plan(&changes).expect_err("unsupported");
    assert_eq!(
        err.to_string(),
        "unsupported changes: domain public.amount: the base type cannot change from integer to bigint; Postgres cannot change it in \
         place, and the domain cannot be dropped and created again while column public.t.a uses it"
    );
}

#[test]
fn retyping_an_attribute_of_a_composite_type_a_column_uses_is_refused() {
    let changes = changes(
        "CREATE TYPE public.pair AS (a integer); CREATE TABLE public.t (ps public.pair[]);",
        "CREATE TYPE public.pair AS (a bigint); CREATE TABLE public.t (ps public.pair[]);",
    );
    let err = plan(&changes).expect_err("unsupported");
    assert_eq!(
        err.to_string(),
        "unsupported changes: composite type public.pair: attribute a cannot change type from integer to bigint while column public.t.ps \
         uses the type"
    );
}

#[test]
fn removing_a_value_behind_a_domain_over_the_enum_is_refused() {
    let changes = changes(
        "CREATE TYPE public.mood AS ENUM ('sad', 'ok'); CREATE DOMAIN public.m AS public.mood; CREATE TABLE public.t (m public.m);",
        "CREATE TYPE public.mood AS ENUM ('sad'); CREATE DOMAIN public.m AS public.mood; CREATE TABLE public.t (m public.m);",
    );
    let err = plan(&changes).expect_err("unsupported");
    assert_eq!(
        err.to_string(),
        "unsupported changes: enum public.mood: values ('sad', 'ok') cannot become ('sad'): domain public.m is over it"
    );
}

#[test]
fn a_row_holding_a_removed_value_fails_the_pre_check() {
    // The schema `changes` diffs has no rows; load the data by hand so the guard has something
    // to find.
    let target = TestDb::new();
    let mut conn = target.connect();
    conn.batch("CREATE TYPE public.mood AS ENUM ('sad', 'ok', 'happy'); CREATE TABLE public.t (m public.mood); INSERT INTO public.t VALUES ('ok');").expect("load");
    let a = inspect(&mut conn).expect("inspect");
    let (mut sh, _db) = shadow();
    sh.load("CREATE TYPE public.mood AS ENUM ('sad', 'happy'); CREATE TABLE public.t (m public.mood);").expect("load to");
    let b = inspect(sh.conn()).expect("inspect shadow");
    let planned = plan(&diff(&a, &b)).expect("plan");
    let err = conn.batch(&planned.to_sql()).expect_err("the pre-check refuses the removed value");
    assert!(err.to_string().contains("pgmig: enum public.mood value ok is still used by public.t.m"), "{err}");
    // Nothing was converted: the old type and the row are still there.
    let after = inspect(&mut conn).expect("inspect after");
    assert_eq!(after.enums[&QualName::new("public", "mood")].labels, ["sad", "ok", "happy"]);
}

/// Applying the plan from `from_data` (loaded with its rows) to `to`, and checking nothing is
/// left to change.
fn applies_and_round_trips(from_data: &str, to: &str) {
    let target = TestDb::new();
    let mut conn = target.connect();
    conn.batch(from_data).expect("load from");
    let a = inspect(&mut conn).expect("inspect target");
    let (mut sh, _db) = shadow();
    sh.load(to).expect("load to");
    let b = inspect(sh.conn()).expect("inspect shadow");
    let planned = plan(&diff(&a, &b)).expect("plan");
    for unit in planned.units() {
        let script = planned.unit_sql(&unit);
        let script = if unit.transactional { format!("BEGIN;\n{script}COMMIT;") } else { script };
        conn.batch(&script).expect("apply");
    }
    let applied = inspect(&mut conn).expect("inspect after");
    assert_eq!(diff(&applied, &b), vec![], "changes left after applying the plan");
}

#[test]
fn removing_a_value_behind_a_foreign_key_between_enum_columns_applies() {
    // The referenced column is an enum primary key, the referencing column the same enum: the
    // old key is dropped around the conversion and added again after it, over the converted rows.
    applies_and_round_trips(
        "CREATE TYPE public.mood AS ENUM ('sad', 'ok', 'happy'); \
         CREATE TABLE public.o (m public.mood PRIMARY KEY); \
         CREATE TABLE public.c (m public.mood REFERENCES public.o(m)); \
         INSERT INTO public.o VALUES ('sad'), ('happy'); INSERT INTO public.c VALUES ('sad'), ('happy');",
        "CREATE TYPE public.mood AS ENUM ('sad', 'happy'); \
         CREATE TABLE public.o (m public.mood PRIMARY KEY); \
         CREATE TABLE public.c (m public.mood REFERENCES public.o(m));",
    );
}

#[test]
fn removing_a_value_behind_a_composite_foreign_key_over_a_retyped_column_applies() {
    // The composite key's definition does not change, but x is retyped on both sides, so the diff
    // drops and adds the key itself around the type changes; the recreation must not carry it.
    applies_and_round_trips(
        "CREATE TYPE public.mood AS ENUM ('sad', 'ok', 'happy'); \
         CREATE TABLE public.o (m public.mood, x integer, UNIQUE (m, x)); \
         CREATE TABLE public.c (m public.mood, x integer, FOREIGN KEY (m, x) REFERENCES public.o(m, x)); \
         INSERT INTO public.o VALUES ('sad', 1), ('happy', 2); INSERT INTO public.c VALUES ('sad', 1), ('happy', 2);",
        "CREATE TYPE public.mood AS ENUM ('sad', 'happy'); \
         CREATE TABLE public.o (m public.mood, x bigint, UNIQUE (m, x)); \
         CREATE TABLE public.c (m public.mood, x bigint, FOREIGN KEY (m, x) REFERENCES public.o(m, x));",
    );
}

#[test]
fn removing_a_value_with_a_dropped_column_and_a_renamed_cast_index_applies() {
    // The renamed expression index casts to the enum, so it must be created after the recreation
    // (against the new type), even though the recreation waits for the dropped column.
    let planned = plan(&changes(
        "CREATE TYPE public.mood AS ENUM ('sad', 'ok', 'happy'); \
         CREATE TABLE public.t (id integer, m public.mood, other public.mood); \
         CREATE INDEX t_cast_idx ON public.t (id) WHERE m = 'sad'::public.mood;",
        "CREATE TYPE public.mood AS ENUM ('sad', 'happy'); \
         CREATE TABLE public.t (id integer, m public.mood); \
         CREATE INDEX t_cast_idx2 ON public.t (id) WHERE m = 'sad'::public.mood;",
    ))
    .expect("plan");
    let at = |statement: &str| planned.statements.iter().position(|s| s == statement).expect(statement);
    let created = planned.statements.iter().position(|s| s.contains("CREATE INDEX t_cast_idx2")).expect("the renamed index is created");
    assert!(at("ALTER TYPE public.mood_pgmig_new RENAME TO mood") < created, "{:?}", planned.statements);
    applies_and_round_trips(
        "CREATE TYPE public.mood AS ENUM ('sad', 'ok', 'happy'); \
         CREATE TABLE public.t (id integer, m public.mood, other public.mood); \
         CREATE INDEX t_cast_idx ON public.t (id) WHERE m = 'sad'::public.mood; \
         INSERT INTO public.t VALUES (1, 'sad', 'happy');",
        "CREATE TYPE public.mood AS ENUM ('sad', 'happy'); \
         CREATE TABLE public.t (id integer, m public.mood); \
         CREATE INDEX t_cast_idx2 ON public.t (id) WHERE m = 'sad'::public.mood;",
    );
}

#[test]
fn removing_a_value_behind_a_self_referencing_foreign_key_applies() {
    applies_and_round_trips(
        "CREATE TYPE public.mood AS ENUM ('sad', 'ok', 'happy'); \
         CREATE TABLE public.t (m public.mood PRIMARY KEY, parent public.mood REFERENCES public.t(m)); \
         INSERT INTO public.t VALUES ('sad', NULL), ('happy', 'sad');",
        "CREATE TYPE public.mood AS ENUM ('sad', 'happy'); \
         CREATE TABLE public.t (m public.mood PRIMARY KEY, parent public.mood REFERENCES public.t(m));",
    );
}
