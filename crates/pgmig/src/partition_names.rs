//! The names of partitions' `NOT NULL` constraints: those the diff from a new database leaves out
//! ([`name_partitions`]), and those pgmem does not change in a shadow database ([`run_in_shadow`]).

use std::collections::{BTreeMap, BTreeSet};

use pgmig_conn::{Conn, Result};
use pgmig_diff::Change;
use pgmig_model::{Column, ConstraintKind, Model, QualName, default_not_null_name, quote_ident};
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

/// The table that a constraint is on, and the column of a `NOT NULL`.
type Holder<'a> = (&'a QualName, Option<String>);

/// Completes `changes`, the diff from a new database (one said not to name them, so that the diff does not) to `m`,
/// so that partitions have the names of `m`. Without it a partition has its parent's names, but may have been
/// attached with others ([`pgmig_model::Inherited::not_null`]), and the server's for `NOT NULL`s of its own, as
/// `SET NOT NULL` writes none. Only for a server that names them.
///
/// `CREATE TABLE ... PARTITION OF` writes them all. Later is too late: a key it writes makes the constraints it
/// needs, which cannot be made again while it is there, and those the parent has too cannot be renamed.
pub(crate) fn name_partitions(m: &Model, changes: &mut Vec<Change>) {
    let mut held: BTreeMap<(&str, String), Vec<Holder>> = BTreeMap::new();
    for t in m.tables.values() {
        let constraints = t.constraints.iter().chain(&t.inherited.constraints).map(|c| (c.name.clone(), None));
        let columns = m.table_columns(&t.name).unwrap_or_default().into_iter();
        let not_null = columns.filter_map(|c| Some((m.not_null_constraint(&t.name, &c.name)?, Some(c.name))));
        for (name, column) in constraints.chain(not_null) {
            held.entry((&t.name.schema, name)).or_default().push((&t.name, column));
        }
    }
    let mut written = BTreeSet::new();
    for change in changes.iter_mut() {
        let Change::CreateTable(t) = change else { continue };
        let Some(p) = &t.partition_of else { continue };
        for c in m.table_columns(&t.name).unwrap_or_default() {
            let Some(name) = m.not_null_constraint(&t.name, &c.name) else { continue };
            // The parent's, unless a key of the partition's own would give it another.
            let in_key = t.constraints.iter().any(|k| k.kind == ConstraintKind::PrimaryKey && k.columns.contains(&c.name));
            if !in_key && m.not_null_constraint(&p.parent, &c.name).as_ref() == Some(&name) {
                continue;
            }
            // The server picks another name when a constraint of the schema has its first choice. The partitions of
            // this one, which are made after it, have this constraint too.
            let is_same = |(table, column): &Holder| {
                column.as_ref() == Some(&c.name) && (**table == t.name || m.partition_ancestors(table).iter().any(|a| a.name == t.name))
            };
            let is_given = name == default_not_null_name(&t.name.name, &c.name)
                && held.get(&(t.name.schema.as_str(), name.clone())).is_none_or(|all| all.iter().all(is_same));
            written.insert((t.name.clone(), c.name.clone()));
            t.columns.push(Column { not_null_name: (!is_given).then_some(name), ..c });
        }
    }
    changes.retain(|c| !matches!(c, Change::SetNotNull { table, column, .. } if written.contains(&(table.clone(), column.clone()))));
}

/// Whether the server names `NOT NULL` constraints ([`Model::names_not_null`]).
pub(crate) fn names_not_null(conn: &mut Conn) -> Result<bool> {
    let rows = conn.query("SELECT current_setting('server_version_num')::int >= 180000")?;
    Ok(rows.first().and_then(|r| r.first()).and_then(Option::as_deref) == Some("t"))
}

/// Runs a statement of a file in a shadow database: on pgmem a renamed `NOT NULL` constraint has its new name on
/// the partitions that had its old one, too. Postgres 18 renames those with it and pgmem does not
/// (tinkworks/pgmem#528), so a replay there would go on with names that no migrated database has.
pub(crate) fn run_in_shadow(conn: &mut Conn, s: &Statement) -> Result<()> {
    renaming_partitions(conn, &s.sql, |conn| run_statement(conn, s))
}

/// [`run_in_shadow`] for a statement of a plan.
pub(crate) fn run_sql_in_shadow(conn: &mut Conn, sql: &str) -> Result<()> {
    renaming_partitions(conn, sql, |conn| conn.batch(sql))
}

fn renaming_partitions(conn: &mut Conn, sql: &str, run: impl FnOnce(&mut Conn) -> Result<()>) -> Result<()> {
    let renames = pgmig_sql::tokens(sql).windows(2).any(|t| t[0] == "RENAME" && t[1] == "CONSTRAINT");
    if !renames || !is_pgmem(conn)? {
        return run(conn);
    }
    let before: Vec<Copy> = copies(conn)?.into_iter().filter(|c| c.name == c.parents_name).collect();
    run(conn)?;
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
