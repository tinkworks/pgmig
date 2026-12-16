//! Converting an existing migration directory layout to pgmig's `<version>_<description>.sql`
//! files and `pgmig.sum`.
//!
//! The up/down pair layout names each migration twice, `<version>_<description>.up.sql` and
//! `<version>_<description>.down.sql`. Importing renames each up file to `<version>_<description>.sql`
//! (version digits and description unchanged, so `000001_users.up.sql` becomes `000001_users.sql`),
//! leaves every `.down.sql` file untouched on disk, validates the whole directory before changing
//! anything, and then writes the sum file over the resulting migrations. An existing plain
//! `<version>_<description>.sql` file in a mixed directory is kept and hashed with the imported
//! ones as long as no version is duplicated and no target name is occupied.

use std::path::Path;

use crate::{Dir, Error, File, Result, SUM_FILE, SumFile};

/// One up file renamed by an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    /// The original path, `<version>_<description>.up.sql`.
    pub from: std::path::PathBuf,
    /// The new path, `<version>_<description>.sql`.
    pub to: std::path::PathBuf,
    pub version: String,
    pub description: String,
}

/// What [`up_down`] found and, unless `dry_run`, changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The up files renamed, in version order.
    pub renamed: Vec<Renamed>,
    /// The `.down.sql` files left untouched, in name order.
    pub down_files: Vec<std::path::PathBuf>,
    /// The sum file over every resulting migration.
    pub sum: SumFile,
    /// Whether the sum file was written (false for a dry run or an unchanged sum).
    pub sum_written: bool,
}

/// What a scan of `dir` found, before anything is changed.
struct Scan {
    /// Every resulting migration, under its new plain name (existing plain files keep theirs).
    files: Vec<File>,
    up: Vec<Renamed>,
    down_files: Vec<std::path::PathBuf>,
}

/// Scan `dir` and validate every file name, target and version without changing anything.
fn scan(dir: &Path) -> Result<Scan> {
    let io = |source| Error::Io { path: dir.to_owned(), source };
    let mut entries: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let p = entry.path();
        let name = entry.file_name();
        let lossy = name.to_string_lossy();
        if !p.extension().is_some_and(|e| e == "sql") || lossy.starts_with('.') || p.is_dir() {
            continue;
        }
        let Some(name) = name.to_str() else {
            return Err(Error::Name { path: p, reason: crate::NameError::NotUtf8 });
        };
        entries.push((name.to_owned(), p));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut files: Vec<File> = Vec::new();
    let mut up: Vec<Renamed> = Vec::new();
    let mut down_files: Vec<std::path::PathBuf> = Vec::new();
    for (name, path) in entries {
        if crate::is_down_file(&name) {
            down_files.push(path);
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|source| Error::Io { path: path.clone(), source })?;
        if let Some(stem) = name.strip_suffix(".up.sql") {
            let target_name = format!("{stem}.sql");
            let target = dir.join(&target_name);
            // Validate the name before checking the target, naming the source file.
            let file = File::new(&target_name, bytes).map_err(|reason| Error::Name { path: path.clone(), reason })?;
            if target.exists() {
                return Err(Error::ImportTargetExists { from: path, to: target });
            }
            up.push(Renamed { from: path, to: target, version: file.version.clone(), description: file.description.clone() });
            files.push(file);
        } else {
            let file = File::new(&name, bytes).map_err(|reason| Error::Name { path, reason })?;
            files.push(file);
        }
    }
    // Duplicate versions and ordering are checked before anything is touched.
    let ordered = Dir::from_files(dir, files.clone())?;
    Ok(Scan { files: ordered.files().to_vec(), up, down_files })
}

/// Convert the up/down pair layout in `dir` to pgmig's files in place (or only report what would
/// change with `dry_run`). Nothing changes when a target file exists, a file name is not a
/// migration name, two migrations share a version, or the directory holds no up files.
pub fn up_down(dir: &Path, dry_run: bool) -> Result<Imported> {
    if !dir.is_dir() {
        let source = std::fs::read_dir(dir).err().unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound));
        return Err(Error::Io { path: dir.to_owned(), source });
    }
    // Validate completely before taking the directory lock, so a refused import leaves the
    // directory exactly as it was (not even a lock file).
    let first = scan(dir)?;
    if first.up.is_empty() {
        return Err(Error::NoImports { dir: dir.to_owned() });
    }
    if dry_run {
        let sum = Dir::from_files(dir, first.files)?.sum();
        let mut up = first.up;
        up.sort_by(|a, b| crate::compare_versions(&a.version, &b.version).then_with(|| a.from.cmp(&b.from)));
        return Ok(Imported { renamed: up, down_files: first.down_files, sum, sum_written: false });
    }

    // Hold the directory lock across the re-check, renaming and hashing.
    let _lock = crate::DirLock::acquire(dir)?;
    let scan = scan(dir)?;
    if scan.up.is_empty() {
        return Err(Error::NoImports { dir: dir.to_owned() });
    }
    let ordered = Dir::from_files(dir, scan.files)?;
    let mut up = scan.up;
    up.sort_by(|a, b| crate::compare_versions(&a.version, &b.version).then_with(|| a.from.cmp(&b.from)));

    let mut done: Vec<&Renamed> = Vec::new();
    for r in &up {
        match crate::move_no_overwrite(&r.from, &r.to) {
            Ok(()) => done.push(r),
            Err(source) => {
                rollback(&done);
                return Err(Error::Io { path: r.from.clone(), source });
            }
        }
    }
    let synced = crate::sync_parent(&dir.join(SUM_FILE)).map_err(|source| Error::Io { path: dir.join(SUM_FILE), source });
    if let Err(e) = synced {
        rollback(&done);
        return Err(e);
    }
    match ordered.write_sum() {
        Ok((sum, written)) => Ok(Imported { renamed: up, down_files: scan.down_files, sum, sum_written: written }),
        Err(e) => {
            rollback(&done);
            Err(e)
        }
    }
}

/// Move the renamed files back after a later step failed, best effort: the original error is the
/// one reported.
fn rollback(done: &[&Renamed]) {
    for r in done.iter().rev() {
        let _ = crate::move_no_overwrite(&r.to, &r.from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(files: &[(&str, &[u8])]) -> TempDir {
            use std::sync::atomic::{AtomicU32, Ordering};
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!("pgmig-import-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            for (name, bytes) in files {
                std::fs::write(path.join(name), bytes).expect("write file");
            }
            TempDir(path)
        }

        fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.0)
                .expect("read")
                .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn renames_up_files_leaves_down_files_and_writes_the_sum() {
        let t = TempDir::new(&[
            ("000002_jobs.up.sql", b"CREATE TABLE jobs (id bigint);"),
            ("000002_jobs.down.sql", b"DROP TABLE jobs;"),
            ("000001_users.up.sql", b"CREATE TABLE users (id int);"),
            ("000001_users.down.sql", b"DROP TABLE users;"),
            ("README.md", b"notes"),
        ]);
        let res = up_down(&t.0, false).expect("import");
        assert_eq!(
            res.renamed
                .iter()
                .map(|r| (
                    r.from.file_name().expect("from name").to_string_lossy().into_owned(),
                    r.to.file_name().expect("to name").to_string_lossy().into_owned(),
                    r.version.as_str(),
                    r.description.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("000001_users.up.sql".to_owned(), "000001_users.sql".to_owned(), "000001", "users"),
                ("000002_jobs.up.sql".to_owned(), "000002_jobs.sql".to_owned(), "000002", "jobs"),
            ]
        );
        assert_eq!(res.down_files.len(), 2);
        assert!(res.sum_written);
        assert_eq!(
            t.names(),
            ["000001_users.down.sql", "000001_users.sql", "000002_jobs.down.sql", "000002_jobs.sql", "README.md", "pgmig.sum"]
        );
        assert_eq!(std::fs::read(t.0.join("000001_users.down.sql")).expect("read"), b"DROP TABLE users;");
        let sum = std::fs::read_to_string(t.0.join(SUM_FILE)).expect("sum");
        assert!(sum.contains("000001_users.sql h1:") && sum.contains("000002_jobs.sql h1:"), "{sum}");
        assert!(!sum.contains(".down.sql") && !sum.contains(".up.sql"), "{sum}");
        let d = Dir::open(&t.0).expect("open");
        validate(&d).expect("valid");
        assert_eq!(
            d.files().iter().map(|f| (f.version.as_str(), f.description.as_str())).collect::<Vec<_>>(),
            [("000001", "users"), ("000002", "jobs")]
        );
    }

    #[test]
    fn dry_run_changes_nothing() {
        let t = TempDir::new(&[("000001_users.up.sql", b"CREATE TABLE users (id int);"), ("000001_users.down.sql", b"DROP TABLE users;")]);
        let res = up_down(&t.0, true).expect("dry run");
        assert_eq!(res.renamed.len(), 1);
        assert!(!res.sum_written);
        assert_eq!(t.names(), ["000001_users.down.sql", "000001_users.up.sql"]);
        assert!(res.sum.render().contains("000001_users.sql"));
    }

    #[test]
    fn refuses_before_changing_anything() {
        // A target already exists.
        let t = TempDir::new(&[("000001_users.up.sql", b"A"), ("000001_users.sql", b"old"), ("000002_jobs.up.sql", b"B")]);
        let err = up_down(&t.0, false).expect_err("target exists");
        assert!(matches!(err, Error::ImportTargetExists { .. }), "{err}");
        assert!(err.to_string().contains("000001_users.sql") && err.to_string().contains("000001_users.up.sql"), "{err}");
        assert_eq!(t.names(), ["000001_users.sql", "000001_users.up.sql", "000002_jobs.up.sql"]);
        assert_eq!(std::fs::read(t.0.join("000002_jobs.up.sql")).expect("read"), b"B");

        // A duplicate version across two up files.
        let t = TempDir::new(&[("000001_a.up.sql", b"A"), ("000001_b.up.sql", b"B")]);
        let err = up_down(&t.0, false).expect_err("duplicate");
        assert!(matches!(err, Error::DuplicateVersion { .. }), "{err}");
        assert_eq!(t.names(), ["000001_a.up.sql", "000001_b.up.sql"]);

        // A malformed .sql file.
        let t = TempDir::new(&[("000001_a.up.sql", b"A"), ("notes.sql", b"x")]);
        let err = up_down(&t.0, false).expect_err("bad name");
        assert!(matches!(err, Error::Name { .. }), "{err}");
        assert_eq!(t.names(), ["000001_a.up.sql", "notes.sql"]);

        // No up files.
        let t = TempDir::new(&[("000001_a.down.sql", b"x")]);
        let err = up_down(&t.0, false).expect_err("none");
        assert!(matches!(err, Error::NoImports { .. }), "{err}");
    }

    #[test]
    fn keeps_existing_plain_files_in_a_mixed_directory() {
        let t = TempDir::new(&[
            ("000001_users.sql", b"CREATE TABLE users (id int);"),
            ("000002_jobs.up.sql", b"CREATE TABLE jobs (id int);"),
            ("000002_jobs.down.sql", b"DROP TABLE jobs;"),
        ]);
        up_down(&t.0, false).expect("import mixed");
        assert_eq!(t.names(), ["000001_users.sql", "000002_jobs.down.sql", "000002_jobs.sql", "pgmig.sum"]);
        validate(&Dir::open(&t.0).expect("open")).expect("valid");
    }
}
