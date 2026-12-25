//! The `naming/*` rules: created schema, table, column, index, foreign key and check names must
//! match the rule's configured pattern.

use pgmig_lint::{Level, LintConfig, Options, RuleConfig, lint_dir};

use crate::support::Dir;

fn naming_config(patterns: &[(&str, &str)]) -> LintConfig {
    let mut config = LintConfig::default();
    for (rule, pattern) in patterns {
        config.set(*rule, RuleConfig::new(Level::Error).with_pattern(*pattern));
    }
    config
}

fn all_patterns() -> LintConfig {
    naming_config(&[
        ("naming/schema", "[a-z_]*"),
        ("naming/table", "t_*"),
        ("naming/column", "[a-z_]*"),
        ("naming/index", "[a-z_]*"),
        ("naming/foreign-key", "fk_ok_*"),
        ("naming/check", "ck_ok_*"),
    ])
}

fn lint(dir: &Dir, config: &LintConfig) -> pgmig_lint::Report {
    lint_dir(dir.path(), config, &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect("lint")
}

#[test]
fn each_naming_rule_flags_its_kind_and_passes_matching_names() {
    let bad = Dir::new(&[(
        "1_bad.sql",
        "CREATE SCHEMA \"Bad_Schema\";\n\
         CREATE TABLE t_good (\n\
           id bigint PRIMARY KEY,\n\
           \"BadCol\" bigint,\n\
           CONSTRAINT fk_bad FOREIGN KEY (\"BadCol\") REFERENCES t_good(id),\n\
           CONSTRAINT ck_bad CHECK (id > 0)\n\
         );\n\
         CREATE INDEX \"BadIdx\" ON t_good (id);\n",
    )]);
    let report = lint(&bad, &all_patterns());
    let got: Vec<(&str, &str)> = report.findings.iter().map(|f| (f.rule.as_str(), f.message.as_str())).collect();
    assert_eq!(
        got,
        [
            ("naming/schema", "schema Bad_Schema does not match naming pattern \"[a-z_]*\""),
            ("naming/column", "column public.t_good.BadCol does not match naming pattern \"[a-z_]*\""),
            ("naming/foreign-key", "foreign key public.t_good.fk_bad does not match naming pattern \"fk_ok_*\""),
            ("naming/check", "check public.t_good.ck_bad does not match naming pattern \"ck_ok_*\""),
            ("naming/index", "index public.t_good.BadIdx does not match naming pattern \"[a-z_]*\""),
        ],
        "{report:?}"
    );
    assert!(report.findings.iter().all(|f| f.level == Level::Error));

    // Positive: names matching every pattern produce no findings.
    let good = Dir::new(&[(
        "1_good.sql",
        "CREATE SCHEMA app_x;\n\
         CREATE TABLE t_good (\n\
           id bigint PRIMARY KEY,\n\
           CONSTRAINT fk_ok_user FOREIGN KEY (id) REFERENCES t_good(id),\n\
           CONSTRAINT ck_ok_id CHECK (id > 0)\n\
         );\n\
         CREATE INDEX idx_good ON t_good (id);\n",
    )]);
    let report = lint(&good, &all_patterns());
    assert!(report.findings.is_empty(), "{report:?}");
}

#[test]
fn a_naming_rule_without_a_pattern_does_nothing() {
    let d = Dir::new(&[("1_bad.sql", "CREATE TABLE BadTable (BadCol int);\n")]);
    let report = lint(&d, &LintConfig::default());
    assert!(report.findings.is_empty(), "{report:?}");
}

#[test]
fn added_column_is_judged_against_the_table_before_it() {
    let d = Dir::new(&[(
        "1_cols.sql",
        "CREATE TABLE t_good (id int);\nALTER TABLE t_good ADD COLUMN \"BadCol\" int;\nALTER TABLE t_good ADD COLUMN name text;\n",
    )]);
    let config = naming_config(&[("naming/column", "[a-z_]*")]);
    let report = lint(&d, &config);
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(
        (report.findings[0].message.as_str(), report.findings[0].line),
        ("column public.t_good.BadCol does not match naming pattern \"[a-z_]*\"", 2)
    );
}

#[test]
fn levels_nolint_and_force_apply_to_naming_rules() {
    let d = Dir::new(&[("1_bad.sql", "CREATE TABLE users (id int);\n")]);
    let mut config = LintConfig::default();
    config.set("naming/table", RuleConfig::new(Level::Warn).with_pattern("t_*"));
    let report = lint(&d, &config);
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(report.findings[0].level, Level::Warn);
    assert!(!report.has_errors());

    config.set("naming/table", RuleConfig::new(Level::Error).with_pattern("t_*"));
    let report = lint(&d, &config);
    assert_eq!(report.findings[0].level, Level::Error);
    assert!(report.has_errors());

    config.set("naming/table", RuleConfig::new(Level::Off).with_pattern("t_*"));
    assert!(lint(&d, &config).findings.is_empty());

    // A statement-level nolint suppresses it unless the rule is forced, and forcing keeps the
    // configured pattern.
    let d = Dir::new(&[("1_bad.sql", "-- pgmig:nolint naming/table\nCREATE TABLE users (id int);\n")]);
    let mut config = LintConfig::default();
    config.set("naming/table", RuleConfig::new(Level::Warn).with_pattern("t_*"));
    assert!(lint(&d, &config).findings.is_empty());
    config.set("naming/table", RuleConfig { level: Some(Level::Warn), force: true, pattern: Some("t_*".to_owned()) });
    let report = lint(&d, &config);
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(report.findings[0].rule, "naming/table");
}

#[test]
fn a_category_pattern_configures_every_naming_rule_it_matches() {
    // The rule's own key wins; without one, the category supplies both level and pattern.
    let d = Dir::new(&[("1_bad.sql", "CREATE SCHEMA \"Bad_Schema\";\nCREATE TABLE BadTable (id int);\n")]);
    let mut config = LintConfig::default();
    config.set("naming/*", RuleConfig::new(Level::Warn).with_pattern("[a-z_]*"));
    config.set("naming/table", RuleConfig::new(Level::Error).with_pattern("t_*"));
    let report = lint(&d, &config);
    let got: Vec<(&str, Level)> = report.findings.iter().map(|f| (f.rule.as_str(), f.level)).collect();
    assert_eq!(got, [("naming/schema", Level::Warn), ("naming/table", Level::Error)], "{report:?}");
}
