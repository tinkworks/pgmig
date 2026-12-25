//! What a database's tables and indexes take on disk.

use std::collections::BTreeMap;

use pgmig_conn::Conn;
use pgmig_model::QualName;

use crate::{Error, Result, Row, USER_SCHEMA, run, text};

/// The bytes on disk of the tables, materialized views and indexes in user schemas. Partitioned
/// tables and indexes are not here: they hold nothing, their partitions do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelationSizes {
    /// `pg_table_size` of each table and materialized view: its rows, TOAST table and maps, without
    /// its indexes.
    pub tables: BTreeMap<QualName, u64>,
    /// `pg_relation_size` of each index, those of constraints included, by the table it is on and
    /// its name.
    pub indexes: BTreeMap<(QualName, String), u64>,
}

/// The sizes of the relations in the database `conn` is connected to. It only reads, and waits for a
/// relation that is locked `ACCESS EXCLUSIVE`; one dropped meanwhile is left out.
pub fn relation_sizes(conn: &mut Conn) -> Result<RelationSizes> {
    let mut out = RelationSizes::default();
    let tables = format!(
        "SELECT n.nspname, c.relname, pg_catalog.pg_table_size(c.oid) \
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'm') AND {USER_SCHEMA}"
    );
    let what = "table sizes";
    for row in run(conn, what, &tables)? {
        if let Some(bytes) = size(&row, 2, what)? {
            out.tables.insert(QualName::new(text(&row, 0, what)?, text(&row, 1, what)?), bytes);
        }
    }
    let indexes = format!(
        "SELECT n.nspname, c.relname, ic.relname, pg_catalog.pg_relation_size(ic.oid) \
         FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
         JOIN pg_catalog.pg_class c ON c.oid = i.indrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE ic.relkind = 'i' AND c.relkind IN ('r', 'm') AND {USER_SCHEMA}"
    );
    let what = "index sizes";
    for row in run(conn, what, &indexes)? {
        if let Some(bytes) = size(&row, 3, what)? {
            out.indexes.insert((QualName::new(text(&row, 0, what)?, text(&row, 1, what)?), text(&row, 2, what)?), bytes);
        }
    }
    Ok(out)
}

/// The size in `column`; `None` for NULL, which the size functions return for a relation that is gone.
fn size(row: &Row, column: usize, what: &'static str) -> Result<Option<u64>> {
    let Some(value) = row.get(column).cloned().flatten() else { return Ok(None) };
    value.parse().map(Some).map_err(|_| Error::Number { what, column, value })
}
