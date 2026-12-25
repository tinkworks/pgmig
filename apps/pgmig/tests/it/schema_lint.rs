//! `schema lint`: the schema rules over a desired state, where their findings point, `[lint.rules]`
//! config, `nolint`, filters, sources and output, end to end.

use std::path::PathBuf;
use std::process::Output;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

use crate::support::{pgmig, shadow_arg};

/// A temporary directory with a `schema` directory of SQL files and a config file, removed on drop.
struct Project(PathBuf);

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("pgmig_cli_schema_lint_{}_{id}", std::process::id()));
        std::fs::create_dir_all(path.join("schema")).expect("create temp dir");
        for (name, text) in files {
            std::fs::write(path.join("schema").join(name), text).expect("write file");
        }
        Project(path)
    }

    fn schema(&self) -> String {
        self.0.join("schema").to_string_lossy().into_owned()
    }

    /// Run `schema lint` on the files under this config and these flags.
    fn lint(&self, config: &str, flags: &[&str]) -> Output {
        let (shadow, _keep) = shadow_arg();
        let path = self.0.join("pgmig.toml");
        std::fs::write(&path, config).expect("write config");
        let (config, schema) = (path.to_string_lossy(), self.schema());
        let mut args = vec!["--config", &config, "schema", "lint", &schema, "--shadow", &shadow];
        args.extend(flags);
        pgmig(&args)
    }

    /// The findings of a run that exits with `code`, without the directory in front.
    fn findings(&self, code: i32, config: &str, flags: &[&str]) -> Vec<String> {
        let out = self.lint(config, flags);
        assert_eq!(out.status.code(), Some(code), "{}{}", text(&out.stdout), text(&out.stderr));
        assert_eq!(text(&out.stderr), "");
        let dir = format!("{}{}", self.schema(), std::path::MAIN_SEPARATOR);
        text(&out.stdout).lines().map(|l| l.replace(&dir, "")).collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

const NO_KEY_OFF: &str = "[lint.rules]\n\"schema/missing-primary-key\" = \"off\"\n";

#[test]
fn a_table_without_a_primary_key_is_reported_where_it_is_created() {
    let p = Project::new(&[
        ("a.sql", "CREATE TABLE keyed (id int PRIMARY KEY);\n\n  CREATE TABLE bare (id int UNIQUE);\nCREATE TABLE later (id int);\n"),
        ("b.sql", "ALTER TABLE later ADD PRIMARY KEY (id);\nCREATE TABLE gone (id int);\nDROP TABLE gone;\n"),
    ]);
    assert_eq!(p.findings(0, "", &[]), ["a.sql:3:3: warn [schema/missing-primary-key]: table public.bare has no primary key"]);
}

#[test]
fn only_the_partitioned_table_is_reported_for_its_partitions() {
    let p = Project::new(&[(
        "a.sql",
        "CREATE TABLE bare (id int) PARTITION BY RANGE (id);\n\
         CREATE TABLE bare_1 PARTITION OF bare FOR VALUES FROM (1) TO (10);\n\
         CREATE TABLE keyed (id int PRIMARY KEY) PARTITION BY RANGE (id);\n\
         CREATE TABLE keyed_1 PARTITION OF keyed FOR VALUES FROM (1) TO (10);\n",
    )]);
    assert_eq!(p.findings(0, "", &[]), ["a.sql:1:1: warn [schema/missing-primary-key]: table public.bare has no primary key"]);
}

#[test]
fn a_foreign_key_needs_an_index_that_starts_with_its_columns() {
    let p = Project::new(&[(
        "a.sql",
        "CREATE TABLE parent (id int PRIMARY KEY, a int, b int, UNIQUE (a, b));\n\
         CREATE TABLE lone (p int CONSTRAINT lone_fk REFERENCES parent);\n\
         CREATE TABLE plain (p int REFERENCES parent);\n\
         CREATE INDEX ON plain (p DESC);\n\
         CREATE TABLE keyed (p int REFERENCES parent, n int, PRIMARY KEY (p, n));\n\
         CREATE TABLE second (n int, p int CONSTRAINT second_fk REFERENCES parent, UNIQUE (n, p));\n\
         CREATE TABLE pair (b int, a int, CONSTRAINT pair_fk FOREIGN KEY (a, b) REFERENCES parent (a, b));\n\
         CREATE INDEX ON pair (b, a);\n\
         CREATE TABLE half (b int, a int);\n\
         CREATE INDEX ON half (a);\n\
         ALTER TABLE half ADD CONSTRAINT half_fk FOREIGN KEY (a, b) REFERENCES parent (a, b);\n\
         CREATE TABLE present (p int REFERENCES parent);\n\
         CREATE INDEX ON present (p) WHERE p IS NOT NULL;\n\
         CREATE TABLE partial (p int CONSTRAINT partial_fk REFERENCES parent);\n\
         CREATE INDEX ON partial (p) WHERE p > 0;\n\
         CREATE TABLE expression (p int CONSTRAINT expression_fk REFERENCES parent, n int);\n\
         CREATE INDEX ON expression (abs(n), p);\n\
         CREATE TABLE included (\"P 1\" int CONSTRAINT included_fk REFERENCES parent, n int);\n\
         CREATE INDEX ON included (n) INCLUDE (\"P 1\");\n",
    )]);
    let message = |line: u32, table: &str, fk: &str, columns: &str| {
        format!(
            "a.sql:{line}:1: warn [schema/unindexed-foreign-key]: foreign key public.{table}.{fk} has no index on public.{table} \
             that starts with ({columns})"
        )
    };
    assert_eq!(
        p.findings(0, NO_KEY_OFF, &[]),
        [
            message(2, "lone", "lone_fk", "p"),
            message(6, "second", "second_fk", "p"),
            message(11, "half", "half_fk", "a, b"),
            message(14, "partial", "partial_fk", "p"),
            message(16, "expression", "expression_fk", "p"),
            message(18, "included", "included_fk", "\"P 1\""),
        ]
    );
}

#[test]
fn a_partitions_foreign_key_can_use_the_index_it_has_from_its_parent() {
    let p = Project::new(&[(
        "a.sql",
        "CREATE TABLE parent (id int PRIMARY KEY);\n\
         CREATE TABLE part (k int, p int) PARTITION BY RANGE (k);\n\
         CREATE INDEX ON part (p);\n\
         CREATE TABLE part_1 PARTITION OF part FOR VALUES FROM (1) TO (10);\n\
         ALTER TABLE part_1 ADD CONSTRAINT own_fk FOREIGN KEY (p) REFERENCES parent;\n\
         ALTER TABLE part_1 ADD CONSTRAINT bare_fk FOREIGN KEY (k) REFERENCES parent;\n",
    )]);
    assert_eq!(
        p.findings(0, NO_KEY_OFF, &[]),
        [
            "a.sql:6:1: warn [schema/unindexed-foreign-key]: foreign key public.part_1.bare_fk has no index on public.part_1 that starts with (k)"
        ]
    );
}

#[test]
fn naming_rules_judge_every_object_that_is_left() {
    let p = Project::new(&[(
        "a.sql",
        "CREATE SCHEMA \"App\";\n\
         CREATE TABLE \"App\".\"Users\" (id int PRIMARY KEY, \"Email\" text, CONSTRAINT \"Ck\" CHECK (id > 0));\n\
         CREATE INDEX \"Ix\" ON \"App\".\"Users\" (\"Email\");\n\
         ALTER TABLE \"App\".\"Users\" ADD CONSTRAINT \"Fk\" FOREIGN KEY (id) REFERENCES \"App\".\"Users\";\n\
         CREATE DOMAIN positive AS int CONSTRAINT \"Dk\" CHECK (VALUE > 0);\n\
         CREATE TABLE \"Old\" (id int PRIMARY KEY);\n\
         ALTER TABLE \"Old\" RENAME TO fresh;\n",
    )]);
    // Without a pattern the naming rules do nothing.
    assert_eq!(p.findings(0, "", &[]), Vec::<String>::new());
    let config = "[lint.rules]\nnaming = { level = \"error\", pattern = \"[a-z]*\" }\n";
    let message = |line: u32, rule: &str, what: &str| {
        format!("a.sql:{line}:1: error [naming/{rule}]: {what} does not match naming pattern \"[a-z]*\"")
    };
    assert_eq!(
        p.findings(1, config, &[]),
        [
            message(1, "schema", "schema App"),
            message(2, "table", "table \"App\".\"Users\""),
            message(2, "column", "column \"App\".\"Users\".Email"),
            message(2, "check", "check \"App\".\"Users\".Ck"),
            message(3, "index", "index \"App\".\"Users\".Ix"),
            message(4, "foreign-key", "foreign key \"App\".\"Users\".Fk"),
            message(5, "check", "check public.positive.Dk"),
        ]
    );
    // `public` is there before the first statement: no pattern makes it a finding.
    let config = "[lint.rules]\n\"naming/schema\" = { level = \"error\", pattern = \"App\" }\n";
    assert_eq!(p.findings(0, config, &[]), Vec::<String>::new());
}

#[test]
fn nolint_and_levels_apply_and_force_wins() {
    let p = Project::new(&[
        ("a.sql", "-- pgmig:nolint schema/missing-primary-key\n\nCREATE TABLE a (id int);\n"),
        (
            "b.sql",
            "CREATE TABLE b (id int);\n-- pgmig:nolint schema\nCREATE TABLE c (id int);\n-- pgmig:nolint naming\nCREATE TABLE d (id int);\n",
        ),
    ]);
    let found =
        |level: &str, at: &str, table: &str| format!("{at}: {level} [schema/missing-primary-key]: table public.{table} has no primary key");
    assert_eq!(p.findings(0, "", &[]), [found("warn", "b.sql:1:1", "b"), found("warn", "b.sql:5:1", "d")]);
    let forced = "[lint.rules]\n\"schema/*\" = { level = \"error\", force = true }\n";
    assert_eq!(
        p.findings(1, forced, &[]),
        [
            found("error", "a.sql:3:1", "a"),
            found("error", "b.sql:1:1", "b"),
            found("error", "b.sql:3:1", "c"),
            found("error", "b.sql:5:1", "d")
        ]
    );
    assert_eq!(p.findings(0, "[lint.rules]\nschema = \"off\"\n", &[]), Vec::<String>::new());
}

#[test]
fn filters_choose_what_is_reported_not_what_the_rules_see() {
    let p = Project::new(&[(
        "a.sql",
        "CREATE SCHEMA app;\n\
         CREATE TABLE app.a (id int);\n\
         CREATE TABLE tmp_b (id int);\n\
         CREATE SCHEMA pgmig;\n\
         CREATE TABLE pgmig.revisions (id int);\n",
    )]);
    let found = |line: u32, table: &str| format!("a.sql:{line}:1: warn [schema/missing-primary-key]: table {table} has no primary key");
    // The revisions schema is never managed.
    assert_eq!(p.findings(0, "", &[]), [found(2, "app.a"), found(3, "public.tmp_b")]);
    assert_eq!(p.findings(0, "exclude = [\"public.tmp_*\"]\n", &[]), [found(2, "app.a")]);
    assert_eq!(p.findings(0, "", &["--schema", "public"]), [found(3, "public.tmp_b")]);
}

#[test]
fn a_migration_directory_is_judged_by_the_schema_it_ends_with() {
    let p = Project::new(&[
        ("1_a.sql", "CREATE TABLE a (id int);\nCREATE TABLE b (id int);\n"),
        ("2_key.sql", "ALTER TABLE a ADD PRIMARY KEY (id);\n"),
    ]);
    hash(&p);
    assert_eq!(p.findings(0, "", &[]), ["1_a.sql:2:1: warn [schema/missing-primary-key]: table public.b has no primary key"]);
}

/// Write the sum file of a migration directory.
fn hash(p: &Project) {
    let out = pgmig(&["migrate", "hash", "--dir", &p.schema()]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn a_migration_runs_in_its_transaction() {
    let p = Project::new(&[
        ("1_app.sql", "CREATE SCHEMA app;\n"),
        ("2_local.sql", "SET LOCAL search_path = app;\nSET TRANSACTION ISOLATION LEVEL SERIALIZABLE;\nCREATE TABLE a (id int);\n"),
        (
            "3_lock.sql",
            "LOCK TABLE app.a IN ACCESS EXCLUSIVE MODE;\nSET TRANSACTION ISOLATION LEVEL SERIALIZABLE;\nCREATE TABLE b (id int);\n",
        ),
    ]);
    hash(&p);
    let found = |at: &str, table: &str| format!("{at}: warn [schema/missing-primary-key]: table {table} has no primary key");
    assert_eq!(p.findings(0, "", &[]), [found("2_local.sql:3:1", "app.a"), found("3_lock.sql:3:1", "public.b")]);
}

#[test]
fn a_sql_file_can_set_the_transaction_it_begins() {
    for begin in ["BEGIN", "START TRANSACTION"] {
        let sql = format!("{begin};\nSET TRANSACTION ISOLATION LEVEL SERIALIZABLE;\nCREATE TABLE a (id int);\nCOMMIT;\n");
        let p = Project::new(&[("a.sql", &sql)]);
        assert_eq!(p.findings(0, "", &[]), ["a.sql:3:1: warn [schema/missing-primary-key]: table public.a has no primary key"], "{begin}");
    }
}

/// A failure in the shadow database quotes neither the statement nor the server's message about it.
#[test]
fn a_failing_sensitive_statement_is_withheld() {
    let sql = "-- pgmig:sensitive\nSELECT hunter2 hunter2 hunter2;\n";
    for migration in [false, true] {
        let p = Project::new(&[("1_a.sql", sql)]);
        if migration {
            hash(&p);
        }
        let out = p.lint("", &[]);
        assert_eq!(out.status.code(), Some(1));
        let shown = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(shown.contains("42601") && shown.contains("1_a.sql:2:") && !shown.contains("hunter2"), "{shown}");
    }
}

#[test]
fn a_migration_with_a_misplaced_directive_is_refused() {
    let p = Project::new(&[("1_a.sql", "CREATE TABLE a (id int);\n-- pgmig:txmode none\nCREATE TABLE b (id int);\n")]);
    hash(&p);
    let out = p.lint("", &[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(text(&out.stderr).contains("pgmig:txmode applies to the whole file"), "{}", text(&out.stderr));
}

#[test]
fn json_and_github_output() {
    let p = Project::new(&[("a.sql", "CREATE TABLE a (id int);\n")]);
    let file = PathBuf::from(p.schema()).join("a.sql").to_string_lossy().into_owned();
    let out = p.lint("", &["--format", "json"]);
    let json: Value = serde_json::from_slice(&out.stdout).expect("json");
    let finding = serde_json::json!({
        "file": file, "line": 1, "col": 1, "rule": "schema/missing-primary-key", "level": "warn",
        "message": "table public.a has no primary key",
    });
    assert_eq!(json, serde_json::json!({ "findings": [finding], "errors": 0, "warnings": 1 }));
    // The config file's format counts too.
    assert_eq!(p.lint("format = \"json\"\n", &[]).stdout, out.stdout);
    let out = p.lint("", &["--format", "github"]);
    assert!(text(&out.stdout).starts_with("::warning file="), "{}", text(&out.stdout));
}

#[test]
fn what_cannot_be_linted_is_an_error() {
    let p = Project::new(&[("a.sql", "CREATE TABLE a (id int);\nCREATE TABLE b (id nosuch);\n")]);
    let out = p.lint("", &["--format", "json"]);
    let json: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!((&json["code"], &json["line"], &json["sqlstate"]), (&"load".into(), &2.into(), &"42704".into()), "{json}");

    let out = p.lint("[lint.rules]\n\"schema/no-such-rule\" = \"off\"\n", &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("unknown lint rule \"schema/no-such-rule\""), "{}", text(&out.stderr));

    let out = pgmig(&["schema", "lint", "postgres://localhost/app"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("takes SQL files or a directory, not a database"), "{}", text(&out.stderr));
}

#[test]
fn migrate_lint_and_schema_lint_share_one_configuration() {
    let p = Project::new(&[("1_a.sql", "CREATE TABLE a (id int);\n")]);
    let config = "[lint.rules]\n\"schema/missing-primary-key\" = \"error\"\n\"destructive/drop-table\" = \"error\"\n";
    assert_eq!(p.findings(1, config, &[]).len(), 1);
    let (shadow, _keep) = shadow_arg();
    let path = p.0.join("pgmig.toml").to_string_lossy().into_owned();
    let out = pgmig(&["--config", &path, "migrate", "lint", &p.schema(), "--shadow", &shadow]);
    assert_eq!((out.status.code(), text(&out.stdout)), (Some(0), String::new()), "{}", text(&out.stderr));
}

#[test]
fn schema_lint_accepts_the_statement_rules_of_migrate_lint() {
    let p = Project::new(&[("a.sql", "CREATE TABLE a (id int PRIMARY KEY);\n")]);
    let defined = "[lint.rules.\"statement/no-truncate\"]\nlevel = \"error\"\ndeny = [\"TRUNCATE*\"]\n";
    assert_eq!(p.findings(0, defined, &[]), Vec::<String>::new());
    let out = p.lint("[lint.rules]\n\"statement/no-truncate\" = \"error\"\n", &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("a statement rule needs `deny` or `allow` patterns"), "{}", text(&out.stderr));
}

#[test]
fn merged_sources_are_judged_as_one_schema() {
    let p = Project::new(&[
        ("a.sql", "SET search_path = pg_catalog;\nCREATE TABLE public.parent (id int PRIMARY KEY);\nCREATE TABLE public.bare (id int);\n"),
        ("b.sql", "CREATE TABLE child (p int REFERENCES parent);\nALTER TABLE bare ADD PRIMARY KEY (id);\n"),
    ]);
    let (shadow, _keep) = shadow_arg();
    let file = |name: &str| p.0.join("schema").join(name).to_string_lossy().into_owned();
    let (a, b) = (file("a.sql"), file("b.sql"));
    let out = pgmig(&["schema", "lint", &a, &b, "--shadow", &shadow]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout).lines().collect::<Vec<_>>(),
        [
            format!("{b}:1:1: warn [schema/missing-primary-key]: table public.child has no primary key"),
            format!(
                "{b}:1:1: warn [schema/unindexed-foreign-key]: foreign key public.child.child_p_fkey has no index on public.child that starts with (p)"
            ),
        ]
    );
}

#[test]
fn an_object_made_again_is_the_later_statements() {
    let p = Project::new(&[("a.sql", "CREATE TABLE a (id int);\nDROP TABLE a;\nCREATE TABLE a (id int);\n")]);
    assert_eq!(p.findings(0, "", &[]), ["a.sql:3:1: warn [schema/missing-primary-key]: table public.a has no primary key"]);
}
