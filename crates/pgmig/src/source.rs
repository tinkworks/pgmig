//! Loading a [`Source`]: files are read, sum files checked and commands run once, before a shadow
//! database is opened, into a [`Prepared`] source that can then be executed more than once (a
//! real Postgres shadow holds one state at a time, so a diff may have to make this one again).
//!
//! # Commands
//!
//! A command is a program and its arguments, run without a shell in the current directory. Its
//! standard output is the SQL; its standard error goes where pgmig's own does, so a tool's own
//! messages are seen as it prints them and are never copied into an error. Errors name the
//! program only: arguments may hold a password.
//!
//! # Merging
//!
//! The parts of a merged source run in the order given in one shadow database, so a later part can
//! use what an earlier one made, and an object two parts make is the server's error at its line.
//! Schema dumps often set `search_path` for their own session: between parts the session's
//! settings and role go back to what they were at the start. A file two parts share runs for the first
//! only, so one whose settings a later part needs is refused.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{
    Conn, DeclaredData, Error, Loaded, MigrationDir, Model, Result, ShadowSpec, Source, exec_file_stepwise, files, hints, inspect,
    open_checked, reference_data, replay_stepwise, split_migration,
};

/// What [`Source::parse`] takes for a command: `exec:python manage.py dump_schema`.
pub(crate) const EXEC_PREFIX: &str = "exec:";

/// Undoes what a part of a merged source set for its session (`SET search_path`, `SET ROLE`).
pub(crate) const RESET_SESSION: &str = "RESET SESSION AUTHORIZATION; RESET ALL";

/// Called after each statement of a source with its file and its index there.
pub(crate) type AfterStatement<'a> = dyn FnMut(&mut Conn, &Path, &pgmig_sql::File, usize) -> Result<()> + 'a;

/// A source read from disk (or a command's output), not yet executed.
pub(crate) enum Prepared {
    Database(String),
    Shadow(Vec<Part>),
}

/// One source of a [`Prepared::Shadow`].
pub(crate) enum Part {
    Files(Vec<files::Loaded>),
    Migrations(MigrationDir),
}

impl Prepared {
    pub(crate) fn new(source: &Source) -> Result<Prepared> {
        let mut leaves = Vec::new();
        match source {
            Source::Database(dsn) => return Ok(Prepared::Database(dsn.clone())),
            Source::Merged(sources) => flatten(sources, &mut leaves)?,
            one => leaves.push(one),
        }
        let merged = leaves.len() > 1;
        let mut seen = HashSet::new();
        let mut parts = Vec::with_capacity(leaves.len());
        for (i, leaf) in leaves.into_iter().enumerate() {
            parts.push(match leaf {
                Source::Sql(path) => Part::Files(new_files(files::load_files(path)?, &mut seen)?),
                Source::Migrations(path) => Part::Migrations(open_checked(path)?),
                Source::Command(argv) => Part::Files(vec![run(argv, merged.then_some(i + 1))?]),
                Source::Database(_) | Source::Merged(_) => unreachable!("flatten leaves neither"),
            });
        }
        Ok(Prepared::Shadow(parts))
    }

    /// The rename hints of the SQL files and command output. A hint in a migration has no effect.
    pub(crate) fn hints(&self) -> Result<Vec<hints::Hint>> {
        let mut out = Vec::new();
        if let Prepared::Shadow(parts) = self {
            for part in parts {
                if let Part::Files(files) = part {
                    out.extend(hints::collect(files)?);
                }
            }
        }
        Ok(out)
    }

    /// The declared reference data of the SQL files and command output, checked against each other. A
    /// directive in a migration has no effect.
    pub(crate) fn declared_data(&self) -> Result<Vec<DeclaredData>> {
        let Prepared::Shadow(parts) = self else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for part in parts {
            if let Part::Files(files) = part {
                out.extend(reference_data::collect(files)?);
            }
        }
        if !out.is_empty() {
            reference_data::check(&out, self.has_sensitive()?)?;
        }
        Ok(out)
    }

    /// Whether a statement of any part is marked `-- pgmig:sensitive`.
    fn has_sensitive(&self) -> Result<bool> {
        let Prepared::Shadow(parts) = self else { return Ok(false) };
        for part in parts {
            let found = match part {
                Part::Files(files) => files.iter().flat_map(|f| &f.file.statements).any(pgmig_sql::Statement::is_sensitive),
                Part::Migrations(dir) => {
                    let mut found = false;
                    for f in dir.files() {
                        found |= split_migration(dir, f)?.statements.iter().any(pgmig_sql::Statement::is_sensitive);
                    }
                    found
                }
            };
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Connect to the database, or execute the parts in a fresh shadow database.
    pub(crate) fn load(&self, shadow: &ShadowSpec) -> Result<Loaded> {
        self.load_stepwise(shadow, &mut |_, _, _, _| Ok(()))
    }

    /// [`Prepared::load`], calling `after` with the file and the index of each statement of the parts
    /// that ran, inside the statement's transaction when it has one.
    pub(crate) fn load_stepwise(&self, shadow: &ShadowSpec, after: &mut AfterStatement<'_>) -> Result<Loaded> {
        let parts = match self {
            Prepared::Database(dsn) => return Ok(Loaded::Database(Conn::connect(dsn)?)),
            Prepared::Shadow(parts) => parts,
        };
        let mut sh = shadow.open()?;
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                sh.conn().batch(RESET_SESSION)?;
            }
            match part {
                Part::Files(files) => {
                    for f in files {
                        exec_file_stepwise(sh.conn(), &f.path, &f.file, &mut |conn, index| after(conn, &f.path, &f.file, index))?;
                    }
                }
                Part::Migrations(dir) => replay_stepwise(sh.conn(), dir, after)?,
            }
        }
        Ok(Loaded::Shadow(sh))
    }

    /// [`Prepared::load`], and the model it holds.
    pub(crate) fn open(&self, shadow: &ShadowSpec) -> Result<(Model, Loaded)> {
        let mut loaded = self.load(shadow)?;
        Ok((inspect(loaded.conn())?, loaded))
    }
}

/// The sources of a merge in order, nested ones in place. Refuses what cannot be merged before
/// anything is read or run.
fn flatten<'a>(sources: &'a [Source], out: &mut Vec<&'a Source>) -> Result<()> {
    if sources.is_empty() {
        return Err(Error::Options("no sources to merge: give at least one".into()));
    }
    for s in sources {
        match s {
            Source::Merged(inner) => flatten(inner, out)?,
            Source::Database(_) => {
                return Err(Error::Options(
                    "a database cannot be merged with other sources, only SQL files, migration directories and commands can \
                     (write its schema to a file with `pgmig schema inspect` and merge that)"
                        .into(),
                ));
            }
            leaf => out.push(leaf),
        }
    }
    Ok(())
}

/// The files no earlier source loaded: a file two sources name or import is executed once. One that
/// changes a session setting is refused when files of this source run after it: the setting was reset
/// with the source that ran it, so they would make their objects somewhere else without an error.
fn new_files(files: Vec<files::Loaded>, seen: &mut HashSet<PathBuf>) -> Result<Vec<files::Loaded>> {
    let mut out = Vec::with_capacity(files.len());
    let mut lost: Option<String> = None;
    for f in files {
        let canon = std::fs::canonicalize(&f.path).map_err(|source| Error::Io { path: f.path.clone(), source })?;
        if !seen.insert(canon) {
            let setting = f.file.statements.iter().find(|s| sets_session(&s.sql));
            lost = lost.or_else(|| setting.map(|s| format!("{}:{}", f.path.display(), s.pos)));
            continue;
        }
        if let Some(at) = lost {
            return Err(Error::Options(format!(
                "{at}: this changes a session setting, but its file already ran for an earlier source and runs once, and settings \
                 do not carry over to the next source, so {} would run without it: put the setting in a file of each source",
                f.path.display()
            )));
        }
        out.push(f);
    }
    Ok(out)
}

/// Whether a statement changes a setting or the role for the rest of the session: `SET`, `RESET` or a
/// `SELECT` that calls `set_config`. What a function or a `DO` block sets is not seen.
fn sets_session(sql: &str) -> bool {
    let tokens = pgmig_sql::tokens(sql);
    let second = tokens.get(1).map(String::as_str);
    match tokens.first().map(String::as_str) {
        // These last for a transaction, and a file's statements each run in their own.
        Some("SET") => !matches!(second, Some("LOCAL" | "TRANSACTION" | "CONSTRAINTS")),
        Some("RESET") => true,
        Some("SELECT") => tokens.iter().any(|t| t == "SET_CONFIG" || t == "\"set_config"),
        _ => false,
    }
}

/// The words of a command line: split on whitespace, except inside single or double quotes, which
/// are removed. There are no escapes and nothing is expanded; a quote that is never closed is an
/// ordinary character.
pub(crate) fn split_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c.is_whitespace() {
            words.extend(word.take());
            continue;
        }
        let word = word.get_or_insert_default();
        match rest.find(c).filter(|_| c == '"' || c == '\'') {
            Some(end) => {
                word.push_str(&rest[..end]);
                rest = &rest[end + 1..];
            }
            None => word.push(c),
        }
    }
    words.extend(word);
    words
}

/// How errors name a command: `exec:python`. Only the program, and only the name of a
/// `NAME=value` written in its place, since the rest may be a secret.
fn label(program: &str) -> String {
    match program.split_once('=') {
        Some((name, _)) => format!("{EXEC_PREFIX}{name}=..."),
        None => format!("{EXEC_PREFIX}{program}"),
    }
}

/// Run a command and split its standard output. `number` is its 1-based place among merged sources,
/// to tell apart two commands of one program.
fn run(argv: &[String], number: Option<usize>) -> Result<files::Loaded> {
    let Some((program, args)) = argv.split_first().filter(|(program, _)| !program.is_empty()) else {
        return Err(Error::Options(format!("`{EXEC_PREFIX}` needs a program to run, such as `{EXEC_PREFIX}python manage.py dump_schema`")));
    };
    let command = match number {
        Some(n) => format!("{} (source {n})", label(program)),
        None => label(program),
    };
    let failed = |reason: String| Error::Command { command: command.clone(), reason };
    let output = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::inherit()).output().map_err(|e| {
        failed(match e.kind() {
            std::io::ErrorKind::NotFound => format!("{e} (a command is a program and its arguments, run without a shell)"),
            _ => e.to_string(),
        })
    })?;
    if !output.status.success() {
        return Err(failed(format!("it failed ({}); its output was not used", output.status)));
    }
    let text = String::from_utf8(output.stdout).map_err(|_| failed("its output is not UTF-8".into()))?;
    split_output(Path::new(&command), &text)
}

fn split_output(path: &Path, text: &str) -> Result<files::Loaded> {
    let file = pgmig_sql::split(text).map_err(|source| Error::Split { path: path.to_owned(), source })?;
    let all = file.directives.iter().chain(file.statements.iter().flat_map(|s| &s.directives));
    if let Some(d) = all.filter(|d| d.name == "import").min_by_key(|d| d.pos) {
        return Err(Error::Directive {
            path: path.to_owned(),
            pos: d.pos,
            message: "pgmig:import is not allowed in the output of a command, which has no directory to import from: \
                      merge the other files as sources of their own"
                .into(),
        });
    }
    // An empty desired state would drop everything: a tool that found nothing to print is a mistake.
    if file.statements.is_empty() {
        return Err(Error::Command { command: path.display().to_string(), reason: "it printed no SQL statements".into() });
    }
    Ok(files::Loaded { path: path.to_owned(), file })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_on_whitespace_outside_quotes() {
        assert_eq!(split_words("python manage.py  dump\t--all "), ["python", "manage.py", "dump", "--all"]);
        assert_eq!(split_words(r#"sh -c 'a "b" c' x"y z"'!'"#), ["sh", "-c", r#"a "b" c"#, "xy z!"]);
        assert_eq!(split_words(r#"a '' "" b"#), ["a", "", "", "b"]);
        assert_eq!(split_words(r"C:\tools\dump.exe 'C:\My Files'"), [r"C:\tools\dump.exe", r"C:\My Files"]);
        assert_eq!(split_words("echo don't stop é"), ["echo", "don't", "stop", "é"]);
        assert!(split_words("  ").is_empty());
    }

    #[test]
    fn statements_that_change_the_session() {
        for sql in ["SET search_path = app", "/* c */ set role app", "RESET ALL", "SELECT pg_catalog.set_config('search_path', '', false)"]
        {
            assert!(sets_session(sql), "{sql}");
        }
        for sql in [
            "SET LOCAL search_path = app",
            "SET CONSTRAINTS ALL DEFERRED",
            "SELECT 'set_config'",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql SET search_path = app AS 'SELECT 1'",
            "ALTER ROLE app SET search_path = app",
        ] {
            assert!(!sets_session(sql), "{sql}");
        }
    }

    #[test]
    fn labels_hold_no_values() {
        assert_eq!(label("python"), "exec:python");
        assert_eq!(label("PASSWORD=hunter2"), "exec:PASSWORD=...");
    }
}
