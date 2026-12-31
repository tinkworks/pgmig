//! The names of `NOT NULL` constraints (see the crate doc, "Names of `NOT NULL` constraints").

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Column, Model, QualName, Table, default_not_null_name, numbered_not_null_name};

use crate::partitions::Prepared;
use crate::{Change, HeldName};

/// The name the `NOT NULL` constraint of `column` has while the plan gives its own name to another
/// column's: that of a column that goes, or of two that trade names.
pub fn temporary_not_null_name(column: &str) -> String {
    format!("pgmig_not_null_{column}")
}

/// The columns of a table with the name of their `NOT NULL` constraint; `None` for one that can be null.
type Names = BTreeMap<String, Option<String>>;

/// The current state, with and without the `NOT NULL`s that go while the plan runs.
struct Current<'a> {
    now: &'a Model,
    /// `now` without the `NOT NULL` of the columns that are dropped and added again, on the partitions of their table
    /// too. `ADD COLUMN` sets that of the table again, and a partition's own is set after it, under the server's name.
    unset: Cow<'a, Model>,
}

impl<'a> Current<'a> {
    fn new(now: &'a Model, changes: &[Change]) -> Current<'a> {
        let mut unset = Cow::Borrowed(now);
        for (table, column) in remade(changes) {
            let Some(t) = unset.to_mut().tables.get_mut(table) else { continue };
            t.inherited.not_null.remove(column);
            t.kept_not_null.remove(column);
            for c in t.columns.iter_mut().filter(|c| c.name == *column) {
                (c.not_null, c.not_null_name) = (false, None);
            }
        }
        Current { now, unset }
    }

    /// Whether `column` is one that `table`, a partition that stays one, loses its `NOT NULL` of with its parent's drop.
    fn is_remade(&self, b: &Model, table: &QualName, column: &str) -> bool {
        matches!(self.unset, Cow::Owned(_))
            && [self.now, b].iter().all(|m| m.tables.get(table).is_some_and(|t| t.partition_of.is_some()))
            && self.now.not_null_constraint(table, column) != self.unset.not_null_constraint(table, column)
    }

    /// The state that the plan names the constraint of `column` in.
    fn of(&self, b: &Model, table: &QualName, column: &str) -> &Model {
        if self.is_remade(b, table, column) { &self.unset } else { self.now }
    }

    /// Whether the plan sets `column` of `table` `NOT NULL`: not that of a table's own column which is added again, as
    /// `ADD COLUMN` writes its name.
    fn is_set(&self, b: &Model, table: &QualName, column: &str) -> bool {
        is_set(self.of(b, table, column), b, table, column)
    }
}

/// Adds the renames to `changes`, the rest of the diff of `a` and `b`, and writes out the names of new
/// columns' constraints that the server might not give because something in `a` or `b` has them. `prepared` is
/// `a` and `b` with the tables that are attached or detached as they are while they stand alone.
pub(crate) fn rename(a: &Model, b: &Model, prepared: &Prepared, changes: &mut Vec<Change>) {
    hold_names(a, changes);
    if !a.names_not_null || !b.names_not_null {
        leave_out_held(a, b, changes);
        return;
    }
    let current = Current::new(a, changes);
    let taken = Taken::new(&current, b);
    let other = other_names(&current, b, prepared, &taken);
    // A column dropped and added again frees its own name before it takes it.
    let freed = without_remade(a, changes);
    let written_elsewhere = Taken::new(&Current::new(&freed, &[]), b);
    for change in changes.iter_mut() {
        let (table, columns) = match change {
            Change::CreateTable(t) => (t.name.clone(), t.columns.as_mut_slice()),
            Change::AddColumn { table, column } => (table.clone(), std::slice::from_mut(column)),
            _ => continue,
        };
        for c in columns.iter_mut().filter(|c| c.not_null) {
            if let Some(name) = other.get(&(table.clone(), c.name.clone())) {
                c.not_null_name = Some(name.clone());
            }
        }
        let mut written: BTreeSet<String> = columns.iter().filter(|c| c.not_null).filter_map(|c| c.not_null_name.clone()).collect();
        for c in columns.iter_mut().filter(|c| c.not_null && c.not_null_name.is_none()) {
            let default = default_not_null_name(&table.name, &c.name);
            // Another column of the table can be to have it: a child's, whose inherited column has its parent's name.
            c.not_null_name = if written.contains(&default) {
                let mut names = (1..).map(|n| numbered_not_null_name(&table.name, &c.name, n));
                names.find(|name| !written.contains(name) && !taken.has(&table, name))
            } else {
                Some(default).filter(|name| written_elsewhere.is_written(&table, name))
            };
            written.extend(c.not_null_name.clone());
        }
    }
    for table in b.tables.keys() {
        let Some((old, new)) = compared(&current, b, prepared, table) else { continue };
        for (column, from, to) in table_renames(&current, b, table, &old, &new, &taken) {
            changes.push(Change::RenameNotNull { table: table.clone(), column, from, to });
        }
    }
}

/// Whether `changes` add `column` to `table`.
fn adds(changes: &[Change], table: &QualName, column: &str) -> bool {
    changes.iter().any(|c| matches!(c, Change::AddColumn { table: t, column: added } if t == table && added.name == column))
}

/// Gives the drop of each column that `changes` drop and add again the names its `NOT NULL` has in `a`: nothing
/// renames it out of the way of what takes one, so a policy that keeps the column has to keep that out.
fn hold_names(a: &Model, changes: &mut [Change]) {
    for i in 0..changes.len() {
        let Change::DropColumn { table, column, .. } = &changes[i] else { continue };
        if !adds(changes, table, column) {
            continue;
        }
        let dropped: BTreeSet<&QualName> = std::iter::once(table).chain(reached(a, table).map(|t| &t.name)).collect();
        let mut held = BTreeSet::new();
        for on in &dropped {
            let Some(name) = a.not_null_constraint(on, column) else { continue };
            // The tables that reach `on` (see `reached`), looked up from it: asking each table what it reaches is cubic
            // in the number of partitions.
            let up = a.partition_ancestors(on).into_iter().map(|t| &t.name);
            let parents = a.tables.values().filter(|t| t.children.contains(*on)).map(|t| &t.name);
            held.extend(up.chain(parents).chain([*on]).map(|t| HeldName { table: t.clone(), name: name.clone() }));
        }
        if let Change::DropColumn { not_null_names, .. } = &mut changes[i] {
            *not_null_names = held.into_iter().collect();
        }
    }
}

/// The columns `changes` drop and add again, and their partitions' copies, by table.
fn remade(changes: &[Change]) -> impl Iterator<Item = (&QualName, &String)> {
    let dropped = changes.iter().filter_map(move |change| match change {
        Change::DropColumn { table, column, partitions, .. } if adds(changes, table, column) => Some((table, column, partitions)),
        _ => None,
    });
    dropped.flat_map(|(table, column, partitions)| std::iter::once(table).chain(partitions).map(move |t| (t, column)))
}

/// `a` without the columns `changes` drop and add again, and their partitions' copies.
fn without_remade<'a>(a: &'a Model, changes: &[Change]) -> Cow<'a, Model> {
    let mut out = Cow::Borrowed(a);
    for (table, column) in remade(changes) {
        if let Some(t) = out.to_mut().tables.get_mut(table) {
            t.columns.retain(|c| c.name != *column);
        }
    }
    out
}

/// The constraint names that a plan from `a` to `b` may meet, by schema. The plan may have made those of `b` by the
/// time it gets to a table.
struct Taken {
    /// Those `a` has, and those of `b` that the plan writes.
    written: BTreeSet<(String, String)>,
    /// The same for a `NOT NULL` that is set again ([`Current::is_remade`]), when there are any: what goes with their
    /// columns is free by then.
    written_again: Option<BTreeSet<(String, String)>>,
    /// Every name `b` has: also the default ones, which the server gives. And those `SET NOT NULL` would give to two
    /// tables, of which one gets it.
    wanted: BTreeSet<(String, String)>,
}

impl Taken {
    fn new(current: &Current, b: &Model) -> Taken {
        let written = |a: &Model| constraint_names(a).into_iter().chain(written_names(b)).collect();
        let (mut wanted, mut given) = (constraint_names(b), BTreeSet::new());
        for t in b.tables.values() {
            for (_, name) in set_columns(current, b, t) {
                let name = (t.name.schema.clone(), name);
                if !given.insert(name.clone()) {
                    wanted.insert(name);
                }
            }
        }
        let written_again = matches!(current.unset, Cow::Owned(_)).then(|| written(&current.unset));
        Taken { written: written(current.now), written_again, wanted }
    }

    /// Whether `SET NOT NULL` might not give the constraint of `column` the server's name, `given`.
    fn has_given(&self, current: &Current, b: &Model, table: &QualName, column: &str, given: &str) -> bool {
        let Some(written) = self.written_again.as_ref().filter(|_| current.is_remade(b, table, column)) else {
            return self.has(table, given);
        };
        let name = (table.schema.clone(), given.to_owned());
        written.contains(&name) || self.wanted.contains(&name)
    }

    /// Whether the server might not give a constraint of `table` this name, which is not the one it has in `b`.
    fn has(&self, table: &QualName, name: &str) -> bool {
        self.is_written(table, name) || self.wanted.contains(&(table.schema.clone(), name.to_owned()))
    }

    /// [`Taken::has`] for the default name of a constraint that has it in `b`, so that it does not count itself.
    fn is_written(&self, table: &QualName, name: &str) -> bool {
        self.written.contains(&(table.schema.clone(), name.to_owned()))
    }
}

/// The names of new columns' constraints, by table and column, that cannot have the one they have in `b`: `ADD
/// COLUMN` is refused while another constraint of the table has it, or one of a partition or child, which get the
/// column too. The name is the first that is free, as the server would pick it. It is written out, so that what the
/// plan makes is known.
fn other_names(current: &Current, b: &Model, prepared: &Prepared, taken: &Taken) -> BTreeMap<(QualName, String), String> {
    let a = current.now;
    let mut out = BTreeMap::new();
    let mut of_children = Vec::new();
    for (table, new) in &prepared.b.tables {
        let Some(old) = prepared.a.tables.get(table) else { continue };
        let added: Vec<&Column> = new.columns.iter().filter(|c| c.not_null && old.column(&c.name).is_none()).collect();
        if added.is_empty() || (old.partition_of.is_some() && new.partition_of.is_some()) {
            continue;
        }
        let renames =
            compared(current, b, prepared, table).map(|(old, new)| table_renames(current, b, table, &old, &new, taken)).unwrap_or_default();
        let is_held = |column: &str, name: &str| {
            let stays = |c: &str| !renames.iter().any(|(of, from, _)| of == c && from == name);
            a.not_null_columns_named(table, name).iter().any(|c| c != column && stays(c))
                || reached(a, table).any(|t| {
                    // The rename of the table's reaches those that have its name. Others are not known to go first.
                    a.not_null_columns_named(&t.name, name)
                        .iter()
                        .any(|c| c != column && (stays(c) || a.not_null_constraint(table, c).as_deref() != Some(name)))
                        || has_constraint(t, name)
                })
                || is_given_on_reached(a, b, table, column, name)
        };
        for c in added {
            let default = default_not_null_name(&table.name, &c.name);
            let wanted = c.not_null_name.as_ref().unwrap_or(&default);
            let mut name = wanted.clone();
            if is_held(&c.name, wanted) {
                let names = std::iter::once(default.clone()).chain((1..).map(|n| numbered_not_null_name(&table.name, &c.name, n)));
                let is_free = |name: &String| name != wanted && !taken.has(table, name) && !is_held(&c.name, name);
                name = names.into_iter().find(is_free).unwrap_or(name);
                out.insert((table.clone(), c.name.clone()), name.clone());
            }
            // A child that is given the column first has its parent's name for it.
            for child in &new.children {
                let gets = |m: &Model| m.not_null_constraint(child, &c.name);
                if a.tables.contains_key(child) && gets(a).is_none() && gets(b).as_ref() == Some(wanted) {
                    of_children.push(((child.clone(), c.name.clone()), name.clone()));
                }
            }
        }
    }
    out.extend(of_children);
    out
}

/// The partitions and children of `table` in `m`, and theirs: what is done to its columns is done to theirs too.
fn reached<'a>(m: &'a Model, table: &'a QualName) -> impl Iterator<Item = &'a Table> {
    let children = m.tables.get(table).map(|t| &t.children);
    m.tables.values().filter(move |t| {
        children.is_some_and(|c| c.contains(&t.name))
            || (t.partition_of.is_some() && m.partition_ancestors(&t.name).iter().any(|p| p.name == *table))
    })
}

/// Whether a partition or child of `table` is to have a constraint with this name other than the `NOT NULL` of
/// `column`. The plan may add it before or after it gives `table`'s constraint the name, which reaches the partition
/// or child: one of the two fails. Not for a table that is attached by the plan, which keeps the names it has.
fn is_given_on_reached(a: &Model, b: &Model, table: &QualName, column: &str, name: &str) -> bool {
    reached(b, table)
        .filter(|t| !a.tables.contains_key(&t.name) || reached(a, table).any(|old| old.name == t.name))
        .any(|t| has_constraint(t, name) || b.not_null_columns_named(&t.name, name).iter().any(|c| c != column))
}

/// Whether `t` has a constraint with this name that is not a `NOT NULL`.
fn has_constraint(t: &Table, name: &str) -> bool {
    t.constraints.iter().chain(&t.inherited.constraints).any(|c| c.name == name)
}

/// Where names are not compared, the constraint that has a name keeps it: a column added to its table with that
/// name would be refused, so it gets the server's. The table may have the names in `a` or, on a server upgraded
/// to one that names them, the default ones.
fn leave_out_held(a: &Model, b: &Model, changes: &mut [Change]) {
    for change in changes {
        let Change::AddColumn { table, column } = change else { continue };
        let Some(name) = &column.not_null_name else { continue };
        let holds = |t: &Table| {
            let own = t.columns.iter().any(|c| c.not_null && c.not_null_name.as_ref() == Some(name));
            let default = |c: &Column| c.not_null && default_not_null_name(&t.name.name, &c.name) == *name;
            own || (t.name != *table && has_constraint(t, name))
                || t.inherited.not_null.values().any(|n| n == name)
                || a.table_columns(&t.name).into_iter().flatten().any(|c| default(&c))
        };
        // The column is added to the partitions and children too.
        if a.tables.get(table).into_iter().chain(reached(a, table)).any(holds) || is_given_on_reached(a, b, table, &column.name, name) {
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
fn compared(current: &Current, b: &Model, prepared: &Prepared, table: &QualName) -> Option<(Names, Names)> {
    let a = current.now;
    let new = &b.tables[table];
    let old = a.tables.get(table);
    if new.partition_of.is_some() && old.is_none_or(|t| t.partition_of.is_some()) {
        // A partition is made with its parent's columns, and gets those the parent does: its own `NOT NULL` on a
        // column that is new to it is set after.
        let mut names = partitions_own(b, table, true);
        if old.is_some() {
            names.retain(|column, _| !has_column(a, table, column));
            names.extend(partitions_own(&current.unset, table, false));
        }
        return Some((names, partitions_own(b, table, false)));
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
fn table_renames(current: &Current, b: &Model, table: &QualName, old: &Names, new: &Names, taken: &Taken) -> Vec<(String, String, String)> {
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
            Some(None)
                if *to != given && (!taken.has_given(current, b, table, column, &given) || moves_on(current, b, table, column, &given)) =>
            {
                Some(given)
            }
            Some(_) => continue,
            None => None,
        };
        if is_kept(current, b, table, column) {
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
        let kept = || is_kept(current, b, table, column);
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
fn is_kept(current: &Current, b: &Model, table: &QualName, column: &str) -> bool {
    keeps(current, b, table, column) || {
        // Or the name it is to have stays with another column, or with one that goes too late, or `SET NOT NULL`
        // gives it to one that does not pass it on.
        let mut seen = BTreeSet::from([column.to_owned()]);
        let mut at = column.to_owned();
        loop {
            let Some(to) = b.not_null_constraint(table, &at) else { return false };
            let a = current.of(b, table, &at);
            let holds = |c: &Column| c.name != at && a.not_null_constraint(table, &c.name).as_ref() == Some(&to);
            let is_given =
                |c: &Column| c.name != at && current.is_set(b, table, &c.name) && default_not_null_name(&table.name, &c.name) == to;
            let columns = a.table_columns(table).unwrap_or_default();
            let Some(next) = columns.iter().find(|c| holds(c)).or_else(|| columns.iter().find(|c| is_given(c))) else { return false };
            if is_given(next) && !moves_on(current, b, table, &next.name, &to) {
                return true;
            }
            // The drop of its parent's column frees the name, which may be after the renames.
            if current.is_remade(b, table, &next.name) {
                return true;
            }
            let next = next.name.clone();
            // One that only loses its `NOT NULL` does so before the renames; a column is dropped after them.
            let stays = || b.not_null_constraint(table, &next).is_some() || !has_column(b, table, &next);
            if keeps(current, b, table, &next) && stays() {
                return true;
            }
            if !seen.insert(next.clone()) {
                return false;
            }
            at = next;
        }
    }
}

/// Whether the plan sets `column` of `table` `NOT NULL`.
fn is_set(a: &Model, b: &Model, table: &QualName, column: &str) -> bool {
    has_column(a, table, column) && a.not_null_constraint(table, column).is_none() && b.not_null_constraint(table, column).is_some()
}

/// Whether `SET NOT NULL` gives the constraint of `column` the name `given`, which another column of `table` is to
/// have, and a rename can pass it on in between. Not where something else has or may get the name first, so that
/// the server may give another one: a new column of the table with it, or a constraint elsewhere in the schema.
fn moves_on(current: &Current, b: &Model, table: &QualName, column: &str, given: &str) -> bool {
    let Some(new) = b.tables.get(table).filter(|t| t.partition_of.is_none()) else { return false };
    !new.columns.iter().any(|c| !has_column(current.now, table, &c.name)) && !is_elsewhere(current, b, table, column, given)
}

/// Whether something but `column` of `table` has or may get the name `given`, the server's for its constraint, by the
/// time `SET NOT NULL` runs, so that the server may pick another one. Not for a new column of `table`.
fn is_elsewhere(current: &Current, b: &Model, table: &QualName, column: &str, given: &str) -> bool {
    let is_named = |t: &Table| {
        // What a partition of `table` has from it is what the rename gives it.
        let from_table = || b.partition_ancestors(&t.name).iter().any(|p| p.name == *table);
        let names = || if from_table() { partitions_own(b, &t.name, false) } else { own_or_all(b, t) };
        t.constraints.iter().any(|c| c.name == given)
            || (t.name != *table && t.columns.iter().any(|c| c.not_null_name.as_deref() == Some(given)))
            || (t.name != *table && names().into_values().flatten().any(|name| name == given))
    };
    // Also one that `SET NOT NULL` gives first and a rename takes away.
    let is_given_too = |t: &Table| set_columns(current, b, t).any(|(c, name)| name == given && (c != column || t.name != *table));
    let name = (table.schema.clone(), given.to_owned());
    constraint_names(current.of(b, table, column)).contains(&name)
        || domain_names(b).contains(&name)
        || b.tables.values().any(|t| t.name.schema == table.schema && (is_named(t) || is_given_too(t)))
}

/// The columns of `t`, a table of `b`, that the plan sets `NOT NULL`, with the server's names for the constraints.
fn set_columns<'a>(current: &'a Current, b: &'a Model, t: &'a Table) -> impl Iterator<Item = (&'a str, String)> {
    let set = t.columns.iter().filter(|c| c.not_null && current.is_set(b, &t.name, &c.name));
    set.map(|c| (c.name.as_str(), default_not_null_name(&t.name.name, &c.name)))
}

/// The columns, by table, that the plan sets `NOT NULL` and whose constraint may have another name than in `b` once it
/// ran: the server picks the name, and [`table_renames`] leaves the rename to the next diff.
fn left_to_the_next(current: &Current, b: &Model, prepared: &Prepared, taken: &Taken) -> BTreeMap<QualName, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    for table in b.tables.keys() {
        let Some((old, new)) = compared(current, b, prepared, table) else { continue };
        // A partition's own that had its parent's: it is set too, unless the partition had one of its own all along,
        // which keeps its name. `old` does not list it.
        let is_partition = |m: &Model| m.tables.get(table).is_some_and(|t| t.partition_of.is_some());
        let had_parents = is_partition(current.now) && is_partition(b);
        let is_set = |column: &String| old.get(column).map_or(had_parents, Option::is_none);
        let set: Vec<(&String, &String)> = new.iter().filter_map(|(c, to)| Some((c, to.as_ref()?))).filter(|(c, _)| is_set(c)).collect();
        if set.is_empty() {
            continue;
        }
        let renames = table_renames(current, b, table, &old, &new, taken);
        let is_left = |column: &str, to: &str| {
            let given = default_not_null_name(&table.name, column);
            if !old.contains_key(column) {
                return true;
            }
            if to == given { is_elsewhere(current, b, table, column, &given) } else { !renames.iter().any(|(c, _, _)| c == column) }
        };
        let left: BTreeSet<String> = set.into_iter().filter(|(c, to)| is_left(c, to)).map(|(c, _)| c.clone()).collect();
        if !left.is_empty() {
            out.insert(table.clone(), left);
        }
    }
    out
}

fn has_column(m: &Model, table: &QualName, column: &str) -> bool {
    m.table_columns(table).into_iter().flatten().any(|c| c.name == column)
}

/// [`is_kept`] for a reason of its own, not for that of the column that has the name.
fn keeps(current: &Current, b: &Model, table: &QualName, column: &str) -> bool {
    let a = current.of(b, table, column);
    if [a, b].iter().any(|m| m.tables.get(table).is_some_and(|t| t.kept_not_null.contains(column))) {
        return true;
    }
    if meets_another(current, b, table, column) || meets_on_reached(a, b, table, column) {
        return true;
    }
    let nullable = a.not_null_constraint(table, column).is_none();
    // A child that the plan sets `NOT NULL` by itself, maybe before `table`, which then does not name the child's.
    if nullable && reached(a, table).any(|t| t.partition_of.is_none() && is_set(a, b, &t.name, column)) {
        return true;
    }
    a.tables.values().any(|t| {
        t.partition_of.is_some()
            && (t.inherited.not_null.contains_key(column) || (nullable && a.not_null_constraint(&t.name, column).is_some()))
            && b.tables.get(&t.name).is_none_or(|t| t.partition_of.is_some())
            && a.partition_ancestors(&t.name).iter().any(|p| p.name == *table)
    })
}

/// Whether another constraint of a partition or child has, or is given, the name `column` of `table` is to have: a
/// rename reaches it there. For another column's of a partition see [`meets_another`].
fn meets_on_reached(a: &Model, b: &Model, table: &QualName, column: &str) -> bool {
    let Some(to) = b.not_null_constraint(table, column) else { return false };
    if a.not_null_constraint(table, column).as_ref() == Some(&to) {
        return false;
    }
    reached(a, table)
        .any(|t| has_constraint(t, &to) || (t.partition_of.is_none() && a.not_null_columns_named(&t.name, &to).iter().any(|c| c != column)))
        || is_given_on_reached(a, b, table, column, &to)
}

/// Whether the name `column` of `table` is to have meets that of another column's constraint which does not move out
/// of its way: on a partition, one it has from its parent, is made with, or is given while its parents' change; on a
/// partitioned table, one a partition has or is given, as the rename reaches it.
fn meets_another(current: &Current, b: &Model, table: &QualName, column: &str) -> bool {
    let a = current.of(b, table, column);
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
    // A new partition is made with the columns its parent has, also with those that go after.
    let made_with = || {
        !a.tables.contains_key(table)
            && b.partition_ancestors(table).iter().any(|p| a.not_null_columns_named(&p.name, &to).iter().any(|c| c != column))
    };
    // `SET NOT NULL` on a partition gives a name of its own.
    let is_given = |t: &QualName| {
        partitions_own(b, t, false).iter().any(|(c, name)| {
            c != column
                && name.is_some()
                && current.of(b, t, c).not_null_constraint(t, c).is_none()
                && default_not_null_name(&t.name, c) == to
        })
    };
    b.tables.get(table).is_some_and(|t| t.partition_of.is_some()) && (on_partition(table, false) || made_with())
        || b.tables.values().any(|t| {
            b.partition_ancestors(&t.name).iter().any(|p| p.name == *table) && (on_partition(&t.name, true) || is_given(&t.name))
        })
        // One that is dropped goes after its parent's changes, which reach it.
        || reached(a, table).any(|t| !b.tables.contains_key(&t.name) && on_partition(&t.name, true))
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
/// Postgres cannot rename them. A constraint whose name is the server's to pick, and is left to the next diff, is
/// in [`Table::kept_not_null`], so that its name is not compared.
pub fn with_reachable_names(a: &Model, b: &Model) -> Model {
    let mut out = b.clone();
    out.names_not_null = a.names_not_null && b.names_not_null;
    // Only a generated column that calls a function is dropped and added again.
    let changes = if out.names_not_null && crate::generated_calls(a) { crate::diff_prepared(a, b).1 } else { Vec::new() };
    let current = Current::new(a, &changes);
    let (mut other, mut left) = (BTreeMap::new(), BTreeMap::new());
    if out.names_not_null {
        let (prepared, taken) = (crate::partitions::prepare(a, b, &Default::default()), Taken::new(&current, b));
        other = other_names(&current, b, &prepared, &taken);
        left = left_to_the_next(&current, b, &prepared, &taken);
    }
    for t in out.tables.values_mut() {
        let table = t.name.clone();
        let old = a.tables.get(&table);
        let is_added = |c: &str| old.is_some_and(|t| t.partition_of.is_none() && t.column(c).is_none());
        // No plan changes what a table inherits, but for the columns it adds.
        if let Some(old) = old {
            // `b` can be what this function returned: what is left to the next diff stays so.
            t.kept_not_null.retain(|c| is_added(c) || current.is_set(b, &table, c));
            let stays = |c: &&String| !current.is_remade(b, &table, c);
            t.kept_not_null.extend(old.kept_not_null.iter().filter(stays).cloned());
        }
        t.kept_not_null.extend(left.remove(&table).into_iter().flatten());
        for c in t.columns.iter_mut().filter(|c| c.not_null) {
            if !a.names_not_null {
                c.not_null_name = None;
                continue;
            }
            // `ADD COLUMN` gives it its name.
            if out.names_not_null && is_added(&c.name) {
                if let Some(name) = other.get(&(table.clone(), c.name.clone())) {
                    c.not_null_name = Some(name).filter(|n| **n != default_not_null_name(&table.name, &c.name)).cloned();
                }
                continue;
            }
            let kept = current
                .of(b, &table, &c.name)
                .not_null_constraint(&table, &c.name)
                .filter(|name| *name != default_not_null_name(&table.name, &c.name));
            if c.not_null_name != kept && (!b.names_not_null || is_kept(&current, b, &table, &c.name)) {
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
