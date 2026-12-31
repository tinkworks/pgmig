//! Which objects pgmig manages: `--include` / `--exclude` patterns over `schema.object[.column]`.
//!
//! A pattern is `[kind:]glob`, where `kind` is `schema`, `table`, `enum`, `domain`, `composite` (a
//! composite type), `sequence`, `view`, `materialized_view`, `function` or `procedure` (no prefix
//! matches any kind) and `glob` has one part per level separated by `.`: `schema`, `schema.object`
//! or `schema.table.column`. Each part matches an unquoted name with `*` (any run of characters)
//! and `?` (one character); everything else matches itself. Names containing `.` cannot be named.
//! Views, materialized views, functions and procedures are objects of their own kind (a pattern
//! without a kind matches them too, and a schema includes them); a materialized view's indexes are
//! part of it and follow the materialized view. Only tables have column patterns. A routine's
//! pattern names its schema and name (all its overloads follow it).
//!
//! An object is managed when it is included and not excluded:
//!
//! - with no includes, everything is included; otherwise an object is included when an include
//!   names it, names what contains it (a schema includes its objects, a table its columns), or
//!   names something inside it (`app.*` includes schema `app`, `public.t.a` includes table
//!   `public.t` with only column `a`);
//! - an object is excluded when an exclude names it or what contains it (`public` excludes the
//!   schema and everything in it; `public.tmp_*` excludes those objects but not the schema).
//!
//! Filtering ([`filter_model`]) removes unmanaged objects from a model; it is applied to both sides
//! of a diff, so unmanaged objects are never created, changed or dropped. Extensions follow the
//! canonical schema they are installed in (no pattern names an extension itself; see
//! [`extension_schema_key`]): retention is decided by that key, never by the raw recorded
//! namespace, so an extension recorded in `public` by one backend and in `pg_catalog` by
//! another is retained identically on both sides of a diff. The resulting rule:
//!
//! - an extension in a backend-default schema (key = the default: recorded `public` or
//!   `pg_catalog`, citext/pgcrypto at their defaults) is managed unless a backend-default
//!   schema is explicitly excluded — neither `--exclude schema:pg_catalog` nor
//!   `--exclude schema:public` (nor both) can leave its two recordings apart, and merely
//!   not including either (include-only-`app`, say) still manages it, since any managed
//!   schema may use what it provides;
//! - an extension in any other schema (`ext`, say) is managed exactly when that schema is
//!   managed: include-only-`app` leaves it unmanaged, and excluding `pg_catalog`, `public`
//!   or both leaves it managed.
//!
//! Excluding a schema therefore unmanages the extensions installed in it on both sides of a
//! diff — no `DROP EXTENSION` is planned for one, and a managed column using its type simply
//! assumes it exists, like other references to unmanaged objects. Objects an extension owns
//! never reach the filter at all, because inspection leaves them out of the model. A managed object may
//! still refer to an unmanaged one (a foreign key to an excluded table, a column of an excluded
//! enum type, a default using an excluded sequence): the reference is kept by name, and the plan
//! assumes the object exists. A constraint or index on an excluded column goes with the column
//! (indexes otherwise follow their table), and so does a sequence `OWNED BY` it (a `serial`'s): owned sequences are managed exactly when their column
//! is, whatever patterns name the sequence itself. A column excluded from a partitioned table is
//! excluded from its partitions too, with their constraints, indexes and copies of the parent's
//! over it. A partition's copies of its parent's indexes and key constraints follow the entry
//! each mirrors in its parent: a copy stays exactly when that entry stays in the filtered
//! parent (the parent's own entry, or the parent's copy of its own parent's). A copy over a
//! column excluded only under the partition's or an intermediate's name therefore stays when
//! the entry it mirrors is an ancestor's, and goes when it is that intermediate's own (the
//! partition's own columns, constraints and indexes over an excluded column still go).
//!
//! A [`Filter`] serializes as `{"include": [...], "exclude": [...]}`, each pattern as the string it
//! was parsed from (in its canonical spelling, [`Pattern`]'s `Display`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use pgmig_model::{Model, QualName, extension_schema_key, inherited_constraint, inherited_index, is_default_extension_schema};
use serde::{Deserialize, Serialize};

/// A pattern that is not `[kind:]glob` with one to three non-empty parts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid filter pattern {pattern:?}: {reason}")]
pub struct PatternError {
    pub pattern: String,
    pub reason: &'static str,
}

/// The kind a pattern names with its prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Schema,
    Table,
    Enum,
    Sequence,
    Domain,
    /// A composite type.
    Composite,
    View,
    MaterializedView,
    Function,
    Procedure,
}

/// One `--include` or `--exclude` pattern. Serialized as its string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Pattern {
    pub kind: Option<Kind>,
    /// One to three globs: schema, object, column.
    pub parts: Vec<String>,
}

impl Pattern {
    pub fn parse(s: &str) -> Result<Pattern, PatternError> {
        let err = |reason| PatternError { pattern: s.to_owned(), reason };
        let (kind, glob) = match s.split_once(':') {
            Some((k, rest)) => {
                let kind = match k {
                    "schema" => Kind::Schema,
                    "table" => Kind::Table,
                    "enum" => Kind::Enum,
                    "sequence" => Kind::Sequence,
                    "domain" => Kind::Domain,
                    "composite" => Kind::Composite,
                    "view" => Kind::View,
                    "materialized_view" => Kind::MaterializedView,
                    "function" => Kind::Function,
                    "procedure" => Kind::Procedure,
                    _ => {
                        return Err(err(
                            "the kind must be schema, table, enum, domain, composite, sequence, view, materialized_view, function or procedure",
                        ));
                    }
                };
                (Some(kind), rest)
            }
            None => (None, s),
        };
        let parts: Vec<String> = glob.split('.').map(str::to_owned).collect();
        if parts.iter().any(String::is_empty) || parts.len() > 3 {
            return Err(err("expected schema, schema.object or schema.table.column"));
        }
        match (kind, parts.len()) {
            (Some(Kind::Schema), n) if n != 1 => Err(err("a schema pattern has one part")),
            (
                Some(
                    Kind::Table
                    | Kind::Enum
                    | Kind::Sequence
                    | Kind::Domain
                    | Kind::Composite
                    | Kind::View
                    | Kind::MaterializedView
                    | Kind::Function
                    | Kind::Procedure,
                ),
                1,
            ) => Err(err("an object pattern needs schema.object")),
            (
                Some(
                    Kind::Enum
                    | Kind::Sequence
                    | Kind::Domain
                    | Kind::Composite
                    | Kind::View
                    | Kind::MaterializedView
                    | Kind::Function
                    | Kind::Procedure,
                ),
                3,
            ) => Err(err("only tables have columns")),
            _ => Ok(Pattern { kind, parts }),
        }
    }

    /// How this pattern relates to `object`: `Some(n)` when the parts both have match, where `n`
    /// compares the pattern's depth to the object's.
    fn relate(&self, object: &Path<'_>) -> Option<std::cmp::Ordering> {
        let kind_ok = match self.kind {
            None | Some(Kind::Schema) => true,
            // A schema contains objects of every kind.
            Some(k) => object.names.len() == 1 || object.kind == Some(k),
        };
        let common = self.parts.len().min(object.names.len());
        let parts_ok = self.parts[..common].iter().zip(&object.names[..common]).all(|(g, n)| glob(g, n));
        (kind_ok && parts_ok).then(|| self.parts.len().cmp(&object.names.len()))
    }
}

impl fmt::Display for Pattern {
    /// The pattern as [`Pattern::parse`] reads it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            None => "",
            Some(Kind::Schema) => "schema:",
            Some(Kind::Table) => "table:",
            Some(Kind::Enum) => "enum:",
            Some(Kind::Sequence) => "sequence:",
            Some(Kind::Domain) => "domain:",
            Some(Kind::Composite) => "composite:",
            Some(Kind::View) => "view:",
            Some(Kind::MaterializedView) => "materialized_view:",
            Some(Kind::Function) => "function:",
            Some(Kind::Procedure) => "procedure:",
        };
        write!(f, "{kind}{}", self.parts.join("."))
    }
}

impl TryFrom<String> for Pattern {
    type Error = PatternError;
    fn try_from(s: String) -> Result<Pattern, PatternError> {
        Pattern::parse(&s)
    }
}

impl From<Pattern> for String {
    fn from(p: Pattern) -> String {
        p.to_string()
    }
}

/// An object as patterns see it: its names from the schema down, and the kind of its second level
/// (a column's is its table's).
struct Path<'a> {
    kind: Option<Kind>,
    names: Vec<&'a str>,
}

/// `--include` and `--exclude` patterns; the default manages everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub include: Vec<Pattern>,
    pub exclude: Vec<Pattern>,
}

impl Filter {
    /// A filter from pattern strings.
    pub fn parse<I: AsRef<str>, E: AsRef<str>>(include: &[I], exclude: &[E]) -> Result<Filter, PatternError> {
        Ok(Filter {
            include: include.iter().map(|p| Pattern::parse(p.as_ref())).collect::<Result<_, _>>()?,
            exclude: exclude.iter().map(|p| Pattern::parse(p.as_ref())).collect::<Result<_, _>>()?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    fn manages(&self, object: &Path<'_>) -> bool {
        let included = self.include.is_empty() || self.include.iter().any(|p| p.relate(object).is_some());
        let excluded = self.exclude.iter().any(|p| p.relate(object).is_some_and(|o| o.is_le()));
        included && !excluded
    }

    pub fn manages_schema(&self, schema: &str) -> bool {
        self.manages(&Path { kind: Some(Kind::Schema), names: vec![schema] })
    }

    /// Whether an exclude pattern names `schema` itself (or a glob matching it), as distinct
    /// from the schema merely not being included: `--exclude schema:pg_catalog` is an explicit
    /// opt-out of managing `pg_catalog`'s extensions, where including only some other schema
    /// is not.
    pub fn excludes_schema(&self, schema: &str) -> bool {
        let object = Path { kind: Some(Kind::Schema), names: vec![schema] };
        self.exclude.iter().any(|p| p.relate(&object).is_some_and(|o| o.is_le()))
    }

    pub fn manages_object(&self, kind: Kind, name: &QualName) -> bool {
        self.manages(&Path { kind: Some(kind), names: vec![&name.schema, &name.name] })
    }

    pub fn manages_column(&self, table: &QualName, column: &str) -> bool {
        self.manages(&Path { kind: Some(Kind::Table), names: vec![&table.schema, &table.name, column] })
    }
}

/// `model` without the objects `filter` does not manage (see the module doc).
pub fn filter_model(model: &Model, filter: &Filter) -> Model {
    if filter.is_empty() {
        return model.clone();
    }
    let mut m = model.clone();
    m.schemas.retain(|name, _| filter.manages_schema(name));
    // An extension follows its canonical schema (see the module doc for the matrix): a
    // default-key extension is managed unless either backend-default name is explicitly
    // excluded; any other extension exactly when its (canonical) schema is managed.
    let default_excluded = filter.excludes_schema("pg_catalog") || filter.excludes_schema("public");
    m.extensions.retain(|_, e| {
        if is_default_extension_schema(&e.schema) { !default_excluded } else { filter.manages_schema(extension_schema_key(&e.schema)) }
    });
    m.enums.retain(|name, _| filter.manages_object(Kind::Enum, name));
    m.domains.retain(|name, _| filter.manages_object(Kind::Domain, name));
    m.composites.retain(|name, _| filter.manages_object(Kind::Composite, name));
    m.views.retain(|name, _| filter.manages_object(Kind::View, name));
    m.materialized_views.retain(|name, _| filter.manages_object(Kind::MaterializedView, name));
    m.functions.retain(|id, _| filter.manages_object(Kind::Function, &id.name));
    m.procedures.retain(|id, _| filter.manages_object(Kind::Procedure, &id.name));
    // A sequence `OWNED BY` a column follows that column: it is created and dropped with it.
    m.sequences.retain(|name, seq| match &seq.owned_by {
        Some(o) => filter.manages_object(Kind::Table, &o.table) && filter.manages_column(&o.table, &o.column),
        None => filter.manages_object(Kind::Sequence, name),
    });
    m.tables.retain(|name, _| filter.manages_object(Kind::Table, name));
    // A partition's columns are its parent's (the model holds only those it has of its own): a
    // column left out of a managed table is left out of its partitions too, with the constraints
    // and indexes over it, and so are the partitions' copies of those (`Table::inherited`), which
    // a detach counts against the parent's total (its own entries plus its copies). Each copy
    // is kept exactly when the parent entry it mirrors is kept in the filtered parent, matched
    // as inspect matches copies (`inherited_index` / `inherited_constraint` against the
    // parent's own and copied entries), each parent entry mirroring at most one copy. A copy
    // matching no parent entry, or whose parent is not in the model, follows its managed
    // ancestors' excluded columns. The pair `gone` returns is (its own and its ancestors',
    // its ancestors' only).
    let gone = |name: &QualName| -> (BTreeSet<String>, BTreeSet<String>) {
        let mut own_and_ancestors = BTreeSet::new();
        let mut ancestors_only = BTreeSet::new();
        let excluded = |t: &QualName, out: &mut BTreeSet<String>| {
            let columns = model.table_columns(t).unwrap_or_default();
            out.extend(columns.into_iter().filter(|c| !filter.manages_column(t, &c.name)).map(|c| c.name));
        };
        excluded(name, &mut own_and_ancestors);
        for t in model.partition_ancestors(name).into_iter().map(|t| &t.name).filter(|t| filter.manages_object(Kind::Table, t)) {
            excluded(t, &mut own_and_ancestors);
            excluded(t, &mut ancestors_only);
        }
        (own_and_ancestors, ancestors_only)
    };
    let uses = |excluded: &BTreeSet<String>, columns: &[String]| columns.iter().any(|col| excluded.contains(col));
    // Whether each table's own and copied entries survive filtering, aligned with the model's
    // lists; parents first, so a copy's mirrored entry already has its answer.
    let mut own_indexes: BTreeMap<QualName, Vec<bool>> = BTreeMap::new();
    let mut own_constraints: BTreeMap<QualName, Vec<bool>> = BTreeMap::new();
    let mut inherited_indexes: BTreeMap<QualName, Vec<bool>> = BTreeMap::new();
    let mut inherited_constraints: BTreeMap<QualName, Vec<bool>> = BTreeMap::new();
    let mut order: Vec<QualName> = model.tables.keys().cloned().collect();
    order.sort_by_key(|name| model.partition_ancestors(name).len());
    for name in &order {
        let Some(table) = model.tables.get(name) else { continue };
        let (gone, ancestors_only) = gone(name);
        let managed = filter.manages_object(Kind::Table, name);
        own_indexes.insert(name.clone(), table.indexes.iter().map(|i| managed && !uses(&gone, &i.columns)).collect());
        own_constraints.insert(name.clone(), table.constraints.iter().map(|c| managed && !uses(&gone, &c.columns)).collect());
        // The parent's entries with their answers, when the parent's are already computed.
        let parent =
            table.partition_of.as_ref().and_then(|p| model.tables.get(&p.parent)).filter(|p| inherited_indexes.contains_key(&p.name));
        let parent_name = parent.map_or(name, |p| &p.name);
        let index_parents = parent.map_or_else(Vec::new, |p| {
            parent_entries(&p.indexes, &own_indexes[&p.name], &p.inherited.indexes, &inherited_indexes[&p.name])
        });
        let kept = retained_copies(
            &table.inherited.indexes,
            &index_parents,
            |pi, ci| inherited_index(parent_name, index_parents[pi].0, name, &table.inherited.indexes[ci]),
            |ci| !uses(&ancestors_only, &table.inherited.indexes[ci].columns),
        );
        inherited_indexes.insert(name.clone(), kept);
        let constraint_parents = parent.map_or_else(Vec::new, |p| {
            parent_entries(&p.constraints, &own_constraints[&p.name], &p.inherited.constraints, &inherited_constraints[&p.name])
        });
        let kept = retained_copies(
            &table.inherited.constraints,
            &constraint_parents,
            |pi, ci| inherited_constraint(constraint_parents[pi].0, &table.inherited.constraints[ci]),
            |ci| !uses(&ancestors_only, &table.inherited.constraints[ci].columns),
        );
        inherited_constraints.insert(name.clone(), kept);
    }
    for t in m.tables.values_mut() {
        let (gone, _) = gone(&t.name);
        let uses = |columns: &[String]| columns.iter().any(|col| gone.contains(col));
        t.columns.retain(|c| !gone.contains(&c.name));
        t.constraints.retain(|c| !uses(&c.columns));
        t.indexes.retain(|i| !uses(&i.columns));
        t.inherited.not_null.retain(|column, _| !gone.contains(column));
        t.kept_not_null.retain(|column| !gone.contains(column));
        let keep = &inherited_indexes[&t.name];
        t.inherited.indexes = std::mem::take(&mut t.inherited.indexes)
            .into_iter()
            .zip(keep.iter())
            .filter(|(_, kept)| **kept)
            .map(|(index, _)| index)
            .collect();
        let keep = &inherited_constraints[&t.name];
        t.inherited.constraints = std::mem::take(&mut t.inherited.constraints)
            .into_iter()
            .zip(keep.iter())
            .filter(|(_, kept)| **kept)
            .map(|(constraint, _)| constraint)
            .collect();
    }
    m
}

/// A parent's own entries and its copies, each with whether it survives filtering, in that
/// order: the entries a partition's copies may mirror (as in inspect's `keep_partitions_own`).
fn parent_entries<'a, E>(own: &'a [E], own_kept: &[bool], inherited: &'a [E], inherited_kept: &[bool]) -> Vec<(&'a E, bool)> {
    own.iter().zip(own_kept.iter()).chain(inherited.iter().zip(inherited_kept.iter())).map(|(entry, kept)| (entry, *kept)).collect()
}

/// Whether each copy survives: assigned to the parent entry it mirrors (each such entry to at
/// most one copy, so copies defined like two entries keep the count of the survivors among
/// them), it survives exactly when that entry does; `without_parent` decides a copy assigned
/// to none.
fn retained_copies<E>(
    copies: &[E],
    parents: &[(&E, bool)],
    mirrors: impl Fn(usize, usize) -> bool,
    without_parent: impl Fn(usize) -> bool,
) -> Vec<bool> {
    let assigned = mirror_assignments(parents.len(), copies.len(), &mirrors);
    assigned.iter().enumerate().map(|(ci, parent)| parent.map_or_else(|| without_parent(ci), |pi| parents[pi].1)).collect()
}

/// A matching of copies to distinct parent entries each may mirror: `mirrors(parent, child)`.
fn mirror_assignments(parents: usize, children: usize, mirrors: &dyn Fn(usize, usize) -> bool) -> Vec<Option<usize>> {
    let mut taken_by: Vec<Option<usize>> = vec![None; parents];
    for child in 0..children {
        let mut seen = vec![false; parents];
        augment_mirror(child, parents, mirrors, &mut seen, &mut taken_by);
    }
    let mut assigned = vec![None; children];
    for (parent, child) in taken_by.iter().enumerate() {
        if let Some(child) = child {
            assigned[*child] = Some(parent);
        }
    }
    assigned
}

/// One augmenting step of [`mirror_assignments`]: give `child` a parent, moving the copy that
/// held it to another it mirrors when needed.
fn augment_mirror(
    child: usize,
    parents: usize,
    mirrors: &dyn Fn(usize, usize) -> bool,
    seen: &mut [bool],
    taken_by: &mut [Option<usize>],
) -> bool {
    for parent in 0..parents {
        if seen[parent] || !mirrors(parent, child) {
            continue;
        }
        seen[parent] = true;
        let displaced = taken_by[parent].is_some_and(|other| augment_mirror(other, parents, mirrors, seen, taken_by));
        if taken_by[parent].is_none() || displaced {
            taken_by[parent] = Some(child);
            return true;
        }
    }
    false
}

/// `model` without schema `schema` and everything in it (an exact name, not a pattern).
pub fn without_schema(model: &Model, schema: &str) -> Model {
    let mut m = model.clone();
    m.schemas.remove(schema);
    m.tables.retain(|n, _| n.schema != schema);
    m.enums.retain(|n, _| n.schema != schema);
    m.domains.retain(|n, _| n.schema != schema);
    m.composites.retain(|n, _| n.schema != schema);
    m.sequences.retain(|n, _| n.schema != schema);
    m.views.retain(|n, _| n.schema != schema);
    m.materialized_views.retain(|n, _| n.schema != schema);
    m.functions.retain(|id, _| id.name.schema != schema);
    m.procedures.retain(|id, _| id.name.schema != schema);
    // Extensions follow their canonical schema: removing either backend-default name
    // (`public` or `pg_catalog`, whose keys are one) removes both recordings of a
    // default-installed extension; removing any other schema keeps them.
    m.extensions.retain(|_, e| extension_schema_key(&e.schema) != extension_schema_key(schema));
    m
}

/// `model` reduced to the objects in `schema`, without the schema itself: what pgmig manages when
/// scoped to one schema.
///
/// Extensions follow the same rule by canonical schema ([`extension_schema_key`]), with the
/// default exception: schema mode manages every default-key extension (recorded in `public`
/// or in `pg_catalog` — the two recordings are retained alike from any scope, so a public-
/// scoped schema calling pgcrypto's `digest()` still plans its creation, whichever backend
/// recorded the desired model) and an extension in any other schema exactly when that schema
/// is the scoped one. Extensions in other non-default schemas are simply not managed from
/// this scope, and a column of the scoped schema using one assumes it exists.
pub fn scope_model(model: &Model, schema: &str) -> Model {
    let mut m = model.clone();
    m.schemas.clear();
    m.tables.retain(|n, _| n.schema == schema);
    m.enums.retain(|n, _| n.schema == schema);
    m.domains.retain(|n, _| n.schema == schema);
    m.composites.retain(|n, _| n.schema == schema);
    m.sequences.retain(|n, _| n.schema == schema);
    m.views.retain(|n, _| n.schema == schema);
    m.materialized_views.retain(|n, _| n.schema == schema);
    m.functions.retain(|id, _| id.name.schema == schema);
    m.procedures.retain(|id, _| id.name.schema == schema);
    m.extensions.retain(|_, e| is_default_extension_schema(&e.schema) || extension_schema_key(&e.schema) == schema);
    m
}

/// Whether `name` matches `pattern`, where `*` matches any run of characters and `?` one.
pub fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // Backtrack to the last `*`, letting it take one more character.
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use pgmig_model::{Column, Constraint, ConstraintKind, Enum, Index, Inherited, PartitionOf, Schema, Table};

    #[test]
    fn filters_serialize_as_pattern_strings() {
        let f = Filter::parse(
            &[
                "app",
                "table:public.t*.a?",
                "enum:x.e",
                "sequence:x.s",
                "schema:s",
                "domain:x.d",
                "composite:x.c",
                "view:x.v",
                "materialized_view:x.m",
            ],
            &["public.tmp_*"],
        )
        .expect("patterns");
        let json = serde_json::to_string(&f).expect("serialize");
        assert_eq!(
            json,
            r#"{"include":["app","table:public.t*.a?","enum:x.e","sequence:x.s","schema:s","domain:x.d","composite:x.c","view:x.v","materialized_view:x.m"],"exclude":["public.tmp_*"]}"#
        );
        assert_eq!(serde_json::from_str::<Filter>(&json).expect("deserialize"), f);
        assert_eq!(serde_json::from_str::<Filter>("{}").expect("defaults"), Filter::default());
        let err = serde_json::from_str::<Filter>(r#"{"include":["policy:public.v"]}"#).expect_err("bad pattern");
        assert!(err.to_string().contains("invalid filter pattern \"policy:public.v\""), "{err}");
    }

    #[test]
    fn globs_match_star_and_question_mark() {
        assert!(glob("tmp_*", "tmp_"));
        assert!(glob("tmp_*", "tmp_abc"));
        assert!(!glob("tmp_*", "tmp"));
        assert!(!glob("tmp_*", "xtmp_a"));
        assert!(glob("*", ""));
        assert!(glob("a?c", "abc"));
        assert!(!glob("a?c", "ac"));
        assert!(glob("*_log_*", "a_log_b_log_c"));
        assert!(glob("a*b*c", "aXbYbZc"));
        assert!(!glob("a*b*c", "aXbYbZ"));
        assert!(glob("Users", "Users"));
        assert!(!glob("users", "Users"));
        assert!(glob("é?", "éa"));
    }

    #[test]
    fn patterns_parse_kind_and_parts() {
        let p = Pattern::parse("table:public.tmp_*").expect("parse");
        assert_eq!(p, Pattern { kind: Some(Kind::Table), parts: vec!["public".into(), "tmp_*".into()] });
        assert_eq!(Pattern::parse("public.t.c").expect("parse").parts.len(), 3);
        assert_eq!(Pattern::parse("schema:app").expect("parse").kind, Some(Kind::Schema));
        for bad in [
            "",
            "a..b",
            "a.b.c.d",
            "policy:a.b",
            "schema:a.b",
            "table:a",
            "enum:a.b.c",
            "domain:a",
            "composite:a.b.c",
            "view:a.b.c",
            "materialized_view:a",
            "public.",
        ] {
            assert!(Pattern::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(
            Pattern::parse("policy:a.b").expect_err("bad").to_string(),
            "invalid filter pattern \"policy:a.b\": the kind must be schema, table, enum, domain, composite, sequence, view, materialized_view, function or procedure"
        );
        assert_eq!(Pattern::parse("view:x.v").expect("view").kind, Some(Kind::View));
        assert_eq!(Pattern::parse("materialized_view:x.m").expect("matview").kind, Some(Kind::MaterializedView));
        assert_eq!(Pattern::parse("materialized_view:x.m").expect("matview").to_string(), "materialized_view:x.m");
        assert_eq!(Pattern::parse("function:x.f").expect("function").kind, Some(Kind::Function));
        assert_eq!(Pattern::parse("procedure:x.p").expect("procedure").kind, Some(Kind::Procedure));
        assert_eq!(Pattern::parse("procedure:x.p").expect("procedure").to_string(), "procedure:x.p");
    }

    fn q(s: &str, n: &str) -> QualName {
        QualName::new(s, n)
    }

    #[test]
    fn excludes_name_objects_and_their_contents() {
        let f = Filter::parse::<&str, _>(&[], &["public.tmp_*"]).expect("filter");
        assert!(f.manages_schema("public"));
        assert!(!f.manages_object(Kind::Table, &q("public", "tmp_a")));
        assert!(!f.manages_object(Kind::Enum, &q("public", "tmp_a")));
        assert!(!f.manages_column(&q("public", "tmp_a"), "id"));
        assert!(f.manages_object(Kind::Table, &q("public", "users")));
        assert!(f.manages_object(Kind::Table, &q("app", "tmp_a")));

        let f = Filter::parse::<&str, _>(&[], &["app"]).expect("filter");
        assert!(!f.manages_schema("app"));
        assert!(!f.manages_object(Kind::Sequence, &q("app", "s")));
        assert!(f.manages_schema("public"));
    }

    #[test]
    fn kind_prefixes_limit_patterns_to_one_kind() {
        let f = Filter::parse::<&str, _>(&[], &["enum:public.*"]).expect("filter");
        assert!(!f.manages_object(Kind::Enum, &q("public", "mood")));
        assert!(f.manages_object(Kind::Table, &q("public", "mood")));
        assert!(f.manages_object(Kind::Domain, &q("public", "mood")));

        let f = Filter::parse::<&str, _>(&[], &["domain:public.d*", "composite:public.p*"]).expect("filter");
        assert!(!f.manages_object(Kind::Domain, &q("public", "dx")));
        assert!(f.manages_object(Kind::Composite, &q("public", "dx")));
        assert!(!f.manages_object(Kind::Composite, &q("public", "px")));
        assert!(f.manages_object(Kind::Enum, &q("public", "px")));
        assert!(f.manages_schema("public"));

        let f = Filter::parse(&["table:public.*"], &[] as &[&str]).expect("filter");
        assert!(f.manages_schema("public"), "a schema holding included objects is included");
        assert!(f.manages_object(Kind::Table, &q("public", "t")));
        assert!(f.manages_column(&q("public", "t"), "c"));
        assert!(!f.manages_object(Kind::Sequence, &q("public", "t_id_seq")));
        assert!(!f.manages_schema("app"));
    }

    #[test]
    fn views_and_materialized_views_filter_by_kind_and_schema() {
        use pgmig_model::{MaterializedView, Model, View, ViewOptions};
        let mut m = Model::empty_database();
        m.schemas.insert("app".into(), Schema { name: "app".into(), comment: None });
        let view = |name: &str| View {
            name: q("public", name),
            definition: " SELECT 1 AS id;".into(),
            columns: vec![],
            comment: None,
            options: ViewOptions::default(),
            dependencies: vec![],
            routine_dependencies: Vec::new(),
        };
        for name in ["v", "tmp_v"] {
            m.views.insert(q("public", name), view(name));
        }
        m.views.insert(q("app", "av"), View { name: q("app", "av"), ..view("av") });
        let mv = MaterializedView {
            name: q("public", "mv"),
            definition: " SELECT 1 AS id;".into(),
            columns: vec![],
            comment: None,
            populated: false,
            reloptions: vec![],
            indexes: vec![],
            dependencies: vec![],
            routine_dependencies: Vec::new(),
        };
        m.materialized_views.insert(mv.name.clone(), mv.clone());
        m.materialized_views.insert(q("app", "amv"), MaterializedView { name: q("app", "amv"), ..mv });

        // A pattern with a kind limits it; a pattern without one covers views and matviews too.
        let f = Filter::parse::<&str, _>(&[], &["view:public.*", "materialized_view:public.*"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(out.views.keys().collect::<Vec<_>>(), [&q("app", "av")]);
        assert_eq!(out.materialized_views.keys().collect::<Vec<_>>(), [&q("app", "amv")]);
        let f = Filter::parse::<&str, _>(&[], &["public.tmp_*"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(out.views.keys().collect::<Vec<_>>(), [&q("app", "av"), &q("public", "v")]);
        assert_eq!(out.materialized_views.len(), 2);
        // Scope and without_schema drop views and matviews outside the schema.
        assert_eq!(scope_model(&m, "public").views.keys().collect::<Vec<_>>(), [&q("public", "tmp_v"), &q("public", "v")]);
        assert_eq!(scope_model(&m, "public").materialized_views.keys().collect::<Vec<_>>(), [&q("public", "mv")]);
        assert_eq!(without_schema(&m, "app").views.keys().collect::<Vec<_>>(), [&q("public", "tmp_v"), &q("public", "v")]);
        assert_eq!(without_schema(&m, "app").materialized_views.keys().collect::<Vec<_>>(), [&q("public", "mv")]);
    }

    #[test]
    fn functions_and_procedures_filter_by_kind_and_schema() {
        use pgmig_model::{ArgMode, ParallelSafety, Routine, RoutineArg, RoutineId, Volatility};
        let q = |s: &str, n: &str| QualName::new(s, n);
        let routine = |schema: &str, name: &str| Routine {
            name: q(schema, name),
            args: vec![RoutineArg { mode: ArgMode::In, name: Some("a".into()), type_name: "integer".into(), type_ref: None }],
            result: Some("integer".into()),
            result_ref: None,
            language: "sql".into(),
            volatility: Volatility::Volatile,
            strict: false,
            security_definer: false,
            leakproof: false,
            parallel_safety: ParallelSafety::Unsafe,
            cost: "100".into(),
            rows: "0".into(),
            config: vec![],
            body: "SELECT a".into(),
            comment: None,
            dependencies: vec![],
            routine_dependencies: Vec::new(),
            sql_body: false,
        };
        let id = |schema: &str, name: &str| RoutineId::new(q(schema, name), vec!["integer".into()]);
        let mut m = Model::empty_database();
        m.schemas.insert("app".into(), Schema { name: "app".into(), comment: None });
        for (schema, name) in [("public", "f"), ("public", "tmp_f"), ("app", "af")] {
            let r = routine(schema, name);
            m.functions.insert(id(schema, name), r);
        }
        for (schema, name) in [("public", "p"), ("app", "ap")] {
            let mut r = routine(schema, name);
            r.result = None;
            m.procedures.insert(id(schema, name), r);
        }
        // A kind limits a pattern to it; a pattern without a kind covers routines too.
        let f = Filter::parse::<&str, _>(&[], &["function:public.*", "procedure:public.*"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(out.functions.keys().cloned().collect::<Vec<_>>(), [id("app", "af")]);
        assert_eq!(out.procedures.keys().cloned().collect::<Vec<_>>(), [id("app", "ap")]);
        let f = Filter::parse::<&str, _>(&[], &["public.tmp_*"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(out.functions.len(), 2);
        assert!(!out.functions.contains_key(&id("public", "tmp_f")));
        // Scope and without_schema drop routines outside the schema.
        assert_eq!(scope_model(&m, "public").functions.keys().cloned().collect::<Vec<_>>(), [id("public", "f"), id("public", "tmp_f")]);
        assert_eq!(scope_model(&m, "public").procedures.keys().cloned().collect::<Vec<_>>(), [id("public", "p")]);
        assert_eq!(without_schema(&m, "app").functions.keys().cloned().collect::<Vec<_>>(), [id("public", "f"), id("public", "tmp_f")]);
        assert_eq!(without_schema(&m, "app").procedures.keys().cloned().collect::<Vec<_>>(), [id("public", "p")]);
    }

    #[test]
    fn column_patterns_include_their_table_and_exclude_only_the_column() {
        let f = Filter::parse(&["public.t.a"], &[] as &[&str]).expect("filter");
        assert!(f.manages_object(Kind::Table, &q("public", "t")));
        assert!(f.manages_column(&q("public", "t"), "a"));
        assert!(!f.manages_column(&q("public", "t"), "b"));
        assert!(!f.manages_object(Kind::Table, &q("public", "u")));

        let f = Filter::parse::<&str, _>(&[], &["public.*.secret_*"]).expect("filter");
        assert!(f.manages_object(Kind::Table, &q("public", "t")));
        assert!(!f.manages_column(&q("public", "t"), "secret_key"));
        assert!(f.manages_column(&q("public", "t"), "id"));
    }

    fn column(name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: "integer".into(),
            type_ref: None,
            not_null: false,
            not_null_name: None,
            default: None,
            comment: None,
            default_sequences: vec![],
            default_functions: Vec::new(),
            identity: None,

            collation: None,
            compression: None,
            generated: None,

            storage: None,
        }
    }

    #[test]
    fn filtering_a_model_drops_unmanaged_objects_and_constraints_on_unmanaged_columns() {
        let mut m = Model::empty_database();
        m.schemas.insert("app".into(), Schema { name: "app".into(), comment: None });
        let check = Constraint {
            name: "t_legacy_check".into(),
            kind: ConstraintKind::Check,
            definition: "CHECK ((legacy > 0))".into(),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: vec!["legacy".into()],
            references: None,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let index = |name: &str, col: &str| Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON public.t USING btree ({col})"),
            unique: false,
            columns: vec![col.into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let t = Table {
            name: q("public", "t"),
            columns: vec![column("id"), column("legacy")],
            comment: None,
            constraints: vec![check],
            indexes: vec![index("t_id_idx", "id"), index("t_legacy_idx", "legacy")],
            partition_key: None,
            partition_of: None,
            inherited: Default::default(),

            reloptions: Vec::new(),
            replica_identity: Default::default(),
            unlogged: false,
            kept_not_null: Default::default(),
            children: Default::default(),
        };
        m.tables.insert(t.name.clone(), t);
        let tmp = Table {
            name: q("public", "tmp_x"),
            columns: vec![],
            comment: None,
            constraints: vec![],
            indexes: vec![],
            partition_key: None,
            partition_of: None,
            inherited: Default::default(),

            reloptions: Vec::new(),
            replica_identity: Default::default(),
            unlogged: false,
            kept_not_null: Default::default(),
            children: Default::default(),
        };
        m.tables.insert(tmp.name.clone(), tmp);
        m.enums.insert(q("app", "mood"), Enum { name: q("app", "mood"), labels: vec![], comment: None });
        let domain = pgmig_model::Domain {
            name: q("public", "tmp_d"),
            base_type: "integer".into(),
            base_ref: None,
            collation: None,
            default: None,
            default_functions: Vec::new(),
            not_null: false,
            constraints: vec![],
            comment: None,
        };
        m.domains.insert(domain.name.clone(), domain.clone());
        m.domains.insert(q("app", "d"), pgmig_model::Domain { name: q("app", "d"), ..domain });
        let composite = pgmig_model::Composite { name: q("public", "pair"), attributes: vec![], comment: None };
        m.composites.insert(composite.name.clone(), composite);

        let f = Filter::parse::<&str, _>(&[], &["public.tmp_*", "public.t.legacy", "schema:app"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(out.schemas.keys().collect::<Vec<_>>(), ["public"]);
        assert_eq!(out.tables.keys().collect::<Vec<_>>(), [&q("public", "t")]);
        let t = &out.tables[&q("public", "t")];
        assert_eq!(t.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id"]);
        assert!(t.constraints.is_empty());
        assert_eq!(t.indexes.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["t_id_idx"]);
        assert!(out.enums.is_empty());
        assert!(out.domains.is_empty());
        assert_eq!(out.composites.keys().collect::<Vec<_>>(), [&q("public", "pair")]);
        assert_eq!(filter_model(&m, &Filter::default()), m);

        let scoped = scope_model(&m, "public");
        assert!(scoped.schemas.is_empty() && scoped.enums.is_empty());
        assert_eq!(scoped.domains.keys().collect::<Vec<_>>(), [&q("public", "tmp_d")]);
        assert!(without_schema(&m, "app").domains.keys().all(|d| d.schema == "public"));
        assert_eq!(scoped.tables.len(), 2);
    }

    #[test]
    fn extensions_follow_their_schema_unless_it_is_pg_catalog() {
        use pgmig_model::Extension;
        let mut m = Model::empty_database();
        m.schemas.insert("app".into(), pgmig_model::Schema { name: "app".into(), comment: None });
        for (name, schema) in [("citext", "public"), ("pgcrypto", "pg_catalog"), ("postgis", "app")] {
            m.extensions.insert(name.into(), Extension { name: name.into(), schema: schema.into(), version: "1".into() });
        }
        fn names(m: &Model) -> Vec<&str> {
            m.extensions.keys().map(String::as_str).collect()
        }

        // Excluding either backend-default name unmanages every default-key extension on
        // both sides of a diff (citext recorded in public and pgcrypto in pg_catalog alike),
        // so no DROP EXTENSION is planned for either; app's postgis stays. (Cross-recorded
        // retention is pinned by `extension_retention_depends_only_on_the_canonical_schema`.)
        for excl in [&["schema:public"][..], &["schema:pg_catalog"][..]] {
            let f = Filter::parse::<&str, _>(&[] as &[&str], excl).expect("filter");
            assert_eq!(names(&filter_model(&m, &f)), ["postgis"], "exclude {excl:?}");
        }
        // Including only app still manages the default-key extensions, whose functions app
        // may use; postgis (in app) is managed by the include.
        let f = Filter::parse::<&str, _>(&["schema:app"], &[] as &[&str]).expect("filter");
        assert_eq!(names(&filter_model(&m, &f)), ["citext", "pgcrypto", "postgis"]);
        assert_eq!(names(&filter_model(&m, &Filter::default())), ["citext", "pgcrypto", "postgis"]);
        // An explicit exclude of a backend-default name is the opt-out: with it, including
        // only app no longer manages the defaults (so no DROP EXTENSION is planned for
        // them); without it, the include-only-app filter above still does.
        let f = Filter::parse::<&str, _>(&["schema:app"], &["schema:pg_catalog"]).expect("filter");
        assert!(f.excludes_schema("pg_catalog") && !f.excludes_schema("app"));
        assert_eq!(names(&filter_model(&m, &f)), ["postgis"]);

        // Schema scope: the scoped schema's own extensions plus every default-key one,
        // whichever default namespace recorded them.
        assert_eq!(names(&scope_model(&m, "app")), ["citext", "pgcrypto", "postgis"]);
        assert_eq!(names(&scope_model(&m, "public")), ["citext", "pgcrypto"]);
        assert_eq!(names(&without_schema(&m, "app")), ["citext", "pgcrypto"]);
        // Removing either backend-default name removes every default-key extension (both
        // recordings share one canonical schema); removing app removes only postgis.
        assert_eq!(names(&without_schema(&m, "pg_catalog")), ["postgis"]);
        assert_eq!(names(&without_schema(&m, "public")), ["postgis"]);
    }

    /// Retention of an extension depends only on its canonical schema
    /// (`extension_schema_key`), never on which backend-default namespace (`public` or
    /// `pg_catalog`) a backend happened to record: the same extension recorded with either
    /// default is retained identically under the same filter/scope/removal, so no spurious
    /// CREATE/DROP EXTENSION is planned between a pgmem-recorded desired model and a
    /// Postgres-recorded target (or the reverse).
    #[test]
    fn extension_retention_depends_only_on_the_canonical_schema() {
        use pgmig_model::Extension;
        fn model(default: &str) -> Model {
            let mut m = Model::empty_database();
            m.schemas.insert("app".into(), pgmig_model::Schema { name: "app".into(), comment: None });
            m.schemas.insert("ext".into(), pgmig_model::Schema { name: "ext".into(), comment: None });
            for (name, schema) in [("citext", default), ("pgcrypto", default), ("in_ext", "ext")] {
                m.extensions.insert(name.into(), Extension { name: name.into(), schema: schema.into(), version: "1".into() });
            }
            m
        }
        fn names(m: &Model) -> Vec<String> {
            m.extensions.keys().cloned().collect()
        }
        let (public_side, catalog_side) = (model("public"), model("pg_catalog"));
        let both = |op: &dyn Fn(&Model) -> Model| {
            let (a, b) = (op(&public_side), op(&catalog_side));
            assert_eq!(names(&a), names(&b), "retention differs for public- vs pg_catalog-recorded defaults");
            names(&a)
        };

        // The matrix (default-key extensions: citext/pgcrypto; `ext` extension: in_ext):
        // include-app-only manages the defaults (exception) but not `ext`;
        let f = Filter::parse::<&str, _>(&["schema:app"], &[] as &[&str]).expect("filter");
        assert_eq!(both(&|m| filter_model(m, &f)), ["citext", "pgcrypto"]);
        // excluding either default name unmanages both recordings of the defaults, and
        // leaves `ext` managed; excluding both is the same;
        for excl in [&["schema:pg_catalog"][..], &["schema:public"][..], &["schema:pg_catalog", "schema:public"][..]] {
            let f = Filter::parse::<&str, _>(&[] as &[&str], excl).expect("filter");
            assert_eq!(both(&|m| filter_model(m, &f)), ["in_ext"], "exclude {excl:?}");
        }
        // excluding only `ext` leaves the defaults managed and drops `in_ext`.
        let f = Filter::parse::<&str, _>(&[] as &[&str], &["schema:ext"]).expect("filter");
        assert_eq!(both(&|m| filter_model(m, &f)), ["citext", "pgcrypto"]);

        // Scope: defaults are managed from any scope; a non-default extension only from its
        // own.
        assert_eq!(both(&|m| scope_model(m, "app")), ["citext", "pgcrypto"]);
        assert_eq!(both(&|m| scope_model(m, "ext")), ["citext", "in_ext", "pgcrypto"]);
        assert_eq!(both(&|m| scope_model(m, "public")), ["citext", "pgcrypto"]);
        assert_eq!(both(&|m| scope_model(m, "pg_catalog")), ["citext", "pgcrypto"]);
        // Removal: removing either default name removes both recordings of the defaults;
        // removing any other schema keeps them.
        assert_eq!(both(&|m| without_schema(m, "public")), ["in_ext"]);
        assert_eq!(both(&|m| without_schema(m, "pg_catalog")), ["in_ext"]);
        assert_eq!(both(&|m| without_schema(m, "app")), ["citext", "in_ext", "pgcrypto"]);
        assert_eq!(both(&|m| without_schema(m, "ext")), ["citext", "pgcrypto"]);
    }

    /// A partition's inherited copies are its parent's: they follow the managed ancestors'
    /// exclusions, not the partition's own name. Its own indexes over a column excluded under
    /// its own name still go, and a copy over a column both sides exclude still goes.
    #[test]
    fn inherited_copies_follow_the_parent_exclusions_not_the_partitions_own() {
        let index = |table: &str, name: &str, col: &str| Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON public.{table} USING btree ({col})"),
            unique: false,
            columns: vec![col.into()],
            comment: None,
            on_partitioned_table: table == "t",
            functions: Vec::new(),
        };
        let mut m = Model::empty_database();
        let parent = Table {
            name: q("public", "t"),
            columns: vec![column("id"), column("legacy")],
            comment: None,
            constraints: vec![],
            indexes: vec![index("t", "t_id_idx", "id"), index("t", "t_legacy_idx", "legacy")],
            partition_key: Some("RANGE (id)".into()),
            partition_of: None,
            inherited: Default::default(),

            reloptions: Vec::new(),
            replica_identity: Default::default(),
            unlogged: false,
            kept_not_null: Default::default(),
            children: Default::default(),
        };
        m.tables.insert(parent.name.clone(), parent);
        let partition = Table {
            name: q("public", "t_2"),
            columns: vec![],
            comment: None,
            constraints: vec![],
            indexes: vec![index("t_2", "t_2_own_legacy_idx", "legacy")],
            partition_key: None,
            partition_of: Some(PartitionOf { parent: q("public", "t"), bound: "FOR VALUES FROM (100) TO (200)".into() }),
            inherited: Inherited {
                constraints: vec![],
                indexes: vec![index("t_2", "t_2_id_idx", "id"), index("t_2", "t_2_legacy_idx", "legacy")],
                ..Inherited::default()
            },

            reloptions: Vec::new(),
            replica_identity: Default::default(),
            unlogged: false,
            kept_not_null: Default::default(),
            children: Default::default(),
        };
        m.tables.insert(partition.name.clone(), partition);

        let names = |out: &Model, table: &str, inherited: bool| -> Vec<String> {
            let t = &out.tables[&q("public", table)];
            let source = if inherited { &t.inherited.indexes } else { &t.indexes };
            source.iter().map(|i| i.name.clone()).collect()
        };

        // Only the partition's own name excludes `legacy`: the parent keeps its index, so the
        // copy mirroring it stays; the partition's own index over `legacy` goes with its column.
        let f = Filter::parse::<&str, _>(&[], &["public.t_2.legacy"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(names(&out, "t", false), ["t_id_idx", "t_legacy_idx"]);
        assert_eq!(names(&out, "t_2", true), ["t_2_id_idx", "t_2_legacy_idx"]);
        assert!(names(&out, "t_2", false).is_empty(), "the partition's own index over its excluded column goes");

        // The parent's name (with or without the partition's) excludes `legacy`: the parent's
        // index and the copy mirroring it both go.
        for patterns in [&["public.t.legacy"][..], &["public.t.legacy", "public.t_2.legacy"][..]] {
            let f = Filter::parse::<&str, _>(&[], patterns).expect("filter");
            let out = filter_model(&m, &f);
            assert_eq!(names(&out, "t", false), ["t_id_idx"], "{patterns:?}");
            assert_eq!(names(&out, "t_2", true), ["t_2_id_idx"], "{patterns:?}");
        }
    }

    /// Depth two: a leaf's copy follows the parent entry it mirrors, per copy. Excluding
    /// `legacy` only under the intermediate `t_1` drops `t_1`'s own index and unique
    /// constraint over it (and the leaf's copies of those), but `t_1` keeps its inherited
    /// copies of the root's, so the leaf keeps its copies of those: a detach of the leaf
    /// counts its copies against `t_1`'s total, which is exactly the retained ones.
    #[test]
    fn a_leaf_copies_follow_the_parent_entry_each_one_mirrors() {
        let index = |table: &str, name: &str, cols: &[&str]| Index {
            name: name.into(),
            definition: format!("CREATE INDEX {name} ON public.{table} USING btree ({})", cols.join(", ")),
            unique: false,
            columns: cols.iter().map(|c| (*c).into()).collect(),
            comment: None,
            on_partitioned_table: table != "t_1_a",
            functions: Vec::new(),
        };
        let unique = |name: &str, cols: &[&str]| Constraint {
            name: name.into(),
            kind: ConstraintKind::Unique,
            definition: format!("UNIQUE ({})", cols.join(", ")),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: cols.iter().map(|c| (*c).into()).collect(),
            references: None,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let table = |name: &str,
                     partition_key: Option<&str>,
                     partition_of: Option<QualName>,
                     indexes: Vec<Index>,
                     constraints: Vec<Constraint>,
                     inherited: Inherited| Table {
            name: q("public", name),
            columns: if name == "t" { vec![column("id"), column("legacy")] } else { vec![] },
            comment: None,
            constraints,
            indexes,
            partition_key: partition_key.map(Into::into),
            partition_of: partition_of.map(|parent| PartitionOf { parent, bound: "FOR VALUES FROM (1) TO (100)".into() }),
            inherited,

            reloptions: Vec::new(),
            replica_identity: Default::default(),
            unlogged: false,
            kept_not_null: Default::default(),
            children: Default::default(),
        };
        let mut m = Model::empty_database();
        let root = table(
            "t",
            Some("RANGE (id)"),
            None,
            vec![index("t", "t_id_idx", &["id"]), index("t", "t_legacy_idx", &["legacy"])],
            vec![unique("t_legacy_key", &["legacy"])],
            Inherited::default(),
        );
        m.tables.insert(root.name.clone(), root);
        let sub = table(
            "t_1",
            Some("RANGE (id)"),
            Some(q("public", "t")),
            vec![index("t_1", "t_1_legacy_id_idx", &["legacy", "id"])],
            vec![unique("t_1_legacy_id_key", &["legacy", "id"])],
            Inherited {
                constraints: vec![unique("t_1_legacy_key", &["legacy"])],
                indexes: vec![index("t_1", "t_1_id_idx", &["id"]), index("t_1", "t_1_legacy_idx", &["legacy"])],
                ..Inherited::default()
            },
        );
        m.tables.insert(sub.name.clone(), sub);
        let leaf = table(
            "t_1_a",
            None,
            Some(q("public", "t_1")),
            vec![],
            vec![],
            Inherited {
                constraints: vec![unique("t_1_a_legacy_key", &["legacy"]), unique("t_1_a_legacy_id_key", &["legacy", "id"])],
                indexes: vec![
                    index("t_1_a", "t_1_a_id_idx", &["id"]),
                    index("t_1_a", "t_1_a_legacy_idx", &["legacy"]),
                    index("t_1_a", "t_1_a_legacy_id_idx", &["legacy", "id"]),
                ],
                ..Inherited::default()
            },
        );
        m.tables.insert(leaf.name.clone(), leaf);

        let index_names = |out: &Model, table: &str, inherited: bool| -> Vec<String> {
            let t = &out.tables[&q("public", table)];
            let source = if inherited { &t.inherited.indexes } else { &t.indexes };
            source.iter().map(|i| i.name.clone()).collect()
        };
        let constraint_names = |out: &Model, table: &str, inherited: bool| -> Vec<String> {
            let t = &out.tables[&q("public", table)];
            let source = if inherited { &t.inherited.constraints } else { &t.constraints };
            source.iter().map(|c| c.name.clone()).collect()
        };

        // Only the intermediate excludes `legacy`.
        let f = Filter::parse::<&str, _>(&[], &["public.t_1.legacy"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(index_names(&out, "t", false), ["t_id_idx", "t_legacy_idx"]);
        assert_eq!(constraint_names(&out, "t", false), ["t_legacy_key"]);
        assert!(index_names(&out, "t_1", false).is_empty(), "t_1's own index over its excluded column goes");
        assert!(constraint_names(&out, "t_1", false).is_empty(), "t_1's own key over its excluded column goes");
        assert_eq!(index_names(&out, "t_1", true), ["t_1_id_idx", "t_1_legacy_idx"], "t_1 keeps the root's copies");
        assert_eq!(constraint_names(&out, "t_1", true), ["t_1_legacy_key"]);
        assert_eq!(
            index_names(&out, "t_1_a", true),
            ["t_1_a_id_idx", "t_1_a_legacy_idx"],
            "the leaf keeps its copies of the root's entries and drops its copy of t_1's own index"
        );
        assert_eq!(constraint_names(&out, "t_1_a", true), ["t_1_a_legacy_key"]);

        // The root excludes `legacy`: it goes at every level.
        let f = Filter::parse::<&str, _>(&[], &["public.t.legacy"]).expect("filter");
        let out = filter_model(&m, &f);
        assert_eq!(index_names(&out, "t", false), ["t_id_idx"]);
        assert!(constraint_names(&out, "t", false).is_empty());
        assert!(index_names(&out, "t_1", false).is_empty());
        assert_eq!(index_names(&out, "t_1", true), ["t_1_id_idx"]);
        assert!(constraint_names(&out, "t_1", true).is_empty());
        assert_eq!(index_names(&out, "t_1_a", true), ["t_1_a_id_idx"]);
        assert!(constraint_names(&out, "t_1_a", true).is_empty());
    }
}
