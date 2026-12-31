//! Declarative partitioning: what a partition's model holds, refusals, and `schema clean`.

use pgmig::{
    Current, Filter, Model, Options, Source, apply, diff, filter_model, inspect, migrate_baseline, migrate_checkpoint, plan,
    schema_inspect, schema_plan_clean, verify_plan,
};
use pgmig_model::{ConstraintKind, PartitionOf, QualName};

use crate::locks::major;
use crate::support::{TestDb, new_database, shadow, shadow_spec, without_not_null_names};

fn q(name: &str) -> QualName {
    QualName::new("public", name)
}

fn model(sql: &str) -> Model {
    let db = TestDb::new();
    db.connect().batch(sql).expect("load");
    inspect(&mut db.connect()).expect("inspect")
}

const PARENT: &str = "
    CREATE TABLE t (id int NOT NULL, v text DEFAULT 'x', CONSTRAINT t_pkey PRIMARY KEY (id), CONSTRAINT t_v_check CHECK (v <> ''))
        PARTITION BY RANGE (id);
    CREATE INDEX t_v_idx ON t (v);
";

#[test]
fn a_partition_holds_only_what_is_its_own_however_it_was_made() {
    let m = model(&format!(
        "{PARENT}
         CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100);
         -- Attached: its columns, key, check and index were its own before.
         CREATE TABLE t_2 (id int NOT NULL, v text DEFAULT 'x', CONSTRAINT t_2_pkey PRIMARY KEY (id), CONSTRAINT t_v_check CHECK (v <> ''));
         CREATE INDEX t_2_v_idx ON t_2 (v);
         ALTER TABLE t ATTACH PARTITION t_2 FOR VALUES FROM (100) TO (200);
         -- What is the partition's own: a check, an index, a column comment.
         CREATE TABLE t_3 PARTITION OF t (CONSTRAINT t_3_small CHECK (id < 300)) FOR VALUES FROM (200) TO (300);
         CREATE INDEX t_3_id_v_idx ON t_3 (id, v);
         COMMENT ON COLUMN t_3.v IS 'mine';
         CREATE TABLE t_other PARTITION OF t DEFAULT;"
    ));
    let t = &m.tables[&q("t")];
    assert_eq!(t.partition_key.as_deref(), Some("RANGE (id)"));
    assert_eq!(t.partition_of, None);
    assert_eq!(t.columns.len(), 2);
    for name in ["t_1", "t_2", "t_other"] {
        let p = &m.tables[&q(name)];
        assert!(p.columns.is_empty(), "{name}: {:?}", p.columns);
        assert!(p.constraints.is_empty(), "{name}: {:?}", p.constraints);
        assert!(p.indexes.is_empty(), "{name}: {:?}", p.indexes);
        assert_eq!(p.partition_key, None);
    }
    assert_eq!(m.tables[&q("t_1")].partition_of, Some(PartitionOf { parent: q("t"), bound: "FOR VALUES FROM (1) TO (100)".into() }));
    assert_eq!(m.tables[&q("t_other")].partition_of.as_ref().map(|p| p.bound.as_str()), Some("DEFAULT"));
    let own = &m.tables[&q("t_3")];
    assert_eq!(own.columns.iter().map(|c| (c.name.as_str(), c.comment.as_deref())).collect::<Vec<_>>(), [("v", Some("mine"))]);
    assert_eq!(own.constraints.iter().map(|c| (c.name.as_str(), c.kind)).collect::<Vec<_>>(), [("t_3_small", ConstraintKind::Check)]);
    assert_eq!(own.indexes.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["t_3_id_v_idx"]);
    // The partition's columns as the database has them: the parent's, with its own in place.
    let columns = m.table_columns(&q("t_3")).expect("columns");
    assert_eq!(
        columns.iter().map(|c| (c.name.as_str(), c.not_null, c.comment.as_deref())).collect::<Vec<_>>(),
        [("id", true, None), ("v", false, Some("mine"))]
    );

    // The JSON carries the new fields only where they are set, and reads back.
    let json = serde_json::to_string(&m).expect("serialize");
    assert_eq!(serde_json::from_str::<Model>(&json).expect("deserialize"), m);
    let plain = serde_json::to_string(&model("CREATE TABLE plain (id int);")).expect("serialize");
    assert!(!plain.contains("partition"), "{plain}");
}

#[test]
fn a_partition_of_a_partition_holds_only_its_own_too() {
    let m = model(&format!(
        "{PARENT}
         CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100) PARTITION BY RANGE (id);
         CREATE TABLE t_1_a PARTITION OF t_1 FOR VALUES FROM (1) TO (50);"
    ));
    let sub = &m.tables[&q("t_1")];
    assert_eq!(sub.partition_key.as_deref(), Some("RANGE (id)"));
    for name in ["t_1", "t_1_a"] {
        let p = &m.tables[&q(name)];
        assert!(p.columns.is_empty() && p.constraints.is_empty() && p.indexes.is_empty(), "{name}: {p:?}");
    }
    assert_eq!(m.partition_ancestors(&q("t_1_a")).iter().map(|t| t.name.name.as_str()).collect::<Vec<_>>(), ["t_1", "t"]);
}

#[test]
fn a_new_partition_key_is_refused_naming_the_table() {
    let from = model("CREATE TABLE t (id int, k text) PARTITION BY RANGE (id);");
    let (mut sh, _db) = shadow();
    sh.load("CREATE TABLE t (id int, k text) PARTITION BY LIST (k);").expect("load");
    let to = inspect(sh.conn()).expect("inspect");
    let err = plan(&diff(&from, &to)).expect_err("refused");
    let pgmig_plan::Error::Unsupported(messages) = &err else { panic!("{err:?}") };
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].starts_with("table public.t: the partitioning cannot change from PARTITION BY RANGE (id) to PARTITION BY LIST (k)"),
        "{messages:?}"
    );
    // A table that becomes partitioned, or stops being, is refused the same way.
    let plain = model("CREATE TABLE t (id int, k text);");
    assert!(plan(&diff(&plain, &from)).is_err());
    assert!(plan(&diff(&from, &plain)).is_err());
}

#[test]
fn clean_drops_partitions_before_their_parents() {
    let db = TestDb::new();
    db.connect()
        .batch(&format!(
            "{PARENT}
             CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100) PARTITION BY RANGE (id);
             CREATE TABLE t_1_a PARTITION OF t_1 FOR VALUES FROM (1) TO (50);
             CREATE TABLE t_2 PARTITION OF t DEFAULT;"
        ))
        .expect("load");
    let c = schema_plan_clean(&db.conninfo, &Options::default()).expect("plan clean");
    assert_eq!(c.plan.statements, ["DROP TABLE public.t_1_a", "DROP TABLE public.t_1", "DROP TABLE public.t_2", "DROP TABLE public.t"]);
    apply(&db.conninfo, &c.plan).expect("apply");
    assert_eq!(Options::default().managed(&inspect(&mut db.connect()).expect("inspect")), new_database());
}

/// The catalog marks what a partition has from its parent, so an index or unique
/// constraint of the partition's own stays in its model even when it is defined like its
/// parent's.
#[test]
fn a_partitions_own_index_and_key_defined_like_its_parents_stay_its_own() {
    let base = "
        CREATE TABLE t (id int NOT NULL, v text, CONSTRAINT t_id_key UNIQUE (id)) PARTITION BY RANGE (id);
        CREATE INDEX t_v_idx ON t (v);
        CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100);";
    let own = format!(
        "{base}
         CREATE INDEX t_1_dup ON t_1 (v);
         ALTER TABLE t_1 ADD CONSTRAINT t_1_own UNIQUE (id);"
    );
    let m = model(&own);
    let t_1 = &m.tables[&q("t_1")];
    let indexes: Vec<&str> = t_1.indexes.iter().map(|i| i.name.as_str()).collect();
    let constraints: Vec<&str> = t_1.constraints.iter().map(|c| c.name.as_str()).collect();
    let changes = diff(&model(base), &m);
    let mut statements = plan(&changes).expect("plan").statements;
    statements.sort();
    assert_eq!(indexes, ["t_1_dup"]);
    assert_eq!(constraints, ["t_1_own"]);
    assert_eq!(
        statements,
        ["ALTER TABLE public.t_1 ADD CONSTRAINT t_1_own UNIQUE (id)", "CREATE INDEX t_1_dup ON public.t_1 USING btree (v)"]
    );
}

#[test]
fn attaching_a_table_with_two_indexes_for_one_parent_index_is_refused_naming_them() {
    let parent = "CREATE TABLE t (id int NOT NULL, v text) PARTITION BY RANGE (id); CREATE INDEX t_v_idx ON t (v);";
    let from = model(&format!(
        "{parent} CREATE TABLE t_2 (id int NOT NULL, v text); CREATE INDEX t_2_a ON t_2 (v); CREATE INDEX t_2_b ON t_2 (v);"
    ));
    let (mut sh, _db) = shadow();
    sh.load(&format!("{parent} CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (1) TO (10);")).expect("load");
    let to = inspect(sh.conn()).expect("inspect");
    let err = plan(&diff(&from, &to)).expect_err("refused");
    let pgmig_plan::Error::Unsupported(messages) = &err else { panic!("{err:?}") };
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].starts_with("table public.t_2: it has more than one index defined like t_v_idx of public.t (t_2_a, t_2_b)"),
        "{messages:?}"
    );
    // One matching index is adopted: the attach is planned, and nothing is left to change after it.
    let one = model(&format!("{parent} CREATE TABLE t_2 (id int NOT NULL, v text); CREATE INDEX t_2_a ON t_2 (v);"));
    let statements = plan(&diff(&one, &to)).expect("plan").statements;
    assert_eq!(statements, ["ALTER TABLE public.t ATTACH PARTITION public.t_2 FOR VALUES FROM (1) TO (10)"]);
}

/// A partition detached from a parent with a key and an index keeps its rows, and its copies of
/// them, which the plan renames to the names the desired state gives them.
#[test]
fn a_partition_detached_from_a_keyed_parent_keeps_its_rows_and_takes_the_desired_names() {
    let db = TestDb::new();
    db.connect()
        .batch(&format!(
            "{PARENT}
             CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100);
             CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);
             INSERT INTO t (id, v) VALUES (1, 'a'), (150, 'b'), (160, 'c');"
        ))
        .expect("load");
    let from = inspect(&mut db.connect()).expect("inspect");
    // The model has the names of the partition's copies, which Postgres chose.
    let copies = &from.tables[&q("t_2")].inherited;
    assert_eq!(copies.constraints.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["t_2_pkey"]);
    assert_eq!(copies.indexes.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["t_2_v_idx"]);

    let (mut sh, _db) = shadow();
    sh.load(&format!(
        "{PARENT}
         CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100);
         CREATE TABLE t_2 (id int NOT NULL, v text DEFAULT 'x', CONSTRAINT t_2_id PRIMARY KEY (id), CONSTRAINT t_v_check CHECK (v <> ''));
         CREATE INDEX t_2_by_v ON t_2 (v);"
    ))
    .expect("load");
    let to = inspect(sh.conn()).expect("inspect");
    let p = plan(&diff(&from, &to)).expect("plan");
    assert_eq!(
        without_not_null_names(&p.statements),
        [
            "ALTER TABLE public.t DETACH PARTITION public.t_2",
            "ALTER TABLE public.t_2 RENAME CONSTRAINT t_2_pkey TO t_2_id",
            "ALTER INDEX public.t_2_v_idx RENAME TO t_2_by_v",
        ]
    );
    apply(&db.conninfo, &p).expect("apply");
    let now = inspect(&mut db.connect()).expect("inspect");
    assert!(diff(&now, &to).is_empty(), "{:?}", diff(&now, &to));
    let rows = |sql: &str| -> Vec<Vec<Option<String>>> { db.connect().query(sql).expect("query") };
    assert_eq!(
        rows("SELECT id::text, v FROM t_2 ORDER BY id"),
        [[Some("150".into()), Some("b".into())], [Some("160".into()), Some("c".into())]]
    );
    assert_eq!(rows("SELECT count(*)::text FROM t"), [[Some("1".into())]]);
}

/// A plain partition (its parent has no key or index) is detached and attached as before: a
/// re-bound partition is detached and attached again, a detached one is left standing alone.
#[test]
fn a_partition_of_a_parent_without_keys_is_detached_and_attached_as_before() {
    let base = "CREATE TABLE t (id int NOT NULL, v text) PARTITION BY RANGE (id);";
    let from = model(&format!(
        "{base}
         CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100);
         CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);"
    ));
    let (mut sh, _db) = shadow();
    sh.load(&format!(
        "{base}
         CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (50);
         CREATE TABLE t_2 (id int NOT NULL, v text);"
    ))
    .expect("load");
    let to = inspect(sh.conn()).expect("inspect");
    assert_eq!(
        without_not_null_names(&plan(&diff(&from, &to)).expect("plan").statements),
        [
            "ALTER TABLE public.t DETACH PARTITION public.t_2",
            "ALTER TABLE public.t DETACH PARTITION public.t_1",
            "ALTER TABLE public.t ATTACH PARTITION public.t_1 FOR VALUES FROM (1) TO (50)",
        ]
    );
}

/// A column excluded from a partitioned table is excluded from its partitions too, with the
/// partitions' copies of the parent's indexes over it: a partition is detached with the copies
/// that are left, and keeps the others unmanaged.
#[test]
fn a_partition_is_detached_without_its_copies_over_an_excluded_column() {
    let parent = "
        CREATE TABLE t (id int NOT NULL, legacy text) PARTITION BY RANGE (id);
        CREATE INDEX t_id_idx ON t (id);
        CREATE INDEX t_legacy_idx ON t (legacy);
        CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100);";
    let db = TestDb::new();
    db.connect().batch(&format!("{parent} CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);")).expect("load");
    let (mut sh, _db) = shadow();
    sh.load(&format!(
        "{parent}
         CREATE TABLE t_2 (id int NOT NULL, legacy text);
         CREATE INDEX t_2_by_id ON t_2 (id);"
    ))
    .expect("load");
    let filter = Filter::parse::<&str, _>(&[], &["public.*.legacy"]).expect("filter");
    let from = filter_model(&inspect(&mut db.connect()).expect("inspect"), &filter);
    let to = filter_model(&inspect(sh.conn()).expect("inspect"), &filter);
    let copies = &from.tables[&q("t_2")].inherited.indexes;
    assert_eq!(copies.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["t_2_id_idx"]);
    let p = plan(&diff(&from, &to)).expect("plan");
    assert_eq!(
        without_not_null_names(&p.statements),
        ["ALTER TABLE public.t DETACH PARTITION public.t_2", "ALTER INDEX public.t_2_id_idx RENAME TO t_2_by_id"]
    );
    apply(&db.conninfo, &p).expect("apply");
    let now = filter_model(&inspect(&mut db.connect()).expect("inspect"), &filter);
    assert!(diff(&now, &to).is_empty(), "{:?}", diff(&now, &to));
}

/// A column excluded only under a partition's own name is not excluded under its parent's, so
/// the parent keeps its index over it and the partition keeps the copy mirroring it: a detach
/// counts the copies against the parent's and must not refuse. The partition's own exclusion
/// still applies to the detached table, which loses the column and its copy.
#[test]
fn a_partition_detaches_when_only_its_own_name_excludes_a_parent_index_column() {
    let parent = "
        CREATE TABLE t (id int NOT NULL, legacy text) PARTITION BY RANGE (id);
        CREATE INDEX t_id_idx ON t (id);
        CREATE INDEX t_legacy_idx ON t (legacy);
        CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100);";
    let db = TestDb::new();
    db.connect().batch(&format!("{parent} CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);")).expect("load");
    let (mut sh, _db) = shadow();
    sh.load(&format!(
        "{parent}
         CREATE TABLE t_2 (id int NOT NULL, legacy text);
         CREATE INDEX t_2_by_id ON t_2 (id);"
    ))
    .expect("load");
    let filter = Filter::parse::<&str, _>(&[], &["public.t_2.legacy"]).expect("filter");
    let from = filter_model(&inspect(&mut db.connect()).expect("inspect"), &filter);
    let to = filter_model(&inspect(sh.conn()).expect("inspect"), &filter);
    let mut copies: Vec<&str> = from.tables[&q("t_2")].inherited.indexes.iter().map(|i| i.name.as_str()).collect();
    copies.sort();
    assert_eq!(copies, ["t_2_id_idx", "t_2_legacy_idx"]);
    assert_eq!(from.tables[&q("t")].indexes.len(), 2, "the parent keeps both indexes");
    let p = plan(&diff(&from, &to)).expect("plan");
    assert_eq!(
        without_not_null_names(&p.statements),
        [
            "ALTER TABLE public.t DETACH PARTITION public.t_2",
            "DROP INDEX public.t_2_legacy_idx",
            "ALTER INDEX public.t_2_id_idx RENAME TO t_2_by_id",
            "ALTER TABLE public.t_2 DROP COLUMN legacy",
        ]
    );
    apply(&db.conninfo, &p).expect("apply");
    let now = filter_model(&inspect(&mut db.connect()).expect("inspect"), &filter);
    assert!(diff(&now, &to).is_empty(), "{:?}", diff(&now, &to));
}

/// Depth two: with root `t`, sub-partition `t_1` and leaf `t_1_a`, excluding `legacy` only
/// under `t_1` still keeps `t_1`'s copies of the root's indexes (its only ancestor is `t`),
/// so the leaf keeps its copies of those too: each copy follows the parent entry it mirrors,
/// and detaching the leaf counts its copies against `t_1`'s.
#[test]
fn a_leaf_partition_detaches_when_only_its_parent_excludes_a_root_index_column() {
    let root = "
        CREATE TABLE t (id int NOT NULL, legacy text) PARTITION BY RANGE (id);
        CREATE INDEX t_id_idx ON t (id);
        CREATE INDEX t_legacy_idx ON t (legacy);
        CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100) PARTITION BY RANGE (id);";
    let db = TestDb::new();
    db.connect().batch(&format!("{root} CREATE TABLE t_1_a PARTITION OF t_1 FOR VALUES FROM (1) TO (50);")).expect("load");
    let (mut sh, _db) = shadow();
    sh.load(&format!(
        "{root}
         CREATE TABLE t_1_a (id int NOT NULL, legacy text);
         CREATE INDEX t_1_a_by_id ON t_1_a (id);
         CREATE INDEX t_1_a_by_legacy ON t_1_a (legacy);"
    ))
    .expect("load");
    let filter = Filter::parse::<&str, _>(&[], &["public.t_1.legacy"]).expect("filter");
    let from = filter_model(&inspect(&mut db.connect()).expect("inspect"), &filter);
    let to = filter_model(&inspect(sh.conn()).expect("inspect"), &filter);
    let sorted = |names: Vec<&str>| -> Vec<String> { names.into_iter().map(Into::into).collect() };
    let mut sub: Vec<String> = sorted(from.tables[&q("t_1")].inherited.indexes.iter().map(|i| i.name.as_str()).collect());
    sub.sort();
    assert_eq!(sub, ["t_1_id_idx", "t_1_legacy_idx"]);
    let mut leaf: Vec<String> = sorted(from.tables[&q("t_1_a")].inherited.indexes.iter().map(|i| i.name.as_str()).collect());
    leaf.sort();
    assert_eq!(leaf, ["t_1_a_id_idx", "t_1_a_legacy_idx"]);
    let p = plan(&diff(&from, &to)).expect("plan");
    assert_eq!(
        without_not_null_names(&p.statements),
        [
            "ALTER TABLE public.t_1 DETACH PARTITION public.t_1_a",
            "ALTER INDEX public.t_1_a_id_idx RENAME TO t_1_a_by_id",
            "ALTER INDEX public.t_1_a_legacy_idx RENAME TO t_1_a_by_legacy",
        ]
    );
    apply(&db.conninfo, &p).expect("apply");
    let now = filter_model(&inspect(&mut db.connect()).expect("inspect"), &filter);
    assert!(diff(&now, &to).is_empty(), "{:?}", diff(&now, &to));
}

/// Partitions with generated expressions of their own, one below the other.
const OWN_EXPRESSIONS: &str = "
    CREATE TABLE g (id int, a int, b int GENERATED ALWAYS AS (a * 2) STORED) PARTITION BY RANGE (id);
    CREATE TABLE g_1 PARTITION OF g (b GENERATED ALWAYS AS (a * 5) STORED) FOR VALUES FROM (0) TO (10) PARTITION BY RANGE (id);
    CREATE TABLE g_1_1 PARTITION OF g_1 (b GENERATED ALWAYS AS (a * 7) STORED) FOR VALUES FROM (0) TO (5);
    CREATE TABLE g_2 PARTITION OF g FOR VALUES FROM (10) TO (20);
";

/// The commands that make a schema from its model write a partition's own expression where it is created: no
/// server version is known there, and `SET EXPRESSION` needs one.
#[test]
fn a_schema_with_partitions_own_expressions_is_recreated() {
    let db = TestDb::new();
    if major(&mut db.connect()) < 16 {
        return; // "generated columns are not supported on partitions"
    }
    db.connect().batch(OWN_EXPRESSIONS).expect("load");
    let model = inspect(&mut db.connect()).expect("inspect");
    let (shadow, _keep) = shadow_spec();
    let opts = Options::default();

    let made = schema_inspect(&Source::Database(db.conninfo.clone()), &shadow, &opts).expect("schema inspect");
    let copy = TestDb::new();
    copy.connect().batch(&made.to_sql()).expect("recreate");
    assert_eq!(diff(&inspect(&mut copy.connect()).expect("inspect"), &model), []);
    copy.connect().batch("INSERT INTO g (id, a) VALUES (1, 1), (6, 1), (11, 1)").expect_err("no partition for 6");
    copy.connect().batch("INSERT INTO g (id, a) VALUES (1, 1), (11, 1)").expect("insert");
    let values = copy.connect().query("SELECT b FROM g ORDER BY id").expect("read");
    assert_eq!(values, [[Some("7".to_owned())], [Some("2".to_owned())]]);

    let dir = std::env::temp_dir().join(format!("pgmig-own-expressions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let baseline = migrate_baseline(&dir, "baseline", &db.conninfo, &opts).map(|_| ());
    let checkpoint = migrate_checkpoint(&dir, None, &shadow).map(|_| ());
    let _ = std::fs::remove_dir_all(&dir);
    baseline.expect("migrate baseline");
    checkpoint.expect("migrate checkpoint");

    // `--verify` of a change that has nothing to do with the partitions copies them too.
    db.connect().batch("CREATE TABLE other (id int)").expect("change");
    let to = inspect(&mut db.connect()).expect("inspect");
    let planned = plan(&diff(&model, &to)).expect("plan");
    verify_plan(Current::Model(&model), &planned, &to, &shadow, &opts).expect("verify");
}
