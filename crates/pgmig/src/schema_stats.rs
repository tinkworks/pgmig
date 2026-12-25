//! `schema stats`: how many objects a schema has and what its tables and indexes take on disk.

use std::fmt::Write;

use pgmig_inspect::{RelationSizes, relation_sizes};
use pgmig_model::{ConstraintKind, Model, QualName, Table};
use serde::{Deserialize, Serialize};

use crate::{Loaded, Options, Result, ShadowSpec, Source, open_model};

/// What [`schema_stats`] measured, for the objects the options manage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaStats {
    /// One entry for each kind, also when there are none of it, in a fixed order.
    pub objects: Vec<ObjectCount>,
    /// `None` when the source is not a database: SQL and migrations are loaded in a shadow database,
    /// whose empty tables say nothing.
    pub sizes: Option<Sizes>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectCount {
    /// `schema`, `table`, `column`, `constraint`, `index`, ...
    pub kind: String,
    pub count: usize,
}

/// Bytes on disk, by name. A partitioned table holds nothing and is not listed; its partitions are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sizes {
    /// Tables and materialized views.
    pub tables: Vec<TableSize>,
    /// Their indexes, those of constraints included.
    pub indexes: Vec<IndexSize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSize {
    pub table: QualName,
    /// `pg_table_size`: the rows, the TOAST table and the maps, without the indexes.
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSize {
    /// The table the index is on; the index is in its schema.
    pub table: QualName,
    pub index: String,
    /// `pg_relation_size` of the index.
    pub bytes: u64,
}

/// `schema stats`: count the objects `opts` manages in `source`, and when it is a database, measure
/// its managed tables and their indexes. The database is only read.
pub fn schema_stats(source: &Source, shadow: &ShadowSpec, opts: &Options) -> Result<SchemaStats> {
    opts.validate()?;
    let (model, loaded) = open_model(source, shadow)?;
    let model = opts.managed(&model);
    let sizes = match loaded {
        Loaded::Database(mut conn) => Some(managed_sizes(&model, relation_sizes(&mut conn)?)),
        Loaded::Shadow(_) => None,
    };
    Ok(SchemaStats { objects: count(&model), sizes })
}

fn managed_sizes(model: &Model, sizes: RelationSizes) -> Sizes {
    let managed = |t: &QualName| model.tables.contains_key(t) || model.materialized_views.contains_key(t);
    Sizes {
        tables: sizes.tables.into_iter().filter(|(t, _)| managed(t)).map(|(table, bytes)| TableSize { table, bytes }).collect(),
        indexes: sizes
            .indexes
            .into_iter()
            .filter(|((t, _), _)| managed(t))
            .map(|((table, index), bytes)| IndexSize { table, index, bytes })
            .collect(),
    }
}

fn count(m: &Model) -> Vec<ObjectCount> {
    // A partition's columns are its parent's.
    let columns = m.tables.values().filter(|t| t.partition_of.is_none()).map(|t| t.columns.len()).sum();
    let constraints = m.tables.values().map(|t| t.constraints.len()).sum();
    let indexes =
        m.tables.values().map(table_indexes).sum::<usize>() + m.materialized_views.values().map(|v| v.indexes.len()).sum::<usize>();
    [
        ("schema", m.schemas.len()),
        ("extension", m.extensions.len()),
        ("table", m.tables.len()),
        ("column", columns),
        ("constraint", constraints),
        ("index", indexes),
        ("view", m.views.len()),
        ("materialized_view", m.materialized_views.len()),
        ("sequence", m.sequences.len()),
        ("enum", m.enums.len()),
        ("domain", m.domains.len()),
        ("composite", m.composites.len()),
        ("function", m.functions.len()),
        ("procedure", m.procedures.len()),
    ]
    .into_iter()
    .map(|(kind, count)| ObjectCount { kind: kind.to_owned(), count })
    .collect()
}

/// Every index on the table: its own, its keys' and a partition's copies of its parent's.
fn table_indexes(t: &Table) -> usize {
    let keys = t.constraints.iter().chain(&t.inherited.constraints);
    let keys = keys.filter(|c| matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion));
    t.indexes.len() + t.inherited.indexes.len() + keys.count()
}

impl SchemaStats {
    /// The statistics as an OpenMetrics text exposition, ending in `# EOF`.
    pub fn to_openmetrics(&self) -> String {
        let mut out = String::new();
        family(&mut out, "pgmig_schema_objects", None, "Objects of the schema, by kind.");
        for o in &self.objects {
            sample(&mut out, "pgmig_schema_objects", &[("kind", &o.kind)], o.count as u64);
        }
        if let Some(sizes) = &self.sizes {
            let name = "pgmig_table_size_bytes";
            family(&mut out, name, Some("bytes"), "Disk space of a table or materialized view with its TOAST table, without its indexes.");
            for t in &sizes.tables {
                sample(&mut out, name, &[("schema", &t.table.schema), ("table", &t.table.name)], t.bytes);
            }
            let name = "pgmig_index_size_bytes";
            family(&mut out, name, Some("bytes"), "Disk space of an index.");
            for i in &sizes.indexes {
                sample(&mut out, name, &[("schema", &i.table.schema), ("table", &i.table.name), ("index", &i.index)], i.bytes);
            }
        }
        out.push_str("# EOF\n");
        out
    }
}

fn family(out: &mut String, name: &str, unit: Option<&str>, help: &str) {
    let _ = writeln!(out, "# TYPE {name} gauge");
    if let Some(unit) = unit {
        let _ = writeln!(out, "# UNIT {name} {unit}");
    }
    let _ = writeln!(out, "# HELP {name} {help}");
}

fn sample(out: &mut String, name: &str, labels: &[(&str, &str)], value: u64) {
    let labels: Vec<String> = labels.iter().map(|(k, v)| format!("{k}=\"{}\"", escape(v))).collect();
    let _ = writeln!(out, "{name}{{{}}} {value}", labels.join(","));
}

/// A label value: OpenMetrics escapes the backslash, the double quote and the line feed.
fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openmetrics_text() {
        let odd = QualName::new("we\"ird", "a\\b\nc");
        let stats = SchemaStats {
            objects: vec![ObjectCount { kind: "table".into(), count: 2 }, ObjectCount { kind: "view".into(), count: 0 }],
            sizes: Some(Sizes {
                tables: vec![TableSize { table: QualName::new("app", "users"), bytes: 16384 }, TableSize { table: odd.clone(), bytes: 0 }],
                indexes: vec![IndexSize { table: odd, index: "é".into(), bytes: 8192 }],
            }),
        };
        let expected = r##"# TYPE pgmig_schema_objects gauge
# HELP pgmig_schema_objects Objects of the schema, by kind.
pgmig_schema_objects{kind="table"} 2
pgmig_schema_objects{kind="view"} 0
# TYPE pgmig_table_size_bytes gauge
# UNIT pgmig_table_size_bytes bytes
# HELP pgmig_table_size_bytes Disk space of a table or materialized view with its TOAST table, without its indexes.
pgmig_table_size_bytes{schema="app",table="users"} 16384
pgmig_table_size_bytes{schema="we\"ird",table="a\\b\nc"} 0
# TYPE pgmig_index_size_bytes gauge
# UNIT pgmig_index_size_bytes bytes
# HELP pgmig_index_size_bytes Disk space of an index.
pgmig_index_size_bytes{schema="we\"ird",table="a\\b\nc",index="é"} 8192
# EOF
"##;
        assert_eq!(stats.to_openmetrics(), expected);
        assert_eq!(SchemaStats { objects: vec![], sizes: None }.to_openmetrics().lines().count(), 3);
    }
}
