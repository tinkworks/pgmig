//! Schema lint: rules that judge the desired state itself, not the statements that change it.
//!
//! The caller runs the desired state's SQL one statement at a time in the shadow database and
//! hands [`SchemaLint::step`] the names of the objects there after each one: they say which statement
//! created an object, which is where its findings are reported and where `-- pgmig:nolint`
//! suppresses them. The [`SchemaRule`]s see only the schema the last statement leaves, so it is
//! inspected once ([`SchemaLint::finish`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pgmig_model::{Constraint, ConstraintKind, Index, Model, Object, QualName, Table, quote_ident};

use crate::{Finding, Level, LintConfig, Report, Result, config, nolint_patterns};

/// What a schema rule sees.
pub struct SchemaContext<'a> {
    /// The whole desired state.
    pub model: &'a Model,
    /// The rule's configured `pattern` option.
    pub pattern: Option<&'a str>,
}

/// A lint rule over a desired state.
pub trait SchemaRule {
    /// `category/name`, e.g. `schema/missing-primary-key`.
    fn name(&self) -> &str;
    /// The level when the config file does not say.
    fn default_level(&self) -> Level {
        Level::Warn
    }
    /// The objects it finds fault with, each with a message.
    fn check(&self, ctx: &SchemaContext<'_>) -> Vec<(Object, String)>;
}

/// The statement an object was created by.
struct Origin {
    file: PathBuf,
    pos: pgmig_sql::Pos,
    nolint: Vec<String>,
}

/// One lint run over a desired state: [`SchemaLint::step`] for each statement, then
/// [`SchemaLint::finish`].
pub struct SchemaLint<'a> {
    config: &'a LintConfig,
    rules: &'a [Box<dyn SchemaRule>],
    origins: Vec<Origin>,
    /// Which of `origins` created each object that exists now.
    created: BTreeMap<Object, usize>,
}

impl<'a> SchemaLint<'a> {
    /// Refuses a configuration that names an unknown rule, before anything is loaded.
    pub fn new(config: &'a LintConfig, rules: &'a [Box<dyn SchemaRule>]) -> Result<SchemaLint<'a>> {
        config.validate(&rules.iter().map(|r| r.name()).collect::<Vec<_>>())?;
        Ok(SchemaLint { config, rules, origins: Vec::new(), created: BTreeMap::new() })
    }

    /// Statement `index` of `file`, the split SQL file at `path`, ran and left `objects`.
    pub fn step(&mut self, path: &Path, file: &pgmig_sql::File, index: usize, objects: Vec<Object>) {
        let Some(statement) = file.statements.get(index) else { return };
        let mut nolint = nolint_patterns(&file.directives);
        nolint.extend(nolint_patterns(&statement.directives));
        self.origins.push(Origin { file: path.to_owned(), pos: statement.pos, nolint });
        let this = self.origins.len() - 1;
        // One that is gone is forgotten: made again, it is the later statement's.
        let mut before = std::mem::take(&mut self.created);
        self.created = objects
            .into_iter()
            .map(|o| {
                let at = before.remove(&o).unwrap_or(this);
                (o, at)
            })
            .collect();
    }

    /// Run the rules over `model`, the schema after the last statement, and report the findings
    /// about objects of `managed`, the part of it to report on, in the order of the statements they
    /// point at. The rules see the rest too: a foreign key's index still counts when a filter
    /// leaves it out.
    pub fn finish(self, model: &Model, managed: &Model) -> Report {
        // No statement created what a new database holds (`public`).
        let new = Model::empty_database().objects();
        let managed: BTreeSet<Object> = managed.objects().into_iter().filter(|o| !new.contains(o)).collect();
        let mut findings: Vec<(usize, Finding)> = Vec::new();
        for rule in self.rules {
            let effective = self.config.effective(rule.name(), rule.default_level());
            if effective.level == Level::Off {
                continue;
            }
            for (object, message) in rule.check(&SchemaContext { model, pattern: effective.pattern }) {
                let Some(&at) = self.created.get(&object) else { continue };
                let origin = &self.origins[at];
                let suppressed = !effective.force && origin.nolint.iter().any(|p| config::rule_matches(p, rule.name()));
                if suppressed || !managed.contains(&object) {
                    continue;
                }
                findings.push((
                    at,
                    Finding {
                        file: origin.file.clone(),
                        line: origin.pos.line,
                        col: origin.pos.col,
                        rule: rule.name().to_owned(),
                        level: effective.level,
                        message,
                    },
                ));
            }
        }
        // Stable: findings on one statement keep the order of the rules.
        findings.sort_by_key(|(at, _)| *at);
        Report::new(findings.into_iter().map(|(_, f)| f).collect())
    }
}

/// `schema/missing-primary-key`: a table without a primary key. A partition's is its parent's to
/// declare, so only the partitioned table is reported.
pub struct MissingPrimaryKey;

impl SchemaRule for MissingPrimaryKey {
    fn name(&self) -> &str {
        "schema/missing-primary-key"
    }

    fn check(&self, ctx: &SchemaContext<'_>) -> Vec<(Object, String)> {
        ctx.model
            .tables
            .iter()
            .filter(|(_, t)| t.partition_of.is_none() && !t.constraints.iter().any(|c| c.kind == ConstraintKind::PrimaryKey))
            .map(|(name, _)| (Object::Table(name.clone()), format!("table {name} has no primary key")))
            .collect()
    }
}

/// `schema/unindexed-foreign-key`: a foreign key whose referencing columns no index of the table
/// starts with, so every delete or key update of a referenced row scans the referencing table.
pub struct UnindexedForeignKey;

impl SchemaRule for UnindexedForeignKey {
    fn name(&self) -> &str {
        "schema/unindexed-foreign-key"
    }

    fn check(&self, ctx: &SchemaContext<'_>) -> Vec<(Object, String)> {
        let mut out = Vec::new();
        for (name, t) in &ctx.model.tables {
            for fk in t.constraints.iter().filter(|c| c.kind == ConstraintKind::ForeignKey && !is_indexed(t, &c.columns)) {
                let object = Object::ForeignKey(name.clone(), fk.name.clone());
                let columns: Vec<String> = fk.columns.iter().map(|c| quote_ident(c)).collect();
                let message = format!("foreign key {object} has no index on {name} that starts with ({})", columns.join(", "));
                out.push((object, message));
            }
        }
        out
    }
}

/// Whether an index of `t`, its own, a constraint's or one it has from its parent, finds rows by
/// `columns`.
fn is_indexed(t: &Table, columns: &[String]) -> bool {
    let by_constraint = |c: &Constraint| {
        matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique)
            && c.columns.get(..columns.len()).is_some_and(|lead| columns.iter().all(|c| lead.contains(c)))
    };
    t.constraints.iter().chain(&t.inherited.constraints).any(by_constraint)
        || t.indexes.iter().chain(&t.inherited.indexes).any(|i| index_finds(&t.name, i, columns))
}

/// Whether `index` finds the rows with given values of `columns`: a btree or hash index whose first
/// keys are those columns, in any order, over every row or every row where one of them is not null
/// (a foreign key never looks for nulls).
///
/// Read from the definition the server prints: [`Index::columns`] does not say which columns are
/// keys, nor where an expression stands among them.
fn index_finds(table: &QualName, index: &Index, columns: &[String]) -> bool {
    let Some((keys, tail)) = index_keys(table, index) else { return false };
    let Some(lead) = keys.get(..columns.len()) else { return false };
    let quoted: Vec<String> = columns.iter().map(|c| quote_ident(c)).collect();
    // A key is the column, then maybe its collation, operator class and order.
    let is_key = |key: &str, column: &str| key.strip_prefix(column).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
    quoted.iter().all(|c| lead.iter().any(|k| is_key(k, c)))
        && tail.split_once(" WHERE ").is_none_or(|(_, predicate)| quoted.iter().any(|c| predicate == format!("({c} IS NOT NULL)")))
}

/// The keys of a btree or hash index as its definition lists them, and what follows the list.
fn index_keys<'a>(table: &QualName, index: &'a Index) -> Option<(Vec<&'a str>, &'a str)> {
    let d = &index.definition;
    let rest = d.strip_prefix("CREATE UNIQUE INDEX ").or_else(|| d.strip_prefix("CREATE INDEX "))?;
    let rest = rest.strip_prefix(quote_ident(&index.name).as_str())?.strip_prefix(" ON ")?;
    let rest = rest.strip_prefix("ONLY ").unwrap_or(rest);
    let rest = rest.strip_prefix(table.to_string().as_str())?.strip_prefix(" USING ")?;
    let list = rest.strip_prefix("btree (").or_else(|| rest.strip_prefix("hash ("))?;
    split_list(list)
}

/// Split `a, f(b, c)) tail` at the commas outside parentheses and quotes, up to the parenthesis
/// that closes the list.
fn split_list(list: &str) -> Option<(Vec<&str>, &str)> {
    let (mut items, mut start, mut depth, mut quote) = (Vec::new(), 0, 0_usize, None);
    for (i, c) in list.char_indices() {
        match (quote, c) {
            // A doubled quote closes and opens again.
            (Some(q), _) => quote = (c != q).then_some(q),
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') if depth == 0 => {
                items.push(list[start..i].trim_start());
                return Some((items, &list[i + 1..]));
            }
            (None, ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                items.push(list[start..i].trim_start());
                start = i + 1;
            }
            (None, _) => {}
        }
    }
    None
}

/// The rules `schema lint` runs when the caller names none of its own: these and the `naming/*`
/// rules, which here judge every object of the schema.
pub fn default_schema_rules() -> Vec<Box<dyn SchemaRule>> {
    let mut rules: Vec<Box<dyn SchemaRule>> = vec![Box::new(MissingPrimaryKey), Box::new(UnindexedForeignKey)];
    rules.extend(crate::rules::naming_rules().map(|r| Box::new(r) as Box<dyn SchemaRule>));
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finds(keys: &str, columns: &[&str]) -> bool {
        let table = QualName { schema: "public".into(), name: "T, x".into() };
        let index = Index {
            name: "a USING b".into(),
            definition: format!("CREATE INDEX \"a USING b\" ON public.\"T, x\" USING {keys}"),
            unique: false,
            columns: Vec::new(),
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        index_finds(&table, &index, &columns.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn an_index_finds_rows_by_its_leading_plain_columns() {
        for (keys, columns, want) in [
            ("btree (a)", &["a"][..], true),
            ("hash (a)", &["a"], true),
            ("btree (a, b)", &["a"], true),
            ("btree (b, a, c)", &["a", "b"], true),
            ("btree (a COLLATE \"C\" text_pattern_ops DESC NULLS LAST, b)", &["a"], true),
            ("btree (\"A, (\"\"x\", b)", &["A, (\"x"], true),
            ("btree (b, a)", &["a"], false),
            ("btree (a)", &["a", "b"], false),
            ("btree (ab)", &["a"], false),
            ("btree (b) INCLUDE (a)", &["a"], false),
            ("btree (lower(a), b)", &["b"], false),
            ("btree (a, COALESCE(b, ',)'::text), c)", &["a", "c"], false),
            ("btree (((a + b)), a)", &["a"], false),
            ("gin (a)", &["a"], false),
            ("btree (a) WHERE (a IS NOT NULL)", &["a"], true),
            ("btree (a, b) INCLUDE (c) WHERE (b IS NOT NULL)", &["a", "b"], true),
            ("btree (a) WHERE (b IS NOT NULL)", &["a"], false),
            ("btree (a) WHERE (a > 0)", &["a"], false),
        ] {
            assert_eq!(finds(keys, columns), want, "{keys} by {columns:?}");
        }
    }
}
