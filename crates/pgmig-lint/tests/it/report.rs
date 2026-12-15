//! The reporters' exact output shapes.

use std::path::PathBuf;

use pgmig_lint::{Finding, Level, Report};

fn sample() -> Report {
    Report::new(vec![
        Finding {
            file: PathBuf::from("migrations/2_drop.sql"),
            line: 3,
            col: 1,
            rule: "destructive/drop-table".to_owned(),
            level: Level::Error,
            message: "table public.users is dropped".to_owned(),
        },
        Finding {
            file: PathBuf::from("migrations/1_users.sql"),
            line: 1,
            col: 1,
            rule: "sample/table-created".to_owned(),
            level: Level::Warn,
            message: "table public.users is created".to_owned(),
        },
    ])
}

#[test]
fn text_is_file_line_col_level_rule_message() {
    assert_eq!(
        sample().to_text(),
        "migrations/2_drop.sql:3:1: error [destructive/drop-table]: table public.users is dropped\n\
         migrations/1_users.sql:1:1: warn [sample/table-created]: table public.users is created\n"
    );
    assert_eq!(Report::new(vec![]).to_text(), "");
}

#[test]
fn github_annotations_carry_file_line_col_and_title() {
    assert_eq!(
        sample().to_github(),
        "::error file=migrations/2_drop.sql,line=3,col=1,title=destructive/drop-table::table public.users is dropped\n\
         ::warning file=migrations/1_users.sql,line=1,col=1,title=sample/table-created::table public.users is created\n"
    );
    assert_eq!(Report::new(vec![]).to_github(), "");
}

#[test]
fn github_annotations_escape_workflow_command_characters() {
    let report = Report::new(vec![Finding {
        file: PathBuf::from("migrations/weird,name.sql"),
        line: 1,
        col: 2,
        rule: "sample/table-created".to_owned(),
        level: Level::Warn,
        message: "100%: a,b\nsecond line".to_owned(),
    }]);
    assert_eq!(
        report.to_github(),
        "::warning file=migrations/weird%2Cname.sql,line=1,col=2,title=sample/table-created::100%25: a,b%0Asecond line\n"
    );
}

#[test]
fn json_is_a_stable_shape() {
    let json = sample().to_json().expect("json");
    let want = r#"{
  "findings": [
    {
      "file": "migrations/2_drop.sql",
      "line": 3,
      "col": 1,
      "rule": "destructive/drop-table",
      "level": "error",
      "message": "table public.users is dropped"
    },
    {
      "file": "migrations/1_users.sql",
      "line": 1,
      "col": 1,
      "rule": "sample/table-created",
      "level": "warn",
      "message": "table public.users is created"
    }
  ],
  "errors": 1,
  "warnings": 1
}"#;
    assert_eq!(json, want);
    assert_eq!(Report::new(vec![]).to_json().expect("json"), "{\n  \"findings\": [],\n  \"errors\": 0,\n  \"warnings\": 0\n}");
}
