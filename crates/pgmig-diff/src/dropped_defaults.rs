//! Column defaults dropped before their tables (see the crate doc, "Dependent objects").

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Dependency, QualName, RoutineId};

use crate::Change;

/// Something a plan drops. Relations and types share names (a table's row type has the table's).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Dropped {
    Named(QualName),
    Routine(RoutineId),
}

/// Adds a [`Change::DropDefault`] for each default of a dropped table that calls a dropped function
/// which uses the table (directly or through other dropped objects): the table would have to go
/// before the function, and the function before the table.
pub(crate) fn drop_defaults_first(changes: &mut Vec<Change>) {
    let uses = uses(changes);
    let reaches = |from: &RoutineId, table: &QualName| {
        let to = Dropped::Named(table.clone());
        let mut seen = BTreeSet::new();
        let mut stack = vec![Dropped::Routine(from.clone())];
        while let Some(at) = stack.pop() {
            if at == to {
                return true;
            }
            if let Some(next) = uses.get(&at)
                && seen.insert(at)
            {
                stack.extend(next.iter().cloned());
            }
        }
        false
    };
    let mut first = Vec::new();
    for change in changes.iter_mut() {
        let Change::DropTable { table, .. } = change else { continue };
        for c in table.columns.iter_mut().filter(|c| c.default_functions.iter().any(|f| reaches(f, &table.name))) {
            let functions = std::mem::take(&mut c.default_functions);
            // A generated column's expression cannot be dropped as a default. Its function goes
            // before the table, which only `CASCADE` can do.
            if c.generated.is_some() {
                continue;
            }
            c.default = None;
            first.push(Change::DropDefault {
                table: table.name.clone(),
                column: c.name.clone(),
                sequences: std::mem::take(&mut c.default_sequences),
                functions,
                // Not ordered after its ancestors' changes: the table goes, whatever they set.
                ancestors: Vec::new(),
            });
        }
    }
    changes.extend(first);
}

/// What each dropped object uses, by the drops in `changes`.
fn uses(changes: &[Change]) -> BTreeMap<Dropped, Vec<Dropped>> {
    let mut out: BTreeMap<Dropped, Vec<Dropped>> = BTreeMap::new();
    let named = |names: Vec<&QualName>| names.into_iter().cloned().map(Dropped::Named).collect::<Vec<_>>();
    let of = |dependencies: &[Dependency], routines: &[RoutineId]| {
        let names = dependencies.iter().map(|d| Dropped::Named(d.name.clone()));
        names.chain(routines.iter().cloned().map(Dropped::Routine)).collect::<Vec<_>>()
    };
    for change in changes {
        let (dropped, used) = match change {
            Change::DropTable { table: t, owned_sequences, .. } => {
                let table = Dropped::Named(t.name.clone());
                // Its sequences go with it: what uses one uses the table.
                for s in owned_sequences {
                    out.entry(Dropped::Named(s.clone())).or_default().push(table.clone());
                }
                let mut used = named(t.columns.iter().filter_map(|c| c.type_ref.as_ref()).collect());
                used.extend(t.columns.iter().flat_map(|c| &c.default_functions).cloned().map(Dropped::Routine));
                used.extend(named(t.constraints.iter().filter_map(|c| c.references.as_ref()).map(|r| &r.table).collect()));
                used.extend(named(t.partition_of.iter().map(|p| &p.parent).collect()));
                (table, used)
            }
            Change::DropView(v) => (Dropped::Named(v.name.clone()), of(&v.dependencies, &v.routine_dependencies)),
            Change::DropMaterializedView(m) => (Dropped::Named(m.name.clone()), of(&m.dependencies, &m.routine_dependencies)),
            Change::DropFunction(r) | Change::DropProcedure(r) => (Dropped::Routine(r.id()), of(&r.dependencies, &r.routine_dependencies)),
            Change::DropDomain(d) => (Dropped::Named(d.name.clone()), named(d.base_ref.iter().collect())),
            Change::DropCompositeType(c) => {
                (Dropped::Named(c.name.clone()), named(c.attributes.iter().filter_map(|a| a.type_ref.as_ref()).collect()))
            }
            _ => continue,
        };
        out.entry(dropped).or_default().extend(used);
    }
    out
}
