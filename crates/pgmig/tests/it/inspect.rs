//! `schema inspect` against a new database.

use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::{ShadowSpec, Source};

use crate::sensitive::logged;
use crate::support::{TestDb, postgres_dsn};

#[test]
fn inspect_has_no_changes_to_a_new_database() {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let file = std::env::temp_dir().join(format!("pgmig-inspect-{}-{}.sql", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&file, "CREATE TABLE t (id int);\n").expect("write sql");
    let db = postgres_dsn().map(|_| TestDb::new());
    let spec = db.as_ref().map_or(ShadowSpec::Pgmem, |d| ShadowSpec::Postgres(d.conninfo.clone()));
    // Twice: the second run uses a shadow the first one wiped.
    for _ in 0..2 {
        let plan = pgmig::schema_inspect(&Source::Sql(file.clone()), &spec, &pgmig::Options::default()).expect("inspect");
        assert_eq!(plan.to_sql(), "CREATE TABLE public.t (\n    id integer\n);\n");
    }
    let _ = std::fs::remove_file(&file);
}

#[test]
fn constraints_outside_public_inspect_with_their_tables_schema() {
    use pgmig_model::{ConstraintKind, QualName};

    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA app; \
         CREATE TABLE app.items (id int CONSTRAINT items_pkey PRIMARY KEY, code text CONSTRAINT items_code_key UNIQUE); \
         CREATE TABLE public.lines (item int CONSTRAINT lines_item_fkey REFERENCES app.items DEFERRABLE, qty int CHECK (qty > 0)); \
         COMMENT ON CONSTRAINT items_pkey ON app.items IS 'key';",
    )
    .expect("load");
    let model = pgmig::inspect(&mut conn).expect("inspect");
    let items = &model.tables[&QualName::new("app", "items")];
    let names: Vec<(&str, ConstraintKind)> = items.constraints.iter().map(|c| (c.name.as_str(), c.kind)).collect();
    assert_eq!(names, [("items_code_key", ConstraintKind::Unique), ("items_pkey", ConstraintKind::PrimaryKey)]);
    let pkey = items.constraint("items_pkey").expect("items_pkey");
    assert_eq!(pkey.definition, "PRIMARY KEY (id)");
    assert_eq!(pkey.columns, ["id"]);
    assert_eq!(pkey.comment.as_deref(), Some("key"));

    let lines = &model.tables[&QualName::new("public", "lines")];
    let names: Vec<&str> = lines.constraints.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["lines_item_fkey", "lines_qty_check"]);
    let fk = lines.constraint("lines_item_fkey").expect("fk");
    assert_eq!(fk.definition, "FOREIGN KEY (item) REFERENCES app.items(id) DEFERRABLE");
    assert!(fk.deferrable && !fk.deferred && fk.validated);
    let r = fk.references.as_ref().expect("references");
    assert_eq!(
        (&r.table, &r.columns[..], r.constraint.as_deref()),
        (&QualName::new("app", "items"), &["id".to_owned()][..], Some("items_pkey"))
    );
    assert_eq!(lines.constraint("lines_qty_check").map(|c| c.columns.clone()), Some(vec!["qty".to_owned()]));
}

#[test]
fn indexes_inspect_without_those_constraints_own() {
    use pgmig_model::QualName;

    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA app; \
         CREATE TABLE app.items (id int PRIMARY KEY, code text UNIQUE, n int, note text); \
         CREATE UNIQUE INDEX items_n_idx ON app.items (n); \
         CREATE INDEX items_lower_note_idx ON app.items (lower(note)) WHERE n > 0; \
         COMMENT ON INDEX app.items_n_idx IS 'by n'; \
         CREATE TABLE app.lines (n int REFERENCES app.items (n));",
    )
    .expect("load");
    let model = pgmig::inspect(&mut conn).expect("inspect");
    let items = &model.tables[&QualName::new("app", "items")];
    let names: Vec<&str> = items.indexes.iter().map(|i| i.name.as_str()).collect();
    // The primary key's and the unique constraint's indexes are the constraints'.
    assert_eq!(names, ["items_lower_note_idx", "items_n_idx"]);
    let n = items.index("items_n_idx").expect("items_n_idx");
    assert_eq!(n.definition, "CREATE UNIQUE INDEX items_n_idx ON app.items USING btree (n)");
    assert!(n.unique);
    assert_eq!(n.columns, ["n"]);
    assert_eq!(n.comment.as_deref(), Some("by n"));
    let lower = items.index("items_lower_note_idx").expect("items_lower_note_idx");
    assert_eq!(lower.definition, "CREATE INDEX items_lower_note_idx ON app.items USING btree (lower(note)) WHERE (n > 0)");
    assert!(!lower.unique);
    assert_eq!(lower.columns, ["n", "note"]);
    // A foreign key's referenced index is the unique index, which stays an index.
    let fk = &model.tables[&QualName::new("app", "lines")].constraints[0];
    assert_eq!(fk.references.as_ref().and_then(|r| r.constraint.as_deref()), Some("items_n_idx"));
}

#[test]
fn table_and_column_attributes_inspect() {
    use pgmig_model::{ColumnCompression, ColumnStorage, GeneratedColumn, GeneratedKind, QualName, ReplicaIdentity, StorageMode};

    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE UNLOGGED TABLE public.t ( \
             id int NOT NULL, a int NOT NULL, label text COLLATE \"C\", \
             b int GENERATED ALWAYS AS (a * 2) STORED \
         ) WITH (fillfactor = 70, autovacuum_enabled = false); \
         CREATE UNIQUE INDEX t_a_idx ON public.t (a); \
         ALTER TABLE public.t REPLICA IDENTITY USING INDEX t_a_idx; \
         ALTER TABLE public.t ALTER COLUMN label SET STORAGE EXTERNAL; \
         ALTER TABLE public.t ALTER COLUMN label SET COMPRESSION pglz;",
    )
    .expect("load");
    let model = pgmig::inspect(&mut conn).expect("inspect");
    let t = &model.tables[&QualName::new("public", "t")];
    assert!(t.unlogged);
    assert_eq!(t.reloptions, ["autovacuum_enabled=false", "fillfactor=70"]);
    assert_eq!(t.replica_identity, ReplicaIdentity::Index("t_a_idx".into()));
    let label = t.column("label").expect("label");
    assert_eq!(label.collation, Some(QualName::new("pg_catalog", "C")));
    assert_eq!(label.storage, Some(ColumnStorage { mode: StorageMode::External, type_default: StorageMode::Extended }));
    assert_eq!(label.compression, Some(ColumnCompression::Pglz));
    let b = t.column("b").expect("b");
    assert_eq!(b.generated, Some(GeneratedColumn { expression: "(a * 2)".into(), kind: GeneratedKind::Stored }));
    assert_eq!(b.default, None);
    let id = t.column("id").expect("id");
    assert_eq!((id.storage, id.compression, &id.collation), (None, None, &None));
}

#[test]
fn object_names_has_every_object_of_the_model() {
    use pgmig_model::{Object, QualName};

    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA app; \
         CREATE DOMAIN app.positive AS int CONSTRAINT positive_check CHECK (VALUE > 0); \
         CREATE TABLE app.items (id int CONSTRAINT items_pkey PRIMARY KEY, \"Code\" text CONSTRAINT items_code_key UNIQUE, gone int); \
         ALTER TABLE app.items DROP COLUMN gone; \
         CREATE TABLE lines (item int CONSTRAINT lines_item_fkey REFERENCES app.items, qty int NOT NULL CONSTRAINT lines_qty_check CHECK (qty > 0)) \
             PARTITION BY RANGE (qty); \
         CREATE INDEX lines_item_idx ON lines (item); \
         CREATE TABLE lines_1 PARTITION OF lines FOR VALUES FROM (1) TO (10); \
         CREATE INDEX lines_1_own ON lines_1 (qty);",
    )
    .expect("load");
    let names = pgmig_inspect::object_names(&mut conn).expect("names");
    let objects = pgmig::inspect(&mut conn).expect("inspect").objects();
    let missing: Vec<&Object> = objects.iter().filter(|o| !names.contains(o)).collect();
    assert!(missing.is_empty(), "{missing:?} not in {names:?}");

    let (items, lines) = (QualName::new("app", "items"), QualName::new("public", "lines"));
    let some = [
        Object::Schema("app".into()),
        Object::Table(lines.clone()),
        Object::Column(items.clone(), "Code".into()),
        Object::Key(items.clone(), "items_pkey".into()),
        Object::Key(items.clone(), "items_code_key".into()),
        Object::ForeignKey(lines.clone(), "lines_item_fkey".into()),
        Object::Check(lines.clone(), "lines_qty_check".into()),
        Object::Check(QualName::new("app", "positive"), "positive_check".into()),
        Object::Index(lines, "lines_item_idx".into()),
        Object::Index(QualName::new("public", "lines_1"), "lines_1_own".into()),
    ];
    for object in &some {
        assert!(objects.contains(object), "{object:?} not in {objects:?}");
    }
    assert!(!names.iter().any(|o| matches!(o, Object::Column(t, c) if *t == items && c != "id" && c != "Code")), "{names:?}");
}

/// Inspection does not ask for the details of views, routines, domains, composite types and expression indexes
/// where there are none, nor which schemas hold only a migration history when each holds something.
#[test]
fn details_of_what_a_database_lacks_are_not_queried() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch("CREATE SCHEMA app; CREATE TABLE app.t (id int PRIMARY KEY, n int DEFAULT 1)").expect("load");
    let details = [
        "FROM pg_rewrite",
        "c.relkind IN ('v', 'm')",
        "p.proallargtypes",
        "FROM pg_attrdef",
        "co.contypid",
        "WHERE c.relkind = 'c'",
        "JOIN pg_index x ON x.indexrelid = d.objid",
        "SELECT DISTINCT n.nspname FROM pg_class",
    ];
    let (_, log) = logged(|| pgmig::inspect(&mut conn).expect("inspect"));
    assert!(log.contains("FROM pg_constraint"), "the capture works: {log}");
    let asked: Vec<_> = details.iter().filter(|d| log.contains(**d)).collect();
    assert!(asked.is_empty(), "queried for nothing: {asked:?}");

    conn.batch(
        "CREATE FUNCTION app.f(a int) RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE VIEW app.v AS SELECT id FROM app.t; \
         CREATE DOMAIN app.d AS int CHECK (VALUE > 0); CREATE TYPE app.c AS (a int); CREATE INDEX ON app.t ((n + 1)); CREATE SCHEMA bare;",
    )
    .expect("load");
    let (_, log) = logged(|| pgmig::inspect(&mut conn).expect("inspect"));
    let missing: Vec<_> = details.iter().filter(|d| !log.contains(**d)).collect();
    assert!(missing.is_empty(), "not queried: {missing:?}");
}
