//! `cast_between`: the server says which type changes need `USING`, and which nothing converts.

use pgmig::Cast::{self, Assignment, Explicit};
use pgmig::{CastFrom, Error, Options, PlanOptions, Source, diff_with_casts, inspect, plan_with, schema_diff};

use crate::support::{TestDb, postgres_dsn, shadow};

#[test]
fn the_server_says_how_a_type_change_converts() {
    let (mut sh, _db) = shadow();
    sh.load(
        "CREATE TYPE mood AS ENUM ('a'); CREATE TYPE other AS ENUM ('a'); CREATE DOMAIN d AS integer; CREATE DOMAIN word AS text;
         CREATE TYPE pair AS (a integer);",
    )
    .expect("load");
    let named = |name: &str| CastFrom::Type(name.to_owned());
    let (gone_enum, gone_enums) = (CastFrom::GoneEnum { array: false }, CastFrom::GoneEnum { array: true });
    let gone_composite = CastFrom::GoneComposite { array: false };
    let cases = [
        (named("integer"), "bigint", Assignment),
        (named("bigint"), "integer", Assignment),
        (named("character varying(40)"), "character varying(10)", Assignment),
        (named("public.mood"), "text", Assignment),
        (named("integer[]"), "bigint[]", Assignment),
        (named("public.d"), "bigint", Assignment),
        (named("text"), "integer", Explicit),
        (named("text"), "public.mood", Explicit),
        (named("text[]"), "integer[]", Explicit),
        (named("integer"), "boolean", Explicit),
        (named("bigint"), "timestamp with time zone", Cast::None),
        (named("smallint"), "boolean", Cast::None),
        (named("boolean"), "bigint", Cast::None),
        (named("integer"), "date", Cast::None),
        (named("date"), "integer", Cast::None),
        (named("numeric(10,2)"), "timestamp with time zone", Cast::None),
        (named("integer"), "public.mood", Cast::None),
        (named("boolean"), "public.pair", Cast::None),
        (named("public.other"), "public.mood", Cast::None),
        (named("public.other[]"), "public.mood[]", Cast::None),
        // A type the server does not have, or whose schema it does not have: there may be a cast.
        (named("public.gone"), "integer", Explicit),
        (named("gone.gone"), "integer", Explicit),
        // Unless what it was is known.
        (gone_enum.clone(), "text", Assignment),
        (gone_enum.clone(), "public.word", Assignment),
        (gone_enum.clone(), "integer", Cast::None),
        (gone_enum, "public.mood", Cast::None),
        (gone_enums, "public.mood[]", Cast::None),
        (gone_composite.clone(), "text", Assignment),
        (gone_composite, "public.pair", Cast::None),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .map(|(from, to, expected)| (from, to, expected, pgmig::cast_between(sh.conn(), from, to)))
        .filter(|(_, _, expected, got)| *expected != got)
        .map(|(from, to, expected, got)| format!("{from:?} -> {to}: expected {expected:?}, got {got:?}"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    for (catalog, name) in [("pg_class", "relname"), ("pg_type", "typname")] {
        let left = sh.conn().query(&format!("SELECT count(*) FROM {catalog} WHERE {name} LIKE 'pgmig_cast%'")).expect("query");
        assert_eq!(left, [[Some("0".to_owned())]], "the probe is rolled back: {catalog}");
    }
}

/// The plan from `from` to `to`, or the reasons it is refused for.
fn plan(from: &str, to: &str) -> Result<String, Vec<String>> {
    let target = TestDb::new();
    let mut conn = target.connect();
    conn.batch(from).expect("load from");
    let a = inspect(&mut conn).expect("inspect from");
    let (mut sh, _db) = shadow();
    sh.load(to).expect("load to");
    let b = inspect(sh.conn()).expect("inspect to");
    match plan_with(&diff_with_casts(&a, &b, sh.conn()), &PlanOptions::default()) {
        Ok(plan) => Ok(plan.to_sql()),
        Err(pgmig_plan::Error::Unsupported(reasons)) => Err(reasons),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn a_type_change_nothing_converts_is_refused_when_planning() {
    let types = "CREATE TYPE mood AS ENUM ('a'); CREATE TYPE pair AS (a integer, b text); CREATE TYPE flipped AS (b text, a integer);";
    for (from, to) in [
        ("bigint", "timestamp with time zone"),
        ("integer", "date"),
        ("integer", "public.mood"),
        ("public.mood", "integer"),
        ("boolean", "public.pair"),
        // Their text converts, to the wrong attributes.
        ("public.pair", "public.flipped"),
        ("public.mood", "public.mood[]"),
    ] {
        let table = |ty: &str| format!("{types} CREATE TABLE t (c {ty});");
        let reasons = plan(&table(from), &table(to)).expect_err(&format!("{from} -> {to} is refused"));
        let [reason] = reasons.as_slice() else { panic!("{reasons:?}") };
        assert!(
            reason.starts_with(&format!("column public.t.c: the type cannot change from {from} to {to}: Postgres has no cast")),
            "{reason}"
        );
    }
    // The old type goes too, so the server that holds the desired state does not know it.
    let from =
        "CREATE SCHEMA app; CREATE TYPE app.mood AS ENUM ('a'); CREATE DOMAIN app.feeling AS app.mood; CREATE TABLE t (c app.feeling);";
    let reasons = plan(from, "CREATE TABLE t (c integer);").expect_err("app.feeling -> integer is refused");
    assert!(reasons[0].contains("cannot change from app.feeling to integer"), "{reasons:?}");
}

/// A dropped type's column changes without `USING`, so a value too long for the new type fails the
/// plan instead of being cut.
#[test]
fn a_change_from_a_dropped_type_does_not_cut_values() {
    let to = "CREATE TABLE u (c varchar(3) DEFAULT 'abc');";
    for (from, value) in [
        ("CREATE SCHEMA app; CREATE DOMAIN app.d AS varchar(40); CREATE TABLE u (c app.d DEFAULT 'abc');", "abcdefgh"),
        ("CREATE SCHEMA app; CREATE TYPE app.e AS ENUM ('abc', 'teal'); CREATE TABLE u (c app.e DEFAULT 'abc');", "teal"),
        ("CREATE DOMAIN d AS varchar(40); CREATE TABLE u (c d DEFAULT 'abc');", "abcdefgh"),
        ("CREATE TYPE e AS ENUM ('abc', 'teal'); CREATE TABLE u (c e DEFAULT 'abc');", "teal"),
    ] {
        let sql = plan(from, to).expect("planned");
        assert!(sql.contains("ALTER COLUMN c TYPE character varying(3);"), "{sql}");
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&format!("{from} INSERT INTO u VALUES ('{value}')")).expect("load");
        let err = conn.batch(&format!("BEGIN; {sql}")).expect_err("too long");
        assert_eq!(err.code.as_deref(), Some("22001"), "{err}");
        conn.batch("ROLLBACK").expect("rollback");
        assert_eq!(conn.query("SELECT c::text FROM u").expect("query"), [[Some(value.to_owned())]]);
        // One that fits converts, with the default that named the dropped type.
        conn.batch("DELETE FROM u; INSERT INTO u VALUES ('abc')").expect("rows");
        conn.batch(&sql).expect("fits");
        conn.batch("INSERT INTO u DEFAULT VALUES").expect("default");
        assert_eq!(conn.query("SELECT DISTINCT c FROM u").expect("query"), [[Some("abc".to_owned())]]);
    }
}

#[test]
fn schema_diff_reports_the_refusal() {
    if postgres_dsn().is_some() {
        return; // `schema_diff` opens its own shadow; the plan is the same as above.
    }
    let dir = std::env::temp_dir().join(format!("pgmig-casts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let file = |name: &str, sql: &str| {
        let path = dir.join(name);
        std::fs::write(&path, sql).expect("write");
        path
    };
    let from = file("from.sql", "CREATE TABLE public.t5 (c2 bigint);");
    let to = file("to.sql", "CREATE TABLE public.t5 (c2 timestamptz);");
    let result = schema_diff(
        &Source::parse(&from.to_string_lossy()),
        &Source::parse(&to.to_string_lossy()),
        &pgmig::ShadowSpec::Pgmem,
        &Options::default(),
    );
    let _ = std::fs::remove_dir_all(&dir);
    let Err(Error::Plan(pgmig_plan::Error::Unsupported(reasons))) = result else { panic!("not refused") };
    assert!(reasons[0].starts_with("column public.t5.c2: the type cannot change from bigint to timestamp with time zone"), "{reasons:?}");
}
