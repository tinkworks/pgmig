//! A dependency graph over plan steps and its deterministic topological sort.
//!
//! Each step declares, as [`Object`]s, what it creates, drops, alters and references ([`Deps`]).
//! Edges follow from those declarations alone:
//!
//! - a step that `requires` an object runs after the step that creates it;
//! - a step that `releases` an object (stops referencing it, or drops something that referenced
//!   it) runs before the step that drops it;
//! - a step that drops an object runs before a step that creates an object of the same identity;
//! - steps that alter the same object run in phase order, and within a phase in the order of their ranks;
//! - steps that `reach` an object and those that alter it run in that order too; those that only reach it are not
//!   ordered among themselves;
//! - a step runs after the steps that settle an object it is `after`.
//!
//! Among steps whose dependencies are met, the lowest `(phase, turn, index)` runs first, so the order is
//! stable and unrelated steps keep the planner's fixed phases and the diff's order.
//!
//! A cycle is an error ([`Cycle`]) naming the steps on it. Cycles are not broken here: an object
//! that can take part in one (a foreign key) is planned as a separate step after the tables it
//! joins, so the graph never sees a cycle between tables. The planner breaks seven kinds before
//! giving up (`release_dropped`, `release_generated`, `release_new_columns`, `release_attach`, `release_bound`,
//! `release_named`, `release_leaving`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use pgmig_model::{QualName, RoutineId};

/// An object a step creates, drops, alters or references. Adding a kind of object means adding a
/// variant here and declaring it in the [`Deps`] of the steps that touch it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Object {
    Schema(String),
    Table(QualName),
    /// A view (`pg_class.relkind = 'v'`).
    View(QualName),
    /// A materialized view (`pg_class.relkind = 'm'`).
    MaterializedView(QualName),
    /// A function or procedure by signature (`pg_proc`): functions and procedures share one
    /// namespace, so a drop of one and a create of the other with the same signature are ordered
    /// against each other.
    Routine(RoutineId),
    /// A type by its `pg_type` name. Creating a table creates its row type of the same name.
    Type(QualName),
    Column(QualName, String),
    /// The type of a column, apart from the column itself: a type change and the foreign keys
    /// over the column (on either side) alter it, so those keys go before the change and come
    /// back after, without being ordered against the column's other constraints.
    ColumnType(QualName, String),
    /// A column (or composite type attribute) as it is before its type changes: the change drops it,
    /// and a view or routine that uses the column and goes before the change releases it. Postgres
    /// refuses the change while one uses the column. Nothing creates it.
    OldColumn(QualName, String),
    /// The counterpart of [`Object::OldColumn`]: the type change creates it and a view, routine
    /// or index using the column requires it, so it is created after the change. Nothing drops it. A changed
    /// generated expression settles it, for the keys built or added after it.
    NewColumn(QualName, String),
    /// A sequence, standalone or (by its implicit name) an identity column's.
    Sequence(QualName),
    /// A table constraint by its table and name. A foreign key requires the constraint whose
    /// index it uses; a table's drop drops its constraints.
    Constraint(QualName, String),
    /// An index by its schema-qualified name: one no constraint owns, or a primary key, unique or
    /// exclusion constraint's (named like the constraint). A foreign key requires the index it
    /// uses; a table's drop drops its indexes.
    Index(QualName),
    /// A table's place among its parent's partitions: creating a partition or attaching a table
    /// creates it, dropping a partition or detaching it drops it, so a re-bound partition is
    /// detached before it is attached again.
    Partition(QualName),
    /// The bounds of a partition the plan detaches or drops: its detach or drop settles them, and the
    /// partitions created or attached under the same parent come after. Only in [`Deps::settles`] and
    /// [`Deps::after`].
    Bound(QualName),
    /// Something the plan creates or replaces after a partition leaves (a new partition whose
    /// [`Object::Bound`] it waits for, or what needs one), by its name: waited for by the SQL routines
    /// whose string body has the name, which is only text. Also a re-bound partition, by its attach: waited
    /// for by the materialized views the plan creates, whose queries can read its rows. Only in [`Deps::settles`] and [`Deps::after`].
    Named(QualName),
    /// What a partitioned table's partitions have from it: its columns, constraints and indexes.
    /// When a plan detaches or attaches one of its partitions, that step alters it and the steps
    /// changing those reach it ([`Deps::reaches`]), so a detach that leaves the partition standing alone
    /// runs before them, and an attach (or the detach of a partition attached again with a new bound)
    /// after them.
    Inherited(QualName),
    /// A table above the parent of a re-bound partition, with its columns, constraints and indexes as the plan
    /// leaves them: settled by each step that changes those, and waited for by the detach, so the changes reach
    /// the partition while it is attached. The changes are not ordered among themselves. Only in
    /// [`Deps::settles`] and [`Deps::after`].
    ChangedAbove(QualName),
    /// The tables above a partition that is detached only to be dropped, with their columns, constraints and
    /// indexes as the plan leaves them: settled by each step that changes those, and waited for by the detach
    /// of the partition named here. A cycle takes the order with one such step away (`release_dropped`). Only in
    /// [`Deps::settles`] and [`Deps::after`].
    AboveDropped(QualName),
    /// A partition standing alone once detached: its detach creates it, and the steps dropping,
    /// renaming or altering what the table has from its parent (its copies of the parent's indexes
    /// and keys, the parent's checks and foreign keys), which Postgres refuses on a partition,
    /// require it.
    Detached(QualName),
    /// A relation name (`pg_class`): tables, views, materialized views, sequences and indexes share
    /// one namespace per schema. A step creating or dropping a [`Object::Table`],
    /// [`Object::View`], [`Object::MaterializedView`], [`Object::Sequence`] or [`Object::Index`]
    /// creates or drops the relation of its name too, so dropping index `foo` runs before creating
    /// table `foo`.
    Relation(QualName),
    /// A type's values as they hold a composite type whose attribute types change (the composite
    /// type itself, or a domain or composite type holding it): a step that stops a column or
    /// attribute using the type releases it, and the attribute type change drops it, so the use
    /// ends first. Postgres refuses the change while a table column uses the composite type.
    /// Nothing creates it.
    OldValues(QualName),
    /// The counterpart of [`Object::OldValues`]: the attribute type change creates it and a step
    /// starting a use of the type requires it, so the use starts after the change. Nothing drops it.
    NewValues(QualName),
    /// A table as its declared rows need it: its columns are there and typed, and what would refuse
    /// the new rows is gone. Only in [`Deps::settles`] and [`Deps::after`].
    ReadyForRows(QualName),
    /// A table's declared rows: settled by the steps that insert, update and delete them, and waited
    /// for by the steps that check or read them, and by the detach or drop of the partitions they can leave.
    /// Only in [`Deps::settles`] and [`Deps::after`].
    Rows(QualName),
    /// A partition that is no longer one, detached or dropped: settled with its [`Object::Bound`], and waited for by
    /// the insert of declared rows that left with it or could have gone into it, always. Only in
    /// [`Deps::settles`] and [`Deps::after`].
    Left(QualName),
    /// The part of [`Object::Rows`] that updates and deletes are, waited for by the detach or drop of a partition
    /// when an insert of the table's rows follows it. Only in [`Deps::settles`] and [`Deps::after`].
    ChangedRows(QualName),
    /// The defaults and identities that a table's new declared rows take their left-out columns from:
    /// settled by the steps that set them. Only in [`Deps::settles`] and [`Deps::after`].
    Defaults(QualName),
    /// The indexes of the keys that replace others, built before those go: settled by the builds, and
    /// waited for by the drops of the old keys and of the foreign keys to them. Only in
    /// [`Deps::settles`] and [`Deps::after`].
    KeysBuilt,
    /// The constraints other than keys, the views, routines, defaults and identities that the plan drops and adds back:
    /// settled by the steps that do, and waited for by the builds of the keys that replace others, so that
    /// no build commits a schema without them. Only in [`Deps::settles`] and [`Deps::after`].
    ReplacedBack,
    /// A table without the keys the plan replaces: settled by their drops, and waited for by what
    /// Postgres refuses while they are there. Only in [`Deps::settles`] and [`Deps::after`].
    KeysGone(QualName),
    /// A table without the foreign keys, on it or to it, that go with a replaced key: settled by their
    /// drops, and waited for by `SET LOGGED` and `SET UNLOGGED`, which Postgres refuses when they would
    /// leave a logged table referencing an unlogged one. Only in [`Deps::settles`] and [`Deps::after`].
    ForeignKeysGone(QualName),
    /// Every `SET LOGGED` and `SET UNLOGGED` of the plan, waited for by the new foreign keys. Only in
    /// [`Deps::settles`] and [`Deps::after`].
    Persistence,
    /// A column of a partitioned table, by the column's name alone (a partition does not say which tables
    /// its parent is a partition of): settled by the steps that add it or change its type or expression,
    /// and waited for by a new partition whose own generated expression is, or uses, that column. Only in
    /// [`Deps::settles`] and [`Deps::after`].
    InheritedColumn(String),
    /// Every declared row: the steps changing rows alter it, so they keep the diff's order, and settle
    /// it for the materialized views the plan creates and the detaches of partitions the rows can reference.
    AllRows,
    /// An extension by its (database-wide unique) name. Creating it may make types and
    /// functions available that modeled objects use by name only; the planner orders those
    /// uses by phase (see `pgmig_plan`), not by this object, whose edges only tie an
    /// extension to the schema it is installed into or moved to.
    Extension(String),
}

/// What one step does to which objects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deps {
    pub creates: Vec<Object>,
    pub drops: Vec<Object>,
    /// Objects altered in place; steps altering the same object keep their phase order.
    pub alters: Vec<Object>,
    /// Objects the step has a part in: it keeps its phase order with the steps altering them, and has none
    /// with the others that reach them.
    pub reaches: Vec<Object>,
    /// Objects that must exist when the step runs.
    pub requires: Vec<Object>,
    /// Objects referenced before the step and not after it: they may only be dropped afterwards.
    pub releases: Vec<Object>,
    /// Objects the step leaves as the steps `after` them need them. Unlike the others, `settles` and
    /// `after` only order steps: a policy that skips one step does not skip the other with it.
    pub settles: Vec<Object>,
    pub after: Vec<Object>,
}

/// The tie-break between steps of one phase, before their index: a step that ends what the drop of a
/// key started runs before the others, and the build of a key's index before those that have nothing
/// to do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Turn {
    /// Adds a key in place of another, or a foreign key to one.
    Swap,
    /// Builds the index of a key that replaces another.
    Build,
    Other,
}

/// A step to order: its fixed phase, rank and turn, and its dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub phase: u8,
    /// Orders the steps of one phase that alter the same object, before their index does. It must
    /// agree with the other edges: a foreign key and the key it uses can share a column.
    pub rank: u8,
    /// The tie-break between steps of one phase that nothing orders, before their index.
    pub turn: Turn,
    pub deps: Deps,
}

/// The indices of steps forming a cycle, in execution order (each must run before the next, and
/// the last before the first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle(pub Vec<usize>);

/// The indices of `nodes` in an order that satisfies every edge.
pub fn sort(nodes: &[Node]) -> Result<Vec<usize>, Cycle> {
    let edges = edges(nodes);
    let mut preds: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nodes.len()];
    let mut succs: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nodes.len()];
    for (from, to) in edges {
        succs[from].insert(to);
        preds[to].insert(from);
    }

    let mut indegree: Vec<usize> = preds.iter().map(BTreeSet::len).collect();
    let key = |i: usize| Reverse((nodes[i].phase, nodes[i].turn, i));
    let mut ready: BinaryHeap<Reverse<(u8, Turn, usize)>> = (0..nodes.len()).filter(|&i| indegree[i] == 0).map(key).collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(Reverse((_, _, i))) = ready.pop() {
        order.push(i);
        for &s in &succs[i] {
            indegree[s] -= 1;
            if indegree[s] == 0 {
                ready.push(key(s));
            }
        }
    }
    if order.len() == nodes.len() {
        return Ok(order);
    }
    Err(find_cycle(&preds, &indegree))
}

fn edges(nodes: &[Node]) -> BTreeSet<(usize, usize)> {
    let mut creators: BTreeMap<&Object, Vec<usize>> = BTreeMap::new();
    let mut droppers: BTreeMap<&Object, Vec<usize>> = BTreeMap::new();
    let mut alterers: BTreeMap<&Object, Vec<usize>> = BTreeMap::new();
    let mut settlers: BTreeMap<&Object, Vec<usize>> = BTreeMap::new();
    for (i, n) in nodes.iter().enumerate() {
        n.deps.creates.iter().for_each(|o| creators.entry(o).or_default().push(i));
        n.deps.drops.iter().for_each(|o| droppers.entry(o).or_default().push(i));
        n.deps.alters.iter().for_each(|o| alterers.entry(o).or_default().push(i));
        n.deps.settles.iter().for_each(|o| settlers.entry(o).or_default().push(i));
    }
    let order = |i: usize| (nodes[i].phase, nodes[i].rank, i);
    let all = |map: &BTreeMap<&Object, Vec<usize>>, o: &Object| map.get(o).cloned().unwrap_or_default();

    let mut edges = BTreeSet::new();
    for (i, n) in nodes.iter().enumerate() {
        for o in &n.deps.requires {
            edges.extend(all(&creators, o).into_iter().map(|c| (c, i)));
        }
        for o in &n.deps.releases {
            edges.extend(all(&droppers, o).into_iter().map(|d| (i, d)));
        }
        for o in &n.deps.after {
            edges.extend(all(&settlers, o).into_iter().map(|s| (s, i)));
        }
        for o in &n.deps.creates {
            edges.extend(all(&droppers, o).into_iter().map(|d| (d, i)));
        }
        for o in &n.deps.reaches {
            edges.extend(all(&alterers, o).into_iter().map(|a| if order(a) < order(i) { (a, i) } else { (i, a) }));
        }
    }
    for steps in alterers.values_mut() {
        steps.sort_by_key(|&i| order(i));
        edges.extend(steps.windows(2).map(|w| (w[0], w[1])));
    }
    edges.retain(|(a, b)| a != b);
    edges
}

/// Every unsorted node has an unsorted predecessor, so walking predecessors must revisit a node.
fn find_cycle(preds: &[BTreeSet<usize>], indegree: &[usize]) -> Cycle {
    let stuck = |i: usize| indegree[i] > 0;
    let mut path = Vec::new();
    let mut seen = BTreeMap::new();
    let mut at = (0..indegree.len()).find(|&i| stuck(i)).unwrap_or(0);
    while !seen.contains_key(&at) {
        seen.insert(at, path.len());
        path.push(at);
        at = preds[at].iter().copied().find(|&p| stuck(p)).unwrap_or(at);
    }
    let mut cycle = path.split_off(seen[&at]);
    cycle.reverse();
    Cycle(cycle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(name: &str) -> Object {
        Object::Table(QualName::new("public", name))
    }

    fn node(phase: u8, creates: &[&str], requires: &[&str]) -> Node {
        Node {
            phase,
            rank: 0,
            turn: Turn::Other,
            deps: Deps {
                creates: creates.iter().map(|n| obj(n)).collect(),
                requires: requires.iter().map(|n| obj(n)).collect(),
                ..Deps::default()
            },
        }
    }

    #[test]
    fn unrelated_nodes_sort_by_phase_then_index() {
        let nodes = vec![node(2, &[], &[]), node(1, &[], &[]), node(2, &[], &[]), node(0, &[], &[])];
        assert_eq!(sort(&nodes), Ok(vec![3, 1, 0, 2]));
    }

    #[test]
    fn requires_wins_over_phase_and_index() {
        let nodes = vec![node(1, &["a"], &["b"]), node(1, &["b"], &[])];
        assert_eq!(sort(&nodes), Ok(vec![1, 0]));
    }

    #[test]
    fn releases_run_before_the_drop() {
        let drop_b = Node { phase: 8, rank: 0, turn: Turn::Other, deps: Deps { drops: vec![obj("b")], ..Deps::default() } };
        let drop_a = Node {
            phase: 8,
            rank: 0,
            turn: Turn::Other,
            deps: Deps { drops: vec![obj("a")], releases: vec![obj("b")], ..Deps::default() },
        };
        assert_eq!(sort(&[drop_b, drop_a]), Ok(vec![1, 0]));
    }

    #[test]
    fn drop_runs_before_a_create_of_the_same_object() {
        let create = node(1, &["a"], &[]);
        let drop = Node { phase: 8, rank: 0, turn: Turn::Other, deps: Deps { drops: vec![obj("a")], ..Deps::default() } };
        assert_eq!(sort(&[create, drop]), Ok(vec![1, 0]));
    }

    #[test]
    fn alters_of_one_object_keep_phase_order() {
        let alter = |phase| Node { phase, rank: 0, turn: Turn::Other, deps: Deps { alters: vec![obj("t")], ..Deps::default() } };
        // The phase-5 step is held back by a create; the phase-6 step must still wait for it.
        let mut late = alter(5);
        late.deps.requires.push(obj("x"));
        let nodes = vec![alter(6), late, node(9, &["x"], &[])];
        assert_eq!(sort(&nodes), Ok(vec![2, 1, 0]));
    }

    #[test]
    fn alters_of_one_object_in_one_phase_keep_rank_order() {
        let alter = |rank| Node { phase: 5, rank, turn: Turn::Other, deps: Deps { alters: vec![obj("t")], ..Deps::default() } };
        assert_eq!(sort(&[alter(2), alter(1), alter(0), alter(1)]), Ok(vec![2, 1, 3, 0]));
        // Unrelated steps keep their index order whatever their rank.
        let unrelated = |rank| Node { phase: 5, rank, turn: Turn::Other, deps: Deps::default() };
        assert_eq!(sort(&[unrelated(2), unrelated(0)]), Ok(vec![0, 1]));
    }

    #[test]
    fn steps_that_reach_an_object_are_ordered_with_those_that_alter_it_only() {
        let reach = |phase| Node { phase, rank: 0, turn: Turn::Other, deps: Deps { reaches: vec![obj("t")], ..Deps::default() } };
        let alter = |phase| Node { phase, rank: 0, turn: Turn::Other, deps: Deps { alters: vec![obj("t")], ..Deps::default() } };
        // The phase-4 step needs what the phase-10 step makes; both stay between the two that alter the object.
        let (mut early, mut late) = (reach(4), reach(10));
        early.deps.requires.push(obj("x"));
        late.deps.creates.push(obj("x"));
        assert_eq!(sort(&[alter(12), early, late, alter(2)]), Ok(vec![3, 2, 1, 0]));
    }

    #[test]
    fn a_cycle_is_an_error_naming_its_steps() {
        let nodes = vec![node(0, &[], &[]), node(1, &["a"], &["c"]), node(1, &["b"], &["a"]), node(1, &["c"], &["b"])];
        let Err(Cycle(steps)) = sort(&nodes) else { panic!("expected a cycle") };
        let mut sorted = steps.clone();
        sorted.sort();
        assert_eq!(sorted, vec![1, 2, 3]);
        // Execution order: each step's creation is required by the next one.
        for w in steps.windows(2) {
            assert!(nodes[w[1]].deps.requires.iter().any(|o| nodes[w[0]].deps.creates.contains(o)));
        }
    }
}
