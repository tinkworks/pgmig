//! A diff policy: kinds of change that are never planned ([`skip`]).
//!
//! A change of a skipped kind is left out of the plan and reported ([`Skipped`]), never dropped
//! silently. Leaving a change out can break another one, so a change that depends on a skipped
//! change is skipped too, and reported with the change it depends on ([`Skipped::because`]). A kept
//! change `c` depends on a skipped change `s` when, in the plan graph's terms ([`crate::graph`]):
//!
//! - `c` drops an object `s` releases (`s` would have stopped using it first): skipping a
//!   table's `drop_table` keeps its schema's `drop_schema` out, and skipping a foreign key's
//!   `drop_constraint` keeps the drop of the table it references out;
//! - `c` creates an object `s` drops (a constraint dropped and added again with a new definition:
//!   the add would find the old one), or drops an object `s` creates (the old one would be lost):
//!   a replacement, the drop and the add or create of one constraint (by table and name) or index
//!   (by name), is kept or skipped as a pair. A foreign key dropped and added again around the
//!   index it uses is skipped with that index's replacement, so it is never dropped and left out;
//! - `c` requires or alters an object `s` creates (a column added by a skipped `add_column`; a
//!   detached partition standing alone, which the drops, renames and alterations of its copies of
//!   its parent's indexes and keys, and of its parent's checks and foreign keys, need: with
//!   `detach_partition` skipped they are skipped too);
//!
//! and, for what the graph does not record:
//!
//! - a table whose `drop_table` is skipped stays as it is: the `detach_partition`, the
//!   `drop_constraint` of its foreign keys and the `drop_default` that only cleared the way for the
//!   drop are skipped, so a partition stays attached and the table keeps its foreign keys and defaults.
//!   Such a `drop_default` is skipped only with the table, not by its own kind: the default goes with
//!   the table either way. So is the `drop_constraint` or `drop_index` of what calls a dropped function;
//! - a `drop_default` or `drop_domain_default` that only makes way for a function dropped and created again is skipped
//!   when the default is not set again;
//! - the drop of a constraint, domain check or index is skipped when the add or create of one with the same definition
//!   on the same table or domain is, whatever its name: the old one stays under its old name, so the rows stay
//!   guarded. An index and the constraint that has the same index count as one. It is also skipped when a skipped add
//!   of the same kind there has another definition and uses something dropped and created again (a function, a
//!   generated column that calls it), whether the old one uses it or not: the skipped one can be what replaces it.
//!   And it is skipped when the skipped add calls a function whose create is skipped while the function the old one
//!   calls goes (one given another argument type or name). This can keep one that was to go for good, which is
//!   reported. A skipped drop does not hold back an add under another name, but for a primary key: a table has one;
//! - a constraint, domain check or index that stays holds back what Postgres refuses while it is there. A check,
//!   exclusion constraint, foreign key or index (but a plain btree one, which Postgres builds again) keeps the type of
//!   the columns it uses or references: their `alter_column_type` and `recreate_enum` are skipped, also when it is on
//!   a partition and the change is to its parent, and even where Postgres would take the new type. A type its
//!   definition casts to is not dropped or recreated. A partitioned table's check skips the `attach_partition` of a
//!   table to it or to a partition of it, but not of one attached again with a new bound. A foreign key skips the
//!   `set_table_persistence` that makes the table it references unlogged, or its own logged. Declared rows that a
//!   constraint that stays refuses are not looked at;
//! - the `alter_replica_identity` that resets a table's replica identity before its index is dropped and created
//!   again (or one of another name) is skipped when the one that sets it to that index is: the table keeps its
//!   replica identity;
//! - a foreign key whose `drop_constraint` is skipped keeps the partitions of the table it
//!   references, sub-partitions included: their `drop_table` is skipped, as Postgres refuses it;
//! - with `drop_sequence` skipped, a `drop_column`, `drop_table` or `drop_identity` that would
//!   drop a sequence implicitly (one the column or table owns, an identity's) is skipped, reported
//!   with that sequence's `drop_sequence` as the cause;
//! - a column whose type change is skipped keeps its old type: a constraint added or altered over
//!   the column, an index created over it, and a change ordered against its type (a foreign key
//!   referencing it), is skipped. So are its new default, expression, storage, compression and identity (a
//!   partition's own too), the declared rows inserted or updated with a value for it, and the `attach_partition` of
//!   its table, or of another one to it;
//! - a table whose `set_table_persistence` to logged is skipped takes no new foreign key from another table;
//! - an enum value whose `add_enum_value` (or `rename_enum_value`, by the new label) is skipped
//!   does not exist: a change whose statement names it as a literal of that type
//!   (`'label'::type`, as the server prints a default or a check) is skipped. The match is on
//!   text and conservative: it can skip a change that only mentions the literal;
//! - a table whose `rename_table` is skipped keeps its old name: a change that names the new one
//!   (the table it is about, a partition's parent, a referenced table, a sequence's owner, the
//!   owner a sequence rename follows) is skipped, whatever its kind;
//! - a column whose `rename_column` is skipped keeps its old name, and so does the sequence it owns
//!   when the diff renames that sequence along with the column (a `serial` column's, see
//!   `pgmig_diff::rename`): that `rename_sequence` is skipped, reported with the rename of the table
//!   or column it follows. A `rename_sequence` a hint asks for is its own kind and unaffected;
//! - a type whose `rename_enum`, `rename_domain` or `rename_composite_type` is skipped keeps its old
//!   name: a change whose statement casts to the new one (`::name` or `::schema.name`, as the
//!   server prints a default or a check) is skipped, matched on text like an enum value;
//! - an enum whose `recreate_enum` is skipped keeps its old type and values: the conversions are
//!   part of that one change and go with it, and so do the changes ordered after it on the columns
//!   it converts — their defaults set or dropped, a constraint or index over them, a column added
//!   of the type — which would cast to values the old type may not have;
//! - a skipped `drop_view` or `drop_materialized_view` keeps the objects its definition releases
//!   (a table or column it uses is not dropped), and skips creating or replacing the same object
//!   again and its comments; a skipped `create_view` or `create_materialized_view` skips dependent
//!   views, comments and indexes waiting for it; a skipped `drop_materialized_view` also skips the
//!   explicit `drop_index` and `create_index` changes of its recreation;
//! - a skipped `drop_function` or `drop_procedure` keeps the types its signature releases (they are
//!   not dropped), and skips creating or replacing the same signature again and its comments; a
//!   skipped `create_function`/`create_procedure` skips comments waiting for it;
//!
//! and on one column:
//!
//! - a type change converting `USING`, or from a type the plan drops, the `drop_default` before it
//!   and the `set_default` after it (see `pgmig_diff::add_casts`) go together: skipping one skips
//!   the others;
//! - `rename_not_null` of the constraint a `set_not_null` makes is skipped with it;
//! - a generated column that is dropped and added again frees the name of its `NOT NULL` constraint: with its
//!   `drop_column` skipped, what gives that name to another constraint of the table is skipped (`add_constraint`,
//!   `rename_not_null`, `rename_constraint`, `add_column`), also on a table it is a partition or child of;
//! - `add_identity` needs the column's default dropped and `NOT NULL` set: it is skipped with a
//!   skipped `drop_default` or `set_not_null`;
//! - an identity column cannot take a default or drop `NOT NULL`: `set_default` and
//!   `drop_not_null` are skipped with a skipped `drop_identity`;
//! - a generated column cannot take a default or an identity, or convert its type `USING` an
//!   expression: `set_default`, `add_identity` and such a type change are skipped with a skipped
//!   `drop_expression`;
//! - a primary key column cannot drop `NOT NULL`: `drop_not_null` is skipped with the primary
//!   key's skipped `drop_constraint`;
//! - the lock-safe sequences the [`PlanOptions::not_valid_constraints`] and
//!   [`PlanOptions::set_not_null_via_check`] policies expand an `add_constraint` or a
//!   `set_not_null` change into are planned only after this policy has kept the change (see
//!   `steps` in the crate root): skipping the change leaves out its whole sequence, so a skipped
//!   `VALIDATE` never strands a constraint added `NOT VALID`, and a skipped `set_not_null` never
//!   leaves its temporary check behind.
//!
//! The rule is applied until nothing more is skipped, so what is left always plans and applies.
//!
//! Declared rows (`insert_rows`, `update_row`, `delete_rows`) are skipped with the changes that make
//! their table and columns or an enum value they hold. An `insert_rows` skipped for another change takes its
//! table's `delete_rows` with it: a row replaced under another key is not deleted while its replacement
//! waits. With `insert_rows` itself skipped, the deletes still run. A `delete_rows` skipped for another change
//! takes with it what needs its rows gone, whether or not they are in the way: the `delete_rows` of the tables
//! that its table's foreign keys reference, which would be refused or cascade to the rows that stay (also through a
//! table in between, and by a foreign key whose drop is skipped), and the primary keys, unique and exclusion
//! constraints and unique indexes added to its table or a partition of it. Other rows that need other rows are not looked at: with `insert_rows` skipped, an update to
//! a value only a skipped row has fails on its foreign key, and nothing is applied. Nor are an update to a unique
//! value of a row that stays, or a check, foreign key or `NOT NULL` that such a row breaks. An `update_row` skipped
//! for another change that changes a column of a foreign key takes the same `delete_rows` with it, of the tables that
//! key references (its own table too): the row still references its old parent. With `update_row` itself skipped, the
//! deletes still run.
//!
//! A view, materialized view or routine dropped and created again only because it uses a sequence
//! that a skipped change would have dropped (`pgmig_diff`, "Dependent objects"), or something
//! dropped and created again for that, is not in the way of anything: it is changed in place
//! ([`pgmig_diff::in_place`]), or left alone when it does not change itself. Otherwise each later run
//! would drop and create it again, with its grants lost each time. One replaced only to use the new
//! sequence of the name is left alone too, and one that changes can use the old one, which has the name.
//!
//! A skipped change leaves a difference between the database and the desired state, so every
//! later diff finds it again and reports it as skipped again: with `drop_table` skipped, a table
//! removed from the desired state stays in the database and in every report.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use pgmig_diff::{Change, ChangeKind, CommentTarget, EnumColumnUse};
use pgmig_model::{Constraint, ConstraintKind, Index, QualName, ReplicaIdentity, inherited_index, quote_ident, quote_literal};
use serde::{Deserialize, Serialize};

use crate::graph::{Deps, Object};
use crate::{Continued, Partitions, PlanOptions, deps, is_unsupported, object_deps, statement};

/// A change the policy left out. Serialized as `{"kind", "object", "statement", "because"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skipped {
    pub kind: ChangeKind,
    /// The object, as [`Change::object`] names it.
    pub object: String,
    /// The statement the change would have run; `None` for a change that has none (an
    /// unsupported change).
    pub statement: Option<String>,
    /// `None` when the kind is skipped; otherwise the skipped change this one depends on.
    pub because: Option<Cause>,
}

/// The skipped change another one was skipped for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cause {
    pub kind: ChangeKind,
    pub object: String,
}

impl std::fmt::Display for Skipped {
    /// `drop_table public.old (policy)`, or `drop_schema app (because drop_table app.t is skipped)`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.because {
            None => write!(f, "{} {} (policy)", self.kind, self.object),
            Some(c) => write!(f, "{} {} (because {} {} is skipped)", self.kind, self.object, c.kind, c.object),
        }
    }
}

/// The changes to plan and the ones left out: those of a kind in `kinds`, and those that depend on
/// a change left out (see the module doc). Both keep the order of `changes`; statements are
/// printed as `opts` says.
pub fn skip(changes: &[Change], kinds: &BTreeSet<ChangeKind>, opts: &PlanOptions) -> (Vec<Change>, Vec<Skipped>) {
    let mut changes = changes.to_vec();
    if kinds.is_empty() {
        return (changes, Vec::new());
    }
    loop {
        let skipped = left_out(&changes, kinds, opts);
        let needless = needless_recreations(&changes, &skipped);
        if needless.is_empty() {
            let mut kept = Vec::new();
            let mut out = Vec::new();
            for (change, skip) in changes.into_iter().zip(skipped) {
                match skip {
                    None => kept.push(change),
                    Some(skip) => out.push(skip),
                }
            }
            return (kept, out);
        }
        // Asked again, as a change in place can be of a skipped kind too. Each round has fewer
        // recreations, so this ends.
        changes = without_recreations(changes, needless);
    }
}

/// For each of `changes`, how [`skip`] reports it when it is left out.
fn left_out(changes: &[Change], kinds: &BTreeSet<ChangeKind>, opts: &PlanOptions) -> Vec<Option<Skipped>> {
    let partitions = Partitions::of(changes);
    let continued = Continued::of(changes);
    let mut deps: Vec<Deps> = changes.iter().map(|c| deps(c, &partitions, &continued)).collect();
    // The name of a sequence that goes on from one of the same name: with the new one skipped, the old
    // one has it.
    let named: BTreeSet<Object> = changes.iter().flat_map(sequence_drops).cloned().map(Object::Sequence).collect();
    for (_, d) in changes.iter().zip(&mut deps).filter(|(c, _)| makes_view_or_routine(c)) {
        d.requires.retain(|o| !named.contains(o));
    }
    let statements: Vec<Option<String>> = changes.iter().map(|c| (!is_unsupported(c, opts)).then(|| statement(c, opts))).collect();
    let remade = remade(changes, &deps);
    let cause = |j: usize| Cause { kind: changes[j].kind(), object: changes[j].object() };
    // For each change: None (kept), or Some(None) (skipped by kind), or Some(Some(cause)).
    let mut skipped: Vec<Option<Option<Cause>>> =
        changes.iter().map(|c| (kinds.contains(&c.kind()) && !clears_way(c, changes)).then_some(None)).collect();
    // A sequence Postgres drops with a column, a table or an identity is dropped all the same.
    if kinds.contains(&ChangeKind::DropSequence) {
        for (i, change) in changes.iter().enumerate() {
            if skipped[i].is_none()
                && let Some(seq) = implicit_sequence_drops(change).first()
            {
                skipped[i] = Some(Some(Cause { kind: ChangeKind::DropSequence, object: seq.to_string() }));
            }
        }
    }
    let mut work: Vec<usize> = (0..changes.len()).filter(|&i| skipped[i].is_some()).collect();
    while !work.is_empty() {
        while let Some(s) = work.pop() {
            for c in 0..changes.len() {
                if skipped[c].is_none()
                    && (depends(&changes[c], &deps[c], statements[c].as_deref(), &changes[s], &deps[s], &remade)
                        || in_the_way(&changes[s], &changes[c], &partitions.rebound)
                        || moves_default(&changes[c], &changes[s], changes)
                        || deletes_without_insert(&changes[c], &changes[s], &skipped[s]))
                {
                    skipped[c] = Some(Some(cause(s)));
                    work.push(c);
                }
            }
        }
        let is_skipped: Vec<bool> = skipped.iter().map(Option::is_some).collect();
        for (c, s) in kept_for_functions(changes, &deps, &is_skipped) {
            skipped[c] = Some(Some(cause(s)));
            work.push(c);
        }
        for (c, s) in kept_for_rows(changes, &skipped) {
            if skipped[c].is_none() {
                skipped[c] = Some(Some(cause(s)));
                work.push(c);
            }
        }
    }
    let report = |((change, skip), statement): ((&Change, Option<Option<Cause>>), Option<String>)| {
        skip.map(|because| Skipped { kind: change.kind(), object: change.object(), statement, because })
    };
    changes.iter().zip(skipped).zip(statements).map(report).collect()
}

/// A view, materialized view or routine that is dropped and created again, or replaced, without need.
struct Needless {
    /// The indices of its drop and its create; both that of its replacement.
    drop: usize,
    create: usize,
    /// What changes it in place.
    in_place: Vec<Change>,
}

/// The recreations of `changes` that were only there for a sequence whose drop is `skipped`, or for
/// one another (see the module doc).
fn needless_recreations(changes: &[Change], skipped: &[Option<Skipped>]) -> Vec<Needless> {
    // What was to go and stays.
    let mut stays: BTreeSet<Object> = BTreeSet::new();
    let mut goes: BTreeSet<Object> = BTreeSet::new();
    for (change, skip) in changes.iter().zip(skipped) {
        let sequences = sequence_drops(change).iter().cloned().map(Object::Sequence);
        if skip.is_some() { stays.extend(sequences) } else { goes.extend(sequences) }
    }
    if stays.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // Those only replaced to use a new sequence.
    for (i, change) in changes.iter().enumerate() {
        let (from, to) = match change {
            Change::ReplaceView { from, to } => (Change::DropView(from.clone()), Change::CreateView(to.clone())),
            Change::ReplaceFunction { from, to } => (Change::DropFunction(from.clone()), Change::CreateFunction(to.clone())),
            Change::ReplaceProcedure { from, to } => (Change::DropProcedure(from.clone()), Change::CreateProcedure(to.clone())),
            _ => continue,
        };
        let used = object_deps(&from).releases;
        let Some(mut in_place) = pgmig_diff::in_place(&from, &to) else { continue };
        // Its comment is a change of its own already.
        in_place.retain(|c| !matches!(c, Change::SetComment { .. }));
        let same = in_place.iter().all(|c| matches!(c, Change::AlterViewOptions { .. }));
        if same && used.iter().any(|o| stays.contains(o)) && !used.iter().any(|o| goes.contains(o)) {
            out.push(Needless { drop: i, create: i, in_place });
        }
    }
    let kept: Vec<usize> = (0..changes.len()).filter(|&i| skipped[i].is_none()).collect();
    let left: Vec<Change> = kept.iter().map(|&i| changes[i].clone()).collect();
    let (partitions, continued) = (Partitions::of(&left), Continued::of(&left));
    let deps: Vec<Deps> = left.iter().map(|c| deps(c, &partitions, &continued)).collect();
    let mut recreations: Vec<(usize, usize, Vec<Change>)> = Vec::new();
    for (d, drop) in left.iter().enumerate() {
        if let Some((c, in_place)) = left.iter().enumerate().find_map(|(c, create)| Some((c, pgmig_diff::in_place(drop, create)?))) {
            recreations.push((d, c, in_place));
        }
    }
    let mut droppers: BTreeMap<&Object, BTreeSet<usize>> = BTreeMap::new();
    for (i, d) in deps.iter().enumerate() {
        d.drops.iter().for_each(|o| {
            droppers.entry(o).or_default().insert(i);
        });
    }
    loop {
        let needless = recreations.iter().position(|(d, _, _)| {
            let used = &deps[*d].releases;
            let goes = |o: &Object| droppers.get(o).is_some_and(|by| by.iter().any(|i| i != d));
            used.iter().any(|o| stays.contains(o)) && !used.iter().any(goes)
        });
        let Some(found) = needless else { return out };
        let (d, c, in_place) = recreations.remove(found);
        for o in &deps[d].drops {
            if let Some(by) = droppers.get_mut(o) {
                by.remove(&d);
            }
        }
        stays.extend(deps[d].drops.iter().cloned());
        out.push(Needless { drop: kept[d], create: kept[c], in_place });
    }
}

/// `changes` with each of `needless` changed in place, where its drop was.
fn without_recreations(changes: Vec<Change>, needless: Vec<Needless>) -> Vec<Change> {
    let mut gone: BTreeSet<usize> = needless.iter().map(|n| n.create).collect();
    for n in &needless {
        gone.extend((0..changes.len()).filter(|&i| comes_with(&changes[i], &changes[n.drop])));
    }
    let mut in_place: BTreeMap<usize, Vec<Change>> = needless.into_iter().map(|n| (n.drop, n.in_place)).collect();
    let mut out = Vec::new();
    for (i, change) in changes.into_iter().enumerate() {
        match in_place.remove(&i) {
            Some(instead) => out.extend(instead),
            None if gone.contains(&i) => {}
            None => out.push(change),
        }
    }
    out
}

/// Whether `c` is a comment or index of the object `drop` drops: made again with it.
fn comes_with(c: &Change, drop: &Change) -> bool {
    match (drop, c) {
        (Change::DropView(v), Change::SetComment { target: CommentTarget::View(name), .. }) => v.name == *name,
        (
            Change::DropMaterializedView(m),
            Change::SetComment { target: CommentTarget::MaterializedView(name) | CommentTarget::Index { table: name, .. }, .. }
            | Change::CreateIndex { table: name, .. }
            | Change::DropIndex { table: name, .. },
        ) => m.name == *name,
        (Change::DropFunction(r), Change::SetComment { target: CommentTarget::Function(id), .. })
        | (Change::DropProcedure(r), Change::SetComment { target: CommentTarget::Procedure(id), .. }) => r.id() == *id,
        _ => false,
    }
}

/// Whether `c` drops a default of a table that `changes` drop, or a check or index of one that calls a function:
/// it goes with the table whether or not its kind is skipped, so it is not skipped by its kind, only with the table.
fn clears_way(c: &Change, changes: &[Change]) -> bool {
    let of = match c {
        Change::DropDefault { table, .. } => table,
        Change::DropConstraint { table, constraint, .. } if !constraint.functions.is_empty() => table,
        Change::DropIndex { table, index } if !index.functions.is_empty() => table,
        _ => return false,
    };
    changes.iter().any(|d| matches!(d, Change::DropTable { table: dropped, .. } if dropped.name == *of))
}

/// The sequences Postgres drops with `c` without a `DROP SEQUENCE`: those a dropped column or
/// table owns, and a dropped identity's.
fn implicit_sequence_drops(c: &Change) -> &[QualName] {
    match c {
        Change::DropColumn { owned_sequences, .. } | Change::DropTable { owned_sequences, .. } => owned_sequences,
        Change::DropIdentity { sequence, .. } => std::slice::from_ref(sequence),
        _ => &[],
    }
}

/// The sequences `c` drops, with a `DROP SEQUENCE` or without.
fn sequence_drops(c: &Change) -> &[QualName] {
    match c {
        Change::DropSequence(s) => std::slice::from_ref(&s.name),
        _ => implicit_sequence_drops(c),
    }
}

/// Whether `c` creates or replaces a view, materialized view or routine.
fn makes_view_or_routine(c: &Change) -> bool {
    use Change::*;
    matches!(
        c,
        CreateView(_)
            | ReplaceView { .. }
            | CreateMaterializedView(_)
            | CreateFunction(_)
            | ReplaceFunction { .. }
            | CreateProcedure(_)
            | ReplaceProcedure { .. }
    )
}

/// The routines, columns, constraints and indexes that `changes` drop and create again under the same name.
fn remade(changes: &[Change], deps: &[Deps]) -> BTreeSet<Object> {
    use Change::*;
    let (mut dropped, mut created) = (BTreeSet::new(), BTreeSet::new());
    for (change, d) in changes.iter().zip(deps) {
        match change {
            DropFunction(_) | DropProcedure(_) | DropColumn { .. } | DropConstraint { .. } | DropIndex { .. } => dropped.extend(&d.drops),
            CreateFunction(_) | CreateProcedure(_) | AddColumn { .. } | AddConstraint { .. } | CreateIndex { .. } => {
                created.extend(&d.creates);
            }
            _ => {}
        }
    }
    dropped.intersection(&created).map(|o| (*o).clone()).collect()
}

/// The kept drops, each with a skipped add of the same kind ([`same_kind`]), where the add calls a function whose
/// create is skipped and the drop's goes in the same plan: a function given another argument type or name.
fn kept_for_functions(changes: &[Change], deps: &[Deps], skipped: &[bool]) -> Vec<(usize, usize)> {
    use Change::*;
    let (mut created, mut dropped) = (BTreeSet::new(), BTreeSet::new());
    for ((change, d), skipped) in changes.iter().zip(deps).zip(skipped) {
        match change {
            CreateFunction(_) | CreateProcedure(_) if *skipped => created.extend(d.creates.iter().cloned()),
            DropFunction(_) | DropProcedure(_) => dropped.extend(d.drops.iter().cloned()),
            _ => {}
        }
    }
    if created.is_empty() || dropped.is_empty() {
        return Vec::new();
    }
    let adds: Vec<usize> = (0..changes.len()).filter(|&s| skipped[s] && uses_any(&deps[s].requires, &created)).collect();
    let drops = (0..changes.len()).filter(|&c| !skipped[c] && uses_any(&deps[c].releases, &dropped));
    drops.filter_map(|c| Some((c, *adds.iter().find(|&&s| same_kind(&changes[s], &changes[c]))?))).collect()
}

/// Whether `s` drops and `c` adds a primary key of one table, which can have only one.
fn second_primary_key(c: &Change, s: &Change) -> bool {
    matches!((c, s), (Change::AddConstraint { table, constraint: new }, Change::DropConstraint { table: t, constraint: old, .. })
        if table == t && new.kind == ConstraintKind::PrimaryKey && old.kind == ConstraintKind::PrimaryKey)
}

/// Whether `c` deletes rows of a table whose insert `s` is skipped for another change (`cause`, as
/// [`left_out`] keeps it): the rows it inserts can be the deleted ones under new keys.
fn deletes_without_insert(c: &Change, s: &Change, cause: &Option<Option<Cause>>) -> bool {
    matches!(
        (c, s, cause),
        (Change::DeleteRows { table, .. }, Change::InsertRows { table: t, .. }, Some(Some(_))) if table == t
    )
}

/// The kept changes that need the rows gone of a `delete_rows`, or moved of an `update_row`, skipped for another
/// change (`skipped`, as [`left_out`] keeps it), each with that change: the deletes from the tables those rows
/// reference, refused or cascading to them, and for a delete what makes rows of their table unique.
fn kept_for_rows(changes: &[Change], skipped: &[Option<Option<Cause>>]) -> Vec<(usize, usize)> {
    use Change::*;
    let mut out = Vec::new();
    for (s, change) in changes.iter().enumerate() {
        let (DeleteRows { table, partitions, .. } | UpdateRow { table, partitions, .. }, Some(Some(_))) = (change, &skipped[s]) else {
            continue;
        };
        let deletes = matches!(change, DeleteRows { .. });
        let holds_rows = |t: &QualName| deletes && (t == table || partitions.contains(t));
        let kept = tables_with_kept_rows(change, changes, skipped);
        let needs_them_gone = |c: &Change| match c {
            DeleteRows { table: t, .. } => kept.contains(t),
            AddConstraint { table: t, constraint } => {
                holds_rows(t) && matches!(constraint.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion)
            }
            CreateIndex { table: t, index, .. } => index.unique && holds_rows(t),
            _ => false,
        };
        out.extend((0..changes.len()).filter(|&c| skipped[c].is_none() && needs_them_gone(&changes[c])).map(|c| (c, s)));
    }
    out
}

/// The tables that the rows of the skipped `change`, a delete or an update, keep a row of: those of the desired
/// state's foreign keys, and those that a foreign key whose drop is skipped references, from its table or, by a
/// cascade, from one of them.
fn tables_with_kept_rows<'a>(change: &'a Change, changes: &'a [Change], skipped: &[Option<Option<Cause>>]) -> BTreeSet<&'a QualName> {
    let (Change::DeleteRows { table, references, partitions, through_dropped, .. }
    | Change::UpdateRow { table, references, partitions, through_dropped, .. }) = change
    else {
        return BTreeSet::new();
    };
    // An update that changes no column of the foreign key does not have its table here: the row stays where it was.
    let moves = |to: &QualName| matches!(change, Change::DeleteRows { .. }) || through_dropped.iter().any(|t| t.table == *to);
    let stay = changes.iter().zip(skipped).filter(|(_, skip)| skip.is_some()).flat_map(|(c, _)| pgmig_diff::dropped_foreign_keys(c));
    let stay: Vec<(&QualName, &Constraint)> = stay.collect();
    let mut kept: BTreeSet<&QualName> = references.iter().collect();
    loop {
        let before = kept.len();
        for (from, key) in &stay {
            let Some(to) = key.references.as_ref().map(|r| &r.table) else { continue };
            let own = *from == table || partitions.contains(from);
            if (own && moves(to)) || (pgmig_diff::deletes_cascade(key) && kept.contains(from)) {
                kept.insert(to);
                kept.extend(through_dropped.iter().filter(|t| t.table == *to).flat_map(|t| &t.references));
            }
        }
        if kept.len() == before {
            return kept;
        }
    }
}

/// Whether Postgres refuses `c` while what `s` leaves in place is there: a constraint, domain check or index not
/// dropped, or a column not given its new type (see the module doc). `rebound` are the partitions
/// attached again with a new bound: they have their parent's checks and columns already.
fn in_the_way(s: &Change, c: &Change, rebound: &BTreeSet<&QualName>) -> bool {
    use Change::*;
    let attaches_under = |t: &QualName| {
        matches!(c, AttachPartition { table, partition_of, ancestors, .. }
            if !rebound.contains(table) && (partition_of.parent == *t || ancestors.contains(t)))
    };
    match s {
        DropConstraint { table, constraint, .. } => match constraint.kind {
            // Built again with the column's new type.
            ConstraintKind::PrimaryKey | ConstraintKind::Unique => false,
            ConstraintKind::Check => {
                attaches_under(table) || converts(c, table, &among(&constraint.columns)) || replaces_type_in(c, &constraint.definition)
            }
            // Its columns are those of its keys alone, without what an expression or the predicate uses.
            ConstraintKind::Exclusion => {
                let used = |column: &str| constraint.columns.iter().any(|c| c == column) || mentions_column(&constraint.definition, column);
                converts(c, table, &used) || replaces_type_in(c, &constraint.definition)
            }
            ConstraintKind::ForeignKey => {
                converts(c, table, &among(&constraint.columns))
                    || constraint
                        .references
                        .as_ref()
                        .is_some_and(|r| converts(c, &r.table, &among(&r.columns)) || unlogs(c, table, &r.table))
            }
        },
        DropDomainConstraint { constraint, .. } => replaces_type_in(c, &constraint.definition),
        DropIndex { table, index } if !is_plain(index) => {
            converts(c, table, &among(&index.columns)) || replaces_type_in(c, &index.definition)
        }
        AlterColumnType { table, column, partitions, .. } => match c {
            AttachPartition { table: t, columns, .. } => columns.contains(column) && (t == table || attaches_under(table)),
            // What is only valid for the new type.
            SetDefault { table: t, column: c, .. }
            | SetExpression { table: t, column: c, .. }
            | SetColumnStorage { table: t, column: c, .. }
            | SetColumnCompression { table: t, column: c, .. }
            | AddIdentity { table: t, column: c, .. } => c == column && (t == table || partitions.contains(t)),
            InsertRows { table: t, columns, .. } => columns.contains(column) && (t == table || partitions.contains(t)),
            UpdateRow { table: t, key, set, .. } => {
                key.iter().chain(set).any(|v| v.column == *column) && (t == table || partitions.contains(t))
            }
            _ => false,
        },
        // A foreign key of a logged table cannot reference a table that stays unlogged.
        SetTablePersistence { table, unlogged: false } => {
            matches!(c, AddConstraint { table: t, constraint } if t != table && constraint.references.as_ref().is_some_and(|r| r.table == *table))
        }
        _ => false,
    }
}

/// Whether `c` gives a column of `table` that is `used` another type, its own or with a table it is a partition of.
fn converts(c: &Change, table: &QualName, used: &dyn Fn(&str) -> bool) -> bool {
    match c {
        Change::AlterColumnType { table: t, column, partitions, .. } => used(column) && (t == table || partitions.contains(table)),
        Change::RecreateEnum { columns: converted, .. } => converted.iter().any(|u| u.table == *table && used(&u.column)),
        _ => false,
    }
}

/// Whether a name is one of `columns`, for [`converts`].
fn among(columns: &[String]) -> impl Fn(&str) -> bool {
    |column| columns.iter().any(|c| c == column)
}

/// Whether `definition` holds `column` as a name, as the server prints it. Conservative like [`mentions_label`].
fn mentions_column(definition: &str, column: &str) -> bool {
    let name = quote_ident(column);
    let part = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '"';
    definition
        .match_indices(name.as_str())
        .any(|(i, _)| !definition[..i].ends_with(part) && !definition[i + name.len()..].starts_with(part))
}

/// Whether `c` drops a type, or puts another in its place, that `definition` casts to.
fn replaces_type_in(c: &Change, definition: &str) -> bool {
    match c {
        Change::RecreateEnum { name, .. } => mentions_type(definition, name),
        Change::DropEnum(t) => mentions_type(definition, &t.name),
        Change::DropDomain(t) => mentions_type(definition, &t.name),
        Change::DropCompositeType(t) => mentions_type(definition, &t.name),
        _ => false,
    }
}

/// Whether `c` makes the persistence of `table`, or of the table `referenced` by a foreign key of it, one that
/// Postgres refuses for the two: a logged table cannot reference an unlogged one.
fn unlogs(c: &Change, table: &QualName, referenced: &QualName) -> bool {
    let Change::SetTablePersistence { table: t, unlogged } = c else { return false };
    table != referenced && t == if *unlogged { referenced } else { table }
}

/// Whether Postgres builds `index` again for any other type of its columns: a btree index of columns alone, with no
/// expression, predicate or operator class. Conservative: read from the definition's text.
fn is_plain(index: &Index) -> bool {
    let Some((_, rest)) = index.definition.split_once(" USING ") else { return false };
    let nested = rest.chars().scan(0, |depth, ch| {
        *depth += i32::from(ch == '(') - i32::from(ch == ')');
        Some(*depth)
    });
    rest.starts_with("btree ") && !rest.contains(" WHERE ") && !rest.contains("_ops") && nested.max().unwrap_or(0) < 2
}

/// Whether kept change `c` (printed as `statement`) cannot run without skipped change `s`. `remade` is what the
/// changes drop and create again ([`remade`]).
fn depends(c: &Change, cd: &Deps, statement: Option<&str>, s: &Change, sd: &Deps, remade: &BTreeSet<Object>) -> bool {
    let meets = |a: &[Object], b: &[Object]| a.iter().any(|o| b.contains(o));
    if meets(&cd.drops, &sd.releases)
        || meets(&cd.creates, &sd.drops)
        || meets(&cd.drops, &sd.creates)
        || meets(&cd.requires, &sd.creates)
        || meets(&cd.alters, &sd.creates)
        || adds_again(s, c)
        || second_primary_key(c, s)
        || (same_kind(s, c) && uses_any(&sd.requires, remade))
    {
        return true;
    }
    match s {
        // A table not dropped: what only cleared the way for its drop waits with it.
        Change::DropTable { table: kept, .. } if matches!(c, Change::DetachPartition { table, .. } | Change::DropConstraint { table, .. } | Change::DropIndex { table, .. } | Change::DropDefault { table, .. } if *table == kept.name) =>
        {
            return true;
        }
        // A foreign key not dropped: Postgres refuses to drop a partition of the table it references.
        Change::DropConstraint { constraint, .. }
            if matches!(c, Change::DropTable { ancestors, .. }
                if constraint.references.as_ref().is_some_and(|r| ancestors.contains(&r.table))) =>
        {
            return true;
        }
        // A column keeping its old type: what is defined for the new one waits with the change.
        Change::AlterColumnType { table, column, .. } => {
            let column_type = Object::ColumnType(table.clone(), column.clone());
            let col = Object::Column(table.clone(), column.clone());
            let uses = |o: &Object| cd.alters.contains(o) || cd.requires.contains(o);
            let constraint = matches!(c, Change::AddConstraint { .. } | Change::AlterConstraint { .. } | Change::CreateIndex { .. });
            if (!matches!(c, Change::DropConstraint { .. }) && uses(&column_type)) || (constraint && uses(&col)) {
                return true;
            }
        }
        // A column not dropped keeps the name of its `NOT NULL`.
        Change::DropColumn { not_null_names, .. }
            if not_null_names.iter().any(|h| cd.creates.contains(&Object::Constraint(h.table.clone(), h.name.clone()))) =>
        {
            return true;
        }
        // A domain's default not set again after its function is made again: it stays.
        Change::SetDomainDefault { name, .. } if matches!(c, Change::DropDomainDefault { name: n, functions } if n == name && !functions.is_empty()) =>
        {
            return true;
        }
        // A replica identity not set to its index again, or to the one that replaces it: it is not reset before the
        // index goes.
        Change::AlterReplicaIdentity { table, from: ReplicaIdentity::Default, to: ReplicaIdentity::Index(_) } if matches!(c, Change::AlterReplicaIdentity { table: t, from: ReplicaIdentity::Index(_), to: ReplicaIdentity::Default } if t == table) =>
        {
            return true;
        }
        // An identity not dropped keeps its sequence, whose name the new one may need.
        Change::DropIdentity { sequence, .. } if matches!(c, Change::CreateSequence(new) if new.name == *sequence) => return true,
        // An enum value not added (or not renamed): what names it as a literal waits with it.
        Change::AddEnumValue { name, value: label, .. } | Change::RenameEnumValue { name, to: label, .. }
            if statement.is_some_and(|st| mentions_label(st, name, label)) || names_value(c, label) =>
        {
            return true;
        }
        // A table not renamed: whatever names its new name waits with the rename.
        Change::RenameTable { from, to } if tables_named(c).contains(&&QualName::new(from.schema.clone(), to.clone())) => return true,
        // A column not renamed: the rename of its sequence that came with it waits too.
        Change::RenameColumn { table, to, .. } if matches!(c, Change::RenameSequence { follows: Some(o), .. } if o.table == *table && o.column == *to) =>
        {
            return true;
        }
        // An enum not recreated: what is ordered after the conversion on its columns waits with it.
        Change::RecreateEnum { name, columns, .. } if uses_converted(c, statement, name, columns) => {
            return true;
        }
        // A type not renamed: whatever casts to its new name waits with the rename.
        Change::RenameEnum { from, to } | Change::RenameDomain { from, to } | Change::RenameCompositeType { from, to }
            if statement.is_some_and(|st| mentions_type(st, &QualName::new(from.schema.clone(), to.clone()))) =>
        {
            return true;
        }
        // A materialized view not dropped: the explicit index drops of a recreation would drop
        // its indexes while the view stays.
        Change::DropMaterializedView(mv) if matches!(c, Change::DropIndex { table, .. } if table == &mv.name) => {
            return true;
        }
        _ => {}
    }
    let (Some(at), Some(sat)) = (column_of(c), column_of(s)) else {
        return primary_key_columns(s).is_some_and(|(t, cols)| match c {
            Change::DropNotNull { table, column, .. } => table == t && cols.contains(column),
            _ => false,
        });
    };
    if at != sat {
        return false;
    }
    use Change::*;
    match (s, c) {
        // A default that calls a function dropped and created again: with one not set again, it stays.
        (SetDefault { .. }, DropDefault { functions, .. }) => !functions.is_empty(),
        (DropDefault { .. } | SetNotNull { .. }, AddIdentity { .. }) => true,
        // The constraint that `SET NOT NULL` would have made.
        (SetNotNull { .. }, RenameNotNull { .. }) => true,
        (DropIdentity { .. }, SetDefault { .. } | DropNotNull { .. }) => true,
        (DropExpression { .. }, SetDefault { .. } | AddIdentity { .. } | AlterColumnType { using: Some(_), .. }) => true,
        _ => false,
    }
}

/// Whether one of `x` and `y` is a type change that `pgmig_diff::add_casts` moves the column's
/// default around (it converts `USING`, or `changes` drop the old type), and the other drops or sets
/// that default.
fn moves_default(x: &Change, y: &Change, changes: &[Change]) -> bool {
    use Change::{AlterColumnType, DropDefault, SetDefault};
    let ((AlterColumnType { table, column, using, old_type_ref, .. }, other)
    | (other, AlterColumnType { table, column, using, old_type_ref, .. })) = (x, y)
    else {
        return false;
    };
    let (DropDefault { table: t, column: c, .. } | SetDefault { table: t, column: c, .. }) = other else { return false };
    let dropped = |name: &QualName| {
        changes.iter().any(|d| match d {
            Change::DropEnum(e) => e.name == *name,
            Change::DropDomain(d) => d.name == *name,
            Change::DropCompositeType(c) => c.name == *name,
            _ => false,
        })
    };
    t == table && c == column && (using.is_some() || old_type_ref.as_ref().is_some_and(dropped))
}

/// Whether `add` makes the constraint, domain check or index that `drop` drops again under any name, or the
/// index of a constraint on its own (or the reverse). `NOT VALID` and deferrability make no difference: the old
/// one guards the rows better than none.
fn adds_again(add: &Change, drop: &Change) -> bool {
    use Change::*;
    let valid = |definition: &str| definition.trim_end_matches(" NOT VALID").to_owned();
    match (add, drop) {
        (AddDomainConstraint { domain: d, constraint: new }, DropDomainConstraint { domain, constraint: old }) => {
            d == domain && valid(&new.definition) == valid(&old.definition)
        }
        (AddConstraint { table: t, constraint: new }, DropConstraint { table, constraint: old, .. })
            if t == table
                && new.kind == old.kind
                && valid(&new.definition_without_deferrability()) == valid(&old.definition_without_deferrability()) =>
        {
            true
        }
        _ => match (index_added(add), index_dropped(drop)) {
            (Some((t, new)), Some((table, old))) => t == table && inherited_index(t, &new, table, &old),
            _ => false,
        },
    }
}

/// Whether `add` adds what `drop` drops from the same table or domain: a constraint of the same kind, a domain
/// check, or an index, a primary key's or unique constraint's included. When `add` uses something dropped and
/// created again, it can be what replaces `drop`: with a definition the server prints differently (a cast to the
/// function's new return type), or an edited one, which only now uses it.
fn same_kind(add: &Change, drop: &Change) -> bool {
    use Change::*;
    match (add, drop) {
        (AddDomainConstraint { domain: d, .. }, DropDomainConstraint { domain, .. }) => d == domain,
        (AddConstraint { table: t, constraint: new }, DropConstraint { table, constraint: old, .. }) if new.kind == old.kind => t == table,
        _ => match (index_added(add), index_dropped(drop)) {
            (Some((t, _)), Some((table, _))) => t == table,
            _ => false,
        },
    }
}

fn uses_any(objects: &[Object], of: &BTreeSet<Object>) -> bool {
    objects.iter().any(|o| of.contains(o))
}

/// The index that `c` creates, with its table: a primary key's or unique constraint's included.
fn index_added(c: &Change) -> Option<(&QualName, Cow<'_, Index>)> {
    match c {
        Change::CreateIndex { table, index, .. } => Some((table, Cow::Borrowed(index))),
        Change::AddConstraint { table, constraint } => Some((table, Cow::Owned(index_of(constraint)?))),
        _ => None,
    }
}

/// The index that `c` drops, as [`index_added`].
fn index_dropped(c: &Change) -> Option<(&QualName, Cow<'_, Index>)> {
    match c {
        Change::DropIndex { table, index } => Some((table, Cow::Borrowed(index))),
        Change::DropConstraint { table, constraint, .. } => Some((table, Cow::Owned(index_of(constraint)?))),
        _ => None,
    }
}

/// The index of a primary key or unique constraint.
fn index_of(constraint: &Constraint) -> Option<Index> {
    Some(Index {
        name: constraint.name.clone(),
        definition: constraint.index_definition.clone()?,
        unique: true,
        columns: constraint.columns.clone(),
        comment: None,
        on_partitioned_table: constraint.on_partitioned_table,
        functions: Vec::new(),
    })
}

/// Whether `c` (printed as `statement`) is ordered after a [`Change::RecreateEnum`] of `name` on
/// one of the `columns` it converts: their defaults, a column added of the type, and a constraint
/// or index over a converted column or casting to the type (see the module doc).
fn uses_converted(c: &Change, statement: Option<&str>, name: &QualName, columns: &[EnumColumnUse]) -> bool {
    let converted =
        |table: &QualName, cols: &[String]| columns.iter().any(|u| &u.table == table && cols.iter().any(|col| col == &u.column));
    use Change::*;
    match c {
        SetDefault { table, column, .. } | DropDefault { table, column, .. } => {
            columns.iter().any(|u| &u.table == table && &u.column == column)
        }
        AddColumn { column, .. } => column.type_ref.as_ref() == Some(name),
        AddConstraint { table, constraint } | AlterConstraint { table, to: constraint } => {
            converted(table, &constraint.columns) || statement.is_some_and(|st| mentions_type(st, name))
        }
        CreateIndex { table, index, partitions, .. } => {
            converted(table, &index.columns)
                || statement.is_some_and(|st| mentions_type(st, name))
                || partitions.iter().any(|p| converted(&p.table, &p.index.columns) || mentions_type(&p.index.definition, name))
        }
        _ => false,
    }
}

/// Whether `statement` holds `label` as a literal of enum `name`, the way the server prints it
/// (`'label'::name` or `'label'::schema.name`). Conservative: a statement can match without
/// needing the value (the text inside a comment or a string), and it is then skipped too; an
/// array literal (`'{label}'::name[]`) does not match.
fn mentions_label(statement: &str, name: &QualName, label: &str) -> bool {
    let literal = format!("{}::", quote_literal(label));
    let bare = quote_ident(&name.name);
    let qualified = format!("{}.{bare}", quote_ident(&name.schema));
    statement.match_indices(&literal).any(|(i, _)| {
        let rest = &statement[i + literal.len()..];
        [&bare, &qualified].iter().any(|n| {
            rest.strip_prefix(n.as_str()).is_some_and(|after| !after.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$'))
        })
    })
}

/// Whether `c` writes `text` to a declared row, or finds rows by it. Conservative: the column may
/// not be of the enum.
fn names_value(c: &Change, text: &str) -> bool {
    match c {
        Change::InsertRows { rows, .. } => rows.iter().flatten().flatten().any(|v| v == text),
        Change::UpdateRow { key, set, .. } => key.iter().chain(set).any(|v| v.value.as_deref() == Some(text)),
        Change::DeleteRows { keys, .. } => keys.iter().flatten().flatten().any(|v| v == text),
        _ => false,
    }
}

/// Whether `statement` casts to type `name` the way the server prints it (`::name`,
/// `::schema.name`, also `::name[]`). Conservative like [`mentions_label`].
fn mentions_type(statement: &str, name: &QualName) -> bool {
    let bare = quote_ident(&name.name);
    let qualified = format!("{}.{bare}", quote_ident(&name.schema));
    statement.match_indices("::").any(|(i, _)| {
        let rest = &statement[i + 2..];
        [&bare, &qualified].iter().any(|n| {
            rest.strip_prefix(n.as_str()).is_some_and(|after| !after.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$'))
        })
    })
}

/// The tables a change names: the one it is about, a partition's parent, a referenced table, the
/// owner of a sequence (also the one a sequence rename follows).
fn tables_named(c: &Change) -> Vec<&QualName> {
    use Change::*;
    fn references(k: &pgmig_model::Constraint) -> Option<&QualName> {
        k.references.as_ref().map(|r| &r.table)
    }
    match c {
        CreateTable(t) => {
            let mut out = vec![&t.name];
            out.extend(t.partition_of.as_ref().map(|p| &p.parent));
            out.extend(t.constraints.iter().filter_map(references));
            out
        }
        DropTable { table, .. } => vec![&table.name],
        AddColumn { table, .. }
        | DropColumn { table, .. }
        | AlterColumnType { table, .. }
        | SetNotNull { table, .. }
        | DropNotNull { table, .. }
        | SetDefault { table, .. }
        | DropDefault { table, .. }
        | SetColumnStorage { table, .. }
        | SetColumnCompression { table, .. }
        | SetExpression { table, .. }
        | DropExpression { table, .. }
        | UnsupportedGeneratedChange { table, .. }
        | SetTablePersistence { table, .. }
        | AlterTableOptions { table, .. }
        | AlterReplicaIdentity { table, .. }
        | AddIdentity { table, .. }
        | AlterIdentity { table, .. }
        | DropIdentity { table, .. }
        | RenameConstraint { table, .. }
        | RenameNotNull { table, .. }
        | CreateIndex { table, .. }
        | DropIndex { table, .. }
        | RenameColumn { table, .. }
        | InsertRows { table, .. }
        | UpdateRow { table, .. }
        | DeleteRows { table, .. }
        | RenameIndex { table, .. } => vec![table],
        AddConstraint { table, constraint } | DropConstraint { table, constraint, .. } | AlterConstraint { table, to: constraint } => {
            let mut out = vec![table];
            out.extend(references(constraint));
            out
        }
        DetachPartition { table, parent, .. } => vec![table, parent],
        AttachPartition { table, partition_of, .. } => vec![table, &partition_of.parent],
        UnsupportedPartitionChange { name, .. } => vec![name],
        CreateSequence(s) | DropSequence(s) | AlterSequence { to: s, .. } => s.owned_by.iter().map(|o| &o.table).collect(),
        RenameSequence { follows, .. } => follows.iter().map(|o| &o.table).collect(),
        SetSequenceOwner { owned_by, old, .. } => owned_by.iter().chain(old).map(|o| &o.table).collect(),
        RenameTable { from, .. } => vec![from],
        RecreateEnum { columns, .. } => columns.iter().map(|c| &c.table).collect(),
        CreateView(v) | DropView(v) => v.dependencies.iter().map(|d| &d.name).collect(),
        ReplaceView { to, .. } => to.dependencies.iter().map(|d| &d.name).collect(),
        CreateMaterializedView(m) | DropMaterializedView(m) => m.dependencies.iter().map(|d| &d.name).collect(),
        CreateFunction(r) | DropFunction(r) | CreateProcedure(r) | DropProcedure(r) => r.dependencies.iter().map(|d| &d.name).collect(),
        ReplaceFunction { to, .. } | ReplaceProcedure { to, .. } => to.dependencies.iter().map(|d| &d.name).collect(),
        AlterViewOptions { .. } => vec![],
        SetComment { target, .. } => match target {
            CommentTarget::Table(table)
            | CommentTarget::Column { table, .. }
            | CommentTarget::Constraint { table, .. }
            | CommentTarget::Index { table, .. } => {
                vec![table]
            }
            CommentTarget::Schema(_)
            | CommentTarget::Type(_)
            | CommentTarget::Sequence(_)
            | CommentTarget::DomainConstraint { .. }
            | CommentTarget::Attribute { .. }
            | CommentTarget::View(_)
            | CommentTarget::MaterializedView(_)
            | CommentTarget::Function(_)
            | CommentTarget::Procedure(_) => vec![],
        },
        CreateSchema(_)
        | DropSchema(_)
        | CreateEnum(_)
        | DropEnum(_)
        | AddEnumValue { .. }
        | RenameEnumValue { .. }
        | UnsupportedEnumChange { .. }
        | CreateDomain(_)
        | DropDomain(_)
        | SetDomainDefault { .. }
        | DropDomainDefault { .. }
        | SetDomainNotNull { .. }
        | DropDomainNotNull { .. }
        | AddDomainConstraint { .. }
        | DropDomainConstraint { .. }
        | ValidateDomainConstraint { .. }
        | UnsupportedDomainChange { .. }
        | UnsupportedTypeChange { .. }
        | CreateCompositeType(_)
        | DropCompositeType(_)
        | AddAttribute { .. }
        | DropAttribute { .. }
        | AlterAttributeType { .. }
        | UnsupportedCompositeChange { .. }
        | RenameEnum { .. }
        | RenameDomain { .. }
        | RenameCompositeType { .. }
        | CreateExtension(_)
        | AlterExtension { .. }
        | DropExtension(_) => vec![],
    }
}

/// The column a column change is about.
fn column_of(c: &Change) -> Option<(&QualName, &str)> {
    match c {
        Change::AlterColumnType { table, column, .. }
        | Change::SetNotNull { table, column, .. }
        | Change::RenameNotNull { table, column, .. }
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
        | Change::DropIdentity { table, column, .. } => Some((table, column)),
        _ => None,
    }
}

/// The table and columns of a dropped primary key.
fn primary_key_columns(c: &Change) -> Option<(&QualName, &[String])> {
    match c {
        Change::DropConstraint { table, constraint, .. } if constraint.kind == ConstraintKind::PrimaryKey => {
            Some((table, &constraint.columns))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pgmig_model::{Column, Constraint, Table};

    fn col(name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: "integer".into(),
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

    fn table(schema: &str, name: &str) -> Table {
        Table {
            name: QualName::new(schema, name),
            columns: vec![col("id")],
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

    fn kinds(k: &[ChangeKind]) -> BTreeSet<ChangeKind> {
        k.iter().copied().collect()
    }

    #[test]
    fn nothing_skipped_without_kinds() {
        let changes = vec![Change::DropSchema("app".into())];
        assert_eq!(skip(&changes, &BTreeSet::new(), &PlanOptions::default()), (changes, vec![]));
    }

    #[test]
    fn a_skipped_rename_takes_what_names_the_new_object_with_it() {
        let users = QualName::new("public", "users");
        let accounts = QualName::new("public", "accounts");
        let changes = vec![
            Change::RenameTable { from: users, to: "accounts".into() },
            Change::RenameColumn { table: accounts.clone(), from: "a".into(), to: "b".into() },
            Change::AddColumn { table: accounts.clone(), column: col("c") },
            Change::SetNotNull { table: accounts, column: "b".into(), ancestors: vec![] },
            Change::AddColumn { table: QualName::new("public", "other"), column: col("c") },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::RenameTable]), &PlanOptions::default());
        assert_eq!(kept, [changes[4].clone()]);
        let shown: Vec<String> = skipped.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            [
                "rename_table public.users (policy)",
                "rename_column public.accounts.a (because rename_table public.users is skipped)",
                "add_column public.accounts.c (because rename_table public.users is skipped)",
                "set_not_null public.accounts.b (because rename_table public.users is skipped)",
            ]
        );
        assert_eq!(skipped[0].statement.as_deref(), Some("ALTER TABLE public.users RENAME TO accounts"));

        // Skipping only the column's rename leaves the table's, and what names the new column goes.
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::RenameColumn]), &PlanOptions::default());
        assert_eq!(kept.len(), 3, "{kept:?}");
        assert_eq!(skipped.len(), 2);
    }

    #[test]
    fn a_skipped_table_rename_takes_every_change_naming_the_new_table() {
        let users = QualName::new("public", "users");
        let accounts = QualName::new("public", "accounts");
        let check = Constraint {
            name: "users_name_check".into(),
            kind: ConstraintKind::Check,
            definition: "CHECK ((length(name) > 0))".into(),
            columns: vec!["name".into()],
            references: None,
            deferrable: false,
            deferred: false,
            validated: true,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let fkey = Constraint {
            name: "o_uid_fkey".into(),
            kind: ConstraintKind::ForeignKey,
            definition: "FOREIGN KEY (uid) REFERENCES public.accounts(id)".into(),
            references: Some(pgmig_model::References { table: accounts.clone(), columns: vec!["id".into()], constraint: None }),
            ..check.clone()
        };
        let changes = vec![
            Change::RenameTable { from: users, to: "accounts".into() },
            Change::DropConstraint { table: accounts.clone(), constraint: check, ancestors: vec![] },
            Change::DetachPartition {
                table: QualName::new("public", "p1"),
                parent: accounts.clone(),
                columns: vec![],
                inherited_indexes: vec![],
                inherited_constraints: vec![],
                ancestors: vec![],
                referenced: false,
            },
            Change::AddConstraint { table: QualName::new("public", "o"), constraint: fkey },
            Change::SetComment { target: CommentTarget::Table(accounts), comment: Some("x".into()) },
            Change::DropSchema("other".into()),
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::RenameTable]), &PlanOptions::default());
        assert_eq!(kept, [changes[5].clone()]);
        assert_eq!(skipped.len(), 5, "{skipped:?}");
        assert!(skipped[1..].iter().all(|s| s.because == Some(Cause { kind: ChangeKind::RenameTable, object: "public.users".into() })));
        for s in &skipped[1..] {
            assert!(s.statement.as_deref().is_some_and(|st| st.contains("accounts")), "{s:?}");
        }

        // Not skipped, the rename plans as before, and so does what names the new table.
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropSchema]), &PlanOptions::default());
        assert_eq!(kept, changes[..5]);
        assert_eq!(skipped.len(), 1);
    }

    #[test]
    fn a_skipped_type_rename_takes_what_casts_to_the_new_name() {
        let t = QualName::new("public", "p");
        let set_default = |default: &str| Change::SetDefault {
            table: t.clone(),
            column: "m".into(),
            default: default.into(),
            sequences: vec![],
            old_sequences: vec![],
            ancestors: vec![],
            functions: Vec::new(),
        };
        for rename in [
            Change::RenameEnum { from: QualName::new("public", "mood"), to: "feeling".into() },
            Change::RenameDomain { from: QualName::new("public", "mood"), to: "feeling".into() },
        ] {
            let changes = vec![
                rename.clone(),
                set_default("'sad'::feeling"),
                set_default("'sad'::public.feeling"),
                set_default("'sad'::feelings"),
                set_default("'sad'::text"),
            ];
            let (kept, skipped) = skip(&changes, &kinds(&[rename.kind()]), &PlanOptions::default());
            assert_eq!(kept, changes[3..], "{rename:?}");
            assert_eq!(skipped.len(), 3);
            assert!(skipped.iter().skip(1).all(|s| s.because.as_ref().is_some_and(|c| c.kind == rename.kind())));
        }
        let quoted = QualName::new("app", "Big Mood");
        assert!(mentions_type("DEFAULT 'a'::\"Big Mood\"", &quoted));
        assert!(mentions_type("CHECK (m <> 'a'::app.\"Big Mood\")", &quoted));
        assert!(mentions_type("DEFAULT '{a}'::\"Big Mood\"[]", &quoted));
        assert!(!mentions_type("DEFAULT 'a'::\"Big Moods\"", &quoted));
    }

    #[test]
    fn a_skipped_table_keeps_its_schema() {
        let changes = vec![
            Change::DropSchema("app".into()),
            Change::DropTable { table: table("app", "t"), owned_sequences: vec![], ancestors: vec![] },
            Change::DropTable { table: table("public", "u"), owned_sequences: vec![], ancestors: vec![] },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropTable]), &PlanOptions::default());
        assert!(kept.is_empty(), "{kept:?}");
        let shown: Vec<String> = skipped.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            ["drop_schema app (because drop_table app.t is skipped)", "drop_table app.t (policy)", "drop_table public.u (policy)"]
        );
        assert_eq!(skipped[1].statement.as_deref(), Some("DROP TABLE app.t"));
    }

    #[test]
    fn a_constraint_redefined_is_skipped_with_its_drop() {
        let t = QualName::new("public", "t");
        let check = |def: &str| Constraint {
            name: "c_check".into(),
            kind: ConstraintKind::Check,
            definition: def.into(),
            columns: vec!["id".into()],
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
            Change::DropConstraint { table: t.clone(), constraint: check("CHECK (id > 0)"), ancestors: vec![] },
            Change::AddConstraint { table: t.clone(), constraint: check("CHECK (id > 1)") },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropConstraint]), &PlanOptions::default());
        assert!(kept.is_empty());
        assert_eq!(skipped[1].because, Some(Cause { kind: ChangeKind::DropConstraint, object: "public.t.c_check".into() }));
    }

    #[test]
    fn a_type_change_using_a_cast_goes_with_its_default() {
        let t = QualName::new("public", "t");
        let changes = vec![
            Change::DropDefault { table: t.clone(), column: "c".into(), sequences: vec![], functions: vec![], ancestors: vec![] },
            Change::AlterColumnType {
                table: t.clone(),
                column: "c".into(),
                type_name: "integer".into(),
                type_ref: None,
                old_type_ref: None,
                using: Some("c::integer".into()),

                collation: None,
                partitions: vec![],
                no_cast_from: None,
            },
            Change::SetDefault {
                table: t.clone(),
                column: "c".into(),
                default: "1".into(),
                sequences: vec![],
                old_sequences: vec![],
                ancestors: vec![],
                functions: Vec::new(),
            },
            Change::DropNotNull { table: t, column: "d".into(), ancestors: vec![] },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropDefault]), &PlanOptions::default());
        assert_eq!(kept, changes[3..]);
        assert_eq!(skipped.len(), 3);
    }

    #[test]
    fn a_skipped_recreate_takes_the_changes_on_its_columns_with_it() {
        let mood = QualName::new("public", "mood");
        let t = QualName::new("public", "t");
        let recreate = || Change::RecreateEnum {
            name: mood.clone(),
            from: vec!["a".into(), "b".into()],
            to: vec!["a".into()],
            columns: vec![pgmig_diff::EnumColumnUse {
                table: t.clone(),
                column: "m".into(),
                array: false,
                default: None,
                preserve_default: true,
            }],
            constraints: vec![],
            indexes: vec![],
            comment: None,
        };
        let set_default = |column: &str, default: &str| Change::SetDefault {
            table: t.clone(),
            column: column.into(),
            default: default.into(),
            sequences: vec![],
            old_sequences: vec![],
            ancestors: vec![],
            functions: Vec::new(),
        };
        let check = Constraint {
            name: "t_m_check".into(),
            kind: ConstraintKind::Check,
            definition: "CHECK ((m <> 'a'::public.mood))".into(),
            columns: vec!["m".into()],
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
            recreate(),
            set_default("m", "'a'::public.mood"),
            set_default("other", "'a'::public.mood"),
            Change::AddConstraint { table: t.clone(), constraint: check },
            Change::DropDefault {
                table: QualName::new("public", "u"),
                column: "m".into(),
                sequences: vec![],
                functions: vec![],
                ancestors: vec![],
            },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::RecreateEnum]), &PlanOptions::default());
        // The other table's and column's changes stay; the converted column's go with the recreate.
        assert_eq!(kept, changes[2..3].iter().chain(changes[4..].iter()).cloned().collect::<Vec<_>>());
        assert_eq!(skipped.len(), 3, "{skipped:?}");
        assert!(skipped.iter().skip(1).all(|s| s.because == Some(Cause { kind: ChangeKind::RecreateEnum, object: "public.mood".into() })));
        assert!(skipped[0].statement.as_deref().is_some_and(|st| st.contains("CREATE TYPE public.mood_pgmig_new")));
    }

    #[test]
    fn an_enum_literal_is_found_by_its_type() {
        let mood = QualName::new("public", "mood");
        assert!(mentions_label("ALTER TABLE t ALTER COLUMN m SET DEFAULT 'b'::mood", &mood, "b"));
        assert!(mentions_label("CHECK (m <> 'b'::public.mood)", &mood, "b"));
        assert!(mentions_label("DEFAULT 'it''s'::mood", &mood, "it's"));
        assert!(!mentions_label("DEFAULT 'b'::moods", &mood, "b"));
        assert!(!mentions_label("DEFAULT 'b'::text", &mood, "b"));
        assert!(!mentions_label("DEFAULT 'ab'::mood", &mood, "b"));
    }

    #[test]
    fn a_skipped_drop_sequence_keeps_the_column_owning_one() {
        let t = QualName::new("public", "t");
        let seq = QualName::new("public", "t_n_seq");
        let changes = vec![
            Change::DropColumn {
                table: t.clone(),
                column: "n".into(),
                type_ref: None,
                sequences: vec![seq.clone()],
                owned_sequences: vec![seq.clone()],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
            Change::DropIdentity {
                table: t.clone(),
                column: "id".into(),
                sequence: QualName::new("public", "t_id_seq"),
                continued_by: None,
            },
            Change::DropNotNull { table: t.clone(), column: "id".into(), ancestors: vec![] },
            Change::DropColumn {
                table: t,
                column: "x".into(),
                type_ref: None,
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropSequence]), &PlanOptions::default());
        assert_eq!(kept, changes[3..]);
        let shown: Vec<String> = skipped.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            [
                "drop_column public.t.n (because drop_sequence public.t_n_seq is skipped)",
                "drop_identity public.t.id (because drop_sequence public.t_id_seq is skipped)",
                "drop_not_null public.t.id (because drop_identity public.t.id is skipped)",
            ]
        );
    }

    /// Serial to identity and back without the change that drops the old sequence, or the one that
    /// goes on from it: no position is lost and no name is taken twice.
    #[test]
    fn a_skipped_change_keeps_the_sequence_another_goes_on_from() {
        let t = QualName::new("public", "t");
        let seq = QualName::new("public", "t_id_seq");
        let options = pgmig_model::SequenceOptions::defaults("integer", 1).expect("integer");
        let sequence = pgmig_model::Sequence { name: seq.clone(), data_type: "integer".into(), options, owned_by: None, comment: None };
        let to_identity = vec![
            Change::AddIdentity {
                table: t.clone(),
                column: "id".into(),
                type_name: "integer".into(),
                identity: pgmig_model::Identity { generated: pgmig_model::Generated::Always, options, sequence: Some(seq.clone()) },
                continues: Some(pgmig_diff::ContinuedSequence { name: seq.clone(), owned: true, same_start: true }),
            },
            Change::DropSequence(sequence.clone()),
        ];
        let (kept, _) = skip(&to_identity, &kinds(&[ChangeKind::AddIdentity]), &PlanOptions::default());
        assert_eq!(kept, []);
        let (kept, _) = skip(&to_identity, &kinds(&[ChangeKind::DropSequence]), &PlanOptions::default());
        assert_eq!(kept, to_identity[..1]);
        assert_eq!(
            crate::plan(&kept).expect("plan").statements,
            [
                "ALTER SEQUENCE public.t_id_seq OWNED BY NONE",
                "ALTER TABLE public.t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY",
                "SELECT setval(pg_get_serial_sequence('public.t', 'id'), last_value, is_called) FROM public.t_id_seq",
                "ALTER SEQUENCE public.t_id_seq OWNED BY public.t.id",
            ]
        );
        let to_serial = [
            Change::CreateSequence(sequence),
            Change::DropIdentity {
                table: t,
                column: "id".into(),
                sequence: seq.clone(),
                continued_by: Some(pgmig_diff::ContinuedSequence { name: seq, owned: true, same_start: true }),
            },
        ];
        let (kept, _) = skip(&to_serial, &kinds(&[ChangeKind::DropIdentity]), &PlanOptions::default());
        assert_eq!(kept, []);
    }

    #[test]
    fn a_skipped_drop_index_keeps_its_replacement_and_the_columns_it_uses() {
        let t = QualName::new("public", "t");
        let index = |definition: &str| pgmig_model::Index {
            name: "t_idx".into(),
            definition: definition.into(),
            unique: false,
            columns: vec!["x".into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let changes = vec![
            Change::DropIndex { table: t.clone(), index: index("CREATE INDEX t_idx ON public.t USING btree (x)") },
            Change::CreateIndex {
                table: t.clone(),
                index: index("CREATE INDEX t_idx ON public.t USING hash (x)"),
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
            Change::DropColumn {
                table: t,
                column: "y".into(),
                type_ref: None,
                sequences: vec![],
                owned_sequences: vec![],
                functions: vec![],
                partitions: vec![],
                not_null_names: vec![],
            },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropIndex]), &PlanOptions::default());
        assert_eq!(kept, changes[3..]);
        let shown: Vec<String> = skipped.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            [
                "drop_index public.t_idx (policy)",
                "create_index public.t_idx (because drop_index public.t_idx is skipped)",
                "drop_column public.t.x (because drop_index public.t_idx is skipped)",
            ]
        );
        assert_eq!(skipped[0].statement.as_deref(), Some("DROP INDEX public.t_idx"));
    }

    #[test]
    fn a_foreign_key_around_a_replaced_index_is_kept_with_it() {
        let p = QualName::new("public", "p");
        let c = QualName::new("public", "c");
        let index = |definition: &str| pgmig_model::Index {
            name: "p_id_idx".into(),
            definition: definition.into(),
            unique: true,
            columns: vec!["id".into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let fkey = Constraint {
            name: "c_pid_fkey".into(),
            kind: ConstraintKind::ForeignKey,
            definition: "FOREIGN KEY (pid) REFERENCES public.p(id)".into(),
            columns: vec!["pid".into()],
            references: Some(pgmig_model::References { table: p.clone(), columns: vec!["id".into()], constraint: Some("p_id_idx".into()) }),
            deferrable: false,
            deferred: false,
            validated: true,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let changes = vec![
            Change::DropConstraint { table: c.clone(), constraint: fkey.clone(), ancestors: vec![] },
            Change::DropIndex { table: p.clone(), index: index("CREATE UNIQUE INDEX p_id_idx ON public.p USING btree (id)") },
            Change::CreateIndex {
                table: p,
                index: index("CREATE UNIQUE INDEX p_id_idx ON public.p USING btree (id) NULLS NOT DISTINCT"),
                partitions: Vec::new(),
                ancestors: Vec::new(),
            },
            Change::AddConstraint { table: c, constraint: fkey },
        ];
        for kind in [ChangeKind::DropIndex, ChangeKind::CreateIndex, ChangeKind::DropConstraint, ChangeKind::AddConstraint] {
            let (kept, skipped) = skip(&changes, &kinds(&[kind]), &PlanOptions::default());
            assert!(kept.is_empty(), "{kind}: {kept:?}");
            assert_eq!(skipped.len(), 4, "{kind}");
            assert!(skipped.iter().filter(|s| s.because.is_none()).all(|s| s.kind == kind), "{kind}: {skipped:?}");
        }
    }

    fn test_view(name: &str, deps: &[(&str, &[&str])]) -> pgmig_model::View {
        use pgmig_model::{Dependency, ViewColumn, ViewOptions};
        pgmig_model::View {
            name: QualName::new("public", name),
            definition: " SELECT id\n   FROM public.t;".into(),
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

    fn test_matview(name: &str) -> pgmig_model::MaterializedView {
        use pgmig_model::ViewColumn;
        pgmig_model::MaterializedView {
            name: QualName::new("public", name),
            definition: " SELECT id\n   FROM public.t;".into(),
            columns: vec![ViewColumn { name: "id".into(), type_name: "integer".into(), type_ref: None }],
            comment: None,
            populated: true,
            reloptions: Vec::new(),
            indexes: vec![pgmig_model::Index {
                name: "mv_id_idx".into(),
                definition: "CREATE INDEX mv_id_idx ON public.mv USING btree (id)".into(),
                unique: false,
                columns: vec!["id".into()],
                comment: None,
                on_partitioned_table: false,
                functions: Vec::new(),
            }],
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        }
    }

    #[test]
    fn a_skipped_view_drop_keeps_the_table_it_needs_and_skipped_creates_cascade() {
        let changes = vec![
            Change::DropView(test_view("v", &[("t", &["id"])])),
            Change::DropTable { table: table("public", "t"), owned_sequences: vec![], ancestors: vec![] },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropView]), &PlanOptions::default());
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[0].kind, ChangeKind::DropView);
        assert_eq!(skipped[1].kind, ChangeKind::DropTable);
        assert_eq!(skipped[1].because, Some(Cause { kind: ChangeKind::DropView, object: "public.v".into() }));

        // Skipping create_view skips the comment that waits for the view.
        let created = test_view("v", &[]);
        let changes = vec![
            Change::CreateView(created),
            Change::SetComment { target: CommentTarget::View(QualName::new("public", "v")), comment: Some("c".into()) },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::CreateView]), &PlanOptions::default());
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[1].kind, ChangeKind::SetComment);
        assert_eq!(skipped[1].because, Some(Cause { kind: ChangeKind::CreateView, object: "public.v".into() }));

        // Skipping drop_view skips a replacement of the same view.
        let changes = vec![Change::DropView(test_view("v", &[])), Change::CreateView(test_view("v", &[]))];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropView]), &PlanOptions::default());
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(skipped.len(), 2);
    }

    /// Neither half of a recreation is left without the change it makes way for, nor that change
    /// without it.
    #[test]
    fn a_type_change_and_the_recreation_of_a_view_that_reads_the_column_are_skipped_together() {
        let v = test_view("v", &[("t", &["id"])]);
        let changes = vec![
            Change::AlterColumnType {
                table: QualName::new("public", "t"),
                column: "id".into(),
                type_name: "bigint".into(),
                type_ref: None,
                old_type_ref: None,
                using: None,
                collation: None,
                partitions: vec![],
                no_cast_from: None,
            },
            Change::DropView(v.clone()),
            Change::CreateView(v),
        ];
        let order = crate::plan(&changes).expect("plan").statements;
        assert!(
            order[0].starts_with("DROP VIEW") && order[1].starts_with("ALTER TABLE") && order[2].starts_with("CREATE VIEW"),
            "{order:?}"
        );
        for kind in [ChangeKind::AlterColumnType, ChangeKind::DropView, ChangeKind::CreateView] {
            let (kept, skipped) = skip(&changes, &kinds(&[kind]), &PlanOptions::default());
            assert!(kept.is_empty(), "{kind}: {kept:?}");
            assert_eq!(skipped.len(), 3, "{kind}");
        }
    }

    #[test]
    fn a_skipped_materialized_view_drop_skips_its_recreation_and_indexes() {
        let old = test_matview("mv");
        let mut new = old.clone();
        new.definition = " SELECT id + 1 AS id\n   FROM public.t;".into();
        let idx = old.indexes[0].clone();
        let changes = vec![
            Change::DropIndex { table: old.name.clone(), index: idx.clone() },
            Change::DropMaterializedView(old.clone()),
            Change::CreateMaterializedView(new.clone()),
            Change::CreateIndex { table: new.name.clone(), index: idx, partitions: vec![], ancestors: vec![] },
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropMaterializedView]), &PlanOptions::default());
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(skipped.len(), 4, "{skipped:?}");
        assert_eq!(skipped[0].kind, ChangeKind::DropIndex);
        assert_eq!(skipped[0].because, Some(Cause { kind: ChangeKind::DropMaterializedView, object: "public.mv".into() }));
        assert_eq!(skipped[1].kind, ChangeKind::DropMaterializedView);
        assert_eq!(skipped[2].kind, ChangeKind::CreateMaterializedView);
        assert_eq!(skipped[3].kind, ChangeKind::CreateIndex);
    }

    #[test]
    fn a_kept_expression_keeps_what_it_uses_and_what_a_plain_column_would_get() {
        let t = QualName::new("public", "t");
        let drop_column = |c: &str| Change::DropColumn {
            table: t.clone(),
            column: c.into(),
            type_ref: None,
            sequences: vec![],
            owned_sequences: vec![],
            functions: vec![],
            partitions: vec![],
            not_null_names: vec![],
        };
        let changes = vec![
            Change::DropExpression { table: t.clone(), column: "c".into(), columns: vec!["a".into()], functions: vec![] },
            Change::SetDefault {
                table: t.clone(),
                column: "c".into(),
                default: "1".into(),
                sequences: vec![],
                old_sequences: vec![],
                functions: vec![],
                ancestors: vec![],
            },
            drop_column("a"),
            drop_column("other"),
        ];
        let (kept, skipped) = skip(&changes, &kinds(&[ChangeKind::DropExpression]), &PlanOptions::default());
        assert_eq!(kept, [drop_column("other")]);
        assert_eq!(skipped[0].statement.as_deref(), Some("ALTER TABLE public.t ALTER COLUMN c DROP EXPRESSION"));
        assert_eq!(skipped.len(), 3, "{skipped:?}");
    }
}
