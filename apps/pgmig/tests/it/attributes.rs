//! Table and column attribute notes: a desired column order Postgres cannot give is a warning on
//! stderr (and a `warnings` JSON field), never a planned rewrite.

use crate::support::{SqlFile, pgmig, shadow_arg};

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn a_desired_column_order_is_a_warning_not_a_rewrite() {
    let (shadow, _keep) = shadow_arg();
    let from = SqlFile::new("CREATE TABLE t (a int, b text);\n");
    let to = SqlFile::new("CREATE TABLE t (b text, a int);\n");
    let base = ["schema", "diff", "--from", &from.path(), "--to", &to.path(), "--shadow", &shadow];
    let out = pgmig(&base);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).is_empty(), "nothing is planned: {}", text(&out.stdout));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("warning: table public.t: desired column order (b, a)"), "{stderr}");
    assert!(stderr.contains("Postgres cannot reorder columns"), "{stderr}");

    let extra = ["--format", "json"];
    let out = pgmig(&[&base[..], &extra].concat());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["plan"]["statements"], serde_json::json!([]));
    assert_eq!(json["warnings"][0]["table"], serde_json::json!({"schema": "public", "name": "t"}));
    assert_eq!(json["warnings"][0]["current"], serde_json::json!(["a", "b"]));
    assert_eq!(json["warnings"][0]["desired"], serde_json::json!(["b", "a"]));
}
