//! Partitions: what the diff does before it compares tables (see the crate doc, "Partitioning").
//!
//! A partition's model holds only what is its own ([`pgmig_model::Table::partition_of`]). A table
//! that stops or starts being a partition is compared as the standalone table it is before
//! `DETACH PARTITION` or must be before `ATTACH PARTITION`: [`prepare`] puts those tables in
//! copies of the two models, and the diff compares the copies. The columns a partition has of its
//! own (a default or `NOT NULL` other than its parent's) and their comments are planned here and
//! left out of the copies.

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{
    Column, Constraint, ConstraintKind, Dependency, Inherited, Model, PartitionOf, QualName, Routine, RoutineId, Table,
    inherited_constraint, inherited_index, partition_column_own, quote_ident,
};

use crate::callers::Dropped;
use crate::{Change, CommentTarget};

/// The models to compare and the partition changes to add to what they differ in.
pub(crate) struct Prepared {
    pub a: Model,
    pub b: Model,
    pub changes: Vec<Change>,
}

/// See the module doc. Partition changes that cannot be planned are
/// [`Change::UnsupportedPartitionChange`]; the table is then compared as it is.
///
/// The comments on a partition's columns are set with `COMMENT ON COLUMN` here, and the default
/// and `NOT NULL` of a new or kept partition's own columns with [`own_columns`]; the copies leave
/// those columns out, but for a new partition's with a generated expression of its own.
///
/// `dropped` are the functions the changes drop: a partition's own default that calls one goes first, and what
/// a partition has of its own on a generated column that is dropped and added again is set again.
pub(crate) fn prepare(a: &Model, b: &Model, dropped: &Dropped) -> Prepared {
    let (sa, mut comments_a) = split_comments(a);
    comments_a.retain(|(table, name), _| !column_remade(a, b, table, name, dropped));
    let (sb, comments_b) = split_comments(b);
    let mut out = Prepared { a: sa, b: sb, changes: Vec::new() };
    let (sa, sb) = (out.a.clone(), out.b.clone());
    // The changes to partitions' own columns, by how deep the partition is: Postgres applies a
    // partition's change to its own partitions too, so theirs go after it.
    let mut own = Own::new();
    for (name, new) in &sb.tables {
        if new.partition_of.is_some() && sa.tables.get(name).is_none_or(|old| old.partition_of.is_some()) {
            column_comments(name, &comments_a, &comments_b, &mut out.changes);
        }
        let Some(old) = sa.tables.get(name) else {
            if new.partition_of.is_some() {
                own_columns(None, b, new, dropped, &mut out, &mut own);
            }
            continue;
        };
        if old.partition_key != new.partition_key {
            out.changes.push(unsupported(
                name,
                format!(
                    "the partitioning cannot change from {} to {}: Postgres cannot change it in place, so the table must be dropped and created again",
                    partitioning(&old.partition_key),
                    partitioning(&new.partition_key)
                ),
            ));
        }
        match (&old.partition_of, &new.partition_of) {
            (None, None) => {}
            (Some(o), Some(n)) => {
                if o.parent == n.parent {
                    own_columns(Some((a, old)), b, new, dropped, &mut out, &mut own);
                }
                kept_partition(a, b, new, o, n, &mut out);
            }
            (Some(o), None) => detach(a, b, old, o, &mut out),
            (None, Some(n)) => attach(b, old, new, n, &mut out),
        }
    }
    for old in sa.tables.values().filter(|t| !sb.tables.contains_key(&t.name)) {
        if let Some(o) = &old.partition_of {
            detach_before_drop(a, b, old, o, &mut out);
        }
    }
    own.sort_by_key(|(depth, _)| *depth);
    out.changes.extend(own.into_iter().map(|(_, c)| c));
    out
}

/// Changes to partitions' own columns, with how deep the partition is ([`own_columns`]).
type Own = Vec<(usize, Change)>;

/// Comments by partition and column name.
type Comments = BTreeMap<(QualName, String), String>;

/// `m` with the comments on the partitions' columns taken out, and without the columns that differ
/// from their parent's only by a comment ([`partition_column_own`]); and those comments.
fn split_comments(m: &Model) -> (Model, Comments) {
    let mut out = m.clone();
    let mut comments = Comments::new();
    for t in out.tables.values_mut() {
        let Some(parent) = t.partition_of.as_ref().and_then(|p| m.table_columns(&p.parent)) else { continue };
        let name = t.name.clone();
        for c in &mut t.columns {
            if let Some(comment) = c.comment.take() {
                comments.insert((name.clone(), c.name.clone()), comment);
            }
        }
        t.columns.retain(|c| parent.iter().find(|p| p.name == c.name).is_none_or(|p| partition_column_own(c, p)));
    }
    (out, comments)
}

/// `COMMENT ON COLUMN` for partition `table`'s columns whose comments differ between `a` and `b`.
fn column_comments(table: &QualName, a: &Comments, b: &Comments, changes: &mut Vec<Change>) {
    let of = |m: &Comments| -> BTreeMap<String, String> {
        m.iter().filter(|((t, _), _)| t == table).map(|((_, c), comment)| (c.clone(), comment.clone())).collect()
    };
    let (old, new) = (of(a), of(b));
    let columns: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    for column in columns {
        if old.get(column) != new.get(column) {
            changes.push(Change::SetComment {
                target: CommentTarget::Column { table: table.clone(), column: column.clone() },
                comment: new.get(column).cloned(),
            });
        }
    }
}

fn unsupported(name: &QualName, detail: String) -> Change {
    Change::UnsupportedPartitionChange { name: name.clone(), detail }
}

fn partitioning(key: &Option<String>) -> String {
    match key {
        Some(k) => format!("PARTITION BY {k}"),
        None => "not partitioned".to_owned(),
    }
}

fn column_list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.map(quote_ident).collect::<Vec<_>>().join(", ")
}

/// The columns `table` has in model `m` (its parent's, for a partition), by name.
fn column_names(m: &Model, table: &QualName) -> Vec<String> {
    m.table_columns(table).unwrap_or_default().into_iter().map(|c| c.name).collect()
}

/// A table that is a partition in both models: the same, re-bound (detached and attached again
/// with the new bound), or moved to another parent (unsupported). Its own columns are planned by
/// [`own_columns`].
fn kept_partition(a: &Model, b: &Model, new: &Table, o: &PartitionOf, n: &PartitionOf, out: &mut Prepared) {
    let name = &new.name;
    if o.parent != n.parent {
        out.changes.push(unsupported(
            name,
            format!("a partition of {} cannot become a partition of {}; detach it and attach it by hand", o.parent, n.parent),
        ));
        return;
    }
    if o == n {
        return;
    }
    let ancestors = ancestor_names(a, name);
    out.changes.push(Change::DetachPartition {
        table: name.clone(),
        parent: o.parent.clone(),
        columns: column_names(a, name),
        inherited_indexes: Vec::new(),
        inherited_constraints: Vec::new(),
        referenced: stays_referenced(a, b, &ancestors),
        ancestors: ancestors.into_iter().collect(),
    });
    out.changes.push(attach_change(b, name, n));
    if let Some(t) = out.a.tables.get_mut(name) {
        t.partition_of = Some(n.clone());
    }
}

/// A dropped partition of a table that a foreign key of `b` references: Postgres keeps a copy of the
/// key for every partition of the referenced table and refuses to drop a partition a copy depends
/// on, so the partition is detached first. The detach fails when a referencing row needs the
/// partition, so none is planned when every such key goes: those are dropped before the partition,
/// also with their tables ([`crate::foreign_keys_dropped_before_their_tables`]).
///
/// It is also detached first when a view or routine moves from it to a partition that comes in
/// ([`moves_to_new_partition`]).
fn detach_before_drop(a: &Model, b: &Model, old: &Table, o: &PartitionOf, out: &mut Prepared) {
    let ancestors = ancestor_names(a, &old.name);
    if b.tables.values().any(|t| references_any(t, &ancestors)) || moves_to_new_partition(a, b, old, o) {
        out.changes.push(Change::DetachPartition {
            table: old.name.clone(),
            parent: o.parent.clone(),
            columns: column_names(a, &old.name),
            inherited_indexes: Vec::new(),
            inherited_constraints: Vec::new(),
            referenced: stays_referenced(a, b, &ancestors),
            ancestors: ancestors.into_iter().collect(),
        });
    }
}

/// Whether a view or routine kept in `b` uses the dropped partition `old` in `a`, and in `b` one that is
/// created or gets new bounds under the same parent. It is replaced after that one is there and before
/// `old` is dropped, so only a detach can free `old`'s bounds before the other takes them.
fn moves_to_new_partition(a: &Model, b: &Model, old: &Table, o: &PartitionOf) -> bool {
    let comes_in = |name: &QualName| {
        let new = b.tables.get(name).and_then(|t| t.partition_of.as_ref());
        new.is_some_and(|n| n.parent == o.parent && a.tables.get(name).and_then(|t| t.partition_of.as_ref()) != Some(n))
    };
    let moves = |from: &[Dependency], to: &[Dependency]| from.iter().any(|d| d.name == old.name) && to.iter().any(|d| comes_in(&d.name));
    let routines = |x: &BTreeMap<RoutineId, Routine>, y: &BTreeMap<RoutineId, Routine>| {
        x.iter().any(|(id, from)| y.get(id).is_some_and(|to| moves(&from.dependencies, &to.dependencies)))
    };
    a.views.iter().any(|(name, from)| b.views.get(name).is_some_and(|to| moves(&from.dependencies, &to.dependencies)))
        || routines(&a.functions, &b.functions)
        || routines(&a.procedures, &b.procedures)
}

/// The names of the partitioned tables `table` is a partition of, directly or through others.
pub(crate) fn ancestor_names(m: &Model, table: &QualName) -> BTreeSet<QualName> {
    m.partition_ancestors(table).into_iter().map(|t| t.name.clone()).collect()
}

/// The attach of table `name` as the partition `of` that it is in `b`.
fn attach_change(b: &Model, name: &QualName, of: &PartitionOf) -> Change {
    let ancestors = b.partition_ancestors(&of.parent).into_iter().map(|t| t.name.clone()).collect();
    Change::AttachPartition { table: name.clone(), partition_of: of.clone(), columns: column_names(b, name), ancestors }
}

/// Whether a foreign key of `table` references one of `tables`.
fn references_any(table: &Table, tables: &BTreeSet<QualName>) -> bool {
    table.constraints.iter().filter_map(|c| c.references.as_ref()).any(|r| tables.contains(&r.table))
}

/// Whether a table references one of `tables` by a foreign key in `a` and still does in `b`: its rows can then
/// need a partition of theirs when that is detached.
fn stays_referenced(a: &Model, b: &Model, tables: &BTreeSet<QualName>) -> bool {
    a.tables.values().any(|t| references_any(t, tables) && b.tables.get(&t.name).is_some_and(|t| references_any(t, tables)))
}

/// A partition of `a` that is a standalone table in `b`: `DETACH PARTITION`, then the table as it
/// is once detached is compared with `b`'s. It keeps its parent's columns, checks and foreign keys
/// (under the parent's names), and its copies of its parent's indexes and primary key, unique and
/// exclusion constraints under their own names ([`Table::inherited`]): a copy that `b`'s table has
/// under another name (the same definition, a name `b` gives no other) is renamed
/// ([`Change::RenameIndex`], [`Change::RenameConstraint`]); the others are compared as they are, so
/// one `b` lacks is dropped. The detach names what the table has from its parent, so the planner
/// runs those renames and drops after it (and after the drop of whatever else in the schema has a
/// name a copy takes).
fn detach(a: &Model, b: &Model, old: &Table, o: &PartitionOf, out: &mut Prepared) {
    let name = &old.name;
    let ancestors = a.partition_ancestors(name);
    let Some(columns) = a.table_columns(name) else {
        out.changes.push(unsupported(name, format!("it cannot be detached from {}, which pgmig does not manage", o.parent)));
        return;
    };
    // A model read by an older pgmig has no copies.
    if let Some(parent) = ancestors.first() {
        let keys = parent.constraints.iter().filter(|c| keyed(c)).count() + parent.inherited.constraints.len();
        let indexes = parent.indexes.len() + parent.inherited.indexes.len();
        if old.inherited.constraints.len() != keys || old.inherited.indexes.len() != indexes {
            out.changes.push(unsupported(
                name,
                format!(
                    "it cannot be detached from {}: the model does not have the names of its copies of {}'s indexes and primary key, unique or exclusion constraints, which the detached table keeps; inspect the database again",
                    o.parent, parent.name
                ),
            ));
            return;
        }
    }
    // Their `NOT NULL`s' names are in `columns`.
    let Inherited { constraints: keys, indexes, not_null: _ } = old.inherited.clone();
    let mut detached = Table { columns, partition_of: None, inherited: Inherited::default(), ..old.clone() };
    let checks: Vec<&Constraint> = ancestors.iter().flat_map(|t| &t.constraints).filter(|c| !keyed(c)).collect();
    for c in &checks {
        if detached.constraint(&c.name).is_none() {
            detached.constraints.push(Constraint { on_partitioned_table: old.partition_key.is_some(), ..(*c).clone() });
        }
    }
    let names = |names: Vec<&String>| names.into_iter().cloned().collect::<BTreeSet<String>>().into_iter().collect();
    out.changes.push(Change::DetachPartition {
        table: name.clone(),
        parent: o.parent.clone(),
        columns: column_names(a, name),
        inherited_indexes: names(indexes.iter().map(|i| &i.name).collect()),
        inherited_constraints: names(keys.iter().chain(checks.iter().copied()).map(|c| &c.name).collect()),
        ancestors: ancestors.iter().map(|t| t.name.clone()).collect(),
        referenced: stays_referenced(a, b, &ancestor_names(a, name)),
    });
    let target = b.tables.get(name);
    // Not to a name the detached table has, nor one a copy had (a copy's index and constraint
    // names share the table's namespace).
    let copy_names: BTreeSet<String> = keys.iter().map(|c| c.name.clone()).chain(indexes.iter().map(|i| i.name.clone())).collect();
    let taken = |t: &Table, n: &str| t.constraint(n).is_some() || t.index(n).is_some() || copy_names.contains(n);
    for mut copy in keys {
        let renamed = target.and_then(|t| {
            t.constraint(&copy.name).is_none().then_some(())?;
            t.constraints.iter().find(|c| c.kind == copy.kind && c.definition == copy.definition && !taken(&detached, &c.name))
        });
        if let Some(to) = renamed {
            out.changes.push(Change::RenameConstraint { table: name.clone(), from: copy.name.clone(), to: to.clone() });
            copy = Constraint { name: to.name.clone(), index_definition: to.index_definition.clone(), ..copy };
        }
        detached.constraints.push(copy);
    }
    for mut copy in indexes {
        let renamed = target.and_then(|t| {
            t.index(&copy.name).is_none().then_some(())?;
            t.indexes.iter().find(|i| inherited_index(name, &copy, name, i) && !taken(&detached, &i.name))
        });
        if let Some(to) = renamed {
            out.changes.push(Change::RenameIndex { table: name.clone(), from: copy.name.clone(), to: to.name.clone() });
            copy = pgmig_model::Index { name: to.name.clone(), definition: to.definition.clone(), ..copy };
        }
        detached.indexes.push(copy);
    }
    detached.constraints.sort_by(|x, y| x.name.cmp(&y.name));
    detached.indexes.sort_by(|x, y| x.name.cmp(&y.name));
    out.a.tables.insert(name.clone(), detached);
}

/// A primary key, unique or exclusion constraint: a partition's copy of one is named by the server.
fn keyed(c: &Constraint) -> bool {
    matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion)
}

/// The changes that give partition `new` of `b` the default, `NOT NULL` and generated expression it has
/// of its own (see [`partition_column_own`]; a new partition's expression stays in its columns, to be
/// created with it), from what its columns are once its ancestors' changes have reached
/// it: Postgres applies a change to a parent's column default, `NOT NULL` or type to its
/// partitions too, and a new partition starts with its parent's columns. A parent's `NOT NULL`
/// dropped is dropped on a kept partition that is to be without it too: Postgres 18 keeps one the
/// partition has of its own as well, which the model cannot tell. `old` is `a` and the
/// table there when it is a partition in both. A parent's column whose default (or `NOT NULL`)
/// does not change leaves the partition's own as it was.
///
/// The changes carry the partition's ancestors, so they run after the ancestors' (see
/// [`Change::SetNotNull`]); the partition's columns are then left out of the copies. Postgres
/// refuses a partition column of another type than its parent's, and a partition's column
/// without `NOT NULL` when its parent's has it: those are [`Change::UnsupportedPartitionChange`].
///
/// A default that calls a function of `dropped` is dropped first, a parent's too, which reaches the partition.
fn own_columns(old: Option<(&Model, &Table)>, b: &Model, new: &Table, dropped: &Dropped, out: &mut Prepared, own: &mut Own) {
    let name = &new.name;
    let Some(parent) = new.partition_of.as_ref().map(|p| &p.parent) else { return };
    let (Some(desired), Some(parents)) = (b.table_columns(name), b.table_columns(parent)) else { return };
    let before = old.and_then(|(a, t)| Some((a.table_columns(&t.name)?, a.table_columns(&t.partition_of.as_ref()?.parent)?)));
    let ancestors: Vec<QualName> = b.partition_ancestors(name).iter().map(|t| t.name.clone()).collect();
    let mut created = Vec::new();
    let find = |columns: &[Column], c: &str| columns.iter().find(|x| x.name == c).cloned();
    let mut changes = Vec::new();
    let mut refused = Vec::new();
    for d in &desired {
        let Some(y) = find(&parents, &d.name) else { continue };
        // Whether the parent's `NOT NULL` is dropped while the partition's column has it: see
        // [`Change::DropNotNull`] below.
        let mut parent_drops_not_null = false;
        let remade = old.is_some_and(|(a, _)| column_remade(a, b, name, &d.name, dropped));
        let start = match before.as_ref().and_then(|(cols, pcols)| Some((find(cols, &d.name)?, find(pcols, &d.name)?))) {
            // An ancestor's column is dropped and added again, and the partition's with it. What its parent's
            // expression calls is the new function, not one that waits for this column to let go of it.
            Some(_) if remade => Column { default_functions: Vec::new(), ..y.clone() },
            Some((mut s, x)) => {
                if x.type_name != y.type_name {
                    s.type_name = y.type_name.clone();
                }
                let own_calls = s.generated.is_none() && dropped.calls(&s.default_functions);
                if own_calls && s.default != x.default {
                    changes.push(Change::DropDefault {
                        table: name.clone(),
                        column: d.name.clone(),
                        sequences: std::mem::take(&mut s.default_sequences),
                        functions: s.default_functions.clone(),
                        ancestors: ancestors.clone(),
                    });
                    s.default = None;
                }
                if x.default != y.default || parent_default_dropped(old, new, &d.name, dropped) {
                    s.default = y.default.clone();
                    s.default_sequences = y.default_sequences.clone();
                }
                if let Some(last) = old.and_then(|(a, _)| expression_reaching(a, b, name, &d.name)) {
                    s.generated = last.generated;
                    // The desired expression: a function it calls is the new one, as above.
                    s.default_functions = Vec::new();
                }
                if x.not_null != y.not_null {
                    parent_drops_not_null = x.not_null && s.not_null;
                    s.not_null = y.not_null;
                }
                s
            }
            None => {
                let mut s = y.clone();
                // A new partition is created with an expression of its own: `SET EXPRESSION` needs Postgres 17.
                if old.is_none()
                    && let (Some(own), Some(theirs)) = (&d.generated, &y.generated)
                    && own.kind == theirs.kind
                    && own != theirs
                {
                    created.push(Column {
                        not_null: false,
                        default: None,
                        default_sequences: Vec::new(),
                        comment: None,
                        identity: None,
                        storage: None,
                        compression: None,
                        ..d.clone()
                    });
                    s.generated = d.generated.clone();
                    s.default_functions = d.default_functions.clone();
                }
                s
            }
        };
        let (table, column) = (name.clone(), d.name.clone());
        if d.type_name != y.type_name {
            refused.push(format!(
                "its column {} cannot have a type other than its parent's ({} rather than {})",
                quote_ident(&d.name),
                d.type_name,
                y.type_name
            ));
            continue;
        }
        if !d.not_null && y.not_null {
            refused.push(format!("its column {} cannot drop NOT NULL: its parent's column is NOT NULL", quote_ident(&d.name)));
            continue;
        }
        // A partition can compute a stored column its own way.
        let mut expression = crate::generated::change(name, (&start, &desired), (d, &desired), &ancestors);
        match (&start.default, &d.default) {
            (s, Some(default)) if s.as_ref() != Some(default) => changes.push(Change::SetDefault {
                table: table.clone(),
                column: column.clone(),
                default: default.clone(),
                sequences: d.default_sequences.clone(),
                old_sequences: start.default_sequences.clone(),
                functions: d.default_functions.clone(),
                ancestors: ancestors.clone(),
            }),
            (Some(_), None) => changes.push(Change::DropDefault {
                table: table.clone(),
                column: column.clone(),
                sequences: start.default_sequences.clone(),
                functions: vec![],
                ancestors: ancestors.clone(),
            }),
            _ => {}
        }
        // As for a table's own column (`diff_table`).
        if !start.not_null {
            changes.extend(expression.take());
        }
        match (start.not_null, d.not_null) {
            (false, true) => changes.push(Change::SetNotNull { table, column, ancestors: ancestors.clone() }),
            // Postgres 18 keeps a partition's `NOT NULL` that is its own as well as its parent's
            // (`conislocal` on its `NOT NULL` constraint: a table attached with `NOT NULL`, or one
            // set on the partition) when the parent's is dropped; Postgres 15 to 17 drop it with
            // the parent's. The model cannot tell, so it is dropped on the partition too, which
            // does nothing when it is gone already.
            (_, false) if start.not_null || parent_drops_not_null => {
                changes.push(Change::DropNotNull { table, column, ancestors: ancestors.clone() });
            }
            _ => {}
        }
        changes.extend(expression);
    }
    if !refused.is_empty() {
        out.changes.push(unsupported(name, refused.join("; ")));
    }
    own.extend(changes.into_iter().map(|c| (ancestors.len(), c)));
    for m in [&mut out.a, &mut out.b] {
        if let Some(t) = m.tables.get_mut(name).filter(|t| t.partition_of.is_some()) {
            t.columns.clear();
        }
    }
    if let Some(t) = out.b.tables.get_mut(name) {
        t.columns.extend(created);
    }
}

/// The column as the last change to its expression on an ancestor of partition `table` leaves it: that
/// change reaches every partition below the ancestor. `None` when no ancestor's changes. An ancestor's own
/// expression is set again when a change further up reaches it, so the walk goes down from the top.
fn expression_reaching(a: &Model, b: &Model, table: &QualName, column: &str) -> Option<Column> {
    let of = |m: &Model, t: &QualName| m.table_columns(t)?.into_iter().find(|c| c.name == column);
    let parent = |m: &Model, t: &QualName| Some(m.tables.get(t)?.partition_of.as_ref()?.parent.clone());
    let mut last: Option<Column> = None;
    for ancestor in b.partition_ancestors(table).into_iter().rev().map(|t| &t.name) {
        // One attached by the plan is attached after its new parent's changes.
        if parent(a, ancestor) != parent(b, ancestor) {
            last = None;
        }
        let Some(wanted) = of(b, ancestor) else { continue };
        let Some(before) = last.clone().or_else(|| of(a, ancestor)) else { continue };
        if before.generated != wanted.generated {
            last = Some(wanted);
        }
    }
    last
}

/// Whether `column` of `table`, in both models, is dropped and added again for a function of `dropped`: its own, or
/// that of the topmost table it is a partition of throughout, whose columns the partitions have.
fn column_remade(a: &Model, b: &Model, table: &QualName, column: &str, dropped: &Dropped) -> bool {
    let of = |m: &Model, t: &QualName| m.table_columns(t)?.into_iter().find(|c| c.name == column);
    let parent = |m: &Model, t: &QualName| Some(m.tables.get(t)?.partition_of.as_ref()?.parent.clone());
    let mut top = table.clone();
    while let Some(p) = parent(a, &top).filter(|p| parent(b, &top).as_ref() == Some(p)) {
        top = p;
    }
    of(a, &top).zip(of(b, &top)).is_some_and(|(old, new)| dropped.remakes(&old, &new))
}

/// Whether a default of `column` of a table that `new` is a partition of calls a function of `dropped`, so it is
/// dropped and set again for the partition too.
fn parent_default_dropped(old: Option<(&Model, &Table)>, new: &Table, column: &str, dropped: &Dropped) -> bool {
    let Some((a, _)) = old else { return false };
    a.partition_ancestors(&new.name).iter().any(|t| {
        let own = t.columns.iter().find(|c| c.name == column);
        own.is_some_and(|c| c.generated.is_none() && dropped.calls(&c.default_functions))
    })
}

/// A standalone table of `a` that is a partition in `b`: the table is first made what `ATTACH
/// PARTITION` needs (its columns those of the parent, its parent's checks added; constraints and
/// indexes the parent gives it are kept when it has them already, as Postgres adopts them; two
/// indexes for one parent index are refused), then attached.
fn attach(b: &Model, old: &Table, new: &Table, n: &PartitionOf, out: &mut Prepared) {
    let name = &new.name;
    // Its own defaults and NOT NULL it is given while it stands alone, and keeps once attached.
    let parents = b.table_columns(&n.parent).unwrap_or_default();
    let retyped: Vec<&str> = new
        .columns
        .iter()
        .filter(|c| parents.iter().any(|p| p.name == c.name && p.type_name != c.type_name))
        .map(|c| c.name.as_str())
        .collect();
    if !retyped.is_empty() {
        out.changes.push(unsupported(
            name,
            format!(
                "a table attached as a partition cannot have columns of another type than its parent's ({})",
                column_list(retyped.into_iter())
            ),
        ));
        return;
    }
    let Some(columns) = b.table_columns(name) else {
        out.changes.push(unsupported(name, format!("it cannot be attached to {}, which pgmig does not manage", n.parent)));
        return;
    };
    let ancestors = b.partition_ancestors(name);
    let mut attached = Table { columns, partition_of: None, inherited: Inherited::default(), ..new.clone() };
    // A `NOT NULL` that becomes its parent's too keeps the name it has.
    for c in attached.columns.iter_mut().filter(|c| parents.iter().any(|p| p.name == c.name && p.not_null)) {
        c.not_null_name = old.column(&c.name).filter(|o| o.not_null).and_then(|o| o.not_null_name.clone());
    }
    for c in &old.constraints {
        if attached.constraint(&c.name).is_none() && ancestors.iter().any(|t| t.constraints.iter().any(|pc| inherited_constraint(pc, c))) {
            attached.constraints.push(c.clone());
        }
    }
    // `ATTACH PARTITION` requires the table to have its parent's checks, by name and definition:
    // those it lacks are added first.
    for c in ancestors.iter().flat_map(|t| &t.constraints).filter(|c| c.kind == ConstraintKind::Check) {
        if attached.constraint(&c.name).is_none() {
            attached.constraints.push(Constraint { on_partitioned_table: new.partition_key.is_some(), ..c.clone() });
        }
    }
    // `ATTACH PARTITION` adopts one index of the table for each parent index, the first of the
    // table's index list (by OID, which the model does not know): with two to pick from, which one
    // stays the table's own cannot be told, so the attach is refused.
    for pi in ancestors.iter().flat_map(|t| t.indexes.iter().map(move |pi| (&t.name, pi))) {
        let matching: Vec<&str> = old.indexes.iter().filter(|i| inherited_index(pi.0, pi.1, name, i)).map(|i| i.name.as_str()).collect();
        if matching.len() > 1 {
            out.changes.push(unsupported(
                name,
                format!(
                    "it has more than one index defined like {} of {} ({}); drop all but one before attaching it",
                    pi.1.name,
                    pi.0,
                    matching.join(", ")
                ),
            ));
            return;
        }
    }
    for i in &old.indexes {
        if attached.index(&i.name).is_none() && ancestors.iter().any(|t| t.indexes.iter().any(|pi| inherited_index(&t.name, pi, name, i))) {
            attached.indexes.push(i.clone());
        }
    }
    attached.constraints.sort_by(|x, y| x.name.cmp(&y.name));
    attached.indexes.sort_by(|x, y| x.name.cmp(&y.name));
    out.changes.push(attach_change(b, name, n));
    out.b.tables.insert(name.clone(), attached);
}
