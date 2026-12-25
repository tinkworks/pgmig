//! The generated schema of the benchmark (`benches/many_tables.rs`) is what its numbers say it is.

use pgmig::{Options, Source, schema_diff};

use crate::many_tables::{many_tables, many_tables_edited};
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
