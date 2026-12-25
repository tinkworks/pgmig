//! The generated schema of the benchmark (`benches/many_tables.rs`) is what its numbers say it is.

use pgmig::{Error, Options, Source, schema_diff};
use pgmig_model::QualName;

use crate::many_tables::{many_tables, many_tables_edited};
use crate::sensitive::logged;
use crate::support::{TestDb, shadow_spec};

#[test]
fn many_tables_have_a_key_a_sequence_an_index_and_a_foreign_key_each() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(&many_tables(12)).expect("load");
    let mut count = |sql: &str| conn.query(sql).expect(sql)[0][0].clone().expect("a count");
    let relations = "SELECT count(*) FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relkind = ";
    assert_eq!(count(&format!("{relations}'r'")), "12");
    assert_eq!(count(&format!("{relations}'S'")), "12");
    // The primary key's index and the one on `name`.
    assert_eq!(count(&format!("{relations}'i'")), "24");
    // Every table but the first refers to the one before it.
    assert_eq!(count("SELECT count(*) FROM pg_constraint WHERE contype = 'f'"), "11");
}

#[test]
fn the_edited_schema_differs_by_one_column() {
    let dir = std::env::temp_dir().join(format!("pgmig-scaling-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let (from, to) = (dir.join("from.sql"), dir.join("to.sql"));
    std::fs::write(&from, many_tables(3)).expect("write");
    std::fs::write(&to, many_tables_edited(3)).expect("write");
    let (shadow, _db) = shadow_spec();
    let plan = schema_diff(&Source::Sql(from), &Source::Sql(to), &shadow, &Options::default()).expect("diff");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(plan.to_sql().trim(), "ALTER TABLE public.t0003 ADD COLUMN note text;");
}

/// A query for each `serial` column made inspection quadratic. The names are this test's own: other
/// tests of the binary may log theirs.
#[test]
fn the_sequences_of_defaults_are_not_looked_up_one_by_one() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE SCHEMA \"Looked up\"; CREATE SEQUENCE \"Looked up\".\"Odd's\"; CREATE TABLE public.looked_up_rel (); \
         CREATE TABLE public.looked_up (a serial, b bigserial, c bigint DEFAULT nextval('\"Looked up\".\"Odd''s\"'), \
             d bigint DEFAULT nextval('public.looked_up_rel'))",
    )
    .expect("load");
    let (model, log) = logged(|| pgmig::inspect(&mut conn).expect("inspect"));
    let table = &model.tables[&QualName::new("public", "looked_up")];
    let sequences: Vec<_> = table.columns.iter().map(|c| c.default_sequences.clone()).collect();
    let name = |schema: &str, name: &str| vec![QualName::new(schema, name)];
    assert_eq!(
        sequences,
        [
            name("public", "looked_up_a_seq"),
            name("public", "looked_up_b_seq"),
            name("Looked up", "Odd's"),
            // Not a sequence: `nextval` would fail, but the default can be made.
            name("public", "looked_up_rel"),
        ]
    );
    let lookups: Vec<_> = log.lines().filter(|l| l.contains("to_regclass(") && l.to_lowercase().contains("looked")).collect();
    assert!(lookups.iter().all(|l| l.contains("looked_up_rel")), "{lookups:#?}");
    assert!(!lookups.is_empty(), "the capture works: what is not a sequence is looked up");
}

/// The two sources load at the same time in embedded shadows; the error is still the first one's.
#[test]
fn when_both_sources_fail_the_first_error_is_reported() {
    let dir = std::env::temp_dir().join(format!("pgmig-both-fail-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let (from, to) = (dir.join("from.sql"), dir.join("to.sql"));
    // `from` fails last: after its other statements.
    std::fs::write(&from, format!("{}SELECT no_such_column;\n", many_tables(10))).expect("write");
    std::fs::write(&to, "SELECT 1 +;\n").expect("write");
    let (shadow, _db) = shadow_spec();
    for to in [to, dir.join("missing.sql")] {
        let err = schema_diff(&Source::Sql(from.clone()), &Source::Sql(to), &shadow, &Options::default()).expect_err("both fail");
        assert!(matches!(&err, Error::Load { path, .. } if *path == from), "{err}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
