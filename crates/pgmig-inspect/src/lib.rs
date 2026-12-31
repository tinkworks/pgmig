//! Reads a database's catalog into a [`Model`].
//!
//! The same queries run against pgmem and real Postgres, and only `pg_catalog` is used:
//! `information_schema` hides objects the current user doesn't own.

use pgmig_conn::{Conn, Row};
use std::collections::{BTreeMap, BTreeSet};

use pgmig_model::{
    ArgMode, Attribute, CheckOption, Column, ColumnCompression, ColumnStorage, Composite, Constraint, ConstraintKind, Dependency, Domain,
    DomainConstraint, Enum, Extension, Generated, GeneratedColumn, GeneratedKind, Identity, Index, MaterializedView, Model, Object,
    OwnedBy, ParallelSafety, PartitionOf, QualName, References, ReplicaIdentity, Routine, RoutineArg, Schema, Sequence, SequenceOptions,
    StorageMode, Table, UserCast, View, ViewColumn, ViewOptions, Volatility, default_not_null_name, inherited_constraint, inherited_index,
    partition_column_differs, quote_ident, quote_literal,
};

mod identity;
pub use identity::{ColumnIdentity, ColumnLayout, Identities, Oid, identities};
mod sizes;
pub use sizes::{RelationSizes, relation_sizes};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("inspecting {what}: {source}")]
    Query { what: &'static str, source: pgmig_conn::Error },
    #[error("inspecting {what}: unexpected NULL in column {column}")]
    Null { what: &'static str, column: usize },
    #[error("inspecting {what}: column {column} is not a number: {value}")]
    Number { what: &'static str, column: usize, value: String },
}

pub type Result<T> = std::result::Result<T, Error>;

const USER_SCHEMA: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') AND left(n.nspname, 3) <> 'pg_'";
/// The name of the legacy migration history table that is never a managed object.
pub const SCHEMA_MIGRATIONS_TABLE: &str = "schema_migrations";

/// SQL predicate, for a `pg_class` relation alias `rel` joined with `pg_namespace` alias `ns`:
/// the relation is a `schema_migrations(version bigint, dirty boolean)` history table in a user
/// schema. Such a table belongs to the migration runner that keeps it, not to the schema's
/// desired state, so inspection leaves it out of the model and adoption does not count it as a
/// user object. Other tables named `schema_migrations` with another shape stay ordinary tables.
pub fn is_schema_migrations_table(rel: &str, ns: &str) -> String {
    let column = |name: &str, typ: &str| {
        format!(
            "EXISTS (SELECT 1 FROM pg_attribute sa JOIN pg_type st ON st.oid = sa.atttypid \
             JOIN pg_namespace sn ON sn.oid = st.typnamespace \
             WHERE sa.attrelid = {rel}.oid AND sa.attname = '{name}' AND NOT sa.attisdropped \
               AND sn.nspname = 'pg_catalog' AND st.typname = '{typ}')"
        )
    };
    format!(
        "({rel}.relname = 'schema_migrations' AND {ns}.nspname NOT IN ('pg_catalog', 'information_schema') \
         AND left({ns}.nspname, 3) <> 'pg_' AND {} AND {})",
        column("version", "int8"),
        column("dirty", "bool")
    )
}

/// The schemas of every `schema_migrations(version bigint, dirty boolean)` table in user schemas,
/// in name order.
pub fn schema_migrations_schemas(conn: &mut Conn) -> Result<Vec<String>> {
    let sql = format!(
        "SELECT DISTINCT n.nspname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND {USER_SCHEMA} AND {} ORDER BY 1",
        is_schema_migrations_table("c", "n")
    );
    run(conn, "schema_migrations tables", &sql)?.iter().map(|row| text(row, 0, "schema_migrations tables")).collect::<Result<Vec<_>>>()
}

/// The schema holding the visible `schema_migrations` table, or the only one if none is on the
/// session's `search_path`; `None` when there is no such table.
pub fn schema_migrations_schema(conn: &mut Conn) -> Result<Option<String>> {
    let sql = format!(
        "SELECT n.nspname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND {USER_SCHEMA} AND {} \
         ORDER BY pg_table_is_visible(c.oid) DESC, n.nspname",
        is_schema_migrations_table("c", "n")
    );
    run(conn, "schema_migrations table", &sql)?.first().map(|row| text(row, 0, "schema_migrations table")).transpose()
}

/// `NOT EXISTS` a `pg_depend` row with `deptype = 'e'` for the object `oid` of catalog `class`:
/// objects an extension owns (its tables, types, functions, ...) are not the schema's, so no
/// object query admits them (over `pg_class` relations, `pg_type` types, `pg_proc` routines, and
/// constraints, in case an extension adds one to a table of the schema).
fn not_owned_by_extension(class: &str, oid: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM pg_depend depe WHERE depe.deptype = 'e' AND depe.classid = '{class}'::regclass AND depe.objid = {oid})"
    )
}

/// The `search_path` of an inspection (see [`inspect`]).
const INSPECTION_PATH: &str = "pg_catalog";

/// The model of the database `conn` is connected to.
///
/// Server functions (`format_type`, `pg_get_expr`, `pg_get_constraintdef`, `regclass` output) leave
/// out the schema of an object on the session's `search_path`, so the same schema would print
/// differently under different settings, and printed text such as `REFERENCES b(id)` could bind to
/// another `b` when executed elsewhere. Inspection therefore sets the session's `search_path` to
/// `pg_catalog` alone, so every name in a user schema prints qualified, and restores it afterwards,
/// also when a query fails. It opens no transaction, so a transaction the session is in (one a
/// desired-state file left open, say) keeps its work.
pub fn inspect(conn: &mut Conn) -> Result<Model> {
    let mut guard = SearchPath::set(conn, INSPECTION_PATH)?;
    let session_path = guard.saved.clone().unwrap_or_default();
    let model = inspect_catalog(guard.conn, &session_path, guard.names_not_null);
    let restored = guard.restore();
    let model = model?;
    restored?;
    Ok(model)
}

/// The names of what [`Model::objects`] lists, without reading the rest of the model: one query,
/// for asking after every statement of a schema which objects it created. It also names what
/// inspection leaves out or calls the parent's: an index a constraint owns, an extension's tables,
/// and everything a partition has from its parent.
pub fn object_names(conn: &mut Conn) -> Result<Vec<Object>> {
    let what = "object names";
    let table = "JOIN pg_catalog.pg_class t ON t.relnamespace = n.oid AND t.relkind IN ('r', 'p')";
    let sql = format!(
        "SELECT 'schema', n.nspname, NULL, NULL FROM pg_catalog.pg_namespace n WHERE {USER_SCHEMA} \
         UNION ALL SELECT 'table', n.nspname, t.relname, NULL FROM pg_catalog.pg_namespace n {table} WHERE {USER_SCHEMA} \
         UNION ALL SELECT 'column', n.nspname, t.relname, a.attname FROM pg_catalog.pg_namespace n {table} \
             JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped WHERE {USER_SCHEMA} \
         UNION ALL SELECT 'index', n.nspname, t.relname, i.relname FROM pg_catalog.pg_namespace n {table} \
             JOIN pg_catalog.pg_index x ON x.indrelid = t.oid JOIN pg_catalog.pg_class i ON i.oid = x.indexrelid WHERE {USER_SCHEMA} \
         UNION ALL SELECT co.contype::text, n.nspname, t.relname, co.conname FROM pg_catalog.pg_namespace n {table} \
             JOIN pg_catalog.pg_constraint co ON co.conrelid = t.oid WHERE {USER_SCHEMA} \
         UNION ALL SELECT co.contype::text, n.nspname, d.typname, co.conname FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_type d ON d.typnamespace = n.oid AND d.typtype = 'd' \
             JOIN pg_catalog.pg_constraint co ON co.contypid = d.oid WHERE {USER_SCHEMA}"
    );
    let mut out = Vec::new();
    for row in run(conn, what, &sql)? {
        let (kind, schema) = (text(&row, 0, what)?, text(&row, 1, what)?);
        if kind == "schema" {
            out.push(Object::Schema(schema));
            continue;
        }
        let of = QualName { schema, name: text(&row, 2, what)? };
        out.push(match kind.as_str() {
            "table" => Object::Table(of),
            "column" => Object::Column(of, text(&row, 3, what)?),
            "index" => Object::Index(of, text(&row, 3, what)?),
            "f" => Object::ForeignKey(of, text(&row, 3, what)?),
            "c" => Object::Check(of, text(&row, 3, what)?),
            "p" | "u" | "x" => Object::Key(of, text(&row, 3, what)?),
            // `NOT NULL` constraints and constraint triggers are not constraints of the model.
            _ => continue,
        });
    }
    Ok(out)
}

/// The session's `search_path`, replaced for inspection; dropping it puts the saved value back.
struct SearchPath<'a> {
    conn: &'a mut Conn,
    saved: Option<String>,
    /// The server names `NOT NULL` constraints ([`Model::names_not_null`]).
    names_not_null: bool,
}

impl<'a> SearchPath<'a> {
    fn set(conn: &'a mut Conn, value: &str) -> Result<SearchPath<'a>> {
        let sql = "SELECT current_setting('search_path'), current_setting('server_version_num')::int >= 180000";
        let rows = run(conn, "search path", sql)?;
        let saved = rows.first().map(|row| text(row, 0, "search path")).transpose()?.unwrap_or_default();
        let names_not_null = rows.first().map(|row| text(row, 1, "search path")).transpose()?.as_deref() == Some("t");
        set_search_path(conn, value)?;
        Ok(SearchPath { conn, saved: Some(saved), names_not_null })
    }

    fn restore(&mut self) -> Result<()> {
        match self.saved.take() {
            Some(saved) => set_search_path(self.conn, &saved),
            None => Ok(()),
        }
    }
}

impl Drop for SearchPath<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// What to read the columns of views from: `pg_attribute`, or on pgmem its rows for them as a
/// `VALUES` list.
///
/// pgmem works out a view's column types each time they are read, resolving the names in the
/// view's query on the reading session's `search_path` instead of the view's own, and prints `text`
/// for a query it cannot resolve. Under inspection's `search_path` that is every view over a user
/// table, so there the types are read with the session's own path and the user schemas on it, and
/// only printed under inspection's (#241; pgmem 0.2.3 still does this). A view that reads a relation or
/// calls a function whose name several schemas have is read on a path of its own ([`view_path`]).
fn view_attributes(conn: &mut Conn, model: &Model, session_path: &str) -> Result<String> {
    let what = "view column types";
    let all = || Ok("pg_attribute".to_owned());
    if model.views.is_empty() {
        return all();
    }
    let version = run(conn, what, "SELECT version()")?;
    if !version.iter().flatten().flatten().any(|v| v.contains("(pgmem)")) {
        return all();
    }
    let session = Some(session_path.to_owned()).filter(|p| !p.trim().is_empty());
    let path: Vec<String> = session.into_iter().chain(model.schemas.keys().map(|s| quote_ident(s))).collect();
    let own = view_paths(conn, model)?;
    let mut paths: BTreeSet<&String> = own.values().collect();
    let path = path.join(", ");
    paths.insert(&path);
    let mut rows = Vec::new();
    for p in paths {
        set_search_path(conn, p)?;
        let read = run(
            conn,
            what,
            "SELECT a.attrelid, a.attname, a.atttypid, a.atttypmod, a.attnum, n.nspname, c.relname FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('v', 'm') AND a.attnum > 0 AND NOT a.attisdropped",
        )?;
        for row in read {
            let view = QualName::new(text(&row, 5, what)?, text(&row, 6, what)?);
            if own.get(&view).unwrap_or(&path) == p {
                rows.push(row);
            }
        }
    }
    set_search_path(conn, INSPECTION_PATH)?;
    if rows.is_empty() {
        return all();
    }
    let mut values = Vec::with_capacity(rows.len());
    for row in &rows {
        let n = |i| number(row, i, what);
        values.push(format!("({}::oid, {}, {}::oid, {}, {}, false)", n(0)?, quote_literal(&text(row, 1, what)?), n(2)?, n(3)?, n(4)?));
    }
    Ok(format!("(SELECT * FROM (VALUES {}) v (attrelid, attname, atttypid, atttypmod, attnum, attisdropped))", values.join(", ")))
}

/// A relation (`r`) or a function (`f`), by its name in its schema.
type Named = (String, QualName);

/// The `search_path` pgmem has to read a view's column types on ([`view_attributes`]), for each view that uses,
/// itself or through other views, a name that several user schemas have.
fn view_paths(conn: &mut Conn, model: &Model) -> Result<BTreeMap<QualName, String>> {
    let what = "view column types";
    let mut schemas: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let named = "SELECT 'r', n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') \
                 UNION SELECT 'f', n.nspname, p.proname FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace";
    for row in run(conn, what, named)? {
        let schema = text(&row, 1, what)?;
        if model.schemas.contains_key(&schema) {
            schemas.entry((text(&row, 0, what)?, text(&row, 2, what)?)).or_default().insert(schema);
        }
    }
    schemas.retain(|_, s| s.len() > 1);
    if schemas.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut uses: BTreeMap<QualName, BTreeSet<Named>> = BTreeMap::new();
    let used = "SELECT n.nspname, c.relname, u.kind, un.nspname, u.name \
                FROM pg_rewrite r \
                JOIN pg_class c ON c.oid = r.ev_class \
                JOIN pg_namespace n ON n.oid = c.relnamespace \
                JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
                JOIN (SELECT 'r' AS kind, 'pg_class'::regclass AS class, oid AS id, relnamespace AS schema, relname AS name FROM pg_class \
                      UNION ALL SELECT 'f', 'pg_proc'::regclass, oid, pronamespace, proname FROM pg_proc) u \
                  ON u.class = d.refclassid AND u.id = d.refobjid \
                JOIN pg_namespace un ON un.oid = u.schema \
                WHERE c.relkind IN ('v', 'm') AND u.id <> c.oid";
    for row in run(conn, what, used)? {
        let view = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let name = QualName::new(text(&row, 3, what)?, text(&row, 4, what)?);
        uses.entry(view).or_default().insert((text(&row, 2, what)?, name));
    }
    let all: Vec<&str> = model.schemas.keys().map(String::as_str).collect();
    Ok(uses.keys().filter_map(|view| Some((view.clone(), view_path(view, &uses, &schemas, &all)?))).collect())
}

/// The path for `view`, or `None` when no name it uses is in several schemas. For each such name, the schema of
/// the one it uses comes before the others that have the name, so the name is resolved as when the view was
/// made. When that has no order (`app.t` beside `public.u`, and both schemas have both) at least one of the names
/// was written with its schema, and the view's own schema goes first, as the likely one of the others.
fn view_path(
    view: &QualName,
    uses: &BTreeMap<QualName, BTreeSet<Named>>,
    schemas: &BTreeMap<(String, String), BTreeSet<String>>,
    all: &[&str],
) -> Option<String> {
    let mut before: BTreeSet<(&str, &str)> = BTreeSet::new();
    let (mut seen, mut open) = (BTreeSet::from([view]), vec![view]);
    while let Some(v) = open.pop() {
        for (kind, used) in uses.get(v).into_iter().flatten() {
            if let Some(having) = schemas.get(&(kind.clone(), used.name.clone())).filter(|having| having.contains(&used.schema)) {
                before.extend(having.iter().filter(|s| **s != used.schema).map(|s| (used.schema.as_str(), s.as_str())));
            }
            if kind == "r" && seen.insert(used) {
                open.push(used);
            }
        }
    }
    if before.is_empty() {
        return None;
    }
    let mut left: Vec<&str> = all.to_vec();
    left.sort_by_key(|s| *s != view.schema);
    let mut path = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let free = left.iter().position(|s| !before.iter().any(|(first, then)| then == s && left.contains(first)));
        path.push(quote_ident(left.remove(free.unwrap_or(0))));
    }
    Some(path.join(", "))
}

fn set_search_path(conn: &mut Conn, value: &str) -> Result<()> {
    let sql = format!("SELECT set_config('search_path', {}, false)", quote_literal(value));
    run(conn, "search path", &sql).map(drop)
}

/// `session_path` is the session's own `search_path`, not the one set for inspection.
///
/// A query that only adds to objects already read is not run when there are none: most databases have no
/// domains, composite types, views or routines, and planning a catalog join that finds nothing costs as much as
/// one that finds something.
fn inspect_catalog(conn: &mut Conn, session_path: &str, names_not_null: bool) -> Result<Model> {
    let mut model = Model { names_not_null, ..Model::default() };

    // `plpgsql` is installed in every database (Postgres and pgmem alike) and is not managed:
    // admitting it would plan its creation from an empty model onto a database that has it.
    let extensions = "SELECT e.extname, e.extversion, n.nspname FROM pg_extension e \
                      JOIN pg_namespace n ON n.oid = e.extnamespace \
                      WHERE e.extname <> 'plpgsql' ORDER BY 1";
    for row in run(conn, "extensions", extensions)? {
        let name = text(&row, 0, "extensions")?;
        let ext = Extension { name: name.clone(), version: text(&row, 1, "extensions")?, schema: text(&row, 2, "extensions")? };
        model.extensions.insert(name, ext);
    }

    // Oids below 16384 are the server's own objects.
    let casts = "SELECT format_type(castsource, NULL), format_type(casttarget, NULL) FROM pg_cast WHERE oid >= 16384";
    for row in run(conn, "casts", casts)? {
        model.casts.insert(UserCast { source: text(&row, 0, "casts")?, target: text(&row, 1, "casts")? });
    }

    // Note: an extension-owned schema is excluded here, but user objects created in such a
    // schema still enter the model (the object queries key on the namespace name, and only
    // the objects' own extension dependencies exclude them). Extensions do not create
    // schemas in practice; if one does, its schema simply is not managed while its
    // non-owned objects are.
    let owned_namespace = not_owned_by_extension("pg_namespace", "n.oid");
    let schemas = format!(
        "SELECT n.nspname, obj_description(n.oid, 'pg_namespace') FROM pg_namespace n WHERE {USER_SCHEMA} AND {owned_namespace} ORDER BY 1"
    );
    for row in run(conn, "schemas", &schemas)? {
        let name = text(&row, 0, "schemas")?;
        model.schemas.insert(name.clone(), Schema { name, comment: row.get(1).cloned().flatten() });
    }

    // A partition's parent is its one `pg_inherits` row; `pg_get_partkeydef` is NULL for a table
    // that is not partitioned.
    let tables = format!(
        "SELECT n.nspname, c.relname, obj_description(c.oid, 'pg_class'), pg_get_partkeydef(c.oid), pn.nspname, pc.relname, \
                pg_get_expr(c.relpartbound, c.oid), c.relpersistence, c.reloptions, c.relreplident, ric.relname \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_inherits h ON c.relispartition AND h.inhrelid = c.oid \
         LEFT JOIN pg_class pc ON pc.oid = h.inhparent \
         LEFT JOIN pg_namespace pn ON pn.oid = pc.relnamespace \
         LEFT JOIN pg_index ri ON ri.indrelid = c.oid AND ri.indisreplident \
         LEFT JOIN pg_class ric ON ric.oid = ri.indexrelid \
         WHERE c.relkind IN ('r', 'p') AND {USER_SCHEMA} AND {owned_class} AND NOT {sm} ORDER BY 1, 2",
        owned_class = not_owned_by_extension("pg_class", "c.oid"),
        sm = is_schema_migrations_table("c", "n")
    );
    for row in run(conn, "tables", &tables)? {
        let what = "tables";
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let partition_of = match (qual_name(&row, 4, 5), row.get(6).cloned().flatten()) {
            (Some(parent), Some(bound)) => Some(PartitionOf { parent, bound }),
            _ => None,
        };
        let (unlogged, reloptions, replica_identity) = table_attributes(&row);
        model.tables.insert(
            name.clone(),
            Table {
                name,
                columns: Vec::new(),
                comment: row.get(2).cloned().flatten(),
                constraints: Vec::new(),
                indexes: Vec::new(),
                partition_key: row.get(3).cloned().flatten(),
                partition_of,
                inherited: Default::default(),
                kept_not_null: BTreeSet::new(),
                children: BTreeSet::new(),
                unlogged,
                reloptions,
                replica_identity,
            },
        );
    }

    let enums = format!(
        "SELECT n.nspname, t.typname, obj_description(t.oid, 'pg_type'), e.enumlabel \
         FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
         LEFT JOIN pg_enum e ON e.enumtypid = t.oid \
         WHERE t.typtype = 'e' AND {USER_SCHEMA} AND {owned_type} ORDER BY 1, 2, e.enumsortorder",
        owned_type = not_owned_by_extension("pg_type", "t.oid")
    );
    for row in run(conn, "enums", &enums)? {
        let name = QualName::new(text(&row, 0, "enums")?, text(&row, 1, "enums")?);
        let e =
            model.enums.entry(name.clone()).or_insert_with(|| Enum { name, labels: Vec::new(), comment: row.get(2).cloned().flatten() });
        // NULL for an enum with no values.
        if let Some(label) = row.get(3).cloned().flatten() {
            e.labels.push(label);
        }
    }

    inspect_domains(conn, &mut model)?;
    inspect_composites(conn, &mut model)?;

    // Sequences with what owns them: `a` is `OWNED BY` (standalone), `i` an identity column's.
    let sequences = format!(
        "SELECT n.nspname, c.relname, format_type(s.seqtypid, NULL), s.seqstart, s.seqincrement, s.seqmin, s.seqmax, \
                s.seqcache, s.seqcycle, obj_description(c.oid, 'pg_class'), dep.deptype, dn.nspname, dt.relname, da.attname \
         FROM pg_sequence s \
         JOIN pg_class c ON c.oid = s.seqrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_depend dep ON dep.classid = 'pg_class'::regclass AND dep.objid = c.oid \
              AND dep.refclassid = 'pg_class'::regclass AND dep.deptype IN ('a', 'i') \
         LEFT JOIN pg_class dt ON dt.oid = dep.refobjid \
         LEFT JOIN pg_namespace dn ON dn.oid = dt.relnamespace \
         LEFT JOIN pg_attribute da ON da.attrelid = dep.refobjid AND da.attnum = dep.refobjsubid \
         WHERE {USER_SCHEMA} AND {owned_class} ORDER BY 1, 2",
        owned_class = not_owned_by_extension("pg_class", "c.oid")
    );
    let mut identities: BTreeMap<(QualName, String), (SequenceOptions, QualName)> = BTreeMap::new();
    for row in run(conn, "sequences", &sequences)? {
        let what = "sequences";
        let options = SequenceOptions {
            start: number(&row, 3, what)?,
            increment: number(&row, 4, what)?,
            min: number(&row, 5, what)?,
            max: number(&row, 6, what)?,
            cache: number(&row, 7, what)?,
            cycle: text(&row, 8, what)? == "t",
        };
        let owner = match (row.get(11).cloned().flatten(), row.get(12).cloned().flatten(), row.get(13).cloned().flatten()) {
            (Some(schema), Some(table), Some(column)) => Some(OwnedBy { table: QualName::new(schema, table), column }),
            _ => None,
        };
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let deptype = row.get(10).cloned().flatten();
        if deptype.as_deref() == Some("i") {
            if let Some(o) = owner {
                identities.insert((o.table, o.column), (options, name));
            }
            continue;
        }
        let sequence = Sequence {
            name: name.clone(),
            data_type: text(&row, 2, what)?,
            options,
            owned_by: owner,
            comment: row.get(9).cloned().flatten(),
        };
        model.sequences.insert(name, sequence);
    }

    let columns = format!(
        "SELECT n.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull, \
                pg_get_expr(d.adbin, d.adrelid), tn.nspname, COALESCE(e.typname, t.typname), \
                col_description(a.attrelid, a.attnum), a.attidentity, a.attnum, a.attinhcount > 0, \
                cn.nspname, cl.collname, a.attgenerated, a.attstorage, t.typstorage, a.attcompression \
         FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         LEFT JOIN pg_type t ON t.oid = a.atttypid \
         LEFT JOIN pg_type e ON e.typarray = a.atttypid \
         LEFT JOIN pg_namespace tn ON tn.oid = COALESCE(e.typnamespace, t.typnamespace) \
         LEFT JOIN pg_collation cl ON cl.oid = a.attcollation AND a.attcollation <> t.typcollation \
         LEFT JOIN pg_namespace cn ON cn.oid = cl.collnamespace \
         WHERE c.relkind IN ('r', 'p') AND a.attnum > 0 AND NOT a.attisdropped AND {USER_SCHEMA} AND {owned_class} \
         ORDER BY 1, 2, a.attnum",
        owned_class = not_owned_by_extension("pg_class", "c.oid")
    );
    let columns = run(conn, "columns", &columns)?;
    let literals = columns.iter().filter_map(column_default).flat_map(|d| nextval_arguments(&d)).collect();
    let default_relations = resolve_relations(conn, &literals)?;
    let mut attnames: BTreeMap<(QualName, String), String> = BTreeMap::new();
    // Tables with a column the catalog marks as inherited (see [`keep_partitions_own`]).
    let mut marked: BTreeSet<QualName> = BTreeSet::new();
    for row in columns {
        let table = QualName::new(text(&row, 0, "columns")?, text(&row, 1, "columns")?);
        let name = text(&row, 2, "columns")?;
        attnames.insert((table.clone(), text(&row, 10, "columns")?), name.clone());
        if text(&row, 11, "columns")? == "t" {
            marked.insert(table.clone());
        }
        let expression = row.get(5).cloned().flatten();
        let generated_column = generated_column_info(&row, &expression);
        let default = column_default(&row);
        // A `nextval` default may name an extension-owned sequence: it resolves here by name
        // (so the planner orders the default after its creation) even though the sequence
        // itself is excluded from the model above.
        let mut default_sequences = Vec::new();
        for literal in default.as_deref().map(nextval_arguments).unwrap_or_default() {
            if let Some(seq) = default_relations.get(&literal)
                && !default_sequences.contains(seq)
            {
                default_sequences.push(seq.clone());
            }
        }
        let generated = match row.get(9).cloned().flatten().as_deref() {
            Some("a") => Some(Generated::Always),
            Some("d") => Some(Generated::ByDefault),
            _ => None,
        };
        let identity = generated.and_then(|generated| {
            let (options, sequence) = identities.get(&(table.clone(), name.clone())).cloned()?;
            Some(Identity { generated, options, sequence: Some(sequence) })
        });
        let storage = column_storage(&row);
        let compression = column_compression(&row);
        let column = Column {
            name,
            type_name: text(&row, 3, "columns")?,
            not_null: text(&row, 4, "columns")? == "t",
            not_null_name: None,
            default,
            type_ref: type_ref(&row),
            comment: row.get(8).cloned().flatten(),
            default_sequences,
            default_functions: Vec::new(),
            identity,
            collation: qual_name(&row, 12, 13),
            generated: generated_column,
            storage,
            compression,
        };
        if let Some(t) = model.tables.get_mut(&table) {
            t.columns.push(column);
        }
    }

    // A constraint's schema is its table's: Postgres always puts a table's constraints in its
    // schema, so it is taken from the table rather than `connamespace`.
    // `NOT NULL` constraints (`n`, Postgres 18) are `attnotnull`; [`not_null_names`] reads their names.
    // A partition's copies of its parent's primary key, unique and exclusion constraints are read
    // too, into [`Table::inherited`]; its copies of checks and foreign keys have the parent's names.
    let constraints = format!(
        "SELECT n.nspname, cl.relname, co.conname, co.contype, pg_get_constraintdef(co.oid), co.condeferrable, co.condeferred, \
                co.convalidated, co.conkey, fn.nspname, fc.relname, co.confkey, ci.relname, obj_description(co.oid, 'pg_constraint'), \
                CASE WHEN co.contype IN ('p', 'u') THEN pg_get_indexdef(co.conindid) END, cl.relkind = 'p', {INHERITED} \
         FROM pg_constraint co \
         JOIN pg_class cl ON cl.oid = co.conrelid \
         JOIN pg_namespace n ON n.oid = cl.relnamespace \
         LEFT JOIN pg_class fc ON fc.oid = co.confrelid \
         LEFT JOIN pg_namespace fn ON fn.oid = fc.relnamespace \
         LEFT JOIN pg_class ci ON ci.oid = co.conindid \
         WHERE co.contype IN ('p', 'u', 'c', 'f', 'x') AND cl.relkind IN ('r', 'p') AND {USER_SCHEMA} \
           AND CASE WHEN {INHERITED} THEN co.contype IN ('p', 'u', 'x') ELSE co.conislocal END \
           AND {owned_constraint} \
         ORDER BY 1, 2, 3",
        INHERITED = "(cl.relispartition AND (co.coninhcount > 0 OR co.conparentid <> 0))",
        owned_constraint = not_owned_by_extension("pg_constraint", "co.oid")
    );
    for row in run(conn, "constraints", &constraints)? {
        let what = "constraints";
        let table = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let kind = match text(&row, 3, what)?.as_str() {
            "p" => ConstraintKind::PrimaryKey,
            "u" => ConstraintKind::Unique,
            "c" => ConstraintKind::Check,
            "f" => ConstraintKind::ForeignKey,
            _ => ConstraintKind::Exclusion,
        };
        let names = |table: &QualName, column: usize| -> Vec<String> {
            let numbers = row.get(column).cloned().flatten().unwrap_or_default();
            int_array(&numbers).filter_map(|n| attnames.get(&(table.clone(), n)).cloned()).collect()
        };
        let references = match (kind, row.get(9).cloned().flatten(), row.get(10).cloned().flatten()) {
            (ConstraintKind::ForeignKey, Some(schema), Some(name)) => {
                let referenced = QualName::new(schema, name);
                Some(References { columns: names(&referenced, 11), table: referenced, constraint: row.get(12).cloned().flatten() })
            }
            _ => None,
        };
        let constraint = Constraint {
            name: text(&row, 2, what)?,
            kind,
            definition: text(&row, 4, what)?,
            deferrable: text(&row, 5, what)? == "t",
            deferred: text(&row, 6, what)? == "t",
            validated: text(&row, 7, what)? == "t",
            columns: names(&table, 8),
            references,
            comment: row.get(13).cloned().flatten(),
            index_definition: row.get(14).cloned().flatten(),
            on_partitioned_table: text(&row, 15, what)? == "t",
            functions: Vec::new(),
        };
        if let Some(t) = model.tables.get_mut(&table) {
            if text(&row, 16, what)? == "t" {
                t.inherited.constraints.push(constraint);
            } else {
                t.constraints.push(constraint);
            }
        }
    }
    // By name in byte order, whatever the server's collation.
    for t in model.tables.values_mut() {
        t.constraints.sort_by(|x, y| x.name.cmp(&y.name));
        t.inherited.constraints.sort_by(|x, y| x.name.cmp(&y.name));
    }

    not_null_names(conn, &mut model, &attnames)?;
    inspect_views(conn, &mut model, &mut attnames, session_path)?;
    inspect_indexes(conn, &mut model, &attnames)?;
    inspect_routines(conn, &mut model)?;
    keep_partitions_own(&mut model, &marked);
    // A schema whose only remaining object was a schema_migrations table is not part of the
    // model either: it is not managed, and `schema clean` never drops it.
    let bare: Vec<String> = model.schemas.keys().filter(|s| *s != "public" && !has_objects_in_schema(&model, s)).cloned().collect();
    if !bare.is_empty() {
        let schema_migrations = schema_migrations_schemas(conn)?;
        for schema in bare.iter().filter(|s| schema_migrations.contains(s)) {
            model.schemas.remove(schema);
        }
    }

    Ok(model)
}

/// The names of the tables' `NOT NULL` constraints, where the server has them: those a table has of its
/// own that the server would not have given ([`Column::not_null_name`]), and those of partitions that
/// are their parent's under another name ([`pgmig_model::Inherited::not_null`]). Those that cannot be renamed
/// because of `INHERITS` are marked ([`Table::kept_not_null`]), and the tables that inherit from each listed
/// ([`Table::children`]).
///
/// Runs before the partitions' columns are cut down to their own.
fn not_null_names(conn: &mut Conn, model: &mut Model, attnames: &BTreeMap<(QualName, String), String>) -> Result<()> {
    // The children count without a `NOT NULL` too: one that is added meets their other constraints.
    if !model.names_not_null || model.tables.is_empty() {
        return Ok(());
    }
    let what = "NOT NULL constraints";
    let sql = format!(
        "SELECT n.nspname, c.relname, co.conkey, co.conname, co.coninhcount FROM pg_constraint co \
         JOIN pg_class c ON c.oid = co.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE co.contype = 'n' AND c.relkind IN ('r', 'p') AND {USER_SCHEMA}"
    );
    let mut names: BTreeMap<(QualName, String), (String, i64)> = BTreeMap::new();
    let any = model.tables.values().any(|t| t.columns.iter().any(|c| c.not_null));
    for row in if any { run(conn, what, &sql)? } else { Vec::new() } {
        let table = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let Some(column) = int_array(&text(&row, 2, what)?).find_map(|n| attnames.get(&(table.clone(), n))) else { continue };
        names.insert((table, column.clone()), (text(&row, 3, what)?, number(&row, 4, what)?));
    }
    for t in model.tables.values_mut() {
        for c in &mut t.columns {
            let Some((name, inherited)) = names.get(&(t.name.clone(), c.name.clone())) else { continue };
            if *inherited == 0 {
                c.not_null_name = Some(name).filter(|n| **n != default_not_null_name(&t.name.name, &c.name)).cloned();
            } else if let Some(p) = &t.partition_of
                && names.get(&(p.parent.clone(), c.name.clone())).is_some_and(|(parents, _)| parents != name)
            {
                t.inherited.not_null.insert(c.name.clone(), name.clone());
            } else if t.partition_of.is_none() && *name != default_not_null_name(&t.name.name, &c.name) {
                // From `INHERITS`.
                t.inherited.not_null.insert(c.name.clone(), name.clone());
            }
        }
    }
    let sql = "SELECT cn.nspname, c.relname, pn.nspname, p.relname FROM pg_inherits h \
               JOIN pg_class c ON c.oid = h.inhrelid JOIN pg_namespace cn ON cn.oid = c.relnamespace \
               JOIN pg_class p ON p.oid = h.inhparent JOIN pg_namespace pn ON pn.oid = p.relnamespace \
               WHERE p.relkind = 'r'";
    let mut inherits = Vec::new();
    for row in run(conn, what, sql)? {
        let child = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        inherits.push((child, QualName::new(text(&row, 2, what)?, text(&row, 3, what)?)));
    }
    for (table, column) in kept_not_null(model, &names, &inherits) {
        if let Some(t) = model.tables.get_mut(&table) {
            t.kept_not_null.insert(column);
        }
    }
    for t in model.tables.values_mut() {
        t.children = descendants(&t.name, &inherits);
    }
    Ok(())
}

/// The children of `table`, and theirs; `inherits` has each child and one of its parents.
fn descendants(table: &QualName, inherits: &[(QualName, QualName)]) -> BTreeSet<QualName> {
    let mut out = BTreeSet::new();
    let mut at = vec![table];
    while let Some(parent) = at.pop() {
        for (child, _) in inherits.iter().filter(|(_, p)| p == parent) {
            if out.insert(child.clone()) {
                at.push(child);
            }
        }
    }
    out
}

/// The columns, by table, whose `NOT NULL` constraint cannot be renamed because of `INHERITS`
/// ([`Table::kept_not_null`]). `names` has each constraint's name and how many parents it is from, `inherits`
/// each child and one of its parents.
fn kept_not_null(
    model: &Model,
    names: &BTreeMap<(QualName, String), (String, i64)>,
    inherits: &[(QualName, QualName)],
) -> BTreeSet<(QualName, String)> {
    // Those that would fail on a child, or on one of its children: the parent's is renamed on them all.
    let mut fails: BTreeSet<(QualName, String)> = BTreeSet::new();
    loop {
        let before = fails.len();
        for (child, parent) in inherits {
            for c in model.tables.get(parent).into_iter().flat_map(|t| &t.columns) {
                let (of_child, of_parent) = ((child.clone(), c.name.clone()), (parent.clone(), c.name.clone()));
                let differs = match names.get(&of_child) {
                    Some((name, parents)) => *parents > 1 || names.get(&of_parent).is_none_or(|(n, _)| n != name),
                    // A foreign table, say: what it has is not known.
                    None => !model.tables.contains_key(child),
                };
                if differs || fails.contains(&of_child) {
                    fails.insert(of_parent);
                }
            }
        }
        if fails.len() == before {
            break;
        }
    }
    let children: BTreeSet<&QualName> = inherits.iter().map(|(child, _)| child).collect();
    fails.extend(names.iter().filter(|((t, _), (_, parents))| *parents > 0 && children.contains(t)).map(|(of, _)| of.clone()));
    fails
}

/// Whether `model` holds any object (other than the schema itself) in `schema`.
fn has_objects_in_schema(model: &Model, schema: &str) -> bool {
    model.tables.keys().any(|n| n.schema == schema)
        || model.enums.keys().any(|n| n.schema == schema)
        || model.domains.keys().any(|n| n.schema == schema)
        || model.composites.keys().any(|n| n.schema == schema)
        || model.sequences.keys().any(|n| n.schema == schema)
        || model.views.keys().any(|n| n.schema == schema)
        || model.materialized_views.keys().any(|n| n.schema == schema)
        || model.functions.keys().any(|n| n.name.schema == schema)
        || model.procedures.keys().any(|n| n.name.schema == schema)
        || model.extensions.values().any(|e| e.schema == schema)
}

/// Views and materialized views: their definitions, options, columns, comments and dependencies
/// (`pg_rewrite`/`pg_depend`).
///
/// `attnames` gains the views' and materialized views' columns, so indexes on materialized views
/// resolve their columns like tables' indexes.
fn inspect_views(
    conn: &mut Conn,
    model: &mut Model,
    attnames: &mut BTreeMap<(QualName, String), String>,
    session_path: &str,
) -> Result<()> {
    let what = "views";
    let owned = not_owned_by_extension("pg_class", "c.oid");
    let views = format!(
        "SELECT n.nspname, c.relname, pg_get_viewdef(c.oid, true), c.reloptions, obj_description(c.oid, 'pg_class') \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind = 'v' AND {USER_SCHEMA} AND {owned} ORDER BY 1, 2"
    );
    for row in run(conn, what, &views)? {
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let options = view_options(row.get(3).cloned().flatten().as_deref());
        let view = View {
            name: name.clone(),
            definition: text(&row, 2, what)?,
            columns: Vec::new(),
            comment: row.get(4).cloned().flatten(),
            options,
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        model.views.insert(name, view);
    }

    // tinkworks/pgmem#372: pg_get_viewdef returns NULL for a materialized view on pgmem; its
    // pg_matviews.definition prints the same pretty form as pg_get_viewdef(c.oid, true).
    // tinkworks/pgmem#373: pg_class.relispopulated is always true for pgmem materialized views;
    // pg_matviews.ispopulated reads the state correctly on both backends.
    let what = "materialized views";
    let matviews = format!(
        "SELECT n.nspname, c.relname, COALESCE(pg_get_viewdef(c.oid, true), mv.definition), mv.ispopulated, \
                c.reloptions, obj_description(c.oid, 'pg_class') \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_matviews mv ON mv.schemaname = n.nspname AND mv.matviewname = c.relname \
         WHERE c.relkind = 'm' AND {USER_SCHEMA} AND {owned} ORDER BY 1, 2"
    );
    for row in run(conn, what, &matviews)? {
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let mut reloptions = row.get(4).cloned().flatten().map(|printed| text_array(&printed)).unwrap_or_default();
        reloptions.sort();
        let mv = MaterializedView {
            name: name.clone(),
            definition: text(&row, 2, what)?,
            columns: Vec::new(),
            comment: row.get(5).cloned().flatten(),
            // pg_matviews.ispopulated (tinkworks/pgmem#373).
            populated: row.get(3).cloned().flatten().as_deref() == Some("t"),
            reloptions,
            indexes: Vec::new(),
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        model.materialized_views.insert(name, mv);
    }

    if model.views.is_empty() && model.materialized_views.is_empty() {
        return Ok(());
    }

    let attributes = view_attributes(conn, model, session_path)?;
    let what = "view columns";
    let columns = format!(
        "SELECT n.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod), tn.nspname, COALESCE(e.typname, t.typname), a.attnum \
         FROM {attributes} a \
         JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_type t ON t.oid = a.atttypid \
         LEFT JOIN pg_type e ON e.typarray = a.atttypid \
         LEFT JOIN pg_namespace tn ON tn.oid = COALESCE(e.typnamespace, t.typnamespace) \
         WHERE c.relkind IN ('v', 'm') AND a.attnum > 0 AND NOT a.attisdropped AND {USER_SCHEMA} AND {owned} \
         ORDER BY 1, 2, a.attnum"
    );
    for row in run(conn, what, &columns)? {
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let column = ViewColumn { name: text(&row, 2, what)?, type_name: text(&row, 3, what)?, type_ref: user_type(&row, 4, 5) };
        attnames.insert((name.clone(), text(&row, 6, what)?), column.name.clone());
        if let Some(v) = model.views.get_mut(&name) {
            v.columns.push(column);
        } else if let Some(mv) = model.materialized_views.get_mut(&name) {
            mv.columns.push(column);
        }
    }

    let rels = format!(
        "SELECT n.nspname, c.relname, rn.nspname, rc.relname, d.refobjsubid, a.attname \
         FROM pg_rewrite r \
         JOIN pg_class c ON c.oid = r.ev_class \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
         JOIN pg_class rc ON d.refclassid = 'pg_class'::regclass AND rc.oid = d.refobjid \
         JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
         LEFT JOIN pg_attribute a ON a.attrelid = rc.oid AND a.attnum = d.refobjsubid \
         WHERE c.relkind IN ('v', 'm') AND {USER_SCHEMA} AND {owned} AND rc.relkind IN ('r', 'p', 'v', 'm', 'S', 'c') \
           AND rc.oid <> c.oid /* PostgreSQL 15 records a normal dependency of a view's rule on itself */ \
           AND rn.nspname NOT IN ('pg_catalog', 'information_schema') AND left(rn.nspname, 3) <> 'pg_' \
         ORDER BY 1, 2, 4, 5"
    );
    for row in run(conn, "view dependencies", &rels)? {
        let view = QualName::new(text(&row, 0, "view dependencies")?, text(&row, 1, "view dependencies")?);
        let dep = QualName::new(text(&row, 2, "view dependencies")?, text(&row, 3, "view dependencies")?);
        let column = row.get(5).cloned().flatten();
        add_dependency(model, &view, dep, column);
    }
    let types = format!(
        "SELECT n.nspname, c.relname, tn.nspname, COALESCE(te.typname, t.typname) \
         FROM pg_rewrite r \
         JOIN pg_class c ON c.oid = r.ev_class \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
         JOIN pg_type t ON d.refclassid = 'pg_type'::regclass AND t.oid = d.refobjid \
         LEFT JOIN pg_type te ON te.typarray = t.oid \
         JOIN pg_namespace tn ON tn.oid = COALESCE(te.typnamespace, t.typnamespace) \
         WHERE c.relkind IN ('v', 'm') AND {USER_SCHEMA} AND {owned} \
           AND tn.nspname NOT IN ('pg_catalog', 'information_schema') AND left(tn.nspname, 3) <> 'pg_' \
         ORDER BY 1, 2, 4"
    );
    for row in run(conn, "view type dependencies", &types)? {
        let view = QualName::new(text(&row, 0, "view type dependencies")?, text(&row, 1, "view type dependencies")?);
        let dep = QualName::new(text(&row, 2, "view type dependencies")?, text(&row, 3, "view type dependencies")?);
        add_dependency(model, &view, dep, None);
    }
    // Column types the query outputs are dependencies too (views of user-defined types).
    let mut extra = Vec::new();
    for v in model.views.values() {
        for c in &v.columns {
            if let Some(t) = &c.type_ref {
                extra.push((v.name.clone(), t.clone()));
            }
        }
    }
    for m in model.materialized_views.values() {
        for c in &m.columns {
            if let Some(t) = &c.type_ref {
                extra.push((m.name.clone(), t.clone()));
            }
        }
    }
    for (view, dep) in extra {
        add_dependency(model, &view, dep, None);
    }
    for v in model.views.values_mut() {
        v.dependencies.sort_by(|a, b| a.name.cmp(&b.name));
    }
    for m in model.materialized_views.values_mut() {
        m.dependencies.sort_by(|a, b| a.name.cmp(&b.name));
    }
    Ok(())
}

/// Functions and procedures (`pg_proc.prokind` `'f'` and `'p'`): their signature, return type,
/// attributes, body, comment and the modeled types their signature references.
///
/// Argument types come from `proargtypes`/`proallargtypes`, formatted with `format_type`, rather
/// than `pg_get_function_identity_arguments`: pgmem omits the `IN` keyword for procedure arguments
/// there (tinkworks/pgmem#385), and the types are the identity Postgres uses. Argument defaults
/// are not modeled yet (tinkworks/pgmem#384).
fn inspect_routines(conn: &mut Conn, model: &mut Model) -> Result<()> {
    let what = "routines";
    let owned = not_owned_by_extension("pg_proc", "p.oid");
    // tinkworks/pgmem#387: pgmem flattens `BEGIN ATOMIC` into `prosrc`, has no `prosqlbody` value
    // and lacks `pg_get_function_sqlbody`. Probe `pg_proc` for the function before naming it in a
    // query, and fall back to `prosrc` (string body) where it is absent.
    let has_sql_body = !run(
        conn,
        "routine sql body support",
        "SELECT 1 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.proname = 'pg_get_function_sqlbody' AND n.nspname = 'pg_catalog' LIMIT 1",
    )?
    .is_empty();
    let (body_expr, sql_body_expr) = if has_sql_body {
        ("COALESCE(pg_get_function_sqlbody(p.oid), p.prosrc, '')", "p.prosqlbody IS NOT NULL")
    } else {
        ("COALESCE(p.prosrc, '')", "false")
    };
    let routines = format!(
        "SELECT n.nspname, p.proname, p.oid, p.prokind, l.lanname, p.provolatile, p.proisstrict, p.prosecdef, \
                p.proleakproof, p.proparallel, p.procost::text, p.prorows::text, p.proconfig, {body_expr} AS body, \
                pg_get_function_result(p.oid), obj_description(p.oid, 'pg_proc'), rn.nspname, \
                COALESCE(re.typname, rt.typname), {sql_body_expr} AS sql_body \
         FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         JOIN pg_language l ON l.oid = p.prolang \
         LEFT JOIN pg_type rt ON rt.oid = p.prorettype \
         LEFT JOIN pg_type re ON re.typarray = rt.oid \
         LEFT JOIN pg_namespace rn ON rn.oid = COALESCE(re.typnamespace, rt.typnamespace) \
         WHERE {USER_SCHEMA} AND {owned} AND p.prokind IN ('f', 'p') ORDER BY 1, 2, 3"
    );
    let mut by_oid: BTreeMap<String, (bool, Routine)> = BTreeMap::new();
    for row in run(conn, what, &routines)? {
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let oid = text(&row, 2, what)?;
        // Aggregates (`a`) and window functions (`w`) are not functions; ignore any other kind.
        let procedure = match text(&row, 3, what)?.as_str() {
            "f" => false,
            "p" => true,
            _ => continue,
        };
        let result = row.get(14).cloned().flatten();
        let result_ref = if procedure { None } else { user_type(&row, 16, 17) };
        let mut config = row.get(12).cloned().flatten().map(|printed| text_array(&printed)).unwrap_or_default();
        config.sort();
        let routine = Routine {
            name,
            args: Vec::new(),
            result,
            result_ref,
            language: text(&row, 4, what)?,
            volatility: Volatility::from_catalog(&text(&row, 5, what)?).unwrap_or_default(),
            strict: text(&row, 6, what)? == "t",
            security_definer: text(&row, 7, what)? == "t",
            leakproof: text(&row, 8, what)? == "t",
            parallel_safety: ParallelSafety::from_catalog(&text(&row, 9, what)?).unwrap_or_default(),
            cost: text(&row, 10, what)?,
            rows: text(&row, 11, what)?,
            config,
            body: text(&row, 13, what)?,
            sql_body: row.get(18).cloned().flatten().as_deref() == Some("t"),
            comment: row.get(15).cloned().flatten(),
            dependencies: Vec::new(),
            routine_dependencies: Vec::new(),
        };
        by_oid.insert(oid, (procedure, routine));
    }
    if by_oid.is_empty() {
        return Ok(());
    }

    let what = "routine arguments";
    let arguments = format!(
        "SELECT p.oid, a.ord, format_type(a.typ, NULL), a.mode, a.name, tn.nspname, COALESCE(te.typname, t.typname) \
         FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         LEFT JOIN LATERAL ( \
             SELECT t.typ, t.ord, CASE WHEN p.proargmodes IS NULL THEN 'i' ELSE p.proargmodes[t.ord] END AS mode, \
                    COALESCE(p.proargnames[t.ord], '') AS name \
             FROM unnest(COALESCE(p.proallargtypes, p.proargtypes::oid[])) WITH ORDINALITY AS t(typ, ord) \
         ) a ON true \
         LEFT JOIN pg_type t ON t.oid = a.typ \
         LEFT JOIN pg_type te ON te.typarray = t.oid \
         LEFT JOIN pg_namespace tn ON tn.oid = COALESCE(te.typnamespace, t.typnamespace) \
         WHERE {USER_SCHEMA} AND {owned} AND p.prokind IN ('f', 'p') AND a.ord IS NOT NULL ORDER BY 1, 2"
    );
    for row in run(conn, what, &arguments)? {
        let Some((_, routine)) = by_oid.get_mut(&text(&row, 0, what)?) else { continue };
        let mode_code = text(&row, 3, what)?;
        // TABLE columns (`t`) are the function's `RETURNS TABLE (...)` result, not arguments in
        // its signature or `CREATE` argument list; `pg_get_function_arguments` omits them too. A
        // user-defined type they name is still a dependency.
        if mode_code == "t" {
            if let Some(t) = user_type(&row, 5, 6) {
                add_routine_dependency(routine, t);
            }
            continue;
        }
        let mode = ArgMode::from_catalog(&mode_code).unwrap_or_default();
        let arg_name = text(&row, 4, what)?;
        let arg = RoutineArg {
            mode,
            name: (!arg_name.is_empty()).then_some(arg_name),
            type_name: text(&row, 2, what)?,
            type_ref: user_type(&row, 5, 6),
        };
        routine.args.push(arg);
    }

    let what = "routine dependencies";
    let deps = format!(
        "SELECT d.objid::text, tn.nspname, COALESCE(te.typname, t.typname) \
         FROM pg_depend d \
         JOIN pg_proc p ON d.classid = 'pg_proc'::regclass AND p.oid = d.objid \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         JOIN pg_type t ON d.refclassid = 'pg_type'::regclass AND t.oid = d.refobjid \
         LEFT JOIN pg_type te ON te.typarray = t.oid \
         JOIN pg_namespace tn ON tn.oid = COALESCE(te.typnamespace, t.typnamespace) \
         WHERE {USER_SCHEMA} AND {owned} AND p.prokind IN ('f', 'p') \
           AND tn.nspname NOT IN ('pg_catalog', 'information_schema') AND left(tn.nspname, 3) <> 'pg_' \
         ORDER BY 1, 3"
    );
    for row in run(conn, what, &deps)? {
        let Some((_, routine)) = by_oid.get_mut(&text(&row, 0, what)?) else { continue };
        let dep = QualName::new(text(&row, 1, what)?, text(&row, 2, what)?);
        add_routine_dependency(routine, dep);
    }
    inspect_routine_bodies(conn, &mut by_oid)?;
    let what = "column default functions";
    let default_functions = format!(
        "SELECT n.nspname, c.relname, a.attname, d.refobjid::text \
         FROM pg_attrdef ad \
         JOIN pg_class c ON c.oid = ad.adrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum \
         JOIN pg_depend d ON d.classid = 'pg_attrdef'::regclass AND d.objid = ad.oid \
         WHERE d.refclassid = 'pg_proc'::regclass AND c.relkind IN ('r', 'p') \
           AND a.attnum > 0 AND NOT a.attisdropped AND {USER_SCHEMA} AND {owned_table} \
         ORDER BY 1, 2, 3, 4",
        owned_table = not_owned_by_extension("pg_class", "c.oid")
    );
    for row in run(conn, what, &default_functions)? {
        let table = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let column = text(&row, 2, what)?;
        let oid = text(&row, 3, what)?;
        let Some((_, routine)) = by_oid.get(&oid) else { continue };
        let id = routine.id();
        if let Some(col) = model.tables.get_mut(&table).and_then(|t| t.columns.iter_mut().find(|c| c.name == column))
            && !col.default_functions.contains(&id)
        {
            col.default_functions.push(id);
        }
    }
    inspect_index_functions(conn, model, &by_oid)?;
    inspect_check_functions(conn, model, &by_oid)?;
    inspect_domain_default_functions(conn, model, &by_oid)?;
    let what = "view routine dependencies";
    let view_routines = format!(
        "SELECT n.nspname, c.relname, d.refobjid::text \
         FROM pg_rewrite r \
         JOIN pg_class c ON c.oid = r.ev_class \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
         WHERE d.refclassid = 'pg_proc'::regclass AND c.relkind IN ('v', 'm') \
           AND {USER_SCHEMA} AND {owned_view} \
         ORDER BY 1, 2, 3",
        owned_view = not_owned_by_extension("pg_class", "c.oid")
    );
    for row in run(conn, what, &view_routines)? {
        let view = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let oid = text(&row, 2, what)?;
        let Some((_, routine)) = by_oid.get(&oid) else { continue };
        let id = routine.id();
        if let Some(v) = model.views.get_mut(&view) {
            if !v.routine_dependencies.contains(&id) {
                v.routine_dependencies.push(id);
            }
        } else if let Some(m) = model.materialized_views.get_mut(&view)
            && !m.routine_dependencies.contains(&id)
        {
            m.routine_dependencies.push(id);
        }
    }
    for (procedure, mut routine) in by_oid.into_values() {
        // The signature's types are dependencies too, even where pg_depend does not record them.
        let refs: Vec<QualName> =
            routine.args.iter().filter_map(|a| a.type_ref.clone()).chain(routine.result_ref.iter().cloned()).collect();
        for r in refs {
            add_routine_dependency(&mut routine, r);
        }
        routine.dependencies.sort_by(|a, b| a.name.cmp(&b.name));
        let id = routine.id();
        if procedure {
            model.procedures.insert(id, routine);
        } else {
            model.functions.insert(id, routine);
        }
    }
    for v in model.views.values_mut() {
        v.routine_dependencies.sort();
    }
    for m in model.materialized_views.values_mut() {
        m.routine_dependencies.sort();
    }
    Ok(())
}

/// The functions of `by_oid` that the indexes of the model call in their expressions and predicates
/// ([`Index::functions`]), an exclusion constraint's among them ([`Constraint::functions`]). pgmem
/// records none for an exclusion constraint's (tinkworks/pgmem#527).
fn inspect_index_functions(conn: &mut Conn, model: &mut Model, by_oid: &BTreeMap<String, (bool, Routine)>) -> Result<()> {
    let what = "index functions";
    let calls = format!(
        "SELECT DISTINCT n.nspname, t.relname, i.relname, d.refobjid::text \
         FROM pg_depend d \
         JOIN pg_index x ON x.indexrelid = d.objid \
         JOIN pg_class i ON i.oid = x.indexrelid \
         JOIN pg_class t ON t.oid = x.indrelid \
         JOIN pg_namespace n ON n.oid = t.relnamespace \
         WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_proc'::regclass AND {USER_SCHEMA}"
    );
    for row in run(conn, what, &calls)? {
        let table = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let index = text(&row, 2, what)?;
        let Some(id) = by_oid.get(&text(&row, 3, what)?).map(|(_, r)| r.id()) else { continue };
        if let Some(t) = model.tables.get_mut(&table) {
            let indexes = t.indexes.iter_mut().chain(&mut t.inherited.indexes).filter(|i| i.name == index);
            indexes.for_each(|i| i.functions.push(id.clone()));
            let constraints = t.constraints.iter_mut().chain(&mut t.inherited.constraints);
            let excluded = constraints.filter(|c| c.kind == ConstraintKind::Exclusion && c.name == index);
            excluded.for_each(|c| c.functions.push(id.clone()));
        } else if let Some(m) = model.materialized_views.get_mut(&table) {
            m.indexes.iter_mut().filter(|i| i.name == index).for_each(|i| i.functions.push(id.clone()));
        }
    }
    let indexes = model.tables.values_mut().flat_map(|t| t.indexes.iter_mut().chain(&mut t.inherited.indexes));
    indexes.for_each(|i| i.functions.sort());
    model.materialized_views.values_mut().flat_map(|m| &mut m.indexes).for_each(|i| i.functions.sort());
    let constraints = model.tables.values_mut().flat_map(|t| t.constraints.iter_mut().chain(&mut t.inherited.constraints));
    constraints.for_each(|c| c.functions.sort());
    Ok(())
}

/// The functions of `by_oid` that the checks of tables ([`Constraint::functions`]) and domains
/// ([`DomainConstraint::functions`]) call.
fn inspect_check_functions(conn: &mut Conn, model: &mut Model, by_oid: &BTreeMap<String, (bool, Routine)>) -> Result<()> {
    let checks = model.tables.values().flat_map(|t| &t.constraints).any(|c| c.kind == ConstraintKind::Check);
    if !checks && model.domains.values().all(|d| d.constraints.is_empty()) {
        return Ok(());
    }
    let what = "check functions";
    let calls = format!(
        "SELECT DISTINCT n.nspname, COALESCE(c.relname, t.typname), co.conname, c.oid IS NULL, d.refobjid::text \
         FROM pg_depend d \
         JOIN pg_constraint co ON co.oid = d.objid \
         LEFT JOIN pg_class c ON c.oid = co.conrelid \
         LEFT JOIN pg_type t ON t.oid = co.contypid \
         JOIN pg_namespace n ON n.oid = COALESCE(c.relnamespace, t.typnamespace) \
         WHERE d.classid = 'pg_constraint'::regclass AND d.refclassid = 'pg_proc'::regclass AND co.contype = 'c' AND {USER_SCHEMA}"
    );
    for row in run(conn, what, &calls)? {
        let of = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let name = text(&row, 2, what)?;
        let Some(id) = by_oid.get(&text(&row, 4, what)?).map(|(_, r)| r.id()) else { continue };
        if text(&row, 3, what)? == "t" {
            let constraints = model.domains.get_mut(&of).into_iter().flat_map(|d| &mut d.constraints);
            constraints.filter(|c| c.name == name).for_each(|c| c.functions.push(id.clone()));
        } else {
            let constraints = model.tables.get_mut(&of).into_iter().flat_map(|t| &mut t.constraints);
            constraints.filter(|c| c.kind == ConstraintKind::Check && c.name == name).for_each(|c| c.functions.push(id.clone()));
        }
    }
    model.tables.values_mut().flat_map(|t| &mut t.constraints).for_each(|c| c.functions.sort());
    model.domains.values_mut().flat_map(|d| &mut d.constraints).for_each(|c| c.functions.sort());
    Ok(())
}

/// The functions of `by_oid` that the defaults of domains call ([`Domain::default_functions`]). pgmem records
/// none (tinkworks/pgmem#536).
fn inspect_domain_default_functions(conn: &mut Conn, model: &mut Model, by_oid: &BTreeMap<String, (bool, Routine)>) -> Result<()> {
    if model.domains.values().all(|d| d.default.is_none()) {
        return Ok(());
    }
    let what = "domain default functions";
    let calls = format!(
        "SELECT DISTINCT n.nspname, t.typname, d.refobjid::text \
         FROM pg_depend d \
         JOIN pg_type t ON t.oid = d.objid \
         JOIN pg_namespace n ON n.oid = t.typnamespace \
         WHERE d.classid = 'pg_type'::regclass AND d.refclassid = 'pg_proc'::regclass AND t.typtype = 'd' AND {USER_SCHEMA}"
    );
    for row in run(conn, what, &calls)? {
        let domain = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let Some(id) = by_oid.get(&text(&row, 2, what)?).map(|(_, r)| r.id()) else { continue };
        if let Some(d) = model.domains.get_mut(&domain).filter(|d| d.default.is_some()) {
            d.default_functions.push(id);
        }
    }
    model.domains.values_mut().for_each(|d| d.default_functions.sort());
    Ok(())
}

/// What the SQL-standard bodies (and argument defaults) of the routines in `by_oid` use: relations
/// with their columns, and other routines. Postgres records nothing of a body in a string.
fn inspect_routine_bodies(conn: &mut Conn, by_oid: &mut BTreeMap<String, (bool, Routine)>) -> Result<()> {
    let what = "routine relations";
    let owned = not_owned_by_extension("pg_proc", "p.oid");
    let relations = format!(
        "SELECT p.oid::text, rn.nspname, rc.relname, a.attname \
         FROM pg_depend d \
         JOIN pg_proc p ON d.classid = 'pg_proc'::regclass AND p.oid = d.objid \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         JOIN pg_class rc ON d.refclassid = 'pg_class'::regclass AND rc.oid = d.refobjid \
         JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
         LEFT JOIN pg_attribute a ON a.attrelid = rc.oid AND a.attnum = d.refobjsubid \
         WHERE {USER_SCHEMA} AND {owned} AND p.prokind IN ('f', 'p') AND rc.relkind IN ('r', 'p', 'v', 'm', 'S', 'c') \
           AND rn.nspname NOT IN ('pg_catalog', 'information_schema') AND left(rn.nspname, 3) <> 'pg_' \
         ORDER BY 1, 2, 3, d.refobjsubid"
    );
    for row in run(conn, what, &relations)? {
        let Some((_, routine)) = by_oid.get_mut(&text(&row, 0, what)?) else { continue };
        let name = QualName::new(text(&row, 1, what)?, text(&row, 2, what)?);
        merge_dependency(&mut routine.dependencies, name, row.get(3).cloned().flatten());
    }
    let what = "routine calls";
    let calls = format!(
        "SELECT DISTINCT p.oid::text, d.refobjid::text \
         FROM pg_depend d \
         JOIN pg_proc p ON d.classid = 'pg_proc'::regclass AND p.oid = d.objid \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE d.refclassid = 'pg_proc'::regclass AND d.refobjid <> p.oid \
           AND {USER_SCHEMA} AND {owned} AND p.prokind IN ('f', 'p') \
         ORDER BY 1, 2"
    );
    for row in run(conn, what, &calls)? {
        let Some(called) = by_oid.get(&text(&row, 1, what)?).map(|(_, r)| r.id()) else { continue };
        if let Some((_, routine)) = by_oid.get_mut(&text(&row, 0, what)?) {
            routine.routine_dependencies.push(called);
        }
    }
    for (_, routine) in by_oid.values_mut() {
        routine.routine_dependencies.sort();
    }
    Ok(())
}

fn add_routine_dependency(routine: &mut Routine, name: QualName) {
    if !routine.dependencies.iter().any(|d| d.name == name) {
        routine.dependencies.push(Dependency { name, columns: Vec::new() });
    }
}

/// Adds `dep` (and a referenced column, when known) to `view`'s dependencies, merging columns of
/// the same dependency name.
fn add_dependency(model: &mut Model, view: &QualName, dep: QualName, column: Option<String>) {
    let dependencies = match model.views.get_mut(view) {
        Some(v) => &mut v.dependencies,
        None => match model.materialized_views.get_mut(view) {
            Some(m) => &mut m.dependencies,
            None => return,
        },
    };
    merge_dependency(dependencies, dep, column);
}

/// Adds `dep` (and a referenced column, when known) to `dependencies`, once each.
fn merge_dependency(dependencies: &mut Vec<Dependency>, dep: QualName, column: Option<String>) {
    if let Some(existing) = dependencies.iter_mut().find(|d| d.name == dep) {
        if let Some(column) = column
            && !existing.columns.contains(&column)
        {
            existing.columns.push(column);
        }
    } else {
        dependencies.push(Dependency { name: dep, columns: column.into_iter().collect() });
    }
}

/// Parses a view's `reloptions` into [`ViewOptions`].
fn view_options(reloptions: Option<&str>) -> ViewOptions {
    let mut options = ViewOptions::default();
    for entry in reloptions.map(text_array).unwrap_or_default() {
        let Some((name, value)) = entry.split_once('=') else { continue };
        match (name, value) {
            ("security_barrier", v) => options.security_barrier = v == "true",
            ("security_invoker", v) => options.security_invoker = v == "true",
            ("check_option", "local") => options.check_option = Some(CheckOption::Local),
            ("check_option", "cascaded") => options.check_option = Some(CheckOption::Cascaded),
            _ => {}
        }
    }
    options
}

/// Leaves each partition with only what is its own (see [`Table::partition_of`]).
///
/// The catalog marks what a partition has from its parent: a column's `attinhcount`, a
/// constraint's `coninhcount` or `conparentid` (`conislocal` is false for those), an index attached
/// to its parent's in `pg_inherits`. The constraint and index queries leave those out (and put the
/// copies of the parent's indexes and primary key, unique and exclusion constraints in
/// [`Table::inherited`]), so what is left is the partition's own, even when it is defined like one
/// of its parent's. Every column of a partition is its parent's (`attinhcount > 0`; an attached
/// table's columns too), so a column stays only when it differs from the parent's
/// ([`partition_column_differs`]).
///
/// A partition none of whose columns is marked (on Postgres, a partition of a
/// table without columns, which has nothing to leave out) is compared with its parent instead:
/// constraints and indexes defined like the parent's ([`inherited_constraint`],
/// [`inherited_index`]) are taken for the parent's, and its copies of the parent's indexes and
/// keys go to [`Table::inherited`].
fn keep_partitions_own(model: &mut Model, marked: &BTreeSet<QualName>) {
    let full = model.tables.clone();
    for t in model.tables.values_mut() {
        let Some(parent) = t.partition_of.as_ref().and_then(|p| full.get(&p.parent)) else { continue };
        t.columns.retain(|c| parent.column(&c.name).is_none_or(|pc| partition_column_differs(c, pc)));
        if marked.contains(&t.name) {
            continue;
        }
        let parents_constraints: Vec<&Constraint> = parent.constraints.iter().chain(&parent.inherited.constraints).collect();
        let (copies, own): (Vec<Constraint>, Vec<Constraint>) =
            t.constraints.drain(..).partition(|c| parents_constraints.iter().any(|pc| inherited_constraint(pc, c)));
        t.constraints = own;
        t.inherited.constraints.extend(
            copies
                .into_iter()
                .filter(|c| matches!(c.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion)),
        );
        let name = t.name.clone();
        let parents_indexes: Vec<&Index> = parent.indexes.iter().chain(&parent.inherited.indexes).collect();
        let (copies, own): (Vec<Index>, Vec<Index>) =
            t.indexes.drain(..).partition(|i| parents_indexes.iter().any(|pi| inherited_index(&parent.name, pi, &name, i)));
        t.indexes = own;
        t.inherited.indexes.extend(copies);
    }
}

/// The indexes of the model's tables that no constraint owns: not a primary key, unique or
/// exclusion constraint's (`conindid`; a foreign key's `conindid` is the index it references, which
/// stays). A partition's index attached to its parent's (`pg_inherits`), which Postgres creates and
/// drops with the parent's, is a copy of the parent's ([`Table::inherited`]).
///
/// `attnames` maps `(table, attnum)` to column names.
fn inspect_indexes(conn: &mut Conn, model: &mut Model, attnames: &BTreeMap<(QualName, String), String>) -> Result<()> {
    let what = "indexes";
    let indexes = format!(
        "SELECT n.nspname, t.relname, i.relname, pg_get_indexdef(x.indexrelid), x.indisunique, x.indkey, \
                obj_description(i.oid, 'pg_class'), x.indexrelid, t.relkind = 'p', \
                EXISTS (SELECT 1 FROM pg_inherits h WHERE h.inhrelid = x.indexrelid) \
         FROM pg_index x \
         JOIN pg_class i ON i.oid = x.indexrelid \
         JOIN pg_class t ON t.oid = x.indrelid \
         JOIN pg_namespace n ON n.oid = t.relnamespace \
         WHERE t.relkind IN ('r', 'p', 'm') AND {USER_SCHEMA} \
           AND NOT EXISTS (SELECT 1 FROM pg_constraint co WHERE co.conindid = x.indexrelid AND co.contype IN ('p', 'u', 'x')) \
           AND {owned_index} \
         ORDER BY 1, 2, 3",
        owned_index = not_owned_by_extension("pg_class", "i.oid")
    );
    let mut by_oid: BTreeMap<String, IndexOwner> = BTreeMap::new();
    for row in run(conn, what, &indexes)? {
        let table = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let mut columns: Vec<String> = Vec::new();
        for n in int_vector(&row.get(5).cloned().flatten().unwrap_or_default()) {
            if let Some(name) = attnames.get(&(table.clone(), n))
                && !columns.contains(name)
            {
                columns.push(name.clone());
            }
        }
        let index = Index {
            name: text(&row, 2, what)?,
            definition: text(&row, 3, what)?,
            unique: text(&row, 4, what)? == "t",
            columns,
            comment: row.get(6).cloned().flatten(),
            on_partitioned_table: text(&row, 8, what)? == "t",
            functions: Vec::new(),
        };
        let oid = text(&row, 7, what)?;
        if let Some(t) = model.tables.get_mut(&table) {
            let inherited = text(&row, 9, what)? == "t";
            let list = if inherited { &mut t.inherited.indexes } else { &mut t.indexes };
            let at = list.len();
            by_oid.insert(oid, IndexOwner::Table { table, inherited, at });
            list.push(index);
        } else if let Some(mv) = model.materialized_views.get_mut(&table) {
            let at = mv.indexes.len();
            by_oid.insert(oid, IndexOwner::Matview { table, at });
            mv.indexes.push(index);
        }
    }
    if by_oid.is_empty() {
        return Ok(());
    }
    // The columns expressions and predicates use, which `indkey` records as 0.
    let used = "SELECT d.objid, d.refobjsubid FROM pg_depend d JOIN pg_index x ON x.indexrelid = d.objid \
                WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass AND d.refobjid = x.indrelid \
                  AND d.refobjsubid > 0 ORDER BY 1, 2";
    for row in run(conn, what, used)? {
        let Some(owner) = by_oid.get(&text(&row, 0, what)?) else { continue };
        let (table, index) = match owner {
            IndexOwner::Table { table, inherited, at } => (
                table,
                model.tables.get_mut(table).and_then(|t| if *inherited { &mut t.inherited.indexes } else { &mut t.indexes }.get_mut(*at)),
            ),
            IndexOwner::Matview { table, at } => (table, model.materialized_views.get_mut(table).and_then(|m| m.indexes.get_mut(*at))),
        };
        let Some(index) = index else { continue };
        let Some(name) = attnames.get(&(table.clone(), text(&row, 1, what)?)) else { continue };
        if !index.columns.contains(name) {
            index.columns.push(name.clone());
        }
    }
    for t in model.tables.values_mut() {
        t.indexes.sort_by(|x, y| x.name.cmp(&y.name));
        t.inherited.indexes.sort_by(|x, y| x.name.cmp(&y.name));
    }
    for m in model.materialized_views.values_mut() {
        m.indexes.sort_by(|x, y| x.name.cmp(&y.name));
    }
    Ok(())
}

/// Which relation an index inspected from `pg_index` belongs to.
enum IndexOwner {
    Table { table: QualName, inherited: bool, at: usize },
    Matview { table: QualName, at: usize },
}

/// Domains and their check constraints.
///
/// The default is read from `typdefaultbin`, falling back to `typdefault` where the binary form
/// is absent; `pg_get_expr` prints it under inspection's search path.
fn inspect_domains(conn: &mut Conn, model: &mut Model) -> Result<()> {
    let what = "domains";
    let domains = format!(
        "SELECT n.nspname, t.typname, format_type(t.typbasetype, t.typtypmod), bn.nspname, COALESCE(be.typname, bt.typname), \
                cn.nspname, cl.collname, COALESCE(pg_get_expr(t.typdefaultbin, 0), t.typdefault), t.typnotnull, \
                obj_description(t.oid, 'pg_type') \
         FROM pg_type t \
         JOIN pg_namespace n ON n.oid = t.typnamespace \
         JOIN pg_type bt ON bt.oid = t.typbasetype \
         LEFT JOIN pg_type be ON be.typarray = bt.oid \
         LEFT JOIN pg_namespace bn ON bn.oid = COALESCE(be.typnamespace, bt.typnamespace) \
         LEFT JOIN pg_collation cl ON cl.oid = t.typcollation AND t.typcollation <> bt.typcollation \
         LEFT JOIN pg_namespace cn ON cn.oid = cl.collnamespace \
         WHERE t.typtype = 'd' AND {USER_SCHEMA} AND {owned_type} ORDER BY 1, 2",
        owned_type = not_owned_by_extension("pg_type", "t.oid")
    );
    for row in run(conn, what, &domains)? {
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let domain = Domain {
            name: name.clone(),
            base_type: text(&row, 2, what)?,
            base_ref: user_type(&row, 3, 4),
            collation: qual_name(&row, 5, 6),
            default: row.get(7).cloned().flatten(),
            default_functions: Vec::new(),
            not_null: text(&row, 8, what)? == "t",
            constraints: Vec::new(),
            comment: row.get(9).cloned().flatten(),
        };
        model.domains.insert(name, domain);
    }
    if model.domains.is_empty() {
        return Ok(());
    }
    // Check constraints only: a domain's `NOT NULL` (a constraint of its own since Postgres 17) is
    // `typnotnull`.
    let constraints = format!(
        "SELECT n.nspname, t.typname, co.conname, pg_get_constraintdef(co.oid), co.convalidated, obj_description(co.oid, 'pg_constraint') \
         FROM pg_constraint co \
         JOIN pg_type t ON t.oid = co.contypid \
         JOIN pg_namespace n ON n.oid = t.typnamespace \
         WHERE co.contype = 'c' AND t.typtype = 'd' AND {USER_SCHEMA} AND {owned_constraint} ORDER BY 1, 2, 3",
        owned_constraint = not_owned_by_extension("pg_constraint", "co.oid")
    );
    let what = "domain constraints";
    for row in run(conn, what, &constraints)? {
        let domain = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let constraint = DomainConstraint {
            name: text(&row, 2, what)?,
            definition: text(&row, 3, what)?,
            validated: text(&row, 4, what)? == "t",
            comment: row.get(5).cloned().flatten(),
            functions: Vec::new(),
        };
        if let Some(d) = model.domains.get_mut(&domain) {
            d.constraints.push(constraint);
        }
    }
    // By name in byte order, whatever the server's collation.
    for d in model.domains.values_mut() {
        d.constraints.sort_by(|x, y| x.name.cmp(&y.name));
    }
    Ok(())
}

/// Composite types made with `CREATE TYPE ... AS`: their relation is of kind `c`, where a table's
/// row type has the table's.
fn inspect_composites(conn: &mut Conn, model: &mut Model) -> Result<()> {
    let what = "composite types";
    let composites = format!(
        "SELECT n.nspname, t.typname, obj_description(t.oid, 'pg_type') \
         FROM pg_type t \
         JOIN pg_namespace n ON n.oid = t.typnamespace \
         JOIN pg_class c ON c.oid = t.typrelid \
         WHERE t.typtype = 'c' AND c.relkind = 'c' AND {USER_SCHEMA} AND {owned_type} ORDER BY 1, 2",
        owned_type = not_owned_by_extension("pg_type", "t.oid")
    );
    for row in run(conn, what, &composites)? {
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        model.composites.insert(name.clone(), Composite { name, attributes: Vec::new(), comment: row.get(2).cloned().flatten() });
    }
    if model.composites.is_empty() {
        return Ok(());
    }
    let what = "composite type attributes";
    let attributes = format!(
        "SELECT n.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod), tn.nspname, COALESCE(e.typname, t.typname), \
                cn.nspname, cl.collname, col_description(a.attrelid, a.attnum) \
         FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_type t ON t.oid = a.atttypid \
         LEFT JOIN pg_type e ON e.typarray = a.atttypid \
         LEFT JOIN pg_namespace tn ON tn.oid = COALESCE(e.typnamespace, t.typnamespace) \
         LEFT JOIN pg_collation cl ON cl.oid = a.attcollation AND a.attcollation <> t.typcollation \
         LEFT JOIN pg_namespace cn ON cn.oid = cl.collnamespace \
         WHERE c.relkind = 'c' AND a.attnum > 0 AND NOT a.attisdropped AND {USER_SCHEMA} AND {owned_class} \
         ORDER BY 1, 2, a.attnum",
        owned_class = not_owned_by_extension("pg_class", "c.oid")
    );
    for row in run(conn, what, &attributes)? {
        let composite = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let attribute = Attribute {
            name: text(&row, 2, what)?,
            type_name: text(&row, 3, what)?,
            type_ref: user_type(&row, 4, 5),
            collation: qual_name(&row, 6, 7),
            comment: row.get(8).cloned().flatten(),
        };
        if let Some(c) = model.composites.get_mut(&composite) {
            c.attributes.push(attribute);
        }
    }
    Ok(())
}

/// The name in columns `schema` and `name` of `row`, when both are set.
fn qual_name(row: &Row, schema: usize, name: usize) -> Option<QualName> {
    Some(QualName::new(row.get(schema).cloned().flatten()?, row.get(name).cloned().flatten()?))
}

/// The elements of an `int2vector` as the server prints it (`1 2`), as text.
fn int_vector(printed: &str) -> impl Iterator<Item = String> + '_ {
    printed.trim_start_matches('{').trim_end_matches('}').split([',', ' ']).filter(|n| !n.is_empty()).map(str::to_owned)
}

/// A table row's `unlogged`, sorted `reloptions` and replica identity (columns 7, 8 and 9-10).
fn table_attributes(row: &Row) -> (bool, Vec<String>, ReplicaIdentity) {
    let unlogged = row.get(7).cloned().flatten().as_deref() == Some("u");
    let mut reloptions = row.get(8).cloned().flatten().map(|printed| text_array(&printed)).unwrap_or_default();
    reloptions.sort();
    let replica_identity = match row.get(9).cloned().flatten().as_deref() {
        Some("n") => ReplicaIdentity::Nothing,
        Some("f") => ReplicaIdentity::Full,
        Some("i") => match row.get(10).cloned().flatten() {
            Some(index) => ReplicaIdentity::Index(index),
            None => ReplicaIdentity::Default,
        },
        _ => ReplicaIdentity::Default,
    };
    (unlogged, reloptions, replica_identity)
}

/// A column row's generated expression and kind (`attgenerated`, column 14), with the expression
/// from `pg_attrdef` (column 5).
fn generated_column_info(row: &Row, expression: &Option<String>) -> Option<GeneratedColumn> {
    let kind = match row.get(14).cloned().flatten().as_deref() {
        Some("s") => GeneratedKind::Stored,
        Some("v") => GeneratedKind::Virtual,
        _ => return None,
    };
    Some(GeneratedColumn { expression: expression.clone().unwrap_or_default(), kind })
}

/// A column's default. A generated column's expression lives in `pg_attrdef` too, but it is not one.
fn column_default(row: &Row) -> Option<String> {
    let expression = row.get(5).cloned().flatten();
    if generated_column_info(row, &expression).is_some() { None } else { expression }
}

/// A column row's explicit storage mode and its type's default (`attstorage`, `typstorage`;
/// columns 15 and 16), when the column differs from its type's default.
fn column_storage(row: &Row) -> Option<ColumnStorage> {
    let (attstorage, typstorage) = (row.get(15).cloned().flatten()?, row.get(16).cloned().flatten()?);
    if attstorage == typstorage {
        return None;
    }
    let mode = attstorage.chars().next().and_then(StorageMode::from_catalog)?;
    let type_default = typstorage.chars().next().and_then(StorageMode::from_catalog)?;
    Some(ColumnStorage { mode, type_default })
}

/// A column row's compression method (`attcompression`, column 17), when not the default.
fn column_compression(row: &Row) -> Option<ColumnCompression> {
    match row.get(17).cloned().flatten()?.chars().next()? {
        'p' => Some(ColumnCompression::Pglz),
        'l' => Some(ColumnCompression::Lz4),
        _ => None,
    }
}

/// The elements of a `text[]` as the server prints it (`{a,b}`, `{a="x,y"}`), unquoted. A
/// malformed literal yields what could be read: the server printed it, so it is well formed.
fn text_array(printed: &str) -> Vec<String> {
    let mut out = Vec::new();
    if printed.is_empty() {
        return out;
    }
    let rest = printed.strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap_or(printed);
    let mut chars = rest.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == ',' {
            chars.next();
            continue;
        }
        let mut item = String::new();
        if c == '"' {
            chars.next();
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => break,
                    '\\' => {
                        if let Some(escaped) = chars.next() {
                            item.push(escaped);
                        }
                    }
                    _ => item.push(ch),
                }
            }
        } else {
            while let Some(&ch) = chars.peek() {
                if ch == ',' {
                    break;
                }
                item.push(ch);
                chars.next();
            }
        }
        out.push(item);
    }
    out
}

/// The elements of an `int2[]` as the server prints it (`{1,2}`), as text.
fn int_array(printed: &str) -> impl Iterator<Item = String> + '_ {
    printed.trim_start_matches('{').trim_end_matches('}').split(',').map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned)
}

/// The column's type when it lives in a user schema: columns 6 (schema) and 7 (name).
fn type_ref(row: &Row) -> Option<QualName> {
    user_type(row, 6, 7)
}

/// The type in columns `schema` and `name` of `row` when it lives in a user schema.
fn user_type(row: &Row, schema: usize, name: usize) -> Option<QualName> {
    let q = qual_name(row, schema, name)?;
    let system = q.schema == "pg_catalog" || q.schema == "information_schema" || q.schema.starts_with("pg_");
    (!system).then_some(q)
}

/// The arguments of `nextval('<name>'::regclass)` calls in an expression as `pg_get_expr` prints
/// it, unquoted from their literals. The server always prints the `regclass` cast, so this reads
/// only its own output; `pg_depend` records the same references, and reading the expression gives
/// the same answer on both.
pub fn nextval_arguments(expr: &str) -> Vec<String> {
    const CALL: &str = "nextval('";
    let mut out = Vec::new();
    let mut rest = expr;
    while let Some(at) = rest.find(CALL) {
        rest = &rest[at + CALL.len()..];
        let mut literal = String::new();
        let mut chars = rest.char_indices().peekable();
        let mut end = None;
        while let Some((i, ch)) = chars.next() {
            if ch == '\'' {
                if chars.peek().is_some_and(|&(_, next)| next == '\'') {
                    chars.next();
                    literal.push('\'');
                    continue;
                }
                end = Some(i + 1);
                break;
            }
            literal.push(ch);
        }
        let Some(end) = end else { break };
        rest = &rest[end..];
        if rest.starts_with("::regclass") {
            out.push(literal);
        }
    }
    out
}

/// The relations `regclass` literals name, by literal. A literal that names no relation is left out.
///
/// Under inspection's search path a literal prints as its sequence's quoted schema and name, so all
/// of them are found with one query. `to_regclass`, a query for each literal, is only for what that
/// leaves (a `pg_catalog` relation, or one that is not a sequence): pgmem's reads the whole catalog,
/// which made inspection quadratic in the number of `serial` columns.
fn resolve_relations(conn: &mut Conn, literals: &BTreeSet<String>) -> Result<BTreeMap<String, QualName>> {
    let what = "column default sequences";
    let mut found = BTreeMap::new();
    if literals.is_empty() {
        return Ok(found);
    }
    let sequences = "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname), n.nspname, c.relname \
                     FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'S'";
    for row in run(conn, what, sequences)? {
        let printed = text(&row, 0, what)?;
        if literals.contains(&printed) {
            found.insert(printed, QualName::new(text(&row, 1, what)?, text(&row, 2, what)?));
        }
    }
    for literal in literals {
        if !found.contains_key(literal)
            && let Some(name) = resolve_relation(conn, literal)?
        {
            found.insert(literal.clone(), name);
        }
    }
    Ok(found)
}

/// The relation a `regclass` literal names, resolved by the server with inspection's search path,
/// where `regclass` output names every user relation with its schema.
///
/// A literal that resolves to nothing is also tried in `public`: on Postgres that never matches an
/// unqualified literal (it is a `pg_catalog` relation, which the first lookup finds).
fn resolve_relation(conn: &mut Conn, literal: &str) -> Result<Option<QualName>> {
    let found = lookup_relation(conn, literal)?;
    if found.is_some() || !is_unqualified(literal) {
        return Ok(found);
    }
    lookup_relation(conn, &format!("public.{literal}"))
}

fn lookup_relation(conn: &mut Conn, literal: &str) -> Result<Option<QualName>> {
    let sql = format!(
        "SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.oid = to_regclass({})",
        quote_literal(literal)
    );
    let rows = run(conn, "column default sequences", &sql)?;
    Ok(match rows.first() {
        Some(row) => Some(QualName::new(text(row, 0, "column default sequences")?, text(row, 1, "column default sequences")?)),
        None => None,
    })
}

/// Whether a relation name as `regclass` prints it has no schema: no `.` outside double quotes.
fn is_unqualified(name: &str) -> bool {
    let mut quoted = false;
    for ch in name.chars() {
        match ch {
            '"' => quoted = !quoted,
            '.' if !quoted => return false,
            _ => {}
        }
    }
    true
}

fn number(row: &Row, column: usize, what: &'static str) -> Result<i64> {
    let value = text(row, column, what)?;
    value.parse().map_err(|_| Error::Number { what, column, value })
}

fn run(conn: &mut Conn, what: &'static str, sql: &str) -> Result<Vec<Row>> {
    conn.query(sql).map_err(|source| Error::Query { what, source })
}

fn text(row: &Row, column: usize, what: &'static str) -> Result<String> {
    row.get(column).cloned().flatten().ok_or(Error::Null { what, column })
}

#[cfg(test)]
mod tests {
    use super::{CheckOption, ViewOptions, int_array, int_vector, is_unqualified, nextval_arguments, text_array, view_options};

    #[test]
    fn view_options_are_read_from_reloptions() {
        assert_eq!(view_options(None), ViewOptions::default());
        assert_eq!(
            view_options(Some("{security_barrier=true,security_invoker=true,check_option=local}")),
            ViewOptions { security_barrier: true, security_invoker: true, check_option: Some(CheckOption::Local) }
        );
        assert_eq!(
            view_options(Some("{security_barrier=false,check_option=cascaded}")),
            ViewOptions { security_barrier: false, security_invoker: false, check_option: Some(CheckOption::Cascaded) }
        );
        assert_eq!(view_options(Some("{unknown=x}")), ViewOptions::default());
    }

    #[test]
    fn qualified_names_are_told_apart() {
        assert!(is_unqualified("t_id_seq"));
        assert!(is_unqualified("\"a.b\""));
        assert!(!is_unqualified("app.counter"));
        assert!(!is_unqualified("\"App\".\"It's\""));
    }

    #[test]
    fn int_arrays_are_read_as_printed() {
        assert_eq!(int_array("{1,2}").collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(int_array("{3}").collect::<Vec<_>>(), ["3"]);
        assert!(int_array("{}").next().is_none());
        assert!(int_array("").next().is_none());
    }

    #[test]
    fn text_arrays_are_read_as_printed() {
        assert_eq!(text_array("{}"), Vec::<String>::new());
        assert_eq!(text_array("{fillfactor=70,autovacuum_enabled=false}"), ["fillfactor=70", "autovacuum_enabled=false"]);
        assert_eq!(text_array(r#"{"a,b=c\"d",fillfactor=70}"#), ["a,b=c\"d", "fillfactor=70"]);
        assert_eq!(text_array(""), Vec::<String>::new());
    }

    #[test]
    fn int_vectors_are_read_as_printed() {
        assert_eq!(int_vector("2 3").collect::<Vec<_>>(), ["2", "3"]);
        assert_eq!(int_vector("0").collect::<Vec<_>>(), ["0"]);
        assert_eq!(int_vector("{1,2}").collect::<Vec<_>>(), ["1", "2"]);
        assert!(int_vector("").next().is_none());
    }

    #[test]
    fn nextval_arguments_are_read_from_printed_defaults() {
        assert_eq!(nextval_arguments("nextval('t_id_seq'::regclass)"), ["t_id_seq"]);
        assert_eq!(nextval_arguments("(nextval('\"App\".\"It''s\"'::regclass) * 2)"), ["\"App\".\"It's\""]);
        assert_eq!(nextval_arguments("(nextval('a'::regclass) + nextval('b.c'::regclass))"), ["a", "b.c"]);
        assert!(nextval_arguments("'nextval(''x''::regclass)'::text").is_empty());
        assert!(nextval_arguments("42").is_empty());
        assert!(nextval_arguments("nextval('unterminated").is_empty());
    }
}
