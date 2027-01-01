//! Turns [`Change`]s into ordered SQL.
//!
//! Each change declares the objects it creates, drops and references ([`graph::Deps`]); the
//! statements are ordered by that dependency graph, so creates run after what they reference,
//! drops run before what they reference, and an alter runs after the creates it needs and before
//! the drops it unblocks. Unrelated statements keep a fixed phase order (create schemas, create
//! tables, alter columns, drop columns, tables, schemas) and then the diff's order. See
//! [`graph`] for the rules and for how cycles are reported.
//!
//! # Transactions
//!
//! `ALTER TYPE ... ADD VALUE` may run in a transaction, but the new value cannot be used (as a
//! column default, say) until that transaction commits. So the plan puts every `ADD VALUE` first
//! and, when other statements follow, marks a commit point after them ([`Plan::commit_after`]):
//! [`Plan::units`] are the stretches to run in separate transactions, and [`Plan::to_sql`] writes
//! the point as a comment and the `-- pgmig:commit` directive ([`COMMIT_MARKER`]), which
//! `migrate apply` commits at when it runs a file `migrate diff` wrote. pgmig does not check which
//! later statements use a new value; any statement after an `ADD VALUE` waits for the commit.
//!
//! # Sequences
//!
//! `CREATE SEQUENCE` and identity columns print only the options that differ from what Postgres
//! would pick for the type and direction ([`SequenceOptions::defaults`]); `ALTER SEQUENCE` and
//! `ALTER COLUMN ... SET` print the options that changed (and both bounds when the type changes,
//! since Postgres resets bounds that were the old type's limits). `OWNED BY` is set after the
//! owning table exists, so a `serial` column plans as `CREATE SEQUENCE`, `CREATE TABLE` with its
//! `nextval` default, then `ALTER SEQUENCE ... OWNED BY`. Plans never `RESTART` a sequence: a
//! sequence whose current value falls outside new bounds fails to apply.
//!
//! A column going from `serial` to an identity, or back, gets a new sequence that goes on from the
//! old one's position. The position is read when the plan runs, not when it is made: the old
//! sequence is renamed out of the way (which also stops `nextval` on it), the new one is created
//! under its own name, `setval` copies the position, and the old one is dropped. An identity's table is
//! locked before its sequence (by a `SET NOT NULL` that changes nothing), as an insert locks them: the other way
//! round the two can deadlock. When the start
//! changes, a position the new start is already past is not copied, so a new `START WITH` holds. A copied
//! position outside the new sequence's bounds fails to apply. See [`Continued`].
//!
//! # Constraints
//!
//! A new table's primary key, unique, check and exclusion constraints are written in its `CREATE
//! TABLE`; foreign keys are always `ALTER TABLE ... ADD CONSTRAINT` steps after the tables they
//! join (and the constraint whose index they use), so tables that reference each other plan
//! without a cycle. A foreign key is dropped before the table or constraint it references; a
//! constraint is dropped before the columns it uses change or go, and added after they are set.
//!
//! # Indexes
//!
//! `CREATE INDEX` is the statement the server printed for the index (schema-qualified, whatever
//! [`PlanOptions`] says), run after the table and the columns it uses exist and have settled.
//! `DROP INDEX` runs before the columns it uses change or go, and before a constraint or index of
//! the same name is created. A table's indexes are dropped with it.
//!
//! With [`PlanOptions::concurrent_indexes`] the plan creates and drops indexes `CONCURRENTLY`, so
//! writes to the table are not blocked while an index is built or removed. Postgres refuses these
//! statements inside a transaction block, so each one is a unit of its own that runs outside a
//! transaction (see [Units](#units)). A new index on an existing partitioned table is built
//! without blocking writes in four steps (see [Partitions](#partitions)): `CREATE [UNIQUE] INDEX
//! ... ON ONLY <parent>` (non-concurrent: Postgres does not allow `CONCURRENTLY` on a partitioned
//! table, and the parent index is invalid until its partitions are attached), `CREATE [UNIQUE]
//! INDEX CONCURRENTLY` on each leaf partition (plain for a partition the plan creates), `ON ONLY`
//! on a partitioned partition, and `ALTER INDEX <parent> ATTACH PARTITION <partition index>`
//! bottom-up. Three kinds of index keep the plain statement, in the transaction with the rest:
//! one on a table the plan creates (the table is new and empty, so there is nothing to wait for),
//! one on a table the plan drops, and one a constraint owns (the constraint drops it, as without
//! the policy, and creates it as below). `DROP INDEX` on a partitioned table stays plain too: it
//! drops the parent index and its partitions' copies with it. A `CONCURRENTLY` build that fails
//! leaves an `INVALID` index behind; `DROP INDEX CONCURRENTLY` removes it.
//!
//! [`PlanOptions::if_exists`] writes `IF NOT EXISTS` on the creates Postgres has it for (`CREATE
//! SCHEMA`, `TABLE`, `SEQUENCE`, `INDEX [CONCURRENTLY]`, `ADD COLUMN`, `EXTENSION`) and `IF EXISTS` on drops
//! (`DROP SCHEMA`, `TABLE`, `VIEW`, `MATERIALIZED VIEW`, `SEQUENCE`, `INDEX`, `TYPE`, `DOMAIN`,
//! `EXTENSION`, `DROP COLUMN`, `DROP CONSTRAINT`, `DROP ATTRIBUTE`); `CREATE TYPE`, `CREATE DOMAIN`,
//! `CREATE VIEW`, `CREATE MATERIALIZED VIEW`, `ADD CONSTRAINT` and `ALTER INDEX ... ATTACH PARTITION`
//! have no such form and stay as they are.
//! [`PlanOptions::cascade`] writes `CASCADE` on the drops except `DROP ATTRIBUTE` and `DROP
//! INDEX CONCURRENTLY` (which has none), `DROP EXTENSION` included; it can drop objects outside the
//! diff (policies, triggers) without listing them.
//!
//! The policy also adds a primary key or unique constraint to a table that exists before the plan
//! in two steps: `CREATE UNIQUE INDEX CONCURRENTLY` builds its index under the constraint's name,
//! in a unit of its own outside a transaction (the statement is
//! [`pgmig_model::Constraint::index_definition`], what the server printed for the index), then
//! `ALTER TABLE ... ADD CONSTRAINT <name> {PRIMARY KEY | UNIQUE} USING INDEX <name>` (with the
//! constraint's `DEFERRABLE` and `INITIALLY DEFERRED`) attaches it in a transaction, under a brief
//! lock instead of one held for the whole build. The two steps take the constraint's place in the
//! order: after the columns it uses are added and set (those statements commit before the build
//! starts), and before the foreign keys that reference it.
//!
//! On a table that loses a primary key or unique constraint in the same plan, the index is built
//! under a temporary name (`<constraint>_pgmig_new`) while the old key is still there. When every
//! such index is built, one transaction drops the old keys and the foreign keys to them, adds the
//! new keys (`USING INDEX` renames the index to the constraint) and adds the foreign keys back, so
//! no other session sees the table without a key or the foreign keys to it. The columns' `SET NOT
//! NULL` is committed before the build. When the index can only be built once the old key is gone,
//! the plain statements stay: a column of both keys changes type or its generated expression, or
//! declared rows of the table change (see [Reference data](#reference-data)), or a column of the new key changes type and is in a
//! foreign key to another key that goes. They also stay on a partition the plan attaches or detaches.
//! Another constraint that the plan drops and adds back (a changed `CHECK`, or a foreign key whose columns
//! change type) is back before the first build, or goes and comes back with the keys when it needs a new one.
//! When neither is possible, for example because it waits for declared rows or for a column that can only
//! change once the old key is gone, the keys keep the plain statements too. The same goes for a view,
//! materialized view or routine that the plan drops and creates again, with the indexes and comments of one
//! that is back before the first build; one that may use a key that changes (its query has a `GROUP BY`,
//! say) always goes and comes back with the keys. And the same goes for a default or identity that the plan
//! replaces, or drops with the column's `NOT NULL`: a build between the two would commit a column that is
//! `NOT NULL` with nothing to fill it, so inserts that leave it out would fail. A sequence that goes on from
//! an identity is created, and takes over its position, on the same side of the builds as the identity's drop.
//! A new key that takes over the replica identity from an old one is added before that one goes.
//! Keys replaced with the plain statements go and come back in that transaction too, after the builds.
//! So do the changes Postgres refuses while the old key or a foreign key to it is there: `SET LOGGED` and
//! `SET UNLOGGED`, and `DROP NOT NULL`. A change of a partitioned table waits for the keys and foreign
//! keys that its partitions have of their own too ([`pgmig_diff::Change::DropConstraint`] says which
//! tables those are partitions of), and the plain statements stay for the same reasons: the column that
//! changes, or the declared rows, can be those of the partitioned table.
//!
//! The plain `ADD CONSTRAINT` stays for a constraint on a table the plan creates or drops, for a key in a
//! tablespace (`pg_get_indexdef` leaves the tablespace out), on a partitioned table (Postgres allows neither
//! `CONCURRENTLY` nor `USING INDEX` there; [`pgmig_model::Constraint::on_partitioned_table`]), for
//! an exclusion constraint, and for an index `USING INDEX` cannot take (not a b-tree, such as a key
//! `WITHOUT OVERLAPS`). A primary key needs its columns `NOT NULL`, and `USING INDEX` sets what is
//! not set with a scan under an `ACCESS EXCLUSIVE` lock; the diff already sets them before the key
//! (`SET NOT NULL`, which takes that scan itself), so the attach finds them set. A failed build
//! leaves an `INVALID` index under the name it was built as; a failed attach leaves a valid index
//! that the next diff drops before planning the constraint again.
//!
//! # Lock-safe constraints and NOT NULL
//!
//! Adding a `CHECK` or `FOREIGN KEY` constraint already validated scans the table under a lock
//! that blocks writes for the duration. With [`PlanOptions::not_valid_constraints`] the plan adds
//! such a constraint on a table that exists before the plan as `NOT VALID` and then runs
//! `VALIDATE CONSTRAINT`, which scans under a lock that lets writes continue. Setting a column
//! `NOT NULL` likewise scans under an exclusive lock, unless a validated `CHECK (col IS NOT NULL)`
//! proves there are no nulls. With [`PlanOptions::set_not_null_via_check`] the plan therefore adds
//! that check `NOT VALID` (under the generated name `pgmig_not_null_<column>`), validates it,
//! runs `SET NOT NULL`, and drops the check again. The validated check is the generated pre-check
//! asserting no NULLs: `VALIDATE` fails, and the `SET NOT NULL` never runs, while a null is
//! present. A transaction keeps the locks of all its statements until it ends, so a `VALIDATE` in
//! the transaction of its `ADD` would scan under the `ADD`'s lock and block writes after all. Each
//! `VALIDATE` is therefore a unit of its own outside a transaction (see [Units](#units)): what
//! precedes it, the `ADD` included, commits first. The price is that such a plan is not applied
//! entirely or not at all: when a `VALIDATE` fails, its constraint (or the temporary check) stays,
//! `NOT VALID`, which new rows must already satisfy. The next diff drops it and plans the change
//! again. Both policies are off by default, and with them off the plans are the ones written
//! before they existed.
//!
//! The two steps of a `NOT VALID` add and the four of a `SET NOT NULL` are expanded from the one
//! change they implement, in that change's place in the order: a validated check or foreign key
//! is added after the columns it uses are set, `VALIDATE` follows its `NOT VALID` add, and the
//! temporary check drops right after the `SET NOT NULL`. Because the expansion happens after
//! [`skip`] has left changes out, skipping an `add_constraint` or a `set_not_null` leaves out
//! its whole sequence: no constraint is added `NOT VALID` and left unvalidated, and
//! no temporary check is left behind.
//!
//! What writes rely on is taken away and given back in one transaction when the plan does both: a
//! constraint, unique index, default, identity, `NOT NULL`, column, column type, replica identity or partition,
//! also when it moves between a partition and its parent or between a domain and a column. A
//! change planned between the two, on any table, keeps its plain statement: a `VALIDATE` there would
//! commit the first half, so writes would do without it (an insert without its default fails) during the
//! scan, and for good when the scan fails. A default, identity or expression and the `NOT NULL` or check of its
//! column are held together too, as a column that is `NOT NULL` with nothing to fill it refuses such an insert:
//! a `SET NOT NULL` before the `ADD GENERATED ... AS IDENTITY` of its column keeps its plain statement. So
//! are every change to what fills or checks a column and the declared rows inserted or updated after it, which a
//! foreign key can look a default up in and a function that a default calls can read, and a hinted rename and
//! what depends on the old name: a view, table or column that gets it, or a routine whose body has it. A routine
//! replaced in place is held with every change to what fills or checks a column, because it can be what a default
//! or check calls, and a view replaced in place with a changed default, which its `CHECK OPTION` can refuse.
//!
//! That list is what is held, not everything a write can depend on. Other combinations can refuse some writes
//! during the scan and after a failed one, above all through what a function's body reads or calls, which the
//! changes do not say. Two known ones, both with a `SET NOT NULL` on a column that keeps a default calling a
//! function: that function calls a routine that is dropped and created again (only one replaced in place is
//! held), or reads a view replaced in place (held with a changed default only). Other objects dropped and created
//! again, such as a view, are not held either: they are missing during the scan, and after a failed one until the
//! next plan is applied.
//!
//! Neither policy touches what needs no such care. A constraint that is itself `NOT VALID` in
//! the desired state keeps its plain add (nobody validates it), as do primary keys, uniques and
//! exclusions (Postgres allows no `NOT VALID` for them), constraints on a partitioned table, and
//! constraints on a table the plan creates or drops (a new table's constraints ride in its
//! `CREATE TABLE`, and an empty one scans nothing). `SET NOT NULL` keeps its plain statement on
//! a table the plan creates or drops, and on a partition's own column (`ancestors`: the catalog
//! carries the ancestors of such a change; it is planned after its ancestors' changes to the same
//! column, which Postgres applies to the partition too, and in the principal case there is no
//! parent change at all — the partition's column is its own, and the plain statement acts on the
//! partition itself, which is sound either way). A partitioned
//! parent's `SET NOT NULL` runs the sequence like any other table's: the planner cannot tell a
//! partitioned parent from the change alone (nothing in a `SetNotNull` says so, and what other
//! changes in the plan say cannot decide it either — the same change must not plan differently
//! because an unrelated change is beside it), and the sequence on a partitioned parent works
//! (its check is added to the parent and validated across its partitions). The generated check's
//! name can collide
//! with an existing constraint of the same name on the table; the add then fails inside its
//! transaction, loudly, before anything is set.
//!
//! # Units
//!
//! A plan runs as an ordered list of units ([`Plan::units`]): a transactional unit is statements
//! that run in one transaction, a non-transactional unit is one statement that runs outside any
//! transaction and commits by itself. The statements keep their order; the units are where a
//! transaction has to end. An enum commit point ([`Plan::commit_after`]) ends one, and each
//! statement in [`Plan::non_transactional`] is one of its own. Earlier units stay committed when a
//! later one fails.
//!
//! # Objects outside the changes
//!
//! A change may reference an object no change creates or drops: one that already exists and is
//! left alone, or one pgmig does not manage (filtered out, or outside the schema in scope). Such a
//! reference orders nothing; the plan assumes the object exists.
//!
//! Removing or reordering enum values is planned by recreating the type
//! ([`Change::RecreateEnum`]): a pre-check per removed value and converted column fails the apply
//! while a row still holds the value, then the new type is created under a temporary name
//! (`<name>_pgmig_new` in the same schema), the columns using the type are converted to it through
//! `text` (their defaults dropped first and, when unchanged, set again after; the constraints and
//! indexes the server prints casting to the type, and the foreign keys touching a converted column
//! on either side, dropped and re-added around it; an index the plan creates whose definition casts
//! to the type is ordered after the recreation, so its cast binds the new type), the old type is
//! dropped and the new one renamed into place — all in the change's own statements, in one
//! transaction, so a failure leaves the old type standing. Changes Postgres cannot make even that
//! way (an enum a kept domain or composite attribute uses, a new base type for a domain something
//! keeps using, a new attribute type for a composite type a table column uses, a new partition
//! key, a column type nothing casts the old one to; see `pgmig_diff` for the partition changes) fail the plan with [`Error::Unsupported`].
//!
//! # Partitions
//!
//! A partitioned table is `CREATE TABLE ... PARTITION BY <key>`; a partition is `CREATE TABLE ...
//! PARTITION OF <parent> [(<its own generated expressions and constraints>)] <bound>` (and `PARTITION BY` when it is
//! partitioned in turn), created after its parent and dropped before it. A `DETACH PARTITION` that
//! leaves the table standing alone runs before the changes to it and to its parent's columns,
//! constraints and indexes (which would reach it); `ATTACH PARTITION` runs after the table and its
//! parent exist, the parent's changes are made, and the table's columns and checks are those of
//! its parent. A re-bound partition (detached and attached again with a new bound) is detached
//! after its parent's changes, which reach it while it is attached, and attached after
//! ([`graph::Object::Inherited`], [`graph::Object::Partition`]); so do the changes to the tables above its
//! parent ([`graph::Object::ChangedAbove`]). Partitions that are detached or
//! dropped leave before others are created or attached under the same parent, which may take their
//! bounds ([`graph::Object::Bound`]), unless the plan has no such order. The rows declared on any table above
//! such a new partition wait for it, and so do the SQL routines whose string body names it, or names
//! something that needs it ([`graph::Object::Named`]). One detached to be dropped goes
//! after its parent's changes too ([`graph::Object::AboveDropped`]), but for one that can only run once it is
//! dropped, and after the foreign keys the plan drops: the detach fails while a row needs
//! the partition through a key that is still there. An index on a partitioned table,
//! which Postgres prints `ON ONLY`, is created on its partitions too. A partition's own default and
//! `NOT NULL` (a column change with `ancestors`) are set after its ancestors' changes to the
//! column, which Postgres applies to it too. A detached partition's drops, renames and alterations
//! of what it has from its parent (named by the detach) run after the detach, which Postgres
//! requires ([`graph::Object::Detached`]); a rename of its copy of an index is sorted like the
//! other renames of copies, after the drop of whatever had the new name.
//!
//! # Views and materialized views
//!
//! Views are created after the schemas, tables, types, sequences and other views their catalog
//! dependencies (`pg_depend` for their `_RETURN` rule) name, and dropped before them; dependent
//! views follow their dependencies and drop in reverse. `CREATE OR REPLACE VIEW` keeps the
//! view's identity but requires its new dependencies and releases its old ones; option changes
//! are `ALTER VIEW ... SET/RESET`. Materialized views create and drop their relation and columns
//! like tables; their indexes are plain `CREATE INDEX`/`DROP INDEX` statements that require the
//! materialized view (and its columns) and are dropped before it. `CREATE MATERIALIZED VIEW`
//! creates the view `WITH NO DATA` when its desired populated state is false or
//! [`PlanOptions::matview_no_data`] is set, and `WITH DATA` otherwise. Comments wait for the
//! view or materialized view to exist.
//!
//! A view, materialized view or routine in the way of another change (a column type change, a
//! recreated enum) is a drop and a create in the changes (see `pgmig_diff`, "Dependent objects").
//! The drop runs before that change and the create after it ([`graph::Object::OldColumn`],
//! [`graph::Object::NewColumn`]).
//!
//! # Functions and procedures
//!
//! Functions and procedures are created after the schemas and user-defined types their signatures
//! reference and before they are dropped in reverse; they share one [`Object::Routine`] identity
//! (Postgres function and procedure signatures share `pg_proc`), so a drop and create of one
//! signature runs drop first. `CREATE OR REPLACE` replaces a routine in place and changes what its
//! signature references; `CREATE [OR REPLACE]` carries the routine's language, attributes and
//! `SET` options. Comments wait for the routine to exist.
//!
//! # Extensions
//!
//! `CREATE EXTENSION` and `ALTER EXTENSION ... SET SCHEMA` run in the phase of the other type
//! creates, before every table, column and domain that may use what they provide, and after
//! the schemas they install into (an explicitly chosen non-default schema is named with
//! `WITH SCHEMA`, created first when the plan creates it; a backend-default schema —
//! recorded `public` or `pg_catalog` — is never named, so each backend installs its own
//! default). `DROP EXTENSION` runs with the type drops, after the tables, columns and
//! types that used it have been dropped or changed away, and before the schemas go. The
//! graph cannot tie a use to an extension — an extension's types are not modeled, so a
//! `citext` column names a type no change creates — so the phases carry the order, and an
//! object's use outside the diff (a view the extension provides a function to) is dropped
//! only under the `cascade` policy, as with other drops.
//!
//! # Domains and composite types
//!
//! A domain or composite type is created after the types it is over or its attributes use, and
//! before the tables, columns, domains and composite types that use it; it is dropped after them.
//! `CREATE DOMAIN` carries the validated checks, and `NOT VALID` ones are added after it.
//!
//! # Renames
//!
//! The renames of rename hints (`RenameTable`, `RenameColumn`, `RenameEnum`, `RenameDomain`,
//! `RenameCompositeType`, `RenameSequence`, `RenameIndex` other than a detached partition's of its
//! copy of an index; see [`pgmig_diff::rename`]) are not sorted: they run first, before even the added enum values, because every other change names the
//! objects as they are called once the renames are made. Types, sequences and tables go first, then
//! columns and indexes, which are named by their table's new name. A rename never uses `IF EXISTS`,
//! and its statement is the same whatever [`PlanOptions::if_exists`] says. They are no commit point:
//! only an added enum value is. The policy ([`skip`]) still sees what each creates (the new name)
//! and drops (the old one), so a skipped rename takes with it the changes that name the new object.
//!
//! # Reference data
//!
//! The rows of declared tables ([`pgmig_diff::rows`]) are changed in the order the diff gives them, once the
//! tables they are in are ready: columns added, converted and dropped, constraints and unique
//! indexes that go dropped, as well as the foreign keys and tables that reference them. What checks or reads the rows
//! comes after them: `SET NOT NULL`, new constraints (a foreign key that references the table included),
//! indexes and materialized views. Rows of a partitioned table also wait for a partition the plan
//! attaches, unless the plan adds one of those to the partitioned table: the attach comes after it, so the
//! rows go first and must fit the partitions there are. The rows run in the plan's transaction. Values are written as quoted
//! literals, which the server converts to the column's type.
//!
//! # Locks
//!
//! [`plan_with_kinds`] also says what kind of step each statement is; [`locks`] says which locks a
//! kind takes and whether it rewrites or scans a table, per Postgres version.
//!
//! # Policy
//!
//! [`skip`] leaves chosen kinds of change out before planning, with the changes that depend on
//! them (see [`policy`]).

pub mod graph;
pub mod locks;
pub mod policy;
pub mod statement_rules;

pub use locks::{Effects, StepKind, TableLock};
pub use policy::{Cause, Skipped, skip};
pub use statement_rules::{InvalidRule, Judged, StatementPolicy, StatementRule, Violation};

use std::collections::{BTreeMap, BTreeSet};

use graph::{Deps, Node, Object, Turn};
use pgmig_diff::{Change, CommentTarget, EnumPosition, PartitionIndex, expression_names, temporary_not_null_name};
use pgmig_model::{
    Column, Constraint, ConstraintKind, Dependency, DomainConstraint, Enum, Extension, Generated, GeneratedColumn, GeneratedKind, Identity,
    OwnedBy, PartitionOf, QualName, ReplicaIdentity, Routine, RoutineId, Sequence, SequenceOptions, View, ViewColumn, ViewOptions,
    extension_schema_key, is_default_extension_schema, quote_ident, quote_literal,
};
use serde::{Deserialize, Serialize};

/// Serialized as `{"statements": [...], "commit_after": <index or null>}`, and
/// `"non_transactional": [...]` after them when some statement runs outside a transaction. Without
/// the field, as written before it existed, every statement is transactional. Reading refuses a
/// `non_transactional` that is not strictly ascending or names a statement the plan does not have.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PlanWire")]
pub struct Plan {
    pub statements: Vec<String>,
    /// The index of the last statement that must be committed before the statements after it run
    /// (see the module doc); `None` when the whole plan can run in one transaction.
    pub commit_after: Option<usize>,
    /// The indexes (ascending) of the statements that cannot run in a transaction and run outside
    /// one, each as a unit of its own (`CREATE INDEX CONCURRENTLY`), and of those that must not share
    /// one with the statements before them (`VALIDATE CONSTRAINT`; see the module doc).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub non_transactional: Vec<usize>,
}

/// What [`Plan`] is read from, before its `non_transactional` is checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanWire {
    statements: Vec<String>,
    commit_after: Option<usize>,
    #[serde(default)]
    non_transactional: Vec<usize>,
}

impl TryFrom<PlanWire> for Plan {
    type Error = String;

    fn try_from(w: PlanWire) -> Result<Plan, String> {
        let PlanWire { statements, commit_after, non_transactional } = w;
        if let Some(i) = non_transactional.iter().find(|&&i| i >= statements.len()) {
            return Err(format!("non_transactional: statement {i} does not exist (the plan has {})", statements.len()));
        }
        if let Some(pair) = non_transactional.windows(2).find(|p| p[0] >= p[1]) {
            return Err(format!(
                "non_transactional: expected strictly ascending statement indexes, but {} is followed by {}",
                pair[0], pair[1]
            ));
        }
        Ok(Plan { statements, commit_after, non_transactional })
    }
}

/// A run of a plan's statements ([`Plan::units`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The statements, by index in [`Plan::statements`].
    pub statements: std::ops::Range<usize>,
    /// Whether they run in one transaction; if not, the unit is one statement and it commits by
    /// itself.
    pub transactional: bool,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    /// The plan as a SQL script: one statement per entry, each ending in `;`, with
    /// [`COMMIT_MARKER`] at the commit point, and each non-transactional statement preceded by
    /// [`NO_TRANSACTION_MARKER`], or [`VALIDATE_MARKER`] when it validates a constraint.
    pub fn to_sql(&self) -> String {
        let mut out = String::new();
        for (i, statement) in self.statements.iter().enumerate() {
            if i > 0 && self.commit_after == Some(i - 1) {
                out.push_str(COMMIT_MARKER);
            }
            if self.is_non_transactional(i) {
                out.push_str(if validates_constraint(statement) { VALIDATE_MARKER } else { NO_TRANSACTION_MARKER });
            }
            out.push_str(statement);
            out.push_str(";\n");
        }
        out
    }

    fn is_non_transactional(&self, i: usize) -> bool {
        self.non_transactional.contains(&i)
    }

    /// The plan as the units that run in order, each committed before the next one starts: the
    /// stretches between commit points and non-transactional statements, and each of those
    /// statements. Empty for an empty plan.
    pub fn units(&self) -> Vec<Unit> {
        let n = self.statements.len();
        let mut out = Vec::new();
        let mut start = 0;
        let end_transaction = |out: &mut Vec<Unit>, start: &mut usize, end: usize| {
            if end > *start {
                out.push(Unit { statements: *start..end, transactional: true });
            }
            *start = end;
        };
        for i in 0..n {
            if self.is_non_transactional(i) {
                end_transaction(&mut out, &mut start, i);
                out.push(Unit { statements: i..i + 1, transactional: false });
                start = i + 1;
            } else if self.commit_after == Some(i) {
                end_transaction(&mut out, &mut start, i + 1);
            }
        }
        end_transaction(&mut out, &mut start, n);
        out
    }

    /// The SQL script of `unit`: its statements, each ending in `;`.
    pub fn unit_sql(&self, unit: &Unit) -> String {
        self.statements[unit.statements.clone()].iter().map(|s| format!("{s};\n")).collect()
    }
}

/// Marks [`Plan::commit_after`] in [`Plan::to_sql`]: a comment for the reader, then the
/// `-- pgmig:commit` directive. `migrate apply` keys on the directive, never on the comment.
pub const COMMIT_MARKER: &str = "-- New enum values cannot be used in the transaction that adds them.\n-- pgmig:commit\n";

/// Precedes a statement of [`Plan::non_transactional`] in [`Plan::to_sql`]: a comment for the
/// reader, then the `-- pgmig:notx` directive on the statement. An edited plan keeps the
/// statement outside a transaction as long as the directive stays above it.
pub const NO_TRANSACTION_MARKER: &str = "-- Runs outside a transaction: Postgres refuses it inside one.\n-- pgmig:notx\n";

/// [`NO_TRANSACTION_MARKER`] for a `VALIDATE CONSTRAINT`, which Postgres allows in a transaction.
pub const VALIDATE_MARKER: &str =
    "-- Runs outside a transaction: the scan must not hold the lock that added the constraint.\n-- pgmig:notx\n";

/// Whether `statement`, one of a plan's, is an `ALTER TABLE ... VALIDATE CONSTRAINT`.
pub fn validates_constraint(statement: &str) -> bool {
    statement.starts_with("ALTER TABLE ") && statement.contains(" VALIDATE CONSTRAINT ")
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Statements that each need the next one to run first (and the last needs the first).
    #[error("the changes depend on each other in a cycle: {}", .0.join("; "))]
    Cycle(Vec<String>),
    /// Changes that cannot be planned, one message each.
    #[error("unsupported changes: {}", .0.join("; "))]
    Unsupported(Vec<String>),
}

/// How a plan prints object names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOptions {
    /// Objects in this schema are printed unqualified (`CREATE TABLE t`, not `public.t`): the plan
    /// is meant to run with the schema first on the `search_path`. Names in other schemas, and
    /// SQL the server printed (types, defaults, constraint definitions), are left as they are:
    /// inspection prints those schema-qualified (`'a'::public.mood`, `REFERENCES public.b(id)`).
    pub unqualified_schema: Option<String>,
    /// Create and drop indexes `CONCURRENTLY`, each such statement in a unit outside a transaction,
    /// and add primary keys and unique constraints by building their index that way and attaching
    /// it with `USING INDEX` (see the module doc). Absent from older JSON: false.
    #[serde(default)]
    pub concurrent_indexes: bool,
    /// `IF NOT EXISTS` on the creating statements Postgres has it for (`CREATE SCHEMA`, `CREATE
    /// TABLE`, `CREATE SEQUENCE`, `CREATE INDEX`, `ADD COLUMN`) and `IF EXISTS` on dropping ones
    /// (`DROP SCHEMA`/`TABLE`/`VIEW`/`MATERIALIZED VIEW`/`SEQUENCE`/`INDEX`/`TYPE`/`DOMAIN`, `DROP
    /// COLUMN`, `DROP CONSTRAINT`, `DROP ATTRIBUTE`), so a plan can run again over a database it
    /// was partly applied to. Postgres has no `IF NOT EXISTS` for `CREATE TYPE`, `CREATE DOMAIN`,
    /// `CREATE VIEW`, `CREATE MATERIALIZED VIEW` or `ADD CONSTRAINT`, and no `IF EXISTS` for
    /// `ALTER INDEX ... ATTACH PARTITION`: those stay as they are.
    /// Absent from older JSON: false.
    #[serde(default)]
    pub if_exists: bool,
    /// `CASCADE` on `DROP SCHEMA`/`TABLE`/`VIEW`/`MATERIALIZED VIEW`/`FUNCTION`/`PROCEDURE`/
    /// `SEQUENCE`/`INDEX`/`TYPE`/`DOMAIN` and on `DROP COLUMN` and `DROP CONSTRAINT`: Postgres then
    /// also drops what depends on the object without listing it. Not on `DROP INDEX CONCURRENTLY`,
    /// which has no `CASCADE`. Absent from older JSON: false.
    #[serde(default)]
    pub cascade: bool,
    /// Add `CHECK` and `FOREIGN KEY` constraints to a table that exists before the plan as
    /// `NOT VALID`, then `VALIDATE CONSTRAINT` in a unit of its own once the add is committed, so
    /// the validation scan runs without blocking writes (see the module doc). Absent from older JSON: false.
    #[serde(default)]
    pub not_valid_constraints: bool,
    /// Set `NOT NULL` on a column of an existing table via a validated temporary check
    /// constraint (`pgmig_not_null_<column>`), so the scan proving there are no nulls runs
    /// without the exclusive lock `SET NOT NULL` would otherwise hold it under: the validation is
    /// a unit of its own, after the check's add is committed (see the module doc). Absent from older JSON: false.
    #[serde(default)]
    pub set_not_null_via_check: bool,
    /// Create materialized views `WITH NO DATA`, whatever their desired populated state says: the
    /// plan creates every materialized view unpopulated, and `REFRESH MATERIALIZED VIEW` populates
    /// it when wanted. Absent from older JSON, and left out of it when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub matview_no_data: bool,
    /// The major version of the Postgres server the plan is for (`17`), when it is known: a change that
    /// only a later version can make in place (`SET EXPRESSION`) is refused, and so is one when the
    /// version is not known. Absent from older JSON, and left out of it when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<u32>,
}

impl PlanOptions {
    /// `name` as statements print it.
    pub fn name(&self, name: &QualName) -> String {
        match &self.unqualified_schema {
            Some(s) if *s == name.schema => quote_ident(&name.name),
            _ => name.to_string(),
        }
    }
}

/// [`plan_with`] with qualified names.
pub fn plan(changes: &[Change]) -> Result<Plan, Error> {
    plan_with(changes, &PlanOptions::default())
}

pub fn plan_with(changes: &[Change], opts: &PlanOptions) -> Result<Plan, Error> {
    plan_with_kinds(changes, opts).map(|(plan, _)| plan)
}

/// [`plan_with`], and the kind of each of [`Plan::statements`].
pub fn plan_with_kinds(changes: &[Change], opts: &PlanOptions) -> Result<(Plan, Vec<StepKind>), Error> {
    let unsupported: Vec<String> = changes.iter().filter_map(|c| unsupported(c, opts)).collect();
    if !unsupported.is_empty() {
        return Err(Error::Unsupported(unsupported));
    }
    let whole: BTreeSet<&QualName> = changes
        .iter()
        .filter_map(|c| match c {
            Change::CreateTable(t) | Change::DropTable { table: t, .. } => Some(&t.name),
            Change::CreateMaterializedView(m) | Change::DropMaterializedView(m) => Some(&m.name),
            _ => None,
        })
        .collect();
    // Tables that lose a primary key or unique constraint in the plan: a key added there is built
    // before the old one goes ([`Replaced`]) or keeps the plain `ADD CONSTRAINT`, so the table never
    // goes without a key (or without the foreign keys to it) while an index builds.
    let rekeyed: BTreeSet<&QualName> = changes
        .iter()
        .filter_map(|c| match c {
            Change::DropConstraint { table, constraint, .. }
                if matches!(constraint.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique) =>
            {
                Some(table)
            }
            _ => None,
        })
        .collect();
    let tables = Tables {
        whole,
        rekeyed,
        partitions: Partitions::of(changes),
        continued: Continued::of(changes),
        defaulted: Defaulted::of(changes),
    };
    // Hinted renames run first, whatever else is planned: every other change names the objects as
    // they are called once the renames are made (see [`pgmig_diff::rename`]). A detached
    // partition's renames of its copies of its parent's indexes are sorted with the rest: they
    // follow the detach, and the drop of whatever had the name before ([`graph::Object::Detached`]).
    let hinted = |c: &&Change| rename_rank(c).is_some() && !tables.partitions.copy_change(c);
    let mut renames: Vec<&Change> = changes.iter().filter(hinted).collect();
    renames.sort_by_key(|c| rename_rank(c));
    let (adds, rest): (Vec<&Change>, Vec<&Change>) =
        changes.iter().filter(|c| !hinted(c)).partition(|c| matches!(c, Change::AddEnumValue { .. }));
    let mut plan = Plan::default();
    plan.statements.extend(renames.iter().map(|c| statement(c, opts)));
    let mut kinds: Vec<StepKind> = renames.iter().map(|c| StepKind::of(c, opts.matview_no_data)).collect();
    let renamed = plan.statements.len();
    for step in sorted(&adds, &renames, opts, &tables)?.into_iter().flatten() {
        plan.statements.push(step.sql);
        kinds.push(step.kind);
    }
    plan.commit_after = (plan.statements.len() > renamed && !rest.is_empty()).then(|| plan.statements.len() - 1);
    for step in sorted(&rest, &renames, opts, &tables)?.into_iter().flatten() {
        if step.non_transactional {
            plan.non_transactional.push(plan.statements.len());
        }
        plan.statements.push(step.sql);
        kinds.push(step.kind);
    }
    Ok((plan, kinds))
}

/// Where a hinted rename runs among the renames: types and tables first, then the columns and
/// indexes, which are named by their table's new name. `None` for a change that is not one.
fn rename_rank(change: &Change) -> Option<u8> {
    match change {
        Change::RenameEnum { .. }
        | Change::RenameDomain { .. }
        | Change::RenameCompositeType { .. }
        | Change::RenameSequence { .. }
        | Change::RenameTable { .. } => Some(0),
        Change::RenameColumn { .. } => Some(1),
        Change::RenameIndex { .. } => Some(2),
        _ => None,
    }
}

/// What the plan does to whole tables, which decides where the concurrent-index policy applies.
struct Tables<'a> {
    /// Tables the plan creates or drops: their indexes are not built or dropped concurrently.
    whole: BTreeSet<&'a QualName>,
    /// Tables that lose a primary key or unique constraint (see [`plan_with`]).
    rekeyed: BTreeSet<&'a QualName>,
    partitions: Partitions<'a>,
    continued: Continued<'a>,
    defaulted: Defaulted<'a>,
}

/// The sequences a plan replaces with new ones that go on from their position: a `serial` column's
/// when it becomes an identity, an identity's when it becomes `serial`.
pub(crate) struct Continued<'a> {
    /// The name each old sequence has from the creation of the new one until its own drop.
    /// A sequence that several identities go on from, or that the plan keeps, is not renamed.
    renamed: BTreeMap<&'a QualName, QualName>,
    /// New sequences, by name, and the identity each goes on from.
    created: BTreeMap<&'a QualName, FromIdentity<'a>>,
}

/// The dropped identity a new sequence goes on from.
#[derive(Clone, Copy)]
struct FromIdentity<'a> {
    table: &'a QualName,
    column: &'a str,
    sequence: &'a QualName,
    /// Whether both sequences have the same start.
    same_start: bool,
}

impl<'a> Continued<'a> {
    pub(crate) fn of(changes: &'a [Change]) -> Continued<'a> {
        let mut dropped = BTreeSet::new();
        let mut new = BTreeSet::new();
        let mut added: BTreeMap<&QualName, usize> = BTreeMap::new();
        let mut created = BTreeMap::new();
        for c in changes {
            match c {
                Change::DropSequence(s) => {
                    dropped.insert(&s.name);
                }
                Change::CreateSequence(s) => {
                    new.insert(&s.name);
                }
                Change::AddIdentity { continues: Some(from), .. } => *added.entry(&from.name).or_default() += 1,
                Change::DropIdentity { table, column, sequence, continued_by: Some(to) } => {
                    created.insert(&to.name, FromIdentity { table, column, sequence, same_start: to.same_start });
                }
                _ => {}
            }
        }
        created.retain(|to, _| new.contains(to));
        let once = added.into_iter().filter(|(name, n)| *n == 1 && dropped.contains(name)).map(|(name, _)| name);
        let mut renamed = BTreeMap::new();
        let mut taken = BTreeSet::new();
        for name in once.chain(created.values().map(|from| from.sequence)) {
            renamed.insert(name, temporary_name(name, "_pgmig_old", &mut taken));
        }
        Continued { renamed, created }
    }

    /// Orders the statements of [`Continued::steps`]: the step that renames the old sequence frees
    /// its name, and the drop of the old sequence comes after it. A replaced view or routine can stop
    /// using the old sequence under either name, so it only goes before that drop.
    fn deps(&self, change: &Change, d: &mut Deps) {
        let sequence = |name: &QualName| Object::Sequence(name.clone());
        match change {
            Change::AddIdentity { continues: Some(from), .. } => match self.renamed.get(&from.name) {
                Some(old) => {
                    d.drops.push(sequence(&from.name));
                    d.releases.push(sequence(old));
                }
                None => {
                    // The old sequence still has its name; the identity's gets another.
                    d.creates.retain(|o| *o != sequence(&from.name));
                    d.releases.push(sequence(&from.name));
                }
            },
            Change::CreateSequence(s) => {
                if let Some((from, old)) = self.created.get(&s.name).and_then(|from| Some((from, self.renamed.get(from.sequence)?))) {
                    d.drops.push(sequence(from.sequence));
                    d.releases.push(sequence(old));
                }
            }
            Change::DropSequence(Sequence { name, .. }) | Change::DropIdentity { sequence: name, .. } => {
                if let Some(old) = self.renamed.get(name) {
                    d.drops = vec![sequence(old)];
                }
            }
            Change::ReplaceView { .. } | Change::ReplaceFunction { .. } | Change::ReplaceProcedure { .. } => {
                for o in &mut d.releases {
                    if let Object::Sequence(name) = o
                        && let Some(old) = self.renamed.get(name)
                    {
                        *o = sequence(old);
                    }
                }
            }
            _ => {}
        }
    }

    /// The statements of a change that creates a sequence going on from another, or drops that one.
    fn steps(&self, change: &Change, opts: &PlanOptions) -> Option<Vec<Step>> {
        let n = |q: &QualName| opts.name(q);
        let rename = |from: &QualName, to: &QualName| format!("ALTER SEQUENCE {} RENAME TO {}", n(from), quote_ident(&to.name));
        // Nothing is copied when a changed start is already past the old position.
        let copy = |new: String, options: &SequenceOptions, from: &QualName, same_start: bool| {
            let sql = format!("SELECT setval({new}, last_value, is_called) FROM {}", n(from));
            let reached = if options.increment > 0 { ">=" } else { "<=" };
            if same_start { sql } else { format!("{sql} WHERE last_value {reached} {}", options.start) }
        };
        let on_sequence = |sql: String| Step::new(StepKind::NoTable, sql);
        Some(match change {
            Change::AddIdentity { table, column, identity, continues: Some(from), .. } => {
                let owned_by =
                    |owner: &str| Step::new(StepKind::SetSequenceOwner, format!("ALTER SEQUENCE {} OWNED BY {owner}", n(&from.name)));
                let mut steps = Vec::new();
                // `pg_get_serial_sequence` finds an owned sequence as well as the identity's.
                if from.owned {
                    steps.push(owned_by("NONE"));
                }
                let old = self.renamed.get(&from.name);
                steps.extend(old.map(|old| on_sequence(rename(&from.name, old))));
                steps.push(Step::of(change, opts));
                let new = format!("pg_get_serial_sequence({}, {})", quote_literal(&n(table)), quote_literal(column));
                steps.push(on_sequence(copy(new, &identity.options, old.unwrap_or(&from.name), from.same_start)));
                if from.owned && old.is_none() {
                    steps.push(owned_by(&format!("{}.{}", n(table), quote_ident(column))));
                }
                steps
            }
            Change::CreateSequence(s) => {
                let from = *self.created.get(&s.name)?;
                let old = self.renamed.get(from.sequence)?;
                vec![
                    // An insert locks the table and then the sequence. An identity column is `NOT NULL` already, so this
                    // only locks, and unlike `LOCK TABLE` it is allowed outside a transaction (`--tx-mode none`).
                    Step::new(
                        StepKind::LockTable,
                        format!("ALTER TABLE {} ALTER COLUMN {} SET NOT NULL", n(from.table), quote_ident(from.column)),
                    ),
                    on_sequence(rename(from.sequence, old)),
                    Step::of(change, opts),
                    on_sequence(copy(quote_literal(&n(&s.name)), &s.options, old, from.same_start)),
                ]
            }
            Change::DropSequence(s) => {
                let old = self.renamed.get(&s.name)?;
                vec![Step::of(&Change::DropSequence(Sequence { name: old.clone(), ..s.clone() }), opts)]
            }
            _ => return None,
        })
    }
}

/// `name` with `suffix` (and a number, when `taken` has that), which it adds to `taken`.
fn temporary_name(name: &QualName, suffix: &str, taken: &mut BTreeSet<QualName>) -> QualName {
    let mut n = 1;
    loop {
        let suffix = if n == 1 { suffix.to_owned() } else { format!("{suffix}{n}") };
        // Postgres cuts identifiers to 63 bytes.
        let mut end = name.name.len().min(63 - suffix.len());
        while !name.name.is_char_boundary(end) {
            end -= 1;
        }
        let new = QualName::new(name.schema.clone(), format!("{}{suffix}", &name.name[..end]));
        if taken.insert(new.clone()) {
            return new;
        }
        n += 1;
    }
}

/// The columns whose default or identity a plan sets, while it inserts declared rows that leave them
/// out: the rows take their value from it.
struct Defaulted<'a> {
    columns: BTreeSet<(&'a QualName, &'a str)>,
    /// Those that become an identity.
    identities: BTreeSet<(&'a QualName, &'a str)>,
}

impl<'a> Defaulted<'a> {
    fn of(changes: &'a [Change]) -> Defaulted<'a> {
        let mut inserts: BTreeMap<&QualName, &[String]> = BTreeMap::new();
        for c in changes {
            if let Change::InsertRows { table, columns, .. } = c {
                inserts.insert(table, columns);
            }
        }
        let (mut columns, mut identities) = (BTreeSet::new(), BTreeSet::new());
        for c in changes {
            let (Change::SetDefault { table, column, .. } | Change::AddIdentity { table, column, .. }) = c else { continue };
            if inserts.get(table).is_some_and(|listed| !listed.contains(column)) {
                columns.insert((table, column.as_str()));
                if matches!(c, Change::AddIdentity { .. }) {
                    identities.insert((table, column.as_str()));
                }
            }
        }
        Defaulted { columns, identities }
    }

    fn deps(&self, change: &Change, d: &mut Deps) {
        match change {
            Change::SetDefault { table, column, .. } | Change::AddIdentity { table, column, .. }
                if self.columns.contains(&(table, column.as_str())) =>
            {
                d.settles.push(Object::Defaults(table.clone()));
            }
            // An identity needs its column to be NOT NULL first, and the rows need the identity.
            Change::SetNotNull { table, column, .. } if self.identities.contains(&(table, column.as_str())) => {
                d.after.retain(|o| *o != Object::Rows(table.clone()));
            }
            _ => {}
        }
    }
}

/// The partitions a plan detaches and attaches, which order the changes to their parents (see
/// [`graph::Object::Inherited`]).
pub(crate) struct Partitions<'a> {
    /// Partitioned tables a partition is detached from or attached to.
    parents: BTreeSet<&'a QualName>,
    /// The tables above the parent of each re-bound partition (see [`graph::Object::ChangedAbove`]).
    above_rebound: BTreeSet<&'a QualName>,
    /// Partitioned tables a plan attaches a partition to or drops a partition of: a new index on
    /// one keeps the plain `CREATE INDEX ... ON <parent>` so the partition's table change and the
    /// index agree, and no partition is left without its copy when the parent index is attached.
    attached_or_dropped: BTreeSet<&'a QualName>,
    /// Tables a plan detaches from or attaches to a partitioned table.
    moved: BTreeSet<&'a QualName>,
    /// Partitions detached and attached again with a new bound.
    rebound: BTreeSet<&'a QualName>,
    /// Partitions detached only to be dropped.
    detached_to_drop: BTreeSet<&'a QualName>,
    /// The partitions in `detached_to_drop` below each partitioned table, at any depth (see
    /// [`graph::Object::AboveDropped`]).
    dropped_below: BTreeMap<&'a QualName, BTreeSet<&'a QualName>>,
    /// The partitions that give up their bounds, detached or dropped, by parent (see
    /// [`graph::Object::Bound`]).
    leaving: BTreeMap<&'a QualName, BTreeSet<&'a QualName>>,
    /// All the partitioned tables that the partitions in `leaving` are partitions of, by parent.
    ancestors: BTreeMap<&'a QualName, &'a [QualName]>,
    /// The detached partitions' indexes and constraints from their parents, by table (see
    /// [`Change::DetachPartition`]).
    copies: BTreeMap<&'a QualName, (&'a [String], &'a [String])>,
    /// Partitioned tables with a change their partitions have too that waits for declared rows (a new
    /// index, constraint or `SET NOT NULL`). An attach follows it, so the rows cannot wait for the attach.
    rows_before_attach: BTreeSet<&'a QualName>,
    /// The declared rows a partition leaves after, by partition (see [`rows_before_leaving`]).
    after_rows: BTreeMap<&'a QualName, Vec<Object>>,
    /// The columns dropped and added again, by table and name, with the partitions whose copies go and come back
    /// with them (see [`Change::DropColumn`]).
    remade: BTreeMap<(&'a QualName, &'a str), &'a [QualName]>,
    /// The names of the columns the plan adds or gives another type or expression (see
    /// [`graph::Object::InheritedColumn`]).
    changed_columns: BTreeSet<&'a str>,
}

impl<'a> Partitions<'a> {
    pub(crate) fn of(changes: &'a [Change]) -> Partitions<'a> {
        let (mut detached, mut attached, mut parents) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        let (mut attached_or_dropped, mut dropped) = (BTreeSet::new(), BTreeSet::new());
        let mut copies = BTreeMap::new();
        let mut referenced = BTreeSet::new();
        let mut leaving: BTreeMap<&QualName, BTreeSet<&QualName>> = BTreeMap::new();
        let (mut above, mut parent_of) = (BTreeMap::new(), BTreeMap::new());
        for c in changes {
            match c {
                Change::DetachPartition {
                    table, parent, inherited_indexes, inherited_constraints, ancestors, referenced: held, ..
                } => {
                    above.insert(parent, ancestors.as_slice());
                    if *held {
                        referenced.insert(table);
                    }
                    parent_of.insert(table, parent);
                    detached.insert(table);
                    leaving.entry(parent).or_default().insert(table);
                    parents.insert(parent);
                    copies.insert(table, (inherited_indexes.as_slice(), inherited_constraints.as_slice()));
                }
                Change::AttachPartition { table, partition_of, .. } => {
                    attached.insert(table);
                    parents.insert(&partition_of.parent);
                    attached_or_dropped.insert(&partition_of.parent);
                }
                Change::DropTable { table, ancestors, .. } => {
                    dropped.insert(&table.name);
                    if let Some(p) = &table.partition_of {
                        above.insert(&p.parent, ancestors.as_slice());
                        parents.insert(&p.parent);
                        leaving.entry(&p.parent).or_default().insert(&table.name);
                        attached_or_dropped.insert(&p.parent);
                    }
                }
                _ => {}
            }
        }
        let rebound: BTreeSet<&QualName> = detached.intersection(&attached).copied().collect();
        let moved = detached.union(&attached).copied().collect();
        copies.retain(|t, _| !rebound.contains(t));
        let detached_to_drop: BTreeSet<&QualName> = detached.intersection(&dropped).copied().collect();
        let mut dropped_below: BTreeMap<&QualName, BTreeSet<&QualName>> = BTreeMap::new();
        for c in changes {
            if let Change::DetachPartition { table, parent, ancestors, .. } = c
                && detached_to_drop.contains(table)
            {
                for t in ancestors.iter().chain([parent]) {
                    dropped_below.entry(t).or_default().insert(table);
                }
            }
        }
        let after_rows = rows_before_leaving(changes, &rebound, &referenced);
        let rows_before_attach = changes.iter().filter(|c| !waits_for_rows(c).is_empty()).filter_map(inherited_by_partitions).collect();
        let added =
            |c: &Change| if let Change::AddColumn { table, column } = c { Some((table.clone(), column.name.clone())) } else { None };
        let added: BTreeSet<(QualName, String)> = changes.iter().filter_map(added).collect();
        let remade = changes.iter().filter_map(|c| match c {
            Change::DropColumn { table, column, partitions, .. } if added.contains(&(table.clone(), column.clone())) => {
                Some(((table, column.as_str()), partitions.as_slice()))
            }
            _ => None,
        });
        let remade = remade.collect();
        let changed_columns = changes.iter().filter_map(changed_column).collect();
        let above_rebound = rebound
            .iter()
            .filter_map(|t| parent_of.get(t))
            .flat_map(|p| above.get(p).copied().into_iter().flatten().filter(move |t| t != p))
            .collect();
        Partitions {
            parents,
            above_rebound,
            attached_or_dropped,
            moved,
            rebound,
            detached_to_drop,
            dropped_below,
            leaving,
            ancestors: above,
            copies,
            rows_before_attach,
            after_rows,
            remade,
            changed_columns,
        }
    }

    /// Whether the detach of `table` runs after the changes to its parent, as it leaves no table
    /// standing alone that they must not reach.
    fn detached_late(&self, table: &QualName) -> bool {
        self.rebound.contains(table) || self.detached_to_drop.contains(table)
    }

    /// Whether the plan attaches a partition to `table` or drops one of it, or does so to one of its
    /// `partitions`, at any depth: a new index on `table` is then the plain statement (see
    /// [`partitioned_index_steps`]).
    fn attached_or_dropped_below(&self, table: &QualName, partitions: &[PartitionIndex]) -> bool {
        self.attached_or_dropped.contains(table) || partitions.iter().any(|p| self.attached_or_dropped.contains(&p.table))
    }

    /// `parent`, which partitions leave, and the partitioned tables it is a partition of; none when no partition
    /// leaves it.
    fn above(&self, parent: &QualName) -> &'a [QualName] {
        self.ancestors.get(parent).copied().unwrap_or_default()
    }

    /// A partition's bounds are free once it is detached or dropped, and a partition is created or
    /// attached after all that leave its parent: bounds are only text here, so which of them
    /// overlap is not known.
    fn bound_deps(&self, change: &Change, d: &mut Deps) {
        let parent = match change {
            Change::DetachPartition { table, .. } => {
                d.settles.extend([Object::Bound(table.clone()), Object::Left(table.clone())]);
                d.after.extend(self.after_rows.get(table).into_iter().flatten().cloned());
                return;
            }
            // One detached first has left already.
            Change::DropTable { table, .. } if table.partition_of.is_some() && !self.detached_to_drop.contains(&table.name) => {
                d.settles.extend([Object::Bound(table.name.clone()), Object::Left(table.name.clone())]);
                d.after.extend(self.after_rows.get(&table.name).into_iter().flatten().cloned());
                return;
            }
            Change::CreateTable(t) => {
                let parent = t.partition_of.as_ref().map(|p| &p.parent);
                // It can be held back past the declared rows, and takes those of every table above it.
                d.settles.extend(parent.into_iter().flat_map(|p| self.above(p)).cloned().map(Object::ReadyForRows));
                parent
            }
            Change::AttachPartition { table, partition_of, .. } => {
                // Detached early for a new partition, a re-bound one takes no rows and shows none until it is back.
                if self.rebound.contains(table) {
                    if !self.after_rows.contains_key(table) {
                        let above = self.above(&partition_of.parent).iter().filter(|t| !self.rows_before_attach.contains(t));
                        d.settles.extend(above.cloned().map(Object::ReadyForRows));
                    }
                    d.settles.push(Object::Named(table.clone()));
                }
                Some(&partition_of.parent)
            }
            Change::CreateMaterializedView(_) => {
                d.after.extend(self.rebound.iter().map(|t| Object::Named((*t).clone())));
                return;
            }
            // The plain statement (see [`partitioned_index_steps`]) names no partition, and one created
            // later gets the index from its parent: waiting for it would hold back the detach of a
            // re-bound partition, which follows the index and frees the bounds the new one takes.
            Change::CreateIndex { table, partitions, .. } if self.attached_or_dropped_below(table, partitions) => {
                d.requires.retain(|o| !partitions.iter().any(|p| *o == Object::Table(p.table.clone())));
                return;
            }
            _ => None,
        };
        let leaving = parent.and_then(|p| self.leaving.get(p)).into_iter().flatten();
        d.after.extend(leaving.map(|t| Object::Bound((*t).clone())));
    }

    /// The detached partition whose index or constraint from its parent `change` drops, renames
    /// or alters, if it does.
    fn copy_of(&self, change: &Change) -> Option<&'a QualName> {
        let (table, name, index) = match change {
            // On a detached partition, any `NOT NULL` may be one it has from its parent.
            Change::RenameNotNull { table, .. } => return self.copies.get_key_value(table).map(|(&t, _)| t),
            Change::DropIndex { table, index } => (table, &index.name, true),
            Change::RenameIndex { table, from, .. } => (table, from, true),
            Change::DropConstraint { table, constraint, .. } => (table, &constraint.name, false),
            Change::RenameConstraint { table, from, .. } => (table, from, false),
            Change::AlterConstraint { table, to } => (table, &to.name, false),
            _ => return None,
        };
        let (&t, &(indexes, constraints)) = self.copies.get_key_value(table)?;
        if index { indexes } else { constraints }.contains(name).then_some(t)
    }

    /// The changed columns that new partition `t`'s own generated expressions are, or use: a change to its
    /// ancestors' would overwrite the expression, be refused because of it, or add what it uses.
    fn generated_from(&self, t: &pgmig_model::Table) -> Vec<Object> {
        if t.partition_of.is_none() {
            return Vec::new();
        }
        let own: Vec<_> = t.columns.iter().filter_map(|c| Some((&c.name, &c.generated.as_ref()?.expression))).collect();
        let uses = |name: &str| own.iter().any(|(column, e)| *column == name || expression_names(e, name));
        self.changed_columns.iter().filter(|c| uses(c)).map(|c| Object::InheritedColumn((*c).to_owned())).collect()
    }

    /// Whether `change` drops, renames or alters what a detached partition has from its parent.
    pub(crate) fn copy_change(&self, change: &Change) -> bool {
        self.copy_of(change).is_some()
    }
}

/// The declared rows that each partition the plan drops or re-binds leaves after, for those that leave after any:
///
/// - Every row, when the plan updates or deletes some and a foreign key that stays references the partition
///   (it is in `referenced`): they can stop referencing it until then. Not for a re-bound one whose parent has
///   declared rows that change: those can belong in its new bounds, so they wait for its attach.
/// - Those of a table above a dropped partition, when the plan updates some: an update can move a row out of the
///   partition, which would be dropped with it. A row the plan deletes can go with the partition.
/// - Those of a table above a re-bound partition's parent, when the plan updates or deletes some: the attach is
///   refused while a row that does not belong in the new bounds is still there.
///
/// In a table whose insert follows the partitions that leave it ([`Change::InsertRows`]), what leaves waits for the
/// updates and deletes of that table alone. When they do not stop referencing the partition, the server refuses the
/// detach.
fn rows_before_leaving<'a>(
    changes: &'a [Change],
    rebound: &BTreeSet<&'a QualName>,
    referenced: &BTreeSet<&'a QualName>,
) -> BTreeMap<&'a QualName, Vec<Object>> {
    let with_rows: BTreeSet<&QualName> = changes.iter().filter_map(rows_of).collect();
    let (mut updated, mut deleted) = (BTreeSet::new(), BTreeSet::new());
    for c in changes {
        match c {
            Change::UpdateRow { table, .. } => updated.insert(table),
            Change::DeleteRows { table, .. } => deleted.insert(table),
            _ => false,
        };
    }
    let again: BTreeSet<&QualName> = changes
        .iter()
        .filter_map(|c| match c {
            Change::InsertRows { table, left_with, .. } if !left_with.is_empty() => Some(table),
            _ => None,
        })
        .collect();
    let rows_of_table = |t: &QualName| if again.contains(t) { Object::ChangedRows(t.clone()) } else { Object::Rows(t.clone()) };
    let any_leave = !updated.is_empty() || !deleted.is_empty();
    let mut out: BTreeMap<&QualName, Vec<Object>> = BTreeMap::new();
    for c in changes {
        let (table, ancestors, rows, all) = match c {
            Change::DropTable { table, ancestors, .. } if table.partition_of.is_some() => {
                let rows: Vec<&QualName> = ancestors.iter().filter(|t| updated.contains(t)).collect();
                (&table.name, ancestors, rows, referenced.contains(&table.name))
            }
            Change::DetachPartition { table, parent, ancestors, .. } if rebound.contains(table) => {
                let above = ancestors.iter().filter(|t| *t != parent);
                let rows = above.filter(|t| updated.contains(t) || deleted.contains(t)).collect();
                (table, ancestors, rows, referenced.contains(table) && !with_rows.contains(parent))
            }
            _ => continue,
        };
        let all = (all && any_leave && !ancestors.iter().any(|t| again.contains(t))).then_some(Object::AllRows);
        let after: Vec<Object> = rows.into_iter().map(rows_of_table).chain(all).collect();
        if !after.is_empty() {
            out.insert(table, after);
        }
    }
    out
}

/// The column `change` adds or gives another type or expression.
fn changed_column(change: &Change) -> Option<&str> {
    match change {
        Change::AddColumn { column, .. } => Some(&column.name),
        Change::AlterColumnType { column, .. } | Change::SetExpression { column, .. } => Some(column),
        _ => None,
    }
}

/// A planned statement.
struct Step {
    sql: String,
    kind: StepKind,
    /// It runs outside a transaction.
    non_transactional: bool,
}

impl Step {
    /// A step that runs in a transaction.
    fn new(kind: StepKind, sql: String) -> Step {
        Step { sql, kind, non_transactional: false }
    }

    /// A step that runs outside one.
    fn outside(kind: StepKind, sql: String) -> Step {
        Step { sql, kind, non_transactional: true }
    }

    /// The plain statement of `change`.
    fn of(change: &Change, opts: &PlanOptions) -> Step {
        Step::new(StepKind::of(change, opts.matview_no_data), statement(change, opts))
    }
}

/// `change` as steps: one statement, or with a policy, more than one in the change's place in
/// the order: two for a new key built concurrently (see [`using_index`]; [`Replaced`] has the steps of
/// one that replaces another), two for a constraint added
/// `NOT VALID` then validated (see [`not_valid_add`]), four for a `NOT NULL` set via a validated
/// check (see [`set_not_null_via_check`]).
fn steps(change: &Change, opts: &PlanOptions, tables: &Tables) -> Vec<Step> {
    // An extension alters by moving schema (see `statement`); a hand-built change that moves
    // nothing (a version-only difference, which the diff never emits) plans no statement.
    if let Change::AlterExtension { from, to } = change {
        return alter_extension_statements(from, to).into_iter().map(|sql| Step::new(StepKind::NoTable, sql)).collect();
    }
    // A recreated enum is its own sequence of statements (see [`recreate_steps`]), all in
    // the transaction that holds the change's place in the order.
    if matches!(change, Change::RecreateEnum { .. }) {
        return recreate_steps(change, opts);
    }
    if let Some(steps) = tables.continued.steps(change, opts) {
        return steps;
    }
    let whole = &tables.whole;
    if opts.not_valid_constraints
        && let Some(pair) = not_valid_add(change, opts, tables)
    {
        return Vec::from(pair);
    }
    if opts.set_not_null_via_check
        && let Some(sequence) = set_not_null_via_check(change, opts, tables)
    {
        return sequence;
    }
    if opts.concurrent_indexes
        && let Some(pair) = using_index(change, opts, tables)
    {
        return Vec::from(pair);
    }
    if opts.concurrent_indexes
        && let Some(sequence) = partitioned_index_steps(change, opts, tables)
    {
        return sequence;
    }
    let step = Step::of(change, opts);
    if opts.concurrent_indexes
        && let Some(sql) = concurrently(change, &step.sql, whole, opts)
    {
        let create = matches!(change, Change::CreateIndex { .. });
        return vec![Step::outside(if create { StepKind::CreateIndexConcurrently } else { StepKind::DropIndexConcurrently }, sql)];
    }
    vec![step]
}

/// The steps that build a new index on an existing partitioned table without blocking writes:
/// `ON ONLY` on the parent and any partitioned partition, `CONCURRENTLY` on each leaf partition
/// that exists before the plan (plain on one the plan creates), then `ATTACH PARTITION`
/// bottom-up so each partitioned partition index is valid before it is attached to its parent
/// (see the module doc). `None` when the plain `CREATE INDEX ... ON <parent>` stands: the parent
/// is created by the plan, a partition at any depth below it is attached or dropped, or the change
/// has no partitions.
fn partitioned_index_steps(change: &Change, opts: &PlanOptions, tables: &Tables) -> Option<Vec<Step>> {
    let Change::CreateIndex { table, index, partitions, .. } = change else { return None };
    if !index.on_partitioned_table
        || partitions.is_empty()
        || tables.whole.contains(table)
        || tables.partitions.attached_or_dropped_below(table, partitions)
    {
        return None;
    }
    let depths = partition_depths(table, partitions)?;
    let mut names = BTreeMap::new();
    names.insert(table.clone(), index.name.clone());
    for p in partitions {
        names.insert(p.table.clone(), p.index.name.clone());
    }
    let mut order: Vec<usize> = (0..partitions.len()).collect();
    order.sort_by(|&a, &b| (depths[a], &partitions[a].table).cmp(&(depths[b], &partitions[b].table)));
    let mut steps = vec![Step::new(StepKind::CreateIndexOnly, create_index_if_not_exists(&index.definition, opts))];
    for &i in &order {
        let p = &partitions[i];
        let sql = partition_index_create(p, opts, tables)?;
        steps.push(if p.index.on_partitioned_table {
            Step::new(StepKind::CreateIndexOnly, sql)
        } else if tables.whole.contains(&p.table) {
            Step::new(StepKind::CreateIndex, sql)
        } else {
            Step::outside(StepKind::CreateIndexConcurrently, sql)
        });
    }
    order.sort_by(|&a, &b| (std::cmp::Reverse(depths[a]), &partitions[a].table).cmp(&(std::cmp::Reverse(depths[b]), &partitions[b].table)));
    for &i in &order {
        let p = &partitions[i];
        let parent_name = names.get(&p.parent)?;
        let parent = opts.name(&QualName::new(p.parent.schema.clone(), parent_name.clone()));
        let child = opts.name(&QualName::new(p.table.schema.clone(), p.index.name.clone()));
        // No `IF EXISTS` form; attaching a partition index that is already attached does nothing.
        steps.push(Step::new(StepKind::AttachIndex, format!("ALTER INDEX {parent} ATTACH PARTITION {child}")));
    }
    Some(steps)
}

/// The depth of each partition below `root` (direct partitions are 1); `None` when a partition's
/// parent is neither the root nor another partition in the list.
fn partition_depths(root: &QualName, partitions: &[PartitionIndex]) -> Option<Vec<usize>> {
    let parents: BTreeMap<&QualName, &QualName> = partitions.iter().map(|p| (&p.table, &p.parent)).collect();
    let mut out = Vec::with_capacity(partitions.len());
    for p in partitions {
        let mut at = &p.table;
        let mut depth = 0;
        while at != root {
            at = parents.get(at)?;
            depth += 1;
            if depth > partitions.len() {
                return None;
            }
        }
        out.push(depth);
    }
    Some(out)
}

/// The statement creating one partition's copy of a partitioned table's index: `ON ONLY` as the
/// server printed it for a partitioned partition, plain for a leaf partition the plan creates, and
/// `CONCURRENTLY` for a leaf partition that exists before the plan.
fn partition_index_create(p: &PartitionIndex, opts: &PlanOptions, tables: &Tables) -> Option<String> {
    let sql = create_index_if_not_exists(&p.index.definition, opts);
    if p.index.on_partitioned_table || tables.whole.contains(&p.table) {
        return Some(sql);
    }
    concurrent_create(&sql, opts.if_exists)
}

/// The `CONCURRENTLY` form of `sql`, the statement for `change`, when the policy applies to it
/// (see the module doc).
fn concurrently(change: &Change, sql: &str, whole: &BTreeSet<&QualName>, opts: &PlanOptions) -> Option<String> {
    match change {
        Change::CreateIndex { table, index, .. } if !index.on_partitioned_table && !whole.contains(table) => {
            concurrent_create(sql, opts.if_exists)
        }
        Change::DropIndex { table, index } if !index.on_partitioned_table && !whole.contains(table) => {
            // `DROP INDEX CONCURRENTLY` has no `CASCADE`.
            let sql = sql.strip_suffix(" CASCADE").unwrap_or(sql);
            sql.strip_prefix("DROP INDEX ").map(|rest| format!("DROP INDEX CONCURRENTLY {rest}"))
        }
        _ => None,
    }
}

/// `CREATE [UNIQUE] INDEX CONCURRENTLY ...` for a `CREATE [UNIQUE] INDEX ...` statement in the form
/// the server prints; `None` for one that is not in that form.
fn concurrent_create(sql: &str, if_not_exists: bool) -> Option<String> {
    let rest = sql.strip_prefix("CREATE UNIQUE INDEX ").map(|r| ("CREATE UNIQUE INDEX", r));
    let (head, rest) = rest.or_else(|| sql.strip_prefix("CREATE INDEX ").map(|r| ("CREATE INDEX", r)))?;
    // `sql` may already carry `IF NOT EXISTS` (see `create_index_if_not_exists`).
    let rest = rest.strip_prefix("IF NOT EXISTS ").unwrap_or(rest);
    let ine = if if_not_exists { " IF NOT EXISTS" } else { "" };
    Some(format!("{head} CONCURRENTLY{ine} {rest}"))
}

/// A primary key or unique constraint added to a table that exists before the plan, as two steps:
/// its index built `CONCURRENTLY` under the constraint's name, outside a transaction, then `ADD
/// CONSTRAINT ... USING INDEX` (see the module doc). `None` when the constraint keeps the plain
/// `ADD CONSTRAINT`: one [`key_by_index`] refuses, or a table that loses a primary key or unique
/// constraint in the plan ([`Replaced`] has those it builds under another name).
fn using_index(change: &Change, opts: &PlanOptions, tables: &Tables) -> Option<[Step; 2]> {
    let Change::AddConstraint { table, constraint } = change else { return None };
    if tables.rekeyed.contains(table) {
        return None;
    }
    key_by_index(change, &constraint.name, opts, tables)
}

/// A primary key or unique constraint as the step that builds its index `CONCURRENTLY` as
/// `index_name` and the one that attaches it, which gives the index the constraint's name. `None`
/// for another kind of constraint, a table the plan creates or drops, a key in a tablespace (`USING
/// INDEX TABLESPACE`), a partitioned table, or an index `USING INDEX` cannot take (not a b-tree, as
/// a key `WITHOUT OVERLAPS` is) or not in the form the server prints.
fn key_by_index(change: &Change, index_name: &str, opts: &PlanOptions, tables: &Tables) -> Option<[Step; 2]> {
    let Change::AddConstraint { table, constraint: c } = change else { return None };
    let kind = match c.kind {
        ConstraintKind::PrimaryKey => "PRIMARY KEY",
        ConstraintKind::Unique => "UNIQUE",
        ConstraintKind::Check | ConstraintKind::ForeignKey | ConstraintKind::Exclusion => return None,
    };
    if c.on_partitioned_table || tables.whole.contains(table) {
        return None;
    }
    // `pg_get_indexdef` leaves out the tablespace a key's index is in, so the index built from it
    // would not match the constraint.
    if c.definition.contains(" USING INDEX TABLESPACE ") {
        return None;
    }
    let (name, index_name) = (quote_ident(&c.name), quote_ident(index_name));
    // The server names the index like the constraint.
    let on = c.index_definition.as_deref()?.strip_prefix("CREATE UNIQUE INDEX ")?.strip_prefix(name.as_str())?.strip_prefix(" ON ")?;
    if !on.contains(" USING btree (") {
        return None;
    }
    let timing = match (c.deferrable, c.deferred) {
        (false, _) => "",
        (true, false) => " DEFERRABLE",
        (true, true) => " DEFERRABLE INITIALLY DEFERRED",
    };
    let build = concurrent_create(&format!("CREATE UNIQUE INDEX {index_name} ON {on}"), opts.if_exists)?;
    Some([
        Step::outside(StepKind::CreateIndexConcurrently, build),
        Step::new(
            StepKind::AddKeyUsingIndex,
            format!("ALTER TABLE {} ADD CONSTRAINT {name} {kind} USING INDEX {index_name}{timing}", opts.name(table)),
        ),
    ])
}

/// The keys of tables that lose a primary key or unique constraint in the plan, whose indexes are
/// built `CONCURRENTLY` under temporary names before the old keys go (see the module doc). Each
/// build is a node of its own in the graph, after those of the changes.
struct Replaced {
    /// The index in the changes of each added key, with its build and the step that attaches it.
    keys: Vec<(usize, [Step; 2])>,
}

impl Replaced {
    /// `plain`: tables whose keys keep the plain statements. `nodes`: those of `changes`.
    fn of(changes: &[&Change], nodes: &[Node], opts: &PlanOptions, tables: &Tables, plain: &BTreeSet<&QualName>) -> Replaced {
        let mut out = Replaced { keys: Vec::new() };
        if !opts.concurrent_indexes {
            return out;
        }
        let mut taken: BTreeSet<QualName> = nodes
            .iter()
            .flat_map(|n| n.deps.creates.iter().chain(&n.deps.drops))
            .filter_map(|o| if let Object::Relation(name) = o { Some(name.clone()) } else { None })
            .collect();
        for (i, &change) in changes.iter().enumerate() {
            let Change::AddConstraint { table, constraint } = change else { continue };
            if !tables.rekeyed.contains(table) || plain.contains(table) || tables.partitions.moved.contains(table) {
                continue;
            }
            let index = QualName::new(table.schema.clone(), constraint.name.clone());
            // Only a key that is built takes a temporary name.
            if key_by_index(change, &constraint.name, opts, tables).is_none() {
                continue;
            }
            let name = temporary_name(&index, "_pgmig_new", &mut taken);
            if let Some(pair) = key_by_index(change, &name.name, opts, tables) {
                out.keys.push((i, pair));
            }
        }
        out
    }

    /// Orders `nodes` so that the builds run first and nothing outside a transaction comes between
    /// the drop of an old key (or of a foreign key to it) and the new key, and adds the builds. That
    /// holds for every table that loses a key, also one whose new key keeps the plain statements: it
    /// must not go without a key while the key of another table builds.
    fn order(&self, changes: &[&Change], nodes: &mut Vec<Node>, recreated: &Recreated, opts: &PlanOptions, tables: &Tables) {
        if !opts.concurrent_indexes {
            return;
        }
        let is_key = |c: &Constraint| matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique);
        let (mut dropped, mut created) = (BTreeSet::new(), BTreeSet::new());
        let mut loses_primary_key = BTreeSet::new();
        for (change, node) in changes.iter().zip(nodes.iter()) {
            match change {
                Change::DropConstraint { table, constraint, .. } if is_key(constraint) && tables.rekeyed.contains(table) => {
                    dropped.extend(node.deps.drops.iter().cloned());
                    if constraint.kind == ConstraintKind::PrimaryKey {
                        loses_primary_key.insert(table);
                    }
                }
                Change::AddConstraint { table, constraint } if is_key(constraint) && tables.rekeyed.contains(table) => {
                    created.extend(node.deps.creates.iter().cloned());
                }
                _ => {}
            }
        }
        let columns = KeyColumns::of(changes, nodes);
        let uses = |objects: &[Object], of: &BTreeSet<Object>| objects.iter().any(|o| of.contains(o));
        // The indexes that take over the replica identity from an old key.
        let identities: BTreeSet<Object> = changes
            .iter()
            .zip(nodes.iter())
            .filter(|(c, node)| matches!(c, Change::AlterReplicaIdentity { .. }) && uses(&node.deps.releases, &dropped))
            .flat_map(|(_, node)| node.deps.requires.iter().filter(|o| matches!(o, Object::Index(_))).cloned())
            .collect();
        // The foreign keys that go with the old keys come back with the new ones.
        for (change, node) in changes.iter().zip(nodes.iter()) {
            if matches!(change, Change::DropConstraint { constraint, .. } if constraint.kind == ConstraintKind::ForeignKey)
                && uses(&node.deps.releases, &dropped)
            {
                created.extend(node.deps.drops.iter().cloned());
            }
        }
        let returning = Returning::of(
            changes,
            |i| uses(&nodes[i].deps.releases, &dropped),
            |i| uses(&nodes[i].deps.creates, &created) || uses(&nodes[i].deps.requires, &created),
        );
        for (i, (change, node)) in changes.iter().zip(nodes.iter_mut()).enumerate() {
            match change {
                Change::DropConstraint { table, constraint: c, ancestors }
                    if uses(&node.deps.drops, &dropped)
                        || c.kind == ConstraintKind::ForeignKey && uses(&node.deps.releases, &dropped)
                        || returning.with_the_keys.contains(&i) =>
                {
                    node.deps.after.push(Object::KeysBuilt);
                    // Only a type change and (for a primary key) `DROP NOT NULL` need the key gone:
                    // `SET NOT NULL` scans the table, so it does not wait for it.
                    node.deps.alters.retain(|o| !matches!(o, Object::Column(..)));
                    for t in std::iter::once(table).chain(ancestors) {
                        node.deps.releases.extend(c.columns.iter().map(|col| Object::OldColumn(t.clone(), col.clone())));
                        node.deps.releases.extend(columns.used_by(c).map(|col| Object::Column(t.clone(), col.to_owned())));
                    }
                    if is_key(c) {
                        node.deps.settles.push(Object::KeysGone(table.clone()));
                    }
                }
                Change::AlterReplicaIdentity { .. } if uses(&node.deps.releases, &dropped) => {
                    node.deps.after.push(Object::KeysBuilt);
                }
                Change::DropNotNull { table, .. } if tables.rekeyed.contains(table) => {
                    node.deps.after.push(Object::KeysGone(table.clone()));
                }
                Change::AddConstraint { table, constraint }
                    if uses(&node.deps.creates, &created) || uses(&node.deps.requires, &created) =>
                {
                    node.turn = Turn::Swap;
                    columns.wait_for(table, constraint, &mut node.deps);
                    if is_key(constraint) && tables.rekeyed.contains(table) {
                        // A key that takes over the replica identity is there before the old one goes. Not a
                        // primary key in place of another: a table has one at a time.
                        let first = !(constraint.kind == ConstraintKind::PrimaryKey && loses_primary_key.contains(table))
                            && uses(&node.deps.creates, &identities);
                        node.deps.after.push(if first { Object::KeysBuilt } else { Object::KeysGone(table.clone()) });
                    }
                }
                Change::AddConstraint { table, constraint } if returning.before_the_builds.contains(&i) => {
                    // It waits for its columns as a build does, not for the keys that share them.
                    node.deps.alters.retain(|o| !matches!(o, Object::Column(..)));
                    columns.wait_for(table, constraint, &mut node.deps);
                    node.deps.requires.extend(cast_targets(&constraint.definition, &table.schema).into_iter().map(Object::NewValues));
                    node.deps.settles.push(Object::ReplacedBack);
                }
                Change::AddDomainConstraint { .. } if returning.before_the_builds.contains(&i) => {
                    node.deps.settles.push(Object::ReplacedBack);
                }
                _ => {}
            }
        }
        wait_for_late_drops(changes, nodes);
        if !self.keys.is_empty() {
            recreated.order(changes, nodes);
        }
        for (i, _) in &self.keys {
            let Change::AddConstraint { table, constraint } = changes[*i] else { continue };
            nodes[*i].deps.after.push(Object::KeysBuilt);
            let mut deps = Deps { requires: vec![Object::Table(table.clone())], settles: vec![Object::KeysBuilt], ..Deps::default() };
            columns.wait_for(table, constraint, &mut deps);
            deps.after.extend(columns.reached_through(table).map(|t| Object::Rows(t.clone())));
            deps.after.push(Object::ReplacedBack);
            nodes.push(Node { phase: KEY_PHASE, rank: KEY_RANK, turn: Turn::Build, deps });
        }
    }

    /// The tables whose keys are built in a step of `cycle`, the changes being `changes` long.
    fn on_cycle<'a>(&self, cycle: &[usize], changes: &[&'a Change]) -> Vec<&'a QualName> {
        let builds = cycle.iter().filter_map(|i| self.keys.get(i.checked_sub(changes.len())?));
        builds.filter_map(|(i, _)| if let Change::AddConstraint { table, .. } = changes[*i] { Some(table) } else { None }).collect()
    }
}

/// The constraints other than keys that the plan drops and adds back, by their index in the changes. A
/// build commits what ran before it, so none may come between the two: other sessions could write rows
/// that break the constraint, and a failed build would leave the table without it.
struct Returning {
    /// Drops whose constraint comes back with the new keys, which it needs: they go with the old keys.
    with_the_keys: BTreeSet<usize>,
    /// Constraints added back before the builds start. When one can't be, there is a cycle, and the keys
    /// of the builds keep the plain statements.
    before_the_builds: BTreeSet<usize>,
}

impl Returning {
    /// `late`: whether a foreign key goes with an old key. `swapped`: whether a constraint is added with
    /// the new keys.
    fn of(changes: &[&Change], late: impl Fn(usize) -> bool, swapped: impl Fn(usize) -> bool) -> Returning {
        let mut out = Returning { with_the_keys: BTreeSet::new(), before_the_builds: BTreeSet::new() };
        let mut added: BTreeMap<&QualName, Vec<(usize, &Constraint)>> = BTreeMap::new();
        let mut checked_domains = BTreeSet::new();
        for (i, &change) in changes.iter().enumerate() {
            match change {
                Change::AddConstraint { table, constraint } => added.entry(table).or_default().push((i, constraint)),
                Change::DropDomainConstraint { domain, .. } => {
                    checked_domains.insert(domain);
                }
                _ => {}
            }
        }
        for (i, &change) in changes.iter().enumerate() {
            match change {
                Change::DropConstraint { table, constraint: old, .. }
                    if !matches!(old.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique) && !late(i) =>
                {
                    for (j, _) in added.get(table).into_iter().flatten().filter(|(_, new)| replaces(new, old)) {
                        if swapped(*j) {
                            out.with_the_keys.insert(i);
                        } else {
                            out.before_the_builds.insert(*j);
                        }
                    }
                }
                Change::AddDomainConstraint { domain, .. } if checked_domains.contains(domain) => {
                    out.before_the_builds.insert(i);
                }
                _ => {}
            }
        }
        out
    }
}

/// The views, materialized views and routines that the plan drops and creates again, and what fills a
/// column that a write leaves out ([`refills`]). As with [`Returning`], no build may commit the drop
/// alone: a query that uses the view, or an insert that leaves the column out, would fail until the build
/// ends, and for good when it fails.
struct Recreated {
    /// The index in the changes of each create, with those of the drops it follows.
    drops: BTreeMap<usize, Vec<usize>>,
    /// The creates that can't come before the builds, for example because a view needs a new key: they and
    /// their drops come after them.
    behind: BTreeSet<usize>,
}

impl Recreated {
    /// `nodes`: those of `changes`.
    fn of(changes: &[&Change], nodes: &[Node]) -> Recreated {
        let mut dropped: BTreeMap<&Object, usize> = BTreeMap::new();
        for (i, change) in changes.iter().enumerate() {
            if let Change::DropView(_) | Change::DropMaterializedView(_) | Change::DropFunction(_) | Change::DropProcedure(_) = change {
                let names = nodes[i].deps.drops.iter().filter(|o| matches!(o, Object::Relation(_) | Object::Routine(_)));
                dropped.extend(names.map(|o| (o, i)));
            }
        }
        let mut drops = BTreeMap::new();
        for (i, change) in changes.iter().enumerate() {
            if let Change::CreateView(_) | Change::CreateMaterializedView(_) | Change::CreateFunction(_) | Change::CreateProcedure(_) =
                change
            {
                let of: Vec<usize> = nodes[i].deps.creates.iter().filter_map(|o| dropped.get(o).copied()).collect();
                if !of.is_empty() {
                    drops.insert(i, of);
                }
            }
        }
        for (drop, refill) in refills(changes) {
            drops.entry(refill).or_insert_with(Vec::new).push(drop);
        }
        let rekeyed: BTreeSet<&QualName> = changes
            .iter()
            .filter_map(|c| match c {
                Change::AddConstraint { table, constraint } | Change::DropConstraint { table, constraint, .. }
                    if matches!(constraint.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique) =>
                {
                    Some(table)
                }
                _ => None,
            })
            .collect();
        let behind = drops.keys().copied().filter(|&i| may_use_a_key(changes[i], &rekeyed)).collect();
        Recreated { drops, behind }
    }

    /// Puts the creates on `cycle` behind the builds. Whether one was not there yet.
    fn move_behind_the_builds(&mut self, cycle: &[usize]) -> bool {
        let before = self.behind.len();
        self.behind.extend(cycle.iter().filter(|i| self.drops.contains_key(i)));
        self.behind.len() > before
    }

    /// Orders each drop and create on one side of the builds. The indexes of a materialized view go and
    /// come back on the side it does, and the comments on what is back before the builds come before them too.
    /// A sequence that goes on from an identity is created on the side that goes: until then, inserts take
    /// numbers from the identity, which a copied position would give out again.
    fn order(&self, changes: &[&Change], nodes: &mut [Node]) {
        let (mut late_views, mut late_sequences) = (BTreeSet::new(), BTreeSet::new());
        for (create, drops) in &self.drops {
            if self.behind.contains(create) {
                for &i in drops {
                    nodes[i].deps.after.push(Object::KeysBuilt);
                    match changes[i] {
                        Change::DropMaterializedView(view) => {
                            late_views.insert(&view.name);
                        }
                        Change::DropIdentity { continued_by: Some(to), .. } => {
                            late_sequences.insert(&to.name);
                        }
                        _ => {}
                    }
                }
            } else {
                nodes[*create].deps.settles.push(Object::ReplacedBack);
            }
        }
        let back = nodes.iter().filter(|n| n.deps.settles.contains(&Object::ReplacedBack));
        let back: BTreeSet<Object> = back.flat_map(|n| n.deps.creates.iter().cloned()).collect();
        for (change, node) in changes.iter().zip(nodes.iter_mut()) {
            let late = match change {
                Change::DropIndex { table, .. } => late_views.contains(table),
                Change::CreateSequence(s) => late_sequences.contains(&s.name),
                _ => false,
            };
            if late {
                node.deps.after.push(Object::KeysBuilt);
            }
            let follows = match change {
                Change::SetComment { .. } => node.deps.requires.iter().any(|o| back.contains(o)),
                Change::CreateIndex { table, .. } => back.contains(&Object::MaterializedView(table.clone())),
                _ => false,
            };
            if follows {
                node.deps.settles.push(Object::ReplacedBack);
            }
        }
    }
}

/// The changes after which a write that leaves a column out can fail, each with a change that ends that, by
/// their index: the default or identity (or generated expression) goes, or the column becomes `NOT NULL`, and
/// it gets a default or identity. Without a new one, it ends when the column is no longer `NOT NULL`, or gone.
fn refills(changes: &[&Change]) -> Vec<(usize, usize)> {
    // By the name of the column: an identity or default, and a dropped `NOT NULL` or column.
    let (mut fills, mut frees): (BTreeMap<&str, Vec<_>>, BTreeMap<&str, Vec<_>>) = Default::default();
    for (i, change) in changes.iter().enumerate() {
        match change {
            Change::SetDefault { table, column, .. } | Change::AddIdentity { table, column, .. } => {
                fills.entry(column).or_default().push((table, i));
            }
            Change::DropNotNull { table, column, .. } | Change::DropColumn { table, column, .. } => {
                frees.entry(column).or_default().push((table, i));
            }
            _ => {}
        }
    }
    let filled = |table: &QualName, column: &str| -> Vec<usize> {
        fills.get(column).into_iter().flatten().filter(|(t, _)| *t == table).map(|(_, i)| *i).collect()
    };
    let mut out = Vec::new();
    for (i, &change) in changes.iter().enumerate() {
        let ends = match change {
            Change::DropDefault { table, column, .. }
            | Change::DropIdentity { table, column, .. }
            | Change::DropExpression { table, column, .. } => {
                // A partition has the `NOT NULL` of its parent.
                let ancestors = if let Change::DropDefault { ancestors, .. } = change { ancestors.as_slice() } else { &[] };
                let mut ends = filled(table, column);
                if ends.is_empty() {
                    let of = frees.get(column.as_str()).into_iter().flatten();
                    ends.extend(of.filter(|(t, _)| *t == table || ancestors.contains(t)).map(|(_, i)| *i));
                }
                ends
            }
            Change::SetNotNull { table, column, .. } => filled(table, column),
            // The old type can be a domain with a default.
            Change::AlterColumnType { table, column, old_type_ref: Some(_), .. } => filled(table, column),
            // It drops a default that changes.
            Change::RecreateEnum { columns, .. } => {
                let dropped = columns.iter().filter(|c| c.default.is_some() && !c.preserve_default);
                dropped.flat_map(|c| filled(&c.table, &c.column)).collect()
            }
            // The change does not say which columns have the domain.
            Change::DropDomainDefault { .. } => fills.values().flatten().map(|(_, i)| *i).collect(),
            _ => continue,
        };
        out.extend(ends.into_iter().map(|end| (i, end)));
    }
    out
}

/// Whether the view or routine that `change` creates may depend on a key of one of `tables`, which the
/// model does not say: a query can leave columns out of its `GROUP BY` when it has the primary key, and
/// `ON CONFLICT ON CONSTRAINT` names a key. Before the builds it would use the old key, which could then
/// not go, or fail without the new one.
fn may_use_a_key(change: &Change, tables: &BTreeSet<&QualName>) -> bool {
    let (text, dependencies) = match change {
        Change::CreateView(v) => (&v.definition, &v.dependencies),
        Change::CreateMaterializedView(m) => (&m.definition, &m.dependencies),
        Change::CreateFunction(f) | Change::CreateProcedure(f) if f.language == "sql" => {
            // The tables of a body that is a string are not known.
            if !f.sql_body {
                return !tables.is_empty() && names_a_key(&f.body);
            }
            (&f.body, &f.dependencies)
        }
        _ => return false,
    };
    names_a_key(text) && dependencies.iter().any(|d| tables.contains(&d.name))
}

/// Whether a query has a clause that can make it depend on a key (see [`may_use_a_key`]).
fn names_a_key(query: &str) -> bool {
    let words: Vec<String> = query.split_whitespace().map(str::to_ascii_uppercase).collect();
    words.windows(2).any(|w| matches!([w[0].trim_start_matches('('), w[1].as_str()], ["GROUP", "BY"] | ["ON", "CONFLICT"]))
}

/// Whether `new` takes the place of `old`, a constraint of the same table: it has its name or one of
/// its columns, and does what it did (a key can replace an exclusion constraint).
fn replaces(new: &Constraint, old: &Constraint) -> bool {
    let kind = |c: &Constraint| match c.kind {
        ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion => ConstraintKind::Exclusion,
        other => other,
    };
    kind(new) == kind(old) && (new.name == old.name || new.columns.iter().any(|c| old.columns.contains(c)))
}

/// What the keys that go and come use: their columns, and the tables whose changes reach those.
struct KeyColumns<'a> {
    /// The partitioned tables that each partition losing a constraint is a partition of.
    ancestors: BTreeMap<&'a QualName, &'a [QualName]>,
    /// The names of the columns the plan adds, drops or gives another type.
    changed: BTreeSet<String>,
}

impl<'a> KeyColumns<'a> {
    /// `nodes`: those of `changes`.
    fn of(changes: &[&'a Change], nodes: &[Node]) -> KeyColumns<'a> {
        let ancestors = changes.iter().filter_map(|c| match c {
            Change::DropConstraint { table, ancestors, .. } if !ancestors.is_empty() => Some((table, ancestors.as_slice())),
            _ => None,
        });
        let objects = nodes.iter().flat_map(|n| n.deps.creates.iter().chain(&n.deps.drops));
        let changed = objects.filter_map(|o| match o {
            Object::Column(_, name) | Object::NewColumn(_, name) => Some(name.clone()),
            _ => None,
        });
        KeyColumns { ancestors: ancestors.collect(), changed: changed.collect() }
    }

    /// The columns of `c`, and the changed ones that a key has in its `INCLUDE`, which
    /// [`Constraint::columns`] leaves out.
    fn used_by<'c>(&'c self, c: &'c Constraint) -> impl Iterator<Item = &'c str> {
        let is_key = matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique);
        let included = self.changed.iter().filter(move |name| is_key && !c.columns.contains(name) && expression_names(&c.definition, name));
        c.columns.iter().chain(included).map(String::as_str)
    }

    /// `table`, and the partitioned tables whose changes reach it.
    fn reached_through<'c>(&'c self, table: &'c QualName) -> impl Iterator<Item = &'c QualName> {
        std::iter::once(table).chain(self.ancestors.get(table).copied().unwrap_or_default())
    }

    /// Makes a step that adds `c` to `table`, or builds its index, wait for its columns to be there with
    /// their new types and expressions.
    fn wait_for(&self, table: &QualName, c: &Constraint, deps: &mut Deps) {
        for t in self.reached_through(table) {
            for column in self.used_by(c) {
                deps.requires.push(Object::Column(t.clone(), column.to_owned()));
                deps.requires.push(Object::NewColumn(t.clone(), column.to_owned()));
                deps.after.push(Object::NewColumn(t.clone(), column.to_owned()));
            }
        }
    }
}

/// Orders the changes that Postgres refuses, or that can fail, while a key or foreign key is still there
/// after the drops that wait for [`Object::KeysBuilt`]. Elsewhere the [`phase`] of a drop is enough. A
/// change of a partitioned table reaches the constraints its partitions have of their own.
fn wait_for_late_drops(changes: &[&Change], nodes: &mut [Node]) {
    // The columns of the late drops by the table of the constraint, and by the tables it is a partition of.
    let (mut own, mut reached) = (BTreeSet::new(), BTreeSet::new());
    // Those of a key, with its table, and the partitioned tables that lose a constraint.
    let (mut keys, mut partitioned) = (Vec::new(), BTreeSet::new());
    for (change, node) in changes.iter().zip(nodes.iter_mut()) {
        let Change::DropConstraint { table, constraint: c, ancestors } = change else { continue };
        if !node.deps.after.contains(&Object::KeysBuilt) {
            continue;
        }
        if c.on_partitioned_table {
            partitioned.insert(table);
        }
        own.extend(c.columns.iter().map(|column| (table, column)));
        reached.extend(ancestors.iter().flat_map(|t| c.columns.iter().map(move |column| (t, column))));
        // The declared rows of a partitioned table are rows of its partitions.
        node.deps.settles.extend(ancestors.iter().map(|t| Object::ReadyForRows(t.clone())));
        match c.kind {
            ConstraintKind::PrimaryKey | ConstraintKind::Unique => {
                keys.extend(ancestors.iter().flat_map(|t| c.columns.iter().map(move |column| (t, column, table))));
            }
            ConstraintKind::ForeignKey => {
                let tables = std::iter::once(table).chain(c.references.as_ref().map(|r| &r.table));
                node.deps.settles.extend(tables.map(|t| Object::ForeignKeysGone(t.clone())));
            }
            _ => {}
        }
    }
    for (change, node) in changes.iter().zip(nodes.iter_mut()) {
        let deps = &mut node.deps;
        match change {
            // A partition has the foreign keys of its parent, and does not say which table that is.
            Change::SetTablePersistence { table, .. } => {
                deps.settles.push(Object::Persistence);
                deps.after.extend(std::iter::once(table).chain(partitioned.iter().copied()).map(|t| Object::ForeignKeysGone(t.clone())));
            }
            Change::AddConstraint { constraint, .. } if constraint.kind == ConstraintKind::ForeignKey => {
                deps.after.push(Object::Persistence);
            }
            // On a partitioned table it reaches the partitions, whose primary key, or unique constraint used
            // as the replica identity, can be their own.
            Change::DropNotNull { table, column, .. } => {
                let keys = keys.iter().filter(|(t, c, _)| *t == table && *c == column);
                deps.after.extend(keys.map(|(_, _, partition)| Object::KeysGone((*partition).clone())));
            }
            // The new values are checked against a key that is still there, so this is ordered as a type
            // change is: after the old key, and before the build of a new one.
            Change::SetExpression { table, column, ancestors, .. } => {
                let of_parent = ancestors.iter().filter(|t| own.contains(&(*t, column)));
                let of_table = [table].into_iter().filter(|t| own.contains(&(*t, column)) || reached.contains(&(*t, column)));
                deps.drops.extend(of_table.chain(of_parent).map(|t| Object::OldColumn(t.clone(), column.clone())));
                deps.settles.push(Object::NewColumn(table.clone(), column.clone()));
            }
            _ => {}
        }
    }
}

/// A `CHECK` or `FOREIGN KEY` constraint added to a table that exists before the plan, as two
/// steps: `ADD CONSTRAINT ... NOT VALID`, then `VALIDATE CONSTRAINT` outside a transaction, so the
/// add is committed and its lock released before the scan (see the module doc).
/// `None` when the constraint keeps its plain add: another kind, one that is `NOT VALID` in the
/// desired state, a partitioned table's, or a table the plan creates or drops.
fn not_valid_add(change: &Change, opts: &PlanOptions, tables: &Tables) -> Option<[Step; 2]> {
    let Change::AddConstraint { table, constraint: c } = change else { return None };
    if !matches!(c.kind, ConstraintKind::Check | ConstraintKind::ForeignKey)
        || !c.validated
        || c.on_partitioned_table
        || tables.whole.contains(table)
        || c.definition.ends_with(" NOT VALID")
        || c.definition.ends_with(" NOT ENFORCED")
    {
        return None;
    }
    let name = quote_ident(&c.name);
    let (add, validate) = if c.kind == ConstraintKind::Check {
        (StepKind::AddCheckNotValid, StepKind::ValidateCheck)
    } else {
        (StepKind::AddForeignKeyNotValid, StepKind::ValidateForeignKey)
    };
    Some([
        Step::new(add, format!("ALTER TABLE {} ADD CONSTRAINT {name} {} NOT VALID", opts.name(table), c.definition)),
        Step::outside(validate, format!("ALTER TABLE {} VALIDATE CONSTRAINT {name}", opts.name(table))),
    ])
}

/// `SET NOT NULL` on a column of a table that exists before the plan, as four steps (see the
/// module doc): add the temporary check `NOT VALID`, validate it outside a transaction (as in
/// [`not_valid_add`]), set the column `NOT NULL`, and
/// drop the check. `None` when the plain statement stands: a table the plan creates or drops,
/// or a partition's own column (`ancestors`). A partitioned parent takes the sequence too (see
/// the module doc): nothing in the change says a table is partitioned, so the plan must not
/// depend on unrelated changes saying so.
fn set_not_null_via_check(change: &Change, opts: &PlanOptions, tables: &Tables) -> Option<Vec<Step>> {
    let Change::SetNotNull { table, column, ancestors } = change else { return None };
    if !ancestors.is_empty() || tables.whole.contains(table) {
        return None;
    }
    let check = quote_ident(&temporary_not_null_name(column));
    let column = quote_ident(column);
    let on = opts.name(table);
    let ie = if opts.if_exists { " IF EXISTS" } else { "" };
    let cascade = if opts.cascade { " CASCADE" } else { "" };
    Some(vec![
        Step::new(StepKind::AddCheckNotValid, format!("ALTER TABLE {on} ADD CONSTRAINT {check} CHECK ({column} IS NOT NULL) NOT VALID")),
        Step::outside(StepKind::ValidateCheck, format!("ALTER TABLE {on} VALIDATE CONSTRAINT {check}")),
        Step::new(StepKind::SetNotNullProven, format!("ALTER TABLE {on} ALTER COLUMN {column} SET NOT NULL")),
        Step::new(StepKind::DropConstraint, format!("ALTER TABLE {on} DROP CONSTRAINT{ie} {check}{cascade}")),
    ])
}

/// What writes to a table rely on, which a plan can take away in one change and give back in another.
///
/// What belongs to a column goes by the column's name alone, whatever the table: it can move between a
/// partition and its parent, where the column has the same name, and the changes do not say which tables
/// are partitions of which. Two tables that only share a column's name are held together as well, which
/// costs a scan that lets writes go on, never a constraint.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Guard<'a> {
    /// Uniqueness: a primary key, a unique or exclusion constraint, or a unique index. By table: one with
    /// another name or other columns can take its place.
    Unique(&'a QualName),
    /// Uniqueness, by each column: also what its type or collation makes equal.
    UniqueOver(&'a str),
    /// A check or a foreign key, by its name.
    Named(&'a QualName, &'a str),
    /// What the values of a column are checked by: a check or a foreign key over it, its `NOT NULL`, its type
    /// (the limit of a `varchar(n)`, a domain, the values of an enum), or the bound of a partition. Each can
    /// take the place of another.
    Values(&'a str),
    /// The checks and `NOT NULL` of a domain.
    Domain(&'a QualName),
    /// The value of a column a write leaves out: its default, identity or expression.
    Default(&'a str),
    DomainDefault(&'a QualName),
    /// That a write can leave a column out: its default, or that it is not `NOT NULL`, or gone.
    Optional(&'a str),
    /// What goes from any domain (or composite type) to any column: the changes to a type do not say which
    /// columns have it.
    FromDomain(Held),
    /// What goes from any column to any domain.
    ToDomain(Held),
    /// The column itself.
    Column(&'a QualName, &'a str),
    /// What logical replication finds a row by: without one, a published table refuses `UPDATE` and `DELETE`.
    ReplicaIdentity(&'a QualName),
    /// The partitions of a table, which writes to it are routed to. By parent: another table can take the
    /// place of a partition.
    Partitions(&'a QualName),
    /// A constraint or unique index of a table, which can come back as its parent's when it is attached.
    Inherited(&'a QualName),
    /// The table itself, or a view with its name: writes can go through either.
    Table(&'a QualName),
    /// The declared rows a default can refer to, or read in a function it calls. The changes do not say which
    /// default has which row, so any change to what fills or checks a column is held with any row.
    RowsOfDefaults,
    /// The defaults that can refer to a declared row.
    DefaultsOfRows,
    /// The bodies of routines. They name objects in text, so a default or check that calls one fails until the
    /// routine is replaced. They also decide what such a default gives and such a check accepts, and the changes
    /// do not say which column has one: any change to what fills or checks a column is held with them.
    Routines,
    /// The queries and options of views replaced in place: a `CHECK OPTION` refuses a row, also one filled by a
    /// default, that the query leaves out. The option can be that of another view over the one replaced.
    Views,
}

/// What both a domain and a column can have.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Values,
    Default,
    Optional,
}

/// Whether `change` can give a column that a write leaves out another value, which a foreign key looks up.
fn changes_default(change: &Change) -> bool {
    match change {
        Change::SetDefault { .. }
        | Change::SetDomainDefault { .. }
        | Change::SetExpression { .. }
        // The default of the column's domain is left.
        | Change::DropDefault { .. }
        // What a default calls.
        | Change::ReplaceFunction { .. } => true,
        // To or from a domain with a default.
        Change::AlterColumnType { type_ref, old_type_ref, .. } => type_ref.is_some() || old_type_ref.is_some(),
        _ => false,
    }
}

/// Whether the options an `ALTER VIEW` sets and resets have the check option among them.
fn changes_check_option(set: &[String], reset: &[String]) -> bool {
    set.iter().chain(reset).any(|option| option.split('=').next() == Some("check_option"))
}

impl<'a> Guard<'a> {
    fn unique(table: &'a QualName, columns: &'a [String]) -> Vec<Guard<'a>> {
        std::iter::once(Guard::Unique(table)).chain(columns.iter().map(|c| Guard::UniqueOver(c))).collect()
    }

    fn of_constraint(table: &'a QualName, c: &'a Constraint) -> Vec<Guard<'a>> {
        match c.kind {
            ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion => Guard::unique(table, &c.columns),
            ConstraintKind::Check | ConstraintKind::ForeignKey => {
                std::iter::once(Guard::Named(table, &c.name)).chain(c.columns.iter().map(|column| Guard::Values(column))).collect()
            }
        }
    }

    fn of_table(table: &'a pgmig_model::Table) -> Vec<Guard<'a>> {
        let parent = table.partition_of.iter().map(|p| Guard::Partitions(&p.parent));
        std::iter::once(Guard::Table(&table.name)).chain(parent).collect()
    }

    fn dropped(change: &'a Change) -> Vec<Guard<'a>> {
        let mut guards = match change {
            Change::DropConstraint { table, constraint, .. } => {
                let mut guards = Guard::of_constraint(table, constraint);
                // The replica identity can be this key: the default is the primary key.
                guards.extend([Guard::Inherited(table), Guard::ReplicaIdentity(table)]);
                guards
            }
            Change::DropIndex { table, index } if index.unique => {
                let mut guards = Guard::unique(table, &index.columns);
                // The replica identity can be this key: the default is the primary key.
                guards.extend([Guard::Inherited(table), Guard::ReplicaIdentity(table)]);
                guards
            }
            Change::DropDomainConstraint { domain, .. } => vec![Guard::Domain(domain), Guard::FromDomain(Held::Values)],
            Change::DropDomainNotNull { name } => vec![Guard::Domain(name), Guard::FromDomain(Held::Values)],
            // A new default reaches the table's partitions, and replaces the one a partition has of its own. It can
            // be null, as `NULL::numeric` is, which its column then refuses until it is not `NOT NULL` either.
            Change::DropDefault { column, .. } | Change::DropIdentity { column, .. } | Change::SetDefault { column, .. } => {
                vec![Guard::Default(column), Guard::Optional(column)]
            }
            Change::DropDomainDefault { name, .. } | Change::SetDomainDefault { name, .. } => {
                vec![Guard::DomainDefault(name), Guard::FromDomain(Held::Default), Guard::FromDomain(Held::Optional)]
            }
            Change::DropNotNull { column, .. } => vec![Guard::Values(column)],
            // What refuses nulls, or the old default, before the new default is set.
            Change::SetNotNull { column, .. } => vec![Guard::Default(column)],
            Change::AddConstraint { constraint: c, .. } if matches!(c.kind, ConstraintKind::Check | ConstraintKind::ForeignKey) => {
                c.columns.iter().map(|column| Guard::Default(column)).collect()
            }
            Change::SetDomainNotNull { name } | Change::AddDomainConstraint { domain: name, .. } => {
                vec![Guard::DomainDefault(name), Guard::FromDomain(Held::Default)]
            }
            // The type can be a domain, with a default of its own. The type or the collation can make more
            // values equal, for a unique constraint that stays.
            Change::AlterColumnType { column, old_type_ref, .. } => {
                let mut guards = vec![Guard::Values(column), Guard::Default(column), Guard::UniqueOver(column)];
                guards.extend(old_type_ref.is_some().then_some(Guard::Optional(column)));
                guards
            }
            // An expression fills the column, and decides its values.
            Change::SetExpression { column, .. } => vec![Guard::Values(column), Guard::Default(column), Guard::UniqueOver(column)],
            Change::DropExpression { column, .. } => {
                vec![Guard::Values(column), Guard::Default(column), Guard::UniqueOver(column), Guard::Optional(column)]
            }
            // A default that changes is dropped with the old type, and set by a change of its own.
            Change::RecreateEnum { columns, .. } => columns
                .iter()
                .flat_map(|c| {
                    let default = [Guard::Default(&c.column), Guard::Optional(&c.column)];
                    let dropped = c.default.is_some() && !c.preserve_default;
                    std::iter::once(Guard::Values(&c.column)).chain(default.into_iter().filter(move |_| dropped))
                })
                .collect(),
            // With what is dropped with it, when the plan adds the column again.
            Change::DropColumn { table, column, .. } => {
                vec![Guard::Column(table, column), Guard::Values(column), Guard::Default(column), Guard::UniqueOver(column)]
            }
            // As a domain's: a check of a column can take the place of the attribute's limit.
            Change::AlterAttributeType { .. } => vec![Guard::FromDomain(Held::Values)],
            Change::AlterReplicaIdentity { table, to: ReplicaIdentity::Default, .. } => vec![Guard::ReplicaIdentity(table)],
            // With its bound, which direct writes to the partition were checked by.
            Change::DetachPartition { parent, columns, .. } => {
                std::iter::once(Guard::Partitions(parent)).chain(columns.iter().map(|c| Guard::Values(c))).collect()
            }
            Change::DropTable { table, .. } => Guard::of_table(table),
            Change::DeleteRows { .. } | Change::UpdateRow { .. } => vec![Guard::DefaultsOfRows, Guard::RowsOfDefaults],
            // The old name, which a view or another table can get.
            Change::RenameTable { from, .. } => vec![Guard::Table(from), Guard::Routines],
            Change::RenameColumn { table, from, .. } => vec![Guard::Column(table, from), Guard::Routines],
            Change::RenameEnum { .. }
            | Change::RenameDomain { .. }
            | Change::RenameCompositeType { .. }
            | Change::RenameSequence { .. }
            | Change::RenameEnumValue { .. } => vec![Guard::Routines],
            // A column that is new to a write that leaves it out.
            Change::AddColumn { column, .. } if column.default.is_some() => vec![Guard::Routines],
            // What the new query or option accepts can wait for a function that a default calls.
            Change::ReplaceView { .. } => vec![Guard::Routines],
            Change::AlterViewOptions { set, reset, .. } if changes_check_option(set, reset) => vec![Guard::Routines],
            _ => Vec::new(),
        };
        if changes_default(change) {
            guards.extend([Guard::RowsOfDefaults, Guard::Routines, Guard::Views]);
        }
        // A default that stays can call a function too, which can read a declared row.
        if guards.iter().any(|g| matches!(g, Guard::Default(_) | Guard::DomainDefault(_))) {
            guards.extend([Guard::Routines, Guard::RowsOfDefaults]);
        }
        Guard::across_domains(&mut guards, Guard::ToDomain);
        guards
    }

    /// What `change` gives back.
    fn added(change: &'a Change) -> Vec<Guard<'a>> {
        let mut guards = match change {
            Change::AddConstraint { table, constraint } => {
                let mut guards = Guard::of_constraint(table, constraint);
                if constraint.kind == ConstraintKind::PrimaryKey {
                    guards.push(Guard::ReplicaIdentity(table));
                }
                guards
            }
            Change::CreateIndex { table, index, .. } if index.unique => Guard::unique(table, &index.columns),
            Change::AddDomainConstraint { domain, .. } => vec![Guard::Domain(domain), Guard::ToDomain(Held::Values)],
            Change::SetDomainNotNull { name } => vec![Guard::Domain(name), Guard::ToDomain(Held::Values)],
            Change::SetDefault { column, .. } | Change::AddIdentity { column, .. } => vec![Guard::Default(column)],
            Change::SetDomainDefault { name, .. } => vec![Guard::DomainDefault(name), Guard::ToDomain(Held::Default)],
            Change::SetNotNull { column, .. } => vec![Guard::Values(column)],
            // Without its default, a column has to be written until it is not `NOT NULL` either, or gone.
            Change::DropNotNull { column, .. } | Change::DropColumn { column, .. } => vec![Guard::Optional(column)],
            Change::DropDomainNotNull { name } => vec![Guard::DomainDefault(name), Guard::ToDomain(Held::Optional)],
            // Away from a domain that is `NOT NULL`, too.
            Change::AlterColumnType { column, old_type_ref, .. } => {
                let mut guards = vec![Guard::Values(column), Guard::Default(column), Guard::UniqueOver(column)];
                guards.extend(old_type_ref.is_some().then_some(Guard::Optional(column)));
                guards
            }
            Change::SetExpression { column, .. } => vec![Guard::Values(column), Guard::Default(column), Guard::UniqueOver(column)],
            // An enum without a value refuses it, as a check did.
            Change::RecreateEnum { columns, .. } => columns.iter().map(|c| Guard::Values(&c.column)).collect(),
            Change::AddColumn { table, column } => vec![Guard::Column(table, &column.name)],
            Change::AlterReplicaIdentity { table, .. } => vec![Guard::ReplicaIdentity(table)],
            // With its bound, as in `dropped`.
            Change::AttachPartition { table, partition_of, columns, .. } => {
                [Guard::Partitions(&partition_of.parent), Guard::Inherited(table)]
                    .into_iter()
                    .chain(columns.iter().map(|c| Guard::Values(c)))
                    .collect()
            }
            Change::CreateTable(table) => Guard::of_table(table),
            Change::CreateView(view) => vec![Guard::Table(&view.name)],
            Change::CreateMaterializedView(view) => vec![Guard::Table(&view.name)],
            Change::InsertRows { .. } | Change::UpdateRow { .. } => vec![Guard::RowsOfDefaults],
            Change::ReplaceFunction { .. } | Change::ReplaceProcedure { .. } => vec![Guard::Routines],
            Change::ReplaceView { .. } => vec![Guard::Views],
            Change::AlterViewOptions { set, reset, .. } if changes_check_option(set, reset) => vec![Guard::Views],
            _ => Vec::new(),
        };
        if changes_default(change) {
            guards.push(Guard::DefaultsOfRows);
        }
        Guard::across_domains(&mut guards, Guard::FromDomain);
        guards
    }

    /// Adds to the guards of a column the one that a change to a domain matches.
    fn across_domains(guards: &mut Vec<Guard<'a>>, across: fn(Held) -> Guard<'a>) {
        for (held, of_column) in [
            (Held::Values, guards.iter().any(|g| matches!(g, Guard::Values(_)))),
            (Held::Default, guards.iter().any(|g| matches!(g, Guard::Default(_)))),
            (Held::Optional, guards.iter().any(|g| matches!(g, Guard::Optional(_)))),
        ] {
            if of_column {
                guards.push(across(held));
            }
        }
    }
}

/// The parent of each partition the changes name: before the plan (detached, dropped) and after it
/// (attached, created).
#[derive(Default)]
struct Parents<'a> {
    before: BTreeMap<&'a QualName, &'a QualName>,
    after: BTreeMap<&'a QualName, &'a QualName>,
}

impl<'a> Parents<'a> {
    fn new(changes: &[&'a Change]) -> Parents<'a> {
        let mut parents = Parents::default();
        for change in changes {
            match change {
                Change::DetachPartition { table, parent, .. } => {
                    parents.before.insert(table, parent);
                }
                Change::DropTable { table, .. } => {
                    parents.before.extend(table.partition_of.iter().map(|p| (&table.name, &p.parent)));
                }
                Change::AttachPartition { table, partition_of, .. } => {
                    parents.after.insert(table, &partition_of.parent);
                }
                Change::CreateTable(table) => {
                    parents.after.extend(table.partition_of.iter().map(|p| (&table.name, &p.parent)));
                }
                _ => {}
            }
        }
        parents
    }

    /// `guards`, with [`Guard::Partitions`] of a table also given for the tables it is a partition of in
    /// `parents`: writes to those are routed through it.
    fn routed(parents: &BTreeMap<&'a QualName, &'a QualName>, mut guards: Vec<Guard<'a>>) -> Vec<Guard<'a>> {
        let mut next = guards.iter().find_map(|g| if let Guard::Partitions(t) = g { parents.get(t) } else { None });
        while let Some(parent) = next {
            let guard = Guard::Partitions(parent);
            if guards.contains(&guard) {
                break;
            }
            guards.push(guard);
            next = parents.get(parent);
        }
        guards
    }
}

/// For each of `ordered`, whether it runs between the drop of a [`Guard`] and the change that adds its
/// replacement. A commit there would leave the table without it during a scan, and for good when the
/// scan fails (see the module doc). A `SET NOT NULL`, check or foreign key that comes before the new default
/// of its column is held too: added `NOT VALID`, it already refuses the writes that leave the column out.
/// `renames` are the changes that run before `ordered`, which take away the old names.
fn replacing(renames: &[&Change], ordered: &[&Change]) -> Vec<bool> {
    let parents = Parents::new(ordered);
    let mut last_add = BTreeMap::new();
    for (i, c) in ordered.iter().enumerate() {
        last_add.extend(Parents::routed(&parents.after, Guard::added(c)).into_iter().map(|guard| (guard, i)));
    }
    // Where the last replacement of what was dropped so far is added.
    let mut until = renames.iter().flat_map(|c| Guard::dropped(c)).filter_map(|guard| last_add.get(&guard).copied()).max().unwrap_or(0);
    let mut out = Vec::with_capacity(ordered.len());
    for (i, c) in ordered.iter().enumerate() {
        let between = i < until;
        for add in Parents::routed(&parents.before, Guard::dropped(c)).iter().filter_map(|guard| last_add.get(guard)) {
            until = until.max(*add);
        }
        out.push(between || (i < until && matches!(c, Change::SetNotNull { .. } | Change::AddConstraint { .. })));
    }
    out
}

/// The steps of `changes` in the order they run, after `renames`.
fn sorted<'a>(changes: &[&'a Change], renames: &[&Change], opts: &PlanOptions, tables: &Tables<'a>) -> Result<Vec<Vec<Step>>, Error> {
    let mut own: Vec<Node> = changes
        .iter()
        .map(|c| {
            let mut deps = deps(c, &tables.partitions, &tables.continued);
            tables.defaulted.deps(c, &mut deps);
            Node { phase: phase(c, &tables.partitions), rank: rank(c), turn: Turn::Other, deps }
        })
        .collect();
    follow_named(changes, &mut own);
    let mut plain = BTreeSet::new();
    let mut recreated = Recreated::of(changes, &own);
    loop {
        let replaced = Replaced::of(changes, &own, opts, tables, &plain);
        let mut nodes = own.clone();
        replaced.order(changes, &mut nodes, &recreated, opts, tables);
        match graph::sort(&nodes) {
            Ok(order) => return Ok(in_order(&order, changes, renames, replaced, opts, tables)),
            Err(graph::Cycle(cycle)) => {
                // A key that can only be built once the old one is gone is replaced with the plain
                // statements. Each round has fewer builds, or fewer views and defaults before them, so this ends.
                let waiting = replaced.on_cycle(&cycle, changes);
                if !waiting.is_empty() && recreated.move_behind_the_builds(&cycle) {
                    // Tried first: the keys can still be built concurrently.
                } else if !waiting.is_empty() {
                    plain.extend(waiting);
                } else if !release_dropped(changes, &mut own, &cycle)
                    && !release_generated(changes, &mut own, &cycle)
                    && !release_new_columns(changes, &mut own, &cycle)
                    && !release_attach(changes, &mut own, &cycle)
                    && !release_bound(&mut own, &cycle)
                    && !release_named(&mut own, &cycle)
                    && !release_leaving(changes, &mut own, &cycle)
                {
                    return Err(Error::Cycle(cycle.into_iter().map(|i| statement(changes[i], opts)).collect()));
                }
            }
        }
    }
}

/// Orders the SQL routines with a string body after what their bodies name, among the steps that are held
/// back until a partition leaves (see [`Partitions::bound_deps`]): the new partitions, and what needs them.
/// Postgres checks such a body when the routine is created, but the catalog has no dependencies for it, and
/// the phases alone would run the routine first.
fn follow_named(changes: &[&Change], nodes: &mut [Node]) {
    let new_partition = |i: usize| matches!(changes[i], Change::CreateTable(_));
    let waits = |i: usize| nodes[i].deps.after.iter().any(|o| matches!(o, Object::Bound(_)));
    let mut queue: Vec<usize> = (0..nodes.len()).filter(|&i| new_partition(i) && waits(i)).collect();
    if queue.is_empty() {
        return;
    }
    let bodies: Vec<Option<String>> = changes.iter().map(|c| string_body(c).map(str::to_lowercase)).collect();
    let mut held: BTreeSet<usize> = queue.iter().copied().collect();
    let mut named = Vec::new();
    while let Some(i) = queue.pop() {
        let made = made_by(&nodes[i].deps);
        for name in made.iter().filter_map(|o| object_name(o)).collect::<BTreeSet<_>>() {
            let followers: Vec<usize> =
                (0..nodes.len()).filter(|&j| j != i && bodies[j].as_ref().is_some_and(|b| body_names(b, &name.name))).collect();
            queue.extend(followers.iter().filter(|&&j| held.insert(j)));
            named.push((i, name.clone(), followers));
        }
        queue.extend((0..nodes.len()).filter(|&j| nodes[j].deps.requires.iter().any(|o| made.contains(&o)) && held.insert(j)));
    }
    for (i, name, followers) in named {
        for j in followers {
            nodes[j].deps.after.push(Object::Named(name.clone()));
        }
        nodes[i].deps.settles.push(Object::Named(name));
    }
}

/// The tables, views and routines a step creates, and the views and routines it replaces.
fn made_by(deps: &Deps) -> Vec<&Object> {
    let replaced = deps.alters.iter().filter(|o| matches!(o, Object::View(_) | Object::Routine(_)));
    deps.creates.iter().filter(|o| object_name(o).is_some()).chain(replaced).collect()
}

/// The name of a table, view or routine, as a query uses it.
fn object_name(o: &Object) -> Option<&QualName> {
    match o {
        Object::Table(name) | Object::View(name) | Object::MaterializedView(name) => Some(name),
        Object::Routine(id) => Some(&id.name),
        _ => None,
    }
}

/// The body of the SQL routine `change` creates or replaces, when it is a string and not `BEGIN ATOMIC`.
fn string_body(change: &Change) -> Option<&str> {
    match change {
        Change::CreateFunction(r)
        | Change::CreateProcedure(r)
        | Change::ReplaceFunction { to: r, .. }
        | Change::ReplaceProcedure { to: r, .. }
            if r.language == "sql" && !r.sql_body =>
        {
            Some(&r.body)
        }
        _ => None,
    }
}

/// Whether `body`, in lower case, has `name` as a whole word, quoted or not. Conservative: true too when it is
/// in a comment or a string, or names something else.
fn body_names(body: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    let part_of_name = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    body.match_indices(&name).any(|(i, _)| !body[..i].ends_with(part_of_name) && !body[i + name.len()..].starts_with(part_of_name))
}

/// The steps of the nodes in `order`: those of `changes`, then the builds of `replaced`. `renames` run
/// before them.
fn in_order(
    order: &[usize],
    changes: &[&Change],
    renames: &[&Change],
    replaced: Replaced,
    opts: &PlanOptions,
    tables: &Tables,
) -> Vec<Vec<Step>> {
    let ordered: Vec<&Change> = order.iter().filter_map(|&i| changes.get(i).copied()).collect();
    let mut held = replacing(renames, &ordered).into_iter();
    let plain = PlanOptions { not_valid_constraints: false, set_not_null_via_check: false, ..opts.clone() };
    let mut builds = BTreeMap::new();
    let mut attaches = BTreeMap::new();
    for (n, (i, [build, attach])) in replaced.keys.into_iter().enumerate() {
        builds.insert(changes.len() + n, build);
        attaches.insert(i, attach);
    }
    let of = |&i: &usize| {
        if let Some(build) = builds.remove(&i) {
            return vec![build];
        }
        let opts = if held.next().unwrap_or(false) { &plain } else { opts };
        match attaches.remove(&i) {
            Some(attach) => vec![attach],
            None => steps(changes[i], opts, tables),
        }
    };
    order.iter().map(of).collect()
}

/// Lets a partition that is detached to be dropped leave before a change to a table above it, when that order is
/// part of `cycle`: the change can need something recreated that only the partition's drop frees. The partition
/// does not need the change, so this goes before the releases that can give up an order the server needs. It
/// still leaves after the other changes. Whether it changed `nodes`: each time it takes away one such order, so
/// sorting again comes to an end.
fn release_dropped(changes: &[&Change], nodes: &mut [Node], cycle: &[usize]) -> bool {
    let next = cycle.iter().cycle().skip(1);
    for (&above, &detach) in cycle.iter().zip(next) {
        let Change::DetachPartition { table, .. } = changes[detach] else { continue };
        let settles = &mut nodes[above].deps.settles;
        let before = settles.len();
        settles.retain(|o| !matches!(o, Object::AboveDropped(t) if t == table));
        if settles.len() < before {
            return true;
        }
    }
    false
}

/// Lets a function go before a dropped table whose generated column calls it, when the table going
/// first is part of `cycle`. Only `CASCADE` can drop them in that order, but the expression cannot be
/// dropped by itself, as a default is (see `pgmig_diff`, "Dependent objects"). Whether it changed
/// `nodes`: each time it takes away a release, so sorting again comes to an end.
fn release_generated(changes: &[&Change], nodes: &mut [Node], cycle: &[usize]) -> bool {
    let next = cycle.iter().cycle().skip(1);
    for (&table, &function) in cycle.iter().zip(next) {
        let Change::DropTable { table: t, .. } = changes[table] else { continue };
        let (Change::DropFunction(f) | Change::DropProcedure(f)) = changes[function] else { continue };
        let id = f.id();
        if t.columns.iter().any(|c| c.generated.is_some() && c.default_functions.contains(&id)) {
            let releases = &mut nodes[table].deps.releases;
            let before = releases.len();
            releases.retain(|o| *o != Object::Routine(id.clone()));
            return releases.len() < before;
        }
    }
    false
}

/// Lets the declared rows of a table above a re-bound partition's parent change before the partition is
/// detached, not after it is attached again, when that order is part of `cycle`: a new foreign key on the
/// parent or the partition goes before the attach, and can need rows that come after those. The rows may fit
/// the old bounds, and when they do not, the server refuses them. The rows of the parent itself still wait
/// (see [`settled_for_rows`]). Before [`release_bound`], so an attach still waits for the other partitions
/// that leave. Whether it changed `nodes`: each time it takes away one such order, so sorting again comes to
/// an end.
fn release_attach(changes: &[&Change], nodes: &mut [Node], cycle: &[usize]) -> bool {
    let next = cycle.iter().cycle().skip(1);
    for (&attach, &rows) in cycle.iter().zip(next) {
        let Change::AttachPartition { table: partition, partition_of, .. } = changes[attach] else { continue };
        let Some(table) = rows_of(changes[rows]).filter(|t| **t != partition_of.parent) else { continue };
        let settles = &mut nodes[attach].deps.settles;
        let before = settles.len();
        settles.retain(|o| !matches!(o, Object::ReadyForRows(t) if t == table));
        if settles.len() == before {
            continue;
        }
        // While it is detached, the server refuses the rows that belong in it.
        for (change, node) in changes.iter().zip(nodes.iter_mut()) {
            if matches!(change, Change::DetachPartition { table: t, .. } if t == partition) {
                node.deps.after.push(Object::Rows(table.clone()));
            }
        }
        return true;
    }
    false
}

/// Lets a partition be created or attached before another leaves their parent, when that order is part of
/// `cycle`: the bounds may not overlap, and when they do, the server refuses the statement. Whether it
/// changed `nodes`: each time it takes away one such order, so sorting again comes to an end.
fn release_bound(nodes: &mut [Node], cycle: &[usize]) -> bool {
    release_settled(nodes, cycle, |o| matches!(o, Object::Bound(_)))
}

/// Lets a routine be created before something its body names, when that order is part of `cycle`: the name
/// can be in a comment or a string, or be another object's (see [`follow_named`]). Like [`release_bound`].
fn release_named(nodes: &mut [Node], cycle: &[usize]) -> bool {
    release_settled(nodes, cycle, |o| matches!(o, Object::Named(_)))
}

/// Lets a partition be detached or dropped before the declared rows change, when that order is part of `cycle`
/// (see [`rows_before_leaving`]): something else needs it to leave before the rows. Not one that the plan drops
/// while it holds a row that an update moves out of it: the row would be dropped with it, so the cycle stays. Like
/// [`release_bound`].
fn release_leaving(changes: &[&Change], nodes: &mut [Node], cycle: &[usize]) -> bool {
    cycle.iter().any(|&i| {
        let keeps_rows = match changes[i] {
            Change::DetachPartition { table, .. } => drops_updated_row(changes, table),
            Change::DropTable { table, .. } => drops_updated_row(changes, &table.name),
            _ => return false,
        };
        let after = &mut nodes[i].deps.after;
        let before = after.len();
        after.retain(|o| match o {
            // The server refuses the detach while a row still references the partition.
            Object::AllRows => false,
            Object::Rows(_) | Object::ChangedRows(_) => keeps_rows,
            _ => true,
        });
        after.len() < before
    })
}

/// Whether the plan drops `partition` and updates a row that it holds before the plan. True too when the change
/// does not say which partition holds the row.
fn drops_updated_row(changes: &[&Change], partition: &QualName) -> bool {
    let above = changes.iter().find_map(|c| match c {
        Change::DropTable { table, ancestors, .. } if table.name == *partition => Some(ancestors),
        _ => None,
    });
    above.is_some_and(|above| {
        changes.iter().any(|c| match c {
            Change::UpdateRow { table, partitions, .. } => {
                above.contains(table) && (partitions.is_empty() || partitions.contains(partition))
            }
            _ => false,
        })
    })
}

/// Takes one order out of `cycle` that is there only for an object that `releasable` accepts, which one
/// step settles and the next is after. Whether there was one.
fn release_settled(nodes: &mut [Node], cycle: &[usize], releasable: impl Fn(&Object) -> bool) -> bool {
    let next = cycle.iter().cycle().skip(1);
    for (&leaves, &takes) in cycle.iter().zip(next) {
        let left: Vec<Object> = nodes[leaves].deps.settles.iter().filter(|o| releasable(o)).cloned().collect();
        let after = &mut nodes[takes].deps.after;
        let before = after.len();
        after.retain(|o| !left.contains(o));
        if after.len() < before {
            return true;
        }
    }
    false
}

/// Lets an index be created before the type of its column changes, or the column's enum is recreated, when
/// the change going first is part of `cycle`: the replica identity moves to the index from a key that has to
/// go before the change. The type change rebuilds the index, which has no expression or predicate, as a
/// replica identity's never has.
/// Whether it changed `nodes`: each time it takes away a requirement, as `release_generated` does.
fn release_new_columns(changes: &[&Change], nodes: &mut [Node], cycle: &[usize]) -> bool {
    let next = cycle.iter().cycle().skip(1);
    for (&retyped, &index) in cycle.iter().zip(next) {
        let retypes = matches!(changes[retyped], Change::AlterColumnType { .. } | Change::RecreateEnum { .. });
        if !retypes || !matches!(changes[index], Change::CreateIndex { .. }) {
            continue;
        }
        let created = nodes[retyped].deps.creates.clone();
        let requires = &mut nodes[index].deps.requires;
        let before = requires.len();
        requires.retain(|o| !(matches!(o, Object::NewColumn(..)) && created.contains(o)));
        if requires.len() < before {
            return true;
        }
    }
    false
}

/// Whether `change` is one the planner refuses ([`Error::Unsupported`]): it has no statement.
pub(crate) fn is_unsupported(change: &Change, opts: &PlanOptions) -> bool {
    unsupported(change, opts).is_some()
}

fn unsupported(change: &Change, opts: &PlanOptions) -> Option<String> {
    match change {
        Change::UnsupportedEnumChange { name, from, to, detail } => {
            let list = |labels: &[String]| labels.iter().map(|l| quote_literal(l)).collect::<Vec<_>>().join(", ");
            let why = if detail.is_empty() {
                "removing or reordering values requires recreating the type, which cannot convert every use of it".to_owned()
            } else {
                detail.clone()
            };
            Some(format!("enum {name}: values ({}) cannot become ({}): {why}", list(from), list(to)))
        }
        Change::UnsupportedDomainChange { name, from, to, used_by } => Some(format!(
            "domain {name}: the base type cannot change from {from} to {to}; Postgres cannot change it in place, and the domain cannot be dropped and created again while {} {} it",
            used_by.join(", "),
            if used_by.len() == 1 { "uses" } else { "use" }
        )),
        Change::UnsupportedTypeChange { name, from, to, used_by } => Some(format!(
            "type {name}: it cannot change from {} {from} to {} {to}; Postgres cannot change it in place, and it cannot be dropped and created again while {} {} it",
            if from == "enum" { "an" } else { "a" },
            if to == "enum" { "an" } else { "a" },
            used_by.join(", "),
            if used_by.len() == 1 { "uses" } else { "use" }
        )),
        Change::UnsupportedCompositeChange { name, attribute, from, to, used_by } => Some(format!(
            "composite type {name}: attribute {} cannot change type from {from} to {to} while {} {} the type",
            quote_ident(attribute),
            used_by.join(", "),
            if used_by.len() == 1 { "uses" } else { "use" }
        )),
        Change::UnsupportedPartitionChange { name, detail } => Some(format!("table {name}: {detail}")),
        Change::AlterColumnType { table, column, type_name, no_cast_from: Some(from), .. } => Some(format!(
            "column {table}.{}: the type cannot change from {from} to {type_name}: Postgres has no cast between them; write the change by hand in a migration, with a USING expression that converts the values",
            quote_ident(column)
        )),
        Change::SetExpression { table, column, from, to, .. } => {
            let (since, kind) = match to.kind {
                GeneratedKind::Stored => (17, "stored"),
                GeneratedKind::Virtual => (18, "virtual"),
            };
            let why = match opts.server_version {
                Some(version) if version >= since => return None,
                Some(version) => format!("the server is Postgres {version}; drop the column and add it again"),
                None => "the version the plan runs on is not known: compare with the database itself, or use a Postgres \
                         shadow of its version (--shadow <url>)"
                    .to_owned(),
            };
            Some(format!(
                "column {table}.{}: the expression cannot change from {} to {}: Postgres {since} is the first that can change a \
                 {kind} generated column's expression in place, and {why}",
                quote_ident(column),
                generated_clause(from),
                generated_clause(to)
            ))
        }
        Change::UnsupportedGeneratedChange { table, column, from, to } => {
            let describe = |g: &Option<GeneratedColumn>| g.as_ref().map_or_else(|| "not generated".to_owned(), generated_clause);
            let why = match (from, to) {
                (Some(from), Some(to)) if from.kind == to.kind => {
                    "Postgres cannot change the expression in place while the type of the column, or of a column it uses, changes too"
                }
                _ => "Postgres cannot make that change without dropping the column",
            };
            Some(format!("column {table}.{}: it cannot change from {} to {}: {why}", quote_ident(column), describe(from), describe(to)))
        }
        _ => None,
    }
}

/// The [`phase`] of an added key.
const KEY_PHASE: u8 = 10;
/// The [`rank`] of an added key.
const KEY_RANK: u8 = 1;

/// `GENERATED ALWAYS AS (...) STORED | VIRTUAL`.
fn generated_clause(g: &GeneratedColumn) -> String {
    let kind = match g.kind {
        GeneratedKind::Stored => "STORED",
        GeneratedKind::Virtual => "VIRTUAL",
    };
    format!("GENERATED ALWAYS AS ({}) {kind}", g.expression)
}

/// The tie-break between statements the graph does not order.
fn phase(change: &Change, partitions: &Partitions) -> u8 {
    match change {
        // A detached partition's rename of its copy of a parent's index: with the other renames
        // of what the table has from its parent, after the drops that may free the name.
        Change::RenameIndex { .. } if partitions.copy_change(change) => 10,
        // After the changes to its parent, which reach it while it is attached, and after the
        // foreign keys that go: the detach checks the rows of those still there.
        Change::DetachPartition { table, .. } if partitions.detached_late(table) => 12,
        // A column dropped and added again: with what uses it, and what it uses, going before it and coming
        // back after it, also where the steps of one table keep their phase order ([`Object::Inherited`]).
        Change::DropColumn { table, column, .. } if partitions.remade.contains_key(&(table, column)) => 5,
        Change::AddColumn { table, column } if partitions.remade.contains_key(&(table, &column.name)) => 7,
        // One that calls a dropped function, whatever its ancestors' changes set later.
        Change::DropDefault { functions, .. } if !functions.is_empty() => 5,
        // A partition's own default and NOT NULL: after its ancestors' changes to the column, which
        // reach it (see `of_ancestors`), and before its constraints are added.
        Change::SetDefault { ancestors, .. }
        | Change::DropDefault { ancestors, .. }
        | Change::SetNotNull { ancestors, .. }
        | Change::DropNotNull { ancestors, .. }
        | Change::SetExpression { ancestors, .. }
            if !ancestors.is_empty() =>
        {
            9
        }
        // Planned on their own, before everything else (see the module doc).
        Change::AddEnumValue { .. } | Change::UnsupportedEnumChange { .. } => 0,
        Change::UnsupportedDomainChange { .. }
        | Change::UnsupportedTypeChange { .. }
        | Change::UnsupportedCompositeChange { .. }
        | Change::UnsupportedPartitionChange { .. }
        | Change::UnsupportedGeneratedChange { .. } => 0,
        Change::CreateSchema(_) => 0,
        // Never sorted: they run before everything else (see `plan_with`).
        Change::RenameTable { .. }
        | Change::RenameColumn { .. }
        | Change::RenameEnum { .. }
        | Change::RenameSequence { .. }
        | Change::RenameDomain { .. }
        | Change::RenameCompositeType { .. }
        | Change::RenameIndex { .. } => 0,
        Change::CreateEnum(_)
        | Change::CreateSequence(_)
        | Change::CreateDomain(_)
        | Change::CreateCompositeType(_)
        | Change::CreateExtension(_)
        | Change::AlterExtension { .. } => 1,
        // Before defaults that print the new name are set.
        Change::RenameEnumValue { .. } | Change::AlterSequence { .. } => 2,
        // Before the changes to the table standing alone, and to its parent, which would otherwise
        // reach it.
        Change::DetachPartition { .. } => 2,
        Change::CreateTable(_) => 3,
        Change::AddColumn { .. } | Change::AddAttribute { .. } => 4,
        // Views and materialized views come after their schemas, tables, types and sequences
        // (the graph orders them against what their definitions reference).
        Change::CreateView(_) | Change::ReplaceView { .. } | Change::CreateMaterializedView(_) | Change::AlterViewOptions { .. } => 10,
        // Routines come after their schemas, tables and types too.
        Change::CreateFunction(_) | Change::CreateProcedure(_) | Change::ReplaceFunction { .. } | Change::ReplaceProcedure { .. } => 10,
        // Before the columns it uses change or go, and before its own column gets a type, default or
        // identity a generated one cannot have.
        Change::DropExpression { .. } => 5,
        // A column cannot have a default and an identity at once. A constraint goes before the
        // columns it uses change (a primary key column cannot drop NOT NULL).
        Change::DropIdentity { .. }
        | Change::DropDefault { .. }
        | Change::DropConstraint { .. }
        | Change::DropIndex { .. }
        | Change::DropDomainDefault { .. }
        | Change::DropDomainConstraint { .. } => 5,
        Change::AlterColumnType { .. } | Change::AlterAttributeType { .. } | Change::RecreateEnum { .. } => 6,
        Change::SetDefault { .. } | Change::SetDomainDefault { .. } => 7,
        // The diff has a `DROP NOT NULL` before the new expression and a `SET NOT NULL` after it.
        Change::SetExpression { .. } => 8,
        Change::DropNotNull { .. } | Change::SetNotNull { .. } | Change::DropDomainNotNull { .. } | Change::SetDomainNotNull { .. } => 8,
        // After the type, the dropped default and NOT NULL that adding an identity needs, and
        // after added columns exist.
        Change::AddIdentity { .. }
        | Change::AlterIdentity { .. }
        | Change::SetColumnStorage { .. }
        | Change::SetColumnCompression { .. }
        | Change::SetTablePersistence { .. }
        | Change::AlterTableOptions { .. } => 9,
        // After the columns they set have settled, before the constraints that check them.
        Change::InsertRows { .. } | Change::UpdateRow { .. } | Change::DeleteRows { .. } => 9,
        // Resetting the replica identity releases its old index, so it runs before a new one is
        // set (and before the index is dropped or replaced).
        Change::AlterReplicaIdentity { to: ReplicaIdentity::Default, .. } => 5,
        Change::AlterReplicaIdentity { .. } => 9,
        // After the columns they use have settled.
        Change::SetSequenceOwner { .. }
        | Change::AddConstraint { .. }
        | Change::RenameConstraint { .. }
        | Change::RenameNotNull { .. }
        | Change::AlterConstraint { .. }
        | Change::CreateIndex { .. }
        | Change::AddDomainConstraint { .. }
        | Change::ValidateDomainConstraint { .. } => 10,
        Change::DropColumn { .. } | Change::DropAttribute { .. } => 11,
        Change::DropView(_) | Change::DropMaterializedView(_) | Change::DropFunction(_) | Change::DropProcedure(_) => 11,
        // After the table's columns match the parent's.
        Change::DropTable { .. } | Change::AttachPartition { .. } => 12,
        Change::DropSequence(_) => 13,
        Change::DropEnum(_) | Change::DropDomain(_) | Change::DropCompositeType(_) | Change::DropExtension(_) => 14,
        Change::DropSchema(_) => 15,
        // After the object it describes exists and has settled.
        Change::SetComment { .. } => 16,
    }
}

/// The order of the steps of one phase that alter the same column (or partitions): a foreign key goes
/// before the other changes and comes after them, since one of them can be the key it uses.
fn rank(change: &Change) -> u8 {
    match change {
        Change::DropConstraint { constraint, .. } if constraint.kind == ConstraintKind::ForeignKey => 0,
        Change::AddConstraint { constraint, .. } if constraint.kind == ConstraintKind::ForeignKey => 2,
        _ => KEY_RANK,
    }
}

fn deps(change: &Change, partitions: &Partitions, continued: &Continued) -> Deps {
    let mut d = partition_deps(change, partitions).unwrap_or_else(|| object_deps(change));
    if let Some(t) = inherited_by_partitions(change)
        && partitions.parents.contains(t)
    {
        d.reaches.push(Object::Inherited(t.clone()));
    }
    if let Some(t) = inherited_by_partitions(change)
        && partitions.above_rebound.contains(t)
    {
        d.settles.push(Object::ChangedAbove(t.clone()));
    }
    let dropped = inherited_by_partitions(change).and_then(|t| partitions.dropped_below.get(t));
    d.settles.extend(dropped.into_iter().flatten().map(|t| Object::AboveDropped((*t).clone())));
    if let Some(t) = partitions.copy_of(change) {
        d.requires.push(Object::Detached(t.clone()));
    }
    let copies = |table, column: &str| {
        let on = partitions.remade.get(&(table, column)).copied().unwrap_or_default();
        on.iter().map(|p| Object::Column(p.clone(), column.to_owned())).collect::<Vec<_>>()
    };
    match change {
        Change::DropColumn { table, column, .. } => d.drops.extend(copies(table, column)),
        Change::AddColumn { table, column } => d.creates.extend(copies(table, &column.name)),
        _ => {}
    }
    continued.deps(change, &mut d);
    partitions.bound_deps(change, &mut d);
    d.settles.extend(changed_column(change).map(|c| Object::InheritedColumn(c.to_owned())));
    if let Change::CreateTable(t) = change {
        d.after.extend(partitions.generated_from(t));
    }
    if !matches!(change, Change::AttachPartition { partition_of, .. } if partitions.rows_before_attach.contains(&partition_of.parent)) {
        d.settles.extend(settled_for_rows(change).into_iter().cloned().map(Object::ReadyForRows));
    }
    d.after.extend(waits_for_rows(change).into_iter().cloned().map(Object::Rows));
    if matches!(change, Change::CreateMaterializedView(_)) {
        // Its query can read a declared table through a view or a function, which the change does not say.
        d.after.push(Object::AllRows);
    }
    // Tables, sequences and indexes share the relation namespace (see [`Object::Relation`]).
    let relations = |objects: &[Object]| -> Vec<Object> {
        objects
            .iter()
            .filter_map(|o| match o {
                Object::Table(q) | Object::View(q) | Object::MaterializedView(q) | Object::Sequence(q) | Object::Index(q) => {
                    Some(Object::Relation(q.clone()))
                }
                _ => None,
            })
            .collect()
    };
    let (created, dropped) = (relations(&d.creates), relations(&d.drops));
    d.creates.extend(created);
    d.drops.extend(dropped);
    d
}

/// The tables whose declared rows wait for `change` ([`Object::ReadyForRows`]): it makes a column
/// they set, or removes what would refuse them.
fn settled_for_rows(change: &Change) -> Vec<&QualName> {
    match change {
        Change::AddColumn { table, .. }
        | Change::AlterColumnType { table, .. }
        | Change::DropNotNull { table, .. }
        | Change::DropExpression { table, .. }
        | Change::DropIdentity { table, .. }
        | Change::DropColumn { table, .. }
        | Change::AttachPartition { partition_of: PartitionOf { parent: table, .. }, .. } => vec![table],
        Change::DropConstraint { table, constraint, .. } => {
            std::iter::once(table).chain(constraint.references.as_ref().map(|r| &r.table)).collect()
        }
        Change::DropIndex { table, index } if index.definition.starts_with("CREATE UNIQUE INDEX ") => vec![table],
        Change::DropTable { table, .. } => table.constraints.iter().filter_map(|c| Some(&c.references.as_ref()?.table)).collect(),
        Change::RecreateEnum { columns, .. } => columns.iter().map(|c| &c.table).collect(),
        // A new partition takes rows of its parent.
        Change::CreateTable(t) => t.partition_of.iter().map(|p| &p.parent).collect(),
        _ => Vec::new(),
    }
}

/// The table whose declared rows `change` inserts, updates or deletes.
fn rows_of(change: &Change) -> Option<&QualName> {
    match change {
        Change::InsertRows { table, .. } | Change::UpdateRow { table, .. } | Change::DeleteRows { table, .. } => Some(table),
        _ => None,
    }
}

/// The tables whose declared rows `change` checks or reads, so it runs after they are in place
/// ([`Object::Rows`]).
fn waits_for_rows(change: &Change) -> Vec<&QualName> {
    match change {
        Change::SetNotNull { table, .. } | Change::CreateIndex { table, .. } => vec![table],
        Change::AddConstraint { table, constraint } => {
            std::iter::once(table).chain(constraint.references.as_ref().map(|r| &r.table)).collect()
        }
        _ => Vec::new(),
    }
}

/// The table whose columns, constraints or indexes `change` changes, which its partitions have
/// from it too ([`Object::Inherited`]).
fn inherited_by_partitions(change: &Change) -> Option<&QualName> {
    match change {
        Change::AddColumn { table, .. }
        | Change::DropColumn { table, .. }
        | Change::AlterColumnType { table, .. }
        | Change::SetDefault { table, .. }
        | Change::DropDefault { table, .. }
        | Change::SetNotNull { table, .. }
        | Change::DropNotNull { table, .. }
        | Change::SetExpression { table, .. }
        | Change::DropExpression { table, .. }
        | Change::AddIdentity { table, .. }
        | Change::AlterIdentity { table, .. }
        | Change::DropIdentity { table, .. }
        | Change::AddConstraint { table, .. }
        | Change::DropConstraint { table, .. }
        | Change::RenameConstraint { table, .. }
        | Change::RenameNotNull { table, .. }
        | Change::AlterConstraint { table, .. }
        | Change::CreateIndex { table, .. }
        | Change::DropIndex { table, .. } => Some(table),
        _ => None,
    }
}

/// A partition's detach or attach. A detach that leaves the table standing alone runs before the
/// changes to its parent (which would otherwise reach it); the detach of a re-bound partition, or
/// of one the plan drops, after them (they reach it while it is attached), with its attach or its
/// drop after the detach (see [`release_dropped`] for the change a dropped one does not wait for); an attach after
/// the changes to the parent and to the table that make its columns and checks the parent's.
fn partition_deps(change: &Change, partitions: &Partitions) -> Option<Deps> {
    let column = |t: &QualName, c: &str| Object::Column(t.clone(), c.to_owned());
    let of = |t: &QualName, columns: &[String]| columns.iter().map(|c| column(t, c)).collect::<Vec<_>>();
    match change {
        Change::DetachPartition { table, parent, .. } if partitions.detached_to_drop.contains(table) => Some(Deps {
            drops: vec![Object::Partition(table.clone())],
            requires: vec![Object::Table(table.clone()), Object::Table(parent.clone())],
            // Before the table is dropped.
            releases: vec![Object::Table(table.clone()), Object::Table(parent.clone())],
            after: vec![Object::AboveDropped(table.clone())],
            ..Deps::default()
        }),
        Change::DetachPartition { table, parent, ancestors, .. } if partitions.rebound.contains(table) => Some(Deps {
            drops: vec![Object::Partition(table.clone())],
            alters: vec![Object::Inherited(parent.clone())],
            requires: vec![Object::Table(table.clone()), Object::Table(parent.clone())],
            releases: vec![Object::Table(table.clone()), Object::Table(parent.clone())],
            after: ancestors.iter().filter(|t| *t != parent).cloned().map(Object::ChangedAbove).collect(),
            ..Deps::default()
        }),
        Change::DetachPartition { table, parent, columns, .. } => Some(Deps {
            creates: vec![Object::Detached(table.clone())],
            drops: vec![Object::Partition(table.clone())],
            // Before the table standing alone changes, and before the parent's columns change or go.
            alters: [of(table, columns), of(parent, columns), vec![Object::Inherited(parent.clone())]].concat(),
            requires: vec![Object::Table(table.clone()), Object::Table(parent.clone())],
            releases: [vec![Object::Table(parent.clone())], of(parent, columns)].concat(),
            ..Deps::default()
        }),
        Change::AttachPartition { table, partition_of, columns, .. } => {
            let parent = &partition_of.parent;
            // A re-bound partition's attach follows its detach (`Object::Partition`), which follows
            // the changes to the parent.
            let inherited = if partitions.rebound.contains(table) { vec![] } else { vec![Object::Inherited(parent.clone())] };
            Some(Deps {
                creates: vec![Object::Partition(table.clone())],
                // After the table's columns are added and set as the parent's, and its checks added.
                alters: [of(table, columns), inherited].concat(),
                requires: [vec![Object::Table(table.clone()), Object::Table(parent.clone())], of(table, columns), of(parent, columns)]
                    .concat(),
                ..Deps::default()
            })
        }
        _ => None,
    }
}

fn object_deps(change: &Change) -> Deps {
    let column = |table: &QualName, column: &str| Object::Column(table.clone(), column.to_owned());
    let in_table = |table: &QualName| Object::Table(table.clone());
    match change {
        Change::CreateExtension(e) => {
            Deps { creates: vec![Object::Extension(e.name.clone())], requires: vec![Object::Schema(e.schema.clone())], ..Deps::default() }
        }
        Change::AlterExtension { to, .. } => {
            Deps { alters: vec![Object::Extension(to.name.clone())], requires: vec![Object::Schema(to.schema.clone())], ..Deps::default() }
        }
        Change::DropExtension(e) => Deps { drops: vec![Object::Extension(e.name.clone())], ..Deps::default() },
        Change::CreateSchema(name) => Deps { creates: vec![Object::Schema(name.clone())], ..Deps::default() },
        Change::DropSchema(name) => Deps { drops: vec![Object::Schema(name.clone())], ..Deps::default() },
        Change::CreateView(v) => view_create_deps(v),
        Change::DropView(v) => view_drop_deps(v),
        Change::ReplaceView { from, to } => view_replace_deps(from, to),
        Change::AlterViewOptions { view, .. } => {
            Deps { alters: vec![Object::View(view.clone())], requires: vec![Object::View(view.clone())], ..Deps::default() }
        }
        Change::CreateMaterializedView(mv) => {
            let mut creates = vec![Object::MaterializedView(mv.name.clone())];
            creates.extend(view_column_objects(&mv.name, &mv.columns));
            let mut requires = vec![Object::Schema(mv.name.schema.clone())];
            requires.extend(view_requires(&mv.name, &mv.columns, &mv.definition, &mv.dependencies, &mv.routine_dependencies));
            Deps { creates, requires, ..Deps::default() }
        }
        Change::DropMaterializedView(mv) => {
            let mut drops = vec![Object::MaterializedView(mv.name.clone())];
            drops.extend(view_column_objects(&mv.name, &mv.columns));
            drops.extend(mv.indexes.iter().map(|i| index_object(&mv.name, &i.name)));
            let mut releases = vec![Object::Schema(mv.name.schema.clone())];
            releases.extend(view_releases(&mv.name, &mv.columns, &mv.definition, &mv.dependencies, &mv.routine_dependencies));
            releases.extend(routine_objects(mv.indexes.iter().flat_map(|i| &i.functions)));
            Deps { drops, releases, ..Deps::default() }
        }
        Change::CreateFunction(r) | Change::CreateProcedure(r) => routine_create_deps(r),
        Change::DropFunction(r) | Change::DropProcedure(r) => routine_drop_deps(r),
        Change::ReplaceFunction { from, to } | Change::ReplaceProcedure { from, to } => routine_replace_deps(from, to),
        Change::CreateTable(t) => {
            let mut requires = vec![Object::Schema(t.name.schema.clone())];
            requires.extend(types(t.columns.iter().map(|c| &c.type_ref)));
            requires.extend(sequences(t.columns.iter().flat_map(|c| &c.default_sequences)));
            requires.extend(routine_objects(t.columns.iter().flat_map(|c| &c.default_functions)));
            requires.extend(routine_objects(t.constraints.iter().flat_map(|c| &c.functions)));
            requires.extend(new_values(t.columns.iter().map(|c| &c.type_ref)));
            let mut creates = vec![Object::Table(t.name.clone()), Object::Type(t.name.clone())];
            creates.extend(t.columns.iter().filter_map(|c| Some(identity_sequence(&t.name, &c.name, c.identity.as_ref()?))));
            creates.extend(t.constraints.iter().map(|c| constraint(&t.name, &c.name)));
            creates.extend(table_indexes(t));
            if let Some(p) = &t.partition_of {
                requires.push(in_table(&p.parent));
                creates.push(Object::Partition(t.name.clone()));
            }
            Deps { creates, requires, ..Deps::default() }
        }
        Change::DropTable { table: t, owned_sequences, .. } => {
            let mut releases = vec![Object::Schema(t.name.schema.clone())];
            releases.extend(types(t.columns.iter().map(|c| &c.type_ref)));
            releases.extend(sequences(t.columns.iter().flat_map(|c| &c.default_sequences)));
            releases.extend(routine_objects(t.columns.iter().flat_map(|c| &c.default_functions)));
            releases.extend(routine_objects(t.constraints.iter().flat_map(|c| &c.functions)));
            releases.extend(routine_objects(t.indexes.iter().flat_map(|i| &i.functions)));
            releases.extend(old_values(t.columns.iter().map(|c| &c.type_ref)));
            // With the table go the sequences its columns own and its identity sequences.
            let mut drops = vec![Object::Table(t.name.clone()), Object::Type(t.name.clone())];
            drops.extend(sequences(owned_sequences));
            // With the table go its constraints, and its foreign keys stop using what they reference.
            drops.extend(t.constraints.iter().map(|c| constraint(&t.name, &c.name)));
            drops.extend(table_indexes(t));
            releases.extend(t.constraints.iter().flat_map(referenced).filter(|o| !is_of_table(o, &t.name)));
            // A partition is dropped before its parent.
            if let Some(p) = &t.partition_of {
                releases.push(in_table(&p.parent));
                drops.push(Object::Partition(t.name.clone()));
            }
            Deps { drops, releases, ..Deps::default() }
        }
        Change::DetachPartition { .. } | Change::AttachPartition { .. } => Deps::default(),
        Change::CreateSequence(s) => Deps {
            creates: vec![Object::Sequence(s.name.clone())],
            requires: vec![Object::Schema(s.name.schema.clone())],
            ..Deps::default()
        },
        Change::DropSequence(s) => {
            Deps { drops: vec![Object::Sequence(s.name.clone())], releases: vec![Object::Schema(s.name.schema.clone())], ..Deps::default() }
        }
        Change::AlterSequence { to, .. } => Deps { alters: vec![Object::Sequence(to.name.clone())], ..Deps::default() },
        Change::SetSequenceOwner { name, owned_by, old } => {
            let owner = |o: &Option<OwnedBy>| match o {
                Some(o) => vec![in_table(&o.table), column(&o.table, &o.column)],
                None => Vec::new(),
            };
            Deps {
                alters: vec![Object::Sequence(name.clone())],
                requires: [vec![Object::Sequence(name.clone())], owner(owned_by)].concat(),
                releases: owner(old),
                ..Deps::default()
            }
        }
        Change::AddIdentity { table, column: c, identity, .. } => Deps {
            // The implicit sequence takes the name a dropped sequence may still hold.
            creates: vec![identity_sequence(table, c, identity)],
            alters: vec![column(table, c)],
            requires: vec![in_table(table)],
            ..Deps::default()
        },
        Change::DropIdentity { table, column: c, sequence, .. } => Deps {
            drops: vec![Object::Sequence(sequence.clone())],
            alters: vec![column(table, c)],
            requires: vec![in_table(table)],
            ..Deps::default()
        },
        Change::AlterIdentity { table, column: c, .. } => {
            Deps { alters: vec![column(table, c)], requires: vec![in_table(table)], ..Deps::default() }
        }
        Change::CreateEnum(e) => {
            Deps { creates: vec![Object::Type(e.name.clone())], requires: vec![Object::Schema(e.name.schema.clone())], ..Deps::default() }
        }
        Change::DropEnum(e) => {
            Deps { drops: vec![Object::Type(e.name.clone())], releases: vec![Object::Schema(e.name.schema.clone())], ..Deps::default() }
        }
        Change::AddEnumValue { name, .. } | Change::RenameEnumValue { name, .. } => {
            Deps { alters: vec![Object::Type(name.clone())], ..Deps::default() }
        }
        // Recreating replaces the type under its name: it creates the type (the new one, renamed
        // into place) and drops the old one, so what starts using the type runs after it and what
        // stops using it (a dropped column, table or domain over it, a column changing away)
        // runs before it. The converted columns' own changes keep their phase order against it
        // through the columns and column types it alters.
        Change::RecreateEnum { name, columns, constraints, indexes, .. } => {
            let mut alters = Vec::new();
            let mut requires = vec![Object::Schema(name.schema.clone())];
            let mut creates = vec![Object::Type(name.clone()), Object::NewValues(name.clone())];
            let mut drops = vec![Object::Type(name.clone()), Object::OldValues(name.clone())];
            for col in columns {
                alters.push(column(&col.table, &col.column));
                alters.push(Object::ColumnType(col.table.clone(), col.column.clone()));
                requires.push(in_table(&col.table));
                creates.push(Object::NewColumn(col.table.clone(), col.column.clone()));
                drops.push(Object::OldColumn(col.table.clone(), col.column.clone()));
            }
            for c in constraints {
                alters.push(constraint(&c.table, &c.constraint.name));
                requires.push(in_table(&c.table));
            }
            for i in indexes {
                alters.push(index_object(&i.table, &i.index.name));
                requires.push(in_table(&i.table));
            }
            Deps { creates, drops, alters, requires, ..Deps::default() }
        }
        Change::UnsupportedEnumChange { .. }
        | Change::UnsupportedDomainChange { .. }
        | Change::UnsupportedTypeChange { .. }
        | Change::UnsupportedCompositeChange { .. }
        | Change::UnsupportedPartitionChange { .. }
        | Change::UnsupportedGeneratedChange { .. } => Deps::default(),
        Change::CreateDomain(d) => {
            let mut creates = vec![Object::Type(d.name.clone())];
            creates.extend(d.constraints.iter().map(|c| constraint(&d.name, &c.name)));
            let mut requires = vec![Object::Schema(d.name.schema.clone())];
            requires.extend(types([&d.base_ref]));
            requires.extend(new_values([&d.base_ref]));
            requires.extend(routine_objects(d.default_functions.iter().chain(d.constraints.iter().flat_map(|c| &c.functions))));
            Deps { creates, requires, ..Deps::default() }
        }
        Change::DropDomain(d) => {
            let mut drops = vec![Object::Type(d.name.clone())];
            drops.extend(d.constraints.iter().map(|c| constraint(&d.name, &c.name)));
            let mut releases = vec![Object::Schema(d.name.schema.clone())];
            releases.extend(types([&d.base_ref]));
            releases.extend(old_values([&d.base_ref]));
            releases.extend(routine_objects(d.default_functions.iter().chain(d.constraints.iter().flat_map(|c| &c.functions))));
            Deps { drops, releases, ..Deps::default() }
        }
        Change::SetDomainDefault { name, functions, .. } => Deps {
            alters: vec![Object::Type(name.clone())],
            requires: [vec![Object::Type(name.clone())], routine_objects(functions)].concat(),
            ..Deps::default()
        },
        Change::DropDomainDefault { name, functions } => Deps {
            alters: vec![Object::Type(name.clone())],
            requires: vec![Object::Type(name.clone())],
            releases: routine_objects(functions),
            ..Deps::default()
        },
        Change::SetDomainNotNull { name } | Change::DropDomainNotNull { name } => {
            Deps { alters: vec![Object::Type(name.clone())], requires: vec![Object::Type(name.clone())], ..Deps::default() }
        }
        Change::AddDomainConstraint { domain, constraint: c } => Deps {
            creates: vec![constraint(domain, &c.name)],
            alters: vec![Object::Type(domain.clone())],
            requires: [vec![Object::Type(domain.clone())], routine_objects(&c.functions)].concat(),
            ..Deps::default()
        },
        Change::DropDomainConstraint { domain, constraint: c } => Deps {
            drops: vec![constraint(domain, &c.name)],
            alters: vec![Object::Type(domain.clone())],
            releases: routine_objects(&c.functions),
            ..Deps::default()
        },
        Change::ValidateDomainConstraint { domain, name } => Deps {
            alters: vec![Object::Type(domain.clone())],
            requires: vec![Object::Type(domain.clone()), constraint(domain, name)],
            ..Deps::default()
        },
        Change::CreateCompositeType(c) => {
            // A composite type has a relation of its name too (`pg_class.relkind = 'c'`).
            let mut creates = vec![Object::Type(c.name.clone()), Object::Relation(c.name.clone())];
            creates.extend(c.attributes.iter().map(|a| column(&c.name, &a.name)));
            let mut requires = vec![Object::Schema(c.name.schema.clone())];
            requires.extend(types(c.attributes.iter().map(|a| &a.type_ref)));
            requires.extend(new_values(c.attributes.iter().map(|a| &a.type_ref)));
            Deps { creates, requires, ..Deps::default() }
        }
        Change::DropCompositeType(c) => {
            let mut drops = vec![Object::Type(c.name.clone()), Object::Relation(c.name.clone())];
            drops.extend(c.attributes.iter().map(|a| column(&c.name, &a.name)));
            let mut releases = vec![Object::Schema(c.name.schema.clone())];
            releases.extend(types(c.attributes.iter().map(|a| &a.type_ref)));
            releases.extend(old_values(c.attributes.iter().map(|a| &a.type_ref)));
            Deps { drops, releases, ..Deps::default() }
        }
        Change::AddAttribute { composite, attribute } => {
            let mut requires = vec![Object::Type(composite.clone())];
            requires.extend(types([&attribute.type_ref]));
            requires.extend(new_values([&attribute.type_ref]));
            Deps {
                creates: vec![column(composite, &attribute.name)],
                alters: vec![Object::Type(composite.clone())],
                requires,
                ..Deps::default()
            }
        }
        Change::DropAttribute { composite, attribute, type_ref } => Deps {
            drops: vec![column(composite, attribute)],
            alters: vec![Object::Type(composite.clone())],
            requires: vec![Object::Type(composite.clone())],
            releases: [types([type_ref]), old_values([type_ref])].concat(),
            ..Deps::default()
        },
        Change::AlterAttributeType { composite, attribute, type_ref, old_type_ref, holders, .. } => {
            let mut requires = vec![Object::Type(composite.clone())];
            requires.extend(types([type_ref]));
            let mut releases = Vec::new();
            if type_ref != old_type_ref {
                requires.extend(new_values([type_ref]));
                releases.extend(types([old_type_ref]));
                releases.extend(old_values([old_type_ref]));
            }
            // Postgres refuses the change while a table column uses the composite type, directly
            // or through what holds it: the uses that end go first, the ones that start after.
            let held = std::iter::once(composite).chain(holders);
            let mut creates: Vec<Object> = held.clone().map(|t| Object::NewValues(t.clone())).collect();
            creates.push(Object::NewColumn(composite.clone(), attribute.clone()));
            let mut drops: Vec<Object> = held.map(|t| Object::OldValues(t.clone())).collect();
            drops.push(Object::OldColumn(composite.clone(), attribute.clone()));
            Deps {
                creates,
                drops,
                alters: vec![Object::Type(composite.clone()), column(composite, attribute)],
                requires,
                releases,
                ..Deps::default()
            }
        }
        Change::AddColumn { table, column: c } => {
            let mut requires = vec![in_table(table)];
            requires.extend(types([&c.type_ref]));
            requires.extend(sequences(&c.default_sequences));
            requires.extend(routine_objects(&c.default_functions));
            requires.extend(new_values([&c.type_ref]));
            let mut creates = vec![column(table, &c.name)];
            creates.extend(c.not_null_name.iter().map(|name| constraint(table, name)));
            if let Some(identity) = &c.identity {
                creates.push(identity_sequence(table, &c.name, identity));
            }
            Deps { creates, requires, ..Deps::default() }
        }
        Change::DropColumn { table, column: c, type_ref, sequences: used, owned_sequences, functions, .. } => {
            let mut releases = types([type_ref]);
            releases.extend(old_values([type_ref]));
            releases.extend(sequences(used));
            releases.extend(routine_objects(functions));
            // Postgres drops the sequences the column owns with it.
            let drops = [vec![column(table, c), constraint(table, &temporary_not_null_name(c))], sequences(owned_sequences)].concat();
            Deps { drops, requires: vec![in_table(table)], releases, ..Deps::default() }
        }
        Change::AlterColumnType { table, column: c, type_ref, old_type_ref, .. } => {
            let mut requires = vec![in_table(table)];
            requires.extend(types([type_ref]));
            let mut releases = Vec::new();
            if type_ref != old_type_ref {
                requires.extend(new_values([type_ref]));
                releases.extend(types([old_type_ref]));
                releases.extend(old_values([old_type_ref]));
            }
            Deps {
                creates: vec![Object::NewColumn(table.clone(), c.clone())],
                drops: vec![Object::OldColumn(table.clone(), c.clone())],
                alters: vec![column(table, c), Object::ColumnType(table.clone(), c.clone())],
                requires,
                releases,
                ..Deps::default()
            }
        }
        Change::AddConstraint { table, constraint: c } => {
            let columns: Vec<Object> = c.columns.iter().map(|col| column(table, col)).collect();
            Deps {
                creates: [vec![constraint(table, &c.name)], constraint_index(table, c, &c.name)].concat(),
                // Added once its columns, and those a foreign key references, have their final type
                // and nullability.
                alters: [columns.clone(), referenced_column_types(c)].concat(),
                requires: [vec![in_table(table)], columns, referenced(c), routine_objects(&c.functions)].concat(),
                ..Deps::default()
            }
        }
        Change::DropConstraint { table, constraint: c, .. } => {
            let columns: Vec<Object> = c.columns.iter().map(|col| column(table, col)).collect();
            Deps {
                drops: [vec![constraint(table, &c.name)], constraint_index(table, c, &c.name)].concat(),
                // Dropped before the columns it uses, or a foreign key references, change type.
                alters: [columns.clone(), referenced_column_types(c)].concat(),
                releases: [vec![in_table(table)], columns, referenced(c), routine_objects(&c.functions)].concat(),
                ..Deps::default()
            }
        }
        Change::RenameConstraint { table, from, to } => Deps {
            // The constraint's index is renamed with it.
            drops: [vec![constraint(table, from)], constraint_index(table, to, from)].concat(),
            creates: [vec![constraint(table, &to.name)], constraint_index(table, to, &to.name)].concat(),
            requires: vec![in_table(table)],
            ..Deps::default()
        },
        // Out of the way of the constraint that takes its name, before the column goes or can be null,
        // or before it is given the name it is to have.
        Change::RenameNotNull { table, column: c, from, to } if *to == temporary_not_null_name(c) => Deps {
            drops: vec![constraint(table, from)],
            requires: vec![in_table(table)],
            releases: vec![constraint(table, to)],
            // When `SET NOT NULL` makes it.
            after: vec![column(table, c)],
            ..Deps::default()
        },
        // After `SET NOT NULL`, which makes the constraint. It does not alter the column: a new constraint over it can
        // wait for a new column, and that one for the name.
        Change::RenameNotNull { table, column: c, from, to } => Deps {
            drops: vec![constraint(table, from)],
            creates: vec![constraint(table, to)],
            requires: vec![in_table(table), column(table, c)],
            after: vec![column(table, c)],
            ..Deps::default()
        },
        Change::AlterConstraint { table, to } => {
            Deps { alters: vec![constraint(table, &to.name)], requires: vec![in_table(table)], ..Deps::default() }
        }
        Change::CreateIndex { table, index, partitions, ancestors } => {
            let columns = index.columns.iter().map(|col| column(table, col));
            // An index whose definition casts to a type binds that type as it stands when the
            // index is created: requiring its new values orders it after whatever recreates the
            // type (an enum recreation, an attribute type change), so the cast binds the type
            // as it becomes, not the one about to be dropped. Plain indexes need no such edge.
            // Requiring the materialized view too lets an index on one follow its creation (a
            // table and a materialized view cannot share a name, so the other object is inert).
            let mut requires: Vec<Object> =
                std::iter::once(in_table(table)).chain(std::iter::once(Object::MaterializedView(table.clone()))).chain(columns).collect();
            requires.extend(routine_objects(&index.functions));
            requires.extend(cast_targets(&index.definition, &table.schema).into_iter().map(Object::NewValues));
            // Its expressions and predicate are written for the columns' new types, and a type change can
            // wait for a view's drop, past the phase of the index. A partition's columns change with its
            // ancestors'.
            for col in &index.columns {
                requires.extend(of_ancestors(ancestors, col));
                requires.extend(std::iter::once(table).chain(ancestors).map(|t| Object::NewColumn(t.clone(), col.clone())));
            }
            let mut creates = vec![index_object(table, &index.name)];
            for p in partitions {
                requires.push(in_table(&p.table));
                requires.extend(cast_targets(&p.index.definition, &p.table.schema).into_iter().map(Object::NewValues));
                creates.push(index_object(&p.table, &p.index.name));
            }
            Deps { creates, requires, ..Deps::default() }
        }
        Change::DropIndex { table, index } => {
            let columns = index.columns.iter().map(|col| column(table, col));
            Deps {
                drops: vec![index_object(table, &index.name)],
                releases: std::iter::once(in_table(table))
                    .chain(std::iter::once(Object::MaterializedView(table.clone())))
                    .chain(columns)
                    .chain(routine_objects(&index.functions))
                    .collect(),
                ..Deps::default()
            }
        }
        // Not sorted (see `plan_with`); the policy uses these to leave out what needs a skipped
        // rename: whatever requires or alters the new name.
        Change::RenameTable { from, to } => {
            let new = QualName::new(from.schema.clone(), to.clone());
            Deps {
                creates: vec![Object::Table(new.clone()), Object::Type(new)],
                drops: vec![Object::Table(from.clone()), Object::Type(from.clone())],
                ..Deps::default()
            }
        }
        Change::RenameColumn { table, from, to } => {
            Deps { creates: vec![column(table, to)], drops: vec![column(table, from)], requires: vec![in_table(table)], ..Deps::default() }
        }
        Change::RenameEnum { from, to } | Change::RenameDomain { from, to } => Deps {
            creates: vec![Object::Type(QualName::new(from.schema.clone(), to.clone()))],
            drops: vec![Object::Type(from.clone())],
            ..Deps::default()
        },
        Change::RenameCompositeType { from, to } => {
            let new = QualName::new(from.schema.clone(), to.clone());
            Deps {
                creates: vec![Object::Type(new.clone()), Object::Relation(new)],
                drops: vec![Object::Type(from.clone()), Object::Relation(from.clone())],
                ..Deps::default()
            }
        }
        Change::RenameSequence { from, to, .. } => Deps {
            creates: vec![Object::Sequence(QualName::new(from.schema.clone(), to.clone()))],
            drops: vec![Object::Sequence(from.clone())],
            ..Deps::default()
        },
        Change::RenameIndex { table, from, to } => Deps {
            creates: vec![index_object(table, to)],
            drops: vec![index_object(table, from)],
            requires: vec![in_table(table)],
            ..Deps::default()
        },
        Change::SetComment { target, .. } => {
            // A comment only waits for the object (and a column's table) to exist.
            let requires = match target {
                CommentTarget::Schema(s) => vec![Object::Schema(s.clone())],
                CommentTarget::Table(t) => vec![in_table(t)],
                CommentTarget::Column { table: t, column: c } => vec![in_table(t), column(t, c)],
                CommentTarget::Type(t) => vec![Object::Type(t.clone())],
                CommentTarget::Sequence(s) => vec![Object::Sequence(s.clone())],
                CommentTarget::Constraint { table: t, name: c } => vec![in_table(t), constraint(t, c)],
                CommentTarget::Index { table: t, name: i } => {
                    vec![in_table(t), Object::MaterializedView(t.clone()), index_object(t, i)]
                }
                CommentTarget::DomainConstraint { domain: d, name: c } => vec![Object::Type(d.clone()), constraint(d, c)],
                CommentTarget::Attribute { composite: t, attribute: a } => vec![Object::Type(t.clone()), column(t, a)],
                CommentTarget::View(v) => vec![Object::View(v.clone())],
                CommentTarget::MaterializedView(m) => vec![Object::MaterializedView(m.clone())],
                CommentTarget::Function(f) | CommentTarget::Procedure(f) => vec![Object::Routine(f.clone())],
            };
            Deps { requires, ..Deps::default() }
        }
        Change::SetDefault { table, column: c, sequences: used, old_sequences, functions, ancestors, .. } => Deps {
            alters: [vec![column(table, c)], of_ancestors(ancestors, c)].concat(),
            requires: [vec![in_table(table)], sequences(used), routine_objects(functions), of_ancestors(ancestors, c)].concat(),
            releases: sequences(old_sequences.iter().filter(|s| !used.contains(s))),
            ..Deps::default()
        },
        Change::DropDefault { table, column: c, sequences: used, functions, ancestors } => Deps {
            alters: [vec![column(table, c)], of_ancestors(ancestors, c)].concat(),
            requires: [vec![in_table(table)], of_ancestors(ancestors, c)].concat(),
            releases: [sequences(used), routine_objects(functions)].concat(),
            ..Deps::default()
        },
        Change::SetNotNull { table, column: c, ancestors } | Change::DropNotNull { table, column: c, ancestors } => Deps {
            // See `RenameNotNull` to a temporary name.
            drops: if matches!(change, Change::DropNotNull { .. }) {
                vec![constraint(table, &temporary_not_null_name(c))]
            } else {
                Vec::new()
            },
            alters: [vec![column(table, c)], of_ancestors(ancestors, c)].concat(),
            requires: [vec![in_table(table)], of_ancestors(ancestors, c)].concat(),
            settles: if matches!(change, Change::SetNotNull { .. }) { vec![column(table, c)] } else { vec![] },
            ..Deps::default()
        },
        Change::SetExpression { table, column: c, old_columns, columns, old_functions, functions, ancestors, .. } => {
            let used = |names: &[String]| names.iter().map(|x| column(table, x)).collect::<Vec<_>>();
            Deps {
                alters: [vec![column(table, c)], of_ancestors(ancestors, c)].concat(),
                // A column only the new expression uses has its final type first.
                requires: [
                    vec![in_table(table)],
                    used(columns),
                    columns.iter().map(|x| Object::NewColumn(table.clone(), x.clone())).collect(),
                    routine_objects(functions),
                    of_ancestors(ancestors, c),
                ]
                .concat(),
                releases: [used(old_columns), old_columns_of(table, old_columns), routine_objects(old_functions)].concat(),
                ..Deps::default()
            }
        }
        Change::DropExpression { table, column: c, columns, functions } => Deps {
            alters: vec![column(table, c)],
            requires: vec![in_table(table)],
            releases: [
                columns.iter().map(|x| column(table, x)).collect(),
                // Postgres refuses to change the type of a column while an expression uses it.
                old_columns_of(table, columns),
                routine_objects(functions),
            ]
            .concat(),
            ..Deps::default()
        },
        Change::SetColumnStorage { table, column: c, .. } | Change::SetColumnCompression { table, column: c, .. } => {
            Deps { alters: vec![column(table, c)], requires: vec![in_table(table), column(table, c)], ..Deps::default() }
        }
        Change::SetTablePersistence { table, .. } | Change::AlterTableOptions { table, .. } => {
            Deps { alters: vec![in_table(table)], requires: vec![in_table(table)], ..Deps::default() }
        }
        Change::AlterReplicaIdentity { table, from, to } => {
            let index = |r: &ReplicaIdentity| match r {
                ReplicaIdentity::Index(name) => Some(index_object(table, name)),
                _ => None,
            };
            let mut requires = vec![in_table(table)];
            requires.extend(index(to));
            let mut releases = Vec::new();
            if let Some(old) = index(from) {
                releases.push(old);
            }
            Deps { alters: vec![in_table(table)], requires, releases, ..Deps::default() }
        }
        Change::InsertRows { table, columns, left_with, .. } => {
            let mut d = rows_deps(table, columns.iter().map(String::as_str));
            d.after.push(Object::Defaults(table.clone()));
            d.after.extend(left_with.iter().cloned().map(Object::Left));
            d
        }
        Change::DeleteRows { table, columns, .. } => changed_rows_deps(table, columns.iter().map(String::as_str)),
        Change::UpdateRow { table, key, set, .. } => changed_rows_deps(table, key.iter().chain(set).map(|v| v.column.as_str())),
    }
}

/// A change to declared rows of `table` that names `columns`.
fn rows_deps<'a>(table: &QualName, columns: impl Iterator<Item = &'a str>) -> Deps {
    let mut requires = vec![Object::Table(table.clone())];
    requires.extend(columns.map(|c| Object::Column(table.clone(), c.to_owned())));
    Deps {
        alters: vec![Object::AllRows],
        requires,
        settles: vec![Object::Rows(table.clone()), Object::AllRows],
        after: vec![Object::ReadyForRows(table.clone())],
        ..Deps::default()
    }
}

/// [`rows_deps`] of an update or delete.
fn changed_rows_deps<'a>(table: &QualName, columns: impl Iterator<Item = &'a str>) -> Deps {
    let mut d = rows_deps(table, columns);
    d.settles.push(Object::ChangedRows(table.clone()));
    d
}

/// What a routine's signature and catalog dependencies require: its schema and the modeled types
/// and relations its argument types, result type and `pg_depend` entries name.
fn routine_requires(routine: &Routine) -> Vec<Object> {
    let mut out = vec![Object::Schema(routine.name.schema.clone())];
    out.extend(types(routine.args.iter().map(|a| &a.type_ref)));
    out.extend(types([&routine.result_ref]));
    out.extend(dependency_objects(&routine.dependencies));
    out.extend(new_columns(&routine.dependencies));
    out.extend(routine_objects(&routine.routine_dependencies));
    out
}

/// What a routine releases when it stops existing: what it requires, as it was.
fn routine_releases(routine: &Routine) -> Vec<Object> {
    let mut out = routine_requires(routine);
    out.retain(|o| !matches!(o, Object::NewColumn(..)));
    out.extend(old_columns(&routine.dependencies));
    out
}

fn routine_create_deps(r: &Routine) -> Deps {
    Deps { creates: vec![Object::Routine(r.id())], requires: routine_requires(r), ..Deps::default() }
}

fn routine_drop_deps(r: &Routine) -> Deps {
    Deps { drops: vec![Object::Routine(r.id())], releases: routine_releases(r), ..Deps::default() }
}

fn routine_replace_deps(from: &Routine, to: &Routine) -> Deps {
    let requires = routine_requires(to);
    let releases = released_by_replace(routine_releases(from), &requires);
    Deps { alters: vec![Object::Routine(to.id())], requires, releases, ..Deps::default() }
}

/// What a replaced view or routine `releases`, without the old side of what it `requires` the new
/// side of. One in the way of a change is dropped and created again instead (`pgmig_diff`,
/// "Dependent objects"), so one that is replaced only has to follow the change.
fn released_by_replace(mut releases: Vec<Object>, requires: &[Object]) -> Vec<Object> {
    releases.retain(|o| match o {
        Object::OldValues(t) => !requires.contains(&Object::NewValues(t.clone())),
        Object::OldColumn(t, c) => !requires.contains(&Object::NewColumn(t.clone(), c.clone())),
        _ => true,
    });
    releases
}

/// The columns of `dependencies` before a change of their type.
fn old_columns(dependencies: &[Dependency]) -> impl Iterator<Item = Object> {
    dependencies.iter().flat_map(|d| d.columns.iter().map(|c| Object::OldColumn(d.name.clone(), c.clone())))
}

/// The columns of `dependencies` after a change of their type.
fn new_columns(dependencies: &[Dependency]) -> impl Iterator<Item = Object> {
    dependencies.iter().flat_map(|d| d.columns.iter().map(|c| Object::NewColumn(d.name.clone(), c.clone())))
}

/// The column objects of a view or materialized view.
fn view_column_objects(view: &QualName, columns: &[ViewColumn]) -> Vec<Object> {
    columns.iter().map(|c| Object::Column(view.clone(), c.name.clone())).collect()
}

/// The objects a view's or materialized view's definition references: from its catalog
/// dependencies, its column types and the types its printed body casts to. A dependency is
/// declared against every object kind that can have the name (a table, view, materialized view,
/// type or sequence); only the creator or dropper of the matching kind exists, so the other
/// declarations add no edges.
fn dependency_objects(dependencies: &[Dependency]) -> Vec<Object> {
    let mut out = Vec::new();
    for d in dependencies {
        out.push(Object::Table(d.name.clone()));
        out.push(Object::View(d.name.clone()));
        out.push(Object::MaterializedView(d.name.clone()));
        out.push(Object::Type(d.name.clone()));
        out.push(Object::Sequence(d.name.clone()));
        out.extend(d.columns.iter().map(|c| Object::Column(d.name.clone(), c.clone())));
    }
    out
}

/// What creating or replacing a view with `definition`, `columns`, `dependencies` and called
/// routines needs to exist: its dependencies, called routines, its column types and the new values
/// of the types its body casts to.
fn view_requires(
    view: &QualName,
    columns: &[ViewColumn],
    definition: &str,
    dependencies: &[Dependency],
    routine_dependencies: &[RoutineId],
) -> Vec<Object> {
    let mut out = dependency_objects(dependencies);
    out.extend(routine_objects(routine_dependencies));
    out.extend(types(columns.iter().map(|c| &c.type_ref)));
    let casts = cast_targets(definition, &view.schema);
    out.extend(casts.iter().cloned().map(Object::Type));
    out.extend(casts.into_iter().map(Object::NewValues));
    out.extend(new_columns(dependencies));
    out
}

/// What dropping or replacing a view stops using: its old dependencies, called routines, column
/// types and the old values of the types its body casts to.
fn view_releases(
    view: &QualName,
    columns: &[ViewColumn],
    definition: &str,
    dependencies: &[Dependency],
    routine_dependencies: &[RoutineId],
) -> Vec<Object> {
    let mut out = dependency_objects(dependencies);
    out.extend(routine_objects(routine_dependencies));
    out.extend(types(columns.iter().map(|c| &c.type_ref)));
    let casts = cast_targets(definition, &view.schema);
    out.extend(casts.iter().cloned().map(Object::Type));
    out.extend(casts.into_iter().map(Object::OldValues));
    out.extend(old_columns(dependencies));
    out
}

fn view_create_deps(v: &View) -> Deps {
    let mut creates = vec![Object::View(v.name.clone())];
    creates.extend(view_column_objects(&v.name, &v.columns));
    let mut requires = vec![Object::Schema(v.name.schema.clone())];
    requires.extend(view_requires(&v.name, &v.columns, &v.definition, &v.dependencies, &v.routine_dependencies));
    Deps { creates, requires, ..Deps::default() }
}

fn view_drop_deps(v: &View) -> Deps {
    let mut drops = vec![Object::View(v.name.clone())];
    drops.extend(view_column_objects(&v.name, &v.columns));
    let mut releases = vec![Object::Schema(v.name.schema.clone())];
    releases.extend(view_releases(&v.name, &v.columns, &v.definition, &v.dependencies, &v.routine_dependencies));
    Deps { drops, releases, ..Deps::default() }
}

fn view_replace_deps(from: &View, to: &View) -> Deps {
    let creates = view_column_objects(&to.name, &to.columns);
    let requires = view_requires(&to.name, &to.columns, &to.definition, &to.dependencies, &to.routine_dependencies);
    let releases = view_releases(&from.name, &from.columns, &from.definition, &from.dependencies, &from.routine_dependencies);
    let releases = released_by_replace(releases, &requires);
    Deps { creates, alters: vec![Object::View(to.name.clone())], requires, releases, ..Deps::default() }
}

/// The column `c` of a partition's `ancestors`: a change to the partition's own column alters
/// them after the ancestors' changes to it (and requires them, after one is added), which Postgres
/// applies to the partition too.
fn of_ancestors(ancestors: &[QualName], c: &str) -> Vec<Object> {
    ancestors.iter().map(|t| Object::Column(t.clone(), c.to_owned())).collect()
}

/// The columns of `table` as they are before their types change ([`Object::OldColumn`]).
fn old_columns_of(table: &QualName, columns: &[String]) -> Vec<Object> {
    columns.iter().map(|c| Object::OldColumn(table.clone(), c.clone())).collect()
}

/// A table's or domain's constraint (a domain and a table never share a name: the table's row type
/// has it).
fn constraint(table: &QualName, name: &str) -> Object {
    Object::Constraint(table.clone(), name.to_owned())
}

/// An index in `table`'s schema.
fn index_object(table: &QualName, name: &str) -> Object {
    Object::Index(QualName::new(table.schema.clone(), name))
}

/// The index a primary key, unique or exclusion constraint owns, under `name`; none for others.
fn constraint_index(table: &QualName, c: &Constraint, name: &str) -> Vec<Object> {
    match c.kind {
        ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion => vec![index_object(table, name)],
        ConstraintKind::Check | ConstraintKind::ForeignKey => Vec::new(),
    }
}

/// A table's indexes: its own and its constraints', and a partition's copies of its parent's.
fn table_indexes(t: &pgmig_model::Table) -> Vec<Object> {
    let mut out: Vec<Object> = t.constraints.iter().flat_map(|c| constraint_index(&t.name, c, &c.name)).collect();
    out.extend(t.indexes.iter().map(|i| index_object(&t.name, &i.name)));
    out.extend(t.inherited.indexes.iter().map(|i| index_object(&t.name, &i.name)));
    out.extend(t.inherited.constraints.iter().flat_map(|c| constraint_index(&t.name, c, &c.name)));
    out
}

/// What a foreign key references: the table, its columns and the constraint or index whose index
/// it uses (by name, both). Empty for other constraints.
fn referenced(c: &Constraint) -> Vec<Object> {
    let Some(r) = &c.references else { return Vec::new() };
    let mut out = vec![Object::Table(r.table.clone())];
    out.extend(r.columns.iter().map(|col| Object::Column(r.table.clone(), col.clone())));
    out.extend(r.constraint.iter().map(|name| constraint(&r.table, name)));
    out.extend(r.constraint.iter().map(|name| index_object(&r.table, name)));
    out
}

/// The types of the columns a foreign key references: it is dropped before they change and added
/// after (see [`Object::ColumnType`]).
fn referenced_column_types(c: &Constraint) -> Vec<Object> {
    let Some(r) = &c.references else { return Vec::new() };
    r.columns.iter().map(|col| Object::ColumnType(r.table.clone(), col.clone())).collect()
}

/// Whether `o` is `table` or one of its columns or constraints.
fn is_of_table(o: &Object, table: &QualName) -> bool {
    match o {
        Object::Table(t) | Object::Column(t, _) | Object::Constraint(t, _) => t == table,
        _ => false,
    }
}

/// The user-defined types among column type references.
fn types<'a>(refs: impl IntoIterator<Item = &'a Option<QualName>>) -> Vec<Object> {
    refs.into_iter().flatten().map(|t| Object::Type(t.clone())).collect()
}

/// The values of the user-defined types among type references, as they were (see
/// [`Object::OldValues`]).
fn old_values<'a>(refs: impl IntoIterator<Item = &'a Option<QualName>>) -> Vec<Object> {
    refs.into_iter().flatten().map(|t| Object::OldValues(t.clone())).collect()
}

/// The values of the user-defined types among type references, as they become (see
/// [`Object::NewValues`]).
fn new_values<'a>(refs: impl IntoIterator<Item = &'a Option<QualName>>) -> Vec<Object> {
    refs.into_iter().flatten().map(|t| Object::NewValues(t.clone())).collect()
}

/// The routine objects of a column default's function dependencies.
fn routine_objects<'a>(ids: impl IntoIterator<Item = &'a RoutineId>) -> Vec<Object> {
    ids.into_iter().cloned().map(Object::Routine).collect()
}

fn sequences<'a>(names: impl IntoIterator<Item = &'a QualName>) -> Vec<Object> {
    names.into_iter().map(|s| Object::Sequence(s.clone())).collect()
}

/// The types `text` (a printed index definition) casts to: `::schema.type` and `::type` (the
/// latter in `default_schema`, the index's table's schema — the server prints cross-schema casts
/// qualified, so a bare cast's type is in the schema it was printed beside). Textual and
/// conservative like the diff's cast matching: a `::` inside a literal can name a type that is
/// not cast to, which only adds an ordering edge that nothing contradicts.
fn cast_targets(text: &str, default_schema: &str) -> Vec<QualName> {
    let mut out: Vec<QualName> = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find("::") {
        let start = at + found + 2;
        let start = start + text[start..].len() - text[start..].trim_start().len();
        let Some((first, after)) = parse_ident(text, start) else {
            at = start;
            continue;
        };
        if text[after..].starts_with('.')
            && let Some((second, after_second)) = parse_ident(text, after + 1)
        {
            out.push(QualName::new(first, second));
            at = after_second;
        } else {
            out.push(QualName::new(default_schema.to_owned(), first));
            at = after;
        }
    }
    out.dedup();
    out
}

/// The identifier at `start` in `text` (quoted `"…"`, with `""` escapes, or unquoted), and the
/// index just past it.
fn parse_ident(text: &str, start: usize) -> Option<(String, usize)> {
    let rest = text.get(start..)?;
    let mut chars = rest.char_indices();
    match chars.next()? {
        (_, '"') => {
            let mut name = String::new();
            let mut skip_next = false;
            for (i, c) in rest[1..].char_indices() {
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if c == '"' {
                    if rest[1 + i + 1..].starts_with('"') {
                        name.push('"');
                        skip_next = true;
                    } else {
                        return Some((name, start + 1 + i + 1));
                    }
                } else {
                    name.push(c);
                }
            }
            None
        }
        (_, first) if first == '_' || first.is_alphabetic() => {
            let mut end = first.len_utf8();
            for (i, c) in chars {
                if c.is_alphanumeric() || c == '_' || c == '$' {
                    end = i + c.len_utf8();
                } else {
                    break;
                }
            }
            Some((rest[..end].to_owned(), start + end))
        }
        _ => None,
    }
}

/// An identity column's sequence, by the name the catalog gave it ([`Identity::sequence_name`]).
/// Only used to order the identity against a drop or create of a sequence holding that name.
fn identity_sequence(table: &QualName, column: &str, identity: &Identity) -> Object {
    Object::Sequence(identity.sequence_name(table, column))
}

/// `CREATE SEQUENCE` / identity options that differ from Postgres' defaults for the type and
/// direction; every option when the type has no known defaults.
fn creation_options(data_type: &str, o: &SequenceOptions) -> Vec<String> {
    let Some(d) = SequenceOptions::defaults(data_type, o.increment) else {
        return option_clauses(None, o, true);
    };
    let mut out = Vec::new();
    if o.increment != 1 {
        out.push(format!("INCREMENT BY {}", o.increment));
    }
    if o.min != d.min {
        out.push(format!("MINVALUE {}", o.min));
    }
    if o.max != d.max {
        out.push(format!("MAXVALUE {}", o.max));
    }
    // Postgres starts at the minimum (ascending) or the maximum (descending) given.
    if o.start != if o.increment > 0 { o.min } else { o.max } {
        out.push(format!("START WITH {}", o.start));
    }
    if o.cache != d.cache {
        out.push(format!("CACHE {}", o.cache));
    }
    if o.cycle {
        out.push("CYCLE".to_owned());
    }
    out
}

/// The options that differ between `old` and `new` (all of them without `old`); `bounds` forces
/// `MINVALUE` and `MAXVALUE`.
fn option_clauses(old: Option<&SequenceOptions>, new: &SequenceOptions, bounds: bool) -> Vec<String> {
    let changed = |f: fn(&SequenceOptions) -> i64| old.is_none_or(|o| f(o) != f(new));
    let mut out = Vec::new();
    if changed(|o| o.increment) {
        out.push(format!("INCREMENT BY {}", new.increment));
    }
    if bounds || changed(|o| o.min) {
        out.push(format!("MINVALUE {}", new.min));
    }
    if bounds || changed(|o| o.max) {
        out.push(format!("MAXVALUE {}", new.max));
    }
    if changed(|o| o.start) {
        out.push(format!("START WITH {}", new.start));
    }
    if changed(|o| o.cache) {
        out.push(format!("CACHE {}", new.cache));
    }
    if old.is_none_or(|o| o.cycle != new.cycle) {
        out.push(if new.cycle { "CYCLE" } else { "NO CYCLE" }.to_owned());
    }
    out
}

/// A view or materialized view definition as `AS <query>` is written: the server prints it with a
/// leading space and a trailing semicolon (`pg_get_viewdef`), neither of which belongs inside a
/// statement the plan adds its own terminator to.
fn definition_sql(definition: &str) -> &str {
    let s = definition.trim();
    let s = s.strip_suffix(';').unwrap_or(s);
    s.trim_end()
}

/// A view or materialized view definition with its called routines schema-qualified. The server
/// already prints them qualified on Postgres under inspection's `search_path`; pgmem's view
/// deparser leaves function names unqualified (tinkworks/pgmem#282), which also makes pgmem infer
/// `text` for an unqualified function call in a view column when the view is created again. The
/// routine dependencies are catalog-derived, so qualifying only those calls named by their
/// routines leaves everything else as printed.
fn view_definition_sql(definition: &str, routines: &[RoutineId]) -> String {
    let sql = definition_sql(definition);
    if routines.is_empty() {
        return sql.to_owned();
    }
    let mut out = String::with_capacity(sql.len());
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                if chars[i] == '\'' {
                    if i + 1 < chars.len() && chars[i + 1] == '\'' {
                        out.push(chars[i + 1]);
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if c == '$' {
            let end = dollar_tag_end(&chars, i);
            if let Some((tag_end, tag)) = end {
                let close: Vec<char> = format!("${tag}$").chars().collect();
                let mut found = None;
                let mut j = tag_end;
                while j + close.len() <= chars.len() {
                    if chars[j..j + close.len()] == close[..] {
                        found = Some(j + close.len());
                        break;
                    }
                    j += 1;
                }
                let stop = found.unwrap_or(chars.len());
                out.extend(chars[i..stop].iter());
                i = stop;
            } else {
                out.push(c);
                i += 1;
            }
        } else if c == '"' {
            let (value, end) = quoted_ident(&chars, i);
            if call_after(&chars, end)
                && !preceded_by_dot(&out)
                && let Some(schema) = unique_routine_schema(routines, &value)
            {
                out.push_str(&format!("{}.{}", quote_ident(&schema), quote_ident(&value)));
            } else {
                out.extend(chars[i..end].iter());
            }
            i = end;
        } else if c.is_alphabetic() || c == '_' {
            let mut end = i + 1;
            while end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            let value: String = chars[i..end].iter().collect();
            if call_after(&chars, end)
                && !preceded_by_dot(&out)
                && let Some(schema) = unique_routine_schema(routines, &value)
            {
                out.push_str(&format!("{}.{}", quote_ident(&schema), quote_ident(&value)));
            } else {
                out.extend(chars[i..end].iter());
            }
            i = end;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// The end of a dollar-quote tag at `start` and the tag between the dollars, if it is a valid tag.
fn dollar_tag_end(chars: &[char], start: usize) -> Option<(usize, String)> {
    if chars.get(start) != Some(&'$') {
        return None;
    }
    if chars.get(start + 1) == Some(&'$') {
        return Some((start + 2, String::new()));
    }
    let mut end = start + 1;
    while end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
        end += 1;
    }
    if end == start + 1 || chars.get(end) != Some(&'$') || chars[start + 1].is_ascii_digit() {
        return None;
    }
    Some((end + 1, chars[start + 1..end].iter().collect()))
}

/// A quoted identifier at `start`, its unquoted value and the index just past it.
fn quoted_ident(chars: &[char], start: usize) -> (String, usize) {
    let mut value = String::new();
    let mut i = start + 1;
    while i < chars.len() {
        if chars[i] == '"' {
            if i + 1 < chars.len() && chars[i + 1] == '"' {
                value.push('"');
                i += 2;
                continue;
            }
            return (value, i + 1);
        }
        value.push(chars[i]);
        i += 1;
    }
    (value, i)
}

/// Whether the next non-space character at or after `from` is `(`.
fn call_after(chars: &[char], from: usize) -> bool {
    let mut i = from;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    chars.get(i) == Some(&'(')
}

/// Whether the last non-space thing written is `.` (the name is already qualified).
fn preceded_by_dot(out: &str) -> bool {
    out.trim_end().ends_with('.')
}

/// The schema of the routines named `name`, when they all share one schema.
fn unique_routine_schema(routines: &[RoutineId], name: &str) -> Option<String> {
    let mut schema: Option<&str> = None;
    for r in routines.iter().filter(|r| r.name.name == name) {
        match schema {
            None => schema = Some(&r.name.schema),
            Some(s) if s != r.name.schema => return None,
            _ => {}
        }
    }
    schema.map(str::to_owned)
}

/// ` WITH (...)` for a view's non-default options, or nothing.
fn view_options_clause(options: &ViewOptions) -> String {
    let entries = options.entries();
    if entries.is_empty() { String::new() } else { format!(" WITH ({})", entries.join(", ")) }
}

/// The routine signature as DDL prints it: `name(argtype, ...)`, with the routine's name
/// honoring [`PlanOptions::unqualified_schema`] and input argument type names as the server printed
/// them (`format_type` under `pg_catalog`, so user types stay qualified).
fn routine_signature(id: &RoutineId, opts: &PlanOptions) -> String {
    format!("{}({})", opts.name(&id.name), id.args.join(", "))
}

/// `DROP FUNCTION` / `DROP PROCEDURE name(argtypes)`.
fn drop_routine(r: &Routine, function: bool, opts: &PlanOptions) -> String {
    let word = if function { "FUNCTION" } else { "PROCEDURE" };
    let ie = if opts.if_exists { " IF EXISTS" } else { "" };
    let cascade = if opts.cascade { " CASCADE" } else { "" };
    format!("DROP {word}{ie} {}{cascade}", routine_signature(&r.id(), opts))
}

/// `CREATE [OR REPLACE] FUNCTION` / `PROCEDURE` with its arguments, result, language, attributes,
/// `SET` options and body. Procedures omit the function-only attributes Postgres refuses on them.
fn routine_definition(r: &Routine, function: bool, replace: bool, opts: &PlanOptions) -> String {
    let word = if function { "FUNCTION" } else { "PROCEDURE" };
    let mut s = format!("CREATE {}{} {}({})", if replace { "OR REPLACE " } else { "" }, word, opts.name(&r.name), routine_arguments(r));
    if function && let Some(result) = &r.result {
        s.push_str(&format!("\n RETURNS {result}"));
    }
    s.push_str(&format!("\n LANGUAGE {}", quote_ident(&r.language)));
    let mut attrs = Vec::new();
    if function {
        if let Some(v) = r.volatility.as_sql() {
            attrs.push(v.to_owned());
        }
        if let Some(p) = r.parallel_safety.as_sql() {
            attrs.push(p.to_owned());
        }
        if r.strict {
            attrs.push("STRICT".to_owned());
        }
    }
    if r.security_definer {
        attrs.push("SECURITY DEFINER".to_owned());
    }
    if function && r.leakproof {
        attrs.push("LEAKPROOF".to_owned());
    }
    if function && r.cost != "100" {
        attrs.push(format!("COST {}", r.cost));
    }
    if function && r.returns_set() && r.rows != "1000" {
        attrs.push(format!("ROWS {}", r.rows));
    }
    if !attrs.is_empty() {
        s.push_str(&format!("\n {}", attrs.join(" ")));
    }
    for entry in &r.config {
        s.push_str(&format!("\n SET {}", routine_config(entry)));
    }
    if r.sql_body {
        s.push_str(&format!("\n{}", r.body));
    } else {
        let tag = if function { "function" } else { "procedure" };
        let mut dollar = tag.to_owned();
        let mut n = 0;
        while r.body.contains(&format!("${dollar}$")) {
            n += 1;
            dollar = format!("{tag}_{n}");
        }
        s.push_str(&format!("\nAS ${dollar}${}${dollar}$", r.body));
    }
    s
}

/// The argument list of a routine's `CREATE`: mode when not plain `IN`, name when present, type.
fn routine_arguments(r: &Routine) -> String {
    r.args
        .iter()
        .map(|a| {
            let mut s = String::new();
            let mode = a.mode.as_sql();
            if !mode.is_empty() {
                s.push_str(mode);
            }
            if let Some(name) = &a.name {
                s.push_str(&quote_ident(name));
                s.push(' ');
            }
            s.push_str(&a.type_name);
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One `SET name TO value` clause from a `proconfig` entry (`name=value`). List settings
/// (`search_path`, `temp_tablespaces`, ...) are printed as a list of quoted literals, as
/// `pg_get_functiondef` prints them.
fn routine_config(entry: &str) -> String {
    let (name, value) = entry.split_once('=').unwrap_or((entry, ""));
    let list = matches!(
        name.to_ascii_lowercase().as_str(),
        "search_path" | "temp_tablespaces" | "session_preload_libraries" | "shared_preload_libraries" | "local_preload_libraries"
    );
    let shown = if list { guc_list(value).iter().map(|v| quote_literal(v)).collect::<Vec<_>>().join(", ") } else { quote_literal(value) };
    format!("{} TO {shown}", quote_ident(name))
}

/// A `proconfig` list value (`public, pg_catalog`, with double-quoted elements escaped as in
/// `SplitGUCList`) split into its elements.
fn guc_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ',') {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }
        let mut cur = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        cur.push('"');
                    } else {
                        break;
                    }
                } else {
                    cur.push(c);
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' || c.is_whitespace() {
                    break;
                }
                cur.push(c);
                chars.next();
            }
        }
        out.push(cur);
    }
    out
}

fn generated(g: Generated) -> &'static str {
    match g {
        Generated::Always => "ALWAYS",
        Generated::ByDefault => "BY DEFAULT",
    }
}

/// `GENERATED ... AS IDENTITY [(options)]` for a column of `type_name`.
fn identity_clause(type_name: &str, identity: &Identity) -> String {
    let options = creation_options(type_name, &identity.options);
    let mut s = format!("GENERATED {} AS IDENTITY", generated(identity.generated));
    if !options.is_empty() {
        s.push_str(&format!(" ({})", options.join(" ")));
    }
    s
}

/// `sql`, a `CREATE [UNIQUE] INDEX name ...` statement as the server prints it, with `IF NOT EXISTS`
/// after the keywords when the policy asks for it (and the statement is in that form).
fn create_index_if_not_exists(sql: &str, opts: &PlanOptions) -> String {
    if !opts.if_exists {
        return sql.to_owned();
    }
    for head in ["CREATE UNIQUE INDEX ", "CREATE INDEX "] {
        if let Some(rest) = sql.strip_prefix(head) {
            return format!("{head}IF NOT EXISTS {rest}");
        }
    }
    sql.to_owned()
}

/// `ALTER EXTENSION ... SET SCHEMA <schema>` when the canonical schema changed (the diff
/// emits the change only then; a hand-built change between the two backend-default
/// namespaces, `public` ↔ `pg_catalog`, plans nothing, matching the comparison). The
/// version is never planned (`UPDATE TO`): a desired model read from a shadow replay carries
/// the shadow's default version, which the target's server may not offer an upgrade path to
/// (see [`pgmig_model::Extension::version`]).
fn alter_extension_statements(from: &Extension, to: &Extension) -> Vec<String> {
    if extension_schema_key(&from.schema) != extension_schema_key(&to.schema) {
        vec![format!("ALTER EXTENSION {} SET SCHEMA {}", quote_ident(&to.name), quote_ident(&to.schema))]
    } else {
        Vec::new()
    }
}

/// The temporary name a recreated enum is created under, in the enum's schema. A type of this
/// name already there fails the apply (and rolls it back) instead of being taken over.
fn temp_enum_name(name: &QualName) -> QualName {
    QualName::new(name.schema.clone(), format!("{}_pgmig_new", name.name))
}

/// A [`Change::RecreateEnum`] as its statements (see the module doc): the pre-checks, the new type
/// under its temporary name, the conversions, the old type dropped and the new one renamed into
/// place, then what the conversion dropped restored. Defaults are set again only when they do not
/// change (`preserve_default`): a changed default is its own change, ordered after this one.
fn recreate_steps(change: &Change, opts: &PlanOptions) -> Vec<Step> {
    let Change::RecreateEnum { name, from, to, columns, constraints, indexes, comment } = change else {
        unreachable!("recreate_steps is called only for a RecreateEnum")
    };
    let n = |q: &QualName| opts.name(q);
    let temp = temp_enum_name(name);
    let mut out = Vec::new();
    for label in from.iter().filter(|l| !to.contains(l)) {
        for col in columns {
            let held = if col.array {
                format!(
                    "SELECT 1 FROM {}, unnest({}) AS pgmig_value WHERE pgmig_value::text = {}",
                    n(&col.table),
                    quote_ident(&col.column),
                    quote_literal(label)
                )
            } else {
                format!("SELECT 1 FROM {} WHERE {}::text = {}", n(&col.table), quote_ident(&col.column), quote_literal(label))
            };
            let message = format!("pgmig: enum {name} value {label} is still used by {}.{}", col.table, quote_ident(&col.column));
            let check = format!("DO $$ BEGIN IF EXISTS ({held}) THEN RAISE EXCEPTION {}; END IF; END $$", quote_literal(&message));
            out.push(Step::new(StepKind::CheckRows, check));
        }
    }
    let new_type = Enum { name: temp.clone(), labels: to.to_vec(), comment: None };
    out.push(Step::of(&Change::CreateEnum(new_type), opts));
    for c in constraints {
        out.push(Step::of(&Change::DropConstraint { table: c.table.clone(), constraint: c.constraint.clone(), ancestors: vec![] }, opts));
    }
    for i in indexes {
        out.push(Step::of(&Change::DropIndex { table: i.table.clone(), index: i.index.clone() }, opts));
    }
    for col in columns {
        let column = quote_ident(&col.column);
        if col.default.is_some() {
            out.push(Step::of(
                &Change::DropDefault {
                    table: col.table.clone(),
                    column: col.column.clone(),
                    sequences: vec![],
                    functions: vec![],
                    ancestors: vec![],
                },
                opts,
            ));
        }
        let (cast, ty) = if col.array {
            (format!("{column}::text[]::{}[]", n(&temp)), format!("{}[]", n(&temp)))
        } else {
            (format!("{column}::text::{}", n(&temp)), n(&temp))
        };
        out.push(Step::new(
            StepKind::AlterColumnType,
            format!("ALTER TABLE {} ALTER COLUMN {column} TYPE {ty} USING {cast}", n(&col.table)),
        ));
    }
    let old_type = Enum { name: name.clone(), labels: from.to_vec(), comment: None };
    out.push(Step::of(&Change::DropEnum(old_type), opts));
    out.push(Step::new(StepKind::NoTable, format!("ALTER TYPE {} RENAME TO {}", n(&temp), quote_ident(&name.name))));
    if comment.is_some() {
        out.push(Step::of(&Change::SetComment { target: CommentTarget::Type(name.clone()), comment: comment.clone() }, opts));
    }
    for c in constraints {
        out.push(Step::of(&Change::AddConstraint { table: c.table.clone(), constraint: c.constraint.clone() }, opts));
        if c.constraint.comment.is_some() {
            out.push(Step::of(
                &Change::SetComment {
                    target: CommentTarget::Constraint { table: c.table.clone(), name: c.constraint.name.clone() },
                    comment: c.constraint.comment.clone(),
                },
                opts,
            ));
        }
    }
    for i in indexes {
        out.push(Step::of(
            &Change::CreateIndex { table: i.table.clone(), index: i.index.clone(), partitions: Vec::new(), ancestors: Vec::new() },
            opts,
        ));
        if i.index.comment.is_some() {
            out.push(Step::of(
                &Change::SetComment {
                    target: CommentTarget::Index { table: i.table.clone(), name: i.index.name.clone() },
                    comment: i.index.comment.clone(),
                },
                opts,
            ));
        }
    }
    for col in columns {
        if col.preserve_default
            && let Some(default) = &col.default
        {
            out.push(Step::of(
                &Change::SetDefault {
                    table: col.table.clone(),
                    column: col.column.clone(),
                    default: default.clone(),
                    sequences: vec![],
                    old_sequences: vec![],
                    ancestors: vec![],
                    functions: Vec::new(),
                },
                opts,
            ));
        }
    }
    out
}

/// The statements for table and column attribute changes, or `None` for any other change.
fn attribute_statement(change: &Change, opts: &PlanOptions) -> Option<String> {
    let n = |q: &QualName| opts.name(q);
    let ie = if opts.if_exists { " IF EXISTS" } else { "" };
    let cascade = if opts.cascade { " CASCADE" } else { "" };
    Some(match change {
        Change::CreateView(v) => {
            format!(
                "CREATE VIEW {}{} AS {}",
                n(&v.name),
                view_options_clause(&v.options),
                view_definition_sql(&v.definition, &v.routine_dependencies)
            )
        }
        Change::DropView(v) => format!("DROP VIEW{ie} {}{cascade}", n(&v.name)),
        Change::ReplaceView { to, .. } => {
            format!(
                "CREATE OR REPLACE VIEW {}{} AS {}",
                n(&to.name),
                view_options_clause(&to.options),
                view_definition_sql(&to.definition, &to.routine_dependencies)
            )
        }
        Change::AlterViewOptions { view, set, reset } => {
            let mut actions = Vec::new();
            if !set.is_empty() {
                actions.push(format!("SET ({})", set.join(", ")));
            }
            if !reset.is_empty() {
                actions.push(format!("RESET ({})", reset.join(", ")));
            }
            format!("ALTER VIEW {} {}", n(view), actions.join(", "))
        }
        Change::CreateMaterializedView(mv) => {
            let options = if mv.reloptions.is_empty() { String::new() } else { format!(" WITH ({})", mv.reloptions.join(", ")) };
            let data = if opts.matview_no_data || !mv.populated { "WITH NO DATA" } else { "WITH DATA" };
            format!(
                "CREATE MATERIALIZED VIEW {}{} AS {} {}",
                n(&mv.name),
                options,
                view_definition_sql(&mv.definition, &mv.routine_dependencies),
                data
            )
        }
        Change::DropMaterializedView(mv) => format!("DROP MATERIALIZED VIEW{ie} {}{cascade}", n(&mv.name)),
        Change::CreateFunction(r) => routine_definition(r, true, false, opts),
        Change::ReplaceFunction { to, .. } => routine_definition(to, true, true, opts),
        Change::DropFunction(r) => drop_routine(r, true, opts),
        Change::CreateProcedure(r) => routine_definition(r, false, false, opts),
        Change::ReplaceProcedure { to, .. } => routine_definition(to, false, true, opts),
        Change::DropProcedure(r) => drop_routine(r, false, opts),
        Change::SetColumnStorage { table, column, storage } => {
            format!("ALTER TABLE {} ALTER COLUMN {} SET STORAGE {}", n(table), quote_ident(column), storage.as_sql())
        }
        Change::SetColumnCompression { table, column, compression } => format!(
            "ALTER TABLE {} ALTER COLUMN {} SET COMPRESSION {}",
            n(table),
            quote_ident(column),
            compression.map_or("default", |c| c.as_sql())
        ),
        Change::SetExpression { table, column, to, .. } => {
            format!("ALTER TABLE {} ALTER COLUMN {} SET EXPRESSION AS ({})", n(table), quote_ident(column), to.expression)
        }
        Change::DropExpression { table, column, .. } => {
            format!("ALTER TABLE {} ALTER COLUMN {} DROP EXPRESSION", n(table), quote_ident(column))
        }
        Change::UnsupportedGeneratedChange { table, column, .. } => {
            format!("-- unsupported change to generated column {}.{}", n(table), quote_ident(column))
        }
        Change::SetTablePersistence { table, unlogged } => {
            format!("ALTER TABLE {} SET {}", n(table), if *unlogged { "UNLOGGED" } else { "LOGGED" })
        }
        Change::AlterTableOptions { table, set, reset } => {
            let mut actions = Vec::new();
            if !set.is_empty() {
                actions.push(format!("SET ({})", set.join(", ")));
            }
            if !reset.is_empty() {
                actions.push(format!("RESET ({})", reset.join(", ")));
            }
            format!("ALTER TABLE {} {}", n(table), actions.join(", "))
        }
        Change::AlterReplicaIdentity { table, to, .. } => {
            let identity = match to {
                ReplicaIdentity::Default => "DEFAULT".to_owned(),
                ReplicaIdentity::Nothing => "NOTHING".to_owned(),
                ReplicaIdentity::Full => "FULL".to_owned(),
                ReplicaIdentity::Index(index) => format!("USING INDEX {}", quote_ident(index)),
            };
            format!("ALTER TABLE {} REPLICA IDENTITY {identity}", n(table))
        }
        _ => return None,
    })
}

fn statement(change: &Change, opts: &PlanOptions) -> String {
    if let Some(sql) = attribute_statement(change, opts) {
        return sql;
    }
    let n = |q: &QualName| opts.name(q);
    let ine = if opts.if_exists { " IF NOT EXISTS" } else { "" };
    let ie = if opts.if_exists { " IF EXISTS" } else { "" };
    let cascade = if opts.cascade { " CASCADE" } else { "" };
    let drop = |kind: &str, name: String| format!("DROP {kind}{ie} {name}{cascade}");
    match change {
        Change::CreateExtension(e) => {
            // Both backend-default namespaces are omitted: naming either is wrong for the
            // other backend's recording (a pgmem-recorded `public` pgcrypto would create
            // `WITH SCHEMA public` on Postgres, and an extension whose control file pins
            // `pg_catalog` would refuse it), and a non-relocatable extension must live in
            // `pg_catalog` besides. Only an explicitly chosen non-default schema is named.
            // The version is not named, here or by an `UPDATE TO` later: the recorded
            // version is the replaying shadow's default, not a requirement (see
            // `alter_extension_statements`).
            let schema =
                if is_default_extension_schema(&e.schema) { String::new() } else { format!(" WITH SCHEMA {}", quote_ident(&e.schema)) };
            format!("CREATE EXTENSION{ine} {}{schema}", quote_ident(&e.name))
        }
        Change::AlterExtension { from, to } => alter_extension_statements(from, to).join("; "),
        Change::DropExtension(e) => drop("EXTENSION", quote_ident(&e.name)),
        Change::CreateSchema(name) => format!("CREATE SCHEMA{ine} {}", quote_ident(name)),
        Change::DropSchema(name) => drop("SCHEMA", quote_ident(name)),
        Change::CreateTable(t) => {
            // A partition's column has its parent's type, which Postgres does not let it repeat.
            let column = |c: &Column| if t.partition_of.is_some() { quote_ident(&c.name) + &column_options(c) } else { column_def(c) };
            let mut cols: Vec<String> = t.columns.iter().map(|c| format!("    {}", column(c))).collect();
            cols.extend(t.constraints.iter().map(|c| format!("    {}", constraint_def(c))));
            let body = if cols.is_empty() { String::new() } else { format!("(\n{}\n)", cols.join(",\n")) };
            let unlogged = if t.unlogged { "UNLOGGED " } else { "" };
            // A partition has its parent's columns: only its own expressions and constraints are written, `NOT NULL`s
            // among them.
            let mut s = match &t.partition_of {
                Some(p) if body.is_empty() => {
                    format!("CREATE {unlogged}TABLE{ine} {} PARTITION OF {} {}", n(&t.name), n(&p.parent), p.bound)
                }
                Some(p) => format!("CREATE {unlogged}TABLE{ine} {} PARTITION OF {} {body} {}", n(&t.name), n(&p.parent), p.bound),
                None if body.is_empty() => format!("CREATE {unlogged}TABLE{ine} {} ()", n(&t.name)),
                None => format!("CREATE {unlogged}TABLE{ine} {} {body}", n(&t.name)),
            };
            if let Some(key) = &t.partition_key {
                s.push_str(&format!(" PARTITION BY {key}"));
            }
            if !t.reloptions.is_empty() {
                s.push_str(&format!(" WITH ({})", t.reloptions.join(", ")));
            }
            s
        }
        Change::DropTable { table: t, .. } => drop("TABLE", n(&t.name)),
        Change::InsertRows { table, columns, rows, overriding, .. } => {
            let columns = columns.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
            let overriding = if *overriding { " OVERRIDING SYSTEM VALUE" } else { "" };
            let rows: Vec<String> = rows.iter().map(|r| format!("    ({})", r.iter().map(value).collect::<Vec<_>>().join(", "))).collect();
            format!("INSERT INTO {} ({columns}){overriding} VALUES\n{}", n(table), rows.join(",\n"))
        }
        Change::UpdateRow { table, key, set, .. } => {
            let set: Vec<String> = set.iter().map(|v| format!("{} = {}", quote_ident(&v.column), value(&v.value))).collect();
            let key = row_condition(key.iter().map(|v| (&v.column, &v.value)));
            format!("UPDATE {} SET {} WHERE {key}", n(table), set.join(", "))
        }
        Change::DeleteRows { table, columns, keys, .. } => format!("DELETE FROM {} WHERE {}", n(table), rows_condition(columns, keys)),
        Change::CreateView(_)
        | Change::DropView(_)
        | Change::ReplaceView { .. }
        | Change::AlterViewOptions { .. }
        | Change::CreateMaterializedView(_)
        | Change::DropMaterializedView(_)
        | Change::CreateFunction(_)
        | Change::DropFunction(_)
        | Change::ReplaceFunction { .. }
        | Change::CreateProcedure(_)
        | Change::DropProcedure(_)
        | Change::ReplaceProcedure { .. } => unreachable!("view and routine statements are handled by attribute_statement"),
        Change::DetachPartition { table, parent, .. } => format!("ALTER TABLE {} DETACH PARTITION {}", n(parent), n(table)),
        Change::AttachPartition { table, partition_of: p, .. } => {
            format!("ALTER TABLE {} ATTACH PARTITION {} {}", n(&p.parent), n(table), p.bound)
        }
        Change::UnsupportedPartitionChange { name, .. } => format!("-- unsupported change to the partitioning of table {}", n(name)),
        Change::CreateEnum(e) => {
            let labels: Vec<String> = e.labels.iter().map(|l| quote_literal(l)).collect();
            format!("CREATE TYPE {} AS ENUM ({})", n(&e.name), labels.join(", "))
        }
        Change::DropEnum(e) => drop("TYPE", n(&e.name)),
        Change::RenameTable { from, to } => format!("ALTER TABLE {} RENAME TO {}", n(from), quote_ident(to)),
        Change::RenameColumn { table, from, to } => {
            format!("ALTER TABLE {} RENAME COLUMN {} TO {}", n(table), quote_ident(from), quote_ident(to))
        }
        Change::RenameEnum { from, to } | Change::RenameCompositeType { from, to } => {
            format!("ALTER TYPE {} RENAME TO {}", n(from), quote_ident(to))
        }
        Change::RenameDomain { from, to } => format!("ALTER DOMAIN {} RENAME TO {}", n(from), quote_ident(to)),
        Change::RenameSequence { from, to, .. } => format!("ALTER SEQUENCE {} RENAME TO {}", n(from), quote_ident(to)),
        Change::RenameIndex { table, from, to } => {
            format!("ALTER INDEX {} RENAME TO {}", n(&QualName::new(table.schema.clone(), from.clone())), quote_ident(to))
        }
        Change::CreateSequence(seq) => {
            let mut s = format!("CREATE SEQUENCE{ine} {}", n(&seq.name));
            if seq.data_type != "bigint" {
                s.push_str(&format!(" AS {}", seq.data_type));
            }
            for o in creation_options(&seq.data_type, &seq.options) {
                s.push(' ');
                s.push_str(&o);
            }
            s
        }
        Change::DropSequence(seq) => drop("SEQUENCE", n(&seq.name)),
        Change::AlterSequence { from, to } => {
            let retyped = from.data_type != to.data_type;
            let mut s = format!("ALTER SEQUENCE {}", n(&to.name));
            if retyped {
                s.push_str(&format!(" AS {}", to.data_type));
            }
            for o in option_clauses(Some(&from.options), &to.options, retyped) {
                s.push(' ');
                s.push_str(&o);
            }
            s
        }
        Change::SetSequenceOwner { name, owned_by, .. } => match owned_by {
            Some(o) => format!("ALTER SEQUENCE {} OWNED BY {}.{}", n(name), n(&o.table), quote_ident(&o.column)),
            None => format!("ALTER SEQUENCE {} OWNED BY NONE", n(name)),
        },
        Change::AddIdentity { table, column, type_name, identity, .. } => {
            format!("ALTER TABLE {} ALTER COLUMN {} ADD {}", n(table), quote_ident(column), identity_clause(type_name, identity))
        }
        Change::DropIdentity { table, column, .. } => {
            format!("ALTER TABLE {} ALTER COLUMN {} DROP IDENTITY", n(table), quote_ident(column))
        }
        Change::AlterIdentity { table, column, from, to, type_changed, .. } => {
            let mut parts = Vec::new();
            if from.generated != to.generated {
                parts.push(format!("SET GENERATED {}", generated(to.generated)));
            }
            parts.extend(option_clauses(Some(&from.options), &to.options, *type_changed).into_iter().map(|o| format!("SET {o}")));
            format!("ALTER TABLE {} ALTER COLUMN {} {}", n(table), quote_ident(column), parts.join(" "))
        }
        Change::AddEnumValue { name, value, position } => {
            let at = match position {
                EnumPosition::Before(l) => format!(" BEFORE {}", quote_literal(l)),
                EnumPosition::After(l) => format!(" AFTER {}", quote_literal(l)),
                EnumPosition::End => String::new(),
            };
            format!("ALTER TYPE {} ADD VALUE {}{at}", n(name), quote_literal(value))
        }
        Change::RenameEnumValue { name, from, to } => {
            // The catalog cannot tell a rename from removing one value and adding another, so say
            // what this does to stored data.
            format!(
                "-- renames a value: rows holding {} will hold {}\nALTER TYPE {} RENAME VALUE {} TO {}",
                quote_literal(from),
                quote_literal(to),
                n(name),
                quote_literal(from),
                quote_literal(to)
            )
        }
        change @ Change::RecreateEnum { .. } => recreate_steps(change, opts).into_iter().map(|s| s.sql).collect::<Vec<_>>().join("\n"),
        Change::UnsupportedEnumChange { name, .. } => format!("-- unsupported change to enum {}", n(name)),
        Change::UnsupportedDomainChange { name, .. } => format!("-- unsupported change to domain {}", n(name)),
        Change::UnsupportedTypeChange { name, .. } => format!("-- unsupported change to type {}", n(name)),
        Change::UnsupportedCompositeChange { name, .. } => format!("-- unsupported change to composite type {}", n(name)),
        Change::CreateDomain(d) => {
            let mut s = format!("CREATE DOMAIN {} AS {}", n(&d.name), d.base_type_clause());
            // NOT NULL before DEFAULT: the order the plan text uses.
            if d.not_null {
                s.push_str(" NOT NULL");
            }
            if let Some(default) = &d.default {
                s.push_str(&format!(" DEFAULT {default}"));
            }
            for c in &d.constraints {
                s.push_str(&format!(" {}", domain_constraint_def(c)));
            }
            s
        }
        Change::DropDomain(d) => drop("DOMAIN", n(&d.name)),
        Change::SetDomainDefault { name, default, .. } => format!("ALTER DOMAIN {} SET DEFAULT {default}", n(name)),
        Change::DropDomainDefault { name, .. } => format!("ALTER DOMAIN {} DROP DEFAULT", n(name)),
        Change::SetDomainNotNull { name } => format!("ALTER DOMAIN {} SET NOT NULL", n(name)),
        Change::DropDomainNotNull { name } => format!("ALTER DOMAIN {} DROP NOT NULL", n(name)),
        Change::AddDomainConstraint { domain, constraint } => {
            format!("ALTER DOMAIN {} ADD {}", n(domain), domain_constraint_def(constraint))
        }
        Change::DropDomainConstraint { domain, constraint } => {
            format!("ALTER DOMAIN {} DROP CONSTRAINT {}", n(domain), quote_ident(&constraint.name))
        }
        Change::ValidateDomainConstraint { domain, name } => {
            format!("ALTER DOMAIN {} VALIDATE CONSTRAINT {}", n(domain), quote_ident(name))
        }
        Change::CreateCompositeType(c) => {
            let attributes: Vec<String> =
                c.attributes.iter().map(|a| format!("    {} {}", quote_ident(&a.name), a.type_clause())).collect();
            if attributes.is_empty() {
                format!("CREATE TYPE {} AS ()", n(&c.name))
            } else {
                format!("CREATE TYPE {} AS (\n{}\n)", n(&c.name), attributes.join(",\n"))
            }
        }
        Change::DropCompositeType(c) => drop("TYPE", n(&c.name)),
        Change::AddAttribute { composite, attribute } => {
            format!("ALTER TYPE {} ADD ATTRIBUTE {} {}", n(composite), quote_ident(&attribute.name), attribute.type_clause())
        }
        Change::DropAttribute { composite, attribute, .. } => {
            format!("ALTER TYPE {} DROP ATTRIBUTE{ie} {}", n(composite), quote_ident(attribute))
        }
        Change::AlterAttributeType { composite, attribute, type_name, collation, .. } => {
            let collate = collation.as_ref().map(|c| format!(" COLLATE {c}")).unwrap_or_default();
            format!("ALTER TYPE {} ALTER ATTRIBUTE {} TYPE {type_name}{collate}", n(composite), quote_ident(attribute))
        }
        Change::AddColumn { table, column } => format!("ALTER TABLE {} ADD COLUMN{ine} {}", n(table), column_def(column)),
        Change::DropColumn { table, column, .. } => format!("ALTER TABLE {} DROP COLUMN{ie} {}{cascade}", n(table), quote_ident(column)),
        Change::AlterColumnType { table, column, type_name, using, collation, .. } => {
            let collate = collation.as_ref().map(|c| format!(" COLLATE {c}")).unwrap_or_default();
            let using = using.as_ref().map(|u| format!(" USING {u}")).unwrap_or_default();
            format!("ALTER TABLE {} ALTER COLUMN {} TYPE {type_name}{collate}{using}", n(table), quote_ident(column))
        }
        Change::SetNotNull { table, column, .. } => format!("ALTER TABLE {} ALTER COLUMN {} SET NOT NULL", n(table), quote_ident(column)),
        Change::DropNotNull { table, column, .. } => format!("ALTER TABLE {} ALTER COLUMN {} DROP NOT NULL", n(table), quote_ident(column)),
        Change::SetDefault { table, column, default, .. } => {
            format!("ALTER TABLE {} ALTER COLUMN {} SET DEFAULT {default}", n(table), quote_ident(column))
        }
        Change::DropDefault { table, column, .. } => format!("ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT", n(table), quote_ident(column)),
        Change::SetColumnStorage { .. }
        | Change::SetColumnCompression { .. }
        | Change::SetExpression { .. }
        | Change::DropExpression { .. }
        | Change::UnsupportedGeneratedChange { .. }
        | Change::SetTablePersistence { .. }
        | Change::AlterTableOptions { .. }
        | Change::AlterReplicaIdentity { .. } => unreachable!("attribute statements are handled by attribute_statement"),
        Change::AddConstraint { table, constraint } => format!("ALTER TABLE {} ADD {}", n(table), constraint_def(constraint)),
        Change::DropConstraint { table, constraint, .. } => {
            format!("ALTER TABLE {} DROP CONSTRAINT{ie} {}{cascade}", n(table), quote_ident(&constraint.name))
        }
        Change::RenameConstraint { table, from, to } => {
            format!("ALTER TABLE {} RENAME CONSTRAINT {} TO {}", n(table), quote_ident(from), quote_ident(&to.name))
        }
        Change::RenameNotNull { table, from, to, .. } => {
            format!("ALTER TABLE {} RENAME CONSTRAINT {} TO {}", n(table), quote_ident(from), quote_ident(to))
        }
        Change::AlterConstraint { table, to } => {
            let timing = match (to.deferrable, to.deferred) {
                (false, _) => "NOT DEFERRABLE",
                (true, false) => "DEFERRABLE INITIALLY IMMEDIATE",
                (true, true) => "DEFERRABLE INITIALLY DEFERRED",
            };
            format!("ALTER TABLE {} ALTER CONSTRAINT {} {timing}", n(table), quote_ident(&to.name))
        }
        // Postgres prints a partitioned table's index `ON ONLY`, which would build it without its
        // partitions' indexes (and leave it invalid): the plan builds it on all of them.
        Change::CreateIndex { index, .. } if index.on_partitioned_table => {
            create_index_if_not_exists(&index.definition.replacen(" ON ONLY ", " ON ", 1), opts)
        }
        Change::CreateIndex { index, .. } => create_index_if_not_exists(&index.definition, opts),
        Change::DropIndex { table, index } => drop("INDEX", n(&QualName::new(table.schema.clone(), index.name.clone()))),
        Change::SetComment { target, comment } => {
            let object = match target {
                CommentTarget::Schema(s) => format!("SCHEMA {}", quote_ident(s)),
                CommentTarget::Table(t) => format!("TABLE {}", n(t)),
                CommentTarget::Column { table: t, column: c } => format!("COLUMN {}.{}", n(t), quote_ident(c)),
                CommentTarget::Type(t) => format!("TYPE {}", n(t)),
                CommentTarget::Sequence(s) => format!("SEQUENCE {}", n(s)),
                CommentTarget::Constraint { table: t, name: c } => format!("CONSTRAINT {} ON {}", quote_ident(c), n(t)),
                CommentTarget::Index { table: t, name: i } => format!("INDEX {}", n(&QualName::new(t.schema.clone(), i.clone()))),
                CommentTarget::DomainConstraint { domain: d, name: c } => format!("CONSTRAINT {} ON DOMAIN {}", quote_ident(c), n(d)),
                CommentTarget::Attribute { composite: t, attribute: a } => format!("COLUMN {}.{}", n(t), quote_ident(a)),
                CommentTarget::View(v) => format!("VIEW {}", n(v)),
                CommentTarget::MaterializedView(m) => format!("MATERIALIZED VIEW {}", n(m)),
                CommentTarget::Function(f) => format!("FUNCTION {}", routine_signature(f, opts)),
                CommentTarget::Procedure(p) => format!("PROCEDURE {}", routine_signature(p, opts)),
            };
            format!("COMMENT ON {object} IS {}", comment.as_deref().map_or("NULL".to_owned(), quote_literal))
        }
    }
}

/// A value the server printed, as a literal it converts back to the column's type.
fn value(v: &Option<String>) -> String {
    v.as_ref().map_or_else(|| "NULL".to_owned(), |v| quote_literal(v))
}

/// The condition that finds the row with these values.
fn row_condition<'a>(key: impl Iterator<Item = (&'a String, &'a Option<String>)>) -> String {
    let is = |(c, v): (&String, &Option<String>)| match v {
        Some(v) => format!("{} = {}", quote_ident(c), quote_literal(v)),
        None => format!("{} IS NULL", quote_ident(c)),
    };
    key.map(is).collect::<Vec<_>>().join(" AND ")
}

/// The condition that finds the rows with any of `keys` in `columns`.
fn rows_condition(columns: &[String], keys: &[Vec<Option<String>>]) -> String {
    if let [column] = columns
        && keys.len() > 1
        && keys.iter().flatten().all(Option::is_some)
    {
        return format!("{} IN ({})", quote_ident(column), keys.iter().flatten().map(value).collect::<Vec<_>>().join(", "));
    }
    let rows: Vec<String> = keys.iter().map(|k| row_condition(columns.iter().zip(k))).collect();
    match rows.as_slice() {
        [one] => one.clone(),
        many => many.iter().map(|r| format!("({r})")).collect::<Vec<_>>().join(" OR "),
    }
}

/// `CONSTRAINT <name> <check>`, with `NOT VALID` when the constraint is not validated, as written
/// in `CREATE DOMAIN` (which only carries validated ones) and `ADD`. Postgres prints `NOT VALID` in
/// the definition; it is written from the flag either way (the body has it stripped).
fn domain_constraint_def(c: &DomainConstraint) -> String {
    let not_valid = if c.validated { "" } else { " NOT VALID" };
    format!("CONSTRAINT {} {}{not_valid}", quote_ident(&c.name), c.body())
}

/// `CONSTRAINT <name> <definition>`, as written in `CREATE TABLE` and `ADD`.
fn constraint_def(c: &Constraint) -> String {
    format!("CONSTRAINT {} {}", quote_ident(&c.name), c.definition)
}

/// A column as `CREATE TABLE` and `ADD COLUMN` write it, its `NOT NULL` constraint named when the server
/// would give another name (Postgres before 18 accepts one and ignores it).
fn column_def(c: &Column) -> String {
    let mut s = format!("{} {}", quote_ident(&c.name), c.type_name);
    if let Some(collation) = &c.collation {
        s.push_str(&format!(" COLLATE {collation}"));
    }
    s + &column_options(c)
}

/// What [`column_def`] writes after the column's type.
fn column_options(c: &Column) -> String {
    let mut s = String::new();
    if let Some(generated) = &c.generated {
        s.push(' ');
        s.push_str(&generated_clause(generated));
    }
    if let Some(identity) = &c.identity {
        s.push(' ');
        s.push_str(&identity_clause(&c.type_name, identity));
    }
    if let Some(d) = &c.default {
        s.push_str(" DEFAULT ");
        s.push_str(d);
    }
    if c.not_null {
        s.push_str(&not_null_clause(c));
    }
    s
}

fn not_null_clause(c: &Column) -> String {
    let name = c.not_null_name.as_ref().map(|name| format!(" CONSTRAINT {}", quote_ident(name)));
    format!("{} NOT NULL", name.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pgmig_diff::{EnumColumnUse, EnumConstraintUse};
    use pgmig_model::{Enum, Sequence, StorageMode, Table};

    /// The JSON of a plan is part of pgmig's interface: a change here must be deliberate.
    #[test]
    fn plan_json_is_pinned_and_round_trips() {
        let plan = Plan {
            statements: vec!["ALTER TYPE e ADD VALUE 'b'".into(), "CREATE TABLE t (c e)".into()],
            commit_after: Some(0),
            ..Plan::default()
        };
        let json = serde_json::to_string(&plan).expect("serialize");
        assert_eq!(json, r#"{"statements":["ALTER TYPE e ADD VALUE 'b'","CREATE TABLE t (c e)"],"commit_after":0}"#);
        assert_eq!(serde_json::from_str::<Plan>(&json).expect("deserialize"), plan);
        let empty = Plan::default();
        assert_eq!(serde_json::to_string(&empty).expect("serialize"), r#"{"statements":[],"commit_after":null}"#);
        assert_eq!(serde_json::from_str::<Plan>(r#"{"statements":[],"commit_after":null}"#).expect("deserialize"), empty);
    }

    fn col(name: &str, type_ref: Option<QualName>) -> Column {
        let type_name = type_ref.as_ref().map_or("integer".to_owned(), |t| t.name.clone());
        Column {
            name: name.into(),
            type_name,
            type_ref,
            not_null: false,
            not_null_name: None,
            default: None,
            comment: None,
            default_sequences: Vec::new(),
            default_functions: Vec::new(),
            identity: None,

            collation: None,
            compression: None,
            generated: None,

            storage: None,
        }
    }

    fn table(schema: &str, name: &str, columns: Vec<Column>) -> Table {
        Table {
            name: QualName::new(schema, name),
            columns,
            comment: None,
            constraints: vec![],
            indexes: vec![],
            partition_key: None,
            partition_of: None,
            inherited: Default::default(),

            reloptions: Vec::new(),
            replica_identity: Default::default(),
            unlogged: false,
            kept_not_null: Default::default(),
            children: Default::default(),
        }
    }

    fn row_type(schema: &str, name: &str) -> Option<QualName> {
        Some(QualName::new(schema, name))
    }

    #[test]
    fn extensions_are_created_before_their_users_and_dropped_after() {
        let ext = |schema: &str, version: &str| Extension { name: "citext".into(), schema: schema.into(), version: version.into() };
        let users = table("public", "users", vec![col("email", row_type("public", "citext"))]);
        let changes = vec![
            Change::CreateTable(users.clone()),
            Change::CreateExtension(ext("public", "1.8")),
            Change::CreateSchema("ext".into()),
            Change::CreateExtension(Extension { name: "pgcrypto".into(), schema: "pg_catalog".into(), version: "1.4".into() }),
        ];
        let p = plan(&changes).expect("plan");
        // Neither backend-default recording names a schema (see `CreateExtension`); only an
        // explicit non-default schema does.
        assert_eq!(
            p.statements,
            vec![
                "CREATE SCHEMA ext",
                "CREATE EXTENSION citext",
                "CREATE EXTENSION pgcrypto",
                "CREATE TABLE public.users (\n    email citext\n)",
            ]
        );
        let p = plan(&[Change::CreateExtension(ext("ext", "1.8"))]).expect("plan");
        assert_eq!(p.statements, vec!["CREATE EXTENSION citext WITH SCHEMA ext"]);
        // A schema drift is `SET SCHEMA`; the version beside it is never planned.
        let p = plan(&[Change::AlterExtension { from: ext("public", "1.8"), to: ext("ext", "1.9") }]).expect("plan");
        assert_eq!(p.statements, vec!["ALTER EXTENSION citext SET SCHEMA ext"]);
        let p = plan(&[Change::AlterExtension { from: ext("public", "1.8"), to: ext("public", "1.9") }]).expect("plan");
        assert!(p.is_empty(), "a version-only alter plans nothing: {:?}", p.statements);
        // Between the two backend-default namespaces there is likewise nothing to plan.
        let p = plan(&[Change::AlterExtension { from: ext("public", "1.8"), to: ext("pg_catalog", "1.8") }]).expect("plan");
        assert!(p.is_empty(), "a public-to-pg_catalog alter plans nothing: {:?}", p.statements);
        // Dropping runs after the column that used the type, before its schema.
        let drop_column = Change::DropColumn {
            table: QualName::new("public", "users"),
            column: "email".into(),
            type_ref: row_type("public", "citext"),
            sequences: vec![],
            owned_sequences: vec![],
            functions: vec![],
            partitions: vec![],
            not_null_names: vec![],
        };
        let p = plan(&[Change::DropExtension(ext("public", "1.8")), Change::DropSchema("public".into()), drop_column]).expect("plan");
        assert_eq!(p.statements, vec!["ALTER TABLE public.users DROP COLUMN email", "DROP EXTENSION citext", "DROP SCHEMA public"]);
        // The policies write IF EXISTS / CASCADE where Postgres has them.
        let opts = PlanOptions { if_exists: true, cascade: true, ..PlanOptions::default() };
        let p = plan_with(&[Change::DropExtension(ext("public", "1.8"))], &opts).expect("plan");
        assert_eq!(p.statements, vec!["DROP EXTENSION IF EXISTS citext CASCADE"]);
    }

    fn drop_table(table: Table) -> Change {
        Change::DropTable { table, owned_sequences: vec![], ancestors: vec![] }
    }

    fn sql(changes: &[Change]) -> Vec<String> {
        plan(changes).expect("plan").statements
    }

    #[test]
    fn schema_is_created_before_its_table_and_dropped_after() {
        let t = table("app", "t", vec![col("id", None)]);
        let created = sql(&[Change::CreateTable(t.clone()), Change::CreateSchema("app".into())]);
        assert_eq!(created, ["CREATE SCHEMA app", "CREATE TABLE app.t (\n    id integer\n)"]);
        let dropped = sql(&[Change::DropSchema("app".into()), drop_table(t)]);
        assert_eq!(dropped, ["DROP TABLE app.t", "DROP SCHEMA app"]);
    }

    #[test]
    fn a_table_using_another_tables_row_type_is_created_after_it_and_dropped_before_it() {
        // Name order (and the order the diff emits) is the wrong one in both directions.
        let path = table("public", "apath", vec![col("start", row_type("public", "zpoint"))]);
        let point = table("public", "zpoint", vec![col("x", None)]);
        let created = sql(&[Change::CreateTable(path.clone()), Change::CreateTable(point.clone())]);
        assert_eq!(created, ["CREATE TABLE public.zpoint (\n    x integer\n)", "CREATE TABLE public.apath (\n    start zpoint\n)"]);

        let point = table("public", "apoint", vec![col("x", None)]);
        let path = table("public", "zpath", vec![col("start", row_type("public", "apoint"))]);
        let dropped = sql(&[drop_table(point), drop_table(path)]);
        assert_eq!(dropped, ["DROP TABLE public.zpath", "DROP TABLE public.apoint"]);
    }

    #[test]
    fn column_changes_wait_for_the_types_they_use() {
        let t = QualName::new("public", "t");
        let new = table("public", "znew", vec![col("x", None)]);
        let old = table("public", "aold", vec![col("x", None)]);
        let changes = [
            drop_table(old),
            Change::DropColumn {
                table: t.clone(),
                column: "gone".into(),
                type_ref: row_type("public", "aold"),
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
            Change::AlterColumnType {
                table: t.clone(),
                column: "c".into(),
                type_name: "znew".into(),
                type_ref: row_type("public", "znew"),
                old_type_ref: row_type("public", "aold"),
                using: None,

                collation: None,
                partitions: vec![],
                no_cast_from: None,
            },
            Change::AddColumn { table: t, column: col("added", row_type("public", "znew")) },
            Change::CreateTable(new),
        ];
        assert_eq!(
            sql(&changes),
            [
                "CREATE TABLE public.znew (\n    x integer\n)",
                "ALTER TABLE public.t ADD COLUMN added znew",
                "ALTER TABLE public.t ALTER COLUMN c TYPE znew",
                "ALTER TABLE public.t DROP COLUMN gone",
                "DROP TABLE public.aold",
            ]
        );
    }

    #[test]
    fn a_type_change_with_using_runs_between_dropping_and_setting_the_default() {
        let t = QualName::new("public", "t");
        let changes = [
            Change::SetDefault {
                table: t.clone(),
                column: "n".into(),
                default: "1".into(),
                sequences: vec![],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
            Change::AlterColumnType {
                table: t.clone(),
                column: "n".into(),
                type_name: "integer".into(),
                type_ref: None,
                old_type_ref: None,
                using: Some("n::integer".into()),

                collation: None,
                partitions: vec![],
                no_cast_from: None,
            },
            Change::DropDefault { table: t, column: "n".into(), sequences: vec![], functions: vec![], ancestors: vec![] },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t ALTER COLUMN n DROP DEFAULT",
                "ALTER TABLE public.t ALTER COLUMN n TYPE integer USING n::integer",
                "ALTER TABLE public.t ALTER COLUMN n SET DEFAULT 1",
            ]
        );
    }

    #[test]
    fn unrelated_statements_keep_phase_then_diff_order() {
        let t = QualName::new("public", "t");
        let changes = [
            Change::DropSchema("old".into()),
            Change::SetNotNull { table: t.clone(), column: "a".into(), ancestors: vec![] },
            Change::CreateTable(table("public", "b", vec![])),
            Change::DropDefault { table: t.clone(), column: "a".into(), sequences: vec![], functions: vec![], ancestors: vec![] },
            Change::CreateTable(table("public", "a", vec![])),
            Change::CreateSchema("new".into()),
        ];
        let expected = [
            "CREATE SCHEMA new",
            "CREATE TABLE public.b ()",
            "CREATE TABLE public.a ()",
            "ALTER TABLE public.t ALTER COLUMN a DROP DEFAULT",
            "ALTER TABLE public.t ALTER COLUMN a SET NOT NULL",
            "DROP SCHEMA old",
        ];
        assert_eq!(sql(&changes), expected);
        assert_eq!(sql(&changes), expected, "planning twice gives the same order");
    }

    #[test]
    fn a_cycle_is_reported_with_its_statements() {
        let a = table("public", "a", vec![col("b", row_type("public", "b"))]);
        let b = table("public", "b", vec![col("a", row_type("public", "a"))]);
        let err = plan(&[Change::CreateTable(a), Change::CreateTable(b)]).expect_err("cycle");
        let Error::Cycle(statements) = &err else { panic!("expected a cycle: {err}") };
        assert_eq!(statements.len(), 2);
        assert!(err.to_string().starts_with("the changes depend on each other in a cycle: CREATE TABLE"), "{err}");
    }

    #[test]
    fn comments_follow_the_objects_they_describe_and_are_quoted() {
        let t = QualName::new("app", "t");
        let mut created = table("app", "t", vec![col("id", None)]);
        created.comment = Some("it's".into());
        let changes = [
            Change::SetComment { target: CommentTarget::Column { table: t.clone(), column: "id".into() }, comment: Some("a\\b\nc".into()) },
            Change::SetComment { target: CommentTarget::Table(t.clone()), comment: Some("it's".into()) },
            Change::SetComment { target: CommentTarget::Schema("app".into()), comment: None },
            Change::CreateTable(created),
            Change::CreateSchema("app".into()),
        ];
        assert_eq!(
            sql(&changes),
            [
                "CREATE SCHEMA app",
                "CREATE TABLE app.t (\n    id integer\n)",
                "COMMENT ON COLUMN app.t.id IS E'a\\\\b\nc'",
                "COMMENT ON TABLE app.t IS 'it''s'",
                "COMMENT ON SCHEMA app IS NULL",
            ]
        );
    }

    fn mood(labels: &[&str]) -> Enum {
        Enum { name: QualName::new("app", "mood"), labels: labels.iter().map(|l| l.to_string()).collect(), comment: None }
    }

    fn add(value: &str, position: EnumPosition) -> Change {
        Change::AddEnumValue { name: QualName::new("app", "mood"), value: value.into(), position }
    }

    #[test]
    fn an_enum_is_created_before_its_columns_and_dropped_after_them() {
        let m = row_type("app", "mood");
        let t = QualName::new("public", "t");
        let users = table("public", "users", vec![col("m", m.clone())]);
        let created = sql(&[
            Change::AddColumn { table: t.clone(), column: col("m", m.clone()) },
            Change::CreateTable(users.clone()),
            Change::SetComment { target: CommentTarget::Type(QualName::new("app", "mood")), comment: Some("it's".into()) },
            Change::CreateEnum(mood(&["a", "it's"])),
            Change::CreateSchema("app".into()),
        ]);
        assert_eq!(
            created,
            [
                "CREATE SCHEMA app",
                "CREATE TYPE app.mood AS ENUM ('a', 'it''s')",
                "CREATE TABLE public.users (\n    m mood\n)",
                "ALTER TABLE public.t ADD COLUMN m mood",
                "COMMENT ON TYPE app.mood IS 'it''s'",
            ]
        );
        let dropped = sql(&[
            Change::DropSchema("app".into()),
            Change::DropEnum(mood(&["a"])),
            drop_table(users),
            Change::DropColumn {
                table: t,
                column: "m".into(),
                type_ref: m,
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
        ]);
        assert_eq!(dropped, ["ALTER TABLE public.t DROP COLUMN m", "DROP TABLE public.users", "DROP TYPE app.mood", "DROP SCHEMA app"]);
    }

    #[test]
    fn added_values_come_first_in_diff_order_and_are_committed_before_the_rest() {
        let t = QualName::new("public", "t");
        let changes = [
            Change::SetDefault {
                table: t.clone(),
                column: "m".into(),
                default: "'b'::app.mood".into(),
                sequences: vec![],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
            add("a", EnumPosition::Before("c".into())),
            Change::CreateSchema("other".into()),
            add("b", EnumPosition::After("a".into())),
            add("z", EnumPosition::End),
        ];
        let p = plan(&changes).expect("plan");
        assert_eq!(
            p.statements,
            [
                "ALTER TYPE app.mood ADD VALUE 'a' BEFORE 'c'",
                "ALTER TYPE app.mood ADD VALUE 'b' AFTER 'a'",
                "ALTER TYPE app.mood ADD VALUE 'z'",
                "CREATE SCHEMA other",
                "ALTER TABLE public.t ALTER COLUMN m SET DEFAULT 'b'::app.mood",
            ]
        );
        assert_eq!(p.commit_after, Some(2));
        let units = p.units();
        assert_eq!(units.len(), 2);
        assert!(p.unit_sql(&units[1]).starts_with("CREATE SCHEMA other;\n"), "{units:?}");
        assert_eq!(p.to_sql(), units.iter().map(|u| p.unit_sql(u)).collect::<Vec<_>>().join(COMMIT_MARKER));

        let only_adds = plan(&changes[1..2]).expect("plan");
        assert_eq!(only_adds.commit_after, None);
        assert_eq!(only_adds.to_sql(), "ALTER TYPE app.mood ADD VALUE 'a' BEFORE 'c';\n");
    }

    fn renames() -> Vec<Change> {
        let t = QualName::new("public", "accounts");
        vec![
            Change::RenameIndex { table: t.clone(), from: "i".into(), to: "j".into() },
            Change::RenameColumn { table: t.clone(), from: "name".into(), to: "Full Name".into() },
            Change::RenameTable { from: QualName::new("public", "users"), to: "accounts".into() },
            Change::RenameEnum { from: QualName::new("app", "mood"), to: "feeling".into() },
            Change::RenameDomain { from: QualName::new("public", "d"), to: "e".into() },
            Change::RenameCompositeType { from: QualName::new("public", "p"), to: "q".into() },
            Change::RenameSequence { from: QualName::new("public", "s"), to: "r".into(), follows: None },
        ]
    }

    #[test]
    fn renames_run_first_types_and_tables_then_columns_then_indexes() {
        let mut changes = vec![Change::CreateSchema("other".into())];
        changes.extend(renames());
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.users RENAME TO accounts",
                "ALTER TYPE app.mood RENAME TO feeling",
                "ALTER DOMAIN public.d RENAME TO e",
                "ALTER TYPE public.p RENAME TO q",
                "ALTER SEQUENCE public.s RENAME TO r",
                "ALTER TABLE public.accounts RENAME COLUMN name TO \"Full Name\"",
                "ALTER INDEX public.i RENAME TO j",
                "CREATE SCHEMA other",
            ]
        );
        let opts = PlanOptions { unqualified_schema: Some("public".into()), ..PlanOptions::default() };
        let p = plan_with(&renames(), &opts).expect("plan");
        assert!(p.statements.contains(&"ALTER TABLE users RENAME TO accounts".to_owned()), "{:?}", p.statements);
        assert!(p.statements.contains(&"ALTER INDEX i RENAME TO j".to_owned()), "{:?}", p.statements);
    }

    #[test]
    fn renames_come_before_added_enum_values_and_are_not_a_commit_point() {
        let t = QualName::new("public", "t");
        let rename = Change::RenameEnum { from: QualName::new("app", "old_mood"), to: "mood".into() };
        let changes = [
            add("a", EnumPosition::End),
            rename.clone(),
            Change::SetDefault {
                table: t,
                column: "m".into(),
                default: "'a'::app.mood".into(),
                sequences: vec![],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
        ];
        let p = plan(&changes).expect("plan");
        assert_eq!(
            p.statements,
            [
                "ALTER TYPE app.old_mood RENAME TO mood",
                "ALTER TYPE app.mood ADD VALUE 'a'",
                "ALTER TABLE public.t ALTER COLUMN m SET DEFAULT 'a'::app.mood",
            ]
        );
        // The rename needs no commit before the rest; the new value does.
        assert_eq!(p.commit_after, Some(1));
        let only = plan(&[rename.clone(), Change::CreateSchema("x".into())]).expect("plan");
        assert_eq!(only.commit_after, None);
        assert_eq!(plan(&[rename]).expect("plan").commit_after, None);
    }

    #[test]
    fn a_renamed_value_runs_before_defaults_that_use_it() {
        let t = QualName::new("public", "t");
        let changes = [
            Change::SetDefault {
                table: t,
                column: "m".into(),
                default: "'new'::app.mood".into(),
                sequences: vec![],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
            Change::RenameEnumValue { name: QualName::new("app", "mood"), from: "it's".into(), to: "new".into() },
        ];
        let p = plan(&changes).expect("plan");
        assert_eq!(
            p.statements,
            [
                "-- renames a value: rows holding 'it''s' will hold 'new'\nALTER TYPE app.mood RENAME VALUE 'it''s' TO 'new'",
                "ALTER TABLE public.t ALTER COLUMN m SET DEFAULT 'new'::app.mood"
            ]
        );
        assert_eq!(p.commit_after, None);
    }

    #[test]
    fn removing_a_value_behind_a_domain_is_an_unsupported_change_error() {
        let changes = [
            Change::CreateSchema("app".into()),
            Change::UnsupportedEnumChange {
                name: QualName::new("app", "mood"),
                from: vec!["a".into(), "b".into()],
                to: vec!["b".into()],
                detail: "domain app.d is over it".into(),
            },
        ];
        let err = plan(&changes).expect_err("unsupported");
        assert_eq!(err.to_string(), "unsupported changes: enum app.mood: values ('a', 'b') cannot become ('b'): domain app.d is over it");
    }

    #[test]
    fn a_removed_value_recreates_the_type_and_converts_its_columns() {
        let mood = QualName::new("app", "mood");
        let people = QualName::new("app", "people");
        let check = Constraint {
            name: "people_mood_check".into(),
            kind: ConstraintKind::Check,
            definition: "CHECK ((mood <> 'sad'::app.mood))".into(),
            columns: vec!["mood".into()],
            references: None,
            deferrable: false,
            deferred: false,
            validated: true,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let changes = vec![
            Change::RecreateEnum {
                name: mood.clone(),
                from: vec!["sad".into(), "ok".into(), "happy".into()],
                to: vec!["sad".into(), "happy".into()],
                columns: vec![
                    EnumColumnUse {
                        table: people.clone(),
                        column: "mood".into(),
                        array: false,
                        // The default changes (see the SetDefault below), so it is not restored.
                        default: Some("'sad'::app.mood".into()),
                        preserve_default: false,
                    },
                    EnumColumnUse { table: people.clone(), column: "moods".into(), array: true, default: None, preserve_default: true },
                ],
                constraints: vec![EnumConstraintUse { table: people.clone(), constraint: check }],
                indexes: vec![],
                comment: Some("how it feels".into()),
            },
            // The column's new default is ordered after the conversion.
            Change::SetDefault {
                table: people.clone(),
                column: "mood".into(),
                default: "'happy'::app.mood".into(),
                sequences: vec![],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
        ];
        let p = plan(&changes).expect("plan");
        assert_eq!(
            p.statements,
            [
                "DO $$ BEGIN IF EXISTS (SELECT 1 FROM app.people WHERE mood::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum app.mood value ok is still used by app.people.mood'; END IF; END $$",
                "DO $$ BEGIN IF EXISTS (SELECT 1 FROM app.people, unnest(moods) AS pgmig_value WHERE pgmig_value::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum app.mood value ok is still used by app.people.moods'; END IF; END $$",
                "CREATE TYPE app.mood_pgmig_new AS ENUM ('sad', 'happy')",
                "ALTER TABLE app.people DROP CONSTRAINT people_mood_check",
                "ALTER TABLE app.people ALTER COLUMN mood DROP DEFAULT",
                "ALTER TABLE app.people ALTER COLUMN mood TYPE app.mood_pgmig_new USING mood::text::app.mood_pgmig_new",
                "ALTER TABLE app.people ALTER COLUMN moods TYPE app.mood_pgmig_new[] USING moods::text[]::app.mood_pgmig_new[]",
                "DROP TYPE app.mood",
                "ALTER TYPE app.mood_pgmig_new RENAME TO mood",
                "COMMENT ON TYPE app.mood IS 'how it feels'",
                "ALTER TABLE app.people ADD CONSTRAINT people_mood_check CHECK ((mood <> 'sad'::app.mood))",
                "ALTER TABLE app.people ALTER COLUMN mood SET DEFAULT 'happy'::app.mood",
            ]
        );
        assert_eq!(p.commit_after, None);
    }

    #[test]
    fn a_cast_index_is_created_after_the_recreation_it_casts_to() {
        // The recreation is held behind the phase-11 column drop that releases the old type;
        // without an edge, the phase-10 index create would run first, bind the old type, and
        // pin it against the recreation's DROP TYPE.
        let mood = QualName::new("app", "mood");
        let t = QualName::new("public", "t");
        let changes = vec![
            Change::CreateIndex {
                table: t.clone(),
                index: index("t", "t_cast_idx", "((m::app.mood))", &["m"]),
                partitions: Vec::new(),
                ancestors: Vec::new(),
            },
            Change::RecreateEnum {
                name: mood.clone(),
                from: vec!["sad".into(), "ok".into(), "happy".into()],
                to: vec!["sad".into(), "happy".into()],
                columns: vec![EnumColumnUse { table: t.clone(), column: "m".into(), array: false, default: None, preserve_default: true }],
                constraints: vec![],
                indexes: vec![],
                comment: None,
            },
            Change::DropColumn {
                table: t.clone(),
                column: "other".into(),
                type_ref: Some(mood),
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
        ];
        let statements = plan(&changes).expect("plan").statements;
        let at = |statement: &str| statements.iter().position(|s| s == statement).expect(statement);
        let recreated = at("ALTER TYPE app.mood_pgmig_new RENAME TO mood");
        assert!(at("ALTER TABLE public.t DROP COLUMN other") < recreated, "{statements:?}");
        assert!(recreated < at("CREATE INDEX t_cast_idx ON public.t USING btree ((m::app.mood))"), "{statements:?}");
    }

    #[test]
    fn a_recreated_enums_unchanged_default_is_set_again_after_the_rename() {
        let mood = QualName::new("app", "mood");
        let people = QualName::new("app", "people");
        let changes = [Change::RecreateEnum {
            name: mood,
            from: vec!["sad".into(), "happy".into()],
            to: vec!["happy".into(), "sad".into()],
            columns: vec![EnumColumnUse {
                table: people,
                column: "mood".into(),
                array: false,
                default: Some("'sad'::app.mood".into()),
                preserve_default: true,
            }],
            constraints: vec![],
            indexes: vec![],
            comment: None,
        }];
        // A reorder alone needs no pre-check: no value is removed.
        assert_eq!(
            sql(&changes),
            [
                "CREATE TYPE app.mood_pgmig_new AS ENUM ('happy', 'sad')",
                "ALTER TABLE app.people ALTER COLUMN mood DROP DEFAULT",
                "ALTER TABLE app.people ALTER COLUMN mood TYPE app.mood_pgmig_new USING mood::text::app.mood_pgmig_new",
                "DROP TYPE app.mood",
                "ALTER TYPE app.mood_pgmig_new RENAME TO mood",
                "ALTER TABLE app.people ALTER COLUMN mood SET DEFAULT 'sad'::app.mood",
            ]
        );
    }

    fn opts(data_type: &str, increment: i64) -> SequenceOptions {
        SequenceOptions::defaults(data_type, increment).expect("integer type")
    }

    fn sequence(name: &str, data_type: &str, options: SequenceOptions) -> Sequence {
        Sequence { name: QualName::new("public", name), data_type: data_type.into(), options, owned_by: None, comment: None }
    }

    #[test]
    fn create_sequence_prints_only_options_that_differ_from_the_defaults() {
        let create = |data_type: &str, options| sql(&[Change::CreateSequence(sequence("s", data_type, options))]);
        assert_eq!(create("bigint", opts("bigint", 1)), ["CREATE SEQUENCE public.s"]);
        assert_eq!(create("integer", opts("integer", -1)), ["CREATE SEQUENCE public.s AS integer INCREMENT BY -1"]);
        let custom = SequenceOptions { start: 5, increment: 2, min: 3, max: 100, cache: 4, cycle: true };
        assert_eq!(
            create("smallint", custom),
            ["CREATE SEQUENCE public.s AS smallint INCREMENT BY 2 MINVALUE 3 MAXVALUE 100 START WITH 5 CACHE 4 CYCLE"]
        );
        // The start follows the minimum given.
        assert_eq!(create("bigint", SequenceOptions { start: 3, min: 3, ..opts("bigint", 1) }), ["CREATE SEQUENCE public.s MINVALUE 3"]);
    }

    #[test]
    fn alter_sequence_prints_changed_options_and_both_bounds_on_a_new_type() {
        let from = sequence("s", "smallint", opts("smallint", 1));
        let to = sequence("s", "smallint", SequenceOptions { cache: 10, cycle: true, ..opts("smallint", 1) });
        assert_eq!(sql(&[Change::AlterSequence { from: from.clone(), to }]), ["ALTER SEQUENCE public.s CACHE 10 CYCLE"]);
        let to = sequence("s", "integer", opts("integer", 1));
        assert_eq!(
            sql(&[Change::AlterSequence { from: from.clone(), to }]),
            ["ALTER SEQUENCE public.s AS integer MINVALUE 1 MAXVALUE 2147483647"]
        );
        let back = sequence("s", "smallint", SequenceOptions { cycle: false, ..opts("smallint", 1) });
        let cycling = sequence("s", "smallint", SequenceOptions { cycle: true, ..opts("smallint", 1) });
        assert_eq!(sql(&[Change::AlterSequence { from: cycling, to: back }]), ["ALTER SEQUENCE public.s NO CYCLE"]);
    }

    fn serial_column(seq: &str) -> Column {
        Column {
            default: Some(format!("nextval('{seq}'::regclass)")),
            default_sequences: vec![QualName::new("public", seq)],
            default_functions: Vec::new(),
            not_null: true,
            ..col("id", None)
        }
    }

    #[test]
    fn a_serial_table_creates_its_sequence_first_and_owns_it_last() {
        let t = QualName::new("public", "t");
        let owned = Some(OwnedBy { table: t.clone(), column: "id".into() });
        let changes = [
            Change::SetSequenceOwner { name: QualName::new("public", "t_id_seq"), owned_by: owned, old: None },
            Change::CreateTable(table("public", "t", vec![serial_column("t_id_seq")])),
            Change::CreateSequence(sequence("t_id_seq", "integer", opts("integer", 1))),
        ];
        assert_eq!(
            sql(&changes),
            [
                "CREATE SEQUENCE public.t_id_seq AS integer",
                "CREATE TABLE public.t (\n    id integer DEFAULT nextval('t_id_seq'::regclass) NOT NULL\n)",
                "ALTER SEQUENCE public.t_id_seq OWNED BY public.t.id",
            ]
        );
    }

    #[test]
    fn serial_to_identity_drops_the_default_then_the_sequence_then_adds_the_identity() {
        let t = QualName::new("public", "t");
        let seq = QualName::new("public", "t_id_seq");
        let identity = Identity { generated: Generated::Always, options: opts("integer", 1), sequence: None };
        let changes = [
            Change::AddIdentity { table: t.clone(), column: "id".into(), type_name: "integer".into(), identity, continues: None },
            Change::DropSequence(sequence("t_id_seq", "integer", opts("integer", 1))),
            Change::DropDefault { table: t.clone(), column: "id".into(), sequences: vec![seq], functions: vec![], ancestors: vec![] },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t ALTER COLUMN id DROP DEFAULT",
                "DROP SEQUENCE public.t_id_seq",
                "ALTER TABLE public.t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY",
            ]
        );
    }

    /// The old sequence is renamed out of the way, so the identity's gets its usual name; two long
    /// names cut to the same 63 bytes still get names of their own.
    #[test]
    fn an_identity_goes_on_from_the_dropped_sequence() {
        let options = |start| SequenceOptions { start, ..opts("integer", 1) };
        let add = |table: &str, seq: &str| Change::AddIdentity {
            table: QualName::new("public", table),
            column: "id".into(),
            type_name: "integer".into(),
            identity: Identity { generated: Generated::Always, options: options(7), sequence: Some(QualName::new("public", seq)) },
            continues: Some(pgmig_diff::ContinuedSequence { name: QualName::new("public", seq), owned: true, same_start: false }),
        };
        let drop = |seq: &str| Change::DropSequence(sequence(seq, "integer", opts("integer", 1)));
        assert_eq!(
            sql(&[drop("t_id_seq"), add("t", "t_id_seq")]),
            [
                "ALTER SEQUENCE public.t_id_seq OWNED BY NONE",
                "ALTER SEQUENCE public.t_id_seq RENAME TO t_id_seq_pgmig_old",
                "ALTER TABLE public.t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (START WITH 7)",
                "SELECT setval(pg_get_serial_sequence('public.t', 'id'), last_value, is_called) FROM public.t_id_seq_pgmig_old WHERE last_value >= 7",
                "DROP SEQUENCE public.t_id_seq_pgmig_old",
            ]
        );
        // 62 bytes, cut inside a two-byte character.
        let long = |end: &str| format!("{}{end}", "é".repeat(30));
        let (a, b) = (long("a_"), long("b_"));
        let planned = sql(&[drop(&a), drop(&b), add("t", &a), add("u", &b)]);
        let cut = "é".repeat(26);
        for name in [format!("DROP SEQUENCE public.\"{cut}_pgmig_old\""), format!("DROP SEQUENCE public.\"{cut}_pgmig_old2\"")] {
            assert!(planned.contains(&name), "{name}: {planned:?}");
        }
    }

    #[test]
    fn identity_to_serial_drops_the_identity_before_creating_the_sequence() {
        let t = QualName::new("public", "t");
        let seq = QualName::new("public", "t_id_seq");
        let changes = [
            Change::CreateSequence(sequence("t_id_seq", "integer", opts("integer", 1))),
            Change::SetDefault {
                table: t.clone(),
                column: "id".into(),
                default: "nextval('t_id_seq'::regclass)".into(),
                sequences: vec![seq.clone()],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
            Change::SetSequenceOwner { name: seq, owned_by: Some(OwnedBy { table: t.clone(), column: "id".into() }), old: None },
            Change::DropIdentity { table: t, column: "id".into(), sequence: QualName::new("public", "t_id_seq"), continued_by: None },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t ALTER COLUMN id DROP IDENTITY",
                "CREATE SEQUENCE public.t_id_seq AS integer",
                "ALTER TABLE public.t ALTER COLUMN id SET DEFAULT nextval('t_id_seq'::regclass)",
                "ALTER SEQUENCE public.t_id_seq OWNED BY public.t.id",
            ]
        );
    }

    #[test]
    fn identity_changes_set_what_changed() {
        let t = QualName::new("public", "t");
        let always = Identity { generated: Generated::Always, options: opts("integer", 1), sequence: None };
        let by_default =
            Identity { generated: Generated::ByDefault, options: SequenceOptions { start: 7, ..opts("integer", 1) }, sequence: None };
        let alter = |from: &Identity, to: &Identity, type_changed| Change::AlterIdentity {
            table: t.clone(),
            column: "id".into(),
            type_name: "bigint".into(),
            from: from.clone(),
            to: to.clone(),
            type_changed,
        };
        assert_eq!(
            sql(&[alter(&always, &by_default, false)]),
            ["ALTER TABLE public.t ALTER COLUMN id SET GENERATED BY DEFAULT SET START WITH 7"]
        );
        let wide = Identity { options: opts("bigint", 1), ..always.clone() };
        assert_eq!(
            sql(&[alter(&always, &wide, true)]),
            ["ALTER TABLE public.t ALTER COLUMN id SET MINVALUE 1 SET MAXVALUE 9223372036854775807"]
        );
        let mut c = col("id", None);
        c.identity = Some(Identity { options: SequenceOptions { start: 10, increment: 5, ..opts("integer", 5) }, ..always });
        c.not_null = true;
        assert_eq!(
            sql(&[Change::AddColumn { table: t.clone(), column: c }]),
            ["ALTER TABLE public.t ADD COLUMN id integer GENERATED ALWAYS AS IDENTITY (INCREMENT BY 5 START WITH 10) NOT NULL"]
        );
        assert_eq!(
            sql(&[Change::DropIdentity {
                table: t,
                column: "id".into(),
                sequence: QualName::new("public", "t_id_seq"),
                continued_by: None
            }]),
            ["ALTER TABLE public.t ALTER COLUMN id DROP IDENTITY"]
        );
    }

    #[test]
    fn dropping_a_table_runs_before_dropping_a_sequence_its_defaults_use() {
        let changes = [
            Change::DropSequence(sequence("free", "bigint", opts("bigint", 1))),
            drop_table(table("public", "t", vec![serial_column("free")])),
            Change::SetComment { target: CommentTarget::Sequence(QualName::new("public", "kept")), comment: Some("c".into()) },
        ];
        assert_eq!(sql(&changes), ["DROP TABLE public.t", "DROP SEQUENCE public.free", "COMMENT ON SEQUENCE public.kept IS 'c'"]);
    }

    #[test]
    fn dropping_the_owner_of_a_shared_sequence_runs_after_what_still_uses_it() {
        // t.id is serial; z.x takes values from t's sequence too. Dropping t.id drops the
        // sequence, so z (and its default) must go first (2BP01 otherwise).
        let t = QualName::new("public", "t");
        let seq = QualName::new("public", "t_id_seq");
        let mut x = serial_column("t_id_seq");
        x.name = "x".into();
        let z = table("public", "z", vec![x]);
        let drop_id = Change::DropColumn {
            table: t.clone(),
            column: "id".into(),
            type_ref: None,
            sequences: vec![seq.clone()],
            owned_sequences: vec![seq.clone()],
            functions: vec![],
            partitions: vec![],
            not_null_names: vec![],
        };
        assert_eq!(sql(&[drop_id, drop_table(z.clone())]), ["DROP TABLE public.z", "ALTER TABLE public.t DROP COLUMN id"]);

        // Both tables dropped, the owner first in diff order.
        let owner = Change::DropTable {
            table: table("public", "t", vec![serial_column("t_id_seq")]),
            owned_sequences: vec![seq],
            ancestors: vec![],
        };
        assert_eq!(sql(&[owner, drop_table(z)]), ["DROP TABLE public.z", "DROP TABLE public.t"]);
    }

    #[test]
    fn identity_to_serial_orders_by_the_identity_sequences_real_name() {
        // Postgres truncates `<table>_<column>_seq` to 63 bytes; the catalog's name is what counts.
        let long = "a".repeat(40);
        let t = QualName::new("public", long.clone());
        let truncated = format!("{long}_{}", "b".repeat(18));
        assert_eq!(truncated.len(), 59);
        let name = QualName::new("public", truncated.clone());
        let changes = [
            Change::CreateSequence(sequence(&truncated, "integer", opts("integer", 1))),
            Change::DropIdentity { table: t.clone(), column: "b".repeat(30), sequence: name, continued_by: None },
        ];
        let planned = sql(&changes);
        assert!(planned[0].ends_with("DROP IDENTITY"), "{planned:?}");
        assert!(planned[1].starts_with("CREATE SEQUENCE"), "{planned:?}");

        // Adding an identity whose sequence takes a dropped sequence's name waits for the drop.
        let identity =
            Identity { generated: Generated::Always, options: opts("integer", 1), sequence: Some(QualName::new("public", "t_id_seq1")) };
        let changes = [
            Change::AddIdentity {
                table: QualName::new("public", "t"),
                column: "id".into(),
                type_name: "integer".into(),
                identity,
                continues: None,
            },
            Change::DropSequence(sequence("t_id_seq1", "integer", opts("integer", 1))),
        ];
        assert_eq!(sql(&changes)[0], "DROP SEQUENCE public.t_id_seq1");
    }

    fn constraint(name: &str, kind: pgmig_model::ConstraintKind, definition: &str, columns: &[&str]) -> Constraint {
        Constraint {
            name: name.into(),
            kind,
            definition: definition.into(),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: columns.iter().map(|c| c.to_string()).collect(),
            references: None,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        }
    }

    fn pkey(table: &str) -> Constraint {
        constraint(&format!("{table}_pkey"), pgmig_model::ConstraintKind::PrimaryKey, "PRIMARY KEY (id)", &["id"])
    }

    /// `<from>_<column>_fkey`: `from.<column>` references `to.id` through `to_pkey`.
    fn fkey(from: &str, column: &str, to: &str) -> Constraint {
        let mut c = constraint(
            &format!("{from}_{column}_fkey"),
            pgmig_model::ConstraintKind::ForeignKey,
            &format!("FOREIGN KEY ({column}) REFERENCES {to}(id)"),
            &[column],
        );
        c.references = Some(pgmig_model::References {
            table: QualName::new("public", to),
            columns: vec!["id".into()],
            constraint: Some(format!("{to}_pkey")),
        });
        c
    }

    fn keyed(name: &str, other: &str, constraints: Vec<Constraint>) -> Table {
        let mut t = table("public", name, vec![Column { not_null: true, ..col("id", None) }, col(other, None)]);
        t.constraints = constraints;
        t
    }

    #[test]
    fn tables_referencing_each_other_are_created_first_and_their_foreign_keys_added_after() {
        let changes = [
            Change::CreateTable(keyed("a", "b_id", vec![pkey("a")])),
            Change::CreateTable(keyed("b", "a_id", vec![pkey("b")])),
            Change::AddConstraint { table: QualName::new("public", "a"), constraint: fkey("a", "b_id", "b") },
            Change::AddConstraint { table: QualName::new("public", "b"), constraint: fkey("b", "a_id", "a") },
        ];
        assert_eq!(
            sql(&changes),
            [
                "CREATE TABLE public.a (\n    id integer NOT NULL,\n    b_id integer,\n    CONSTRAINT a_pkey PRIMARY KEY (id)\n)",
                "CREATE TABLE public.b (\n    id integer NOT NULL,\n    a_id integer,\n    CONSTRAINT b_pkey PRIMARY KEY (id)\n)",
                "ALTER TABLE public.a ADD CONSTRAINT a_b_id_fkey FOREIGN KEY (b_id) REFERENCES b(id)",
                "ALTER TABLE public.b ADD CONSTRAINT b_a_id_fkey FOREIGN KEY (a_id) REFERENCES a(id)",
            ]
        );
    }

    #[test]
    fn a_foreign_key_waits_for_the_key_it_uses_and_goes_before_it() {
        let p = QualName::new("public", "p");
        let t = QualName::new("public", "t");
        // In diff order the foreign key comes first both ways.
        let added = sql(&[
            Change::AddConstraint { table: t.clone(), constraint: fkey("t", "pid", "p") },
            Change::AddConstraint { table: p.clone(), constraint: pkey("p") },
        ]);
        assert_eq!(
            added,
            [
                "ALTER TABLE public.p ADD CONSTRAINT p_pkey PRIMARY KEY (id)",
                "ALTER TABLE public.t ADD CONSTRAINT t_pid_fkey FOREIGN KEY (pid) REFERENCES p(id)"
            ]
        );
        let dropped = sql(&[
            Change::DropConstraint { table: p.clone(), constraint: pkey("p"), ancestors: vec![] },
            Change::DropConstraint { table: t.clone(), constraint: fkey("t", "pid", "p"), ancestors: vec![] },
        ]);
        assert_eq!(dropped, ["ALTER TABLE public.t DROP CONSTRAINT t_pid_fkey", "ALTER TABLE public.p DROP CONSTRAINT p_pkey"]);
        // A dropped table goes after the foreign keys into it, whether they are dropped on their
        // own or with their table.
        let parent = keyed("p", "x", vec![pkey("p")]);
        let child = keyed("t", "pid", vec![fkey("t", "pid", "p")]);
        assert_eq!(
            sql(&[
                drop_table(parent.clone()),
                Change::DropConstraint { table: t.clone(), constraint: fkey("t", "pid", "p"), ancestors: vec![] }
            ]),
            ["ALTER TABLE public.t DROP CONSTRAINT t_pid_fkey", "DROP TABLE public.p"]
        );
        assert_eq!(sql(&[drop_table(parent), drop_table(child)]), ["DROP TABLE public.t", "DROP TABLE public.p"]);
        // A table referencing itself has no cycle.
        assert_eq!(sql(&[drop_table(keyed("p", "up", vec![pkey("p"), fkey("p", "up", "p")]))]), ["DROP TABLE public.p"]);
    }

    #[test]
    fn foreign_keys_and_the_keys_they_use_can_share_columns() {
        use pgmig_model::ConstraintKind::Unique;
        let add = |t: &str, c: &Constraint| Change::AddConstraint { table: QualName::new("public", t), constraint: c.clone() };
        let drop = |t: &str, c: &Constraint| Change::DropConstraint {
            table: QualName::new("public", t),
            constraint: c.clone(),
            ancestors: vec![],
        };
        let position = |statements: &[String], name: &str| {
            statements.iter().position(|s| s.contains(&format!(" CONSTRAINT {name}"))).unwrap_or_else(|| panic!("{name}: {statements:?}"))
        };
        // Each foreign key with the key it uses.
        let own = [("t", fkey("t", "id", "t")), ("t", pkey("t"))];
        // Over a third constraint, which shares a column with each of the two.
        let both = constraint("t_both_key", Unique, "UNIQUE (up, id)", &["up", "id"]);
        let third = [("t", fkey("t", "up", "t")), ("t", both), ("t", pkey("t"))];
        // Over two tables whose keys reference each other.
        let mutual = [("a", fkey("a", "id", "b")), ("a", pkey("a")), ("b", fkey("b", "id", "a")), ("b", pkey("b"))];
        for constraints in [&own[..], &third, &mutual] {
            let mut reversed = constraints.to_vec();
            reversed.reverse();
            for order in [constraints.to_vec(), reversed] {
                let added = sql(&order.iter().map(|(t, c)| add(t, c)).collect::<Vec<_>>());
                let dropped = sql(&order.iter().map(|(t, c)| drop(t, c)).collect::<Vec<_>>());
                for (_, fk) in &order {
                    let Some(key) = fk.references.as_ref().and_then(|r| r.constraint.as_deref()) else { continue };
                    assert!(position(&added, key) < position(&added, &fk.name), "{added:?}");
                    assert!(position(&dropped, &fk.name) < position(&dropped, key), "{dropped:?}");
                }
            }
        }
    }

    #[test]
    fn a_key_is_dropped_before_its_column_changes_and_added_after() {
        let t = QualName::new("public", "t");
        let changes = [
            Change::DropNotNull { table: t.clone(), column: "id".into(), ancestors: vec![] },
            Change::AddConstraint { table: t.clone(), constraint: pkey("t") },
            Change::AlterColumnType {
                table: t.clone(),
                column: "id".into(),
                type_name: "bigint".into(),
                type_ref: None,
                old_type_ref: None,
                using: None,

                collation: None,
                partitions: vec![],
                no_cast_from: None,
            },
            Change::DropConstraint { table: t.clone(), constraint: pkey("t"), ancestors: vec![] },
            Change::AddColumn { table: t.clone(), column: col("x", None) },
            Change::AddConstraint {
                table: t.clone(),
                constraint: constraint("x_pos", pgmig_model::ConstraintKind::Check, "CHECK ((x > 0))", &["x"]),
            },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t ADD COLUMN x integer",
                "ALTER TABLE public.t DROP CONSTRAINT t_pkey",
                "ALTER TABLE public.t ALTER COLUMN id TYPE bigint",
                "ALTER TABLE public.t ALTER COLUMN id DROP NOT NULL",
                "ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY (id)",
                "ALTER TABLE public.t ADD CONSTRAINT x_pos CHECK ((x > 0))",
            ]
        );
    }

    #[test]
    fn a_foreign_key_is_dropped_before_the_referenced_column_changes_type_and_added_after() {
        let (p, t) = (QualName::new("public", "p"), QualName::new("public", "t"));
        let alter = |table: &QualName, column: &str| Change::AlterColumnType {
            table: table.clone(),
            column: column.into(),
            type_name: "text".into(),
            type_ref: None,
            old_type_ref: None,
            using: None,

            collation: None,
            partitions: vec![],
            no_cast_from: None,
        };
        let changes = [
            alter(&p, "id"),
            alter(&t, "pid"),
            Change::DropConstraint { table: t.clone(), constraint: fkey("t", "pid", "p"), ancestors: vec![] },
            Change::AddConstraint { table: t.clone(), constraint: fkey("t", "pid", "p") },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t DROP CONSTRAINT t_pid_fkey",
                "ALTER TABLE public.p ALTER COLUMN id TYPE text",
                "ALTER TABLE public.t ALTER COLUMN pid TYPE text",
                "ALTER TABLE public.t ADD CONSTRAINT t_pid_fkey FOREIGN KEY (pid) REFERENCES p(id)",
            ]
        );
    }

    #[test]
    fn names_in_the_unqualified_schema_print_without_it() {
        let scoped = PlanOptions { unqualified_schema: Some("public".into()), ..PlanOptions::default() };
        let mut t = keyed("t", "pid", vec![pkey("t")]);
        t.columns.push(col("m", row_type("app", "mood")));
        let owned = Some(OwnedBy { table: t.name.clone(), column: "id".into() });
        let changes = [
            Change::CreateTable(t.clone()),
            Change::CreateSequence(sequence("Seq", "bigint", opts("bigint", 1))),
            Change::SetSequenceOwner { name: QualName::new("public", "Seq"), owned_by: owned, old: None },
            Change::SetComment { target: CommentTarget::Column { table: t.name.clone(), column: "id".into() }, comment: None },
            Change::AddConstraint { table: t.name.clone(), constraint: fkey("t", "pid", "p") },
            Change::SetComment { target: CommentTarget::Type(QualName::new("app", "mood")), comment: None },
        ];
        assert_eq!(
            plan_with(&changes, &scoped).expect("plan").statements,
            [
                "CREATE SEQUENCE \"Seq\"",
                "CREATE TABLE t (\n    id integer NOT NULL,\n    pid integer,\n    m mood,\n    CONSTRAINT t_pkey PRIMARY KEY (id)\n)",
                "ALTER SEQUENCE \"Seq\" OWNED BY t.id",
                "ALTER TABLE t ADD CONSTRAINT t_pid_fkey FOREIGN KEY (pid) REFERENCES p(id)",
                "COMMENT ON COLUMN t.id IS NULL",
                "COMMENT ON TYPE app.mood IS NULL",
            ]
        );
    }

    #[test]
    fn objects_referenced_but_not_planned_are_assumed_to_exist() {
        // `p`, its key and the `app.mood` type are not managed: nothing creates them.
        let mut t = keyed("t", "pid", vec![]);
        t.columns.push(col("m", row_type("app", "mood")));
        let changes = [Change::AddConstraint { table: t.name.clone(), constraint: fkey("t", "pid", "p") }, Change::CreateTable(t.clone())];
        assert_eq!(sql(&changes)[1], "ALTER TABLE public.t ADD CONSTRAINT t_pid_fkey FOREIGN KEY (pid) REFERENCES p(id)");
        assert_eq!(sql(&[drop_table(keyed("t", "pid", vec![fkey("t", "pid", "p")]))]), ["DROP TABLE public.t"]);
    }

    #[test]
    fn renames_deferrability_and_comments_on_constraints() {
        let t = QualName::new("App", "t");
        let mut deferred = fkey("t", "pid", "p");
        deferred.name = "Odd".into();
        let alter = |deferrable, initially| {
            let to = Constraint { deferrable, deferred: initially, ..deferred.clone() };
            sql(&[Change::AlterConstraint { table: t.clone(), to }])
        };
        assert_eq!(alter(true, true), ["ALTER TABLE \"App\".t ALTER CONSTRAINT \"Odd\" DEFERRABLE INITIALLY DEFERRED"]);
        assert_eq!(alter(true, false), ["ALTER TABLE \"App\".t ALTER CONSTRAINT \"Odd\" DEFERRABLE INITIALLY IMMEDIATE"]);
        assert_eq!(alter(false, false), ["ALTER TABLE \"App\".t ALTER CONSTRAINT \"Odd\" NOT DEFERRABLE"]);
        let renamed = sql(&[
            Change::SetComment { target: CommentTarget::Constraint { table: t.clone(), name: "Odd".into() }, comment: Some("it's".into()) },
            Change::RenameConstraint { table: t.clone(), from: "old".into(), to: deferred.clone() },
        ]);
        assert_eq!(
            renamed,
            ["ALTER TABLE \"App\".t RENAME CONSTRAINT old TO \"Odd\"", "COMMENT ON CONSTRAINT \"Odd\" ON \"App\".t IS 'it''s'"]
        );
    }
    fn index(table: &str, name: &str, key: &str, columns: &[&str]) -> pgmig_model::Index {
        pgmig_model::Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON public.{table} USING btree {key}"),
            unique: false,
            columns: columns.iter().map(|c| c.to_string()).collect(),
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        }
    }

    #[test]
    fn an_index_is_created_after_its_table_and_columns_and_commented_after_that() {
        let t = QualName::new("public", "t");
        let i = index("t", "t_x_idx", "(lower(x))", &["x"]);
        let changes = [
            Change::SetComment { target: CommentTarget::Index { table: t.clone(), name: i.name.clone() }, comment: Some("it's".into()) },
            Change::CreateIndex { table: t.clone(), index: i, partitions: Vec::new(), ancestors: Vec::new() },
            Change::AddColumn { table: t.clone(), column: col("x", None) },
            Change::CreateIndex {
                table: QualName::new("public", "n"),
                index: index("n", "n_idx", "(id)", &["id"]),
                partitions: Vec::new(),
                ancestors: Vec::new(),
            },
            Change::CreateTable(table("public", "n", vec![col("id", None)])),
        ];
        assert_eq!(
            sql(&changes),
            [
                "CREATE TABLE public.n (\n    id integer\n)",
                "ALTER TABLE public.t ADD COLUMN x integer",
                "CREATE INDEX t_x_idx ON public.t USING btree (lower(x))",
                "CREATE INDEX n_idx ON public.n USING btree (id)",
                "COMMENT ON INDEX public.t_x_idx IS 'it''s'",
            ]
        );
        let opts = PlanOptions { unqualified_schema: Some("public".into()), ..PlanOptions::default() };
        let drop = Change::DropIndex { table: t.clone(), index: index("t", "Odd", "(x)", &["x"]) };
        assert_eq!(plan_with(std::slice::from_ref(&drop), &opts).expect("plan").statements, ["DROP INDEX \"Odd\""]);
        assert_eq!(sql(&[drop]), ["DROP INDEX public.\"Odd\""]);
    }

    #[test]
    fn an_index_is_dropped_before_its_columns_change_or_go_and_before_its_name_is_reused() {
        let t = QualName::new("public", "t");
        let changes = [
            Change::CreateIndex {
                table: t.clone(),
                index: index("t", "t_idx", "(y)", &["y"]),
                partitions: Vec::new(),
                ancestors: Vec::new(),
            },
            Change::DropColumn {
                table: t.clone(),
                column: "x".into(),
                type_ref: None,
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
            Change::AlterColumnType {
                table: t.clone(),
                column: "y".into(),
                type_name: "bigint".into(),
                type_ref: None,
                old_type_ref: None,
                using: None,

                collation: None,
                partitions: vec![],
                no_cast_from: None,
            },
            // A constraint taking the index's name waits for the drop too.
            Change::AddConstraint {
                table: t.clone(),
                constraint: constraint("t_x_key", pgmig_model::ConstraintKind::Unique, "UNIQUE (y)", &["y"]),
            },
            Change::DropIndex { table: t.clone(), index: index("t", "t_x_key", "(x)", &["x"]) },
            Change::DropIndex { table: t.clone(), index: index("t", "t_idx", "(x, y)", &["x", "y"]) },
        ];
        assert_eq!(
            sql(&changes),
            [
                "DROP INDEX public.t_x_key",
                "DROP INDEX public.t_idx",
                "ALTER TABLE public.t ALTER COLUMN y TYPE bigint",
                "CREATE INDEX t_idx ON public.t USING btree (y)",
                "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE (y)",
                "ALTER TABLE public.t DROP COLUMN x",
            ]
        );
    }

    #[test]
    fn a_foreign_key_using_a_unique_index_is_dropped_before_it_and_added_after_it() {
        let mut f = fkey("t", "pid", "p");
        f.references.as_mut().expect("references").constraint = Some("p_id_idx".into());
        let t = QualName::new("public", "t");
        let p = QualName::new("public", "p");
        let unique = pgmig_model::Index { unique: true, ..index("p", "p_id_idx", "(id)", &["id"]) };
        let changes = [
            Change::DropIndex { table: p.clone(), index: unique.clone() },
            Change::CreateIndex { table: p, index: unique, partitions: Vec::new(), ancestors: Vec::new() },
            Change::AddConstraint { table: t.clone(), constraint: f.clone() },
            Change::DropConstraint { table: t, constraint: f, ancestors: vec![] },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t DROP CONSTRAINT t_pid_fkey",
                "DROP INDEX public.p_id_idx",
                "CREATE INDEX p_id_idx ON public.p USING btree (id)",
                "ALTER TABLE public.t ADD CONSTRAINT t_pid_fkey FOREIGN KEY (pid) REFERENCES p(id)",
            ]
        );
    }

    #[test]
    fn tables_sequences_and_indexes_reuse_each_others_names_after_the_drop() {
        let t = QualName::new("public", "t");
        let foo = || index("t", "foo", "(id)", &["id"]);
        let drop_index = || Change::DropIndex { table: t.clone(), index: foo() };
        let create_index = || Change::CreateIndex { table: t.clone(), index: foo(), partitions: Vec::new(), ancestors: Vec::new() };
        // Index `foo` dropped, a table or sequence `foo` created.
        assert_eq!(
            sql(&[drop_index(), Change::CreateTable(table("public", "foo", vec![col("id", None)]))]),
            ["DROP INDEX public.foo", "CREATE TABLE public.foo (\n    id integer\n)"]
        );
        assert_eq!(
            sql(&[drop_index(), Change::CreateSequence(sequence("foo", "bigint", opts("bigint", 1)))]),
            ["DROP INDEX public.foo", "CREATE SEQUENCE public.foo"]
        );
        // A table or sequence `foo` dropped, index `foo` created.
        assert_eq!(
            sql(&[create_index(), drop_table(table("public", "foo", vec![col("id", None)]))]),
            ["DROP TABLE public.foo", "CREATE INDEX foo ON public.t USING btree (id)"]
        );
        assert_eq!(
            sql(&[create_index(), Change::DropSequence(sequence("foo", "bigint", opts("bigint", 1)))]),
            ["DROP SEQUENCE public.foo", "CREATE INDEX foo ON public.t USING btree (id)"]
        );
        // Another schema's name is another relation.
        let other = Change::CreateTable(table("app", "foo", vec![col("id", None)]));
        assert_eq!(sql(&[other, drop_index()])[0], "CREATE TABLE app.foo (\n    id integer\n)");
    }

    fn domain(schema: &str, name: &str, base: &str, base_ref: Option<QualName>) -> pgmig_model::Domain {
        pgmig_model::Domain {
            name: QualName::new(schema, name),
            base_type: base.into(),
            base_ref,
            collation: None,
            default: None,
            default_functions: Vec::new(),
            not_null: false,
            constraints: vec![],
            comment: None,
        }
    }

    fn check(name: &str, definition: &str, validated: bool) -> DomainConstraint {
        DomainConstraint { name: name.into(), definition: definition.into(), validated, comment: None, functions: Vec::new() }
    }

    #[test]
    fn domains_and_composite_types_are_created_before_their_users_and_dropped_after_them() {
        let mood_type = row_type("app", "mood");
        // Name order is the wrong one: a domain over a domain over the enum, a composite type over
        // the outer domain, a table column of an array of the composite type.
        let inner = domain("public", "z_inner", "app.mood", mood_type);
        let outer = domain("public", "a_outer", "public.z_inner", row_type("public", "z_inner"));
        let attribute = pgmig_model::Attribute {
            name: "d".into(),
            type_name: "public.a_outer".into(),
            type_ref: row_type("public", "a_outer"),
            collation: None,
            comment: None,
        };
        let pair = pgmig_model::Composite { name: QualName::new("public", "b_pair"), attributes: vec![attribute], comment: None };
        let users =
            table("public", "a_users", vec![Column { type_name: "public.b_pair[]".into(), ..col("ps", row_type("public", "b_pair")) }]);
        let created = sql(&[
            Change::CreateTable(users.clone()),
            Change::CreateCompositeType(pair.clone()),
            Change::CreateDomain(outer.clone()),
            Change::CreateDomain(inner.clone()),
            Change::CreateEnum(mood(&["a"])),
        ]);
        assert_eq!(
            created,
            [
                "CREATE TYPE app.mood AS ENUM ('a')",
                "CREATE DOMAIN public.z_inner AS app.mood",
                "CREATE DOMAIN public.a_outer AS public.z_inner",
                "CREATE TYPE public.b_pair AS (\n    d public.a_outer\n)",
                "CREATE TABLE public.a_users (\n    ps public.b_pair[]\n)",
            ]
        );
        let dropped = sql(&[
            Change::DropEnum(mood(&["a"])),
            Change::DropDomain(inner),
            Change::DropDomain(outer),
            Change::DropCompositeType(pair),
            drop_table(users),
        ]);
        assert_eq!(
            dropped,
            [
                "DROP TABLE public.a_users",
                "DROP TYPE public.b_pair",
                "DROP DOMAIN public.a_outer",
                "DROP DOMAIN public.z_inner",
                "DROP TYPE app.mood"
            ]
        );
    }

    #[test]
    fn domain_statements_write_checks_and_not_valid_from_the_flag() {
        let mut d = domain("public", "posint", "integer", None);
        d.not_null = true;
        d.default = Some("1".into());
        d.collation = Some(QualName::new("pg_catalog", "C"));
        d.constraints = vec![check("posint_check", "CHECK ((VALUE > 0))", true)];
        let name = d.name.clone();
        let changes = [
            Change::AddDomainConstraint { domain: name.clone(), constraint: check("posint_small", "CHECK ((VALUE < 9)) NOT VALID", false) },
            // As pgmem prints it.
            Change::AddDomainConstraint { domain: name.clone(), constraint: check("posint_tiny", "CHECK ((VALUE < 5))", false) },
            Change::CreateDomain(d),
            Change::ValidateDomainConstraint { domain: name.clone(), name: "posint_small".into() },
        ];
        assert_eq!(
            sql(&changes),
            [
                "CREATE DOMAIN public.posint AS integer COLLATE pg_catalog.\"C\" NOT NULL DEFAULT 1 CONSTRAINT posint_check CHECK ((VALUE > 0))",
                "ALTER DOMAIN public.posint ADD CONSTRAINT posint_small CHECK ((VALUE < 9)) NOT VALID",
                "ALTER DOMAIN public.posint ADD CONSTRAINT posint_tiny CHECK ((VALUE < 5)) NOT VALID",
                "ALTER DOMAIN public.posint VALIDATE CONSTRAINT posint_small",
            ]
        );
        let opts = PlanOptions { unqualified_schema: Some("public".into()), ..PlanOptions::default() };
        let comment =
            Change::SetComment { target: CommentTarget::DomainConstraint { domain: name, name: "posint_check".into() }, comment: None };
        assert_eq!(plan_with(&[comment], &opts).expect("plan").statements, ["COMMENT ON CONSTRAINT posint_check ON DOMAIN posint IS NULL"]);
    }

    #[test]
    fn a_replaced_domain_check_is_dropped_before_it_is_added() {
        let name = QualName::new("public", "d");
        let changes = [
            Change::AddDomainConstraint { domain: name.clone(), constraint: check("d_check", "CHECK ((VALUE > 1))", true) },
            Change::DropDomainConstraint { domain: name, constraint: check("d_check", "CHECK ((VALUE > 0))", true) },
        ];
        assert_eq!(
            sql(&changes),
            ["ALTER DOMAIN public.d DROP CONSTRAINT d_check", "ALTER DOMAIN public.d ADD CONSTRAINT d_check CHECK ((VALUE > 1))"]
        );
    }

    #[test]
    fn attribute_changes_add_before_they_alter_and_drop_last() {
        let p = QualName::new("public", "pair");
        let attribute =
            pgmig_model::Attribute { name: "c".into(), type_name: "text".into(), type_ref: None, collation: None, comment: None };
        let changes = [
            Change::DropAttribute { composite: p.clone(), attribute: "b".into(), type_ref: row_type("public", "gone") },
            Change::DropDomain(domain("public", "gone", "integer", None)),
            Change::AlterAttributeType {
                composite: p.clone(),
                attribute: "a".into(),
                type_name: "text".into(),
                collation: Some(QualName::new("pg_catalog", "C")),
                type_ref: None,
                old_type_ref: None,
                holders: Vec::new(),
            },
            Change::AddAttribute { composite: p.clone(), attribute },
            Change::SetComment { target: CommentTarget::Attribute { composite: p, attribute: "c".into() }, comment: Some("c".into()) },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TYPE public.pair ADD ATTRIBUTE c text",
                "ALTER TYPE public.pair ALTER ATTRIBUTE a TYPE text COLLATE pg_catalog.\"C\"",
                "ALTER TYPE public.pair DROP ATTRIBUTE b",
                "DROP DOMAIN public.gone",
                "COMMENT ON COLUMN public.pair.c IS 'c'",
            ]
        );
    }

    fn retype_pair(holders: Vec<QualName>) -> Change {
        Change::AlterAttributeType {
            composite: QualName::new("public", "pair"),
            attribute: "a".into(),
            type_name: "bigint".into(),
            collation: None,
            type_ref: None,
            old_type_ref: None,
            holders,
        }
    }

    const RETYPE_PAIR: &str = "ALTER TYPE public.pair ALTER ATTRIBUTE a TYPE bigint";

    #[test]
    fn a_column_using_a_composite_type_is_dropped_before_its_attribute_type_changes() {
        let t = table("public", "t", vec![col("p", row_type("public", "pair"))]);
        assert_eq!(sql(&[retype_pair(vec![]), drop_table(t)]), ["DROP TABLE public.t", RETYPE_PAIR]);
        let dropped = Change::DropColumn {
            table: QualName::new("public", "t"),
            column: "p".into(),
            type_ref: row_type("public", "pair"),
            sequences: vec![],
            owned_sequences: vec![],
            functions: vec![],
            partitions: vec![],
            not_null_names: vec![],
        };
        assert_eq!(sql(&[retype_pair(vec![]), dropped]), ["ALTER TABLE public.t DROP COLUMN p", RETYPE_PAIR]);
    }

    #[test]
    fn a_column_using_a_composite_type_is_created_after_its_attribute_type_changes() {
        let mut p = col("p", row_type("public", "pair"));
        p.type_name = "public.pair[]".into();
        let t = table("public", "t", vec![p.clone()]);
        assert_eq!(sql(&[retype_pair(vec![]), Change::CreateTable(t)]), [RETYPE_PAIR, "CREATE TABLE public.t (\n    p public.pair[]\n)"]);
        let retyped = Change::AlterColumnType {
            table: QualName::new("public", "u"),
            column: "p".into(),
            type_name: "public.pair[]".into(),
            type_ref: row_type("public", "pair"),
            old_type_ref: None,
            using: None,

            collation: None,
            partitions: vec![],
            no_cast_from: None,
        };
        assert_eq!(sql(&[retyped, retype_pair(vec![])]), [RETYPE_PAIR, "ALTER TABLE public.u ALTER COLUMN p TYPE public.pair[]"]);
    }

    #[test]
    fn uses_through_a_domain_or_a_nesting_composite_end_before_the_attribute_type_change_and_start_after() {
        let (d, outer) = (QualName::new("public", "d"), QualName::new("public", "nest"));
        let t = QualName::new("public", "t");
        let mut new = col("new", Some(d.clone()));
        new.type_name = "public.d[]".into();
        let held = pgmig_model::Attribute {
            name: "p".into(),
            type_name: "public.pair".into(),
            type_ref: row_type("public", "pair"),
            collation: None,
            comment: None,
        };
        let changes = [
            Change::AddColumn { table: t.clone(), column: new },
            Change::AddColumn { table: t.clone(), column: col("o", Some(outer.clone())) },
            Change::AddAttribute { composite: outer.clone(), attribute: held },
            Change::DropColumn {
                table: t,
                column: "old".into(),
                type_ref: Some(d.clone()),
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
            retype_pair(vec![d, outer]),
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t DROP COLUMN old",
                RETYPE_PAIR,
                "ALTER TABLE public.t ADD COLUMN new public.d[]",
                "ALTER TABLE public.t ADD COLUMN o nest",
                "ALTER TYPE public.nest ADD ATTRIBUTE p public.pair",
            ]
        );
    }

    #[test]
    fn a_skipped_drop_of_a_composite_types_user_skips_the_attribute_type_change() {
        let t = table("public", "t", vec![col("p", row_type("public", "pair"))]);
        let changes = vec![retype_pair(vec![]), drop_table(t)];
        let kinds = [pgmig_diff::ChangeKind::DropTable].into_iter().collect();
        let (kept, skipped) = skip(&changes, &kinds, &PlanOptions::default());
        assert!(kept.is_empty());
        let shown: Vec<String> = skipped.iter().map(ToString::to_string).collect();
        assert_eq!(shown, ["alter_attribute_type public.pair.a (because drop_table public.t is skipped)", "drop_table public.t (policy)"]);
    }

    #[test]
    fn domain_and_composite_changes_postgres_cannot_make_are_unsupported_change_errors() {
        let err = plan(&[
            Change::UnsupportedDomainChange {
                name: QualName::new("public", "d"),
                from: "integer".into(),
                to: "bigint".into(),
                used_by: vec!["column public.t.a".into(), "domain public.e".into()],
            },
            Change::UnsupportedTypeChange {
                name: QualName::new("public", "k"),
                from: "enum".into(),
                to: "domain".into(),
                used_by: vec!["column public.t.k".into()],
            },
            Change::UnsupportedCompositeChange {
                name: QualName::new("public", "p"),
                attribute: "x".into(),
                from: "integer".into(),
                to: "text".into(),
                used_by: vec!["column public.t.p".into()],
            },
        ])
        .expect_err("unsupported");
        assert_eq!(
            err.to_string(),
            "unsupported changes: domain public.d: the base type cannot change from integer to bigint; Postgres cannot change it in place, \
             and the domain cannot be dropped and created again while column public.t.a, domain public.e use it; \
             type public.k: it cannot change from an enum to a domain; Postgres cannot change it in place, and it cannot be dropped and \
             created again while column public.t.k uses it; \
             composite type public.p: attribute x cannot change type from integer to text while column public.t.p uses the type"
        );
    }

    #[test]
    fn a_skipped_create_domain_skips_what_uses_it() {
        let d = domain("public", "posint", "integer", None);
        let t = table("public", "t", vec![col("n", row_type("public", "posint"))]);
        let changes = vec![Change::CreateDomain(d), Change::CreateTable(t)];
        let kinds = [pgmig_diff::ChangeKind::CreateDomain].into_iter().collect();
        let (kept, skipped) = skip(&changes, &kinds, &PlanOptions::default());
        assert!(kept.is_empty());
        let shown: Vec<String> = skipped.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            ["create_domain public.posint (policy)", "create_table public.t (because create_domain public.posint is skipped)"]
        );
    }

    fn concurrent() -> PlanOptions {
        PlanOptions { concurrent_indexes: true, ..PlanOptions::default() }
    }

    fn create_index(table: &str, name: &str) -> Change {
        Change::CreateIndex {
            table: QualName::new("public", table),
            index: index(table, name, "(x)", &["x"]),
            partitions: Vec::new(),
            ancestors: Vec::new(),
        }
    }

    fn drop_index(table: &str, name: &str) -> Change {
        Change::DropIndex { table: QualName::new("public", table), index: index(table, name, "(x)", &["x"]) }
    }

    #[test]
    fn indexes_are_concurrent_only_with_the_policy() {
        let changes = [create_index("t", "t_new"), drop_index("t", "t_old")];
        let plain = plan(&changes).expect("plan");
        assert_eq!(plain.statements, ["DROP INDEX public.t_old", "CREATE INDEX t_new ON public.t USING btree (x)"]);
        assert!(plain.non_transactional.is_empty());
        assert_eq!(plain.units(), [Unit { statements: 0..2, transactional: true }]);

        let planned = plan_with(&changes, &concurrent()).expect("plan");
        assert_eq!(
            planned.statements,
            ["DROP INDEX CONCURRENTLY public.t_old", "CREATE INDEX CONCURRENTLY t_new ON public.t USING btree (x)"]
        );
        assert_eq!(planned.non_transactional, [0, 1]);
        // Each concurrent statement is a unit of its own.
        assert_eq!(planned.units(), [Unit { statements: 0..1, transactional: false }, Unit { statements: 1..2, transactional: false }]);
    }

    #[test]
    fn a_unique_index_is_built_concurrently_and_a_definition_not_in_the_usual_form_is_left_alone() {
        let unique = pgmig_model::Index {
            unique: true,
            definition: "CREATE UNIQUE INDEX t_x_key ON public.t USING btree (x)".into(),
            ..index("t", "t_x_key", "(x)", &["x"])
        };
        let odd = pgmig_model::Index { definition: "create index odd on public.t (x)".into(), ..index("t", "odd", "(x)", &["x"]) };
        let t = QualName::new("public", "t");
        let planned = plan_with(
            &[
                Change::CreateIndex { table: t.clone(), index: unique, partitions: Vec::new(), ancestors: Vec::new() },
                Change::CreateIndex { table: t, index: odd, partitions: Vec::new(), ancestors: Vec::new() },
            ],
            &concurrent(),
        )
        .expect("plan");
        assert_eq!(
            planned.statements,
            ["CREATE UNIQUE INDEX CONCURRENTLY t_x_key ON public.t USING btree (x)", "create index odd on public.t (x)"]
        );
        assert_eq!(planned.non_transactional, [0]);
    }

    #[test]
    fn indexes_of_tables_created_or_dropped_in_the_plan_stay_plain() {
        let mut new = table("public", "n", vec![col("x", None)]);
        new.indexes.push(index("n", "n_idx", "(x)", &["x"]));
        let mut gone = table("public", "g", vec![col("x", None)]);
        gone.indexes.push(index("g", "g_idx", "(x)", &["x"]));
        // A `CreateIndex` for a table created in the same plan (the diff folds these into the table,
        // but a caller may pass them apart), and the index of a dropped table.
        let changes = [
            Change::CreateTable(new),
            create_index("n", "n_extra"),
            drop_table(gone),
            drop_index("g", "g_extra"),
            create_index("t", "t_idx"),
        ];
        let planned = plan_with(&changes, &concurrent()).expect("plan");
        assert_eq!(planned.non_transactional.len(), 1, "{:#?}", planned.statements);
        let concurrent_ones: Vec<&String> = planned.non_transactional.iter().map(|&i| &planned.statements[i]).collect();
        assert_eq!(concurrent_ones, ["CREATE INDEX CONCURRENTLY t_idx ON public.t USING btree (x)"]);
        assert!(planned.statements.iter().any(|s| s == "CREATE INDEX n_extra ON public.n USING btree (x)"));
        assert!(planned.statements.iter().any(|s| s == "DROP INDEX public.g_extra"));
    }

    #[test]
    fn indexes_on_partitioned_tables_stay_plain() {
        let partitioned = |name: &str| pgmig_model::Index { on_partitioned_table: true, ..index("p", name, "(x)", &["x"]) };
        let p = QualName::new("public", "p");
        let planned = plan_with(
            &[
                Change::CreateIndex { table: p.clone(), index: partitioned("p_new"), partitions: Vec::new(), ancestors: Vec::new() },
                Change::DropIndex { table: p, index: partitioned("p_old") },
            ],
            &concurrent(),
        )
        .expect("plan");
        assert_eq!(planned.statements, ["DROP INDEX public.p_old", "CREATE INDEX p_new ON public.p USING btree (x)"]);
        assert!(planned.non_transactional.is_empty());
    }

    /// A partition's copy of a partitioned table's index `x_idx`: `table` under `parent`, with the
    /// index as the server prints it (`ON ONLY` when the partition is partitioned too).
    fn partition_index(parent: &str, table: &str, name: &str, definition: &str, partitioned: bool) -> PartitionIndex {
        PartitionIndex {
            table: QualName::new("public", table),
            parent: QualName::new("public", parent),
            index: pgmig_model::Index {
                name: name.into(),
                definition: definition.into(),
                unique: false,
                columns: vec!["x".into()],
                comment: None,
                on_partitioned_table: partitioned,
                functions: Vec::new(),
            },
        }
    }

    fn partitioned_index(name: &str, partitions: Vec<PartitionIndex>) -> Change {
        let index = pgmig_model::Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON ONLY public.p USING btree (x)"),
            unique: false,
            columns: vec!["x".into()],
            comment: None,
            on_partitioned_table: true,
            functions: Vec::new(),
        };
        Change::CreateIndex { table: QualName::new("public", "p"), index, partitions, ancestors: Vec::new() }
    }

    #[test]
    fn a_concurrent_index_on_a_partitioned_table_builds_each_partition_then_attaches_it() {
        let change = partitioned_index(
            "p_x_idx",
            vec![
                partition_index("p", "p_1", "p_1_x_idx", "CREATE INDEX p_1_x_idx ON public.p_1 USING btree (x)", false),
                partition_index("p", "p_2", "p_2_x_idx", "CREATE INDEX p_2_x_idx ON public.p_2 USING btree (x)", false),
            ],
        );
        let planned = plan_with(std::slice::from_ref(&change), &concurrent()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "CREATE INDEX p_x_idx ON ONLY public.p USING btree (x)",
                "CREATE INDEX CONCURRENTLY p_1_x_idx ON public.p_1 USING btree (x)",
                "CREATE INDEX CONCURRENTLY p_2_x_idx ON public.p_2 USING btree (x)",
                "ALTER INDEX public.p_x_idx ATTACH PARTITION public.p_1_x_idx",
                "ALTER INDEX public.p_x_idx ATTACH PARTITION public.p_2_x_idx",
            ]
        );
        assert_eq!(planned.non_transactional, [1, 2]);
        assert_eq!(
            planned.units(),
            [
                Unit { statements: 0..1, transactional: true },
                Unit { statements: 1..2, transactional: false },
                Unit { statements: 2..3, transactional: false },
                Unit { statements: 3..5, transactional: true },
            ]
        );
        // Without the policy the plain statement builds the parent and its partitions together.
        let plain = plan_with(&[change], &PlanOptions::default()).expect("plain");
        assert_eq!(plain.statements, ["CREATE INDEX p_x_idx ON public.p USING btree (x)"]);
        assert!(plain.non_transactional.is_empty());
    }

    #[test]
    fn a_partitioned_partitions_index_is_built_on_only_and_attached_bottom_up() {
        let change = partitioned_index(
            "p_x_idx",
            vec![
                partition_index("p", "p_1", "p_1_x_idx", "CREATE INDEX p_1_x_idx ON ONLY public.p_1 USING btree (x)", true),
                partition_index("p", "p_2", "p_2_x_idx", "CREATE INDEX p_2_x_idx ON public.p_2 USING btree (x)", false),
                partition_index("p_1", "p_1_a", "p_1_a_x_idx", "CREATE INDEX p_1_a_x_idx ON public.p_1_a USING btree (x)", false),
            ],
        );
        let planned = plan_with(&[change], &concurrent()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "CREATE INDEX p_x_idx ON ONLY public.p USING btree (x)",
                "CREATE INDEX p_1_x_idx ON ONLY public.p_1 USING btree (x)",
                "CREATE INDEX CONCURRENTLY p_2_x_idx ON public.p_2 USING btree (x)",
                "CREATE INDEX CONCURRENTLY p_1_a_x_idx ON public.p_1_a USING btree (x)",
                "ALTER INDEX public.p_1_x_idx ATTACH PARTITION public.p_1_a_x_idx",
                "ALTER INDEX public.p_x_idx ATTACH PARTITION public.p_1_x_idx",
                "ALTER INDEX public.p_x_idx ATTACH PARTITION public.p_2_x_idx",
            ]
        );
        assert_eq!(planned.non_transactional, [2, 3]);
    }

    #[test]
    fn a_new_partition_of_an_existing_parent_gets_its_index_plain_and_attached() {
        let change = partitioned_index(
            "p_x_idx",
            vec![
                partition_index("p", "p_1", "p_1_x_idx", "CREATE INDEX p_1_x_idx ON public.p_1 USING btree (x)", false),
                partition_index("p", "p_2", "p_2_x_idx", "CREATE INDEX p_2_x_idx ON public.p_2 USING btree (x)", false),
            ],
        );
        let planned = plan_with(&[Change::CreateTable(partition("p_2", "p", "FOR VALUES IN (2)")), change], &concurrent()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "CREATE TABLE public.p_2 PARTITION OF public.p FOR VALUES IN (2)",
                "CREATE INDEX p_x_idx ON ONLY public.p USING btree (x)",
                "CREATE INDEX CONCURRENTLY p_1_x_idx ON public.p_1 USING btree (x)",
                "CREATE INDEX p_2_x_idx ON public.p_2 USING btree (x)",
                "ALTER INDEX public.p_x_idx ATTACH PARTITION public.p_1_x_idx",
                "ALTER INDEX public.p_x_idx ATTACH PARTITION public.p_2_x_idx",
            ]
        );
        assert_eq!(planned.non_transactional, [2]);
        assert_eq!(planned.units().iter().map(|u| u.transactional).collect::<Vec<_>>(), [true, false, true]);
    }

    #[test]
    fn a_partitioned_index_stays_plain_when_the_plan_creates_the_parent_or_changes_a_partition() {
        let partitions = || vec![partition_index("p", "p_1", "p_1_x_idx", "CREATE INDEX p_1_x_idx ON public.p_1 USING btree (x)", false)];
        let base = "CREATE INDEX p_x_idx ON public.p USING btree (x)";
        // The parent is new: the plain statement builds every partition's index too.
        let new_parent =
            plan_with(&[Change::CreateTable(partitioned("p")), partitioned_index("p_x_idx", partitions())], &concurrent()).expect("plan");
        assert_eq!(new_parent.statements.last().map(String::as_str), Some(base));
        assert!(new_parent.non_transactional.is_empty());
        // A partition is attached or dropped in the same plan: the table change and index agree.
        let attach = Change::AttachPartition {
            table: QualName::new("public", "c"),
            partition_of: pgmig_model::PartitionOf { parent: QualName::new("public", "p"), bound: "FOR VALUES FROM (1) TO (10)".into() },
            columns: vec!["id".into(), "x".into()],
            ancestors: vec![],
        };
        let attached = plan_with(&[attach, partitioned_index("p_x_idx", partitions())], &concurrent()).expect("plan");
        assert!(attached.statements.iter().any(|s| s == base), "{:?}", attached.statements);
        assert!(attached.non_transactional.is_empty());
        let dropped = plan_with(
            &[
                Change::DropTable { table: partition("p_1", "p", "FOR VALUES IN (1)"), owned_sequences: vec![], ancestors: vec![] },
                partitioned_index("p_x_idx", partitions()),
            ],
            &concurrent(),
        )
        .expect("plan");
        assert!(dropped.statements.iter().any(|s| s == base), "{:?}", dropped.statements);
        assert!(dropped.non_transactional.is_empty());
    }

    #[test]
    fn concurrent_partitioned_indexes_take_if_exists() {
        let opts = PlanOptions { concurrent_indexes: true, if_exists: true, ..PlanOptions::default() };
        let change = partitioned_index(
            "p_x_idx",
            vec![partition_index("p", "p_1", "p_1_x_idx", "CREATE INDEX p_1_x_idx ON public.p_1 USING btree (x)", false)],
        );
        let planned = plan_with(&[change], &opts).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "CREATE INDEX IF NOT EXISTS p_x_idx ON ONLY public.p USING btree (x)",
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS p_1_x_idx ON public.p_1 USING btree (x)",
                "ALTER INDEX public.p_x_idx ATTACH PARTITION public.p_1_x_idx",
            ]
        );
        assert_eq!(planned.non_transactional, [1]);
    }

    #[test]
    fn constraint_indexes_are_left_to_their_constraints() {
        let t = QualName::new("public", "t");
        let unique = constraint("t_x_key", pgmig_model::ConstraintKind::Unique, "UNIQUE (x)", &["x"]);
        let changes = [
            Change::DropConstraint { table: t.clone(), constraint: pkey("t"), ancestors: vec![] },
            Change::AddConstraint { table: t, constraint: unique },
        ];
        let planned = plan_with(&changes, &concurrent()).expect("plan");
        assert!(planned.non_transactional.is_empty());
        assert!(planned.statements.iter().all(|s| !s.contains("CONCURRENTLY")), "{:?}", planned.statements);
    }

    /// A unique constraint `<table>_x_key` on `x`, with the index the server prints for it.
    fn unique_key(table: &str) -> Constraint {
        let mut c = constraint(&format!("{table}_x_key"), pgmig_model::ConstraintKind::Unique, "UNIQUE (x)", &["x"]);
        c.index_definition = Some(format!("CREATE UNIQUE INDEX {table}_x_key ON public.{table} USING btree (x)"));
        c
    }

    fn add_constraint(table: &str, constraint: Constraint) -> Change {
        Change::AddConstraint { table: QualName::new("public", table), constraint }
    }

    #[test]
    fn a_key_on_an_existing_table_is_built_concurrently_then_attached_with_using_index() {
        let mut pk = pkey("t");
        pk.index_definition = Some("CREATE UNIQUE INDEX t_pkey ON public.t USING btree (id)".into());
        let changes = [add_constraint("t", pk), add_constraint("t", unique_key("t"))];
        assert_eq!(
            plan(&changes).expect("plan").statements,
            ["ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY (id)", "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE (x)"]
        );

        let planned = plan_with(&changes, &concurrent()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "CREATE UNIQUE INDEX CONCURRENTLY t_pkey ON public.t USING btree (id)",
                "ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY USING INDEX t_pkey",
                "CREATE UNIQUE INDEX CONCURRENTLY t_x_key ON public.t USING btree (x)",
                "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE USING INDEX t_x_key",
            ]
        );
        assert_eq!(planned.non_transactional, [0, 2]);
        let units: Vec<bool> = planned.units().iter().map(|u| u.transactional).collect();
        assert_eq!(units, [false, true, false, true]);
    }

    #[test]
    fn a_key_built_concurrently_waits_for_its_column_and_goes_before_the_foreign_keys_using_it() {
        let mut fk = fkey("c", "tx", "t");
        fk.definition = "FOREIGN KEY (tx) REFERENCES public.t(x)".into();
        fk.references = Some(pgmig_model::References {
            table: QualName::new("public", "t"),
            columns: vec!["x".into()],
            constraint: Some("t_x_key".into()),
        });
        // In the diff's order, the foreign key first: the graph orders them.
        let changes = [
            add_constraint("c", fk),
            add_constraint("t", unique_key("t")),
            Change::AddColumn { table: QualName::new("public", "t"), column: col("x", None) },
        ];
        let planned = plan_with(&changes, &concurrent()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "ALTER TABLE public.t ADD COLUMN x integer",
                "CREATE UNIQUE INDEX CONCURRENTLY t_x_key ON public.t USING btree (x)",
                "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE USING INDEX t_x_key",
                "ALTER TABLE public.c ADD CONSTRAINT c_tx_fkey FOREIGN KEY (tx) REFERENCES public.t(x)",
            ]
        );
        // The column commits before the build; the attach and the foreign key share a transaction.
        assert_eq!(
            planned.units(),
            [
                Unit { statements: 0..1, transactional: true },
                Unit { statements: 1..2, transactional: false },
                Unit { statements: 2..4, transactional: true },
            ]
        );
    }

    #[test]
    fn a_deferrable_key_is_attached_deferrable() {
        let mut c = unique_key("t");
        c.definition = "UNIQUE (x) DEFERRABLE INITIALLY DEFERRED".into();
        (c.deferrable, c.deferred) = (true, true);
        let planned = plan_with(&[add_constraint("t", c.clone())], &concurrent()).expect("plan");
        assert_eq!(
            planned.statements[1],
            "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE USING INDEX t_x_key DEFERRABLE INITIALLY DEFERRED"
        );
        c.deferred = false;
        let planned = plan_with(&[add_constraint("t", c)], &concurrent()).expect("plan");
        assert_eq!(planned.statements[1], "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE USING INDEX t_x_key DEFERRABLE");
    }

    #[test]
    fn keys_using_index_cannot_take_keep_the_plain_add_constraint() {
        let plain = |change: Change| {
            let planned = plan_with(&[change], &concurrent()).expect("plan");
            assert!(planned.non_transactional.is_empty(), "{:?}", planned.statements);
            assert_eq!(planned.statements.len(), 1, "{:?}", planned.statements);
        };
        // On a partitioned table.
        plain(add_constraint("t", Constraint { on_partitioned_table: true, ..unique_key("t") }));
        // Not a b-tree (a key `WITHOUT OVERLAPS` is a GiST index).
        plain(add_constraint(
            "t",
            Constraint {
                index_definition: Some("CREATE UNIQUE INDEX t_x_key ON public.t USING gist (x, during)".into()),
                ..unique_key("t")
            },
        ));
        // No index definition (older JSON), or one under another name.
        plain(add_constraint("t", Constraint { index_definition: None, ..unique_key("t") }));
        plain(add_constraint(
            "t",
            Constraint { index_definition: Some("CREATE UNIQUE INDEX other ON public.t USING btree (x)".into()), ..unique_key("t") },
        ));
        // Not a key.
        let mut exclusion = constraint("t_x_excl", pgmig_model::ConstraintKind::Exclusion, "EXCLUDE USING gist (x WITH =)", &["x"]);
        exclusion.index_definition = None;
        plain(add_constraint("t", exclusion));
        // In a tablespace, which `pg_get_indexdef` leaves out.
        plain(add_constraint("t", Constraint { definition: "UNIQUE (x) USING INDEX TABLESPACE ts".into(), ..unique_key("t") }));
    }

    fn drop_constraint(table: &str, constraint: Constraint) -> Change {
        Change::DropConstraint { table: QualName::new("public", table), constraint, ancestors: vec![] }
    }

    /// `UNIQUE (y)` under the name of [`unique_key`].
    fn old_key(table: &str) -> Constraint {
        Constraint { definition: "UNIQUE (y)".into(), columns: vec!["y".into()], index_definition: None, ..unique_key(table) }
    }

    #[test]
    fn a_key_replacing_another_is_built_first_then_swapped_in_one_transaction() {
        let mut fk = fkey("c", "ty", "t");
        fk.references = Some(pgmig_model::References {
            table: QualName::new("public", "t"),
            columns: vec!["y".into()],
            constraint: Some("t_x_key".into()),
        });
        let changes = [
            drop_constraint("c", fk),
            drop_constraint("t", old_key("t")),
            add_constraint("t", unique_key("t")),
            create_index("a", "a_idx"),
            drop_index("a", "a_old"),
        ];
        let planned = plan_with(&changes, &concurrent()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "DROP INDEX CONCURRENTLY public.a_old",
                "CREATE UNIQUE INDEX CONCURRENTLY t_x_key_pgmig_new ON public.t USING btree (x)",
                "ALTER TABLE public.c DROP CONSTRAINT c_ty_fkey",
                "ALTER TABLE public.t DROP CONSTRAINT t_x_key",
                "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE USING INDEX t_x_key_pgmig_new",
                "CREATE INDEX CONCURRENTLY a_idx ON public.a USING btree (x)",
            ]
        );
        assert_eq!(planned.non_transactional, [0, 1, 5]);
        // Without the policy: as before.
        let plain = plan(&changes[1..3]).expect("plan");
        assert_eq!(
            plain.statements,
            ["ALTER TABLE public.t DROP CONSTRAINT t_x_key", "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE (x)"]
        );
    }

    #[test]
    fn a_temporary_key_index_takes_no_name_the_plan_uses_and_fits_an_identifier() {
        // A failed attach left the index of an earlier run, which the plan drops.
        let changes = [drop_index("t", "t_x_key_pgmig_new"), drop_constraint("t", old_key("t")), add_constraint("t", unique_key("t"))];
        let planned = plan_with(&changes, &concurrent()).expect("plan");
        assert_eq!(planned.statements[0], "DROP INDEX CONCURRENTLY public.t_x_key_pgmig_new");
        assert!(planned.statements[1].starts_with("CREATE UNIQUE INDEX CONCURRENTLY t_x_key_pgmig_new2 ON "), "{:?}", planned.statements);

        let long = "é".repeat(31);
        let key = Constraint {
            name: long.clone(),
            index_definition: Some(format!("CREATE UNIQUE INDEX \"{long}\" ON public.t USING btree (x)")),
            ..unique_key("t")
        };
        let planned = plan_with(&[drop_constraint("t", old_key("t")), add_constraint("t", key)], &concurrent()).expect("plan");
        let name = format!("\"{}_pgmig_new\"", "é".repeat(26));
        assert!(planned.statements[0].contains(&name), "{:?}", planned.statements);
        assert!(planned.statements[2].ends_with(&format!("USING INDEX {name}")), "{:?}", planned.statements);
    }

    #[test]
    fn a_key_that_can_only_be_built_without_the_old_one_is_replaced_with_plain_statements() {
        let plain = |changes: &[Change]| {
            let planned = plan_with(changes, &concurrent()).expect("plan");
            assert!(planned.non_transactional.is_empty(), "{:?}", planned.statements);
            assert_eq!(planned.statements.last().map(String::as_str), Some("ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE (x)"));
        };
        let on_x = Constraint { columns: vec!["x".into()], ..old_key("t") };
        // The rows may need the old key gone, and the new one checks them.
        let rows = Change::DeleteRows {
            table: QualName::new("public", "t"),
            columns: vec!["x".into()],
            keys: vec![vec![Some("1".into())]],
            references: vec![],
            partitions: vec![],
            through_dropped: vec![],
        };
        plain(&[rows, drop_constraint("t", on_x), add_constraint("t", unique_key("t"))]);
        // A key `USING INDEX` cannot take.
        let mut other = unique_key("t");
        other.index_definition = Some("CREATE UNIQUE INDEX t_x_key ON public.t USING gist (x)".into());
        plain(&[drop_constraint("t", old_key("t")), add_constraint("t", other)]);
    }

    #[test]
    fn a_key_on_a_table_created_in_the_plan_stays_plain() {
        // The diff writes a new table's keys in its `CREATE TABLE`; a caller may pass them apart.
        let t = table("public", "t", vec![col("x", None)]);
        let planned = plan_with(&[Change::CreateTable(t), add_constraint("t", unique_key("t"))], &concurrent()).expect("plan");
        assert!(planned.non_transactional.is_empty(), "{:?}", planned.statements);
        assert_eq!(planned.statements[1], "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE (x)");
    }

    #[test]
    fn the_index_of_a_key_built_concurrently_is_skipped_with_the_key_not_with_create_index() {
        use pgmig_diff::ChangeKind;
        let changes = [add_constraint("t", unique_key("t")), create_index("t", "t_idx")];
        let (kept, skipped) = skip(&changes, &[ChangeKind::CreateIndex].into(), &concurrent());
        assert_eq!(skipped.len(), 1);
        assert_eq!(
            plan_with(&kept, &concurrent()).expect("plan").statements,
            [
                "CREATE UNIQUE INDEX CONCURRENTLY t_x_key ON public.t USING btree (x)",
                "ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE USING INDEX t_x_key",
            ]
        );
        let (kept, skipped) = skip(&changes, &[ChangeKind::AddConstraint].into(), &concurrent());
        assert_eq!(skipped.iter().map(ToString::to_string).collect::<Vec<_>>(), ["add_constraint public.t.t_x_key (policy)"]);
        assert_eq!(
            plan_with(&kept, &concurrent()).expect("plan").statements,
            ["CREATE INDEX CONCURRENTLY t_idx ON public.t USING btree (x)"]
        );
    }

    #[test]
    fn a_quoted_key_name_is_matched_and_kept() {
        let mut c = constraint("T key", pgmig_model::ConstraintKind::Unique, "UNIQUE (x)", &["x"]);
        c.index_definition = Some("CREATE UNIQUE INDEX \"T key\" ON public.t USING btree (x) INCLUDE (y) NULLS NOT DISTINCT".into());
        let opts = PlanOptions { unqualified_schema: Some("public".into()), concurrent_indexes: true, ..PlanOptions::default() };
        let planned = plan_with(&[add_constraint("t", c)], &opts).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "CREATE UNIQUE INDEX CONCURRENTLY \"T key\" ON public.t USING btree (x) INCLUDE (y) NULLS NOT DISTINCT",
                "ALTER TABLE t ADD CONSTRAINT \"T key\" UNIQUE USING INDEX \"T key\"",
            ]
        );
    }

    fn lock_safe() -> PlanOptions {
        PlanOptions { not_valid_constraints: true, set_not_null_via_check: true, ..PlanOptions::default() }
    }

    fn check_constraint() -> Constraint {
        constraint("t_x_check", pgmig_model::ConstraintKind::Check, "CHECK ((x > 0))", &["x"])
    }

    #[test]
    fn a_check_and_a_foreign_key_are_added_not_valid_then_validated_only_with_the_policy() {
        let mut fk = fkey("c", "pid", "p");
        fk.definition = "FOREIGN KEY (pid) REFERENCES public.p(id)".into();
        let changes = [add_constraint("t", check_constraint()), add_constraint("c", fk.clone())];
        // Without the policy the plan is the plain adds, as before.
        assert_eq!(
            plan(&changes).expect("plan").statements,
            [
                "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0))",
                "ALTER TABLE public.c ADD CONSTRAINT c_pid_fkey FOREIGN KEY (pid) REFERENCES public.p(id)",
            ]
        );
        let planned = plan_with(&changes, &lock_safe()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0)) NOT VALID",
                "ALTER TABLE public.t VALIDATE CONSTRAINT t_x_check",
                "ALTER TABLE public.c ADD CONSTRAINT c_pid_fkey FOREIGN KEY (pid) REFERENCES public.p(id) NOT VALID",
                "ALTER TABLE public.c VALIDATE CONSTRAINT c_pid_fkey",
            ]
        );
        // Each add is committed, and its lock released, before the VALIDATE that scans.
        assert_eq!(planned.non_transactional, [1, 3]);
        assert_eq!(
            planned.units(),
            [
                Unit { statements: 0..1, transactional: true },
                Unit { statements: 1..2, transactional: false },
                Unit { statements: 2..3, transactional: true },
                Unit { statements: 3..4, transactional: false },
            ]
        );
        assert!(planned.to_sql().contains(&format!("{VALIDATE_MARKER}ALTER TABLE public.t VALIDATE")), "{}", planned.to_sql());

        // A deferrable foreign key keeps its deferrability, with NOT VALID after it.
        fk.definition = "FOREIGN KEY (pid) REFERENCES public.p(id) DEFERRABLE INITIALLY DEFERRED".into();
        (fk.deferrable, fk.deferred) = (true, true);
        let planned = plan_with(&[add_constraint("c", fk)], &lock_safe()).expect("plan");
        assert_eq!(
            planned.statements[0],
            "ALTER TABLE public.c ADD CONSTRAINT c_pid_fkey FOREIGN KEY (pid) REFERENCES public.p(id) DEFERRABLE INITIALLY DEFERRED NOT VALID"
        );
    }

    #[test]
    fn not_valid_constraints_leave_other_kinds_unvalidated_and_new_tables_plain() {
        // A constraint NOT VALID in the desired state stays plain: nobody validates it.
        let mut unvalidated = check_constraint();
        unvalidated.definition = "CHECK ((x > 0)) NOT VALID".into();
        unvalidated.validated = false;
        let planned = plan_with(&[add_constraint("t", unvalidated)], &lock_safe()).expect("plan");
        assert_eq!(planned.statements, ["ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0)) NOT VALID"]);

        // Primary keys and uniques keep the plain add (concurrent indexes off).
        let planned = plan_with(&[add_constraint("t", unique_key("t"))], &lock_safe()).expect("plan");
        assert_eq!(planned.statements, ["ALTER TABLE public.t ADD CONSTRAINT t_x_key UNIQUE (x)"]);

        // On a partitioned table.
        let planned =
            plan_with(&[add_constraint("t", Constraint { on_partitioned_table: true, ..check_constraint() })], &lock_safe()).expect("plan");
        assert_eq!(planned.statements, ["ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0))"]);

        // On a table the plan creates: the diff writes its constraints in CREATE TABLE, but a
        // caller may pass them apart.
        let changes = [Change::CreateTable(table("public", "t", vec![col("x", None)])), add_constraint("t", check_constraint())];
        let planned = plan_with(&changes, &lock_safe()).expect("plan");
        assert_eq!(planned.statements[1], "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0))");
        assert!(!planned.statements.iter().any(|s| s.contains("VALIDATE")), "{:?}", planned.statements);
    }

    #[test]
    fn set_not_null_runs_via_a_validated_check_only_with_the_policy() {
        let t = QualName::new("public", "t");
        let set_not_null = Change::SetNotNull { table: t.clone(), column: "x".into(), ancestors: vec![] };
        assert_eq!(
            plan(std::slice::from_ref(&set_not_null)).expect("plan").statements,
            ["ALTER TABLE public.t ALTER COLUMN x SET NOT NULL"]
        );

        let planned = plan_with(std::slice::from_ref(&set_not_null), &lock_safe()).expect("plan");
        assert_eq!(
            planned.statements,
            [
                "ALTER TABLE public.t ADD CONSTRAINT pgmig_not_null_x CHECK (x IS NOT NULL) NOT VALID",
                "ALTER TABLE public.t VALIDATE CONSTRAINT pgmig_not_null_x",
                "ALTER TABLE public.t ALTER COLUMN x SET NOT NULL",
                "ALTER TABLE public.t DROP CONSTRAINT pgmig_not_null_x",
            ]
        );
        // The check is committed before the scan; SET NOT NULL and the drop share a transaction.
        assert_eq!(planned.non_transactional, [1]);
        assert_eq!(
            planned.units(),
            [
                Unit { statements: 0..1, transactional: true },
                Unit { statements: 1..2, transactional: false },
                Unit { statements: 2..4, transactional: true },
            ]
        );

        // The sequence keeps the change's place: before the constraints added over the column.
        let changes = [add_constraint("t", check_constraint()), set_not_null];
        let planned = plan_with(&changes, &lock_safe()).expect("plan");
        assert_eq!(planned.statements.len(), 6, "{:?}", planned.statements);
        assert_eq!(planned.statements[2], "ALTER TABLE public.t ALTER COLUMN x SET NOT NULL");
        assert_eq!(planned.statements[4], "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0)) NOT VALID");

        // A partition's own column keeps the plain statement.
        let own = Change::SetNotNull { table: t.clone(), column: "x".into(), ancestors: vec![QualName::new("public", "p")] };
        assert_eq!(plan_with(&[own], &lock_safe()).expect("plan").statements, ["ALTER TABLE public.t ALTER COLUMN x SET NOT NULL"]);

        // On a table the plan creates.
        let changes = [
            Change::CreateTable(table("public", "t", vec![col("x", None)])),
            Change::SetNotNull { table: t.clone(), column: "x".into(), ancestors: vec![] },
        ];
        let planned = plan_with(&changes, &lock_safe()).expect("plan");
        assert!(
            planned.statements.last().is_some_and(|s| s == "ALTER TABLE public.t ALTER COLUMN x SET NOT NULL"),
            "{:?}",
            planned.statements
        );
        assert!(!planned.statements.iter().any(|s| s.contains("pgmig_not_null")), "{:?}", planned.statements);

        // On a partitioned parent the sequence runs too, uniformly: nothing in a SetNotNull says
        // the table is partitioned, so its plan must not depend on an unrelated change (pinned
        // here beside an AttachPartition of that parent, and as the sole change, where no other
        // change says so either).
        let set_not_null = Change::SetNotNull { table: t.clone(), column: "x".into(), ancestors: vec![] };
        let sequence = [
            "ALTER TABLE public.t ADD CONSTRAINT pgmig_not_null_x CHECK (x IS NOT NULL) NOT VALID",
            "ALTER TABLE public.t VALIDATE CONSTRAINT pgmig_not_null_x",
            "ALTER TABLE public.t ALTER COLUMN x SET NOT NULL",
            "ALTER TABLE public.t DROP CONSTRAINT pgmig_not_null_x",
        ];
        assert_eq!(plan_with(std::slice::from_ref(&set_not_null), &lock_safe()).expect("plan").statements, sequence);
        let attach = Change::AttachPartition {
            table: QualName::new("public", "c"),
            partition_of: pgmig_model::PartitionOf { parent: t.clone(), bound: "FOR VALUES FROM (1) TO (10)".into() },
            columns: vec![],
            ancestors: vec![],
        };
        let planned = plan_with(&[attach, set_not_null], &lock_safe()).expect("plan");
        assert_eq!(planned.statements[..4], sequence, "{:?}", planned.statements);
        assert_eq!(planned.statements[4], "ALTER TABLE public.t ATTACH PARTITION public.c FOR VALUES FROM (1) TO (10)");
    }

    #[test]
    fn no_validate_commits_between_the_drop_and_the_add_of_what_is_replaced() {
        let drop = |t: &str, c: Constraint| Change::DropConstraint { table: QualName::new("public", t), constraint: c, ancestors: vec![] };
        let set_not_null = || Change::SetNotNull { table: QualName::new("public", "t"), column: "x".into(), ancestors: vec![] };
        let validates = |changes: &[Change]| {
            let planned = plan_with(changes, &lock_safe()).expect("plan");
            planned.statements.iter().filter(|s| validates_constraint(s)).count()
        };
        // A replaced key, of the same table or another, and by a key of another name.
        assert_eq!(validates(&[drop("t", unique_key("t")), set_not_null(), add_constraint("t", unique_key("t"))]), 0);
        assert_eq!(validates(&[drop("u", unique_key("u")), set_not_null(), add_constraint("u", unique_key("u"))]), 0);
        let renamed = Constraint { name: "other_key".into(), ..unique_key("t") };
        assert_eq!(validates(&[drop("t", unique_key("t")), set_not_null(), add_constraint("t", renamed)]), 0);
        // A key only dropped, or only added, holds nothing together.
        assert_eq!(validates(&[drop("u", unique_key("u")), set_not_null()]), 1);
        assert_eq!(validates(&[set_not_null(), add_constraint("u", unique_key("u"))]), 1);
        // What a parent's change takes from a partition that has its own: a default, NOT NULL.
        let q = |t: &str| QualName::new("public", t);
        let default = |ancestors: Vec<QualName>| Change::SetDefault {
            table: q("c"),
            column: "y".into(),
            default: "1".into(),
            sequences: vec![],
            old_sequences: vec![],
            functions: vec![],
            ancestors,
        };
        let drop_default =
            Change::DropDefault { table: q("p"), column: "y".into(), sequences: vec![], functions: vec![], ancestors: vec![] };
        assert_eq!(validates(&[drop_default.clone(), set_not_null(), default(vec![q("p")])]), 0);
        assert_eq!(validates(&[drop_default, set_not_null()]), 1);
        let drop_not_null = Change::DropNotNull { table: q("p"), column: "y".into(), ancestors: vec![] };
        let own = Change::SetNotNull { table: q("c"), column: "y".into(), ancestors: vec![q("p")] };
        assert_eq!(validates(&[drop_not_null, set_not_null(), own]), 0);
        // A partition detached and another table attached in its place.
        let detach = Change::DetachPartition {
            table: q("p_old"),
            parent: q("p"),
            columns: vec![],
            inherited_indexes: vec![],
            inherited_constraints: vec![],
            ancestors: vec![],
            referenced: false,
        };
        let attach = |parent: &str| Change::AttachPartition {
            table: q("p_new"),
            partition_of: pgmig_model::PartitionOf { parent: q(parent), bound: "FOR VALUES FROM (1) TO (100)".into() },
            columns: vec![],
            ancestors: vec![],
        };
        assert_eq!(validates(&[detach.clone(), set_not_null(), attach("p")]), 0);
        assert_eq!(validates(&[detach.clone(), set_not_null(), attach("other")]), 1);
        // Another table attached to a new partition of `p`, which takes the place.
        let mut sub = table("public", "p_sub", vec![]);
        sub.partition_key = Some("RANGE (id)".into());
        sub.partition_of = Some(pgmig_model::PartitionOf { parent: q("p"), bound: "FOR VALUES FROM (1) TO (100)".into() });
        assert_eq!(validates(&[detach.clone(), Change::CreateTable(sub), set_not_null(), attach("p_sub")]), 0);
        // A check of a column replaced by its NOT NULL, whose own VALIDATE stays, and the reverse.
        let over = |columns: &[&str]| Constraint {
            name: "u_check".into(),
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            ..check_constraint()
        };
        let not_null = |column: &str| Change::SetNotNull { table: q("u"), column: column.into(), ancestors: vec![] };
        let planned = plan_with(&[drop("u", over(&["y"])), set_not_null(), not_null("y")], &lock_safe()).expect("plan");
        let validated: Vec<&String> = planned.statements.iter().filter(|s| validates_constraint(s)).collect();
        assert_eq!(validated, ["ALTER TABLE public.u VALIDATE CONSTRAINT pgmig_not_null_y"]);
        assert_eq!(validates(&[drop("u", over(&["y"])), set_not_null(), not_null("z")]), 2);
        let nullable = Change::DropNotNull { table: q("u"), column: "y".into(), ancestors: vec![] };
        let planned = plan_with(&[nullable, set_not_null(), add_constraint("u", over(&["y"]))], &lock_safe()).expect("plan");
        let validated: Vec<&String> = planned.statements.iter().filter(|s| validates_constraint(s)).collect();
        assert_eq!(validated, ["ALTER TABLE public.u VALIDATE CONSTRAINT u_check"]);
        // A check replaced by one of another name that shares a column with it.
        let wider = Constraint { name: "u_check2".into(), ..over(&["y", "z"]) };
        assert_eq!(validates(&[drop("u", over(&["y"])), set_not_null(), add_constraint("u", wider)]), 1);
        // The same for a domain.
        let domain_check = Change::DropDomainConstraint {
            domain: q("d"),
            constraint: pgmig_model::DomainConstraint {
                name: "d_check".into(),
                definition: "CHECK (VALUE IS NOT NULL)".into(),
                validated: true,
                comment: None,
                functions: vec![],
            },
        };
        assert_eq!(validates(&[domain_check, set_not_null(), Change::SetDomainNotNull { name: q("d") }]), 0);
        let using = |i: &str| ReplicaIdentity::Index(i.into());
        let identity = |from, to| Change::AlterReplicaIdentity { table: q("u"), from, to };
        // The limit of a type replaced by a check.
        let alter_type = |type_name: &str| Change::AlterColumnType {
            table: q("u"),
            column: "y".into(),
            type_name: type_name.into(),
            type_ref: None,
            old_type_ref: None,
            using: None,
            collation: None,
            partitions: vec![],
            no_cast_from: None,
        };
        assert_eq!(validates(&[alter_type("text"), set_not_null(), add_constraint("u", over(&["y"]))]), 1, "the check's own");
        assert_eq!(validates(&[alter_type("text"), set_not_null(), add_constraint("u", over(&["z"]))]), 2);
        // The uniqueness of a type or collation replaced by an index, and the reverse.
        let unique_index = |column: &str| pgmig_model::Index {
            name: "u_y_lower".into(),
            definition: "CREATE UNIQUE INDEX u_y_lower ON public.u USING btree (lower(y))".into(),
            unique: true,
            columns: vec![column.into()],
            comment: None,
            on_partitioned_table: false,
            functions: vec![],
        };
        let create =
            |column: &str| Change::CreateIndex { table: q("u"), index: unique_index(column), partitions: vec![], ancestors: vec![] };
        assert_eq!(validates(&[alter_type("text"), set_not_null(), create("y")]), 0);
        assert_eq!(validates(&[alter_type("text"), set_not_null(), create("z")]), 1);
        let drop_index = |column: &str| Change::DropIndex { table: q("u"), index: unique_index(column) };
        assert_eq!(replacing(&[], &[&drop_index("y"), &set_not_null(), &alter_type("citext")]), [false, true, false]);
        assert_eq!(replacing(&[], &[&drop_index("z"), &set_not_null(), &alter_type("citext")]), [false, false, false]);
        // A check replaced by an enum without the value, which waits for a view that goes, and the reverse.
        let recreate = |column: &str, preserve_default: bool| Change::RecreateEnum {
            name: q("mood"),
            from: vec!["a".into(), "c".into()],
            to: vec!["a".into()],
            columns: vec![EnumColumnUse {
                table: q("u"),
                column: column.into(),
                array: false,
                default: Some("'a'::public.mood".into()),
                preserve_default,
            }],
            constraints: vec![],
            indexes: vec![],
            comment: None,
        };
        let order = |changes: &[Change]| replacing(&[], &changes.iter().collect::<Vec<_>>());
        assert_eq!(order(&[drop("u", over(&["y"])), set_not_null(), recreate("y", true)]), [false, true, false]);
        assert_eq!(order(&[drop("u", over(&["y"])), set_not_null(), recreate("z", true)]), [false, false, false]);
        assert_eq!(order(&[recreate("y", true), set_not_null(), add_constraint("u", over(&["y"]))]), [false, true, false]);
        // A default that changes with the enum: the recreate drops it, a change of its own sets the new one.
        assert_eq!(order(&[recreate("y", false), set_not_null(), default(vec![])]), [false, true, false]);
        assert_eq!(order(&[recreate("y", true), set_not_null(), default(vec![])]), [false, false, false]);
        // A constraint that moves between a partition and its parent: a key up, a check down, a foreign key up.
        let key = |t: &str, column: &str| Constraint { columns: vec![column.into()], ..unique_key(t) };
        assert_eq!(validates(&[drop("c", key("c", "id")), set_not_null(), add_constraint("p", key("p", "id"))]), 0);
        assert_eq!(validates(&[drop("c", key("c", "id")), set_not_null(), add_constraint("p", key("p", "other"))]), 1);
        assert_eq!(validates(&[drop("p", over(&["y"])), set_not_null(), add_constraint("c", over(&["y"]))]), 1, "the check's own");
        let up = add_constraint("p", fkey("p", "pid", "r"));
        assert_eq!(validates(&[drop("c", fkey("c", "pid", "r")), set_not_null(), up]), 1, "the foreign key's own");
        // A key a table has from its parent once it is attached.
        assert_eq!(validates(&[drop("p_new", key("p_new", "id")), set_not_null(), attach("p")]), 0);
        // The primary key is the default replica identity until an index is.
        let pkey = || Constraint { name: "u_pkey".into(), kind: ConstraintKind::PrimaryKey, ..key("u", "id") };
        let to_index = identity(ReplicaIdentity::Default, using("b"));
        assert_eq!(validates(&[drop("u", pkey()), set_not_null(), to_index]), 0);
        // A check that moves between a domain and a column.
        let domain_check = |add: bool| {
            let constraint = pgmig_model::DomainConstraint {
                name: "d_check".into(),
                definition: "CHECK (VALUE > 0)".into(),
                validated: true,
                comment: None,
                functions: vec![],
            };
            if add {
                Change::AddDomainConstraint { domain: q("d"), constraint }
            } else {
                Change::DropDomainConstraint { domain: q("d"), constraint }
            }
        };
        assert_eq!(validates(&[domain_check(false), set_not_null(), add_constraint("u", over(&["y"]))]), 1, "the check's own");
        assert_eq!(validates(&[drop("u", over(&["y"])), set_not_null(), domain_check(true)]), 0);
        assert_eq!(validates(&[domain_check(false), set_not_null()]), 1);
        assert_eq!(validates(&[set_not_null(), domain_check(true)]), 1);
        // A foreign key replaced by one of another name over the same column.
        let old = || drop("u", fkey("u", "pid", "p"));
        let new = |column: &str| add_constraint("u", Constraint { name: "u_fk2".into(), ..fkey("u", column, "p") });
        assert_eq!(validates(&[old(), set_not_null(), new("pid")]), 1, "the new key's own");
        assert_eq!(validates(&[old(), set_not_null(), new("other")]), 2);
        // A check replaced by a foreign key, and the reverse: also of a domain, a type or an enum.
        let fk = |column: &str| fkey("u", column, "p");
        assert_eq!(validates(&[drop("u", over(&["y"])), set_not_null(), add_constraint("u", fk("y"))]), 1, "the new key's own");
        assert_eq!(validates(&[drop("u", over(&["y"])), set_not_null(), add_constraint("u", fk("z"))]), 2);
        assert_eq!(validates(&[drop("u", fk("y")), set_not_null(), add_constraint("u", over(&["y"]))]), 1, "the check's own");
        assert_eq!(validates(&[drop("u", fk("y")), set_not_null(), add_constraint("u", over(&["z"]))]), 2);
        assert_eq!(validates(&[drop("u", fk("y")), set_not_null(), domain_check(true)]), 0);
        assert_eq!(validates(&[domain_check(false), set_not_null(), add_constraint("u", fk("y"))]), 1, "the new key's own");
        assert_eq!(order(&[drop("u", fk("y")), set_not_null(), recreate("y", true)]), [false, true, false]);
        assert_eq!(order(&[drop("u", fk("y")), set_not_null(), alter_type("d")]), [false, true, false]);
        // The bound of a partition replaced by a check, and a type's limit replaced by the bound.
        let of = |column: &str| vec![column.to_owned()];
        let names = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
        let detach_of = |column: &str| Change::DetachPartition {
            table: q("u"),
            parent: q("p"),
            columns: of(column),
            inherited_indexes: vec![],
            inherited_constraints: vec![],
            ancestors: vec![],
            referenced: false,
        };
        assert_eq!(validates(&[detach_of("y"), set_not_null(), add_constraint("u", over(&["y"]))]), 1, "the check's own");
        assert_eq!(validates(&[detach_of("z"), set_not_null(), add_constraint("u", over(&["y"]))]), 2);
        let attach_of = |column: &str| Change::AttachPartition {
            table: q("u"),
            partition_of: pgmig_model::PartitionOf { parent: q("p"), bound: "FOR VALUES IN ('a')".into() },
            columns: of(column),
            ancestors: vec![],
        };
        assert_eq!(order(&[alter_type("text"), set_not_null(), attach_of("y")]), [false, true, false]);
        assert_eq!(order(&[alter_type("text"), set_not_null(), attach_of("z")]), [false, false, false]);
        // A default or identity that goes with the `NOT NULL` of its column, or before the column does.
        let drop_default =
            Change::DropDefault { table: q("u"), column: "y".into(), sequences: vec![], functions: vec![], ancestors: vec![] };
        let nullable = Change::DropNotNull { table: q("u"), column: "y".into(), ancestors: vec![] };
        assert_eq!(validates(&[drop_default.clone(), set_not_null(), nullable.clone()]), 0);
        assert_eq!(validates(&[drop_default.clone(), set_not_null()]), 1);
        assert_eq!(validates(&[set_not_null(), nullable.clone()]), 1);
        // The same for a domain, and between a domain and a column.
        let domain_default = || Change::DropDomainDefault { name: q("d"), functions: vec![] };
        let domain_nullable = || Change::DropDomainNotNull { name: q("d") };
        assert_eq!(validates(&[domain_default(), set_not_null(), domain_nullable()]), 0);
        assert_eq!(validates(&[domain_default(), set_not_null(), nullable]), 0);
        assert_eq!(validates(&[drop_default, set_not_null(), domain_nullable()]), 0);
        // A column that gets its `NOT NULL` or check before its default: its own scan is held too, because the
        // `NOT VALID` check already refuses a write that leaves the column out. Not for another column.
        let default_of = |column: &str| Change::SetDefault {
            table: q("u"),
            column: column.into(),
            default: "1".into(),
            sequences: vec![],
            old_sequences: vec![],
            functions: vec![],
            ancestors: vec![],
        };
        assert_eq!(order(&[not_null("y"), set_not_null(), default_of("y")]), [true, true, false]);
        assert_eq!(order(&[not_null("y"), set_not_null(), default_of("z")]), [false, false, false]);
        assert_eq!(order(&[add_constraint("u", over(&["y"])), default_of("y")]), [true, false]);
        assert_eq!(order(&[default_of("y"), not_null("y")]), [false, false]);
        // The same column's name in tables that each set it `NOT NULL`.
        assert_eq!(order(&[not_null("x"), set_not_null(), not_null("x")]), [false, false, false]);
        // The replica identity goes back to the default before it gets another index.
        let through_default =
            [identity(using("a"), ReplicaIdentity::Default), set_not_null(), identity(ReplicaIdentity::Default, using("b"))];
        assert_eq!(validates(&through_default), 0);
        // A new default and the declared row it can refer to, and a row that goes before the default that did.
        let row = || vec![vec![Some("a".to_owned())]];
        let insert =
            || Change::InsertRows { table: q("r"), columns: vec!["name".into()], rows: row(), overriding: false, left_with: vec![] };
        let delete = || Change::DeleteRows {
            table: q("r"),
            columns: vec!["name".into()],
            keys: row(),
            references: vec![],
            partitions: vec![],
            through_dropped: vec![],
        };
        let to_domain = Change::AlterColumnType {
            table: q("u"),
            column: "y".into(),
            type_name: "public.d".into(),
            type_ref: Some(q("d")),
            old_type_ref: None,
            using: None,
            collation: None,
            partitions: vec![],
            no_cast_from: None,
        };
        let new_domain_default = || Change::SetDomainDefault { name: q("d"), default: "1".into(), functions: vec![] };
        assert_eq!(validates(&[default_of("y"), set_not_null(), insert()]), 0);
        assert_eq!(validates(&[new_domain_default(), set_not_null(), insert()]), 0);
        assert_eq!(order(&[to_domain, set_not_null(), insert()]), [false, true, false]);
        assert_eq!(order(&[delete(), set_not_null(), default_of("y")]), [false, true, false]);
        assert_eq!(order(&[default_of("y"), set_not_null(), delete()]), [false, false, false]);
        // A `NOT NULL`, check or type too: the default of its column can read the row in a function. Not once the row
        // is there.
        assert_eq!(validates(&[set_not_null(), insert()]), 0);
        assert_eq!(order(&[add_constraint("u", over(&["y"])), insert()]), [true, false]);
        assert_eq!(order(&[alter_type("text"), set_not_null(), insert()]), [false, true, false]);
        assert_eq!(order(&[insert(), set_not_null()]), [false, false]);
        // A default that becomes null before its column, or the domain of it, is not `NOT NULL`.
        let nullable = |column: &str| Change::DropNotNull { table: q("u"), column: column.into(), ancestors: vec![] };
        assert_eq!(order(&[default_of("y"), set_not_null(), nullable("y")]), [false, true, false]);
        assert_eq!(order(&[default_of("y"), set_not_null(), nullable("z")]), [false, false, false]);
        assert_eq!(order(&[default_of("y"), set_not_null(), domain_nullable()]), [false, true, false]);
        assert_eq!(order(&[new_domain_default(), set_not_null(), domain_nullable()]), [false, true, false]);
        assert_eq!(order(&[new_domain_default(), set_not_null(), nullable("y")]), [false, true, false]);
        // A renamed table and the view that gets its old name, and a routine that names it.
        let rename = |from: &str| Change::RenameTable { from: q(from), to: "accounts".into() };
        assert_eq!(validates(&[rename("users"), set_not_null(), Change::CreateView(view_change("users", " SELECT 1 AS id;", &[]))]), 0);
        assert_eq!(validates(&[rename("other"), set_not_null(), Change::CreateView(view_change("users", " SELECT 1 AS id;", &[]))]), 1);
        assert_eq!(validates(&[rename("users"), set_not_null()]), 1);
        let function = || Routine {
            name: q("f"),
            args: vec![],
            result: Some("integer".into()),
            result_ref: None,
            language: "sql".into(),
            volatility: pgmig_model::Volatility::Volatile,
            strict: false,
            security_definer: false,
            leakproof: false,
            parallel_safety: pgmig_model::ParallelSafety::Unsafe,
            cost: "100".into(),
            rows: "0".into(),
            config: vec![],
            body: "SELECT 1".into(),
            sql_body: false,
            comment: None,
            dependencies: vec![],
            routine_dependencies: vec![],
        };
        let replace = || Change::ReplaceFunction { from: function(), to: function() };
        assert_eq!(validates(&[rename("users"), set_not_null(), replace()]), 0);
        // A replaced function and what fills or checks a column: a default or check can call it.
        assert_eq!(validates(&[set_not_null(), replace()]), 0);
        assert_eq!(order(&[replace(), set_not_null()]), [false, false]);
        assert_eq!(order(&[add_constraint("u", over(&["y"])), replace()]), [true, false]);
        assert_eq!(order(&[default_of("y"), set_not_null(), replace()]), [false, true, false]);
        assert_eq!(order(&[new_domain_default(), set_not_null(), replace()]), [false, true, false]);
        assert_eq!(order(&[replace(), set_not_null(), replace()]), [false, true, false]);
        // A changed default and a view replaced in place, whose check option can refuse it. Not a `NOT NULL` alone,
        // nor an option that refuses no row.
        let view = || view_change("v", " SELECT 1 AS id;", &[]);
        let replace_view = || Change::ReplaceView { from: view(), to: view() };
        let options = |set: &[&str], reset: &[&str]| Change::AlterViewOptions { view: q("v"), set: names(set), reset: names(reset) };
        assert_eq!(validates(&[default_of("y"), set_not_null(), replace_view()]), 0);
        assert_eq!(validates(&[default_of("y"), set_not_null(), options(&["check_option=local"], &[])]), 0);
        assert_eq!(validates(&[default_of("y"), set_not_null(), options(&[], &["check_option"])]), 0);
        assert_eq!(validates(&[default_of("y"), set_not_null(), options(&["security_barrier=true"], &[])]), 1);
        assert_eq!(validates(&[set_not_null(), replace_view()]), 1);
        assert_eq!(order(&[replace_view(), add_constraint("t", check_constraint()), replace()]), [false, true, false]);
        // A renamed column and the one that gets its old name.
        let rename_column = Change::RenameColumn { table: q("u"), from: "y".into(), to: "z".into() };
        let add_column = |column: &str| Change::AddColumn { table: q("u"), column: col(column, None) };
        let after = |changes: &[Change]| replacing(&[&rename_column], &changes.iter().collect::<Vec<_>>());
        assert_eq!(after(&[set_not_null(), add_column("y")]), [true, false]);
        assert_eq!(after(&[set_not_null(), add_column("w")]), [false, false]);
        // A replaced check is dropped and added in one transaction, then validated.
        let replaced = [drop("t", check_constraint()), add_constraint("t", check_constraint())];
        let planned = plan_with(&replaced, &lock_safe()).expect("plan");
        assert_eq!(planned.units().iter().map(|u| u.statements.clone()).collect::<Vec<_>>(), [0..2, 2..3], "{:?}", planned.statements);
        // Only the last of two replaced checks can be: validating the first would commit the drop of the second.
        let second = || Constraint { name: "t_x_check2".into(), ..check_constraint() };
        let both = [&replaced[..], &[drop("t", second()), add_constraint("t", second())]].concat();
        assert_eq!(validates(&both), 1);
    }

    #[test]
    fn a_skipped_lock_safe_change_takes_its_whole_sequence_with_it() {
        use pgmig_diff::ChangeKind;
        let changes = [
            add_constraint("t", check_constraint()),
            Change::SetNotNull { table: QualName::new("public", "t"), column: "x".into(), ancestors: vec![] },
            Change::CreateSchema("other".into()),
        ];
        // Skipping the constraint leaves no NOT VALID add and no VALIDATE behind.
        let (kept, skipped) = skip(&changes, &[ChangeKind::AddConstraint].into(), &lock_safe());
        assert_eq!(skipped.iter().map(ToString::to_string).collect::<Vec<_>>(), ["add_constraint public.t.t_x_check (policy)"]);
        let planned = plan_with(&kept, &lock_safe()).expect("plan");
        assert!(
            !planned.statements.iter().any(|s| s.contains("t_x_check") || s.contains("VALIDATE CONSTRAINT t")),
            "{:?}",
            planned.statements
        );
        assert!(planned.statements.iter().any(|s| s.contains("pgmig_not_null_x")), "{:?}", planned.statements);

        // Skipping the SET NOT NULL leaves no temporary check behind.
        let (kept, skipped) = skip(&changes, &[ChangeKind::SetNotNull].into(), &lock_safe());
        assert_eq!(skipped.iter().map(ToString::to_string).collect::<Vec<_>>(), ["set_not_null public.t.x (policy)"]);
        let planned = plan_with(&kept, &lock_safe()).expect("plan");
        assert!(!planned.statements.iter().any(|s| s.contains("pgmig_not_null")), "{:?}", planned.statements);
        assert_eq!(
            planned.statements,
            [
                "CREATE SCHEMA other",
                "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0)) NOT VALID",
                "ALTER TABLE public.t VALIDATE CONSTRAINT t_x_check",
            ]
        );

        // And nothing is skipped when the kinds are not skipped.
        assert_eq!(skip(&changes, &BTreeSet::new(), &lock_safe()).1, vec![]);
    }

    #[test]
    fn units_split_a_plan_at_commit_points_and_statements_outside_a_transaction() {
        let plan = |n: usize, commit_after: Option<usize>, non_transactional: &[usize]| Plan {
            statements: (0..n).map(|i| format!("SELECT {i}")).collect(),
            commit_after,
            non_transactional: non_transactional.to_vec(),
        };
        let tx = |r: std::ops::Range<usize>| Unit { statements: r, transactional: true };
        let outside = |i: usize| Unit { statements: i..i + 1, transactional: false };
        assert_eq!(plan(0, None, &[]).units(), []);
        assert_eq!(plan(3, None, &[]).units(), [tx(0..3)]);
        assert_eq!(plan(3, Some(0), &[]).units(), [tx(0..1), tx(1..3)]);
        // A commit point after the last statement ends nothing.
        assert_eq!(plan(3, Some(2), &[]).units(), [tx(0..3)]);
        assert_eq!(plan(1, Some(0), &[]).units(), [tx(0..1)]);
        assert_eq!(plan(3, None, &[1]).units(), [tx(0..1), outside(1), tx(2..3)]);
        assert_eq!(plan(3, None, &[0, 2]).units(), [outside(0), tx(1..2), outside(2)]);
        assert_eq!(plan(2, None, &[0, 1]).units(), [outside(0), outside(1)]);
        // An enum commit point next to a statement outside a transaction is one boundary.
        assert_eq!(plan(3, Some(0), &[1]).units(), [tx(0..1), outside(1), tx(2..3)]);
        assert_eq!(plan(4, Some(1), &[2]).units(), [tx(0..2), outside(2), tx(3..4)]);
        // Units cover every statement once, in order.
        for p in [plan(5, Some(1), &[2, 4]), plan(5, None, &[0]), plan(5, Some(3), &[])] {
            let covered: Vec<usize> = p.units().into_iter().flat_map(|u| u.statements).collect();
            assert_eq!(covered, (0..5).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_plan_with_a_concurrent_index_after_enum_values_has_three_kinds_of_boundary() {
        let add = add("ok", EnumPosition::End);
        let planned = plan_with(&[add, create_index("t", "t_idx"), Change::CreateSchema("s".into())], &concurrent()).expect("plan");
        assert_eq!(planned.commit_after, Some(0));
        assert_eq!(planned.units().len(), 3, "{:?}", planned.units());
        let sql = planned.to_sql();
        assert!(sql.contains(COMMIT_MARKER) && sql.contains(NO_TRANSACTION_MARKER), "{sql}");
    }

    #[test]
    fn to_sql_marks_statements_outside_a_transaction() {
        let plan = Plan {
            statements: vec![
                "ALTER TABLE t ADD x int".into(),
                "CREATE INDEX CONCURRENTLY i ON t (x)".into(),
                "COMMENT ON INDEX i IS 'c'".into(),
            ],
            commit_after: None,
            non_transactional: vec![1],
        };
        assert_eq!(
            plan.to_sql(),
            "ALTER TABLE t ADD x int;\n\
             -- Runs outside a transaction: Postgres refuses it inside one.\n\
             -- pgmig:notx\n\
             CREATE INDEX CONCURRENTLY i ON t (x);\n\
             COMMENT ON INDEX i IS 'c';\n"
        );
        let units = plan.units();
        assert_eq!(plan.unit_sql(&units[1]), "CREATE INDEX CONCURRENTLY i ON t (x);\n");
        // Without a statement outside a transaction the script is as it always was.
        let plain = Plan { non_transactional: vec![], ..plan };
        assert_eq!(plain.to_sql(), "ALTER TABLE t ADD x int;\nCREATE INDEX CONCURRENTLY i ON t (x);\nCOMMENT ON INDEX i IS 'c';\n");
    }

    #[test]
    fn plan_json_without_the_new_field_reads_as_before_and_is_left_out_when_empty() {
        let old = r#"{"statements":["CREATE INDEX i ON t (x)"],"commit_after":null}"#;
        let plan: Plan = serde_json::from_str(old).expect("old shape");
        assert_eq!(plan, Plan { statements: vec!["CREATE INDEX i ON t (x)".into()], commit_after: None, non_transactional: vec![] });
        assert_eq!(serde_json::to_string(&plan).expect("serialize"), old);

        let with = Plan { non_transactional: vec![0], ..plan };
        let json = serde_json::to_string(&with).expect("serialize");
        assert_eq!(json, r#"{"statements":["CREATE INDEX i ON t (x)"],"commit_after":null,"non_transactional":[0]}"#);
        assert_eq!(serde_json::from_str::<Plan>(&json).expect("deserialize"), with);
    }

    #[test]
    fn plan_json_with_a_bad_non_transactional_list_is_refused() {
        let read = |list: &str| {
            serde_json::from_str::<Plan>(&format!(r#"{{"statements":["a","b","c"],"commit_after":null,"non_transactional":{list}}}"#))
        };
        assert_eq!(read("[0,2]").expect("ascending").non_transactional, [0, 2]);
        assert!(read("[]").expect("empty").non_transactional.is_empty());
        for (list, message) in [
            ("[2,0]", "strictly ascending statement indexes, but 2 is followed by 0"),
            ("[1,1]", "strictly ascending statement indexes, but 1 is followed by 1"),
            ("[3]", "statement 3 does not exist (the plan has 3)"),
            ("[0,7]", "statement 7 does not exist"),
        ] {
            let err = read(list).expect_err(list).to_string();
            assert!(err.contains(message), "{list}: {err}");
        }
        // Other fields are still checked, and unknown ones refused.
        assert!(serde_json::from_str::<Plan>(r#"{"statements":[],"commit_after":null,"x":1}"#).is_err());
        // A plan built in code with the list out of order still lays out its units by statement.
        let plan = Plan { statements: vec!["a".into(), "b".into(), "c".into()], non_transactional: vec![2, 0], ..Plan::default() };
        let outside: Vec<bool> = plan.units().iter().map(|u| u.transactional).collect();
        assert_eq!(outside, [false, true, false]);
    }

    #[test]
    fn plan_options_json_without_the_new_field_reads_as_before() {
        let opts: PlanOptions = serde_json::from_str(r#"{"unqualified_schema":"app"}"#).expect("old shape");
        assert_eq!(opts, PlanOptions { unqualified_schema: Some("app".into()), ..PlanOptions::default() });
        let opts: PlanOptions = serde_json::from_str(r#"{"unqualified_schema":null,"concurrent_indexes":true}"#).expect("new shape");
        assert!(opts.concurrent_indexes);
        assert!(!opts.not_valid_constraints && !opts.set_not_null_via_check && !opts.matview_no_data);
        let opts: PlanOptions =
            serde_json::from_str(r#"{"unqualified_schema":null,"not_valid_constraints":true,"set_not_null_via_check":true}"#)
                .expect("lock-safe shape");
        assert!(opts.not_valid_constraints && opts.set_not_null_via_check);
        let opts: PlanOptions = serde_json::from_str(r#"{"unqualified_schema":null,"matview_no_data":true}"#).expect("no-data shape");
        assert!(opts.matview_no_data);
        assert_eq!(
            serde_json::to_string(&opts).expect("serialize"),
            r#"{"unqualified_schema":null,"concurrent_indexes":false,"if_exists":false,"cascade":false,"not_valid_constraints":false,"set_not_null_via_check":false,"matview_no_data":true}"#
        );
    }

    fn partition(name: &str, parent: &str, bound: &str) -> Table {
        let of = pgmig_model::PartitionOf { parent: QualName::new("public", parent), bound: bound.into() };
        Table { partition_of: Some(of), ..table("public", name, vec![]) }
    }

    fn partitioned(name: &str) -> Table {
        Table { partition_key: Some("RANGE (id)".into()), ..table("public", name, vec![col("id", None)]) }
    }

    /// `ADD COLUMN` on the parent would give the partition the parent's expression, or add what its own uses
    /// too late.
    #[test]
    fn a_partition_with_its_own_expression_is_created_after_the_columns_it_uses() {
        let generated = |e: &str| Some(GeneratedColumn { expression: e.into(), kind: GeneratedKind::Stored });
        let own = Column { generated: generated("(a * 7)"), ..col("b", None) };
        let create = Change::CreateTable(Table { columns: vec![own], ..partition("p_1", "p", "DEFAULT") });
        let add = |c: Column| Change::AddColumn { table: QualName::new("public", "p"), column: c };
        let statements = sql(&[
            create,
            add(col("a", None)),
            add(Column { generated: generated("(a * 2)"), ..col("b", None) }),
            add(col("unused", None)),
        ]);
        assert_eq!(
            statements,
            [
                "ALTER TABLE public.p ADD COLUMN a integer",
                "ALTER TABLE public.p ADD COLUMN b integer GENERATED ALWAYS AS ((a * 2)) STORED",
                "CREATE TABLE public.p_1 PARTITION OF public.p (\n    b GENERATED ALWAYS AS ((a * 7)) STORED\n) DEFAULT",
                "ALTER TABLE public.p ADD COLUMN unused integer",
            ]
        );
    }

    #[test]
    fn partitions_are_created_after_their_parent_and_dropped_before_it() {
        let (p, c, d) = (partitioned("p"), partition("c", "p", "FOR VALUES FROM (1) TO (10)"), partition("d", "p", "DEFAULT"));
        // A sub-partition: a partition that is partitioned.
        let s = Table { partition_key: Some("LIST (id)".into()), ..partition("s", "p", "FOR VALUES FROM (10) TO (20)") };
        let s1 = partition("s1", "s", "FOR VALUES IN (10)");
        let created = sql(&[
            Change::CreateTable(s1.clone()),
            Change::CreateTable(c.clone()),
            Change::CreateTable(s.clone()),
            Change::CreateTable(p.clone()),
            Change::CreateTable(d.clone()),
        ]);
        assert_eq!(
            created,
            [
                "CREATE TABLE public.p (\n    id integer\n) PARTITION BY RANGE (id)",
                "CREATE TABLE public.c PARTITION OF public.p FOR VALUES FROM (1) TO (10)",
                "CREATE TABLE public.s PARTITION OF public.p FOR VALUES FROM (10) TO (20) PARTITION BY LIST (id)",
                "CREATE TABLE public.s1 PARTITION OF public.s FOR VALUES IN (10)",
                "CREATE TABLE public.d PARTITION OF public.p DEFAULT",
            ]
        );
        let dropped = sql(&[drop_table(p), drop_table(s), drop_table(c), drop_table(s1)]);
        assert_eq!(dropped, ["DROP TABLE public.c", "DROP TABLE public.s1", "DROP TABLE public.s", "DROP TABLE public.p"]);
    }

    #[test]
    fn a_partition_with_constraints_of_its_own_writes_only_those() {
        let c = Table {
            constraints: vec![constraint("c_v", ConstraintKind::Check, "CHECK ((v > 0))", &["v"])],
            ..partition("c", "p", "DEFAULT")
        };
        assert_eq!(
            sql(&[Change::CreateTable(c)]),
            ["CREATE TABLE public.c PARTITION OF public.p (\n    CONSTRAINT c_v CHECK ((v > 0))\n) DEFAULT"]
        );
    }

    #[test]
    fn a_rebound_partition_is_detached_before_it_is_attached_again() {
        let (c, p) = (QualName::new("public", "c"), QualName::new("public", "p"));
        let columns = vec!["id".to_owned()];
        let of = pgmig_model::PartitionOf { parent: p.clone(), bound: "FOR VALUES FROM (1) TO (20)".into() };
        let changes = [
            Change::AttachPartition { table: c.clone(), partition_of: of, columns: columns.clone(), ancestors: vec![] },
            Change::DetachPartition {
                table: c,
                parent: p,
                columns,
                inherited_indexes: vec![],
                inherited_constraints: vec![],
                ancestors: vec![],
                referenced: false,
            },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.p DETACH PARTITION public.c",
                "ALTER TABLE public.p ATTACH PARTITION public.c FOR VALUES FROM (1) TO (20)"
            ]
        );
        // The two stay together under a policy.
        let kinds = [pgmig_diff::ChangeKind::DetachPartition].into_iter().collect();
        let (kept, skipped) = skip(&changes, &kinds, &PlanOptions::default());
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(skipped.len(), 2);
    }

    fn rebind(name: &str, bound: &str) -> [Change; 2] {
        let (table, parent, columns) = (QualName::new("public", name), QualName::new("public", "p"), vec!["id".to_owned()]);
        let partition_of = PartitionOf { parent: parent.clone(), bound: bound.into() };
        [
            Change::AttachPartition { table: table.clone(), partition_of, columns: columns.clone(), ancestors: vec![] },
            Change::DetachPartition {
                table,
                parent,
                columns,
                inherited_indexes: vec![],
                inherited_constraints: vec![],
                ancestors: vec![],
                referenced: false,
            },
        ]
    }

    #[test]
    fn partitions_leave_their_bounds_before_others_take_them() {
        let [attach_a, detach_a] = rebind("a", "FOR VALUES FROM (10) TO (20)");
        let [attach_b, detach_b] = rebind("b", "FOR VALUES FROM (0) TO (10)");
        let new = partition("n", "p", "FOR VALUES FROM (20) TO (30)");
        let old = partition("o", "p", "FOR VALUES FROM (20) TO (30)");
        // Another parent's partitions are not waited for.
        let other = partition("x", "q", "DEFAULT");
        let changes = [Change::CreateTable(new), attach_a, detach_a, attach_b, detach_b, drop_table(old), Change::CreateTable(other)];
        assert_eq!(
            sql(&changes),
            [
                "CREATE TABLE public.x PARTITION OF public.q DEFAULT",
                "ALTER TABLE public.p DETACH PARTITION public.a",
                "ALTER TABLE public.p DETACH PARTITION public.b",
                "DROP TABLE public.o",
                "CREATE TABLE public.n PARTITION OF public.p FOR VALUES FROM (20) TO (30)",
                "ALTER TABLE public.p ATTACH PARTITION public.a FOR VALUES FROM (10) TO (20)",
                "ALTER TABLE public.p ATTACH PARTITION public.b FOR VALUES FROM (0) TO (10)",
            ]
        );
    }

    /// The new partition's declared rows go before the parent's new constraint, which goes before the detach:
    /// the partition cannot also wait for that. Its bounds are free here, so the plan is right without it.
    #[test]
    fn a_partition_does_not_wait_for_bounds_when_that_is_a_cycle() {
        let [attach, detach] = rebind("a", "FOR VALUES FROM (0) TO (20)");
        let changes = [
            Change::CreateTable(partition("n", "p", "FOR VALUES FROM (20) TO (30)")),
            attach,
            detach,
            Change::InsertRows {
                table: QualName::new("public", "p"),
                columns: vec!["id".into()],
                rows: vec![vec![Some("25".into())]],
                overriding: false,
                left_with: vec![],
            },
            Change::AddConstraint {
                table: QualName::new("public", "p"),
                constraint: constraint("p_id", ConstraintKind::Check, "CHECK ((id > 0))", &["id"]),
            },
        ];
        assert_eq!(
            sql(&changes),
            [
                "CREATE TABLE public.n PARTITION OF public.p FOR VALUES FROM (20) TO (30)",
                "INSERT INTO public.p (id) VALUES\n    ('25')",
                "ALTER TABLE public.p ADD CONSTRAINT p_id CHECK ((id > 0))",
                "ALTER TABLE public.p DETACH PARTITION public.a",
                "ALTER TABLE public.p ATTACH PARTITION public.a FOR VALUES FROM (0) TO (20)",
            ]
        );
    }

    #[test]
    fn a_partitions_own_default_and_not_null_follow_its_ancestors_changes_to_the_column() {
        let (c, p1, p) = (QualName::new("public", "c"), QualName::new("public", "p1"), QualName::new("public", "p"));
        let seq = QualName::new("public", "s");
        // The diff's order: the partitions' own changes after the parents', shallower first. The
        // parent's default waits for its sequence, and its column changes run in earlier phases.
        let changes = [
            Change::SetDefault {
                table: p.clone(),
                column: "v".into(),
                default: "nextval('public.s'::regclass)".into(),
                sequences: vec![seq.clone()],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
            Change::DropNotNull { table: p.clone(), column: "w".into(), ancestors: vec![] },
            Change::SetDefault {
                table: p1.clone(),
                column: "v".into(),
                default: "7".into(),
                sequences: vec![],
                old_sequences: vec![],
                ancestors: vec![p.clone()],
                functions: Vec::new(),
            },
            Change::DropDefault {
                table: c.clone(),
                column: "v".into(),
                sequences: vec![],
                functions: vec![],
                ancestors: vec![p1.clone(), p.clone()],
            },
            Change::SetNotNull { table: c.clone(), column: "w".into(), ancestors: vec![p1.clone(), p.clone()] },
            Change::CreateSequence(sequence("s", "bigint", SequenceOptions::defaults("bigint", 1).expect("options"))),
        ];
        let statements = sql(&changes);
        assert_eq!(
            statements[1..],
            [
                "ALTER TABLE public.p ALTER COLUMN v SET DEFAULT nextval('public.s'::regclass)",
                "ALTER TABLE public.p ALTER COLUMN w DROP NOT NULL",
                "ALTER TABLE public.p1 ALTER COLUMN v SET DEFAULT 7",
                "ALTER TABLE public.c ALTER COLUMN v DROP DEFAULT",
                "ALTER TABLE public.c ALTER COLUMN w SET NOT NULL",
            ],
            "{statements:?}"
        );
        // The JSON leaves `ancestors` out when empty.
        let plain = serde_json::to_string(&changes[1]).expect("serialize");
        assert!(!plain.contains("ancestors"), "{plain}");
        let back: Change = serde_json::from_str(&serde_json::to_string(&changes[4]).expect("serialize")).expect("deserialize");
        assert_eq!(back, changes[4]);
    }

    #[test]
    fn a_rebound_partition_is_detached_after_its_parent_changes_and_a_detached_one_before() {
        let (c, p) = (QualName::new("public", "c"), QualName::new("public", "p"));
        let columns = vec!["id".to_owned(), "v".to_owned()];
        let of = pgmig_model::PartitionOf { parent: p.clone(), bound: "FOR VALUES FROM (1) TO (20)".into() };
        let detach = Change::DetachPartition {
            table: c.clone(),
            parent: p.clone(),
            columns: columns.clone(),
            inherited_indexes: vec![],
            inherited_constraints: vec![],
            ancestors: vec![],
            referenced: false,
        };
        let attach = Change::AttachPartition {
            table: c.clone(),
            partition_of: of.clone(),
            columns: [columns.clone(), vec!["w".into()]].concat(),
            ancestors: vec![],
        };
        // The parent's changes, which reach the partition while it is attached.
        let parent = [
            Change::AddColumn { table: p.clone(), column: col("w", None) },
            Change::SetNotNull { table: p.clone(), column: "v".into(), ancestors: vec![] },
            Change::DropColumn {
                table: p.clone(),
                column: "x".into(),
                type_ref: None,
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
            Change::AddConstraint { table: p.clone(), constraint: constraint("p_v", ConstraintKind::Check, "CHECK ((v > 0))", &["v"]) },
            Change::DropIndex { table: p.clone(), index: index("p", "p_v_idx", "(v)", &["v"]) },
        ];
        let parent_sql = sql(&parent);
        let rebound = sql(&[vec![attach.clone(), detach.clone()], parent.to_vec()].concat());
        assert_eq!(rebound[..parent.len()], parent_sql[..], "{rebound:?}");
        assert_eq!(
            rebound[parent.len()..],
            [
                "ALTER TABLE public.p DETACH PARTITION public.c",
                "ALTER TABLE public.p ATTACH PARTITION public.c FOR VALUES FROM (1) TO (20)"
            ]
        );
        // Detached to stand alone, the partition leaves before the parent changes.
        let detached = sql(&[parent.to_vec(), vec![detach.clone()]].concat());
        assert_eq!(detached[0], "ALTER TABLE public.p DETACH PARTITION public.c");
        assert_eq!(detached[1..], parent_sql[..]);
        // Detached to be dropped, it leaves after them, and after the foreign keys that go.
        let mut gone = table("public", "c", vec![]);
        gone.partition_of = Some(of.clone());
        let mut fk = constraint("o_fk", ConstraintKind::ForeignKey, "FOREIGN KEY (p_id) REFERENCES p(id)", &["p_id"]);
        fk.references = Some(pgmig_model::References { table: p.clone(), columns: vec!["id".into()], constraint: None });
        let key = Change::DropConstraint { table: QualName::new("public", "a"), constraint: fk, ancestors: vec![] };
        let drop = Change::DropTable { table: gone, owned_sequences: vec![], ancestors: vec![] };
        let dropped = sql(&[vec![drop, detach.clone()], parent.to_vec(), vec![key]].concat());
        assert_eq!(dropped[dropped.len() - 2..], ["ALTER TABLE public.p DETACH PARTITION public.c", "DROP TABLE public.c"], "{dropped:?}");
        // Attached, it joins once the parent has changed and it has its parent's checks.
        let check =
            Change::AddConstraint { table: c.clone(), constraint: constraint("p_v", ConstraintKind::Check, "CHECK ((v > 0))", &["v"]) };
        let attached = sql(&[vec![attach, check], parent.to_vec()].concat());
        assert_eq!(attached.last().map(String::as_str), Some("ALTER TABLE public.p ATTACH PARTITION public.c FOR VALUES FROM (1) TO (20)"));
        assert!(attached.contains(&"ALTER TABLE public.c ADD CONSTRAINT p_v CHECK ((v > 0))".to_owned()), "{attached:?}");
    }

    #[test]
    fn a_table_is_attached_after_its_columns_match_and_detached_before_they_change() {
        let (c, p) = (QualName::new("public", "c"), QualName::new("public", "p"));
        let columns = vec!["id".to_owned()];
        let of = pgmig_model::PartitionOf { parent: p.clone(), bound: "DEFAULT".into() };
        let attach = Change::AttachPartition { table: c.clone(), partition_of: of, columns: columns.clone(), ancestors: vec![] };
        let add = Change::AddColumn { table: c.clone(), column: col("id", None) };
        let not_null = Change::SetNotNull { table: c.clone(), column: "id".into(), ancestors: vec![] };
        assert_eq!(
            sql(&[attach, not_null.clone(), add]),
            [
                "ALTER TABLE public.c ADD COLUMN id integer",
                "ALTER TABLE public.c ALTER COLUMN id SET NOT NULL",
                "ALTER TABLE public.p ATTACH PARTITION public.c DEFAULT"
            ]
        );
        let detach = Change::DetachPartition {
            table: c.clone(),
            parent: p.clone(),
            columns,
            inherited_indexes: vec![],
            inherited_constraints: vec![],
            ancestors: vec![],
            referenced: false,
        };
        let drop_parent_column = Change::DropColumn {
            table: p.clone(),
            column: "id".into(),
            type_ref: None,
            sequences: vec![],
            owned_sequences: vec![],
            functions: vec![],
            partitions: vec![],
            not_null_names: vec![],
        };
        let drop_parent = drop_table(partitioned("p"));
        assert_eq!(
            sql(&[drop_parent, drop_parent_column, not_null, detach]),
            [
                "ALTER TABLE public.p DETACH PARTITION public.c",
                "ALTER TABLE public.c ALTER COLUMN id SET NOT NULL",
                "ALTER TABLE public.p DROP COLUMN id",
                "DROP TABLE public.p"
            ]
        );
    }

    #[test]
    fn unsupported_partition_changes_fail_the_plan_naming_the_table() {
        let change =
            Change::UnsupportedPartitionChange { name: QualName::new("public", "p"), detail: "the partitioning cannot change".into() };
        assert_eq!(plan(&[change]), Err(Error::Unsupported(vec!["table public.p: the partitioning cannot change".into()])));
    }

    #[test]
    fn an_index_on_a_partitioned_table_is_built_on_its_partitions_too() {
        let i = pgmig_model::Index {
            definition: "CREATE INDEX p_x_idx ON ONLY public.p USING btree (x)".into(),
            on_partitioned_table: true,
            functions: Vec::new(),
            ..index("p", "p_x_idx", "(x)", &["x"])
        };
        assert_eq!(
            sql(&[Change::CreateIndex { table: QualName::new("public", "p"), index: i, partitions: Vec::new(), ancestors: Vec::new() }]),
            ["CREATE INDEX p_x_idx ON public.p USING btree (x)"]
        );
    }

    fn one(change: Change, if_exists: bool, cascade: bool) -> String {
        let opts = PlanOptions { if_exists, cascade, ..PlanOptions::default() };
        let mut statements = plan_with(&[change], &opts).expect("plan").statements;
        assert_eq!(statements.len(), 1, "{statements:?}");
        statements.remove(0)
    }

    #[test]
    fn if_exists_and_cascade_apply_to_the_statements_that_take_them() {
        let t = QualName::new("public", "t");
        let pair = pgmig_model::Composite { name: QualName::new("public", "pair"), attributes: vec![], comment: None };
        let unique = constraint("t_x_key", pgmig_model::ConstraintKind::Unique, "UNIQUE (x)", &["x"]);
        let cases: Vec<(Change, [&str; 4])> = vec![
            (Change::CreateSchema("app".into()), ["CREATE SCHEMA app", "CREATE SCHEMA IF NOT EXISTS app", "", ""]),
            (
                Change::DropSchema("app".into()),
                ["DROP SCHEMA app", "DROP SCHEMA IF EXISTS app", "DROP SCHEMA app CASCADE", "DROP SCHEMA IF EXISTS app CASCADE"],
            ),
            (
                Change::CreateTable(table("public", "t", vec![])),
                ["CREATE TABLE public.t ()", "CREATE TABLE IF NOT EXISTS public.t ()", "", ""],
            ),
            (
                Change::CreateTable(partition("p", "t", "FOR VALUES IN (1)")),
                [
                    "CREATE TABLE public.p PARTITION OF public.t FOR VALUES IN (1)",
                    "CREATE TABLE IF NOT EXISTS public.p PARTITION OF public.t FOR VALUES IN (1)",
                    "",
                    "",
                ],
            ),
            (
                drop_table(table("public", "t", vec![])),
                [
                    "DROP TABLE public.t",
                    "DROP TABLE IF EXISTS public.t",
                    "DROP TABLE public.t CASCADE",
                    "DROP TABLE IF EXISTS public.t CASCADE",
                ],
            ),
            (
                Change::CreateSequence(sequence("s", "bigint", opts("bigint", 1))),
                ["CREATE SEQUENCE public.s", "CREATE SEQUENCE IF NOT EXISTS public.s", "", ""],
            ),
            (
                Change::DropSequence(sequence("s", "bigint", opts("bigint", 1))),
                [
                    "DROP SEQUENCE public.s",
                    "DROP SEQUENCE IF EXISTS public.s",
                    "DROP SEQUENCE public.s CASCADE",
                    "DROP SEQUENCE IF EXISTS public.s CASCADE",
                ],
            ),
            (
                Change::DropEnum(mood(&["a"])),
                [
                    "DROP TYPE app.mood",
                    "DROP TYPE IF EXISTS app.mood",
                    "DROP TYPE app.mood CASCADE",
                    "DROP TYPE IF EXISTS app.mood CASCADE",
                ],
            ),
            (
                Change::DropCompositeType(pair.clone()),
                [
                    "DROP TYPE public.pair",
                    "DROP TYPE IF EXISTS public.pair",
                    "DROP TYPE public.pair CASCADE",
                    "DROP TYPE IF EXISTS public.pair CASCADE",
                ],
            ),
            (
                Change::DropDomain(domain("public", "d", "integer", None)),
                [
                    "DROP DOMAIN public.d",
                    "DROP DOMAIN IF EXISTS public.d",
                    "DROP DOMAIN public.d CASCADE",
                    "DROP DOMAIN IF EXISTS public.d CASCADE",
                ],
            ),
            (
                Change::AddColumn { table: t.clone(), column: col("x", None) },
                ["ALTER TABLE public.t ADD COLUMN x integer", "ALTER TABLE public.t ADD COLUMN IF NOT EXISTS x integer", "", ""],
            ),
            (
                Change::DropColumn {
                    table: t.clone(),
                    column: "x".into(),
                    type_ref: None,
                    sequences: vec![],
                    owned_sequences: vec![],
                    functions: vec![],
                    partitions: vec![],
                    not_null_names: vec![],
                },
                [
                    "ALTER TABLE public.t DROP COLUMN x",
                    "ALTER TABLE public.t DROP COLUMN IF EXISTS x",
                    "ALTER TABLE public.t DROP COLUMN x CASCADE",
                    "ALTER TABLE public.t DROP COLUMN IF EXISTS x CASCADE",
                ],
            ),
            (
                Change::DropConstraint { table: t.clone(), constraint: unique.clone(), ancestors: vec![] },
                [
                    "ALTER TABLE public.t DROP CONSTRAINT t_x_key",
                    "ALTER TABLE public.t DROP CONSTRAINT IF EXISTS t_x_key",
                    "ALTER TABLE public.t DROP CONSTRAINT t_x_key CASCADE",
                    "ALTER TABLE public.t DROP CONSTRAINT IF EXISTS t_x_key CASCADE",
                ],
            ),
            (
                Change::DropAttribute { composite: pair.name.clone(), attribute: "b".into(), type_ref: None },
                [
                    "ALTER TYPE public.pair DROP ATTRIBUTE b",
                    "ALTER TYPE public.pair DROP ATTRIBUTE IF EXISTS b",
                    "ALTER TYPE public.pair DROP ATTRIBUTE b",
                    "ALTER TYPE public.pair DROP ATTRIBUTE IF EXISTS b",
                ],
            ),
            (
                create_index("t", "t_i"),
                ["CREATE INDEX t_i ON public.t USING btree (x)", "CREATE INDEX IF NOT EXISTS t_i ON public.t USING btree (x)", "", ""],
            ),
            (
                drop_index("t", "t_i"),
                [
                    "DROP INDEX public.t_i",
                    "DROP INDEX IF EXISTS public.t_i",
                    "DROP INDEX public.t_i CASCADE",
                    "DROP INDEX IF EXISTS public.t_i CASCADE",
                ],
            ),
        ];
        for (change, [plain, ie, casc, both]) in cases {
            assert_eq!(one(change.clone(), false, false), plain);
            assert_eq!(one(change.clone(), true, false), ie);
            // Create statements have no CASCADE: the same as without it.
            assert_eq!(one(change.clone(), false, true), if casc.is_empty() { plain } else { casc });
            assert_eq!(one(change, true, true), if both.is_empty() { ie } else { both });
        }
    }

    #[test]
    fn statements_without_an_if_not_exists_form_are_left_alone() {
        let t = QualName::new("public", "t");
        let unchanged = [
            Change::CreateEnum(mood(&["a"])),
            Change::CreateDomain(domain("public", "d", "integer", None)),
            Change::AddConstraint {
                table: t,
                constraint: constraint("t_x_check", pgmig_model::ConstraintKind::Check, "CHECK ((x > 0))", &["x"]),
            },
        ];
        for change in unchanged {
            assert_eq!(one(change.clone(), true, true), one(change, false, false));
        }
    }

    #[test]
    fn concurrent_indexes_take_if_exists_but_not_cascade() {
        let opts = PlanOptions { concurrent_indexes: true, if_exists: true, cascade: true, ..PlanOptions::default() };
        let planned = plan_with(&[create_index("t", "t_new"), drop_index("t", "t_old")], &opts).expect("plan");
        assert_eq!(
            planned.statements,
            ["DROP INDEX CONCURRENTLY IF EXISTS public.t_old", "CREATE INDEX CONCURRENTLY IF NOT EXISTS t_new ON public.t USING btree (x)"]
        );
        // A plain drop in the transaction (the table goes too) keeps CASCADE.
        let t = table("public", "t", vec![]);
        let with_table = Table { indexes: vec![index("t", "t_i", "(x)", &["x"])], ..t };
        let planned = plan_with(&[drop_table(with_table)], &opts).expect("plan");
        assert_eq!(planned.statements, ["DROP TABLE IF EXISTS public.t CASCADE"]);
    }

    #[test]
    fn plan_options_json_reads_if_exists_and_cascade() {
        let opts: PlanOptions = serde_json::from_str(r#"{"unqualified_schema":null,"if_exists":true,"cascade":true}"#).expect("shape");
        assert!(opts.if_exists && opts.cascade && !opts.concurrent_indexes);
    }
    #[test]
    fn table_and_column_attribute_statements() {
        let t = QualName::new("public", "t");
        let ddl = |changes: &[Change]| sql(changes);
        assert_eq!(ddl(&[Change::SetTablePersistence { table: t.clone(), unlogged: true }]), ["ALTER TABLE public.t SET UNLOGGED"]);
        assert_eq!(ddl(&[Change::SetTablePersistence { table: t.clone(), unlogged: false }]), ["ALTER TABLE public.t SET LOGGED"]);
        assert_eq!(
            ddl(&[Change::AlterTableOptions {
                table: t.clone(),
                set: vec!["fillfactor=70".into()],
                reset: vec!["autovacuum_enabled".into()],
            }]),
            ["ALTER TABLE public.t SET (fillfactor=70), RESET (autovacuum_enabled)"]
        );
        assert_eq!(
            ddl(&[Change::AlterReplicaIdentity { table: t.clone(), from: Default::default(), to: ReplicaIdentity::Full }]),
            ["ALTER TABLE public.t REPLICA IDENTITY FULL"]
        );
        assert_eq!(
            ddl(&[Change::AlterReplicaIdentity {
                table: t.clone(),
                from: ReplicaIdentity::Full,
                to: ReplicaIdentity::Index("t_id_idx".into()),
            }]),
            ["ALTER TABLE public.t REPLICA IDENTITY USING INDEX t_id_idx"]
        );
        assert_eq!(
            ddl(&[Change::SetColumnStorage { table: t.clone(), column: "c".into(), storage: StorageMode::External }]),
            ["ALTER TABLE public.t ALTER COLUMN c SET STORAGE EXTERNAL"]
        );
        assert_eq!(
            ddl(&[Change::SetColumnCompression {
                table: t.clone(),
                column: "c".into(),
                compression: Some(pgmig_model::ColumnCompression::Lz4),
            }]),
            ["ALTER TABLE public.t ALTER COLUMN c SET COMPRESSION lz4"]
        );
        assert_eq!(
            ddl(&[Change::SetColumnCompression { table: t.clone(), column: "c".into(), compression: None }]),
            ["ALTER TABLE public.t ALTER COLUMN c SET COMPRESSION default"]
        );
        assert_eq!(
            ddl(&[Change::AlterColumnType {
                table: t.clone(),
                column: "c".into(),
                type_name: "text".into(),
                type_ref: None,
                old_type_ref: None,
                using: None,
                collation: Some(QualName::new("pg_catalog", "C")),
                partitions: vec![],
                no_cast_from: None,
            }]),
            ["ALTER TABLE public.t ALTER COLUMN c TYPE text COLLATE pg_catalog.\"C\""]
        );
    }

    #[test]
    fn a_new_table_prints_its_attributes() {
        let mut c = col("c", None);
        c.type_name = "text".into();
        c.collation = Some(QualName::new("pg_catalog", "C"));
        c.generated = Some(GeneratedColumn { expression: "(a + 1)".into(), kind: GeneratedKind::Stored });
        let mut t = table("public", "t", vec![c]);
        t.unlogged = true;
        t.reloptions = vec!["fillfactor=70".into()];
        assert_eq!(
            sql(&[Change::CreateTable(t)]),
            [
                "CREATE UNLOGGED TABLE public.t (\n    c text COLLATE pg_catalog.\"C\" GENERATED ALWAYS AS ((a + 1)) STORED\n) WITH (fillfactor=70)"
            ]
        );
    }

    #[test]
    fn replica_identity_using_an_index_is_ordered_around_the_index() {
        let t = QualName::new("public", "t");
        let idx = index("t", "t_id_idx", "(id)", &["id"]);
        let set = Change::AlterReplicaIdentity {
            table: t.clone(),
            from: ReplicaIdentity::Default,
            to: ReplicaIdentity::Index("t_id_idx".into()),
        };
        let create = Change::CreateIndex { table: t.clone(), index: idx.clone(), partitions: Vec::new(), ancestors: Vec::new() };
        // Even when the diff lists the identity change first, the index is created before it.
        assert_eq!(
            sql(&[set.clone(), create.clone()]),
            ["CREATE INDEX t_id_idx ON public.t USING btree (id)", "ALTER TABLE public.t REPLICA IDENTITY USING INDEX t_id_idx",]
        );
        // Dropping the index waits for the identity to stop using it.
        let reset = Change::AlterReplicaIdentity {
            table: t.clone(),
            from: ReplicaIdentity::Index("t_id_idx".into()),
            to: ReplicaIdentity::Default,
        };
        let drop = Change::DropIndex { table: t.clone(), index: idx.clone() };
        assert_eq!(sql(&[drop.clone(), reset.clone()]), ["ALTER TABLE public.t REPLICA IDENTITY DEFAULT", "DROP INDEX public.t_id_idx"]);
        // Replacing the index resets the identity before the drop, then sets it after the create.
        let set_again =
            Change::AlterReplicaIdentity { table: t, from: ReplicaIdentity::Default, to: ReplicaIdentity::Index("t_id_idx".into()) };
        assert_eq!(
            sql(&[set_again, drop, reset, create]),
            [
                "ALTER TABLE public.t REPLICA IDENTITY DEFAULT",
                "DROP INDEX public.t_id_idx",
                "CREATE INDEX t_id_idx ON public.t USING btree (id)",
                "ALTER TABLE public.t REPLICA IDENTITY USING INDEX t_id_idx",
            ]
        );
    }

    fn expression_change(kind: GeneratedKind) -> Change {
        let g = |e: &str| GeneratedColumn { expression: e.into(), kind };
        Change::SetExpression {
            table: QualName::new("public", "t"),
            column: "c".into(),
            from: g("(a + 1)"),
            to: g("(b + 1)"),
            old_columns: vec!["a".into()],
            columns: vec!["b".into()],
            old_functions: vec![],
            functions: vec![],
            ancestors: vec![],
        }
    }

    #[test]
    fn a_new_generated_expression_needs_a_version_that_can_change_it() {
        let on = |kind, version| plan_with(&[expression_change(kind)], &PlanOptions { server_version: version, ..PlanOptions::default() });
        for (kind, since) in [(GeneratedKind::Stored, 17), (GeneratedKind::Virtual, 18)] {
            let planned = on(kind, Some(since)).expect("plan");
            assert_eq!(planned.statements, ["ALTER TABLE public.t ALTER COLUMN c SET EXPRESSION AS ((b + 1))"]);
            let err = on(kind, Some(since - 1)).expect_err("too old").to_string();
            assert!(err.contains(&format!("Postgres {since} is the first")), "{err}");
            assert!(err.contains(&format!("the server is Postgres {}", since - 1)), "{err}");
            let err = on(kind, None).expect_err("unknown").to_string();
            assert!(err.contains(&format!("Postgres {since} is the first")) && err.contains("is not known"), "{err}");
        }
    }

    #[test]
    fn other_changes_to_a_generated_column_are_refused() {
        let g = |kind| Some(GeneratedColumn { expression: "(a + 1)".into(), kind });
        let (stored, virt) = (g(GeneratedKind::Stored), g(GeneratedKind::Virtual));
        for (from, to, why) in [
            (None, stored.clone(), "without dropping the column"),
            (stored.clone(), virt.clone(), "without dropping the column"),
            (virt, None, "without dropping the column"),
            (stored.clone(), stored, "while the type of the column, or of a column it uses, changes too"),
        ] {
            let change = Change::UnsupportedGeneratedChange { table: QualName::new("public", "t"), column: "c".into(), from, to };
            let opts = PlanOptions { server_version: Some(18), ..PlanOptions::default() };
            let err = plan_with(&[change], &opts).expect_err("unsupported").to_string();
            assert!(err.contains(why), "{err}");
        }
    }

    #[test]
    fn column_storage_and_compression_follow_the_column() {
        let t = QualName::new("public", "t");
        let c = col("c", None);
        let changes = [
            Change::SetColumnStorage { table: t.clone(), column: "c".into(), storage: StorageMode::Main },
            Change::SetColumnCompression { table: t, column: "c".into(), compression: None },
            Change::AddColumn { table: QualName::new("public", "t"), column: c },
        ];
        assert_eq!(
            sql(&changes),
            [
                "ALTER TABLE public.t ADD COLUMN c integer",
                "ALTER TABLE public.t ALTER COLUMN c SET STORAGE MAIN",
                "ALTER TABLE public.t ALTER COLUMN c SET COMPRESSION default",
            ]
        );
    }

    fn view_change(name: &str, definition: &str, deps: &[(&str, &[&str])]) -> View {
        View {
            name: QualName::new("public", name),
            definition: definition.into(),
            columns: vec![ViewColumn { name: "id".into(), type_name: "integer".into(), type_ref: None }],
            comment: None,
            options: ViewOptions::default(),
            dependencies: deps
                .iter()
                .map(|(n, cols)| Dependency { name: QualName::new("public", *n), columns: cols.iter().map(|c| (*c).to_owned()).collect() })
                .collect(),
            routine_dependencies: Vec::new(),
        }
    }

    fn mv_change(name: &str, definition: &str, populated: bool, indexes: Vec<pgmig_model::Index>) -> pgmig_model::MaterializedView {
        pgmig_model::MaterializedView {
            name: QualName::new("public", name),
            definition: definition.into(),
            columns: vec![ViewColumn { name: "id".into(), type_name: "integer".into(), type_ref: None }],
            comment: None,
            populated,
            reloptions: Vec::new(),
            indexes,
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        }
    }

    #[test]
    fn views_are_created_after_what_they_reference_and_dropped_before_it() {
        let t = table("public", "t", vec![col("id", None)]);
        let tv = Change::CreateTable(t.clone());
        let z = Change::CreateView(view_change("z", " SELECT id\n   FROM public.t;", &[("t", &["id"])]));
        let a = Change::CreateView(view_change("a", " SELECT id\n   FROM public.z;", &[("z", &["id"])]));
        // The diff's name order is wrong (a before z); dependencies order z before a.
        assert_eq!(
            sql(&[a.clone(), z.clone(), tv.clone()]),
            [
                "CREATE TABLE public.t (\n    id integer\n)",
                "CREATE VIEW public.z AS SELECT id\n   FROM public.t",
                "CREATE VIEW public.a AS SELECT id\n   FROM public.z",
            ]
        );
        // Drops run in reverse: the dependent view before what it uses, then the table.
        let drop_t = Change::DropTable { table: t, owned_sequences: vec![], ancestors: vec![] };
        assert_eq!(
            sql(&[
                drop_t,
                Change::DropView(view_change("z", " SELECT id\n   FROM public.t;", &[("t", &["id"])])),
                Change::DropView(view_change("a", " SELECT id\n   FROM public.z;", &[("z", &["id"])]))
            ]),
            ["DROP VIEW public.a", "DROP VIEW public.z", "DROP TABLE public.t"]
        );
    }

    #[test]
    fn view_create_replace_options_and_drop_statements() {
        let mut v = view_change("v", " SELECT 1 AS id;", &[]);
        v.options = ViewOptions { security_barrier: true, check_option: Some(pgmig_model::CheckOption::Local), ..Default::default() };
        assert_eq!(
            sql(&[Change::CreateView(v.clone())]),
            ["CREATE VIEW public.v WITH (security_barrier=true, check_option=local) AS SELECT 1 AS id"]
        );
        let mut replaced = v.clone();
        replaced.definition = " SELECT 2 AS id;".into();
        assert_eq!(
            sql(&[Change::ReplaceView { from: v.clone(), to: replaced }]),
            ["CREATE OR REPLACE VIEW public.v WITH (security_barrier=true, check_option=local) AS SELECT 2 AS id"]
        );
        assert_eq!(
            sql(&[Change::AlterViewOptions {
                view: v.name.clone(),
                set: vec!["security_invoker=true".into()],
                reset: vec!["security_barrier".into()],
            }]),
            ["ALTER VIEW public.v SET (security_invoker=true), RESET (security_barrier)"]
        );
        assert_eq!(sql(&[Change::DropView(v.clone())]), ["DROP VIEW public.v"]);
        let opts = PlanOptions { if_exists: true, cascade: true, ..PlanOptions::default() };
        assert_eq!(plan_with(&[Change::DropView(v)], &opts).expect("plan").statements, ["DROP VIEW IF EXISTS public.v CASCADE"]);
    }

    #[test]
    fn materialized_views_plan_with_data_no_data_indexes_and_comments() {
        let idx = index("mv", "mv_id_idx", "(id)", &["id"]);
        let unpopulated = mv_change("mv", " SELECT 1 AS id;", false, vec![]);
        assert_eq!(
            sql(&[Change::CreateMaterializedView(unpopulated.clone())]),
            ["CREATE MATERIALIZED VIEW public.mv AS SELECT 1 AS id WITH NO DATA"]
        );
        let mut populated = unpopulated.clone();
        populated.populated = true;
        populated.reloptions = vec!["fillfactor=70".into()];
        assert_eq!(
            sql(&[Change::CreateMaterializedView(populated.clone())]),
            ["CREATE MATERIALIZED VIEW public.mv WITH (fillfactor=70) AS SELECT 1 AS id WITH DATA"]
        );
        let opts = PlanOptions { matview_no_data: true, ..PlanOptions::default() };
        assert_eq!(
            plan_with(
                &[
                    Change::CreateMaterializedView(populated.clone()),
                    Change::CreateIndex { table: populated.name.clone(), index: idx.clone(), partitions: vec![], ancestors: vec![] }
                ],
                &opts
            )
            .expect("plan")
            .statements,
            [
                "CREATE MATERIALIZED VIEW public.mv WITH (fillfactor=70) AS SELECT 1 AS id WITH NO DATA",
                "CREATE INDEX mv_id_idx ON public.mv USING btree (id)",
            ]
        );
        assert_eq!(
            sql(&[
                Change::SetComment { target: CommentTarget::MaterializedView(populated.name.clone()), comment: Some("mat".into()) },
                Change::CreateMaterializedView(populated.clone()),
                Change::SetComment {
                    target: CommentTarget::Index { table: populated.name.clone(), name: idx.name.clone() },
                    comment: Some("by id".into())
                },
                Change::CreateIndex { table: populated.name.clone(), index: idx.clone(), partitions: vec![], ancestors: vec![] },
            ]),
            [
                "CREATE MATERIALIZED VIEW public.mv WITH (fillfactor=70) AS SELECT 1 AS id WITH DATA",
                "CREATE INDEX mv_id_idx ON public.mv USING btree (id)",
                "COMMENT ON MATERIALIZED VIEW public.mv IS 'mat'",
                "COMMENT ON INDEX public.mv_id_idx IS 'by id'",
            ]
        );
        assert_eq!(
            sql(&[
                Change::CreateMaterializedView(populated.clone()),
                Change::SetComment { target: CommentTarget::View(QualName::new("public", "v")), comment: Some("v".into()) },
                Change::CreateView(view_change("v", " SELECT 1 AS id;", &[])),
            ]),
            [
                "CREATE MATERIALIZED VIEW public.mv WITH (fillfactor=70) AS SELECT 1 AS id WITH DATA",
                "CREATE VIEW public.v AS SELECT 1 AS id",
                "COMMENT ON VIEW public.v IS 'v'",
            ]
        );
    }

    #[test]
    fn materialized_view_body_change_drops_indexes_before_the_view_and_recreates_them() {
        let idx = index("mv", "mv_id_idx", "(id)", &["id"]);
        let old = mv_change("mv", " SELECT id\n   FROM public.t;", true, vec![idx.clone()]);
        let new = mv_change("mv", " SELECT id + 1 AS id\n   FROM public.t;", true, vec![idx.clone()]);
        let changes = vec![
            Change::CreateIndex { table: new.name.clone(), index: idx.clone(), partitions: vec![], ancestors: vec![] },
            Change::CreateMaterializedView(new.clone()),
            Change::DropMaterializedView(old.clone()),
            Change::DropIndex { table: old.name.clone(), index: idx.clone() },
        ];
        assert_eq!(
            sql(&changes),
            [
                "DROP INDEX public.mv_id_idx",
                "DROP MATERIALIZED VIEW public.mv",
                "CREATE MATERIALIZED VIEW public.mv AS SELECT id + 1 AS id\n   FROM public.t WITH DATA",
                "CREATE INDEX mv_id_idx ON public.mv USING btree (id)",
            ]
        );
    }
}
