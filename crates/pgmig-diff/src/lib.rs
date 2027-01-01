//! `diff(a, b)`: the changes that turn model `a` into model `b`.
//!
//! # Enum values
//!
//! The catalog cannot say whether a value was renamed or dropped and another added, so the diff
//! follows one conservative rule. Comparing an enum's values in sort order:
//!
//! - the old values appear, in order, among the new ones: each new value is added at its position
//!   ([`Change::AddEnumValue`], left to right, `BEFORE` the first old value for a new first value
//!   and `AFTER` its predecessor otherwise);
//! - the same number of values, and exactly one position holds a different value that is not among
//!   the old ones: that value is renamed ([`Change::RenameEnumValue`]);
//! - anything else (a value removed, values reordered, a rename together with an addition) cannot
//!   be made in place: the planner recreates the type ([`Change::RecreateEnum`]): it creates the
//!   type again with the new values under a temporary name, converts the columns that use it (with
//!   their defaults, the constraints and indexes that cast to it, and the foreign keys touching a
//!   converted column on either side), drops the old type and
//!   renames the new one into place, after a pre-check that no row still holds a removed value.
//!   A use the conversion cannot carry — a domain over the type or a composite type's attribute of
//!   it that stays, or a partition's own column of it — is [`Change::UnsupportedEnumChange`], which
//!   the planner refuses and whose `detail` names the use.
//!
//! # Domains
//!
//! Domains are compared by base type and collation, default, `NOT NULL` and check constraints
//! (matched by name, by definition without `NOT VALID`, and by whether they are validated). A new
//! domain carries its validated checks in [`Change::CreateDomain`]; its `NOT VALID` ones follow as
//! [`Change::AddDomainConstraint`] (which `CREATE DOMAIN` would validate). A check that becomes
//! validated is [`Change::ValidateDomainConstraint`]; any other change to a check (its definition,
//! or validated becoming `NOT VALID`) drops it and adds it again.
//!
//! Postgres cannot change a domain's base type or collation in place, so the domain is dropped and
//! created again, which only works when nothing that stays uses it. When a table column, a
//! composite type's attribute or another domain keeps using it, the change is
//! [`Change::UnsupportedDomainChange`], which the planner refuses.
//!
//! # Composite types
//!
//! Composite types (`CREATE TYPE ... AS (...)`) are compared attribute by attribute, matched by
//! name (Postgres cannot reorder them, and adds new ones at the end), by type, collation and
//! comment ([`Change::AddAttribute`], [`Change::DropAttribute`], [`Change::AlterAttributeType`]).
//! Postgres refuses to change an attribute's type while a table column uses the composite type
//! (directly, in an array, or through a domain or another composite type): such a change is
//! [`Change::UnsupportedCompositeChange`], which the planner refuses. A column that stops using it
//! (dropped, or changing to an unrelated type) or starts using it (added, or changing to it) does
//! not block the change: [`Change::AlterAttributeType`] lists the types holding the composite type, so
//! the planner ends those uses before the change and starts the new ones after it. The exception is
//! a column that holds the composite type both before and after, such as one changing from the
//! composite type to a domain over it (or the reverse): no order ends the use, so that is
//! [`Change::UnsupportedCompositeChange`] too.
//!
//! # A type replaced by one of another kind
//!
//! An enum, a domain, a composite type and the row type of a table or view can have one another's
//! names. When the desired state has another kind of type under a name, the old one is dropped and
//! the new one created. As for a domain's base type, that only works when nothing that stays uses
//! it: otherwise there is also a [`Change::UnsupportedTypeChange`], which the planner refuses. A
//! column that keeps using it has no change of its own, since both types' names print the same.
//!
//! # Sequences
//!
//! Sequences are compared by type, options and `OWNED BY`, never by current value. A sequence
//! owned by a column that is dropped (or whose table is dropped) goes with it, so no
//! [`Change::DropSequence`] is emitted for it; the column or table drop lists it instead
//! (`owned_sequences`), so the planner runs what still uses it first. A `serial` column is its default plus its owned
//! sequence, both compared as they are stored. Identity columns compare `GENERATED ALWAYS` / `BY
//! DEFAULT` and their sequence's options ([`Change::AddIdentity`], [`Change::AlterIdentity`],
//! [`Change::DropIdentity`]). A column going from a `nextval` default to an identity, or back, gets
//! a new sequence, which goes on from the old one's position ([`Change::AddIdentity`]'s
//! `continues`, [`Change::DropIdentity`]'s `continued_by`) so the next insert does not repeat a
//! value. Not when the default is more than one plain `nextval` call, when the two count in
//! opposite directions, when one new sequence replaces several identities, or when the sequence of the
//! new default is there already: [`sequence_warnings`] reports the identities whose position is lost.
//!
//! # Constraints
//!
//! Constraints are compared by kind and printed definition (`pg_get_constraintdef`) and matched
//! by name within their table. A changed constraint is dropped and added again, with three
//! exceptions:
//!
//! - a foreign key whose definition differs only in `DEFERRABLE` / `INITIALLY DEFERRED` is
//!   altered in place ([`Change::AlterConstraint`]);
//! - when a table loses exactly one constraint and gains exactly one, of the same kind and with the
//!   same definition, the constraint is renamed ([`Change::RenameConstraint`]). Any other mix of
//!   names is a drop and an add. One that only goes and comes back for a function it calls does not count;
//! - a foreign key that stays the same but references a primary key, unique or exclusion
//!   constraint that is dropped (or dropped and added again) is dropped first and added again
//!   after: Postgres refuses to drop a constraint a foreign key uses;
//! - a foreign key that stays the same but has a column, or a referenced column, that changes type
//!   is dropped before the type change and added again after: Postgres cannot rebuild it.
//!
//! A new table carries its primary key, unique, check and exclusion constraints in
//! [`Change::CreateTable`]; its foreign keys (which may reference tables not created yet, or each
//! other), its `NOT VALID` constraints (which `CREATE TABLE` would validate) and those that call a function which uses a
//! table or view (it may use this table) follow as [`Change::AddConstraint`]. A dropped table's constraints go with it: [`Change::DropTable`]
//! lists them, except foreign keys to other dropped tables that reference it back (directly or
//! through others), which are dropped first ([`Change::DropConstraint`]) so the drops don't
//! depend on each other in a cycle, and foreign keys to a table that loses a partition, itself
//! included, which must be gone before the partition is dropped.
//!
//! # Indexes
//!
//! Indexes no constraint owns are compared by their printed definition (`pg_get_indexdef`) and
//! matched by name within their table. A changed index is dropped and created again
//! ([`Change::DropIndex`], [`Change::CreateIndex`]); the catalog cannot tell a renamed index from
//! one dropped and another created, so that is what a rename is too. An index whose column
//! changes type is rebuilt by Postgres and is not a change unless its definition prints
//! differently. A new table's indexes are created after it; a dropped table's go with it, and
//! [`Change::DropTable`] lists them. An index removed from a kept table is always dropped
//! explicitly, also when a column it uses is dropped (which would drop it implicitly): the drop
//! runs first. A foreign key that stays the same but references a unique index that is dropped
//! (or dropped and created again) is dropped first and added again after, as for a constraint.
//!
//! # Names of `NOT NULL` constraints
//!
//! Postgres 18 and later name them, as pgmem does; `CREATE TABLE` and `ADD COLUMN` write a name out when it
//! is not the one the server gives. When both models have the names ([`Model::names_not_null`]), a name that
//! differs is changed with [`Change::RenameNotNull`]: one left behind by a renamed table or column, a written
//! one, and after `SET NOT NULL` the server's. When another column's constraint still has the new name and
//! goes, or the two trade names, one is given a temporary name first ([`temporary_not_null_name`]). With
//! either server older than Postgres 18 the names are not compared; a column added with a name that another
//! constraint of its table may have is then given the server's.
//!
//! A partition's `NOT NULL` that is its parent's too is the parent's to rename, under whatever name. Postgres
//! renames a parent's together with its partitions', and refuses when one of them has it under another name
//! (a table attached with `NOT NULL` keeps its name), so while such a partition stays, the parent's keeps
//! its name as well. A new column, which the partitions and `INHERITS` children get too, is given the next free
//! name when a constraint of any of these keeps the one it is to have, or is given it by the plan. A name that
//! only the drop of its column frees is given to another by the next diff. A partition's own `NOT NULL` on a
//! generated column that is dropped and added again is set again, and renamed from the server's name.
//!
//! # Partitioning
//!
//! A partitioned table carries its partition key ([`Table::partition_key`]) and a partition its
//! parent and bound ([`Table::partition_of`]); a partition's model holds only what is its own,
//! not the columns, constraints and indexes it has from its parent. A new partitioned table or
//! partition is [`Change::CreateTable`] with them; a new partition's columns are those with a generated
//! expression of their own. A partition whose bound changes is detached
//! and attached again with the new bound ([`Change::DetachPartition`], [`Change::AttachPartition`]).
//! A partition that becomes a standalone table is detached, and then compared as the table it is
//! once detached: its parent's columns, checks and foreign keys are its own then, and so are its
//! copies of its parent's indexes and primary key, unique and exclusion constraints, under the
//! names the model has for them ([`Table::inherited`]). A copy the desired table has under another
//! name (the same definition) is renamed ([`Change::RenameIndex`], [`Change::RenameConstraint`]), as is a
//! `NOT NULL` that kept its parent's name ([`Change::RenameNotNull`]);
//! one it lacks is dropped. The detach names what the table has from its parent
//! ([`Change::DetachPartition`]), so those changes follow it. A standalone table that becomes a partition is first given its
//! parent's columns and checks (and keeps the constraints and indexes equal to its parent's, which
//! Postgres adopts), then attached. A dropped partition is [`Change::DropTable`]. Postgres refuses
//! that while a foreign key references a table it is a partition of (it keeps a copy of the key for
//! each partition), so when such a key stays or is added, a [`Change::DetachPartition`] goes first,
//! which fails while a referencing row needs the partition. A key that goes is dropped before the
//! partition, whatever its rows hold. A detach goes first too when a kept view or routine moves from the
//! dropped partition to a new or re-bound one of the same parent, which may take its bounds. A comment on a partition's column is the partition's own: it
//! is set with [`Change::SetComment`].
//!
//! A partition's own default and `NOT NULL` (those that differ from its parent's) are
//! [`Change::SetDefault`], [`Change::DropDefault`], [`Change::SetNotNull`] and
//! [`Change::DropNotNull`] on the partition, with its `ancestors`. Postgres applies a parent's
//! change to a column's default, `NOT NULL` or type to its partitions, and a new partition starts
//! with its parent's columns: the partition's changes are what is left to do after that, and run
//! after its ancestors' (so a partition keeping a default of its own while its parent's changes
//! sets it again). A table attached as a partition is given its own defaults and `NOT NULL` while
//! it stands alone, and keeps them. When a parent drops `NOT NULL`, a kept partition to be without
//! it drops it too: Postgres 18 keeps a partition's `NOT NULL` that is its own as well as its
//! parent's (from a table attached with it, or one set on the partition), Postgres 15 to 17 drop it
//! with the parent's, and the model cannot tell them apart.
//!
//! Postgres cannot change a table's partition key, or make a table partitioned or not, in place;
//! a partition's column cannot have another type than its parent's, nor lack `NOT NULL` when its
//! parent's has it. Those changes, a partition moving to another parent, and a detach from a table
//! with indexes or keys when the model lacks the partition's copies of them (a model read by an
//! older pgmig) are [`Change::UnsupportedPartitionChange`], which the planner refuses.
//!
//! # Views and materialized views
//!
//! Views are compared by their printed definition (`pg_get_viewdef(c.oid, true)`), columns,
//! options (`security_barrier`, `security_invoker`, `check_option`) and comment. Two servers may print
//! one view differently: `pgmig::same_views` settles that before the diff. A changed body
//! plans `CREATE OR REPLACE VIEW` when the existing columns keep their names and types and new
//! columns only appear at the end ([`ViewColumn::replaceable`]); otherwise, or when the view is in
//! the way of another change (see "Dependent objects"), it is dropped and created again, and its
//! comment is set again when it has one. An option change on an unchanged body is [`Change::AlterViewOptions`] (`ALTER VIEW ... SET/RESET`); a body change
//! carries the desired options in its `CREATE [OR REPLACE] VIEW ... WITH (...)`.
//!
//! Materialized views have no `CREATE OR REPLACE` in Postgres: a changed definition, column list
//! or storage options drops its indexes, drops the view, creates it again and recreates its
//! indexes and their comments. Their indexes are ordinary [`Index`]es on the materialized view's
//! schema and name ([`Change::CreateIndex`], [`Change::DropIndex`]) and are compared like table
//! indexes. `pg_matviews.ispopulated` selects `WITH [NO] DATA` when the view is created (or
//! `PlanOptions::matview_no_data` forces `WITH NO DATA`); it is data state, so a difference only
//! in it between two kept materialized views is not a schema change and does not enter the
//! fingerprint. Comments plan `COMMENT ON VIEW` / `COMMENT ON MATERIALIZED VIEW`.
//!
//! # Functions and procedures
//!
//! Routines are compared by signature (schema, name and input argument types), so overloads are
//! distinct objects. A function and a procedure with the same signature share that identity in
//! Postgres' `pg_proc`, so one becoming the other is a drop and create. A changed body, attribute
//! (language, volatility, strictness, security definer, leakproof, parallel safety, cost, rows,
//! `SET` options) or comment of a routine whose return type and argument list (modes and names)
//! are unchanged is [`Change::ReplaceFunction`] / [`Change::ReplaceProcedure`] (`CREATE OR
//! REPLACE`). When the return type, argument names or modes change, `CREATE OR REPLACE` is
//! refused by Postgres, so the routine is dropped and created again; a changed input argument type
//! is another signature, so the old one is dropped and the new one created. Comments plan
//! `COMMENT ON FUNCTION` / `COMMENT ON PROCEDURE`.
//!
//! # Dependent objects
//!
//! Postgres refuses to change a column's type while a view, a materialized view or a SQL-standard
//! function body uses the column, and to drop a view, function or type something uses. So a view or
//! routine both models have is dropped before such a change and created again after it, also when
//! it does not change itself: when it uses a column (or composite type attribute) whose type or
//! collation changes, an enum that is recreated, a domain, table, view or routine that is dropped
//! and created again, or another view or routine this drops. What it uses is what the catalog says
//! (`pg_depend`, `pg_rewrite`), what its columns, arguments and results are of, and the types a
//! view's printed definition casts to. A view of a partition uses the columns of the tables it is a
//! partition of, whose changes reach it.
//!
//! One whose new version can replace it (`CREATE OR REPLACE`), and uses nothing that is there only after
//! what it used is gone, is replaced before that goes instead. It keeps its grants, and what uses it (a
//! column default, a check, a column of a view's row type) can stay. This also decides for one that
//! moves off a table, domain or composite type dropped for good, which may itself use what is in the way.
//!
//! A sequence that goes while another relation takes its name is in the way like a dropped table. A
//! `serial` column that becomes an identity, or back, is not: the planner renames the old sequence
//! first and drops it last, and a view or routine that uses it is replaced in between, also when it
//! does not change itself, so that it uses the new one. A materialized view, which cannot be
//! replaced, is dropped and created again.
//!
//! Its comment, options and indexes are made again; a materialized view is filled again (see
//! `PlanOptions::matview_no_data`). Grants and what else is not in the model are lost with the
//! dropped object. Triggers and policies are not in the model yet.
//!
//! What a table, domain or materialized view calls a dropped function in goes before the function too, and is made
//! again after it when the desired state has it: column and domain defaults, checks, exclusion constraints,
//! indexes and generated columns. A generated column takes with it the views, indexes and constraints that use it, and the
//! foreign keys to those. Its values are computed again, it becomes the table's last column, and grants on
//! it are lost. One whose expression changes too is dropped and added again when the new expression also calls a
//! function that goes and comes back; otherwise its expression is changed in place ([`Change::SetExpression`]). A
//! partition key that calls the function is not modeled: Postgres refuses the drop.
//!
//! A dropped table's defaults, checks and indexes go with it, except one that calls a dropped function which uses other
//! objects (in a SQL-standard body, or as the type of an argument or the result). It is dropped first
//! ([`Change::DropDefault`], [`Change::DropConstraint`], [`Change::DropIndex`]): what the function uses may be the
//! table, or lead to it through other changes, and then the two drops would depend on each other in a cycle.
//!
//! # Extensions
//!
//! Extensions are compared by name and schema only — never by version
//! ([`pgmig_model::Extension::version`] says why: the version a shadow replay records is the
//! shadow's default, not a requirement the target can be planned to). The schema compares
//! through [`pgmig_model::extension_schema_key`]: the backend-default namespaces `public` and
//! `pg_catalog` are equal (each backend installs defaults in its own), any other schema
//! compares normally and a change to or from it is [`Change::AlterExtension`]. Objects an extension
//! owns are not in either model (see `pgmig_inspect`), so nothing here drops or recreates
//! them: creating an extension is one change, a schema change is [`Change::AlterExtension`],
//! and removing it is [`Change::DropExtension`], which drops what it owns with it. A modeled object
//! that uses the extension (a column of type `citext`) still names the type; the planner runs
//! extension creates and alters before the objects and drops an extension after the objects
//! that used it have stopped.
//!
//! # Type changes
//!
//! [`diff`] knows types only by their printed names, so it cannot tell whether Postgres converts
//! a column's values to the new type on its own (an assignment cast, as `integer` to `bigint`) or
//! needs `USING` (as `text` to `integer`). [`Change::AlterColumnType`] comes out of [`diff`] with
//! no `using`; [`add_casts`] takes the answer from the caller, who asks a server, and fills it in.
//! Where Postgres has no cast at all, values of one enum convert to another through `text`, and so do
//! those of a composite type to one with the same attributes (as when a type moves to another
//! schema); any other such change carries [`Change::AlterColumnType`]'s `no_cast_from`, and the
//! planner refuses it.
//! A type change that needs `USING` also drops the column's old default first and sets the new
//! one after (Postgres would have to convert the default too, and refuses when it cannot). So does
//! one from a type that is dropped, which the default may name.
//!
//! # Table and column attributes
//!
//! Tables compare `UNLOGGED`, storage parameters (`WITH (...)`, as sorted `reloptions` entries:
//! option order is not a difference) and replica identity (`DEFAULT`, `NOTHING`, `FULL` or
//! `USING INDEX`). A replica identity using an index is ordered after the index's creation and
//! before its drop ([`Change::AlterReplicaIdentity`]); when the index changes definition and stays
//! the replica identity, the identity is reset before the index is dropped and set again after it
//! is created.
//!
//! Columns compare collation (`COLLATE`), generated expressions, storage and compression. Changing
//! a column's collation is an `ALTER COLUMN ... TYPE <type> [COLLATE ...]` (folded into
//! [`Change::AlterColumnType`]). Storage and compression changes are [`Change::SetColumnStorage`]
//! and [`Change::SetColumnCompression`]; only non-default values are stored in the model, so an
//! unset storage mode plans `SET STORAGE` with the column type's default (the syntax portable to
//! Postgres 15, which has no `SET STORAGE DEFAULT`), and an unset compression plans
//! `SET COMPRESSION default`.
//!
//! A stored generated column that becomes a plain one keeps its values
//! ([`Change::DropExpression`]). A new expression of the same kind is [`Change::SetExpression`],
//! which the planner refuses for a server without it (Postgres 17 has it for stored columns, 18
//! for virtual ones). Both name the columns the expressions use, so they are ordered against
//! changes to those. Postgres can make none of the other changes in place, and they are
//! [`Change::UnsupportedGeneratedChange`]: a plain column that becomes generated, a change between
//! `STORED` and `VIRTUAL`, a virtual column that becomes a plain one, and a new expression along
//! with a new type of the column or of a column both expressions use. Virtual generated columns
//! (Postgres 18) are modeled, but pgmem records them as stored.
//!
//! Column order cannot be altered by Postgres: a diff never plans a rewrite. The tables whose
//! desired order differs from the order the target would have are reported by
//! [`column_order_warnings`].
//!
//! # Reference data
//!
//! A model holds no rows. Those of tables declared with `-- pgmig:data` are compared apart, by
//! [`diff_rows`], and their changes follow those of [`diff`] (see [`rows`]).
//!
//! # Serialization
//!
//! [`Change`], [`CommentTarget`] and [`EnumPosition`] are adjacently tagged: `{"kind": "<variant
//! in snake_case>", "data": <the variant's fields>}`, where `data` is an object for a variant with
//! named fields, the value for a variant with one (a newtype), and absent for one with none (`{"kind": "end"}`). Models' parts serialize as `pgmig_model` documents.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use pgmig_model::{
    Attribute, Column, ColumnCompression, Composite, Constraint, ConstraintKind, Domain, DomainConstraint, Enum, Extension,
    GeneratedColumn, Identity, Index, MaterializedView, Model, OwnedBy, PartitionOf, QualName, ReplicaIdentity, Routine, RoutineId,
    Sequence, SequenceOptions, StorageMode, Table, UserCast, View, ViewColumn, ViewOptions, extension_schema_key, inherited_index,
    quote_ident,
};

mod callers;
mod dropped_defaults;
mod generated;
mod not_null;
mod partitions;
mod recreate;
pub mod rename;
pub mod rows;

use callers::Dropped;

pub use generated::expression_names;
pub use not_null::{temporary_not_null_name, with_reachable_names};
pub use rename::{Rename, Resolution, Suggestion, resolve, suggest};
pub use rows::{ColumnValue, DataMode, DataSync, Row, Rows, ThroughDropped, WantedRows, deletes_cascade, diff_rows, dropped_foreign_keys};

/// An object that can carry a comment. New kinds (constraints, indexes) add a variant here, a
/// matching `Object` in the planner, and a comparison in [`diff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum CommentTarget {
    Schema(String),
    Table(QualName),
    Column {
        table: QualName,
        column: String,
    },
    /// A type that is not a table's row type (an enum, a domain or a composite type).
    Type(QualName),
    Sequence(QualName),
    /// A table constraint by its table and name.
    Constraint {
        table: QualName,
        name: String,
    },
    /// An index by its table and name (it is in the table's schema).
    Index {
        table: QualName,
        name: String,
    },
    /// A domain's check constraint by its domain and name.
    DomainConstraint {
        domain: QualName,
        name: String,
    },
    /// An attribute of a composite type.
    Attribute {
        composite: QualName,
        attribute: String,
    },
    /// A view by its name.
    View(QualName),
    /// A materialized view by its name.
    MaterializedView(QualName),
    /// A function by its signature.
    Function(RoutineId),
    /// A procedure by its signature.
    Procedure(RoutineId),
}

/// Where [`Change::AddEnumValue`] puts the new value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum EnumPosition {
    Before(String),
    After(String),
    /// After the last value (only used when the enum has no values yet).
    End,
}

/// A name that a new constraint of `table` cannot have: a `NOT NULL` of the table has it, or one of a partition or
/// child, which a constraint of the table can reach.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HeldName {
    pub table: QualName,
    pub name: String,
}

/// A column one [`Change::RecreateEnum`] converts to the recreated type: a column whose type is the
/// enum (or an array of it) in both models. `default` is the column's default as it was, dropped
/// before the conversion; `preserve_default` (the default does not change) sets it again after it,
/// where a changed default is left to its own [`Change::SetDefault`] or [`Change::DropDefault`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumColumnUse {
    pub table: QualName,
    pub column: String,
    /// An array column (`mood[]`): converted element by element, and checked for a removed value
    /// with `unnest`.
    pub array: bool,
    pub default: Option<String>,
    pub preserve_default: bool,
}

/// A constraint one [`Change::RecreateEnum`] drops before converting the columns and adds again
/// after the rename: it does not change, and its definition casts to the old type or it is a
/// foreign key touching a converted column on either side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumConstraintUse {
    pub table: QualName,
    pub constraint: Constraint,
}

/// An index one [`Change::RecreateEnum`] drops before converting the columns and creates again
/// after the rename: its definition casts to the old type and does not change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumIndexUse {
    pub table: QualName,
    pub index: Index,
}

/// A partition's copy of an index on its partitioned table (or on a partitioned ancestor): the
/// partition table, its immediate parent table, and the index as the catalog has it on the
/// partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionIndex {
    pub table: QualName,
    pub parent: QualName,
    pub index: Index,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Change {
    CreateSchema(String),
    DropSchema(String),
    /// The table with the constraints created with it (see the module doc).
    CreateTable(Table),
    /// `table` is the table as it was, so the planner sees what its columns referenced, with the
    /// constraints and defaults dropped with it (not those dropped first by a
    /// [`Change::DropConstraint`] or [`Change::DropDefault`]).
    /// `owned_sequences` are the sequences Postgres drops with it: those `OWNED BY` its columns
    /// that are not kept, and its identity columns' sequences. `ancestors` are the partitioned
    /// tables it is a partition of, directly or through others: a foreign key that references one
    /// must go, or the partition be detached, before the drop. Absent from older JSON, and left out
    /// of it when empty.
    DropTable {
        table: Table,
        owned_sequences: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// `CREATE VIEW ... AS <definition>` with the view's options. The view's comment follows as a
    /// [`Change::SetComment`].
    CreateView(View),
    /// `DROP VIEW`; the view as it was.
    DropView(View),
    /// `CREATE OR REPLACE VIEW`, when a body change keeps every existing column's name and type and
    /// only appends new columns at the end (see [`ViewColumn::replaceable`]); `from` is the view as
    /// it was, so the planner orders it against what the old definition referenced.
    ReplaceView {
        from: View,
        to: View,
    },
    /// `ALTER VIEW ... SET (...) / RESET (...)` for changed view options; `set` holds entries as
    /// `name=value` (`security_barrier=true`, `check_option=local`) and `reset` holds option names.
    AlterViewOptions {
        view: QualName,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        set: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reset: Vec<String>,
    },
    /// `CREATE MATERIALIZED VIEW ... AS <definition> WITH [NO] DATA` with the view's storage
    /// parameters (`reloptions`). Its indexes follow as [`Change::CreateIndex`]s and comments as
    /// [`Change::SetComment`]s.
    CreateMaterializedView(MaterializedView),
    /// `DROP MATERIALIZED VIEW`; the materialized view as it was, with its indexes.
    DropMaterializedView(MaterializedView),
    /// `CREATE FUNCTION` with its arguments, return type, attributes, `SET` options and body.
    CreateFunction(Routine),
    /// `DROP FUNCTION name(argtypes)`; the function as it was.
    DropFunction(Routine),
    /// `CREATE OR REPLACE FUNCTION` for a body, attribute or comment change when the return type
    /// and argument list are unchanged; `from` is the function as it was, for its dependencies.
    ReplaceFunction {
        from: Routine,
        to: Routine,
    },
    /// `CREATE PROCEDURE` with its arguments, attributes, `SET` options and body.
    CreateProcedure(Routine),
    /// `DROP PROCEDURE name(argtypes)`; the procedure as it was.
    DropProcedure(Routine),
    /// `CREATE OR REPLACE PROCEDURE` for a body, attribute or comment change when the argument
    /// list is unchanged.
    ReplaceProcedure {
        from: Routine,
        to: Routine,
    },
    AddColumn {
        table: QualName,
        column: Column,
    },
    /// `type_ref` and `sequences` (its default's) are the dropped column's; `owned_sequences` are
    /// the sequences Postgres drops with it (as for [`Change::DropTable`]). `functions` are those its default or
    /// generated expression calls. `partitions` are the partitions, in either state, whose column goes and comes
    /// back with it: given for a generated column dropped and added again (see the module doc, "Dependent
    /// objects"). `not_null_names`, given for such a column too, are the constraint names that its `NOT NULL` keeps
    /// from others until it goes. The three are absent from older JSON, and left out of it when empty.
    DropColumn {
        table: QualName,
        column: String,
        type_ref: Option<QualName>,
        sequences: Vec<QualName>,
        owned_sequences: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        functions: Vec<RoutineId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        partitions: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        not_null_names: Vec<HeldName>,
    },
    /// `type_ref` is the new type's, `old_type_ref` the replaced one's. `using` is the `USING`
    /// expression, when the old type has no assignment cast to the new one (see [`add_casts`]).
    /// `collation` is the column's new `COLLATE` when it has one different from its type's
    /// default; a change only to the collation is emitted with the same type name. Absent from
    /// older JSON, and left out of it when `None`. `no_cast_from` is the column's old type when
    /// nothing converts it to the new one (see [`add_casts`]); the planner reports it as an error.
    /// It is left out of JSON when `None`. `partitions` are the partitions of `table`, at any depth and in
    /// either state, whose column changes with it: a check or index of one can be in the way. Absent from older
    /// JSON, and left out of it when empty.
    AlterColumnType {
        table: QualName,
        column: String,
        type_name: String,
        type_ref: Option<QualName>,
        old_type_ref: Option<QualName>,
        using: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        collation: Option<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        partitions: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        no_cast_from: Option<String>,
    },
    /// `ancestors`, here and in [`Change::DropNotNull`], [`Change::SetDefault`] and
    /// [`Change::DropDefault`], are set when `table` is a partition and the change is to what its
    /// column has of its own (see the module doc, "Partitioning"): the tables it is a partition of,
    /// nearest first. Postgres applies their changes to the column to the partition too, so this
    /// change runs after them. Absent from older JSON, and left out of it when empty.
    SetNotNull {
        table: QualName,
        column: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    DropNotNull {
        table: QualName,
        column: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// `sequences` are the new default's ([`Column::default_sequences`]), `old_sequences` the
    /// replaced one's.
    SetDefault {
        table: QualName,
        column: String,
        default: String,
        sequences: Vec<QualName>,
        old_sequences: Vec<QualName>,
        /// The functions the new default calls ([`Column::default_functions`]); absent from older
        /// JSON, and left out of it when empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        functions: Vec<RoutineId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// `sequences` are the dropped default's. `functions` are those it calls, given when one of them or the
    /// table is dropped too (see the module doc, "Dependent objects"); absent from older JSON,
    /// and left out of it when empty.
    DropDefault {
        table: QualName,
        column: String,
        sequences: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        functions: Vec<RoutineId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// `ALTER TABLE ... ALTER COLUMN ... SET STORAGE <storage>`; `storage` is a concrete mode
    /// (the type's default when the desired state removes an explicit mode, for Postgres 15).
    SetColumnStorage {
        table: QualName,
        column: String,
        storage: StorageMode,
    },
    /// `ALTER TABLE ... ALTER COLUMN ... SET COMPRESSION <method>`; `None` is `default`.
    SetColumnCompression {
        table: QualName,
        column: String,
        compression: Option<ColumnCompression>,
    },
    /// `ALTER TABLE ... ALTER COLUMN ... SET EXPRESSION AS (...)`: a generated column of the same
    /// kind with another expression. Postgres 17 has it for stored columns (it computes every value
    /// again) and 18 for virtual ones; the planner refuses it for an older or unknown version.
    SetExpression {
        table: QualName,
        column: String,
        from: GeneratedColumn,
        to: GeneratedColumn,
        /// The table's columns the old expression uses, and those the new one does.
        old_columns: Vec<String>,
        columns: Vec<String>,
        /// The functions they call ([`Column::default_functions`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        old_functions: Vec<RoutineId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        functions: Vec<RoutineId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// `ALTER TABLE ... ALTER COLUMN ... DROP EXPRESSION`: a stored generated column becomes a plain
    /// one and keeps its values. `columns` and `functions` are those the expression uses.
    DropExpression {
        table: QualName,
        column: String,
        columns: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        functions: Vec<RoutineId>,
    },
    /// A change of a generated column that Postgres cannot make in place (see the module doc); the
    /// planner reports it as an error.
    UnsupportedGeneratedChange {
        table: QualName,
        column: String,
        from: Option<GeneratedColumn>,
        to: Option<GeneratedColumn>,
    },
    /// `ALTER TABLE ... SET UNLOGGED` / `SET LOGGED`.
    SetTablePersistence {
        table: QualName,
        unlogged: bool,
    },
    /// `ALTER TABLE ... SET (...) , RESET (...)` for changed, added and removed storage parameters
    /// (`reloptions`), entries as the server prints them (`fillfactor=70`); `reset` holds option
    /// names.
    AlterTableOptions {
        table: QualName,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        set: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reset: Vec<String>,
    },
    /// `ALTER TABLE ... REPLICA IDENTITY ...` from `from` to `to`; an index in either is the table's
    /// schema. `from` lets the planner order the change before the old index is dropped, `to`
    /// after the new index is created.
    AlterReplicaIdentity {
        table: QualName,
        from: ReplicaIdentity,
        to: ReplicaIdentity,
    },
    /// `ADD GENERATED ... AS IDENTITY` on an existing column; `type_name` is the column's type
    /// once the other changes have run.
    AddIdentity {
        table: QualName,
        column: String,
        type_name: String,
        identity: Identity,
        /// The sequence the column's dropped `nextval` default used: the identity goes on from its
        /// position, read when the plan runs. `None` when there is none to go on from (see the
        /// module doc).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continues: Option<ContinuedSequence>,
    },
    /// `SET GENERATED` and `SET <option>` for what changed. `type_changed` when the column's type
    /// changes too: Postgres may then reset the sequence's bounds, so both are set again.
    AlterIdentity {
        table: QualName,
        column: String,
        type_name: String,
        from: Identity,
        to: Identity,
        type_changed: bool,
    },
    /// `sequence` is the identity's sequence (dropped with it).
    DropIdentity {
        table: QualName,
        column: String,
        sequence: QualName,
        /// The new sequence of the column's new `nextval` default, created to go on from the
        /// identity's position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continued_by: Option<ContinuedSequence>,
    },
    /// Created without `OWNED BY`; a [`Change::SetSequenceOwner`] follows when it has one.
    CreateSequence(Sequence),
    DropSequence(Sequence),
    /// Type or options changed (`from` and `to` have the same name).
    AlterSequence {
        from: Sequence,
        to: Sequence,
    },
    /// `ALTER SEQUENCE ... OWNED BY`; `owned_by: None` is `OWNED BY NONE`.
    SetSequenceOwner {
        name: QualName,
        owned_by: Option<OwnedBy>,
        old: Option<OwnedBy>,
    },
    CreateEnum(Enum),
    DropEnum(Enum),
    AddEnumValue {
        name: QualName,
        value: String,
        position: EnumPosition,
    },
    RenameEnumValue {
        name: QualName,
        from: String,
        to: String,
    },
    /// The values changed by removing or reordering them, and a use of the type cannot be
    /// converted by recreating it (see the module doc): `detail` names the uses. The planner
    /// reports it as an error. Absent from older JSON, and left out of it when empty.
    UnsupportedEnumChange {
        name: QualName,
        from: Vec<String>,
        to: Vec<String>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
    },
    /// The values changed by removing or reordering them, planned by recreating the type (see the
    /// module doc): a type with the new values is created under a temporary name, the `columns`
    /// using the type (scalar or array) are converted to it, the old type is dropped and the new
    /// one renamed into place. `comment` is the type's comment in the desired state, set on the
    /// new type (the old type's goes with it). `constraints` and `indexes` are the objects that
    /// do not change and that the conversion cannot leave standing — those the server prints
    /// casting to the old type, and the foreign keys touching a converted column: they are
    /// dropped before the conversion and added again after it, under their old names.
    RecreateEnum {
        name: QualName,
        from: Vec<String>,
        to: Vec<String>,
        columns: Vec<EnumColumnUse>,
        constraints: Vec<EnumConstraintUse>,
        indexes: Vec<EnumIndexUse>,
        comment: Option<String>,
    },
    /// The domain with the check constraints created with it (see the module doc).
    CreateDomain(Domain),
    /// `DROP DOMAIN`; the domain as it was.
    DropDomain(Domain),
    /// `functions` are those the default calls; absent from older JSON, and left out of it when empty.
    SetDomainDefault {
        name: QualName,
        default: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        functions: Vec<RoutineId>,
    },
    /// `functions` are those the dropped default calls, given when one of them is dropped too; absent from older
    /// JSON, and left out of it when empty.
    DropDomainDefault {
        name: QualName,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        functions: Vec<RoutineId>,
    },
    SetDomainNotNull {
        name: QualName,
    },
    DropDomainNotNull {
        name: QualName,
    },
    /// `ALTER DOMAIN ... ADD CONSTRAINT`, `NOT VALID` when the constraint is not validated.
    AddDomainConstraint {
        domain: QualName,
        constraint: DomainConstraint,
    },
    /// `ALTER DOMAIN ... DROP CONSTRAINT`; `constraint` is the constraint as it was.
    DropDomainConstraint {
        domain: QualName,
        constraint: DomainConstraint,
    },
    /// `ALTER DOMAIN ... VALIDATE CONSTRAINT`.
    ValidateDomainConstraint {
        domain: QualName,
        name: String,
    },
    /// The base type (with its collation) changed from `from` to `to` while the objects
    /// `used_by` (`column public.t.c`, `attribute public.pair.a`, `domain public.d`) keep using
    /// the domain (see the module doc); the planner reports it as an error.
    UnsupportedDomainChange {
        name: QualName,
        from: String,
        to: String,
        used_by: Vec<String>,
    },
    /// The composite type with its attributes.
    CreateCompositeType(Composite),
    /// `DROP TYPE`; the composite type as it was.
    DropCompositeType(Composite),
    /// `ALTER TYPE ... ADD ATTRIBUTE`.
    AddAttribute {
        composite: QualName,
        attribute: Attribute,
    },
    /// `ALTER TYPE ... DROP ATTRIBUTE`; `type_ref` is the dropped attribute's.
    DropAttribute {
        composite: QualName,
        attribute: String,
        type_ref: Option<QualName>,
    },
    /// `ALTER TYPE ... ALTER ATTRIBUTE ... TYPE` to `type_name` with `collation`; `type_ref` is the
    /// new type's, `old_type_ref` the replaced one's. `holders` are the other types whose values
    /// hold the composite type, in either model: domains over it and composite types with an
    /// attribute of it, directly or through each other. Postgres refuses the change while a table
    /// column uses the composite type through any of them, so the planner runs what stops such a
    /// use before it and what starts one after it.
    AlterAttributeType {
        composite: QualName,
        attribute: String,
        type_name: String,
        collation: Option<QualName>,
        type_ref: Option<QualName>,
        old_type_ref: Option<QualName>,
        holders: Vec<QualName>,
    },
    /// An attribute's type (with its collation) changed from `from` to `to` while the table columns
    /// `used_by` use the composite type (see the module doc); the planner reports it as an error.
    UnsupportedCompositeChange {
        name: QualName,
        attribute: String,
        from: String,
        to: String,
        used_by: Vec<String>,
    },
    /// The type is of another kind in the desired state, `to` instead of `from` (`enum`, `domain`,
    /// `composite type`, `table`, `view`, `materialized view`), while the objects `used_by` (as in
    /// [`Change::UnsupportedDomainChange`]) keep using it (see the module doc); the planner reports
    /// it as an error.
    UnsupportedTypeChange {
        name: QualName,
        from: String,
        to: String,
        used_by: Vec<String>,
    },
    /// `ALTER TABLE ... ADD CONSTRAINT`.
    AddConstraint {
        table: QualName,
        constraint: Constraint,
    },
    /// `ALTER TABLE ... DROP CONSTRAINT`; `constraint` is the constraint as it was. `ancestors` are the
    /// partitioned tables `table` was a partition of, whose changes reach it too: some have to wait until
    /// the constraint is gone. Absent from older JSON, and left out of it when empty.
    DropConstraint {
        table: QualName,
        constraint: Constraint,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// `ALTER TABLE ... RENAME CONSTRAINT`; `to` is the renamed constraint.
    RenameConstraint {
        table: QualName,
        from: String,
        to: Constraint,
    },
    /// `ALTER TABLE ... RENAME CONSTRAINT` of the `NOT NULL` constraint of `column` (Postgres 18 and
    /// later; see the module doc).
    RenameNotNull {
        table: QualName,
        column: String,
        from: String,
        to: String,
    },
    /// `ALTER TABLE ... ALTER CONSTRAINT` to the deferrability of `to` (a foreign key).
    AlterConstraint {
        table: QualName,
        to: Constraint,
    },
    /// `CREATE INDEX` as the server printed it ([`Index::definition`]). For an index on a
    /// partitioned table, `partitions` lists its partitions' copies of it, shallowest first (see
    /// [`PartitionIndex`]); empty otherwise, and absent from older JSON. `ancestors` are the
    /// partitioned tables above a partition, whose column changes reach it: the index is created
    /// after them. Absent from older JSON, and left out of it when empty.
    CreateIndex {
        table: QualName,
        index: Index,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        partitions: Vec<PartitionIndex>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// `DROP INDEX`; `index` is the index as it was.
    DropIndex {
        table: QualName,
        index: Index,
    },
    /// `ALTER TABLE <parent> DETACH PARTITION <table>`. `columns` are the partition's (its
    /// parent's): the changes made to the table once it stands alone follow the detach.
    ///
    /// `inherited_indexes` and `inherited_constraints` name what a partition that stands alone
    /// once detached has from its parent: its copies of its parent's indexes
    /// ([`Table::inherited`]), and its copies of its parent's primary key, unique and exclusion
    /// constraints and its parent's checks and foreign keys. Postgres refuses to drop, rename or
    /// alter those on a partition, so the changes doing that follow the detach (and are left out
    /// with it). Empty for a partition attached again; absent from older JSON, and left out of it
    /// when empty.
    ///
    /// `ancestors` are the partitioned tables it is a partition of, `parent` included, as in
    /// [`Change::DropTable`]: rows declared on any of them can go to the partition that takes its place.
    ///
    /// `referenced`: a foreign key that stays references one of `ancestors`, so the detach fails while a
    /// referencing row needs the partition. Absent from older JSON, and left out of it when false.
    DetachPartition {
        table: QualName,
        parent: QualName,
        columns: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        inherited_indexes: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        inherited_constraints: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        referenced: bool,
    },
    /// `ALTER TABLE <parent> ATTACH PARTITION <table> <bound>`. `columns` are the partition's (its
    /// parent's): the changes that make the table's columns match go first. `ancestors` are the tables the parent is
    /// a partition of, directly or through others, whose checks the table must have too. Absent from older JSON, and
    /// left out of it when empty.
    AttachPartition {
        table: QualName,
        partition_of: PartitionOf,
        columns: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ancestors: Vec<QualName>,
    },
    /// A change to the table's partitioning that cannot be planned (see the module doc), said in
    /// `detail`; the planner reports it as an error.
    UnsupportedPartitionChange {
        name: QualName,
        detail: String,
    },
    /// `ALTER TABLE ... RENAME TO`, from a `-- pgmig:rename` hint (see [`rename`]). `to` is the new
    /// name, in `from`'s schema.
    RenameTable {
        from: QualName,
        to: String,
    },
    /// `ALTER TABLE ... RENAME COLUMN`. `table` is the table's name once the plan has renamed it.
    RenameColumn {
        table: QualName,
        from: String,
        to: String,
    },
    /// `ALTER TYPE ... RENAME TO` for an enum.
    RenameEnum {
        from: QualName,
        to: String,
    },
    /// `ALTER SEQUENCE ... RENAME TO`. `follows` is set when no `rename sequence` hint asks for it:
    /// the sequence is renamed because the table or column that owns it is (see [`rename`]), and
    /// it is the owner as the desired state names it. A policy that skips that rename skips this
    /// one with it.
    RenameSequence {
        from: QualName,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follows: Option<OwnedBy>,
    },
    /// `ALTER DOMAIN ... RENAME TO`.
    RenameDomain {
        from: QualName,
        to: String,
    },
    /// `ALTER TYPE ... RENAME TO` for a composite type.
    RenameCompositeType {
        from: QualName,
        to: String,
    },
    /// `ALTER INDEX ... RENAME TO`, an index no constraint owns. `table` is the table's name once
    /// the plan has renamed it, `from` and `to` the index's names, in the table's schema.
    RenameIndex {
        table: QualName,
        from: String,
        to: String,
    },
    /// `COMMENT ON ... IS <comment>`; `None` removes the comment. Never emitted for an object
    /// that is being dropped.
    SetComment {
        target: CommentTarget,
        comment: Option<String>,
    },
    /// `CREATE EXTENSION`.
    CreateExtension(Extension),
    /// `ALTER EXTENSION ... SET SCHEMA <schema>`: `from` and `to` have the same name and
    /// differ in schema. A version difference alone never emits this (see
    /// [`pgmig_model::Extension::version`]).
    AlterExtension {
        from: Extension,
        to: Extension,
    },
    /// `DROP EXTENSION`; the extension as it was. Its objects go with it.
    DropExtension(Extension),
    /// `INSERT` of declared rows the table lacks, in one statement (so they may reference each
    /// other). `overriding` is `OVERRIDING SYSTEM VALUE`. `left_with` are the partitions the plan drops or
    /// detaches from the table, which the insert follows: they hold some of the rows now, or could take a new one.
    /// Absent from older JSON. See [`rows`] for this and the next two.
    InsertRows {
        table: QualName,
        columns: Vec<String>,
        rows: Vec<Row>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overriding: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        left_with: Vec<QualName>,
    },
    /// `UPDATE` of the row with this key: the columns that differ from the declared row. `references`, `partitions`
    /// and `through_dropped` are as in [`Change::DeleteRows`], for the rows that the row can reference until it is
    /// updated: only through a foreign key over a column the update changes, and a table of the row's own partition
    /// tree counts too. They are empty when it changes no such column. `moves_out_of` are the partitions the plan drops
    /// or detaches from the table that hold the row now, innermost first: it would leave with them if they left before
    /// the update. All four are absent from older JSON.
    UpdateRow {
        table: QualName,
        key: Vec<ColumnValue>,
        set: Vec<ColumnValue>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        references: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        partitions: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        through_dropped: Vec<ThroughDropped>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        moves_out_of: Vec<QualName>,
    },
    /// `DELETE` of the rows with these values in `columns`, which no declared row has. `references` are the
    /// tables a deleted row can keep a row of: those its foreign keys reference in the desired state, and those
    /// whose deletes cascade to one of them, each with its partitions and the tables it is a partition of.
    /// `partitions` are the table's own. `through_dropped` are the tables more that it can keep a row of while a
    /// foreign key that the plan drops is still there. All three are absent from older JSON.
    DeleteRows {
        table: QualName,
        columns: Vec<String>,
        keys: Vec<Row>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        references: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        partitions: Vec<QualName>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        through_dropped: Vec<ThroughDropped>,
    },
}

/// Declares [`ChangeKind`] with one variant per [`Change`] variant, and its names.
macro_rules! change_kinds {
    ($($variant:ident => $name:literal,)*) => {
        /// What kind of change a [`Change`] is: one kind per variant, named like the variant's
        /// `kind` tag (snake_case). The names are stable: a diff policy lists them (`skip`).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum ChangeKind {
            $($variant,)*
        }

        impl ChangeKind {
            /// Every kind, in the order of [`Change`]'s variants.
            pub const ALL: &[ChangeKind] = &[$(ChangeKind::$variant,)*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(ChangeKind::$variant => $name,)*
                }
            }
        }

        impl Change {
            pub fn kind(&self) -> ChangeKind {
                match self {
                    $(Change::$variant { .. } => ChangeKind::$variant,)*
                }
            }
        }
    };
}

change_kinds! {
    CreateSchema => "create_schema",
    DropSchema => "drop_schema",
    CreateTable => "create_table",
    DropTable => "drop_table",
    CreateView => "create_view",
    DropView => "drop_view",
    ReplaceView => "replace_view",
    AlterViewOptions => "alter_view_options",
    CreateMaterializedView => "create_materialized_view",
    DropMaterializedView => "drop_materialized_view",
    CreateFunction => "create_function",
    DropFunction => "drop_function",
    ReplaceFunction => "replace_function",
    CreateProcedure => "create_procedure",
    DropProcedure => "drop_procedure",
    ReplaceProcedure => "replace_procedure",
    AddColumn => "add_column",
    DropColumn => "drop_column",
    AlterColumnType => "alter_column_type",
    SetNotNull => "set_not_null",
    DropNotNull => "drop_not_null",
    SetDefault => "set_default",
    DropDefault => "drop_default",
    SetColumnStorage => "set_column_storage",
    SetColumnCompression => "set_column_compression",
    SetExpression => "set_expression",
    DropExpression => "drop_expression",
    UnsupportedGeneratedChange => "unsupported_generated_change",
    SetTablePersistence => "set_table_persistence",
    AlterTableOptions => "alter_table_options",
    AlterReplicaIdentity => "alter_replica_identity",
    AddIdentity => "add_identity",
    AlterIdentity => "alter_identity",
    DropIdentity => "drop_identity",
    CreateSequence => "create_sequence",
    DropSequence => "drop_sequence",
    AlterSequence => "alter_sequence",
    SetSequenceOwner => "set_sequence_owner",
    CreateEnum => "create_enum",
    DropEnum => "drop_enum",
    AddEnumValue => "add_enum_value",
    RenameEnumValue => "rename_enum_value",
    UnsupportedEnumChange => "unsupported_enum_change",
    RecreateEnum => "recreate_enum",
    CreateDomain => "create_domain",
    DropDomain => "drop_domain",
    SetDomainDefault => "set_domain_default",
    DropDomainDefault => "drop_domain_default",
    SetDomainNotNull => "set_domain_not_null",
    DropDomainNotNull => "drop_domain_not_null",
    AddDomainConstraint => "add_domain_constraint",
    DropDomainConstraint => "drop_domain_constraint",
    ValidateDomainConstraint => "validate_domain_constraint",
    UnsupportedDomainChange => "unsupported_domain_change",
    CreateCompositeType => "create_composite_type",
    DropCompositeType => "drop_composite_type",
    AddAttribute => "add_attribute",
    DropAttribute => "drop_attribute",
    AlterAttributeType => "alter_attribute_type",
    UnsupportedCompositeChange => "unsupported_composite_change",
    UnsupportedTypeChange => "unsupported_type_change",
    AddConstraint => "add_constraint",
    DropConstraint => "drop_constraint",
    RenameConstraint => "rename_constraint",
    RenameNotNull => "rename_not_null",
    AlterConstraint => "alter_constraint",
    CreateIndex => "create_index",
    DropIndex => "drop_index",
    DetachPartition => "detach_partition",
    AttachPartition => "attach_partition",
    UnsupportedPartitionChange => "unsupported_partition_change",
    RenameTable => "rename_table",
    RenameColumn => "rename_column",
    RenameEnum => "rename_enum",
    RenameSequence => "rename_sequence",
    RenameDomain => "rename_domain",
    RenameCompositeType => "rename_composite_type",
    RenameIndex => "rename_index",
    SetComment => "set_comment",
    CreateExtension => "create_extension",
    AlterExtension => "alter_extension",
    DropExtension => "drop_extension",
    InsertRows => "insert_rows",
    UpdateRow => "update_row",
    DeleteRows => "delete_rows",
}

impl std::fmt::Display for ChangeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A name that is not a [`ChangeKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownKind(pub String);

impl std::fmt::Display for UnknownKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = ChangeKind::ALL.iter().map(|k| k.as_str()).collect();
        write!(f, "unknown kind of change {:?} (expected one of {})", self.0, names.join(", "))
    }
}

impl std::error::Error for UnknownKind {}

impl std::str::FromStr for ChangeKind {
    type Err = UnknownKind;

    fn from_str(s: &str) -> Result<ChangeKind, UnknownKind> {
        ChangeKind::ALL.iter().copied().find(|k| k.as_str() == s).ok_or_else(|| UnknownKind(s.to_owned()))
    }
}

impl Change {
    /// The object the change is about, as messages name it: `app` (a schema), `public.t` (a
    /// table, sequence or type), `public.t.c` (a column or attribute, or a constraint by its name),
    /// and for a comment its target's kind first (`column public.t.c`).
    pub fn object(&self) -> String {
        let col = |t: &QualName, c: &str| format!("{t}.{}", quote_ident(c));
        match self {
            Change::CreateSchema(s) | Change::DropSchema(s) => quote_ident(s),
            Change::CreateTable(t) | Change::DropTable { table: t, .. } => t.name.to_string(),
            Change::CreateView(v) | Change::DropView(v) => v.name.to_string(),
            Change::ReplaceView { to, .. } => to.name.to_string(),
            Change::AlterViewOptions { view, .. } => view.to_string(),
            Change::CreateMaterializedView(m) | Change::DropMaterializedView(m) => m.name.to_string(),
            Change::CreateFunction(r) | Change::DropFunction(r) | Change::CreateProcedure(r) | Change::DropProcedure(r) => {
                r.id().to_string()
            }
            Change::ReplaceFunction { to, .. } | Change::ReplaceProcedure { to, .. } => to.id().to_string(),
            Change::SetTablePersistence { table, .. }
            | Change::AlterTableOptions { table, .. }
            | Change::AlterReplicaIdentity { table, .. } => table.to_string(),
            Change::AddColumn { table, column } => col(table, &column.name),
            Change::DropColumn { table, column, .. }
            | Change::AlterColumnType { table, column, .. }
            | Change::SetNotNull { table, column, .. }
            | Change::DropNotNull { table, column, .. }
            | Change::SetDefault { table, column, .. }
            | Change::DropDefault { table, column, .. }
            | Change::SetColumnStorage { table, column, .. }
            | Change::SetColumnCompression { table, column, .. }
            | Change::SetExpression { table, column, .. }
            | Change::DropExpression { table, column, .. }
            | Change::UnsupportedGeneratedChange { table, column, .. }
            | Change::AddIdentity { table, column, .. }
            | Change::AlterIdentity { table, column, .. }
            | Change::DropIdentity { table, column, .. } => col(table, column),
            Change::CreateSequence(s) | Change::DropSequence(s) => s.name.to_string(),
            Change::AlterSequence { to, .. } => to.name.to_string(),
            Change::SetSequenceOwner { name, .. } => name.to_string(),
            Change::CreateEnum(e) | Change::DropEnum(e) => e.name.to_string(),
            Change::AddEnumValue { name, .. }
            | Change::RenameEnumValue { name, .. }
            | Change::UnsupportedEnumChange { name, .. }
            | Change::RecreateEnum { name, .. } => name.to_string(),
            Change::CreateDomain(d) | Change::DropDomain(d) => d.name.to_string(),
            Change::SetDomainDefault { name, .. }
            | Change::DropDomainDefault { name, .. }
            | Change::SetDomainNotNull { name }
            | Change::DropDomainNotNull { name }
            | Change::UnsupportedDomainChange { name, .. }
            | Change::UnsupportedTypeChange { name, .. } => name.to_string(),
            Change::AddDomainConstraint { domain, constraint } | Change::DropDomainConstraint { domain, constraint } => {
                col(domain, &constraint.name)
            }
            Change::ValidateDomainConstraint { domain, name } => col(domain, name),
            Change::CreateCompositeType(c) | Change::DropCompositeType(c) => c.name.to_string(),
            Change::AddAttribute { composite, attribute } => col(composite, &attribute.name),
            Change::DropAttribute { composite, attribute, .. } | Change::AlterAttributeType { composite, attribute, .. } => {
                col(composite, attribute)
            }
            Change::UnsupportedCompositeChange { name, attribute, .. } => col(name, attribute),
            Change::AddConstraint { table, constraint } | Change::DropConstraint { table, constraint, .. } => col(table, &constraint.name),
            Change::RenameConstraint { table, from, .. } | Change::RenameNotNull { table, from, .. } => col(table, from),
            Change::AlterConstraint { table, to } => col(table, &to.name),
            Change::CreateIndex { table, index, .. } | Change::DropIndex { table, index } => {
                QualName::new(table.schema.clone(), index.name.clone()).to_string()
            }
            Change::DetachPartition { table, .. } | Change::AttachPartition { table, .. } => table.to_string(),
            Change::InsertRows { table, .. } | Change::UpdateRow { table, .. } | Change::DeleteRows { table, .. } => table.to_string(),
            Change::UnsupportedPartitionChange { name, .. } => name.to_string(),
            Change::RenameTable { from, .. }
            | Change::RenameEnum { from, .. }
            | Change::RenameSequence { from, .. }
            | Change::RenameDomain { from, .. }
            | Change::RenameCompositeType { from, .. } => from.to_string(),
            Change::RenameColumn { table, from, .. } => col(table, from),
            Change::RenameIndex { table, from, .. } => QualName::new(table.schema.clone(), from.clone()).to_string(),
            Change::CreateExtension(e) | Change::DropExtension(e) => quote_ident(&e.name),
            Change::AlterExtension { to, .. } => quote_ident(&to.name),
            Change::SetComment { target, .. } => match target {
                CommentTarget::Schema(s) => format!("schema {}", quote_ident(s)),
                CommentTarget::Table(t) => format!("table {t}"),
                CommentTarget::Column { table, column } => format!("column {}", col(table, column)),
                CommentTarget::Type(t) => format!("type {t}"),
                CommentTarget::Sequence(s) => format!("sequence {s}"),
                CommentTarget::Constraint { table, name } => format!("constraint {}", col(table, name)),
                CommentTarget::Index { table, name } => format!("index {}", QualName::new(table.schema.clone(), name.clone())),
                CommentTarget::DomainConstraint { domain, name } => format!("domain constraint {}", col(domain, name)),
                CommentTarget::Attribute { composite, attribute } => format!("attribute {}", col(composite, attribute)),
                CommentTarget::View(v) => format!("view {v}"),
                CommentTarget::MaterializedView(m) => format!("materialized view {m}"),
                CommentTarget::Function(f) => format!("function {f}"),
                CommentTarget::Procedure(p) => format!("procedure {p}"),
            },
        }
    }
}

/// How Postgres converts a column of one type to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cast {
    /// On its own: `ALTER COLUMN ... TYPE` needs no `USING`.
    Assignment,
    /// With an explicit cast in `USING`.
    Explicit,
    /// It has no cast between the two.
    None,
}

/// The type a column changes from, for a caller of [`add_casts`] to ask a server that holds the
/// desired state about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CastFrom {
    /// A type by its printed name.
    Type(String),
    /// An enum the desired state does not have (or an array of it): any enum has the same casts.
    GoneEnum { array: bool },
    /// The same for a composite type.
    GoneComposite { array: bool },
}

/// Fills in `using` on the [`Change::AlterColumnType`]s of `diff(a, b)` whose old type has no
/// assignment cast to the new one. `cast(from, to)` answers that, `to` being a type name `b` prints;
/// the caller asks a server, and answers [`Cast::Explicit`] when it cannot tell, since `USING` is
/// valid for any change an explicit cast can make; or [`Cast::Assignment`] when that cast could cut values.
///
/// Such a change converts with `USING column::type`, or `USING column::text::type` where there is
/// no cast but the text of a value means the same in both types ([`through_text`]). The column's
/// default is dropped before it and set after (adding the [`Change::DropDefault`] and
/// [`Change::SetDefault`] the diff left out because the default did not change). A change that nothing
/// converts gets `no_cast_from`, which the planner refuses.
///
/// A cast only `a` has ([`Model::casts`]) counts too: the server holding `b` does not know it, since
/// pgmig does not manage casts, but the plan runs where it is.
///
/// The server's [`Cast::None`] refuses a change only between types pgmig manages: a type it does not
/// (a filter left it out, say) stays as the target has it, which need not be how `b`'s server has it.
///
/// A change with an assignment cast from a type `b` lacks has no `USING` either, but its default is
/// moved the same way: it may name the type, which is dropped after.
pub fn add_casts(mut changes: Vec<Change>, a: &Model, b: &Model, cast: &mut dyn FnMut(&CastFrom, &str) -> Cast) -> Vec<Change> {
    let b_original = b;
    // The models the diff compared (a table detached or attached as it stands alone).
    let prepared = partitions::prepare(a, b, &Dropped::default());
    let (a, b) = (&prepared.a, &prepared.b);
    let column = |m: &Model, table: &QualName, name: &str| m.tables.get(table).and_then(|t| t.column(name)).cloned();
    let mut extra = Vec::new();
    for change in &mut changes {
        let Change::AlterColumnType { table, column: name, type_name, using, no_cast_from, .. } = change else { continue };
        let (Some(old), Some(new)) = (column(a, table, name), column(b, table, name)) else { continue };
        let AskedType { from, gone, another } = cast_from(a, b, &old.type_name, old.type_ref.as_ref());
        let (old_type, new_type) = ((a, &*old.type_name, old.type_ref.as_ref()), (b, &*new.type_name, new.type_ref.as_ref()));
        let answer = match cast(&from, type_name) {
            // The server denied a cast between other types than the target's: there may be one between those.
            Cast::None if another || uses_unmanaged(old_type) || uses_unmanaged(new_type) => Cast::Explicit,
            Cast::None if has_user_cast(old_type, new_type) || partition_row_to_ancestor(old_type, new_type) => Cast::Explicit,
            answer => answer,
        };
        match answer {
            Cast::Assignment if !gone => continue,
            // No `USING`: an explicit cast would cut a value too long for the new type, where the
            // assignment refuses it. A default that names the type about to be dropped still goes first.
            Cast::Assignment => {}
            Cast::Explicit => *using = Some(format!("{}::{type_name}", quote_ident(name))),
            Cast::None if through_text(old_type, new_type) => {
                *using = Some(format!("{}::text::{type_name}", quote_ident(name)));
            }
            Cast::None => {
                *no_cast_from = Some(old.type_name);
                continue;
            }
        }
        if old.default.is_some() {
            extra.push((table.clone(), new, old.default_sequences));
        }
    }
    let originals = b_original;
    for (table, new, old_sequences) in extra {
        let here = |t: &QualName, c: &str| *t == table && c == new.name;
        // Postgres drops and sets the partitions' defaults with the parent's: those with one of
        // their own set it again after.
        partitions_own_defaults(originals, &table, &new.name, &mut changes);
        if !changes.iter().any(|c| matches!(c, Change::DropDefault { table: t, column: c, .. } if here(t, c))) {
            changes.push(Change::DropDefault {
                table: table.clone(),
                column: new.name.clone(),
                sequences: old_sequences.clone(),
                functions: vec![],
                ancestors: vec![],
            });
        }
        if let Some(default) = &new.default
            && !changes.iter().any(|c| matches!(c, Change::SetDefault { table: t, column: c, .. } if here(t, c)))
        {
            changes.push(Change::SetDefault {
                table: table.clone(),
                column: new.name.clone(),
                default: default.clone(),
                sequences: new.default_sequences.clone(),
                // Released by the drop above.
                old_sequences: Vec::new(),
                functions: new.default_functions.clone(),
                ancestors: vec![],
            });
        }
    }
    changes
}

/// What [`cast_from`] says about a column's old type.
struct AskedType {
    /// The type to ask a server holding the desired state about.
    from: CastFrom,
    /// Whether the plan drops the old type.
    gone: bool,
    /// Whether the server may know another type by the name in `from`, so that its [`Cast::None`] says nothing
    /// about the old one. Its [`Cast::Assignment`] still stands: at worst the plan has no `USING` and fails when
    /// applied, where an explicit cast could cut values.
    another: bool,
}

/// What to ask a server holding `b` about a column of `a` of type `type_name`. The plan drops that type when
/// `b` lacks it, or has another domain of its name ([`other_base`]). A domain that goes has the casts of its
/// base type.
fn cast_from(a: &Model, b: &Model, type_name: &str, type_ref: Option<&QualName>) -> AskedType {
    let array = type_name.ends_with("[]");
    let gone_type = |from| AskedType { from, gone: true, another: false };
    let named = || CastFrom::Type(type_name.to_owned());
    let kept = || AskedType { from: named(), gone: false, another: false };
    let Some(name) = type_ref else { return kept() };
    if a.enums.contains_key(name) && !b.enums.contains_key(name) {
        return gone_type(CastFrom::GoneEnum { array });
    }
    // The row type of a table or view is a composite type too.
    if type_kind(a, name).is_some_and(|kind| !matches!(kind, "enum" | "domain") && type_kind(b, name) != Some(kind)) {
        return gone_type(CastFrom::GoneComposite { array });
    }
    match a.domains.get(name) {
        Some(d) if b.domains.get(name).is_none_or(|new| other_base(d, new)) => {
            let of_base = |base: &str| AskedType { gone: true, ..cast_from(a, b, base, d.base_ref.as_ref()) };
            match (array, d.base_type.ends_with("[]")) {
                // An array of a domain over an array: no other type has its casts, and `b` may have another
                // type of the domain's name.
                (true, true) => AskedType { from: named(), gone: true, another: true },
                (true, false) => of_base(&format!("{}[]", d.base_type)),
                (false, _) => of_base(&d.base_type),
            }
        }
        _ => kept(),
    }
}

/// A type as a model has it: the model, the printed name and the user-defined type it uses.
type TypeIn<'a> = (&'a Model, &'a str, Option<&'a QualName>);

/// Whether the old model has a user-defined cast that converts `old` to `new`, found as Postgres finds
/// one: a domain has the casts of its base type, and an array those of its elements. Both types are ones
/// pgmig manages ([`uses_unmanaged`]).
fn has_user_cast(old: TypeIn, new: TypeIn) -> bool {
    let ((a, old_name, old_ref), (b, new_name, new_ref)) = (old, new);
    if a.casts.is_empty() {
        return false;
    }
    let (old_array, new_array) = (old_name.strip_suffix("[]"), new_name.strip_suffix("[]"));
    if let Some(d) = old_ref.filter(|_| old_array.is_none()).and_then(|r| a.domains.get(r)) {
        return has_user_cast((a, &d.base_type, d.base_ref.as_ref()), new);
    }
    if let Some(d) = new_ref.filter(|_| new_array.is_none()).and_then(|r| b.domains.get(r)) {
        return has_user_cast(old, (b, &d.base_type, d.base_ref.as_ref()));
    }
    if a.casts.contains(&UserCast { source: without_modifier(old_name), target: without_modifier(new_name) }) {
        return true;
    }
    match (old_array, new_array) {
        (Some(x), Some(y)) => has_user_cast((a, x, old_ref), (b, y, new_ref)),
        _ => false,
    }
}

/// Whether `old` is the row type of a partition in the old model, or a domain over it, and `new` that of a
/// table it is a partition of, at any depth: Postgres converts those, but not arrays of them, nor to a domain.
/// A server that lacks the partition cannot say so. The old model is the prepared one
/// ([`partitions::prepare`]), where a partition detached before the type change has no parent; a partition
/// the plan drops is still attached then.
fn partition_row_to_ancestor(old: TypeIn, new: TypeIn) -> bool {
    let ((a, old_name, Some(old_ref)), (b, new_name, Some(new_ref))) = (old, new) else { return false };
    if old_name.ends_with("[]") || new_name.ends_with("[]") {
        return false;
    }
    if let Some(d) = a.domains.get(old_ref) {
        return partition_row_to_ancestor((a, &d.base_type, d.base_ref.as_ref()), new);
    }
    b.tables.contains_key(new_ref) && a.partition_ancestors(old_ref).iter().any(|t| t.name == *new_ref)
}

/// Whether the type is a user-defined one that its model does not have (one a filter left out, or of a kind
/// pgmig does not model), or an array or a domain of one.
fn uses_unmanaged((m, _, type_ref): TypeIn) -> bool {
    let Some(name) = type_ref else { return false };
    match m.domains.get(name) {
        Some(d) => uses_unmanaged((m, &d.base_type, d.base_ref.as_ref())),
        None => type_kind(m, name).is_none(),
    }
}

/// What the type `name` is in `m`, as messages say it: the row type of a table or view is that
/// relation. `None` for a type `m` does not have.
fn type_kind(m: &Model, name: &QualName) -> Option<&'static str> {
    [
        ("enum", m.enums.contains_key(name)),
        ("domain", m.domains.contains_key(name)),
        ("composite type", m.composites.contains_key(name)),
        ("table", m.tables.contains_key(name)),
        ("view", m.views.contains_key(name)),
        ("materialized view", m.materialized_views.contains_key(name)),
    ]
    .into_iter()
    .find_map(|(kind, has)| has.then_some(kind))
}

/// A printed type name without its modifier, as `format_type(oid, NULL)` prints it: `numeric` for
/// `numeric(10,2)`.
fn without_modifier(name: &str) -> String {
    let (element, array) = name.strip_suffix("[]").map_or((name, ""), |e| (e, "[]"));
    let element = match element {
        // How the server prints these two when they have no length.
        "bpchar" => "character".to_owned(),
        "\"bit\"" => "bit".to_owned(),
        // `interval day to second(3)`: the fields are part of the modifier.
        e if e.starts_with("interval ") || e.starts_with("interval(") => "interval".to_owned(),
        // A quoted name may have parentheses of its own.
        e if e.contains('"') => e.to_owned(),
        e => match (e.find('('), e.find(')')) {
            (Some(open), Some(close)) if open < close => format!("{}{}", &e[..open], &e[close + 1..]),
            _ => e.to_owned(),
        },
    };
    format!("{element}{array}")
}

/// Whether the text of a value of type `old` means the same in type `new`: both are enums (a value
/// `new` lacks fails when applied), or composite types with the same attributes in the same order, or
/// arrays or domains of those. The text of any other type can be read as something else (`20260102`
/// as a date).
fn through_text(old: TypeIn, new: TypeIn) -> bool {
    let ((a, old_name, old_ref), (b, new_name, new_ref)) = (old, new);
    if let Some(d) = old_ref.and_then(|r| a.domains.get(r)) {
        return !old_name.ends_with("[]") && through_text((a, &d.base_type, d.base_ref.as_ref()), new);
    }
    if let Some(d) = new_ref.and_then(|r| b.domains.get(r)) {
        return !new_name.ends_with("[]") && through_text(old, (b, &d.base_type, d.base_ref.as_ref()));
    }
    let (Some(old_ref), Some(new_ref)) = (old_ref, new_ref) else { return false };
    if old_name.ends_with("[]") != new_name.ends_with("[]") {
        return false;
    }
    if let (Some(x), Some(y)) = (a.composites.get(old_ref), b.composites.get(new_ref)) {
        return x.attributes.len() == y.attributes.len()
            && x.attributes.iter().zip(&y.attributes).all(|(x, y)| {
                let same = x.type_name == y.type_name && x.type_ref.as_ref().is_none_or(|r| !a.composites.contains_key(r));
                x.name == y.name && (same || through_text((a, &x.type_name, x.type_ref.as_ref()), (b, &y.type_name, y.type_ref.as_ref())))
            });
    }
    a.enums.contains_key(old_ref) && b.enums.contains_key(new_ref)
}

/// The [`Change::SetDefault`] or [`Change::DropDefault`] of the partitions of `table` (at any
/// depth) in `b` whose column `column` has a default of its own, after `table`'s default is dropped
/// and set again, which reaches them; unless `changes` has it already. Shallower partitions first.
fn partitions_own_defaults(b: &Model, table: &QualName, column: &str, changes: &mut Vec<Change>) {
    let mut under: Vec<(Vec<QualName>, &Table)> = b
        .tables
        .values()
        .map(|t| (b.partition_ancestors(&t.name).iter().map(|p| p.name.clone()).collect::<Vec<_>>(), t))
        .filter(|(ancestors, _)| ancestors.contains(table))
        .collect();
    under.sort_by_key(|(ancestors, _)| ancestors.len());
    for (ancestors, t) in under {
        let effective = |name: &QualName| b.table_columns(name).and_then(|cs| cs.into_iter().find(|c| c.name == column));
        let (Some(own), Some(parent)) = (effective(&t.name), effective(&ancestors[0])) else { continue };
        if own.default == parent.default
            || changes.iter().any(|c| {
                matches!(c, Change::SetDefault { table: x, column: y, .. } | Change::DropDefault { table: x, column: y, .. }
                    if *x == t.name && y == column)
            })
        {
            continue;
        }
        changes.push(match own.default {
            Some(default) => Change::SetDefault {
                table: t.name.clone(),
                column: column.to_owned(),
                default,
                sequences: own.default_sequences,
                old_sequences: Vec::new(),
                functions: own.default_functions,
                ancestors,
            },
            None => Change::DropDefault {
                table: t.name.clone(),
                column: column.to_owned(),
                sequences: Vec::new(),
                functions: vec![],
                ancestors,
            },
        });
    }
}

pub fn diff(a: &Model, b: &Model) -> Vec<Change> {
    let (mut prepared, mut changes) = diff_prepared(a, b);
    for change in &mut changes {
        match change {
            Change::CreateIndex { table, index, partitions, ancestors } => {
                *partitions = partition_indexes(b, table, index);
                *ancestors = b.partition_ancestors(table).iter().map(|t| t.name.clone()).collect();
            }
            Change::AlterColumnType { table, partitions, .. } => *partitions = partitions_under(a, b, table),
            _ => {}
        }
    }
    changes.append(&mut prepared.changes);
    not_null::rename(a, b, &prepared, &mut changes);
    dropped_defaults::drop_defaults_first(&mut changes);
    changes
}

/// The changes between `a` and `b` other than those to partitions, with the models they compare. What calls a
/// function that the changes drop goes before it: the models are compared again without that, until the changes
/// drop no more functions that something calls.
fn diff_prepared(a: &Model, b: &Model) -> (partitions::Prepared, Vec<Change>) {
    let mut dropped = Dropped::default();
    loop {
        let mut prepared = partitions::prepare(a, b, &dropped);
        let callers = dropped.take_from(&mut prepared.a, &prepared.b);
        let changes = diff_models(&prepared.a, &prepared.b, callers);
        if !dropped.extend(a, &changes) {
            return (prepared, changes);
        }
    }
}

/// Whether a generated column of `m` calls a function, so that a diff may drop it and add it again.
fn generated_calls(m: &Model) -> bool {
    m.tables.values().flat_map(|t| &t.columns).any(|c| c.generated.is_some() && !c.default_functions.is_empty())
}

/// The partitions of `table` in `a` or `b`, at any depth.
fn partitions_under(a: &Model, b: &Model, table: &QualName) -> Vec<QualName> {
    let under = |m: &Model| {
        let names = m.tables.values().filter(|t| t.partition_of.is_some()).map(|t| t.name.clone());
        names.filter(|t| partitions::ancestor_names(m, t).contains(table)).collect::<BTreeSet<_>>()
    };
    under(a).union(&under(b)).cloned().collect()
}

/// The desired partitions' copies of `index` on partitioned table `table`, shallowest first:
/// every partition of `b` that is under `table` and has a copy matching `index` in its
/// [`Table::inherited`]. Each copy names the partition and its immediate parent, in whose
/// inherited or own indexes the planner finds the parent index to attach it to.
fn partition_indexes(b: &Model, table: &QualName, index: &Index) -> Vec<PartitionIndex> {
    if !index.on_partitioned_table {
        return Vec::new();
    }
    let mut found: Vec<(usize, PartitionIndex)> = Vec::new();
    for t in b.tables.values() {
        if t.partition_of.is_none() || &t.name == table {
            continue;
        }
        let ancestors = b.partition_ancestors(&t.name);
        let Some(depth) = ancestors.iter().position(|a| &a.name == table) else { continue };
        let Some(parent) = ancestors.first() else { continue };
        let Some(copy) = t.inherited.indexes.iter().find(|i| inherited_index(table, index, &t.name, i)) else { continue };
        found.push((depth + 1, PartitionIndex { table: t.name.clone(), parent: parent.name.clone(), index: copy.clone() }));
    }
    found.sort_by(|(da, a), (db, b)| da.cmp(db).then_with(|| a.table.cmp(&b.table)));
    found.into_iter().map(|(_, p)| p).collect()
}

/// The sequence an added identity goes on from ([`Change::AddIdentity`]), or the one that goes on
/// from a dropped identity ([`Change::DropIdentity`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuedSequence {
    pub name: QualName,
    /// `OWNED BY` the column itself, as `serial` makes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owned: bool,
    /// Both sequences have the same `START`: a position on its wrong side (one that cycled, or was set)
    /// is where the numbers go on too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub same_start: bool,
}

/// A table both models have whose desired column order differs from the order the target has (or
/// would have after the plan's `ADD COLUMN`s, which Postgres appends at the end). Postgres cannot
/// reorder a table's columns, so the diff never plans a rewrite; this reports it instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnOrderWarning {
    pub table: QualName,
    /// The order the columns are (or will be) in.
    pub current: Vec<String>,
    /// The order the desired state lists them in.
    pub desired: Vec<String>,
}

impl std::fmt::Display for ColumnOrderWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = |v: &[String]| v.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
        write!(
            f,
            "table {}: desired column order ({}) differs from the table's order ({}); Postgres cannot reorder columns, so they are left in place",
            self.table,
            names(&self.desired),
            names(&self.current)
        )
    }
}

/// The tables both models have whose desired column order differs from the order the table has
/// once removed columns are gone and added columns are appended (see [`ColumnOrderWarning`]).
/// Tables only one model has are not reported: a new table is created in desired order, and a
/// dropped one goes.
pub fn column_order_warnings(a: &Model, b: &Model) -> Vec<ColumnOrderWarning> {
    // Without the generated columns the diff drops and adds again: they are added at the end.
    let prepared = if generated_calls(a) { diff_prepared(a, b).0 } else { partitions::prepare(a, b, &Dropped::default()) };
    let mut out = Vec::new();
    for (name, desired_table) in &prepared.b.tables {
        let Some(current_table) = prepared.a.tables.get(name) else { continue };
        let desired: Vec<String> = desired_table.columns.iter().map(|c| c.name.clone()).collect();
        let kept: Vec<String> =
            current_table.columns.iter().map(|c| c.name.clone()).filter(|c| desired_table.column(c).is_some()).collect();
        let added: Vec<String> = desired.iter().filter(|c| current_table.column(c).is_none()).cloned().collect();
        let resulting: Vec<String> = kept.iter().chain(added.iter()).cloned().collect();
        if resulting != desired {
            out.push(ColumnOrderWarning { table: name.clone(), current: resulting, desired });
        }
    }
    out
}

/// A column whose identity becomes the `nextval` of a sequence that does not go on from the identity's
/// position: one that is there already, or a new one that replaces several identities. The next number can
/// be one the column has, so the plan's reader has to look at it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceWarning {
    pub table: QualName,
    pub column: String,
    /// The sequence of the column's new default.
    pub sequence: QualName,
}

impl std::fmt::Display for SequenceWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "column {}.{}: sequence {} does not go on from the position of the identity it replaces, so an insert can get a number the \
             column already has; before the next insert, compare the sequence's position with the column's values, and move it with setval if needed",
            self.table,
            quote_ident(&self.column),
            self.sequence
        )
    }
}

/// The identities `changes` replace with a sequence that does not go on from them (see [`SequenceWarning`]).
pub fn sequence_warnings(changes: &[Change]) -> Vec<SequenceWarning> {
    let mut lost = BTreeSet::new();
    for c in changes {
        if let Change::DropIdentity { table, column, continued_by: None, .. } = c {
            lost.insert((table, column));
        }
    }
    let mut out = Vec::new();
    for c in changes {
        if let Change::SetDefault { table, column, sequences, .. } = c
            && lost.contains(&(table, column))
        {
            let warning = |s: &QualName| SequenceWarning { table: table.clone(), column: column.clone(), sequence: s.clone() };
            out.extend(sequences.iter().map(warning));
        }
    }
    out
}

/// The changes between two models whose partitions have been prepared ([`partitions::prepare`]).
/// `callers` are changes made to `a` already ([`Dropped::take_from`]), and returned with the others.
fn diff_models(a: &Model, b: &Model, callers: Vec<Change>) -> Vec<Change> {
    let taken = taken_constraints(&callers);
    let mut changes = Vec::new();

    // Extensions first: modeled objects may use what they provide (see the module doc).
    for (name, ext) in &b.extensions {
        match a.extensions.get(name) {
            None => changes.push(Change::CreateExtension(ext.clone())),
            // Only the schema is compared, through its canonical key (`public` and
            // `pg_catalog` alike); the version is recorded in the model but never planned
            // (see the module doc, "Extensions").
            Some(old) if extension_schema_key(&old.schema) != extension_schema_key(&ext.schema) => {
                changes.push(Change::AlterExtension { from: old.clone(), to: ext.clone() })
            }
            _ => {}
        }
    }
    for ext in a.extensions.values().filter(|e| !b.extensions.contains_key(&e.name)) {
        changes.push(Change::DropExtension(ext.clone()));
    }

    for name in b.schemas.keys().filter(|n| !a.schemas.contains_key(*n)) {
        changes.push(Change::CreateSchema(name.clone()));
    }
    for (name, schema) in &b.schemas {
        let old = a.schemas.get(name).and_then(|s| s.comment.as_ref());
        set_comment(CommentTarget::Schema(name.clone()), old, schema.comment.as_ref(), &mut changes);
    }
    for name in a.schemas.keys().filter(|n| !b.schemas.contains_key(*n)) {
        changes.push(Change::DropSchema(name.clone()));
    }

    for (name, e) in &b.enums {
        let old = a.enums.get(name);
        match old {
            None => changes.push(Change::CreateEnum(e.clone())),
            Some(old) => diff_enum_values(a, b, old, e, &taken, &mut changes),
        }
        set_comment(CommentTarget::Type(name.clone()), old.and_then(|o| o.comment.as_ref()), e.comment.as_ref(), &mut changes);
    }
    for e in a.enums.values().filter(|e| !b.enums.contains_key(&e.name)) {
        changes.push(Change::DropEnum(e.clone()));
    }
    diff_domains(a, b, &mut changes);
    diff_composites(a, b, &mut changes);
    diff_type_kinds(a, b, &mut changes);

    for (name, seq) in &b.sequences {
        let old = a.sequences.get(name);
        match old {
            None => {
                changes.push(Change::CreateSequence(seq.clone()));
                if seq.owned_by.is_some() {
                    changes.push(Change::SetSequenceOwner { name: name.clone(), owned_by: seq.owned_by.clone(), old: None });
                }
            }
            Some(old) => {
                if old.data_type != seq.data_type || old.options != seq.options {
                    changes.push(Change::AlterSequence { from: old.clone(), to: seq.clone() });
                }
                if old.owned_by != seq.owned_by {
                    changes.push(Change::SetSequenceOwner {
                        name: name.clone(),
                        owned_by: seq.owned_by.clone(),
                        old: old.owned_by.clone(),
                    });
                }
            }
        }
        set_comment(CommentTarget::Sequence(name.clone()), old.and_then(|o| o.comment.as_ref()), seq.comment.as_ref(), &mut changes);
    }
    // Dropping the owning column (or its table) drops the sequence: that drop carries it instead.
    let implicit = implicit_sequence_drops(a, b);
    for seq in a.sequences.values().filter(|s| !b.sequences.contains_key(&s.name)) {
        if !implicit.values().any(|names| names.contains(&seq.name)) {
            changes.push(Change::DropSequence(seq.clone()));
        }
    }
    let owned = |table: &QualName, column: Option<&str>| -> Vec<QualName> {
        implicit.iter().filter(|((t, c), _)| t == table && column.is_none_or(|col| col == c)).flat_map(|(_, n)| n.clone()).collect()
    };

    let dropped_first = foreign_keys_dropped_before_their_tables(a, b);
    for (name, table) in &b.tables {
        match a.tables.get(name) {
            None => {
                let mut created = table.clone();
                created.constraints.retain(|c| created_with_table(b, c));
                created.indexes.clear();
                changes.push(Change::CreateTable(created));
                set_comment(CommentTarget::Table(name.clone()), None, table.comment.as_ref(), &mut changes);
                for col in &table.columns {
                    set_comment(
                        CommentTarget::Column { table: name.clone(), column: col.name.clone() },
                        None,
                        col.comment.as_ref(),
                        &mut changes,
                    );
                    column_attributes(name, &col.name, col, &mut changes);
                }
                for i in &table.indexes {
                    changes.push(Change::CreateIndex {
                        table: name.clone(),
                        index: i.clone(),
                        partitions: Vec::new(),
                        ancestors: Vec::new(),
                    });
                    set_comment(index_target(name, i), None, i.comment.as_ref(), &mut changes);
                }
                if !table.replica_identity.is_default() {
                    changes.push(Change::AlterReplicaIdentity {
                        table: name.clone(),
                        from: ReplicaIdentity::Default,
                        to: table.replica_identity.clone(),
                    });
                }
            }
            Some(old) => diff_table(old, table, &|c| owned(name, Some(c)), &mut changes),
        }
    }
    for table in a.tables.values().filter(|t| !b.tables.contains_key(&t.name)) {
        let ancestors: Vec<QualName> = partitions::ancestor_names(a, &table.name).into_iter().collect();
        for fk in table.constraints.iter().filter(|c| dropped_first.contains(&(table.name.clone(), c.name.clone()))) {
            changes.push(Change::DropConstraint { table: table.name.clone(), constraint: fk.clone(), ancestors: ancestors.clone() });
        }
        let mut dropped = table.clone();
        dropped.constraints.retain(|c| !dropped_first.contains(&(table.name.clone(), c.name.clone())));
        changes.push(Change::DropTable { table: dropped, owned_sequences: owned(&table.name, None), ancestors });
    }

    continue_sequences(a, b, &mut changes);
    changes.extend(callers);
    // The changes so far are those a view or routine can be in the way of.
    let recreated = recreate::recreated(a, b, &changes);
    diff_views(a, b, &recreated, &mut changes);
    diff_materialized_views(a, b, &recreated.views, &mut changes);
    diff_routines(a, b, &recreated, &mut changes);
    recreate::complete_dependencies(a, b, &mut changes);
    diff_constraints(a, b, &taken, &mut changes);
    changes
}

/// Sets which sequence each added identity goes on from, and which new sequence goes on from each
/// dropped identity (see the module doc).
fn continue_sequences(a: &Model, b: &Model, changes: &mut [Change]) {
    fn column<'m>(m: &'m Model, table: &QualName, name: &str) -> Option<&'m Column> {
        m.tables.get(table).and_then(|t| t.column(name))
    }
    let owned_by = |seq: &Sequence, t: &QualName, c: &str| seq.owned_by.as_ref().is_some_and(|o| o.table == *t && o.column == c);
    let same_direction = |x: &SequenceOptions, y: &SequenceOptions| (x.increment > 0) == (y.increment > 0);
    let mut replaced: BTreeMap<QualName, usize> = BTreeMap::new();
    for change in changes.iter_mut() {
        match change {
            Change::AddIdentity { table, column: c, identity, continues, .. } => {
                *continues = column(a, table, c)
                    .and_then(|old| a.sequences.get(plain_nextval(old)?))
                    .filter(|seq| same_direction(&seq.options, &identity.options))
                    .map(|seq| ContinuedSequence {
                        name: seq.name.clone(),
                        owned: owned_by(seq, table, c),
                        same_start: seq.options.start == identity.options.start,
                    });
            }
            Change::DropIdentity { table, column: c, continued_by, .. } => {
                let old = column(a, table, c).and_then(|old| old.identity.as_ref());
                *continued_by = column(b, table, c)
                    .and_then(|new| b.sequences.get(plain_nextval(new)?))
                    .filter(|seq| !a.sequences.contains_key(&seq.name))
                    .filter(|seq| old.is_some_and(|old| same_direction(&old.options, &seq.options)))
                    .map(|seq| ContinuedSequence {
                        name: seq.name.clone(),
                        owned: owned_by(seq, table, c),
                        same_start: old.is_some_and(|old| old.options.start == seq.options.start),
                    });
                if let Some(new) = continued_by {
                    *replaced.entry(new.name.clone()).or_default() += 1;
                }
            }
            _ => {}
        }
    }
    for change in changes {
        if let Change::DropIdentity { continued_by, .. } = change
            && continued_by.as_ref().is_some_and(|new| replaced[&new.name] > 1)
        {
            *continued_by = None;
        }
    }
}

/// The sequence of a column whose default is one `nextval` call and nothing else, as `serial` makes.
fn plain_nextval(column: &Column) -> Option<&QualName> {
    let default = column.default.as_deref()?;
    let plain = default.starts_with("nextval(") && default.ends_with("::regclass)") && default.matches("::regclass)").count() == 1;
    match column.default_sequences.as_slice() {
        [seq] if plain => Some(seq),
        _ => None,
    }
}

/// View changes: create and drop; a body change uses `CREATE OR REPLACE VIEW` when the existing
/// columns keep their names and types and new columns only appear at the end, and drops and
/// creates the view otherwise; an option change on an unchanged body is `ALTER VIEW ... SET/RESET`.
/// A view in `recreated` is dropped and created again, or replaced, whatever it changes ([`recreate`]).
fn diff_views(a: &Model, b: &Model, recreated: &recreate::Recreated, changes: &mut Vec<Change>) {
    for (name, view) in &b.views {
        let target = CommentTarget::View(name.clone());
        match a.views.get(name) {
            None => {
                changes.push(Change::CreateView(view.clone()));
                set_comment(target, None, view.comment.as_ref(), changes);
            }
            Some(old) if recreated.views.contains(name) => {
                changes.push(Change::DropView(old.clone()));
                changes.push(Change::CreateView(view.clone()));
                set_comment(target, None, view.comment.as_ref(), changes);
            }
            Some(old) => view_in_place(old, view, recreated.replaced_views.contains(name), changes),
        }
    }
    for old in a.views.values().filter(|v| !b.views.contains_key(&v.name)) {
        changes.push(Change::DropView(old.clone()));
    }
}

/// The changes that turn view `old` into `view` without dropping it, replacing it also when its body
/// stays if `replace`.
fn view_in_place(old: &View, view: &View, replace: bool, changes: &mut Vec<Change>) {
    if replace || recreate::view_changed(old, view) {
        changes.push(Change::ReplaceView { from: old.clone(), to: view.clone() });
    } else if old.options != view.options {
        let (set, reset) = view_options_diff(&old.options, &view.options);
        changes.push(Change::AlterViewOptions { view: view.name.clone(), set, reset });
    }
    set_comment(CommentTarget::View(view.name.clone()), old.comment.as_ref(), view.comment.as_ref(), changes);
}

/// The `SET` entries and `RESET` names that turn view options `old` into `new`.
fn view_options_diff(old: &ViewOptions, new: &ViewOptions) -> (Vec<String>, Vec<String>) {
    let mut set = Vec::new();
    let mut reset = Vec::new();
    for (name, before, after) in
        [("security_barrier", old.security_barrier, new.security_barrier), ("security_invoker", old.security_invoker, new.security_invoker)]
    {
        if before != after {
            if after {
                set.push(format!("{name}=true"));
            } else {
                reset.push(name.to_owned());
            }
        }
    }
    if old.check_option != new.check_option {
        match new.check_option {
            Some(option) => set.push(format!("check_option={}", option.as_sql())),
            None => reset.push("check_option".to_owned()),
        }
    }
    (set, reset)
}

/// Whether a materialized view must be dropped and created again for its own change.
fn matview_recreated(old: &MaterializedView, new: &MaterializedView) -> bool {
    old.definition != new.definition || old.columns != new.columns || old.reloptions != new.reloptions
}

/// Materialized view changes: create and drop; a body or storage-option change drops the indexes
/// first, drops the view, creates it again and recreates its indexes (Postgres has no
/// `CREATE OR REPLACE MATERIALIZED VIEW`). Indexes on a kept view are compared like table indexes.
/// So does one in `recreated` ([`recreate`]).
fn diff_materialized_views(a: &Model, b: &Model, recreated: &BTreeSet<QualName>, changes: &mut Vec<Change>) {
    for (name, view) in &b.materialized_views {
        let target = CommentTarget::MaterializedView(name.clone());
        match a.materialized_views.get(name) {
            None => {
                changes.push(Change::CreateMaterializedView(view.clone()));
                for index in &view.indexes {
                    changes.push(Change::CreateIndex {
                        table: name.clone(),
                        index: index.clone(),
                        partitions: Vec::new(),
                        ancestors: Vec::new(),
                    });
                    set_comment(index_target(name, index), None, index.comment.as_ref(), changes);
                }
                set_comment(target, None, view.comment.as_ref(), changes);
            }
            Some(old) if recreated.contains(name) => {
                for index in &old.indexes {
                    changes.push(Change::DropIndex { table: name.clone(), index: index.clone() });
                }
                changes.push(Change::DropMaterializedView(old.clone()));
                changes.push(Change::CreateMaterializedView(view.clone()));
                for index in &view.indexes {
                    changes.push(Change::CreateIndex {
                        table: name.clone(),
                        index: index.clone(),
                        partitions: Vec::new(),
                        ancestors: Vec::new(),
                    });
                    set_comment(index_target(name, index), None, index.comment.as_ref(), changes);
                }
                set_comment(target, None, view.comment.as_ref(), changes);
            }
            Some(old) => matview_in_place(old, view, changes),
        }
    }
    for old in a.materialized_views.values().filter(|m| !b.materialized_views.contains_key(&m.name)) {
        changes.push(Change::DropMaterializedView(old.clone()));
    }
}

/// The changes that turn materialized view `old` into `view`, whose body and storage options are the
/// same: those of its indexes and comments.
fn matview_in_place(old: &MaterializedView, view: &MaterializedView, changes: &mut Vec<Change>) {
    let name = &view.name;
    for index in &view.indexes {
        match old.index(&index.name) {
            Some(o) if o.definition == index.definition => {
                set_comment(index_target(name, index), o.comment.as_ref(), index.comment.as_ref(), changes);
            }
            Some(o) => {
                changes.push(Change::DropIndex { table: name.clone(), index: o.clone() });
                changes.push(Change::CreateIndex {
                    table: name.clone(),
                    index: index.clone(),
                    partitions: Vec::new(),
                    ancestors: Vec::new(),
                });
                set_comment(index_target(name, index), None, index.comment.as_ref(), changes);
            }
            None => {
                changes.push(Change::CreateIndex {
                    table: name.clone(),
                    index: index.clone(),
                    partitions: Vec::new(),
                    ancestors: Vec::new(),
                });
                set_comment(index_target(name, index), None, index.comment.as_ref(), changes);
            }
        }
    }
    for index in old.indexes.iter().filter(|i| view.index(&i.name).is_none()) {
        changes.push(Change::DropIndex { table: name.clone(), index: index.clone() });
    }
    set_comment(CommentTarget::MaterializedView(name.clone()), old.comment.as_ref(), view.comment.as_ref(), changes);
}

/// The changes that turn a dropped and created again view, materialized view, function or procedure
/// into its new version without dropping it, for a recreation only another object asked for that does
/// not go after all (see `pgmig_plan::skip`). They take the place of `drop`, `create` and the changes to
/// the object's comments and indexes. `None` when the two are not of one object, or it must be dropped
/// for its own change.
pub fn in_place(drop: &Change, create: &Change) -> Option<Vec<Change>> {
    let mut changes = Vec::new();
    match (drop, create) {
        (Change::DropView(old), Change::CreateView(new)) if old.name == new.name && !recreate::view_recreated(old, new) => {
            view_in_place(old, new, false, &mut changes);
        }
        (Change::DropMaterializedView(old), Change::CreateMaterializedView(new))
            if old.name == new.name && !matview_recreated(old, new) =>
        {
            matview_in_place(old, new, &mut changes);
        }
        (Change::DropFunction(old), Change::CreateFunction(new)) if old.id() == new.id() && !recreate::routine_recreated(old, new) => {
            routine_in_place(old, new, true, false, &mut changes);
        }
        (Change::DropProcedure(old), Change::CreateProcedure(new)) if old.id() == new.id() && !recreate::routine_recreated(old, new) => {
            routine_in_place(old, new, false, false, &mut changes);
        }
        _ => return None,
    }
    Some(changes)
}

/// Function and procedure changes: create and drop; a body or attribute change is
/// `CREATE OR REPLACE` when the return type and arguments are unchanged ([`Routine::replaceable`])
/// and a drop and create otherwise. Overloads are distinct signatures in the maps.
/// A routine in `recreated` is dropped and created again whatever it changes ([`recreate`]).
fn diff_routines(a: &Model, b: &Model, recreated: &recreate::Recreated, changes: &mut Vec<Change>) {
    diff_routine_map(&a.functions, &b.functions, true, recreated, changes);
    diff_routine_map(&a.procedures, &b.procedures, false, recreated, changes);
}

fn diff_routine_map(
    a: &std::collections::BTreeMap<RoutineId, Routine>,
    b: &std::collections::BTreeMap<RoutineId, Routine>,
    function: bool,
    recreated: &recreate::Recreated,
    changes: &mut Vec<Change>,
) {
    let target = |id: &RoutineId| {
        if function { CommentTarget::Function(id.clone()) } else { CommentTarget::Procedure(id.clone()) }
    };
    let create = |r: Routine| if function { Change::CreateFunction(r) } else { Change::CreateProcedure(r) };
    let drop = |r: Routine| if function { Change::DropFunction(r) } else { Change::DropProcedure(r) };
    for (id, routine) in b {
        match a.get(id) {
            None => {
                changes.push(create(routine.clone()));
                set_comment(target(id), None, routine.comment.as_ref(), changes);
            }
            Some(old) if recreated.routines.contains(id) => {
                changes.push(drop(old.clone()));
                changes.push(create(routine.clone()));
                set_comment(target(id), None, routine.comment.as_ref(), changes);
            }
            Some(old) => routine_in_place(old, routine, function, recreated.replaced_routines.contains(id), changes),
        }
    }
    for old in a.values().filter(|r| !b.contains_key(&r.id())) {
        changes.push(drop(old.clone()));
    }
}

/// The changes that turn routine `old` into `routine` without dropping it, replacing it also when it
/// stays the same if `replace`.
fn routine_in_place(old: &Routine, routine: &Routine, function: bool, replace: bool, changes: &mut Vec<Change>) {
    if replace || old.result_ref != routine.result_ref || routine_changed(old, routine) {
        let (from, to) = (old.clone(), routine.clone());
        changes.push(if function { Change::ReplaceFunction { from, to } } else { Change::ReplaceProcedure { from, to } });
    }
    let id = routine.id();
    let target = if function { CommentTarget::Function(id) } else { CommentTarget::Procedure(id) };
    set_comment(target, old.comment.as_ref(), routine.comment.as_ref(), changes);
}

/// Whether a routine's body or printed attributes differ (argument list and result type are
/// compared separately, through [`Routine::replaceable`]).
fn routine_changed(old: &Routine, new: &Routine) -> bool {
    old.args != new.args
        || old.result != new.result
        || old.language != new.language
        || old.volatility != new.volatility
        || old.strict != new.strict
        || old.security_definer != new.security_definer
        || old.leakproof != new.leakproof
        || old.parallel_safety != new.parallel_safety
        || old.cost != new.cost
        || old.rows != new.rows
        || old.config != new.config
        || old.body != new.body
        || old.sql_body != new.sql_body
}

/// Whether a new table's constraint is written in its `CREATE TABLE` (see the module doc).
fn created_with_table(b: &Model, c: &Constraint) -> bool {
    c.kind != ConstraintKind::ForeignKey && c.validated && !callers::reads_relations(b, &c.functions)
}

/// The foreign keys `(table, name)` of tables `b` drops that reference another dropped table
/// which references the first one back, directly or through other dropped tables; and those that
/// reference a table a dropped partition is a partition of (itself, for a self-reference): Postgres
/// refuses to drop the partition while they are there.
fn foreign_keys_dropped_before_their_tables(a: &Model, b: &Model) -> BTreeSet<(QualName, String)> {
    let dropped: Vec<&Table> = a.tables.values().filter(|t| !b.tables.contains_key(&t.name)).collect();
    let is_dropped = |n: &QualName| dropped.iter().any(|t| &t.name == n);
    let refs = |t: &Table| -> Vec<QualName> {
        t.constraints.iter().filter_map(|c| c.references.as_ref()).map(|r| r.table.clone()).filter(|r| is_dropped(r)).collect()
    };
    let reaches = |from: &QualName, to: &QualName| {
        let mut seen = BTreeSet::new();
        let mut stack = vec![from.clone()];
        while let Some(at) = stack.pop() {
            if &at == to {
                return true;
            }
            if seen.insert(at.clone())
                && let Some(t) = a.tables.get(&at)
            {
                stack.extend(refs(t));
            }
        }
        false
    };
    let loses_partition: BTreeSet<QualName> = dropped.iter().flat_map(|t| partitions::ancestor_names(a, &t.name)).collect();
    let mut out = BTreeSet::new();
    for t in &dropped {
        for c in &t.constraints {
            if let Some(r) = &c.references
                && (loses_partition.contains(&r.table) || r.table != t.name && is_dropped(&r.table) && reaches(&r.table, &t.name))
            {
                out.insert((t.name.clone(), c.name.clone()));
            }
        }
    }
    out
}

/// What becomes of one constraint of a table both models have.
enum Step<'a> {
    Keep(&'a Constraint, &'a Constraint),
    Alter(&'a Constraint, &'a Constraint),
    Replace(&'a Constraint, &'a Constraint),
    Rename(&'a Constraint, &'a Constraint),
    Drop(&'a Constraint),
    Add(&'a Constraint),
}

/// The constraints `(table, name)` that `callers` ([`Dropped::take_from`]) drop.
fn taken_constraints(callers: &[Change]) -> BTreeSet<(QualName, String)> {
    let taken = callers.iter().filter_map(|c| match c {
        Change::DropConstraint { table, constraint, .. } => Some((table.clone(), constraint.name.clone())),
        _ => None,
    });
    taken.collect()
}

/// `taken` are constraints taken out of `a` ([`taken_constraints`]): one `b` has is added again, and is not
/// what another one is renamed to.
fn constraint_steps<'a>(a: &'a Table, b: &'a Table, taken: &BTreeSet<(QualName, String)>) -> Vec<Step<'a>> {
    let mut steps = Vec::new();
    let mut added = Vec::new();
    for c in &b.constraints {
        match a.constraint(&c.name) {
            Some(o) if o.kind == c.kind && o.definition == c.definition => steps.push(Step::Keep(o, c)),
            Some(o)
                if o.kind == ConstraintKind::ForeignKey
                    && c.kind == ConstraintKind::ForeignKey
                    && o.definition_without_deferrability() == c.definition_without_deferrability() =>
            {
                steps.push(Step::Alter(o, c))
            }
            Some(o) => steps.push(Step::Replace(o, c)),
            None => added.push(c),
        }
    }
    let gone: Vec<&Constraint> = a.constraints.iter().filter(|o| b.constraint(&o.name).is_none()).collect();
    let (again, new): (Vec<&Constraint>, Vec<&Constraint>) =
        added.iter().copied().partition(|c| taken.contains(&(b.name.clone(), c.name.clone())));
    match (&gone[..], &new[..]) {
        ([o], [c]) if o.kind == c.kind && o.definition == c.definition => {
            steps.push(Step::Rename(o, c));
            steps.extend(again.into_iter().map(Step::Add));
        }
        _ => {
            steps.extend(gone.into_iter().map(Step::Drop));
            steps.extend(added.into_iter().map(Step::Add));
        }
    }
    steps
}

/// Constraint changes: the constraints of new tables not created with them, and those of tables
/// both models have (see the module doc).
/// The constraint steps of the tables both models have, with a keep or alter promoted to a
/// replace where the key uses a removed referenced unique/index or a retyped column (see
/// [`diff_constraints`]). Shared with the enum recreation's enumeration, which may carry only
/// the constraints this leaves standing (keep, alter, rename): carrying a replaced one too
/// would drop it twice.
fn promoted_steps<'a>(a: &'a Model, b: &'a Model, taken: &BTreeSet<(QualName, String)>) -> Vec<(&'a QualName, Vec<Step<'a>>)> {
    let kept: Vec<(&Table, &Table)> = b.tables.values().filter_map(|t| Some((a.tables.get(&t.name)?, t))).collect();
    let raw: Vec<(&QualName, Vec<Step>)> = kept.iter().map(|(old, new)| (&new.name, constraint_steps(old, new, taken))).collect();
    // Constraints and indexes of `a` that stop existing under their name: a foreign key using one
    // must go too.
    let mut removed = removed_indexes(a, b);
    for (table, steps) in &raw {
        for step in steps {
            if let Step::Replace(o, _) | Step::Drop(o) = step {
                removed.insert(((*table).clone(), o.name.clone()));
            }
        }
    }
    let uses_removed = |o: &Constraint| {
        o.references.as_ref().is_some_and(|r| r.constraint.as_ref().is_some_and(|c| removed.contains(&(r.table.clone(), c.clone()))))
    };
    // Columns whose type changes: Postgres cannot rebuild a foreign key over one (42804), so the
    // key is dropped before the type change and added after it.
    let retyped = |table: &QualName, column: &str| {
        let (Some(old), Some(new)) = (a.tables.get(table), b.tables.get(table)) else { return false };
        matches!((old.column(column), new.column(column)), (Some(o), Some(n)) if o.type_name != n.type_name)
    };
    let uses_retyped = |table: &QualName, o: &Constraint| {
        o.kind == ConstraintKind::ForeignKey
            && (o.columns.iter().any(|c| retyped(table, c))
                || o.references.as_ref().is_some_and(|r| r.columns.iter().any(|c| retyped(&r.table, c))))
    };
    raw.into_iter()
        .map(|(table, steps)| {
            (
                table,
                steps
                    .into_iter()
                    .map(|step| match step {
                        Step::Keep(o, c) | Step::Alter(o, c) if uses_removed(o) || uses_retyped(table, o) => Step::Replace(o, c),
                        other => other,
                    })
                    .collect(),
            )
        })
        .collect()
}

fn diff_constraints(a: &Model, b: &Model, taken: &BTreeSet<(QualName, String)>, changes: &mut Vec<Change>) {
    let target = |t: &QualName, c: &Constraint| CommentTarget::Constraint { table: t.clone(), name: c.name.clone() };
    let steps = promoted_steps(a, b, taken);

    for (name, table) in &b.tables {
        if a.tables.contains_key(name) {
            continue;
        }
        for c in &table.constraints {
            if !created_with_table(b, c) {
                changes.push(Change::AddConstraint { table: name.clone(), constraint: c.clone() });
            }
            set_comment(target(name, c), None, c.comment.as_ref(), changes);
        }
    }
    for (table, steps) in steps {
        let drop = |c: &Constraint| {
            let ancestors = partitions::ancestor_names(a, table).into_iter().collect();
            Change::DropConstraint { table: table.clone(), constraint: c.clone(), ancestors }
        };
        for step in steps {
            match step {
                Step::Keep(o, c) => set_comment(target(table, c), o.comment.as_ref(), c.comment.as_ref(), changes),
                Step::Alter(o, c) => {
                    changes.push(Change::AlterConstraint { table: table.clone(), to: c.clone() });
                    set_comment(target(table, c), o.comment.as_ref(), c.comment.as_ref(), changes);
                }
                Step::Rename(o, c) => {
                    changes.push(Change::RenameConstraint { table: table.clone(), from: o.name.clone(), to: c.clone() });
                    set_comment(target(table, c), o.comment.as_ref(), c.comment.as_ref(), changes);
                }
                Step::Replace(o, c) => {
                    changes.push(drop(o));
                    changes.push(Change::AddConstraint { table: table.clone(), constraint: c.clone() });
                    set_comment(target(table, c), None, c.comment.as_ref(), changes);
                }
                Step::Drop(o) => changes.push(drop(o)),
                Step::Add(c) => {
                    changes.push(Change::AddConstraint { table: table.clone(), constraint: c.clone() });
                    set_comment(target(table, c), None, c.comment.as_ref(), changes);
                }
            }
        }
    }
}

/// The sequences Postgres drops implicitly with each column of `a` that `b` drops (directly or
/// with its table): the standalone sequences `OWNED BY` it that `b` does not keep, and its
/// identity's sequence.
fn implicit_sequence_drops(a: &Model, b: &Model) -> BTreeMap<(QualName, String), Vec<QualName>> {
    let dropped = |table: &QualName, column: &str| b.tables.get(table).is_none_or(|t| t.column(column).is_none());
    let mut out: BTreeMap<(QualName, String), Vec<QualName>> = BTreeMap::new();
    for seq in a.sequences.values().filter(|s| !b.sequences.contains_key(&s.name)) {
        if let Some(o) = &seq.owned_by
            && dropped(&o.table, &o.column)
        {
            out.entry((o.table.clone(), o.column.clone())).or_default().push(seq.name.clone());
        }
    }
    for t in a.tables.values() {
        for c in t.columns.iter().filter(|c| dropped(&t.name, &c.name)) {
            if let Some(identity) = &c.identity {
                out.entry((t.name.clone(), c.name.clone())).or_default().push(identity.sequence_name(&t.name, &c.name));
            }
        }
    }
    out
}

/// Emit a `SetComment` when the comment differs (`old` is `None` for a new object).
fn set_comment(target: CommentTarget, old: Option<&String>, new: Option<&String>, changes: &mut Vec<Change>) {
    if old != new {
        changes.push(Change::SetComment { target, comment: new.cloned() });
    }
}

fn diff_enum_values(a_model: &Model, b_model: &Model, a: &Enum, b: &Enum, taken: &BTreeSet<(QualName, String)>, changes: &mut Vec<Change>) {
    let (old, new) = (&a.labels, &b.labels);
    if old == new {
        return;
    }
    let name = || b.name.clone();
    let kept: Vec<&String> = new.iter().filter(|l| old.contains(l)).collect();
    if kept.len() == old.len() && kept.iter().zip(old).all(|(k, o)| *k == o) {
        for (i, value) in new.iter().enumerate().filter(|(_, l)| !old.contains(l)) {
            let position = match (i, old.first()) {
                (0, Some(first)) => EnumPosition::Before(first.clone()),
                (0, None) => EnumPosition::End,
                _ => EnumPosition::After(new[i - 1].clone()),
            };
            changes.push(Change::AddEnumValue { name: name(), value: value.clone(), position });
        }
        return;
    }
    let differing: Vec<usize> = (0..old.len().min(new.len())).filter(|&i| old[i] != new[i]).collect();
    if old.len() == new.len()
        && let [i] = differing[..]
        && !old.contains(&new[i])
    {
        changes.push(Change::RenameEnumValue { name: name(), from: old[i].clone(), to: new[i].clone() });
        return;
    }
    // A value is removed or the values are reordered (or both, with additions): the type is
    // recreated (see the module doc) unless a use of it stays that the conversion cannot carry.
    let mut blockers: Vec<String> = Vec::new();
    for (dname, d) in &b_model.domains {
        if a_model.domains.contains_key(dname) && d.base_ref.as_ref() == Some(&b.name) {
            blockers.push(format!("domain {dname} is over it"));
        }
    }
    for (cname, c) in &b_model.composites {
        let Some(old_c) = a_model.composites.get(cname) else { continue };
        for attr in &c.attributes {
            if attr.type_ref.as_ref() == Some(&b.name) && old_c.attribute(&attr.name).is_some_and(|o| o.type_ref.as_ref() == Some(&b.name))
            {
                blockers.push(format!("composite type {cname} attribute {} uses it", quote_ident(&attr.name)));
            }
        }
    }
    let mut columns = Vec::new();
    let mut constraints = Vec::new();
    let mut indexes = Vec::new();
    for (tname, new_table) in &b_model.tables {
        let Some(old_table) = a_model.tables.get(tname) else { continue };
        if old_table.partition_of.is_some() || new_table.partition_of.is_some() {
            // The parent's conversion reaches a partition's columns, but a default of its own
            // (one differing from its parent's) still casts to the old type.
            for col in &old_table.columns {
                if col.type_ref.as_ref() != Some(&b.name)
                    || !new_table.column(&col.name).is_some_and(|n| n.type_ref.as_ref() == Some(&b.name))
                {
                    continue;
                }
                let parent_default = old_table
                    .partition_of
                    .as_ref()
                    .and_then(|p| a_model.table_columns(&p.parent))
                    .and_then(|cs| cs.into_iter().find(|c| c.name == col.name))
                    .and_then(|c| c.default);
                if col.default.is_some() && col.default != parent_default {
                    blockers.push(format!("partition {tname} column {} has its own default", quote_ident(&col.name)));
                }
            }
        } else {
            for col in &old_table.columns {
                if col.type_ref.as_ref() != Some(&b.name) {
                    continue;
                }
                let Some(new_col) = new_table.column(&col.name) else { continue };
                if new_col.type_ref.as_ref() != Some(&b.name) {
                    continue;
                }
                columns.push(EnumColumnUse {
                    table: tname.clone(),
                    column: col.name.clone(),
                    array: col.type_name.ends_with("[]"),
                    preserve_default: col.default == new_col.default,
                    default: col.default.clone(),
                });
            }
        }
    }
    // Constraints and indexes dropped before the conversion and added again after it: those the
    // server prints casting to the type, and the foreign keys touching a converted column on
    // either side (a foreign key never casts, but Postgres refuses the column's type change while
    // the two sides disagree). Only constraints the diff itself leaves standing are carried —
    // the keep, alter and rename of [`promoted_steps`], promotion included: a replaced one is
    // the diff's own drop and add, ordered around the conversion by the planner, and carrying it
    // too would drop it twice. An index is carried only where the diff leaves it standing too:
    // the same name with the same definition (a renamed or replaced index is its own drop and
    // create, and indexes have no promotion of their own).
    let standing: BTreeSet<(QualName, String)> = promoted_steps(a_model, b_model, taken)
        .iter()
        .flat_map(|(table, steps)| {
            steps.iter().filter_map(|step| match step {
                Step::Keep(o, _) | Step::Alter(o, _) | Step::Rename(o, _) => Some(((*table).clone(), o.name.clone())),
                _ => None,
            })
        })
        .collect();
    for (tname, new_table) in &b_model.tables {
        let Some(old_table) = a_model.tables.get(tname) else { continue };
        for c in &old_table.constraints {
            if standing.contains(&(tname.clone(), c.name.clone()))
                && (casts_to(&c.definition, &b.name) || fk_touches_converted(c, tname, a_model, b_model, &b.name))
            {
                constraints.push(EnumConstraintUse { table: tname.clone(), constraint: c.clone() });
            }
        }
        for i in &old_table.indexes {
            if casts_to(&i.definition, &b.name) && new_table.index(&i.name).is_some_and(|n| n.definition == i.definition) {
                indexes.push(EnumIndexUse { table: tname.clone(), index: i.clone() });
            }
        }
    }
    if blockers.is_empty() {
        changes.push(Change::RecreateEnum {
            name: name(),
            from: old.clone(),
            to: new.clone(),
            columns,
            constraints,
            indexes,
            comment: b.comment.clone(),
        });
    } else {
        changes.push(Change::UnsupportedEnumChange { name: name(), from: old.clone(), to: new.clone(), detail: blockers.join("; ") });
    }
}

/// Whether `column` of `table` is converted by recreating `enum_name`: its type is the enum in
/// both models (the effective columns, so a partitioned parent's column counts for its partitions).
fn enum_converted_column(a: &Model, b: &Model, table: &QualName, column: &str, enum_name: &QualName) -> bool {
    let in_a = a.table_columns(table).and_then(|cs| cs.into_iter().find(|c| c.name == column));
    let in_b = b.table_columns(table).and_then(|cs| cs.into_iter().find(|c| c.name == column));
    matches!((in_a, in_b), (Some(x), Some(y)) if x.type_ref.as_ref() == Some(enum_name) && y.type_ref.as_ref() == Some(enum_name))
}

/// Whether the foreign key `c` on `table` touches a column converted by recreating `enum_name`,
/// on the referencing side (`c.columns`) or the referenced side (`c.references`).
fn fk_touches_converted(c: &Constraint, table: &QualName, a: &Model, b: &Model, enum_name: &QualName) -> bool {
    if c.kind != ConstraintKind::ForeignKey {
        return false;
    }
    let Some(references) = &c.references else { return false };
    c.columns.iter().any(|col| enum_converted_column(a, b, table, col, enum_name))
        || references.columns.iter().any(|col| enum_converted_column(a, b, &references.table, col, enum_name))
}

/// Whether the server printed `text` (a constraint or index definition) casting to `name`:
/// `::name` or `::schema.name`, also `::name[]`. Textual and conservative, like the planner's
/// policy matching.
fn casts_to(text: &str, name: &QualName) -> bool {
    casts_to_any(text, &[&name.to_string(), &quote_ident(&name.name)])
}

/// Whether `text`, which inspection had the server print with only `pg_catalog` in the `search_path`
/// (a view's definition), casts to `name`. There a type of the model always has its schema: a bare
/// `::date` is the built-in type, also when a table is called `public.date`.
fn casts_to_qualified(text: &str, name: &QualName) -> bool {
    casts_to_any(text, &[&name.to_string()])
}

fn casts_to_any(text: &str, printed: &[&str]) -> bool {
    text.match_indices("::").any(|(i, _)| {
        let rest = &text[i + 2..];
        printed.iter().any(|n| {
            rest.strip_prefix(n).is_some_and(|after| !after.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$'))
        })
    })
}

fn domain_constraint_target(domain: &QualName, c: &DomainConstraint) -> CommentTarget {
    CommentTarget::DomainConstraint { domain: domain.clone(), name: c.name.clone() }
}

/// Whether a domain has to be dropped and created again: `ALTER DOMAIN` changes neither of these.
fn other_base(old: &Domain, new: &Domain) -> bool {
    old.base_type != new.base_type || old.collation != new.collation
}

fn diff_domains(a: &Model, b: &Model, changes: &mut Vec<Change>) {
    for (name, d) in &b.domains {
        match a.domains.get(name) {
            None => create_domain(d, changes),
            Some(old) if other_base(old, d) => {
                let used_by = kept_users(a, b, name);
                if used_by.is_empty() {
                    changes.push(Change::DropDomain(old.clone()));
                    create_domain(d, changes);
                } else {
                    changes.push(Change::UnsupportedDomainChange {
                        name: name.clone(),
                        from: old.base_type_clause(),
                        to: d.base_type_clause(),
                        used_by,
                    });
                }
            }
            Some(old) => diff_domain(old, d, changes),
        }
    }
    for d in a.domains.values().filter(|d| !b.domains.contains_key(&d.name)) {
        changes.push(Change::DropDomain(d.clone()));
    }
}

/// A new domain: created with its validated checks, then its `NOT VALID` ones added.
fn create_domain(d: &Domain, changes: &mut Vec<Change>) {
    let mut created = d.clone();
    created.constraints.retain(|c| c.validated);
    changes.push(Change::CreateDomain(created));
    set_comment(CommentTarget::Type(d.name.clone()), None, d.comment.as_ref(), changes);
    for c in &d.constraints {
        if !c.validated {
            changes.push(Change::AddDomainConstraint { domain: d.name.clone(), constraint: c.clone() });
        }
        set_comment(domain_constraint_target(&d.name, c), None, c.comment.as_ref(), changes);
    }
}

/// A domain both models have, with the same base type.
fn diff_domain(a: &Domain, b: &Domain, changes: &mut Vec<Change>) {
    let name = || b.name.clone();
    match (&a.default, &b.default) {
        (_, Some(new)) if a.default.as_ref() != Some(new) => {
            changes.push(Change::SetDomainDefault { name: name(), default: new.clone(), functions: b.default_functions.clone() })
        }
        (Some(_), None) => changes.push(Change::DropDomainDefault { name: name(), functions: vec![] }),
        _ => {}
    }
    match (a.not_null, b.not_null) {
        (false, true) => changes.push(Change::SetDomainNotNull { name: name() }),
        (true, false) => changes.push(Change::DropDomainNotNull { name: name() }),
        _ => {}
    }
    for c in &b.constraints {
        let target = domain_constraint_target(&b.name, c);
        match a.constraint(&c.name) {
            // Validating is the one change made in place.
            Some(o) if o.body() == c.body() && (o.validated == c.validated || c.validated) => {
                if !o.validated && c.validated {
                    changes.push(Change::ValidateDomainConstraint { domain: name(), name: c.name.clone() });
                }
                set_comment(target, o.comment.as_ref(), c.comment.as_ref(), changes);
            }
            Some(o) => {
                changes.push(Change::DropDomainConstraint { domain: name(), constraint: o.clone() });
                changes.push(Change::AddDomainConstraint { domain: name(), constraint: c.clone() });
                set_comment(target, None, c.comment.as_ref(), changes);
            }
            None => {
                changes.push(Change::AddDomainConstraint { domain: name(), constraint: c.clone() });
                set_comment(target, None, c.comment.as_ref(), changes);
            }
        }
    }
    for o in a.constraints.iter().filter(|o| b.constraint(&o.name).is_none()) {
        changes.push(Change::DropDomainConstraint { domain: name(), constraint: o.clone() });
    }
    set_comment(CommentTarget::Type(name()), a.comment.as_ref(), b.comment.as_ref(), changes);
}

/// The types that are of another kind in `b` while something keeps using them.
fn diff_type_kinds(a: &Model, b: &Model, changes: &mut Vec<Change>) {
    // Only what a column, an attribute or a domain uses can be kept.
    let columns = a.tables.values().flat_map(|t| t.columns.iter().filter_map(|c| c.type_ref.as_ref()));
    let attributes = a.composites.values().flat_map(|c| c.attributes.iter().filter_map(|at| at.type_ref.as_ref()));
    let used: BTreeSet<&QualName> = columns.chain(attributes).chain(a.domains.values().filter_map(|d| d.base_ref.as_ref())).collect();
    for name in used {
        let (Some(from), Some(to)) = (type_kind(a, name), type_kind(b, name)) else { continue };
        if from == to {
            continue;
        }
        let used_by = kept_users(a, b, name);
        if !used_by.is_empty() {
            changes.push(Change::UnsupportedTypeChange { name: name.clone(), from: from.to_owned(), to: to.to_owned(), used_by });
        }
    }
}

/// What in `a` uses type `ty` directly and keeps using it in `b`: table columns, composite type
/// attributes and domains over it, as messages name them. A domain that gets another base type
/// ([`other_base`]) is dropped and created again, so it does not keep `ty`.
fn kept_users(a: &Model, b: &Model, ty: &QualName) -> Vec<String> {
    let uses = |r: &Option<QualName>| r.as_ref() == Some(ty);
    let mut out = Vec::new();
    for t in a.tables.values() {
        for c in t.columns.iter().filter(|c| uses(&c.type_ref)) {
            if b.tables.get(&t.name).and_then(|n| n.column(&c.name)).is_some_and(|n| uses(&n.type_ref)) {
                out.push(format!("column {}.{}", t.name, quote_ident(&c.name)));
            }
        }
    }
    for comp in a.composites.values() {
        for at in comp.attributes.iter().filter(|at| uses(&at.type_ref)) {
            if b.composites.get(&comp.name).and_then(|n| n.attribute(&at.name)).is_some_and(|n| uses(&n.type_ref)) {
                out.push(format!("attribute {}.{}", comp.name, quote_ident(&at.name)));
            }
        }
    }
    for d in a.domains.values().filter(|d| uses(&d.base_ref)) {
        if b.domains.get(&d.name).is_some_and(|n| uses(&n.base_ref) && !other_base(d, n)) {
            out.push(format!("domain {}", d.name));
        }
    }
    out
}

/// The types a value of type `root` holds in `m`, itself included: through arrays, domains and
/// composite types.
fn reach(m: &Model, root: &QualName) -> BTreeSet<QualName> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![root.clone()];
    while let Some(ty) = stack.pop() {
        if !seen.insert(ty.clone()) {
            continue;
        }
        if let Some(d) = m.domains.get(&ty) {
            stack.extend(d.base_ref.clone());
        }
        if let Some(comp) = m.composites.get(&ty) {
            stack.extend(comp.attributes.iter().filter_map(|at| at.type_ref.clone()));
        }
    }
    seen
}

/// The types of `a` that table columns use and keep using in `b`, directly or through arrays,
/// domains and composite types, each with those columns (as messages name them). A column whose
/// type changes counts for the types both its old type (in `a`) and its new type (in `b`) reach:
/// it holds them before and after, so no order of the steps can end the use.
fn types_in_use(a: &Model, b: &Model) -> BTreeMap<QualName, Vec<String>> {
    let mut out: BTreeMap<QualName, Vec<String>> = BTreeMap::new();
    for t in a.tables.values() {
        for c in &t.columns {
            let Some(root) = &c.type_ref else { continue };
            let Some(new_root) = b.tables.get(&t.name).and_then(|n| n.column(&c.name)).and_then(|n| n.type_ref.as_ref()) else {
                continue;
            };
            let label = format!("column {}.{}", t.name, quote_ident(&c.name));
            let mut held = reach(a, root);
            if new_root != root {
                let after = reach(b, new_root);
                held.retain(|ty| after.contains(ty));
            }
            for ty in held {
                out.entry(ty).or_default().push(label.clone());
            }
        }
    }
    out
}

/// The types other than `ty` whose values hold `ty` in `a` or in `b`: domains over it and composite
/// types with an attribute of it, directly or through each other (arrays are seen through, as
/// `type_ref` is the element type).
fn holders(a: &Model, b: &Model, ty: &QualName) -> Vec<QualName> {
    let mut out = BTreeSet::new();
    for m in [a, b] {
        let mut held = BTreeSet::from([ty.clone()]);
        loop {
            let holds = |r: &Option<QualName>| r.as_ref().is_some_and(|r| held.contains(r));
            let new: Vec<QualName> = m
                .domains
                .values()
                .filter(|d| holds(&d.base_ref))
                .map(|d| d.name.clone())
                .chain(m.composites.values().filter(|c| c.attributes.iter().any(|at| holds(&at.type_ref))).map(|c| c.name.clone()))
                .filter(|n| !held.contains(n))
                .collect();
            if new.is_empty() {
                break;
            }
            held.extend(new);
        }
        held.remove(ty);
        out.extend(held);
    }
    out.into_iter().collect()
}

fn attribute_target(composite: &QualName, attribute: &str) -> CommentTarget {
    CommentTarget::Attribute { composite: composite.clone(), attribute: attribute.to_owned() }
}

fn diff_composites(a: &Model, b: &Model, changes: &mut Vec<Change>) {
    let in_use = types_in_use(a, b);
    for (name, c) in &b.composites {
        let Some(old) = a.composites.get(name) else {
            changes.push(Change::CreateCompositeType(c.clone()));
            set_comment(CommentTarget::Type(name.clone()), None, c.comment.as_ref(), changes);
            for at in &c.attributes {
                set_comment(attribute_target(name, &at.name), None, at.comment.as_ref(), changes);
            }
            continue;
        };
        for at in &c.attributes {
            let Some(o) = old.attribute(&at.name) else {
                changes.push(Change::AddAttribute { composite: name.clone(), attribute: at.clone() });
                set_comment(attribute_target(name, &at.name), None, at.comment.as_ref(), changes);
                continue;
            };
            if o.type_name != at.type_name || o.collation != at.collation {
                match in_use.get(name) {
                    Some(used_by) => changes.push(Change::UnsupportedCompositeChange {
                        name: name.clone(),
                        attribute: at.name.clone(),
                        from: o.type_clause(),
                        to: at.type_clause(),
                        used_by: used_by.clone(),
                    }),
                    None => changes.push(Change::AlterAttributeType {
                        composite: name.clone(),
                        attribute: at.name.clone(),
                        type_name: at.type_name.clone(),
                        collation: at.collation.clone(),
                        type_ref: at.type_ref.clone(),
                        old_type_ref: o.type_ref.clone(),
                        holders: holders(a, b, name),
                    }),
                }
            }
            set_comment(attribute_target(name, &at.name), o.comment.as_ref(), at.comment.as_ref(), changes);
        }
        for o in old.attributes.iter().filter(|o| c.attribute(&o.name).is_none()) {
            changes.push(Change::DropAttribute { composite: name.clone(), attribute: o.name.clone(), type_ref: o.type_ref.clone() });
        }
        set_comment(CommentTarget::Type(name.clone()), old.comment.as_ref(), c.comment.as_ref(), changes);
    }
    for c in a.composites.values().filter(|c| !b.composites.contains_key(&c.name)) {
        changes.push(Change::DropCompositeType(c.clone()));
    }
}

/// `owned` gives the sequences dropped with a column of `a` (see [`implicit_sequence_drops`]).
fn diff_table(a: &Table, b: &Table, owned: &dyn Fn(&str) -> Vec<QualName>, changes: &mut Vec<Change>) {
    let table = &b.name;
    set_comment(CommentTarget::Table(table.clone()), a.comment.as_ref(), b.comment.as_ref(), changes);
    if a.unlogged != b.unlogged {
        changes.push(Change::SetTablePersistence { table: table.clone(), unlogged: b.unlogged });
    }
    let (set, reset) = reloptions_diff(&a.reloptions, &b.reloptions);
    if !set.is_empty() || !reset.is_empty() {
        changes.push(Change::AlterTableOptions { table: table.clone(), set, reset });
    }
    // Indexes dropped or recreated by the diff: standalone indexes whose definition changed or
    // that are gone, and primary key, unique or exclusion constraints (whose index has their name)
    // that are replaced.
    let mut replaced_indexes: BTreeSet<&str> =
        a.indexes.iter().filter(|o| b.index(&o.name).is_none_or(|i| i.definition != o.definition)).map(|o| o.name.as_str()).collect();
    replaced_indexes.extend(
        a.constraints
            .iter()
            .filter(|c| {
                matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion)
                    && b.constraint(&c.name).is_none_or(|n| n.definition != c.definition)
            })
            .map(|c| c.name.as_str()),
    );
    let has_index = |t: &Table, name: &str| {
        let keys = t
            .constraints
            .iter()
            .chain(&t.inherited.constraints)
            .filter(|c| matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion));
        t.indexes.iter().chain(&t.inherited.indexes).any(|i| i.name == name) || keys.into_iter().any(|c| c.name == name)
    };
    // Not there: dropped for a function it calls ([`Dropped::take_from`]).
    let taken = |index: &str| !has_index(a, index);
    if let (ReplicaIdentity::Index(old), ReplicaIdentity::Index(new)) = (&a.replica_identity, &b.replica_identity)
        && old != new
        && taken(old)
    {
        // The new index can need what comes back only after the old one goes: reset in between.
        for (from, to) in [(&a.replica_identity, &ReplicaIdentity::Default), (&ReplicaIdentity::Default, &b.replica_identity)] {
            changes.push(Change::AlterReplicaIdentity { table: table.clone(), from: from.clone(), to: to.clone() });
        }
    } else if a.replica_identity != b.replica_identity {
        changes.push(Change::AlterReplicaIdentity {
            table: table.clone(),
            from: a.replica_identity.clone(),
            to: b.replica_identity.clone(),
        });
    } else if let ReplicaIdentity::Index(index) = &a.replica_identity
        && (replaced_indexes.contains(index.as_str()) || taken(index) && has_index(b, index))
    {
        // The index the identity uses is dropped and created again: reset first, set it after.
        changes.push(Change::AlterReplicaIdentity {
            table: table.clone(),
            from: ReplicaIdentity::Index(index.clone()),
            to: ReplicaIdentity::Default,
        });
        if has_index(b, index) {
            changes.push(Change::AlterReplicaIdentity {
                table: table.clone(),
                from: ReplicaIdentity::Default,
                to: ReplicaIdentity::Index(index.clone()),
            });
        }
    }
    for col in &b.columns {
        let Some(old) = a.column(&col.name) else {
            changes.push(Change::AddColumn { table: table.clone(), column: col.clone() });
            set_comment(CommentTarget::Column { table: table.clone(), column: col.name.clone() }, None, col.comment.as_ref(), changes);
            column_attributes(table, &col.name, col, changes);
            continue;
        };
        let column = || col.name.clone();
        if old.type_name != col.type_name || old.collation != col.collation {
            changes.push(Change::AlterColumnType {
                table: table.clone(),
                column: column(),
                type_name: col.type_name.clone(),
                type_ref: col.type_ref.clone(),
                old_type_ref: old.type_ref.clone(),
                using: None,
                collation: col.collation.clone(),
                // Given by [`diff`], which has the other tables.
                partitions: Vec::new(),
                no_cast_from: None,
            });
        }
        let mut generated = generated::change(table, (old, &a.columns), (col, &b.columns), &[]);
        let type_changed = old.type_name != col.type_name;
        if type_changed {
            // ALTER COLUMN TYPE resets storage and compression to the new type's defaults, so an
            // explicit desired value must be set again even when the old column already had it.
            if let Some(s) = &col.storage {
                changes.push(Change::SetColumnStorage { table: table.clone(), column: column(), storage: s.mode });
            }
            if let Some(c) = col.compression {
                changes.push(Change::SetColumnCompression { table: table.clone(), column: column(), compression: Some(c) });
            }
        } else {
            if old.storage.as_ref().map(|s| s.mode) != col.storage.as_ref().map(|s| s.mode) {
                let storage = match &col.storage {
                    Some(s) => Some(s.mode),
                    None => old.storage.as_ref().map(|s| s.type_default),
                };
                if let Some(storage) = storage {
                    changes.push(Change::SetColumnStorage { table: table.clone(), column: column(), storage });
                }
            }
            if old.compression != col.compression {
                changes.push(Change::SetColumnCompression { table: table.clone(), column: column(), compression: col.compression });
            }
        }
        match (&old.default, &col.default) {
            (_, Some(new)) if old.default.as_ref() != Some(new) => {
                changes.push(Change::SetDefault {
                    table: table.clone(),
                    column: column(),
                    default: new.clone(),
                    sequences: col.default_sequences.clone(),
                    old_sequences: old.default_sequences.clone(),
                    functions: col.default_functions.clone(),
                    ancestors: vec![],
                });
            }
            (Some(_), None) => changes.push(Change::DropDefault {
                table: table.clone(),
                column: column(),
                sequences: old.default_sequences.clone(),
                functions: vec![],
                ancestors: vec![],
            }),
            _ => {}
        }
        match (&old.identity, &col.identity) {
            (None, Some(new)) => changes.push(Change::AddIdentity {
                table: table.clone(),
                column: column(),
                type_name: col.type_name.clone(),
                identity: new.clone(),
                continues: None,
            }),
            (Some(from), None) => changes.push(Change::DropIdentity {
                table: table.clone(),
                column: column(),
                sequence: from.sequence_name(table, &col.name),
                continued_by: None,
            }),
            (Some(from), Some(to)) if from != to || old.type_name != col.type_name => changes.push(Change::AlterIdentity {
                table: table.clone(),
                column: column(),
                type_name: col.type_name.clone(),
                from: from.clone(),
                to: to.clone(),
                type_changed: old.type_name != col.type_name,
            }),
            _ => {}
        }
        set_comment(CommentTarget::Column { table: table.clone(), column: column() }, old.comment.as_ref(), col.comment.as_ref(), changes);
        // The values of a new expression may be null only where the column can be, and `SET NOT NULL`
        // is for the new values: the planner keeps the order of these.
        if !old.not_null {
            changes.extend(generated.take());
        }
        match (old.not_null, col.not_null) {
            (false, true) => changes.push(Change::SetNotNull { table: table.clone(), column: column(), ancestors: vec![] }),
            (true, false) => changes.push(Change::DropNotNull { table: table.clone(), column: column(), ancestors: vec![] }),
            _ => {}
        }
        changes.extend(generated);
    }
    for old in a.columns.iter().filter(|c| b.column(&c.name).is_none()) {
        changes.push(Change::DropColumn {
            table: table.clone(),
            column: old.name.clone(),
            type_ref: old.type_ref.clone(),
            sequences: old.default_sequences.clone(),
            owned_sequences: owned(&old.name),
            functions: old.default_functions.clone(),
            partitions: vec![],
            not_null_names: vec![],
        });
    }
    for i in &b.indexes {
        match a.index(&i.name) {
            Some(o) if o.definition == i.definition => set_comment(index_target(table, i), o.comment.as_ref(), i.comment.as_ref(), changes),
            Some(o) => {
                changes.push(Change::DropIndex { table: table.clone(), index: o.clone() });
                changes.push(Change::CreateIndex { table: table.clone(), index: i.clone(), partitions: Vec::new(), ancestors: Vec::new() });
                set_comment(index_target(table, i), None, i.comment.as_ref(), changes);
            }
            None => {
                changes.push(Change::CreateIndex { table: table.clone(), index: i.clone(), partitions: Vec::new(), ancestors: Vec::new() });
                set_comment(index_target(table, i), None, i.comment.as_ref(), changes);
            }
        }
    }
    for o in a.indexes.iter().filter(|o| b.index(&o.name).is_none()) {
        changes.push(Change::DropIndex { table: table.clone(), index: o.clone() });
    }
}

/// The storage and compression changes for a new column.
fn column_attributes(table: &QualName, column: &str, col: &Column, changes: &mut Vec<Change>) {
    if let Some(storage) = col.storage.as_ref().map(|s| s.mode) {
        changes.push(Change::SetColumnStorage { table: table.clone(), column: column.to_owned(), storage });
    }
    if col.compression.is_some() {
        changes.push(Change::SetColumnCompression { table: table.clone(), column: column.to_owned(), compression: col.compression });
    }
}

/// The option name of a `reloptions` entry (`fillfactor=70` -> `fillfactor`).
fn option_name(entry: &str) -> &str {
    entry.split_once('=').map_or(entry, |(name, _)| name)
}

/// The options to `SET` and names to `RESET` to turn sorted `old` reloptions into sorted `new`.
fn reloptions_diff(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let by_name =
        |entries: &[String]| -> BTreeMap<String, String> { entries.iter().map(|e| (option_name(e).to_owned(), e.clone())).collect() };
    let (old, new) = (by_name(old), by_name(new));
    let set: Vec<String> = new.iter().filter(|(name, entry)| old.get(*name) != Some(*entry)).map(|(_, e)| e.clone()).collect();
    let reset: Vec<String> = old.keys().filter(|name| !new.contains_key(*name)).cloned().collect();
    (set, reset)
}

fn index_target(table: &QualName, i: &Index) -> CommentTarget {
    CommentTarget::Index { table: table.clone(), name: i.name.clone() }
}

/// The indexes of tables both models have that stop existing under their name: dropped, or
/// dropped and created again.
fn removed_indexes(a: &Model, b: &Model) -> BTreeSet<(QualName, String)> {
    let mut out = BTreeSet::new();
    for new in b.tables.values() {
        let Some(old) = a.tables.get(&new.name) else { continue };
        for o in &old.indexes {
            if new.index(&o.name).is_none_or(|i| i.definition != o.definition) {
                out.insert((new.name.clone(), o.name.clone()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pgmig_model::{ColumnStorage, Inherited};

    #[test]
    fn a_type_name_without_its_modifier_is_what_a_cast_names() {
        for (name, bare) in [
            ("integer", "integer"),
            ("numeric(10,2)", "numeric"),
            ("character varying(40)[]", "character varying[]"),
            ("timestamp(3) with time zone", "timestamp with time zone"),
            ("interval day to second(3)", "interval"),
            ("interval(3)[]", "interval[]"),
            ("bpchar", "character"),
            ("public.vector(3)", "public.vector"),
            ("public.\"a(b)\"", "public.\"a(b)\""),
        ] {
            assert_eq!(without_modifier(name), bare);
        }
    }

    /// Kind names are part of pgmig's interface (`skip`): they are the changes' `kind` tags.
    #[test]
    fn kinds_are_named_like_the_changes_tags() {
        for kind in ChangeKind::ALL {
            assert_eq!(serde_json::to_string(kind).expect("serialize"), format!("\"{kind}\""));
            assert_eq!(kind.as_str().parse::<ChangeKind>(), Ok(*kind));
        }
        let changes = [
            Change::DropSchema("app".into()),
            Change::DropNotNull { table: QualName::new("public", "t"), column: "c".into(), ancestors: vec![] },
            Change::SetComment { target: CommentTarget::Schema("app".into()), comment: None },
        ];
        for c in &changes {
            let json = serde_json::to_value(c).expect("serialize");
            assert_eq!(json["kind"], c.kind().as_str());
        }
        assert_eq!(changes[1].object(), "public.t.c");
        assert_eq!(changes[2].object(), "schema app");
        let err = "drop_tables".parse::<ChangeKind>().expect_err("unknown");
        assert!(
            err.to_string().starts_with("unknown kind of change \"drop_tables\" (expected one of create_schema, drop_schema,"),
            "{err}"
        );
    }

    pub(crate) fn col(name: &str, type_name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: type_name.into(),
            type_ref: None,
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

    fn model(columns: Vec<Column>) -> Model {
        let mut m = Model::empty_database();
        let name = QualName::new("public", "t");
        m.tables.insert(
            name.clone(),
            Table {
                name,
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
            },
        );
        m
    }

    #[test]
    fn a_type_change_resets_storage_and_compression_to_the_new_types_defaults() {
        let mut old = col("c", "text");
        old.storage = Some(ColumnStorage { mode: StorageMode::External, type_default: StorageMode::Extended });
        old.compression = Some(ColumnCompression::Pglz);
        let mut new = col("c", "varchar(10)");
        new.compression = Some(ColumnCompression::Pglz);
        let changes = diff(&model(vec![old.clone()]), &model(vec![new]));
        assert!(changes.iter().any(|c| matches!(c, Change::AlterColumnType { .. })));
        // The type change resets storage to the new type's default, which is what an unset
        // desired storage means; an explicit desired compression is set again.
        assert!(!changes.iter().any(|c| matches!(c, Change::SetColumnStorage { .. })), "{changes:?}");
        assert!(
            changes.iter().any(|c| matches!(c, Change::SetColumnCompression { compression: Some(ColumnCompression::Pglz), .. })),
            "{changes:?}"
        );
        // Same type: the old explicit storage is cleared to the type's default, compression is left.
        let plain = col("c", "text");
        let changes = diff(&model(vec![old.clone()]), &model(vec![plain]));
        assert!(changes.iter().any(|c| matches!(c, Change::SetColumnStorage { storage: StorageMode::Extended, .. })), "{changes:?}");
        assert!(changes.iter().any(|c| matches!(c, Change::SetColumnCompression { compression: None, .. })), "{changes:?}");
        assert!(diff(&model(vec![old.clone()]), &model(vec![old])).is_empty());
    }

    #[test]
    fn type_changes_without_an_assignment_cast_convert_using_one_and_move_the_default() {
        let with_default = |name: &str, type_name: &str, default: &str| Column { default: Some(default.into()), ..col(name, type_name) };
        let a = model(vec![with_default("n", "text", "'1'::text"), with_default("m", "text", "f()"), col("k", "bigint")]);
        let b = model(vec![with_default("n", "integer", "1"), with_default("m", "integer", "f()"), col("k", "integer")]);
        let mut asked = Vec::new();
        let changes = add_casts(diff(&a, &b), &a, &b, &mut |from, to| {
            let CastFrom::Type(from) = from else { panic!("{from:?}") };
            asked.push(format!("{from} -> {to}"));
            if from == "bigint" { Cast::Assignment } else { Cast::Explicit }
        });
        assert_eq!(asked, ["text -> integer", "text -> integer", "bigint -> integer"]);
        let t = QualName::new("public", "t");
        let alter = |column: &str, using: Option<&str>| Change::AlterColumnType {
            table: t.clone(),
            column: column.into(),
            type_name: "integer".into(),
            type_ref: None,
            old_type_ref: None,
            using: using.map(Into::into),

            collation: None,
            partitions: vec![],
            no_cast_from: None,
        };
        let set = |column: &str, default: &str| Change::SetDefault {
            table: t.clone(),
            column: column.into(),
            default: default.into(),
            sequences: vec![],
            old_sequences: vec![],
            ancestors: vec![],
            functions: Vec::new(),
        };
        let drop = |column: &str| Change::DropDefault {
            table: t.clone(),
            column: column.into(),
            sequences: vec![],
            functions: vec![],
            ancestors: vec![],
        };
        assert_eq!(
            changes,
            [
                alter("n", Some("n::integer")),
                set("n", "1"),
                alter("m", Some("m::integer")),
                alter("k", None),
                drop("n"),
                // Unchanged, so not in the diff; set again after the type change.
                drop("m"),
                set("m", "f()"),
            ]
        );
    }

    #[test]
    fn identical_models_have_no_changes() {
        let m = model(vec![col("id", "integer")]);
        assert!(diff(&m, &m).is_empty());
    }

    #[test]
    fn column_order_is_ignored() {
        let a = model(vec![col("a", "integer"), col("b", "text")]);
        let b = model(vec![col("b", "text"), col("a", "integer")]);
        assert!(diff(&a, &b).is_empty());
    }

    #[test]
    fn column_changes() {
        let a = model(vec![col("id", "integer"), col("gone", "text")]);
        let mut id = col("id", "bigint");
        id.not_null = true;
        let b = model(vec![id, col("new", "text")]);
        let t = QualName::new("public", "t");
        assert_eq!(
            diff(&a, &b),
            vec![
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
                Change::SetNotNull { table: t.clone(), column: "id".into(), ancestors: vec![] },
                Change::AddColumn { table: t.clone(), column: col("new", "text") },
                Change::DropColumn {
                    table: t,
                    column: "gone".into(),
                    type_ref: None,
                    sequences: vec![],
                    owned_sequences: vec![],
                    functions: vec![],
                    partitions: vec![],
                    not_null_names: vec![],
                },
            ]
        );
    }

    fn commented(comment: Option<&str>) -> Model {
        let mut m = Model::empty_database();
        m.schemas.insert("app".into(), pgmig_model::Schema { name: "app".into(), comment: comment.map(Into::into) });
        let mut c = col("id", "integer");
        c.comment = comment.map(Into::into);
        let name = QualName::new("public", "t");
        m.tables.insert(
            name.clone(),
            Table {
                name,
                columns: vec![c],
                comment: comment.map(Into::into),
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
            },
        );
        m
    }

    fn set(target: CommentTarget, comment: Option<&str>) -> Change {
        Change::SetComment { target, comment: comment.map(Into::into) }
    }

    fn targets() -> [CommentTarget; 3] {
        let t = QualName::new("public", "t");
        [CommentTarget::Schema("app".into()), CommentTarget::Table(t.clone()), CommentTarget::Column { table: t, column: "id".into() }]
    }

    #[test]
    fn comments_are_set_changed_and_removed() {
        for (from, to) in [(None, Some("a")), (Some("a"), Some("b")), (Some("a"), None)] {
            let expected: Vec<Change> =
                [targets()[0].clone(), targets()[1].clone(), targets()[2].clone()].into_iter().map(|t| set(t, to)).collect();
            assert_eq!(diff(&commented(from), &commented(to)), expected, "{from:?} -> {to:?}");
        }
        let m = commented(Some("same"));
        assert!(diff(&m, &m).is_empty());
    }

    #[test]
    fn new_objects_carry_their_comments_and_dropped_ones_need_none() {
        let mut with = commented(Some("c"));
        with.schemas.remove("public");
        let base = Model::default();
        let created = diff(&base, &with);
        assert!(created.iter().any(|c| matches!(c, Change::CreateTable(_))));
        for t in targets() {
            assert!(created.contains(&set(t, Some("c"))));
        }
        let dropped = diff(&with, &base);
        assert!(!dropped.iter().any(|c| matches!(c, Change::SetComment { .. })), "{dropped:?}");
    }

    #[test]
    fn a_comment_added_with_a_new_column_follows_the_column() {
        let a = model(vec![col("id", "integer")]);
        let mut n = col("note", "text");
        n.comment = Some("hi".into());
        let b = model(vec![col("id", "integer"), n.clone()]);
        let t = QualName::new("public", "t");
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::AddColumn { table: t.clone(), column: n },
                set(CommentTarget::Column { table: t, column: "note".into() }, Some("hi"))
            ]
        );
    }

    #[test]
    fn the_public_schemas_default_comment_is_not_a_difference() {
        assert!(diff(&Model::empty_database(), &Model::empty_database()).is_empty());
    }

    #[test]
    fn extensions_are_created_altered_and_dropped_by_name() {
        let ext = |schema: &str, version: &str| Extension { name: "citext".into(), schema: schema.into(), version: version.into() };
        let mut b = Model::empty_database();
        b.extensions.insert("citext".into(), ext("public", "1.8"));
        assert_eq!(diff(&Model::empty_database(), &b), vec![Change::CreateExtension(ext("public", "1.8"))]);
        assert_eq!(diff(&b, &Model::empty_database()), vec![Change::DropExtension(ext("public", "1.8"))]);
        assert!(diff(&b, &b).is_empty());
        // A version difference alone is no difference (see `Extension::version`).
        let mut newer = b.clone();
        newer.extensions.insert("citext".into(), ext("public", "1.9"));
        assert!(diff(&b, &newer).is_empty(), "version drift is not planned: {:?}", diff(&b, &newer));
        // The backend-default namespaces compare equal (see `extension_schema_key`): a pgmem
        // shadow's `public` against a Postgres target's `pg_catalog` plans no SET SCHEMA.
        let mut catalog = b.clone();
        catalog.extensions.insert("citext".into(), ext("pg_catalog", "1.8"));
        assert!(diff(&b, &catalog).is_empty(), "public vs pg_catalog is no difference: {:?}", diff(&b, &catalog));
        assert!(diff(&catalog, &b).is_empty());
        // A non-default schema still compares normally, both ways.
        let mut moved = b.clone();
        moved.extensions.insert("citext".into(), ext("ext", "1.8"));
        assert_eq!(diff(&b, &moved), vec![Change::AlterExtension { from: ext("public", "1.8"), to: ext("ext", "1.8") }]);
        assert_eq!(Change::CreateExtension(ext("public", "1.8")).object(), "citext");
        assert_eq!("alter_extension".parse::<ChangeKind>(), Ok(ChangeKind::AlterExtension));
    }

    fn enums(labels: &[&str]) -> Model {
        let mut m = Model::empty_database();
        let name = QualName::new("public", "mood");
        m.enums.insert(name.clone(), Enum { name, labels: labels.iter().map(|l| l.to_string()).collect(), comment: None });
        m
    }

    fn mood() -> QualName {
        QualName::new("public", "mood")
    }

    fn add(value: &str, position: EnumPosition) -> Change {
        Change::AddEnumValue { name: mood(), value: value.into(), position }
    }

    #[test]
    fn enums_are_created_and_dropped() {
        let m = enums(&["a"]);
        let e = m.enums[&mood()].clone();
        assert_eq!(diff(&Model::empty_database(), &m), vec![Change::CreateEnum(e.clone())]);
        assert_eq!(diff(&m, &Model::empty_database()), vec![Change::DropEnum(e)]);
        assert!(diff(&m, &m).is_empty());
    }

    #[test]
    fn new_values_are_added_at_their_positions_left_to_right() {
        use EnumPosition::{After, Before, End};
        assert_eq!(
            diff(&enums(&["b", "d"]), &enums(&["a0", "a1", "b", "c", "d", "e"])),
            vec![add("a0", Before("b".into())), add("a1", After("a0".into())), add("c", After("b".into())), add("e", After("d".into())),]
        );
        assert_eq!(diff(&enums(&[]), &enums(&["x", "y"])), vec![add("x", End), add("y", After("x".into()))]);
    }

    #[test]
    fn one_value_replaced_in_place_is_a_rename() {
        assert_eq!(
            diff(&enums(&["a", "b", "c"]), &enums(&["a", "x", "c"])),
            vec![Change::RenameEnumValue { name: mood(), from: "b".into(), to: "x".into() }]
        );
    }

    #[test]
    fn removals_reorders_and_mixed_changes_recreate_the_type() {
        for (from, to) in [
            (&["a", "b"][..], &["a"][..]),
            (&["a", "b"], &["b", "a"]),
            (&["a", "b", "c"], &["a", "x", "y"]),
            (&["a", "b"], &["x", "b", "c"]),
            (&["a", "b", "c"], &["a", "c", "x"]),
        ] {
            let recreated = Change::RecreateEnum {
                name: mood(),
                from: from.iter().map(|l| l.to_string()).collect(),
                to: to.iter().map(|l| l.to_string()).collect(),
                columns: vec![],
                constraints: vec![],
                indexes: vec![],
                comment: None,
            };
            assert_eq!(diff(&enums(from), &enums(to)), vec![recreated], "{from:?} -> {to:?}");
        }
    }

    fn enum_column(name: &str, type_name: &str, default: Option<&str>) -> Column {
        Column {
            name: name.into(),
            type_name: type_name.into(),
            type_ref: Some(mood()),
            not_null: false,
            not_null_name: None,
            default: default.map(Into::into),
            comment: None,
            default_sequences: vec![],
            default_functions: Vec::new(),
            identity: None,

            collation: None,
            compression: None,
            generated: None,

            storage: None,
        }
    }

    fn table_with(name: &QualName, columns: Vec<Column>) -> Table {
        Table {
            name: name.clone(),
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

    #[test]
    fn a_removal_converts_the_columns_of_every_table() {
        let people = QualName::new("public", "people");
        let tickets = QualName::new("public", "tickets");
        let with_tables = |labels: &[&str], people_default: Option<&str>| {
            let mut m = enums(labels);
            let default = people_default.map(|d| format!("'{d}'::public.mood"));
            m.tables.insert(
                people.clone(),
                table_with(&people, vec![col("id", "integer"), enum_column("mood", "public.mood", default.as_deref())]),
            );
            m.tables.insert(
                tickets.clone(),
                table_with(
                    &tickets,
                    vec![col("id", "integer"), enum_column("mood", "public.mood", None), enum_column("moods", "public.mood[]", None)],
                ),
            );
            m
        };
        let a = with_tables(&["sad", "ok", "happy"], Some("sad"));
        // The default changes with the removal: it is not restored by the conversion.
        let b = with_tables(&["sad", "happy"], Some("happy"));
        let changes = diff(&a, &b);
        let recreate = changes.iter().find_map(|c| match c {
            Change::RecreateEnum { columns, .. } => Some(columns.clone()),
            _ => None,
        });
        assert_eq!(
            recreate,
            Some(vec![
                EnumColumnUse {
                    table: people.clone(),
                    column: "mood".into(),
                    array: false,
                    default: Some("'sad'::public.mood".into()),
                    preserve_default: false,
                },
                EnumColumnUse { table: tickets.clone(), column: "mood".into(), array: false, default: None, preserve_default: true },
                EnumColumnUse { table: tickets.clone(), column: "moods".into(), array: true, default: None, preserve_default: true },
            ])
        );
        // The changed default is its own change, ordered after the conversion by the planner.
        assert!(changes.iter().any(|c| matches!(c, Change::SetDefault { table, column, .. } if *table == people && column == "mood")));
    }

    #[test]
    fn a_domain_or_composite_over_the_enum_blocks_the_recreation() {
        let mut a = enums(&["a", "b"]);
        let d = QualName::new("public", "d");
        let domain = Domain {
            name: d.clone(),
            base_type: "public.mood".into(),
            base_ref: Some(mood()),
            collation: None,
            default: None,
            default_functions: Vec::new(),
            not_null: false,
            constraints: vec![],
            comment: None,
        };
        a.domains.insert(d.clone(), domain.clone());
        let mut b = enums(&["a"]);
        b.domains.insert(d.clone(), domain);
        assert_eq!(
            diff(&a, &b),
            vec![Change::UnsupportedEnumChange {
                name: mood(),
                from: vec!["a".into(), "b".into()],
                to: vec!["a".into()],
                detail: "domain public.d is over it".into(),
            }]
        );

        let p = QualName::new("public", "p");
        let composite = Composite { name: p.clone(), attributes: vec![attr("m", "public.mood", Some(mood()))], comment: None };
        let mut a = enums(&["a", "b"]);
        a.composites.insert(p.clone(), composite.clone());
        let mut b = enums(&["b", "a"]);
        b.composites.insert(p, composite);
        assert_eq!(
            diff(&a, &b),
            vec![Change::UnsupportedEnumChange {
                name: mood(),
                from: vec!["a".into(), "b".into()],
                to: vec!["b".into(), "a".into()],
                detail: "composite type public.p attribute m uses it".into(),
            }]
        );
    }

    fn fkey(name: &str, definition: &str, column: &str, referenced: &QualName, referenced_column: &str) -> Constraint {
        Constraint {
            name: name.into(),
            kind: ConstraintKind::ForeignKey,
            definition: definition.into(),
            columns: vec![column.into()],
            references: Some(pgmig_model::References {
                table: referenced.clone(),
                columns: vec![referenced_column.into()],
                constraint: None,
            }),
            deferrable: false,
            deferred: false,
            validated: true,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        }
    }

    #[test]
    fn an_unchanged_foreign_key_touching_a_converted_column_is_carried_by_the_recreation() {
        let o = QualName::new("public", "o");
        let c = QualName::new("public", "c");
        let with_fk = |labels: &[&str], definition: &str| {
            let mut m = enums(labels);
            let mut referenced = table_with(&o, vec![enum_column("m", "public.mood", None)]);
            referenced.constraints = vec![Constraint {
                name: "o_pkey".into(),
                kind: ConstraintKind::PrimaryKey,
                definition: "PRIMARY KEY (m)".into(),
                columns: vec!["m".into()],
                references: None,
                deferrable: false,
                deferred: false,
                validated: true,
                comment: None,
                index_definition: None,
                on_partitioned_table: false,
                functions: Vec::new(),
            }];
            m.tables.insert(o.clone(), referenced);
            let mut referencing = table_with(&c, vec![enum_column("m", "public.mood", None)]);
            referencing.constraints = vec![fkey("c_m_fkey", definition, "m", &o, "m")];
            m.tables.insert(c.clone(), referencing);
            m
        };
        let recreated = |m: &Model| {
            diff(m, &with_fk(&["a"], "FOREIGN KEY (m) REFERENCES public.o(m)"))
                .into_iter()
                .find_map(|change| match change {
                    Change::RecreateEnum { constraints, .. } => Some(constraints),
                    _ => None,
                })
                .expect("a recreation")
        };
        // Both sides convert and the key does not change: carried.
        let a = with_fk(&["a", "b"], "FOREIGN KEY (m) REFERENCES public.o(m)");
        assert_eq!(
            recreated(&a),
            vec![EnumConstraintUse {
                table: c.clone(),
                constraint: fkey("c_m_fkey", "FOREIGN KEY (m) REFERENCES public.o(m)", "m", &o, "m")
            }]
        );
        // Only the referenced side converts (the referencing column keeps another type in both
        // models): still carried.
        let referencing_only = |labels: &[&str]| {
            let mut m = enums(labels);
            m.tables.insert(o.clone(), table_with(&o, vec![enum_column("m", "public.mood", None)]));
            let mut referencing = table_with(&c, vec![col("m", "integer")]);
            referencing.constraints = vec![fkey("c_m_fkey", "FOREIGN KEY (m) REFERENCES public.o(m)", "m", &o, "m")];
            m.tables.insert(c.clone(), referencing);
            m
        };
        let standing = diff(&referencing_only(&["a", "b"]), &referencing_only(&["a"]));
        assert_eq!(
            standing.iter().find_map(|change| match change {
                Change::RecreateEnum { constraints, .. } => Some(constraints.len()),
                _ => None,
            }),
            Some(1),
            "{standing:?}"
        );
        // A changed key is its own drop and add, not carried (no double drop).
        let changed = with_fk(&["a", "b"], "FOREIGN KEY (m) REFERENCES public.o(m) ON DELETE CASCADE");
        assert!(recreated(&changed).is_empty(), "{:?}", diff(&changed, &with_fk(&["a"], "FOREIGN KEY (m) REFERENCES public.o(m)")));
    }

    #[test]
    fn a_renamed_foreign_key_changing_deferrability_is_not_carried_by_the_recreation() {
        // `carried` must mirror what `diff` does with the key itself (keep, alter, rename, or its
        // own drop and add): carrying a key the diff drops and adds again would drop it twice.
        let o = QualName::new("public", "o");
        let c = QualName::new("public", "c");
        const PLAIN: &str = "FOREIGN KEY (m) REFERENCES public.o(m)";
        let model = |labels: &[&str], fks: Vec<Constraint>| {
            let mut m = enums(labels);
            m.tables.insert(o.clone(), table_with(&o, vec![enum_column("m", "public.mood", None)]));
            let mut referencing = table_with(&c, vec![enum_column("m", "public.mood", None)]);
            referencing.constraints = fks;
            m.tables.insert(c.clone(), referencing);
            m
        };
        let plain = |name: &str| fkey(name, PLAIN, "m", &o, "m");
        let deferrable = |name: &str| Constraint { deferrable: true, ..fkey(name, &format!("{PLAIN} DEFERRABLE"), "m", &o, "m") };
        let carried = |a: &Model, b: &Model| {
            diff(a, b)
                .into_iter()
                .find_map(|change| match change {
                    Change::RecreateEnum { constraints, .. } => Some(constraints),
                    _ => None,
                })
                .expect("a recreation")
        };
        let names = |uses: &[EnumConstraintUse]| uses.iter().map(|u| u.constraint.name.clone()).collect::<Vec<_>>();

        // Renamed and deferrability changed: the diff drops and adds it (no rename, no alter), so
        // the recreation must not carry it — its own drop runs first, and a carried drop of the
        // old name would then fail.
        let a = model(&["a", "b"], vec![plain("c_m_fkey")]);
        let b = model(&["a"], vec![deferrable("c_m_fk2")]);
        assert!(carried(&a, &b).is_empty(), "{:?}", diff(&a, &b));
        let changes = diff(&a, &b);
        assert!(changes.iter().any(|ch| matches!(ch, Change::DropConstraint { constraint, .. } if constraint.name == "c_m_fkey")));
        assert!(changes.iter().any(|ch| matches!(ch, Change::AddConstraint { constraint, .. } if constraint.name == "c_m_fk2")));

        // Renamed only (full definition identical): carried under its old name, and the diff's
        // rename follows the re-add.
        let b = model(&["a"], vec![plain("c_m_fk2")]);
        assert_eq!(carried(&a, &b), vec![EnumConstraintUse { table: c.clone(), constraint: plain("c_m_fkey") }]);
        assert!(diff(&a, &b).iter().any(|ch| matches!(ch, Change::RenameConstraint { from, .. } if from == "c_m_fkey")));

        // Same name, deferrability only: carried, and the diff's alter follows.
        let b = model(&["a"], vec![deferrable("c_m_fkey")]);
        assert_eq!(carried(&a, &b), vec![EnumConstraintUse { table: c.clone(), constraint: plain("c_m_fkey") }]);
        assert!(diff(&a, &b).iter().any(|ch| matches!(ch, Change::AlterConstraint { .. })));

        // A dropped key whose definition duplicates a surviving twin's is not carried via the
        // twin; the twin itself is.
        let a = model(&["a", "b"], vec![plain("c_m_fkey"), plain("c_m_fkey_twin")]);
        let b = model(&["a"], vec![plain("c_m_fkey_twin")]);
        assert_eq!(names(&carried(&a, &b)), ["c_m_fkey_twin".to_owned()]);
    }

    #[test]
    fn a_foreign_key_promoted_to_replace_is_not_carried_by_the_recreation() {
        // The diff promotes a keep/alter to its own drop+add when the key uses a retyped column
        // or a replaced referenced unique; carrying such a key would drop it twice.
        let o = QualName::new("public", "o");
        let c = QualName::new("public", "c");
        let constraint = |name: &str, kind: ConstraintKind, definition: &str, columns: &[&str]| Constraint {
            name: name.into(),
            kind,
            definition: definition.into(),
            columns: columns.iter().map(|s| s.to_string()).collect(),
            references: None,
            deferrable: false,
            deferred: false,
            validated: true,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let carried = |a: &Model, b: &Model| {
            diff(a, b)
                .into_iter()
                .find_map(|change| match change {
                    Change::RecreateEnum { constraints, .. } => Some(constraints),
                    _ => None,
                })
                .expect("a recreation")
        };
        let own_drop_add = |a: &Model, b: &Model, name: &str| {
            let changes = diff(a, b);
            changes.iter().any(|ch| matches!(ch, Change::DropConstraint { constraint, .. } if constraint.name == name))
                && changes.iter().any(|ch| matches!(ch, Change::AddConstraint { constraint, .. } if constraint.name == name))
        };

        // Composite key over (mood, x), x retyped int -> bigint on both sides: the key's
        // definition does not change (a raw keep), but the diff replaces it.
        let model = |labels: &[&str], x_type: &str| {
            let mut m = enums(labels);
            let unique = constraint("o_m_x_key", ConstraintKind::Unique, "UNIQUE (m, x)", &["m", "x"]);
            let mut referenced = table_with(&o, vec![enum_column("m", "public.mood", None), col("x", x_type)]);
            referenced.constraints = vec![unique];
            m.tables.insert(o.clone(), referenced);
            let mut fk = constraint("c_m_x_fkey", ConstraintKind::ForeignKey, "FOREIGN KEY (m, x) REFERENCES public.o(m, x)", &["m", "x"]);
            fk.references = Some(pgmig_model::References {
                table: o.clone(),
                columns: vec!["m".into(), "x".into()],
                constraint: Some("o_m_x_key".into()),
            });
            let mut referencing = table_with(&c, vec![enum_column("m", "public.mood", None), col("x", x_type)]);
            referencing.constraints = vec![fk];
            m.tables.insert(c.clone(), referencing);
            m
        };
        let a = model(&["a", "b"], "integer");
        let b = model(&["a"], "bigint");
        assert!(carried(&a, &b).is_empty(), "{:?}", diff(&a, &b));
        assert!(own_drop_add(&a, &b, "c_m_x_fkey"));

        // The referenced unique is replaced (its definition changes): a key using it is promoted
        // the same way, though nothing it uses is retyped.
        let model = |labels: &[&str], unique_definition: &str| {
            let mut m = enums(labels);
            let mut referenced = table_with(&o, vec![enum_column("m", "public.mood", None)]);
            referenced.constraints = vec![constraint("o_m_key", ConstraintKind::Unique, unique_definition, &["m"])];
            m.tables.insert(o.clone(), referenced);
            let mut fk = constraint("c_m_fkey", ConstraintKind::ForeignKey, "FOREIGN KEY (m) REFERENCES public.o(m)", &["m"]);
            fk.references =
                Some(pgmig_model::References { table: o.clone(), columns: vec!["m".into()], constraint: Some("o_m_key".into()) });
            let mut referencing = table_with(&c, vec![enum_column("m", "public.mood", None)]);
            referencing.constraints = vec![fk];
            m.tables.insert(c.clone(), referencing);
            m
        };
        let a = model(&["a", "b"], "UNIQUE (m)");
        let b = model(&["a"], "UNIQUE (m) NULLS NOT DISTINCT");
        assert!(carried(&a, &b).is_empty(), "{:?}", diff(&a, &b));
        assert!(own_drop_add(&a, &b, "c_m_fkey"));
    }

    #[test]
    fn enum_comments_are_diffed() {
        let mut b = enums(&["a"]);
        b.enums.get_mut(&mood()).expect("mood").comment = Some("c".into());
        assert_eq!(diff(&enums(&["a"]), &b), vec![set(CommentTarget::Type(mood()), Some("c"))]);
        let created = diff(&Model::empty_database(), &b);
        assert_eq!(created[1], set(CommentTarget::Type(mood()), Some("c")));
        assert!(!diff(&b, &Model::empty_database()).iter().any(|c| matches!(c, Change::SetComment { .. })));
    }

    fn opts(start: i64, max: i64) -> pgmig_model::SequenceOptions {
        pgmig_model::SequenceOptions { start, increment: 1, min: 1, max, cache: 1, cycle: false }
    }

    fn seq(name: &str, owned_by: Option<&str>) -> Sequence {
        Sequence {
            name: QualName::new("public", name),
            data_type: "integer".into(),
            options: opts(1, 2147483647),
            owned_by: owned_by.map(|c| OwnedBy { table: QualName::new("public", "t"), column: c.into() }),
            comment: None,
        }
    }

    fn with_sequences(columns: Vec<Column>, sequences: Vec<Sequence>) -> Model {
        let mut m = model(columns);
        m.sequences = sequences.into_iter().map(|s| (s.name.clone(), s)).collect();
        m
    }

    #[test]
    fn sequences_are_created_with_their_owner_altered_and_dropped() {
        let a = with_sequences(vec![col("id", "integer")], vec![seq("changed", None), seq("gone", None), seq("moved", Some("id"))]);
        let mut changed = seq("changed", None);
        changed.data_type = "bigint".into();
        changed.options.max = i64::MAX;
        let b = with_sequences(vec![col("id", "integer")], vec![changed.clone(), seq("moved", None), seq("new", Some("id"))]);
        let owner = Some(OwnedBy { table: QualName::new("public", "t"), column: "id".into() });
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::AlterSequence { from: seq("changed", None), to: changed },
                Change::SetSequenceOwner { name: QualName::new("public", "moved"), owned_by: None, old: owner.clone() },
                Change::CreateSequence(seq("new", Some("id"))),
                Change::SetSequenceOwner { name: QualName::new("public", "new"), owned_by: owner, old: None },
                Change::DropSequence(seq("gone", None)),
            ]
        );
        assert!(diff(&b, &b).is_empty());
    }

    #[test]
    fn a_sequence_goes_with_the_column_or_table_that_owns_it() {
        let a = with_sequences(vec![col("id", "integer"), col("x", "integer")], vec![seq("id_seq", Some("id")), seq("x_seq", Some("x"))]);
        // Column x is dropped (and its sequence with it); the table keeps id but not its sequence.
        let b = model(vec![col("id", "integer")]);
        let changes = diff(&a, &b);
        assert!(changes.contains(&Change::DropSequence(seq("id_seq", Some("id")))), "{changes:?}");
        assert!(!changes.contains(&Change::DropSequence(seq("x_seq", Some("x")))), "{changes:?}");
        let mut none = Model::empty_database();
        none.tables.clear();
        let dropped = diff(&a, &none);
        assert!(!dropped.iter().any(|c| matches!(c, Change::DropSequence(_))), "{dropped:?}");
    }

    #[test]
    fn column_and_table_drops_carry_the_sequences_postgres_drops_with_them() {
        use pgmig_model::Generated::Always;
        let t = QualName::new("public", "t");
        let named = |name: &str| Some(Identity { sequence: Some(QualName::new("public", name)), ..identity(Always, 1).expect("identity") });
        let gen_col = Column { identity: named("t_gen_seq1"), not_null: true, ..col("gen", "integer") };
        let a = with_sequences(
            vec![col("id", "integer"), col("x", "integer"), col("kept", "integer"), gen_col],
            vec![seq("x_seq", Some("x")), seq("kept_seq", Some("x"))],
        );
        // `kept_seq` survives (without an owner), so it is not dropped with x.
        let b = with_sequences(vec![col("id", "integer")], vec![seq("kept_seq", None)]);
        let changes = diff(&a, &b);
        let drop = |c: &str, owned: &[&str]| Change::DropColumn {
            table: t.clone(),
            column: c.into(),
            type_ref: None,
            sequences: vec![],
            owned_sequences: owned.iter().map(|n| QualName::new("public", *n)).collect(),
            functions: vec![],
            partitions: vec![],
            not_null_names: vec![],
        };
        assert!(changes.contains(&drop("x", &["x_seq"])), "{changes:?}");
        assert!(changes.contains(&drop("kept", &[])), "{changes:?}");
        assert!(changes.contains(&drop("gen", &["t_gen_seq1"])), "{changes:?}");

        let mut none = Model::empty_database();
        none.tables.clear();
        let dropped = diff(&a, &none);
        let Some(Change::DropTable { owned_sequences, .. }) = dropped.iter().find(|c| matches!(c, Change::DropTable { .. })) else {
            panic!("no DropTable in {dropped:?}")
        };
        let mut names: Vec<&str> = owned_sequences.iter().map(|n| n.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["kept_seq", "t_gen_seq1", "x_seq"]);
    }

    #[test]
    fn identity_sequence_names_never_make_a_difference() {
        use pgmig_model::Generated::Always;
        let with = |name: Option<&str>| {
            let identity = Identity { sequence: name.map(|n| QualName::new("public", n)), ..identity(Always, 1).expect("identity") };
            model(vec![Column { identity: Some(identity), not_null: true, ..col("id", "integer") }])
        };
        assert!(diff(&with(Some("t_id_seq")), &with(Some("t_id_seq1"))).is_empty());
        assert!(diff(&with(None), &with(Some("t_id_seq1"))).is_empty());
    }

    fn identity(generated: pgmig_model::Generated, start: i64) -> Option<Identity> {
        Some(Identity { generated, options: opts(start, 2147483647), sequence: None })
    }

    #[test]
    fn identity_columns_are_added_altered_and_dropped() {
        use pgmig_model::Generated::{Always, ByDefault};
        let t = QualName::new("public", "t");
        let with = |name: &str, type_name: &str, id: Option<Identity>| Column { identity: id, not_null: true, ..col(name, type_name) };
        let a = model(vec![
            with("add", "integer", None),
            with("drop", "integer", identity(Always, 1)),
            with("flip", "integer", identity(Always, 1)),
            with("same", "integer", identity(Always, 1)),
            with("retyped", "integer", identity(Always, 1)),
        ]);
        let b = model(vec![
            with("add", "integer", identity(ByDefault, 1)),
            with("drop", "integer", None),
            with("flip", "integer", identity(ByDefault, 5)),
            with("same", "integer", identity(Always, 1)),
            with("retyped", "bigint", identity(Always, 1)),
        ]);
        let changes = diff(&a, &b);
        assert!(changes.contains(&Change::AddIdentity {
            table: t.clone(),
            column: "add".into(),
            type_name: "integer".into(),
            identity: identity(ByDefault, 1).expect("identity"),
            continues: None,
        }));
        assert!(changes.contains(&Change::DropIdentity {
            table: t.clone(),
            column: "drop".into(),
            sequence: QualName::new("public", "t_drop_seq"),
            continued_by: None,
        }));
        assert!(changes.contains(&Change::AlterIdentity {
            table: t.clone(),
            column: "flip".into(),
            type_name: "integer".into(),
            from: identity(Always, 1).expect("identity"),
            to: identity(ByDefault, 5).expect("identity"),
            type_changed: false,
        }));
        assert!(changes.iter().any(|c| matches!(c, Change::AlterIdentity { column, type_changed: true, .. } if column == "retyped")));
        assert!(!changes.iter().any(|c| matches!(c, Change::AlterIdentity { column, .. } if column == "same")));
    }

    #[test]
    fn defaults_carry_the_sequences_they_use() {
        let t = QualName::new("public", "t");
        let s = QualName::new("public", "s");
        let serial = Column { default: Some("nextval('s'::regclass)".into()), default_sequences: vec![s.clone()], ..col("id", "integer") };
        assert_eq!(
            diff(&model(vec![serial.clone()]), &model(vec![col("id", "integer")])),
            vec![Change::DropDefault {
                table: t.clone(),
                column: "id".into(),
                sequences: vec![s.clone()],
                functions: vec![],
                ancestors: vec![]
            }]
        );
        assert_eq!(
            diff(&model(vec![col("id", "integer")]), &model(vec![serial])),
            vec![Change::SetDefault {
                table: t,
                column: "id".into(),
                default: "nextval('s'::regclass)".into(),
                sequences: vec![s],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            }]
        );
    }

    fn check(name: &str, definition: &str) -> Constraint {
        Constraint {
            name: name.into(),
            kind: ConstraintKind::Check,
            definition: definition.into(),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: vec!["id".into()],
            references: None,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        }
    }

    fn fk(name: &str, to: &str, uses: &str, suffix: &str) -> Constraint {
        Constraint {
            kind: ConstraintKind::ForeignKey,
            definition: format!("FOREIGN KEY (id) REFERENCES {to}(id){suffix}"),
            deferrable: suffix.contains("DEFERRABLE"),
            deferred: suffix.contains("INITIALLY DEFERRED"),
            references: Some(pgmig_model::References {
                table: QualName::new("public", to),
                columns: vec!["id".into()],
                constraint: Some(uses.into()),
            }),
            ..check(name, "")
        }
    }

    fn unique(name: &str, definition: &str) -> Constraint {
        Constraint { kind: ConstraintKind::Unique, ..check(name, definition) }
    }

    /// Tables with an `id` column and the given constraints.
    fn tables(tables: &[(&str, Vec<Constraint>)]) -> Model {
        let mut m = Model::empty_database();
        for (name, constraints) in tables {
            let name = QualName::new("public", *name);
            m.tables.insert(
                name.clone(),
                Table {
                    name,
                    columns: vec![col("id", "integer")],
                    comment: None,
                    constraints: constraints.clone(),
                    indexes: vec![],
                    partition_key: None,
                    partition_of: None,
                    inherited: Default::default(),

                    reloptions: Vec::new(),
                    replica_identity: Default::default(),
                    unlogged: false,
                    kept_not_null: Default::default(),
                    children: Default::default(),
                },
            );
        }
        m
    }

    fn t(name: &str) -> QualName {
        QualName::new("public", name)
    }

    #[test]
    fn one_constraint_swapped_for_an_identical_one_is_a_rename() {
        let a = tables(&[("t", vec![check("old", "CHECK ((id > 0))")])]);
        let mut renamed = check("new", "CHECK ((id > 0))");
        renamed.comment = Some("c".into());
        let b = tables(&[("t", vec![renamed.clone()])]);
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::RenameConstraint { table: t("t"), from: "old".into(), to: renamed },
                set(CommentTarget::Constraint { table: t("t"), name: "new".into() }, Some("c")),
            ]
        );
        // A different definition, or more than one name changing, is a drop and an add.
        let other = tables(&[("t", vec![check("new", "CHECK ((id > 1))")])]);
        assert_eq!(
            diff(&a, &other),
            vec![
                Change::DropConstraint { table: t("t"), constraint: check("old", "CHECK ((id > 0))"), ancestors: vec![] },
                Change::AddConstraint { table: t("t"), constraint: check("new", "CHECK ((id > 1))") },
            ]
        );
        let two = tables(&[("t", vec![check("x", "CHECK ((id > 0))"), check("y", "CHECK ((id < 9))")])]);
        let two_renamed = tables(&[("t", vec![check("x2", "CHECK ((id > 0))"), check("y2", "CHECK ((id < 9))")])]);
        let changes = diff(&two, &two_renamed);
        assert_eq!(changes.iter().filter(|c| matches!(c, Change::DropConstraint { .. })).count(), 2, "{changes:?}");
        assert_eq!(changes.iter().filter(|c| matches!(c, Change::AddConstraint { .. })).count(), 2, "{changes:?}");
    }

    #[test]
    fn a_changed_definition_is_dropped_and_added_with_its_comment() {
        let mut old = check("c", "CHECK ((id > 0))");
        old.comment = Some("same".into());
        let mut new = check("c", "CHECK ((id > 1))");
        new.comment = Some("same".into());
        assert_eq!(
            diff(&tables(&[("t", vec![old.clone()])]), &tables(&[("t", vec![new.clone()])])),
            vec![
                Change::DropConstraint { table: t("t"), constraint: old, ancestors: vec![] },
                Change::AddConstraint { table: t("t"), constraint: new },
                set(CommentTarget::Constraint { table: t("t"), name: "c".into() }, Some("same")),
            ]
        );
    }

    #[test]
    fn only_deferrability_changing_alters_a_foreign_key_in_place() {
        let p = ("p", vec![unique("p_id_key", "UNIQUE (id)")]);
        let a = tables(&[p.clone(), ("t", vec![fk("f", "p", "p_id_key", ""), fk("g", "p", "p_id_key", " DEFERRABLE")])]);
        let to_f = fk("f", "p", "p_id_key", " DEFERRABLE INITIALLY DEFERRED");
        let to_g = fk("g", "p", "p_id_key", " ON DELETE CASCADE DEFERRABLE");
        let b = tables(&[p, ("t", vec![to_f.clone(), to_g.clone()])]);
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::AlterConstraint { table: t("t"), to: to_f },
                Change::DropConstraint { table: t("t"), constraint: fk("g", "p", "p_id_key", " DEFERRABLE"), ancestors: vec![] },
                Change::AddConstraint { table: t("t"), constraint: to_g },
            ]
        );
    }

    #[test]
    fn a_foreign_key_over_a_retyped_column_is_dropped_and_added_again() {
        let f = fk("f", "p", "p_pkey", "");
        let pk = Constraint { kind: ConstraintKind::PrimaryKey, ..check("p_pkey", "PRIMARY KEY (id)") };
        let a = tables(&[("p", vec![pk.clone()]), ("t", vec![f.clone()])]);
        let retype = |m: &mut Model, table: &str| m.tables.get_mut(&t(table)).expect("table").columns[0].type_name = "text".into();
        let alter = |table: &str| Change::AlterColumnType {
            table: t(table),
            column: "id".into(),
            type_name: "text".into(),
            type_ref: None,
            old_type_ref: None,
            using: None,

            collation: None,
            partitions: vec![],
            no_cast_from: None,
        };
        let fk_changes = [
            Change::DropConstraint { table: t("t"), constraint: f.clone(), ancestors: vec![] },
            Change::AddConstraint { table: t("t"), constraint: f },
        ];
        // The referenced column, the referencing column, and both: the key is replaced each time,
        // the primary key stays.
        for tables_retyped in [vec!["p"], vec!["t"], vec!["p", "t"]] {
            let mut b = a.clone();
            for table in &tables_retyped {
                retype(&mut b, table);
            }
            let mut expected: Vec<Change> = tables_retyped.iter().map(|table| alter(table)).collect();
            expected.extend(fk_changes.clone());
            assert_eq!(diff(&a, &b), expected, "{tables_retyped:?}");
        }
    }

    #[test]
    fn a_foreign_key_using_a_replaced_constraint_is_added_again() {
        let f = fk("f", "p", "p_id_key", "");
        let a = tables(&[("p", vec![unique("p_id_key", "UNIQUE (id)")]), ("t", vec![f.clone()])]);
        let b = tables(&[("p", vec![unique("p_id_key", "UNIQUE NULLS NOT DISTINCT (id)")]), ("t", vec![f.clone()])]);
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::DropConstraint { table: t("p"), constraint: unique("p_id_key", "UNIQUE (id)"), ancestors: vec![] },
                Change::AddConstraint { table: t("p"), constraint: unique("p_id_key", "UNIQUE NULLS NOT DISTINCT (id)") },
                Change::DropConstraint { table: t("t"), constraint: f.clone(), ancestors: vec![] },
                Change::AddConstraint { table: t("t"), constraint: f },
            ]
        );
    }

    #[test]
    fn a_new_table_creates_its_keys_and_checks_and_adds_foreign_keys_after() {
        let pk = Constraint { kind: ConstraintKind::PrimaryKey, ..check("t_pkey", "PRIMARY KEY (id)") };
        let unvalidated = Constraint { validated: false, ..check("later", "CHECK ((id > 0)) NOT VALID") };
        let mut f = fk("t_id_fkey", "t", "t_pkey", "");
        f.comment = Some("self".into());
        let b = tables(&[("t", vec![pk.clone(), unvalidated.clone(), f.clone()])]);
        let changes = diff(&Model::empty_database(), &b);
        let Some(Change::CreateTable(created)) = changes.first() else { panic!("{changes:?}") };
        assert_eq!(created.constraints, vec![pk]);
        assert_eq!(
            changes[1..],
            [
                Change::AddConstraint { table: t("t"), constraint: unvalidated },
                Change::AddConstraint { table: t("t"), constraint: f },
                set(CommentTarget::Constraint { table: t("t"), name: "t_id_fkey".into() }, Some("self")),
            ]
        );
    }

    #[test]
    fn dropped_tables_drop_their_constraints_except_foreign_keys_in_a_cycle() {
        let pk = |table: &str| Constraint { kind: ConstraintKind::PrimaryKey, ..check(&format!("{table}_pkey"), "PRIMARY KEY (id)") };
        let a = tables(&[
            ("parent", vec![pk("parent")]),
            ("child", vec![fk("child_fkey", "parent", "parent_pkey", "")]),
            ("m1", vec![pk("m1"), fk("m1_fkey", "m2", "m2_pkey", "")]),
            ("m2", vec![pk("m2"), fk("m2_fkey", "m1", "m1_pkey", "")]),
            ("tree", vec![pk("tree"), fk("tree_fkey", "tree", "tree_pkey", "")]),
        ]);
        let changes = diff(&a, &Model::empty_database());
        let explicit: Vec<&str> = changes
            .iter()
            .filter_map(|c| match c {
                Change::DropConstraint { constraint, .. } => Some(constraint.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(explicit, ["m1_fkey", "m2_fkey"]);
        let with_table = |name: &str| {
            changes.iter().find_map(|c| match c {
                Change::DropTable { table, .. } if table.name.name == name => {
                    Some(table.constraints.iter().map(|c| c.name.clone()).collect::<Vec<_>>())
                }
                _ => None,
            })
        };
        assert_eq!(with_table("child"), Some(vec!["child_fkey".to_owned()]));
        assert_eq!(with_table("m1"), Some(vec!["m1_pkey".to_owned()]));
        assert_eq!(with_table("tree"), Some(vec!["tree_pkey".to_owned(), "tree_fkey".to_owned()]));
    }

    #[test]
    fn constraint_comments_are_diffed_and_unchanged_constraints_are_left_alone() {
        let with = |comment: Option<&str>| {
            let mut c = check("c", "CHECK ((id > 0))");
            c.comment = comment.map(Into::into);
            tables(&[("t", vec![c])])
        };
        assert!(diff(&with(None), &with(None)).is_empty());
        assert_eq!(diff(&with(Some("a")), &with(None)), vec![set(CommentTarget::Constraint { table: t("t"), name: "c".into() }, None)]);
        assert_eq!(
            diff(&with(None), &with(Some("b"))),
            vec![set(CommentTarget::Constraint { table: t("t"), name: "c".into() }, Some("b"))]
        );
    }

    /// An index on `public.t` with the key `(n)` as printed.
    fn idx(name: &str, key: &str) -> Index {
        Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON public.t USING btree {key}"),
            unique: false,
            columns: vec!["n".into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        }
    }

    fn with_indexes(indexes: Vec<Index>) -> Model {
        let mut m = model(vec![col("n", "integer")]);
        m.tables.get_mut(&t("t")).expect("t").indexes = indexes;
        m
    }

    #[test]
    fn indexes_are_created_replaced_and_dropped_by_name() {
        let commented = |i: Index, c: &str| Index { comment: Some(c.into()), ..i };
        let a =
            with_indexes(vec![idx("same", "(n)"), commented(idx("changed", "(n)"), "kept"), idx("gone", "(n)"), idx("old_name", "(n)")]);
        let b = with_indexes(vec![
            commented(idx("same", "(n)"), "new"),
            commented(idx("changed", "(n DESC)"), "kept"),
            idx("added", "(n)"),
            idx("new_name", "(n)"),
        ]);
        let target = |name: &str| CommentTarget::Index { table: t("t"), name: name.into() };
        assert_eq!(
            diff(&a, &b),
            vec![
                set(target("same"), Some("new")),
                Change::DropIndex { table: t("t"), index: commented(idx("changed", "(n)"), "kept") },
                Change::CreateIndex {
                    table: t("t"),
                    index: commented(idx("changed", "(n DESC)"), "kept"),
                    partitions: Vec::new(),
                    ancestors: Vec::new()
                },
                set(target("changed"), Some("kept")),
                Change::CreateIndex { table: t("t"), index: idx("added", "(n)"), partitions: Vec::new(), ancestors: Vec::new() },
                // A rename is a drop and a create: the catalog cannot tell them apart.
                Change::CreateIndex { table: t("t"), index: idx("new_name", "(n)"), partitions: Vec::new(), ancestors: Vec::new() },
                Change::DropIndex { table: t("t"), index: idx("gone", "(n)") },
                Change::DropIndex { table: t("t"), index: idx("old_name", "(n)") },
            ]
        );
        assert!(diff(&b, &b).is_empty());
    }

    #[test]
    fn a_new_tables_indexes_follow_it_and_a_dropped_tables_go_with_it() {
        let b = with_indexes(vec![Index { comment: Some("c".into()), ..idx("i", "(n)") }]);
        let mut empty = Model::empty_database();
        empty.tables.clear();
        let created = diff(&empty, &b);
        let Some(Change::CreateTable(table)) = created.first() else { panic!("{created:?}") };
        assert!(table.indexes.is_empty());
        assert_eq!(
            created[1..],
            [
                Change::CreateIndex {
                    table: t("t"),
                    index: Index { comment: Some("c".into()), ..idx("i", "(n)") },
                    partitions: Vec::new(),
                    ancestors: Vec::new()
                },
                set(CommentTarget::Index { table: t("t"), name: "i".into() }, Some("c")),
            ]
        );
        let dropped = diff(&b, &empty);
        assert!(matches!(&dropped[..], [Change::DropTable { table, .. }] if table.indexes.len() == 1), "{dropped:?}");
    }

    #[test]
    fn a_foreign_key_using_a_replaced_unique_index_is_added_again() {
        let f = fk("f", "p", "p_id_idx", "");
        let unique_index = |key: &str| Index {
            name: "p_id_idx".into(),
            definition: format!("CREATE UNIQUE INDEX p_id_idx ON public.p USING btree {key}"),
            unique: true,
            columns: vec!["id".into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let with = |key: &str| {
            let mut m = tables(&[("p", vec![]), ("t", vec![f.clone()])]);
            m.tables.get_mut(&t("p")).expect("p").indexes = vec![unique_index(key)];
            m
        };
        assert_eq!(
            diff(&with("(id)"), &with("(id) NULLS NOT DISTINCT")),
            vec![
                Change::DropIndex { table: t("p"), index: unique_index("(id)") },
                Change::CreateIndex {
                    table: t("p"),
                    index: unique_index("(id) NULLS NOT DISTINCT"),
                    partitions: Vec::new(),
                    ancestors: Vec::new()
                },
                Change::DropConstraint { table: t("t"), constraint: f.clone(), ancestors: vec![] },
                Change::AddConstraint { table: t("t"), constraint: f },
            ]
        );
    }

    /// One change of every variant; [`variant`] fails to compile when a variant is added.
    fn every_change() -> Vec<Change> {
        use pgmig_model::{Generated, SequenceOptions};
        let t = QualName::new("public", "t");
        let s = QualName::new("public", "s");
        let e = QualName::new("public", "e");
        let ints = SequenceOptions::defaults("integer", 1).expect("integer");
        let identity = Identity { generated: Generated::Always, options: ints, sequence: Some(QualName::new("public", "t_id_seq")) };
        let constraint = Constraint {
            name: "t_pkey".into(),
            kind: ConstraintKind::PrimaryKey,
            definition: "PRIMARY KEY (id)".into(),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: vec!["id".into()],
            references: None,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let table = Table {
            name: t.clone(),
            columns: vec![col("id", "integer")],
            comment: Some("t".into()),
            constraints: vec![constraint.clone()],
            indexes: vec![idx("t_n_idx", "(n)")],
            partition_key: None,
            partition_of: None,
            inherited: Default::default(),

            reloptions: Vec::new(),
            replica_identity: Default::default(),
            unlogged: false,
            kept_not_null: Default::default(),
            children: Default::default(),
        };
        let owned = OwnedBy { table: t.clone(), column: "id".into() };
        let sequence =
            Sequence { name: s.clone(), data_type: "bigint".into(), options: ints, owned_by: Some(owned.clone()), comment: None };
        let enum_ = Enum { name: e.clone(), labels: vec!["a".into()], comment: None };
        let id = || "id".to_owned();
        vec![
            Change::CreateSchema("app".into()),
            Change::DropSchema("old".into()),
            Change::CreateTable(table.clone()),
            Change::DropTable { table, owned_sequences: vec![s.clone()], ancestors: vec![] },
            Change::AddColumn { table: t.clone(), column: col("n", "text") },
            Change::DropColumn {
                table: t.clone(),
                column: id(),
                type_ref: Some(e.clone()),
                sequences: vec![s.clone()],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
            Change::AlterColumnType {
                table: t.clone(),
                column: id(),
                type_name: "bigint".into(),
                type_ref: None,
                old_type_ref: Some(e.clone()),
                using: Some("id::bigint".into()),

                collation: None,
                partitions: vec![],
                no_cast_from: None,
            },
            Change::SetNotNull { table: t.clone(), column: id(), ancestors: vec![] },
            Change::DropNotNull { table: t.clone(), column: id(), ancestors: vec![] },
            Change::SetDefault {
                table: t.clone(),
                column: id(),
                default: "0".into(),
                sequences: vec![],
                old_sequences: vec![s.clone()],
                ancestors: vec![],
                functions: Vec::new(),
            },
            Change::DropDefault { table: t.clone(), column: id(), sequences: vec![s.clone()], functions: vec![], ancestors: vec![] },
            Change::AddIdentity {
                table: t.clone(),
                column: id(),
                type_name: "integer".into(),
                identity: identity.clone(),
                continues: None,
            },
            Change::AlterIdentity {
                table: t.clone(),
                column: id(),
                type_name: "bigint".into(),
                from: identity.clone(),
                to: Identity { generated: Generated::ByDefault, ..identity },
                type_changed: true,
            },
            Change::DropIdentity { table: t.clone(), column: id(), sequence: s.clone(), continued_by: None },
            Change::CreateSequence(sequence.clone()),
            Change::DropSequence(sequence.clone()),
            Change::AlterSequence { from: sequence.clone(), to: Sequence { data_type: "integer".into(), ..sequence } },
            Change::SetSequenceOwner { name: s.clone(), owned_by: None, old: Some(owned) },
            Change::CreateEnum(enum_.clone()),
            Change::DropEnum(enum_),
            Change::AddEnumValue { name: e.clone(), value: "b".into(), position: EnumPosition::After("a".into()) },
            Change::AddEnumValue { name: e.clone(), value: "0".into(), position: EnumPosition::Before("a".into()) },
            Change::AddEnumValue { name: e.clone(), value: "z".into(), position: EnumPosition::End },
            Change::RenameEnumValue { name: e.clone(), from: "a".into(), to: "b".into() },
            Change::UnsupportedEnumChange {
                name: e.clone(),
                from: vec!["a".into(), "b".into()],
                to: vec!["b".into(), "a".into()],
                detail: "domain public.d is over it".into(),
            },
            Change::RecreateEnum {
                name: e.clone(),
                from: vec!["a".into(), "b".into()],
                to: vec!["b".into()],
                columns: vec![EnumColumnUse {
                    table: t.clone(),
                    column: "id".into(),
                    array: false,
                    default: Some("'a'::public.e".into()),
                    preserve_default: true,
                }],
                constraints: vec![EnumConstraintUse { table: t.clone(), constraint: constraint.clone() }],
                indexes: vec![EnumIndexUse { table: t.clone(), index: idx("t_n_idx", "(n)") }],
                comment: Some("c".into()),
            },
            Change::AddConstraint { table: t.clone(), constraint: constraint.clone() },
            Change::DropConstraint { table: t.clone(), constraint: constraint.clone(), ancestors: vec![] },
            Change::RenameConstraint { table: t.clone(), from: "old".into(), to: constraint.clone() },
            Change::RenameNotNull { table: t.clone(), column: id(), from: "old".into(), to: "new".into() },
            Change::AlterConstraint { table: t.clone(), to: constraint },
            Change::CreateIndex { table: t.clone(), index: idx("t_n_idx", "(n)"), partitions: Vec::new(), ancestors: Vec::new() },
            Change::DropIndex { table: t.clone(), index: idx("t_n_idx", "(n)") },
            Change::SetComment { target: CommentTarget::Schema("app".into()), comment: Some("x".into()) },
            Change::SetComment { target: CommentTarget::Table(t.clone()), comment: None },
            Change::SetComment { target: CommentTarget::Column { table: t.clone(), column: id() }, comment: Some("c".into()) },
            Change::SetComment { target: CommentTarget::Type(e), comment: None },
            Change::SetComment { target: CommentTarget::Sequence(s), comment: None },
            Change::SetComment { target: CommentTarget::Constraint { table: t.clone(), name: "t_pkey".into() }, comment: None },
            Change::SetComment { target: CommentTarget::Index { table: t, name: "t_n_idx".into() }, comment: Some("i".into()) },
        ]
        .into_iter()
        .chain(domain_and_composite_changes())
        .collect()
    }

    /// A sample of every domain and composite type change.
    fn domain_and_composite_changes() -> Vec<Change> {
        let d = QualName::new("public", "d");
        let p = QualName::new("public", "p");
        let (view, matview) = sample_views();
        let vname = view.name.clone();
        let (function, procedure) = sample_routines();
        let fid = function.id();
        let check = domain_check("d_check", "CHECK ((VALUE > 0)) NOT VALID", false);
        let domain = posint();
        let comp = pair();
        vec![
            Change::CreateDomain(domain.clone()),
            Change::DropDomain(domain),
            Change::SetDomainDefault { name: d.clone(), default: "1".into(), functions: vec![] },
            Change::DropDomainDefault { name: d.clone(), functions: vec![] },
            Change::SetDomainNotNull { name: d.clone() },
            Change::DropDomainNotNull { name: d.clone() },
            Change::AddDomainConstraint { domain: d.clone(), constraint: check.clone() },
            Change::DropDomainConstraint { domain: d.clone(), constraint: check },
            Change::ValidateDomainConstraint { domain: d.clone(), name: "d_check".into() },
            Change::UnsupportedDomainChange {
                name: d.clone(),
                from: "integer".into(),
                to: "bigint".into(),
                used_by: vec!["column public.t.id".into()],
            },
            Change::CreateCompositeType(comp.clone()),
            Change::DropCompositeType(comp.clone()),
            Change::AddAttribute { composite: p.clone(), attribute: comp.attributes[0].clone() },
            Change::DropAttribute { composite: p.clone(), attribute: "a".into(), type_ref: None },
            Change::AlterAttributeType {
                composite: p.clone(),
                attribute: "a".into(),
                type_name: "public.d".into(),
                collation: None,
                type_ref: Some(d.clone()),
                old_type_ref: None,
                holders: Vec::new(),
            },
            Change::UnsupportedTypeChange {
                name: d.clone(),
                from: "enum".into(),
                to: "domain".into(),
                used_by: vec!["column public.t.id".into()],
            },
            Change::UnsupportedCompositeChange {
                name: p.clone(),
                attribute: "a".into(),
                from: "integer".into(),
                to: "bigint".into(),
                used_by: vec!["column public.t.p".into()],
            },
            Change::SetComment { target: CommentTarget::DomainConstraint { domain: d, name: "d_check".into() }, comment: None },
            Change::SetComment { target: CommentTarget::Attribute { composite: p, attribute: "a".into() }, comment: Some("a".into()) },
            Change::DetachPartition {
                table: QualName::new("public", "c"),
                parent: QualName::new("public", "p"),
                columns: vec!["id".into()],
                inherited_indexes: vec!["c_id_idx".into()],
                inherited_constraints: vec!["c_pkey".into()],
                ancestors: vec![],
                referenced: false,
            },
            Change::AttachPartition {
                table: QualName::new("public", "c"),
                partition_of: PartitionOf { parent: QualName::new("public", "p"), bound: "FOR VALUES FROM (1) TO (10)".into() },
                columns: vec!["id".into()],
                ancestors: vec![],
            },
            Change::UnsupportedPartitionChange { name: QualName::new("public", "p"), detail: "the partitioning cannot change".into() },
            Change::RenameTable { from: QualName::new("public", "t"), to: "u".into() },
            Change::RenameColumn { table: QualName::new("public", "t"), from: "a".into(), to: "b".into() },
            Change::RenameEnum { from: QualName::new("public", "e"), to: "f".into() },
            Change::RenameSequence { from: QualName::new("public", "s"), to: "r".into(), follows: None },
            Change::RenameDomain { from: QualName::new("public", "d"), to: "e".into() },
            Change::RenameCompositeType { from: QualName::new("public", "p"), to: "q".into() },
            Change::RenameIndex { table: QualName::new("public", "t"), from: "i".into(), to: "j".into() },
            Change::CreateExtension(Extension { name: "citext".into(), schema: "public".into(), version: "1.8".into() }),
            Change::AlterExtension {
                from: Extension { name: "citext".into(), schema: "public".into(), version: "1.8".into() },
                to: Extension { name: "citext".into(), schema: "ext".into(), version: "1.9".into() },
            },
            Change::DropExtension(Extension { name: "citext".into(), schema: "public".into(), version: "1.8".into() }),
            Change::InsertRows {
                table: QualName::new("public", "t"),
                columns: vec!["id".into(), "v".into()],
                rows: vec![vec![Some("1".into()), None]],
                overriding: true,
                left_with: vec![QualName::new("public", "p")],
            },
            Change::UpdateRow {
                table: QualName::new("public", "t"),
                key: vec![ColumnValue { column: "id".into(), value: Some("1".into()) }],
                set: vec![ColumnValue { column: "v".into(), value: None }],
                references: vec![],
                partitions: vec![],
                through_dropped: vec![],
                moves_out_of: vec![QualName::new("public", "p")],
            },
            Change::DeleteRows {
                table: QualName::new("public", "t"),
                columns: vec!["id".into()],
                keys: vec![vec![Some("1".into())]],
                references: vec![],
                partitions: vec![],
                through_dropped: vec![],
            },
            Change::SetColumnStorage { table: QualName::new("public", "t"), column: "id".into(), storage: StorageMode::External },
            Change::SetColumnCompression {
                table: QualName::new("public", "t"),
                column: "id".into(),
                compression: Some(ColumnCompression::Lz4),
            },
            Change::UnsupportedGeneratedChange {
                table: QualName::new("public", "t"),
                column: "id".into(),
                from: Some(GeneratedColumn { expression: "(a + 1)".into(), kind: pgmig_model::GeneratedKind::Stored }),
                to: Some(GeneratedColumn { expression: "(a + 2)".into(), kind: pgmig_model::GeneratedKind::Stored }),
            },
            Change::SetExpression {
                table: QualName::new("public", "t"),
                column: "c".into(),
                from: GeneratedColumn { expression: "(a + 1)".into(), kind: pgmig_model::GeneratedKind::Stored },
                to: GeneratedColumn { expression: "(b + 1)".into(), kind: pgmig_model::GeneratedKind::Stored },
                old_columns: vec!["a".into()],
                columns: vec!["b".into()],
                old_functions: vec![],
                functions: vec![],
                ancestors: vec![],
            },
            Change::DropExpression {
                table: QualName::new("public", "t"),
                column: "c".into(),
                columns: vec!["a".into()],
                functions: vec![],
            },
            Change::SetTablePersistence { table: QualName::new("public", "t"), unlogged: true },
            Change::AlterTableOptions {
                table: QualName::new("public", "t"),
                set: vec!["fillfactor=70".into()],
                reset: vec!["autovacuum_enabled".into()],
            },
            Change::AlterReplicaIdentity {
                table: QualName::new("public", "t"),
                from: ReplicaIdentity::Default,
                to: ReplicaIdentity::Index("t_id_idx".into()),
            },
            Change::CreateView(view.clone()),
            Change::DropView(view.clone()),
            Change::ReplaceView { from: view.clone(), to: view.clone() },
            Change::AlterViewOptions { view: vname.clone(), set: vec!["security_barrier=true".into()], reset: vec![] },
            Change::CreateMaterializedView(matview.clone()),
            Change::DropMaterializedView(matview),
            Change::SetComment { target: CommentTarget::View(vname.clone()), comment: Some("v".into()) },
            Change::SetComment { target: CommentTarget::MaterializedView(vname.clone()), comment: Some("m".into()) },
            Change::CreateFunction(function.clone()),
            Change::DropFunction(function.clone()),
            Change::ReplaceFunction { from: function.clone(), to: function },
            Change::CreateProcedure(procedure.clone()),
            Change::DropProcedure(procedure.clone()),
            Change::ReplaceProcedure { from: procedure.clone(), to: procedure },
            Change::SetComment { target: CommentTarget::Function(fid), comment: Some("f".into()) },
            Change::SetComment {
                target: CommentTarget::Procedure(RoutineId::new(QualName::new("public", "p"), vec!["integer".into()])),
                comment: None,
            },
        ]
    }

    fn sample_routines() -> (Routine, Routine) {
        let name = QualName::new("public", "f");
        let args = vec![pgmig_model::RoutineArg {
            mode: pgmig_model::ArgMode::In,
            name: Some("a".into()),
            type_name: "integer".into(),
            type_ref: None,
        }];
        let function = Routine {
            name: name.clone(),
            args: args.clone(),
            result: Some("integer".into()),
            result_ref: None,
            language: "sql".into(),
            volatility: pgmig_model::Volatility::Immutable,
            strict: true,
            security_definer: false,
            leakproof: false,
            parallel_safety: pgmig_model::ParallelSafety::Safe,
            cost: "5".into(),
            rows: "0".into(),
            config: vec!["search_path=public".into()],
            body: "SELECT a".into(),
            sql_body: false,
            comment: Some("a function".into()),
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        let procedure = Routine {
            name: QualName::new("public", "p"),
            args,
            result: None,
            result_ref: None,
            language: "sql".into(),
            volatility: pgmig_model::Volatility::Volatile,
            strict: false,
            security_definer: true,
            leakproof: false,
            parallel_safety: pgmig_model::ParallelSafety::Unsafe,
            cost: "100".into(),
            rows: "0".into(),
            config: Vec::new(),
            body: "SELECT 1".into(),
            sql_body: false,
            comment: None,
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        (function, procedure)
    }

    fn sample_views() -> (View, MaterializedView) {
        let vname = QualName::new("public", "v");
        let column = ViewColumn { name: "id".into(), type_name: "integer".into(), type_ref: None };
        let view = View {
            name: vname.clone(),
            definition: " SELECT 1 AS id;".into(),
            columns: vec![column.clone()],
            comment: Some("a view".into()),
            options: ViewOptions { security_barrier: true, ..Default::default() },
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        let matview = MaterializedView {
            name: vname,
            definition: " SELECT 1 AS id;".into(),
            columns: vec![column],
            comment: Some("a matview".into()),
            populated: false,
            reloptions: vec!["fillfactor=70".into()],
            indexes: vec![idx("mv_id_idx", "(id)")],
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        (view, matview)
    }

    /// A number per variant, by an exhaustive match (the recreated enum last, out of declaration
    /// order, so the numbering above does not move).
    fn variant(c: &Change) -> usize {
        match c {
            Change::CreateSchema(_) => 0,
            Change::DropSchema(_) => 1,
            Change::CreateTable(_) => 2,
            Change::DropTable { .. } => 3,
            Change::AddColumn { .. } => 4,
            Change::DropColumn { .. } => 5,
            Change::AlterColumnType { .. } => 6,
            Change::SetNotNull { .. } => 7,
            Change::DropNotNull { .. } => 8,
            Change::SetDefault { .. } => 9,
            Change::DropDefault { .. } => 10,
            Change::AddIdentity { .. } => 11,
            Change::AlterIdentity { .. } => 12,
            Change::DropIdentity { .. } => 13,
            Change::CreateSequence(_) => 14,
            Change::DropSequence(_) => 15,
            Change::AlterSequence { .. } => 16,
            Change::SetSequenceOwner { .. } => 17,
            Change::CreateEnum(_) => 18,
            Change::DropEnum(_) => 19,
            Change::AddEnumValue { .. } => 20,
            Change::RenameEnumValue { .. } => 21,
            Change::UnsupportedEnumChange { .. } => 22,
            Change::AddConstraint { .. } => 23,
            Change::DropConstraint { .. } => 24,
            Change::RenameConstraint { .. } => 25,
            Change::AlterConstraint { .. } => 26,
            Change::CreateIndex { .. } => 27,
            Change::DropIndex { .. } => 28,
            Change::SetComment { .. } => 29,
            Change::CreateDomain(_) => 30,
            Change::DropDomain(_) => 31,
            Change::SetDomainDefault { .. } => 32,
            Change::DropDomainDefault { .. } => 33,
            Change::SetDomainNotNull { .. } => 34,
            Change::DropDomainNotNull { .. } => 35,
            Change::AddDomainConstraint { .. } => 36,
            Change::DropDomainConstraint { .. } => 37,
            Change::ValidateDomainConstraint { .. } => 38,
            Change::UnsupportedDomainChange { .. } => 39,
            Change::CreateCompositeType(_) => 40,
            Change::DropCompositeType(_) => 41,
            Change::AddAttribute { .. } => 42,
            Change::DropAttribute { .. } => 43,
            Change::AlterAttributeType { .. } => 44,
            Change::UnsupportedCompositeChange { .. } => 45,
            Change::DetachPartition { .. } => 46,
            Change::AttachPartition { .. } => 47,
            Change::UnsupportedPartitionChange { .. } => 48,
            Change::RenameTable { .. } => 49,
            Change::RenameColumn { .. } => 50,
            Change::RenameEnum { .. } => 51,
            Change::RenameSequence { .. } => 52,
            Change::RenameDomain { .. } => 53,
            Change::RenameCompositeType { .. } => 54,
            Change::RenameIndex { .. } => 55,
            Change::RecreateEnum { .. } => 56,
            Change::CreateExtension(_) => 57,
            Change::AlterExtension { .. } => 58,
            Change::DropExtension(_) => 59,
            Change::SetColumnStorage { .. } => 60,
            Change::SetColumnCompression { .. } => 61,
            Change::UnsupportedGeneratedChange { .. } => 62,
            Change::SetExpression { .. } => 81,
            Change::DropExpression { .. } => 82,
            Change::UnsupportedTypeChange { .. } => 83,
            Change::SetTablePersistence { .. } => 63,
            Change::AlterTableOptions { .. } => 64,
            Change::AlterReplicaIdentity { .. } => 65,
            Change::CreateView(_) => 66,
            Change::DropView(_) => 67,
            Change::ReplaceView { .. } => 68,
            Change::AlterViewOptions { .. } => 69,
            Change::CreateMaterializedView(_) => 70,
            Change::DropMaterializedView(_) => 71,
            Change::CreateFunction(_) => 72,
            Change::DropFunction(_) => 73,
            Change::ReplaceFunction { .. } => 74,
            Change::CreateProcedure(_) => 75,
            Change::DropProcedure(_) => 76,
            Change::ReplaceProcedure { .. } => 77,
            Change::InsertRows { .. } => 78,
            Change::UpdateRow { .. } => 79,
            Change::DeleteRows { .. } => 80,
            Change::RenameNotNull { .. } => 83,
        }
    }

    #[test]
    fn every_change_round_trips_through_json() {
        let changes = every_change();
        let covered: BTreeSet<usize> = changes.iter().map(variant).collect();
        assert_eq!(covered, (0..84).collect(), "a sample for every variant");
        for c in &changes {
            let json = serde_json::to_string(c).expect("serialize");
            let back: Change = serde_json::from_str(&json).expect(&json);
            assert_eq!(&back, c, "{json}");
            assert_eq!(serde_json::to_string(&back).expect("serialize"), json);
        }
    }

    /// The JSON of a change is part of pgmig's interface: a change here must be deliberate.
    #[test]
    fn change_json_is_pinned() {
        let t = QualName::new("public", "t");
        let json = |c: &Change| serde_json::to_string(c).expect("serialize");
        assert_eq!(json(&Change::CreateSchema("app".into())), r#"{"kind":"create_schema","data":"app"}"#);
        assert_eq!(
            json(&Change::SetNotNull { table: t.clone(), column: "id".into(), ancestors: vec![] }),
            r#"{"kind":"set_not_null","data":{"table":{"schema":"public","name":"t"},"column":"id"}}"#
        );
        assert_eq!(
            json(&Change::AddEnumValue { name: t.clone(), value: "b".into(), position: EnumPosition::End }),
            r#"{"kind":"add_enum_value","data":{"name":{"schema":"public","name":"t"},"value":"b","position":{"kind":"end"}}}"#
        );
        assert_eq!(
            json(&Change::SetComment { target: CommentTarget::Column { table: t, column: "id".into() }, comment: None }),
            r#"{"kind":"set_comment","data":{"target":{"kind":"column","data":{"table":{"schema":"public","name":"t"},"column":"id"}},"comment":null}}"#
        );
    }

    fn domain_check(name: &str, definition: &str, validated: bool) -> DomainConstraint {
        DomainConstraint { name: name.into(), definition: definition.into(), validated, comment: None, functions: Vec::new() }
    }

    /// `public.d`: a positive integer.
    fn posint() -> Domain {
        Domain {
            name: QualName::new("public", "d"),
            base_type: "integer".into(),
            base_ref: None,
            collation: None,
            default: None,
            default_functions: Vec::new(),
            not_null: false,
            constraints: vec![domain_check("d_pos", "CHECK ((VALUE > 0))", true)],
            comment: None,
        }
    }

    fn attr(name: &str, type_name: &str, type_ref: Option<QualName>) -> Attribute {
        Attribute { name: name.into(), type_name: type_name.into(), type_ref, collation: None, comment: None }
    }

    /// `public.p`: a pair of integers.
    fn pair() -> Composite {
        Composite {
            name: QualName::new("public", "p"),
            attributes: vec![attr("a", "integer", None), attr("b", "integer", None)],
            comment: None,
        }
    }

    fn with_domains(domains: Vec<Domain>, composites: Vec<Composite>, columns: Vec<Column>) -> Model {
        let mut m = model(columns);
        m.domains = domains.into_iter().map(|d| (d.name.clone(), d)).collect();
        m.composites = composites.into_iter().map(|c| (c.name.clone(), c)).collect();
        m
    }

    #[test]
    fn a_new_domain_carries_its_validated_checks_and_adds_the_others() {
        let mut d = posint();
        d.comment = Some("pos".into());
        d.constraints
            .push(DomainConstraint { comment: Some("later".into()), ..domain_check("d_small", "CHECK ((VALUE < 9)) NOT VALID", false) });
        let b = with_domains(vec![d.clone()], vec![], vec![]);
        let name = d.name.clone();
        let mut created = d.clone();
        created.constraints.truncate(1);
        assert_eq!(
            diff(&model(vec![]), &b),
            vec![
                Change::CreateDomain(created),
                set(CommentTarget::Type(name.clone()), Some("pos")),
                Change::AddDomainConstraint { domain: name.clone(), constraint: d.constraints[1].clone() },
                set(CommentTarget::DomainConstraint { domain: name, name: "d_small".into() }, Some("later")),
            ]
        );
        assert_eq!(diff(&b, &model(vec![])), vec![Change::DropDomain(d)]);
        assert!(diff(&b, &b).is_empty());
    }

    #[test]
    fn domain_defaults_not_null_and_checks_are_altered_in_place() {
        let a = posint();
        let mut b = posint();
        b.default = Some("1".into());
        b.not_null = true;
        b.constraints = vec![domain_check("d_big", "CHECK ((VALUE > 10)) NOT VALID", false)];
        let name = a.name.clone();
        let (ma, mb) = (with_domains(vec![a.clone()], vec![], vec![]), with_domains(vec![b.clone()], vec![], vec![]));
        assert_eq!(
            diff(&ma, &mb),
            vec![
                Change::SetDomainDefault { name: name.clone(), default: "1".into(), functions: vec![] },
                Change::SetDomainNotNull { name: name.clone() },
                Change::AddDomainConstraint { domain: name.clone(), constraint: b.constraints[0].clone() },
                Change::DropDomainConstraint { domain: name.clone(), constraint: a.constraints[0].clone() },
            ]
        );
        assert_eq!(
            diff(&mb, &ma),
            vec![
                Change::DropDomainDefault { name: name.clone(), functions: vec![] },
                Change::DropDomainNotNull { name: name.clone() },
                Change::AddDomainConstraint { domain: name.clone(), constraint: a.constraints[0].clone() },
                Change::DropDomainConstraint { domain: name, constraint: b.constraints[0].clone() },
            ]
        );
    }

    #[test]
    fn a_not_valid_check_is_validated_and_a_redefined_one_replaced() {
        let with = |c: DomainConstraint| {
            let mut d = posint();
            d.constraints = vec![c];
            with_domains(vec![d], vec![], vec![])
        };
        let name = QualName::new("public", "d");
        // Postgres prints NOT VALID; pgmem does not. The body and the flag decide either way.
        let not_valid = with(domain_check("d_pos", "CHECK ((VALUE > 0)) NOT VALID", false));
        let not_valid_pgmem = with(domain_check("d_pos", "CHECK ((VALUE > 0))", false));
        let valid = with(domain_check("d_pos", "CHECK ((VALUE > 0))", true));
        let validate = vec![Change::ValidateDomainConstraint { domain: name.clone(), name: "d_pos".into() }];
        assert_eq!(diff(&not_valid, &valid), validate);
        assert_eq!(diff(&not_valid_pgmem, &valid), validate);
        assert!(diff(&not_valid, &not_valid_pgmem).is_empty());
        // Back to NOT VALID cannot be done in place.
        let back = diff(&valid, &not_valid);
        assert!(
            matches!(&back[..], [Change::DropDomainConstraint { .. }, Change::AddDomainConstraint { constraint, .. }] if !constraint.validated)
        );
        let other = with(domain_check("d_pos", "CHECK ((VALUE > 1))", true));
        assert!(matches!(&diff(&valid, &other)[..], [Change::DropDomainConstraint { .. }, Change::AddDomainConstraint { .. }]));
    }

    #[test]
    fn a_new_base_type_recreates_an_unused_domain_and_is_unsupported_for_a_used_one() {
        let mut big = posint();
        big.base_type = "bigint".into();
        let name = big.name.clone();
        let unused = diff(&with_domains(vec![posint()], vec![], vec![]), &with_domains(vec![big.clone()], vec![], vec![]));
        assert_eq!(unused, vec![Change::DropDomain(posint()), Change::CreateDomain(big.clone())]);

        let user = || Column { type_ref: Some(name.clone()), ..col("n", "public.d") };
        let a = with_domains(vec![posint()], vec![], vec![user()]);
        let b = with_domains(vec![big.clone()], vec![], vec![user()]);
        assert_eq!(
            diff(&a, &b),
            vec![Change::UnsupportedDomainChange {
                name: name.clone(),
                from: "integer".into(),
                to: "bigint".into(),
                used_by: vec!["column public.t.n".into()]
            }]
        );
        // A column that goes, or stops using the domain, does not keep it.
        let dropped = diff(&a, &with_domains(vec![big.clone()], vec![], vec![]));
        assert!(dropped.contains(&Change::CreateDomain(big.clone())), "{dropped:?}");
        // So does a collation change.
        let mut collated = posint();
        collated.base_type = "text".into();
        let mut c = collated.clone();
        c.collation = Some(QualName::new("pg_catalog", "C"));
        let changed = diff(&with_domains(vec![collated], vec![], vec![user()]), &with_domains(vec![c], vec![], vec![user()]));
        assert!(
            matches!(&changed[..], [Change::UnsupportedDomainChange { to, .. }] if to == "text COLLATE pg_catalog.\"C\""),
            "{changed:?}"
        );
    }

    #[test]
    fn a_type_of_another_kind_under_the_same_name_is_unsupported_while_it_is_used() {
        let ty = QualName::new("public", "d");
        let with_enum = |mut m: Model| {
            m.enums.insert(ty.clone(), Enum { name: ty.clone(), labels: vec!["a".into()], comment: None });
            m
        };
        let refused = |a: &Model, b: &Model| -> Vec<Change> {
            diff(a, b).into_iter().filter(|c| matches!(c, Change::UnsupportedTypeChange { .. })).collect()
        };
        let over =
            |base: &str| Domain { name: QualName::new("public", "over"), base_type: base.into(), base_ref: Some(ty.clone()), ..posint() };
        let holder =
            Composite { name: QualName::new("public", "h"), attributes: vec![attr("x", "public.d", Some(ty.clone()))], comment: None };
        let user = column_of(&ty, "public.d");
        let label = format!("column public.t.{}", user.name);
        let a = with_enum(with_domains(vec![over("public.d")], vec![holder.clone()], vec![user.clone()]));
        let b = with_domains(vec![posint(), over("public.d")], vec![holder], vec![user.clone()]);
        let change = |from: &str, to: &str| Change::UnsupportedTypeChange {
            name: ty.clone(),
            from: from.into(),
            to: to.into(),
            used_by: vec![label.clone(), "attribute public.h.x".into(), "domain public.over".into()],
        };
        assert_eq!(refused(&a, &b), [change("enum", "domain")]);
        assert_eq!(refused(&b, &a), [change("domain", "enum")]);
        assert_eq!(refused(&a, &a), []);

        // What goes, stops using the type or is created again itself does not keep it.
        let a = with_enum(with_domains(vec![over("public.d")], vec![], vec![user]));
        let b = with_domains(vec![posint(), over("public.d[]")], vec![], vec![]);
        assert_eq!(refused(&a, &b), []);
    }

    #[test]
    fn composite_attributes_are_added_dropped_and_retyped() {
        let p = QualName::new("public", "p");
        let mut b = pair();
        b.attributes = vec![attr("a", "bigint", None), attr("c", "public.d", Some(QualName::new("public", "d")))];
        b.attributes[1].comment = Some("c".into());
        let (ma, mb) = (with_domains(vec![], vec![pair()], vec![]), with_domains(vec![], vec![b.clone()], vec![]));
        assert_eq!(
            diff(&ma, &mb),
            vec![
                Change::AlterAttributeType {
                    composite: p.clone(),
                    attribute: "a".into(),
                    type_name: "bigint".into(),
                    collation: None,
                    type_ref: None,
                    old_type_ref: None,
                    holders: Vec::new()
                },
                Change::AddAttribute { composite: p.clone(), attribute: b.attributes[1].clone() },
                set(CommentTarget::Attribute { composite: p.clone(), attribute: "c".into() }, Some("c")),
                Change::DropAttribute { composite: p.clone(), attribute: "b".into(), type_ref: None },
            ]
        );
        assert_eq!(diff(&model(vec![]), &mb)[0], Change::CreateCompositeType(b.clone()));
        assert_eq!(diff(&mb, &model(vec![])), vec![Change::DropCompositeType(b)]);
        // Attribute order is not compared.
        let mut reordered = pair();
        reordered.attributes.reverse();
        assert!(diff(&ma, &with_domains(vec![], vec![reordered], vec![])).is_empty());
    }

    #[test]
    fn retyping_an_attribute_of_a_composite_a_column_uses_is_unsupported() {
        let p = QualName::new("public", "p");
        let mut b = pair();
        b.attributes[0].type_name = "bigint".into();
        // The column uses an array of a domain over the composite type.
        let mut over = posint();
        over.base_type = "public.p".into();
        over.base_ref = Some(p.clone());
        over.constraints.clear();
        let user = || Column { type_ref: Some(over.name.clone()), ..col("ps", "public.d[]") };
        let a = with_domains(vec![over.clone()], vec![pair()], vec![user()]);
        assert_eq!(
            diff(&a, &with_domains(vec![over.clone()], vec![b.clone()], vec![user()])),
            vec![Change::UnsupportedCompositeChange {
                name: p,
                attribute: "a".into(),
                from: "integer".into(),
                to: "bigint".into(),
                used_by: vec!["column public.t.ps".into()]
            }]
        );
        // Without the column it is altered.
        let alone = diff(&with_domains(vec![over.clone()], vec![pair()], vec![]), &with_domains(vec![over], vec![b], vec![]));
        // It lists the domain holding the composite type, so the planner orders column uses of it.
        assert!(
            matches!(&alone[..], [Change::AlterAttributeType { holders, .. }] if holders == &[QualName::new("public", "d")]),
            "{alone:?}"
        );
    }

    /// `pair` with `a` retyped to bigint, a domain `d` over `pair` and a composite `nest` holding it.
    fn holder_fixture() -> (Composite, Domain, Composite) {
        let p = QualName::new("public", "p");
        let mut b = pair();
        b.attributes[0].type_name = "bigint".into();
        let mut over = posint();
        over.base_type = "public.p".into();
        over.base_ref = Some(p.clone());
        over.constraints.clear();
        let mut nest = pair();
        nest.name = QualName::new("public", "nest");
        nest.attributes = vec![attr("p", "public.p", Some(p))];
        (b, over, nest)
    }

    fn column_of(ty: &QualName, sql: &str) -> Column {
        Column { type_ref: Some(ty.clone()), ..col("c", sql) }
    }

    /// Whether the diff refuses the retype of `p.a`, naming the column, and plans no attribute alter.
    fn refused(changes: &[Change]) -> bool {
        changes.iter().any(|c| {
            matches!(c, Change::UnsupportedCompositeChange { name, used_by, .. }
                if name == &QualName::new("public", "p") && used_by == &["column public.t.c".to_string()])
        }) && !changes.iter().any(|c| matches!(c, Change::AlterAttributeType { .. }))
    }

    #[test]
    fn retyping_a_column_between_a_composite_and_a_holder_of_it_is_unsupported() {
        let p = QualName::new("public", "p");
        let (b, over, nest) = holder_fixture();
        let on_p = || column_of(&p, "public.p");
        let on_d = || column_of(&over.name, "public.d");
        let on_nest = || column_of(&nest.name, "public.nest");
        // Domain over the composite type, before and after the retype.
        let (ma, mb) = (with_domains(vec![], vec![pair()], vec![on_p()]), with_domains(vec![over.clone()], vec![b.clone()], vec![on_d()]));
        assert!(refused(&diff(&ma, &mb)), "{:?}", diff(&ma, &mb));
        assert!(refused(&diff(&mb_rev(&over, &pair(), on_d()), &with_domains(vec![], vec![b.clone()], vec![on_p()]))));
        // A composite type with an attribute of it.
        let (ma, mb) =
            (with_domains(vec![], vec![pair()], vec![on_p()]), with_domains(vec![], vec![b.clone(), nest.clone()], vec![on_nest()]));
        assert!(refused(&diff(&ma, &mb)), "{:?}", diff(&ma, &mb));
    }

    fn mb_rev(over: &Domain, old_pair: &Composite, col: Column) -> Model {
        with_domains(vec![over.clone()], vec![old_pair.clone()], vec![col])
    }

    #[test]
    fn retyping_a_column_from_a_composite_to_an_unrelated_type_is_ordered() {
        let p = QualName::new("public", "p");
        let (b, _, _) = holder_fixture();
        let ma = with_domains(vec![], vec![pair()], vec![column_of(&p, "public.p")]);
        let mb = with_domains(vec![], vec![b], vec![col("c", "integer")]);
        let changes = diff(&ma, &mb);
        assert!(changes.iter().any(|c| matches!(c, Change::AlterAttributeType { .. })), "{changes:?}");
        assert!(!changes.iter().any(|c| matches!(c, Change::UnsupportedCompositeChange { .. })), "{changes:?}");
    }

    /// `public.p (id integer NOT NULL, v text)` partitioned by `RANGE (id)` with `constraints`, and
    /// its partitions `(name, bound)`.
    fn partitioned(constraints: Vec<Constraint>, partitions: &[(&str, &str)]) -> Model {
        let mut m = Model::empty_database();
        let p = QualName::new("public", "p");
        let columns = vec![Column { not_null: true, ..col("id", "integer") }, col("v", "text")];
        m.tables.insert(
            p.clone(),
            Table {
                partition_key: Some("RANGE (id)".into()),
                constraints,
                ..Table {
                    name: p.clone(),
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
            },
        );
        for (name, bound) in partitions {
            let n = QualName::new("public", *name);
            let of = PartitionOf { parent: p.clone(), bound: (*bound).into() };
            m.tables.insert(
                n.clone(),
                Table {
                    name: n,
                    columns: vec![],
                    comment: None,
                    constraints: vec![],
                    indexes: vec![],
                    partition_key: None,
                    partition_of: Some(of),
                    inherited: Default::default(),

                    reloptions: Vec::new(),
                    replica_identity: Default::default(),
                    unlogged: false,
                    kept_not_null: Default::default(),
                    children: Default::default(),
                },
            );
        }
        m
    }

    fn standalone(m: &mut Model, name: &str, columns: Vec<Column>) {
        let n = QualName::new("public", name);
        m.tables.insert(
            n.clone(),
            Table {
                name: n,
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
            },
        );
    }

    const LOW: &str = "FOR VALUES FROM (1) TO (10)";

    #[test]
    fn a_partition_is_created_with_its_bound_and_none_of_its_parents_columns() {
        let changes = diff(&partitioned(vec![], &[]), &partitioned(vec![], &[("c", LOW)]));
        let [Change::CreateTable(t)] = &changes[..] else { panic!("{changes:?}") };
        assert!(t.columns.is_empty());
        assert_eq!(t.partition_of.as_ref().map(|p| p.bound.as_str()), Some(LOW));
        assert!(diff(&partitioned(vec![], &[("c", LOW)]), &partitioned(vec![], &[("c", LOW)])).is_empty());
    }

    #[test]
    fn a_new_bound_detaches_and_attaches_the_partition_again() {
        let high = "FOR VALUES FROM (1) TO (20)";
        let changes = diff(&partitioned(vec![], &[("c", LOW)]), &partitioned(vec![], &[("c", high)]));
        let c = QualName::new("public", "c");
        let p = QualName::new("public", "p");
        let columns = vec!["id".to_owned(), "v".to_owned()];
        assert_eq!(
            changes,
            [
                Change::DetachPartition {
                    table: c.clone(),
                    parent: p.clone(),
                    columns: columns.clone(),
                    inherited_indexes: vec![],
                    inherited_constraints: vec![],
                    ancestors: vec![p.clone()],
                    referenced: false,
                },
                Change::AttachPartition {
                    table: c,
                    partition_of: PartitionOf { parent: p, bound: high.into() },
                    columns,
                    ancestors: vec![]
                },
            ]
        );
    }

    #[test]
    fn a_detached_partition_is_compared_as_the_table_it_becomes() {
        let from = partitioned(vec![check("p_id_check", "CHECK ((id > 0))")], &[("c", LOW)]);
        let mut to = partitioned(vec![check("p_id_check", "CHECK ((id > 0))")], &[]);
        // The detached table has the parent's columns and check; it drops the check.
        standalone(&mut to, "c", vec![Column { not_null: true, ..col("id", "integer") }, col("v", "text")]);
        let changes = diff(&from, &to);
        assert!(
            matches!(&changes[..], [Change::DropConstraint { constraint, .. }, Change::DetachPartition { .. }] if constraint.name == "p_id_check"),
            "{changes:?}"
        );
    }

    #[test]
    fn a_partition_is_not_detached_from_a_table_with_a_key_when_the_model_lacks_its_copies() {
        // A model read by an older pgmig: the partition has no copies of the parent's key.
        let key = Constraint { kind: ConstraintKind::PrimaryKey, ..check("p_pkey", "PRIMARY KEY (id)") };
        let mut to = partitioned(vec![key.clone()], &[]);
        standalone(&mut to, "c", vec![col("id", "integer")]);
        let changes = diff(&partitioned(vec![key], &[("c", LOW)]), &to);
        assert!(
            changes.iter().any(|c| matches!(c, Change::UnsupportedPartitionChange { name, detail }
                if name.name == "c" && detail.contains("inspect the database again"))),
            "{changes:?}"
        );
    }

    #[test]
    fn a_detached_partition_renames_or_drops_its_copies_of_its_parents_keys_and_indexes() {
        let key = |name: &str, kind: ConstraintKind, definition: &str| Constraint { kind, ..check(name, definition) };
        let index = |table: &str, name: &str, column: &str| Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON public.{table} USING btree ({column})"),
            unique: false,
            columns: vec![column.into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let parent_keys = vec![
            key("p_pkey", ConstraintKind::PrimaryKey, "PRIMARY KEY (id)"),
            key("p_v_id_key", ConstraintKind::Unique, "UNIQUE (v, id)"),
        ];
        let mut from = partitioned(parent_keys.clone(), &[("c", LOW)]);
        let p = from.tables.get_mut(&QualName::new("public", "p")).expect("p");
        p.indexes = vec![index("p", "p_v_idx", "v"), index("p", "p_id_idx", "id")];
        let c = QualName::new("public", "c");
        from.tables.get_mut(&c).expect("c").inherited = Inherited {
            constraints: vec![
                key("c_pkey", ConstraintKind::PrimaryKey, "PRIMARY KEY (id)"),
                key("c_v_id_key", ConstraintKind::Unique, "UNIQUE (v, id)"),
            ],
            indexes: vec![index("c", "c_id_idx", "id"), index("c", "c_v_idx", "v")],
            ..Inherited::default()
        };
        let mut to = partitioned(parent_keys, &[]);
        to.tables.get_mut(&QualName::new("public", "p")).expect("p").indexes = from.tables[&QualName::new("public", "p")].indexes.clone();
        // The detached table keeps its primary key under another name, one index under its own
        // and the other under another name, and drops its unique constraint.
        standalone(&mut to, "c", vec![Column { not_null: true, ..col("id", "integer") }, col("v", "text")]);
        let t = to.tables.get_mut(&c).expect("c");
        t.constraints = vec![key("c_primary", ConstraintKind::PrimaryKey, "PRIMARY KEY (id)")];
        t.indexes = vec![index("c", "c_by_v", "v"), index("c", "c_id_idx", "id")];
        let changes = diff(&from, &to);
        let p = QualName::new("public", "p");
        assert_eq!(
            changes,
            [
                Change::DropConstraint {
                    table: c.clone(),
                    constraint: key("c_v_id_key", ConstraintKind::Unique, "UNIQUE (v, id)"),
                    ancestors: vec![]
                },
                Change::DetachPartition {
                    table: c.clone(),
                    parent: p.clone(),
                    columns: vec!["id".into(), "v".into()],
                    inherited_indexes: vec!["c_id_idx".into(), "c_v_idx".into()],
                    inherited_constraints: vec!["c_pkey".into(), "c_v_id_key".into()],
                    ancestors: vec![p],
                    referenced: false,
                },
                Change::RenameConstraint {
                    table: c.clone(),
                    from: "c_pkey".into(),
                    to: key("c_primary", ConstraintKind::PrimaryKey, "PRIMARY KEY (id)")
                },
                Change::RenameIndex { table: c, from: "c_v_idx".into(), to: "c_by_v".into() },
            ]
        );
    }

    #[test]
    fn a_table_is_given_its_parents_columns_before_it_is_attached() {
        let mut from = partitioned(vec![], &[]);
        standalone(
            &mut from,
            "c",
            vec![col("id", "integer"), Column { default: Some("'x'::text".into()), ..col("v", "text") }, col("extra", "date")],
        );
        let changes = diff(&from, &partitioned(vec![], &[("c", LOW)]));
        let kinds: Vec<ChangeKind> = changes.iter().map(Change::kind).collect();
        assert_eq!(
            kinds,
            [ChangeKind::SetNotNull, ChangeKind::DropDefault, ChangeKind::DropColumn, ChangeKind::AttachPartition],
            "{changes:?}"
        );
    }

    #[test]
    fn two_indexes_for_one_parent_index_refuse_the_attach_and_one_is_adopted() {
        let index = |table: &str, name: &str| Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON public.{table} USING btree (v)"),
            unique: false,
            columns: vec!["v".into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let mut to = partitioned(vec![], &[("c", LOW)]);
        to.tables.get_mut(&QualName::new("public", "p")).expect("table").indexes.push(index("p", "p_v_idx"));
        let mut from = partitioned(vec![], &[]);
        from.tables.get_mut(&QualName::new("public", "p")).expect("table").indexes.push(index("p", "p_v_idx"));
        standalone(&mut from, "c", vec![Column { not_null: true, ..col("id", "integer") }, col("v", "text")]);
        let c = from.tables.get_mut(&QualName::new("public", "c")).expect("table");
        c.indexes.push(index("c", "c_a"));
        let changes = diff(&from, &to);
        assert!(matches!(&changes[..], [Change::AttachPartition { .. }]), "{changes:?}");
        from.tables.get_mut(&QualName::new("public", "c")).expect("table").indexes.push(index("c", "c_b"));
        let changes = diff(&from, &to);
        assert!(
            changes.iter().any(|c| matches!(c, Change::UnsupportedPartitionChange { detail, .. }
                if detail.contains("more than one index defined like p_v_idx of public.p (c_a, c_b)"))),
            "{changes:?}"
        );
    }

    #[test]
    fn partition_key_changes_and_moves_between_parents_are_unsupported() {
        let mut to = partitioned(vec![], &[]);
        to.tables.values_mut().for_each(|t| t.partition_key = Some("LIST (id)".into()));
        let changes = diff(&partitioned(vec![], &[]), &to);
        assert!(
            matches!(&changes[..], [Change::UnsupportedPartitionChange { detail, .. }] if detail.contains("PARTITION BY RANGE (id) to PARTITION BY LIST (id)")),
            "{changes:?}"
        );

        let mut plain = partitioned(vec![], &[]);
        plain.tables.values_mut().for_each(|t| t.partition_key = None);
        let changes = diff(&plain, &partitioned(vec![], &[]));
        assert!(
            matches!(&changes[..], [Change::UnsupportedPartitionChange { detail, .. }] if detail.contains("not partitioned")),
            "{changes:?}"
        );

        let mut from = partitioned(vec![], &[("c", LOW)]);
        let mut to = from.clone();
        for m in [&mut from, &mut to] {
            let mut q = m.tables[&QualName::new("public", "p")].clone();
            q.name = QualName::new("public", "q");
            m.tables.insert(q.name.clone(), q);
        }
        to.tables.get_mut(&QualName::new("public", "c")).and_then(|t| t.partition_of.as_mut()).expect("partition").parent =
            QualName::new("public", "q");
        let changes = diff(&from, &to);
        assert!(
            matches!(&changes[..], [Change::UnsupportedPartitionChange { detail, .. }] if detail.contains("cannot become a partition of")),
            "{changes:?}"
        );
    }

    #[test]
    fn a_partitions_own_default_and_not_null_are_set_after_its_parents_changes() {
        let c = QualName::new("public", "c");
        let p = QualName::new("public", "p");
        // `p.v` has `parent_default`; `c.v` has `own` of its own (or none, when `None`).
        let with = |parent_default: Option<&str>, own: Option<Column>| {
            let mut m = partitioned(vec![], &[("c", LOW)]);
            m.tables.get_mut(&p).expect("p").columns[1].default = parent_default.map(str::to_owned);
            m.tables.get_mut(&c).expect("c").columns = own.into_iter().collect();
            m
        };
        let default = |d: Option<&str>| Column { default: d.map(str::to_owned), ..col("v", "text") };
        let set = |d: &str| Change::SetDefault {
            table: c.clone(),
            column: "v".into(),
            default: d.into(),
            sequences: vec![],
            old_sequences: vec![],
            ancestors: vec![p.clone()],
            functions: Vec::new(),
        };
        let set_parent = |d: &str| Change::SetDefault {
            table: p.clone(),
            column: "v".into(),
            default: d.into(),
            sequences: vec![],
            old_sequences: vec![],
            ancestors: vec![],
            functions: Vec::new(),
        };

        // A new partition: created with its parent's columns, then given its own default.
        let changes = diff(&partitioned(vec![], &[]), &with(None, Some(default(Some("'own'::text")))));
        let [Change::CreateTable(t), own] = &changes[..] else { panic!("{changes:?}") };
        assert!(t.columns.is_empty(), "{t:?}");
        assert_eq!(own, &set("'own'::text"));
        // A kept partition given a default of its own, or no default while its parent has one.
        assert_eq!(diff(&with(None, None), &with(None, Some(default(Some("'own'::text"))))), [set("'own'::text")]);
        assert_eq!(
            diff(&with(Some("'p'::text"), None), &with(Some("'p'::text"), Some(default(None)))),
            [Change::DropDefault {
                table: c.clone(),
                column: "v".into(),
                sequences: vec![],
                functions: vec![],
                ancestors: vec![p.clone()]
            }]
        );
        // The parent's new default reaches the partition: one that keeps its own sets it again
        // after, one that takes the parent's has nothing to do.
        let own = || Some(default(Some("'own'::text")));
        assert_eq!(diff(&with(None, own()), &with(Some("'p'::text"), own())), [set_parent("'p'::text"), set("'own'::text")]);
        assert_eq!(diff(&with(None, own()), &with(Some("'p'::text"), None)), [set_parent("'p'::text")]);
        // NOT NULL of its own, and dropped again.
        let not_null = Some(Column { not_null: true, ..col("v", "text") });
        let set_not_null = Change::SetNotNull { table: c.clone(), column: "v".into(), ancestors: vec![p.clone()] };
        assert_eq!(diff(&with(None, None), &with(None, not_null.clone())), [set_not_null]);
        assert_eq!(
            diff(&with(None, not_null.clone()), &with(None, None)),
            [Change::DropNotNull { table: c.clone(), column: "v".into(), ancestors: vec![p.clone()] }]
        );
        assert!(diff(&with(None, not_null.clone()), &with(None, not_null)).is_empty());
    }

    #[test]
    fn a_partitions_own_expression_is_created_with_a_new_partition_and_set_on_a_kept_one() {
        let generated = |e: &str| Column {
            generated: Some(pgmig_model::GeneratedColumn { expression: e.into(), kind: pgmig_model::GeneratedKind::Stored }),
            ..col("g", "integer")
        };
        let mut to = partitioned(vec![], &[("c", LOW)]);
        to.tables.get_mut(&QualName::new("public", "p")).expect("p").columns.push(generated("(id * 2)"));
        to.tables.get_mut(&QualName::new("public", "c")).expect("c").columns = vec![generated("(id * 5)")];

        let mut parent_only = to.clone();
        parent_only.tables.remove(&QualName::new("public", "c"));
        let changes = diff(&parent_only, &to);
        let [Change::CreateTable(t)] = &changes[..] else { panic!("{changes:?}") };
        assert_eq!(t.columns, [generated("(id * 5)")]);
        // The parent's new column reaches a partition that is there already.
        let changes = diff(&partitioned(vec![], &[("c", LOW)]), &to);
        let [Change::AddColumn { .. }, Change::SetExpression { table, from, to, .. }] = &changes[..] else { panic!("{changes:?}") };
        assert_eq!((table.name.as_str(), from.expression.as_str(), to.expression.as_str()), ("c", "(id * 2)", "(id * 5)"));
    }

    #[test]
    fn a_partitions_column_of_another_type_or_nullable_under_a_not_null_parent_is_unsupported() {
        let c = QualName::new("public", "c");
        let own = |column: Column| {
            let mut m = partitioned(vec![], &[("c", LOW)]);
            m.tables.get_mut(&c).expect("c").columns = vec![column];
            m
        };
        for (column, detail) in [
            (col("v", "varchar"), "its column v cannot have a type other than its parent's (varchar rather than text)"),
            // `p.id` is NOT NULL.
            (col("id", "integer"), "its column id cannot drop NOT NULL: its parent's column is NOT NULL"),
        ] {
            for from in [partitioned(vec![], &[]), partitioned(vec![], &[("c", LOW)])] {
                let changes = diff(&from, &own(column.clone()));
                assert!(
                    changes.iter().any(|ch| matches!(ch, Change::UnsupportedPartitionChange { detail: d, .. } if d == detail)),
                    "{changes:?}"
                );
            }
        }
    }

    #[test]
    fn a_comment_on_a_partitions_column_is_set_not_refused() {
        let commented = |comment: &str| {
            let mut m = partitioned(vec![], &[("c", LOW)]);
            m.tables.get_mut(&QualName::new("public", "c")).expect("c").columns =
                vec![Column { comment: Some(comment.into()), ..col("v", "text") }];
            m
        };
        let target = CommentTarget::Column { table: QualName::new("public", "c"), column: "v".into() };
        // A new partition: created without the column, then the comment.
        let changes = diff(&partitioned(vec![], &[]), &commented("mine"));
        let [Change::CreateTable(t), Change::SetComment { target: at, comment }] = &changes[..] else { panic!("{changes:?}") };
        assert!(t.columns.is_empty(), "{t:?}");
        assert_eq!((at, comment.as_deref()), (&target, Some("mine")));
        // A changed comment, and a removed one.
        assert_eq!(
            diff(&commented("old"), &commented("new")),
            [Change::SetComment { target: target.clone(), comment: Some("new".into()) }]
        );
        assert_eq!(diff(&commented("old"), &partitioned(vec![], &[("c", LOW)])), [Change::SetComment { target, comment: None }]);
        assert!(diff(&commented("old"), &commented("old")).is_empty());
    }

    #[test]
    fn a_table_is_given_its_parents_checks_before_it_is_attached() {
        let parent_check = check("p_id_check", "CHECK ((id > 0))");
        let mut from = partitioned(vec![parent_check.clone()], &[]);
        standalone(&mut from, "c", vec![Column { not_null: true, ..col("id", "integer") }, col("v", "text")]);
        let changes = diff(&from, &partitioned(vec![parent_check], &[("c", LOW)]));
        assert!(
            matches!(&changes[..], [Change::AddConstraint { table, constraint }, Change::AttachPartition { .. }]
                if table.name == "c" && constraint.name == "p_id_check" && constraint.definition == "CHECK ((id > 0))"),
            "{changes:?}"
        );
    }
    #[test]
    fn table_attributes_are_diffed() {
        let t = QualName::new("public", "t");
        let mut a = model(vec![col("id", "integer")]);
        let mut b = a.clone();
        {
            let table = b.tables.get_mut(&t).expect("t");
            table.unlogged = true;
            table.reloptions = vec!["autovacuum_enabled=false".into(), "fillfactor=70".into()];
            table.replica_identity = ReplicaIdentity::Full;
        }
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::SetTablePersistence { table: t.clone(), unlogged: true },
                Change::AlterTableOptions {
                    table: t.clone(),
                    set: vec!["autovacuum_enabled=false".into(), "fillfactor=70".into()],
                    reset: vec![],
                },
                Change::AlterReplicaIdentity { table: t.clone(), from: ReplicaIdentity::Default, to: ReplicaIdentity::Full },
            ]
        );
        assert!(column_order_warnings(&a, &b).is_empty());
        // Changing one option and removing another sets only the changed one and resets the gone.
        a = b.clone();
        b.tables.get_mut(&t).expect("t").reloptions = vec!["fillfactor=80".into()];
        assert_eq!(
            diff(&a, &b),
            vec![Change::AlterTableOptions {
                table: t.clone(),
                set: vec!["fillfactor=80".into()],
                reset: vec!["autovacuum_enabled".into()],
            }]
        );
    }

    #[test]
    fn column_attributes_are_diffed() {
        let t = QualName::new("public", "t");
        let with = |f: &dyn Fn(&mut Column)| {
            let mut m = model(vec![col("c", "text")]);
            f(m.tables.get_mut(&t).expect("t").columns.get_mut(0).expect("c"));
            m
        };
        let plain = model(vec![col("c", "text")]);
        let collated = with(&|c| c.collation = Some(QualName::new("pg_catalog", "C")));
        assert_eq!(
            diff(&plain, &collated),
            vec![Change::AlterColumnType {
                table: t.clone(),
                column: "c".into(),
                type_name: "text".into(),
                type_ref: None,
                old_type_ref: None,
                using: None,
                collation: Some(QualName::new("pg_catalog", "C")),
                partitions: vec![],
                no_cast_from: None,
            }]
        );
        // Changing type and collation together is one ALTER COLUMN TYPE.
        let mut bigint = collated.clone();
        bigint.tables.get_mut(&t).expect("t").columns[0].type_name = "varchar".into();
        assert!(matches!(
            &diff(&plain, &bigint)[..],
            [Change::AlterColumnType { type_name, collation: Some(_), .. }] if type_name == "varchar"
        ));

        let generated =
            with(&|c| c.generated = Some(GeneratedColumn { expression: "(id + 1)".into(), kind: pgmig_model::GeneratedKind::Stored }));
        assert!(matches!(&diff(&plain, &generated)[..], [Change::UnsupportedGeneratedChange { from: None, to: Some(_), .. }]));
        let regen =
            with(&|c| c.generated = Some(GeneratedColumn { expression: "(id + 2)".into(), kind: pgmig_model::GeneratedKind::Stored }));
        assert!(matches!(&diff(&generated, &regen)[..], [Change::SetExpression { .. }]));
        assert!(matches!(&diff(&generated, &plain)[..], [Change::DropExpression { .. }]));

        let stored = with(&|c| c.storage = Some(ColumnStorage { mode: StorageMode::External, type_default: StorageMode::Extended }));
        assert_eq!(
            diff(&plain, &stored),
            vec![Change::SetColumnStorage { table: t.clone(), column: "c".into(), storage: StorageMode::External }]
        );
        // Removing the explicit mode sets the type's default (Postgres 15 has no SET STORAGE DEFAULT).
        assert_eq!(
            diff(&stored, &plain),
            vec![Change::SetColumnStorage { table: t.clone(), column: "c".into(), storage: StorageMode::Extended }]
        );

        let compressed = with(&|c| c.compression = Some(ColumnCompression::Pglz));
        assert_eq!(
            diff(&plain, &compressed),
            vec![Change::SetColumnCompression { table: t.clone(), column: "c".into(), compression: Some(ColumnCompression::Pglz) }]
        );
        assert_eq!(
            diff(&compressed, &plain),
            vec![Change::SetColumnCompression { table: t.clone(), column: "c".into(), compression: None }]
        );
    }

    #[test]
    fn column_order_warnings_name_tables_whose_desired_order_differs() {
        let a = model(vec![col("a", "integer"), col("b", "text")]);
        let b = model(vec![col("b", "text"), col("a", "integer")]);
        assert!(diff(&a, &b).is_empty());
        let warnings = column_order_warnings(&a, &b);
        assert_eq!(
            warnings,
            [ColumnOrderWarning {
                table: QualName::new("public", "t"),
                current: vec!["a".into(), "b".into()],
                desired: vec!["b".into(), "a".into()]
            }]
        );
        assert!(warnings[0].to_string().contains("desired column order (b, a) differs from the table's order (a, b)"));
        // Added columns are appended at the end by Postgres: a new column between existing ones
        // cannot be where the desired state lists it.
        let between = model(vec![col("a", "integer"), col("c", "bigint"), col("b", "text")]);
        assert_eq!(column_order_warnings(&a, &between).len(), 1);
        assert_eq!(column_order_warnings(&a, &between)[0].current, ["a", "b", "c"]);
        // At the end is where ADD COLUMN puts it, and dropping one keeps the others in order.
        let appended = model(vec![col("a", "integer"), col("b", "text"), col("c", "bigint")]);
        assert!(column_order_warnings(&a, &appended).is_empty());
        let dropped = model(vec![col("b", "text")]);
        assert!(column_order_warnings(&a, &dropped).is_empty());
        // A new table is created in its desired order.
        assert!(column_order_warnings(&model(vec![]), &b).is_empty());
    }

    #[test]
    fn replacing_the_replica_identity_index_resets_and_sets_the_identity() {
        let t = QualName::new("public", "t");
        let make = |def: &str| {
            let mut m = model(vec![Column { not_null: true, ..col("id", "integer") }]);
            let table = m.tables.get_mut(&t).expect("t");
            table.indexes = vec![Index {
                name: "t_id_idx".into(),
                definition: def.into(),
                unique: true,
                columns: vec!["id".into()],
                comment: None,
                on_partitioned_table: false,
                functions: Vec::new(),
            }];
            table.replica_identity = ReplicaIdentity::Index("t_id_idx".into());
            m
        };
        let a = make("CREATE UNIQUE INDEX t_id_idx ON public.t USING btree (id)");
        let b = make("CREATE UNIQUE INDEX t_id_idx ON public.t USING btree (id) WITH (fillfactor='80')");
        let changes = diff(&a, &b);
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::AlterReplicaIdentity { from: ReplicaIdentity::Index(i), to: ReplicaIdentity::Default, .. } if i == "t_id_idx"
            )),
            "{changes:?}"
        );
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::AlterReplicaIdentity { from: ReplicaIdentity::Default, to: ReplicaIdentity::Index(i), .. } if i == "t_id_idx"
            )),
            "{changes:?}"
        );
        assert!(changes.iter().any(|c| matches!(c, Change::DropIndex { .. })));
        assert!(changes.iter().any(|c| matches!(c, Change::CreateIndex { .. })));
    }

    fn view(name: &str, definition: &str, columns: &[(&str, &str)]) -> View {
        View {
            name: QualName::new("public", name),
            definition: definition.into(),
            columns: columns.iter().map(|(n, t)| ViewColumn { name: (*n).into(), type_name: (*t).into(), type_ref: None }).collect(),
            comment: None,
            options: ViewOptions::default(),
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        }
    }

    fn matview(name: &str, definition: &str, populated: bool) -> MaterializedView {
        MaterializedView {
            name: QualName::new("public", name),
            definition: definition.into(),
            columns: vec![ViewColumn { name: "id".into(), type_name: "integer".into(), type_ref: None }],
            comment: None,
            populated,
            reloptions: Vec::new(),
            indexes: Vec::new(),
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        }
    }

    /// `v` reading `columns` of `from`.
    fn reading(mut v: View, from: &str, columns: &[&str]) -> View {
        let columns = columns.iter().map(|c| (*c).to_owned()).collect();
        v.dependencies.push(pgmig_model::Dependency { name: t(from), columns });
        v
    }

    fn with_views(columns: Vec<Column>, views: &[View]) -> Model {
        let mut m = model(columns);
        m.views = views.iter().map(|v| (v.name.clone(), v.clone())).collect();
        m
    }

    #[test]
    fn views_in_the_way_of_a_type_change_are_recreated_and_others_left_alone() {
        let table = model(vec![]).tables.keys().next().expect("a table").name.clone();
        let views = [
            reading(view("reads", " SELECT 1;", &[("n", "integer")]), &table, &["id"]),
            reading(view("over", " SELECT 2;", &[("n", "integer")]), "reads", &["n"]),
            reading(view("beside", " SELECT 3;", &[("n", "integer")]), &table, &["name"]),
        ];
        let at = |id: &str| with_views(vec![col("id", id), col("name", "text")], &views);
        let kinds = |changes: &[Change]| changes.iter().map(|c| (c.kind(), c.object())).collect::<Vec<_>>();
        let changes = kinds(&diff(&at("integer"), &at("bigint")));
        assert_eq!(changes.len(), 5, "{changes:?}");
        for name in ["public.reads", "public.over"] {
            for kind in [ChangeKind::DropView, ChangeKind::CreateView] {
                assert!(changes.contains(&(kind, name.to_owned())), "{kind} {name}: {changes:?}");
            }
        }
        assert!(diff(&at("integer"), &at("integer")).is_empty());
    }

    #[test]
    fn a_view_whose_body_changes_is_recreated_when_it_is_in_the_way() {
        let table = model(vec![]).tables.keys().next().expect("a table").name.clone();
        let body = |text: &str, reads: &str| [reading(view("v", text, &[("n", "integer")]), &table, &[reads])];
        let a = with_views(vec![col("id", "integer"), col("name", "text")], &body(" SELECT 1;", "id"));
        let b = with_views(vec![col("id", "bigint"), col("name", "text")], &body(" SELECT 2;", "id"));
        assert!(!diff(&a, &b).iter().any(|c| matches!(c, Change::ReplaceView { .. })), "{:?}", diff(&a, &b));
        // One whose new body no longer reads the column is replaced before the change.
        let b = with_views(vec![col("id", "bigint"), col("name", "text")], &body(" SELECT 2;", "name"));
        assert!(diff(&a, &b).iter().any(|c| matches!(c, Change::ReplaceView { .. })), "{:?}", diff(&a, &b));
        // One that only starts to read it is replaced after the change.
        let a = with_views(vec![col("id", "integer"), col("name", "text")], &body(" SELECT 1;", "name"));
        let b = with_views(vec![col("id", "bigint"), col("name", "text")], &body(" SELECT 2;", "id"));
        assert!(diff(&a, &b).iter().any(|c| matches!(c, Change::ReplaceView { .. })), "{:?}", diff(&a, &b));
    }

    /// Postgres refuses to change a type whose values a materialized view stores.
    #[test]
    fn a_materialized_view_storing_rows_of_a_table_is_recreated_when_a_column_changes_type() {
        let table = model(vec![]).tables.keys().next().expect("a table").clone();
        let mut stored = matview("mv", " SELECT t FROM t;", true);
        stored.columns = vec![ViewColumn { name: "t".into(), type_name: table.to_string(), type_ref: Some(table.clone()) }];
        let at = |id: &str| {
            let mut m = model(vec![col("id", id)]);
            m.materialized_views.insert(stored.name.clone(), stored.clone());
            m
        };
        let changes = diff(&at("integer"), &at("bigint"));
        let Some(Change::DropMaterializedView(dropped)) = changes.iter().find(|c| c.kind() == ChangeKind::DropMaterializedView) else {
            panic!("no drop: {changes:?}")
        };
        assert_eq!(dropped.dependencies, [pgmig_model::Dependency { name: table, columns: vec!["id".into()] }]);
        assert!(changes.iter().any(|c| c.kind() == ChangeKind::CreateMaterializedView), "{changes:?}");
    }

    #[test]
    fn view_body_changes_replace_when_columns_are_kept_and_appended_and_recreate_otherwise() {
        let mut a = Model::empty_database();
        let old = view("v", " SELECT id, name\n   FROM public.t;", &[("id", "integer"), ("name", "text")]);
        a.views.insert(old.name.clone(), old.clone());
        let mut b = a.clone();
        let same_cols = view("v", " SELECT id, name\n   FROM public.t\n  WHERE (id > 0);", &[("id", "integer"), ("name", "text")]);
        b.views.insert(same_cols.name.clone(), same_cols.clone());
        assert_eq!(diff(&a, &b), vec![Change::ReplaceView { from: old.clone(), to: same_cols }]);

        let appended =
            view("v", " SELECT id, name, 1 AS extra\n   FROM public.t;", &[("id", "integer"), ("name", "text"), ("extra", "integer")]);
        b.views.insert(appended.name.clone(), appended.clone());
        assert_eq!(diff(&a, &b), vec![Change::ReplaceView { from: old.clone(), to: appended }]);

        let retyped = view("v", " SELECT id, id::text AS label\n   FROM public.t;", &[("id", "integer"), ("label", "text")]);
        b.views.insert(retyped.name.clone(), retyped.clone());
        assert_eq!(diff(&a, &b), vec![Change::DropView(old.clone()), Change::CreateView(retyped.clone())]);
        // A matching comment is set again on the recreated view (the drop loses it).
        let mut old_c = old.clone();
        old_c.comment = Some("c".into());
        a.views.insert(old_c.name.clone(), old_c);
        let mut new_c = view("v", " SELECT id\n   FROM public.t;", &[("id", "integer")]);
        new_c.comment = Some("c".into());
        b.views.insert(new_c.name.clone(), new_c.clone());
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::DropView(a.views[&old.name].clone()),
                Change::CreateView(new_c),
                Change::SetComment { target: CommentTarget::View(old.name.clone()), comment: Some("c".into()) }
            ]
        );
    }

    #[test]
    fn view_options_diff_into_set_and_reset_and_drop_views_are_emitted() {
        let mut a = Model::empty_database();
        let plain = view("v", " SELECT 1 AS id;", &[("id", "integer")]);
        a.views.insert(plain.name.clone(), plain.clone());
        let mut b = a.clone();
        let mut opts = plain.clone();
        opts.options = ViewOptions { security_barrier: true, security_invoker: true, check_option: Some(pgmig_model::CheckOption::Local) };
        b.views.insert(opts.name.clone(), opts.clone());
        assert_eq!(
            diff(&a, &b),
            vec![Change::AlterViewOptions {
                view: plain.name.clone(),
                set: vec!["security_barrier=true".into(), "security_invoker=true".into(), "check_option=local".into()],
                reset: vec![],
            }]
        );
        assert_eq!(
            diff(&b, &a),
            vec![Change::AlterViewOptions {
                view: plain.name.clone(),
                set: vec![],
                reset: vec!["security_barrier".into(), "security_invoker".into(), "check_option".into()],
            }]
        );
        // A changed check option is SET to the new value; a body change carries options with it.
        let mut other_check = opts.clone();
        other_check.options.check_option = Some(pgmig_model::CheckOption::Cascaded);
        b.views.insert(other_check.name.clone(), other_check.clone());
        let mut a_opts = a.clone();
        a_opts.views.insert(opts.name.clone(), opts.clone());
        assert_eq!(
            diff(&a_opts, &b),
            vec![Change::AlterViewOptions { view: plain.name.clone(), set: vec!["check_option=cascaded".into()], reset: vec![] }]
        );
        other_check.definition = " SELECT 2 AS id;".into();
        b.views.insert(other_check.name.clone(), other_check.clone());
        assert_eq!(diff(&a_opts, &b), vec![Change::ReplaceView { from: opts, to: other_check }]);
        // Dropping all views drops them; comments on dropped views are not set.
        let c = Model::empty_database();
        assert_eq!(diff(&a, &c), vec![Change::DropView(plain)]);
    }

    #[test]
    fn materialized_view_changes_recreate_indexes_and_ignore_populated_state() {
        let mut a = Model::empty_database();
        let old = matview("mv", " SELECT id\n   FROM public.t;", false);
        a.materialized_views.insert(old.name.clone(), old.clone());
        let mut b = a.clone();
        // Same definition/options with a different populated state is not a schema change.
        let mut populated = old.clone();
        populated.populated = true;
        b.materialized_views.insert(old.name.clone(), populated);
        assert!(diff(&a, &b).is_empty());

        // Indices on a kept view: create, redefine, comment, drop.
        let index = |def: &str| Index {
            name: "mv_id_idx".into(),
            definition: def.into(),
            unique: false,
            columns: vec!["id".into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let mut with_index = old.clone();
        with_index.indexes = vec![index("CREATE INDEX mv_id_idx ON public.mv USING btree (id)")];
        b.materialized_views.insert(old.name.clone(), with_index.clone());
        assert_eq!(
            diff(&a, &b),
            vec![Change::CreateIndex {
                table: old.name.clone(),
                index: with_index.indexes[0].clone(),
                partitions: vec![],
                ancestors: vec![]
            }]
        );
        let mut redefined = with_index.clone();
        redefined.indexes[0].definition = "CREATE UNIQUE INDEX mv_id_idx ON public.mv USING btree (id)".into();
        redefined.indexes[0].unique = true;
        b.materialized_views.insert(old.name.clone(), redefined.clone());
        a.materialized_views.insert(old.name.clone(), with_index.clone());
        assert_eq!(
            diff(&a, &b),
            vec![
                Change::DropIndex { table: old.name.clone(), index: with_index.indexes[0].clone() },
                Change::CreateIndex { table: old.name.clone(), index: redefined.indexes[0].clone(), partitions: vec![], ancestors: vec![] },
            ]
        );
        // A body or storage-option change drops the indexes, drops the view, creates both again.
        let mut new_body = redefined.clone();
        new_body.definition = " SELECT id + 1 AS id\n   FROM public.t;".into();
        new_body.populated = true;
        new_body.indexes[0].comment = Some("by id".into());
        b.materialized_views.insert(old.name.clone(), new_body.clone());
        let changes = diff(&a, &b);
        assert!(
            matches!(&changes[0], Change::DropIndex { table, index } if table == &old.name && index.name == "mv_id_idx"),
            "{changes:?}"
        );
        assert!(matches!(&changes[1], Change::DropMaterializedView(m) if m.definition == old.definition), "{changes:?}");
        assert!(
            matches!(&changes[2], Change::CreateMaterializedView(m) if m.definition == new_body.definition && m.populated),
            "{changes:?}"
        );
        assert!(
            matches!(&changes[3], Change::CreateIndex { table, index, .. } if table == &old.name && index.name == "mv_id_idx"),
            "{changes:?}"
        );
        assert!(
            matches!(&changes[4], Change::SetComment { target: CommentTarget::Index { name, .. }, comment: Some(c) } if name == "mv_id_idx" && c == "by id"),
            "{changes:?}"
        );
        // Removing the view drops it (indexes go with it), with no comment change.
        let mut gone = b.clone();
        gone.materialized_views.clear();
        assert_eq!(diff(&b, &gone), vec![Change::DropMaterializedView(new_body)]);
    }
}
