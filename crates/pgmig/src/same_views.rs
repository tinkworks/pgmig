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
//! What is left stays a change. One that may be no change at all is also reported ([`UncomparedView`]): a
//! view that has the same words but cannot be made in pgmem, or that pgmem prints like another view
//! (`printed_like_another`: two functions of one name, say). What pgmem drops from the desired
//! state's own text, such as `ROLLUP` (tinkworks/pgmem#482), is lost before this module sees it.
//!
//! All this is for a desired state that pgmem printed. Two databases are compared by their text
//! (`same_views_in`), and with a Postgres shadow ([`ShadowSpec::Postgres`]) nothing is looked at again:
//! use one of the target's major version.

use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{Dependency, Model, QualName, RoutineId, Table, View, ViewColumn, ViewOptions, quote_ident, quote_literal};
use serde::{Deserialize, Serialize};

use crate::{Conn, Error, ReadFrom, Result, ShadowSpec, inspect, verify};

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
             shadow database: {}. To compare it, use a Postgres shadow of the target's major version (--shadow <url>)",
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

/// [`same_views`] for a desired state `read_from` a shadow or a database. From a database it is left as
/// that server printed it: pgmem has no part in either text then, and could only hide a difference.
pub(crate) fn same_views_in(read_from: ReadFrom, from: &Model, to_full: &Model, to: &Model, shadow: &ShadowSpec) -> Result<SameViews> {
    match read_from {
        ReadFrom::Shadow => same_views(from, to_full, to, shadow),
        ReadFrom::Database => Ok(SameViews { to: to.clone(), uncompared: Vec::new() }),
    }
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
    let (old, uncompared) = reprint(from, to_full, &candidates)?;
    let mut found = Found { from, to, to_full, old: &old, new: BTreeMap::new(), same: BTreeMap::new(), uncompared };
    // pgmem may not print the text it printed as it printed it, so the desired text gets a second
    // printing too, only when the first did not settle it.
    let open: BTreeSet<QualName> = old.keys().filter(|n| !found.same(n)).cloned().collect();
    if !open.is_empty() {
        let (new, failures) = reprint(to_full, to_full, &open)?;
        found.uncompared.extend(failures);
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
        } else if let Some(reason) = found.uncompared.remove(name) {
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
struct Printed {
    definition: String,
    columns: Vec<ViewColumn>,
    /// What pgmem says the query uses.
    uses: BTreeSet<QualName>,
    routines: BTreeSet<RoutineId>,
    /// Why pgmem may print another view the same ([`printed_like_another`]).
    ambiguous: Option<String>,
}

impl Printed {
    fn of(b: &Body) -> Printed {
        Printed {
            definition: b.definition.to_owned(),
            columns: b.columns.to_vec(),
            uses: b.dependencies.iter().map(|d| d.name.clone()).collect(),
            routines: b.routines.iter().cloned().collect(),
            ambiguous: None,
        }
    }

    fn alike(&self, other: &Printed) -> bool {
        self.definition == other.definition && self.columns == other.columns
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
    /// Why the views that could not be compared were not.
    uncompared: BTreeMap<QualName, String>,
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
        let wanted = Printed::of(&to);
        // As the desired view was made, or as its text says when read again: pgmem records an enum type only
        // where the text names it, as in `'a'::mood`. So the text can add to what the view uses. What it lost is a
        // difference, such as the type of `ROW(id)::s1.t`, which pgmem prints as `ROW(id)` (tinkworks/pgmem#482),
        // but for a cast to the type a value has already, which Postgres leaves out as well. The called functions are
        // those of the view as it was made, since a call has lost its schema in the text.
        let as_read_again =
            |new: &Printed| old.uses == new.uses && wanted.uses.difference(&old.uses).all(|lost| self.reads_type(&from, lost));
        let uses_differ = old.uses != wanted.uses && !self.new.get(name).is_some_and(as_read_again);
        if uses_differ || old.routines != wanted.routines {
            return false;
        }
        let mut reason = old.ambiguous.clone();
        if !old.alike(&wanted) {
            let Some(new) = self.new.get(name).filter(|new| old.alike(new)) else { return false };
            // Reading its text again, pgmem may only move casts. If more differs, the text says something
            // else than the view: pgmem prints `(a || b) COLLATE "C"` as `(a || b COLLATE "C")`
            // (tinkworks/pgmem#482).
            if without_casts(&wanted.definition) != without_casts(&new.definition) {
                reason.get_or_insert_with(|| "pgmem reads its own text of the desired view as another view".into());
            }
        }
        if reason.is_none() && from.columns != to.columns && !self.reads_the_same_types(from.dependencies) {
            let below = from.dependencies.iter().find(|d| self.uncompared.contains_key(&d.name));
            let Some(below) = below else { return false };
            reason = Some(format!("it reads {}, which could not be compared", below.name));
        }
        let same = reason.is_none();
        if let Some(reason) = reason {
            self.uncompared.insert(name.clone(), reason);
        }
        same
    }

    /// Whether a column that `view` of the current state reads, or the result of a function it calls, is of the
    /// user's type `name`.
    fn reads_type(&self, body: &Body, name: &QualName) -> bool {
        let is = |t: &Option<QualName>| t.as_ref() == Some(name);
        body.dependencies.iter().any(|d| {
            let read = |column: &String| d.columns.contains(column);
            self.from.tables.get(&d.name).is_some_and(|t| t.columns.iter().any(|c| read(&c.name) && is(&c.type_ref)))
                || view(self.from, &d.name).is_some_and(|v| v.columns.iter().any(|c| read(&c.name) && is(&c.type_ref)))
        }) || body.routines.iter().any(|r| self.from.functions.get(r).is_some_and(|f| is(&f.result_ref)))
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
    let mut groups = vec![names.iter().cloned().collect::<Vec<_>>()];
    while let Some(mut group) = groups.pop() {
        match made(&bare, &group.iter().cloned().collect())? {
            Ok(found) => printed.extend(found),
            Err(reason) if group.len() == 1 => failed.extend(group.pop().map(|name| (name, reason))),
            // One view that cannot be made does not leave the others uncompared, nor make each cost a
            // shadow: the half without it is made at once.
            Err(_) => {
                groups.push(group.split_off(group.len() / 2));
                groups.push(group);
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
    let mut printed = BTreeMap::new();
    for name in names {
        if let Some(v) = view(&m, name) {
            let ambiguous = printed_like_another(sh.conn(), &v)?;
            printed.insert(name.clone(), Printed { ambiguous, ..Printed::of(&v) });
        }
    }
    Ok(Ok(printed))
}

/// Why pgmem may print another view as it prints `v`, with the same record of what it uses. It prints two
/// kinds of names without their schema:
///
/// - Functions (tinkworks/pgmem#282). The record says which functions the view calls, not where, so two of
///   one name can trade places. Of a built-in function it says nothing, and for a call without a schema it
///   names the user's function of that name, where the built-in one runs (tinkworks/pgmem#482).
/// - Relations of `pg_catalog` and `information_schema`, which look like a `WITH` query of that name
///   (tinkworks/pgmem#482).
fn printed_like_another(conn: &mut Conn, v: &Body) -> Result<Option<String>> {
    for r in v.routines {
        let name = &r.name;
        // First, since the record may name a function of the user's that the view does not call.
        if is_built_in(conn, &name.name)? {
            return Ok(Some(format!(
                "it calls {}, there are {name} and a built-in function of that name, and pgmem prints no schema (tinkworks/pgmem#282)",
                quote_ident(&name.name)
            )));
        }
        if let Some(other) = v.routines.iter().find(|o| o.name.name == name.name && o.name.schema != name.schema) {
            return Ok(Some(format!("it calls both {name} and {}, and pgmem prints no schema (tinkworks/pgmem#282)", other.name)));
        }
    }
    let queries = with_queries(v.definition);
    if queries.is_empty() {
        return Ok(None);
    }
    let list: Vec<String> = queries.iter().map(|q| quote_literal(q)).collect();
    let sql = format!(
        "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname IN ('pg_catalog', 'information_schema') AND c.relname IN ({}) LIMIT 1",
        list.join(", ")
    );
    let found = conn.query(&sql)?.into_iter().flatten().flatten().next();
    Ok(found.map(|name| {
        format!("its WITH query {name} has the name of a system relation, which pgmem prints without its schema (tinkworks/pgmem#482)")
    }))
}

/// Whether `pg_catalog` has a function `name`. pgmem's `pg_proc` lists only the user's functions, so this
/// casts the name: one function of it is a value, several are an error, and none is error 42883.
fn is_built_in(conn: &mut Conn, name: &str) -> Result<bool> {
    let sql = format!("SELECT {}::regproc", quote_literal(&format!("pg_catalog.{}", quote_ident(name))));
    match conn.query(&sql) {
        Ok(_) => Ok(true),
        Err(e) => match e.code.as_deref() {
            Some("42883") => Ok(false),
            Some(_) => Ok(true),
            None => Err(e.into()),
        },
    }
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

/// The words of a definition: its [`tokens`] without the parentheses.
fn words(definition: &str) -> Vec<&str> {
    let mut words = tokens(definition);
    words.retain(|t| !matches!(*t, "(" | ")"));
    words
}

/// The [`tokens`] of a definition without its casts (`::character varying(20)[]`).
fn without_casts(definition: &str) -> Vec<&str> {
    let all = tokens(definition);
    let mut out = Vec::new();
    let mut rest = all.as_slice();
    while let [first, tail @ ..] = rest {
        let [":", ":", _, after @ ..] = rest else {
            out.push(*first);
            rest = tail;
            continue;
        };
        rest = after;
        loop {
            rest = match rest {
                ["varying" | "precision" | "with" | "without" | "time" | "zone", after @ ..] | ["[", "]", after @ ..] => after,
                ["(", n, ")", after @ ..] | ["(", n, ",", _, ")", after @ ..] if n.starts_with(|c: char| c.is_ascii_digit()) => after,
                _ => break,
            };
        }
    }
    out
}

/// The names of the `WITH` queries of a definition (and of its named windows, written alike):
/// `name AS (`, `name(a, b) AS MATERIALIZED (`.
fn with_queries(definition: &str) -> BTreeSet<String> {
    let all = tokens(definition);
    let mut out = BTreeSet::new();
    for (i, _) in all.iter().enumerate().filter(|(_, t)| **t == "AS") {
        let body = all[i + 1..].iter().find(|t| !matches!(**t, "NOT" | "MATERIALIZED"));
        let mut before = &all[..i];
        if before.last() == Some(&")") {
            before = &before[..before.iter().rposition(|t| *t == "(").unwrap_or(0)];
        }
        if let (Some(&"("), Some(name)) = (body, before.last()) {
            out.insert(match name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
                Some(quoted) => quoted.replace("\"\"", "\""),
                None => (*name).to_owned(),
            });
        }
    }
    out
}

/// Names, numbers, strings, operators and parentheses in order, without white space and the qualifiers of
/// names (`public.t.id` is `id`).
fn tokens(definition: &str) -> Vec<&str> {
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
        } else {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn database(definition: &str) -> Model {
        let name = QualName::new("public", "v");
        let view = View {
            name: name.clone(),
            definition: definition.to_owned(),
            columns: vec![ViewColumn { name: "x".into(), type_name: "integer".into(), type_ref: None }],
            comment: None,
            options: ViewOptions::default(),
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        Model { views: BTreeMap::from([(name, view)]), ..Model::empty_database() }
    }

    /// Also without the `shadow` feature, where opening a pgmem shadow is an error.
    #[test]
    fn a_desired_state_from_a_database_is_left_as_it_is_printed() {
        let (from, to) = (database(" SELECT 1 + 2 * 3 AS x;"), database(" SELECT (1 + 2) * 3 AS x;"));
        let same = same_views_in(ReadFrom::Database, &from, &to, &to, &ShadowSpec::Pgmem).expect("no shadow is opened");
        assert_eq!(same, SameViews { to, uncompared: Vec::new() });
    }

    #[test]
    fn casts_are_left_out_with_their_whole_type() {
        let same = |a: &str, b: &str| assert_eq!(without_casts(a), without_casts(b), "{a}");
        same("ARRAY['a'::character varying(20), b]::text[] AND c", "ARRAY['a', b::s1.\"T\"::text] AND c");
        same("(a::numeric(10,2) + b::double precision)::timestamp(3) without time zone", "(a + b)");
        for (a, b) in [("(a || b) COLLATE c", "a || (b COLLATE c)"), ("a::int + (b)", "a::int + b"), ("a::int", "b::int"), ("a", "a:b")] {
            assert_ne!(without_casts(a), without_casts(b), "{a}");
        }
    }

    #[test]
    fn with_queries_are_found_by_their_names() {
        let sql = " WITH RECURSIVE a AS (\n SELECT 1 AS n), \"b\"\"c\"(x, y) AS NOT MATERIALIZED (SELECT 1, (2) AS z) SELECT n AS m FROM a, public.d AS e";
        assert_eq!(with_queries(sql), BTreeSet::from(["a".to_owned(), "b\"c".to_owned()]));
        assert_eq!(with_queries(" SELECT (a.id) AS id\n FROM public.t AS a\n WHERE (a.id > 1)"), BTreeSet::new());
    }
}
