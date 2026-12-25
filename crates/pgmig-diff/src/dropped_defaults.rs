//! Column defaults dropped before their tables (see the crate doc, "Dependent objects").

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Dependency, QualName, RoutineId, Table};

use crate::Change;

/// Something a plan drops, or a column that changes type. Relations and types share names (a table's
/// row type has the table's).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Dropped {
    Named(QualName),
    /// A column, or a composite type's attribute, whose table or type stays.
    Column(QualName, String),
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

/// What each dropped object uses, by the drops in `changes`. It follows what the planner makes each
/// drop wait for (`releases` in `pgmig_plan`): a link missing here is a cycle there, while one too
/// many only drops a default earlier than needed.
fn uses(changes: &[Change]) -> BTreeMap<Dropped, Vec<Dropped>> {
    let mut out: BTreeMap<Dropped, Vec<Dropped>> = BTreeMap::new();
    for change in changes {
        let (dropped, used) = match change {
            Change::DropTable { table: t, owned_sequences, .. } => {
                let table = Dropped::Named(t.name.clone());
                own(&mut out, owned_sequences, &table);
                (table, used_by_table(t))
            }
            Change::DropColumn { table, column, type_ref, sequences, owned_sequences } => {
                let column = Dropped::Column(table.clone(), column.clone());
                own(&mut out, owned_sequences, &column);
                (column, named(type_ref.iter().chain(sequences)))
            }
            // What reads the column goes before the change, which goes before the old type.
            Change::AlterColumnType { table, column, old_type_ref, .. } => {
                (Dropped::Column(table.clone(), column.clone()), named(old_type_ref))
            }
            Change::DropAttribute { composite, attribute, type_ref } => {
                (Dropped::Column(composite.clone(), attribute.clone()), named(type_ref))
            }
            // What holds the composite type goes before the change too.
            Change::AlterAttributeType { composite, attribute, old_type_ref, holders, .. } => {
                for held in holders.iter().chain([composite]) {
                    out.entry(Dropped::Named(held.clone())).or_default().extend(named(old_type_ref));
                }
                (Dropped::Column(composite.clone(), attribute.clone()), named(old_type_ref))
            }
            // The changes to the parent go before a dropped partition's detach.
            Change::DetachPartition { table, parent, .. } => (Dropped::Named(parent.clone()), named([table])),
            Change::DropView(v) => (Dropped::Named(v.name.clone()), depended(&v.dependencies, &v.routine_dependencies)),
            Change::DropMaterializedView(m) => (Dropped::Named(m.name.clone()), depended(&m.dependencies, &m.routine_dependencies)),
            Change::DropFunction(r) | Change::DropProcedure(r) => {
                (Dropped::Routine(r.id()), depended(&r.dependencies, &r.routine_dependencies))
            }
            Change::DropDomain(d) => (Dropped::Named(d.name.clone()), named(&d.base_ref)),
            Change::DropCompositeType(c) => {
                (Dropped::Named(c.name.clone()), named(c.attributes.iter().filter_map(|a| a.type_ref.as_ref())))
            }
            _ => continue,
        };
        out.entry(dropped).or_default().extend(used);
    }
    out
}

fn named<'a>(names: impl IntoIterator<Item = &'a QualName>) -> Vec<Dropped> {
    names.into_iter().cloned().map(Dropped::Named).collect()
}

fn columns<'a>(table: &'a QualName, columns: &'a [String]) -> impl Iterator<Item = Dropped> + 'a {
    columns.iter().map(|c| Dropped::Column(table.clone(), c.clone()))
}

/// `sequences` go with their `owner`: what uses one uses the owner.
fn own(uses: &mut BTreeMap<Dropped, Vec<Dropped>>, sequences: &[QualName], owner: &Dropped) {
    for s in sequences {
        uses.entry(Dropped::Named(s.clone())).or_default().push(owner.clone());
    }
}

fn used_by_table(t: &Table) -> Vec<Dropped> {
    let mut used = named(t.columns.iter().flat_map(|c| c.type_ref.iter().chain(&c.default_sequences)));
    used.extend(t.columns.iter().flat_map(|c| &c.default_functions).cloned().map(Dropped::Routine));
    for r in t.constraints.iter().filter_map(|c| c.references.as_ref()) {
        used.push(Dropped::Named(r.table.clone()));
        used.extend(columns(&r.table, &r.columns));
    }
    used.extend(named(t.partition_of.iter().map(|p| &p.parent)));
    used
}

/// What a view or routine uses.
fn depended(dependencies: &[Dependency], routines: &[RoutineId]) -> Vec<Dropped> {
    let mut used = named(dependencies.iter().map(|d| &d.name));
    used.extend(dependencies.iter().flat_map(|d| columns(&d.name, &d.columns)));
    used.extend(routines.iter().cloned().map(Dropped::Routine));
    used
}
