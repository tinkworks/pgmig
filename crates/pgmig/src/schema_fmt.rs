//! `schema fmt`: rewrite schema files in the canonical layout of [`pgmig_sql::format_sql`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Error, Result, SUM_FILE, Source, files, remote};

/// What [`schema_fmt`] did, or with `check` would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaFmt {
    /// Every file of the source, imported ones included, in load order.
    pub files: Vec<FormattedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedFile {
    pub path: PathBuf,
    /// Whether the file was not in the canonical format: it was rewritten, unless only checked.
    pub changed: bool,
}

impl SchemaFmt {
    pub fn changed(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().filter(|f| f.changed).map(|f| f.path.as_path())
    }
}

/// `schema fmt`: rewrite the SQL files of `source`, and the files they import, in one canonical layout;
/// with `check`, only report which files are not in it. Only whitespace and the case of unquoted
/// keywords change, so the files describe the same schema; no database is used, and formatting
/// again changes nothing. No file is written when one cannot be read or split.
///
/// Migrations are refused: the sum file and the revisions table hold hashes of their text.
pub fn schema_fmt(source: &Source, check: bool) -> Result<SchemaFmt> {
    let mut paths = Vec::new();
    sql_paths(source, &mut paths)?;
    let mut seen = HashSet::new();
    let mut out = SchemaFmt { files: Vec::new() };
    let mut writes = Vec::new();
    for path in paths {
        for file in files::load_files(path)? {
            let path = file.path;
            let io = |source| Error::Io { path: path.clone(), source };
            // Where a symbolic link points: the link stays.
            let target = std::fs::canonicalize(&path).map_err(io)?;
            if !seen.insert(target.clone()) {
                continue;
            }
            if target.with_file_name(SUM_FILE).is_file() {
                return Err(migration(&path));
            }
            let text = std::fs::read_to_string(&target).map_err(io)?;
            let formatted = pgmig_sql::format_sql(&text).map_err(|source| Error::Split { path: path.clone(), source })?;
            let changed = formatted != text;
            if changed && !check {
                writes.push((target, formatted));
            }
            out.files.push(FormattedFile { path, changed });
        }
    }
    for (path, text) in writes {
        let io = |source| Error::Io { path: path.clone(), source };
        let permissions = std::fs::metadata(&path).map_err(io)?.permissions();
        pgmig_migrate::write_atomic(&path, text.as_bytes())?;
        std::fs::set_permissions(&path, permissions).map_err(io)?;
    }
    Ok(out)
}

fn sql_paths<'a>(source: &'a Source, out: &mut Vec<&'a Path>) -> Result<()> {
    match source {
        Source::Sql(path) => out.push(path),
        Source::Merged(sources) => {
            for s in sources {
                sql_paths(s, out)?;
            }
        }
        Source::Migrations(path) => return Err(migration(path)),
        Source::Database(_) => return Err(Error::Options("schema fmt takes SQL files or directories of them, not a database".into())),
        Source::Command(_) => {
            return Err(Error::Options("schema fmt takes SQL files or directories of them, not a command: its output has no file".into()));
        }
    }
    Ok(())
}

fn migration(path: &Path) -> Error {
    Error::Options(format!(
        "{}: schema fmt does not rewrite migrations: {SUM_FILE} and the databases they ran on hold hashes of their text",
        path.to_str().filter(|p| remote::is_remote(p)).map_or_else(|| path.display().to_string(), remote::label)
    ))
}
