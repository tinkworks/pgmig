//! What Postgres keeps from a function's old results when the function changes (see the crate doc,
//! "Functions and stored values").

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{
    Column, Constraint, ConstraintKind, Generated, GeneratedKind, Index, Model, QualName, ReplicaIdentity, Routine, RoutineId, Table,
};

use crate::{Change, MovedPartition, Rebuild, Step, constraint_steps, is_key, promoted_steps};

/// The changed functions, and what holds values computed with their old versions.
#[derive(Debug, Default)]
pub(crate) struct Stale {
    /// For each changed function, and each that calls one: the changed functions it reaches.
    reached: BTreeMap<RoutineId, BTreeSet<RoutineId>>,
    /// The stored generated columns to compute again, by table: those in both models whose unchanged
    /// expression calls one.
    columns: BTreeMap<QualName, BTreeSet<String>>,
    /// `columns`, for every table of the partition trees they are in: an `UPDATE` of a partitioned table
    /// changes its partitions' rows, and a partition's rows are in its ancestors' indexes.
    changing: BTreeMap<QualName, BTreeSet<String>>,
}

impl Stale {
    /// In `a` and `b` a kept partition has no columns of its own; `current` and `desired` have them.
    pub(crate) fn of((a, current): (&Model, &Model), (b, desired): (&Model, &Model)) -> Stale {
        let mut stale = Stale { reached: reached(a, b), ..Stale::default() };
        if stale.reached.is_empty() {
            return stale;
        }
        for table in b.tables.values() {
            let Some(old) = a.tables.get(&table.name) else { continue };
            let kept = || Some((current.tables.get(&table.name)?, desired.tables.get(&table.name)?));
            let partition = old.partition_of.is_some() && table.partition_of.is_some();
            let (old, table) = partition.then(kept).flatten().unwrap_or((old, table));
            let columns = table.columns.iter().filter(|c| old.column(&c.name).is_some_and(|o| stale.computed(o, c)));
            let columns: BTreeSet<String> = columns.map(|c| c.name.clone()).collect();
            if !columns.is_empty() {
                stale.columns.insert(table.name.clone(), columns);
            }
        }
        for (table, columns) in &stale.columns {
            for of in partition_tree(a, b, table).into_iter().chain([table.clone()]) {
                stale.changing.entry(of).or_default().extend(columns.iter().cloned());
            }
        }
        stale
    }

    /// Whether the stored values of a column were computed with a changed function.
    fn computed(&self, old: &Column, new: &Column) -> bool {
        new.generated.as_ref().is_some_and(|g| g.kind == GeneratedKind::Stored)
            && old.generated == new.generated
            && self.calls(&old.default_functions, &new.default_functions)
    }

    /// Whether one of these functions, as either model has them, is or calls a changed one.
    fn calls(&self, old: &[RoutineId], new: &[RoutineId]) -> bool {
        old.iter().chain(new).any(|f| self.reached.contains_key(f))
    }

    /// Whether computing stale columns again changes one of `columns` in rows of `table`. Its unique indexes
    /// go first: Postgres checks them row by row, and a new value may be one another row is about to lose.
    fn recomputes(&self, table: &QualName, columns: &[String]) -> bool {
        self.changing.get(table).is_some_and(|stale| columns.iter().any(|c| stale.contains(c)))
    }

    /// Whether an index of `table` must be built again though its definition stays.
    pub(crate) fn index(&self, table: &QualName, old: &Index, new: &Index) -> bool {
        self.calls(&old.functions, &new.functions) || new.unique && self.recomputes(table, &new.columns)
    }

    /// Whether a constraint of `table` must be added again, for its index, though its definition stays.
    pub(crate) fn constraint(&self, table: &QualName, old: &Constraint, new: &Constraint) -> bool {
        match new.kind {
            ConstraintKind::Exclusion => self.calls(&old.functions, &new.functions) || self.recomputes(table, &new.columns),
            ConstraintKind::PrimaryKey | ConstraintKind::Unique => self.recomputes(table, &new.columns),
            ConstraintKind::Check | ConstraintKind::ForeignKey => false,
        }
    }

    /// Whether computing stale columns again updates rows of `table`.
    pub(crate) fn updates(&self, table: &QualName) -> bool {
        self.changing.contains_key(table)
    }

    /// Whether the partition's copy of a parent's index or key goes with it, to be made again.
    pub(crate) fn rebuilds_inherited(&self, a: &Table, b: &Table, name: &str) -> bool {
        let (old, new) = (&a.inherited, &b.inherited);
        let index = old.indexes.iter().find(|i| i.name == name);
        let key = old.constraints.iter().find(|c| c.name == name);
        index.is_some_and(|o| {
            new.indexes.iter().find(|i| i.name == name).is_none_or(|i| i.definition != o.definition || self.index(&b.name, o, i))
        }) || key.is_some_and(|o| {
            let new = new.constraints.iter().find(|c| c.name == name);
            new.is_none_or(|c| c.definition != o.definition || self.constraint(&b.name, o, c))
        })
    }

    /// Whether the table has a primary key, its own or one from a table it is a partition of, that is its
    /// default replica identity throughout the plan: Postgres takes no deferrable key for one, and one that
    /// is dropped and added again (under a new name, say) is gone for the `UPDATE`.
    pub(crate) fn keeps_primary_key(&self, a: &Model, b: &Model, table: &QualName) -> bool {
        let is_primary = |c: &Constraint| c.kind == ConstraintKind::PrimaryKey;
        let (Some(old), Some(new)) = (primary_key_holder(a, table), primary_key_holder(b, table)) else { return false };
        old.name == new.name
            && constraint_steps(old, new, self)
                .iter()
                .any(|step| matches!(step, Step::Keep(o, _) | Step::Rename(o, _) if is_primary(o) && !o.deferrable))
    }

    /// [`Stale::keeps_primary_key`] of a partition that only `a` has, if it is kept after all.
    fn dropped_keeps_primary_key(&self, a: &Model, b: &Model, table: &QualName) -> bool {
        let Some(holder) = primary_key_holder(a, table) else { return false };
        if b.tables.contains_key(&holder.name) {
            return self.keeps_primary_key(a, b, &holder.name);
        }
        has_identity_key(holder)
    }

    /// [`Stale::keeps_primary_key`] of a partition that only `b` has, once it is created: it has its own key, and
    /// that of a parent the plan does not make (again) after the `UPDATE`.
    fn created_with_primary_key(&self, a: &Model, b: &Model, table: &QualName) -> bool {
        let Some(holder) = primary_key_holder(b, table) else { return false };
        if a.tables.contains_key(&holder.name) {
            return self.keeps_primary_key(a, b, &holder.name);
        }
        has_identity_key(holder)
    }

    /// Whether an `UPDATE` that computes `columns` again can fail on `old`, a partition that the plan drops, if
    /// it is kept after all: nothing drops its own unique indexes and keys, nor gives it another replica identity
    /// while its copy of a parent's index is gone.
    fn refuses_update(&self, old: &Table, columns: &[String]) -> bool {
        let stale = |used: &[String], functions: &[RoutineId]| used.iter().any(|c| columns.contains(c)) || self.calls(functions, &[]);
        old.indexes.iter().any(|i| i.unique && stale(&i.columns, &i.functions))
            || old.constraints.iter().any(|c| is_key(c) && stale(&c.columns, &c.functions))
            || matches!(&old.replica_identity, ReplicaIdentity::Index(name)
                if old.index(name).is_none() && old.constraint(name).is_none())
    }

    /// Of the tables `of`, those without a replica identity while their rows are updated, and theirs. One
    /// that uses an index is not here: `diff_replica_identity` gives it another while the index is gone. A new
    /// table has the default one until after the `UPDATE`, unless it is to have `FULL`.
    fn without_identity<'a>(&self, a: &Model, b: &Model, of: impl Iterator<Item = &'a QualName>) -> Vec<(QualName, ReplicaIdentity)> {
        let without = |name: &QualName| {
            let (old, new) = (a.tables.get(name), b.tables.get(name));
            let own = match (old.map(|t| &t.replica_identity), new.map(|t| &t.replica_identity)) {
                // It leaves its index before the `UPDATE`, with no other identity meanwhile (`diff_replica_identity`).
                (Some(ReplicaIdentity::Index(_)), Some(new @ (ReplicaIdentity::Default | ReplicaIdentity::Nothing)))
                    if !self.updates(name) =>
                {
                    new.clone()
                }
                (old, _) => old.cloned().unwrap_or_default(),
            };
            let has = match own {
                ReplicaIdentity::Default if old.is_none() => self.created_with_primary_key(a, b, name),
                ReplicaIdentity::Default if new.is_none() => self.dropped_keeps_primary_key(a, b, name),
                ReplicaIdentity::Default => self.keeps_primary_key(a, b, name),
                ReplicaIdentity::Nothing => false,
                ReplicaIdentity::Full | ReplicaIdentity::Index(_) => true,
            };
            // Postgres looks at the partitions that hold the rows. One that becomes `FULL` does so before.
            let after = new.or(old)?;
            let updated = after.partition_key.is_none() && after.replica_identity != ReplicaIdentity::Full;
            (updated && !has).then(|| (name.clone(), own))
        };
        of.filter_map(without).collect()
    }

    /// The changed functions that `functions` reach.
    fn changed<'a>(&self, functions: impl IntoIterator<Item = &'a RoutineId>) -> BTreeSet<RoutineId> {
        functions.into_iter().filter_map(|f| self.reached.get(f)).flatten().cloned().collect()
    }

    /// Adds the changes computing the stale columns again, and names in each change that builds an index
    /// the changed functions it reaches, for the planner to order it after them. In `a` and `b` a table the plan
    /// detaches or attaches stands alone; `current` and `desired` have it as the partition it was or becomes.
    pub(crate) fn finish(&self, (a, current): (&Model, &Model), (b, desired): (&Model, &Model), changes: &mut Vec<Change>) {
        if self.reached.is_empty() {
            return;
        }
        let add = |functions: &mut Vec<RoutineId>, old: &[RoutineId]| {
            let mut all = self.changed(functions.iter().chain(old));
            all.extend(functions.iter().cloned());
            *functions = all.into_iter().collect();
        };
        for change in changes.iter_mut() {
            match change {
                Change::CreateIndex { table, index, .. } => {
                    let tables = a.tables.get(table).and_then(|t| t.index(&index.name));
                    let old = tables.or_else(|| a.materialized_views.get(table).and_then(|m| m.index(&index.name)));
                    add(&mut index.functions, old.map_or(&[], |o| &o.functions));
                }
                Change::AddConstraint { table, constraint } if constraint.kind == ConstraintKind::Exclusion => {
                    let old = a.tables.get(table).and_then(|t| t.constraint(&constraint.name));
                    add(&mut constraint.functions, old.map_or(&[], |o| &o.functions));
                }
                _ => {}
            }
        }
        for (table, columns) in &self.columns {
            // An `UPDATE` of a partitioned table computes its partitions' columns too, but one with another
            // expression may use other columns than it sets, or call another function.
            let ancestors = b.partition_ancestors(table);
            let expression = |t: &QualName, c: &str| desired.tables.get(t)?.column(c)?.generated.as_ref();
            let same = |t: &QualName, c: &str| expression(t, c) == expression(table, c);
            let covers = |t: &QualName, c: &String| self.columns.get(t).is_some_and(|stale| stale.contains(c)) && same(t, c);
            let own = |c: &&String| !ancestors.iter().any(|t| covers(&t.name, c));
            changes.extend(self.recompute((a, current), (b, desired), table, columns.iter().filter(own)));
        }
        let without = self.rebuilds(a, b, BTreeMap::new());
        for change in changes {
            let Change::RecomputeGenerated { table, columns, partition_tree, rebuilds, .. } = change else { continue };
            let columns: BTreeSet<String> = columns.iter().cloned().collect();
            let changing = partition_tree.iter().chain([&*table]).map(|t| (t.clone(), columns.clone())).collect();
            *rebuilds = self.rebuilds(a, b, changing).difference(&without).cloned().collect();
        }
    }

    /// The indexes and constraints that stay as they are defined and are made again when an `UPDATE` changes
    /// the columns `changing`, foreign keys that use one of them among them.
    fn rebuilds(&self, a: &Model, b: &Model, changing: BTreeMap<QualName, BTreeSet<String>>) -> BTreeSet<Rebuild> {
        let stale = Stale { reached: self.reached.clone(), columns: BTreeMap::new(), changing };
        let mut out = BTreeSet::new();
        for t in b.tables.values() {
            let Some(old) = a.tables.get(&t.name) else { continue };
            let same = t.indexes.iter().filter_map(|i| Some((old.index(&i.name)?, i))).filter(|(o, i)| o.definition == i.definition);
            out.extend(
                same.filter(|(o, i)| stale.index(&t.name, o, i))
                    .map(|(_, i)| Rebuild::Index { table: t.name.clone(), name: i.name.clone() }),
            );
        }
        for (table, steps) in promoted_steps(a, b, &stale) {
            out.extend(steps.into_iter().filter_map(|step| match step {
                Step::Replace(_, c) => Some(Rebuild::Constraint { table: table.clone(), name: c.name.clone() }),
                _ => None,
            }));
        }
        out
    }

    /// The changes computing `columns` of `table` again: one for all that an `UPDATE` can, and one for each it
    /// cannot, which the planner refuses.
    fn recompute<'a>(
        &self,
        (a, current): (&Model, &Model),
        (b, desired): (&Model, &Model),
        table: &QualName,
        columns: impl Iterator<Item = &'a String>,
    ) -> Vec<Change> {
        let all = desired.table_columns(table).unwrap_or_default();
        let find = |name: &str| all.iter().find(|c| c.name == name);
        // One that only becomes an identity does so after it.
        let was_identity =
            |c: &Column| a.table_columns(table).is_some_and(|cs| cs.iter().any(|o| o.name == c.name && o.identity.is_some()));
        // Not from `desired`: a partition's column with a comment of its own is listed there without the identity,
        // which its topmost parent has.
        let compared = b.table_columns(table).unwrap_or_default();
        let identity = |c: &Column| compared.iter().find(|o| o.name == c.name).and_then(|o| o.identity.as_ref());
        let always = |c: &Column| identity(c).is_some_and(|i| i.generated == Generated::Always) && was_identity(c);
        let partition_tree = partition_tree(a, b, table);
        let dropped = dropped_partitions(a, b, table);
        let added = moved_partitions(a, desired, table);
        let mut detached = moved_partitions(b, current, table);
        detached.retain(|p| b.tables.contains_key(&p.table));
        let mut out = Vec::new();
        let (mut computed, mut through) = (Vec::new(), BTreeSet::new());
        let mut functions: BTreeSet<RoutineId> = BTreeSet::new();
        for name in columns {
            let Some(column) = find(name) else { continue };
            let old = [a, current].into_iter().find_map(|m| m.tables.get(table)?.column(name));
            let changed = self.changed(column.default_functions.iter().chain(old.iter().flat_map(|o| &o.default_functions)));
            let from = || column.generated_from.iter().filter_map(|c| find(c)).filter(|c| c.generated.is_none());
            match from().find(|c| !always(c)).or_else(|| from().next()) {
                Some(c) => {
                    through.insert((c.name.clone(), always(c)));
                    computed.push(name.clone());
                    functions.extend(changed);
                }
                None => out.push(Change::RecomputeGenerated {
                    table: table.clone(),
                    columns: vec![name.clone()],
                    through: Vec::new(),
                    always_identities: Vec::new(),
                    identities_of: None,
                    partition_tree: partition_tree.clone(),
                    rebuilds: Vec::new(),
                    without_identity: Vec::new(),
                    refused_by: Vec::new(),
                    added: Vec::new(),
                    detached: Vec::new(),
                    functions: changed.into_iter().collect(),
                }),
            }
        }
        if !computed.is_empty() {
            let refused_by = dropped.iter().filter(|t| self.refuses_update(t, &computed)).map(|t| t.name.clone()).collect();
            let moved = added.iter().chain(&detached).map(|p| &p.table).filter(|t| !partition_tree.contains(t));
            let updated: BTreeSet<&QualName> =
                partition_tree.iter().chain([table]).chain(dropped.iter().map(|t| &t.name)).chain(moved).collect();
            out.push(Change::RecomputeGenerated {
                table: table.clone(),
                columns: computed,
                always_identities: through.iter().filter(|(_, always)| *always).map(|(c, _)| c.clone()).collect(),
                through: through.into_iter().map(|(c, _)| c).collect(),
                identities_of: b.partition_ancestors(table).last().map(|t| t.name.clone()),
                without_identity: self.without_identity(a, b, updated.into_iter()),
                refused_by,
                added,
                detached,
                partition_tree,
                rebuilds: Vec::new(),
                functions: functions.into_iter().collect(),
            });
        }
        out
    }
}

/// The table that has `table`'s primary key as its own: `table`, or the one of its ancestors it is from.
fn primary_key_holder<'a>(model: &'a Model, table: &QualName) -> Option<&'a Table> {
    let has_key = |t: &&Table| t.constraints.iter().any(|c| c.kind == ConstraintKind::PrimaryKey);
    model.tables.get(table).into_iter().chain(model.partition_ancestors(table)).find(has_key)
}

/// Whether the table has a primary key of its own that Postgres takes for the default replica identity.
fn has_identity_key(table: &Table) -> bool {
    table.constraints.iter().any(|c| c.kind == ConstraintKind::PrimaryKey && !c.deferrable)
}

/// The partitions of `table` in `of`, directly or through others, that are none in `other`, the other side as the
/// diff compares it, or that come or go with one that is none there: for `of` the desired model, those the plan
/// creates or attaches; for `of` the current one, those it detaches (or drops).
fn moved_partitions(other: &Model, of: &Model, table: &QualName) -> Vec<MovedPartition> {
    let moves = |name: &&QualName| other.tables.get(*name).is_none_or(|t| t.partition_of.is_none());
    let moved = |name: &QualName| {
        let ancestors = of.partition_ancestors(name);
        let depth = ancestors.iter().position(|t| t.name == *table)?;
        let path = std::iter::once(name).chain(ancestors[..depth].iter().map(|t| &t.name));
        let through: Vec<QualName> = path.filter(moves).cloned().collect();
        (!through.is_empty()).then(|| MovedPartition { table: name.clone(), through })
    };
    of.tables.keys().filter_map(moved).collect()
}

/// The partitions of `table`, directly or through others, that the plan drops.
fn dropped_partitions<'a>(a: &'a Model, b: &Model, table: &QualName) -> Vec<&'a Table> {
    let of_table = |t: &&Table| a.partition_ancestors(&t.name).iter().any(|p| p.name == *table);
    a.tables.values().filter(|t| !b.tables.contains_key(&t.name)).filter(of_table).collect()
}

/// The tables `table` is a partition of and those that are partitions of it, directly or through others, in
/// both models, and the partitions of it that the plan creates. One the plan attaches or detaches stands alone in
/// between and is not among them.
fn partition_tree(a: &Model, b: &Model, table: &QualName) -> Vec<QualName> {
    let ancestors = |name: &QualName| -> Vec<QualName> {
        let old = a.partition_ancestors(name);
        b.partition_ancestors(name).into_iter().filter(|t| old.iter().any(|o| o.name == t.name)).map(|t| t.name.clone()).collect()
    };
    let created = |name: &QualName| !a.tables.contains_key(name) && b.partition_ancestors(name).iter().any(|t| t.name == *table);
    let partitions = b.tables.keys().filter(|name| ancestors(name).contains(table) || created(name)).cloned();
    ancestors(table).into_iter().chain(partitions).collect()
}

/// For each function of `b` whose results may differ from those of its version in `a`, and each that
/// calls one as far as the catalog says (a SQL-standard body; nothing is recorded of a body in a
/// string): the changed functions it reaches.
fn reached(a: &Model, b: &Model) -> BTreeMap<RoutineId, BTreeSet<RoutineId>> {
    let changed = b.functions.iter().filter(|(id, new)| a.functions.get(*id).is_some_and(|old| results_may_differ(old, new)));
    let mut out: BTreeMap<RoutineId, BTreeSet<RoutineId>> = changed.map(|(id, _)| (id.clone(), BTreeSet::from([id.clone()]))).collect();
    if out.is_empty() {
        return out;
    }
    loop {
        let mut grew = false;
        for (id, f) in &b.functions {
            let old = a.functions.get(id).into_iter().flat_map(|f| &f.routine_dependencies);
            let called: BTreeSet<RoutineId> =
                f.routine_dependencies.iter().chain(old).filter_map(|c| out.get(c)).flatten().cloned().collect();
            if called.is_empty() {
                continue;
            }
            let all = out.entry(id.clone()).or_default();
            let before = all.len();
            all.extend(called);
            grew |= all.len() > before;
        }
        if !grew {
            return out;
        }
    }
}

/// Whether a function can give another result than before for the same arguments. Its cost, rows,
/// parallel safety, leakproofness and volatility say how it is run, not what it returns.
fn results_may_differ(old: &Routine, new: &Routine) -> bool {
    old.args != new.args
        || old.result != new.result
        || old.language != new.language
        || old.strict != new.strict
        || old.security_definer != new.security_definer
        || old.config != new.config
        || old.body != new.body
        || old.sql_body != new.sql_body
}
