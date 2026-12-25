//! A directory at a git ref, read with the `git` program: it knows the user's credential helpers, ssh
//! keys and proxies. Only that commit is fetched, into a bare repository in the temp directory that is
//! removed afterwards. File contents are the blobs themselves: no line-ending conversion or filter.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use super::{Files, Remote};

/// Variables that point git at another repository, set when pgmig itself runs in a git hook.
const REPOSITORY_ENV: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_QUARANTINE_PATH",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

pub(super) fn fetch(remote: &Remote, files: &mut Files) -> Result<(), String> {
    let repo = TempDir::new()?;
    let reference = remote.reference.as_deref().unwrap_or("HEAD");
    git(&repo.0, &["init", "--quiet", "--bare"], Stdio::null())?;
    git(&repo.0, &["fetch", "--quiet", "--depth=1", "--no-tags", "--", &remote.url, reference], Stdio::null())?;
    let tree = git(&repo.0, &["ls-tree", "-r", "-z", "FETCH_HEAD"], Stdio::null())?;
    let wanted = wanted(&tree, files)?;
    if wanted.is_empty() {
        return Ok(());
    }
    // From a file, not a pipe: git answers while it reads, and both pipes could fill up.
    let list = repo.0.join("pgmig-objects");
    let ids: String = wanted.iter().map(|(id, _)| format!("{id}\n")).collect();
    let io = |e: std::io::Error| format!("writing to the temp directory: {e}");
    std::fs::write(&list, ids).map_err(io)?;
    let blobs = git(&repo.0, &["cat-file", "--batch"], File::open(&list).map_err(io)?.into())?;
    let mut rest = blobs.as_slice();
    for (id, name) in wanted {
        let bytes = next_blob(&mut rest, &id).ok_or_else(|| format!("git cat-file gave no contents for {name}"))?;
        files.insert(name, bytes);
    }
    Ok(())
}

/// The object id and name of each file to read, from `git ls-tree -r -z`: `<mode> <type> <id>\t<path>\0`.
fn wanted(tree: &[u8], files: &mut Files) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for line in String::from_utf8_lossy(tree).split_terminator('\0') {
        let (meta, path) = line.split_once('\t').ok_or("git ls-tree printed an unexpected line")?;
        let Some(name) = files.wants(path) else { continue };
        let mut fields = meta.split(' ');
        let (mode, id) = (fields.next().unwrap_or_default(), fields.nth(1).unwrap_or_default());
        if !mode.starts_with("100") {
            return Err(format!("{path} is a link, not a regular file"));
        }
        out.push((id.to_owned(), name));
    }
    Ok(out)
}

/// The next object of `git cat-file --batch`: `<id> blob <size>\n<contents>\n`.
fn next_blob(rest: &mut &[u8], id: &str) -> Option<Vec<u8>> {
    let end = rest.iter().position(|b| *b == b'\n')?;
    let header = std::str::from_utf8(&rest[..end]).ok()?;
    let size: usize = header.strip_prefix(id)?.strip_prefix(" blob ")?.parse().ok()?;
    let body = &rest[end + 1..];
    let bytes = body.get(..size)?.to_vec();
    *rest = body.get(size..)?.strip_prefix(b"\n")?;
    Some(bytes)
}

fn git(repo: &Path, args: &[&str], stdin: Stdio) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    for name in REPOSITORY_ENV {
        command.env_remove(name);
    }
    // No prompt: a run in CI would wait for an answer for ever.
    command.arg("--git-dir").arg(repo).args(args).env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C").stdin(stdin);
    let output = command.output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "a git migration directory needs the `git` program, which was not found".to_owned(),
        _ => format!("running git: {e}"),
    })?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(format!("git {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&output.stderr).trim()))
}

/// A directory only its owner can read, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<TempDir, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        let mut tries = 0;
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("pgmig-git-{}-{nanos:09}-{n}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(TempDir(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
                Err(e) => return Err(format!("creating a temp directory: {e}")),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blobs_are_read_by_size() {
        let mut rest: &[u8] = b"aa blob 3\nx\ny\nbb blob 0\n\ncc missing\n";
        assert_eq!(next_blob(&mut rest, "aa").as_deref(), Some(&b"x\ny"[..]));
        assert_eq!(next_blob(&mut rest, "bb").as_deref(), Some(&b""[..]));
        assert_eq!(next_blob(&mut rest, "cc"), None);
    }

    #[test]
    fn a_link_is_refused() {
        let e = wanted(b"120000 blob aa\tm/1_a.sql\0", &mut Files::new("m")).expect_err("link");
        assert!(e.contains("m/1_a.sql is a link"), "{e}");
        let ok = wanted(b"100755 blob aa\tm/1_a.sql\x00160000 commit bb\tsub\0", &mut Files::new("m")).expect("files");
        assert_eq!(ok, [("aa".to_owned(), "1_a.sql".to_owned())]);
    }
}
