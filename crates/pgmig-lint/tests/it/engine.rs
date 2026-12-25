//! The engine with sample rules: a rule fires on the semantic change a statement
//! makes, between the model before it and the model after it.

use pgmig_lint::{Level, LintConfig, Options, Rule, RuleConfig, StatementContext, lint_dir};

use crate::support::Dir;

/// Sample rule: a table appears.
struct TableCreated;

impl Rule for TableCreated {
    fn name(&self) -> &str {
        "sample/table-created"
    }
    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        ctx.after
            .tables
            .keys()
            .filter(|name| !ctx.before.tables.contains_key(*name))
            .map(|name| format!("table {name} is created"))
            .collect()
    }
}

/// Sample rule: the set of tables changed at all.
struct TableChanged;

impl Rule for TableChanged {
    fn name(&self) -> &str {
        "sample/table-changed"
    }
    fn default_level(&self) -> Level {
        Level::Error
    }
    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        if ctx.before.tables.keys().collect::<Vec<_>>() == ctx.after.tables.keys().collect::<Vec<_>>() {
            Vec::new()
        } else {
            vec!["the set of tables changed".to_owned()]
        }
    }
}

fn rules() -> Vec<Box<dyn Rule>> {
    vec![Box::new(TableCreated), Box::new(TableChanged)]
}

const CREATE_USERS: &str = "CREATE TABLE users (id int);\n";

#[test]
fn a_rule_fires_on_a_semantic_change_and_not_otherwise() {
    // Positive: creating a table fires both sample rules on that statement.
    let d = Dir::new(&[("1_users.sql", CREATE_USERS)]);
    let report = lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 2, "{report:?}");
    assert_eq!(report.findings[0].rule, "sample/table-created");
    assert_eq!(report.findings[0].message, "table public.users is created");
    assert_eq!(
        (report.findings[0].file.as_path(), report.findings[0].line, report.findings[0].col),
        (d.file("1_users.sql").as_path(), 1, 1)
    );
    // The sample's own default is warn; table-changed defaults to error.
    assert_eq!((report.findings[0].level, report.findings[1].level), (Level::Warn, Level::Error));
    assert_eq!((report.errors, report.warnings), (1, 1));
    assert!(report.has_errors());

    // Negative: a statement that changes no table fires nothing.
    let d = Dir::new(&[("1_users.sql", &format!("{CREATE_USERS}CREATE INDEX users_id_idx ON users (id);\n"))]);
    let report = lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 2, "only the CREATE TABLE statement: {report:?}");
}

#[test]
fn linting_the_last_file_replays_the_earlier_ones() {
    let d = Dir::new(&[("1_users.sql", CREATE_USERS), ("2_drop.sql", "DROP TABLE users;\n")]);
    // Without `last`, the create in file 1 is linted too.
    let all = lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(all.findings.len(), 3, "{all:?}");
    // With last = 1, file 1 only replayed: the drop is judged against the schema it made,
    // so table-changed fires (and table-created does not invent a creation).
    let last =
        lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options { last: Some(1), ..Options::default() }).expect("lint");
    assert_eq!(last.findings.len(), 1, "{last:?}");
    assert_eq!(last.findings[0].rule, "sample/table-changed");
    assert_eq!(last.findings[0].file, d.file("2_drop.sql"));
}

#[test]
fn config_sets_the_level_and_off_silences_the_rule() {
    let d = Dir::new(&[("1_users.sql", CREATE_USERS)]);
    let mut config = LintConfig::default();
    config.set("sample/table-created", RuleConfig::new(Level::Error));
    config.set("sample/table-changed", RuleConfig::new(Level::Off));
    let report = lint_dir(d.path(), &config, &rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!((report.findings[0].rule.as_str(), report.findings[0].level), ("sample/table-created", Level::Error));

    // A category pattern configures every rule in it.
    let mut config = LintConfig::default();
    config.set("sample/*", RuleConfig::new(Level::Warn));
    let report = lint_dir(d.path(), &config, &rules(), "pgmem", &Options::default()).expect("lint");
    assert!(report.findings.iter().all(|f| f.level == Level::Warn), "{report:?}");
    assert!(!report.has_errors());
}

#[test]
fn an_unknown_rule_in_the_config_is_an_error() {
    let d = Dir::new(&[("1_users.sql", CREATE_USERS)]);
    let mut config = LintConfig::default();
    config.set("sample/no-such-rule", RuleConfig::new(Level::Error));
    let err = lint_dir(d.path(), &config, &rules(), "pgmem", &Options::default()).expect_err("unknown rule");
    assert!(err.to_string().contains("sample/no-such-rule"), "{err}");
    assert!(err.to_string().contains("sample/table-created"), "{err}");
}

#[test]
fn statement_nolint_suppresses_only_the_named_rule() {
    let d = Dir::new(&[("1_users.sql", "-- pgmig:nolint sample/table-created\nCREATE TABLE users (id int);\n")]);
    let report = lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(report.findings[0].rule, "sample/table-changed");

    // No rule named: every rule is suppressed for that statement.
    let d = Dir::new(&[("1_users.sql", "-- pgmig:nolint\nCREATE TABLE users (id int);\n")]);
    let report = lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options::default()).expect("lint");
    assert!(report.findings.is_empty(), "{report:?}");
}

#[test]
fn file_nolint_suppresses_every_statement_in_the_file() {
    // Separated from the statement by a blank line, the directive belongs to the file.
    let d = Dir::new(&[(
        "1_users.sql",
        "-- pgmig:nolint sample/table-created\n\nCREATE TABLE users (id int);\nCREATE TABLE orders (id int);\n",
    )]);
    let report = lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options::default()).expect("lint");
    assert!(report.findings.iter().all(|f| f.rule == "sample/table-changed"), "{report:?}");
    assert_eq!(report.findings.len(), 2, "{report:?}");
}

#[test]
fn force_beats_nolint() {
    let d = Dir::new(&[("1_users.sql", "-- pgmig:nolint\nCREATE TABLE users (id int);\n")]);
    let mut config = LintConfig::default();
    config.set("sample/table-created", RuleConfig::new(Level::Warn).forced());
    let report = lint_dir(d.path(), &config, &rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(report.findings[0].rule, "sample/table-created");
}

#[test]
fn a_failing_statement_is_an_error_at_its_position() {
    let d = Dir::new(&[("1_bad.sql", "CREATE TABLE bad (id nosuchtype);\n")]);
    let err = lint_dir(d.path(), &LintConfig::default(), &rules(), "pgmem", &Options::default()).expect_err("load");
    // The server's error position (the unknown type, column 22) is reported, as on Postgres.
    assert!(err.to_string().starts_with(&format!("{}:1:22: ", d.file("1_bad.sql").display())), "{err}");
    assert!(err.to_string().contains("42704"), "{err}");
}

#[test]
fn the_built_in_drop_table_rule() {
    let d = Dir::new(&[("1_users.sql", CREATE_USERS), ("2_drop.sql", "DROP TABLE users;\n")]);
    let report = lint_dir(d.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 1, "{report:?}");
    let f = &report.findings[0];
    assert_eq!((f.rule.as_str(), f.level, f.message.as_str()), ("destructive/drop-table", Level::Error, "table public.users is dropped"));
    assert_eq!((f.file.as_path(), f.line), (d.file("2_drop.sql").as_path(), 1));

    // Negative: creating tables drops nothing.
    let d = Dir::new(&[("1_users.sql", CREATE_USERS)]);
    let report = lint_dir(d.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect("lint");
    assert!(report.findings.is_empty(), "{report:?}");
}

#[test]
fn a_bare_category_in_the_config_covers_every_rule_in_it() {
    let d = Dir::new(&[("1_users.sql", CREATE_USERS), ("2_drop.sql", "DROP TABLE users;\n")]);
    // Off by bare category silences destructive/drop-table.
    let mut config = LintConfig::default();
    config.set("destructive", RuleConfig::new(Level::Off));
    let report = lint_dir(d.path(), &config, &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect("lint");
    assert!(report.findings.is_empty(), "{report:?}");

    // Forced by bare category, a nolint cannot suppress it (here the default level is kept).
    let d = Dir::new(&[("1_users.sql", CREATE_USERS), ("2_drop.sql", "-- pgmig:nolint destructive/drop-table\nDROP TABLE users;\n")]);
    let mut config = LintConfig::default();
    config.set("destructive", RuleConfig { level: None, force: true, pattern: None });
    let report = lint_dir(d.path(), &config, &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(report.findings[0].level, Level::Error);

    // An exact key beats the bare category.
    let d = Dir::new(&[("1_users.sql", CREATE_USERS), ("2_drop.sql", "DROP TABLE users;\n")]);
    let mut config = LintConfig::default();
    config.set("destructive", RuleConfig::new(Level::Off));
    config.set("destructive/drop-table", RuleConfig::new(Level::Warn));
    let report = lint_dir(d.path(), &config, &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect("lint");
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(report.findings[0].level, Level::Warn);
}

#[test]
fn last_zero_and_an_empty_directory_lint_nothing() {
    let d = Dir::new(&[("1_users.sql", CREATE_USERS), ("2_drop.sql", "DROP TABLE users;\n")]);
    let report =
        lint_dir(d.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &Options { last: Some(0), ..Options::default() })
            .expect("lint");
    assert!(report.findings.is_empty(), "{report:?}");

    let d = Dir::new(&[]);
    let report = lint_dir(d.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect("lint");
    assert!(report.findings.is_empty(), "{report:?}");
    assert_eq!((report.errors, report.warnings), (0, 0));
}

#[test]
fn a_non_utf8_migration_file_is_an_error_naming_the_file() {
    let d = Dir::new(&[]);
    std::fs::write(d.file("1_bad.sql"), b"CREATE TABLE t (\xff);\n").expect("write bytes");
    let err = lint_dir(d.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &Options::default()).expect_err("utf8");
    assert!(err.to_string().starts_with(&format!("{}: not UTF-8: ", d.file("1_bad.sql").display())), "{err}");
}

#[test]
fn a_failing_replayed_file_aborts_before_the_linted_one() {
    let d = Dir::new(&[("1_bad.sql", "CREATE TABLE bad (id nosuchtype);\n"), ("2_users.sql", CREATE_USERS)]);
    // With only the last file linted, the first is replayed — and its failure is the error.
    let err =
        lint_dir(d.path(), &LintConfig::default(), &pgmig_lint::default_rules(), "pgmem", &Options { last: Some(1), ..Options::default() })
            .expect_err("load");
    assert!(err.to_string().starts_with(&format!("{}:1:22: ", d.file("1_bad.sql").display())), "{err}");
    assert!(err.to_string().contains("42704"), "{err}");
}

/// A failure in the shadow database quotes neither the statement nor the server's message about it.
#[test]
fn a_failing_sensitive_statement_is_withheld() {
    let d = Dir::new(&[("1_a.sql", "-- pgmig:sensitive\nSELECT hunter2 hunter2 hunter2;\n")]);
    let e = lint_dir(d.path(), &LintConfig::default(), &[], "pgmem", &Options::default()).expect_err("syntax error");
    let shown = format!("{e} {e:?}");
    assert!(shown.contains("42601") && shown.contains("1_a.sql:2:") && !shown.contains("hunter2"), "{shown}");
}
