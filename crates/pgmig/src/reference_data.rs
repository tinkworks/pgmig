//! Reference data (`-- pgmig:data`, see [`pgmig_diff::rows`]): reading the directives from
//! desired-state files, and the rows of the declared tables from both sides of a diff.
//!
//! Like a rename hint, a directive is file-level: it may stand anywhere in a file of a
//! [`crate::Source::Sql`] (or the output of a [`crate::Source::Command`]), is read before anything is
//! executed and does nothing in a migration. The declared rows are what the desired-state SQL leaves in
//! the table in the shadow database; the current ones are read from the target, or from the replayed
//! migrations. No table is read without a directive.
//!
//! Values are compared as the server prints them, so both sides are read with the same settings
//! ([`SETTINGS`]). A plan shows the declared values, so a desired state with a statement marked
//! `-- pgmig:sensitive` cannot declare rows: which of them came from it is not known.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pgmig_diff::{Change, DataSync, EnumColumnUse, Rename, Rows, WantedRows, diff_rows};
use pgmig_model::{Model, QualName, quote_ident, quote_literal};

use crate::{Conn, Error, Options, Result, files};

/// What the text form of a value depends on, set for one query only. `row_security = off` makes a
/// table whose policies would hide rows an error, not a table that lacks them.
const SETTINGS: &[(&str, &str)] = &[
    ("search_path", "pg_catalog"),
    ("datestyle", "ISO, MDY"),
    ("intervalstyle", "postgres"),
    ("timezone", "UTC"),
    ("bytea_output", "hex"),
    ("extra_float_digits", "1"),
    ("row_security", "off"),
];

/// A `-- pgmig:data` directive in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredData {
    pub sync: DataSync,
    pub path: PathBuf,
    pub pos: pgmig_sql::Pos,
}

impl DeclaredData {
    fn error(&self, message: impl std::fmt::Display) -> Error {
        Error::Directive { path: self.path.clone(), pos: self.pos, message: format!("pgmig:data: {message}") }
    }
}

/// The data directives in SQL text, in line order; errors name `label` as the file. For SQL that is
/// not loaded as a [`crate::Source`] (the diff corpus).
pub fn declared_data(label: &Path, text: &str) -> Result<Vec<DeclaredData>> {
    let file = pgmig_sql::split(text).map_err(|source| Error::Split { path: label.to_owned(), source })?;
    collect(&[files::Loaded { path: label.to_owned(), file }])
}

/// The data directives of the files, in file and line order.
pub(crate) fn collect(files: &[files::Loaded]) -> Result<Vec<DeclaredData>> {
    let mut out = Vec::new();
    for f in files {
        let all = f.file.directives.iter().chain(f.file.statements.iter().flat_map(|s| &s.directives));
        let mut found: Vec<&pgmig_sql::Directive> = all.filter(|d| d.name == "data").collect();
        found.sort_by_key(|d| d.pos);
        for d in found {
            let sync = pgmig_diff::rows::parse(&d.args).map_err(|message| Error::Directive {
                path: f.path.clone(),
                pos: d.pos,
                message: format!("pgmig:data: {message}"),
            })?;
            out.push(DeclaredData { sync, path: f.path.clone(), pos: d.pos });
        }
    }
    Ok(out)
}

/// Refuse directives that cannot be used together, or with a sensitive statement in the desired state.
pub(crate) fn check(declared: &[DeclaredData], sensitive: bool) -> Result<()> {
    if let (Some(d), true) = (declared.first(), sensitive) {
        return Err(d.error(
            "a plan shows the declared rows, and the desired state has a statement marked `-- pgmig:sensitive`, \
             whose values could be among them: keep one or the other",
        ));
    }
    for (i, d) in declared.iter().enumerate() {
        if let Some(first) = declared[..i].iter().find(|f| f.sync.table == d.sync.table) {
            return Err(d.error(format!("{} is already declared at {}:{}", d.sync.table, first.path.display(), first.pos)));
        }
    }
    Ok(())
}

/// The rows of the current state's tables, by the names they have there.
#[derive(Debug, Default)]
pub(crate) struct CurrentRows(BTreeMap<QualName, Rows>);

/// Read the tables of `current` (the model `conn` holds) that `declared` names, by their desired name
/// or the one a rename hint gives them.
pub(crate) fn read_current<'a>(
    conn: &mut Conn,
    current: &Model,
    declared: &[DeclaredData],
    hints: impl Iterator<Item = &'a Rename> + Clone,
) -> Result<CurrentRows> {
    let mut out = BTreeMap::new();
    for d in declared {
        let renamed = hints.clone().filter_map(|r| match r {
            Rename::Table { from, to } if from.schema == d.sync.table.schema && *to == d.sync.table.name => Some(from),
            _ => None,
        });
        for name in renamed.chain([&d.sync.table]) {
            let Some(table) = current.tables.get(name) else { continue };
            // A partition's own model lacks its parent's columns, and it cannot be declared.
            if table.partition_of.is_none() && !out.contains_key(name) {
                let columns = table.columns.iter().map(|c| c.name.clone()).collect();
                let rows =
                    if table.partition_key.is_some() { read_partitioned(conn, current, name, columns) } else { read(conn, name, columns) };
                out.insert(name.clone(), rows?);
            }
        }
    }
    Ok(CurrentRows(out))
}

fn read(conn: &mut Conn, table: &QualName, columns: Vec<String>) -> Result<Rows> {
    if columns.is_empty() {
        return Ok(Rows::default());
    }
    let names: Vec<String> = columns.iter().map(|c| quote_ident(c)).collect();
    let rows = query(conn, &format!("SELECT {} FROM {table}", names.join(", ")))?;
    Ok(Rows { columns, rows, partitions: Vec::new() })
}

/// [`read`] a partitioned table of `current`, with the partitions each row is in.
fn read_partitioned(conn: &mut Conn, current: &Model, table: &QualName, columns: Vec<String>) -> Result<Rows> {
    if columns.is_empty() {
        return Ok(Rows::default());
    }
    let names: Vec<String> = columns.iter().map(|c| format!("r.{}", quote_ident(c))).collect();
    let mut rows = query(
        conn,
        &format!(
            "SELECT {}, n.nspname, c.relname FROM {table} r JOIN pg_catalog.pg_class c ON c.oid = r.tableoid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace",
            names.join(", ")
        ),
    )?;
    let within = |row: &mut pgmig_diff::rows::Row| {
        let mut name = row.split_off(columns.len()).into_iter().flatten();
        let leaf = QualName::new(name.next().unwrap_or_default(), name.next().unwrap_or_default());
        let above: Vec<QualName> = current.partition_ancestors(&leaf).into_iter().map(|t| t.name.clone()).collect();
        std::iter::once(leaf).chain(above).filter(|t| t != table).collect()
    };
    let partitions = rows.iter_mut().map(within).collect();
    Ok(Rows { columns, rows, partitions })
}

/// The rows of the query `sql`, printed with [`SETTINGS`].
fn query(conn: &mut Conn, sql: &str) -> Result<Vec<pgmig_diff::rows::Row>> {
    // One simple-protocol batch is one transaction, so the settings end with it.
    let settings: Vec<String> = SETTINGS.iter().map(|(name, value)| format!("set_config('{name}', '{value}', true)")).collect();
    let mut rows = conn.query(&format!("SELECT {}; {sql}", settings.join(", ")))?;
    // The first row is the settings'.
    rows.drain(..1.min(rows.len()));
    Ok(rows)
}

/// The declared tables that the options manage, with their rows.
#[derive(Debug, Default)]
pub(crate) struct Wanted {
    rows: Vec<WantedRows>,
    /// The directive of each.
    declared: Vec<DeclaredData>,
}

/// Read the declared rows from `conn`, which holds the desired state `full`. A directive for a table
/// `opts` leaves out does nothing.
pub(crate) fn read_wanted(conn: &mut Conn, full: &Model, declared: &[DeclaredData], opts: &Options) -> Result<Wanted> {
    let mut out = Wanted::default();
    if declared.is_empty() {
        return Ok(out);
    }
    let managed = opts.managed(full);
    for d in declared {
        let table = full.tables.get(&d.sync.table).ok_or_else(|| d.error(format!("the desired state has no table {}", d.sync.table)))?;
        let mut wanted = d.sync.resolve(table).map_err(|m| d.error(m))?;
        if managed.tables.contains_key(&d.sync.table) {
            wanted.rows = read(conn, &wanted.table, wanted.rows.columns)?;
            out.rows.push(wanted);
            out.declared.push(d.clone());
        }
    }
    Ok(out)
}

impl Wanted {
    /// Leave out the tables whose current rows lack a key column, which cannot be compared: for a
    /// diff that reports the missing column itself.
    pub(crate) fn retain_comparable(&mut self, current: &CurrentRows) {
        let comparable = |w: &WantedRows| {
            current.0.get(&w.table).is_none_or(|rows| rows.rows.is_empty() || w.key.iter().all(|c| rows.columns.contains(c)))
        };
        let (rows, declared) = (std::mem::take(&mut self.rows), std::mem::take(&mut self.declared));
        (self.rows, self.declared) = rows.into_iter().zip(declared).filter(|(w, _)| comparable(w)).unzip();
    }
}

/// What [`changes`] found.
pub(crate) struct RowChanges {
    pub(crate) changes: Vec<Change>,
    /// The enums that lose a value a current row of a declared table holds, with the error for it.
    held: Vec<(QualName, Error)>,
}

impl RowChanges {
    /// Refuse a plan that recreates an enum without a value the rows still hold: the recreation
    /// checks for them before any row changes. `planned` is what the policy left of the changes.
    pub(crate) fn check_held(self, planned: &[Change]) -> Result<()> {
        let recreated = |name: &QualName| planned.iter().any(|c| matches!(c, Change::RecreateEnum { name: n, .. } if n == name));
        self.held.into_iter().find(|(name, _)| recreated(name)).map_or(Ok(()), |(_, e)| Err(e))
    }
}

/// The changes that give the declared tables their rows. `changes` are the other changes of the plan:
/// the renames among them say what the current rows' table, columns and enum values will be called.
/// `full` is the whole desired state, since a foreign key pgmig does not manage orders rows too. `leaving` are
/// the partitions that the plan takes from their tables, whose rows go with them ([`Options::leaving_partitions`]).
pub(crate) fn changes(
    wanted: &Wanted,
    current: CurrentRows,
    changes: &[Change],
    full: &Model,
    leaving: &BTreeSet<QualName>,
) -> Result<RowChanges> {
    let mut current = renamed(current.0, changes);
    rename_enum_values(&mut current, changes, full);
    let held = held_values(wanted, &current, changes);
    let changes = diff_rows(&wanted.rows, &current, full, changes, leaving).map_err(|(i, message)| wanted.declared[i].error(message))?;
    Ok(RowChanges { changes, held })
}

/// Give the current rows the enum values they have once the plan's `RENAME VALUE`s ran. Tables and
/// columns have their desired names by now.
fn rename_enum_values(rows: &mut BTreeMap<QualName, Rows>, changes: &[Change], full: &Model) {
    for change in changes {
        let Change::RenameEnumValue { name, from, to } = change else { continue };
        for (table, r) in &mut *rows {
            for (i, column) in r.columns.iter().enumerate() {
                // A column that changes to the enum holds no value of it yet.
                let converted =
                    changes.iter().any(|c| matches!(c, Change::AlterColumnType { table: t, column: n, .. } if t == table && n == column));
                let Some((_, array)) = enum_of(full, table, column).filter(|(e, _)| e == name && !converted) else { continue };
                let new = |label: &str| if label == from { to.clone() } else { label.to_owned() };
                for v in r.rows.iter_mut().filter_map(|row| row[i].as_mut()) {
                    *v = if array { map_array(v, new) } else { new(v) };
                }
            }
        }
    }
}

/// The enum a column holds values of, itself or through domains, and whether in an array.
fn enum_of(model: &Model, table: &QualName, column: &str) -> Option<(QualName, bool)> {
    let c = model.tables.get(table)?.column(column)?;
    let (mut of, mut array) = (c.type_ref.as_ref()?, c.type_name.ends_with("[]"));
    while let Some(d) = model.domains.get(of) {
        if d.base_type.ends_with("[]") {
            // Arrays of a domain over an array are not looked into.
            if array {
                return None;
            }
            array = true;
        }
        of = d.base_ref.as_ref()?;
    }
    Some((of.clone(), array))
}

/// The current rows of declared tables that hold an enum value the plan removes.
fn held_values(wanted: &Wanted, current: &BTreeMap<QualName, Rows>, changes: &[Change]) -> Vec<(QualName, Error)> {
    let mut out = Vec::new();
    for change in changes {
        let Change::RecreateEnum { name, from, to, columns, .. } = change else { continue };
        let removed = |label: &str| from.iter().any(|l| l == label) && !to.iter().any(|l| l == label);
        for (w, d) in wanted.rows.iter().zip(&wanted.declared) {
            let Some(rows) = current.get(&w.table) else { continue };
            for col in columns.iter().filter(|c| c.table == w.table) {
                if let Some(label) = held_value(rows, col, removed) {
                    let message = format!(
                        "enum {name} loses the value {}, which a current row of {} holds in column {}, and the type changes before the \
                         rows do: first apply a desired state that keeps the value and gives no row it, then remove the value",
                        quote_literal(&label),
                        w.table,
                        quote_ident(&col.column)
                    );
                    out.push((name.clone(), d.error(message)));
                }
            }
        }
    }
    out
}

fn held_value(rows: &Rows, column: &EnumColumnUse, removed: impl Fn(&str) -> bool) -> Option<String> {
    let at = rows.columns.iter().position(|c| *c == column.column)?;
    let mut found = None;
    for v in rows.rows.iter().filter_map(|row| row[at].as_deref()) {
        let mut look = |label: &str| {
            if removed(label) {
                found.get_or_insert_with(|| label.to_owned());
            }
            label.to_owned()
        };
        if column.array {
            map_array(v, look);
        } else {
            look(v);
        }
    }
    found
}

/// An array of enum values as the server prints it, with `f` applied to each that is not NULL.
fn map_array(text: &str, mut f: impl FnMut(&str) -> String) -> String {
    // Bounds other than 1 come first, as in `[0:1]={a,b}`.
    let (bounds, body) = text.split_at(text.find('{').unwrap_or(text.len()));
    let mut out = bounds.to_owned();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        let mut label = String::new();
        match c {
            '{' | '}' | ',' => {
                out.push(c);
                continue;
            }
            '"' => {
                while let Some(c) = chars.next_if(|c| *c != '"') {
                    label.extend(if c == '\\' { chars.next() } else { Some(c) });
                }
                chars.next();
            }
            _ => {
                label.push(c);
                label.extend(std::iter::from_fn(|| chars.next_if(|c| !matches!(c, ',' | '}'))));
                if label == "NULL" {
                    out.push_str(&label);
                    continue;
                }
            }
        }
        out.push_str(&array_element(&f(&label)));
    }
    out
}

/// An element as the server prints it in an array: quoted when it could be read as something else.
fn array_element(label: &str) -> String {
    let special = |c: char| matches!(c, '"' | '\\' | '{' | '}' | ',' | ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c');
    if label.is_empty() || label.eq_ignore_ascii_case("null") || label.contains(special) {
        format!("\"{}\"", label.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        label.to_owned()
    }
}

fn renamed(mut rows: BTreeMap<QualName, Rows>, changes: &[Change]) -> BTreeMap<QualName, Rows> {
    // All at once: two tables may swap their names.
    let tables: Vec<(QualName, Option<Rows>)> = changes
        .iter()
        .filter_map(|c| match c {
            Change::RenameTable { from, to } => Some((QualName::new(from.schema.clone(), to.clone()), rows.remove(from))),
            _ => None,
        })
        .collect();
    rows.extend(tables.into_iter().filter_map(|(name, r)| Some((name, r?))));
    let new_table = |t: &mut QualName| {
        let to = changes.iter().find_map(|c| match c {
            Change::RenameTable { from, to } if from == t => Some(to),
            _ => None,
        });
        if let Some(to) = to {
            t.name.clone_from(to);
        }
    };
    rows.values_mut().flat_map(|r| &mut r.partitions).flatten().for_each(new_table);
    // A column's rename names the table as it is called afterwards.
    for (name, r) in &mut rows {
        let new_name = |old: &String| {
            changes.iter().find_map(|c| match c {
                Change::RenameColumn { table, from, to } if table == name && from == old => Some(to.clone()),
                _ => None,
            })
        };
        r.columns = r.columns.iter().map(|c| new_name(c).unwrap_or_else(|| c.clone())).collect();
    }
    rows
}

/// The changes that give the tables `declared` names in `desired` their rows, in the database
/// `current`, once `changes` (whose renames count) are made. For databases that are not a [`crate::Source`]
/// (the diff corpus).
pub fn reference_data_changes(
    declared: &[DeclaredData],
    current: &mut Conn,
    desired: &mut Conn,
    changes: &[Change],
) -> Result<Vec<Change>> {
    check(declared, false)?;
    let hints: Vec<Rename> = changes
        .iter()
        .filter_map(|c| match c {
            Change::RenameTable { from, to } => Some(Rename::Table { from: from.clone(), to: to.clone() }),
            _ => None,
        })
        .collect();
    let model = crate::inspect(current)?;
    let rows = read_current(current, &model, declared, hints.iter())?;
    let full = crate::inspect(desired)?;
    let wanted = read_wanted(desired, &full, declared, &Options::default())?;
    let mut found = self::changes(&wanted, rows, changes, &full, &pgmig_diff::rows::leaving_partitions(changes))?;
    let out = std::mem::take(&mut found.changes);
    found.check_held(changes)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrays_are_mapped_and_printed_as_the_server_does() {
        let map = |text: &str, to: &str| map_array(text, |l| if l == "ok" { to.to_owned() } else { l.to_owned() });
        for (text, to, want) in [
            ("{ok,no,NULL}", "fine", "{fine,no,NULL}"),
            ("{}", "fine", "{}"),
            ("[0:1]={ok,ok}", "fine", "[0:1]={fine,fine}"),
            ("{{ok,a},{b,ok}}", "c", "{{c,a},{b,c}}"),
            (r#"{ok,"a b","q\"\\","NULL",""}"#, "so so", r#"{"so so","a b","q\"\\","NULL",""}"#),
            ("{ok}", "null", r#"{"null"}"#),
            (r#"{"ok, not","{ok}"}"#, "fine", r#"{"ok, not","{ok}"}"#),
        ] {
            assert_eq!(map(text, to), want, "{text}");
        }
    }
}
