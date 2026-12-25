//! What each statement of a migration file being undone (and of the plan that undoes it) does, read
//! from its tokens (a statement is never parsed): a down runs without a flag only when the statement
//! is on a short list, and the list fails closed.
//!
//! A statement is covered only if it can run no user code at all: no function, operator, cast, domain,
//! index expression, default, check or generated column of a user can run while it executes, so it
//! cannot write, and it does not adopt an object that existed before the up (`IF NOT EXISTS`, `OR
//! REPLACE`). What touches the rows that are there, or evaluates an expression, is `unknown_effect`;
//! what the model does not hold is [`Effect::Unmodelled`]. Every covered statement has its reason in
//! one line in `DESIGN.md`.

use pgmig_sql::tokens;

/// One thing undoing a statement means; a statement that is covered has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// It destroys or changes data, or may: `kind` is an [`crate::Irreversible`] kind.
    Lossy { kind: &'static str, detail: String },
    /// A kind of object, setting or subcommand pgmig does not model, so the plan would not undo it.
    Unmodelled(String),
    /// Covered when it happens once, by the net difference between the two states, and not when the
    /// same `key` happens again in the files being undone: an enum value renamed twice (names
    /// swapped). The caller marks every occurrence of a key that is seen more than once.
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

fn unknown(why: &str) -> Vec<Effect> {
    lossy("unknown_effect", why)
}

const UNKNOWN: &str = "may run anything, such as a function that changes rows; the plan cannot tell";
const DATA: &str = "changed rows; the plan cannot undo data changes";
const MATVIEW: &str = "a materialized view runs its query when it is made, refreshed or made again, and the query may call a function that changes rows (or read a view that does)";
const RENAME: &str = "swapping names leaves data (or privileges) under the other name, which the net difference cannot see";
const ADOPTS: &str = "IF NOT EXISTS or OR REPLACE may adopt an object that existed before the up, which the down would drop or replace";
const ROWS: &str =
    "runs over the rows that are there, and may call a function, an operator, a cast or a domain check of a user, which may change rows";

/// Statements that run nothing and hold no schema or rows: transaction control and a lock.
const HARMLESS: &[&str] = &["BEGIN", "START", "COMMIT", "END", "ROLLBACK", "LOCK"];

/// Settings a `SET` may change: none of them changes what a statement leaves behind.
const SETTINGS: &[&str] = &[
    "SEARCH_PATH",
    "STATEMENT_TIMEOUT",
    "LOCK_TIMEOUT",
    "CLIENT_MIN_MESSAGES",
    "CHECK_FUNCTION_BODIES",
    "IDLE_IN_TRANSACTION_SESSION_TIMEOUT",
];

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

/// The words of the types of the server, in a column definition: a name that is none of these may be
/// a domain, whose default and checks are code of a user.
const BUILTIN_TYPE_WORDS: &[&str] = &[
    "INT",
    "INTEGER",
    "INT2",
    "INT4",
    "INT8",
    "SMALLINT",
    "BIGINT",
    "SERIAL",
    "BIGSERIAL",
    "SMALLSERIAL",
    "TEXT",
    "VARCHAR",
    "CHAR",
    "CHARACTER",
    "VARYING",
    "BOOLEAN",
    "BOOL",
    "NUMERIC",
    "DECIMAL",
    "REAL",
    "FLOAT",
    "FLOAT4",
    "FLOAT8",
    "DOUBLE",
    "PRECISION",
    "DATE",
    "TIME",
    "TIMESTAMP",
    "TIMESTAMPTZ",
    "TIMETZ",
    "INTERVAL",
    "UUID",
    "JSON",
    "JSONB",
    "BYTEA",
    "INET",
    "CIDR",
    "MACADDR",
    "MONEY",
    "BIT",
    "VARBIT",
    "WITH",
    "WITHOUT",
    "ZONE",
];

/// What undoing `sql` means; empty when it is covered.
pub(crate) fn classify(sql: &str) -> Vec<Effect> {
    classify_with(sql, false)
}

/// What running `sql` as a step of the plan means: the same, except that `IF NOT EXISTS` and `OR
/// REPLACE` are the plan's own, and only what may run user code matters to the caller.
pub(crate) fn classify_plan(sql: &str) -> Vec<Effect> {
    classify_with(sql, true)
}

fn classify_with(sql: &str, plan: bool) -> Vec<Effect> {
    let t = tokens(sql);
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let has = |word: &str| t.iter().any(|x| x == word);
    let adopts =
        t.windows(3).any(|p| p[0] == "IF" && p[1] == "NOT" && p[2] == "EXISTS") || t.windows(2).any(|p| p[0] == "OR" && p[1] == "REPLACE");
    match w(0) {
        "INSERT" | "UPDATE" | "DELETE" | "TRUNCATE" | "COPY" | "MERGE" => lossy("data_change", DATA),
        "WITH" if has("INSERT") || has("UPDATE") || has("DELETE") || has("MERGE") => lossy("data_change", DATA),
        // A query may call a function, a view may call one, a materialized view runs its query, and
        // ANALYZE, VACUUM and REINDEX evaluate the expressions of the indexes of the table.
        "DO" | "CALL" | "SELECT" | "WITH" | "VALUES" | "TABLE" | "EXECUTE" | "EXPLAIN" | "REFRESH" | "ANALYZE" | "VACUUM" | "REINDEX" => {
            unknown(UNKNOWN)
        }
        first if HARMLESS.contains(&first) => Vec::new(),
        "SET" | "RESET" => {
            let at = if matches!(w(1), "LOCAL" | "SESSION") { 2 } else { 1 };
            if (w(0) == "RESET" && w(1) == "ALL") || SETTINGS.contains(&w(at)) {
                Vec::new()
            } else {
                unmodelled(format!("{} {}", w(0), w(at)))
            }
        }
        "CREATE" | "ALTER" if adopts && !plan => unknown(ADOPTS),
        "CREATE" => create(&t),
        "DROP" => drop_statement(&t),
        "ALTER" => alter(&t),
        "COMMENT" => comment(&t),
        "GRANT" | "REVOKE" => unmodelled(w(0)),
        _ => unmodelled(first_words(&t)),
    }
}

/// `COMMENT ON <kind>`: a comment runs no code. The model holds the comments of tables, columns of
/// tables and composite types, constraints, indexes, views, materialized views, sequences, types,
/// domains, functions, procedures and schemas; not those of extensions, and not those of the columns
/// of a view.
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
pub(crate) fn norm(token: &str) -> String {
    match token.strip_prefix('"') {
        Some(quoted) => quoted.to_owned(),
        None => token.to_ascii_lowercase(),
    }
}

fn first_words(t: &[String]) -> String {
    t.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
}

/// An identifier: a quoted name, or a word that starts like one.
fn is_ident(tok: &str) -> bool {
    tok.starts_with('"') || tok.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

/// The index after the name at `i`: `a`, `a.b`, and an argument list `(...)` after it.
fn skip_name(t: &[String], mut i: usize) -> usize {
    i += 1;
    while t.get(i).is_some_and(|x| x == ".") {
        i += 2;
    }
    if t.get(i).is_some_and(|x| x == "(") {
        i = skip_group(t, i);
    }
    i
}

/// The index after the parenthesized group that starts at `i`.
fn skip_group(t: &[String], mut i: usize) -> usize {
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
    i
}

/// The index after the dotted name at `i`, `None` when there is none.
fn dotted(t: &[String], mut i: usize) -> Option<usize> {
    if !t.get(i).is_some_and(|x| is_ident(x)) {
        return None;
    }
    i += 1;
    while t.get(i).is_some_and(|x| x == ".") {
        if !t.get(i + 1).is_some_and(|x| is_ident(x)) {
            return None;
        }
        i += 2;
    }
    Some(i)
}

/// The index after a list of plain column names in parentheses at `i`, with `ASC`, `DESC` and `NULLS
/// FIRST|LAST` allowed: a name followed by anything else is an expression, an operator class or a
/// collation, which may be code.
fn plain_group(t: &[String], mut i: usize) -> Option<usize> {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    if w(i) != "(" {
        return None;
    }
    i += 1;
    loop {
        if !is_ident(w(i)) {
            return None;
        }
        i += 1;
        if matches!(w(i), "ASC" | "DESC") {
            i += 1;
        }
        if w(i) == "NULLS" && matches!(w(i + 1), "FIRST" | "LAST") {
            i += 2;
        }
        match w(i) {
            "," => i += 1,
            ")" => return Some(i + 1),
            _ => return None,
        }
    }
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

/// The number of tokens of a literal at `i` (a string, a number, `NULL`, `TRUE`, `FALSE`), `None`
/// when what is there is anything else: a call, an operator, a cast.
fn literal_len(t: &[String], i: usize) -> Option<usize> {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let number = |i: usize| w(i).starts_with(|c: char| c.is_ascii_digit());
    let sign = usize::from(w(i) == "-");
    match w(i + sign) {
        "'" if sign == 0 => Some(1),
        "NULL" | "TRUE" | "FALSE" if sign == 0 => Some(1),
        _ if number(i + sign) => Some(sign + if w(i + sign + 1) == "." && number(i + sign + 2) { 3 } else { 1 }),
        _ => None,
    }
}

/// The words after `FOREIGN KEY (...) REFERENCES t (...)` or a column's `REFERENCES t (...)` that
/// only say what happens later and run nothing: `MATCH`, `ON DELETE|UPDATE action`, `DEFERRABLE`,
/// `INITIALLY`, `NOT VALID`. Returns the index where something else starts.
fn references_tail(t: &[String], mut i: usize) -> usize {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    loop {
        match (w(i), w(i + 1)) {
            ("MATCH", "FULL" | "SIMPLE" | "PARTIAL") => i += 2,
            ("ON", "DELETE" | "UPDATE") => {
                i += 2;
                i = match (w(i), w(i + 1)) {
                    ("CASCADE" | "RESTRICT", _) => i + 1,
                    ("NO", "ACTION") => i + 2,
                    ("SET", "NULL" | "DEFAULT") => plain_group(t, i + 2).unwrap_or(i + 2),
                    _ => return i,
                }
            }
            ("DEFERRABLE", _) => i += 1,
            ("NOT", "DEFERRABLE" | "VALID") => i += 2,
            ("INITIALLY", "DEFERRED" | "IMMEDIATE") => i += 2,
            _ => return i,
        }
    }
}

/// `REFERENCES t [(cols)] tail` at `i`: the index after it.
fn references(t: &[String], i: usize) -> Option<usize> {
    let mut i = dotted(t, i + 1)?;
    if t.get(i).is_some_and(|x| x == "(") {
        i = plain_group(t, i)?;
    }
    Some(references_tail(t, i))
}

/// A table constraint that checks nothing of the rows with code: a key on plain columns, a foreign key
/// on plain columns (checked with the equality of the columns' types), a check that is not validated.
fn constraint_ok(c: &[String]) -> bool {
    let w = |i: usize| c.get(i).map_or("", String::as_str);
    let end = |i: usize| i >= c.len();
    match w(0) {
        "PRIMARY" if w(1) == "KEY" => plain_group(c, 2).is_some_and(|i| end(references_tail(c, i))),
        "UNIQUE" => {
            let i = if w(1) == "NULLS" && w(2) == "NOT" && w(3) == "DISTINCT" { 4 } else { 1 };
            plain_group(c, i).is_some_and(|i| end(references_tail(c, i)))
        }
        "FOREIGN" if w(1) == "KEY" => {
            let Some(i) = plain_group(c, 2) else { return false };
            w(i) == "REFERENCES" && references(c, i).is_some_and(end)
        }
        // Evaluated over the rows only when it is validated: `NOT VALID` leaves that to a later
        // `VALIDATE CONSTRAINT`, which is `unknown_effect`.
        "CHECK" => {
            let i = skip_group(c, 1);
            let i = if w(i) == "NO" && w(i + 1) == "INHERIT" { i + 2 } else { i };
            w(i) == "NOT" && w(i + 1) == "VALID" && end(i + 2)
        }
        _ => false,
    }
}

/// A column definition of `ADD COLUMN` that runs no code over the rows that are there: a type of the
/// server, `NOT NULL`, a literal default, a key, a reference. A default that is a call or an operator,
/// a check, a generated column, a type that may be a domain (whose default and checks are code) are not.
fn column_def_ok(s: &[String]) -> bool {
    let w = |i: usize| s.get(i).map_or("", String::as_str);
    if !is_ident(w(0)) {
        return false;
    }
    let starts_clause = |x: &str| {
        matches!(x, "NOT" | "NULL" | "DEFAULT" | "PRIMARY" | "UNIQUE" | "REFERENCES" | "CONSTRAINT" | "COLLATE" | "CHECK" | "GENERATED")
    };
    let mut i = 1;
    let type_start = i;
    while i < s.len() && !starts_clause(&s[i]) {
        let ok = BUILTIN_TYPE_WORDS.contains(&s[i].as_str())
            || matches!(s[i].as_str(), "(" | ")" | "," | "[" | "]")
            || s[i].starts_with(|c: char| c.is_ascii_digit());
        if !ok {
            return false;
        }
        i += 1;
    }
    if i == type_start {
        return false;
    }
    while i < s.len() {
        match (w(i), w(i + 1)) {
            ("NOT", "NULL") | ("PRIMARY", "KEY") => i += 2,
            ("NULL" | "UNIQUE", _) => i += 1,
            ("DEFAULT", _) => match literal_len(s, i + 1) {
                Some(n) => i += 1 + n,
                None => return false,
            },
            ("REFERENCES", _) => match references(s, i) {
                Some(next) => i = next,
                None => return false,
            },
            ("CONSTRAINT", _) => i += 2,
            ("COLLATE", _) => match dotted(s, i + 1) {
                Some(next) => i = next,
                None => return false,
            },
            _ => return false,
        }
    }
    true
}

/// `CREATE [UNIQUE] INDEX [CONCURRENTLY] [name] ON [ONLY] t [USING method] (plain columns) [INCLUDE
/// (columns)] [WITH (...)]` and nothing else: no expression, no predicate, no operator class, no
/// collation, which are where an index can run code of a user over the rows.
fn index_ok(t: &[String], i: usize) -> bool {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let mut i = skip_words(t, i, &["CONCURRENTLY"]);
    i = skip_words(t, i, &["IF", "NOT", "EXISTS"]);
    if w(i) != "ON" {
        if !is_ident(w(i)) {
            return false;
        }
        i += 1;
    }
    if w(i) != "ON" {
        return false;
    }
    i = skip_words(t, i + 1, &["ONLY"]);
    let Some(mut i) = dotted(t, i) else { return false };
    if w(i) == "USING" && is_ident(w(i + 1)) {
        i += 2;
    }
    let Some(mut i) = plain_group(t, i) else { return false };
    if w(i) == "INCLUDE" {
        let Some(next) = plain_group(t, i + 1) else { return false };
        i = next;
    }
    if w(i) == "NULLS" && w(i + 1) == "NOT" && w(i + 2) == "DISTINCT" {
        i += 3;
    }
    if w(i) == "WITH" && w(i + 1) == "(" {
        i = skip_group(t, i + 1);
    }
    i >= t.len()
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
        // A new table has no rows: nothing runs, whatever its defaults and checks say.
        "TABLE" => {
            if top_level(t, "AS") {
                unknown("CREATE TABLE AS runs a query, which may call a function that changes rows")
            } else if t.windows(2).any(|p| p[0] == "PARTITION" && p[1] == "OF") {
                unknown("a partition is checked against the rows of the default partition, with the expressions of the key")
            } else if has("INHERITS") || has("TABLESPACE") || top_level(t, "USING") || toast {
                unmodelled("CREATE TABLE with INHERITS, TABLESPACE, USING or TOAST options")
            } else {
                Vec::new()
            }
        }
        "INDEX" if has("TABLESPACE") => unmodelled("CREATE INDEX with TABLESPACE"),
        "INDEX" if index_ok(t, i + 1) => Vec::new(),
        "INDEX" => unknown(
            "an index over an expression, with a predicate, an operator class or a collation evaluates it over the rows that are there",
        ),
        // A new object that nothing uses yet; a view's query is not run until it is read.
        "VIEW" | "SEQUENCE" | "DOMAIN" => Vec::new(),
        // The body is parsed, not run; a language other than SQL and PL/pgSQL loads code.
        "FUNCTION" | "PROCEDURE" => {
            let language = t.iter().position(|x| x == "LANGUAGE").map_or("", |p| w(p + 1));
            if matches!(language, "SQL" | "PLPGSQL") {
                Vec::new()
            } else {
                unknown("the language of the function runs code when it is made")
            }
        }
        // The install script of an extension is code of its author.
        "EXTENSION" => unknown("the install script of an extension runs when it is made"),
        "MATERIALIZED" if w(i + 1) == "VIEW" => unknown(MATVIEW),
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
        return unknown(MATVIEW);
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
        // They hold no rows. The plan makes them again, and its own statements are judged too; a
        // range or base type is not in the model, and the caller compares the two replays for those.
        Vec::new()
    } else {
        unmodelled(format!("DROP {kind}"))
    }
}

fn alter(t: &[String]) -> Vec<Effect> {
    let w = |i: usize| t.get(i).map_or("", String::as_str);
    let has = |word: &str| t.iter().any(|x| x == word);
    if w(1) == "MATERIALIZED" {
        return unknown(MATVIEW);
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
    // `ON DELETE CASCADE` of a foreign key drops nothing now.
    if has("CASCADE") && has("DROP") {
        return lossy("drop_cascade", "CASCADE drops what depends on the object, which the plan does not list");
    }
    let start = skip_words(t, 2, &["IF", "EXISTS", "ONLY"]);
    let after = skip_name(t, start);
    let first = w(after);
    let covered = |ok: bool, what: &str| if ok { Vec::new() } else { unmodelled(format!("ALTER {kind} ... {what}")) };
    // Only an index's or a constraint's name carries nothing but itself.
    let renamed = || lossy("rename", RENAME);
    match kind {
        "TABLE" => alter_table(t, after),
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
        // A constraint is checked, or validated, over every column of the domain, with the code of its check.
        "DOMAIN" if matches!(first, "ADD" | "VALIDATE") => unknown(ROWS),
        "DOMAIN" => covered(
            (first == "SET" && matches!(w(after + 1), "DEFAULT" | "NOT"))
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
        // The update script can do anything.
        "EXTENSION" if first == "UPDATE" => unknown(UNKNOWN),
        _ => covered(false, first),
    }
}

fn alter_table(t: &[String], after: usize) -> Vec<Effect> {
    let mut out = Vec::new();
    if t.iter().any(|x| x == "USING") {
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
                // Whatever is added, the rows that are there are checked or filled with it.
                let (head, constraint) = match w(1) {
                    "CONSTRAINT" => (3, true),
                    "PRIMARY" | "UNIQUE" | "FOREIGN" | "CHECK" | "EXCLUDE" => (1, true),
                    "COLUMN" => (2, false),
                    _ => (1, false),
                };
                let ok = if constraint { s.get(head..).is_some_and(constraint_ok) } else { s.get(head..).is_some_and(column_def_ok) };
                if !ok {
                    out.extend(unknown(ROWS));
                }
            }
            "VALIDATE" => out.extend(unknown(ROWS)),
            "REPLICA" => {}
            "RENAME" if w(1) == "CONSTRAINT" => {}
            "RENAME" => out.extend(lossy("rename", RENAME)),
            "DROP" if w(1) == "CONSTRAINT" => {}
            "DROP" => out.extend(lossy("drop_column", "the column's values are lost; the plan adds it back with its default, or NULL")),
            // Attaching checks the rows against the partition constraint, with the expressions of the key;
            // detaching moves no row.
            "ATTACH" if w(1) == "PARTITION" => out.extend(unknown(ROWS)),
            "DETACH" if w(1) == "PARTITION" => {}
            "SET" if toast => out.extend(unmodelled("table TOAST options")),
            "RESET" if toast => out.extend(unmodelled("table TOAST options")),
            // Rewriting the table rebuilds its indexes, with the expressions of the indexes.
            "SET" if matches!(w(1), "LOGGED" | "UNLOGGED") => out.extend(unknown(ROWS)),
            "SET" if w(1) == "(" => {}
            "RESET" if w(1) == "(" => {}
            "ALTER" if w(1) == "CONSTRAINT" => {}
            "ALTER" => {
                let at = if w(1) == "COLUMN" { 2 } else { 1 };
                let (action, next) = (w(at + 1), w(at + 2));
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
                        // A rewrite through casts and domain checks of a user, and the generated column's expression.
                        "TYPE" => {
                            out.extend(unknown(ROWS));
                            true
                        }
                        "SET" if next == "DATA" || next == "EXPRESSION" => {
                            out.extend(unknown(ROWS));
                            true
                        }
                        // Stored, not evaluated; a null scan runs no code.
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
    }

    /// Anything that can run user code, or adopt an object that was there before the up.
    #[test]
    fn what_can_run_user_code_or_adopt_is_unknown() {
        for sql in [
            "DO $$ BEGIN END $$",
            "CALL p()",
            "SELECT f()",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "CREATE TABLE w AS SELECT f()",
            "CREATE TABLE c PARTITION OF p FOR VALUES IN (1)",
            "CREATE MATERIALIZED VIEW m AS SELECT 1 FROM t",
            "CREATE MATERIALIZED VIEW m AS SELECT 1 FROM t WITH NO DATA",
            "DROP MATERIALIZED VIEW m",
            "ALTER MATERIALIZED VIEW m SET (fillfactor = 70)",
            "REFRESH MATERIALIZED VIEW m",
            "ANALYZE t",
            "VACUUM t",
            "REINDEX TABLE t",
            "CREATE EXTENSION e",
            "CREATE FUNCTION f() RETURNS int LANGUAGE c AS 'x', 'y'",
            "CREATE FUNCTION f() RETURNS int AS 'SELECT 1'",
            "ALTER EXTENSION e UPDATE",
            // An index over an expression, a predicate, an operator class or a collation.
            "CREATE INDEX i ON t (lower(a))",
            "CREATE INDEX i ON t ((a + 1))",
            "CREATE INDEX i ON t (a) WHERE w(a) > 0",
            "CREATE INDEX i ON t (a text_pattern_ops)",
            "CREATE INDEX i ON t (a COLLATE \"C\")",
            // What is added is checked or filled over the rows that are there.
            "ALTER TABLE t ADD COLUMN c int DEFAULT f()",
            "ALTER TABLE t ADD COLUMN c int DEFAULT \"f\"(1)",
            "ALTER TABLE t ADD COLUMN c int DEFAULT (1 OPERATOR(public.+++) 1)",
            "ALTER TABLE t ADD COLUMN c int DEFAULT 1 + 1",
            "ALTER TABLE t ADD COLUMN c int DEFAULT now()",
            "ALTER TABLE t ADD COLUMN c d",
            "ALTER TABLE t ADD COLUMN c public.d",
            "ALTER TABLE t ADD COLUMN c int CHECK (c > 0)",
            "ALTER TABLE t ADD COLUMN g int GENERATED ALWAYS AS (f(c)) STORED",
            "ALTER TABLE t ADD CONSTRAINT k CHECK (f(c))",
            "ALTER TABLE t ADD CONSTRAINT k CHECK (c > 0)",
            "ALTER TABLE t ADD CONSTRAINT k UNIQUE (lower(c))",
            "ALTER TABLE t VALIDATE CONSTRAINT k",
            "ALTER TABLE t ALTER COLUMN c TYPE bigint",
            "ALTER TABLE t ALTER COLUMN c SET DATA TYPE text",
            "ALTER TABLE t ALTER COLUMN c SET EXPRESSION AS (f(a))",
            "ALTER TABLE t ATTACH PARTITION c FOR VALUES IN (1)",
            "ALTER TABLE t SET LOGGED",
            "ALTER TABLE t SET UNLOGGED",
            "ALTER DOMAIN d ADD CONSTRAINT k CHECK (VALUE > 0)",
            "ALTER DOMAIN d VALIDATE CONSTRAINT k",
            // IF NOT EXISTS and OR REPLACE adopt what was there before the up.
            "CREATE TABLE IF NOT EXISTS t (a int)",
            "CREATE SCHEMA IF NOT EXISTS s",
            "CREATE SEQUENCE IF NOT EXISTS s",
            "CREATE INDEX IF NOT EXISTS i ON t (a)",
            "CREATE OR REPLACE VIEW v AS SELECT 1",
            "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
            "ALTER TABLE t ADD COLUMN IF NOT EXISTS c int",
        ] {
            assert_eq!(kind(sql), "unknown_effect", "{sql}");
        }
    }

    #[test]
    fn an_exclusion_constraint_is_an_operator_and_a_using() {
        assert_eq!(kind("ALTER TABLE t ADD CONSTRAINT k EXCLUDE USING gist (c WITH =)"), "alter_column_type+unknown_effect");
    }

    #[test]
    fn the_plan_may_replace_and_create_if_not_exists() {
        assert!(classify_plan("CREATE OR REPLACE VIEW v AS SELECT 1").is_empty());
        assert!(classify_plan("CREATE TABLE IF NOT EXISTS t (a int)").is_empty());
        assert!(!classify_plan("CREATE INDEX i ON t USING btree (lower(a))").is_empty());
        assert!(!classify_plan("ALTER TABLE t ALTER COLUMN c TYPE bigint").is_empty());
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
            ("ALTER TYPE mood RENAME VALUE 'a' TO 'b'", "repeat rename"),
            ("ALTER TABLE t ALTER COLUMN c TYPE int USING c::int", "alter_column_type+unknown_effect"),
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

    /// Why each of these runs no user code and loses nothing is in DESIGN.md.
    #[test]
    fn what_runs_no_user_code_is_covered() {
        for sql in [
            "CREATE TABLE t (owner text, \"drop\" int, g int GENERATED ALWAYS AS (f(owner)) STORED, d dom DEFAULT f(), CHECK (g(x) > 0))",
            "CREATE UNIQUE INDEX i ON t (a)",
            "CREATE INDEX CONCURRENTLY i ON public.t USING btree (a DESC NULLS LAST, b) INCLUDE (c) WITH (fillfactor = 70)",
            "CREATE VIEW v AS SELECT f() FROM t",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT delete_all() $$",
            "CREATE PROCEDURE p() LANGUAGE plpgsql AS $$ BEGIN END $$",
            "CREATE SEQUENCE s",
            "CREATE DOMAIN d AS int CHECK (w(VALUE) > 0) DEFAULT w(1)",
            "CREATE SCHEMA s",
            "CREATE TYPE mood AS ENUM ('a')",
            "CREATE TYPE pr AS (a int, b text)",
            "ALTER TABLE t ADD COLUMN owner text, ADD COLUMN n numeric(10, 2) NOT NULL DEFAULT 0",
            "ALTER TABLE t ADD COLUMN d timestamp with time zone DEFAULT NULL, ADD COLUMN s varchar(20) DEFAULT 'x'",
            "ALTER TABLE t ADD COLUMN r int REFERENCES u (id) ON DELETE CASCADE",
            "ALTER TABLE t ADD COLUMN a int[]",
            "ALTER TABLE t ADD CONSTRAINT k PRIMARY KEY (a, b)",
            "ALTER TABLE t ADD CONSTRAINT k UNIQUE (a)",
            "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES u (id) ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED",
            "ALTER TABLE t ADD CONSTRAINT k CHECK (f(a)) NOT VALID",
            "ALTER TABLE t ALTER COLUMN c SET DEFAULT f(), ALTER COLUMN d DROP NOT NULL, ALTER e ADD GENERATED ALWAYS AS IDENTITY",
            "ALTER TABLE t ALTER COLUMN c SET NOT NULL",
            "ALTER TABLE t DROP CONSTRAINT k, RENAME CONSTRAINT a TO b",
            "ALTER TABLE t SET (fillfactor = 70)",
            "ALTER TABLE t DETACH PARTITION c",
            "ALTER TYPE mood ADD VALUE 'x'",
            "ALTER DOMAIN d SET DEFAULT 1",
            "ALTER DOMAIN d DROP CONSTRAINT k",
            "ALTER DOMAIN d SET NOT NULL",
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
            "COMMIT",
        ] {
            assert_eq!(kind(sql), "covered", "{sql}");
        }
        assert_eq!(classify("COMMENT ON COLUMN s.v.c IS 'x'"), [Effect::CommentOnColumn("v".into())]);
    }
}
