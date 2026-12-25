//! `schema stats` and `schema diagram`: what they print.

use serde_json::Value;

use crate::support::{SqlFile, TestDb, pgmig, shadow_arg};

const SCHEMA: &str = "CREATE TABLE a (id int PRIMARY KEY); CREATE TABLE b (a_id int REFERENCES a);";

fn run(args: &[&str]) -> String {
    let out = pgmig(args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).expect("UTF-8")
}

fn json(args: &[&str]) -> Value {
    serde_json::from_str(&run(&[args, &["--format", "json"]].concat())).expect("JSON")
}

#[test]
fn stats_print_openmetrics() {
    let db = TestDb::new();
    db.connect().batch(SCHEMA).expect("load");
    let args = ["schema", "stats", &db.conninfo];
    let text = run(&args);
    assert!(text.contains("pgmig_schema_objects{kind=\"table\"} 2\n"), "{text}");
    assert!(text.contains("pgmig_index_size_bytes{schema=\"public\",table=\"a\",index=\"a_pkey\"} "), "{text}");
    assert!(text.ends_with("\n# EOF\n"), "{text}");

    let out = json(&args);
    assert_eq!(out["openmetrics"], text);
    assert_eq!(out["objects"][2], serde_json::json!({"kind": "table", "count": 2}));
    assert_eq!(out["sizes"]["tables"][1]["table"]["name"], "b");
}

#[test]
fn diagram_prints_the_syntax_asked_for() {
    let (shadow, _keep) = shadow_arg();
    let file = SqlFile::new(SCHEMA);
    let args = ["schema", "diagram", &file.path(), "--shadow", &shadow];
    let mermaid = run(&args);
    assert!(mermaid.starts_with("erDiagram\n"), "{mermaid}");
    assert!(mermaid.ends_with("    \"public.a\" |o--o{ \"public.b\" : \"a_id\"\n"), "{mermaid}");
    let graphviz = json(&[&args[..], &["--syntax", "graphviz"]].concat());
    assert_eq!(graphviz["syntax"], "graphviz");
    assert!(graphviz["diagram"].as_str().expect("text").starts_with("digraph schema {\n"), "{graphviz}");
}
