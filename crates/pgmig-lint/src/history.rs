//! Comparing the migration directory with a git base ref for `history/non-linear`.
//!
//! The base ref is resolved to a commit in the repository holding the migration directory (the
//! directory may be a subdirectory of it). A migration file present on disk is:
//!
//! - **new** when its name is not in the migration directory at the base commit (whether tracked
//!   or untracked, staged or not);
//! - **edited** when its name is in the base commit and `git diff <commit>` reports the working
//!   tree copy as changed.
//!
//! A new file is out of order when its version sorts before the newest migration file at the base
//! commit ([`pgmig_migrate::compare_versions`]). Files deleted from the working tree are not
//! reported here.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use pgmig_migrate::{File, compare_versions, parse_name};

use crate::{Error, Result};

/// What one migration file looks like compared with the git base ref.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileStatus {
    /// The file is not in the base commit's migration directory.
    pub new: bool,
    /// The file is in the base commit and its working-tree bytes changed since then.
    pub edited: bool,
    /// For a new file whose version sorts before an already-merged file: the name of the newest
    /// migration file at the base commit (the one it sorts before).
    pub out_of_order_before: Option<String>,
}

/// The base commit's migration directory, read once per lint run.
pub(crate) struct GitBase {
    pub reference: String,
    prefix: String,
    base_names: BTreeSet<String>,
    changed: BTreeSet<String>,
    newest_base: Option<(String, String)>,
}

impl GitBase {
    /// Resolve `reference` in the git repository holding `dir` and read the base tree.
    pub fn load(dir: &Path, reference: &str) -> Result<GitBase> {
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
        let base_names: BTreeSet<String> =
            list_direct_children(&run(&root, &["ls-tree", "-r", "--name-only", "-z", &commit, "--", pathspec])?, &prefix)
                .into_iter()
                .collect();
        let mut base_versions: Vec<(String, String)> =
            base_names.iter().filter_map(|name| parse_name(name).ok().map(|(version, _)| (name.clone(), version.to_owned()))).collect();
        base_versions.sort_by(|a, b| compare_versions(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
        let newest_base = base_versions.pop();
        let changed = list_direct_children(&run(&root, &["diff", "--name-only", "--no-renames", "-z", &commit, "--", pathspec])?, &prefix)
            .into_iter()
            .map(|name| format!("{prefix}{name}"))
            .collect();
        Ok(GitBase { reference: reference.to_owned(), prefix, base_names, changed, newest_base })
    }

    /// The status of each of `files` compared with the base commit.
    pub fn statuses(&self, files: &[File]) -> Vec<FileStatus> {
        files
            .iter()
            .map(|file| {
                let in_base = self.base_names.contains(&file.name);
                let edited = in_base && self.changed.contains(&format!("{}{}", self.prefix, file.name));
                let out_of_order_before = (!in_base)
                    .then(|| {
                        self.newest_base
                            .as_ref()
                            .filter(|(_, version)| compare_versions(&file.version, version) == std::cmp::Ordering::Less)
                    })
                    .flatten()
                    .map(|(name, _)| name.clone());
                FileStatus { new: !in_base, edited, out_of_order_before }
            })
            .collect()
    }
}

/// The file names directly in `prefix` among NUL-separated root-relative `paths`.
fn list_direct_children(output: &[u8], prefix: &str) -> Vec<String> {
    output
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .filter_map(|path| {
            let name = path.strip_prefix(prefix)?;
            if name.is_empty() || name.contains('/') || !name.ends_with(".sql") || name.starts_with('.') {
                return None;
            }
            parse_name(name).ok().map(|_| name.to_owned())
        })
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
