//! Migration directories that are not on disk: a git ref, a tarball URL or an OCI artifact.
//!
//! Wherever a migration directory is read, its path can be one of these instead:
//!
//! ```text
//! git+https://host/repo.git#<ref>:<dir>     (also git+ssh:// and git+file://; ref defaults to HEAD)
//! https://host/release.tar.gz#<dir>         (tar, plain or gzipped)
//! oci://registry/repo:<tag>#<dir>           (or @sha256:<digest>)
//! ```
//!
//! `#<dir>` is the migration directory inside, the root when left out. The files directly in it are
//! fetched into memory once per command and then treated as a directory on disk is: same names, same
//! checks against `pgmig.sum`, same hashes. Nothing is unpacked to disk, so a path in an archive
//! can not reach outside it, and commands that write to a directory refuse these.
//!
//! Plain `http` is refused except to this machine: what is fetched runs on a database. Errors and
//! reports name the source without its user, password and query, which may hold a secret.
//!
//! Fetching needs the crate feature `remote`; without it these paths are an error that says so.

#[cfg(feature = "remote")]
mod archive;
#[cfg(feature = "remote")]
mod git;
#[cfg(feature = "remote")]
pub(crate) mod http;
#[cfg(feature = "remote")]
mod oci;

use std::path::Path;

use crate::{Error, MigrationDir, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Git,
    Archive,
    Oci,
}

/// A parsed remote directory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Remote {
    kind: Kind,
    /// The URL to fetch, as given: without `git+` and the fragment.
    url: String,
    /// The git ref; `None` is the repository's default branch.
    reference: Option<String>,
    /// The directory inside, `a/b`; empty for the root.
    dir: String,
    /// How errors and reports name it: no user, password or query.
    label: String,
}

fn kind(s: &str) -> Option<Kind> {
    if s.strip_prefix("git+").is_some_and(|rest| rest.contains("://")) {
        Some(Kind::Git)
    } else if s.starts_with("https://") || s.starts_with("http://") {
        Some(Kind::Archive)
    } else if s.starts_with("oci://") {
        Some(Kind::Oci)
    } else {
        None
    }
}

/// Whether `s` names a remote migration directory rather than a path. The text alone decides, whatever is
/// on disk: [`open_migrations`] fetches every `s` this is true for.
pub fn is_remote(s: &str) -> bool {
    kind(s).is_some()
}

/// Open the migration directory at `path`, on disk or remote ([the module](self)).
pub fn open_migrations(path: &Path) -> Result<MigrationDir> {
    match path.to_str().filter(|s| is_remote(s)) {
        Some(s) => fetch(s),
        None => Ok(MigrationDir::open(path)?),
    }
}

/// Refuse a remote `path` for `command`, which writes to the directory.
pub(crate) fn on_disk(path: &Path, command: &str) -> Result<()> {
    match path.to_str().filter(|s| is_remote(s)) {
        Some(s) => {
            Err(Error::Options(format!("`{command}` writes to the migration directory, and {} is remote: use a copy on disk", label(s))))
        }
        None => Ok(()),
    }
}

/// Where the host starts in `rest`, a URL after `://`, and whether what is before it (user and password)
/// is written as a URL allows. A password with a bare `/`, `?` or `#` ends the authority early, so
/// `bob:hun/ter2@h` looks like a host `bob` with the port `hun`: no port, and an `@` still to come.
pub(crate) fn host_start(rest: &str) -> (usize, bool) {
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let start = authority.rfind('@').map_or(0, |at| at + 1);
    let host = &authority[start..];
    // An IPv6 address has colons of its own, inside brackets.
    let port = host.rsplit_once(']').map_or(host, |(_, port)| port).split_once(':').map(|(_, port)| port);
    let is_port = port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    match rest.rfind('@') {
        Some(at) if !is_port && at >= start => (at + 1, false),
        _ => (start, true),
    }
}

/// `s`, a remote directory or its URL, without what may be a secret: the user and password, and the
/// query.
pub(crate) fn label(s: &str) -> String {
    let Some((scheme, rest)) = s.split_once("://") else { return s.to_owned() };
    let rest = &rest[host_start(rest).0..];
    let (url, fragment) = rest.find('#').map_or((rest, ""), |at| rest.split_at(at));
    let (url, query) = url.split_once('?').map_or((url, ""), |(url, _)| (url, "?..."));
    format!("{scheme}://{url}{query}{fragment}")
}

/// The parts of a path inside a repository or archive, `./a//b/` as `a/b`; `None` when it has `..`.
fn normalize(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    (!parts.contains(&"..")).then(|| parts.join("/"))
}

/// Whether plain `http` to `url`'s host stays on this machine.
fn is_loopback(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else { return false };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl Remote {
    /// Parse `s`, which [`is_remote`]. The error is the reason alone.
    fn parse(s: &str) -> std::result::Result<Remote, String> {
        let kind = kind(s).ok_or("not a remote migration directory")?;
        if !s.split_once("://").is_some_and(|(_, rest)| host_start(rest).1) {
            return Err(
                "the user or password in the URL has a character that must be percent-encoded (`/` is %2F, `?` %3F, `#` %23)".into()
            );
        }
        let (url, fragment) = s.split_once('#').unwrap_or((s, ""));
        let url = url.strip_prefix("git+").unwrap_or(url);
        let (reference, dir) = match kind {
            Kind::Git => fragment.split_once(':').unwrap_or((fragment, "")),
            Kind::Archive | Kind::Oci => ("", fragment),
        };
        if reference.starts_with(['-', '+']) || reference.contains(|c: char| c.is_whitespace() || c.is_control() || "*?[\\^~".contains(c)) {
            return Err(format!("{reference:?} is not a git branch, tag or commit"));
        }
        let scheme = url.split("://").next().unwrap_or_default();
        // ssh takes no password from a URL, and git passes a part of it on as the host, which ssh prints.
        if scheme == "ssh"
            && url["ssh://".len()..].split('/').next().and_then(|a| a.rsplit_once('@')).is_some_and(|(user, _)| user.contains(':'))
        {
            return Err("a git+ssh URL takes no password: use an ssh key, or git+https".into());
        }
        match (kind, scheme) {
            (_, "http") if !is_loopback(url) => return Err("plain http is refused: these files run on a database, so use https".into()),
            (Kind::Git, "https" | "http" | "ssh" | "file") | (Kind::Archive | Kind::Oci, _) => {}
            (Kind::Git, _) => return Err(format!("git+{scheme} is not supported: use git+https, git+ssh or git+file")),
        }
        Ok(Remote {
            kind,
            url: url.to_owned(),
            reference: Some(reference.to_owned()).filter(|r| !r.is_empty()),
            dir: normalize(dir).ok_or("the directory after `#` must not contain `..`")?,
            label: label(s),
        })
    }

    /// `text`, a program's or library's message, without the secrets of the URL.
    #[cfg(feature = "remote")]
    fn scrub(&self, text: &str) -> String {
        let mut text = text.replace(&self.url, &label(&self.url));
        let rest = self.url.split_once("://").map_or("", |(_, rest)| rest);
        let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
        let user = rest.split('/').next().and_then(|a| a.rsplit_once('@')).map_or("", |(user, _)| user);
        let password = user.split_once(':').map_or("", |(_, password)| password);
        // Git decodes the user and password, and may print them so.
        let decoded = [user, password].map(|s| http::percent_decode(s).unwrap_or_default());
        for secret in [query, user, password, &decoded[0], &decoded[1]] {
            // `git@` of an ssh URL is no secret, and replacing it would garble the message.
            if !secret.is_empty() && secret != "git" {
                text = text.replace(secret, "...");
            }
        }
        text
    }
}

#[cfg(not(feature = "remote"))]
fn fetch(s: &str) -> Result<MigrationDir> {
    let reason = match Remote::parse(s) {
        Ok(r) => format!("this build cannot fetch a {} migration directory: pgmig was built without the `remote` feature", r.kind.name()),
        Err(reason) => reason,
    };
    Err(Error::Remote { dir: label(s), reason })
}

#[cfg(not(feature = "remote"))]
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Git => "git",
            Kind::Archive => "tarball",
            Kind::Oci => "OCI",
        }
    }
}

#[cfg(feature = "remote")]
fn fetch(s: &str) -> Result<MigrationDir> {
    let failed = |reason: String| Error::Remote { dir: label(s), reason };
    let remote = Remote::parse(s).map_err(failed)?;
    let mut files = Files::new(&remote.dir);
    match remote.kind {
        Kind::Git => git::fetch(&remote, &mut files),
        Kind::Archive => fetch_archive(&remote, &mut files),
        Kind::Oci => oci::fetch(&remote, &mut files),
    }
    .map_err(|reason| failed(remote.scrub(&reason)))?;
    files.into_dir(&remote)
}

#[cfg(feature = "remote")]
fn fetch_archive(remote: &Remote, files: &mut Files) -> std::result::Result<(), String> {
    let (url, auth) = http::take_userinfo(&remote.url)?;
    let reply = http::Http::new(&url)?.get(&url, None, auth.as_deref())?;
    if reply.status != 200 {
        return Err(format!("the server answered with status {}", reply.status));
    }
    archive::read(&reply.body, files)
}

/// The files of a migration directory as they are found in a repository or archive.
#[cfg(feature = "remote")]
struct Files {
    dir: String,
    found: std::collections::BTreeMap<String, Vec<u8>>,
    /// Other directories that hold a sum file, for the error when `dir` holds nothing.
    elsewhere: std::collections::BTreeSet<String>,
}

#[cfg(feature = "remote")]
impl Files {
    fn new(dir: &str) -> Files {
        Files { dir: dir.to_owned(), found: Default::default(), elsewhere: Default::default() }
    }

    /// The name of the file at `path` when it is one to read: directly in the directory, and a
    /// migration, a checkpoint or the sum file (what `MigrationDir::open` reads on disk).
    fn wants(&mut self, path: &str) -> Option<String> {
        let path = normalize(path)?;
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", &path));
        if !is_migration_file(name) {
            return None;
        }
        if dir != self.dir {
            if name == crate::SUM_FILE {
                self.elsewhere.insert(dir.to_owned());
            }
            return None;
        }
        Some(name.to_owned())
    }

    fn insert(&mut self, name: String, bytes: Vec<u8>) {
        self.found.insert(name, bytes);
    }

    /// The migration directory. One that holds no migrations and no sum file is an error, never an
    /// empty directory: as a desired state that would drop everything.
    fn into_dir(mut self, remote: &Remote) -> Result<MigrationDir> {
        let path = std::path::PathBuf::from(&remote.label);
        if self.found.is_empty() {
            let place = if self.dir.is_empty() { "its root".to_owned() } else { format!("{:?}", self.dir) };
            let hint = if self.elsewhere.is_empty() {
                String::new()
            } else {
                let dirs: Vec<String> = self.elsewhere.iter().take(5).map(|d| format!("{d:?}")).collect();
                format!("; {} is in {}: name the directory after `#`", crate::SUM_FILE, dirs.join(", "))
            };
            let reason = format!("there are no migrations in {place}{hint}");
            return Err(Error::Remote { dir: remote.label.clone(), reason });
        }
        let sum = self.found.remove(crate::SUM_FILE).map(|bytes| crate::parse_sum(&bytes, &path.join(crate::SUM_FILE))).transpose()?;
        let files = self
            .found
            .into_iter()
            .map(|(name, bytes)| {
                pgmig_migrate::File::new(&name, bytes).map_err(|reason| pgmig_migrate::Error::Name { path: path.join(&name), reason })
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(MigrationDir::in_memory(&path, files, sum)?)
    }
}

/// Whether a migration directory's file `name` is read: the sum file, or a `.sql` file that is
/// neither hidden nor a down migration.
#[cfg(feature = "remote")]
fn is_migration_file(name: &str) -> bool {
    name == crate::SUM_FILE || (name.ends_with(".sql") && !name.starts_with('.') && !pgmig_migrate::is_down_file(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Remote {
        Remote::parse(s).expect(s)
    }

    #[test]
    fn what_is_remote() {
        for s in ["git+https://h/r.git", "git+file:///r", "https://h/a.tgz", "http://localhost/a", "oci://r/x:1"] {
            assert!(is_remote(s), "{s}");
        }
        for s in ["migrations", "./https://x", "git+x", "https", "postgres://h/db", "C:\\m", "oci"] {
            assert!(!is_remote(s), "{s}");
        }
    }

    #[test]
    fn a_git_fragment_is_a_ref_and_a_directory() {
        let r = parse("git+https://h/r.git#v1.2:db//migrations/");
        assert_eq!((r.url.as_str(), r.reference.as_deref(), r.dir.as_str()), ("https://h/r.git", Some("v1.2"), "db/migrations"));
        let r = parse("git+ssh://git@h/r.git#feature/x");
        assert_eq!((r.reference.as_deref(), r.dir.as_str()), (Some("feature/x"), ""));
        let r = parse("git+file:///r#:m");
        assert_eq!((r.reference, r.dir.as_str()), (None, "m"));
        assert_eq!(parse("https://h/a.tgz#a:b").dir, "a:b");
    }

    #[test]
    fn refused() {
        for s in [
            "http://example.com/a.tgz",
            "git+http://example.com/r.git",
            "http://localhost.example.com/a",
            "http://localhost@example.com/a",
            "http://127.0.0.1.example.com/a",
            "git+ext://sh -c x",
            "git+https://h/r#--upload-pack=x",
            "git+ssh://bob:hun%2Fter2@h/r",
            "git+https://h/r#+a",
            "git+https://h/r#a b",
            "git+https://h/r#main:../x",
            "https://h/a#a/../../b",
        ] {
            assert!(Remote::parse(s).is_err(), "{s}");
        }
        for s in ["http://localhost:1/a", "http://127.0.0.1/a", "http://[::1]:80/a", "http://u:p@127.0.0.1:1/a"] {
            parse(s);
        }
    }

    #[test]
    fn labels_hold_no_secret() {
        assert_eq!(label("git+https://user:hunter2@h/r.git#v1:m"), "git+https://h/r.git#v1:m");
        assert_eq!(label("https://h/a.tgz?sig=hunter2#m"), "https://h/a.tgz?...#m");
        assert_eq!(label("https://h/a@b.tgz"), "https://h/a@b.tgz");
        assert_eq!(label("oci://r/x@sha256:00"), "oci://r/x@sha256:00");
        assert_eq!(label("https://[::1]:80/a@b.tgz"), "https://[::1]:80/a@b.tgz");
        // Not valid, and refused, but the message must not repeat the password either.
        for password in ["hun/ter2", "hun#ter2", "hun?ter2", "/hunter2", "hun@x:/ter2"] {
            for scheme in ["https", "git+https", "git+ssh"] {
                let url = format!("{scheme}://bob:{password}@h:1/a.tgz#m");
                assert_eq!(label(&url), format!("{scheme}://h:1/a.tgz#m"), "{url}");
                let e = Remote::parse(&url).expect_err("refused");
                assert!(e.contains("percent-encoded"), "{e}");
            }
        }
        let e = on_disk(Path::new("https://u:hunter2@h/a"), "migrate new").expect_err("remote").to_string();
        assert!(e.contains("https://h/a is remote") && !e.contains("hunter2"), "{e}");
    }

    #[cfg(feature = "remote")]
    #[test]
    fn messages_hold_no_secret() {
        let r = parse("git+https://bob:hunter2@h/r.git?token=s3cret");
        let text = r.scrub("cannot read https://bob:hunter2@h/r.git?token=s3cret (hunter2, token=s3cret)");
        assert!(!text.contains("hunter2") && !text.contains("s3cret"), "{text}");
        let text = parse("git+https://bob:hun%2Fter2@h/r.git").scrub("cannot read https://bob:hun/ter2@h/r.git (hun/ter2)");
        assert!(!text.contains("ter2"), "{text}");
        assert_eq!(parse("git+ssh://git@h/r.git").scrub("fatal: git failed"), "fatal: git failed");
    }

    #[cfg(feature = "remote")]
    #[test]
    fn only_the_files_directly_in_the_directory() {
        let mut f = Files::new("db/m");
        assert_eq!(f.wants("./db/m/1_a.sql").as_deref(), Some("1_a.sql"));
        assert_eq!(f.wants("db/m/pgmig.sum").as_deref(), Some("pgmig.sum"));
        for path in ["db/m/old/1_a.sql", "1_a.sql", "db/m/1_a.down.sql", "db/m/.1_a.sql", "db/m/README.md", "x/../db/m/1_a.sql"] {
            assert_eq!(f.wants(path), None, "{path}");
        }
        assert_eq!(f.wants("top/m/pgmig.sum"), None);
        assert_eq!(f.elsewhere.iter().collect::<Vec<_>>(), ["top/m"]);
    }
}
