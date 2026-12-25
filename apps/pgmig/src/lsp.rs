//! `pgmig lsp`: a language server over stdin and stdout. It publishes the errors of `schema validate` and
//! the findings of `migrate lint` as diagnostics, for the files as they are on disk: when the client is
//! ready, and after each save.
//!
//! An editor starts the server by opening a directory, before anyone read its files. So without
//! `--trust-workspace` nothing that only the config file names is used: no command, remote directory or
//! shadow server, and no SQL file either, because a `COPY` in one reads and writes the user's files, and
//! pgmem has no option to refuse that (tinkworks/pgmem#512). A remote `[migrations] dir` is never
//! linted here.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Context;
use pgmig::api::{self, ApiError};
use pgmig::config::Settings;
use pgmig::{ShadowSpec, Source};
use serde_json::{Value, json};

use crate::{Cli, LspArgs};

/// The largest message read: a client sends the whole text of a file it opens.
const MAX_MESSAGE: usize = 64 << 20;
/// How long a check may go on after the client is gone, so a real Postgres shadow is still wiped.
const GRACE: Duration = Duration::from_secs(10);

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const NOT_INITIALIZED: i32 = -32002;

const SEVERITY_ERROR: u8 = 1;
const SEVERITY_WARNING: u8 = 2;

/// Serves until the client sends `exit` or closes stdin. As the protocol asks, the status is 0 only
/// when a `shutdown` request came first.
pub fn serve(cli: &Cli, args: &LspArgs) -> anyhow::Result<ExitCode> {
    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        read_messages(&mut std::io::stdin().lock(), &sender);
        // The main thread may be in a check whose SQL never ends.
        drop(sender);
        std::thread::sleep(GRACE);
        std::process::exit(1);
    });
    let mut server =
        Server { cli, args, state: State::New, stale: false, open: HashMap::new(), found: Found::default(), sent: BTreeMap::new() };
    loop {
        // Messages already here go first: a check answers for all the saves before it.
        let message = match messages.try_recv() {
            Ok(message) => message,
            Err(mpsc::TryRecvError::Empty) => {
                if std::mem::take(&mut server.stale) {
                    server.check()?;
                    continue;
                }
                match messages.recv() {
                    Ok(message) => message,
                    Err(_) => break,
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
        };
        server.handle(message)?;
    }
    Ok(if server.state == State::ShutDown { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Sends each message, `None` for one that is not JSON, until `exit`, the end of the input or a
/// header that cannot be read (there is no telling where the next message starts).
fn read_messages(input: &mut impl BufRead, sender: &mpsc::Sender<Option<Value>>) {
    while let Ok(Some(body)) = read_body(input) {
        let message = serde_json::from_slice::<Value>(&body).ok();
        let exit = message.as_ref().is_some_and(|m| m["method"] == "exit");
        if exit || sender.send(message).is_err() {
            return;
        }
    }
}

/// The body of the next message: headers, of which `Content-Length` is needed, an empty line, the body.
fn read_body(input: &mut impl BufRead) -> std::io::Result<Option<Vec<u8>>> {
    let bad = |message: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, message);
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.by_ref().take(4096).read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or_else(|| bad("not a header"))?;
        if name.eq_ignore_ascii_case("Content-Length") {
            length = Some(value.trim().parse::<usize>().map_err(|_| bad("not a length"))?);
        }
    }
    let length = length.filter(|&n| n <= MAX_MESSAGE).ok_or_else(|| bad("no usable Content-Length"))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}

fn send(message: &Value) -> anyhow::Result<()> {
    let body = message.to_string();
    let mut out = std::io::stdout().lock();
    write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|()| out.flush()).context("writing to the client")
}

fn notify(method: &str, params: &Value) -> anyhow::Result<()> {
    send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
}

fn refuse(id: &Value, code: i32, message: &str) -> anyhow::Result<()> {
    send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    Running,
    ShutDown,
}

/// What a check found.
#[derive(Default)]
struct Found {
    /// By absolute path.
    diagnostics: BTreeMap<PathBuf, Vec<Value>>,
    /// Errors that are in no file, and what was not checked.
    messages: Vec<(u8, String)>,
}

struct Server<'a> {
    cli: &'a Cli,
    args: &'a LspArgs,
    state: State,
    /// Something was saved since the last check.
    stale: bool,
    /// The URI the client uses for each file it has open, by canonical path.
    open: HashMap<PathBuf, String>,
    found: Found,
    /// The diagnostics the client has, by URI.
    sent: BTreeMap<String, Vec<Value>>,
}

impl Server<'_> {
    fn handle(&mut self, message: Option<Value>) -> anyhow::Result<()> {
        let Some(message) = message else { return refuse(&Value::Null, PARSE_ERROR, "the message is not JSON") };
        // A message without a method is a response, and the server asks nothing.
        let Some(method) = message["method"].as_str() else { return Ok(()) };
        match message.get("id") {
            Some(id) => self.request(id, method, &message["params"]),
            None => self.notification(method, &message["params"]),
        }
    }

    fn request(&mut self, id: &Value, method: &str, params: &Value) -> anyhow::Result<()> {
        let result = match (self.state, method) {
            (State::New, "initialize") => {
                enter_root(params)?;
                self.state = State::Running;
                json!({
                    "capabilities": {"textDocumentSync": {"openClose": true, "change": 0, "save": {"includeText": false}}},
                    "serverInfo": {"name": "pgmig", "version": env!("CARGO_PKG_VERSION")},
                })
            }
            (State::New, _) => return refuse(id, NOT_INITIALIZED, "the first request must be `initialize`"),
            (State::Running, "shutdown") => {
                self.state = State::ShutDown;
                self.stale = false;
                Value::Null
            }
            (State::Running, "initialize") | (State::ShutDown, _) => return refuse(id, INVALID_REQUEST, "not allowed in this state"),
            (State::Running, _) => return refuse(id, METHOD_NOT_FOUND, "unknown method"),
        };
        send(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    fn notification(&mut self, method: &str, params: &Value) -> anyhow::Result<()> {
        if self.state != State::Running {
            return Ok(());
        }
        let uri = params["textDocument"]["uri"].as_str();
        let file = uri.and_then(path_of).map(|path| canonical(&path));
        match method {
            "initialized" | "textDocument/didSave" | "workspace/didChangeWatchedFiles" => self.stale = true,
            "textDocument/didOpen" => {
                if let (Some(file), Some(uri)) = (file, uri) {
                    self.open.insert(file, uri.to_owned());
                    self.publish()?;
                }
            }
            "textDocument/didClose" => {
                if let Some(file) = file {
                    self.open.remove(&file);
                    self.publish()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn check(&mut self) -> anyhow::Result<()> {
        let mut found = Found::default();
        // Read again each time: the config file is one of the files being edited.
        match crate::load_settings(self.cli) {
            Ok(loaded) => {
                found.schema(self.args, &loaded.settings);
                found.migrations(self.args, &loaded.settings);
            }
            Err(e) => found.config(self.cli, e),
        }
        for (kind, text) in &found.messages {
            if !self.found.messages.iter().any(|(_, before)| before == text) {
                notify("window/showMessage", &json!({"type": kind, "message": format!("pgmig: {text}")}))?;
            }
        }
        self.found = found;
        self.publish()
    }

    /// Sends the diagnostics of each file where they are not what the client has.
    fn publish(&mut self) -> anyhow::Result<()> {
        let mut now: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for (path, diagnostics) in &self.found.diagnostics {
            let uri = self.open.get(&canonical(path)).cloned().unwrap_or_else(|| uri_of(path));
            now.entry(uri).or_default().extend(diagnostics.iter().cloned());
        }
        for uri in self.sent.keys().filter(|uri| !now.contains_key(*uri)) {
            notify("textDocument/publishDiagnostics", &json!({"uri": uri, "diagnostics": []}))?;
        }
        for (uri, diagnostics) in now.iter().filter(|(uri, diagnostics)| self.sent.get(*uri) != Some(diagnostics)) {
            notify("textDocument/publishDiagnostics", &json!({"uri": uri, "diagnostics": diagnostics}))?;
        }
        self.sent = now;
        Ok(())
    }
}

impl Found {
    /// `schema validate` of the sources on the command line, else of `to`.
    fn schema(&mut self, args: &LspArgs, settings: &Settings) {
        let configured = args.source.is_empty();
        let sources = if configured { settings.to.clone().unwrap_or_default() } else { args.source.clone() };
        // A database has no files, so `to` naming one leaves nothing to check.
        if sources.is_empty() || (configured && sources.iter().any(|s| matches!(Source::parse(s), Source::Database(_)))) {
            return;
        }
        if configured && !args.trust_workspace {
            return self.untrusted("the schema is not checked: only the config file names it (`to`), and checking runs its SQL");
        }
        let Some(shadow) = self.shadow(args, settings) else { return };
        match api::schema_validate(&api::ValidateRequest { source: Source::parse_all(&sources), shadow: ShadowSpec::parse(&shadow) }) {
            Ok(res) => res.diagnostics.iter().for_each(|e| self.error(e)),
            Err(e) => self.error(&e),
        }
    }

    /// `migrate lint` of a migration directory on disk; a remote one has no files to show findings in.
    fn migrations(&mut self, args: &LspArgs, settings: &Settings) {
        let Some(dir) = args.dir.dir.clone().or_else(|| settings.migrations_dir.clone().map(PathBuf::from)) else { return };
        if dir.to_str().is_some_and(pgmig::is_remote) {
            return self.message(SEVERITY_WARNING, "the migrations are not linted: the migration directory is a remote one".to_owned());
        }
        if args.dir.dir.is_none() && !args.trust_workspace {
            return self.untrusted("the migrations are not linted: only the config file names them (`dir`), and linting runs their SQL");
        }
        let Some(shadow) = self.shadow(args, settings) else { return };
        let report = crate::lint_config(settings).and_then(|config| {
            let options = pgmig_lint::Options::default();
            Ok(pgmig_lint::lint_dir(&dir, &config, &pgmig_lint::default_rules(), &shadow, &options).map_err(crate::lint_error)?)
        });
        match report {
            Ok(report) => {
                for f in &report.findings {
                    let severity = if f.level == pgmig_lint::Level::Error { SEVERITY_ERROR } else { SEVERITY_WARNING };
                    self.add(&f.file, (f.line, f.col), severity, &f.rule, &f.message);
                }
            }
            Err(e) => self.any_error(&e),
        }
    }

    /// Everything wrong with the config file, or why it could not be used.
    fn config(&mut self, cli: &Cli, error: anyhow::Error) {
        let request = pgmig::config::parse_vars(&cli.vars).map(|vars| api::ConfigValidateRequest {
            path: cli.config.clone().unwrap_or_else(|| PathBuf::from(pgmig::config::FILE_NAME)),
            env: cli.env.clone(),
            vars,
        });
        match request.map(|request| api::config_validate(&request)) {
            Ok(Ok(res)) if !res.is_valid() => res.diagnostics.iter().for_each(|e| self.error(e)),
            _ => self.any_error(&error),
        }
    }

    /// The shadow database, or `None` when it is a server that only the config file names.
    fn shadow(&mut self, args: &LspArgs, settings: &Settings) -> Option<String> {
        if let Some(shadow) = &args.shadow.shadow {
            return Some(shadow.clone());
        }
        let shadow = settings.shadow.clone().unwrap_or_else(|| "pgmem".to_owned());
        if shadow != "pgmem" && !args.trust_workspace {
            self.untrusted("nothing is checked: `shadow` in the config file names a server");
            return None;
        }
        Some(shadow)
    }

    fn untrusted(&mut self, what: &str) {
        self.message(SEVERITY_WARNING, format!("{what}. Start the server with --trust-workspace to use it"));
    }

    fn message(&mut self, kind: u8, text: String) {
        if !self.messages.iter().any(|(_, t)| *t == text) {
            self.messages.push((kind, text));
        }
    }

    fn any_error(&mut self, e: &anyhow::Error) {
        match e.downcast_ref::<ApiError>() {
            Some(e) => self.error(e),
            None => self.message(SEVERITY_ERROR, e.to_string()),
        }
    }

    /// An error at its place in a file; one that is in no file is a message.
    fn error(&mut self, e: &ApiError) {
        let Some(file) = e.file.as_ref().filter(|f| f.is_file()) else {
            return self.message(SEVERITY_ERROR, e.message.clone());
        };
        let at = (e.line.unwrap_or(1), e.col.unwrap_or(1));
        // The message starts with the place, which the client shows by itself.
        let message = [format!("{}:{}:{}: ", file.display(), at.0, at.1), format!("{}: ", file.display())]
            .iter()
            .find_map(|place| e.message.strip_prefix(place.as_str()))
            .unwrap_or(&e.message);
        self.add(file, at, SEVERITY_ERROR, e.code.as_str(), message);
    }

    fn add(&mut self, file: &Path, (line, col): (u32, u32), severity: u8, code: &str, message: &str) {
        let path = std::path::absolute(file).unwrap_or_else(|_| file.to_owned());
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let (start, end) = word(&text, line, col);
        let line = line.saturating_sub(1);
        let diagnostic = json!({
            "range": {"start": {"line": line, "character": start}, "end": {"line": line, "character": end}},
            "severity": severity,
            "code": code,
            "source": "pgmig",
            "message": message,
        });
        let list = self.diagnostics.entry(path).or_default();
        // `to` can be the migration directory too: both checks then find the statement that fails.
        if !list.contains(&diagnostic) {
            list.push(diagnostic);
        }
    }
}

/// Makes the client's first workspace folder the current directory, where the config file and the paths
/// in it are looked up. Without one the server stays where it was started.
fn enter_root(params: &Value) -> anyhow::Result<()> {
    let root = params["workspaceFolders"][0]["uri"].as_str().or_else(|| params["rootUri"].as_str()).and_then(path_of);
    match root {
        Some(root) => std::env::set_current_dir(&root).with_context(|| format!("the workspace folder {}", root.display())),
        None => Ok(()),
    }
}

/// The start and end of the word (or the one character) at a 1-based line and column of characters, in
/// the UTF-16 units the protocol counts in.
fn word(text: &str, line: u32, col: u32) -> (usize, usize) {
    let units = |s: &str| s.chars().map(char::len_utf16).sum::<usize>();
    let line = text.split('\n').nth(line.saturating_sub(1) as usize).unwrap_or("").trim_end_matches('\r');
    let at = line.char_indices().nth(col.saturating_sub(1) as usize).map_or(line.len(), |(i, _)| i);
    let (before, rest) = line.split_at(at);
    let len = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
    let len = len.max(rest.chars().next().map_or(0, char::len_utf8));
    let start = units(before);
    (start, start + units(&rest[..len]))
}

/// One spelling for each file, to compare paths.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// The path of a `file:` URI; `None` for any other (an unsaved buffer, say).
fn path_of(uri: &str) -> Option<PathBuf> {
    let (host, path) = uri.strip_prefix("file://")?.split_once('/')?;
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.bytes();
    while let Some(b) = rest.next() {
        if b == b'%' {
            let mut digit = || (rest.next()? as char).to_digit(16);
            bytes.push(u8::try_from(digit()? * 16 + digit()?).ok()?);
        } else {
            bytes.push(b);
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    match host {
        "" | "localhost" if cfg!(windows) => Some(PathBuf::from(path)),
        "" | "localhost" => Some(PathBuf::from(format!("/{path}"))),
        host if cfg!(windows) => Some(PathBuf::from(format!("//{host}/{path}"))),
        _ => None,
    }
}

/// The `file:` URI of an absolute path.
fn uri_of(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = if cfg!(windows) { path.replace('\\', "/") } else { path.into_owned() };
    let mut uri = match (path.starts_with("//"), path.starts_with('/')) {
        (true, _) if cfg!(windows) => "file:".to_owned(),
        (_, true) => "file://".to_owned(),
        _ => "file:///".to_owned(),
    };
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}
