//! `exec:` sources and several sources merged, from flags and from `pgmig.toml`. The commands are Unix ones.

use std::process::{Command, Output, Stdio};

use crate::support::{SqlFile, TestDb, pgmig, shadow_arg};

const USERS: &str = "CREATE TABLE users (id int);\n";
const POSTS: &str = "CREATE TABLE posts (id int);\n";
const CREATE_BOTH: &str = "CREATE TABLE public.posts (\n    id integer\n);\nCREATE TABLE public.users (\n    id integer\n);\n";

fn stdout(out: &Output) -> String {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_command_and_a_file_merge_into_one_plan() {
    let (orm, file, target) = (SqlFile::new(USERS), SqlFile::new(POSTS), TestDb::new());
    let (shadow, _db) = shadow_arg();
    let exec = format!("exec:sh -c 'echo loading models >&2; cat \"$0\"' '{}'", orm.path());
    let args = ["schema", "diff", "--shadow", &shadow, "--from", &target.conninfo, "--to", &exec, "--to", &file.path()];
    let out = pgmig(&args);
    assert_eq!(stdout(&out), CREATE_BOTH);
    // What the command says on stderr is passed on.
    assert_eq!(String::from_utf8_lossy(&out.stderr), "loading models\n");
    assert_eq!(stdout(&pgmig(&["schema", "inspect", "--shadow", &shadow, &exec, &file.path()])), CREATE_BOTH);
    stdout(&pgmig(&["schema", "validate", "--shadow", &shadow, &exec, &file.path()]));
}

#[test]
fn the_config_file_takes_an_array_of_sources() {
    let (orm, file) = (SqlFile::new(USERS), SqlFile::new(POSTS));
    let (shadow, _db) = shadow_arg();
    let config = SqlFile::new("");
    let text = format!("shadow = {shadow:?}\nto = [{:?}, {:?}]\n", format!("exec:cat '{}'", orm.path()), file.path());
    std::fs::write(config.path(), text).expect("write config");
    assert_eq!(stdout(&pgmig(&["schema", "inspect", "--config", &config.path()])), CREATE_BOTH);
    // A source on the command line replaces the whole array.
    let one = stdout(&pgmig(&["schema", "inspect", "--config", &config.path(), &file.path()]));
    assert_eq!(one, "CREATE TABLE public.posts (\n    id integer\n);\n");
}

#[test]
fn a_failed_command_is_a_json_error_without_its_arguments() {
    let (shadow, _db) = shadow_arg();
    let out = Command::new(env!("CARGO_BIN_EXE_pgmig"))
        .args(["schema", "inspect", "--format", "json", "--shadow", &shadow, "exec:false --password hunter2"])
        .stdin(Stdio::null())
        .output()
        .expect("run pgmig");
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    let json: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert!(text.contains(r#""code": "command""#) || text.contains(r#""code":"command""#), "{json}");
    assert!(text.contains("exec:false: it failed") && !text.contains("hunter2"), "{json}");
}
