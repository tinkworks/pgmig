//! Which views, materialized views, functions and procedures must be dropped before other changes
//! and created again after them (see the crate doc, "Dependent objects").

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Dependency, MaterializedView, Model, QualName, Routine, RoutineId, Table, View};

use crate::{Change, ViewColumn, casts_to_qualified, matview_recreated, reach, routine_changed};

/// The objects of the current state that must go before a change they are in the way of.
#[derive(Debug, Default)]
pub(crate) struct Recreated {
    /// Views and materialized views.
    pub(crate) views: BTreeSet<QualName>,
    /// Functions and procedures.
    pub(crate) routines: BTreeSet<RoutineId>,
    /// Views that stay, but use a sequence that is renamed out of the way of a new one of its name:
    /// `CREATE OR REPLACE` makes them use the new one before the old one is dropped.
    pub(crate) replaced_views: BTreeSet<QualName>,
    /// Functions and procedures that do.
    pub(crate) replaced_routines: BTreeSet<RoutineId>,
}

/// What a plan cannot change, or drop and create again, while a view or routine uses it.
#[derive(Default)]
struct InTheWay {
    /// Relations and types dropped: those created again, their dependents, and tables, domains and
    /// composite types that go for good, since what they use may be among these and only goes after them.
    names: BTreeSet<QualName>,
    /// Columns and composite type attributes whose type changes, or that must be gone before a
    /// type is recreated.
    columns: BTreeSet<(QualName, String)>,
    routines: BTreeSet<RoutineId>,
}

/// What one view or routine uses.
struct Uses<'a> {
    dependencies: Vec<Dependency>,
    routines: &'a [RoutineId],
    /// A view's definition: the types it casts to count where the catalog does not record them.
    definition: Option<&'a str>,
}

impl InTheWay {
    /// What `changes` (all but the views' and routines' own) drop, or change the type of.
    fn of(a: &Model, b: &Model, changes: &[Change]) -> InTheWay {
        let mut out = InTheWay::default();
        // Composite types with an attribute that changes type: Postgres refuses it while a
        // column holds the type.
        let mut altered: BTreeSet<&QualName> = BTreeSet::new();
        let renamed = renamed_sequences(changes);
        for change in changes {
            let gone = dropped_sequences(change).iter().filter(|s| !renamed.contains_key(s) && relation_exists(b, s));
            out.names.extend(gone.cloned());
            match change {
                Change::RecreateEnum { name, columns, .. } => {
                    out.names.insert(name.clone());
                    out.columns.extend(columns.iter().map(|c| (c.table.clone(), c.column.clone())));
                }
                Change::AlterColumnType { table, column, .. } => {
                    out.columns.insert((table.clone(), column.clone()));
                }
                Change::AlterAttributeType { composite, attribute, .. } => {
                    out.columns.insert((composite.clone(), attribute.clone()));
                    altered.insert(composite);
                }
                // One added again: it calls a dropped function.
                Change::DropColumn { table, column, .. } if b.tables.get(table).is_some_and(|t| t.column(column).is_some()) => {
                    out.columns.insert((table.clone(), column.clone()));
                }
                Change::DropTable { table, .. } => {
                    out.names.insert(table.name.clone());
                }
                Change::DropEnum(e) if exists(b, &e.name) => {
                    out.names.insert(e.name.clone());
                }
                Change::DropDomain(d) => {
                    out.names.insert(d.name.clone());
                }
                Change::DropCompositeType(c) => {
                    out.names.insert(c.name.clone());
                }
                _ => {}
            }
        }
        // A column that stops using such a type does so before the type changes, so a view that
        // reads it goes before that.
        for table in a.tables.values() {
            for c in &table.columns {
                let Some(ty) = &c.type_ref else { continue };
                if out.names.contains(ty) || (!altered.is_empty() && reach(a, ty).iter().any(|held| altered.contains(held))) {
                    out.columns.insert((table.name.clone(), c.name.clone()));
                }
            }
        }
        out
    }

    fn blocks(&self, uses: &Uses) -> bool {
        uses.dependencies
            .iter()
            .any(|d| self.names.contains(&d.name) || d.columns.iter().any(|c| self.columns.contains(&(d.name.clone(), c.clone()))))
            || uses.routines.iter().any(|r| self.routines.contains(r))
            || uses.definition.is_some_and(|text| self.names.iter().any(|name| casts_to_qualified(text, name)))
    }

    fn len(&self) -> usize {
        self.names.len() + self.columns.len() + self.routines.len()
    }

    /// Takes in what of `way` is one of the types `held`, or an attribute of one.
    fn hold_types(&mut self, way: &InTheWay, held: &BTreeSet<QualName>) {
        self.names.extend(way.names.intersection(held).cloned());
        self.columns.extend(way.columns.iter().filter(|(of, _)| held.contains(of)).cloned());
    }

    /// Whether a value of `ty` holds, in `m`, a type of these or an attribute of these.
    fn holds(&self, m: &Model, ty: Option<&QualName>) -> bool {
        ty.is_some_and(|ty| reach(m, ty).iter().any(|held| self.names.contains(held) || self.columns.iter().any(|(of, _)| of == held)))
    }
}

/// Which views and routines can be replaced before what they used and is in the way goes: those whose
/// new version uses nothing that is there only after that ([`Later`]).
struct Replacements<'a> {
    a: &'a Model,
    b: &'a Model,
    /// The views and materialized views of each state.
    old_views: BTreeMap<&'a QualName, Uses<'a>>,
    new_views: BTreeMap<&'a QualName, Uses<'a>>,
    old_routines: BTreeMap<RoutineId, Uses<'a>>,
    new_routines: BTreeMap<RoutineId, Uses<'a>>,
    /// The sequences renamed out of the way ([`renamed_sequences`]), with the new one of each.
    renamed: &'a BTreeMap<&'a QualName, QualName>,
    /// The sequences dropped with an identity before the type of its column changes.
    before_type: &'a BTreeMap<&'a QualName, (QualName, String)>,
    /// The functions called by each column dropped and added again.
    remade: BTreeMap<(QualName, String), &'a [RoutineId]>,
}

/// What a plan can only do after a given view or routine stopped using what it uses.
#[derive(Default)]
struct Later {
    /// What goes, or changes, after that.
    gone: InTheWay,
    /// What is there only after that: the new versions of what is gone, and what is made from them.
    made: InTheWay,
}

impl Later {
    fn len(&self) -> usize {
        self.gone.len() + self.made.len()
    }

    /// Takes in what of `way` something with these `uses` keeps from going.
    fn hold(&mut self, way: &InTheWay, uses: &Uses) {
        for d in &uses.dependencies {
            self.gone.names.extend(way.names.get(&d.name).cloned());
            let columns = d.columns.iter().map(|c| (d.name.clone(), c.clone())).filter(|c| way.columns.contains(c));
            self.gone.columns.extend(columns);
        }
        self.gone.routines.extend(uses.routines.iter().filter(|r| way.routines.contains(r)).cloned());
        if let Some(text) = uses.definition {
            self.gone.names.extend(way.names.iter().filter(|name| casts_to_qualified(text, name)).cloned());
        }
    }
}

impl Replacements<'_> {
    /// Whether the view `name` changes to one that can replace it before what is in its way goes. A
    /// materialized view cannot be replaced.
    fn view(&self, way: &InTheWay, name: &QualName) -> bool {
        let (Some(old), Some(new)) = (self.a.views.get(name), self.b.views.get(name)) else { return false };
        view_changed(old, new) && !view_recreated(old, new) && self.fits(way, self.old_views.get(name), self.new_views.get(name))
    }

    /// Whether the routine `id` changes to one that can.
    fn routine(&self, way: &InTheWay, id: &RoutineId) -> bool {
        let of = |m: &Model| m.functions.get(id).or_else(|| m.procedures.get(id)).cloned();
        let (Some(old), Some(new)) = (of(self.a), of(self.b)) else { return false };
        routine_changed(&old, &new)
            && !routine_recreated(&old, &new)
            && self.fits(way, self.old_routines.get(id), self.new_routines.get(id))
    }

    fn fits(&self, way: &InTheWay, old: Option<&Uses>, new: Option<&Uses>) -> bool {
        old.zip(new).is_some_and(|(old, new)| !self.later(way, old).made.blocks(new))
    }

    /// What can only come after something with these `uses` is replaced or dropped.
    fn later(&self, way: &InTheWay, uses: &Uses) -> Later {
        let mut later = Later::default();
        later.hold(way, uses);
        loop {
            let before = later.len();
            self.add_drops(way, &mut later);
            later.made.names.extend(later.gone.names.iter().cloned());
            later.made.columns.extend(later.gone.columns.iter().cloned());
            later.made.routines.extend(later.gone.routines.iter().cloned());
            self.add_types(&mut later.made);
            self.add_tables(way, &mut later);
            self.add_views_and_routines(way, &mut later);
            if later.len() == before {
                return later;
            }
        }
    }

    /// What a view, routine or table that goes later used goes later still.
    fn add_drops(&self, way: &InTheWay, later: &mut Later) {
        let views: Vec<&Uses> = later.gone.names.iter().filter_map(|n| self.old_views.get(n)).collect();
        let routines: Vec<&Uses> = later.gone.routines.iter().filter_map(|id| self.old_routines.get(id)).collect();
        for uses in views.into_iter().chain(routines) {
            later.hold(way, uses);
            // A sequence is renamed, and the new one created, after what used it is dropped.
            let new = uses.dependencies.iter().filter_map(|d| self.renamed.get(&d.name));
            later.made.names.extend(new.cloned());
        }
        for (sequence, column) in self.before_type {
            if later.gone.names.contains(sequence) {
                later.gone.columns.insert(column.clone());
            }
        }
        for (column, functions) in &self.remade {
            if later.gone.columns.contains(column) {
                later.gone.routines.extend(functions.iter().filter(|f| way.routines.contains(f)).cloned());
            }
        }
        // A domain or composite type goes before the types it is made of.
        let types = later.gone.names.iter().filter(|n| self.a.domains.contains_key(n) || self.a.composites.contains_key(n));
        let held: BTreeSet<QualName> = types.flat_map(|ty| reach(self.a, ty)).collect();
        later.gone.hold_types(way, &held);
        for t in self.a.tables.values() {
            if later.gone.names.contains(&t.name) {
                let sequences = table_sequences(self.a, t);
                let parent = t.partition_of.as_ref().map(|p| p.parent.clone());
                later.gone.names.extend(sequences.into_iter().chain(parent).filter(|n| way.names.contains(n)));
            }
            for c in &t.columns {
                let key = (t.name.clone(), c.name.clone());
                if later.gone.names.contains(&t.name) {
                    later.gone.routines.extend(c.default_functions.iter().filter(|f| way.routines.contains(f)).cloned());
                }
                // A type goes with the change of the columns that hold it.
                let Some(ty) = &c.type_ref else { continue };
                let goes = later.gone.columns.contains(&key) || later.gone.names.contains(&t.name);
                if goes {
                    later.gone.hold_types(way, &reach(self.a, ty));
                } else if way.columns.contains(&key) && self.keeps_type(&key) && later.gone.holds(self.a, Some(ty)) {
                    later.gone.columns.insert(key);
                }
            }
        }
    }

    /// Whether the column is of the same named type in both states, so that it changes with the type.
    /// One that stops using its type does so before the type goes, and waits for nothing that does.
    fn keeps_type(&self, (table, column): &(QualName, String)) -> bool {
        let type_of = |m: &Model| m.tables.get(table)?.column(column)?.type_ref.clone();
        type_of(self.a).is_some_and(|old| type_of(self.b) == Some(old))
    }

    /// New domains and composite types, and new attributes, of a type made later.
    fn add_types(&self, made: &mut InTheWay) {
        for d in self.b.domains.values().filter(|d| !self.a.domains.contains_key(&d.name)) {
            if made.holds(self.b, d.base_ref.as_ref()) {
                made.names.insert(d.name.clone());
            }
        }
        for c in self.b.composites.values() {
            let old = self.a.composites.get(&c.name);
            for at in c.attributes.iter().filter(|at| old.is_none_or(|old| old.attributes.iter().all(|o| o.name != at.name))) {
                if made.holds(self.b, at.type_ref.as_ref()) {
                    made.columns.insert((c.name.clone(), at.name.clone()));
                    if old.is_none() {
                        made.names.insert(c.name.clone());
                    }
                }
            }
        }
    }

    /// New tables and columns of a type, or with a default, made later, the partitions of such a table,
    /// columns that change to such a type or default, and the sequence of an identity added to a column
    /// that is there, or has its type, only later.
    fn add_tables(&self, way: &InTheWay, later: &mut Later) {
        for t in self.b.tables.values() {
            let old = self.a.tables.get(&t.name);
            if old.is_none() && t.partition_of.as_ref().is_some_and(|p| later.made.names.contains(&p.parent)) {
                later.made.names.insert(t.name.clone());
            }
            for c in &t.columns {
                let was = old.and_then(|old| old.column(&c.name));
                let key = (t.name.clone(), c.name.clone());
                let typed = later.made.holds(self.b, c.type_ref.as_ref());
                let default = c.default_functions.iter().any(|f| later.made.routines.contains(f))
                    || c.default_sequences.iter().any(|s| later.made.names.contains(s));
                match was {
                    None if typed || default => {
                        later.made.columns.insert(key.clone());
                        if old.is_none() {
                            later.made.names.insert(t.name.clone());
                        }
                    }
                    Some(was) => {
                        if typed && way.columns.contains(&key) {
                            later.gone.columns.insert(key.clone());
                        }
                        if default {
                            later.gone.routines.extend(was.default_functions.iter().filter(|f| way.routines.contains(f)).cloned());
                        }
                    }
                    None => {}
                }
                let Some(identity) = c.identity.as_ref().filter(|_| was.is_none_or(|was| was.identity.is_none())) else { continue };
                if later.made.names.contains(&t.name) || later.made.columns.contains(&key) {
                    later.made.names.insert(identity.sequence_name(&t.name, &c.name));
                }
            }
        }
    }

    /// New and replaced views and routines that use what is made later. One that is replaced keeps what
    /// it used until then; the planner has a replaced view make its columns.
    fn add_views_and_routines(&self, way: &InTheWay, later: &mut Later) {
        for (name, uses) in &self.new_views {
            if !later.made.blocks(uses) {
                continue;
            }
            let replaced = self.a.views.get(name).zip(self.b.views.get(name)).filter(|_| !way.names.contains(name));
            match replaced {
                Some((old, new)) => {
                    let Some(used) = self.old_views.get(name) else { continue };
                    if view_changed(old, new) || used.dependencies.iter().any(|d| self.renamed.contains_key(&d.name)) {
                        later.made.names.insert((*name).clone());
                        later.hold(way, used);
                    }
                }
                None if way.names.contains(name) || !self.a.materialized_views.contains_key(name) => {
                    later.made.names.insert((*name).clone());
                }
                None => {}
            }
        }
        for (id, uses) in &self.new_routines {
            if !later.made.blocks(uses) {
                continue;
            }
            match self.old_routines.get(id).filter(|_| !way.routines.contains(id)) {
                Some(used) => later.hold(way, used),
                None => {
                    later.made.routines.insert(id.clone());
                }
            }
        }
    }
}

/// What the views and materialized views of `m` use, as `complete` lists their dependencies.
fn view_uses<'a>(
    m: &'a Model,
    complete: impl Fn(&[Dependency], Option<&[ViewColumn]>) -> Vec<Dependency>,
) -> BTreeMap<&'a QualName, Uses<'a>> {
    let views = m.views.values().map(|v| (&v.name, &v.dependencies, &v.routine_dependencies, &v.definition, None));
    let matviews = m.materialized_views.values();
    views
        .chain(matviews.map(|m| (&m.name, &m.dependencies, &m.routine_dependencies, &m.definition, Some(&m.columns[..]))))
        .map(|(name, dependencies, routines, definition, stored)| {
            (name, Uses { dependencies: complete(dependencies, stored), routines, definition: Some(definition) })
        })
        .collect()
}

/// What the functions and procedures of `m` use.
fn routine_uses(m: &Model, complete: impl Fn(&[Dependency], Option<&[ViewColumn]>) -> Vec<Dependency>) -> BTreeMap<RoutineId, Uses<'_>> {
    m.functions
        .values()
        .chain(m.procedures.values())
        .map(|r| (r.id(), Uses { dependencies: complete(&r.dependencies, None), routines: &r.routine_dependencies, definition: None }))
        .collect()
}

/// The views and routines of `a` that `changes`, or the drop of one another, cannot be made
/// around. Those `b` has too are dropped and created again, whether or not they change themselves,
/// except one whose new version can replace it before what it used goes ([`Replacements`]): the
/// replacement keeps its grants, and works while a default, a check or a column uses it.
pub(crate) fn recreated(a: &Model, b: &Model, changes: &[Change]) -> Recreated {
    let mut way = InTheWay::of(a, b, changes);
    let mut out = Recreated::default();
    let renamed = renamed_sequences(changes);
    let before_type = dropped_before_type(changes);
    // Only what goes itself, or is in the way of a changed one, uses these.
    way.names.extend(before_type.keys().map(|sequence| (*sequence).clone()));
    let uses_renamed = |dependencies: &[Dependency]| dependencies.iter().any(|d| renamed.contains_key(&d.name));
    // Those dropped and created again for what they are themselves. A materialized view cannot be
    // replaced, so one that uses a renamed sequence is too. One that goes for good and uses a renamed
    // sequence is in the way of what starts using the new one.
    let gone = |n: &QualName, dependencies: &[Dependency]| exists(b, n) || relation_exists(b, n) || uses_renamed(dependencies);
    let rebuilt = |m: &MaterializedView| uses_renamed(&m.dependencies);
    let views = a.views.iter().filter(|(n, v)| b.views.get(*n).map_or_else(|| gone(n, &v.dependencies), |new| view_recreated(v, new)));
    let matviews = a.materialized_views.iter().filter(|(n, m)| {
        b.materialized_views.get(*n).map_or_else(|| gone(n, &m.dependencies), |new| rebuilt(m) || matview_recreated(m, new))
    });
    out.views.extend(views.map(|(n, _)| n.clone()).chain(matviews.map(|(n, _)| n.clone())));
    for (old, new, other) in [(&a.functions, &b.functions, &b.procedures), (&a.procedures, &b.procedures, &b.functions)] {
        let own = old.iter().filter(|(id, r)| {
            new.get(*id).map_or_else(|| other.contains_key(*id) || uses_renamed(&r.dependencies), |n| routine_recreated(r, n))
        });
        out.routines.extend(own.map(|(id, _)| id.clone()));
    }
    way.names.extend(out.views.iter().cloned());
    way.routines.extend(out.routines.iter().cloned());
    let replaced_views = a.views.values().filter(|v| uses_renamed(&v.dependencies));
    out.replaced_views.extend(replaced_views.map(|v| v.name.clone()));
    let replaced_routines = a.functions.values().chain(a.procedures.values()).filter(|r| uses_renamed(&r.dependencies));
    out.replaced_routines.extend(replaced_routines.map(Routine::id));
    if way.names.is_empty() && way.columns.is_empty() && way.routines.is_empty() {
        return out;
    }

    // Then those that use what goes, until nothing more does.
    let before = |dependencies: &[Dependency], stored: Option<&[ViewColumn]>| {
        let mut all = all_dependencies(a, dependencies, stored);
        // A partition is detached from a parent that goes for good: what reads it can stay.
        all.retain(|d| {
            let outlived = a.tables.contains_key(&d.name) && !exists(b, &d.name) && !relation_exists(b, &d.name);
            !outlived || dependencies.iter().any(|own| own.name == d.name)
        });
        all
    };
    // A partition attached to another table is still its old parent's while that one changes.
    let after =
        |dependencies: &[Dependency], stored: Option<&[ViewColumn]>| all_dependencies(a, &all_dependencies(b, dependencies, stored), None);
    let replacements = Replacements {
        a,
        b,
        old_views: view_uses(a, before),
        new_views: view_uses(b, after),
        old_routines: routine_uses(a, before),
        new_routines: routine_uses(b, after),
        renamed: &renamed,
        before_type: &before_type,
        remade: changes
            .iter()
            .filter_map(|c| match c {
                Change::DropColumn { table, column, functions, .. } => Some(((table.clone(), column.clone()), &functions[..])),
                _ => None,
            })
            .collect(),
    };
    loop {
        // One that can be replaced now may not be once more is in the way: each round asks again.
        let before = out.views.len() + out.routines.len();
        for (name, uses) in &replacements.old_views {
            if !out.views.contains(*name) && way.blocks(uses) && !replacements.view(&way, name) {
                out.views.insert((*name).clone());
                way.names.insert((*name).clone());
            }
        }
        for (id, uses) in &replacements.old_routines {
            if !out.routines.contains(id) && way.blocks(uses) && !replacements.routine(&way, id) {
                out.routines.insert(id.clone());
                way.routines.insert(id.clone());
            }
        }
        if out.views.len() + out.routines.len() == before {
            return out;
        }
    }
}

/// The sequences that `t` of `m` owns, its identities' included, or that its defaults read: none goes
/// before the table does.
fn table_sequences(m: &Model, t: &Table) -> BTreeSet<QualName> {
    let owned = m.sequences.values().filter(|s| s.owned_by.as_ref().is_some_and(|o| o.table == t.name)).map(|s| s.name.clone());
    let identities = t.columns.iter().filter_map(|c| Some(c.identity.as_ref()?.sequence_name(&t.name, &c.name)));
    owned.chain(identities).chain(t.columns.iter().flat_map(|c| c.default_sequences.iter().cloned())).collect()
}

/// The sequences `change` drops, an identity's and those a dropped table or column owns included.
fn dropped_sequences(change: &Change) -> &[QualName] {
    match change {
        Change::DropSequence(s) => std::slice::from_ref(&s.name),
        Change::DropIdentity { sequence, .. } => std::slice::from_ref(sequence),
        Change::DropTable { owned_sequences, .. } | Change::DropColumn { owned_sequences, .. } => owned_sequences,
        _ => &[],
    }
}

/// The sequences the planner renames before it creates the one that goes on from them, and drops
/// after (`pgmig_plan`, "Sequences"), each with the new one: what uses one can be replaced in between. A sequence that
/// several identities go on from, or that is kept, is not renamed.
fn renamed_sequences(changes: &[Change]) -> BTreeMap<&QualName, QualName> {
    let mut dropped = BTreeSet::new();
    let mut continued: BTreeMap<&QualName, Vec<QualName>> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for change in changes {
        match change {
            Change::DropSequence(s) => {
                dropped.insert(&s.name);
            }
            Change::AddIdentity { table, column, identity, continues: Some(from), .. } => {
                continued.entry(&from.name).or_default().push(identity.sequence_name(table, column));
            }
            // Its new sequence is always one this diff creates.
            Change::DropIdentity { sequence, continued_by: Some(new), .. } => {
                out.insert(sequence, new.name.clone());
            }
            _ => {}
        }
    }
    for (name, mut new) in continued {
        if new.len() == 1 && dropped.contains(name) {
            out.extend(new.pop().map(|new| (name, new)));
        }
    }
    out
}

/// The sequences dropped with an identity (and not gone on from) before the type of its column changes,
/// each with that column.
fn dropped_before_type(changes: &[Change]) -> BTreeMap<&QualName, (QualName, String)> {
    let typed: BTreeSet<(&QualName, &String)> = changes
        .iter()
        .filter_map(|c| if let Change::AlterColumnType { table, column, .. } = c { Some((table, column)) } else { None })
        .collect();
    let dropped = changes.iter().filter_map(|c| match c {
        Change::DropIdentity { table, column, sequence, continued_by: None } if typed.contains(&(table, column)) => {
            Some((sequence, (table.clone(), column.clone())))
        }
        _ => None,
    });
    dropped.collect()
}

/// Whether `m` has a relation called `name`, sequences and identities' sequences included.
fn relation_exists(m: &Model, name: &QualName) -> bool {
    m.tables.contains_key(name)
        || m.views.contains_key(name)
        || m.materialized_views.contains_key(name)
        || m.sequences.contains_key(name)
        || m.tables.values().any(|t| {
            t.columns.iter().any(|c| c.identity.as_ref().is_some_and(|identity| identity.sequence_name(&t.name, &c.name) == *name))
        })
}

/// Whether `m` has a relation (other than a sequence) or type called `name`.
fn exists(m: &Model, name: &QualName) -> bool {
    m.tables.contains_key(name)
        || m.views.contains_key(name)
        || m.materialized_views.contains_key(name)
        || m.enums.contains_key(name)
        || m.domains.contains_key(name)
        || m.composites.contains_key(name)
}

/// Whether a view's body changes.
pub(crate) fn view_changed(old: &View, new: &View) -> bool {
    old.definition != new.definition || old.columns != new.columns
}

/// Whether a view must be dropped and created again for its own change.
pub(crate) fn view_recreated(old: &View, new: &View) -> bool {
    view_changed(old, new) && !ViewColumn::replaceable(&old.columns, &new.columns)
}

/// Whether a routine must be dropped and created again for its own change.
pub(crate) fn routine_recreated(old: &Routine, new: &Routine) -> bool {
    (old.result_ref != new.result_ref || routine_changed(old, new)) && !old.replaceable(new)
}

/// `dependencies`, with what the catalog does not record: a partition's columns are its ancestors'
/// too, whose changes reach it, and a materialized view (`stored`: its columns) that stores a value
/// of a row or composite type uses every column of the type.
pub(crate) fn all_dependencies(m: &Model, dependencies: &[Dependency], stored: Option<&[ViewColumn]>) -> Vec<Dependency> {
    let mut out = dependencies.to_vec();
    for d in dependencies.iter().filter(|d| !d.columns.is_empty()) {
        for ancestor in m.partition_ancestors(&d.name) {
            add(&mut out, &ancestor.name, d.columns.iter());
        }
    }
    for ty in stored.unwrap_or_default().iter().filter_map(|c| c.type_ref.as_ref()) {
        for held in reach(m, ty) {
            if let Some(c) = m.composites.get(&held) {
                add(&mut out, &held, c.attributes.iter().map(|at| &at.name));
            } else if let Some(columns) = m.table_columns(&held) {
                add(&mut out, &held, columns.iter().map(|c| &c.name));
            }
        }
    }
    out
}

/// Adds `columns` of `name` to `dependencies`.
fn add<'a>(dependencies: &mut Vec<Dependency>, name: &QualName, columns: impl Iterator<Item = &'a String>) {
    let at = dependencies.iter().position(|d| d.name == *name).unwrap_or_else(|| {
        dependencies.push(Dependency { name: name.clone(), columns: Vec::new() });
        dependencies.len() - 1
    });
    for c in columns {
        if !dependencies[at].columns.contains(c) {
            dependencies[at].columns.push(c.clone());
        }
    }
}

/// Gives the views and routines in `changes` all their dependencies ([`all_dependencies`]), which
/// order them against the changes to what they use.
pub(crate) fn complete_dependencies(a: &Model, b: &Model, changes: &mut [Change]) {
    let complete = |m: &Model, dependencies: &mut Vec<Dependency>, stored: Option<&[ViewColumn]>| {
        *dependencies = all_dependencies(m, dependencies, stored);
    };
    for change in changes {
        match change {
            Change::CreateView(v) => complete(b, &mut v.dependencies, None),
            Change::DropView(v) => complete(a, &mut v.dependencies, None),
            Change::ReplaceView { from, to } => {
                complete(a, &mut from.dependencies, None);
                complete(b, &mut to.dependencies, None);
            }
            Change::CreateMaterializedView(v) => complete(b, &mut v.dependencies, Some(&v.columns)),
            Change::DropMaterializedView(v) => complete(a, &mut v.dependencies, Some(&v.columns)),
            Change::CreateFunction(r) | Change::CreateProcedure(r) => complete(b, &mut r.dependencies, None),
            Change::DropFunction(r) | Change::DropProcedure(r) => complete(a, &mut r.dependencies, None),
            Change::ReplaceFunction { from, to } | Change::ReplaceProcedure { from, to } => {
                complete(a, &mut from.dependencies, None);
                complete(b, &mut to.dependencies, None);
            }
            _ => {}
        }
    }
}
