//! `schema diagram`: Mermaid and Graphviz text of the tables and foreign keys.

use pgmig::{DiagramSyntax, Filter, Options, Source, schema_diagram};

use crate::support::shadow_spec;

fn diagram(name: &str, sql: &str, opts: &Options, syntax: DiagramSyntax) -> String {
    let file = std::env::temp_dir().join(format!("pgmig-diagram-{name}-{}.sql", std::process::id()));
    std::fs::write(&file, sql).expect("write");
    let (spec, _keep) = shadow_spec();
    let out = schema_diagram(&Source::Sql(file.clone()), &spec, opts, syntax);
    std::fs::remove_file(&file).expect("remove");
    out.expect("diagram")
}

const SCHEMA: &str = r#"
CREATE SCHEMA app;
CREATE TYPE app.status AS ENUM ('draft', 'live');
CREATE TABLE app.users (
    id bigint PRIMARY KEY,
    email varchar(320) NOT NULL UNIQUE,
    "display name" text
);
CREATE TABLE app.profiles (user_id bigint PRIMARY KEY REFERENCES app.users, pk text, score numeric(10, 2));
CREATE TABLE app.posts (
    id bigint PRIMARY KEY,
    author_id bigint NOT NULL REFERENCES app.users,
    editor_id bigint REFERENCES app.users,
    parent_id bigint REFERENCES app.posts,
    status app.status,
    tags text[]
);
CREATE TABLE app.events (
    post_id bigint NOT NULL REFERENCES app.posts,
    at date NOT NULL,
    PRIMARY KEY (post_id, at)
) PARTITION BY RANGE (at);
CREATE TABLE app.events_2026 PARTITION OF app.events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
CREATE TABLE public."a<b" ("50%" int);
"#;

#[test]
fn mermaid() {
    let expected = r#"erDiagram
    "app.events" {
        bigint post_id PK, FK
        date at PK
    }
    "app.posts" {
        bigint id PK
        bigint author_id FK
        bigint editor_id FK
        bigint parent_id FK
        app_status status
        text[] tags
    }
    "app.profiles" {
        bigint user_id PK, FK
        text _pk "pk"
        numeric(10_2) score
    }
    "app.users" {
        bigint id PK
        character_varying(320) email UK
        text display_name "display name"
    }
    "public.a<b" {
        integer _50_ "50_"
    }
    "app.posts" ||--o{ "app.events" : "post_id"
    "app.users" ||--o{ "app.posts" : "author_id"
    "app.users" |o--o{ "app.posts" : "editor_id"
    "app.posts" |o--o{ "app.posts" : "parent_id"
    "app.users" ||--o| "app.profiles" : "user_id"
"#;
    assert_eq!(diagram("mermaid", SCHEMA, &Options::default(), DiagramSyntax::Mermaid), expected);
}

#[test]
fn graphviz() {
    let expected = r#"digraph schema {
    rankdir=LR;
    node [shape=plain];
    edge [dir=both];
    t0 [label=<<table border="0" cellborder="1" cellspacing="0">
        <tr><td colspan="3"><b>app.events</b></td></tr>
        <tr><td align="left">post_id</td><td align="left">bigint</td><td align="left">PK, FK</td></tr>
        <tr><td align="left">at</td><td align="left">date</td><td align="left">PK</td></tr>
    </table>>];
    t1 [label=<<table border="0" cellborder="1" cellspacing="0">
        <tr><td colspan="3"><b>app.posts</b></td></tr>
        <tr><td align="left">id</td><td align="left">bigint</td><td align="left">PK</td></tr>
        <tr><td align="left">author_id</td><td align="left">bigint</td><td align="left">FK</td></tr>
        <tr><td align="left">editor_id</td><td align="left">bigint</td><td align="left">FK</td></tr>
        <tr><td align="left">parent_id</td><td align="left">bigint</td><td align="left">FK</td></tr>
        <tr><td align="left">status</td><td align="left">app.status</td><td align="left"></td></tr>
        <tr><td align="left">tags</td><td align="left">text[]</td><td align="left"></td></tr>
    </table>>];
    t2 [label=<<table border="0" cellborder="1" cellspacing="0">
        <tr><td colspan="3"><b>app.profiles</b></td></tr>
        <tr><td align="left">user_id</td><td align="left">bigint</td><td align="left">PK, FK</td></tr>
        <tr><td align="left">pk</td><td align="left">text</td><td align="left"></td></tr>
        <tr><td align="left">score</td><td align="left">numeric(10,2)</td><td align="left"></td></tr>
    </table>>];
    t3 [label=<<table border="0" cellborder="1" cellspacing="0">
        <tr><td colspan="3"><b>app.users</b></td></tr>
        <tr><td align="left">id</td><td align="left">bigint</td><td align="left">PK</td></tr>
        <tr><td align="left">email</td><td align="left">character varying(320)</td><td align="left">UK</td></tr>
        <tr><td align="left">display name</td><td align="left">text</td><td align="left"></td></tr>
    </table>>];
    t4 [label=<<table border="0" cellborder="1" cellspacing="0">
        <tr><td colspan="3"><b>public.a&lt;b</b></td></tr>
        <tr><td align="left">50%</td><td align="left">integer</td><td align="left"></td></tr>
    </table>>];
    t0 -> t1 [arrowtail=crowodot, arrowhead=teetee, label=<post_id>];
    t1 -> t3 [arrowtail=crowodot, arrowhead=teetee, label=<author_id>];
    t1 -> t3 [arrowtail=crowodot, arrowhead=teeodot, label=<editor_id>];
    t1 -> t1 [arrowtail=crowodot, arrowhead=teeodot, label=<parent_id>];
    t2 -> t3 [arrowtail=teeodot, arrowhead=teetee, label=<user_id>];
}
"#;
    assert_eq!(diagram("graphviz", SCHEMA, &Options::default(), DiagramSyntax::Graphviz), expected);
}

/// The excluded table is still where the foreign key points, and schema mode leaves out the schema.
#[test]
fn an_unmanaged_table_has_no_columns() {
    let sql = "CREATE SCHEMA app; CREATE TABLE app.a (id int PRIMARY KEY); CREATE TABLE public.p (id int PRIMARY KEY); \
               CREATE TABLE app.b (a int NOT NULL REFERENCES app.a, p int NOT NULL REFERENCES public.p);";
    let filter = Filter::parse(&[] as &[&str], &["app.a"]).expect("filter");
    let options = Options { filter, schema: Some("app".into()), ..Options::default() };
    let expected = r#"erDiagram
    "a"
    "b" {
        integer a FK
        integer p FK
    }
    "public.p"
    "a" ||--o{ "b" : "a"
    "public.p" ||--o{ "b" : "p"
"#;
    assert_eq!(diagram("unmanaged", sql, &options, DiagramSyntax::Mermaid), expected);
}

/// The line ends of a foreign key follow from the keys and `NOT NULL`s of its columns.
#[test]
fn cardinality() {
    let sql = "CREATE TABLE p (a int, b int, PRIMARY KEY (a, b)); CREATE TABLE q (id int PRIMARY KEY); \
        CREATE TABLE whole (a int NOT NULL, b int NOT NULL, UNIQUE (a, b), FOREIGN KEY (a, b) REFERENCES p); \
        CREATE TABLE part (a int NOT NULL UNIQUE, b int, FOREIGN KEY (a, b) REFERENCES p); \
        CREATE TABLE wider (a int NOT NULL, b int NOT NULL, c int, UNIQUE (a, b, c), FOREIGN KEY (a, b) REFERENCES p); \
        CREATE TABLE ix (q int NOT NULL REFERENCES q); CREATE UNIQUE INDEX ON ix (q); \
        CREATE TABLE ix_some (q int NOT NULL REFERENCES q); CREATE UNIQUE INDEX ON ix_some (q) WHERE q > 5; \
        CREATE TABLE ix_expr (q int NOT NULL REFERENCES q); CREATE UNIQUE INDEX ON ix_expr ((nullif(q, 1)));";
    let out = diagram("cardinality", sql, &Options::default(), DiagramSyntax::Mermaid);
    let links: Vec<&str> = out.lines().filter(|l| l.contains("--")).map(str::trim).collect();
    assert_eq!(
        links,
        [
            r#""public.q" ||--o| "public.ix" : "q""#,
            r#""public.q" ||--o{ "public.ix_expr" : "q""#,
            r#""public.q" ||--o{ "public.ix_some" : "q""#,
            r#""public.p" |o--o| "public.part" : "a, b""#,
            r#""public.p" ||--o| "public.whole" : "a, b""#,
            r#""public.p" ||--o{ "public.wider" : "a, b""#,
        ]
    );
}

/// A partition's own foreign key, and one that references a partition, are drawn at the partitioned table.
#[test]
fn partitions_are_their_parent() {
    let sql = "CREATE TABLE t (id int PRIMARY KEY) PARTITION BY RANGE (id); \
        CREATE TABLE u (id int PRIMARY KEY); \
        CREATE TABLE t1 PARTITION OF t FOR VALUES FROM (1) TO (10); \
        ALTER TABLE t1 ADD FOREIGN KEY (id) REFERENCES u; \
        CREATE TABLE v (t1_id int NOT NULL REFERENCES t1);";
    let expected = r#"erDiagram
    "public.t" {
        integer id PK
    }
    "public.u" {
        integer id PK
    }
    "public.v" {
        integer t1_id FK
    }
    "public.u" |o--o{ "public.t" : "id"
    "public.t" ||--o{ "public.v" : "t1_id"
"#;
    assert_eq!(diagram("partitions", sql, &Options::default(), DiagramSyntax::Mermaid), expected);
}
