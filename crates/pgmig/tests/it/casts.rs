//! `cast_between`: the server says which type changes need `USING`, and which nothing converts.

use pgmig::Cast::{self, Assignment, Explicit};
use pgmig::{CastFrom, Error, Options, PlanOptions, Source, diff_with_casts, inspect, plan_with, schema_diff};

use crate::support::{TestDb, postgres_dsn, shadow, shadow_spec};

#[test]
fn the_server_says_how_a_type_change_converts() {
    let (mut sh, _db) = shadow();
    sh.load(
        "CREATE TYPE mood AS ENUM ('a'); CREATE TYPE other AS ENUM ('a'); CREATE DOMAIN d AS integer; CREATE DOMAIN word AS text;
         CREATE TYPE pair AS (a integer); CREATE DOMAIN short AS varchar(3); CREATE DOMAIN shorts AS varchar(3)[];
         CREATE DOMAIN shorter AS short;",
    )
    .expect("load");
    let named = |name: &str| CastFrom::Type(name.to_owned());
    let (gone_enum, gone_enums) = (CastFrom::GoneEnum { array: false }, CastFrom::GoneEnum { array: true });
    let gone_composite = CastFrom::GoneComposite { array: false };
    let mut cases = vec![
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
        // A type the server does not have: there may be a cast.
        (named("public.gone"), "integer", Explicit),
        (named("public.gone"), "text", Explicit),
        (named("public.gone"), "character varying", Explicit),
        (named("public.gone"), "numeric(10,2)", Explicit),
        (named("public.gone[]"), "integer[]", Explicit),
        (named("public.gone"), "public.word", Explicit),
        // But not one that cuts a value too long.
        (named("public.gone"), "character varying(3)", Assignment),
        (named("public.gone"), "character(3)", Assignment),
        (named("public.gone"), "bit(3)", Assignment),
        (named("public.gone"), "bit varying(3)", Assignment),
        (named("public.gone"), "public.short", Assignment),
        (named("public.gone"), "public.shorter", Assignment),
        (named("public.gone[]"), "public.short[]", Assignment),
        (named("public.gone[]"), "public.shorts", Assignment),
        // Its schema is not there either: an explicit cast could cut values.
        (named("gone.gone"), "integer", Assignment),
        // Unless what it was is known.
        (gone_enum.clone(), "text", Assignment),
        (gone_enum.clone(), "public.word", Assignment),
        (gone_enum.clone(), "integer", Cast::None),
        (gone_enum, "public.mood", Cast::None),
        (gone_enums, "public.mood[]", Cast::None),
        (gone_composite.clone(), "text", Assignment),
        (gone_composite, "public.pair", Cast::None),
    ];
    // pgmem loses the length of an array column's elements (tinkworks/pgmem#298).
    if postgres_dsn().is_some() {
        cases.push((named("public.gone[]"), "character varying(3)[]", Assignment));
    }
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
    plan_managed(from, to, &Options::default())
}

/// [`plan`] of the objects `opts` manages.
fn plan_managed(from: &str, to: &str, opts: &Options) -> Result<String, Vec<String>> {
    let target = TestDb::new();
    let mut conn = target.connect();
    conn.batch(from).expect("load from");
    let a = opts.managed(&inspect(&mut conn).expect("inspect from"));
    let (mut sh, _db) = shadow();
    sh.load(to).expect("load to");
    let b = opts.managed(&inspect(sh.conn()).expect("inspect to"));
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

/// Neither does one from a type pgmig does not manage, when the desired state lacks it, with or without its schema.
#[test]
fn a_change_from_an_unmanaged_type_does_not_cut_values() {
    let exclude = || Options { filter: pgmig::Filter::parse::<&str, _>(&[], &["x"]).expect("filter"), ..Options::default() };
    let one_schema = || Options { schema: Some("public".into()), ..Options::default() };
    let varchar = "CREATE SCHEMA x; CREATE DOMAIN x.d AS varchar(40); CREATE TABLE t (c x.d);";
    for (from, opts, value) in [
        (varchar, exclude(), "abcdefgh"),
        (varchar, one_schema(), "abcdefgh"),
        ("CREATE SCHEMA x; CREATE DOMAIN x.d AS bigint; CREATE TABLE t (c x.d);", exclude(), "123456"),
        ("CREATE SCHEMA x; CREATE TYPE x.e AS ENUM ('teal'); CREATE TABLE t (c x.e);", exclude(), "teal"),
        // A type of an extension is not in the model.
        ("CREATE SCHEMA x; CREATE EXTENSION citext SCHEMA x; CREATE TABLE t (c x.citext);", Options::default(), "abcdefgh"),
    ] {
        // pgmem leaves an extension's types out of the schema it is created in (tinkworks/pgmem#341).
        if from.contains("EXTENSION") && postgres_dsn().is_none() {
            continue;
        }
        for to in ["CREATE TABLE t (c varchar(3));", "CREATE SCHEMA x; CREATE TABLE t (c varchar(3));"] {
            let sql = plan_managed(from, to, &opts).unwrap_or_else(|e| panic!("{from} -> {to}: {e:?}"));
            assert!(sql.contains("ALTER COLUMN c TYPE character varying(3);"), "{from} -> {to}: {sql}");
            let db = TestDb::new();
            let mut conn = db.connect();
            conn.batch(&format!("{from} INSERT INTO t VALUES ('{value}')")).expect("load");
            let err = conn.batch(&format!("BEGIN; {sql}")).expect_err("too long");
            assert_eq!(err.code.as_deref(), Some("22001"), "{from} -> {to}: {err}");
            conn.batch("ROLLBACK").expect("rollback");
            assert_eq!(conn.query("SELECT c::text FROM t").expect("query"), [[Some(value.to_owned())]]);
        }
    }
}

/// pgmem denies most casts of an extension's types that Postgres has (tinkworks/pgmem#543): its
/// answer must not refuse the change. The plans run on Postgres only, since pgmem cannot apply them.
#[test]
fn a_change_to_or_from_an_extensions_type_is_planned() {
    let state = |ty: &str| {
        format!(
            "CREATE EXTENSION citext; CREATE EXTENSION hstore; CREATE TYPE mood AS ENUM ('a'); CREATE DOMAIN word AS citext;
             CREATE DOMAIN words AS citext[]; CREATE TABLE t (c {ty});"
        )
    };
    for (from, to, value, expected) in [
        ("citext", "integer", "7", "7"),
        ("integer", "citext", "7", "7"),
        ("citext", "uuid", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
        ("date", "citext", "2026-01-02", "2026-01-02"),
        ("mood", "citext", "a", "a"),
        ("citext", "mood", "a", "a"),
        ("hstore", "jsonb", "a=>1", "{\"a\": \"1\"}"),
        ("text[]", "hstore", "{a,1}", "\"a\"=>\"1\""),
        ("citext[]", "integer[]", "{7}", "{7}"),
        ("integer[]", "citext[]", "{7}", "{7}"),
        ("word", "integer", "7", "7"),
        ("integer", "word", "7", "7"),
        ("word[]", "integer[]", "{7}", "{7}"),
        ("words", "integer[]", "{7}", "{7}"),
    ] {
        let sql = plan(&state(from), &state(to)).unwrap_or_else(|e| panic!("{from} -> {to}: {e:?}"));
        assert!(sql.contains("ALTER COLUMN c TYPE "), "{from} -> {to}: {sql}");
        if postgres_dsn().is_none() {
            assert!(sql.contains(" USING c::"), "{from} -> {to}: {sql}");
            continue;
        }
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&format!("{} INSERT INTO t VALUES ('{value}')", state(from))).expect("load");
        conn.batch(&sql).unwrap_or_else(|e| panic!("{from} -> {to}: {e}\n{sql}"));
        assert_eq!(conn.query("SELECT c::text FROM t").expect("query"), [[Some(expected.to_owned())]], "{from} -> {to}");
    }
    // An extension in the schema changes nothing for the other types, which pgmem is right about.
    let reasons = plan(&state("bigint"), &state("timestamptz")).expect_err("bigint -> timestamptz is refused");
    assert!(reasons[0].contains("cannot change from bigint to timestamp with time zone"), "{reasons:?}");
}

/// A table's row type goes with the table, and so does a view's: the server that holds the desired state lacks it.
#[test]
fn a_change_from_the_row_type_of_a_dropped_relation_is_refused_or_converted() {
    let new = "CREATE TABLE r2 (a integer); CREATE TYPE pair AS (a integer);";
    for (relation, from, to) in [
        ("CREATE TABLE r (a integer);", "public.r", "public.r2"),
        ("CREATE TABLE r (a integer);", "public.r[]", "public.r2[]"),
        ("CREATE TABLE r (a integer);", "public.r", "public.pair"),
        ("CREATE TABLE r (a integer);", "public.r", "integer"),
        ("CREATE MATERIALIZED VIEW r AS SELECT 1 AS a;", "public.r", "public.r2"),
        ("CREATE VIEW r AS SELECT 1 AS a;", "public.r", "public.r2"),
    ] {
        // pgmem 0.2.2 has no row types of views (tinkworks/pgmem#286).
        if relation.starts_with("CREATE VIEW") && postgres_dsn().is_none() {
            continue;
        }
        // The same when the desired state has another type of that name.
        for other in ["", "CREATE TYPE r AS ENUM ('a');"] {
            let reasons = plan(&format!("{relation} CREATE TABLE t (c {from});"), &format!("{other} {new} CREATE TABLE t (c {to});"))
                .expect_err(&format!("{relation} {from} -> {to} is refused"));
            let [reason] = reasons.as_slice() else { panic!("{reasons:?}") };
            assert!(reason.starts_with(&format!("column public.t.c: the type cannot change from {from} to {to}: ")), "{reason}");
        }
    }
    let from = "CREATE TABLE r (a integer); CREATE TABLE t (c r);";
    let sql = plan(from, "CREATE TABLE t (c text);").expect("planned");
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(&format!("{from} INSERT INTO t VALUES ('(7)')")).expect("load");
    conn.batch(&sql).unwrap_or_else(|e| panic!("{e}\n{sql}"));
    assert_eq!(conn.query("SELECT c FROM t").expect("query"), [[Some("(7)".to_owned())]], "{sql}");
}

/// Postgres converts a partition's row type to that of a table above it, while the partition is attached.
#[test]
fn a_change_from_a_dropped_partitions_row_type_to_its_ancestors_is_planned() {
    let parent = "CREATE TABLE p (a integer PRIMARY KEY) PARTITION BY LIST (a);";
    let middle = "CREATE TABLE m PARTITION OF p FOR VALUES IN (1) PARTITION BY LIST (a);";
    let direct = format!("{parent} CREATE TABLE r PARTITION OF p FOR VALUES IN (1);");
    let nested = format!("{parent} {middle} CREATE TABLE r PARTITION OF m FOR VALUES IN (1);");
    let domain = format!("{direct} CREATE DOMAIN d AS r;");
    // The foreign key makes the plan detach the partition before it drops it, but after the type change.
    let referenced = format!("{direct} CREATE TABLE f (a integer REFERENCES p);");
    let still_referenced = format!("{parent} CREATE TABLE f (a integer REFERENCES p);");
    let with_middle = format!("{parent} {middle}");
    for (old, new, from, to) in [
        (&direct, parent, "r", "p"),
        (&nested, parent, "r", "p"),
        (&nested, &with_middle, "r", "m"),
        (&domain, parent, "d", "p"),
        (&referenced, &still_referenced, "r", "p"),
    ] {
        let from = format!("{old} CREATE TABLE t (c {from});");
        let sql = plan(&from, &format!("{new} CREATE TABLE t (c {to});")).unwrap_or_else(|e| panic!("{from} -> {to}: {e:?}"));
        assert!(sql.contains(&format!("TYPE public.{to} USING c::public.{to};")), "{sql}");
        // pgmem 0.2.2 cannot convert it (tinkworks/pgmem#769).
        if postgres_dsn().is_none() {
            continue;
        }
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&format!("{from} INSERT INTO t VALUES ('(1)')")).expect("load");
        conn.batch(&sql).unwrap_or_else(|e| panic!("{from} -> {to}: {e}\n{sql}"));
        assert_eq!(conn.query("SELECT c FROM t").expect("query"), [[Some("(1)".to_owned())]], "{sql}");
    }
    let detached = format!("{parent} CREATE TABLE m (a integer PRIMARY KEY) PARTITION BY LIST (a);");
    let over_parent = format!("{parent} CREATE DOMAIN d AS p;");
    for (old, new, from, to) in [
        (&direct, parent, "public.r[]", "public.p[]"),
        (&direct, &over_parent, "public.r", "public.d"),
        // The table between them is detached before the type change.
        (&nested, &detached, "public.r", "public.p"),
    ] {
        let reasons = plan(&format!("{old} CREATE TABLE t (c {from});"), &format!("{new} CREATE TABLE t (c {to});"))
            .expect_err(&format!("{from} -> {to} is refused"));
        let expected = format!("column public.t.c: the type cannot change from {from} to {to}: ");
        assert!(reasons.iter().any(|r| r.starts_with(&expected)), "{reasons:?}");
    }
}

/// Both types print the same name, so the column that keeps it has no type change to plan.
#[test]
fn a_type_replaced_by_one_of_another_kind_is_refused_while_it_is_used() {
    let (mood, word, pair) = ("CREATE TYPE e AS ENUM ('a');", "CREATE DOMAIN e AS text;", "CREATE TYPE e AS (a integer);");
    let table = "CREATE TABLE e (a integer);";
    for (old, new, kinds, from, to) in [
        (mood, word, "an enum to a domain", "e DEFAULT 'a'", "e DEFAULT 'b'"),
        (mood, word, "an enum to a domain", "e[]", "e[]"),
        (word, mood, "a domain to an enum", "e", "e"),
        (mood, pair, "an enum to a composite type", "e", "e"),
        (table, pair, "a table to a composite type", "e", "e"),
    ] {
        let reasons = plan(&format!("{old} CREATE TABLE t (c {from});"), &format!("{new} CREATE TABLE t (c {to});"))
            .expect_err(&format!("{kinds} is refused"));
        let [reason] = reasons.as_slice() else { panic!("{reasons:?}") };
        assert!(reason.starts_with(&format!("type public.e: it cannot change from {kinds}; ")), "{reason}");
        assert!(reason.ends_with("while column public.t.c uses it"), "{reason}");
        // A column that leaves the type lets it be replaced.
        let from = format!("{old} CREATE TABLE t (c {from});");
        let sql = plan(&from, &format!("{new} CREATE TABLE t (c text);")).unwrap_or_else(|e| panic!("{kinds}: {e:?}"));
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&from).expect("load");
        conn.batch(&sql).unwrap_or_else(|e| panic!("{kinds}: {e}\n{sql}"));
    }
}

/// The desired state's domain of the same name says nothing about the old one, which the plan drops.
#[test]
fn a_change_from_a_domain_whose_base_type_changes_asks_about_the_old_base_type() {
    let state = |domain: &str, column: &str| format!("CREATE DOMAIN d AS {domain}; CREATE TABLE t (c {column});");
    for ((base, column), (new_base, new_column), value, expected) in [
        (("text", "d"), ("bigint", "date"), "2026-01-02", "2026-01-02"),
        (("integer", "d"), ("date", "boolean"), "1", "true"),
        (("text", "d DEFAULT '2026-01-02'"), ("bigint", "date DEFAULT '2026-01-02'"), "2026-01-02", "2026-01-02"),
        (("text", "d[]"), ("bigint", "date[]"), "{2026-01-02}", "{2026-01-02}"),
    ] {
        let (from, to) = (state(base, column), state(new_base, new_column));
        let sql = plan(&from, &to).unwrap_or_else(|e| panic!("{base} {column} -> {new_column}: {e:?}"));
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&format!("{from} INSERT INTO t VALUES ('{value}')")).expect("load");
        conn.batch(&sql).unwrap_or_else(|e| panic!("{base} {column} -> {new_column}: {e}\n{sql}"));
        assert_eq!(conn.query("SELECT c::text FROM t").expect("query"), [[Some(expected.to_owned())]], "{sql}");
    }
    // An array of a domain over an array: no other type has its casts, and the server knows another type by its name.
    let d2 = "CREATE DOMAIN d2 AS integer[];";
    // pgmem reads and converts only an empty one (tinkworks/pgmem#547).
    let value = if postgres_dsn().is_some() { "{\"{1}\"}" } else { "{}" };
    for (domains, column, new_d) in [
        ("CREATE DOMAIN d AS integer[];", "d[]", "CREATE DOMAIN d AS bytea;"),
        ("CREATE DOMAIN d AS integer[];", "d[]", "CREATE TYPE d AS ENUM ('a');"),
        ("CREATE DOMAIN d AS integer[]; CREATE DOMAIN over AS d[];", "over", "CREATE DOMAIN d AS bytea;"),
    ] {
        let from = format!("{domains} {d2} CREATE TABLE t (c {column});");
        let sql = plan(&from, &format!("{new_d} {d2} CREATE TABLE t (c d2[]);")).unwrap_or_else(|e| panic!("{column} -> {new_d}: {e:?}"));
        assert!(sql.contains("USING c::public.d2[]"), "{sql}");
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&format!("{from} INSERT INTO t VALUES ('{value}')")).expect("load");
        conn.batch(&sql).unwrap_or_else(|e| panic!("{column} -> {new_d}: {e}\n{sql}"));
        assert_eq!(conn.query("SELECT c::text FROM t").expect("query"), [[Some(value.to_owned())]], "{sql}");
    }
    // Its assignment cast to a string type stays one, so a value too long is not cut.
    let sql = plan(&state("integer[]", "d[]"), &state("bytea", "varchar(3)")).expect("planned");
    assert!(sql.contains("ALTER COLUMN c TYPE character varying(3);"), "{sql}");
    // The new base type would convert, the old one does not.
    let reasons = plan(&state("bigint", "d"), &state("text", "timestamptz")).expect_err("bigint -> timestamptz is refused");
    assert!(reasons[0].contains("cannot change from public.d to timestamp with time zone"), "{reasons:?}");
    // The old one has an assignment cast: a value too long is refused, not cut.
    let from = state("varchar(40)", "d");
    let sql = plan(&from, &state("bytea", "varchar(3)")).expect("planned");
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(&format!("{from} INSERT INTO t VALUES ('abcdefgh')")).expect("load");
    let err = conn.batch(&format!("BEGIN; {sql}")).expect_err("too long");
    assert_eq!(err.code.as_deref(), Some("22001"), "{err}");
}

/// Two enums, a cast between them and one to `integer` that do not keep a value's text, and types over them.
const CONVERTED: &str = "CREATE TYPE a AS ENUM ('low', 'high', 'top'); CREATE TYPE b AS ENUM ('low', 'mid', 'high');
     CREATE DOMAIN da AS a; CREATE DOMAIN db AS b;";
const CASTS: &str = "CREATE FUNCTION a_to_b(a) RETURNS b LANGUAGE sql IMMUTABLE AS
         $$ SELECT CASE $1 WHEN 'low'::a THEN 'low'::b ELSE 'mid'::b END $$;
     CREATE CAST (a AS b) WITH FUNCTION a_to_b(a);
     CREATE FUNCTION a_to_integer(a) RETURNS integer LANGUAGE sql IMMUTABLE AS
         $$ SELECT CASE $1 WHEN 'low'::a THEN 1 ELSE 7 END $$;
     CREATE CAST (a AS integer) WITH FUNCTION a_to_integer(a);";

/// pgmig does not manage casts, so a desired state made with `schema inspect` lacks the target's.
#[test]
fn a_cast_only_the_target_has_converts_the_column() {
    for (from, to, value, expected) in [
        ("a", "b", "high", "mid"),
        // `b` has no such label: the text would not convert.
        ("a", "b", "top", "mid"),
        ("a", "integer", "high", "7"),
        ("da", "b", "high", "mid"),
        ("a", "db", "high", "mid"),
        ("a[]", "b[]", "{low,high}", "{low,mid}"),
    ] {
        let table = |ty: &str| format!("CREATE TABLE t (c {ty});");
        // pgmem finds no user-defined cast to a domain over the cast's type, nor between arrays
        // (42846, tinkworks/pgmem#544); Postgres does.
        if matches!(to, "db" | "b[]") && postgres_dsn().is_none() {
            continue;
        }
        // The desired state keeps the functions: only the casts are not there.
        let functions: String = CASTS.split_inclusive(';').filter(|s| !s.contains("CREATE CAST")).collect();
        let current = format!("{CONVERTED} {CASTS} {}", table(from));
        let sql = plan(&current, &format!("{CONVERTED} {functions} {}", table(to))).unwrap_or_else(|e| panic!("{from} -> {to}: {e:?}"));
        assert!(sql.contains("USING c::") && !sql.contains("::text"), "{from} -> {to}: {sql}");
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&format!("{current} INSERT INTO t VALUES ('{value}')")).expect("load");
        conn.batch(&sql).unwrap_or_else(|e| panic!("{from} -> {to}: {e}\n{sql}"));
        assert_eq!(conn.query("SELECT c::text FROM t").expect("query"), [[Some(expected.to_owned())]], "{from} -> {to}");
    }
}

/// A domain a filter leaves out is not in the model, but its base type's casts still convert it.
#[test]
fn a_cast_only_the_target_has_converts_an_unmanaged_domain() {
    let opts = Options { filter: pgmig::Filter::parse::<&str, _>(&[], &["domain:x.*"]).expect("filter"), ..Options::default() };
    let functions: String = CASTS.split_inclusive(';').filter(|s| !s.contains("CREATE CAST")).collect();
    let domains = "CREATE SCHEMA x; CREATE DOMAIN x.da AS a; CREATE DOMAIN x.db AS b; CREATE DOMAIN x.das AS a[];";
    let state = |casts: &str, ty: &str| format!("{CONVERTED} {casts} {domains} CREATE TABLE t (c {ty});");
    for (from, to, value, expected) in [
        ("x.da", "b", "high", "mid"),
        ("x.da", "integer", "high", "7"),
        ("a", "x.db", "high", "mid"),
        ("x.das", "b[]", "{low,high}", "{low,mid}"),
    ] {
        let current = state(CASTS, from);
        let sql = plan_managed(&current, &state(&functions, to), &opts).unwrap_or_else(|e| panic!("{from} -> {to}: {e:?}"));
        assert!(sql.contains("USING c::") && !sql.contains("::text"), "{from} -> {to}: {sql}");
        // pgmem does not convert these two, as above (tinkworks/pgmem#544).
        if matches!(to, "x.db" | "b[]") && postgres_dsn().is_none() {
            continue;
        }
        let db = TestDb::new();
        let mut conn = db.connect();
        conn.batch(&format!("{current} INSERT INTO t VALUES ('{value}')")).expect("load");
        conn.batch(&sql).unwrap_or_else(|e| panic!("{from} -> {to}: {e}\n{sql}"));
        assert_eq!(conn.query("SELECT c::text FROM t").expect("query"), [[Some(expected.to_owned())]], "{from} -> {to}");
    }
}

/// A type a filter leaves out stays as the target has it, and the desired state can define it differently:
/// that server's "no cast" is about another type.
#[test]
fn a_change_from_or_to_an_unmanaged_type_defined_differently_is_planned() {
    let filter =
        |patterns: &[&str]| Options { filter: pgmig::Filter::parse::<&str, _>(&[], patterns).expect("filter"), ..Options::default() };
    let one_schema = Options { schema: Some("public".into()), ..Options::default() };
    let state = |base: &str, column: &str| {
        format!("CREATE SCHEMA x; CREATE DOMAIN x.d AS {base}; CREATE DOMAIN k AS x.d; CREATE TABLE t (c {column});")
    };
    for ((base, column), (new_base, new_column), value, expected) in [
        (("text", "x.d"), ("bigint", "date"), "2026-01-02", "2026-01-02"),
        (("text", "x.d[]"), ("bigint", "date[]"), "{2026-01-02}", "{2026-01-02}"),
        (("bigint", "integer"), ("timestamptz", "x.d"), "7", "7"),
        // A managed domain over it.
        (("text", "k"), ("bigint", "date"), "2026-01-02", "2026-01-02"),
        (("bigint", "integer"), ("timestamptz", "k"), "7", "7"),
    ] {
        let (from, to) = (state(base, column), state(new_base, new_column));
        for opts in [filter(&["x"]), filter(&["domain:x.*"]), one_schema.clone()] {
            let sql = plan_managed(&from, &to, &opts).unwrap_or_else(|e| panic!("{base} {column} -> {new_column}: {e:?}"));
            let db = TestDb::new();
            let mut conn = db.connect();
            conn.batch(&format!("{from} INSERT INTO t VALUES ('{value}')")).expect("load");
            conn.batch(&sql).unwrap_or_else(|e| panic!("{base} {column} -> {new_column}: {e}\n{sql}"));
            assert_eq!(conn.query("SELECT c::text FROM t").expect("query"), [[Some(expected.to_owned())]], "{sql}");
        }
        // Between types that are managed, the filter changes nothing.
        let managed = |ty: &str| format!("{} CREATE TABLE u (c {ty});", state(base, "text"));
        let reasons = plan_managed(&managed("bigint"), &managed("timestamptz"), &filter(&["x"])).expect_err("refused");
        assert!(reasons[0].contains("column public.u.c: the type cannot change from bigint"), "{reasons:?}");
    }
}

/// The copy that rename hints are run on has no casts either.
#[test]
fn a_cast_only_the_target_has_survives_a_rename() {
    let target = TestDb::new();
    let mut conn = target.connect();
    conn.batch(&format!("{CONVERTED} {CASTS}")).expect("load");
    let a = inspect(&mut conn).expect("inspect");
    let (spec, _db) = shadow_spec();
    let renames = [pgmig::Change::RenameEnum { from: pgmig_model::QualName::new("public", "a"), to: "c d".into() }];
    let copied = pgmig::renamed_copy(&a, &renames, &spec).expect("copy");
    let casts: Vec<_> = copied.casts.iter().map(|c| (c.source.as_str(), c.target.as_str())).collect();
    assert_eq!(casts, [("public.\"c d\"", "integer"), ("public.\"c d\"", "public.b")]);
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
