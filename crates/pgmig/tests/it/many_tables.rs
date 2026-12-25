//! A schema of many tables, as tinkworks/pgmem#427 measured it. Also compiled into the benchmark
//! (`benches/many_tables.rs`), so the schema it measures is the one tested here.

use std::fmt::Write as _;

/// `n` tables `t0001`, `t0002`, ...: each has a bigserial key, text, timestamptz and numeric
/// columns, a foreign key to the table before it and an index.
pub fn many_tables(n: usize) -> String {
    let mut sql = String::new();
    for i in 1..=n {
        let fk = if i > 1 { format!(",\n    prev_id bigint REFERENCES t{:04} (id)", i - 1) } else { String::new() };
        let _ = write!(
            sql,
            "CREATE TABLE t{i:04} (
    id bigserial PRIMARY KEY,
    name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    amount numeric(12,2){fk}
);
CREATE INDEX t{i:04}_name_idx ON t{i:04} (name);
"
        );
    }
    sql
}

/// [`many_tables`] after a typical edit: the last table has one more column.
pub fn many_tables_edited(n: usize) -> String {
    format!("{}ALTER TABLE t{n:04} ADD COLUMN note text;\n", many_tables(n))
}
