//! Rename hints (`-- pgmig:rename`, see [`pgmig_diff::rename`]): reading them from desired-state
//! files, and diffing with them.
//!
//! A hint is file-level: it may stand anywhere in a file of a [`crate::Source::Sql`] (or
//! the output of a [`crate::Source::Command`]), above a statement or between statements, and is read before anything is executed, so a malformed one is
//! an error at its line ([`Error::Directive`]) in `schema validate` too. A hint in a migration file
//! has no effect (migrations are the history, not a desired state).
//!
//! # Diffing with hints
//!
//! The hints that apply to the current and the desired model ([`pgmig_diff::resolve`]) are
//! planned as renames, first. The rest of the diff is made against the current schema as it is
//! once they ran, so what a rename changes (an index definition naming the column, a foreign key
//! naming the table) is what the server prints and not something pgmig patches. That schema is
//! made by running the renames on a copy of the current model in a shadow database, built the way
//! `--verify` builds its copy ([`crate::verify::Current::Model`]): objects pgmig does not model
//! (policies, triggers, ...) are not in it, and a statement that needs one fails with
//! [`Error::RenameSetup`]. Without a hint that applies nothing is copied and the diff is as without
//! hints.

use std::path::{Path, PathBuf};

use pgmig_diff::{Change, ColumnOrderWarning, Rename, Suggestion, column_order_warnings, resolve, suggest};
use pgmig_model::{Model, QualName, UserCast};
use serde::{Deserialize, Serialize};

use crate::{
    Cast, CastFrom, Error, Loaded, Options, Result, ShadowSpec, cast_between, diff, files, inspect, plan, source::Prepared, verify,
};

/// A rename hint in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hint {
    pub rename: Rename,
    pub path: PathBuf,
    pub pos: pgmig_sql::Pos,
}

/// A hint that did not apply, and why. Not an error: a hint can stay in the files after it ran.
/// Serialized as `{"directive", "file", "line", "column", "reason"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnusedHint {
    /// The hint as written: `-- pgmig:rename table public.old new`.
    pub directive: String,
    pub file: PathBuf,
    pub line: u32,
    pub column: u32,
    pub reason: String,
}

impl std::fmt::Display for UnusedHint {
    /// `schema.sql:3:1: unused rename hint `-- pgmig:rename table public.a b`: ...`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}: unused rename hint `{}`: {}", self.file.display(), self.line, self.column, self.directive, self.reason)
    }
}

/// The rename hints of the files, in file and line order. A hint with arguments that do not parse
/// is an [`Error::Directive`].
pub(crate) fn collect(files: &[files::Loaded]) -> Result<Vec<Hint>> {
    let mut out = Vec::new();
    for f in files {
        collect_file(&f.path, &f.file, &mut out)?;
    }
    Ok(out)
}

fn collect_file(path: &Path, file: &pgmig_sql::File, out: &mut Vec<Hint>) -> Result<()> {
    let all = file.directives.iter().chain(file.statements.iter().flat_map(|s| &s.directives));
    let mut found: Vec<&pgmig_sql::Directive> = all.filter(|d| d.name == "rename").collect();
    found.sort_by_key(|d| d.pos);
    for d in found {
        let rename = pgmig_diff::rename::parse(&d.args).map_err(|message| Error::Directive {
            path: path.to_owned(),
            pos: d.pos,
            message: format!("pgmig:rename: {message}"),
        })?;
        out.push(Hint { rename, path: path.to_owned(), pos: d.pos });
    }
    Ok(())
}

/// The rename hints in SQL text, in line order; errors name `label` as the file. For SQL that is
/// not loaded as a [`crate::Source`] (the diff corpus).
pub fn rename_hints(label: &Path, text: &str) -> Result<Vec<Rename>> {
    let file = pgmig_sql::split(text).map_err(|source| Error::Split { path: label.to_owned(), source })?;
    let mut out = Vec::new();
    collect_file(label, &file, &mut out)?;
    Ok(out.into_iter().map(|h| h.rename).collect())
}

/// What a diff with hints found.
pub(crate) struct Hinted {
    /// The changes: the hinted renames, then the diff of what is left.
    pub changes: Vec<Change>,
    /// Hints to write for drops and adds that look like renames.
    pub suggestions: Vec<Suggestion>,
    /// Hints that did not apply.
    pub unused: Vec<UnusedHint>,
    /// Tables whose desired column order differs (not planned).
    pub warnings: Vec<ColumnOrderWarning>,
    /// The desired state the diff was made with: `b` with the views the current state already has
    /// as its server prints them ([`crate::same_views`]), unless `b` is a database's, and with the names of
    /// `NOT NULL` constraints the plan can give ([`pgmig_diff::with_reachable_names`]).
    pub to: Model,
    /// The desired state as its own server prints it, unmanaged objects included, with the names of
    /// [`Hinted::to`]: what the plan makes in another database of that server (`--verify`).
    pub desired: Model,
    /// Views planned as changed because they could not be compared.
    pub uncompared: Vec<crate::UncomparedView>,
}

/// Where the desired state comes from, for diffing again once the current one has been copied.
pub(crate) struct Desired<'a> {
    pub source: &'a Prepared,
    /// Its model, unmanaged objects included.
    pub full: &'a Model,
    pub shadow: &'a ShadowSpec,
    pub opts: &'a Options,
}

/// The changes that turn `a` into `b` (with casts, asked of `loaded`, the connection holding `b`'s
/// schema), applying the hints that apply. `loaded` is kept when no hint applies. `current` is what a copy of `a` is made from: `a` and
/// what it needs ([`crate::clean::with_needs`]).
pub(crate) fn diff_hinted(current: &Model, a: Model, b: &Model, loaded: Loaded, desired: &Desired, hints: &[Hint]) -> Result<Hinted> {
    let renames: Vec<Rename> = hints.iter().map(|h| h.rename.clone()).collect();
    let resolution = resolve(&a, b, &renames);
    let mut a = a;
    let mut renamed = Vec::new();
    let mut renamed_full = None;
    let read_from = loaded.read_from();
    let mut loaded = Some(loaded);
    if !resolution.applied.is_empty() {
        renamed = resolution.applied.iter().map(|(_, c)| c.clone()).collect();
        // A real Postgres shadow holds one database at a time: `b`'s goes before the copy is made.
        // It comes back if a type change needs the server's answer about its cast.
        loaded = None;
        renamed_full = Some(renamed_copy(current, &renamed, desired.shadow)?);
        // The copy is made with the names `current` has, also when they are not compared: a new column's may meet one.
        let compared = a.names_not_null;
        a = renamed_full.as_ref().map_or(a, |m| desired.opts.managed(m));
        a.names_not_null &= compared;
    }
    let from = renamed_full.as_ref().unwrap_or(current);
    let printed = b;
    let same = crate::same_views::same_views_in(read_from, from, desired.full, b, desired.shadow)?;
    let b = &same.to;
    let mut reopen_failed = None;
    let mut probe = |from: &CastFrom, to: &str| {
        if loaded.is_none() {
            match desired.source.open(desired.shadow) {
                Ok((_, l)) => loaded = Some(l),
                Err(e) => {
                    reopen_failed = Some(e);
                    return Cast::Explicit;
                }
            }
        }
        cast_between(loaded.as_mut().expect("opened above").conn(), from, to)
    };
    let diffed = pgmig_diff::add_casts(diff(&a, b), &a, b, &mut probe);
    if let Some(e) = reopen_failed {
        return Err(e);
    }
    let warnings = column_order_warnings(&a, b);
    let mut changes = renamed;
    changes.extend(diffed);
    let suggestions = suggest(&changes, &a);
    let unused = resolution
        .unused
        .into_iter()
        .map(|(i, reason)| {
            let h = &hints[i];
            UnusedHint { directive: h.rename.directive(), file: h.path.clone(), line: h.pos.line, column: h.pos.col, reason }
        })
        .collect();
    let to = pgmig_diff::with_reachable_names(&a, b);
    let desired = with_names_of(desired.full, &pgmig_diff::with_reachable_names(&a, printed));
    Ok(Hinted { changes, suggestions, unused, warnings, to, desired, uncompared: same.uncompared })
}

/// `full` with what [`pgmig_diff::with_reachable_names`] changed in `named`, its managed objects: the names are
/// worked out from those alone, as the plan's are.
pub(crate) fn with_names_of(full: &Model, named: &Model) -> Model {
    let mut out = Model { names_not_null: named.names_not_null, ..full.clone() };
    for (name, from) in &named.tables {
        let Some(t) = out.tables.get_mut(name) else { continue };
        t.kept_not_null.clone_from(&from.kept_not_null);
        for c in &mut t.columns {
            if let Some(from) = from.column(&c.name) {
                c.not_null_name.clone_from(&from.not_null_name);
            }
        }
    }
    out
}

/// `current` after `renames` ran on a copy of it in a fresh shadow database, as the catalog of that
/// copy says (the model is not patched: the server prints what a rename also changes). The copy lacks
/// `current`'s casts, which are not managed, so those are carried over under the types' new names.
pub fn renamed_copy(current: &Model, renames: &[Change], shadow: &ShadowSpec) -> Result<Model> {
    let mut sh = shadow.open()?;
    let setup = |statement: &str, source| Error::RenameSetup { statement: statement.to_owned(), source };
    verify::recreate(sh.conn(), current).map_err(|e| match e {
        Error::VerifySetup { statement, source } => setup(&statement, source),
        e => e,
    })?;
    for statement in plan(renames)?.statements {
        sh.conn().batch(&statement).map_err(|source| setup(&statement, source))?;
    }
    let mut renamed = inspect(sh.conn())?;
    // The copy's server may name `NOT NULL` constraints that the target's does not.
    renamed.names_not_null &= current.names_not_null;
    // The copy has no `INHERITS`, so what that keeps from being renamed is not seen there.
    for t in current.tables.values().filter(|t| !t.kept_not_null.is_empty()) {
        let (mut table, mut columns) = (t.name.clone(), t.kept_not_null.clone());
        for c in renames {
            match c {
                Change::RenameTable { from, to } if *from == table => table.name.clone_from(to),
                Change::RenameColumn { table: of, from, to } if *of == table && columns.remove(from) => {
                    columns.insert(to.clone());
                }
                _ => {}
            }
        }
        if let Some(copy) = renamed.tables.get_mut(&table) {
            copy.kept_not_null = columns;
        }
    }
    let after = |table: &QualName| {
        renames.iter().fold(table.clone(), |at, c| match c {
            Change::RenameTable { from, to } if *from == at => QualName::new(at.schema, to.clone()),
            _ => at,
        })
    };
    for t in current.tables.values().filter(|t| !t.children.is_empty()) {
        if let Some(copy) = renamed.tables.get_mut(&after(&t.name)) {
            copy.children = t.children.iter().map(after).collect();
        }
    }
    renamed.casts.extend(
        current.casts.iter().map(|c| UserCast { source: renamed_type(&c.source, renames), target: renamed_type(&c.target, renames) }),
    );
    Ok(renamed)
}

/// The printed name of the type `name` after `renames` ran.
fn renamed_type(name: &str, renames: &[Change]) -> String {
    let (element, array) = name.strip_suffix("[]").map_or((name, ""), |e| (e, "[]"));
    let mut element = element.to_owned();
    for change in renames {
        // A table's name is its row type's too.
        if let Change::RenameEnum { from, to }
        | Change::RenameDomain { from, to }
        | Change::RenameCompositeType { from, to }
        | Change::RenameTable { from, to } = change
            && from.to_string() == element
        {
            element = QualName::new(from.schema.clone(), to.clone()).to_string();
        }
    }
    format!("{element}{array}")
}

/// What the hints say about `after` (a model of the current state), compared with `to`: the
/// renames that apply, and a copy of `full` once they ran, if any does. Used where a plan is checked against the desired
/// state (`--verify`): a plan that leaves a rename out (the policy skips `rename_table`, say)
/// leaves it to find again.
pub(crate) fn renamed_state(
    full: &Model,
    after: &Model,
    to: &Model,
    renames: &[Rename],
    shadow: &ShadowSpec,
) -> Result<(Vec<Change>, Option<Model>)> {
    let resolution = resolve(after, to, renames);
    if resolution.applied.is_empty() {
        return Ok((Vec::new(), None));
    }
    let changes: Vec<Change> = resolution.applied.into_iter().map(|(_, c)| c).collect();
    let copied = crate::clean::with_needs(full, after);
    let renamed = renamed_copy(&copied, &changes, shadow)?;
    Ok((changes, Some(renamed)))
}
