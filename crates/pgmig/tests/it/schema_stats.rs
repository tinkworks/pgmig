//! `schema stats`: object counts, and the sizes a database reports for its tables and indexes.

use pgmig::{Filter, Options, SchemaStats, Source, schema_stats};

use crate::support::{TestDb, shadow_spec};

const SCHEMA: &str = "CREATE SCHEMA app; \
    CREATE TYPE app.status AS ENUM ('new', 'done'); \
    CREATE TABLE app.users (id bigint PRIMARY KEY, email text NOT NULL UNIQUE); \
    CREATE TABLE app.\"od\"\"d\" (id int, user_id bigint REFERENCES app.users, status app.status); \
    CREATE INDEX odd_user ON app.\"od\"\"d\" (user_id); \
    CREATE TABLE app.events (id bigint, at date, PRIMARY KEY (id, at)) PARTITION BY RANGE (at); \
    CREATE TABLE app.events_2026 PARTITION OF app.events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01'); \
    CREATE VIEW app.emails AS SELECT email FROM app.users; \
    CREATE MATERIALIZED VIEW app.ids AS SELECT id FROM app.users; \
    CREATE INDEX ids_id ON app.ids (id); \
    CREATE TABLE public.other (id int PRIMARY KEY);";

const COUNTS: &str = r#"# TYPE pgmig_schema_objects gauge
# HELP pgmig_schema_objects Objects of the schema, by kind.
pgmig_schema_objects{kind="schema"} 2
pgmig_schema_objects{kind="extension"} 0
pgmig_schema_objects{kind="table"} 5
pgmig_schema_objects{kind="column"} 8
pgmig_schema_objects{kind="constraint"} 5
pgmig_schema_objects{kind="index"} 7
pgmig_schema_objects{kind="view"} 1
pgmig_schema_objects{kind="materialized_view"} 1
pgmig_schema_objects{kind="sequence"} 0
pgmig_schema_objects{kind="enum"} 1
pgmig_schema_objects{kind="domain"} 0
pgmig_schema_objects{kind="composite"} 0
pgmig_schema_objects{kind="function"} 0
pgmig_schema_objects{kind="procedure"} 0
"#;

const SIZES: &str = r#"# TYPE pgmig_table_size_bytes gauge
# UNIT pgmig_table_size_bytes bytes
# HELP pgmig_table_size_bytes Disk space of a table or materialized view with its TOAST table, without its indexes.
pgmig_table_size_bytes{schema="app",table="events_2026"} <N>
pgmig_table_size_bytes{schema="app",table="ids"} <N>
pgmig_table_size_bytes{schema="app",table="od\"d"} <N>
pgmig_table_size_bytes{schema="app",table="users"} <N>
pgmig_table_size_bytes{schema="public",table="other"} <N>
# TYPE pgmig_index_size_bytes gauge
# UNIT pgmig_index_size_bytes bytes
# HELP pgmig_index_size_bytes Disk space of an index.
pgmig_index_size_bytes{schema="app",table="events_2026",index="events_2026_pkey"} <N>
pgmig_index_size_bytes{schema="app",table="ids",index="ids_id"} <N>
pgmig_index_size_bytes{schema="app",table="od\"d",index="odd_user"} <N>
pgmig_index_size_bytes{schema="app",table="users",index="users_email_key"} <N>
pgmig_index_size_bytes{schema="app",table="users",index="users_pkey"} <N>
pgmig_index_size_bytes{schema="public",table="other",index="other_pkey"} <N>
"#;

/// `text` with the bytes of each size, which are the server's, as `<N>`.
fn without_bytes(text: &str) -> String {
    let line = |l: &str| match l.rsplit_once(' ') {
        Some((sample, _)) if sample.starts_with("pgmig_") && sample.contains("_size_bytes{") => format!("{sample} <N>\n"),
        _ => format!("{l}\n"),
    };
    text.lines().map(line).collect()
}

fn database() -> TestDb {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(SCHEMA).expect("load");
    conn.batch("INSERT INTO app.users SELECT g, 'user' || g FROM generate_series(1, 500) g").expect("rows");
    db
}

fn stats(source: &Source, opts: &Options) -> SchemaStats {
    let (spec, _keep) = shadow_spec();
    schema_stats(source, &spec, opts).expect("stats")
}

#[test]
fn openmetrics_of_a_database() {
    let db = database();
    let stats = stats(&Source::Database(db.conninfo.clone()), &Options::default());
    assert_eq!(without_bytes(&stats.to_openmetrics()), format!("{COUNTS}{SIZES}# EOF\n"));

    // The sizes are the server's own.
    let sizes = stats.sizes.expect("a database has sizes");
    let mut conn = db.connect();
    let mut ask = |sql: String| conn.query(&sql).expect("size")[0][0].clone().expect("not null").parse::<u64>().expect("bytes");
    for t in &sizes.tables {
        assert_eq!(t.bytes, ask(format!("SELECT pg_table_size('{}'::regclass)", t.table)), "{}", t.table);
    }
    for i in &sizes.indexes {
        let schema = &i.table.schema;
        assert_eq!(i.bytes, ask(format!("SELECT pg_relation_size('{schema}.{}'::regclass)", i.index)), "{}", i.index);
    }
    let users = sizes.tables.iter().find(|t| t.table.name == "users").expect("users");
    let empty = sizes.tables.iter().find(|t| t.table.name == "other").expect("other");
    assert!(users.bytes > empty.bytes, "{users:?} {empty:?}");
}

#[test]
fn sql_has_counts_and_no_sizes() {
    let file = std::env::temp_dir().join(format!("pgmig-stats-{}.sql", std::process::id()));
    std::fs::write(&file, SCHEMA).expect("write");
    let stats = stats(&Source::Sql(file.clone()), &Options::default());
    std::fs::remove_file(&file).expect("remove");
    assert_eq!(stats.to_openmetrics(), format!("{COUNTS}# EOF\n"));
}

#[test]
fn only_managed_objects_are_measured() {
    let db = database();
    let source = Source::Database(db.conninfo.clone());
    let filter = Filter::parse(&[] as &[&str], &["app.users", "app.events*", "app.ids"]).expect("filter");
    let options = Options { filter, schema: Some("app".into()), ..Options::default() };
    let stats = stats(&source, &options);
    let sizes = stats.sizes.expect("sizes");
    assert_eq!(sizes.tables.iter().map(|t| t.table.name.as_str()).collect::<Vec<_>>(), ["od\"d"]);
    assert_eq!(sizes.indexes.iter().map(|i| i.index.as_str()).collect::<Vec<_>>(), ["odd_user"]);
    let tables = stats.objects.iter().find(|o| o.kind == "table").expect("tables");
    assert_eq!(tables.count, 1);
}
