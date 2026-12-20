//! What each statement of a migration file being undone does, read from its tokens (a statement is
//! never parsed): a down runs without a flag only when every such statement is of a kind the model
//! covers and is known to lose nothing. Whatever is not on the list is [`Effect::Unmodelled`] (the
//! plan cannot undo it, and a down would still delete its history row) or [`Effect::Lossy`].

use pgmig_sql::tokens;

/// What undoing a statement means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// A kind the model covers: the computed plan undoes it and nothing is lost.
    Covered,
    /// It destroys or changes data, or may: `kind` is an [`crate::Irreversible`] kind.
    Lossy { kind: &'static str, detail: String },
    /// A kind of object or setting pgmig does not model, so the plan would not undo it.
    Unmodelled(String),
}

fn lossy(kind: &'static str, detail: &str) -> Effect {
    Effect::Lossy { kind, detail: detail.to_owned() }
}

/// The objects whose creation, drop and change the model covers.
const COVERED: [&str; 10] = ["TABLE", "INDEX", "VIEW", "FUNCTION", "PROCEDURE", "SEQUENCE", "TYPE", "DOMAIN", "SCHEMA", "EXTENSION"];

/// Subcommands of an `ALTER` that change what the model does not hold.
const UNMODELLED_PAIRS: [(&str, &str); 14] = [
    ("OWNER", "TO"),
    ("SET", "SCHEMA"),
    ("SET", "TABLESPACE"),
    ("SET", "WITHOUT"),
    ("SET", "ACCESS"),
    ("ENABLE", "ROW"),
    ("DISABLE", "ROW"),
    ("FORCE", "ROW"),
    ("NO", "FORCE"),
    ("ENABLE", "TRIGGER"),
    ("DISABLE", "TRIGGER"),
    ("ENABLE", "RULE"),
    ("DISABLE", "RULE"),
    ("CLUSTER", "ON"),
];

/// The effect of undoing `sql`.
pub(crate) fn classify(sql: &str) -> Effect {
    let t = tokens(sql);
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let has = |word: &str| t.iter().any(|x| x == word);
    let one_line = || t.iter().take(3).cloned().collect::<Vec<_>>().join(" ");
    match w(0) {
        "INSERT" | "UPDATE" | "DELETE" | "TRUNCATE" | "COPY" | "MERGE" => {
            lossy("data_change", "changed rows; the plan cannot undo data changes")
        }
        "WITH" if has("INSERT") || has("UPDATE") || has("DELETE") || has("MERGE") => {
            lossy("data_change", "changed rows; the plan cannot undo data changes")
        }
        "DO" | "CALL" | "SELECT" | "WITH" | "VALUES" | "TABLE" | "EXECUTE" | "EXPLAIN" => {
            lossy("unknown_effect", "may run anything, such as a function that changes rows; the plan cannot tell")
        }
        "SET" | "RESET" | "BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK" | "LOCK" | "ANALYZE" | "VACUUM" | "REINDEX" | "REFRESH"
        | "CHECKPOINT" => Effect::Covered,
        "CREATE" => {
            let kind = t.iter().skip(1).map(String::as_str).find(|x| {
                !matches!(
                    *x,
                    "OR" | "REPLACE" | "GLOBAL" | "LOCAL" | "TEMP" | "TEMPORARY" | "UNLOGGED" | "UNIQUE" | "RECURSIVE" | "MATERIALIZED"
                )
            });
            match kind {
                Some(k) if COVERED.contains(&k) => Effect::Covered,
                Some(k) => Effect::Unmodelled(format!("CREATE {k}")),
                None => Effect::Unmodelled("CREATE".into()),
            }
        }
        "DROP" => {
            let kind = w(1);
            let kind = if kind == "MATERIALIZED" { "VIEW" } else { kind };
            if kind == "TABLE" {
                lossy("drop_table", "the table's rows are lost; the plan recreates it empty")
            } else if has("CASCADE") {
                lossy("drop_cascade", "CASCADE drops what depends on the object, which the plan does not list")
            } else if kind == "SEQUENCE" {
                lossy("drop_sequence", "the sequence's position is lost; the plan creates it from its start")
            } else if COVERED.contains(&kind) {
                Effect::Covered
            } else {
                Effect::Unmodelled(format!("DROP {kind}"))
            }
        }
        "ALTER" => {
            let kind = w(1);
            let kind = if kind == "MATERIALIZED" { "VIEW" } else { kind };
            if !COVERED.contains(&kind) {
                return Effect::Unmodelled(one_line());
            }
            if let Some(p) = t.windows(2).find(|p| UNMODELLED_PAIRS.iter().any(|(a, b)| p[0] == *a && p[1] == *b)) {
                return Effect::Unmodelled(format!("`{} {}` on a {}", p[0], p[1], kind.to_lowercase()));
            }
            if has("INHERIT") || (has("DEPENDS") && has("EXTENSION")) {
                return Effect::Unmodelled(format!("inheritance or a dependency on a {}", kind.to_lowercase()));
            }
            match kind {
                "TABLE" => {
                    if has("USING") {
                        return lossy("alter_column_type", "a USING conversion may lose values; the plan cannot convert them back");
                    }
                    let drops_column = t
                        .windows(2)
                        .any(|p| p[0] == "DROP" && !matches!(p[1].as_str(), "CONSTRAINT" | "DEFAULT" | "NOT" | "IDENTITY" | "EXPRESSION"));
                    if drops_column {
                        return lossy("drop_column", "the column's values are lost; the plan adds it back with its default, or NULL");
                    }
                    Effect::Covered
                }
                "TYPE" if has("ATTRIBUTE") => {
                    lossy("alter_attribute", "stored values of the composite type change; the plan cannot restore them")
                }
                "SEQUENCE" if has("RESTART") => {
                    lossy("sequence_position", "the sequence's position was changed; the plan does not restore it")
                }
                _ => Effect::Covered,
            }
        }
        "COMMENT" => {
            let kind = if w(2) == "MATERIALIZED" { "VIEW" } else { w(2) };
            if COVERED.contains(&kind) || matches!(kind, "COLUMN" | "CONSTRAINT") {
                Effect::Covered
            } else {
                Effect::Unmodelled(format!("COMMENT ON {kind}"))
            }
        }
        "GRANT" | "REVOKE" => Effect::Unmodelled(w(0).to_owned()),
        _ => Effect::Unmodelled(one_line()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(sql: &str) -> String {
        match classify(sql) {
            Effect::Covered => "covered".into(),
            Effect::Lossy { kind, .. } => kind.into(),
            Effect::Unmodelled(_) => "unmodelled".into(),
        }
    }

    #[test]
    fn data_statements_are_found_by_their_tokens() {
        for sql in [
            "INSERT INTO t VALUES (1)",
            "update t set a = 1",
            "/* c */ DELETE FROM t",
            "TRUNCATE t",
            "COPY t FROM stdin",
            "WITH x AS(DELETE FROM t RETURNING *) SELECT 1",
            "UPDATE/**/a SET b = 1",
        ] {
            assert_eq!(kind(sql), "data_change", "{sql}");
        }
        for sql in ["DO $$ BEGIN END $$", "CALL p()", "SELECT f()", "WITH x AS (SELECT 1) SELECT * FROM x", "SELECT setval('s', 1)"] {
            assert_eq!(kind(sql), "unknown_effect", "{sql}");
        }
    }

    #[test]
    fn what_loses_values_is_lossy() {
        for (sql, k) in [
            ("DROP TABLE t", "drop_table"),
            ("DROP TABLE IF EXISTS a.t CASCADE", "drop_table"),
            ("DROP SCHEMA s CASCADE", "drop_cascade"),
            ("DROP SEQUENCE s", "drop_sequence"),
            ("ALTER TABLE t DROP COLUMN c", "drop_column"),
            ("ALTER TABLE t DROP c", "drop_column"),
            ("ALTER TABLE t ALTER COLUMN c TYPE int USING c::int", "alter_column_type"),
            ("ALTER TYPE pr ADD ATTRIBUTE z int", "alter_attribute"),
            ("ALTER TYPE pr DROP ATTRIBUTE z", "alter_attribute"),
            ("ALTER SEQUENCE s RESTART WITH 10", "sequence_position"),
        ] {
            assert_eq!(kind(sql), k, "{sql}");
        }
    }

    #[test]
    fn what_the_model_does_not_hold_is_unmodelled() {
        for sql in [
            "CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
            "CREATE POLICY p ON t USING (true)",
            "CREATE STATISTICS s ON a, b FROM t",
            "CREATE ROLE r",
            "DROP TRIGGER x ON t",
            "DROP POLICY p ON t",
            "ALTER TABLE t DISABLE ROW LEVEL SECURITY",
            "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
            "ALTER TABLE t FORCE ROW LEVEL SECURITY",
            "ALTER TABLE t NO FORCE ROW LEVEL SECURITY",
            "ALTER TABLE t OWNER TO r",
            "ALTER TABLE t DISABLE TRIGGER ALL",
            "ALTER POLICY p ON t USING (false)",
            "GRANT SELECT ON t TO r",
            "REVOKE ALL ON t FROM r",
            "COMMENT ON TRIGGER x ON t IS 'c'",
            "SECURITY LABEL ON TABLE t IS 'x'",
        ] {
            assert_eq!(kind(sql), "unmodelled", "{sql}");
        }
    }

    #[test]
    fn what_the_model_covers_and_loses_nothing_is_covered() {
        for sql in [
            "CREATE TABLE t (owner text, \"drop\" int)",
            "CREATE UNIQUE INDEX i ON t (a)",
            "CREATE OR REPLACE VIEW v AS SELECT 1",
            "CREATE MATERIALIZED VIEW m AS SELECT 1",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT delete_all() $$",
            "ALTER TABLE t ADD COLUMN owner text",
            "ALTER TABLE t ALTER COLUMN c TYPE bigint",
            "ALTER TABLE t DROP CONSTRAINT k",
            "ALTER TABLE t ALTER COLUMN c DROP NOT NULL",
            "ALTER TYPE mood ADD VALUE 'x'",
            "DROP INDEX i",
            "DROP VIEW v",
            "COMMENT ON TABLE t IS 'drop table'",
            "SET search_path = a",
            "REFRESH MATERIALIZED VIEW m",
        ] {
            assert_eq!(kind(sql), "covered", "{sql}");
        }
    }
}
