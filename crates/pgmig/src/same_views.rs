//! Which views of the desired state are the ones the current state has, when two servers printed them.
//!
//! The diff compares what the server prints. The current state is usually Postgres' and the desired
//! one pgmem's (the default shadow), and the two do not print every view alike: Postgres 15 writes
//! `SELECT t.id FROM t` where later versions and pgmem write `SELECT id FROM t`, pgmem writes some
//! joins and calls of user functions in its own way, and gives a view over another view's
//! `numeric(10,2)` column the type `numeric`. Compared as text, such a view changes on every
//! `schema apply`, and one that is dropped and created again loses its grants.
//!
//! [`same_views`] therefore looks again at each view both states have that differs, and takes it as
//! the same only when both of these hold:
//!
//! - the two definitions have the same words in the same order, but for the qualifiers of names
//!   (`t.id`, `public.t`) and parentheses;
//! - a pgmem shadow holding the current state's view, made from the text the current server printed,
//!   prints it as the desired state's shadow does (or as a shadow made from the desired text does),
//!   with the same column names, column types and called functions.
//!
//! Neither is enough alone: the first does not see `t.id` turned into `u.id`, and the second does not
//! see what pgmem leaves out when it prints. Column types are pgmem's on both sides then, so where the
//! servers' types differ they are only trusted while everything the view reads has the same types in
//! both states.
//!
//! What is left stays a change. A view that has the same words but cannot be made in pgmem is one too,
//! and is reported ([`UncomparedView`]): it may be no change at all. With a Postgres shadow
//! ([`ShadowSpec::Postgres`]) nothing is looked at again: use one of the target's major version.

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Dependency, Model, QualName, RoutineId, Table, View, ViewColumn, ViewOptions};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, ShadowSpec, inspect, verify};

/// A view planned as changed because it could not be compared, not because it is known to differ.
/// Serialized as `{"view", "reason"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UncomparedView {
    pub view: QualName,
    pub reason: String,
}

impl std::fmt::Display for UncomparedView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "view {}: planned as changed, but it may be the same: the servers print it differently, and it could not be compared in the \
             shadow database: {}",
            self.view, self.reason
        )
    }
}

/// What [`same_views`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SameViews {
    /// The desired state, with each view that is the current state's own as the current server
    /// prints it: the diff finds nothing to change in it, and the fingerprint is the target's.
    pub to: Model,
    /// The views left as changes because they could not be compared.
    pub uncompared: Vec<UncomparedView>,
}

/// `to` (the desired state's managed objects) with the views `from` already has as `from` has them
/// (see the module doc). `from` and `to_full` hold also what the views need, managed or not.
pub fn same_views(from: &Model, to_full: &Model, to: &Model, shadow: &ShadowSpec) -> Result<SameViews> {
    let mut out = SameViews { to: to.clone(), uncompared: Vec::new() };
    if *shadow != ShadowSpec::Pgmem {
        return Ok(out);
    }
    let candidates: BTreeSet<QualName> = views_of(to)
        .filter(|(name, new)| {
            view(from, name).is_some_and(|old| {
                (old.definition != new.definition || old.columns != new.columns)
                    && old.matview == new.matview
                    && names(old.columns).eq(names(new.columns))
                    && words(old.definition) == words(new.definition)
            })
        })
        .map(|(name, _)| name.clone())
        .collect();
    if candidates.is_empty() {
        return Ok(out);
    }
    let (old, mut failed) = reprint(from, to_full, &candidates)?;
    let mut found = Found { from, to, to_full, old: &old, new: BTreeMap::new(), same: BTreeMap::new() };
    // pgmem may not print the text it printed as it printed it, so the desired text gets a second
    // printing too, only when the first did not settle it.
    let open: BTreeSet<QualName> = old.keys().filter(|n| !found.same(n)).cloned().collect();
    if !open.is_empty() {
        let (new, failures) = reprint(to_full, to_full, &open)?;
        failed.extend(failures);
        found.new = new;
        found.same.clear();
    }
    for name in &candidates {
        if found.same(name) {
            if let (Some(v), Some(o)) = (out.to.views.get_mut(name), from.views.get(name)) {
                (v.definition, v.columns) = (o.definition.clone(), o.columns.clone());
            }
            if let (Some(v), Some(o)) = (out.to.materialized_views.get_mut(name), from.materialized_views.get(name)) {
                (v.definition, v.columns) = (o.definition.clone(), o.columns.clone());
            }
        } else if let Some(reason) = failed.remove(name) {
            out.uncompared.push(UncomparedView { view: name.clone(), reason });
        }
    }
    Ok(out)
}

/// What a view and a materialized view have in common.
struct Body<'a> {
    matview: bool,
    definition: &'a str,
    columns: &'a [ViewColumn],
    dependencies: &'a [Dependency],
    routines: &'a [RoutineId],
}

fn views_of(m: &Model) -> impl Iterator<Item = (&QualName, Body<'_>)> {
    m.views.keys().chain(m.materialized_views.keys()).filter_map(|n| view(m, n).map(|b| (n, b)))
}

fn view<'a>(m: &'a Model, name: &QualName) -> Option<Body<'a>> {
    if let Some(v) = m.views.get(name) {
        return Some(Body {
            matview: false,
            definition: &v.definition,
            columns: &v.columns,
            dependencies: &v.dependencies,
            routines: &v.routine_dependencies,
        });
    }
    m.materialized_views.get(name).map(|v| Body {
        matview: true,
        definition: &v.definition,
        columns: &v.columns,
        dependencies: &v.dependencies,
        routines: &v.routine_dependencies,
    })
}

fn names(columns: &[ViewColumn]) -> impl Iterator<Item = &str> {
    columns.iter().map(|c| c.name.as_str())
}

/// A view as a pgmem shadow prints it.
#[derive(PartialEq, Eq)]
struct Printed {
    definition: String,
    columns: Vec<ViewColumn>,
    /// What pgmem says the query uses.
    uses: BTreeSet<QualName>,
    routines: BTreeSet<RoutineId>,
}

impl Printed {
    fn of(b: &Body) -> Printed {
        Printed {
            definition: b.definition.to_owned(),
            columns: b.columns.to_vec(),
            uses: b.dependencies.iter().map(|d| d.name.clone()).collect(),
            routines: b.routines.iter().cloned().collect(),
        }
    }
}

struct Found<'a> {
    from: &'a Model,
    to: &'a Model,
    to_full: &'a Model,
    /// The current state's views, and the desired state's, printed again.
    old: &'a BTreeMap<QualName, Printed>,
    new: BTreeMap<QualName, Printed>,
    same: BTreeMap<QualName, bool>,
}

impl Found<'_> {
    fn same(&mut self, name: &QualName) -> bool {
        if let Some(known) = self.same.get(name) {
            return *known;
        }
        let same = self.compare(name);
        self.same.insert(name.clone(), same);
        same
    }

    fn compare(&mut self, name: &QualName) -> bool {
        let (Some(from), Some(to), Some(old)) = (view(self.from, name), view(self.to, name), self.old.get(name)) else { return false };
        let printed_alike = *old == Printed::of(&to) || self.new.get(name).is_some_and(|new| old == new);
        printed_alike && (from.columns == to.columns || self.reads_the_same_types(from.dependencies))
    }

    /// Whether everything in `dependencies` gives the same column types in both states.
    fn reads_the_same_types(&mut self, dependencies: &[Dependency]) -> bool {
        dependencies.iter().all(|d| {
            if let Some(old) = self.from.tables.get(&d.name) {
                return self.to_full.tables.get(&d.name).is_some_and(|new| same_types(old, new));
            }
            match (view(self.from, &d.name), view(self.to_full, &d.name)) {
                (Some(old), Some(new)) => (old.definition == new.definition && old.columns == new.columns) || self.same(&d.name),
                // A type, or a sequence: the view's own columns name the one, the other has one shape.
                (None, None) => true,
                _ => false,
            }
        })
    }
}

/// Whether the columns both tables have are of the same types.
fn same_types(old: &Table, new: &Table) -> bool {
    old.columns.iter().all(|c| new.column(&c.name).is_none_or(|n| n.type_name == c.type_name))
}

/// The views `names` of `m` as a pgmem shadow prints them when made from their definitions in `m`,
/// and why those that could not be made were not. Of `m`'s extensions only those of `shadow`, a state
/// pgmem has held, are made: another may be one pgmem doesn't have, which would fail every view.
fn reprint(m: &Model, shadow: &Model, names: &BTreeSet<QualName>) -> Result<(BTreeMap<QualName, Printed>, BTreeMap<QualName, String>)> {
    let mut bare = bare(m);
    bare.extensions.retain(|name, _| shadow.extensions.contains_key(name));
    let mut printed = BTreeMap::new();
    let mut failed = BTreeMap::new();
    match made(&bare, names)? {
        Ok(found) => printed = found,
        // One view that cannot be made does not leave the others uncompared.
        Err(_) => {
            for name in names {
                match made(&bare, &BTreeSet::from([name.clone()]))? {
                    Ok(found) => printed.extend(found),
                    Err(reason) => {
                        failed.insert(name.clone(), reason);
                    }
                }
            }
        }
    }
    Ok((printed, failed))
}

/// The views `names` made in one shadow with what they need, or why that failed.
fn made(bare: &Model, names: &BTreeSet<QualName>) -> Result<std::result::Result<BTreeMap<QualName, Printed>, String>> {
    let mut only = Model { extensions: bare.extensions.clone(), ..Model::empty_database() };
    for e in bare.extensions.values() {
        if let Some(s) = bare.schemas.get(&e.schema) {
            only.schemas.insert(e.schema.clone(), s.clone());
        }
    }
    only.views = bare.views.iter().filter(|(n, _)| names.contains(n)).map(|(n, v)| (n.clone(), v.clone())).collect();
    let needed = crate::clean::with_needs(bare, &only);
    let mut sh = ShadowSpec::Pgmem.open()?;
    // A function's body may name what the views do not need.
    sh.conn().batch("SET check_function_bodies = off")?;
    match verify::recreate(sh.conn(), &needed) {
        Ok(()) => {}
        Err(Error::VerifySetup { statement, source }) => {
            let first = statement.lines().next().unwrap_or_default();
            return Ok(Err(format!("{source} (in `{first}`)")));
        }
        Err(e) => return Ok(Err(e.to_string())),
    }
    let m = inspect(sh.conn())?;
    Ok(Ok(names.iter().filter_map(|n| Some((n.clone(), Printed::of(&view(&m, n)?)))).collect()))
}

/// `m` without what no view's text or column types depend on, so that less can fail to be made.
fn bare(m: &Model) -> Model {
    let mut m = m.clone();
    for t in m.tables.values_mut() {
        // A primary key stays: `GROUP BY` one lets a query name the other columns.
        t.constraints.retain(|c| c.kind == pgmig_model::ConstraintKind::PrimaryKey);
        t.indexes.clear();
        t.replica_identity = pgmig_model::ReplicaIdentity::Default;
        t.reloptions.clear();
        t.comment = None;
        for c in &mut t.columns {
            (c.default, c.identity, c.generated, c.comment) = (None, None, None, None);
            c.default_sequences.clear();
            c.default_functions.clear();
        }
    }
    for s in m.sequences.values_mut() {
        s.owned_by = None;
    }
    for d in m.domains.values_mut() {
        d.default = None;
        d.constraints.clear();
    }
    // As plain views, which print and are typed alike: pgmem cannot read `WITH NO DATA` after a doubled
    // quote (tinkworks/pgmem#475).
    for (name, v) in std::mem::take(&mut m.materialized_views) {
        let view = View {
            name: v.name,
            definition: v.definition,
            columns: v.columns,
            comment: None,
            options: ViewOptions::default(),
            dependencies: v.dependencies,
            routine_dependencies: v.routine_dependencies,
        };
        m.views.insert(name, view);
    }
    m
}

/// The words of a definition: names, numbers, strings and operators in order, without white space,
/// parentheses, and the qualifiers of names (`public.t.id` is `id`).
fn words(definition: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    let mut rest = definition.trim_start();
    // Whether the last word can be a qualifier: a name, or `x.y` seen as a name so far.
    let mut after_name = false;
    while let Some(first) = rest.chars().next() {
        let name = first == '_' || first == '"' || first.is_alphabetic();
        let len = match first {
            '\'' => quoted(rest, 0),
            '"' => quoted(rest, 0),
            'E' | 'B' | 'X' if rest[1..].starts_with('\'') => quoted(rest, 1),
            c if name || c.is_ascii_digit() => {
                let number = c.is_ascii_digit();
                rest.find(|c: char| !(c == '_' || c == '$' || c.is_alphanumeric() || (number && c == '.'))).unwrap_or(rest.len())
            }
            c => c.len_utf8(),
        };
        let word = &rest[..len];
        rest = &rest[len..];
        if after_name && word == "." && !rest.starts_with(['.', '*']) {
            out.pop();
        } else if word != "(" && word != ")" {
            out.push(word);
        }
        after_name = name && !word.ends_with('\'');
        let trimmed = rest.trim_start();
        // `a .b` is not how a server prints a qualified name.
        after_name &= trimmed.len() == rest.len();
        rest = trimmed;
    }
    out
}

/// The length of the quoted word at the start of `s`, whose quote is at `at`; a doubled quote is part
/// of it, and so is what a backslash escapes in an `E''` string.
fn quoted(s: &str, at: usize) -> usize {
    let quote = s.as_bytes()[at];
    let escapes = s.starts_with('E') && at == 1;
    let bytes = s.as_bytes();
    let mut i = at + 1;
    while i < bytes.len() {
        if escapes && bytes[i] == b'\\' {
            i += 2;
        } else if bytes[i] != quote {
            i += 1;
        } else if bytes.get(i + 1) == Some(&quote) {
            i += 2;
        } else {
            return i + 1;
        }
    }
    s.len()
}
