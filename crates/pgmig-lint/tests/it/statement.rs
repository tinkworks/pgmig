//! The `statement/*` rules a configuration defines.

use pgmig_lint::{Error, Level, LintConfig, Options, RuleConfig, StatementRule, default_rules, lint_dir};

use crate::support::{Dir, ShadowDb};

fn patterns(patterns: &[&str]) -> Vec<String> {
    patterns.iter().map(|p| (*p).to_owned()).collect()
}

fn lint(sql: &str, config: &LintConfig) -> Result<Vec<String>, Error> {
    let dir = Dir::new(&[("1_change.sql", sql)]);
    let shadow = ShadowDb::new();
    let report = lint_dir(dir.path(), config, &default_rules(), &shadow.spec, &Options::default())?;
    let own = report.findings.iter().filter(|f| f.rule.starts_with("statement/"));
    Ok(own.map(|f| format!("{}: {} [{}]: {}", f.line, f.level, f.rule, f.message)).collect())
}

/// What the rule `statement/r` reports for `sql`.
fn findings(rule: StatementRule, sql: &str) -> Vec<String> {
    let mut config = LintConfig::default();
    config.define("statement/r", rule);
    lint(sql, &config).unwrap_or_else(|e| panic!("{e}\n{sql}"))
}

#[test]
fn deny_refuses_what_it_matches_and_allow_makes_exceptions() {
    let rule = StatementRule { deny: patterns(&["drop table *", "TRUNCATE*"]), allow: patterns(&["* tmp_*"]), ..StatementRule::default() };
    let sql = "CREATE TABLE a (id bigint);\nCREATE TABLE tmp_a (id bigint);\nTRUNCATE a;\nDROP -- now\n  TABLE\n a;\nDROP TABLE tmp_a;";
    assert_eq!(
        findings(rule.clone(), sql),
        [
            "3: warn [statement/r]: the statement matches the denied pattern \"TRUNCATE*\"",
            "4: warn [statement/r]: the statement matches the denied pattern \"drop table *\"",
        ]
    );
    // The whole statement, not a part of it, and not a comment.
    assert_eq!(findings(rule, "SELECT 'drop table x';\nSELECT 1 /* TRUNCATE a */;"), Vec::<String>::new());
}

#[test]
fn allow_alone_refuses_the_rest() {
    let rule = StatementRule { allow: patterns(&["CREATE *", "COMMENT ON *"]), ..StatementRule::default() };
    assert_eq!(
        findings(rule, "CREATE TABLE a (id bigint);\nCOMMENT ON TABLE a IS 'x';\nDROP TABLE a;"),
        ["3: warn [statement/r]: the statement matches none of the allowed patterns"]
    );
}

#[test]
fn a_neighboring_statement_makes_it_fine() {
    let timeout = StatementRule {
        deny: patterns(&["ALTER TABLE *"]),
        unless_before: patterns(&["SET lock_timeout*", "SET LOCAL lock_timeout*"]),
        ..StatementRule::default()
    };
    let (create, alter, set) = ("CREATE TABLE a (id bigint);\n", "ALTER TABLE a ADD b text;\n", "SET lock_timeout = '2s';\n");
    assert_eq!(findings(timeout.clone(), &format!("{create}{set}{alter}")), Vec::<String>::new());
    let missing = "the statement matches the denied pattern \"ALTER TABLE *\", and no earlier statement of the file matches \
                   \"SET lock_timeout*\" or \"SET LOCAL lock_timeout*\"";
    assert_eq!(findings(timeout.clone(), &format!("{create}{alter}")), [format!("2: warn [statement/r]: {missing}")]);
    // Too late.
    assert_eq!(findings(timeout, &format!("{create}{alter}{set}")).len(), 1);

    let reset = StatementRule {
        deny: patterns(&["SET lock_timeout*"]),
        unless_after: patterns(&["RESET lock_timeout"]),
        message: Some("reset it".to_owned()),
        ..StatementRule::default()
    };
    assert_eq!(findings(reset.clone(), &format!("{set}{create}RESET lock_timeout;")), Vec::<String>::new());
    assert_eq!(findings(reset, &format!("RESET lock_timeout;\n{set}")), ["2: warn [statement/r]: reset it"]);
}

#[test]
fn levels_suppression_and_sensitive_statements() {
    let deny = |pattern: &str| StatementRule { deny: patterns(&[pattern]), ..StatementRule::default() };
    let mut config = LintConfig::default();
    config.define("statement/r", deny("SELECT *"));
    config.set("statement/r", RuleConfig::default());
    let quiet = "-- pgmig:nolint statement/r\nSELECT 1;\nSELECT 2;";
    let message = "the statement matches the denied pattern \"SELECT *\"";
    assert_eq!(lint(quiet, &config).expect("lint"), [format!("3: warn [statement/r]: {message}")]);
    // A definition without a level leaves it to a broader entry.
    config.set("statement/*", RuleConfig::new(Level::Error).forced());
    assert_eq!(
        lint(quiet, &config).expect("lint"),
        [format!("2: error [statement/r]: {message}"), format!("3: error [statement/r]: {message}")]
    );
    config.set("statement/r", RuleConfig::new(Level::Off));
    assert_eq!(lint(quiet, &config).expect("lint"), Vec::<String>::new());

    let found = findings(deny("*hunter2*"), "-- pgmig:sensitive\nSELECT 'hunter2-secret';");
    assert_eq!(found.len(), 1);
    assert!(!found[0].contains("secret"), "{found:?}");
}

#[test]
fn a_rule_that_refuses_nothing_is_an_error() {
    let error = |config: &LintConfig| lint("SELECT 1;", config).expect_err("bad config").to_string();
    let mut config = LintConfig::default();
    config.define("statement/r", StatementRule::default());
    assert_eq!(error(&config), "lint rule \"statement/r\": a statement rule needs `deny` or `allow` patterns");
    let mut config = LintConfig::default();
    config.set("statement/r", RuleConfig::new(Level::Error));
    assert_eq!(error(&config), "lint rule \"statement/r\": a statement rule needs `deny` or `allow` patterns");
    // An environment turns a rule off by its name alone.
    config.set("statement/r", RuleConfig::new(Level::Off));
    assert_eq!(lint("SELECT 1;", &config).expect("lint"), Vec::<String>::new());
    for name in ["naming/table", "statement/*", "statement"] {
        let mut config = LintConfig::default();
        config.define(name, StatementRule { deny: patterns(&["*"]), ..StatementRule::default() });
        assert!(error(&config).starts_with(&format!("lint rule {name:?}: only a rule named `statement/<name>` takes")));
    }
}
