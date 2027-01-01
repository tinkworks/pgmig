//! The diff policy (`skip`): skipped changes are reported, changes that need them are skipped
//! too, and what is left plans and applies.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::api::{self, DiffRequest, PlanApplyRequest};
use pgmig::{ChangeKind, Options, ShadowSpec, SkipCause, Skipped, Source};

use crate::support::{TestDb, postgres_dsn, without_not_null_names};

/// A temporary directory, removed on drop.
struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Tmp {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig-policy-it-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Tmp(path)
    }

    fn sql(&self, name: &str, sql: &str) -> Source {
        let path = self.0.join(name);
        std::fs::write(&path, sql).expect("write sql");
        Source::Sql(path)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn shadow() -> (ShadowSpec, Option<TestDb>) {
    match postgres_dsn() {
        None => (ShadowSpec::Pgmem, None),
        Some(_) => {
            let db = TestDb::new();
            (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
        }
    }
}

fn skipping(kinds: &[ChangeKind]) -> Options {
    Options { skip: kinds.to_vec(), ..Options::default() }
}

fn diff(from: &str, to: &str, kinds: &[ChangeKind]) -> api::DiffResponse {
    let t = Tmp::new();
    let (shadow, _keep) = shadow();
    let req = DiffRequest { from: t.sql("from.sql", from), to: t.sql("to.sql", to), shadow, options: skipping(kinds) };
    api::schema_diff(&req).expect("diff")
}

fn shown(skipped: &[Skipped]) -> Vec<String> {
    skipped.iter().map(ToString::to_string).collect()
}

#[test]
fn a_skipped_drop_table_is_reported_and_not_planned() {
    let res =
        diff("CREATE TABLE keep (id int); CREATE TABLE old (id int);", "CREATE TABLE keep (id int, name text);", &[ChangeKind::DropTable]);
    assert_eq!(res.plan.statements, ["ALTER TABLE public.keep ADD COLUMN name text"]);
    assert_eq!(
        res.skipped,
        [Skipped {
            kind: ChangeKind::DropTable,
            object: "public.old".into(),
            statement: Some("DROP TABLE public.old".into()),
            because: None
        }]
    );
    assert_eq!(shown(&res.skipped), ["drop_table public.old (policy)"]);
    assert!(res.changes.iter().all(|c| c.kind() != ChangeKind::DropTable), "{:?}", res.changes);
    let json = serde_json::to_value(&res).expect("json");
    assert_eq!(
        json["skipped"],
        serde_json::json!([{"kind": "drop_table", "object": "public.old", "statement": "DROP TABLE public.old", "because": null}])
    );
    // Without the policy the table is dropped.
    let all = diff("CREATE TABLE old (id int);", "SELECT 1;", &[]);
    assert_eq!((all.plan.statements, all.skipped), (vec!["DROP TABLE public.old".to_owned()], vec![]));
}

#[test]
fn a_schema_whose_table_is_kept_is_kept() {
    let res = diff("CREATE SCHEMA app; CREATE TABLE app.t (id int);", "SELECT 1;", &[ChangeKind::DropTable]);
    assert!(res.plan.is_empty(), "{:?}", res.plan);
    assert_eq!(shown(&res.skipped), ["drop_schema app (because drop_table app.t is skipped)", "drop_table app.t (policy)"]);
    assert_eq!(res.skipped[0].because, Some(SkipCause { kind: ChangeKind::DropTable, object: "app.t".into() }));
    let json = serde_json::to_value(&res).expect("json");
    assert_eq!(json["skipped"][0]["because"], serde_json::json!({"kind": "drop_table", "object": "app.t"}));
}

/// A name, the target's SQL, the desired SQL, the kinds skipped and the notices expected.
type Case = (&'static str, &'static str, &'static str, &'static [ChangeKind], &'static [&'static str]);

/// The cases of `plans_with_skipped_changes_apply` run as this many tests (case `i` in test
/// `i % APPLY_SHARDS`), side by side: together they were the longest test of the run.
const APPLY_SHARDS: usize = 4;
const _: () = assert!(APPLY_SHARDS == 4, "one test below per shard");

#[test]
fn plans_with_skipped_changes_apply_0() {
    plans_with_skipped_changes_apply(0);
}

#[test]
fn plans_with_skipped_changes_apply_1() {
    plans_with_skipped_changes_apply(1);
}

#[test]
fn plans_with_skipped_changes_apply_2() {
    plans_with_skipped_changes_apply(2);
}

#[test]
fn plans_with_skipped_changes_apply_3() {
    plans_with_skipped_changes_apply(3);
}

/// Applying the plan made under a policy succeeds, and planning again finds nothing but what the
/// policy skips (again: a skipped difference stays).
fn plans_with_skipped_changes_apply(shard: usize) {
    let cases: &[Case] = &[
        (
            "schema with a kept table",
            "CREATE SCHEMA app; CREATE TABLE app.t (id int); CREATE TABLE gone (id int);",
            "SELECT 1;",
            &[ChangeKind::DropTable],
            &["drop_schema app (because drop_table app.t is skipped)", "drop_table app.t (policy)", "drop_table public.gone (policy)"],
        ),
        (
            "kept partition stays attached",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (10); \
             CREATE TABLE o (c_id int CONSTRAINT o_fk REFERENCES c (id)); INSERT INTO c VALUES (1);",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE o (c_id int CONSTRAINT o_fk REFERENCES c (id));",
            &[ChangeKind::DropTable],
            &["detach_partition public.c1 (because drop_table public.c1 is skipped)", "drop_table public.c1 (policy)"],
        ),
        (
            "kept tables keep the foreign key between them",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (10); \
             CREATE TABLE o (c_id int CONSTRAINT o_fk REFERENCES c (id));",
            "SELECT 1;",
            &[ChangeKind::DropTable],
            &[
                "drop_table public.c (policy)",
                "drop_table public.c1 (policy)",
                "drop_constraint public.o.o_fk (because drop_table public.o is skipped)",
                "drop_table public.o (policy)",
            ],
        ),
        (
            "kept table keeps its foreign key to itself",
            "CREATE TABLE t (id int PRIMARY KEY, up int CONSTRAINT t_fk REFERENCES t (id)) PARTITION BY RANGE (id); \
             CREATE TABLE t1 PARTITION OF t FOR VALUES FROM (0) TO (10);",
            "SELECT 1;",
            &[ChangeKind::DropTable],
            &[
                "drop_constraint public.t.t_fk (because drop_table public.t is skipped)",
                "drop_table public.t (policy)",
                "drop_table public.t1 (policy)",
            ],
        ),
        (
            "kept foreign key keeps its table and the partition",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (10); CREATE TABLE a (c_id int CONSTRAINT a_fk REFERENCES c (id));",
            "SELECT 1;",
            &[ChangeKind::DropConstraint],
            &[
                "drop_constraint public.a.a_fk (policy)",
                "drop_table public.a (because drop_constraint public.a.a_fk is skipped)",
                "drop_table public.c (because drop_constraint public.a.a_fk is skipped)",
                "drop_table public.c1 (because drop_constraint public.a.a_fk is skipped)",
            ],
        ),
        (
            "kept foreign key to itself keeps the partition",
            "CREATE TABLE t (id int PRIMARY KEY, up int CONSTRAINT t_fk REFERENCES t (id)) PARTITION BY RANGE (id); CREATE TABLE t1 PARTITION OF t FOR VALUES FROM (0) TO (10);",
            "SELECT 1;",
            &[ChangeKind::DropConstraint],
            &[
                "drop_constraint public.t.t_fk (policy)",
                "drop_table public.t (because drop_constraint public.t.t_fk is skipped)",
                "drop_table public.t1 (because drop_constraint public.t.t_fk is skipped)",
            ],
        ),
        (
            "kept foreign key of a kept table keeps the partition",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (10); CREATE TABLE o (c_id int CONSTRAINT o_fk REFERENCES c (id));",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE o (c_id int);",
            &[ChangeKind::DropConstraint],
            &["drop_constraint public.o.o_fk (policy)", "drop_table public.c1 (because drop_constraint public.o.o_fk is skipped)"],
        ),
        (
            "kept foreign key keeps a sub-partition of a kept partition",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (10) PARTITION BY RANGE (id); CREATE TABLE c1a PARTITION OF c1 FOR VALUES FROM (0) TO (5); CREATE TABLE a (c_id int CONSTRAINT a_fk REFERENCES c (id));",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (10) PARTITION BY RANGE (id);",
            &[ChangeKind::DropConstraint],
            &[
                "drop_constraint public.a.a_fk (policy)",
                "drop_table public.a (because drop_constraint public.a.a_fk is skipped)",
                "drop_table public.c1a (because drop_constraint public.a.a_fk is skipped)",
            ],
        ),
        (
            "foreign key of a table kept for its sequence keeps the partition",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id); CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (10); CREATE TABLE o (n serial, c_id int CONSTRAINT o_fk REFERENCES c (id));",
            "CREATE TABLE c (id int PRIMARY KEY) PARTITION BY RANGE (id);",
            &[ChangeKind::DropSequence],
            &[
                "drop_table public.o (because drop_sequence public.o_n_seq is skipped)",
                "drop_constraint public.o.o_fk (because drop_table public.o is skipped)",
                "drop_table public.c1 (because drop_constraint public.o.o_fk is skipped)",
            ],
        ),
        (
            "kept column with constraints",
            "CREATE TABLE p (id int PRIMARY KEY); CREATE TABLE t (id int, gone int REFERENCES p CHECK (gone > 0));",
            "CREATE TABLE t (id int);",
            &[ChangeKind::DropColumn],
            &["drop_column public.t.gone (policy)"],
        ),
        (
            "kept foreign key keeps the referenced table",
            "CREATE TABLE p (id int PRIMARY KEY); CREATE TABLE c (id int, p int CONSTRAINT c_p_fkey REFERENCES p);",
            "CREATE TABLE c (id int, p int);",
            &[ChangeKind::DropConstraint],
            &["drop_table public.p (because drop_constraint public.c.c_p_fkey is skipped)", "drop_constraint public.c.c_p_fkey (policy)"],
        ),
        (
            "redefined constraint",
            "CREATE TABLE t (n int CONSTRAINT n_pos CHECK (n > 0));",
            "CREATE TABLE t (n int CONSTRAINT n_pos CHECK (n > 1));",
            &[ChangeKind::DropConstraint],
            &[
                "drop_constraint public.t.n_pos (policy)",
                "add_constraint public.t.n_pos (because drop_constraint public.t.n_pos is skipped)",
            ],
        ),
        (
            "kept primary key keeps NOT NULL",
            "CREATE TABLE t (id int CONSTRAINT t_pkey PRIMARY KEY, n int NOT NULL);",
            "CREATE TABLE t (id int, n int);",
            &[ChangeKind::DropConstraint],
            &["drop_constraint public.t.t_pkey (policy)", "drop_not_null public.t.id (because drop_constraint public.t.t_pkey is skipped)"],
        ),
        (
            "type change using a cast keeps its default",
            "CREATE TABLE t (c text DEFAULT '1', d int);",
            "CREATE TABLE t (c integer DEFAULT 1, d int NOT NULL);",
            &[ChangeKind::DropDefault],
            &[
                "alter_column_type public.t.c (because drop_default public.t.c is skipped)",
                "set_default public.t.c (because alter_column_type public.t.c is skipped)",
                "drop_default public.t.c (policy)",
            ],
        ),
        (
            "type change from a dropped type keeps its default",
            "CREATE DOMAIN d AS text; CREATE TABLE t (c d DEFAULT '1', n int);",
            "CREATE TABLE t (c text DEFAULT '1', n int NOT NULL);",
            &[ChangeKind::AlterColumnType],
            &[
                "drop_default public.t.c (because alter_column_type public.t.c is skipped)",
                "alter_column_type public.t.c (policy)",
                "set_default public.t.c (because alter_column_type public.t.c is skipped)",
                "drop_domain public.d (because alter_column_type public.t.c is skipped)",
            ],
        ),
        (
            "removed serial column keeps its sequence",
            "CREATE TABLE t (id int, n serial); CREATE TABLE gone (n serial);",
            "CREATE TABLE t (id int);",
            &[ChangeKind::DropSequence],
            &[
                "drop_column public.t.n (because drop_sequence public.t_n_seq is skipped)",
                "drop_table public.gone (because drop_sequence public.gone_n_seq is skipped)",
            ],
        ),
        (
            "dropped identity keeps its sequence",
            "CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY, d int);",
            "CREATE TABLE t (id int NOT NULL, d int NOT NULL);",
            &[ChangeKind::DropSequence],
            &["drop_identity public.t.id (because drop_sequence public.t_id_seq is skipped)"],
        ),
        (
            "foreign key over a column keeping its type",
            "CREATE TABLE parent (id int PRIMARY KEY); CREATE TABLE child (pid text, n int);",
            "CREATE TABLE parent (id int PRIMARY KEY); CREATE TABLE child (pid int CONSTRAINT child_pid_fkey REFERENCES parent (id), n int NOT NULL);",
            &[ChangeKind::AlterColumnType],
            &[
                "alter_column_type public.child.pid (policy)",
                "add_constraint public.child.child_pid_fkey (because alter_column_type public.child.pid is skipped)",
            ],
        ),
        (
            "default naming an enum value not added",
            "CREATE TYPE mood AS ENUM ('a'); CREATE TABLE t (m mood); CREATE TABLE v (m mood);",
            "CREATE TYPE mood AS ENUM ('a', 'b'); CREATE TABLE t (m mood DEFAULT 'b'); CREATE TABLE v (m mood DEFAULT 'a'); \
             CREATE TABLE u (m mood DEFAULT 'b');",
            &[ChangeKind::AddEnumValue],
            &[
                "add_enum_value public.mood (policy)",
                "set_default public.t.m (because add_enum_value public.mood is skipped)",
                "create_table public.u (because add_enum_value public.mood is skipped)",
            ],
        ),
        (
            "default naming an enum value not renamed",
            "CREATE TYPE mood AS ENUM ('a', 'old'); CREATE TABLE t (m mood); CREATE TABLE v (m mood);",
            "CREATE TYPE mood AS ENUM ('a', 'new'); CREATE TABLE t (m mood DEFAULT 'new'); CREATE TABLE v (m mood DEFAULT 'a');",
            &[ChangeKind::RenameEnumValue],
            &["rename_enum_value public.mood (policy)", "set_default public.t.m (because rename_enum_value public.mood is skipped)"],
        ),
        (
            "kept table keeps the default dropped before it, and its function",
            "CREATE TABLE t (id int, n int); CREATE FUNCTION f(r t) RETURNS int LANGUAGE sql AS 'SELECT 1'; \
             ALTER TABLE t ALTER n SET DEFAULT f(NULL::t); CREATE TABLE u (id int);",
            "CREATE TABLE u (id int, n int);",
            &[ChangeKind::DropTable],
            &[
                "drop_table public.t (policy)",
                "drop_default public.t.n (because drop_table public.t is skipped)",
                "drop_function public.f(public.t) (because drop_default public.t.n is skipped)",
            ],
        ),
        (
            "a dropped table's default goes with it",
            "CREATE TYPE e AS ENUM ('a'); CREATE TABLE t (id int, n int); \
             CREATE FUNCTION f(x e) RETURNS int LANGUAGE sql AS 'SELECT 1'; ALTER TABLE t ALTER n SET DEFAULT f('a'); \
             CREATE TABLE u (id int DEFAULT 1);",
            "CREATE TABLE u (id int);",
            &[ChangeKind::DropDefault],
            &["drop_default public.u.id (policy)"],
        ),
        (
            "replaced index under a kept foreign key",
            "CREATE TABLE p (id int); CREATE UNIQUE INDEX p_id_idx ON p (id); CREATE TABLE c (pid int REFERENCES p (id));",
            "CREATE TABLE p (id int); CREATE UNIQUE INDEX p_id_idx ON p (id) NULLS NOT DISTINCT; CREATE TABLE c (pid int REFERENCES p (id));",
            &[ChangeKind::DropIndex],
            &[
                "drop_index public.p_id_idx (policy)",
                "create_index public.p_id_idx (because drop_index public.p_id_idx is skipped)",
                "add_constraint public.c.c_pid_fkey (because create_index public.p_id_idx is skipped)",
                "drop_constraint public.c.c_pid_fkey (because add_constraint public.c.c_pid_fkey is skipped)",
            ],
        ),
        (
            "replaced unique constraint under a kept foreign key",
            "CREATE TABLE p (id int CONSTRAINT p_id_key UNIQUE); CREATE TABLE c (pid int REFERENCES p (id));",
            "CREATE TABLE p (id int CONSTRAINT p_id_key UNIQUE NULLS NOT DISTINCT); CREATE TABLE c (pid int REFERENCES p (id));",
            &[ChangeKind::DropConstraint],
            &[
                "drop_constraint public.p.p_id_key (policy)",
                "add_constraint public.p.p_id_key (because drop_constraint public.p.p_id_key is skipped)",
                "drop_constraint public.c.c_pid_fkey (policy)",
                "add_constraint public.c.c_pid_fkey (because add_constraint public.p.p_id_key is skipped)",
            ],
        ),
        (
            "partition kept attached keeps what it has from its parent",
            "CREATE TABLE t (id int NOT NULL, v text, CONSTRAINT t_pkey PRIMARY KEY (id), CONSTRAINT t_v_check CHECK (v <> '')) \
                 PARTITION BY RANGE (id); \
             CREATE INDEX t_v_idx ON t (v); \
             CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100); \
             CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);",
            "CREATE TABLE t (id int NOT NULL, v text, CONSTRAINT t_pkey PRIMARY KEY (id), CONSTRAINT t_v_check CHECK (v <> '')) \
                 PARTITION BY RANGE (id); \
             CREATE INDEX t_v_idx ON t (v); \
             CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (1) TO (100); \
             CREATE TABLE t_2 (id int NOT NULL, v text); \
             CREATE INDEX t_2_by_v ON t_2 (v);",
            &[ChangeKind::DetachPartition],
            &[
                "detach_partition public.t_2 (policy)",
                "rename_index public.t_2_v_idx (because detach_partition public.t_2 is skipped)",
                "drop_constraint public.t_2.t_2_pkey (because detach_partition public.t_2 is skipped)",
                "drop_constraint public.t_2.t_v_check (because detach_partition public.t_2 is skipped)",
            ],
        ),
    ];
    for (name, from, to, kinds, want) in cases.iter().enumerate().filter(|(i, _)| i % APPLY_SHARDS == shard).map(|(_, case)| case) {
        let t = Tmp::new();
        let db = TestDb::new();
        db.connect().batch(from).expect("load target");
        let (shadow, _keep) = shadow();
        let req =
            PlanApplyRequest { target: db.conninfo.clone(), desired: t.sql("to.sql", to), shadow, options: skipping(kinds), verify: false };
        let res = api::schema_plan_apply(&req).unwrap_or_else(|e| panic!("{name}: plan: {e}"));
        let shown = shown(&res.skipped);
        let mut got = without_not_null_names(&shown);
        let mut want_sorted: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
        got.sort();
        want_sorted.sort();
        assert_eq!(got, want_sorted, "{name}: {:?}", res.plan.statements);
        assert!(
            res.skipped.iter().all(|s| !res.plan.statements.iter().any(|st| Some(st) == s.statement.as_ref())),
            "{name}: skipped statement planned: {:?}",
            res.plan.statements
        );
        api::apply(&api::ApplyRequest { target: db.conninfo.clone(), plan: res.plan.clone(), policy: Default::default() })
            .unwrap_or_else(|e| panic!("{name}: apply {:?}: {e}", res.plan.statements));
        let again = api::schema_plan_apply(&req).unwrap_or_else(|e| panic!("{name}: plan again: {e}"));
        assert!(again.plan.is_empty(), "{name}: left to change: {:?}", again.plan.statements);
        assert!(!again.skipped.is_empty(), "{name}: the skipped difference stays and is reported again");
        assert!(again.skipped.iter().all(|s| res.skipped.contains(s)), "{name}: {:?}", again.skipped);
    }
}

/// A foreign key dropped to replace the index it uses is kept with that index: a skipped
/// `drop_index` (or `drop_constraint`) keeps the foreign key's drop out with its re-add.
#[test]
fn a_kept_replacement_keeps_the_foreign_key_using_it() {
    let cases: &[(&str, &str, ChangeKind)] = &[
        (
            "CREATE TABLE p (id int); CREATE UNIQUE INDEX p_id_idx ON p (id); CREATE TABLE c (pid int REFERENCES p (id));",
            "CREATE TABLE p (id int); CREATE UNIQUE INDEX p_id_idx ON p (id) NULLS NOT DISTINCT; CREATE TABLE c (pid int REFERENCES p (id));",
            ChangeKind::DropIndex,
        ),
        (
            "CREATE TABLE p (id int CONSTRAINT p_id_key UNIQUE); CREATE TABLE c (pid int REFERENCES p (id));",
            "CREATE TABLE p (id int CONSTRAINT p_id_key UNIQUE NULLS NOT DISTINCT); CREATE TABLE c (pid int REFERENCES p (id));",
            ChangeKind::DropConstraint,
        ),
    ];
    for (from, to, kind) in cases {
        let t = Tmp::new();
        let db = TestDb::new();
        db.connect().batch(from).expect("load target");
        let (shadow, _keep) = shadow();
        let req = PlanApplyRequest {
            target: db.conninfo.clone(),
            desired: t.sql("to.sql", to),
            shadow,
            options: skipping(&[*kind]),
            verify: false,
        };
        let res = api::schema_plan_apply(&req).expect("plan");
        assert!(
            res.plan.statements.iter().all(|s| !s.contains("c_pid_fkey")),
            "{kind}: the foreign key is dropped or added: {:?}",
            res.plan.statements
        );
        api::apply(&api::ApplyRequest { target: db.conninfo.clone(), plan: res.plan.clone(), policy: Default::default() }).expect("apply");
        let rows = db.connect().query("SELECT count(*) FROM pg_constraint WHERE conname = 'c_pid_fkey' AND contype = 'f'").expect("query");
        assert_eq!(rows[0][0].as_deref(), Some("1"), "{kind}: the foreign key is gone");
    }
}

#[test]
fn migrate_diff_leaves_skipped_changes_out_of_the_file() {
    let t = Tmp::new();
    let dir = t.0.join("migrations");
    let (shadow, _keep) = shadow();
    let opts = skipping(&[ChangeKind::DropTable]);
    let first =
        pgmig::migrate_diff(&dir, "init", &t.sql("a.sql", "CREATE TABLE keep (id int); CREATE TABLE old (id int);"), &shadow, &opts)
            .expect("first");
    assert!(!first.written.is_empty() && first.skipped.is_empty());
    let to = t.sql("b.sql", "CREATE TABLE keep (id int, name text);");
    let res = pgmig::migrate_diff(&dir, "next", &to, &shadow, &opts).expect("second");
    let file = res.written.into_iter().next().expect("written").path;
    let sql = std::fs::read_to_string(&file).expect("read");
    assert_eq!(sql, "ALTER TABLE public.keep ADD COLUMN name text;\n");
    assert_eq!(shown(&res.skipped), ["drop_table public.old (policy)"]);
    // Only skipped changes left: nothing is written, and they are still reported.
    let res = pgmig::migrate_diff(&dir, "again", &to, &shadow, &opts).expect("third");
    assert!(res.written.is_empty() && res.plan.is_empty());
    assert_eq!(shown(&res.skipped), ["drop_table public.old (policy)"]);
    // The response carries them too.
    let req = api::MigrateDiffRequest { dir, name: "again".into(), to, shadow, options: opts, editor: None, verify: false };
    let json = serde_json::to_value(api::migrate_diff(&req).expect("api")).expect("json");
    assert_eq!(json["skipped"][0]["kind"], "drop_table");
    assert_eq!(json["file"], serde_json::Value::Null);
}

/// With `drop_sequence` skipped the old sequence stays, under a name the identity has in the desired
/// state. A view that uses it is not in the way of anything, in the first run or a later one: it keeps
/// its grants, and its own changes are still made.
#[test]
fn a_kept_sequence_does_not_recreate_what_uses_it() {
    let serial = "CREATE TABLE t (id serial, n int); ";
    let identity = "CREATE TABLE t (id int GENERATED BY DEFAULT AS IDENTITY, n int); ";
    let v = "CREATE VIEW v AS SELECT last_value FROM t_id_seq; ";
    let chain = "CREATE VIEW v AS SELECT last_value FROM t_id_seq; CREATE VIEW w AS SELECT last_value AS l FROM v; \
                 CREATE MATERIALIZED VIEW m AS SELECT l FROM w; CREATE INDEX m_l_idx ON m (l); COMMENT ON VIEW v IS 'c'; \
                 COMMENT ON INDEX m_l_idx IS 'i'; ";
    let owner = "CREATE TABLE u (id serial); ";
    // A name, the target's SQL, the desired SQL, and the kinds skipped.
    let cases: &[(&str, String, String, &[ChangeKind])] = &[
        ("a view", [serial, v].concat(), [identity, v].concat(), &[ChangeKind::DropSequence]),
        ("views of a view", [serial, chain].concat(), [identity, chain].concat(), &[ChangeKind::DropSequence]),
        (
            "a view whose comment goes",
            [serial, v, "COMMENT ON VIEW v IS 'c';"].concat(),
            [identity, v].concat(),
            &[ChangeKind::DropSequence],
        ),
        (
            "a view that changes",
            [serial, v].concat(),
            [identity, "CREATE VIEW v AS SELECT last_value FROM t_id_seq WHERE is_called; "].concat(),
            &[ChangeKind::DropSequence],
        ),
        ("a view, from an identity", [identity, v].concat(), [serial, v].concat(), &[ChangeKind::DropSequence]),
        (
            "a new view of a kept view",
            [identity, v].concat(),
            [serial, v, "CREATE VIEW w AS SELECT last_value FROM v;"].concat(),
            &[ChangeKind::DropSequence],
        ),
        (
            "a sequence its kept table owns",
            [owner, "CREATE VIEW v AS SELECT last_value FROM u_id_seq; "].concat(),
            "CREATE TABLE u_id (seq int); CREATE VIEW v AS SELECT 1::bigint AS last_value;".to_owned(),
            &[ChangeKind::DropTable],
        ),
    ];
    for (name, from, to, kinds) in cases {
        let t = Tmp::new();
        let db = TestDb::new();
        db.connect().batch(from).expect("load target");
        let (shadow, _keep) = shadow();
        let req =
            PlanApplyRequest { target: db.conninfo.clone(), desired: t.sql("to.sql", to), shadow, options: skipping(kinds), verify: false };
        db.connect().batch("GRANT SELECT ON v TO PUBLIC").expect("grant");
        for run in 0..3 {
            let res = api::schema_plan_apply(&req).unwrap_or_else(|e| panic!("{name}: plan: {e}"));
            assert!(run == 0 || res.plan.is_empty(), "{name}: run {run}: {:?}", res.plan.statements);
            assert!(res.plan.statements.iter().all(|s| !s.starts_with("DROP ")), "{name}: run {run}: {:?}", res.plan.statements);
            api::apply(&api::ApplyRequest { target: db.conninfo.clone(), plan: res.plan.clone(), policy: Default::default() })
                .unwrap_or_else(|e| panic!("{name}: apply {:?}: {e}", res.plan.statements));
        }
        let rows = db.connect().query("SELECT count(*) FROM pg_class WHERE relname = 'v' AND relacl IS NOT NULL").expect("query");
        assert_eq!(rows[0][0].as_deref(), Some("1"), "{name}: the grant is lost");
    }
}

/// The recreation stays when something else needs it: here a column type change.
#[test]
fn a_kept_sequence_leaves_a_recreation_something_else_needs() {
    let v = "CREATE VIEW v AS SELECT t.n, s.last_value FROM t, t_id_seq s;";
    let res = diff(
        &format!("CREATE TABLE t (id serial, n int); {v}"),
        &format!("CREATE TABLE t (id int GENERATED BY DEFAULT AS IDENTITY, n bigint); {v}"),
        &[ChangeKind::DropSequence],
    );
    let at =
        |s: &str| res.plan.statements.iter().position(|x| x.starts_with(s)).unwrap_or_else(|| panic!("{s}: {:?}", res.plan.statements));
    let changed = at("ALTER TABLE public.t ALTER COLUMN n");
    assert!(at("DROP VIEW public.v") < changed && changed < at("CREATE VIEW public.v"), "{:?}", res.plan.statements);
}

/// What makes way for a function dropped and created again stays when the function does, and the function stays
/// when one of them does.
#[test]
fn what_calls_a_recreated_function_is_kept_or_dropped_with_it() {
    let schema = |result: &str| {
        format!(
            "CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
             CREATE TABLE t (n int CONSTRAINT t_check CHECK (f(n) > 0), m int DEFAULT f(1), g int GENERATED ALWAYS AS (f(n)) STORED NOT NULL); \
             CREATE INDEX t_f ON t (f(n)); \
             CREATE UNIQUE INDEX t_g ON t (g); \
             ALTER TABLE t REPLICA IDENTITY USING INDEX t_g;"
        )
    };
    for kind in [ChangeKind::DropFunction, ChangeKind::CreateFunction] {
        let out = diff(&schema("int"), &schema("bigint"), &[kind]);
        assert!(out.plan.to_sql().is_empty(), "{kind} skipped:\n{}", out.plan.to_sql());
    }
    let kinds = [ChangeKind::DropConstraint, ChangeKind::DropDefault, ChangeKind::DropIndex, ChangeKind::DropColumn];
    for kind in kinds.into_iter().chain([ChangeKind::SetDefault, ChangeKind::AddColumn, ChangeKind::AddConstraint]) {
        let t = Tmp::new();
        let db = TestDb::new();
        db.connect().batch(&schema("int")).expect("load target");
        let (shadow, _keep) = shadow();
        let req = PlanApplyRequest {
            target: db.conninfo.clone(),
            desired: t.sql("to.sql", &schema("bigint")),
            shadow,
            options: skipping(&[kind]),
            verify: false,
        };
        let out = api::schema_plan_apply(&req).expect("plan");
        let sql = out.plan.to_sql();
        assert!(!sql.contains("FUNCTION"), "{kind} skipped:\n{sql}");
        pgmig::apply(&db.conninfo, &out.plan).unwrap_or_else(|e| panic!("{kind} skipped: {e}\n{sql}"));
        let identity = db.connect().query("SELECT relreplident::text FROM pg_class WHERE oid = 'public.t'::regclass").expect("query");
        assert_eq!(identity, [[Some("i".to_owned())]], "{kind} skipped:\n{sql}");
    }
}

/// What calls a recreated function and gets another name stays, under its old name, when it cannot be added again.
#[test]
fn what_calls_a_kept_function_is_not_lost_to_a_rename() {
    let table = "CREATE TABLE t (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED); ";
    // A name, what the target has besides the function, and what is desired.
    let cases: &[(&str, String, String)] = &[
        (
            "a check",
            "CREATE TABLE t (n int, CONSTRAINT ck CHECK (f(n) > 0));".into(),
            "CREATE TABLE t (n int, CONSTRAINT ck2 CHECK (f(n) > 0));".into(),
        ),
        (
            "a check to validate",
            "CREATE TABLE t (n int); ALTER TABLE t ADD CONSTRAINT ck CHECK (f(n) > 0) NOT VALID;".into(),
            "CREATE TABLE t (n int, CONSTRAINT ck2 CHECK (f(n) > 0));".into(),
        ),
        (
            "a check of a renamed table",
            "CREATE TABLE t (n int CHECK (f(n) > 0));".into(),
            "-- pgmig:rename table public.t u\nCREATE TABLE u (n int CHECK (f(n) > 0));".into(),
        ),
        (
            "an index of a renamed table",
            "CREATE TABLE t (n int); CREATE UNIQUE INDEX t_i ON t (f(n));".into(),
            "-- pgmig:rename table public.t u\nCREATE TABLE u (n int); CREATE UNIQUE INDEX u_i ON u (f(n));".into(),
        ),
        (
            "a domain's check",
            "CREATE DOMAIN d AS int CONSTRAINT ck CHECK (f(VALUE) > 0);".into(),
            "CREATE DOMAIN d AS int CONSTRAINT ck2 CHECK (f(VALUE) > 0);".into(),
        ),
        (
            "an index",
            "CREATE TABLE t (n int); CREATE UNIQUE INDEX i ON t (f(n));".into(),
            "CREATE TABLE t (n int); CREATE UNIQUE INDEX i2 ON t (f(n));".into(),
        ),
        (
            "an index of a materialized view",
            "CREATE MATERIALIZED VIEW m AS SELECT 1 AS n; CREATE UNIQUE INDEX i ON m (f(n));".into(),
            "CREATE MATERIALIZED VIEW m AS SELECT 1 AS n; CREATE UNIQUE INDEX i2 ON m (f(n));".into(),
        ),
        (
            "an index of a generated column",
            format!("{table} CREATE UNIQUE INDEX i ON t (g);"),
            format!("{table} CREATE UNIQUE INDEX i2 ON t (g);"),
        ),
        (
            "a constraint of a generated column",
            format!("{table} ALTER TABLE t ADD CONSTRAINT k UNIQUE (g);"),
            format!("{table} ALTER TABLE t ADD CONSTRAINT k2 UNIQUE (g);"),
        ),
        (
            "an index that becomes a constraint",
            format!("{table} CREATE UNIQUE INDEX i ON t (g);"),
            format!("{table} ALTER TABLE t ADD CONSTRAINT k UNIQUE (g);"),
        ),
        (
            "an index with a predicate",
            "CREATE TABLE t (n int); CREATE UNIQUE INDEX i ON t (n) WHERE f(n) > 0;".into(),
            "CREATE TABLE t (n int); CREATE UNIQUE INDEX i2 ON t (n) WHERE f(n) > 0;".into(),
        ),
        (
            "an edited check",
            "CREATE TABLE t (n int, CONSTRAINT ck CHECK (f(n) > 0));".into(),
            "CREATE TABLE t (n int, CONSTRAINT ck2 CHECK (f(n) > 1));".into(),
        ),
        (
            "an edited check of a generated column",
            format!("{table} ALTER TABLE t ADD CONSTRAINT ck CHECK (g > 0);"),
            format!("{table} ALTER TABLE t ADD CONSTRAINT ck2 CHECK (g > 1);"),
        ),
        (
            "a check of a generated column that calls the function instead",
            format!("{table} ALTER TABLE t ADD CONSTRAINT ck CHECK (g > 0);"),
            format!("{table} ALTER TABLE t ADD CONSTRAINT ck2 CHECK (f(n) > 0);"),
        ),
        (
            "an index that becomes a constraint over more columns",
            format!("{table} CREATE UNIQUE INDEX i ON t (g);"),
            format!("{table} ALTER TABLE t ADD CONSTRAINT k UNIQUE (g, id);"),
        ),
        (
            "an edited foreign key to a generated column",
            format!("{table} ALTER TABLE t ADD CONSTRAINT k UNIQUE (g); CREATE TABLE r (g int CONSTRAINT fk REFERENCES t (g));"),
            format!(
                "{table} ALTER TABLE t ADD CONSTRAINT k UNIQUE (g); CREATE TABLE r (g int CONSTRAINT fk2 REFERENCES t (g) ON DELETE CASCADE);"
            ),
        ),
        (
            "a key and a check that swap names",
            "CREATE TABLE t (id int CONSTRAINT a PRIMARY KEY, n int CONSTRAINT b CHECK (f(n) > 0));".into(),
            "CREATE TABLE t (id int CONSTRAINT b PRIMARY KEY, n int CONSTRAINT a CHECK (f(n) > 0));".into(),
        ),
    ];
    // pgmem does not see that an exclusion constraint uses the function (tinkworks/pgmem#527).
    let exclusion = |name: &str| format!("CREATE TABLE t (n int, CONSTRAINT {name} EXCLUDE USING btree (f(n) WITH =));");
    let exclusion = postgres_dsn().map(|_| ("an exclusion constraint", exclusion("x"), exclusion("x2")));
    let function = |result: &str| format!("CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; ");
    // With `numeric` the server prints the constant that the result is compared with as `(0)::numeric`.
    for (name, from, to) in cases.iter().cloned().chain(exclusion) {
        for result in ["bigint", "numeric"] {
            for kind in [ChangeKind::DropFunction, ChangeKind::CreateFunction] {
                let out = diff(&[&function("int"), from.as_str()].concat(), &[&function(result), to.as_str()].concat(), &[kind]);
                let sql = out.plan.to_sql();
                assert!(!sql.contains("DROP ") && !sql.contains("ADD "), "{name}, {result}, {kind} skipped:\n{sql}");
                // Skipped as this change and not hidden: each is reported.
                assert!(!out.skipped.is_empty(), "{name}, {result}, {kind} skipped");
            }
        }
    }
}

/// A skipped drop does not hold back an index or key with the same columns, nor does a skipped add another add, or a
/// skipped drop another drop.
#[test]
fn a_kept_index_or_key_does_not_hold_back_another() {
    let table = |rest: &str| format!("CREATE TABLE t (n int NOT NULL); {rest}");
    let index = |name: &str| format!("CREATE UNIQUE INDEX {name} ON t (n);");
    let key = |name: &str, kind: &str| format!("ALTER TABLE t ADD CONSTRAINT {name} {kind} (n);");
    let both = [index("i"), key("k", "UNIQUE")].concat();
    // What the target has, what is desired, the skipped kind, and the only statement left.
    let cases = [
        (key("k", "UNIQUE"), key("p", "PRIMARY KEY"), ChangeKind::DropConstraint, "ALTER TABLE public.t ADD CONSTRAINT p PRIMARY KEY (n)"),
        (key("p", "PRIMARY KEY"), key("k", "UNIQUE"), ChangeKind::DropConstraint, "ALTER TABLE public.t ADD CONSTRAINT k UNIQUE (n)"),
        (key("k", "UNIQUE"), index("i"), ChangeKind::DropConstraint, "CREATE UNIQUE INDEX i ON public.t USING btree (n)"),
        (index("i"), key("k", "UNIQUE"), ChangeKind::DropIndex, "ALTER TABLE public.t ADD CONSTRAINT k UNIQUE (n)"),
        (String::new(), both.clone(), ChangeKind::AddConstraint, "CREATE UNIQUE INDEX i ON public.t USING btree (n)"),
        (String::new(), both.clone(), ChangeKind::CreateIndex, "ALTER TABLE public.t ADD CONSTRAINT k UNIQUE (n)"),
        (both.clone(), String::new(), ChangeKind::DropConstraint, "DROP INDEX public.i"),
        (both, String::new(), ChangeKind::DropIndex, "ALTER TABLE public.t DROP CONSTRAINT k"),
    ];
    for (from, to, kind, left) in cases {
        let out = diff(&table(&from), &table(&to), &[kind]);
        assert_eq!(out.plan.statements, [left], "{from} -> {to}, {kind} skipped: {:?}", shown(&out.skipped));
        assert_eq!(out.skipped.len(), 1, "{from} -> {to}, {kind} skipped: {:?}", shown(&out.skipped));
    }
}

/// A replica identity is reset for its changed index only if it is set again.
#[test]
fn a_kept_index_keeps_the_replica_identity() {
    let schema = |columns: &str| {
        format!(
            "CREATE TABLE t (a int NOT NULL, b int NOT NULL); \
             CREATE UNIQUE INDEX t_i ON t ({columns}); \
             ALTER TABLE t REPLICA IDENTITY USING INDEX t_i;"
        )
    };
    for kind in [ChangeKind::DropIndex, ChangeKind::CreateIndex, ChangeKind::AlterReplicaIdentity] {
        let out = diff(&schema("a"), &schema("a, b"), &[kind]);
        let sql = out.plan.to_sql();
        assert!(!sql.contains("REPLICA IDENTITY"), "{kind} skipped:\n{sql}");
    }
}

/// The plan from `from` to `to` with `kinds` skipped, the names of the constraints and
/// indexes it leaves, and whether the replica identity is an index. It is planned and applied twice.
fn left_after(from: &str, to: &str, kinds: &[ChangeKind]) -> (String, Vec<String>, bool) {
    let t = Tmp::new();
    let db = TestDb::new();
    db.connect().batch(from).expect("load target");
    let (shadow, _keep) = shadow();
    let desired = t.sql("to.sql", to);
    let req = PlanApplyRequest { target: db.conninfo.clone(), desired, shadow, options: skipping(kinds), verify: false };
    let sql = api::schema_plan_apply(&req).expect("plan").plan.to_sql();
    for _ in 0..2 {
        let out = api::schema_plan_apply(&req).unwrap_or_else(|e| panic!("{kinds:?} skipped: {e}\n{sql}"));
        pgmig::apply(&db.conninfo, &out.plan).unwrap_or_else(|e| panic!("{kinds:?} skipped: {e}\n{sql}"));
    }
    let query = "SELECT conname FROM pg_constraint WHERE conrelid = 'public.t'::regclass AND contype <> 'n' \
                 UNION SELECT c.relname FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = 'public.t'::regclass ORDER BY 1";
    let names = db.connect().query(query).expect("names").into_iter().filter_map(|mut r| r.remove(0)).collect();
    let identity = "SELECT relreplident::text FROM pg_class WHERE oid = 'public.t'::regclass";
    let identity = db.connect().query(identity).expect("identity") == [[Some("i".to_owned())]];
    (sql, names, identity)
}

/// A table has one primary key: a new one waits for the old one to go.
#[test]
fn a_primary_key_is_not_added_beside_a_kept_one() {
    let schema = |result: &str, key: &str, partitioned: &str| {
        format!(
            "CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
             CREATE TABLE t (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED NOT NULL, CONSTRAINT {key}) {partitioned};"
        )
    };
    let (old, new) = ("p PRIMARY KEY (id, g)", "p2 PRIMARY KEY (id)");
    for partitioned in ["", "PARTITION BY RANGE (id)"] {
        for kind in [ChangeKind::DropFunction, ChangeKind::CreateFunction, ChangeKind::DropConstraint] {
            let (sql, names, _) = left_after(&schema("int", old, partitioned), &schema("bigint", new, partitioned), &[kind]);
            assert_eq!(names, ["p"], "{kind} skipped:\n{sql}");
        }
        let (sql, names, _) = left_after(&schema("int", old, partitioned), &schema("bigint", new, partitioned), &[]);
        assert_eq!(names, ["p2"], "{sql}");
        // No function: the key moves to another column.
        let (sql, names, _) = left_after(&schema("int", old, partitioned), &schema("int", new, partitioned), &[ChangeKind::DropConstraint]);
        assert_eq!(names, ["p"], "{sql}");
    }
}

/// A key, check or index that did not use the recreated function stays when the one that replaces it, which does, is
/// skipped.
#[test]
fn what_starts_to_use_a_recreated_function_does_not_lose_the_old_one() {
    let schema = |result: &str, table: &str, rest: &str| {
        format!(
            "CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
             CREATE TABLE t (id int NOT NULL, n int, m int, g int GENERATED ALWAYS AS (f(n)) STORED NOT NULL{table}); {rest}"
        )
    };
    // What the target has, what is desired, in the table and after it, and the names before and after.
    let cases = [
        (", CONSTRAINT p PRIMARY KEY (id)", "", ", CONSTRAINT p2 PRIMARY KEY (id, g)", "", "p", "p2"),
        (", CHECK (n > 0)", "", ", CHECK (f(n) > m)", "", "t_n_check", "t_check"),
        ("", "CREATE UNIQUE INDEX i ON t (id);", "", "CREATE UNIQUE INDEX i2 ON t (id, g);", "i", "i2"),
    ];
    for (table, rest, new_table, new_rest, old, new) in cases {
        let (from, to) = (schema("int", table, rest), schema("bigint", new_table, new_rest));
        for kind in [ChangeKind::DropFunction, ChangeKind::CreateFunction] {
            let (sql, names, _) = left_after(&from, &to, &[kind]);
            assert_eq!(names, [old], "{kind} skipped:\n{sql}");
        }
        let (sql, names, _) = left_after(&from, &to, &[]);
        assert_eq!(names, [new], "{sql}");
    }
}

/// What a kept constraint or index is in the way of: `from`, `to`, the kind that drops it, its name, and the statement
/// that Postgres refuses while it is there.
type InTheWay<'a> = (&'a str, &'a str, ChangeKind, &'a str, &'a str);

/// With the function's change skipped, or the drop of what is in the way, that stays and so does what needs it gone.
fn what_is_in_the_way_holds_back(cases: &[InTheWay]) {
    let function = |result: &str| format!("CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; ");
    for (from, to, dropped, kept, held) in cases {
        let (from, to) = (function("int") + from, function("bigint") + to);
        for kind in [ChangeKind::DropFunction, ChangeKind::CreateFunction, *dropped] {
            let (sql, names, _) = left_after(&from, &to, &[kind]);
            assert!(names.iter().any(|n| n == kept), "{kind} skipped, {names:?}:\n{to}\n{sql}");
            assert!(!sql.contains(held), "{kind} skipped:\n{to}\n{sql}");
        }
        let (sql, names, _) = left_after(&from, &to, &[]);
        assert!(!names.iter().any(|n| n == kept) && sql.contains(held), "{names:?}:\n{to}\n{sql}");
    }
}

#[test]
fn a_kept_check_keeps_the_type_of_its_columns() {
    use ChangeKind::DropConstraint;
    let held = "ALTER COLUMN n TYPE";
    let to = "CREATE TABLE t (n text, m int, CONSTRAINT ck2 CHECK (f(m) > 0));";
    what_is_in_the_way_holds_back(&[
        ("CREATE TABLE t (n int, m int, CONSTRAINT ck CHECK (n > 0));", to, DropConstraint, "ck", held),
        ("CREATE TABLE t (n int, m int, CONSTRAINT ck CHECK (f(n) > 0));", to, DropConstraint, "ck", held),
        // What needs the new type waits with it.
        (
            "CREATE TABLE t (n int DEFAULT 1, m int, CONSTRAINT ck CHECK (n > 0));",
            "CREATE TABLE t (n text DEFAULT 'q', m int, CONSTRAINT ck2 CHECK (f(m) > 0)); ALTER TABLE t ALTER n SET STORAGE EXTERNAL;",
            DropConstraint,
            "ck",
            held,
        ),
    ]);
}

#[test]
fn a_kept_index_keeps_the_type_of_its_columns() {
    use ChangeKind::DropIndex;
    let (held, to_index) = ("ALTER COLUMN n TYPE", "CREATE TABLE t (n text, m int); CREATE INDEX i2 ON t (f(m));");
    what_is_in_the_way_holds_back(&[
        ("CREATE TABLE t (n int, m int); CREATE INDEX i ON t (m) WHERE n > 0;", to_index, DropIndex, "i", held),
        ("CREATE TABLE t (n int, m int); CREATE INDEX i ON t ((n + 1));", to_index, DropIndex, "i", held),
    ]);
    // Postgres builds a plain index again.
    let function = |result: &str| format!("CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; ");
    let from = function("int") + "CREATE TABLE t (n int, m int); CREATE INDEX i ON t (n);";
    let (sql, names, _) = left_after(&from, &(function("bigint") + to_index), &[ChangeKind::DropFunction]);
    assert!(names == ["i"] && sql.contains(held), "{names:?}\n{sql}");
}

#[test]
fn a_kept_check_or_index_keeps_the_enum_it_uses() {
    use ChangeKind::{DropConstraint, DropIndex};
    let (held, to) = ("DROP TYPE public.mood", "CREATE TABLE t (n mood, m int, CONSTRAINT ck2 CHECK (f(m) > 0));");
    let to = format!("CREATE TYPE mood AS ENUM ('a'); {to}");
    let from = |rest: &str| format!("CREATE TYPE mood AS ENUM ('a', 'b'); {rest}");
    let check = from("CREATE TABLE t (n mood, m int, CONSTRAINT ck CHECK (n <> 'b'));");
    let index = from("CREATE TABLE t (n mood, m int); CREATE INDEX i ON t (m) WHERE n = 'b';");
    let alone = from("CREATE TABLE t (s text, m int, CONSTRAINT ck CHECK (s::mood <> 'b'));");
    what_is_in_the_way_holds_back(&[
        (&check, &to, DropConstraint, "ck", held),
        (&index, "CREATE TYPE mood AS ENUM ('a'); CREATE TABLE t (n mood, m int); CREATE INDEX i2 ON t (f(m));", DropIndex, "i", held),
        // Used by the check alone.
        (&alone, "CREATE TABLE t (s text, m int, CONSTRAINT ck2 CHECK (f(m) > 0));", DropConstraint, "ck", held),
    ]);
}

#[test]
fn a_kept_foreign_key_or_exclusion_holds_back_what_it_refuses() {
    use ChangeKind::DropConstraint;
    let from = "CREATE TABLE o (a int PRIMARY KEY, b int UNIQUE); \
                CREATE TABLE t (n int, m int, g int GENERATED ALWAYS AS (f(m)) STORED, CONSTRAINT k FOREIGN KEY (n) REFERENCES o (a));";
    what_is_in_the_way_holds_back(&[
        (
            from,
            "CREATE TABLE o (a text PRIMARY KEY, b int UNIQUE); \
             CREATE TABLE t (n int, m int, g int GENERATED ALWAYS AS (f(m)) STORED, CONSTRAINT k2 FOREIGN KEY (g) REFERENCES o (b));",
            DropConstraint,
            "k",
            "ALTER COLUMN a TYPE",
        ),
        (
            from,
            "CREATE UNLOGGED TABLE o (a int PRIMARY KEY, b int UNIQUE); CREATE TABLE o2 (b int UNIQUE); \
             CREATE TABLE t (n int, m int, g int GENERATED ALWAYS AS (f(m)) STORED, CONSTRAINT k2 FOREIGN KEY (g) REFERENCES o2 (b));",
            DropConstraint,
            "k",
            "SET UNLOGGED",
        ),
    ]);
    // pgmem does not say which functions an exclusion constraint calls (tinkworks/pgmem#527).
    if postgres_dsn().is_some() {
        what_is_in_the_way_holds_back(&[(
            "CREATE TABLE t (n int, m int, CONSTRAINT x EXCLUDE (m WITH =) WHERE (n > 0));",
            "CREATE TABLE t (n text, m int, CONSTRAINT x2 EXCLUDE (f(m) WITH =));",
            DropConstraint,
            "x",
            "ALTER COLUMN n TYPE",
        )]);
    }
}

#[test]
fn a_kept_check_holds_back_partitions_and_their_parents() {
    use ChangeKind::DropConstraint;
    let attach = "ATTACH PARTITION";
    what_is_in_the_way_holds_back(&[
        (
            "CREATE TABLE t (id int, m int, CONSTRAINT ck CHECK (id > 0)) PARTITION BY RANGE (id); CREATE TABLE p (id int, m int);",
            "CREATE TABLE t (id int, m int, CONSTRAINT ck2 CHECK (f(m) > 0)) PARTITION BY RANGE (id); \
             CREATE TABLE p PARTITION OF t FOR VALUES FROM (1) TO (10);",
            DropConstraint,
            "ck",
            attach,
        ),
        // To a partition of the table.
        (
            "CREATE TABLE t (id int, m int, CONSTRAINT ck CHECK (id > 0)) PARTITION BY RANGE (id); \
             CREATE TABLE s PARTITION OF t FOR VALUES FROM (1) TO (99) PARTITION BY RANGE (id); CREATE TABLE p (id int, m int);",
            "CREATE TABLE t (id int, m int, CONSTRAINT ck2 CHECK (f(m) > 0)) PARTITION BY RANGE (id); \
             CREATE TABLE s PARTITION OF t FOR VALUES FROM (1) TO (99) PARTITION BY RANGE (id); \
             CREATE TABLE p PARTITION OF s FOR VALUES FROM (1) TO (10);",
            DropConstraint,
            "ck",
            attach,
        ),
        // The check is the partition's, the type its parent's.
        (
            "CREATE TABLE r (id int, n int, m int) PARTITION BY RANGE (id); \
             CREATE TABLE t PARTITION OF r (CONSTRAINT ck CHECK (n > 0)) FOR VALUES FROM (1) TO (10);",
            "CREATE TABLE r (id int, n text, m int) PARTITION BY RANGE (id); \
             CREATE TABLE t PARTITION OF r (CONSTRAINT ck2 CHECK (f(m) > 0)) FOR VALUES FROM (1) TO (10);",
            DropConstraint,
            "ck",
            "ALTER COLUMN n TYPE",
        ),
    ]);
}

/// The schema the target has and the desired one, the kinds skipped, and the codes the table then has.
type Replaced<'a> = (&'a (String, String), &'a [ChangeKind], &'a [&'a str]);

/// A declared row replaced under another key is not deleted while a skipped change keeps the new one out.
#[test]
fn declared_rows_are_not_deleted_without_their_replacements() {
    use ChangeKind::{AlterColumnType, DropFunction, InsertRows};
    let function = |result: &str| format!("CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; ");
    let table = |name: &str, check: &str| format!("CREATE TABLE c (code text PRIMARY KEY, name {name}{check}); ");
    let declared = |schema: String, rows: &str| format!("-- pgmig:data sync public.c key (code)\n{schema}INSERT INTO c VALUES {rows};");
    let replaced = "('GB', 'Britain'), ('FR', 'France')";
    let plain = (table("varchar(20)", ""), table("text", ""));
    // With the function's change skipped, the check stays, and so does the column's type.
    let checked = (
        function("int") + &table("varchar(20)", ", CONSTRAINT ck CHECK (f(length(name)) > 0)"),
        function("bigint") + &table("text", ", CONSTRAINT ck2 CHECK (f(length(name)) > 1)"),
    );
    let cases: [Replaced; 5] = [
        (&plain, &[AlterColumnType], &["FR", "UK"]),
        (&checked, &[DropFunction], &["FR", "UK"]),
        // The inserts are what is skipped: the rows that are not declared go.
        (&plain, &[InsertRows], &["FR"]),
        (&plain, &[], &["FR", "GB"]),
        (&checked, &[], &["FR", "GB"]),
    ];
    for ((from, to), kinds, want) in cases {
        let t = Tmp::new();
        let db = TestDb::new();
        db.connect().batch(&format!("{from}INSERT INTO c VALUES ('UK', 'Britain'), ('FR', 'France');")).expect("load target");
        let (shadow, _keep) = shadow();
        let desired = t.sql("to.sql", &declared(to.clone(), replaced));
        let req = PlanApplyRequest { target: db.conninfo.clone(), desired, shadow, options: skipping(kinds), verify: false };
        for _ in 0..2 {
            let out = api::schema_plan_apply(&req).unwrap_or_else(|e| panic!("{kinds:?} skipped: {e}"));
            pgmig::apply(&db.conninfo, &out.plan).unwrap_or_else(|e| panic!("{kinds:?} skipped: {e}\n{}", out.plan.to_sql()));
            let codes = db.connect().query("SELECT code FROM c ORDER BY 1").expect("rows");
            let codes: Vec<String> = codes.into_iter().filter_map(|mut r| r.remove(0)).collect();
            assert_eq!(codes, want, "{kinds:?} skipped:\n{}", out.plan.to_sql());
        }
    }
}

/// A schema with `{name}` for the changed column's definition and `{f}` for the function's result, and rows of `c`,
/// where `GB` replaces `UK`.
struct HeldBack {
    skip: &'static [ChangeKind],
    from: &'static str,
    to: &'static str,
    /// Whether there is a declared table `p` too, where 3 replaces 1.
    parents: bool,
    /// What must be reported as skipped because of the delete on `c`.
    held: &'static str,
}

/// A declared row's delete that waits holds back the delete of the row it references: that would fail, or cascade.
#[test]
fn a_waiting_delete_of_declared_rows_keeps_the_rows_they_reference() {
    use ChangeKind::{AlterColumnType, DropConstraint, DropFunction, DropTable};
    check_held_back(&[
        HeldBack {
            skip: &[AlterColumnType],
            from: "CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES p); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES p); \
             INSERT INTO c VALUES ('GB', 'B', 3), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        HeldBack {
            skip: &[AlterColumnType],
            from: "CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES p ON DELETE CASCADE); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES p ON DELETE CASCADE); \
             INSERT INTO c VALUES ('GB', 'B', 3), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        // The column's type stays for a check, which stays for its function.
        HeldBack {
            skip: &[DropFunction],
            from: "CREATE FUNCTION f(x int) RETURNS {f} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES p ON DELETE CASCADE, CONSTRAINT ck CHECK (f(length(name)) > 0)); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE FUNCTION f(x int) RETURNS {f} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES p ON DELETE CASCADE, CONSTRAINT ck2 CHECK (f(length(name)) > 1)); \
             INSERT INTO c VALUES ('GB', 'B', 3), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        // Through a table whose rows are not declared, where the parent's delete cascades.
        HeldBack {
            skip: &[AlterColumnType],
            from: "CREATE TABLE m (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); \
             INSERT INTO m VALUES (1), (2); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES m ON DELETE CASCADE); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE m (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES m ON DELETE CASCADE); \
             INSERT INTO m VALUES (2); INSERT INTO c VALUES ('GB', 'B', 2), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        // The foreign key is to go, and stays.
        HeldBack {
            skip: &[AlterColumnType, DropConstraint],
            from: "CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES p ON DELETE CASCADE); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text PRIMARY KEY, {name}, pid int); \
             INSERT INTO c VALUES ('GB', 'B', 3), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        // It stays, and the table in between cascades.
        HeldBack {
            skip: &[AlterColumnType, DropConstraint],
            from: "CREATE TABLE m (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); \
             INSERT INTO m VALUES (1), (2); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES m ON DELETE CASCADE); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE m (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int); \
             INSERT INTO c VALUES ('GB', 'B', 2), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        // The one of the table in between is to go, and stays.
        HeldBack {
            skip: &[AlterColumnType, DropConstraint],
            from: "CREATE TABLE m (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); \
             INSERT INTO m VALUES (1), (2); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES m ON DELETE CASCADE); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE m (id int PRIMARY KEY); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES m ON DELETE CASCADE); \
             INSERT INTO m VALUES (2); INSERT INTO c VALUES ('GB', 'B', 2), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        // Two that stay, with one between them that does not change.
        HeldBack {
            skip: &[AlterColumnType, DropConstraint],
            from: "CREATE TABLE m0 (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); \
             CREATE TABLE m1 (id int PRIMARY KEY REFERENCES m0 ON DELETE CASCADE); \
             CREATE TABLE m (id int PRIMARY KEY REFERENCES m1 ON DELETE CASCADE); \
             INSERT INTO m0 VALUES (1), (2); INSERT INTO m1 VALUES (1), (2); INSERT INTO m VALUES (1), (2); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES m ON DELETE CASCADE); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE m0 (id int PRIMARY KEY); \
             CREATE TABLE m1 (id int PRIMARY KEY REFERENCES m0 ON DELETE CASCADE); \
             CREATE TABLE m (id int PRIMARY KEY REFERENCES m1 ON DELETE CASCADE); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int); \
             INSERT INTO c VALUES ('GB', 'B', 2), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
        // The table in between is to go, and stays with its foreign key.
        HeldBack {
            skip: &[AlterColumnType, DropConstraint, DropTable],
            from: "CREATE TABLE m (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); \
             INSERT INTO m VALUES (1), (2); \
             CREATE TABLE c (code text PRIMARY KEY, {name}, pid int REFERENCES m ON DELETE CASCADE); \
             INSERT INTO c VALUES ('UK', 'B', 1), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text PRIMARY KEY, {name}, pid int); \
             INSERT INTO c VALUES ('GB', 'B', 2), ('FR', 'F', 2);",
            parents: true,
            held: "delete_rows public.p",
        },
    ]);
}

/// What the case is, the schemas (from, to), the kinds skipped, the table whose delete can wait, and whether it does.
type Moved<'a> = (&'a str, (String, String), &'a [ChangeKind], &'a str, bool);

/// A declared row whose update waits still references its old parent, whose delete would fail, or take the row along.
#[test]
fn a_waiting_update_of_a_declared_row_keeps_the_parent_it_was_to_leave() {
    use ChangeKind::{AlterColumnType, DropConstraint};
    let parents = (
        "CREATE TABLE p (id int PRIMARY KEY); INSERT INTO p VALUES (1), (2); ",
        "CREATE TABLE p (id int PRIMARY KEY); INSERT INTO p VALUES (2); ",
    );
    let table = |name: &str, rest: &str| format!("CREATE TABLE c (code text PRIMARY KEY, name {name}, {rest}; ");
    let both = |rest: &str, from: &str, to: &str| {
        (
            format!("{}{}INSERT INTO c VALUES {from};", parents.0, table("varchar(20)", rest)),
            format!("{}{}INSERT INTO c VALUES {to};", parents.1, table("text", rest)),
        )
    };
    let moved = |rest: &str| both(rest, "('FR', 'F', 1)", "('FR', 'F2', 2)");
    let middle = "CREATE TABLE m (id int PRIMARY KEY REFERENCES p ON DELETE CASCADE); INSERT INTO m VALUES (1), (2); ";
    let through = moved("pid int REFERENCES m ON DELETE CASCADE)");
    let through = (
        through.0.replace("CREATE TABLE c", &format!("{middle}CREATE TABLE c")),
        through.1.replace("CREATE TABLE c", &format!("{}CREATE TABLE c", middle.replace("(1), ", ""))),
    );
    let key = "pid int REFERENCES p ON DELETE CASCADE)";
    let dropped = (moved(key).0, moved("pid int)").1);
    let renamed = (dropped.0.replace("pid", "old_pid"), format!("-- pgmig:rename column public.c.old_pid pid\n{}", dropped.1));
    let partitioned = |key: &str| moved(&format!("pid int{key}) PARTITION BY LIST (code); CREATE TABLE c1 PARTITION OF c DEFAULT"));
    let of_partition = moved(
        "pid int) PARTITION BY LIST (code); CREATE TABLE c1 PARTITION OF c (FOREIGN KEY (pid) REFERENCES p ON DELETE CASCADE) DEFAULT",
    );
    let itself = both(
        "up text REFERENCES c ON DELETE CASCADE)",
        "('A', 'a', NULL), ('B', 'b', NULL), ('FR', 'F', 'A')",
        "('B', 'b', NULL), ('FR', 'F2', 'B')",
    );
    let computed =
        both("n int, pid int GENERATED ALWAYS AS (n + 0) STORED REFERENCES p ON DELETE CASCADE)", "('FR', 'F', 1)", "('FR', 'F2', 2)");
    let computed = (
        computed.0.replace("INTO c VALUES", "INTO c (code, name, n) VALUES"),
        computed.1.replace("INTO c VALUES", "INTO c (code, name, n) VALUES"),
    );
    let cases: [Moved; 12] = [
        ("cascade", moved(key), &[AlterColumnType], "p", true),
        ("refused", moved("pid int REFERENCES p)"), &[AlterColumnType], "p", true),
        ("through a table in between", through, &[AlterColumnType], "p", true),
        ("a key that is to go and stays", dropped.clone(), &[AlterColumnType, DropConstraint], "p", true),
        ("a renamed column", renamed, &[AlterColumnType, DropConstraint], "p", true),
        ("a key that goes", dropped, &[AlterColumnType], "p", false),
        ("partitioned", partitioned(" REFERENCES p ON DELETE CASCADE"), &[AlterColumnType], "p", true),
        ("a partition's key", of_partition, &[AlterColumnType], "p", true),
        ("its own table", itself, &[AlterColumnType], "c", true),
        ("a generated column", computed, &[AlterColumnType], "p", true),
        // The row references no parent that goes.
        ("the parent stays", both(key, "('FR', 'F', 2)", "('FR', 'F2', 2)"), &[AlterColumnType], "p", false),
        ("no parent yet", both(key, "('FR', 'F', NULL)", "('FR', 'F2', 2)"), &[AlterColumnType], "p", false),
    ];
    for (what, (from, to), skip, parent, waits) in cases {
        let to = format!("-- pgmig:data sync public.p key (id)\n-- pgmig:data sync public.c key (code)\n{to}");
        for skip in [skip, &[]] {
            let t = Tmp::new();
            let db = TestDb::new();
            db.connect().batch(&from).unwrap_or_else(|e| panic!("{what}: {e}"));
            let (shadow, _keep) = shadow();
            let options = skipping(skip);
            let req = PlanApplyRequest { target: db.conninfo.clone(), desired: t.sql("to.sql", &to), shadow, options, verify: false };
            for run in 0..2 {
                let out = api::schema_plan_apply(&req).unwrap_or_else(|e| panic!("{what}, {skip:?} skipped: {e}"));
                let plan = format!("{what}, {skip:?} skipped:\n{}", out.plan.to_sql());
                pgmig::apply(&db.conninfo, &out.plan).unwrap_or_else(|e| panic!("{e}\n{plan}"));
                let rows = db.connect().query("SELECT name FROM c WHERE code = 'FR'").expect("rows");
                let name = if skip.is_empty() { "F2" } else { "F" };
                assert_eq!(rows, [[Some(name.to_owned())]], "{plan}");
                let shown = shown(&out.skipped);
                let held = format!("delete_rows public.{parent} (because update_row public.c is skipped)");
                // A delete that does not wait is done in the first run.
                assert_eq!(shown.contains(&held), waits && !skip.is_empty(), "{plan}\n{shown:#?}");
                let deletes = out.plan.to_sql().contains(&format!("DELETE FROM public.{parent} "));
                assert_eq!(deletes, run == 0 && (skip.is_empty() || !waits), "{plan}");
            }
        }
    }
}

/// What makes the rows unique waits with the delete: it can hold only once they are gone.
#[test]
fn a_waiting_delete_of_declared_rows_holds_back_a_new_unique_key() {
    use ChangeKind::AlterColumnType;
    check_held_back(&[
        HeldBack {
            skip: &[AlterColumnType],
            from: "CREATE TABLE c (code text PRIMARY KEY, {name}, k int); \
             INSERT INTO c VALUES ('UK', 'B', 2), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text PRIMARY KEY, {name}, k int, CONSTRAINT c_k UNIQUE (k)); \
             INSERT INTO c VALUES ('GB', 'B', 1), ('FR', 'F', 2);",
            parents: false,
            held: "add_constraint public.c.c_k",
        },
        HeldBack {
            skip: &[AlterColumnType],
            from: "CREATE TABLE c (code text UNIQUE, {name}, k int NOT NULL); \
             INSERT INTO c VALUES ('UK', 'B', 2), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text UNIQUE, {name}, k int NOT NULL, CONSTRAINT c_pk PRIMARY KEY (k)); \
             INSERT INTO c VALUES ('GB', 'B', 1), ('FR', 'F', 2);",
            parents: false,
            held: "add_constraint public.c.c_pk",
        },
        HeldBack {
            skip: &[AlterColumnType],
            from: "CREATE TABLE c (code text PRIMARY KEY, {name}, k int); \
             INSERT INTO c VALUES ('UK', 'B', 2), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text PRIMARY KEY, {name}, k int); CREATE UNIQUE INDEX c_k ON c (k); \
             INSERT INTO c VALUES ('GB', 'B', 1), ('FR', 'F', 2);",
            parents: false,
            held: "create_index",
        },
        // On the partition that holds the row.
        HeldBack {
            skip: &[AlterColumnType],
            from: "CREATE TABLE c (code text PRIMARY KEY, {name}, k int) PARTITION BY RANGE (code); \
             CREATE TABLE c1 PARTITION OF c DEFAULT; INSERT INTO c VALUES ('UK', 'B', 2), ('FR', 'F', 2);",
            to: "CREATE TABLE c (code text PRIMARY KEY, {name}, k int) PARTITION BY RANGE (code); \
             CREATE TABLE c1 PARTITION OF c DEFAULT; CREATE UNIQUE INDEX c1_k ON c1 (k); \
             INSERT INTO c VALUES ('GB', 'B', 1), ('FR', 'F', 2);",
            parents: false,
            held: "create_index",
        },
    ]);
}

/// Each plan applies, twice, and `UK` stays with what it references. With nothing skipped, or only the inserts, it goes.
fn check_held_back(cases: &[HeldBack]) {
    let fill = |sql: &str, name: &str, result: &str| sql.replace("{name}", name).replace("{f}", result);
    for case in cases {
        let (old, new, data) = if case.parents {
            (
                "CREATE TABLE p (id int PRIMARY KEY); INSERT INTO p VALUES (1), (2);",
                "CREATE TABLE p (id int PRIMARY KEY); INSERT INTO p VALUES (2), (3);",
                "-- pgmig:data sync public.p key (id)\n",
            )
        } else {
            ("", "", "")
        };
        let from = format!("{old}{}", fill(case.from, "name varchar(20)", "int"));
        let to = format!("{data}-- pgmig:data sync public.c key (code)\n{new}{}", fill(case.to, "name text", "bigint"));
        for skip in [case.skip, &[], &[ChangeKind::InsertRows]] {
            let t = Tmp::new();
            let db = TestDb::new();
            db.connect().batch(&from).expect("load target");
            let (shadow, _keep) = shadow();
            let options = skipping(skip);
            let req = PlanApplyRequest { target: db.conninfo.clone(), desired: t.sql("to.sql", &to), shadow, options, verify: false };
            let column =
                |sql: &str| -> Vec<String> { db.connect().query(sql).expect("rows").into_iter().filter_map(|mut r| r.remove(0)).collect() };
            for _ in 0..2 {
                let out = api::schema_plan_apply(&req).unwrap_or_else(|e| panic!("{skip:?} skipped:\n{to}\n{e}"));
                let plan = format!("{skip:?} skipped:\n{to}\n{}", out.plan.to_sql());
                pgmig::apply(&db.conninfo, &out.plan).unwrap_or_else(|e| panic!("{e}\n{plan}"));
                let codes = column("SELECT code FROM c ORDER BY 1");
                if skip != case.skip {
                    assert!(!codes.contains(&"UK".to_owned()), "{plan}");
                    continue;
                }
                assert_eq!(codes, ["FR", "UK"], "{plan}");
                if case.parents {
                    assert_eq!(column("SELECT id FROM p ORDER BY 1"), ["1", "2", "3"], "{plan}");
                }
                let shown = shown(&out.skipped);
                let held = |s: &String| s.starts_with(case.held) && s.ends_with("(because delete_rows public.c is skipped)");
                assert!(shown.iter().any(held), "{plan}\n{shown:#?}");
            }
        }
    }
}

/// A function given another argument type or name is another function: what called the old one stays while the new
/// one is not created, and so does the old one.
#[test]
fn what_calls_a_replaced_function_is_not_lost_to_a_rename() {
    let schema = |function: &str, rest: &str| {
        format!("CREATE FUNCTION {function} RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 1'; CREATE TABLE t (n int); {rest}")
    };
    let check = |name: &str, call: &str| format!("ALTER TABLE t ADD CONSTRAINT {name} CHECK ({call}(n) > 0);");
    let index = |name: &str, call: &str| format!("CREATE UNIQUE INDEX {name} ON t ({call}(n));");
    for (function, call) in [("f(x bigint)", "f"), ("h(x int)", "h")] {
        for (from, to, kept) in [(check("ck", "f"), check("ck2", call), "ck"), (index("i", "f"), index("i2", call), "i")] {
            let (from, to) = (schema("f(x int)", &from), schema(function, &to));
            let (sql, names, _) = left_after(&from, &to, &[ChangeKind::CreateFunction]);
            assert_eq!(names, [kept], "{to}:\n{sql}");
            assert!(!sql.contains("DROP "), "{to}:\n{sql}");
            // The user's own skip of the add says nothing about the old one. Only with another name: pgmem prints
            // the call of `f(bigint)` without its cast, so like that of `f(int)` (tinkworks/pgmem#413).
            if call == "h" {
                let sql = diff(&from, &to, &[ChangeKind::AddConstraint, ChangeKind::CreateIndex]).plan.to_sql();
                assert!(sql.contains("DROP FUNCTION"), "{to}:\n{sql}");
            }
        }
    }
}

/// The replica identity's index is renamed as the column it is on goes and comes back.
#[test]
fn a_renamed_replica_identity_index_of_a_recreated_column_is_set() {
    let schema = |result: &str, index: &str| {
        format!(
            "CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
             CREATE TABLE t (n int, g int GENERATED ALWAYS AS (f(n)) STORED NOT NULL); \
             CREATE UNIQUE INDEX {index} ON t (g); \
             ALTER TABLE t REPLICA IDENTITY USING INDEX {index};"
        )
    };
    let (from, to) = (schema("int", "i"), schema("bigint", "i2"));
    let (sql, names, identity) = left_after(&from, &to, &[]);
    assert!(names == ["i2"] && identity, "{names:?}\n{sql}");
    let kinds = [ChangeKind::DropFunction, ChangeKind::CreateFunction, ChangeKind::DropIndex, ChangeKind::CreateIndex];
    for kind in kinds.into_iter().chain([ChangeKind::DropColumn, ChangeKind::AddColumn, ChangeKind::AlterReplicaIdentity]) {
        let (sql, names, identity) = left_after(&from, &to, &[kind]);
        assert!(names.contains(&"i".to_owned()) && identity, "{kind} skipped: {names:?}\n{sql}");
    }
}

/// A check that goes for its function and comes back does not hide the rename of a key.
#[test]
fn a_key_is_renamed_beside_a_check_that_calls_a_recreated_function() {
    let schema = |result: &str, key: &str| {
        format!(
            "CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; \
             CREATE TABLE t (id int CONSTRAINT {key} PRIMARY KEY, n int CONSTRAINT t_check CHECK (f(n) > 0));"
        )
    };
    for skip in [&[][..], &[ChangeKind::DropFunction]] {
        let sql = diff(&schema("int", "old_pk"), &schema("bigint", "new_pk"), skip).plan.to_sql();
        assert!(sql.contains("RENAME CONSTRAINT old_pk TO new_pk"), "{skip:?} skipped:\n{sql}");
        assert!(!sql.contains("PRIMARY KEY"), "{skip:?} skipped:\n{sql}");
        assert_eq!(sql.contains("ADD CONSTRAINT t_check"), skip.is_empty(), "{skip:?} skipped:\n{sql}");
    }
}

/// A check, default and index of a dropped table that go before it stay with it.
#[test]
fn a_kept_table_keeps_what_calls_a_dropped_function() {
    let from = "CREATE TYPE pair AS (a int, b int); \
                CREATE FUNCTION h(x pair) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 1'; \
                CREATE TABLE gone (a pair CONSTRAINT gone_check CHECK (h(a) > 0)); \
                CREATE INDEX gone_h ON gone (h(a));";
    let out = diff(from, "", &[ChangeKind::DropTable]);
    assert!(out.plan.to_sql().is_empty(), "{}", out.plan.to_sql());
    // They go with the table, whatever their kind.
    let out = diff(from, "", &[ChangeKind::DropConstraint, ChangeKind::DropIndex]);
    assert!(shown(&out.skipped).is_empty(), "{:?}", shown(&out.skipped));
}

/// The plan from `from` to `to`, where `f` returns another type, with the function's change skipped, with the generated
/// column's, and with nothing skipped: `held` is only in the last. A server before 18 has no names to hold.
fn a_kept_not_null_holds(from: &str, to: &str, held: &[&str]) {
    let function = |result: &str| format!("CREATE FUNCTION f(x int) RETURNS {result} LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'; ");
    let (from, to) = (function("int") + from, function("bigint") + to);
    let version = TestDb::new().connect().query("SELECT current_setting('server_version_num')::int >= 180000").expect("version");
    let named = version == [[Some("t".to_owned())]];
    for kinds in [&[ChangeKind::DropFunction][..], &[ChangeKind::DropColumn], &[]] {
        let (sql, _, _) = left_after(&from, &to, kinds);
        for statement in held.iter().filter(|_| named) {
            assert_eq!(sql.contains(statement), kinds.is_empty(), "{statement}, {kinds:?} skipped:\n{to}\n{sql}");
        }
    }
}

/// A generated column that stays keeps the name of its `NOT NULL`: what was to take it waits, also the next in line.
#[test]
fn a_kept_generated_column_keeps_the_name_of_its_not_null() {
    let table = |n: &str, rest: &str| {
        format!("CREATE TABLE t (id int NOT NULL, n int {n}, h int, g int GENERATED ALWAYS AS (f(n)) STORED NOT NULL{rest});")
    };
    a_kept_not_null_holds(&table("", ""), &table("CONSTRAINT t_g_not_null CHECK (n > 0)", ""), &["ADD CONSTRAINT t_g_not_null CHECK"]);
    a_kept_not_null_holds(
        &table("NOT NULL", ""),
        &table("CONSTRAINT t_g_not_null NOT NULL", ", CONSTRAINT t_n_not_null CHECK (h > 0)"),
        &["RENAME CONSTRAINT t_n_not_null TO t_g_not_null", "ADD CONSTRAINT t_n_not_null CHECK"],
    );
}

/// The same for a partition whose `NOT NULL` has a name of its own: a check of its parent would reach it.
#[test]
fn a_kept_generated_column_keeps_the_names_on_its_partitions() {
    let tables = |name: &str, rest: &str| {
        format!(
            "CREATE TABLE t (id int NOT NULL, n int, h int, g int GENERATED ALWAYS AS (f(n)) STORED NOT NULL) PARTITION BY RANGE (id); \
             CREATE TABLE t1 (id int NOT NULL, n int, h int, g int GENERATED ALWAYS AS (f(n)) STORED CONSTRAINT {name} NOT NULL); \
             ALTER TABLE t ATTACH PARTITION t1 FOR VALUES FROM (0) TO (10); {rest}"
        )
    };
    for table in ["t", "t1"] {
        let to = tables("other", &format!("ALTER TABLE {table} ADD CONSTRAINT own CHECK (h > 0);"));
        a_kept_not_null_holds(&tables("own", ""), &to, &[&format!("public.{table} ADD CONSTRAINT own CHECK")]);
    }
}
