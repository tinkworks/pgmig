//! Column defaults, checks and indexes dropped before their tables (see the crate doc, "Dependent objects").

use std::collections::BTreeSet;

use pgmig_model::{Routine, RoutineId};

use crate::Change;

/// Adds a [`Change::DropDefault`] for each default of a dropped table that calls a dropped function
/// which uses anything: the table has to go before the function, and whatever the function uses may
/// have to go, or change, between the function and the table. Which of them do is not worked out
/// here: a default dropped without need does no harm. The same goes for a check, an exclusion constraint and
/// an index that calls one ([`Change::DropConstraint`], [`Change::DropIndex`]).
///
/// A generated column's expression cannot be dropped as a default; the planner orders those.
pub(crate) fn drop_defaults_first(changes: &mut Vec<Change>) {
    let dropped: BTreeSet<RoutineId> = changes
        .iter()
        .filter_map(|c| match c {
            Change::DropFunction(r) | Change::DropProcedure(r) if uses_anything(r) => Some(r.id()),
            _ => None,
        })
        .collect();
    let mut first = Vec::new();
    for change in changes.iter_mut() {
        let Change::DropTable { table, ancestors, .. } = change else { continue };
        let calls = |functions: &[RoutineId]| functions.iter().any(|f| dropped.contains(f));
        for c in table.columns.iter_mut().filter(|c| c.generated.is_none() && calls(&c.default_functions)) {
            c.default = None;
            first.push(Change::DropDefault {
                table: table.name.clone(),
                column: c.name.clone(),
                sequences: std::mem::take(&mut c.default_sequences),
                functions: std::mem::take(&mut c.default_functions),
                // Not ordered after its ancestors' changes: the table goes, whatever they set.
                ancestors: Vec::new(),
            });
        }
        let constraints = table.constraints.extract_if(.., |c| calls(&c.functions));
        first.extend(constraints.map(|constraint| Change::DropConstraint {
            table: table.name.clone(),
            constraint,
            ancestors: ancestors.clone(),
        }));
        let indexes = table.indexes.extract_if(.., |i| calls(&i.functions));
        first.extend(indexes.map(|index| Change::DropIndex { table: table.name.clone(), index }));
    }
    changes.extend(first);
}

/// Whether `r` names a relation, type or routine of the model.
fn uses_anything(r: &Routine) -> bool {
    !r.dependencies.is_empty()
        || !r.routine_dependencies.is_empty()
        || r.result_ref.is_some()
        || r.args.iter().any(|a| a.type_ref.is_some())
}
