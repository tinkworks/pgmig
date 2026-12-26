//! `--not-valid-constraints` and `--set-not-null-via-check`: CHECK and FOREIGN KEY constraints
//! added `NOT VALID` then validated, and `SET NOT NULL` via a validated temporary check, so
//! large tables are not scanned under a lock that blocks writes. Off by default (and with the
//! `--no-` forms) the plans are the plain statements.

use crate::support::{SqlFile, pgmig, shadow_arg};

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

const NOTX: &str = "-- Runs outside a transaction: the scan must not hold the lock that added the constraint.\n-- pgmig:notx\n";
const ADD_CHECK_FROM: &str = "CREATE TABLE t (id int, x int);\n";
const ADD_CHECK_TO: &str = "CREATE TABLE t (id int, x int, CONSTRAINT t_x_check CHECK (x > 0));\n";
const NOT_NULL_TO: &str = "CREATE TABLE t (id int, x int NOT NULL);\n";

#[test]
fn schema_diff_prints_not_valid_adds_and_the_set_not_null_sequence_with_the_flags_only() {
    let (shadow, _keep) = shadow_arg();
    let from = SqlFile::new(ADD_CHECK_FROM);

    // A CHECK constraint: plain by default, NOT VALID + VALIDATE with the flag, plain again
    // when --no-not-valid-constraints follows it.
    let to = SqlFile::new(ADD_CHECK_TO);
    let args = ["schema", "diff", "--from", &from.path(), "--to", &to.path(), "--shadow", &shadow];
    let out = pgmig(&args);
    assert_eq!(text(&out.stdout), "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0));\n", "{}", text(&out.stderr));

    let plain = format!(
        "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0)) NOT VALID;\n{NOTX}ALTER TABLE public.t VALIDATE CONSTRAINT t_x_check;\n"
    );
    let out = pgmig(&[&args[..], &["--not-valid-constraints"]].concat());
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), plain);

    let out = pgmig(&[&args[..], &["--not-valid-constraints", "--no-not-valid-constraints"]].concat());
    assert_eq!(text(&out.stdout), "ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0));\n", "{}", text(&out.stderr));

    // SET NOT NULL via a validated check: plain by default, the four-step sequence with the
    // flag (standalone too: a sole SetNotNull plans the same wherever the table is), and plain
    // again with --no-set-not-null-via-check.
    let to = SqlFile::new(NOT_NULL_TO);
    let args = ["schema", "diff", "--from", &from.path(), "--to", &to.path(), "--shadow", &shadow];
    let out = pgmig(&args);
    assert_eq!(text(&out.stdout), "ALTER TABLE public.t ALTER COLUMN x SET NOT NULL;\n", "{}", text(&out.stderr));

    let sequence = format!(
        "ALTER TABLE public.t ADD CONSTRAINT pgmig_not_null_x CHECK (x IS NOT NULL) NOT VALID;\n\
         {NOTX}ALTER TABLE public.t VALIDATE CONSTRAINT pgmig_not_null_x;\n\
         ALTER TABLE public.t ALTER COLUMN x SET NOT NULL;\n\
         ALTER TABLE public.t DROP CONSTRAINT pgmig_not_null_x;\n"
    );
    let out = pgmig(&[&args[..], &["--set-not-null-via-check"]].concat());
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), sequence);

    let out = pgmig(&[&args[..], &["--set-not-null-via-check", "--no-set-not-null-via-check"]].concat());
    assert_eq!(text(&out.stdout), "ALTER TABLE public.t ALTER COLUMN x SET NOT NULL;\n", "{}", text(&out.stderr));

    // JSON carries the flag's statements as its plan, with the VALIDATE outside a transaction.
    let out = pgmig(&[&args[..], &["--set-not-null-via-check", "--format", "json"]].concat());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["plan"]["non_transactional"], serde_json::json!([1]), "{json}");
    assert_eq!(json["plan"]["statements"].as_array().expect("statements").len(), 4, "{json}");
}
