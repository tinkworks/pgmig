//! The lock table ([`pgmig::locks`]) against real Postgres: every kind of step is run in a
//! transaction, and its locks (`pg_locks`), new files (`relfilenode`) and scans
//! (`pg_stat_xact_user_tables`) are compared with what the table says for the server's version.
//!
//! These tests need `PGMIG_TEST_DSN`: pgmem has no counters of scans, and a rewrite there keeps
//! `relfilenode` (tinkworks/pgmem#503).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use pgmig::locks::{Effects, StepKind, TableLock, keeps_values};
use pgmig::{Change, Conn, PlanOptions, plan_with_kinds};

use crate::support::{TestDb, postgres_dsn};

/// What every case starts from: `t` is the table the steps are on.
const SETUP: &str = "
    CREATE TABLE r (id int PRIMARY KEY);
    INSERT INTO r VALUES (1);
    CREATE TABLE t (id int NOT NULL, a int, v varchar(10), n int NOT NULL, CONSTRAINT n_check CHECK (n > 0));
    INSERT INTO t VALUES (1, 1, 'x', 1);
";

const PARENT: &str = "
    CREATE TABLE parent (id int NOT NULL, a int) PARTITION BY RANGE (id);
    CREATE TABLE part PARTITION OF parent FOR VALUES FROM (0) TO (10);
    INSERT INTO parent VALUES (1, 1);
";

const STANDALONE: &str = "
    CREATE TABLE parent (id int NOT NULL) PARTITION BY RANGE (id);
    CREATE TABLE part (id int NOT NULL);
    INSERT INTO part VALUES (1);
";

const DOMAIN: &str = "CREATE DOMAIN d AS int; CREATE TABLE uses_d (x d); INSERT INTO uses_d VALUES (1);";

const VIEW: &str = "CREATE VIEW w AS SELECT id FROM t;";

const MATVIEW: &str = "CREATE MATERIALIZED VIEW m AS SELECT id FROM t;";

/// How to see a kind of step at work.
struct Case {
    kind: StepKind,
    /// Run after [`SETUP`].
    setup: &'static str,
    step: &'static str,
    /// The relation [`Effects::lock`] is about.
    on: &'static str,
    /// The first Postgres version that has the statement.
    since: u32,
}

impl Case {
    fn on(self, on: &'static str) -> Case {
        Case { on, ..self }
    }

    fn since(self, since: u32) -> Case {
        Case { since, ..self }
    }
}

/// A step on `t`.
fn case(kind: StepKind, setup: &'static str, step: &'static str) -> Case {
    Case { kind, setup, step, on: "t", since: 15 }
}

fn table_and_column_cases() -> Vec<Case> {
    use StepKind::*;
    vec![
        case(NoTable, "", "CREATE SCHEMA s"),
        case(NoTable, "CREATE TYPE e AS ENUM ('a')", "ALTER TYPE e ADD VALUE 'b'"),
        case(NoTable, DOMAIN, "ALTER DOMAIN d SET DEFAULT 1"),
        case(NoTable, DOMAIN, "ALTER DOMAIN d ADD CONSTRAINT c CHECK (VALUE > 0) NOT VALID"),
        case(NoTable, "CREATE INDEX i ON t (a)", "COMMENT ON INDEX i IS 'x'"),
        case(
            CreateRoutine,
            "",
            "CREATE FUNCTION f() RETURNS bigint LANGUAGE sql AS 'INSERT INTO public.t VALUES (2, 2, NULL, 2) RETURNING 1::bigint'",
        ),
        case(CreateRoutine, "", "CREATE PROCEDURE f() LANGUAGE sql BEGIN ATOMIC UPDATE public.t SET a = 2; END"),
        case(CreateTable, "", "CREATE TABLE x (id int PRIMARY KEY)"),
        case(
            CreatePartition,
            "CREATE TABLE parent (id int) PARTITION BY RANGE (id); CREATE TABLE rest PARTITION OF parent DEFAULT; INSERT INTO parent VALUES (1);",
            "CREATE TABLE part PARTITION OF parent FOR VALUES FROM (5) TO (10)",
        ),
        case(DropTable, "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES r", "DROP TABLE t"),
        case(AddColumn, "", "ALTER TABLE t ADD COLUMN x int"),
        case(AddColumn, "", "ALTER TABLE t ADD COLUMN x int DEFAULT 5 NOT NULL"),
        case(AddColumn, "", "ALTER TABLE t ADD COLUMN x timestamptz DEFAULT now() NOT NULL"),
        case(AddColumn, "CREATE TYPE e AS ENUM ('a')", "ALTER TABLE t ADD COLUMN x e DEFAULT 'a'"),
        case(AddColumnNotNull, "TRUNCATE t", "ALTER TABLE t ADD COLUMN x int NOT NULL"),
        case(AddColumnNotNull, "", "ALTER TABLE t ADD COLUMN x int GENERATED ALWAYS AS (a + 1) VIRTUAL NOT NULL").since(18),
        case(AddColumnVolatileDefault, "", "ALTER TABLE t ADD COLUMN x uuid DEFAULT gen_random_uuid()"),
        case(AddColumnConstrainedDomain, "CREATE DOMAIN d AS int CHECK (VALUE > 0)", "ALTER TABLE t ADD COLUMN x d"),
        case(AddColumnConstrainedDomain, "", "ALTER TABLE t ADD COLUMN x information_schema.cardinal_number"),
        case(AddColumnStoredGenerated, "", "ALTER TABLE t ADD COLUMN x int GENERATED ALWAYS AS (a + 1) STORED"),
        case(AddColumnVirtualGenerated, "", "ALTER TABLE t ADD COLUMN x int GENERATED ALWAYS AS (a + 1) VIRTUAL").since(18),
        case(AddColumnIdentity, "", "ALTER TABLE t ADD COLUMN x int GENERATED ALWAYS AS IDENTITY"),
        case(DropColumn, "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES r", "ALTER TABLE t DROP COLUMN a"),
        case(AlterColumnType, "", "ALTER TABLE t ALTER COLUMN a TYPE bigint"),
        case(AlterColumnTypeCoercible, "", "ALTER TABLE t ALTER COLUMN v TYPE text"),
        case(SetNotNull, "", "ALTER TABLE t ALTER COLUMN a SET NOT NULL"),
        case(SetNotNullProven, "ALTER TABLE t ADD CHECK (a IS NOT NULL)", "ALTER TABLE t ALTER COLUMN a SET NOT NULL"),
        case(DropNotNull, "", "ALTER TABLE t ALTER COLUMN n DROP NOT NULL"),
        case(SetDefault, "", "ALTER TABLE t ALTER COLUMN a SET DEFAULT 1"),
        case(DropDefault, "ALTER TABLE t ALTER COLUMN a SET DEFAULT 1", "ALTER TABLE t ALTER COLUMN a DROP DEFAULT"),
        case(SetColumnStorage, "", "ALTER TABLE t ALTER COLUMN v SET STORAGE EXTERNAL"),
        case(SetColumnCompression, "", "ALTER TABLE t ALTER COLUMN v SET COMPRESSION pglz"),
        case(
            SetExpression,
            "ALTER TABLE t ADD x int GENERATED ALWAYS AS (a + 1) STORED",
            "ALTER TABLE t ALTER COLUMN x SET EXPRESSION AS (a + 2)",
        )
        .since(17),
        case(
            SetVirtualExpression,
            "ALTER TABLE t DROP CONSTRAINT n_check; ALTER TABLE t ADD x int GENERATED ALWAYS AS (a + 1) VIRTUAL NOT NULL",
            "ALTER TABLE t ALTER COLUMN x SET EXPRESSION AS (a + 2)",
        )
        .since(18),
        case(DropExpression, "ALTER TABLE t ADD x int GENERATED ALWAYS AS (a + 1) STORED", "ALTER TABLE t ALTER COLUMN x DROP EXPRESSION"),
        case(SetTablePersistence, "", "ALTER TABLE t SET UNLOGGED"),
        case(SetTablePersistence, "ALTER TABLE t SET UNLOGGED", "ALTER TABLE t SET LOGGED"),
        case(AlterTableOptions, "", "ALTER TABLE t SET (fillfactor=70, autovacuum_enabled=false, toast_tuple_target=256)"),
        case(AlterTableOptions, "ALTER TABLE t SET (parallel_workers=2)", "ALTER TABLE t RESET (parallel_workers)"),
        case(AlterTableCatalogOption, "", "ALTER TABLE t SET (user_catalog_table=true)"),
        case(AlterReplicaIdentity, "", "ALTER TABLE t REPLICA IDENTITY FULL"),
        case(AddIdentity, "", "ALTER TABLE t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY"),
        case(
            AlterIdentity,
            "ALTER TABLE t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY",
            "ALTER TABLE t ALTER COLUMN id SET GENERATED BY DEFAULT SET INCREMENT BY 2",
        ),
        case(DropIdentity, "ALTER TABLE t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY", "ALTER TABLE t ALTER COLUMN id DROP IDENTITY"),
        case(LockTable, "", "ALTER TABLE t ALTER COLUMN id SET NOT NULL"),
        case(SetSequenceOwner, "CREATE SEQUENCE q", "ALTER SEQUENCE q OWNED BY t.id"),
        case(RenameTable, "", "ALTER TABLE t RENAME TO t2"),
        case(RenameColumn, "", "ALTER TABLE t RENAME COLUMN a TO b"),
        case(CommentOnTable, "", "COMMENT ON TABLE t IS 'x'"),
        case(CommentOnTable, "", "COMMENT ON COLUMN t.a IS 'x'"),
        case(CommentOnTable, VIEW, "COMMENT ON VIEW w IS 'x'").on("w"),
        case(CommentOnConstraint, "", "COMMENT ON CONSTRAINT n_check ON t IS 'x'"),
        case(
            CheckRows,
            "",
            "DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.t WHERE v::text = 'gone') THEN RAISE EXCEPTION 'used'; END IF; END $$",
        ),
        case(InsertRows, "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES r", "INSERT INTO t VALUES (2, 1, 'y', 1)"),
        case(ChangeRows, "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES r ON DELETE CASCADE", "DELETE FROM r WHERE id = 1").on("r"),
        case(
            ChangeRows,
            "ALTER TABLE r ADD v int UNIQUE; ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES r (v) ON UPDATE CASCADE NOT VALID;
             UPDATE r SET v = 1",
            "UPDATE r SET v = 2 WHERE id = 1",
        )
        .on("r"),
    ]
}

fn constraint_and_index_cases() -> Vec<Case> {
    use StepKind::*;
    vec![
        case(AddPrimaryKey, "", "ALTER TABLE t ADD PRIMARY KEY (id)"),
        case(AddUnique, "", "ALTER TABLE t ADD UNIQUE (a)"),
        case(AddExclusion, "", "ALTER TABLE t ADD EXCLUDE USING btree (a WITH =)"),
        case(AddKeyUsingIndex, "CREATE UNIQUE INDEX k ON t (id)", "ALTER TABLE t ADD CONSTRAINT k PRIMARY KEY USING INDEX k"),
        case(AddKeyUsingIndex, "CREATE UNIQUE INDEX k ON t (a)", "ALTER TABLE t ADD CONSTRAINT k UNIQUE USING INDEX k"),
        case(AddCheck, "", "ALTER TABLE t ADD CONSTRAINT c CHECK (a > 0)"),
        case(AddCheckNotValid, "", "ALTER TABLE t ADD CONSTRAINT c CHECK (a > 0) NOT VALID"),
        case(AddForeignKey, "", "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES r"),
        case(AddForeignKeyNotValid, "", "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES r NOT VALID"),
        case(ValidateCheck, "ALTER TABLE t ADD CONSTRAINT c CHECK (a > 0) NOT VALID", "ALTER TABLE t VALIDATE CONSTRAINT c"),
        case(
            ValidateForeignKey,
            "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES r NOT VALID",
            "ALTER TABLE t VALIDATE CONSTRAINT f",
        ),
        case(DropConstraint, "", "ALTER TABLE t DROP CONSTRAINT n_check"),
        case(DropConstraint, "ALTER TABLE t ADD CONSTRAINT k UNIQUE (a)", "ALTER TABLE t DROP CONSTRAINT k"),
        case(DropForeignKey, "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES r", "ALTER TABLE t DROP CONSTRAINT f"),
        case(RenameConstraint, "", "ALTER TABLE t RENAME CONSTRAINT n_check TO c"),
        case(
            AlterConstraint,
            "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES r",
            "ALTER TABLE t ALTER CONSTRAINT f DEFERRABLE INITIALLY DEFERRED",
        ),
        case(CreateIndex, "", "CREATE INDEX i ON t (a)"),
        case(CreateIndexOnPartitions, PARENT, "CREATE INDEX i ON parent (a)").on("parent"),
        case(CreateIndexOnly, PARENT, "CREATE INDEX i ON ONLY parent (a)").on("parent"),
        case(CreateIndexConcurrently, "", "CREATE INDEX CONCURRENTLY i ON t (a)"),
        case(
            AttachIndex,
            "CREATE TABLE parent (id int NOT NULL, a int) PARTITION BY RANGE (id);
             CREATE TABLE part PARTITION OF parent FOR VALUES FROM (0) TO (10);
             CREATE INDEX i ON ONLY parent (a);
             CREATE INDEX part_i ON part (a);",
            "ALTER INDEX i ATTACH PARTITION part_i",
        )
        .on("part"),
        case(DropIndex, "CREATE INDEX i ON t (a)", "DROP INDEX i"),
        case(DropIndexConcurrently, "CREATE INDEX i ON t (a)", "DROP INDEX CONCURRENTLY i"),
        case(RenameIndex, "CREATE INDEX i ON t (a)", "ALTER INDEX i RENAME TO j"),
    ]
}

fn partition_view_and_domain_cases() -> Vec<Case> {
    use StepKind::*;
    vec![
        case(AttachPartition, STANDALONE, "ALTER TABLE parent ATTACH PARTITION part FOR VALUES FROM (0) TO (10)").on("part"),
        case(
            AttachPartitionProven,
            "CREATE TABLE parent (id int NOT NULL) PARTITION BY RANGE (id);
             CREATE TABLE part (id int NOT NULL CHECK (id >= 0 AND id < 10));
             INSERT INTO part VALUES (1);",
            "ALTER TABLE parent ATTACH PARTITION part FOR VALUES FROM (0) TO (10)",
        )
        .on("part"),
        case(
            AttachPartitionBesideDefault,
            "CREATE TABLE parent (id int NOT NULL) PARTITION BY RANGE (id);
             CREATE TABLE rest PARTITION OF parent DEFAULT;
             CREATE TABLE part (id int NOT NULL);
             INSERT INTO part VALUES (1);",
            "ALTER TABLE parent ATTACH PARTITION part FOR VALUES FROM (0) TO (10)",
        )
        .on("part"),
        case(
            DetachPartitionReferenced,
            "CREATE TABLE parent (id int PRIMARY KEY) PARTITION BY RANGE (id);
             CREATE TABLE part PARTITION OF parent FOR VALUES FROM (0) TO (10);
             ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES parent NOT VALID;",
            "ALTER TABLE parent DETACH PARTITION part",
        )
        .on("part"),
        case(DetachPartition, PARENT, "ALTER TABLE parent DETACH PARTITION part").on("part"),
        case(CreateView, "", "CREATE VIEW w AS SELECT id FROM t"),
        case(ReplaceView, VIEW, "CREATE OR REPLACE VIEW w AS SELECT id, a FROM t").on("w"),
        case(AlterViewOptions, VIEW, "ALTER VIEW w SET (security_barrier=true)").on("w"),
        case(DropView, VIEW, "DROP VIEW w").on("w"),
        case(CreateMaterializedView, "", "CREATE MATERIALIZED VIEW m AS SELECT id FROM t WITH DATA"),
        case(CreateMaterializedViewNoData, "", "CREATE MATERIALIZED VIEW m AS SELECT id FROM t WITH NO DATA"),
        case(DropMaterializedView, MATVIEW, "DROP MATERIALIZED VIEW m").on("m"),
        case(RestrictDomain, DOMAIN, "ALTER DOMAIN d ADD CONSTRAINT c CHECK (VALUE > 0)"),
        case(RestrictDomain, DOMAIN, "ALTER DOMAIN d SET NOT NULL"),
        case(
            RestrictDomain,
            "CREATE DOMAIN d AS int; CREATE TABLE uses_d (x d); INSERT INTO uses_d VALUES (1);
             ALTER DOMAIN d ADD CONSTRAINT c CHECK (VALUE > 0) NOT VALID;",
            "ALTER DOMAIN d VALIDATE CONSTRAINT c",
        ),
    ]
}

fn all_cases() -> Vec<Case> {
    let mut all = table_and_column_cases();
    all.extend(constraint_and_index_cases());
    all.extend(partition_view_and_domain_cases());
    all
}

/// Steps with no table of their own: every table they lock is another's.
fn on_no_table(kind: StepKind) -> bool {
    use StepKind::*;
    matches!(
        kind,
        NoTable
            | CreateRoutine
            | CreateTable
            | CreatePartition
            | CreateView
            | CreateMaterializedView
            | CreateMaterializedViewNoData
            | RestrictDomain
    )
}

pub fn major(conn: &mut Conn) -> u32 {
    let version: u32 = value(conn, "SELECT current_setting('server_version_num')").parse().expect("version");
    version / 10000
}

fn value(conn: &mut Conn, sql: &str) -> String {
    conn.query(sql).expect(sql).remove(0).remove(0).expect("not null")
}

/// The user's tables, views and materialized views: oid → name, `relfilenode` and scans so far.
/// `stats` is the view that counts them.
fn relations(conn: &mut Conn, stats: &str) -> BTreeMap<String, (String, String, u64)> {
    let sql = format!(
        "SELECT c.oid, c.relname, c.relfilenode, coalesce(s.seq_scan, 0) FROM pg_catalog.pg_class c \
         LEFT JOIN {stats} s ON s.relid = c.oid \
         WHERE c.relkind IN ('r', 'p', 'v', 'm') AND c.oid >= 16384 AND c.relnamespace::regnamespace::text NOT IN ('information_schema')"
    );
    let rows = conn.query(&sql).expect("read relations");
    rows.into_iter()
        .map(|row| {
            let mut row = row.into_iter().map(|v| v.expect("not null"));
            let mut next = || row.next().expect("column");
            (next(), (next(), next(), next().parse().expect("scans")))
        })
        .collect()
}

fn mode(name: &str) -> TableLock {
    *TableLock::ALL.iter().find(|m| m.as_pg() == name).unwrap_or_else(|| panic!("unknown lock mode {name}"))
}

/// Runs `step` in the open transaction and says what it did to the relations there before it; `on` is
/// the one [`Effects::lock`] is about.
fn observe(conn: &mut Conn, step: &str, on: Option<&str>) -> Result<Effects, String> {
    const STATS: &str = "pg_catalog.pg_stat_xact_user_tables";
    let before = relations(conn, STATS);
    conn.batch(step).map_err(|e| format!("{e}\n{step}"))?;
    let after = relations(conn, STATS);
    let held = "SELECT relation, mode FROM pg_catalog.pg_locks WHERE pid = pg_backend_pid() AND locktype = 'relation' AND granted";
    let mut seen = did(&before, &after);
    for row in conn.query(held).expect("read pg_locks") {
        let [Some(oid), Some(name)] = &row[..] else { panic!("pg_locks: {row:?}") };
        let Some((relation, ..)) = before.get(oid) else { continue };
        let slot = if Some(relation.as_str()) == on { &mut seen.lock } else { &mut seen.other };
        *slot = (*slot).max(Some(mode(name)));
    }
    Ok(seen)
}

/// The rewrites and scans between two readings.
fn did(before: &BTreeMap<String, (String, String, u64)>, after: &BTreeMap<String, (String, String, u64)>) -> Effects {
    let both = || before.iter().filter_map(|(oid, b)| Some((b, after.get(oid)?)));
    Effects {
        lock: None,
        other: None,
        rewrites: both().any(|((_, b, _), (_, a, _))| a != b),
        scans: both().any(|((_, _, b), (_, _, a))| a > b),
    }
}

/// What a step that cannot run in a transaction does to `on`. It holds nothing once it is done, so
/// its lock is read while it waits for one: another session has a lock that conflicts with the
/// step's and not with weaker ones.
fn observe_outside(db: &TestDb, step: &str, on: &str) -> Effects {
    const STATS: &str = "pg_catalog.pg_stat_user_tables";
    let mut watcher = db.connect();
    let mut blocker = db.connect();
    let mut runner = db.connect();
    let before = relations(&mut watcher, STATS);
    let pid = value(&mut runner, "SELECT pg_backend_pid()");
    blocker.batch(&format!("BEGIN; LOCK TABLE {on} IN SHARE UPDATE EXCLUSIVE MODE")).expect("block");
    let waiting = format!("SELECT mode FROM pg_catalog.pg_locks WHERE pid = {pid} AND relation = '{on}'::regclass AND NOT granted");
    let lock = std::thread::scope(|scope| {
        let step = scope.spawn(|| {
            runner.batch(step).expect(step);
            // The counters reach the shared view when the session next goes idle.
            runner.batch("SELECT pg_stat_force_next_flush()").expect("flush the counters");
            runner.batch("SELECT 1").expect("go idle");
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let lock = loop {
            if let Some(row) = watcher.query(&waiting).expect("read pg_locks").pop() {
                break row[0].as_deref().map(mode);
            }
            if step.is_finished() || Instant::now() > deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        blocker.batch("COMMIT").expect("unblock");
        step.join().expect("the step");
        lock
    });
    Effects { lock, ..did(&before, &relations(&mut watcher, STATS)) }
}

#[test]
fn every_kind_has_a_case() {
    let covered: BTreeSet<StepKind> = all_cases().iter().map(|c| c.kind).collect();
    let missing: Vec<_> = StepKind::ALL.iter().filter(|k| !covered.contains(k)).collect();
    assert!(missing.is_empty(), "kinds of step no case runs: {missing:?}");
}

#[test]
fn every_kind_does_what_the_table_says() {
    if postgres_dsn().is_none() {
        return;
    }
    let db = TestDb::new();
    let mut conn = db.connect();
    let major = major(&mut conn);
    let mut wrong = String::new();
    for c in all_cases().into_iter().filter(|c| c.since <= major) {
        conn.batch("DROP SCHEMA public CASCADE; CREATE SCHEMA public; DROP SCHEMA IF EXISTS s").expect("reset");
        conn.batch(SETUP).expect("setup");
        conn.batch(c.setup).unwrap_or_else(|e| panic!("{:?}: {e}", c.kind));
        let seen = if c.step.contains(" CONCURRENTLY ") {
            observe_outside(&db, c.step, c.on)
        } else {
            conn.batch("BEGIN").expect("begin");
            let seen = observe(&mut conn, c.step, (!on_no_table(c.kind)).then_some(c.on)).expect("step");
            conn.batch("ROLLBACK").expect("rollback");
            seen
        };
        let table = c.kind.effects(major).unwrap_or_else(|| panic!("{:?} is not on Postgres {major}", c.kind));
        if seen != table {
            wrong.push_str(&format!("\n{:?}: {}\n  table:    {table:?}\n  Postgres: {seen:?}\n", c.kind, c.step));
        }
    }
    assert!(wrong.is_empty(), "the lock table is wrong on Postgres {major}:{wrong}");
}

/// Every statement of a corpus case's plan takes no stronger lock than its kind says, and rewrites and scans
/// only if its kind does. The corpus runner (`corpus::run_case`) calls this on Postgres with the changes it
/// planned, and applies the same plan to its own target.
pub fn check_corpus_plan(from_sql: &str, changes: &[Change], opts: &PlanOptions) -> Result<(), String> {
    let target = TestDb::new();
    let mut conn = target.connect();
    let major = major(&mut conn);
    conn.batch(from_sql).map_err(|e| e.to_string())?;
    let (plan, kinds) = plan_with_kinds(changes, opts).map_err(|e| e.to_string())?;
    assert_eq!(plan.statements.len(), kinds.len());
    for (i, (sql, kind)) in plan.statements.iter().zip(kinds).enumerate() {
        if plan.non_transactional.contains(&i) {
            conn.batch(sql).map_err(|e| format!("{e}\n{sql}"))?;
            continue;
        }
        conn.batch("BEGIN").expect("begin");
        let mut seen = observe(&mut conn, sql, None)?;
        conn.batch("COMMIT").map_err(|e| format!("{e}\n{sql}"))?;
        let table = kind.effects(major).ok_or_else(|| format!("{kind:?} is not on Postgres {major}"))?;
        // A column of a table's row type (see the kind).
        if kind == StepKind::CreateTable && seen.other == Some(TableLock::AccessShare) {
            seen.other = None;
        }
        if seen.strongest() > table.strongest() || (seen.rewrites && !table.rewrites) || (seen.scans && !table.scans) {
            return Err(format!("{kind:?}: {sql}\n  table:    {table:?}\n  Postgres: {seen:?}"));
        }
    }
    Ok(())
}

/// Pairs of types, and whether [`keeps_values`] says the change needs no rewrite.
const TYPE_CHANGES: &[(&str, &str, bool)] = &[
    ("character varying(10)", "character varying(20)", true),
    ("character varying(10)", "character varying(5)", false),
    ("character varying(10)", "character varying", true),
    ("character varying(10)", "text", true),
    ("text", "character varying", true),
    ("text", "character varying(10)", false),
    ("character varying", "character varying(10)", false),
    ("character(10)", "character(20)", false),
    ("character(10)", "text", false),
    ("bit varying(4)", "bit varying(8)", true),
    ("bit varying(8)", "bit varying(4)", false),
    ("bit varying(8)", "bit varying", true),
    ("numeric(10,2)", "numeric(12,2)", true),
    ("numeric(10,2)", "numeric(12,4)", false),
    ("numeric(12,2)", "numeric(10,2)", false),
    ("numeric(10,2)", "numeric", true),
    ("numeric", "numeric(10,2)", false),
    ("timestamp(3) without time zone", "timestamp(6) without time zone", true),
    ("timestamp(3) without time zone", "timestamp without time zone", true),
    ("timestamp without time zone", "timestamp(3) without time zone", false),
    ("timestamp(6) with time zone", "timestamp(3) with time zone", false),
    ("time(3) without time zone", "time without time zone", true),
    ("interval(3)", "interval", true),
    ("interval", "interval(3)", false),
    ("cidr", "inet", true),
    ("inet", "cidr", false),
    ("xml", "text", true),
    ("integer", "bigint", false),
    ("bigint", "integer", false),
    ("json", "jsonb", false),
    ("character varying(10)[]", "text[]", false),
    ("timestamp(3) without time zone[]", "timestamp(6) without time zone[]", false),
    ("timestamp(0) with time zone[]", "timestamp(3) with time zone[]", false),
    ("time(3) without time zone[]", "time(6) without time zone[]", false),
];

#[test]
fn a_type_change_keeps_the_values_it_says_it_does() {
    for (old, new, keeps) in TYPE_CHANGES {
        assert_eq!(keeps_values(old, new), *keeps, "{old} to {new}");
    }
    // Only a session in UTC keeps the values.
    assert!(!keeps_values("timestamp without time zone", "timestamp with time zone"));
    if postgres_dsn().is_none() {
        return;
    }
    let db = TestDb::new();
    let mut conn = db.connect();
    for (old, new, keeps) in TYPE_CHANGES {
        conn.batch(&format!("DROP TABLE IF EXISTS x; CREATE TABLE x (c {old}); BEGIN")).expect("create");
        let using = if *keeps { String::new() } else { format!(" USING c::{new}") };
        let seen = observe(&mut conn, &format!("ALTER TABLE x ALTER COLUMN c TYPE {new}{using}"), Some("x")).expect("alter");
        conn.batch("ROLLBACK").expect("rollback");
        let kind = if *keeps { StepKind::AlterColumnTypeCoercible } else { StepKind::AlterColumnType };
        let table = kind.effects(15).expect("on every version");
        // A cast that keeps the values of arrays, too, is still taken to rewrite.
        assert!(seen == table || (old.ends_with("[]") && !seen.rewrites), "{old} to {new}: {seen:?}, expected {table:?}");
    }
}

/// An insert locks the table and then the identity's sequence. A plan that took the sequence first would wait for
/// the insert's table while the insert waits for the plan's sequence.
#[test]
fn an_identity_that_becomes_serial_does_not_deadlock_with_an_insert() {
    if postgres_dsn().is_none() {
        return;
    }
    let db = TestDb::new();
    let mut insert = db.connect();
    insert.batch("CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY, v text)").expect("the table");
    let from = pgmig::inspect(&mut insert).expect("inspect");
    let wanted = TestDb::new();
    wanted.connect().batch("CREATE TABLE t (id serial, v text)").expect("the desired table");
    let to = pgmig::inspect(&mut wanted.connect()).expect("inspect");
    let (plan, _) = plan_with_kinds(&pgmig::diff(&from, &to), &PlanOptions::default()).expect("plan");
    assert_eq!(plan.units().len(), 1);

    let mut runner = db.connect();
    let mut watcher = db.connect();
    let pid = value(&mut runner, "SELECT pg_backend_pid()");
    // As an insert that has its first lock, and not yet the second.
    insert.batch("BEGIN; LOCK TABLE t IN ROW EXCLUSIVE MODE").expect("lock");
    let inserted = std::thread::scope(|scope| {
        let applied = scope.spawn(|| runner.batch(&format!("BEGIN;\n{}COMMIT;", plan.to_sql())));
        let waiting = format!("SELECT 1 FROM pg_catalog.pg_locks WHERE pid = {pid} AND NOT granted");
        let deadline = Instant::now() + Duration::from_secs(20);
        while watcher.query(&waiting).expect("read pg_locks").is_empty() && !applied.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let inserted = insert.batch("INSERT INTO t (v) VALUES ('a'); COMMIT");
        applied.join().expect("the plan's thread").expect("the plan");
        inserted
    });
    inserted.expect("the insert");
    assert_eq!(value(&mut watcher, "INSERT INTO t (v) VALUES ('b') RETURNING id"), "2");
}
