//! The names of `NOT NULL` constraints (see the crate doc, "Names of `NOT NULL` constraints").

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Column, Model, QualName, Table, default_not_null_name};

use crate::Change;
use crate::partitions::Prepared;

/// The name the `NOT NULL` constraint of `column` has while the plan gives its own name to another
/// column's: that of a column that goes, or of two that trade names.
pub fn temporary_not_null_name(column: &str) -> String {
    format!("pgmig_not_null_{column}")
}

/// The columns of a table with the name of their `NOT NULL` constraint; `None` for one that can be null.
type Names = BTreeMap<String, Option<String>>;

/// Adds the renames to `changes`, the rest of the diff of `a` and `b`, and writes out the names of new
/// columns' constraints that the server might not give because something in `a` or `b` has them. `prepared` is
/// `a` and `b` with the tables that are attached or detached as they are while they stand alone.
pub(crate) fn rename(a: &Model, b: &Model, prepared: &Prepared, changes: &mut Vec<Change>) {
    if !a.names_not_null || !b.names_not_null {
        leave_out_held(a, changes);
        return;
    }
    let (taken, written) = (constraint_names(a), written_names(b));
    // The plan may have made other constraints by the time it gets to the table.
    let is_taken = |table: &QualName, name: &str| {
        let name = (table.schema.clone(), name.to_owned());
        taken.contains(&name) || written.contains(&name)
    };
    for change in changes.iter_mut() {
        let (table, columns) = match change {
            Change::CreateTable(t) => (t.name.clone(), t.columns.as_mut_slice()),
            Change::AddColumn { table, column } => (table.clone(), std::slice::from_mut(column)),
            _ => continue,
        };
        for c in columns.iter_mut().filter(|c| c.not_null && c.not_null_name.is_none()) {
            c.not_null_name = Some(default_not_null_name(&table.name, &c.name)).filter(|name| is_taken(&table, name));
        }
    }
    for table in b.tables.keys() {
        let Some((old, new)) = compared(a, b, prepared, table) else { continue };
        for (column, from, to) in table_renames(a, b, table, &old, &new, &|name| is_taken(table, name)) {
            changes.push(Change::RenameNotNull { table: table.clone(), column, from, to });
        }
    }
}

/// Where names are not compared, the constraint that has a name keeps it: a column added to its table with that
/// name would be refused, so it gets the server's. The table may have the names in `a` or, on a server upgraded
/// to one that names them, the default ones.
fn leave_out_held(a: &Model, changes: &mut [Change]) {
    for change in changes {
        let Change::AddColumn { table, column } = change else { continue };
        let Some(name) = &column.not_null_name else { continue };
        let holds = |t: &Table| {
            let own = t.columns.iter().any(|c| c.not_null && c.not_null_name.as_ref() == Some(name));
            let default = |c: &Column| c.not_null && default_not_null_name(&t.name.name, &c.name) == *name;
            own || t.inherited.not_null.values().any(|n| n == name) || a.table_columns(&t.name).into_iter().flatten().any(|c| default(&c))
        };
        // The column is added to the partitions too.
        let reached = |t: &&Table| t.name == *table || a.partition_ancestors(&t.name).iter().any(|p| p.name == *table);
        if a.tables.values().filter(reached).any(holds) {
            column.not_null_name = None;
        }
    }
}

/// Every name a constraint has in `m`, by schema: the server gives no `NOT NULL` one of them.
fn constraint_names(m: &Model) -> BTreeSet<(String, String)> {
    let mut out = domain_names(m);
    for t in m.tables.values() {
        let schema = &t.name.schema;
        out.extend(t.constraints.iter().chain(&t.inherited.constraints).map(|c| (schema.clone(), c.name.clone())));
        out.extend(own_or_all(m, t).into_values().flatten().map(|name| (schema.clone(), name)));
    }
    out
}

/// The names of the constraints of `m` that a plan writes, by schema.
fn written_names(m: &Model) -> BTreeSet<(String, String)> {
    let names = |t: &Table| {
        let not_null = t.columns.iter().filter_map(|c| c.not_null_name.clone());
        t.constraints.iter().map(|c| c.name.clone()).chain(not_null).map(|name| (t.name.schema.clone(), name)).collect::<Vec<_>>()
    };
    m.tables.values().flat_map(names).chain(domain_names(m)).collect()
}

fn domain_names(m: &Model) -> BTreeSet<(String, String)> {
    m.domains.values().flat_map(|d| d.constraint_names().map(|name| (d.name.schema.clone(), name))).collect()
}

/// The columns of `t` in `m`, with the names as the database has them.
fn own_or_all(m: &Model, t: &Table) -> Names {
    m.table_columns(&t.name)
        .unwrap_or_else(|| t.columns.clone())
        .iter()
        .map(|c| (c.name.clone(), m.not_null_constraint(&t.name, &c.name)))
        .collect()
}

/// The names `table` has and is to have, where they are the table's to change; `None` for a new table that
/// is made with them.
fn compared(a: &Model, b: &Model, prepared: &Prepared, table: &QualName) -> Option<(Names, Names)> {
    let new = &b.tables[table];
    let old = a.tables.get(table);
    if new.partition_of.is_some() && old.is_none_or(|t| t.partition_of.is_some()) {
        // A new partition starts with its parent's columns, so its own `NOT NULL` is set on it.
        return Some((
            old.map_or_else(|| partitions_own(b, table, true), |_| partitions_own(a, table, false)),
            partitions_own(b, table, false),
        ));
    }
    let standing = |t: &Table| -> Names {
        let name = |c: &Column| c.not_null.then(|| c.not_null_name.clone().unwrap_or_else(|| default_not_null_name(&table.name, &c.name)));
        t.columns.iter().map(|c| (c.name.clone(), name(c))).collect()
    };
    old?;
    Some((standing(&prepared.a.tables[table]), standing(&prepared.b.tables[table])))
}

/// The columns of partition `table` whose parent's can be null, so that a `NOT NULL` is the partition's;
/// with `unset`, as they are before the partition is given any.
fn partitions_own(m: &Model, table: &QualName, unset: bool) -> Names {
    let parent = m.tables[table].partition_of.as_ref().and_then(|p| m.table_columns(&p.parent)).unwrap_or_default();
    let name = |c: &Column| if unset { None } else { m.not_null_constraint(table, &c.name) };
    parent.iter().filter(|c| !c.not_null).map(|c| (c.name.clone(), name(c))).collect()
}

/// The renames that give the `NOT NULL` constraints of `table` their names in `new`: `(column, from, to)`.
fn table_renames(
    a: &Model,
    b: &Model,
    table: &QualName,
    old: &Names,
    new: &Names,
    is_taken: &dyn Fn(&str) -> bool,
) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    // The names of added columns' constraints, which `ADD COLUMN` writes.
    let mut added = Vec::new();
    for (column, to) in new {
        let Some(to) = to else { continue };
        let given = default_not_null_name(&table.name, column);
        // Most names stay as they are, and `is_kept` looks at other tables.
        let from = match old.get(column) {
            Some(Some(from)) if from != to => Some(from.clone()),
            // `SET NOT NULL` gives the server's name, or one that cannot be told when that is taken.
            Some(None) if *to != given && !is_taken(&given) => Some(given),
            Some(_) => continue,
            None => None,
        };
        if is_kept(a, b, table, column) {
            continue;
        }
        match from {
            Some(from) => out.push((column.clone(), from, to.clone())),
            None => added.push(to.clone()),
        }
    }
    // A name one of the table's constraints still has goes to another column: when the one that has it
    // goes too, with its column or its `NOT NULL`, it is renamed out of the way first.
    let wanted: Vec<String> = out.iter().map(|(_, _, to)| to.clone()).chain(added).collect();
    for (column, name) in old {
        let Some(name) = name else { continue };
        let kept = || is_kept(a, b, table, column);
        if wanted.contains(name) && !kept() && !matches!(new.get(column), Some(Some(_))) {
            out.push((column.clone(), name.clone(), temporary_not_null_name(column)));
        }
    }
    break_cycles(&mut out);
    out
}

/// Whether the `NOT NULL` of `column` of `table` keeps the name it has or is given: Postgres renames it on the
/// partitions and children too, and fails when one that stays has it under another name. That can also be one
/// that is `NOT NULL` before its parent is.
fn is_kept(a: &Model, b: &Model, table: &QualName, column: &str) -> bool {
    keeps(a, b, table, column) || {
        // Or the name it is to have stays with another column.
        let mut seen = BTreeSet::from([column.to_owned()]);
        let mut at = column.to_owned();
        loop {
            let Some(to) = b.not_null_constraint(table, &at) else { return false };
            let holds = |c: &Column| c.name != at && a.not_null_constraint(table, &c.name).as_ref() == Some(&to);
            let Some(next) = a.table_columns(table).into_iter().flatten().find(holds).map(|c| c.name) else { return false };
            if keeps(a, b, table, &next) && b.not_null_constraint(table, &next).is_some() {
                return true;
            }
            if !seen.insert(next.clone()) {
                return false;
            }
            at = next;
        }
    }
}

/// [`is_kept`] for a reason of its own, not for that of the column that has the name.
fn keeps(a: &Model, b: &Model, table: &QualName, column: &str) -> bool {
    if [a, b].iter().any(|m| m.tables.get(table).is_some_and(|t| t.kept_not_null.contains(column))) {
        return true;
    }
    if meets_another(a, b, table, column) {
        return true;
    }
    let nullable = a.not_null_constraint(table, column).is_none();
    a.tables.values().any(|t| {
        t.partition_of.is_some()
            && (t.inherited.not_null.contains_key(column) || (nullable && a.not_null_constraint(&t.name, column).is_some()))
            && b.tables.get(&t.name).is_none_or(|t| t.partition_of.is_some())
            && a.partition_ancestors(&t.name).iter().any(|p| p.name == *table)
    })
}

/// Whether the name `column` of `table` is to have meets that of another column's constraint which does not move out
/// of its way: on a partition, one it has from its parent, or is given while its parents' change; on a partitioned
/// table, one of a partition's, as the rename reaches it.
fn meets_another(a: &Model, b: &Model, table: &QualName, column: &str) -> bool {
    // Only the names of partitions and of what they are partitions of can meet.
    if b.tables.get(table).is_none_or(|t| t.partition_of.is_none() && t.partition_key.is_none()) {
        return false;
    }
    let Some(to) = b.not_null_constraint(table, column) else { return false };
    let others = |t: &QualName| {
        let columns = a.table_columns(t).into_iter().chain(b.table_columns(t)).flatten().map(|c| c.name);
        columns.filter(|c| c != column).collect::<BTreeSet<String>>()
    };
    let on_partition = |t: &QualName, all: bool| {
        others(t).iter().any(|c| {
            let parents = b.partition_ancestors(t);
            let mut inherited = all;
            for p in parents {
                let (old, new) = (a.not_null_constraint(&p.name, c), b.not_null_constraint(&p.name, c));
                inherited |= old.is_some() || new.is_some();
                if old != new && (new.as_ref() == Some(&to) || (new.is_some() && default_not_null_name(&p.name.name, c) == to)) {
                    return true;
                }
            }
            inherited && a.not_null_constraint(t, c).as_ref() == Some(&to)
        })
    };
    b.tables.get(table).is_some_and(|t| t.partition_of.is_some()) && on_partition(table, false)
        || b.tables.values().any(|t| b.partition_ancestors(&t.name).iter().any(|p| p.name == *table) && on_partition(&t.name, true))
}

/// Constraints that trade names: one of each round takes its temporary name first.
fn break_cycles(renames: &mut Vec<(String, String, String)>) {
    let mut temporaries = BTreeSet::new();
    for start in 0..renames.len() {
        let (column, from, to) = renames[start].clone();
        let mut at = to.clone();
        for _ in 0..renames.len() {
            if at == from {
                let temporary = temporary_not_null_name(&column);
                renames[start].2.clone_from(&temporary);
                temporaries.insert(temporary.clone());
                renames.push((column, temporary, to));
                break;
            }
            let Some(next) = renames.iter().find(|(_, held, _)| *held == at && !temporaries.contains(held)) else { break };
            at.clone_from(&next.2);
        }
    }
}

/// `b` with the names of `NOT NULL` constraints that a database like `a` has once `diff(a, b)` ran on it:
/// `a`'s where they are not planned, because one of the two servers does not name them or because
/// Postgres cannot rename them.
pub fn with_reachable_names(a: &Model, b: &Model) -> Model {
    let mut out = b.clone();
    out.names_not_null = a.names_not_null && b.names_not_null;
    for t in out.tables.values_mut() {
        let table = t.name.clone();
        // No plan changes what a table inherits.
        if let Some(old) = a.tables.get(&table) {
            t.kept_not_null.clone_from(&old.kept_not_null);
        }
        for c in t.columns.iter_mut().filter(|c| c.not_null) {
            if !a.names_not_null {
                c.not_null_name = None;
                continue;
            }
            let kept = a.not_null_constraint(&table, &c.name).filter(|name| *name != default_not_null_name(&table.name, &c.name));
            if c.not_null_name != kept && (!b.names_not_null || is_kept(a, b, &table, &c.name)) {
                c.not_null_name = kept;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renames(list: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
        list.iter().map(|(c, from, to)| ((*c).to_owned(), (*from).to_owned(), (*to).to_owned())).collect()
    }

    #[test]
    fn names_that_go_round_are_broken_once_and_chains_not_at_all() {
        let mut chain = renames(&[("a", "x", "y"), ("b", "y", "z")]);
        break_cycles(&mut chain);
        assert_eq!(chain, renames(&[("a", "x", "y"), ("b", "y", "z")]));

        let mut rounds = renames(&[("a", "x", "y"), ("b", "y", "z"), ("c", "z", "x"), ("d", "v", "w"), ("e", "w", "v")]);
        break_cycles(&mut rounds);
        assert_eq!(
            rounds,
            renames(&[
                ("a", "x", "pgmig_not_null_a"),
                ("b", "y", "z"),
                ("c", "z", "x"),
                ("d", "v", "pgmig_not_null_d"),
                ("e", "w", "v"),
                ("a", "pgmig_not_null_a", "y"),
                ("d", "pgmig_not_null_d", "w"),
            ])
        );
    }
}
