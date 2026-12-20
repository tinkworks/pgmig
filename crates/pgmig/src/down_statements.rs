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
    /// Covered when it happens once, by the net difference between the two states, and not when the
    /// same `key` happens again in the files being undone: a column's type changed twice (narrowed
    /// and changed back), an enum value renamed twice (names swapped). The caller marks every
    /// occurrence of a key that is seen more than once.
    Repeat { kind: &'static str, key: String, detail: String },
    /// `COMMENT ON COLUMN` of this relation: covered when the model holds the relation's columns
    /// (a table or a composite type), not when it is a view.
    CommentOnColumn(String),
}

fn lossy(kind: &'static str, detail: &str) -> Vec<Effect> {
    vec![Effect::Lossy { kind, detail: detail.to_owned() }]
}

fn unmodelled(what: impl Into<String>) -> Vec<Effect> {
    vec![Effect::Unmodelled(what.into())]
}

const MATVIEW: &str = "a materialized view runs its query when it is made, refreshed or made again, and the query may call a function that changes rows (or read a view that does)";
const UNKNOWN: &str = "may run anything, such as a function that changes rows; the plan cannot tell";
const DATA: &str = "changed rows; the plan cannot undo data changes";

/// Statements that change nothing the schema holds: transaction control, locks, and maintenance that
/// rewrites storage and not rows.
const HARMLESS: &[&str] = &["BEGIN", "START", "COMMIT", "END", "ROLLBACK", "LOCK", "ANALYZE", "VACUUM", "REINDEX"];

/// Settings a `SET` may change: none of them changes what a statement leaves behind.
const SETTINGS: &[&str] = &[
    "SEARCH_PATH",
    "STATEMENT_TIMEOUT",
    "LOCK_TIMEOUT",
    "CLIENT_MIN_MESSAGES",
    "CHECK_FUNCTION_BODIES",
    "IDLE_IN_TRANSACTION_SESSION_TIMEOUT",
];

const RENAME: &str = "swapping names leaves data (or privileges) under the other name, which the net difference cannot see";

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

/// Words that start something in a query that is not a function call: keywords and type names.
const NOT_CALLS: &[&str] = &[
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
    "VARBIT",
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
    "CHECK",
    "DEFAULT",
    "TO",
    "KEY",
    "UNIQUE",
    "REFERENCES",
];

/// Functions of the server that read their arguments and change nothing, which a column default, a
/// generated column or a check may call (a user's function may write).
const PURE_CALLS: &[&str] = &[
    "NOW",
    "CURRENT_TIMESTAMP",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "LOCALTIMESTAMP",
    "CLOCK_TIMESTAMP",
    "STATEMENT_TIMESTAMP",
    "TRANSACTION_TIMESTAMP",
    "GEN_RANDOM_UUID",
    "NEXTVAL",
    "RANDOM",
    "COALESCE",
    "NULLIF",
    "GREATEST",
    "LEAST",
    "LOWER",
    "UPPER",
    "LENGTH",
    "CHAR_LENGTH",
    "CONCAT",
    "ABS",
    "ROUND",
    "CEIL",
    "FLOOR",
    "CAST",
    "ARRAY",
    "ROW",
    "EXTRACT",
    "DATE_TRUNC",
    "TO_CHAR",
    "MD5",
    "TRIM",
    "SUBSTRING",
    "POSITION",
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
        // A query may call a function, a view may call one, and a materialized view runs its query.
        "DO" | "CALL" | "SELECT" | "WITH" | "VALUES" | "TABLE" | "EXECUTE" | "EXPLAIN" | "REFRESH" => lossy("unknown_effect", UNKNOWN),
        first if HARMLESS.contains(&first) => Vec::new(),
        "SET" | "RESET" => {
            let at = if matches!(w(1), "LOCAL" | "SESSION") { 2 } else { 1 };
            if (w(0) == "RESET" && w(1) == "ALL") || SETTINGS.contains(&w(at)) {
                Vec::new()
            } else {
                unmodelled(format!("{} {}", w(0), w(at)))
            }
        }
        "CREATE" => create(&t),
        "DROP" => drop_statement(&t),
        "ALTER" => alter(&t),
        "COMMENT" => comment(&t),
        "GRANT" | "REVOKE" => unmodelled(w(0)),
        _ => unmodelled(first_words(&t)),
    }
}

/// `COMMENT ON <kind>`: the model holds the comments of tables, columns of tables and composite types,
/// constraints, indexes, views, materialized views, sequences, types, domains, functions, procedures and
/// schemas; not those of extensions, and not those of the columns of a view.
fn comment(t: &[String]) -> Vec<Effect> {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let kind = if w(2) == "MATERIALIZED" { "VIEW" } else { w(2) };
    match kind {
        "TABLE" | "CONSTRAINT" | "INDEX" | "VIEW" | "SEQUENCE" | "TYPE" | "DOMAIN" | "FUNCTION" | "PROCEDURE" | "SCHEMA" => Vec::new(),
        "COLUMN" => {
            // `[schema.]relation.column`: the name before the last dot-separated part.
            let mut parts = vec![norm(w(3))];
            let mut i = 4;
            while w(i) == "." {
                parts.push(norm(w(i + 1)));
                i += 2;
            }
            if parts.len() < 2 { unmodelled("COMMENT ON COLUMN") } else { vec![Effect::CommentOnColumn(parts[parts.len() - 2].clone())] }
        }
        other => unmodelled(format!("COMMENT ON {other}")),
    }
}

/// A name as the server folds it: an unquoted one to lower case, a quoted one as written.
fn norm(token: &str) -> String {
    match token.strip_prefix('"') {
        Some(quoted) => quoted.to_owned(),
        None => token.to_ascii_lowercase(),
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

/// Whether the tokens hold a call of a function that may write: a name followed by `(` that is not a
/// keyword, a type name or a function of the server known to be pure. A quoted name is a call.
fn unsafe_calls(t: &[String]) -> bool {
    t.windows(2).any(|p| {
        p[1] == "("
            && (p[0].starts_with('"') || p[0].starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
            && !NOT_CALLS.contains(&p[0].as_str())
            && !PURE_CALLS.contains(&p[0].as_str())
    })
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
    let toast = t.windows(2).any(|p| p[0] == "TOAST" && p[1] == ".");
    match w(i) {
        "TABLE" => {
            if top_level(t, "AS") {
                lossy("unknown_effect", "CREATE TABLE AS runs a query, which may call a function that changes rows")
            } else if has("INHERITS") || has("TABLESPACE") || top_level(t, "USING") || toast {
                unmodelled("CREATE TABLE with INHERITS, TABLESPACE, USING or TOAST options")
            } else {
                Vec::new()
            }
        }
        "INDEX" if has("TABLESPACE") => unmodelled("CREATE INDEX with TABLESPACE"),
        "INDEX" | "VIEW" | "FUNCTION" | "PROCEDURE" | "SEQUENCE" | "DOMAIN" | "EXTENSION" => Vec::new(),
        // Whatever the view's query is (it may call a function, or read a view that does), it runs
        // when the view is made, and the plan that makes it again runs it too.
        "MATERIALIZED" if w(i + 1) == "VIEW" => lossy("unknown_effect", MATVIEW),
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
    if w(1) == "MATERIALIZED" {
        return lossy("unknown_effect", MATVIEW);
    }
    let kind = w(1);
    if kind == "TABLE" {
        lossy("drop_table", "the table's rows are lost; the plan recreates it empty")
    } else if t.iter().any(|x| x == "CASCADE") {
        lossy("drop_cascade", "CASCADE drops what depends on the object, which the plan does not list")
    } else if kind == "SEQUENCE" {
        lossy("drop_sequence", "the sequence's position is lost; the plan creates it from its start")
    } else if kind == "EXTENSION" {
        lossy("drop_extension", "the tables the extension owns are dropped with their rows; the plan makes the extension again")
    } else if ["INDEX", "VIEW", "FUNCTION", "PROCEDURE", "TYPE", "DOMAIN", "SCHEMA"].contains(&kind) {
        // A range or base type is not in the model; the caller compares the two replays for those.
        Vec::new()
    } else {
        unmodelled(format!("DROP {kind}"))
    }
}

fn alter(t: &[String]) -> Vec<Effect> {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let has = |word: &str| t.iter().any(|x| x == word);
    if w(1) == "MATERIALIZED" {
        return lossy("unknown_effect", MATVIEW);
    }
    let kind = w(1);
    if !["TABLE", "INDEX", "VIEW", "FUNCTION", "PROCEDURE", "SEQUENCE", "TYPE", "DOMAIN", "SCHEMA", "EXTENSION"].contains(&kind) {
        return unmodelled(first_words(t));
    }
    if let Some(p) = t.windows(2).find(|p| UNMODELLED_PAIRS.iter().any(|(a, b)| p[0] == *a && p[1] == *b)) {
        return unmodelled(format!("`{} {}` on a {}", p[0], p[1], kind.to_lowercase()));
    }
    if has("INHERIT") || (has("DEPENDS") && has("EXTENSION")) {
        return unmodelled(format!("inheritance or a dependency on a {}", kind.to_lowercase()));
    }
    if has("CASCADE") {
        return lossy("drop_cascade", "CASCADE drops what depends on the object, which the plan does not list");
    }
    let start = skip_words(t, 2, &["IF", "EXISTS", "ONLY"]);
    let after = skip_name(t, start);
    let first = w(after);
    let covered = |ok: bool, what: &str| if ok { Vec::new() } else { unmodelled(format!("ALTER {kind} ... {what}")) };
    // Only an index's or a constraint's name carries nothing but itself.
    let renamed = || lossy("rename", RENAME);
    match kind {
        "TABLE" => alter_table(t, start, after),
        "INDEX" if first == "RENAME" => Vec::new(),
        "INDEX" => covered(first == "ATTACH", first),
        _ if first == "RENAME" && kind != "TYPE" => renamed(),
        "VIEW" => covered(matches!(first, "SET" | "RESET") && w(after + 1) == "(", first),
        "SEQUENCE" => {
            let options = ["INCREMENT", "MINVALUE", "MAXVALUE", "START", "CACHE", "CYCLE", "NO", "AS", "OWNED", "RESTART"];
            if !options.contains(&first) {
                unmodelled(format!("ALTER SEQUENCE ... {first}"))
            } else if has("RESTART") {
                lossy("sequence_position", "the sequence's position was changed; the plan does not restore it")
            } else {
                Vec::new()
            }
        }
        "TYPE" if has("ATTRIBUTE") => lossy("alter_attribute", "stored values of the composite type change; the plan cannot restore them"),
        "TYPE" if first == "RENAME" && w(after + 1) == "VALUE" => vec![Effect::Repeat {
            kind: "rename",
            key: "enum value".into(),
            detail: format!("one of several renamed enum values: {RENAME}"),
        }],
        "TYPE" if first == "RENAME" => renamed(),
        "TYPE" => covered(first == "ADD" && w(after + 1) == "VALUE", first),
        "DOMAIN" => covered(
            matches!(first, "ADD" | "VALIDATE")
                || (first == "SET" && matches!(w(after + 1), "DEFAULT" | "NOT"))
                || (first == "DROP" && matches!(w(after + 1), "DEFAULT" | "NOT" | "CONSTRAINT")),
            first,
        ),
        "FUNCTION" | "PROCEDURE" => covered(
            matches!(
                first,
                "IMMUTABLE"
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
        "SCHEMA" => covered(false, first),
        // The update script can do anything.
        _ if first == "UPDATE" => lossy("unknown_effect", UNKNOWN),
        _ => covered(false, first),
    }
}

fn alter_table(t: &[String], start: usize, after: usize) -> Vec<Effect> {
    let table = t[start..after].iter().rev().find(|x| !matches!(x.as_str(), "." | "(" | ")")).map(|x| norm(x)).unwrap_or_default();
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
        let toast = s.windows(2).any(|p| p[0] == "TOAST" && p[1] == ".");
        match w(0) {
            "ADD" => {
                // A default, a generated column or a check is run over the rows that are there.
                let expression = s.iter().enumerate().find(|(i, x)| {
                    matches!(x.as_str(), "DEFAULT" | "CHECK") || (x.as_str() == "AS" && s.get(i + 1).is_some_and(|n| n == "("))
                });
                if expression.is_some_and(|(i, _)| unsafe_calls(&s[i..])) {
                    out.extend(lossy("unknown_effect", "a default, generated column or check calls a function that may change rows"));
                }
            }
            "VALIDATE" | "REPLICA" => {}
            "RENAME" if w(1) == "CONSTRAINT" => {}
            "RENAME" => out.extend(lossy("rename", RENAME)),
            "DROP" if w(1) == "CONSTRAINT" => {}
            "DROP" => out.extend(lossy("drop_column", "the column's values are lost; the plan adds it back with its default, or NULL")),
            "ATTACH" | "DETACH" if w(1) == "PARTITION" => {}
            "SET" if toast => out.extend(unmodelled("table TOAST options")),
            "RESET" if toast => out.extend(unmodelled("table TOAST options")),
            "SET" if matches!(w(1), "LOGGED" | "UNLOGGED" | "(") => {}
            "RESET" if w(1) == "(" => {}
            "ALTER" if w(1) == "CONSTRAINT" => {}
            "ALTER" => {
                let at = if w(1) == "COLUMN" { 2 } else { 1 };
                let (column, action, next) = (w(at), w(at + 1), w(at + 2));
                let key = format!("{table}.{}", norm(column));
                let restarts = s.iter().any(|x| x == "RESTART");
                let ok = if restarts {
                    out.extend(lossy("sequence_position", "the identity's position was changed; the plan does not restore it"));
                    true
                } else if action == "DROP" && next == "IDENTITY" {
                    out.extend(lossy(
                        "drop_sequence",
                        "the identity's sequence and its position are dropped; the plan makes it from its start",
                    ));
                    true
                } else {
                    match action {
                        "TYPE" | "SET" if action == "TYPE" || next == "DATA" => {
                            if !using {
                                out.push(Effect::Repeat {
                                    kind: "alter_column_type",
                                    key: format!("type {key}"),
                                    detail: format!("one of several type changes of column {key}: a value may not survive a narrower type and the way back"),
                                });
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
                        "DROP" => matches!(next, "DEFAULT" | "NOT" | "EXPRESSION"),
                        "ADD" => next == "GENERATED",
                        _ => false,
                    }
                };
                if !ok {
                    out.extend(unmodelled(format!("ALTER COLUMN ... {action} {next}")));
                }
            }
            "ATTACH" | "DETACH" | "SET" | "RESET" => out.extend(unmodelled(format!("ALTER TABLE ... {} {}", w(0), w(1)))),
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
                Effect::Repeat { kind, .. } => format!("repeat {kind}"),
                Effect::CommentOnColumn(_) => "comment_on_column".to_owned(),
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
            "CREATE MATERIALIZED VIEW m AS SELECT 1 FROM t",
            "CREATE MATERIALIZED VIEW m AS SELECT 1 FROM t WITH NO DATA",
            "CREATE MATERIALIZED VIEW m AS SELECT \"w\"() AS x",
            "DROP MATERIALIZED VIEW m",
            "ALTER MATERIALIZED VIEW m SET (fillfactor = 70)",
            "CREATE MATERIALIZED VIEW m AS SELECT \"F\"() FROM t WITH DATA",
            "REFRESH MATERIALIZED VIEW m",
            "ALTER TABLE t ADD COLUMN c int DEFAULT f()",
            "ALTER TABLE t ADD COLUMN c int DEFAULT \"f\"(1)",
            "ALTER TABLE t ADD CONSTRAINT k CHECK (f(c))",
            "ALTER TABLE t ADD COLUMN g int GENERATED ALWAYS AS (f(c)) STORED",
            "ALTER EXTENSION e UPDATE",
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
            ("ALTER TABLE t DROP CONSTRAINT k CASCADE", "drop_cascade"),
            ("DROP SEQUENCE s", "drop_sequence"),
            ("DROP EXTENSION e", "drop_extension"),
            ("ALTER TABLE t DROP COLUMN c", "drop_column"),
            ("ALTER TABLE t DROP c", "drop_column"),
            ("ALTER TABLE t ALTER COLUMN c TYPE int USING c::int", "alter_column_type"),
            ("ALTER TYPE pr ADD ATTRIBUTE z int", "alter_attribute"),
            ("ALTER TYPE pr DROP ATTRIBUTE z", "alter_attribute"),
            ("ALTER SEQUENCE s RESTART WITH 10", "sequence_position"),
            ("ALTER TABLE t ALTER COLUMN id RESTART WITH 10", "sequence_position"),
            ("ALTER TABLE t ALTER COLUMN id SET GENERATED ALWAYS RESTART WITH 100", "sequence_position"),
            ("ALTER TABLE t ALTER COLUMN id SET CACHE 1 RESTART WITH 100", "sequence_position"),
            ("ALTER TABLE t ALTER COLUMN id DROP IDENTITY", "drop_sequence"),
            ("ALTER TABLE t RENAME TO u", "rename"),
            ("ALTER TABLE t RENAME COLUMN a TO b", "rename"),
            ("ALTER TABLE t RENAME a TO b", "rename"),
            ("ALTER SCHEMA s RENAME TO r", "rename"),
            ("ALTER SEQUENCE s RENAME TO r", "rename"),
            ("ALTER VIEW v RENAME TO w", "rename"),
            ("ALTER TYPE mood RENAME TO m", "rename"),
            ("ALTER FUNCTION f(int) RENAME TO g", "rename"),
            ("ALTER TABLE t ALTER COLUMN c TYPE date, ALTER c2 SET DATA TYPE text", "repeat alter_column_type+repeat alter_column_type"),
            ("ALTER TYPE mood RENAME VALUE 'a' TO 'b'", "repeat rename"),
        ] {
            assert_eq!(kind(sql), k, "{sql}");
        }
        // The same column, however it is spelled.
        let key = |sql: &str| match classify(sql).remove(0) {
            Effect::Repeat { key, .. } => key,
            other => panic!("{other:?}"),
        };
        let spelled = [
            "ALTER TABLE a ALTER ts TYPE date",
            "ALTER TABLE \"a\" ALTER \"ts\" TYPE date",
            "ALTER TABLE public.A ALTER COLUMN TS TYPE date",
        ];
        assert!(spelled.iter().all(|s| key(s) == key(spelled[0])), "{:?}", spelled.map(key));
        assert_ne!(key("ALTER TABLE a ALTER \"Ts\" TYPE date"), key(spelled[0]));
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
            "CREATE TABLE c (a int) USING heap",
            "CREATE TABLE c (a int) WITH (toast.autovacuum_enabled = false)",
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
            "ALTER TABLE t SET (toast.autovacuum_enabled = false)",
            "ALTER TABLE t RESET (toast.autovacuum_enabled)",
            "ALTER TABLE t CLUSTER ON i",
            "ALTER INDEX i SET (fillfactor = 50)",
            "ALTER TYPE b SET (RECEIVE = r)",
            "ALTER SCHEMA s OWNER TO r",
            "ALTER POLICY p ON t USING (false)",
            "GRANT SELECT ON t TO r",
            "REVOKE ALL ON t FROM r",
            "COMMENT ON TRIGGER x ON t IS 'c'",
            "COMMENT ON EXTENSION e IS 'c'",
            "SECURITY LABEL ON TABLE t IS 'x'",
            "SET ROLE r",
            "SET SESSION AUTHORIZATION r",
            "SET default_tablespace = x",
            "SAVEPOINT s",
        ] {
            assert_eq!(kind(sql), "unmodelled", "{sql}");
        }
    }

    /// Why each of these loses nothing is in DESIGN.md.
    #[test]
    fn what_the_model_covers_and_loses_nothing_is_covered() {
        for sql in [
            "CREATE TABLE t (owner text, \"drop\" int, g int GENERATED ALWAYS AS (1) STORED)",
            "CREATE TABLE c PARTITION OF p FOR VALUES IN (1)",
            "CREATE UNIQUE INDEX i ON t (a)",
            "CREATE OR REPLACE VIEW v AS SELECT 1",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT delete_all() $$",
            "CREATE SCHEMA IF NOT EXISTS s",
            "CREATE EXTENSION e",
            "CREATE TYPE mood AS ENUM ('a')",
            "CREATE TYPE pr AS (a int, b text)",
            "ALTER TABLE t ADD COLUMN owner text, ADD CONSTRAINT k UNIQUE (owner)",
            "ALTER TABLE t ADD COLUMN d timestamptz DEFAULT now() NOT NULL, ADD COLUMN u uuid DEFAULT gen_random_uuid()",
            "ALTER TABLE t ADD COLUMN v numeric(10,2) DEFAULT 0",
            "ALTER TABLE t ALTER COLUMN c SET DEFAULT f(), ALTER COLUMN d DROP NOT NULL, ALTER e ADD GENERATED ALWAYS AS IDENTITY",
            "ALTER TABLE t DROP CONSTRAINT k, RENAME CONSTRAINT a TO b",
            "ALTER TABLE t SET (fillfactor = 70)",
            "ALTER TABLE t ATTACH PARTITION c FOR VALUES IN (1, 2)",
            "ALTER TYPE mood ADD VALUE 'x'",
            "ALTER DOMAIN d ADD CONSTRAINT k CHECK (VALUE > 0)",
            "ALTER SEQUENCE s INCREMENT BY 2",
            "ALTER INDEX i RENAME TO j",
            "ALTER FUNCTION f(int) SECURITY DEFINER",
            "ALTER VIEW v SET (security_barrier = true)",
            "DROP INDEX i",
            "DROP VIEW v",
            "DROP TYPE x",
            "COMMENT ON TABLE t IS 'drop table'",
            "SET search_path = a",
            "RESET ALL",
            "LOCK TABLE t",
        ] {
            assert_eq!(kind(sql), "covered", "{sql}");
        }
        assert_eq!(kind("ALTER TABLE t ALTER COLUMN c TYPE bigint"), "repeat alter_column_type");
        assert_eq!(classify("COMMENT ON COLUMN s.v.c IS 'x'"), [Effect::CommentOnColumn("v".into())]);
    }
}
