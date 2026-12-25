//! `schema test` and `migrate test`: flags, config file, output and exit codes.

use std::path::Path;
use std::process::Output;

use crate::support::{SqlFile, pgmig, shadow_arg};

fn shop(path: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/shop").join(path).to_string_lossy().into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn passing_tests_exit_0() {
    let (shadow, _db) = shadow_arg();
    let out = pgmig(&["schema", "test", &shop("tests/schema"), "--to", &shop("schema"), "--shadow", &shadow, "--run", "^an order"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = stdout(&out);
    assert!(text.contains("orders.test.sql: an order is refused/of nobody (") && text.ends_with("\n5 passed, 0 failed\n"), "{text}");

    let config = SqlFile::new("");
    std::fs::write(config.path(), format!("shadow = {shadow:?}\n[migrations]\ndir = {:?}\n", shop("migrations"))).expect("write config");
    let out = pgmig(&["migrate", "test", &shop("tests/migrations"), "--config", &config.path(), "--parallel", "2"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(stdout(&out).ends_with("\n4 passed, 0 failed\n"), "{out:?}");
}

#[test]
fn a_failing_test_exits_1() {
    let (shadow, _db) = shadow_arg();
    let test = SqlFile::new("-- pgmig:test good\nSELECT 1;\n-- pgmig:test bad\n-- pgmig:expect row 1\nSELECT 2,\n  3;\n");
    let (path, schema) = (test.path(), shop("schema"));
    let args = ["schema", "test", &path, "--to", &schema, "--shadow", &shadow];
    let out = pgmig(&args);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let text = stdout(&out);
    let expected = format!(
        "      {path}:5:1: expected 1 row:\n        1\n      but it returned 1 row:\n        2 | 3\n      in: SELECT 2,\n            3\n1 passed, 1 failed\n"
    );
    assert!(text.ends_with(&expected), "{text}");

    let out = pgmig(&[args.as_slice(), &["--format", "json"]].concat());
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!((&json["passed"], &json["failed"], &json["tests"][1]["failure"]["line"]), (&1.into(), &1.into(), &5.into()), "{json}");
}

#[test]
fn running_no_test_is_an_error() {
    let (shadow, _db) = shadow_arg();
    let out = pgmig(&["schema", "test", &shop("tests/schema"), "--to", &shop("schema"), "--shadow", &shadow, "--run", "^nothing$"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty() && String::from_utf8_lossy(&out.stderr).contains("no test has a name that matches"), "{out:?}");
    assert_eq!(pgmig(&["schema", "test", "--to", &shop("schema")]).status.code(), Some(2));
}
