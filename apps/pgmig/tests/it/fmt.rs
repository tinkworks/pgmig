//! `schema fmt`: what it prints and its exit status.

use crate::support::{SqlFile, pgmig};

#[test]
fn check_reports_and_fmt_rewrites() {
    let file = SqlFile::new("create table t(id int);");
    let path = file.path();
    let run = |args: &[&str]| {
        let out = pgmig(&[&["schema", "fmt", &path], args].concat());
        (out.status.code(), String::from_utf8(out.stdout).expect("UTF-8"))
    };
    assert_eq!(run(&["--check"]), (Some(3), format!("{path}\n")));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "create table t(id int);");
    assert_eq!(run(&[]), (Some(0), format!("{path}\n")));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "CREATE TABLE t (\n    id int\n);\n");
    assert_eq!(run(&["--check"]), (Some(0), String::new()));
    let (code, json) = run(&["--check", "--format", "json"]);
    let json: serde_json::Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!((code, json), (Some(0), serde_json::json!({"files": [{"path": path, "changed": false}]})));
}

#[test]
fn a_database_is_a_usage_error() {
    let out = pgmig(&["schema", "fmt", "postgres://localhost/app"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a database"), "{out:?}");
}
