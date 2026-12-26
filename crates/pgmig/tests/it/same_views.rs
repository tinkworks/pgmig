//! Views printed by two servers ([`pgmig::same_views`]). The current state is a model as Postgres
//! prints it, written here by hand, so these tests need no server; the same shapes printed by a real one are
//! compared by the corpus runner on Postgres (`corpus::shard_N`).

use pgmig::{Change, Model, SameViews, Shadow, ShadowSpec, diff, inspect, same_views};
use pgmig_model::{Extension, QualName, ViewColumn};

const TABLES: &str = "CREATE SCHEMA s1; CREATE SCHEMA s2; \
    CREATE TABLE t (id int PRIMARY KEY, s text, price numeric(10,2)); \
    CREATE TABLE u (id bigint PRIMARY KEY, t_id int, s text); \
    CREATE TABLE s1.t (id int); CREATE TABLE s2.t (id int); \
    CREATE FUNCTION s1.g(int) RETURNS int LANGUAGE sql AS 'SELECT $1'; \
    CREATE FUNCTION s2.g(int) RETURNS int LANGUAGE sql AS 'SELECT $1'; \
    CREATE FUNCTION s1.lower(text) RETURNS text LANGUAGE sql AS 'SELECT $1'; \
    CREATE FUNCTION public.upper(text) RETURNS text LANGUAGE sql AS 'SELECT $1'; \
    CREATE TYPE s1.mood AS ENUM ('a', 'b'); \
    CREATE TABLE codes (id int PRIMARY KEY, code varchar(20), m s1.mood);";

fn on_pgmem(sql: &str) -> Model {
    let mut sh = Shadow::pgmem().expect("pgmem");
    sh.load(sql).unwrap_or_else(|e| panic!("{e}\n{sql}"));
    inspect(sh.conn()).expect("inspect")
}

/// `m` with a view's definition and column types as Postgres prints them.
fn printed(mut m: Model, name: &str, definition: &str, types: &[&str]) -> Model {
    let name = QualName::new("public", name);
    let set = |d: &mut String, columns: &mut Vec<ViewColumn>| {
        assert_eq!(columns.len(), types.len(), "{name}");
        *d = definition.to_owned();
        columns.iter_mut().zip(types).for_each(|(c, t)| c.type_name = (*t).to_owned());
    };
    match m.views.get_mut(&name) {
        Some(v) => set(&mut v.definition, &mut v.columns),
        None => {
            let v = m.materialized_views.get_mut(&name).expect("a view of that name");
            set(&mut v.definition, &mut v.columns);
        }
    }
    m
}

fn compared(from: &Model, to: &Model) -> (Vec<Change>, SameViews) {
    let same = same_views(from, to, to, &ShadowSpec::Pgmem).expect("compare");
    (diff(from, &same.to), same)
}

#[test]
fn a_view_two_servers_print_differently_is_the_same() {
    // What the desired state says, how Postgres prints it, and its column types there.
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "SELECT u.id, t.price FROM u JOIN t ON t.id = u.t_id",
            " SELECT u.id,\n    t.price\n   FROM public.u\n     JOIN public.t ON t.id = u.t_id;",
            &["bigint", "numeric(10,2)"],
        ),
        (
            "SELECT t.id FROM t LEFT JOIN u ON u.t_id = t.id AND u.id > 3",
            " SELECT t.id\n   FROM public.t\n     LEFT JOIN public.u ON u.t_id = t.id AND u.id > 3;",
            &["integer"],
        ),
        // Postgres 15 qualifies the columns of a view over one table.
        ("SELECT * FROM t", " SELECT t.id,\n    t.s,\n    t.price\n   FROM public.t;", &["integer", "text", "numeric(10,2)"]),
        (
            "SELECT id FROM t WHERE s = 'it''s (a.b)' AND id IN (1, 2)",
            " SELECT t.id\n   FROM public.t\n  WHERE t.s = 'it''s (a.b)'::text AND (t.id = ANY (ARRAY[1, 2]));",
            &["integer"],
        ),
        ("SELECT s2.g(id) AS x FROM t", " SELECT s2.g(id) AS x\n   FROM public.t;", &["integer"]),
        // One function twice, and the other schema's function of that name nowhere.
        ("SELECT s1.g(s1.g(id)) AS x FROM t", " SELECT s1.g(s1.g(id)) AS x\n   FROM public.t;", &["integer"]),
        // pgmem moves the casts of this list when it reads its own text again.
        (
            "SELECT c.id FROM codes c JOIN t ON t.id = c.id WHERE c.code IN ('a', 'b')",
            " SELECT c.id\n   FROM public.codes c\n     JOIN public.t ON t.id = c.id\n  \
             WHERE c.code::text = ANY (ARRAY['a'::character varying, 'b'::character varying]::text[]);",
            &["integer"],
        ),
        // pgmem records the use of the enum type for the text Postgres prints, not for the file's.
        (
            "SELECT c.id FROM codes c JOIN t ON t.id = c.id WHERE c.m = 'a'",
            " SELECT c.id\n   FROM public.codes c\n     JOIN public.t ON t.id = c.id\n  WHERE c.m = 'a'::s1.mood;",
            &["integer"],
        ),
        (
            "SELECT c.id FROM codes c JOIN t ON t.id = c.id WHERE c.m IN ('a', 'b')",
            " SELECT c.id\n   FROM public.codes c\n     JOIN public.t ON t.id = c.id\n  WHERE c.m = ANY (ARRAY['a'::s1.mood, 'b'::s1.mood]);",
            &["integer"],
        ),
        // Postgres drops a cast to the type the column has.
        (
            "SELECT c.id FROM codes c WHERE c.m::s1.mood IS NOT NULL",
            " SELECT c.id\n   FROM public.codes c\n  WHERE (c.m IS NOT NULL);",
            &["integer"],
        ),
        (
            "WITH x AS (SELECT id FROM t) SELECT x.id FROM x",
            " WITH x AS (\n         SELECT t.id\n           FROM public.t\n        )\n SELECT x.id\n   FROM x;",
            &["integer"],
        ),
        ("SELECT (s || s) COLLATE \"C\" AS x FROM t", " SELECT (s || s) COLLATE \"C\" AS x\n   FROM public.t;", &["text"]),
        ("SELECT price::numeric(12,2) AS p FROM t", " SELECT price::numeric(12,2) AS p\n   FROM public.t;", &["numeric(12,2)"]),
    ];
    for (query, definition, types) in cases {
        for kind in ["VIEW", "MATERIALIZED VIEW"] {
            let to = on_pgmem(&format!("{TABLES} CREATE {kind} v AS {query}"));
            let from = printed(to.clone(), "v", definition, types);
            assert_ne!(diff(&from, &to), [], "{kind} {query}: the servers print it alike");
            let (changes, same) = compared(&from, &to);
            assert_eq!(changes, [], "{kind} {query}: {:?}", same.uncompared);
            assert_eq!(same.uncompared, []);
            assert_eq!(pgmig::fingerprint(&same.to), pgmig::fingerprint(&from), "{query}");
        }
    }
}

/// pgmem gives a view over another view's `numeric(10,2)` column the type `numeric`
/// (tinkworks/pgmem#464), however deep.
#[test]
fn a_view_over_a_view_is_the_same_while_what_it_reads_has_the_same_types() {
    let sql = |price: &str| {
        format!(
            "CREATE TABLE t (id int, price numeric({price})); CREATE VIEW a AS SELECT id, price FROM t; \
             CREATE VIEW b AS SELECT price FROM a; CREATE VIEW c AS SELECT price FROM b;"
        )
    };
    let on_postgres = |price: &str| {
        let ty = format!("numeric({price})");
        let m = printed(on_pgmem(&sql(price)), "b", " SELECT price\n   FROM public.a;", &[&ty]);
        printed(m, "c", " SELECT price\n   FROM public.b;", &[&ty])
    };
    let (changes, _) = compared(&on_postgres("10,2"), &on_pgmem(&sql("10,2")));
    assert_eq!(changes, []);
    // The column's type changes, and pgmem shows it only in the first view.
    let (_, same) = compared(&on_postgres("10,2"), &on_pgmem(&sql("12,2")));
    for v in ["b", "c"] {
        assert_eq!(same.to.views[&QualName::new("public", v)].columns[0].type_name, "numeric", "{v} was taken as the same");
    }
}

#[test]
fn a_real_change_is_still_found() {
    let cases = [
        // The words are the same but for qualifiers and parentheses.
        ("SELECT u.s FROM u JOIN t ON t.id = u.t_id", " SELECT t.s\n   FROM public.u\n     JOIN public.t ON t.id = u.t_id;"),
        ("SELECT id AS x FROM s1.t", " SELECT id AS x\n   FROM s2.t;"),
        ("SELECT s1.g(id) AS x FROM t", " SELECT s2.g(id) AS x\n   FROM public.t;"),
        // Two functions of one name trade places.
        ("SELECT s1.g(s2.g(id)) AS x FROM t", " SELECT s2.g(s1.g(id)) AS x\n   FROM public.t;"),
        ("SELECT s1.g(id) + 2 * s2.g(id) AS x FROM t", " SELECT s2.g(id) + 2 * s1.g(id) AS x\n   FROM public.t;"),
        ("SELECT s1.lower(s) AS x, lower(s) AS y FROM t", " SELECT lower(s) AS x,\n    s1.lower(s) AS y\n   FROM public.t;"),
        // The built-in function, and the user's of that name. (The other way round pgmem prints the desired
        // view exactly as Postgres prints the current one: tinkworks/pgmem#282.)
        ("SELECT lower(s) AS x FROM t", " SELECT s1.lower(s) AS x\n   FROM public.t;"),
        ("SELECT upper(s) AS x FROM t", " SELECT public.upper(s) AS x\n   FROM public.t;"),
        // pgmem prints the first without its parentheses, and then reads it as the second.
        ("SELECT (s || s) COLLATE \"C\" AS x FROM t", " SELECT s || (s COLLATE \"C\") AS x\n   FROM public.t;"),
        // A WITH query and the system relation of that name.
        (
            "WITH tables AS (SELECT 'x'::name AS n) SELECT count(*) AS x FROM tables",
            " WITH tables AS (\n         SELECT 'x'::name AS n\n        )\n SELECT count(*) AS x\n   FROM information_schema.tables;",
        ),
        (
            "WITH pg_class(n) AS (SELECT 'x'::name) SELECT count(*) AS x FROM pg_catalog.pg_class",
            " WITH pg_class(n) AS (\n         SELECT 'x'::name\n        )\n SELECT count(*) AS x\n   FROM pg_class;",
        ),
        // pgmem leaves this cast out too: only its record of what the view uses tells the two apart.
        ("SELECT ROW(id)::s1.t IS NULL AS x FROM t", " SELECT ROW(t.id) IS NULL AS x\n   FROM public.t;"),
        ("SELECT (id + 1) * 2 AS x FROM t", " SELECT id + 1 * 2 AS x\n   FROM public.t;"),
        // pgmem leaves the cast out when it prints this one.
        ("SELECT id AS x FROM t WHERE ROW(id, s) IS NULL", " SELECT id AS x\n   FROM public.t\n  WHERE ROW(id, s)::text IS NULL;"),
        ("SELECT id AS x FROM t WHERE s = 'a b'", " SELECT id AS x\n   FROM public.t\n  WHERE s = 'a  b'::text;"),
        ("SELECT id AS x FROM t WHERE s = '(a)'", " SELECT id AS x\n   FROM public.t\n  WHERE s = 'a'::text;"),
        ("SELECT id AS x FROM t WHERE id > 1", " SELECT id AS x\n   FROM public.t\n  WHERE id > 2;"),
    ];
    for (query, definition) in cases {
        let to = on_pgmem(&format!("{TABLES} CREATE VIEW v AS {query}"));
        let v = &to.views[&QualName::new("public", "v")];
        let types: Vec<&str> = v.columns.iter().map(|c| c.type_name.as_str()).collect();
        // The dependencies of `from` are those of its own text.
        let from = on_pgmem(&format!("{TABLES} CREATE VIEW v AS {definition}"));
        let from = printed(from, "v", definition, &types);
        let from = Model { views: from.views, ..to.clone() }; // the tables are the same
        let (changes, _) = compared(&from, &to);
        assert!(matches!(changes[..], [Change::ReplaceView { .. }] | [Change::DropView(_), Change::CreateView(_)]), "{query}: {changes:?}");
    }
}

/// The text of the view stays the same when a column it reads changes its type, but the view's column
/// is another one: Postgres refuses the change of the column while the view is there.
#[test]
fn a_column_type_that_changes_under_a_view_changes_the_view() {
    let sql = |ty: &str| format!("CREATE TABLE t (id {ty}, n int); CREATE VIEW v AS SELECT id FROM t;");
    let from = printed(on_pgmem(&sql("int")), "v", " SELECT t.id\n   FROM public.t;", &["integer"]);
    let (changes, _) = compared(&from, &on_pgmem(&sql("bigint")));
    assert!(changes.iter().any(|c| matches!(c, Change::DropView(_))), "{changes:?}");
}

#[test]
fn options_of_a_view_printed_differently_are_still_compared() {
    let sql = |with: &str| format!("{TABLES} CREATE VIEW v {with} AS SELECT u.id FROM u JOIN t ON t.id = u.t_id;");
    let definition = " SELECT u.id\n   FROM public.u\n     JOIN public.t ON t.id = u.t_id;";
    let from = printed(on_pgmem(&sql("")), "v", definition, &["bigint"]);
    let (changes, _) = compared(&from, &on_pgmem(&sql("WITH (security_barrier)")));
    assert!(matches!(changes[..], [Change::AlterViewOptions { .. }]), "{changes:?}");
}

/// A view that cannot be made in pgmem stays a change, and the reason is reported; the others are
/// compared all the same.
#[test]
fn a_view_that_cannot_be_compared_is_a_change_and_is_reported() {
    let to = on_pgmem(&format!("{TABLES} CREATE VIEW v AS SELECT s1.g(id) AS x FROM t; CREATE VIEW w AS SELECT s2.g(id) AS x FROM t;"));
    let from = printed(to.clone(), "v", " SELECT s1.g(id) AS x\n   FROM public.t;", &["integer"]);
    let mut from = printed(from, "w", " SELECT s2.g(id) AS x\n   FROM public.t;", &["integer"]);
    let g = from.functions.values_mut().find(|f| f.name.schema == "s1").expect("s1.g");
    g.language = "plperl".into();
    let (changes, same) = compared(&from, &to);
    let views: Vec<_> =
        changes.iter().filter_map(|c| if let Change::ReplaceView { to, .. } = c { Some(to.name.name.as_str()) } else { None }).collect();
    assert_eq!(views, ["v"]);
    assert_eq!(same.uncompared.len(), 1, "{:?}", same.uncompared);
    let message = same.uncompared[0].to_string();
    assert!(message.starts_with("view public.v: planned as changed, but it may be the same"), "{message}");
    assert!(message.contains("plperl"), "{message}");
    assert!(message.contains("use a Postgres shadow of the target's major version (--shadow <url>)"), "{message}");
}

/// What pgmem prints alike for two views is no proof that they are the same, so an unchanged view of
/// that kind stays a change, with the reason; so does a view whose column types depend on one.
#[test]
fn a_view_pgmem_prints_like_another_is_a_change_and_is_reported() {
    let cases = [
        ("SELECT s1.g(s2.g(id)) AS x FROM t", " SELECT s1.g(s2.g(id)) AS x\n   FROM public.t;", "it calls both s1.g and s2.g"),
        (
            "SELECT s1.lower(s) AS x FROM t",
            " SELECT s1.lower(s) AS x\n   FROM public.t;",
            "it calls lower, there are s1.lower and a built-in",
        ),
        // It calls the built-in one, and pgmem's record names the user's.
        (
            "SELECT upper(s) AS x FROM t",
            " SELECT upper(t.s) AS x\n   FROM public.t;",
            "it calls upper, there are public.upper and a built-in",
        ),
        (
            "WITH tables AS (SELECT id AS x FROM t) SELECT x FROM tables",
            " WITH tables AS (\n         SELECT t.id AS x\n           FROM public.t\n        )\n SELECT tables.x\n   FROM tables;",
            "its WITH query tables has the name of a system relation",
        ),
    ];
    for (query, definition, reason) in cases {
        let to = on_pgmem(&format!("{TABLES} CREATE VIEW v AS {query}"));
        let ty = to.views[&QualName::new("public", "v")].columns[0].type_name.clone();
        let from = printed(to.clone(), "v", definition, &[&ty]);
        let (changes, same) = compared(&from, &to);
        assert!(matches!(changes[..], [Change::ReplaceView { .. }]), "{query}: {changes:?}");
        assert!(matches!(&same.uncompared[..], [v] if v.reason.starts_with(reason)), "{query}: {:?}", same.uncompared);
    }
    let sql = "CREATE SCHEMA s1; CREATE TABLE t (id int, s text, price numeric(10,2)); \
               CREATE FUNCTION s1.lower(text) RETURNS text LANGUAGE sql AS 'SELECT $1'; \
               CREATE VIEW a AS SELECT s1.lower(s) AS l, price FROM t; CREATE VIEW b AS SELECT price FROM a;";
    let from = printed(on_pgmem(sql), "a", " SELECT s1.lower(s) AS l,\n    price\n   FROM public.t;", &["text", "numeric(10,2)"]);
    let from = printed(from, "b", " SELECT price\n   FROM public.a;", &["numeric(10,2)"]);
    let (_, same) = compared(&from, &on_pgmem(sql));
    let reasons: Vec<_> = same.uncompared.iter().map(|u| (u.view.name.as_str(), u.reason.as_str())).collect();
    assert!(matches!(reasons[..], [("a", _), ("b", "it reads public.a, which could not be compared")]), "{reasons:?}");
}

/// The views that can be made are compared, wherever those that cannot are among them.
#[test]
fn several_views_that_cannot_be_made_leave_the_others_compared() {
    let views: String = (0..7).map(|i| format!(" CREATE VIEW v{i} AS SELECT {}(id) AS x FROM t;", ["s1.g", "s2.g"][i % 2])).collect();
    let to = on_pgmem(&format!("{TABLES}{views}"));
    let mut from = to.clone();
    for i in 0..7 {
        let f = if i == 2 || i == 5 { "s3.g" } else { ["s1.g", "s2.g"][i % 2] };
        from = printed(from, &format!("v{i}"), &format!(" SELECT {f}(id) AS x\n   FROM public.t;"), &["integer"]);
    }
    let same = same_views(&from, &to, &to, &ShadowSpec::Pgmem).expect("compare");
    let left: Vec<_> = to.views.keys().filter(|n| same.to.views[*n] != from.views[*n]).map(|n| n.name.as_str()).collect();
    assert_eq!(left, ["v2", "v5"]);
    let reported: Vec<_> = same.uncompared.iter().map(|u| u.view.name.as_str()).collect();
    assert_eq!(reported, left);
}

/// The target may have an extension pgmem lacks and the desired state doesn't name.
#[test]
fn an_extension_pgmem_lacks_does_not_leave_the_views_uncompared() {
    let to = on_pgmem(&format!("{TABLES} CREATE VIEW v AS SELECT id FROM t;"));
    let mut from = printed(to.clone(), "v", " SELECT t.id\n   FROM public.t;", &["integer"]);
    let name = "no_such_extension".to_owned();
    from.extensions.insert(name.clone(), Extension { name, schema: "public".into(), version: "1.0".into() });
    let same = same_views(&from, &to, &to, &ShadowSpec::Pgmem).expect("compare");
    assert_eq!(same.uncompared, []);
    assert_eq!(same.to.views, from.views);
}

/// A Postgres shadow is not asked again, whatever the views.
#[test]
fn a_postgres_shadow_is_not_looked_at_again() {
    let to = on_pgmem(&format!("{TABLES} CREATE VIEW v AS SELECT id FROM t;"));
    let from = printed(to.clone(), "v", " SELECT t.id\n   FROM public.t;", &["integer"]);
    let same = same_views(&from, &to, &to, &ShadowSpec::Postgres("host=nowhere".into())).expect("no connection is made");
    assert_eq!(same.to, to);
}
