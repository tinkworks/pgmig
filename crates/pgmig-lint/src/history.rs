//! Comparing the migration directory with a base for `history/non-linear`: a git ref, or the base's
//! files held in memory ([`BaseFiles`]).
//!
//! A git ref is resolved to a commit in the repository holding the migration directory (the
//! directory may be a subdirectory of it). A migration file is:
//!
//! - **new** when its name is not in the migration directory at the base (for a git ref, whether
//!   tracked or untracked, staged or not);
//! - **edited** when its name is in the base and its contents differ: for a git ref, when `git diff
//!   <commit>` reports the working tree copy as changed.
//!
//! A new file is out of order when its version sorts before the newest migration file at the base
//! ([`pgmig_migrate::compare_versions`]). Files of the base that are gone are not reported here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use pgmig_migrate::{File, compare_versions, is_read, parse_name};

use crate::{Error, Result};

/// The migration directory's files at the base (a pull request's base branch, say), in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaseFiles {
    /// How findings name the base: `main`.
    pub name: String,
    /// `(file name, bytes)` of the files directly in the directory, in any order. Names that are not a
    /// migration's are ignored.
    pub files: Vec<(String, Vec<u8>)>,
}

/// What one migration file looks like compared with the base.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileStatus {
    /// The file is not in the base's migration directory.
    pub new: bool,
    /// The file is in the base and its contents changed since then.
    pub edited: bool,
    /// For a new file whose version sorts before an already-merged file: the name of the newest
    /// migration file at the base (the one it sorts before).
    pub out_of_order_before: Option<String>,
}

/// The base's migration directory, read once per lint run.
pub(crate) struct Base {
    pub reference: String,
    names: BTreeSet<String>,
    /// The files whose contents are no longer the base's; may name files that are not in the base.
    changed: BTreeSet<String>,
    /// The name and version of the newest file.
    newest: Option<(String, String)>,
}

impl Base {
    fn new(reference: &str, names: BTreeSet<String>, changed: BTreeSet<String>) -> Base {
        let mut versions: Vec<(String, String)> =
            names.iter().filter_map(|name| parse_name(name).ok().map(|(version, _)| (name.clone(), version.to_owned()))).collect();
        versions.sort_by(|a, b| compare_versions(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
        Base { reference: reference.to_owned(), names, changed, newest: versions.pop() }
    }

    /// `base` compared with `files`, the migrations to lint.
    pub fn from_files(base: &BaseFiles, files: &[File]) -> Base {
        let old: BTreeMap<&str, &[u8]> =
            base.files.iter().filter(|(name, _)| is_migration(name)).map(|(name, bytes)| (name.as_str(), bytes.as_slice())).collect();
        let changed = files.iter().filter(|f| old.get(f.name.as_str()).is_some_and(|bytes| *bytes != f.bytes)).map(|f| f.name.clone());
        Base::new(&base.name, old.keys().map(|&name| name.to_owned()).collect(), changed.collect())
    }

    /// Resolve `reference` in the git repository holding `dir` and read the base tree.
    pub fn from_git(dir: &Path, reference: &str) -> Result<Base> {
        let root = rev_parse(dir, &["rev-parse", "--show-toplevel"]).map_err(|message| Error::Git {
            dir: dir.to_owned(),
            message: format!("--git-base {reference:?}: not a git repository ({message})"),
        })?;
        let root = PathBuf::from(root);
        let prefix = rev_parse(dir, &["rev-parse", "--show-prefix"]).map_err(|message| Error::Git { dir: dir.to_owned(), message })?;
        let commit = rev_parse(&root, &["rev-parse", "--verify", &format!("{reference}^{{commit}}")]).map_err(|message| Error::Git {
            dir: dir.to_owned(),
            message: format!("cannot resolve --git-base {reference:?} to a commit ({message})"),
        })?;
        let pathspec = if prefix.is_empty() { "." } else { prefix.trim_end_matches('/') };
        let names = list_direct_children(&run(&root, &["ls-tree", "-r", "--name-only", "-z", &commit, "--", pathspec])?, &prefix);
        let changed = list_direct_children(&run(&root, &["diff", "--name-only", "--no-renames", "-z", &commit, "--", pathspec])?, &prefix);
        Ok(Base::new(reference, names, changed))
    }

    /// The status of each of `files` compared with the base.
    pub fn statuses(&self, files: &[File]) -> Vec<FileStatus> {
        files
            .iter()
            .map(|file| {
                let in_base = self.names.contains(&file.name);
                let edited = in_base && self.changed.contains(&file.name);
                let out_of_order_before = (!in_base)
                    .then(|| {
                        self.newest.as_ref().filter(|(_, version)| compare_versions(&file.version, version) == std::cmp::Ordering::Less)
                    })
                    .flatten()
                    .map(|(name, _)| name.clone());
                FileStatus { new: !in_base, edited, out_of_order_before }
            })
            .collect()
    }
}

/// Whether a file of the base named `name` counts: a migration, or a checkpoint.
fn is_migration(name: &str) -> bool {
    !name.contains('/') && is_read(name) && parse_name(name).is_ok()
}

/// The migration names directly in `prefix` among NUL-separated root-relative `paths`.
fn list_direct_children(output: &[u8], prefix: &str) -> BTreeSet<String> {
    output
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .filter_map(|path| path.strip_prefix(prefix))
        .filter(|name| is_migration(name))
        .map(ToOwned::to_owned)
        .collect()
}

fn rev_parse(dir: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let stdout = run_raw(dir, args)?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

fn run(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    run_raw(dir, args).map_err(|message| Error::Git { dir: dir.to_owned(), message: format!("git {} failed: {message}", args.join(" ")) })
}

fn run_raw(dir: &Path, args: &[&str]) -> std::result::Result<Vec<u8>, String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let message = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Err(if message.is_empty() { format!("git exited with {}", out.status) } else { message })
}
