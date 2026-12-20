//! What each statement of a migration file being undone does, read from its tokens (a statement is
//! never parsed): a down runs without a flag only when every statement is on the list of what the
//! model covers and is known to lose nothing. The list is an allow-list: the statements, the `ALTER`
//! subcommands and the forms of `CREATE TYPE` that are covered are named below, and whatever is not
//! named is [`Effect::Unmodelled`] (the plan cannot undo it, and a down would still delete its
//! history row), [`Effect::Lossy`] (it destroys or may destroy data) or a type change counted by the
//! caller ([`Effect::TypeChange`]).

use pgmig_sql::tokens;

/// One thing undoing a statement means; a statement that is covered has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// It destroys or changes data, or may: `kind` is an [`crate::Irreversible`] kind.
    Lossy { kind: &'static str, detail: String },
    /// A kind of object, setting or subcommand pgmig does not model, so the plan would not undo it.
    Unmodelled(String),
    /// A column's type is changed (`table.column`, the table's last name part). Changing it back
    /// can lose what the first change did not, so the caller marks every change of a column that is
    /// changed more than once in the files being undone, and leaves the one only change to the net
    /// difference between the two states.
    TypeChange(String),
}

fn lossy(kind: &'static str, detail: &str) -> Vec<Effect> {
    vec![Effect::Lossy { kind, detail: detail.to_owned() }]
}

fn unmodelled(what: impl Into<String>) -> Vec<Effect> {
    vec![Effect::Unmodelled(what.into())]
}

const UNKNOWN: &str = "may run anything, such as a function that changes rows; the plan cannot tell";
const DATA: &str = "changed rows; the plan cannot undo data changes";

/// Statements that change nothing the schema holds.
const HARMLESS: [&str; 12] =
    ["SET", "RESET", "BEGIN", "START", "COMMIT", "END", "ROLLBACK", "LOCK", "ANALYZE", "VACUUM", "REINDEX", "REFRESH"];

/// Subcommands of an `ALTER` that change what the model does not hold, wherever they are.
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

/// Words that start something in a query that is not a function call.
const NOT_CALLS: [&str; 41] = [
    "AS",
    "IN",
    "ANY",
    "ALL",
    "SOME",
    "EXISTS",
    "AND",
    "OR",
    "NOT",
    "ON",
    "WHERE",
    "FROM",
    "JOIN",
    "SELECT",
    "VALUES",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "WITH",
    "BY",
    "OVER",
    "VARCHAR",
    "CHAR",
    "CHARACTER",
    "NUMERIC",
    "DECIMAL",
    "TIMESTAMP",
    "TIME",
    "BIT",
    "VARYING",
    "INTERVAL",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "USING",
    "LIMIT",
    "OFFSET",
    "HAVING",
    "COUNT",
    "SUM",
];

/// What undoing `sql` means; empty when it is covered and loses nothing.
pub(crate) fn classify(sql: &str) -> Vec<Effect> {
    let t = tokens(sql);
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let has = |word: &str| t.iter().any(|x| x == word);
    match w(0) {
        "INSERT" | "UPDATE" | "DELETE" | "TRUNCATE" | "COPY" | "MERGE" => lossy("data_change", DATA),
        "WITH" if has("INSERT") || has("UPDATE") || has("DELETE") || has("MERGE") => lossy("data_change", DATA),
        "DO" | "CALL" | "SELECT" | "WITH" | "VALUES" | "TABLE" | "EXECUTE" | "EXPLAIN" => lossy("unknown_effect", UNKNOWN),
        first if HARMLESS.contains(&first) => Vec::new(),
        "CREATE" => create(&t),
        "DROP" => drop_statement(&t),
        "ALTER" => alter(&t),
        "COMMENT" => {
            let kind = if w(2) == "MATERIALIZED" { "VIEW" } else { w(2) };
            let covered = [
                "TABLE",
                "COLUMN",
                "CONSTRAINT",
                "INDEX",
                "VIEW",
                "SEQUENCE",
                "TYPE",
                "DOMAIN",
                "FUNCTION",
                "PROCEDURE",
                "SCHEMA",
                "EXTENSION",
            ];
            if covered.contains(&kind) { Vec::new() } else { unmodelled(format!("COMMENT ON {kind}")) }
        }
        "GRANT" | "REVOKE" => unmodelled(w(0)),
        _ => unmodelled(first_words(&t)),
    }
}

fn first_words(t: &[String]) -> String {
    t.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
}

/// The index after the name at `i`: `a`, `a.b`, and an argument list `(...)` after it.
fn skip_name(t: &[String], mut i: usize) -> usize {
    i += 1;
    while t.get(i).is_some_and(|x| x == ".") {
        i += 2;
    }
    if t.get(i).is_some_and(|x| x == "(") {
        let mut depth = 0;
        while let Some(x) = t.get(i) {
            match x.as_str() {
                "(" => depth += 1,
                ")" => depth -= 1,
                _ => {}
            }
            i += 1;
            if depth == 0 {
                break;
            }
        }
    }
    i
}

/// The index after any of `words` at `i`, in order.
fn skip_words(t: &[String], mut i: usize, words: &[&str]) -> usize {
    for w in words {
        if t.get(i).is_some_and(|x| x == w) {
            i += 1;
        }
    }
    i
}

/// Whether a token at depth 0 (outside parentheses) is `word`.
fn top_level(t: &[String], word: &str) -> bool {
    let mut depth = 0;
    for x in t {
        match x.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            x if depth == 0 && x == word => return true,
            _ => {}
        }
    }
    false
}

/// Whether the tokens hold what looks like a call of a function: a name followed by `(`.
fn calls(t: &[String]) -> bool {
    t.windows(2)
        .any(|p| p[1] == "(" && p[0].starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && !NOT_CALLS.contains(&p[0].as_str()))
}

fn create(t: &[String]) -> Vec<Effect> {
    let mut i = 1;
    while t.get(i).is_some_and(|x| {
        matches!(x.as_str(), "OR" | "REPLACE" | "GLOBAL" | "LOCAL" | "TEMP" | "TEMPORARY" | "UNLOGGED" | "UNIQUE" | "RECURSIVE")
    }) {
        i += 1;
    }
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let has = |word: &str| t.iter().any(|x| x == word);
    match w(i) {
        "TABLE" => {
            if top_level(t, "AS") {
                lossy("unknown_effect", "CREATE TABLE AS runs a query, which may call a function that changes rows")
            } else if has("INHERITS") || has("TABLESPACE") {
                unmodelled("CREATE TABLE with INHERITS or TABLESPACE")
            } else {
                Vec::new()
            }
        }
        "INDEX" if has("TABLESPACE") => unmodelled("CREATE INDEX with TABLESPACE"),
        "INDEX" | "VIEW" | "FUNCTION" | "PROCEDURE" | "SEQUENCE" | "DOMAIN" | "EXTENSION" => Vec::new(),
        "MATERIALIZED" if w(i + 1) == "VIEW" => {
            let query = t.iter().position(|x| x == "AS").map_or(&t[..0], |p| &t[p..]);
            if calls(query) {
                lossy("unknown_effect", "the view's query runs when it is made, and may call a function that changes rows")
            } else {
                Vec::new()
            }
        }
        "SCHEMA" => {
            let at = skip_words(t, i + 1, &["IF", "NOT", "EXISTS"]);
            if skip_name(t, at) >= t.len() { Vec::new() } else { unmodelled("CREATE SCHEMA with AUTHORIZATION or elements") }
        }
        "TYPE" => {
            let at = skip_name(t, i + 1);
            if w(at) == "AS" && (w(at + 1) == "ENUM" || w(at + 1) == "(") {
                Vec::new()
            } else {
                unmodelled("CREATE TYPE other than AS ENUM or AS (...)")
            }
        }
        kind => unmodelled(format!("CREATE {kind}")),
    }
}

fn drop_statement(t: &[String]) -> Vec<Effect> {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let kind = if w(1) == "MATERIALIZED" { "VIEW" } else { w(1) };
    if kind == "TABLE" {
        lossy("drop_table", "the table's rows are lost; the plan recreates it empty")
    } else if t.iter().any(|x| x == "CASCADE") {
        lossy("drop_cascade", "CASCADE drops what depends on the object, which the plan does not list")
    } else if kind == "SEQUENCE" {
        lossy("drop_sequence", "the sequence's position is lost; the plan creates it from its start")
    } else if ["INDEX", "VIEW", "FUNCTION", "PROCEDURE", "TYPE", "DOMAIN", "SCHEMA", "EXTENSION"].contains(&kind) {
        // A range or base type is not in the model; the caller compares the two replays for those.
        Vec::new()
    } else {
        unmodelled(format!("DROP {kind}"))
    }
}

fn alter(t: &[String]) -> Vec<Effect> {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let has = |word: &str| t.iter().any(|x| x == word);
    let kind = if w(1) == "MATERIALIZED" { "VIEW" } else { w(1) };
    if !["TABLE", "INDEX", "VIEW", "FUNCTION", "PROCEDURE", "SEQUENCE", "TYPE", "DOMAIN", "SCHEMA", "EXTENSION"].contains(&kind) {
        return unmodelled(first_words(t));
    }
    if let Some(p) = t.windows(2).find(|p| UNMODELLED_PAIRS.iter().any(|(a, b)| p[0] == *a && p[1] == *b)) {
        return unmodelled(format!("`{} {}` on a {}", p[0], p[1], kind.to_lowercase()));
    }
    if has("INHERIT") || (has("DEPENDS") && has("EXTENSION")) {
        return unmodelled(format!("inheritance or a dependency on a {}", kind.to_lowercase()));
    }
    let start = skip_words(t, 2, &["IF", "EXISTS", "ONLY"]);
    let after = skip_name(t, start);
    let first = w(after);
    let covered = |ok: bool, what: &str| if ok { Vec::new() } else { unmodelled(format!("ALTER {kind} ... {what}")) };
    match kind {
        "TABLE" => alter_table(t, start, after),
        "VIEW" => covered(first == "RENAME" || (matches!(first, "SET" | "RESET") && w(after + 1) == "("), first),
        "INDEX" => covered(first == "RENAME" || first == "ATTACH", first),
        "SEQUENCE" => {
            let options = ["INCREMENT", "MINVALUE", "MAXVALUE", "START", "CACHE", "CYCLE", "NO", "AS", "OWNED", "RENAME", "RESTART"];
            if !options.contains(&first) {
                unmodelled(format!("ALTER SEQUENCE ... {first}"))
            } else if has("RESTART") {
                lossy("sequence_position", "the sequence's position was changed; the plan does not restore it")
            } else {
                Vec::new()
            }
        }
        "TYPE" if has("ATTRIBUTE") => lossy("alter_attribute", "stored values of the composite type change; the plan cannot restore them"),
        "TYPE" => covered(matches!((first, w(after + 1)), ("ADD" | "RENAME", "VALUE") | ("RENAME", "TO")), first),
        "DOMAIN" => covered(
            matches!(first, "ADD" | "VALIDATE" | "RENAME")
                || (first == "SET" && matches!(w(after + 1), "DEFAULT" | "NOT"))
                || (first == "DROP" && matches!(w(after + 1), "DEFAULT" | "NOT" | "CONSTRAINT")),
            first,
        ),
        "FUNCTION" | "PROCEDURE" => covered(
            matches!(
                first,
                "RENAME"
                    | "IMMUTABLE"
                    | "STABLE"
                    | "VOLATILE"
                    | "STRICT"
                    | "CALLED"
                    | "RETURNS"
                    | "SECURITY"
                    | "EXTERNAL"
                    | "PARALLEL"
                    | "COST"
                    | "ROWS"
                    | "LEAKPROOF"
                    | "NOT"
                    | "SET"
                    | "RESET"
            ),
            first,
        ),
        "SCHEMA" => covered(first == "RENAME", first),
        _ => covered(first == "UPDATE", first),
    }
}

fn alter_table(t: &[String], start: usize, after: usize) -> Vec<Effect> {
    let table = t[start..after].iter().rev().find(|x| !matches!(x.as_str(), "." | "(" | ")")).cloned().unwrap_or_default();
    let mut out = Vec::new();
    let using = t.iter().any(|x| x == "USING");
    if using {
        out.extend(lossy("alter_column_type", "a USING conversion may lose values; the plan cannot convert them back"));
    }
    // The subcommands, split at the commas outside parentheses.
    let mut subs: Vec<&[String]> = Vec::new();
    let (mut from, mut depth) = (after, 0);
    for (i, x) in t.iter().enumerate().skip(after) {
        match x.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            "," if depth == 0 => {
                subs.push(&t[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    subs.push(&t[from.min(t.len())..]);
    for s in subs {
        let w = |i: usize| s.get(i).map_or("", String::as_str);
        match w(0) {
            "ADD" | "RENAME" | "VALIDATE" | "REPLICA" => {}
            "DROP" if w(1) == "CONSTRAINT" => {}
            "DROP" => out.extend(lossy("drop_column", "the column's values are lost; the plan adds it back with its default, or NULL")),
            "ATTACH" | "DETACH" if w(1) == "PARTITION" => {}
            "SET" if matches!(w(1), "LOGGED" | "UNLOGGED" | "(") => {}
            "RESET" if w(1) == "(" => {}
            "ALTER" if w(1) == "CONSTRAINT" => {}
            "ALTER" => {
                let at = if w(1) == "COLUMN" { 2 } else { 1 };
                let (column, action, next) = (w(at), w(at + 1), w(at + 2));
                let ok = match action {
                    "TYPE" | "SET" if action == "TYPE" || next == "DATA" => {
                        if !using {
                            out.push(Effect::TypeChange(format!("{table}.{column}")));
                        }
                        true
                    }
                    "SET" => matches!(
                        next,
                        "DEFAULT"
                            | "NOT"
                            | "STORAGE"
                            | "COMPRESSION"
                            | "GENERATED"
                            | "INCREMENT"
                            | "MINVALUE"
                            | "MAXVALUE"
                            | "START"
                            | "CACHE"
                            | "CYCLE"
                            | "NO"
                            | "EXPRESSION"
                    ),
                    "DROP" => matches!(next, "DEFAULT" | "NOT" | "EXPRESSION" | "IDENTITY"),
                    "ADD" => next == "GENERATED",
                    "RESTART" => {
                        out.extend(lossy("sequence_position", "the identity's position was changed; the plan does not restore it"));
                        true
                    }
                    _ => false,
                };
                if !ok {
                    out.extend(unmodelled(format!("ALTER COLUMN ... {action} {next}")));
                }
            }
            other => out.extend(unmodelled(format!("ALTER TABLE ... {other} {}", w(1)))),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `covered`, or the kinds of what it means, in order.
    fn kind(sql: &str) -> String {
        let kinds: Vec<String> = classify(sql)
            .into_iter()
            .map(|e| match e {
                Effect::Lossy { kind, .. } => kind.to_owned(),
                Effect::Unmodelled(_) => "unmodelled".to_owned(),
                Effect::TypeChange(_) => "type_change".to_owned(),
            })
            .collect();
        if kinds.is_empty() { "covered".to_owned() } else { kinds.join("+") }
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
        for sql in [
            "DO $$ BEGIN END $$",
            "CALL p()",
            "SELECT f()",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "CREATE TABLE w AS SELECT f()",
            "CREATE TABLE w AS SELECT 1",
            "CREATE MATERIALIZED VIEW m AS SELECT f() FROM t",
        ] {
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
            ("ALTER TABLE t ALTER COLUMN id RESTART WITH 10", "sequence_position"),
            ("ALTER TABLE t ALTER COLUMN c TYPE date, ALTER c2 SET DATA TYPE text", "type_change+type_change"),
        ] {
            assert_eq!(kind(sql), k, "{sql}");
        }
        assert_eq!(classify("ALTER TABLE app.t ALTER COLUMN \"Ts\" TYPE date"), [Effect::TypeChange("T.\"Ts".into())]);
    }

    #[test]
    fn what_the_model_does_not_hold_is_unmodelled() {
        for sql in [
            "CREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
            "CREATE POLICY p ON t USING (true)",
            "CREATE STATISTICS s ON a, b FROM t",
            "CREATE ROLE r",
            "CREATE TYPE r AS RANGE (subtype = int)",
            "CREATE TYPE b (INPUT = i, OUTPUT = o)",
            "CREATE TYPE shell",
            "CREATE SCHEMA s AUTHORIZATION r",
            "CREATE SCHEMA s CREATE TABLE t (a int)",
            "CREATE TABLE c () INHERITS (p)",
            "DROP TRIGGER x ON t",
            "DROP POLICY p ON t",
            "ALTER TABLE t DISABLE ROW LEVEL SECURITY",
            "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
            "ALTER TABLE t FORCE ROW LEVEL SECURITY",
            "ALTER TABLE t NO FORCE ROW LEVEL SECURITY",
            "ALTER TABLE t OWNER TO r",
            "ALTER TABLE t DISABLE TRIGGER ALL",
            "ALTER TABLE t ALTER COLUMN c SET STATISTICS 100",
            "ALTER TABLE t ALTER COLUMN c SET (n_distinct = 5)",
            "ALTER TABLE t ALTER COLUMN c SET (n_distinct = 5), ADD COLUMN d int",
            "ALTER TABLE t CLUSTER ON i",
            "ALTER INDEX i SET (fillfactor = 50)",
            "ALTER TYPE b SET (RECEIVE = r)",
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
            "CREATE TABLE t (owner text, \"drop\" int, g int GENERATED ALWAYS AS (1) STORED)",
            "CREATE TABLE c PARTITION OF p FOR VALUES IN (1)",
            "CREATE UNIQUE INDEX i ON t (a)",
            "CREATE OR REPLACE VIEW v AS SELECT 1",
            "CREATE MATERIALIZED VIEW m AS SELECT n, count(*) FROM t GROUP BY n",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT delete_all() $$",
            "CREATE SCHEMA IF NOT EXISTS s",
            "CREATE TYPE mood AS ENUM ('a')",
            "CREATE TYPE pr AS (a int, b text)",
            "ALTER TABLE t ADD COLUMN owner text, ADD CONSTRAINT k UNIQUE (owner)",
            "ALTER TABLE t ALTER COLUMN c SET DEFAULT 1, ALTER COLUMN d DROP NOT NULL, ALTER e ADD GENERATED ALWAYS AS IDENTITY",
            "ALTER TABLE t DROP CONSTRAINT k, RENAME COLUMN a TO b",
            "ALTER TABLE t SET (fillfactor = 70)",
            "ALTER TABLE t ATTACH PARTITION c FOR VALUES IN (1, 2)",
            "ALTER TYPE mood ADD VALUE 'x'",
            "ALTER DOMAIN d ADD CONSTRAINT k CHECK (VALUE > 0)",
            "ALTER SEQUENCE s INCREMENT BY 2",
            "ALTER FUNCTION f(int) SECURITY DEFINER",
            "ALTER VIEW v RENAME TO w",
            "DROP INDEX i",
            "DROP VIEW v",
            "DROP TYPE x",
            "COMMENT ON TABLE t IS 'drop table'",
            "SET search_path = a",
            "REFRESH MATERIALIZED VIEW m",
        ] {
            assert_eq!(kind(sql), "covered", "{sql}");
        }
        assert_eq!(kind("ALTER TABLE t ALTER COLUMN c TYPE bigint"), "type_change");
    }
}
