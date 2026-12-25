//! Renaming a partitioned table's `NOT NULL` constraint in a shadow database. Postgres 18 renames the
//! partitions' with it and pgmem does not (tinkworks/pgmem#528), so a replay on pgmem would go on with names
//! that no migrated database has, and the next plan would use them.

use pgmig_conn::{Conn, Result};
use pgmig_model::{QualName, quote_ident};
use pgmig_sql::Statement;

use crate::migrate_apply::run_statement;

/// A partition's `NOT NULL` constraint that is its parent's too.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Copy {
    /// The partition's `oid`, which does not change when it is attached again.
    oid: String,
    table: QualName,
    parent: QualName,
    bound: String,
    column: String,
    name: String,
    parents_name: String,
}

/// Runs a statement of a file in a shadow database: on pgmem a renamed `NOT NULL` constraint has its new name on
/// the partitions that had its old one, too.
pub(crate) fn run_in_shadow(conn: &mut Conn, s: &Statement) -> Result<()> {
    let renames = pgmig_sql::tokens(&s.sql).windows(2).any(|t| t[0] == "RENAME" && t[1] == "CONSTRAINT");
    if !renames || !is_pgmem(conn)? {
        return run_statement(conn, s);
    }
    let before: Vec<Copy> = copies(conn)?.into_iter().filter(|c| c.name == c.parents_name).collect();
    run_statement(conn, s)?;
    // One level of partitions at a time: renaming one leaves those under it to rename.
    while let Some(c) = copies(conn)?
        .into_iter()
        .find(|c| c.name != c.parents_name && before.iter().any(|b| (&b.oid, &b.column, &b.name) == (&c.oid, &c.column, &c.name)))
    {
        // It cannot be renamed on a partition.
        let (from, to) = (quote_ident(&c.name), quote_ident(&c.parents_name));
        conn.batch(&format!("ALTER TABLE {} DETACH PARTITION {}", c.parent, c.table))?;
        conn.batch(&format!("ALTER TABLE {} RENAME CONSTRAINT {from} TO {to}", c.table))?;
        conn.batch(&format!("ALTER TABLE {} ATTACH PARTITION {} {}", c.parent, c.table, c.bound))?;
    }
    Ok(())
}

fn is_pgmem(conn: &mut Conn) -> Result<bool> {
    Ok(conn.query("SELECT version()")?.iter().flatten().flatten().any(|v| v.contains("(pgmem)")))
}

fn copies(conn: &mut Conn) -> Result<Vec<Copy>> {
    let rows = conn.query(
        "SELECT c.oid, cn.nspname, c.relname, pn.nspname, p.relname, pg_get_expr(c.relpartbound, c.oid), a.attname, x.conname, px.conname \
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace cn ON cn.oid = c.relnamespace \
         JOIN pg_catalog.pg_inherits h ON h.inhrelid = c.oid \
         JOIN pg_catalog.pg_class p ON p.oid = h.inhparent JOIN pg_catalog.pg_namespace pn ON pn.oid = p.relnamespace \
         JOIN pg_catalog.pg_constraint x ON x.conrelid = c.oid AND x.contype = 'n' \
         JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = x.conkey[1] \
         JOIN pg_catalog.pg_attribute pa ON pa.attrelid = p.oid AND pa.attname = a.attname \
         JOIN pg_catalog.pg_constraint px ON px.conrelid = p.oid AND px.contype = 'n' AND px.conkey[1] = pa.attnum \
         WHERE c.relispartition",
    )?;
    let copy = |row: Vec<Option<String>>| {
        let [oid, schema, table, parent_schema, parent, bound, column, name, parents_name] =
            <[Option<String>; 9]>::try_from(row).ok()?.map(Option::unwrap_or_default);
        let (table, parent) = (QualName::new(schema, table), QualName::new(parent_schema, parent));
        Some(Copy { oid, table, parent, bound, column, name, parents_name })
    };
    Ok(rows.into_iter().filter_map(copy).collect())
}
