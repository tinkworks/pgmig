//! Reference data: the rows of small lookup tables, declared in the desired state.
//!
//! `-- pgmig:data <mode> <schema>.<table> [(<column>, ...)] [key (<column>, ...)]` says that the
//! rows the desired-state SQL inserts into a table are part of the desired state. The SQL is only
//! executed, never parsed: the rows are read back from the shadow database and compared, as text the
//! server printed, with the rows of the current state.
//!
//! # Modes
//!
//! - `insert`: rows whose key the table lacks are inserted ([`Change::InsertRows`]); nothing else changes;
//! - `upsert`: also, rows that differ are updated ([`Change::UpdateRow`]);
//! - `sync`: also, rows whose key is not declared are deleted ([`Change::DeleteRows`]).
//!
//! Rows are matched by the key: the primary key, or the columns after `key`. The columns compared and
//! written are all but the generated ones, or the key and the listed ones; a column left out takes
//! its default in a new row and is never compared.
//!
//! # Order
//!
//! Tables go after the declared tables their foreign keys reference. In a table no foreign key
//! references, rows are deleted, then updated, then inserted, so a unique value can move from one
//! row to another. Deleting from a referenced table first could fail, or cascade to rows that are about
//! to reference another row: there, rows are inserted, then updated, and deleted once every table has
//! its new rows, referencing tables first. A foreign key to a table above the declared one, or to a partition of it,
//! counts too, for the second only when the plan can make its rows reference something else: it deletes rows of the
//! table that has the key, sets a column the key is over or computed from, or moves rows between partitions that
//! differ in the key. A delete of another table that can cascade to that table, or set a column of the key through
//! another key's `ON DELETE SET NULL` or `SET DEFAULT`, counts when the plan also updates rows of that table, or only
//! deletes rows of the declared one. Otherwise a new row may need a unique value of a deleted row, and whether that
//! delete reaches a row that references a deleted one is not known here. Among the deletes that go last, one that can
//! cascade to rows that reference another declared table, or change their key, goes before the delete of that table,
//! whichever is declared first, unless that table references the first one, or rows that its delete cascades to and
//! that cannot go while they are referenced. The planner keeps this order (see `pgmig_plan`).
//!
//! # Partitions that leave
//!
//! A row in a partition that the plan drops or detaches leaves the table with it ([`leaving_partitions`]), so
//! a declared one is inserted again once the partition left, whatever the mode. A new row that fits such a
//! partition would leave with it too, so new rows also go in after the partitions leave. With `upsert` and `sync`, a
//! current row whose partition key changes is updated instead, which can move it to another partition and keeps
//! the columns that are not declared.
//!
//! In a table that foreign keys reference, new rows go in before the partitions leave when the plan updates rows of
//! that table, or updates or deletes any declared rows and inserts none of the table again: a referencing row may
//! have to move to a new row first. A new row that fits a partition that leaves is then lost until the next diff.
//! When rows are inserted again, the updates and deletes of the referencing tables come after that insert, so after
//! the detach, which the server refuses while a row still references the partition: they have to be applied on
//! their own first.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Column, Constraint, ConstraintKind, Generated, Model, QualName, Table, quote_ident};
use serde::{Deserialize, Serialize};

use crate::Change;
use crate::rename::identifier;

/// What syncing a table may do to its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataMode {
    /// Insert missing rows.
    Insert,
    /// Insert missing rows and update those that differ.
    Upsert,
    /// Insert, update, and delete rows that are not declared.
    Sync,
}

/// A parsed `-- pgmig:data` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSync {
    pub mode: DataMode,
    pub table: QualName,
    /// The columns to sync besides the key; empty for all of them.
    pub columns: Vec<String>,
    /// The columns that identify a row; empty for the primary key.
    pub key: Vec<String>,
}

/// A column and its value in the server's text form; `None` is NULL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnValue {
    pub column: String,
    pub value: Option<String>,
}

/// A row in the server's text form; `None` is NULL.
pub type Row = Vec<Option<String>>;

/// Rows read from a table, with the names of their columns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
    /// For each row of a partitioned table, the partition it is in and those that one is a partition of, up to
    /// the table itself, which is left out. Empty for another table, and for declared rows.
    pub partitions: Vec<Vec<QualName>>,
}

/// What a table can keep a row of while a foreign key that the plan drops still references `table`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThroughDropped {
    pub table: QualName,
    /// `table` and the tables whose deletes cascade to it in the desired state, each with its partitions and the
    /// tables it is a partition of.
    pub references: Vec<QualName>,
}

/// The rows a table is to have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantedRows {
    pub mode: DataMode,
    pub table: QualName,
    /// The key columns, among the columns of `rows`.
    pub key: Vec<String>,
    /// A column of `rows` is `GENERATED ALWAYS AS IDENTITY`: inserting a value needs `OVERRIDING
    /// SYSTEM VALUE`.
    pub overriding: bool,
    pub rows: Rows,
}

const USAGE: &str = "expected `data <insert|upsert|sync> <schema>.<table> [(<column>, ...)] [key (<column>, ...)]`";

/// Parse the arguments of a `-- pgmig:data` directive. The error says what is wrong with them.
pub fn parse(args: &str) -> Result<DataSync, String> {
    let args = args.trim();
    let (mode, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let mode = match mode.to_ascii_lowercase().as_str() {
        "insert" => DataMode::Insert,
        "upsert" => DataMode::Upsert,
        "sync" => DataMode::Sync,
        "" => return Err(USAGE.to_owned()),
        other => return Err(format!("unknown mode `{other}`; {USAGE}")),
    };
    let rest = rest.trim_start();
    if rest.is_empty() {
        return Err(USAGE.to_owned());
    }
    let (schema, rest) = identifier(rest)?;
    let Some(rest) = rest.strip_prefix('.') else {
        return Err(format!("the table must be <schema>.<table>, not `{schema}`"));
    };
    let (name, rest) = identifier(rest)?;
    let (columns, rest) = column_list(rest)?.unwrap_or((Vec::new(), rest));
    let mut rest = rest.trim_start();
    let mut key = Vec::new();
    if let Some(after) = rest.get(..3).filter(|k| k.eq_ignore_ascii_case("key")).map(|_| &rest[3..]) {
        (key, rest) = column_list(after)?.ok_or("expected `key (<column>, ...)`")?;
    }
    if let Some(extra) = rest.split_whitespace().next() {
        return Err(format!("unexpected `{extra}`; {USAGE}"));
    }
    Ok(DataSync { mode, table: QualName::new(schema, name), columns, key })
}

/// `(a, b)` at the start of `s`, and the rest; `None` when `s` does not start with a parenthesis.
fn column_list(s: &str) -> Result<Option<(Vec<String>, &str)>, String> {
    let Some(mut rest) = s.trim_start().strip_prefix('(') else { return Ok(None) };
    let mut out = Vec::new();
    loop {
        let (column, after) = identifier(rest.trim_start())?;
        if out.contains(&column) {
            return Err(format!("column {} is listed twice", quote_ident(&column)));
        }
        out.push(column);
        let after = after.trim_start();
        if let Some(next) = after.strip_prefix(',') {
            rest = next;
        } else if let Some(end) = after.strip_prefix(')') {
            return Ok(Some((out, end)));
        } else {
            return Err("expected `,` or `)` in the list of columns".to_owned());
        }
    }
}

impl DataSync {
    /// The columns to read from `table`, the declared table in the desired state, and which of them
    /// are the key: [`WantedRows`] without its rows' values. The error says why it cannot be synced.
    pub fn resolve(&self, table: &Table) -> Result<WantedRows, String> {
        if let Some(p) = &table.partition_of {
            return Err(format!("{} is a partition: name the partitioned table {}", table.name, p.parent));
        }
        let key = if self.key.is_empty() {
            let primary = table.constraints.iter().find(|c| c.kind == ConstraintKind::PrimaryKey);
            primary.map(|c| c.columns.clone()).ok_or_else(|| {
                format!("table {} has no primary key: name the columns that identify a row with `key (<column>, ...)`", table.name)
            })?
        } else {
            self.key.clone()
        };
        for c in self.columns.iter().chain(&key) {
            match table.columns.iter().find(|t| t.name == *c) {
                None => return Err(format!("table {} has no column {}", table.name, quote_ident(c))),
                Some(t) if t.generated.is_some() => {
                    return Err(format!("column {} is generated from other columns, so it cannot be synced", quote_ident(c)));
                }
                Some(_) => {}
            }
        }
        let synced =
            |c: &&Column| c.generated.is_none() && (self.columns.is_empty() || self.columns.contains(&c.name) || key.contains(&c.name));
        let columns: Vec<&Column> = table.columns.iter().filter(synced).collect();
        let varying = |c: &&Column| c.default.clone().filter(|d| varies(d));
        if let Some((c, default)) = columns.iter().filter(|c| key.contains(&c.name)).find_map(|c| Some((c, varying(c)?))) {
            return Err(format!(
                "key column {}'s default `{default}` may give another value each time the desired state is loaded, so its rows would \
                 match no current row: name other columns that identify a row with `key (<column>, ...)`",
                quote_ident(&c.name)
            ));
        }
        if self.mode != DataMode::Insert
            && let Some(c) = columns.iter().find(|c| always_identity(c) && !key.contains(&c.name))
        {
            return Err(format!(
                "column {} is GENERATED ALWAYS AS IDENTITY, so an UPDATE cannot set it: list the columns to sync after the table, \
                 without this one",
                quote_ident(&c.name)
            ));
        }
        if self.columns.is_empty()
            && let Some((c, default)) = columns.iter().find_map(|c| Some((c, varying(c)?)))
        {
            return Err(format!(
                "column {}'s default `{default}` may give another value each time the desired state is loaded, so its rows would never \
                 be in sync: list the columns to sync after the table",
                quote_ident(&c.name)
            ));
        }
        Ok(WantedRows {
            mode: self.mode,
            table: table.name.clone(),
            key,
            overriding: columns.iter().any(|c| always_identity(c)),
            rows: Rows { columns: columns.into_iter().map(|c| c.name.clone()).collect(), ..Rows::default() },
        })
    }
}

fn always_identity(c: &Column) -> bool {
    c.identity.as_ref().is_some_and(|i| i.generated == Generated::Always)
}

/// Whether a column default may not be a constant: it calls a function other than `nextval` (which
/// counts alike in every fresh shadow database), or is one of the keywords that act as a call.
fn varies(default: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "CURRENT_CATALOG",
        "CURRENT_DATE",
        "CURRENT_ROLE",
        "CURRENT_SCHEMA",
        "CURRENT_TIME",
        "CURRENT_TIMESTAMP",
        "CURRENT_USER",
        "LOCALTIME",
        "LOCALTIMESTAMP",
        "SESSION_USER",
        "USER",
    ];
    // A type's modifier, as in `(0)::numeric(10,2)`, is not a call.
    const TYPES: &[&str] = &["BIT", "BPCHAR", "CHARACTER", "INTERVAL", "NUMERIC", "TIME", "TIMESTAMP", "VARCHAR", "VARYING"];
    let tokens = pgmig_sql::tokens(default);
    tokens.iter().enumerate().any(|(i, t)| {
        let name = t.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '"');
        let called = tokens.get(i + 1).is_some_and(|n| n == "(");
        KEYWORDS.contains(&t.as_str()) || (name && called && t != "NEXTVAL" && !TYPES.contains(&t.as_str()))
    })
}

/// The changes that give each table its wanted rows. `current` holds the current rows by the name
/// the desired state has for the table and its columns (a table it lacks has none), and `model` is the
/// desired state, whose foreign keys order the tables. `changes` are the other changes of the plan, for the
/// foreign keys they drop. `leaving` are the partitions that leave their tables ([`leaving_partitions`]). The
/// error names the table's index in `wanted`.
pub fn diff_rows(
    wanted: &[WantedRows],
    current: &BTreeMap<QualName, Rows>,
    model: &Model,
    changes: &[Change],
    leaving: &BTreeSet<QualName>,
) -> Result<Vec<Change>, (usize, String)> {
    let none = Rows::default();
    let mut tables = Vec::with_capacity(wanted.len());
    for i in referenced_first(wanted, model) {
        let w = &wanted[i];
        let rows = table_rows(w, current.get(&w.table).unwrap_or(&none), model, changes, leaving).map_err(|message| (i, message))?;
        tables.push((&w.table, rows));
    }
    let moving: Vec<&Constraint> = tables.iter().flat_map(|(table, rows)| moving_keys(model, table, rows)).collect();
    let deleting: BTreeSet<&QualName> = tables.iter().filter(|(_, rows)| rows.delete.is_some()).map(|(table, _)| *table).collect();
    let updated: BTreeSet<QualName> =
        tables.iter().filter(|(_, rows)| !rows.update.is_empty()).flat_map(|(table, _)| partition_tree(model, table)).collect();
    let mut out = Vec::new();
    let mut late = Vec::new();
    for (table, rows) in tables {
        let referenced = is_referenced(model, table) || {
            // Only a row that goes in or changes can need a unique value of a deleted one.
            let only_deletes = rows.insert.is_none() && rows.again.is_none() && rows.update.is_empty();
            let counts = |t: &QualName| only_deletes || updated.contains(t);
            let by_others =
                cascaded_keys(model, table, &deleting, counts).into_iter().chain(released_keys(model, table, &deleting, counts));
            let keys: Vec<&Constraint> = moving.iter().copied().chain(by_others).collect();
            referenced_in_tree(model, table, &rows, &keys, changes, leaving)
        };
        let TableRows { insert, again, update, delete } = rows;
        if referenced && !update.is_empty() {
            // A partition leaves after the updates, which can need the new rows, and before the rows that left with it.
            out.extend(insert);
            out.extend(update);
            out.extend(again);
            late.extend(delete.map(|d| (table, d)));
        } else if referenced {
            out.extend(in_one(insert, again));
            late.extend(delete.map(|d| (table, d)));
        } else {
            out.extend(delete);
            out.extend(update);
            out.extend(in_one(insert, again));
        }
    }
    out.extend(in_delete_order(model, late));
    follow_leaving(&mut out, model, changes, leaving);
    Ok(out)
}

/// Makes each insert follow every partition that leaves its table: the bounds are only text here, so a new row may
/// fit one of them, and would leave with it. Not the insert of new rows alone into a table that a foreign key
/// references, itself or as a table between it and a partition that leaves, while `rows` update or delete some: those
/// can need the new rows to stop referencing the partition, which the server does not let go before.
fn follow_leaving(rows: &mut [Change], model: &Model, changes: &[Change], leaving: &BTreeSet<QualName>) {
    let moving = rows.iter().any(|c| matches!(c, Change::UpdateRow { .. } | Change::DeleteRows { .. }));
    for c in rows {
        let Change::InsertRows { table, left_with, .. } = c else { continue };
        if left_with.is_empty() && moving && (is_referenced(model, table) || detach_held(table, changes, leaving)) {
            continue;
        }
        let from_table = |c: &Change| match c {
            Change::DropTable { table: t, ancestors, .. } if ancestors.contains(table) => Some(t.name.clone()),
            Change::DetachPartition { table: t, ancestors, .. } if ancestors.contains(table) => Some(t.clone()),
            _ => None,
        };
        let all: BTreeSet<QualName> =
            changes.iter().filter_map(from_table).filter(|t| leaving.contains(t)).chain(left_with.drain(..)).collect();
        *left_with = all.into_iter().collect();
    }
}

/// Whether a foreign key that stays can hold the detach of a partition that leaves `table`.
fn detach_held(table: &QualName, changes: &[Change], leaving: &BTreeSet<QualName>) -> bool {
    changes.iter().any(|c| {
        matches!(c, Change::DetachPartition { table: t, ancestors, referenced: true, .. }
            if leaving.contains(t) && ancestors.contains(table))
    })
}

/// Whether the changes of `table`'s rows are ordered as those of a referenced table because a foreign key references
/// a table above it or a partition of it: when the key is in `moving` ([`moving_keys`], [`cascaded_keys`] and
/// [`released_keys`]), since its rows can stop referencing a row that goes, or need a new one.
///
/// Not when a partition that leaves holds an updated row and rows go in after it left: it waits for every update and
/// delete of `table`, so the delete cannot follow that insert.
fn referenced_in_tree(
    model: &Model,
    table: &QualName,
    rows: &TableRows,
    moving: &[&Constraint],
    changes: &[Change],
    leaving: &BTreeSet<QualName>,
) -> bool {
    let tree = partition_tree(model, table);
    let referencing = moving.iter().filter_map(|c| c.references.as_ref()).any(|r| tree.contains(&r.table));
    let leaves = |c: &Change| matches!(c, Change::UpdateRow { held_by, .. } if held_by.iter().any(|p| leaving.contains(p)));
    let insert_waits = rows.again.is_some() || (rows.insert.is_some() && !detach_held(table, changes, leaving));
    referencing && !(insert_waits && rows.update.iter().any(leaves))
}

/// The foreign keys of `table` and its partition tree whose rows the changes `rows` can make reference something else:
/// all of them when rows are deleted, otherwise those that the columns an update sets change ([`keys_changed_by`]).
fn moving_keys<'a>(model: &'a Model, table: &QualName, rows: &TableRows) -> Vec<&'a Constraint> {
    if rows.delete.is_some() {
        let tables = partition_tree(model, table).into_iter().filter_map(|t| model.tables.get(&t));
        return tables.flat_map(|t| &t.constraints).filter(|c| c.references.is_some()).collect();
    }
    let set_by =
        |c: &'_ Change| if let Change::UpdateRow { set, .. } = c { set.iter().map(|v| v.column.clone()).collect() } else { Vec::new() };
    keys_changed_by(model, table, &rows.update.iter().flat_map(set_by).collect())
}

/// The foreign keys of `table` and its partition tree that can reference something else once the columns `set` of a row
/// are set: those over one of them, or over a generated column computed from one. Those of a partition also when one is
/// a column of a partition key: the row can move into or out of it, and a column that a partition generates in its own
/// way can get another value. A partition can have an expression of its own, so those of the whole tree count.
fn keys_changed_by<'a>(model: &'a Model, table: &QualName, set: &BTreeSet<String>) -> Vec<&'a Constraint> {
    let uses = |expression: &str| set.iter().any(|column| names_column(expression, column));
    let tree = partition_tree(model, table);
    let columns = tree.iter().filter_map(|t| model.table_columns(t)).flatten();
    let computed: BTreeSet<String> =
        columns.filter(|c| c.generated.as_ref().is_some_and(|g| uses(&g.expression))).map(|c| c.name).collect();
    let tables = || tree.iter().filter_map(|t| model.tables.get(t));
    let rerouted = tables().filter_map(|t| t.partition_key.as_deref()).any(uses);
    // A partition lists only the columns that differ from those of the table above it.
    let own = tables().filter(|t| t.partition_of.is_some()).flat_map(|t| &t.columns);
    let regenerated: BTreeSet<&String> = own.filter(|c| c.generated.is_some()).map(|c| &c.name).collect();
    let moves = |t: &Table, key: &Constraint| {
        (rerouted && (t.partition_of.is_some() || key.columns.iter().any(|c| regenerated.contains(c))))
            || key.columns.iter().any(|c| set.contains(c) || computed.contains(c))
    };
    let keys = tables().flat_map(|t| t.constraints.iter().map(move |c| (t, c)));
    keys.filter(|(t, c)| c.references.is_some() && moves(t, c)).map(|(_, c)| c).collect()
}

/// The foreign keys to `table`'s partition tree, of the tables that `counts` accepts, whose rows can go because the
/// delete of another table in `deleting` cascades to them: the delete of `table` has to follow that one. Not what only
/// `table`'s own delete cascades to, and not a key that cascades itself, whose rows do not hold that delete.
fn cascaded_keys<'a>(
    model: &'a Model,
    table: &QualName,
    deleting: &BTreeSet<&QualName>,
    counts: impl Fn(&QualName) -> bool,
) -> Vec<&'a Constraint> {
    let tree = partition_tree(model, table);
    let goes = |t: &Table| cascading_to(model, partition_tree(model, &t.name), &tree).iter().any(|from| deleting.contains(from));
    let holds = |c: &Constraint| !deletes_cascade(c) && c.references.as_ref().is_some_and(|r| tree.contains(&r.table));
    let held = |t: &'a Table| t.constraints.iter().filter(|c| holds(c)).collect::<Vec<_>>();
    let counted = model.tables.values().filter(|t| counts(&t.name)).map(|t| (t, held(t)));
    counted.filter(|(t, keys)| !keys.is_empty() && goes(t)).flat_map(|(_, keys)| keys).collect()
}

/// The foreign keys, of the tables that `counts` accepts, that can stop referencing a row of `table`'s partition tree
/// because the delete of another table in `deleting`, or what it cascades to, sets one of their columns through another
/// key's `ON DELETE SET NULL` or `SET DEFAULT`: the delete of `table` has to follow that one.
fn released_keys<'a>(
    model: &'a Model,
    table: &QualName,
    deleting: &BTreeSet<&QualName>,
    counts: impl Fn(&QualName) -> bool,
) -> Vec<&'a Constraint> {
    let tree = partition_tree(model, table);
    let goes = |t: &QualName| cascading_to(model, partition_tree(model, t), &tree).iter().any(|from| deleting.contains(from));
    let released = |t: &'a Table| {
        let keys = t.constraints.iter().filter(|c| c.references.as_ref().is_some_and(|r| goes(&r.table)));
        let set: BTreeSet<String> = keys.flat_map(set_on_delete).cloned().collect();
        if set.is_empty() { Vec::new() } else { keys_changed_by(model, &t.name, &set) }
    };
    model.tables.values().filter(|t| counts(&t.name)).flat_map(released).collect()
}

/// The deletes that run last, each with its table and given with referenced tables first, in the order they run: each
/// after those of the tables that reference its table, and after those that [`lets_go_of`] finds. In the reverse of
/// the given order otherwise, and among deletes that wait for each other.
fn in_delete_order(model: &Model, late: Vec<(&QualName, Change)>) -> Vec<Change> {
    let tables: BTreeSet<&QualName> = late.iter().map(|(table, _)| *table).collect();
    let after: BTreeMap<&QualName, BTreeSet<&QualName>> = tables.iter().map(|t| (*t, deleted_before(model, t, &tables))).collect();
    let mut left: Vec<(&QualName, Change)> = late.into_iter().rev().collect();
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let free = left.iter().position(|(table, _)| !left.iter().any(|(other, _)| after[table].contains(other)));
        out.push(left.remove(free.unwrap_or(0)).1);
    }
    out
}

/// The tables of `deleting` whose delete goes before the one of `table`: those whose rows, in any partition, can
/// reference its rows, and those that [`lets_go_of`] finds, unless the rows of `table` can reference theirs, or hold
/// rows that their delete cascades to, in a table that may not be synced.
fn deleted_before<'a>(model: &Model, table: &QualName, deleting: &BTreeSet<&'a QualName>) -> BTreeSet<&'a QualName> {
    let references = |from: &QualName, to: &QualName| {
        let to = partition_tree(model, to);
        partition_tree(model, from).iter().any(|t| referenced(model, t, |_| true).iter().any(|r| to.contains(r)))
    };
    let others = || deleting.iter().copied().filter(|t| *t != table);
    let mut before: BTreeSet<&QualName> = others().filter(|t| references(t, table)).collect();
    if lets_go_of(model, table, deleting) {
        let tree = partition_tree(model, table);
        let holds = |c: &Constraint| !deletes_cascade(c) && set_on_delete(c).is_empty();
        let held = cascading_to(model, tree.iter().flat_map(|t| referenced(model, t, holds)), &tree);
        let first = |t: &QualName| !references(table, t) && !held.contains(t);
        before.extend(others().filter(|t| first(t) && lets_go_of(model, table, &BTreeSet::from([*t]))));
    }
    before
}

/// Whether a delete of a table in `deleting` can make rows of another table stop referencing the rows of `table`:
/// through [`cascaded_keys`] or [`released_keys`].
fn lets_go_of(model: &Model, table: &QualName, deleting: &BTreeSet<&QualName>) -> bool {
    let tree = partition_tree(model, table);
    let keys = cascaded_keys(model, table, deleting, |_| true).into_iter().chain(released_keys(model, table, deleting, |_| true));
    keys.filter_map(|c| c.references.as_ref()).any(|r| tree.contains(&r.table))
}

/// The columns that deleting a row the foreign key `c` references sets in the rows that reference it: its own, or those
/// listed after the action.
fn set_on_delete(c: &Constraint) -> Vec<&String> {
    let action = [" ON DELETE SET NULL", " ON DELETE SET DEFAULT"].iter().find_map(|a| c.definition.split_once(a));
    let Some((_, rest)) = action else { return Vec::new() };
    c.columns.iter().filter(|column| !rest.starts_with(" (") || names_column(rest, column)).collect()
}

/// The partitions that `changes` drop or detach for good: not one attached again with a new bound.
pub fn leaving_partitions(changes: &[Change]) -> BTreeSet<QualName> {
    let attached = |t: &QualName| changes.iter().any(|c| matches!(c, Change::AttachPartition { table, .. } if table == t));
    let leaves = |c: &Change| match c {
        Change::DropTable { table, .. } if table.partition_of.is_some() => Some(table.name.clone()),
        Change::DetachPartition { table, .. } if !attached(table) => Some(table.clone()),
        _ => None,
    };
    changes.iter().filter_map(leaves).collect()
}

/// The new rows of a table and those inserted again, as one statement: they can reference each other.
fn in_one(insert: Option<Change>, again: Option<Change>) -> Option<Change> {
    match (insert, again) {
        (Some(Change::InsertRows { table, columns, mut rows, overriding, .. }), Some(Change::InsertRows { rows: more, left_with, .. })) => {
            rows.extend(more);
            let key_order = |a: &Row, b: &Row| compare_keys(a, b);
            rows.sort_by(key_order);
            Some(Change::InsertRows { table, columns, rows, overriding, left_with })
        }
        (insert, again) => insert.or(again),
    }
}

fn is_referenced(model: &Model, table: &QualName) -> bool {
    model.tables.values().flat_map(|t| &t.constraints).any(|c| c.references.as_ref().is_some_and(|r| r.table == *table))
}

/// `table`, the tables it is a partition of and its partitions, at any depth: those that can hold its rows.
fn partition_tree(model: &Model, table: &QualName) -> BTreeSet<QualName> {
    let above = |t: &QualName| model.partition_ancestors(t).into_iter().map(|a| a.name.clone()).collect::<Vec<_>>();
    let under = model.tables.values().filter(|t| t.partition_of.is_some() && above(&t.name).contains(table));
    under.map(|t| t.name.clone()).chain(above(table)).chain([table.clone()]).collect()
}

/// Whether deleting a row that the foreign key `c` references deletes the rows that reference it.
pub fn deletes_cascade(c: &Constraint) -> bool {
    c.references.is_some() && c.definition.contains(" ON DELETE CASCADE")
}

/// The foreign keys that `change` drops, each with its table: they are all still there when it is skipped.
pub fn dropped_foreign_keys(change: &Change) -> Vec<(&QualName, &Constraint)> {
    let (table, constraints) = match change {
        Change::DropConstraint { table, constraint, .. } => (table, std::slice::from_ref(constraint)),
        Change::DropTable { table, .. } => (&table.name, table.constraints.as_slice()),
        _ => return Vec::new(),
    };
    constraints.iter().filter(|c| c.references.is_some()).map(|c| (table, c)).collect()
}

/// The tables that the foreign keys of `table` that `which` accepts reference, in the desired state, each with its
/// partition tree.
fn referenced(model: &Model, table: &QualName, which: impl Fn(&Constraint) -> bool) -> Vec<QualName> {
    let keys = model.tables.get(table).into_iter().flat_map(|t| &t.constraints).filter(|c| which(c));
    keys.filter_map(|c| c.references.as_ref()).flat_map(|r| partition_tree(model, &r.table)).collect()
}

/// `from` and the tables whose deletes cascade to one of them, without those of `own`.
fn cascading_to(model: &Model, from: impl IntoIterator<Item = QualName>, own: &BTreeSet<QualName>) -> BTreeSet<QualName> {
    let mut todo: Vec<QualName> = from.into_iter().collect();
    let mut out = BTreeSet::new();
    while let Some(t) = todo.pop() {
        if !own.contains(&t) && !out.contains(&t) {
            todo.extend(referenced(model, &t, deletes_cascade));
            out.insert(t);
        }
    }
    out
}

/// The tables whose rows cannot go while a row of a table in `own` (a partition tree) stays, or take it with them:
/// those a foreign key of it references, and from there on those that a foreign key references `ON DELETE CASCADE`.
/// Then what the foreign keys that `changes` drop add to them, for as long as they are there.
///
/// With `moved`, the row stays because its update does, and only what its foreign keys over one of these columns
/// reference counts. That can be another row of `own`, which goes on its own; the rows of a skipped delete do not.
fn tables_kept_by(
    model: &Model,
    own: &BTreeSet<QualName>,
    changes: &[Change],
    moved: Option<&BTreeSet<String>>,
) -> (Vec<QualName>, Vec<ThroughDropped>) {
    let none = BTreeSet::new();
    let without = if moved.is_some() { &none } else { own };
    let counts = |key: &Constraint| moved.is_none_or(|m| key.columns.iter().any(|c| m.contains(c)));
    let references = cascading_to(model, own.iter().flat_map(|t| referenced(model, t, counts)), without);
    let dropped: Vec<(&QualName, &Constraint)> = changes.iter().flat_map(dropped_foreign_keys).collect();
    let mut reached = references.clone();
    let mut through: Vec<ThroughDropped> = Vec::new();
    loop {
        let next = dropped.iter().find_map(|(from, key)| {
            let to = &key.references.as_ref()?.table;
            let followed = (own.contains(*from) && counts(key)) || (deletes_cascade(key) && reached.contains(*from));
            (followed && !without.contains(to) && !references.contains(to) && through.iter().all(|t| t.table != *to)).then_some(to)
        });
        let Some(to) = next else { return (references.into_iter().collect(), through) };
        let more = cascading_to(model, partition_tree(model, to), without);
        reached.extend(more.iter().cloned());
        through.push(ThroughDropped { table: to.clone(), references: more.into_iter().collect() });
    }
}

/// What the updates of one table's rows leave referenced when they are skipped ([`Change::UpdateRow`]).
struct Updates<'a> {
    model: &'a Model,
    changes: &'a [Change],
    table: &'a QualName,
    tree: BTreeSet<QualName>,
    /// The table's generated columns, each with its expression.
    generated: Vec<(String, String)>,
    /// What [`tables_kept_by`] found, by the columns moved: many rows change the same ones.
    found: BTreeMap<BTreeSet<String>, (Vec<QualName>, Vec<ThroughDropped>)>,
}

impl<'a> Updates<'a> {
    fn new(model: &'a Model, changes: &'a [Change], table: &'a QualName) -> Self {
        let columns = model.table_columns(table).into_iter().flatten();
        let generated = columns.filter_map(|c| Some((c.name, c.generated?.expression))).collect();
        Self { model, changes, table, tree: partition_tree(model, table), generated, found: BTreeMap::new() }
    }

    /// The update of the row with this `key`, which the partitions `held_by` hold now. `was_set` tells which columns
    /// of `set` have a value now: a foreign key over a `NULL` references nothing.
    fn update(&mut self, key: Vec<ColumnValue>, set: Vec<ColumnValue>, held_by: &[QualName], was_set: impl Fn(&str) -> bool) -> Change {
        let computed = self.generated.iter().filter(|(_, expression)| set.iter().any(|v| names_column(expression, &v.column)));
        let moved: BTreeSet<String> =
            set.iter().map(|v| &v.column).filter(|c| was_set(c)).chain(computed.map(|(name, _)| name)).cloned().collect();
        let (model, changes, tree) = (self.model, self.changes, &self.tree);
        let (references, through_dropped) =
            self.found.entry(moved).or_insert_with_key(|moved| tables_kept_by(model, tree, changes, Some(moved))).clone();
        let partitions = if references.is_empty() && through_dropped.is_empty() {
            Vec::new()
        } else {
            tree.iter().filter(|t| *t != self.table).cloned().collect()
        };
        Change::UpdateRow { table: self.table.clone(), key, set, held_by: held_by.to_vec(), references, partitions, through_dropped }
    }
}

/// The indexes of `wanted`, each after those its table's foreign keys reference, themselves or by a table of their
/// partition tree; the order they were declared in otherwise, and among tables that reference each other. When only
/// the partition trees make tables reference each other, the keys to the tables themselves still count.
fn referenced_first(wanted: &[WantedRows], model: &Model) -> Vec<usize> {
    let trees: Vec<BTreeSet<QualName>> = wanted.iter().map(|w| partition_tree(model, &w.table)).collect();
    let references = |i: usize, to: &dyn Fn(&QualName) -> bool| {
        let table = model.tables.get(&wanted[i].table);
        table.is_some_and(|t| t.constraints.iter().any(|c| c.references.as_ref().is_some_and(|r| to(&r.table))))
    };
    let in_tree = |i: usize, j: usize| i != j && references(i, &|t| trees[j].contains(t));
    let itself = |i: usize, j: usize| i != j && references(i, &|t| wanted[j].table == *t);
    let mut left: Vec<usize> = (0..wanted.len()).collect();
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let free = |references: &dyn Fn(usize, usize) -> bool| left.iter().position(|&i| !left.iter().any(|&j| references(i, j)));
        let next = free(&in_tree).or_else(|| free(&itself)).unwrap_or(0);
        out.push(left.remove(next));
    }
    out
}

/// The changes of one table.
struct TableRows {
    insert: Option<Change>,
    /// The insert of the rows that leave with their partition.
    again: Option<Change>,
    update: Vec<Change>,
    delete: Option<Change>,
}

/// The partition with which a row in `partitions` (see [`Rows::partitions`]) leaves `table` when the update of
/// the columns `set` does not move it out: when it changes no column of a partition key above that partition.
fn leaves_with<'a>(
    table: &QualName,
    partitions: &'a [QualName],
    set: &[ColumnValue],
    model: &Model,
    leaving: &BTreeSet<QualName>,
) -> Option<&'a QualName> {
    let top = partitions.iter().rposition(|p| leaving.contains(p))?;
    let mut keys = partitions[top + 1..].iter().chain([table]).filter_map(|t| model.tables.get(t)?.partition_key.as_deref());
    let moves = keys.any(|key| set.iter().any(|v| names_column(key, &v.column)));
    (!moves).then_some(&partitions[top])
}

/// Whether `key`, a partition key or a list of columns as the server prints it, names `column`.
fn names_column(key: &str, column: &str) -> bool {
    let name = quote_ident(column);
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '"');
    key.match_indices(name.as_str()).any(|(i, _)| !key[..i].ends_with(part) && !key[i + name.len()..].starts_with(part))
}

fn table_rows(
    w: &WantedRows,
    current: &Rows,
    model: &Model,
    changes: &[Change],
    leaving: &BTreeSet<QualName>,
) -> Result<TableRows, String> {
    let at = |rows: &Rows, column: &String| rows.columns.iter().position(|c| c == column);
    let missing_key = |c: &String| format!("the current table {} has rows but no key column {}", w.table, quote_ident(c));
    let wanted_key: Vec<usize> = w.key.iter().map(|c| at(&w.rows, c).ok_or_else(|| missing_key(c))).collect::<Result<_, _>>()?;
    let current_key: Vec<usize> = if current.rows.is_empty() {
        Vec::new()
    } else {
        w.key.iter().map(|c| at(current, c).ok_or_else(|| missing_key(c))).collect::<Result<_, _>>()?
    };
    let key_of = |row: &Row, columns: &[usize]| -> Row { columns.iter().map(|&i| row[i].clone()).collect() };
    let names = w.key.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");

    let mut have: BTreeMap<Row, (&Row, &[QualName])> = BTreeMap::new();
    // Rows with a NULL in their key match no declared row, and NULLs do not make two of them equal.
    let mut unmatched: BTreeSet<Row> = BTreeSet::new();
    for (i, row) in current.rows.iter().enumerate() {
        let key = key_of(row, &current_key);
        if key.contains(&None) {
            unmatched.insert(key);
        } else if have.insert(key, (row, current.partitions.get(i).map_or(&[], Vec::as_slice))).is_some() {
            return Err(format!("the current table {} has two rows with the same key ({names})", w.table));
        }
    }

    let mut rows: Vec<(Row, &Row)> = w.rows.rows.iter().map(|r| (key_of(r, &wanted_key), r)).collect();
    if rows.iter().any(|(key, _)| key.contains(&None)) {
        return Err(format!("a declared row of {} has a NULL in its key ({names})", w.table));
    }
    rows.sort_by(|(a, _), (b, _)| compare_keys(a, b));
    if rows.windows(2).any(|p| p[0].0 == p[1].0) {
        return Err(format!("two declared rows of {} have the same key ({names})", w.table));
    }

    // Where each column is in the current rows; a column the plan adds is nowhere, so it is set.
    let places: Vec<Option<usize>> = w.rows.columns.iter().map(|c| at(current, c)).collect();
    let (mut insert, mut again) = (Vec::new(), Vec::new());
    let mut left_with: BTreeSet<QualName> = BTreeSet::new();
    let mut update = Vec::new();
    let mut updates = Updates::new(model, changes, &w.table);
    for (key, row) in rows {
        let Some((old, partitions)) = have.remove(&key) else {
            insert.push(row.clone());
            continue;
        };
        let differs = |i: &usize| places[*i].is_none_or(|p| old[p] != row[*i]);
        let set: Vec<ColumnValue> =
            (0..row.len()).filter(differs).map(|i| ColumnValue { column: w.rows.columns[i].clone(), value: row[i].clone() }).collect();
        let moved = if w.mode == DataMode::Insert { &[] } else { set.as_slice() };
        if let Some(partition) = leaves_with(&w.table, partitions, moved, model, leaving) {
            left_with.insert(partition.clone());
            again.push(row.clone());
        } else if w.mode != DataMode::Insert && !set.is_empty() {
            let key = w.key.iter().cloned().zip(key).map(|(column, value)| ColumnValue { column, value }).collect();
            update.push(updates.update(key, set, partitions, |column| at(current, &column.to_owned()).is_some_and(|i| old[i].is_some())));
        }
    }
    let mut delete: Vec<Row> = if w.mode == DataMode::Sync { have.into_keys().chain(unmatched).collect() } else { Vec::new() };
    delete.sort_by(|a, b| compare_keys(a, b));
    let inserted = |rows: Vec<Row>, left_with: BTreeSet<QualName>| {
        (!rows.is_empty()).then(|| Change::InsertRows {
            table: w.table.clone(),
            columns: w.rows.columns.clone(),
            rows,
            overriding: w.overriding,
            left_with: left_with.into_iter().collect(),
        })
    };
    Ok(TableRows {
        insert: inserted(insert, BTreeSet::new()),
        again: inserted(again, left_with),
        update,
        delete: (!delete.is_empty()).then(|| {
            let mut partitions = partition_tree(model, &w.table);
            let (references, through_dropped) = tables_kept_by(model, &partitions, changes, None);
            partitions.remove(&w.table);
            Change::DeleteRows {
                table: w.table.clone(),
                columns: w.key.clone(),
                keys: delete,
                references,
                partitions: partitions.into_iter().collect(),
                through_dropped,
            }
        }),
    })
}

/// An order for a plan's rows that does not depend on the server's collations: integers by value,
/// before other text by its bytes.
fn compare_keys(a: &[Option<String>], b: &[Option<String>]) -> Ordering {
    let value = |v: &Option<String>| (v.as_ref().and_then(|v| v.parse::<i128>().ok()).map_or((1, 0), |n| (0, n)), v.clone());
    a.iter().map(value).cmp(b.iter().map(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(name: &str) -> QualName {
        QualName::new("public", name)
    }

    fn row(values: &[&str]) -> Row {
        values.iter().map(|v| (*v != "NULL").then(|| (*v).to_owned())).collect()
    }

    fn rows(columns: &[&str], values: &[&[&str]]) -> Rows {
        Rows {
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            rows: values.iter().map(|r| row(r)).collect(),
            partitions: vec![],
        }
    }

    fn wanted(mode: DataMode, values: &[&[&str]]) -> WantedRows {
        WantedRows { mode, table: q("t"), key: vec!["id".into()], overriding: false, rows: rows(&["id", "name"], values) }
    }

    fn changes(w: &WantedRows, current: Rows) -> Result<Vec<Change>, String> {
        diff_rows(std::slice::from_ref(w), &BTreeMap::from([(q("t"), current)]), &Model::default(), &[], &BTreeSet::new()).map_err(
            |(i, m)| {
                assert_eq!(i, 0);
                m
            },
        )
    }

    #[test]
    fn parses_the_directive() {
        let full = parse("Sync App.\"Odd t\" (name, \"Sort\") KEY (code, region)").expect("parse");
        assert_eq!(full.mode, DataMode::Sync);
        assert_eq!(full.table, QualName::new("app", "Odd t"));
        assert_eq!(full.columns, ["name", "Sort"]);
        assert_eq!(full.key, ["code", "region"]);
        let bare = parse("insert public.t").expect("parse");
        assert!(bare.columns.is_empty() && bare.key.is_empty() && bare.mode == DataMode::Insert);
        assert_eq!(parse("upsert public.t(a)key(b)").expect("no spaces").key, ["b"]);
    }

    #[test]
    fn malformed_directives_say_what_is_wrong() {
        for (args, want) in [
            ("", "expected `data <insert|upsert|sync>"),
            ("replace public.t", "unknown mode `replace`"),
            ("sync", "expected `data <insert|upsert|sync>"),
            ("sync t", "must be <schema>.<table>, not `t`"),
            ("sync public.t (a, a)", "column a is listed twice"),
            ("sync public.t (a b)", "expected `,` or `)`"),
            ("sync public.t ()", "expected a name, found `)`"),
            ("sync public.t key", "expected `key (<column>, ...)`"),
            ("sync public.t é", "unexpected `é`"),
            ("sync public.t (a) keys (b)", "expected `key"),
        ] {
            let e = parse(args).expect_err(args);
            assert!(e.contains(want), "{args}: {e}");
        }
    }

    #[test]
    fn modes_differ_in_what_they_change() {
        let current = || rows(&["id", "name"], &[&["1", "old"], &["3", "gone"]]);
        let kinds = |mode| -> Vec<&str> {
            let w = wanted(mode, &[&["1", "new"], &["2", "two"]]);
            changes(&w, current()).expect("diff").iter().map(|c| c.kind().as_str()).collect()
        };
        assert_eq!(kinds(DataMode::Insert), ["insert_rows"]);
        assert_eq!(kinds(DataMode::Upsert), ["update_row", "insert_rows"]);
        assert_eq!(kinds(DataMode::Sync), ["delete_rows", "update_row", "insert_rows"]);
    }

    #[test]
    fn equal_rows_are_no_change_whatever_the_column_order() {
        let w = wanted(DataMode::Sync, &[&["1", "NULL"], &["2", ""]]);
        assert_eq!(changes(&w, rows(&["name", "extra", "id"], &[&["", "x", "2"], &["NULL", "y", "1"]])), Ok(vec![]));
        // NULL and the empty string differ.
        assert_eq!(changes(&w, rows(&["id", "name"], &[&["1", ""], &["2", "NULL"]])).expect("diff").len(), 2);
    }

    #[test]
    fn a_column_the_table_lacks_is_set() {
        let w = wanted(DataMode::Upsert, &[&["1", "one"]]);
        let set = vec![ColumnValue { column: "name".into(), value: Some("one".into()) }];
        let key = vec![ColumnValue { column: "id".into(), value: Some("1".into()) }];
        assert_eq!(
            changes(&w, rows(&["id"], &[&["1"]])),
            Ok(vec![Change::UpdateRow {
                table: q("t"),
                key,
                set,
                held_by: vec![],
                references: vec![],
                partitions: vec![],
                through_dropped: vec![]
            }])
        );
        let e = changes(&w, rows(&["name"], &[&["one"]])).expect_err("no key");
        assert!(e.contains("has rows but no key column id"), "{e}");
        assert_eq!(changes(&w, rows(&["name"], &[])).expect("empty table").len(), 1);
    }

    #[test]
    fn keys_must_identify_a_row() {
        let twice = wanted(DataMode::Sync, &[&["1", "a"], &["1", "b"]]);
        assert!(changes(&twice, Rows::default()).expect_err("declared").contains("two declared rows of public.t have the same key (id)"));
        let null = wanted(DataMode::Sync, &[&["NULL", "a"]]);
        assert!(changes(&null, Rows::default()).expect_err("null").contains("has a NULL in its key"));
        let one = wanted(DataMode::Sync, &[&["1", "a"]]);
        let e = changes(&one, rows(&["id", "name"], &[&["1", "a"], &["1", "b"]])).expect_err("current");
        assert!(e.contains("the current table public.t has two rows with the same key"), "{e}");
        // Undeclared rows without a key are deleted once, by IS NULL.
        let got = changes(&one, rows(&["id", "name"], &[&["1", "a"], &["NULL", "b"], &["NULL", "c"]])).expect("diff");
        assert_eq!(
            got,
            [Change::DeleteRows {
                table: q("t"),
                columns: vec!["id".into()],
                keys: vec![vec![None]],
                references: vec![],
                partitions: vec![],
                through_dropped: vec![]
            }]
        );
    }

    #[test]
    fn rows_are_ordered_by_key_with_integers_by_value() {
        let w = wanted(DataMode::Insert, &[&["b", ""], &["10", ""], &["B", ""], &["9", ""], &["-1", ""]]);
        let got = changes(&w, Rows::default()).expect("diff");
        let [Change::InsertRows { rows, .. }] = got.as_slice() else { panic!("{got:?}") };
        let keys: Vec<&str> = rows.iter().map(|r| r[0].as_deref().unwrap_or("")).collect();
        assert_eq!(keys, ["-1", "9", "10", "B", "b"]);
    }

    #[test]
    fn defaults_that_vary() {
        for d in ["now()", "CURRENT_TIMESTAMP", "gen_random_uuid()", "(random() * (10)::double precision)", "app.\"F\"()"] {
            assert!(varies(d), "{d}");
        }
        for d in [
            "0",
            "'now()'::text",
            "(0)::numeric(10,2)",
            "'a'::character varying(3)",
            "nextval('t_id_seq'::regclass)",
            "true",
            "'{}'::jsonb",
        ] {
            assert!(!varies(d), "{d}");
        }
    }

    fn foreign_key(columns: &[&str], to: &str, action: &str) -> Constraint {
        let columns: Vec<String> = columns.iter().map(|c| (*c).to_owned()).collect();
        Constraint {
            name: format!("to_{to}"),
            kind: ConstraintKind::ForeignKey,
            definition: format!("FOREIGN KEY ({}) REFERENCES public.{to}(id){action}", columns.join(", ")),
            deferrable: false,
            deferred: false,
            validated: true,
            columns,
            references: Some(pgmig_model::References { table: q(to), columns: vec![], constraint: None }),
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: vec![],
        }
    }

    #[test]
    fn a_foreign_key_says_which_columns_a_delete_sets() {
        for (action, want) in [
            ("", &[][..]),
            (" ON DELETE CASCADE", &[]),
            (" ON UPDATE SET NULL", &[]),
            (" ON UPDATE SET NULL ON DELETE SET DEFAULT", &["a", "b"]),
            (" ON DELETE SET NULL DEFERRABLE", &["a", "b"]),
            (" ON DELETE SET NULL (b) NOT VALID", &["b"]),
            (" ON DELETE SET DEFAULT (a, b)", &["a", "b"]),
        ] {
            assert_eq!(set_on_delete(&foreign_key(&["a", "b"], "p", action)), want, "{action}");
        }
    }

    /// Not a corpus case: pgmem does not compute a stored generated column again when a foreign key's action sets a
    /// column it uses.
    #[test]
    fn a_delete_releases_the_keys_over_a_generated_column() {
        let mut g = crate::tests::col("g", "integer");
        g.generated = Some(pgmig_model::GeneratedColumn { expression: "(a * 10)".into(), kind: pgmig_model::GeneratedKind::Stored });
        let columns = vec![crate::tests::col("a", "integer"), crate::tests::col("b", "integer"), g];
        let released = |set: &str| {
            let mut model = crate::tests::model(columns.clone());
            let (_, mut o) = model.tables.pop_first().expect("a table");
            o.name = q("o");
            o.constraints = vec![foreign_key(&[set], "p", " ON DELETE SET NULL"), foreign_key(&["g"], "t", "")];
            model.tables.insert(o.name.clone(), o);
            let table = q("t");
            let keys = |deleting: &str| {
                let deleting = q(deleting);
                let keys = released_keys(&model, &table, &BTreeSet::from([&deleting]), |_| true);
                keys.into_iter().map(|c| c.name.clone()).collect::<Vec<_>>()
            };
            assert!(keys("other").is_empty());
            keys("p")
        };
        assert_eq!(released("a"), ["to_p", "to_t"]);
        assert_eq!(released("b"), ["to_p"]);
    }
}
