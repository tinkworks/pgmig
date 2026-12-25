//! `schema diagram`: an entity-relationship diagram of a schema's tables, as Mermaid or Graphviz text.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use pgmig_model::{Constraint, ConstraintKind, Index, Model, QualName, References, Table};
use serde::{Deserialize, Serialize};

use crate::{Options, Result, ShadowSpec, Source, load_model};

/// The language a diagram is written in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagramSyntax {
    /// A Mermaid `erDiagram`.
    #[default]
    Mermaid,
    /// A Graphviz `digraph` (DOT).
    Graphviz,
}

/// `schema diagram`: the tables `opts` manages in `source`, their columns with the key each is part
/// of, and a line for each foreign key.
///
/// A partition is not drawn: it is its partitioned table, and its foreign keys are drawn from there. A
/// table that is not managed but referenced by a foreign key is drawn without columns.
pub fn schema_diagram(source: &Source, shadow: &ShadowSpec, opts: &Options, syntax: DiagramSyntax) -> Result<String> {
    opts.validate()?;
    let diagram = Diagram::new(&opts.managed(&load_model(source, shadow)?), opts.schema.as_deref());
    Ok(match syntax {
        DiagramSyntax::Mermaid => diagram.mermaid(),
        DiagramSyntax::Graphviz => diagram.graphviz(),
    })
}

struct Diagram {
    entities: Vec<Entity>,
    links: Vec<Link>,
}

struct Entity {
    /// `schema.table`, or the table alone in schema mode. As stored, not quoted as SQL.
    name: String,
    columns: Vec<Attribute>,
}

struct Attribute {
    name: String,
    type_name: String,
    primary: bool,
    foreign: bool,
    unique: bool,
}

/// A foreign key. `child` and `parent` index [`Diagram::entities`].
struct Link {
    child: usize,
    parent: usize,
    /// The referencing columns.
    label: String,
    /// At most one row of the child references a row of the parent.
    child_unique: bool,
    /// A row of the child can have no parent: a referencing column is nullable.
    parent_optional: bool,
}

impl Diagram {
    fn new(model: &Model, schema: Option<&str>) -> Diagram {
        let drawn = model.tables.values().filter(|t| root(model, &t.name) == &t.name);
        let foreign_keys =
            || model.tables.values().flat_map(|t| t.constraints.iter().filter_map(move |c| c.references.as_ref().map(|r| (t, c, r))));
        let mut names: BTreeSet<&QualName> = drawn.map(|t| &t.name).collect();
        names.extend(foreign_keys().map(|(_, _, r)| root(model, &r.table)));
        let index: BTreeMap<&QualName, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
        Diagram {
            entities: names.iter().map(|n| entity(model, n, schema)).collect(),
            links: foreign_keys().map(|(t, c, r)| link(model, &index, t, c, r)).collect(),
        }
    }

    fn mermaid(&self) -> String {
        let names = mermaid_names(&self.entities);
        let mut out = String::from("erDiagram\n");
        for (e, name) in self.entities.iter().zip(&names) {
            if e.columns.is_empty() {
                let _ = writeln!(out, "    \"{name}\"");
                continue;
            }
            let _ = writeln!(out, "    \"{name}\" {{");
            for c in &e.columns {
                let _ = writeln!(out, "        {}", mermaid_attribute(c));
            }
            out.push_str("    }\n");
        }
        for l in &self.links {
            let parent = if l.parent_optional { "|o" } else { "||" };
            let child = if l.child_unique { "o|" } else { "o{" };
            let _ = writeln!(out, "    \"{}\" {parent}--{child} \"{}\" : \"{}\"", names[l.parent], names[l.child], mermaid_text(&l.label));
        }
        out
    }

    fn graphviz(&self) -> String {
        let mut out = String::from("digraph schema {\n    rankdir=LR;\n    node [shape=plain];\n    edge [dir=both];\n");
        for (i, e) in self.entities.iter().enumerate() {
            let _ = writeln!(out, "    t{i} [label=<<table border=\"0\" cellborder=\"1\" cellspacing=\"0\">");
            let _ = writeln!(out, "        <tr><td colspan=\"3\"><b>{}</b></td></tr>", html(&e.name));
            for c in &e.columns {
                let cells = [html(&c.name), html(&c.type_name), c.keys()].map(|s| format!("<td align=\"left\">{s}</td>"));
                let _ = writeln!(out, "        <tr>{}</tr>", cells.concat());
            }
            out.push_str("    </table>>];\n");
        }
        for l in &self.links {
            // The end nearest the table comes first: `crow` or `tee`, then `odot` for "or none".
            let child = if l.child_unique { "teeodot" } else { "crowodot" };
            let parent = if l.parent_optional { "teeodot" } else { "teetee" };
            let _ = writeln!(out, "    t{} -> t{} [arrowtail={child}, arrowhead={parent}, label=<{}>];", l.child, l.parent, html(&l.label));
        }
        out.push_str("}\n");
        out
    }
}

impl Attribute {
    /// `PK`, `FK` and `UK`, those that apply.
    fn keys(&self) -> String {
        let keys = [(self.primary, "PK"), (self.foreign, "FK"), (self.unique, "UK")];
        keys.into_iter().filter_map(|(on, key)| on.then_some(key)).collect::<Vec<_>>().join(", ")
    }
}

/// The table a table is drawn as: itself, or the topmost table it is a partition of.
fn root<'a>(model: &'a Model, table: &'a QualName) -> &'a QualName {
    model.partition_ancestors(table).last().map_or(table, |t| &t.name)
}

fn entity(model: &Model, name: &QualName, schema: Option<&str>) -> Entity {
    let shown = if schema == Some(name.schema.as_str()) { name.name.clone() } else { format!("{}.{}", name.schema, name.name) };
    let Some(table) = model.tables.get(name) else { return Entity { name: shown, columns: vec![] } };
    // A partition is drawn only when its parent is not managed: then with the columns it lists.
    let columns = model.table_columns(name).unwrap_or_else(|| table.columns.clone());
    let within = |kind: ConstraintKind, column: &String| table.constraints.iter().any(|c| c.kind == kind && c.columns.contains(column));
    let columns = columns
        .into_iter()
        .map(|c| Attribute {
            primary: within(ConstraintKind::PrimaryKey, &c.name),
            foreign: within(ConstraintKind::ForeignKey, &c.name),
            unique: unique_keys(table, false).any(|key| key == std::slice::from_ref(&c.name)),
            name: c.name,
            type_name: c.type_name,
        })
        .collect();
    Entity { name: shown, columns }
}

fn link(model: &Model, index: &BTreeMap<&QualName, usize>, table: &Table, fk: &Constraint, references: &References) -> Link {
    let child = root(model, &table.name);
    let columns = model.table_columns(&table.name).unwrap_or_else(|| table.columns.clone());
    let nullable = |name: &String| !columns.iter().any(|c| c.name == *name && c.not_null);
    // A foreign key of one partition says nothing about the rows of the others.
    let partial = child != &table.name;
    Link {
        child: index[child],
        parent: index[root(model, &references.table)],
        label: fk.columns.join(", "),
        child_unique: !partial && unique_keys(table, true).any(|key| key.iter().all(|c| fk.columns.contains(c))),
        parent_optional: partial || fk.columns.iter().any(nullable),
    }
}

/// The sets of columns no two rows share (unless one is null): unique constraints and unique indexes
/// over all rows and plain columns, and with `primary` the primary key.
fn unique_keys(table: &Table, primary: bool) -> impl Iterator<Item = &[String]> {
    let constraints = table.constraints.iter().filter(move |c| match c.kind {
        ConstraintKind::Unique => true,
        ConstraintKind::PrimaryKey => primary,
        _ => false,
    });
    // `WITHOUT OVERLAPS`: rows can share the other columns, and the period only has to differ.
    let constraints = constraints.filter(|c| !c.definition.contains("WITHOUT OVERLAPS")).map(|c| c.columns.as_slice());
    constraints.chain(table.indexes.iter().filter(|i| plain_unique(i)).map(|i| i.columns.as_slice()))
}

/// Whether the index is unique and its definition ends with its column list, the only parentheses in
/// it: no expression, no `WHERE`. One with `INCLUDE`, `WITH` or a parenthesis in a name is taken for
/// not unique, which draws a line as "many" that could be "one".
fn plain_unique(index: &Index) -> bool {
    index.unique && index.definition.ends_with(')') && index.definition.matches('(').count() == 1
}

/// The entities' names as Mermaid accepts them between double quotes, still distinct.
fn mermaid_names(entities: &[Entity]) -> Vec<String> {
    let mut used = BTreeSet::new();
    let names = entities.iter().map(|e| {
        let base = mermaid_text(&e.name);
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.clone()) {
            name = format!("{base} ({n})");
            n += 1;
        }
        name
    });
    names.collect()
}

/// Text for between double quotes, which Mermaid has no escape for: `_` replaces what it refuses there
/// (`"`, `\`, `%`, control characters) and `~`, which it reads as a generic type in an attribute.
fn mermaid_text(s: &str) -> String {
    s.chars().map(|c| if c.is_control() || matches!(c, '"' | '\\' | '%' | '~') { '_' } else { c }).collect()
}

/// `type name keys "comment"`. The comment is the column's name when Mermaid cannot take it as a word.
fn mermaid_attribute(c: &Attribute) -> String {
    let name = mermaid_word(&c.name);
    let mut out = format!("{} {name}", mermaid_word(&c.type_name));
    let keys = c.keys();
    if !keys.is_empty() {
        let _ = write!(out, " {keys}");
    }
    if name != c.name {
        let _ = write!(out, " \"{}\"", mermaid_text(&c.name));
    }
    out
}

/// An attribute's type or name: Mermaid takes ASCII letters, digits, `_`, `-`, brackets and parentheses,
/// starting with a letter or `_`. A run of anything else becomes one `_`.
fn mermaid_word(s: &str) -> String {
    let mut out = String::new();
    let mut replaced = false;
    for c in s.chars() {
        let ok = c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '[' | ']' | '(' | ')');
        if ok {
            out.push(c);
        } else if !replaced {
            out.push('_');
        }
        replaced = !ok;
    }
    // `pk`, `fk` and `uk`, in any case, are key marks where a word ends after them.
    let word = out.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or_default();
    let mark = ["pk", "fk", "uk"].iter().any(|k| word.eq_ignore_ascii_case(k));
    if mark || !out.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        out.insert(0, '_');
    }
    out
}

/// Text in a Graphviz HTML-like label, which must not hold control characters.
fn html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mermaid_words() {
        for (from, to) in [
            ("id", "id"),
            ("timestamp with time zone", "timestamp_with_time_zone"),
            ("numeric(10,2)", "numeric(10_2)"),
            ("app.status[]", "app_status[]"),
            ("2fa", "_2fa"),
            ("naïve", "na_ve"),
            ("PK", "_PK"),
            ("fk-old", "_fk-old"),
            ("pk_id", "pk_id"),
            ("(x)", "_(x)"),
            ("日本", "_"),
        ] {
            assert_eq!(mermaid_word(from), to, "{from}");
        }
    }

    #[test]
    fn mermaid_names_stay_distinct() {
        let names = ["a%b", "a\"b", "a_b"].map(|n| Entity { name: n.into(), columns: vec![] });
        assert_eq!(mermaid_names(&names), ["a_b", "a_b (2)", "a_b (3)"]);
    }

    #[test]
    fn html_text() {
        assert_eq!(html("a<b> & \"c\"\u{1}"), "a&lt;b&gt; &amp; \"c\" ");
    }
}
