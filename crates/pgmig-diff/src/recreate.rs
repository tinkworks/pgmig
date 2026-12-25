//! Which views, materialized views, functions and procedures must be dropped before other changes
//! and created again after them (see the crate doc, "Dependent objects").

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Dependency, MaterializedView, Model, QualName, Routine, RoutineId, View};

use crate::{Change, ViewColumn, casts_to, matview_recreated, reach, routine_changed};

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
    /// Relations and types dropped (and, unless only a dependent of another one, created again).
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
    /// What `changes` (all but the views' and routines' own) drop and create again, or change the
    /// type of.
    fn of(a: &Model, b: &Model, changes: &[Change]) -> InTheWay {
        let mut out = InTheWay::default();
        // Composite types with an attribute that changes type: Postgres refuses it while a
        // column holds the type.
        let mut altered: BTreeSet<&QualName> = BTreeSet::new();
        let renamed = renamed_sequences(changes);
        for change in changes {
            let gone = dropped_sequences(change).iter().filter(|s| !renamed.contains(s) && relation_exists(b, s));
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
                Change::DropTable { table, .. } if exists(b, &table.name) || relation_exists(b, &table.name) => {
                    out.names.insert(table.name.clone());
                }
                Change::DropEnum(e) if exists(b, &e.name) => {
                    out.names.insert(e.name.clone());
                }
                Change::DropDomain(d) if exists(b, &d.name) => {
                    out.names.insert(d.name.clone());
                }
                Change::DropCompositeType(c) if exists(b, &c.name) => {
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
            || uses.definition.is_some_and(|text| self.names.iter().any(|name| casts_to(text, name)))
    }
}

/// The views and routines of `a` that `changes`, or the drop of one another, cannot be made
/// around. Those `b` has too are dropped and created again, whether or not they change themselves.
pub(crate) fn recreated(a: &Model, b: &Model, changes: &[Change]) -> Recreated {
    let mut way = InTheWay::of(a, b, changes);
    let mut out = Recreated::default();
    let renamed = renamed_sequences(changes);
    let uses_renamed = |dependencies: &[Dependency]| dependencies.iter().any(|d| renamed.contains(&d.name));
    // Those dropped and created again for what they are themselves. A materialized view cannot be
    // replaced, so one that uses a renamed sequence is too.
    let taken = |n: &QualName| exists(b, n) || relation_exists(b, n);
    let rebuilt = |m: &MaterializedView| uses_renamed(&m.dependencies);
    let views = a.views.iter().filter(|(n, v)| b.views.get(*n).map_or_else(|| taken(n), |new| view_recreated(v, new)));
    let matviews = a
        .materialized_views
        .iter()
        .filter(|(n, m)| b.materialized_views.get(*n).map_or_else(|| taken(n), |new| rebuilt(m) || matview_recreated(m, new)));
    out.views.extend(views.map(|(n, _)| n.clone()).chain(matviews.map(|(n, _)| n.clone())));
    for (old, new, other) in [(&a.functions, &b.functions, &b.procedures), (&a.procedures, &b.procedures, &b.functions)] {
        let own = old.iter().filter(|(id, r)| new.get(*id).map_or_else(|| other.contains_key(*id), |n| routine_recreated(r, n)));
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
    let views: Vec<(&QualName, Uses)> = a
        .views
        .values()
        .map(|v| (&v.name, &v.dependencies, &v.routine_dependencies, &v.definition, None))
        .chain(
            a.materialized_views.values().map(|m| (&m.name, &m.dependencies, &m.routine_dependencies, &m.definition, Some(&m.columns[..]))),
        )
        .map(|(name, dependencies, routines, definition, stored)| {
            (name, Uses { dependencies: all_dependencies(a, dependencies, stored), routines, definition: Some(definition) })
        })
        .collect();
    let routines: Vec<(RoutineId, Uses)> = a
        .functions
        .values()
        .chain(a.procedures.values())
        .map(|r| {
            (r.id(), Uses { dependencies: all_dependencies(a, &r.dependencies, None), routines: &r.routine_dependencies, definition: None })
        })
        .collect();
    loop {
        let before = out.views.len() + out.routines.len();
        for (name, uses) in &views {
            if !out.views.contains(*name) && way.blocks(uses) {
                out.views.insert((*name).clone());
                way.names.insert((*name).clone());
            }
        }
        for (id, uses) in &routines {
            if !out.routines.contains(id) && way.blocks(uses) {
                out.routines.insert(id.clone());
                way.routines.insert(id.clone());
            }
        }
        if out.views.len() + out.routines.len() == before {
            return out;
        }
    }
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
/// after (`pgmig_plan`, "Sequences"): what uses one can be replaced in between. A sequence that
/// several identities go on from, or that is kept, is not renamed.
fn renamed_sequences(changes: &[Change]) -> BTreeSet<&QualName> {
    let mut dropped = BTreeSet::new();
    let mut continued: BTreeMap<&QualName, usize> = BTreeMap::new();
    let mut out = BTreeSet::new();
    for change in changes {
        match change {
            Change::DropSequence(s) => {
                dropped.insert(&s.name);
            }
            Change::AddIdentity { continues: Some(from), .. } => *continued.entry(&from.name).or_default() += 1,
            // Its new sequence is always one this diff creates.
            Change::DropIdentity { sequence, continued_by: Some(_), .. } => {
                out.insert(sequence);
            }
            _ => {}
        }
    }
    out.extend(continued.into_iter().filter(|(name, n)| *n == 1 && dropped.contains(name)).map(|(name, _)| name));
    out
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

/// Whether a view must be dropped and created again for its own change.
pub(crate) fn view_recreated(old: &View, new: &View) -> bool {
    (old.definition != new.definition || old.columns != new.columns) && !ViewColumn::replaceable(&old.columns, &new.columns)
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
