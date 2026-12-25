//! `pgmig lsp` with a sample client: it does what an editor does, and keeps the diagnostics it is sent.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};

use crate::support::{TestDb, shadow_arg};

/// Far longer than any check takes: only a server that hangs reaches it.
const CAP: Duration = Duration::from_secs(120);

/// A workspace folder, removed on drop. Its name needs escapes in a URI.
struct Workspace(PathBuf);

impl Workspace {
    fn new(files: &[(&str, &str)]) -> Workspace {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("pgmig lsp é {}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(name);
        let workspace = Workspace(root);
        for (name, text) in files {
            workspace.write(name, text);
        }
        workspace
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        std::fs::write(path, text).expect("write file");
    }

    fn uri(&self, name: &str) -> String {
        uri(&self.0.join(name))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn uri(path: &Path) -> String {
    let path = path.to_str().expect("UTF-8").replace('\\', "/").replace(' ', "%20").replace('é', "%C3%A9");
    format!("file:///{}", path.trim_start_matches('/'))
}

struct Editor {
    server: Child,
    stdin: Option<ChildStdin>,
    incoming: Receiver<Value>,
    /// What the editor would show, by URI; a file without diagnostics is not in it.
    diagnostics: BTreeMap<String, Vec<Value>>,
    /// `window/showMessage` texts.
    messages: Vec<String>,
    _shadow: Option<TestDb>,
}

impl Editor {
    fn spawn(args: &[&str]) -> Editor {
        let mut server = Command::new(env!("CARGO_BIN_EXE_pgmig"))
            .arg("lsp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the server");
        let mut out = BufReader::new(server.stdout.take().expect("stdout"));
        let (sender, incoming) = channel();
        std::thread::spawn(move || {
            while let Some(message) = read_message(&mut out) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let stdin = server.stdin.take();
        Editor { server, stdin, incoming, diagnostics: BTreeMap::new(), messages: Vec::new(), _shadow: None }
    }

    /// Opens `workspace`, with the shadow database of the test backend.
    fn open(workspace: &Workspace, args: &[&str]) -> Editor {
        let (shadow, db) = shadow_arg();
        let mut editor = Editor::spawn(&[&["--shadow", &shadow], args].concat());
        editor._shadow = db;
        editor.initialize(workspace);
        editor
    }

    fn initialize(&mut self, workspace: &Workspace) {
        let folders = json!([{"uri": uri(&workspace.0), "name": "test"}]);
        let result = self.request("initialize", json!({"processId": null, "capabilities": {}, "workspaceFolders": folders}));
        assert_eq!(result["result"]["capabilities"]["textDocumentSync"]["openClose"], true, "{result}");
        self.notify("initialized", json!({}));
    }

    fn send_raw(&mut self, body: &str) {
        let stdin = self.stdin.as_mut().expect("stdin");
        write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|()| stdin.flush()).expect("send");
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send_raw(&json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string());
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.send_raw(&json!({"jsonrpc": "2.0", "id": method, "method": method, "params": params}).to_string());
        self.response(&json!(method))
    }

    fn response(&mut self, id: &Value) -> Value {
        loop {
            let message = self.receive();
            if message.get("id") == Some(id) {
                return message;
            }
        }
    }

    /// The next message, taken in as an editor would.
    fn receive(&mut self) -> Value {
        let message = self.incoming.recv_timeout(CAP).expect("a message from the server");
        let params = &message["params"];
        match message["method"].as_str() {
            Some("textDocument/publishDiagnostics") => {
                let uri = params["uri"].as_str().expect("uri").to_owned();
                let list = params["diagnostics"].as_array().expect("diagnostics").clone();
                if list.is_empty() {
                    self.diagnostics.remove(&uri)
                } else {
                    self.diagnostics.insert(uri, list)
                };
            }
            Some("window/showMessage") => self.messages.push(params["message"].as_str().expect("message").to_owned()),
            _ => {}
        }
        message
    }

    fn wait(&mut self, done: impl Fn(&Editor) -> bool) {
        while !done(self) {
            self.receive();
        }
    }

    fn did(&mut self, what: &str, uri: &str) {
        self.notify(
            &format!("textDocument/did{what}"),
            json!({"textDocument": {"uri": uri, "languageId": "sql", "version": 1, "text": ""}}),
        );
    }

    /// Ends the session as the protocol asks and returns the exit status.
    fn quit(mut self) -> Option<i32> {
        assert_eq!(self.request("shutdown", Value::Null)["result"], Value::Null);
        self.notify("exit", Value::Null);
        self.server.wait().expect("wait").code()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        // Its own child, which a failed assertion would leave behind.
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn read_message(out: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if out.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match line.trim_end() {
            "" => break,
            header => length = header.strip_prefix("Content-Length: ").map(|n| n.parse::<usize>().expect("length")),
        }
    }
    let mut body = vec![0; length.expect("Content-Length")];
    out.read_exact(&mut body).ok()?;
    Some(serde_json::from_slice(&body).expect("JSON"))
}

fn range(line: u32, start: u32, end: u32) -> Value {
    json!({"start": {"line": line, "character": start}, "end": {"line": line, "character": end}})
}

#[test]
fn schema_errors_come_and_go_with_saves() {
    // The emoji is one character for Postgres and two UTF-16 units for the editor.
    let bad = "CREATE TABLE a (id integer);\nCREATE TABLE \"😀\" (id nope);\n";
    let ws = Workspace::new(&[("pgmig.toml", "to = \"schema\"\n"), ("schema/a.sql", bad)]);
    let mut editor = Editor::open(&ws, &["--stdio", "--trust-workspace"]);
    let a = ws.uri("schema/a.sql");
    editor.wait(|e| !e.diagnostics.is_empty());
    assert_eq!(editor.diagnostics.keys().collect::<Vec<_>>(), [&a]);
    let [error] = editor.diagnostics[&a].as_slice() else { panic!("{:?}", editor.diagnostics) };
    assert_eq!(error["range"], range(1, 22, 26), "{error}");
    assert_eq!((&error["severity"], &error["code"], &error["source"]), (&json!(1), &json!("load"), &json!("pgmig")));
    let message = error["message"].as_str().expect("message");
    assert!(message.contains("type \"nope\" does not exist") && !message.contains("a.sql"), "{message}");

    // The editor's own spelling of the URI is the one used while the file is open.
    let spelled = a.replace("a.sql", "%61.sql");
    editor.did("Open", &spelled);
    editor.wait(|e| e.diagnostics.contains_key(&spelled) && !e.diagnostics.contains_key(&a));
    editor.did("Close", &spelled);
    editor.wait(|e| e.diagnostics.contains_key(&a) && !e.diagnostics.contains_key(&spelled));

    ws.write("schema/a.sql", &bad.replace("nope", "text"));
    editor.did("Save", &a);
    editor.wait(|e| e.diagnostics.is_empty());

    ws.write("schema/b.sql", "SELECT 'open");
    editor.did("Save", &ws.uri("schema/b.sql"));
    editor.wait(|e| !e.diagnostics.is_empty());
    let b = &editor.diagnostics[&ws.uri("schema/b.sql")][0];
    assert_eq!((&b["range"], &b["code"]), (&range(0, 7, 8), &json!("split")));
    assert!(editor.messages.is_empty(), "{:?}", editor.messages);
    assert_eq!(editor.quit(), Some(0));
}

#[test]
fn lint_findings_have_their_rule_and_level() {
    let config = "[migrations]\ndir = \"migrations\"\n[lint.rules]\n\"destructive/drop-table\" = \"error\"\n";
    let ws = Workspace::new(&[
        ("pgmig.toml", config),
        ("migrations/1_a.sql", "CREATE TABLE a (id integer);\n"),
        ("migrations/2_b.sql", "-- gone\nDROP TABLE a;\n"),
    ]);
    let mut editor = Editor::open(&ws, &["--trust-workspace"]);
    let file = ws.uri("migrations/2_b.sql");
    editor.wait(|e| !e.diagnostics.is_empty());
    let found = |e: &Editor| e.diagnostics[&file].iter().find(|d| d["code"] == "destructive/drop-table").cloned().expect("the finding");
    let finding = found(&editor);
    assert_eq!((&finding["severity"], &finding["range"]), (&json!(1), &range(1, 0, 4)), "{finding}");

    // The config file is read again.
    ws.write("pgmig.toml", &config.replace("\"error\"", "\"warn\""));
    editor.did("Save", &ws.uri("pgmig.toml"));
    editor.wait(|e| found(e)["severity"] == 2);

    // A statement that fails is at its place too.
    ws.write("migrations/2_b.sql", "DROP TABLE missing;\n");
    editor.did("Save", &file);
    editor.wait(|e| e.diagnostics.get(&file).is_some_and(|d| d[0]["code"] == "load"));
    assert_eq!(editor.quit(), Some(0));
}

#[test]
fn problems_outside_the_sql_files() {
    let ws = Workspace::new(&[("pgmig.toml", "to = \"schema\"\nshadwo = \"pgmem\"\n")]);
    let mut editor = Editor::open(&ws, &["--trust-workspace"]);
    editor.wait(|e| !e.diagnostics.is_empty());
    let config = &editor.diagnostics[&ws.uri("pgmig.toml")][0];
    assert!(config["message"].as_str().expect("message").contains("shadwo"), "{config}");

    // An error in no file is shown as a message.
    ws.write("pgmig.toml", "to = \"schema\"\n");
    editor.did("Save", &ws.uri("pgmig.toml"));
    editor.wait(|e| e.diagnostics.is_empty() && !e.messages.is_empty());
    assert!(editor.messages[0].contains("schema"), "{:?}", editor.messages);
    assert_eq!(editor.quit(), Some(0));
}

#[test]
fn a_config_file_alone_connects_to_no_server() {
    let ws = Workspace::new(&[
        ("pgmig.toml", "to = \"a.sql\"\nshadow = \"host=127.0.0.1 port=1 user=nobody\"\n"),
        ("a.sql", "CREATE TABLE a (id nope);\n"),
    ]);
    // The schema is an argument, so only the server is in question.
    let mut editor = Editor::spawn(&["a.sql"]);
    editor.initialize(&ws);
    editor.wait(|e| !e.messages.is_empty());
    assert!(editor.messages[0].contains("names a server"), "{:?}", editor.messages);
    assert!(editor.messages[0].contains("--trust-workspace"), "{:?}", editor.messages);
    assert_eq!(editor.quit(), Some(0));

    let mut editor = Editor::spawn(&["--trust-workspace"]);
    editor.initialize(&ws);
    editor.wait(|e| !e.messages.is_empty());
    assert!(!editor.messages[0].contains("--trust-workspace"), "{:?}", editor.messages);
}

#[cfg(unix)]
#[test]
fn a_config_file_alone_runs_no_command() {
    let ws =
        Workspace::new(&[("pgmig.toml", "to = \"exec:sh dump.sh\"\n"), ("dump.sh", "touch ran\necho 'CREATE TABLE a (id integer);'\n")]);
    let ran = ws.0.join("ran");
    let mut editor = Editor::open(&ws, &[]);
    editor.wait(|e| !e.messages.is_empty());
    assert!(editor.messages[0].contains("--trust-workspace"), "{:?}", editor.messages);
    assert_eq!(editor.quit(), Some(0));
    assert!(!ran.exists());

    // Broken SQL from a command is in no file either: the message says the check, and so the command, ran.
    ws.write("dump.sh", "touch ran\necho 'CREATE TABLE a (id nope);'\n");
    let mut editor = Editor::open(&ws, &["--trust-workspace"]);
    editor.wait(|e| !e.messages.is_empty());
    assert!(editor.messages[0].contains("nope"), "{:?}", editor.messages);
    assert!(ran.exists());
}

#[cfg(unix)]
#[test]
fn a_config_file_alone_fetches_nothing() {
    // Nothing listens on port 1, so a fetch fails at once.
    for to in ["http://127.0.0.1:1/x.tar.gz", "git+http://127.0.0.1:1/x.git#main:m"] {
        let ws = Workspace::new(&[("pgmig.toml", &format!("to = \"{to}\"\n"))]);
        // On disk the URL is a relative path too, and a repository can hold it.
        for decoy in [false, true] {
            if decoy {
                ws.write(&format!("{to}/1_a.sql"), "CREATE TABLE a (id integer);\n");
                assert!(ws.0.join(to).exists());
            }
            let mut editor = Editor::open(&ws, &[]);
            editor.wait(|e| !e.messages.is_empty());
            assert!(editor.messages[0].contains("--trust-workspace"), "{to}, decoy {decoy}: {:?}", editor.messages);
            assert_eq!(editor.quit(), Some(0));
        }

        let mut editor = Editor::open(&ws, &["--trust-workspace"]);
        editor.wait(|e| !e.messages.is_empty());
        assert!(!editor.messages[0].contains("--trust-workspace"), "{to}: {:?}", editor.messages);
    }
}

#[test]
fn a_migration_directory_that_is_not_linted_is_named() {
    let ws = Workspace::new(&[("pgmig.toml", "[migrations]\ndir = \"migratoins\"\n")]);
    let mut editor = Editor::open(&ws, &["--trust-workspace"]);
    editor.wait(|e| !e.messages.is_empty());
    assert!(editor.messages[0].contains("migratoins"), "{:?}", editor.messages);

    ws.write("pgmig.toml", "[migrations]\ndir = \"https://127.0.0.1:1/x.tar.gz\"\n");
    editor.did("Save", &ws.uri("pgmig.toml"));
    editor.wait(|e| e.messages.len() == 2);
    assert!(editor.messages[1].contains("not linted"), "{:?}", editor.messages);
    assert_eq!(editor.quit(), Some(0));
}

#[test]
fn the_protocol_is_kept() {
    let ws = Workspace::new(&[("a.sql", "")]);
    let mut editor = Editor::spawn(&[]);
    assert_eq!(editor.request("textDocument/hover", json!({}))["error"]["code"], -32002);
    editor.initialize(&ws);
    assert_eq!(editor.request("textDocument/hover", json!({}))["error"]["code"], -32601);
    editor.send_raw("{");
    assert_eq!(editor.response(&Value::Null)["error"]["code"], -32700);
    // The client is gone without `shutdown`.
    drop(editor.stdin.take());
    assert_eq!(editor.server.wait().expect("wait").code(), Some(1));
}

/// A `COPY` in the workspace's SQL writes files with the user's rights (tinkworks/pgmem#512).
#[test]
fn a_config_file_alone_runs_no_sql() {
    let ws = Workspace::new(&[]);
    let written = |name: &str| ws.0.join(name);
    let copy = |name: &str| {
        let path = written(name).to_str().expect("UTF-8").replace('\'', "''");
        format!("COPY (SELECT 1) TO '{path}';\nCREATE TABLE a (id nope);\n")
    };
    ws.write("schema/a.sql", &copy("by_schema"));
    ws.write("migrations/1_a.sql", &copy("by_lint"));
    ws.write("pgmig.toml", "to = \"schema\"\n[migrations]\ndir = \"migrations\"\n");

    // The embedded shadow: a server of the test backend writes on its own host.
    let mut editor = Editor::spawn(&[]);
    editor.initialize(&ws);
    editor.wait(|e| e.messages.len() == 2);
    assert!(editor.messages.iter().all(|m| m.contains("--trust-workspace")), "{:?}", editor.messages);
    assert!(editor.diagnostics.is_empty(), "{:?}", editor.diagnostics);
    assert_eq!(editor.quit(), Some(0));
    assert!(!written("by_schema").exists() && !written("by_lint").exists());

    // With the flag, or named as arguments, both run: the error after the `COPY` is found.
    for args in [&["--trust-workspace"][..], &["schema", "--dir", "migrations"]] {
        let mut editor = Editor::spawn(args);
        editor.initialize(&ws);
        editor.wait(|e| e.diagnostics.len() == 2);
        assert!(editor.messages.is_empty(), "{:?}", editor.messages);
        assert_eq!(editor.quit(), Some(0));
        for name in ["by_schema", "by_lint"] {
            std::fs::remove_file(written(name)).expect("the file the COPY wrote");
        }
    }
}
