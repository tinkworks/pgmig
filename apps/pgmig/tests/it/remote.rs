//! Migration directories from a git ref, a tarball URL and an OCI artifact: `migrate apply` from each,
//! against a repository made here and an HTTP server on this machine.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::support::{TestDb, shadow_arg};

const USERS: &str = "CREATE TABLE users (id int PRIMARY KEY);\n";
const ORDERS: &str = "CREATE TABLE orders (id int PRIMARY KEY);\n";

/// A temp directory, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig_cli_remote_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Temp(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `pgmig` in a directory of its own, so that it neither finds a Docker login of this machine nor
/// leaves a file unseen.
fn pgmig_in(home: &Temp, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pgmig"))
        .args(args)
        .current_dir(&home.0)
        .env("DOCKER_CONFIG", &home.0)
        .stdin(Stdio::null())
        .output()
        .expect("run pgmig")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn ok(out: &Output) {
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), stderr(out));
}

/// Runs a command that must fail, and returns its message.
fn fails(home: &Temp, args: &[&str]) -> String {
    let out = pgmig_in(home, args);
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stdout));
    stderr(&out)
}

/// The files of a hashed migration directory holding `migrations`.
fn hashed(migrations: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = migrations.iter().map(|(n, s)| ((*n).to_owned(), (*s).to_owned())).collect();
    let refs: Vec<(&str, &str)> = migrations.to_vec();
    files.push(("pgmig.sum".into(), pgmig::embedded_sum(refs).expect("sum").render()));
    files
}

fn two_migrations() -> Vec<(String, String)> {
    hashed(&[("1_users.sql", USERS), ("2_orders.sql", ORDERS)])
}

fn has_table(db: &TestDb, name: &str) -> bool {
    let rows = db.connect().query(&format!("SELECT count(*) FROM pg_tables WHERE tablename = '{name}'")).expect("query");
    rows[0][0].as_deref() == Some("1")
}

/// Applies `dir` to a new database and checks that both migrations ran.
fn applies(home: &Temp, dir: &str) {
    let db = TestDb::new();
    ok(&pgmig_in(home, &["migrate", "apply", "--url", &db.conninfo, "--dir", dir]));
    assert!(has_table(&db, "users") && has_table(&db, "orders"));
    ok(&pgmig_in(home, &["migrate", "status", "--url", &db.conninfo, "--dir", dir, "--exit-code"]));
}

fn tar_gz(prefix: &str, files: &[(String, String)]) -> Vec<u8> {
    let mut b = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
    for (name, text) in files {
        let mut h = tar::Header::new_ustar();
        h.set_size(text.len() as u64);
        h.set_mode(0o644);
        b.append_data(&mut h, format!("{prefix}{name}"), text.as_bytes()).expect("append");
    }
    b.into_inner().expect("tar").finish().expect("gzip")
}

// --- An HTTP server ---------------------------------------------------------------------------

struct Request {
    /// The path and query.
    target: String,
    host: String,
    authorization: Option<String>,
}

struct Response {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Response {
    fn ok(body: impl Into<Vec<u8>>) -> Response {
        Response { status: 200, headers: vec![], body: body.into() }
    }

    fn status(status: u16) -> Response {
        Response { status, headers: vec![], body: vec![] }
    }
}

/// Answers on a free port of this machine for as long as the test process lives.
struct Server {
    host: String,
    /// The targets asked for, in order.
    seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(answer: impl Fn(&Request) -> Response + Send + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let host = listener.local_addr().expect("address").to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = serve(stream, &answer, &log);
            }
        });
        Server { host, seen }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }
}

/// One request per connection.
fn serve(mut stream: TcpStream, answer: &impl Fn(&Request) -> Response, log: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().transpose()?.unwrap_or_default();
    let mut request = Request { target: first.split(' ').nth(1).unwrap_or_default().to_owned(), host: String::new(), authorization: None };
    for line in lines {
        let line = line?;
        let Some((name, value)) = line.split_once(": ") else { break };
        match name.to_ascii_lowercase().as_str() {
            "host" => value.clone_into(&mut request.host),
            "authorization" => request.authorization = Some(value.to_owned()),
            _ => {}
        }
    }
    log.lock().expect("lock").push(request.target.clone());
    let r = answer(&request);
    write!(stream, "HTTP/1.1 {} Status\r\nConnection: close\r\nContent-Length: {}\r\n", r.status, r.body.len())?;
    for (name, value) in &r.headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    stream.write_all(b"\r\n")?;
    stream.write_all(&r.body)
}

// --- git --------------------------------------------------------------------------------------

/// A git repository to fetch from.
struct Repo(Temp);

impl Repo {
    fn new() -> Repo {
        let repo = Repo(Temp::new());
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(["-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(&self.0.0)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
        String::from_utf8(out.stdout).expect("UTF-8").trim().to_owned()
    }

    fn commit(&self, dir: &str, files: &[(String, String)]) -> String {
        let path = self.0.0.join(dir);
        std::fs::create_dir_all(&path).expect("mkdir");
        for (name, text) in files {
            std::fs::write(path.join(name), text).expect("write");
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--message=x"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn url(&self, fragment: &str) -> String {
        let path = self.0.0.to_string_lossy().replace('\\', "/");
        format!("git+file://{}{path}{fragment}", if path.starts_with('/') { "" } else { "/" })
    }
}

#[test]
fn apply_from_a_git_ref() {
    let (home, repo) = (Temp::new(), Repo::new());
    let first = repo.commit("db/migrations", &hashed(&[("1_users.sql", USERS)]));
    repo.git(&["tag", "--annotate", "--message=x", "v1"]);
    repo.commit("db/migrations", &two_migrations());

    for reference in ["main", ""] {
        applies(&home, &repo.url(&format!("#{reference}:db/migrations")));
    }
    // An older tag or commit has the first migration only.
    for reference in ["v1", first.as_str()] {
        let db = TestDb::new();
        let dir = repo.url(&format!("#{reference}:db/migrations/"));
        ok(&pgmig_in(&home, &["migrate", "apply", "--url", &db.conninfo, "--dir", &dir]));
        assert!(has_table(&db, "users") && !has_table(&db, "orders"), "{reference}");
    }

    let e = fails(&home, &["migrate", "ls", "--dir", &repo.url("#main")]);
    assert!(e.contains("no migrations in its root") && e.contains("\"db/migrations\""), "{e}");
    let e = fails(&home, &["migrate", "ls", "--dir", &repo.url("#nope:db/migrations")]);
    assert!(e.contains("git fetch failed") && e.contains("nope"), "{e}");
}

/// pgmig in a git hook: git's own variables name the repository of the hook.
#[test]
fn a_git_ref_from_inside_a_hook() {
    let (home, repo, other) = (Temp::new(), Repo::new(), Repo::new());
    repo.commit("m", &two_migrations());
    let head = other.commit("x", &[("a".into(), "a".into())]);
    let out = Command::new(env!("CARGO_BIN_EXE_pgmig"))
        .args(["migrate", "validate", "--dir", &repo.url("#main:m")])
        .current_dir(&home.0)
        .env("GIT_DIR", other.0.0.join(".git"))
        .env("GIT_INDEX_FILE", other.0.0.join(".git/index"))
        .env("GIT_OBJECT_DIRECTORY", other.0.0.join(".git/objects"))
        .output()
        .expect("run pgmig");
    ok(&out);
    assert_eq!(other.git(&["rev-parse", "HEAD"]), head);
    assert!(!other.0.0.join(".git/FETCH_HEAD").exists());
}

// --- Tarballs ---------------------------------------------------------------------------------

#[test]
fn apply_from_a_tarball_url() {
    let home = Temp::new();
    let archive = tar_gz("app-1.2/migrations/", &two_migrations());
    let server = Server::start(move |r| match r.target.as_str() {
        "/app.tar.gz" => Response::ok(archive.clone()),
        "/private.tar.gz?sig=s3cret" if r.authorization.as_deref() == Some("Basic Ym9iOmh1bnRlcjI=") => Response::ok(archive.clone()),
        "/moved.tar.gz" => Response { status: 302, headers: vec![("Location", "http://example.com/x".into())], body: vec![] },
        "/page?sig=s3cret" => Response::ok("<html>"),
        _ => Response::status(404),
    });
    let host = &server.host;
    applies(&home, &format!("http://{host}/app.tar.gz#app-1.2/migrations"));

    // Once per command: a second download could be another version.
    let before = server.seen().len();
    let (shadow, _db) = shadow_arg();
    let private = format!("http://bob:hunter2@{host}/private.tar.gz?sig=s3cret#app-1.2/migrations");
    let out = pgmig_in(&home, &["migrate", "ls", "--dir", &private, "--format", "json"]);
    ok(&out);
    assert_eq!(server.seen().len(), before + 1);
    let ls: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(ls["dir"], json!(format!("http://{host}/private.tar.gz?...#app-1.2/migrations")));
    ok(&pgmig_in(&home, &["migrate", "lint", &private, "--shadow", &shadow]));

    // As a state, too.
    let (shadow, _db) = shadow_arg();
    let out = pgmig_in(&home, &["schema", "inspect", &private, "--shadow", &shadow]);
    ok(&out);
    assert!(String::from_utf8_lossy(&out.stdout).contains("orders"));

    let ls = |path: &str| fails(&home, &["migrate", "ls", "--dir", &format!("http://bob:hunter2@{host}{path}")]);
    for (path, message) in [
        ("/app.tar.gz", "no migrations in its root; pgmig.sum is in \"app-1.2/migrations\""),
        ("/page?sig=s3cret", "not a .tar.gz or .tar archive"),
        ("/missing", "status 404"),
        ("/moved.tar.gz", "status 302"),
    ] {
        let e = ls(path);
        assert!(e.contains(message), "{path}: {e}");
        assert!(!e.contains("hunter2") && !e.contains("s3cret"), "{e}");
    }
}

/// Every database of a rollout gets the migrations the first one got, also when what the URL serves changes
/// meanwhile.
#[test]
fn a_rollout_fetches_the_directory_once() {
    let home = Temp::new();
    let (first, later) = (tar_gz("", &hashed(&[("1_users.sql", USERS)])), tar_gz("", &two_migrations()));
    let fetched = AtomicU32::new(0);
    let server =
        Server::start(move |_| Response::ok(if fetched.fetch_add(1, Ordering::Relaxed) == 0 { first.clone() } else { later.clone() }));
    let dbs = [TestDb::new(), TestDb::new()];
    let mut config = format!("[migrations]\ndir = \"http://{}/app.tar.gz\"\n", server.host);
    for (i, db) in dbs.iter().enumerate() {
        let url = Value::from(db.conninfo.as_str());
        config += &format!("[env.e{i}]\nurl = {url}\n[[rollout.stages]]\nname = \"s{i}\"\nenvs = [\"e{i}\"]\n");
    }
    std::fs::write(home.0.join("pgmig.toml"), config).expect("write");
    ok(&pgmig_in(&home, &["migrate", "apply", "--rollout"]));
    assert_eq!(server.seen().len(), 1);
    for db in &dbs {
        assert!(has_table(db, "users") && !has_table(db, "orders"));
    }
}

/// What is fetched is checked against its sum file before a statement runs.
#[test]
fn a_tarball_that_does_not_match_its_sum_file() {
    let home = Temp::new();
    let mut files = two_migrations();
    files[1].1.push_str("DROP TABLE users;\n");
    let edited = tar_gz("", &files);
    let unhashed = tar_gz("", &files[..2]);
    let server = Server::start(move |r| Response::ok(if r.target == "/edited" { edited.clone() } else { unhashed.clone() }));
    let db = TestDb::new();
    for (path, message) in [("edited", "2_orders.sql"), ("unhashed", "no sum file")] {
        let e = fails(&home, &["migrate", "apply", "--url", &db.conninfo, "--dir", &format!("http://{}/{path}", server.host)]);
        assert!(e.contains(message), "{e}");
    }
    assert!(!has_table(&db, "users"));
}

// --- OCI --------------------------------------------------------------------------------------

fn digest(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// A registry's content: manifests and blobs of the repository `team/app` by path.
#[derive(Default)]
struct Content(BTreeMap<String, Vec<u8>>);

impl Content {
    /// Push an artifact with these layers (media type, title, bytes); returns its digest.
    fn push(&mut self, tag: &str, layers: &[(&str, Option<&str>, Vec<u8>)]) -> String {
        let layers: Vec<Value> = layers
            .iter()
            .map(|(media, title, bytes)| {
                self.0.insert(format!("/v2/team/app/blobs/{}", digest(bytes)), bytes.clone());
                let mut layer = json!({"mediaType": media, "digest": digest(bytes), "size": bytes.len()});
                if let Some(title) = title {
                    layer["annotations"] = json!({"org.opencontainers.image.title": title});
                }
                layer
            })
            .collect();
        self.manifest(tag, &json!({"schemaVersion": 2, "layers": layers}))
    }

    fn manifest(&mut self, tag: &str, manifest: &Value) -> String {
        let bytes = serde_json::to_vec(manifest).expect("JSON");
        let digest = digest(&bytes);
        for reference in [tag, &digest] {
            self.0.insert(format!("/v2/team/app/manifests/{reference}"), bytes.clone());
        }
        digest
    }

    fn get(&self, target: &str) -> Response {
        self.0.get(target).map_or_else(|| Response::status(404), |b| Response::ok(b.clone()))
    }
}

const TAR: &str = "application/vnd.oci.image.layer.v1.tar";
const TAR_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

#[test]
fn apply_from_an_oci_artifact() {
    let home = Temp::new();
    let mut content = Content::default();
    let archive = tar_gz("migrations/", &two_migrations());
    let by_digest = content.push("dir", &[(TAR_GZIP, Some("migrations"), archive.clone())]);
    // One layer per file, under the media type tools give any file.
    let mut files: Vec<(&str, Option<&str>, Vec<u8>)> = vec![(TAR, Some("README.md"), b"hello".to_vec())];
    let list = two_migrations();
    files.extend(list.iter().map(|(name, text)| (TAR, Some(name.as_str()), text.clone().into_bytes())));
    content.push("files", &files);
    content.manifest("index", &json!({"schemaVersion": 2, "manifests": []}));
    // Another artifact served under a digest.
    let wrong = digest(b"wrong");
    let other = content.0["/v2/team/app/manifests/dir"].clone();
    content.0.insert(format!("/v2/team/app/manifests/{wrong}"), other);
    content.push("damaged", &[(TAR_GZIP, None, archive.clone())]);
    let blob = format!("/v2/team/app/blobs/{}", digest(&archive));
    let server = Server::start(move |r| content.get(&r.target));

    let oci = |rest: &str| format!("oci://{}/team/app{rest}", server.host);
    applies(&home, &oci(":dir#migrations"));
    applies(&home, &oci(&format!("@{by_digest}#migrations")));
    applies(&home, &oci(":files"));
    assert!(server.seen().contains(&blob));

    let digest_error = format!("something else than {wrong}");
    for (rest, message) in [
        (":index".to_owned(), "index of several manifests"),
        (":none".to_owned(), "no manifests/none"),
        (format!("@{wrong}#migrations"), digest_error.as_str()),
        (":files#migrations".to_owned(), "no migrations in \"migrations\""),
    ] {
        let e = fails(&home, &["migrate", "ls", "--dir", &oci(&rest)]);
        assert!(e.contains(message), "{rest}: {e}");
    }
}

/// A layer that is not what its digest says never reaches the database.
#[test]
fn an_oci_layer_with_the_wrong_digest() {
    let home = Temp::new();
    let mut content = Content::default();
    let archive = tar_gz("", &two_migrations());
    content.push("v1", &[(TAR_GZIP, None, archive.clone())]);
    let swapped = tar_gz("", &hashed(&[("1_other.sql", "CREATE TABLE other (id int);\n")]));
    content.0.insert(format!("/v2/team/app/blobs/{}", digest(&archive)), swapped);
    let server = Server::start(move |r| content.get(&r.target));
    let db = TestDb::new();
    let e = fails(&home, &["migrate", "apply", "--url", &db.conninfo, "--dir", &format!("oci://{}/team/app:v1", server.host)]);
    assert!(e.contains("something else than sha256:"), "{e}");
    assert!(!has_table(&db, "other"));
}

#[test]
fn a_private_oci_registry() {
    let home = Temp::new();
    let mut content = Content::default();
    content.push("v1", &[(TAR_GZIP, None, tar_gz("", &two_migrations()))]);
    let server = Server::start(move |r| match (r.target.split('?').next(), r.authorization.as_deref()) {
        (Some("/token"), Some("Basic Ym9iOmh1bnRlcjI=")) if r.target == "/token?scope=repository%3Ateam%2Fapp%3Apull&service=reg" => {
            Response::ok(r#"{"token":"t0k"}"#)
        }
        (Some("/token"), _) => Response::status(401),
        (_, Some("Bearer t0k")) => content.get(&r.target),
        _ => {
            let challenge = format!(r#"Bearer realm="http://{}/token",service="reg",scope="x""#, r.host);
            Response { headers: vec![("WWW-Authenticate", challenge)], ..Response::status(401) }
        }
    });
    let dir = format!("oci://{}/team/app:v1", server.host);
    let e = fails(&home, &["migrate", "ls", "--dir", &dir]);
    assert!(e.contains("no login is stored"), "{e}");

    let config = |auth: &str| {
        let config = json!({"auths": {&server.host: {"auth": auth}}});
        std::fs::write(home.0.join("config.json"), config.to_string()).expect("write config");
    };
    config("Ym9iOndyb25n");
    let e = fails(&home, &["migrate", "ls", "--dir", &dir]);
    assert!(e.contains("with the login stored for it") && !e.contains("wrong"), "{e}");
    config("Ym9iOmh1bnRlcjI=");
    applies(&home, &dir);
}

// --- Commands ---------------------------------------------------------------------------------

/// Commands that write to the directory refuse a remote one, and make no directory named like the URL.
#[test]
fn commands_that_write_need_a_directory_on_disk() {
    let home = Temp::new();
    let schema = home.0.join("schema.sql");
    std::fs::write(&schema, USERS).expect("write");
    let schema = schema.to_string_lossy().into_owned();
    let url = "https://bob:hunter2@example.invalid/a.tar.gz";
    for args in [
        &["migrate", "hash"][..],
        &["migrate", "new", "x"],
        &["migrate", "diff", "x", "--to", &schema],
        &["migrate", "baseline", "x", "--url", "host=127.0.0.1 port=1"],
        &["migrate", "checkpoint"],
        &["migrate", "import", "--from", "prefixed"],
        &["migrate", "rm", "1"],
        &["migrate", "rebase", "1"],
    ] {
        let out = pgmig_in(&home, &[args, &["--dir", url, "--format", "json"]].concat());
        let e: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        let message = e["message"].as_str().unwrap_or_default();
        assert_eq!((out.status.code(), &e["code"]), (Some(2), &json!("usage")), "{args:?}: {e}");
        assert!(message.contains("https://example.invalid/a.tar.gz is remote"), "{args:?}: {message}");
    }
    assert_eq!(entries(&home.0), ["schema.sql"]);
}

/// No message repeats a password, not even of a URL that is refused because the password is not encoded.
#[test]
fn messages_hold_no_password() {
    let home = Temp::new();
    for scheme in ["https", "git+https", "git+ssh"] {
        for password in ["hun%2Fter2", "hun/ter2", "hun#ter2", "hun?ter2"] {
            let url = format!("{scheme}://bob:{password}@127.0.0.1:1/a.tgz#m");
            for args in [&["migrate", "ls", "--dir", &url][..], &["migrate", "hash", "--dir", &url], &["schema", "fmt", &url]] {
                let out = pgmig_in(&home, args);
                let e = stderr(&out);
                assert!(!out.status.success(), "{args:?}");
                assert!(!e.contains("ter2") && !e.contains("hun") && e.contains("127.0.0.1:1/a.tgz#m"), "{args:?}: {e}");
            }
        }
    }
}

fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir).expect("read").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect()
}

#[test]
fn json_error_code() {
    let out = pgmig_in(&Temp::new(), &["migrate", "ls", "--dir", "http://example.com/a.tar.gz", "--format", "json"]);
    let e: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(e["code"], json!("remote"));
    assert!(e["message"].as_str().is_some_and(|m| m.contains("use https")), "{e}");
}

/// `[migrations] dir` in the config file, with the ref from a variable.
#[test]
fn a_git_ref_in_the_config_file() {
    let (home, repo) = (Temp::new(), Repo::new());
    repo.commit("m", &two_migrations());
    let config = format!("[migrations]\ndir = \"{}\"\n", repo.url("#${REF}:m"));
    std::fs::write(home.0.join("pgmig.toml"), config).expect("write config");
    ok(&pgmig_in(&home, &["migrate", "validate", "--var", "REF=main"]));
}
