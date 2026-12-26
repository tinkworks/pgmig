//! What each kind of planned step does to a live database: the locks it takes on existing tables, and
//! whether it rewrites or scans one, per Postgres major version.
//!
//! [`StepKind::effects`] is the table. The integration tests run every kind on each supported
//! Postgres and compare it with `pg_locks`, `relfilenode` and the scan counters, and run every
//! statement of the diff corpus to see that it does no more than its kind says. A new kind of step gets
//! a kind here (the compiler asks for it, in [`StepKind::of`]) and a case there (a test asks for it).
//!
//! Only locks on tables, views and materialized views count: not those on the catalog, on an
//! index or on a sequence. A table made by the step itself is not one that existed, and is left out.
//! A step on a partitioned table takes its lock on the partitions it reaches too.
//! Dropping with `CASCADE` ([`crate::PlanOptions::cascade`]) also locks what the drop reaches, which
//! the table does not say.

use pgmig_diff::{Change, CommentTarget};
use pgmig_model::{Column, Constraint, ConstraintKind, GeneratedKind};

/// A table lock mode, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TableLock {
    AccessShare,
    RowShare,
    RowExclusive,
    ShareUpdateExclusive,
    Share,
    ShareRowExclusive,
    Exclusive,
    AccessExclusive,
}

impl TableLock {
    /// All modes, weakest first.
    pub const ALL: &'static [TableLock] = &[
        TableLock::AccessShare,
        TableLock::RowShare,
        TableLock::RowExclusive,
        TableLock::ShareUpdateExclusive,
        TableLock::Share,
        TableLock::ShareRowExclusive,
        TableLock::Exclusive,
        TableLock::AccessExclusive,
    ];

    /// The mode's name in `pg_locks.mode`.
    pub fn as_pg(self) -> &'static str {
        match self {
            TableLock::AccessShare => "AccessShareLock",
            TableLock::RowShare => "RowShareLock",
            TableLock::RowExclusive => "RowExclusiveLock",
            TableLock::ShareUpdateExclusive => "ShareUpdateExclusiveLock",
            TableLock::Share => "ShareLock",
            TableLock::ShareRowExclusive => "ShareRowExclusiveLock",
            TableLock::Exclusive => "ExclusiveLock",
            TableLock::AccessExclusive => "AccessExclusiveLock",
        }
    }

    /// Whether `INSERT`, `UPDATE` and `DELETE` wait for it.
    pub fn blocks_writes(self) -> bool {
        self >= TableLock::Share
    }

    /// Whether `SELECT` waits for it.
    pub fn blocks_reads(self) -> bool {
        self == TableLock::AccessExclusive
    }
}

/// What a step does to the tables that exist before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effects {
    /// The strongest lock on the table (or view, or materialized view) the step is on; `None` when
    /// it is on none.
    pub lock: Option<TableLock>,
    /// The strongest lock on any other table: the one a foreign key references, the parent of a
    /// partition, the tables a view reads, those using a domain.
    pub other: Option<TableLock>,
    /// It writes a table's rows again, into a new file.
    pub rewrites: bool,
    /// It reads every row of a table (a rewrite does).
    pub scans: bool,
}

impl Effects {
    const NONE: Effects = Effects { lock: None, other: None, rewrites: false, scans: false };

    const fn on(lock: TableLock) -> Effects {
        Effects { lock: Some(lock), ..Effects::NONE }
    }

    const fn on_others(other: TableLock) -> Effects {
        Effects { other: Some(other), ..Effects::NONE }
    }

    const fn and(self, other: TableLock) -> Effects {
        Effects { other: Some(other), ..self }
    }

    const fn scan(self) -> Effects {
        Effects { scans: true, ..self }
    }

    const fn rewrite(self) -> Effects {
        Effects { rewrites: true, scans: true, ..self }
    }

    /// The strongest lock on any existing table.
    pub fn strongest(&self) -> Option<TableLock> {
        self.lock.max(self.other)
    }
}

macro_rules! kinds {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// A kind of planned step, as far as its locks, rewrites and scans go.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum StepKind { $($(#[$doc])* $name,)* }

        impl StepKind {
            /// Every kind.
            pub const ALL: &'static [StepKind] = &[$(StepKind::$name,)*];
        }
    };
}

kinds! {
    /// Touches no existing table: schemas, extensions, sequences, types, dropped functions, and
    /// comments on them.
    NoTable,
    /// `CREATE [OR REPLACE] FUNCTION | PROCEDURE`; the other tables are those its SQL body uses. The lock
    /// is that of a body that writes: one that only reads takes `ACCESS SHARE`, and a change does not say.
    CreateRoutine,
    /// `CREATE TABLE`. It may take an `ACCESS SHARE` lock on a table whose row type a column has.
    CreateTable,
    /// `CREATE TABLE ... PARTITION OF`; it scans the default partition, when there is one.
    CreatePartition,
    DropTable,
    /// `ADD COLUMN`, nullable or with a default that is not volatile.
    AddColumn,
    /// `ADD COLUMN ... NOT NULL` without a default: it fails unless the table is empty.
    AddColumnNotNull,
    AddColumnVolatileDefault,
    /// `ADD COLUMN` of a domain with constraints, with or without a default.
    AddColumnConstrainedDomain,
    AddColumnStoredGenerated,
    /// Postgres 18 and later.
    AddColumnVirtualGenerated,
    AddColumnIdentity,
    DropColumn,
    /// `ALTER COLUMN ... TYPE` or `COLLATE` in general.
    AlterColumnType,
    /// `ALTER COLUMN ... TYPE` where the stored values stay as they are (see [`keeps_values`]). An
    /// index or a check on the column may still be made again, which reads the table.
    AlterColumnTypeCoercible,
    SetNotNull,
    /// `SET NOT NULL` when a validated `CHECK (column IS NOT NULL)` proves it.
    SetNotNullProven,
    DropNotNull,
    SetDefault,
    DropDefault,
    SetColumnStorage,
    SetColumnCompression,
    /// `SET EXPRESSION` of a stored generated column. Postgres 17 and later.
    SetExpression,
    /// `SET EXPRESSION` of a virtual generated column, which reads the rows when the column is `NOT NULL`.
    /// Postgres 18 and later.
    SetVirtualExpression,
    DropExpression,
    /// `SET LOGGED` and `SET UNLOGGED`.
    SetTablePersistence,
    /// `SET` and `RESET` of storage parameters.
    AlterTableOptions,
    /// `SET` or `RESET` of `user_catalog_table`, the one parameter with a stronger lock.
    AlterTableCatalogOption,
    AlterReplicaIdentity,
    AddIdentity,
    AlterIdentity,
    DropIdentity,
    /// `SET NOT NULL` of a column that is `NOT NULL` already, for its lock: before a step that locks a sequence the
    /// table's inserts use.
    LockTable,
    /// `ALTER SEQUENCE ... OWNED BY`; the table is the owner's.
    SetSequenceOwner,
    RenameTable,
    RenameColumn,
    AddPrimaryKey,
    AddUnique,
    AddExclusion,
    /// `ADD PRIMARY KEY | UNIQUE USING INDEX`, the key's columns already `NOT NULL`.
    AddKeyUsingIndex,
    AddCheck,
    AddCheckNotValid,
    AddForeignKey,
    AddForeignKeyNotValid,
    ValidateCheck,
    ValidateForeignKey,
    DropConstraint,
    DropForeignKey,
    RenameConstraint,
    /// `ALTER CONSTRAINT` of a foreign key.
    AlterConstraint,
    CreateIndex,
    /// `CREATE INDEX` on a partitioned table, building its partitions' indexes too.
    CreateIndexOnPartitions,
    /// `CREATE INDEX ... ON ONLY` a partitioned table.
    CreateIndexOnly,
    CreateIndexConcurrently,
    /// `ALTER INDEX ... ATTACH PARTITION`; the table is the partition's.
    AttachIndex,
    DropIndex,
    DropIndexConcurrently,
    RenameIndex,
    /// `ATTACH PARTITION`; the table is the partition, and the other its parent.
    AttachPartition,
    /// `ATTACH PARTITION` to a parent with a default partition, which it locks and reads too.
    AttachPartitionBesideDefault,
    /// `ATTACH PARTITION`, to a parent without a default partition, when a validated check on the table proves its bound.
    AttachPartitionProven,
    /// `DETACH PARTITION`; the table is the partition, and the other its parent.
    DetachPartition,
    /// `DETACH PARTITION` when a foreign key references the parent: it reads the referencing table, to
    /// see that no row needs the partition.
    DetachPartitionReferenced,
    CreateView,
    ReplaceView,
    AlterViewOptions,
    DropView,
    CreateMaterializedView,
    CreateMaterializedViewNoData,
    DropMaterializedView,
    /// Adding a validated check to a domain, validating one, or setting the domain `NOT NULL`; the
    /// other tables are those with a column of it.
    RestrictDomain,
    /// A comment on a table, view or materialized view, or a column of one.
    CommentOnTable,
    CommentOnConstraint,
    /// The check that no row holds an enum value the plan removes.
    CheckRows,
    /// `INSERT` of declared rows; the other tables are those its foreign keys reference. What a
    /// trigger does is not said, here and in the next one.
    InsertRows,
    /// `UPDATE` or `DELETE` of declared rows, found by their key; the other tables are those with a foreign key to
    /// it, whose `ON DELETE` or `ON UPDATE` action may change them, and those it references. The scan is for
    /// a key, or a foreign key, without an index the server uses. Also the `UPDATE` of every row that computes stored generated
    /// columns again.
    ChangeRows,
}

impl StepKind {
    /// What this kind of step does on Postgres `major`, or `None` when that version has no such
    /// statement. Postgres 15 to 18 agree on every kind they have; a later version gets the same
    /// answer until the tests run on it.
    pub fn effects(self, major: u32) -> Option<Effects> {
        use TableLock::*;
        let since = match self {
            StepKind::AddColumnVirtualGenerated | StepKind::SetVirtualExpression => 18,
            StepKind::SetExpression => 17,
            _ => 0,
        };
        if major < since {
            return None;
        }
        Some(match self {
            StepKind::NoTable | StepKind::CreateTable | StepKind::RenameIndex => Effects::NONE,

            StepKind::AddColumn
            | StepKind::AddColumnVirtualGenerated
            | StepKind::AlterColumnTypeCoercible
            | StepKind::SetNotNullProven
            | StepKind::DropNotNull
            | StepKind::SetDefault
            | StepKind::DropDefault
            | StepKind::SetColumnStorage
            | StepKind::SetColumnCompression
            | StepKind::DropExpression
            | StepKind::AlterTableCatalogOption
            | StepKind::AlterReplicaIdentity
            | StepKind::AddIdentity
            | StepKind::AlterIdentity
            | StepKind::DropIdentity
            | StepKind::LockTable
            | StepKind::RenameTable
            | StepKind::RenameColumn
            | StepKind::AddKeyUsingIndex
            | StepKind::AddCheckNotValid
            | StepKind::DropConstraint
            | StepKind::RenameConstraint
            | StepKind::AlterConstraint
            | StepKind::DropIndex
            | StepKind::AlterViewOptions
            | StepKind::DropView
            | StepKind::DropMaterializedView => Effects::on(AccessExclusive),

            StepKind::AddColumnNotNull
            | StepKind::SetNotNull
            | StepKind::SetVirtualExpression
            | StepKind::AddPrimaryKey
            | StepKind::AddUnique
            | StepKind::AddExclusion
            | StepKind::AddCheck => Effects::on(AccessExclusive).scan(),

            StepKind::AddColumnVolatileDefault
            | StepKind::AddColumnConstrainedDomain
            | StepKind::AddColumnStoredGenerated
            | StepKind::AddColumnIdentity
            | StepKind::AlterColumnType
            | StepKind::SetExpression
            | StepKind::SetTablePersistence => Effects::on(AccessExclusive).rewrite(),

            StepKind::DropTable | StepKind::DropColumn | StepKind::DropForeignKey | StepKind::DetachPartition => {
                Effects::on(AccessExclusive).and(AccessExclusive)
            }
            StepKind::DetachPartitionReferenced => Effects::on(AccessExclusive).and(AccessExclusive).scan(),
            StepKind::CreatePartition => Effects::on_others(AccessExclusive).scan(),
            StepKind::AttachPartitionBesideDefault => Effects::on(AccessExclusive).and(AccessExclusive).scan(),
            StepKind::AttachPartition => Effects::on(AccessExclusive).and(ShareUpdateExclusive).scan(),
            StepKind::AttachPartitionProven => Effects::on(AccessExclusive).and(ShareUpdateExclusive),

            StepKind::AddForeignKey => Effects::on(ShareRowExclusive).and(ShareRowExclusive).scan(),
            StepKind::AddForeignKeyNotValid => Effects::on(ShareRowExclusive).and(ShareRowExclusive),
            StepKind::ValidateForeignKey => Effects::on(ShareUpdateExclusive).and(RowShare).scan(),
            StepKind::ValidateCheck | StepKind::CreateIndexConcurrently => Effects::on(ShareUpdateExclusive).scan(),

            StepKind::CreateIndex => Effects::on(Share).scan(),
            StepKind::CreateIndexOnPartitions => Effects::on(Share).and(Share).scan(),
            StepKind::CreateIndexOnly => Effects::on(Share),
            StepKind::AttachIndex => Effects::on(AccessShare).and(AccessShare),
            StepKind::DropIndexConcurrently | StepKind::AlterTableOptions | StepKind::CommentOnTable => Effects::on(ShareUpdateExclusive),
            StepKind::SetSequenceOwner | StepKind::CommentOnConstraint => Effects::on(AccessShare),
            StepKind::ReplaceView => Effects::on(AccessExclusive).and(AccessShare),

            StepKind::CreateRoutine => Effects::on_others(RowExclusive),
            StepKind::CreateView | StepKind::CreateMaterializedViewNoData => Effects::on_others(AccessShare),
            StepKind::CreateMaterializedView => Effects::on_others(AccessShare).scan(),
            StepKind::CheckRows => Effects::on(AccessShare).scan(),
            StepKind::InsertRows => Effects::on(RowExclusive).and(RowShare),
            StepKind::ChangeRows => Effects::on(RowExclusive).and(RowExclusive).scan(),

            StepKind::RestrictDomain => Effects::on_others(Share).scan(),
        })
    }

    /// The kind of the statement `change` plans as without a lock-safe policy. A change does not
    /// say everything the kinds tell apart; where it leaves a doubt, this is the kind that does more:
    /// a default that is neither a constant nor the time is taken to be volatile, a user-defined type
    /// to be a domain with constraints, a type change to rewrite, a `SET NOT NULL` to scan, a
    /// partition's parent to have a default partition and to be referenced by a foreign key.
    pub fn of(change: &Change, matview_no_data: bool) -> StepKind {
        match change {
            Change::CreateTable(t) if t.partition_of.is_some() => StepKind::CreatePartition,
            Change::CreateTable(_) => StepKind::CreateTable,
            Change::DropTable { .. } => StepKind::DropTable,
            Change::AddColumn { column, .. } => add_column(column),
            Change::DropColumn { .. } => StepKind::DropColumn,
            Change::AlterColumnType { .. } => StepKind::AlterColumnType,
            Change::SetNotNull { .. } => StepKind::SetNotNull,
            Change::DropNotNull { .. } => StepKind::DropNotNull,
            Change::SetDefault { .. } => StepKind::SetDefault,
            Change::DropDefault { .. } => StepKind::DropDefault,
            Change::SetColumnStorage { .. } => StepKind::SetColumnStorage,
            Change::SetColumnCompression { .. } => StepKind::SetColumnCompression,
            Change::SetExpression { to, .. } if to.kind == GeneratedKind::Virtual => StepKind::SetVirtualExpression,
            Change::SetExpression { .. } => StepKind::SetExpression,
            Change::DropExpression { .. } => StepKind::DropExpression,
            Change::SetTablePersistence { .. } => StepKind::SetTablePersistence,
            Change::AlterTableOptions { set, reset, .. } => {
                let catalog = set.iter().chain(reset).any(|o| o.split('=').next() == Some("user_catalog_table"));
                if catalog { StepKind::AlterTableCatalogOption } else { StepKind::AlterTableOptions }
            }
            Change::AlterReplicaIdentity { .. } => StepKind::AlterReplicaIdentity,
            Change::AddIdentity { .. } => StepKind::AddIdentity,
            Change::AlterIdentity { .. } => StepKind::AlterIdentity,
            Change::DropIdentity { .. } => StepKind::DropIdentity,
            Change::SetSequenceOwner { .. } => StepKind::SetSequenceOwner,
            Change::RenameTable { .. } => StepKind::RenameTable,
            Change::RenameColumn { .. } => StepKind::RenameColumn,
            Change::AddConstraint { constraint, .. } => add_constraint(constraint),
            Change::DropConstraint { constraint, .. } if constraint.kind == ConstraintKind::ForeignKey => StepKind::DropForeignKey,
            Change::DropConstraint { .. } => StepKind::DropConstraint,
            Change::RenameConstraint { .. } => StepKind::RenameConstraint,
            Change::AlterConstraint { .. } => StepKind::AlterConstraint,
            Change::CreateIndex { index, .. } if index.on_partitioned_table => StepKind::CreateIndexOnPartitions,
            Change::CreateIndex { .. } => StepKind::CreateIndex,
            Change::DropIndex { .. } => StepKind::DropIndex,
            Change::RenameIndex { .. } => StepKind::RenameIndex,
            Change::AttachPartition { .. } => StepKind::AttachPartitionBesideDefault,
            Change::DetachPartition { .. } => StepKind::DetachPartitionReferenced,
            Change::CreateFunction(_) | Change::ReplaceFunction { .. } | Change::CreateProcedure(_) | Change::ReplaceProcedure { .. } => {
                StepKind::CreateRoutine
            }
            Change::CreateView(_) => StepKind::CreateView,
            Change::ReplaceView { .. } => StepKind::ReplaceView,
            Change::AlterViewOptions { .. } => StepKind::AlterViewOptions,
            Change::DropView(_) => StepKind::DropView,
            Change::CreateMaterializedView(m) if matview_no_data || !m.populated => StepKind::CreateMaterializedViewNoData,
            Change::CreateMaterializedView(_) => StepKind::CreateMaterializedView,
            Change::DropMaterializedView(_) => StepKind::DropMaterializedView,
            Change::AddDomainConstraint { constraint, .. } if constraint.validated => StepKind::RestrictDomain,
            Change::SetDomainNotNull { .. } | Change::ValidateDomainConstraint { .. } => StepKind::RestrictDomain,
            Change::SetComment { target, .. } => comment(target),
            // One change, many statements, each with a kind of its own (see `recreate_steps` in the crate root): the
            // costliest.
            Change::RecreateEnum { .. } => StepKind::AlterColumnType,
            Change::InsertRows { .. } => StepKind::InsertRows,
            Change::UpdateRow { .. } | Change::DeleteRows { .. } | Change::RecomputeGenerated { .. } => StepKind::ChangeRows,
            Change::CreateSchema(_)
            | Change::DropSchema(_)
            | Change::CreateExtension(_)
            | Change::AlterExtension { .. }
            | Change::DropExtension(_)
            | Change::DropFunction(_)
            | Change::DropProcedure(_)
            | Change::CreateSequence(_)
            | Change::AlterSequence { .. }
            | Change::DropSequence(_)
            | Change::RenameSequence { .. }
            | Change::CreateEnum(_)
            | Change::AddEnumValue { .. }
            | Change::RenameEnumValue { .. }
            | Change::RenameEnum { .. }
            | Change::DropEnum(_)
            | Change::CreateDomain(_)
            | Change::SetDomainDefault { .. }
            | Change::DropDomainDefault { .. }
            | Change::DropDomainNotNull { .. }
            | Change::AddDomainConstraint { .. }
            | Change::DropDomainConstraint { .. }
            | Change::RenameDomain { .. }
            | Change::DropDomain(_)
            | Change::CreateCompositeType(_)
            | Change::AddAttribute { .. }
            | Change::DropAttribute { .. }
            | Change::AlterAttributeType { .. }
            | Change::RenameCompositeType { .. }
            | Change::DropCompositeType(_) => StepKind::NoTable,
            // Never planned (`Error::Unsupported`).
            Change::UnsupportedGeneratedChange { .. }
            | Change::UnsupportedEnumChange { .. }
            | Change::UnsupportedDomainChange { .. }
            | Change::UnsupportedCompositeChange { .. }
            | Change::UnsupportedPartitionChange { .. } => StepKind::NoTable,
        }
    }
}

fn add_column(c: &Column) -> StepKind {
    match &c.generated {
        Some(g) if g.kind == GeneratedKind::Stored => return StepKind::AddColumnStoredGenerated,
        Some(_) if !c.not_null => return StepKind::AddColumnVirtualGenerated,
        _ => {}
    }
    if c.identity.is_some() {
        StepKind::AddColumnIdentity
    } else if (c.type_ref.is_some() || c.type_name.starts_with("information_schema.")) && !c.type_name.ends_with("[]") {
        // The model names no type of a system schema, but `information_schema` has domains with checks.
        StepKind::AddColumnConstrainedDomain
    } else {
        match &c.default {
            Some(d) if !c.default_functions.is_empty() || !never_volatile(d) => StepKind::AddColumnVolatileDefault,
            None if c.not_null => StepKind::AddColumnNotNull,
            _ => StepKind::AddColumn,
        }
    }
}

fn add_constraint(c: &Constraint) -> StepKind {
    match (c.kind, c.validated) {
        (ConstraintKind::PrimaryKey, _) => StepKind::AddPrimaryKey,
        (ConstraintKind::Unique, _) => StepKind::AddUnique,
        (ConstraintKind::Exclusion, _) => StepKind::AddExclusion,
        (ConstraintKind::Check, true) => StepKind::AddCheck,
        (ConstraintKind::Check, false) => StepKind::AddCheckNotValid,
        (ConstraintKind::ForeignKey, true) => StepKind::AddForeignKey,
        (ConstraintKind::ForeignKey, false) => StepKind::AddForeignKeyNotValid,
    }
}

fn comment(target: &CommentTarget) -> StepKind {
    match target {
        CommentTarget::Table(_) | CommentTarget::Column { .. } | CommentTarget::View(_) | CommentTarget::MaterializedView(_) => {
            StepKind::CommentOnTable
        }
        CommentTarget::Constraint { .. } => StepKind::CommentOnConstraint,
        CommentTarget::Schema(_)
        | CommentTarget::Type(_)
        | CommentTarget::Sequence(_)
        | CommentTarget::Index { .. }
        | CommentTarget::DomainConstraint { .. }
        | CommentTarget::Attribute { .. }
        | CommentTarget::Function(_)
        | CommentTarget::Procedure(_) => StepKind::NoTable,
    }
}

/// Whether a default, as the server prints it, is a constant or the transaction's time. Anything else
/// may call a volatile function.
fn never_volatile(default: &str) -> bool {
    const TIME: [&str; 5] = ["now()", "CURRENT_TIMESTAMP", "CURRENT_DATE", "LOCALTIMESTAMP", "CURRENT_TIME"];
    if TIME.contains(&default) || matches!(default, "true" | "false") || default.starts_with("NULL::") {
        return true;
    }
    if !default.is_empty() && default.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return true;
    }
    let Some(quoted) = default.strip_prefix('\'') else { return false };
    // The closing quote is the first one that is not doubled.
    let rest = quoted.replace("''", "");
    // Then only its cast: no operator, and no call.
    let plain = |c: char| c.is_alphanumeric() || " _.,\"[]()".contains(c);
    rest.split_once('\'')
        .is_some_and(|(_, cast)| cast.is_empty() || cast.strip_prefix("::").is_some_and(|ty| ty.chars().all(plain) && !ty.contains("()")))
}

/// Whether changing a column from type `old` to `new`, both as `format_type` prints them, keeps the
/// stored values as they are, so that the table is not rewritten
/// ([`StepKind::AlterColumnTypeCoercible`]). A pair it does not know is taken to rewrite, and so is
/// `timestamp` to `timestamptz`, which does not only when the session's time zone is UTC.
pub fn keeps_values(old: &str, new: &str) -> bool {
    // An array is converted element by element, whatever its elements need.
    if old.ends_with("[]") || new.ends_with("[]") {
        return old == new;
    }
    let ((old_base, old_mods), (new_base, new_mods)) = (type_parts(old), type_parts(new));
    // No modifier is no limit; a limit on a type that had none needs a check of every value.
    let widens = |i: usize| match (old_mods.get(i), new_mods.get(i)) {
        (_, None) => true,
        (Some(o), Some(n)) => n >= o,
        (None, Some(_)) => false,
    };
    match (old_base.as_str(), new_base.as_str()) {
        ("text" | "character varying", "text") | ("cidr", "inet") | ("xml", "text") => true,
        ("text", "character varying") | ("xml", "character varying") => new_mods.is_empty(),
        ("character varying", "character varying") | ("bit varying", "bit varying") => widens(0),
        // The same scale, or a value is rounded or padded.
        ("numeric", "numeric") => new_mods.is_empty() || (widens(0) && old_mods.get(1) == new_mods.get(1)),
        (o, n) if o == n && (o.starts_with("time") || o == "interval") => widens(0),
        _ => old == new,
    }
}

/// A printed type without its modifiers, and the modifiers: `timestamp(3) with time zone` is
/// `timestamp with time zone` and `[3]`.
fn type_parts(name: &str) -> (String, Vec<i64>) {
    let Some((head, rest)) = name.split_once('(') else { return (name.to_owned(), Vec::new()) };
    let Some((mods, tail)) = rest.split_once(')') else { return (name.to_owned(), Vec::new()) };
    match mods.split(',').map(|m| m.trim().parse()).collect::<Result<Vec<i64>, _>>() {
        Ok(mods) => (format!("{head}{tail}"), mods),
        Err(_) => (name.to_owned(), Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_modes_are_ordered_by_what_they_block() {
        assert!(TableLock::ALL.windows(2).all(|w| w[0] < w[1]));
        let writes: Vec<_> = TableLock::ALL.iter().filter(|m| !m.blocks_writes()).collect();
        assert_eq!(writes.last(), Some(&&TableLock::ShareUpdateExclusive));
        let reads: Vec<_> = TableLock::ALL.iter().filter(|m| m.blocks_reads()).collect();
        assert_eq!(reads, [&TableLock::AccessExclusive]);
    }

    #[test]
    fn a_default_is_volatile_unless_it_is_a_constant_or_the_time() {
        for d in ["0", "1.5", "'-1'::integer", "'it''s'::text", "'a::b'::text", "''::text", "true", "NULL::text", "now()", "CURRENT_DATE"] {
            assert!(never_volatile(d), "{d}");
        }
        for d in ["gen_random_uuid()", "nextval('s'::regclass)", "random()", "('x'::text || random())", "'a'::text || f()", "", "-x"] {
            assert!(!never_volatile(d), "{d}");
        }
    }
}
