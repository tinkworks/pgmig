//! The names of partitions' `NOT NULL` constraints: those a plan from a new database cannot give
//! ([`name_partitions`]), and those pgmem does not change in a shadow database ([`run_in_shadow`]).

use std::collections::BTreeMap;

use pgmig_conn::{Conn, Result};
use pgmig_diff::temporary_not_null_name;
use pgmig_model::{Model, QualName, default_not_null_name, quote_ident};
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

/// The statements that end the plan from a new database (one said not to name them, so that the plan does not) to
/// `m`, and give partitions the names of `m`. Until then a partition has its parent's names, but may have been
/// attached with others ([`pgmig_model::Inherited::not_null`]), and the server's for `NOT NULL`s of its own, as
/// `SET NOT NULL` writes none. Parents first: renaming theirs renames their partitions'. Only for a server that
/// names them.
pub(crate) fn name_partitions(m: &Model) -> Vec<String> {
    let mut held: BTreeMap<(&str, String), usize> = BTreeMap::new();
    for t in m.tables.values() {
        let not_null = m.table_columns(&t.name).unwrap_or_default().into_iter().filter_map(|c| m.not_null_constraint(&t.name, &c.name));
        let names = t.constraints.iter().chain(&t.inherited.constraints).map(|c| c.name.clone()).chain(not_null);
        names.for_each(|name| *held.entry((&t.name.schema, name)).or_default() += 1);
    }
    let mut tables: Vec<(&pgmig_model::Table, &pgmig_model::PartitionOf)> =
        m.tables.values().filter_map(|t| Some((t, t.partition_of.as_ref()?))).collect();
    tables.sort_by_key(|(t, _)| m.partition_ancestors(&t.name).len());
    let mut out = Vec::new();
    for (t, p) in tables {
        // The renames, and the constraints of the partition's own that are made again under their name.
        let (mut renames, mut again) = (Vec::new(), Vec::new());
        for c in m.table_columns(&t.name).unwrap_or_default() {
            let Some(name) = m.not_null_constraint(&t.name, &c.name) else { continue };
            if let Some(parents) = m.not_null_constraint(&p.parent, &c.name) {
                renames.extend((parents != name).then_some((c.name, parents, name)));
                continue;
            }
            let given = default_not_null_name(&t.name.name, &c.name);
            // The server picks a name that cannot be told when another constraint of the schema has its first choice.
            let others = held.get(&(t.name.schema.as_str(), given.clone())).copied().unwrap_or_default() - usize::from(given == name);
            if others > 0 {
                again.push((c.name, name));
            } else if given != name {
                renames.push((c.name, given, name));
            }
        }
        let alter = |what: String| format!("ALTER TABLE {} {what}", t.name);
        let rename = |from: &str, to: &str| alter(format!("RENAME CONSTRAINT {} TO {}", quote_ident(from), quote_ident(to)));
        // Postgres renames none that is the parent's too on a partition.
        let detach = !t.inherited.not_null.is_empty();
        if detach {
            out.push(format!("ALTER TABLE {} DETACH PARTITION {}", p.parent, t.name));
        }
        out.extend(again.iter().map(|(column, _)| alter(format!("ALTER COLUMN {} DROP NOT NULL", quote_ident(column)))));
        // By way of temporary names when one has the name of another.
        if renames.iter().any(|(_, _, to)| renames.iter().any(|(_, from, _)| from == to)) {
            out.extend(renames.iter().map(|(column, from, _)| rename(from, &temporary_not_null_name(column))));
            out.extend(renames.iter().map(|(column, _, to)| rename(&temporary_not_null_name(column), to)));
        } else {
            out.extend(renames.iter().map(|(_, from, to)| rename(from, to)));
        }
        out.extend(
            again.iter().map(|(column, name)| alter(format!("ADD CONSTRAINT {} NOT NULL {}", quote_ident(name), quote_ident(column)))),
        );
        if detach {
            out.push(format!("ALTER TABLE {} ATTACH PARTITION {} {}", p.parent, t.name, p.bound));
        }
    }
    out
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
