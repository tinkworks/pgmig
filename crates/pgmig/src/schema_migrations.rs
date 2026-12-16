//! The `schema_migrations(version bigint, dirty boolean)` history table some migration runners keep:
//! discovering it in a target, reading its single row, and updating it as pgmig applies files.
//!
//! The table is never managed by pgmig (inspection excludes it; see `pgmig_inspect`). When it
//! exists, a dirty row refuses an apply; a clean version records the migrations up to that numeric
//! version as already applied (baselined) in pgmig's revisions table, and each file pgmig applies
//! afterwards updates the single row to that file's numeric version with `dirty = false`, so both
//! tools see the same history.

use std::path::Path;

use pgmig_conn::Conn;
use pgmig_model::quote_ident;

use crate::{Error, Result};

/// An existing `schema_migrations` table, in the schema it was discovered in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SchemaMigrations {
    schema: String,
}

impl SchemaMigrations {
    /// `schema.schema_migrations`, quoted as needed.
    pub(crate) fn name(&self) -> String {
        format!("{}.schema_migrations", quote_ident(&self.schema))
    }
}

/// Discover the target's `schema_migrations` table and read its row: `None` when there is no such
/// table; `Some((table, None))` when the table is empty or records no version (`-1`, or a negative
/// version); `Some((table, Some(version)))` when it is clean at `version`. A dirty row (even at
/// `-1`) is [`Error::SchemaMigrationsDirty`].
pub(crate) fn read(conn: &mut Conn) -> Result<Option<(SchemaMigrations, Option<i64>)>> {
    let Some(schema) = pgmig_inspect::schema_migrations_schema(conn)? else { return Ok(None) };
    let table = SchemaMigrations { schema };
    let rows = conn.query(&format!("SELECT version, dirty FROM {} LIMIT 1", table.name()))?;
    let Some(row) = rows.into_iter().next() else { return Ok(Some((table, None))) };
    let raw_version = row.first().cloned().flatten();
    let version = raw_version.as_deref().and_then(|v| v.parse::<i64>().ok()).unwrap_or(-1);
    let dirty = row.get(1).and_then(|v| v.as_deref()) == Some("t");
    if dirty {
        return Err(Error::SchemaMigrationsDirty { version });
    }
    let history = (version >= 0).then_some(version);
    Ok(Some((table, history)))
}

/// Replace the table's single row with `(version, false)`: a delete of every row and an insert,
/// in one transaction when `in_tx` is false (the caller's transaction when true), so a reader
/// never sees an empty or two-row table. Mirrors the single-row convention of the layout.
pub(crate) fn set_version(
    conn: &mut Conn,
    table: &SchemaMigrations,
    version: i64,
    in_tx: bool,
) -> std::result::Result<(), pgmig_conn::Error> {
    let name = table.name();
    let body = format!("TRUNCATE {name};\nINSERT INTO {name} (version, dirty) VALUES ({version}, false)");
    let sql = if in_tx { body } else { format!("BEGIN;\n{body};\nCOMMIT") };
    if let Err(e) = conn.batch(&sql) {
        if !in_tx {
            let _ = conn.batch("ROLLBACK");
        }
        return Err(e);
    }
    Ok(())
}

/// The numeric version of a migration file's version digits (`000001` is 1). Fails when the digits
/// do not fit the `bigint` of `schema_migrations`.
pub(crate) fn numeric_version(version: &str, path: &Path) -> Result<i64> {
    let digits = version.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    digits.parse::<i64>().map_err(|_| Error::SchemaMigrationsVersion { path: path.to_owned(), version: version.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_numbers() {
        assert_eq!(numeric_version("000001", Path::new("m/000001_a.up.sql")).expect("1"), 1);
        assert_eq!(numeric_version("0", Path::new("m/0_a.sql")).expect("0"), 0);
        assert_eq!(numeric_version("20261126103000", Path::new("m/x.sql")).expect("ts"), 20_261_126_103_000);
        assert!(matches!(numeric_version("999999999999999999999999", Path::new("m/x.sql")), Err(Error::SchemaMigrationsVersion { .. })));
    }
}
