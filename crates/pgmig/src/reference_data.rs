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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pgmig_diff::{Change, DataSync, Rename, Rows, WantedRows, diff_rows};
use pgmig_model::{Model, QualName, quote_ident};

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
                out.insert(name.clone(), read(conn, name, columns)?);
            }
        }
    }
    Ok(CurrentRows(out))
}

fn read(conn: &mut Conn, table: &QualName, columns: Vec<String>) -> Result<Rows> {
    if columns.is_empty() {
        return Ok(Rows::default());
    }
    // One simple-protocol batch is one transaction, so the settings end with it.
    let settings: Vec<String> = SETTINGS.iter().map(|(name, value)| format!("set_config('{name}', '{value}', true)")).collect();
    let names: Vec<String> = columns.iter().map(|c| quote_ident(c)).collect();
    let mut rows = conn.query(&format!("SELECT {}; SELECT {} FROM {table}", settings.join(", "), names.join(", ")))?;
    // The first row is the settings'.
    rows.drain(..1.min(rows.len()));
    Ok(Rows { columns, rows })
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

/// The changes that give the declared tables their rows. `changes` are the other changes of the plan:
/// the renames among them say what the current rows' table and columns will be called. `full` is
/// the whole desired state, since a foreign key pgmig does not manage orders rows too.
pub(crate) fn changes(wanted: &Wanted, current: CurrentRows, changes: &[Change], full: &Model) -> Result<Vec<Change>> {
    let current = renamed(current.0, changes);
    diff_rows(&wanted.rows, &current, full).map_err(|(i, message)| wanted.declared[i].error(message))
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
    self::changes(&wanted, rows, changes, &full)
}
