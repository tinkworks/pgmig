//! What calls a dropped function outside of views and routines: checks, defaults, generated columns and
//! indexes, which go before it (see the crate doc, "Dependent objects").

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Column, Constraint, Index, Model, QualName, RoutineId};

use crate::Change;
use crate::partitions::ancestor_names;

/// The functions and procedures a diff drops, for good or to create them again.
#[derive(Debug, Default)]
pub(crate) struct Dropped {
    routines: BTreeSet<RoutineId>,
}

impl Dropped {
    /// Takes in the routines `changes` drop. Whether something of `a` that can go before them calls a new one.
    pub(crate) fn extend(&mut self, a: &Model, changes: &[Change]) -> bool {
        let dropped = changes.iter().filter_map(|c| match c {
            Change::DropFunction(r) | Change::DropProcedure(r) => Some(r.id()),
            _ => None,
        });
        let new: BTreeSet<RoutineId> = dropped.filter(|id| !self.routines.contains(id)).collect();
        let called = !new.is_empty() && called(a).any(|id| new.contains(id));
        self.routines.extend(new);
        called
    }

    pub(crate) fn calls(&self, functions: &[RoutineId]) -> bool {
        functions.iter().any(|f| self.routines.contains(f))
    }

    /// Whether a generated column must be dropped and added again: it stays as it is, or its new expression calls
    /// one of these too, so it could be set neither before the function goes nor after.
    pub(crate) fn remakes(&self, old: &Column, new: &Column) -> bool {
        let (Some(from), Some(to)) = (&old.generated, &new.generated) else { return false };
        self.calls(&old.default_functions) && (from == to || (from.kind == to.kind && self.calls(&new.default_functions)))
    }

    /// Takes what calls one of these, or uses a generated column that does, out of `a`, and returns the changes
    /// that drop it: the diff of what is left with `b` makes it again. `a` and `b` are
    /// [prepared](crate::partitions::prepare). What goes with a table or column that `b` lacks is left alone.
    /// The changes are in the order they can run in: foreign keys, then indexes, then columns.
    pub(crate) fn take_from(&self, a: &mut Model, b: &Model) -> Vec<Change> {
        let (mut keys, mut changes, mut columns) = (Vec::new(), Vec::new(), Vec::new());
        if self.routines.is_empty() {
            return changes;
        }
        let remade = self.take_columns(a, b, &mut columns);
        self.take_domains(a, b, &mut changes);
        let uses = |table: &QualName, columns: &[String]| remade.get(table).is_some_and(|gone| columns.iter().any(|c| gone.contains(c)));
        let index = |table: &QualName, i: &Index| self.calls(&i.functions) || uses(table, &i.columns);
        let constraint = |table: &QualName, c: &Constraint| {
            self.calls(&c.functions) || uses(table, &c.columns) || c.references.as_ref().is_some_and(|r| uses(&r.table, &r.columns))
        };
        // The indexes that go, a constraint's (of its name) included.
        let mut gone: BTreeSet<(QualName, String)> = BTreeSet::new();
        for t in a.tables.values_mut().filter(|t| b.tables.contains_key(&t.name)) {
            let table = t.name.clone();
            for i in t.indexes.extract_if(.., |i| index(&table, i)) {
                gone.insert((table.clone(), i.name.clone()));
                changes.push(Change::DropIndex { table: table.clone(), index: i });
            }
            for c in t.constraints.extract_if(.., |c| constraint(&table, c)) {
                gone.insert((table.clone(), c.name.clone()));
                let first = if c.references.is_some() { &mut keys } else { &mut changes };
                first.push(Change::DropConstraint { table: table.clone(), constraint: c, ancestors: Vec::new() });
            }
            // A partition's copies go with its parent's.
            t.inherited.indexes.retain(|i| !index(&table, i));
            t.inherited.constraints.retain(|c| !constraint(&table, c));
        }
        // A foreign key goes before the index it uses.
        for t in a.tables.values_mut().filter(|t| b.tables.contains_key(&t.name)) {
            let uses_gone = |c: &mut Constraint| {
                let index = c.references.as_ref().and_then(|r| Some((r.table.clone(), r.constraint.clone()?)));
                index.is_some_and(|i| gone.contains(&i))
            };
            for c in t.constraints.extract_if(.., uses_gone) {
                keys.push(Change::DropConstraint { table: t.name.clone(), constraint: c, ancestors: Vec::new() });
            }
        }
        for m in a.materialized_views.values_mut().filter(|m| b.materialized_views.contains_key(&m.name)) {
            for i in m.indexes.extract_if(.., |i| self.calls(&i.functions)) {
                changes.push(Change::DropIndex { table: m.name.clone(), index: i });
            }
        }
        keys.extend(changes);
        for change in &mut keys {
            if let Change::DropConstraint { table, ancestors, .. } = change {
                *ancestors = ancestor_names(a, table).into_iter().collect();
            }
        }
        keys.extend(columns);
        keys
    }

    /// The defaults and generated columns of tables. Returns the generated columns taken, by table, those of
    /// the partitions of it included.
    fn take_columns(&self, a: &mut Model, b: &Model, changes: &mut Vec<Change>) -> BTreeMap<QualName, BTreeSet<String>> {
        let mut partitions: BTreeMap<QualName, BTreeSet<QualName>> = BTreeMap::new();
        for m in [&*a, b] {
            for t in m.tables.values().filter(|t| t.partition_of.is_some()) {
                for ancestor in m.partition_ancestors(&t.name) {
                    partitions.entry(ancestor.name.clone()).or_default().insert(t.name.clone());
                }
            }
        }
        let mut remade: BTreeMap<QualName, BTreeSet<String>> = BTreeMap::new();
        for t in a.tables.values_mut() {
            let Some(new) = b.tables.get(&t.name) else { continue };
            let under = partitions.get(&t.name);
            let goes = |c: &mut Column| new.column(&c.name).is_some_and(|n| self.remakes(c, n));
            for c in t.columns.extract_if(.., goes) {
                for of in under.into_iter().flatten().chain([&t.name]) {
                    remade.entry(of.clone()).or_default().insert(c.name.clone());
                }
                changes.push(Change::DropColumn {
                    table: t.name.clone(),
                    column: c.name,
                    type_ref: c.type_ref,
                    sequences: c.default_sequences,
                    owned_sequences: Vec::new(),
                    functions: c.default_functions,
                    partitions: under.into_iter().flatten().cloned().collect(),
                    not_null_names: vec![],
                });
            }
            let defaults = t.columns.iter_mut().filter(|c| c.generated.is_none() && new.column(&c.name).is_some());
            for c in defaults.filter(|c| self.calls(&c.default_functions)) {
                c.default = None;
                changes.push(Change::DropDefault {
                    table: t.name.clone(),
                    column: c.name.clone(),
                    sequences: std::mem::take(&mut c.default_sequences),
                    functions: std::mem::take(&mut c.default_functions),
                    ancestors: Vec::new(),
                });
            }
        }
        remade
    }

    /// The defaults and checks of domains.
    fn take_domains(&self, a: &mut Model, b: &Model, changes: &mut Vec<Change>) {
        for d in a.domains.values_mut().filter(|d| b.domains.contains_key(&d.name)) {
            if self.calls(&d.default_functions) {
                d.default = None;
                changes.push(Change::DropDomainDefault { name: d.name.clone(), functions: std::mem::take(&mut d.default_functions) });
            }
            for c in d.constraints.extract_if(.., |c| self.calls(&c.functions)) {
                changes.push(Change::DropDomainConstraint { domain: d.name.clone(), constraint: c });
            }
        }
    }
}

/// The routines that the tables, domains and materialized views of `m` call.
fn called(m: &Model) -> impl Iterator<Item = &RoutineId> {
    let tables = m.tables.values().flat_map(|t| {
        let columns = t.columns.iter().flat_map(|c| &c.default_functions);
        columns.chain(t.constraints.iter().flat_map(|c| &c.functions)).chain(t.indexes.iter().flat_map(|i| &i.functions))
    });
    let domains = m.domains.values().flat_map(|d| d.default_functions.iter().chain(d.constraints.iter().flat_map(|c| &c.functions)));
    tables.chain(domains).chain(m.materialized_views.values().flat_map(|v| v.indexes.iter().flat_map(|i| &i.functions)))
}

/// Whether one of `functions` uses a table or view of `m`, itself or through others: `CREATE TABLE` cannot
/// have a check that calls it, as the table may be what it uses.
pub(crate) fn reads_relations(m: &Model, functions: &[RoutineId]) -> bool {
    let mut seen: BTreeSet<&RoutineId> = BTreeSet::new();
    let mut stack: Vec<&RoutineId> = functions.iter().collect();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(r) = m.functions.get(id).or_else(|| m.procedures.get(id)) else { continue };
        let relation = |n: &QualName| m.tables.contains_key(n) || m.views.contains_key(n) || m.materialized_views.contains_key(n);
        if r.dependencies.iter().any(|d| relation(&d.name)) {
            return true;
        }
        stack.extend(&r.routine_dependencies);
    }
    false
}
