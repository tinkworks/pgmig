//! `drift check --webhook`: the report as an HTTP server on this machine receives it.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::Output;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::support::{SqlFile, TestDb, pgmig, shadow_arg};

const USERS: &str = "CREATE TABLE users (id int PRIMARY KEY);\n";

struct Request {
    /// The method, path and query.
    line: String,
    /// Names in lower case.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// Answers every request with one status line and headers, for as long as the test process lives.
struct Server {
    host: String,
    seen: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    fn start(answer: &'static str) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let host = listener.local_addr().expect("address").to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = serve(stream, answer, &log);
            }
        });
        Server { host, seen }
    }

    /// The requests received since the last call. Each was recorded before it was answered, so those
    /// of a command that has exited are all here.
    fn take(&self) -> Vec<Request> {
        std::mem::take(&mut *self.seen.lock().expect("lock"))
    }
}

fn serve(mut stream: TcpStream, answer: &str, log: &Mutex<Vec<Request>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut request = Request { line: line.trim_end().to_owned(), headers: vec![], body: vec![] };
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(": ") else { break };
        request.headers.push((name.to_ascii_lowercase(), value.to_owned()));
    }
    let length = request.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    request.body = vec![0; length];
    reader.read_exact(&mut request.body)?;
    log.lock().expect("lock").push(request);
    write!(stream, "HTTP/1.1 {answer}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(bytes)))
}

/// `drift check` of `db` against `desired`, with `extra` flags.
fn check(db: &TestDb, desired: &SqlFile, extra: &[&str]) -> Output {
    let (shadow, _keep) = shadow_arg();
    let to = desired.path();
    let mut args = vec!["drift", "check", "--url", &db.conninfo, "--to", &to, "--shadow", &shadow];
    args.extend_from_slice(extra);
    pgmig(&args)
}

#[test]
fn the_report_is_posted_on_drift_only() {
    let server = Server::start("204 No Content");
    let url = format!("http://bob:p%40ss@{}/hooks/s3cret?t=1", server.host);
    let (db, desired) = (TestDb::new(), SqlFile::new(USERS));
    db.connect().batch(USERS).expect("users");

    let out = check(&db, &desired, &["--webhook", &url]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(server.take().is_empty(), "posted without drift");

    db.connect().batch("ALTER TABLE users ADD COLUMN email text").expect("drift by hand");
    let out = check(&db, &desired, &["--webhook", &url, "--format", "json"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let mut printed = json(&out.stdout);
    let delivery = printed.as_object_mut().and_then(|o| o.remove("webhook")).expect("webhook");
    assert_eq!(delivery, serde_json::json!({"host": format!("http://{}", server.host), "delivered": true, "error": null}));

    let seen = server.take();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].line, "POST /hooks/s3cret?t=1 HTTP/1.1");
    assert_eq!(seen[0].header("content-type"), Some("application/json"));
    // bob:p@ss
    assert_eq!(seen[0].header("authorization"), Some("Basic Ym9iOnBAc3M="));
    let posted = json(&seen[0].body);
    assert_eq!(posted, printed, "the report posted is the report printed");
    assert_eq!(posted["drifted"], true);
    assert_eq!(posted["target"]["source"], "--url");
    assert!(posted["sql"].as_str().is_some_and(|s| s.contains("DROP COLUMN email")), "{posted}");

    // As text: the plan alone on stdout, and no more of the URL than its host.
    let out = check(&db, &desired, &["--webhook", &url]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains(&format!("report posted to http://{}\n", server.host)), "{}", stderr(&out));
    assert!(!stderr(&out).contains("s3cret"), "{}", stderr(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout), posted["sql"].as_str().expect("sql"));
    assert_eq!(server.take().len(), 1);
}

#[test]
fn a_report_that_is_not_delivered_is_printed_and_exits_1() {
    let (db, desired) = (TestDb::new(), SqlFile::new(USERS));
    let elsewhere = Server::start("200 OK");
    let redirect: &'static str = Box::leak(format!("307 Temporary Redirect\r\nLocation: http://{}/", elsewhere.host).into_boxed_str());
    for (answer, status) in [("500 Oops", "500"), (redirect, "307")] {
        let server = Server::start(answer);
        let url = format!("http://{}/s3cret", server.host);
        let out = check(&db, &desired, &["--webhook", &url]);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(String::from_utf8_lossy(&out.stdout).contains("CREATE TABLE public.users"));
        let want = format!("error: the drift webhook at http://{}: the server answered with status {status}", server.host);
        assert!(stderr(&out).contains(&want) && !stderr(&out).contains("s3cret"), "{}", stderr(&out));
        assert_eq!(server.take().len(), 1, "one attempt");
    }
    assert!(elsewhere.take().is_empty(), "the redirect was followed");

    // Nobody listens: the port of a listener that is gone.
    let host = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).expect("bind").to_string();
    let out = check(&db, &desired, &["--webhook", &format!("http://{host}/s3cret"), "--format", "json"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let printed = json(&out.stdout);
    assert_eq!((&printed["drifted"], &printed["webhook"]["delivered"]), (&Value::Bool(true), &Value::Bool(false)));
    let error = printed["webhook"]["error"].as_str().expect("error");
    assert!(error.contains(&host) && !error.contains("s3cret"), "{error}");
}

#[test]
fn the_url_comes_from_the_config_file_and_is_checked_first() {
    let server = Server::start("200 OK");
    let (db, desired) = (TestDb::new(), SqlFile::new(USERS));
    let config = SqlFile::new("[drift]\nwebhook = \"http://${HOOK}\"\n");
    let var = format!("HOOK={}/from-config", server.host);
    let from_config = ["--config", &config.path(), "--var", &var];
    let out = check(&db, &desired, &from_config);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(server.take()[0].line, "POST /from-config HTTP/1.1");

    // The flag wins.
    let flag = format!("http://{}/from-flag", server.host);
    let out = check(&db, &desired, &[&from_config[..], &["--webhook", &flag]].concat());
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(server.take()[0].line, "POST /from-flag HTTP/1.1");

    // A bad URL is a usage error with or without drift.
    db.connect().batch(USERS).expect("users");
    for bad in ["http://example.com/s3cret", "s3cret", ""] {
        let out = check(&db, &desired, &["--webhook", bad, "--format", "json"]);
        assert_eq!(out.status.code(), Some(2), "{bad}: {}", stderr(&out));
        let error = json(&out.stdout);
        assert_eq!(error["code"], "usage");
        assert!(!error.to_string().contains("s3cret"), "{error}");
    }
}
