//! [`format_sql`]: SQL text in one canonical layout.
//!
//! Only whitespace between tokens and the letter case of unquoted keywords change. The server folds
//! unquoted words, so a formatted file makes what the file made before. Nothing is parsed: the layout
//! follows from the tokens, and a layout that suits a statement badly is ugly, never wrong. Each
//! statement's result is compared with what was written, token by token, and a statement for which that
//! fails, or that the formatter does not understand, stays as written.
//!
//! # Layout
//!
//! - One statement starts a line and ends in `;`. One blank line between statements stays, more
//!   become one: `-- pgmig:` directives belong to the statement below them only without a blank line.
//! - The columns of a `CREATE TABLE` and the attributes of a composite type have a line each. Any other
//!   statement is one line when it fits in [`WIDTH`], and else has a line for each clause, then for
//!   each item of a list, then for each `AND` or `OR`.
//! - Names, types and the bodies of literals, quoted identifiers and comments stay as written.

use crate::{Error, is_ident_char, is_ident_start, scan, split, starts};

/// The width a line may have before it is broken.
pub const WIDTH: usize = 100;
const INDENT: usize = 4;
/// A layout that changes when it is laid out again (a comment in an unexpected place) settles in a few
/// rounds; a statement that has not by then stays as written.
const ROUNDS: usize = 6;

/// Rewrite SQL text in the canonical layout. Formatting the result again changes nothing.
pub fn format_sql(text: &str) -> Result<String, Error> {
    let file = split(text)?;
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (statement, start) in file.statements.iter().zip(starts(text, &file)) {
        gap(&text[done..start], &mut out, false);
        done = start + statement.sql.len();
        if copies_from_stdin(&statement.sql) {
            // What follows is data, not SQL.
            return Ok(out + &text[start..]);
        }
        match format_statement(&statement.sql) {
            Some(sql) => out.push_str(&sql),
            None => out.push_str(&statement.sql),
        }
        // A `;` after a line comment would be part of it.
        let commented = lex(&statement.sql).last().is_some_and(|t| t.kind == Kind::LineComment);
        out.push_str(if commented { "\n;" } else { ";" });
    }
    gap(&text[done..], &mut out, true);
    if text.contains("\r\n") {
        out = out.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    // Not so when a literal has bare newlines among CRLF lines: it is data and keeps them.
    Ok(if same_file(text, &out) { out } else { text.to_owned() })
}

/// Whether two files hold the same statements with the same directives, and the same directives of
/// their own.
fn same_file(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (split(a), split(b)) else { return false };
    let names = |d: &[crate::Directive]| d.iter().map(|d| (d.name.clone(), d.args.clone())).collect::<Vec<_>>();
    names(&a.directives) == names(&b.directives)
        && a.statements.len() == b.statements.len()
        && a.statements.iter().zip(&b.statements).all(|(a, b)| names(&a.directives) == names(&b.directives) && same_tokens(&a.sql, &b.sql))
}

/// Whether two statements are the same but for whitespace and the case of bare words.
fn same_tokens(a: &str, b: &str) -> bool {
    let (x, y) = (lex(a), lex(b));
    let same = |(a, b): (&Token, &Token)| {
        a.kind == b.kind && if a.kind == Kind::Word { a.text.eq_ignore_ascii_case(b.text) } else { a.text.trim_end() == b.text.trim_end() }
    };
    // `scan` reads the text on its own terms: two lexers must agree that nothing changed.
    x.len() == y.len() && x.iter().zip(&y).all(same) && scan(a).0 == scan(b).0
}

fn copies_from_stdin(sql: &str) -> bool {
    let tokens = crate::tokens(sql);
    tokens.first().is_some_and(|t| t == "COPY") && tokens.windows(2).any(|w| w[0] == "FROM" && w[1] == "STDIN")
}

/// The comments between two statements (`text` starts at the `;` of the one before), or after the last.
fn gap(text: &str, out: &mut String, last: bool) {
    let mut newlines = 0;
    let mut i = 0;
    // The newlines before the `;` are still the statement's.
    let mut ended = out.is_empty();
    while i < text.len() {
        let rest = &text[i..];
        if !ended && rest.starts_with(';') {
            (ended, newlines) = (true, 0);
        }
        if let Some(len) = comment_len(rest) {
            match newlines.min(2) {
                0 if out.is_empty() || out.ends_with('\n') => {}
                0 => out.push(' '),
                n => blank(out, n),
            }
            out.push_str(rest[..len].trim_end());
            newlines = 0;
            i += len;
        } else {
            newlines += usize::from(rest.starts_with('\n'));
            i += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    blank(out, if last { 1 } else { newlines.clamp(1, 2) });
}

fn blank(out: &mut String, newlines: usize) {
    if !out.is_empty() {
        out.push_str(&"\n".repeat(newlines));
    }
}

/// The length of the comment `text` starts with.
fn comment_len(text: &str) -> Option<usize> {
    if text.starts_with("--") {
        return Some(text.find('\n').unwrap_or(text.len()));
    }
    if !text.starts_with("/*") {
        return None;
    }
    let b = text.as_bytes();
    let (mut i, mut depth) = (2, 1);
    while i < b.len() && depth > 0 {
        match &b[i..(i + 2).min(b.len())] {
            b"/*" => (i, depth) = (i + 2, depth + 1),
            b"*/" => (i, depth) = (i + 2, depth - 1),
            _ => i += 1,
        }
    }
    Some(i)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A bare word.
    Word,
    /// A quoted identifier.
    Quoted,
    /// A string literal of any form, with the literals that continue it on the next lines.
    Text,
    Number,
    Op,
    /// Any other character, `::` and `:=`.
    Punct,
    LineComment,
    BlockComment,
}

#[derive(Debug, Clone)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    /// Newlines between it and the token before.
    newlines: usize,
    /// Whether anything is between it and the token before.
    apart: bool,
    /// Print it in upper case.
    keyword: bool,
    /// Print a space before it.
    space: bool,
    /// A comment that ends its line.
    ends_line: bool,
}

impl Token<'_> {
    fn is(&self, word: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(word)
    }

    fn any(&self, words: &[&str]) -> bool {
        words.iter().any(|w| self.is(w))
    }

    fn punct(&self, p: &str) -> bool {
        self.kind == Kind::Punct && self.text == p
    }

    fn comment(&self) -> bool {
        matches!(self.kind, Kind::LineComment | Kind::BlockComment)
    }

    /// Whether an operator after it has it as its left operand.
    fn operand(&self) -> bool {
        match self.kind {
            Kind::Word => !self.keyword || self.any(&["END", "NULL"]),
            Kind::Quoted | Kind::Text | Kind::Number => true,
            Kind::Punct => matches!(self.text, ")" | "]"),
            _ => false,
        }
    }
}

fn lex(sql: &str) -> Vec<Token<'_>> {
    let mut out: Vec<Token<'_>> = Vec::new();
    let mut i = 0;
    let mut newlines = 0;
    let mut apart = false;
    while let Some(c) = sql[i..].bytes().next() {
        if c.is_ascii_whitespace() {
            newlines += usize::from(c == b'\n');
            apart = true;
            i += 1;
            continue;
        }
        let (kind, len) = token(&sql[i..]);
        out.push(Token { kind, text: &sql[i..i + len], newlines, apart, keyword: false, space: false, ends_line: false });
        (newlines, apart) = (0, false);
        i += len;
    }
    for i in 0..out.len() {
        out[i].ends_line = match out[i].kind {
            Kind::LineComment => true,
            Kind::BlockComment => out.get(i + 1).is_none_or(|t| t.newlines > 0),
            _ => false,
        };
    }
    out
}

/// The kind and length of the token `s` starts with.
fn token(s: &str) -> (Kind, usize) {
    let b = s.as_bytes();
    if let Some(len) = comment_len(s) {
        return (if b[0] == b'-' { Kind::LineComment } else { Kind::BlockComment }, len);
    }
    let run = |f: fn(u8) -> bool| b.iter().position(|&c| !f(c)).unwrap_or(b.len());
    match b[0] {
        b'\'' => (Kind::Text, continued(s, quoted_len(s, false))),
        b'"' => (Kind::Quoted, quoted_len(s, false)),
        b'$' => match dollar_len(s) {
            Some(len) => (Kind::Text, len),
            None => (Kind::Number, 1 + b[1..].iter().position(|c| !c.is_ascii_digit()).unwrap_or(b.len() - 1)),
        },
        c if c.is_ascii_digit() || (c == b'.' && b.get(1).is_some_and(u8::is_ascii_digit)) => (Kind::Number, number_len(b)),
        c if is_ident_start(c) => word(s, run(is_ident_char)),
        c if is_op(c) => (Kind::Op, op_len(s)),
        b':' if matches!(b.get(1), Some(b':' | b'=')) => (Kind::Punct, 2),
        _ => (Kind::Punct, s.chars().next().map_or(1, char::len_utf8)),
    }
}

/// A bare word of `len` bytes, or the literal or identifier whose prefix it is (`E''`, `U&""`).
fn word(s: &str, len: usize) -> (Kind, usize) {
    let (prefix, rest) = s.split_at(len);
    let one = |p: &str| prefix.eq_ignore_ascii_case(p);
    if rest.starts_with('\'') && (one("e") || one("b") || one("x") || one("n")) {
        return (Kind::Text, continued(s, len + quoted_len(rest, one("e"))));
    }
    if one("u") && rest.starts_with("&'") {
        return (Kind::Text, continued(s, len + 1 + quoted_len(&rest[1..], false)));
    }
    if one("u") && rest.starts_with("&\"") {
        return (Kind::Quoted, len + 1 + quoted_len(&rest[1..], false));
    }
    (Kind::Word, len)
}

/// The length of the quoted text `s` starts with; a doubled quote is part of it.
fn quoted_len(s: &str, backslash: bool) -> usize {
    let b = s.as_bytes();
    let mut i = 1;
    while i < b.len() {
        if backslash && b[i] == b'\\' {
            i += 1;
        } else if b[i] == b[0] {
            if b.get(i + 1) != Some(&b[0]) {
                return i + 1;
            }
            i += 1;
        }
        i += 1;
    }
    b.len()
}

/// `'a'` and `'b'` with a newline between them are one literal, and without it a syntax error: the
/// length with every literal that continues the one of `len` bytes.
fn continued(s: &str, mut len: usize) -> usize {
    let escapes = s.starts_with(['e', 'E']);
    loop {
        let mut i = len;
        let mut newline = false;
        while i < s.len() {
            if s[i..].starts_with("--") {
                i += s[i..].find('\n').unwrap_or(s.len() - i);
            } else if s.as_bytes()[i].is_ascii_whitespace() {
                newline |= s.as_bytes()[i] == b'\n';
                i += 1;
            } else {
                break;
            }
        }
        if !newline || !s[i..].starts_with('\'') {
            return len;
        }
        len = i + quoted_len(&s[i..], escapes);
    }
}

fn dollar_len(s: &str) -> Option<usize> {
    let end = 1 + s[1..].bytes().position(|c| c == b'$' || !is_ident_char(c))?;
    if s.as_bytes()[end] != b'$' || s.as_bytes()[1].is_ascii_digit() {
        return None;
    }
    let tag = &s[..=end];
    Some(s[end + 1..].find(tag).map_or(s.len(), |n| end + 1 + n + tag.len()))
}

/// Digits, letters and dots, and the sign of an exponent.
fn number_len(b: &[u8]) -> usize {
    let mut i = 0;
    while i < b.len() {
        let exponent = i > 0 && matches!(b[i], b'+' | b'-') && matches!(b[i - 1], b'e' | b'E') && !b[..i].contains(&b'x');
        if !(is_ident_char(b[i]) || exponent || (b[i] == b'.' && b.get(i + 1) != Some(&b'.'))) {
            break;
        }
        i += 1;
    }
    i
}

fn is_op(c: u8) -> bool {
    b"~!@#^&|`?+-*/%<>=".contains(&c)
}

/// The length of an operator by the server's rules: it ends at a comment, and a trailing `+` or `-`
/// is only part of one that also has a character no standard operator has (`a=-1` is `a = -1`).
fn op_len(s: &str) -> usize {
    let mut len = s.bytes().position(|c| !is_op(c)).unwrap_or(s.len());
    for mark in ["--", "/*"] {
        if let Some(n) = s[..len].find(mark).filter(|&n| n > 0) {
            len = n;
        }
    }
    if !s[..len].bytes().any(|c| b"~!@#%^&|`?".contains(&c)) {
        while len > 1 && s[..len].ends_with(['+', '-']) {
            len -= 1;
        }
    }
    len
}

/// Reserved words: never a plain name, so in upper case wherever they are bare.
const RESERVED: &[&str] = &[
    "ALL",
    "AND",
    "ANY",
    "ARRAY",
    "AS",
    "ASC",
    "ASYMMETRIC",
    "BETWEEN",
    "BOTH",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "CONCURRENTLY",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "DEFAULT",
    "DEFERRABLE",
    "DESC",
    "DISTINCT",
    "DO",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "FETCH",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GRANT",
    "GROUP",
    "HAVING",
    "ILIKE",
    "IN",
    "INITIALLY",
    "INNER",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "LATERAL",
    "LEADING",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NATURAL",
    "NOT",
    "NOTNULL",
    "NULL",
    "OFFSET",
    "ON",
    "ONLY",
    "OR",
    "ORDER",
    "OUTER",
    "PLACING",
    "PRIMARY",
    "REFERENCES",
    "RETURNING",
    "RIGHT",
    "SELECT",
    "SETOF",
    "SIMILAR",
    "SOME",
    "SYMMETRIC",
    "TABLE",
    "TABLESAMPLE",
    "THEN",
    "TO",
    "TRAILING",
    "UNION",
    "UNIQUE",
    "USING",
    "VALUES",
    "VARIADIC",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
];

/// Words that may also be names, in upper case where they follow each other like this.
const PHRASES: &[&str] = &[
    "ADD ATTRIBUTE",
    "ADD CHECK",
    "ADD COLUMN",
    "ADD CONSTRAINT",
    "ADD FOREIGN",
    "ADD GENERATED",
    "ADD PRIMARY",
    "ADD UNIQUE",
    "ADD VALUE",
    "AFTER DELETE",
    "AFTER INSERT",
    "AFTER TRUNCATE",
    "AFTER UPDATE",
    "ALTER ATTRIBUTE",
    "ALTER COLUMN",
    "ALTER CONSTRAINT",
    "ALWAYS AS",
    "ALWAYS AS IDENTITY",
    "AS ENUM",
    "AS MATERIALIZED",
    "AS NOT MATERIALIZED",
    "AS PERMISSIVE",
    "AS RANGE",
    "AS RESTRICTIVE",
    "ATTACH PARTITION",
    "BEFORE DELETE",
    "BEFORE INSERT",
    "BEFORE TRUNCATE",
    "BEFORE UPDATE",
    "BEGIN ATOMIC",
    "BY DEFAULT",
    "BY DEFAULT AS IDENTITY",
    "DEFAULT VALUES",
    "DELETE FROM",
    "DETACH PARTITION",
    "DISABLE ROW LEVEL SECURITY",
    "DO NOTHING",
    "DO UPDATE SET",
    "DROP ATTRIBUTE",
    "DROP COLUMN",
    "DROP CONSTRAINT",
    "DROP DEFAULT",
    "DROP EXPRESSION",
    "DROP IDENTITY",
    "DROP NOT NULL",
    "ENABLE ROW LEVEL SECURITY",
    "EXCLUDE USING",
    "EXECUTE FUNCTION",
    "EXECUTE PROCEDURE",
    "FOR EACH ROW",
    "FOR EACH STATEMENT",
    "FOR UPDATE",
    "FORCE ROW LEVEL SECURITY",
    "GENERATED ALWAYS",
    "GENERATED BY",
    "GROUP BY",
    "IF EXISTS",
    "IF NOT EXISTS",
    "INCREMENT BY",
    "INITIALLY DEFERRED",
    "INITIALLY IMMEDIATE",
    "INSERT INTO",
    "INSTEAD OF",
    "NO ACTION",
    "NO CYCLE",
    "NO INHERIT",
    "NO MAXVALUE",
    "NO MINVALUE",
    "NOT DEFERRABLE",
    "NOT VALID",
    "NULLS DISTINCT",
    "NULLS FIRST",
    "NULLS LAST",
    "NULLS NOT DISTINCT",
    "ON CONFLICT",
    "ON DELETE",
    "ON DELETE CASCADE",
    "ON DELETE RESTRICT",
    "ON DELETE SET",
    "ON UPDATE",
    "ON UPDATE CASCADE",
    "ON UPDATE RESTRICT",
    "ON UPDATE SET",
    "OR DELETE",
    "OR INSERT",
    "OR REPLACE",
    "OR TRUNCATE",
    "OR UPDATE",
    "ORDER BY",
    "OWNED BY",
    "OWNED BY NONE",
    "OWNER TO",
    "PARTITION BY",
    "PARTITION BY HASH",
    "PARTITION BY LIST",
    "PARTITION BY RANGE",
    "PARTITION OF",
    "PARALLEL RESTRICTED",
    "PARALLEL SAFE",
    "PARALLEL UNSAFE",
    "PRIMARY KEY",
    "FOREIGN KEY",
    "RENAME COLUMN",
    "RENAME CONSTRAINT",
    "RENAME TO",
    "RENAME VALUE",
    "RESTART WITH",
    "SECURITY DEFINER",
    "SECURITY INVOKER",
    "SET DATA TYPE",
    "SET DEFAULT",
    "SET NOT NULL",
    "SET NULL",
    "SET SCHEMA",
    "SET STATISTICS",
    "SET STORAGE",
    "START WITH",
    "UPDATE OF",
    "WITH CASCADED CHECK OPTION",
    "WITH CHECK",
    "WITH CHECK OPTION",
    "WITH DATA",
    "WITH LOCAL CHECK OPTION",
    "WITH NO DATA",
    "WITH RECURSIVE",
    "WITH SCHEMA",
    "WITHIN GROUP",
];

/// Between `CREATE`, `ALTER`, `DROP` or `COMMENT` and the kind of object.
const MODIFIERS: &[&str] = &[
    "EVENT",
    "FOREIGN",
    "GLOBAL",
    "LOCAL",
    "MATERIALIZED",
    "ON",
    "OR",
    "PROCEDURAL",
    "RECURSIVE",
    "REPLACE",
    "TEMP",
    "TEMPORARY",
    "TRUSTED",
    "UNIQUE",
    "UNLOGGED",
];

const OBJECTS: &[&str] = &[
    "AGGREGATE",
    "CAST",
    "COLLATION",
    "COLUMN",
    "CONSTRAINT",
    "DATABASE",
    "DOMAIN",
    "EXTENSION",
    "FUNCTION",
    "INDEX",
    "LANGUAGE",
    "OPERATOR",
    "POLICY",
    "PROCEDURE",
    "PUBLICATION",
    "ROLE",
    "ROUTINE",
    "RULE",
    "SCHEMA",
    "SEQUENCE",
    "SERVER",
    "STATISTICS",
    "TABLE",
    "TRIGGER",
    "TYPE",
    "VIEW",
];

/// Words that may also be names, in upper case after a `)`.
const AFTER_GROUP: &[&str] = &["FILTER", "INCLUDE", "OVER", "STORED"];

const SEQUENCE_OPTIONS: &[&str] = &["CACHE", "CYCLE", "INCREMENT", "MAXVALUE", "MINVALUE", "RESTART", "START"];

const PRIVILEGES: &[&str] =
    &["CONNECT", "DELETE", "EXECUTE", "INSERT", "MAINTAIN", "PRIVILEGES", "TEMPORARY", "TRIGGER", "TRUNCATE", "UPDATE", "USAGE"];

/// The options of a function; one starts a line when they do not fit on one.
const ROUTINE_OPTIONS: &[&str] = &[
    "AS",
    "CALLED",
    "COST",
    "IMMUTABLE",
    "LANGUAGE",
    "LEAKPROOF",
    "NOT",
    "PARALLEL",
    "RETURN",
    "RETURNS",
    "ROWS",
    "SECURITY",
    "SET",
    "STABLE",
    "STRICT",
    "SUPPORT",
    "TRANSFORM",
    "VOLATILE",
    "WINDOW",
];

/// The statement in the canonical layout; `None` when it has to stay as written.
fn format_statement(sql: &str) -> Option<String> {
    let mut text = sql.to_owned();
    for _ in 0..ROUNDS {
        let next = layout(&text)?;
        if !same_tokens(sql, &next) {
            return None;
        }
        if next == text {
            return Some(next);
        }
        text = next;
    }
    None
}

/// One round of [`format_statement`].
fn layout(sql: &str) -> Option<String> {
    let mut tokens = lex(sql);
    // A backslash outside quotes is a `psql` command, which ends at its line.
    if tokens.iter().any(|t| t.punct("\\")) {
        return None;
    }
    let words = significant(&tokens);
    let head = Head::new(&tokens, &words);
    for i in keywords(&tokens, &words, &head) {
        tokens[i].keyword = true;
    }
    for (i, space) in spaces(&tokens, &words, &head) {
        tokens[i].space = space;
    }
    let items = tree(&tokens)?;
    let mut w = Writer { tokens: &tokens, out: String::with_capacity(sql.len()), col: 0, pending: None, blank: false };
    w.statement(&items, &head);
    Some(w.out)
}

/// The indexes of the tokens that are not comments.
fn significant(tokens: &[Token<'_>]) -> Vec<usize> {
    (0..tokens.len()).filter(|&i| !tokens[i].comment()).collect()
}

/// What kind of statement it is.
#[derive(Debug, Default)]
struct Head {
    verb: String,
    /// The kind of object it creates, alters, drops or comments on.
    object: String,
    /// How many of the significant tokens that is.
    len: usize,
}

impl Head {
    fn new(tokens: &[Token<'_>], words: &[usize]) -> Head {
        let word = |n: usize| words.get(n).map(|&i| &tokens[i]).filter(|t| t.kind == Kind::Word);
        let Some(verb) = word(0).map(|t| t.text.to_ascii_uppercase()) else { return Head::default() };
        let mut len = 1;
        let mut object = String::new();
        if matches!(verb.as_str(), "CREATE" | "ALTER" | "DROP" | "COMMENT") {
            while let Some(t) = word(len) {
                let constraint_trigger = verb == "CREATE" && t.is("CONSTRAINT");
                if !t.any(MODIFIERS) && !t.any(OBJECTS) {
                    break;
                }
                len += 1;
                if t.any(OBJECTS) && !constraint_trigger {
                    object = t.text.to_ascii_uppercase();
                    break;
                }
            }
        }
        Head { verb, object, len }
    }

    /// Whether a word between `prev` and `next` that may also be a name is a keyword in this kind of
    /// statement.
    fn keyword(&self, t: &Token<'_>, prev: Option<&Token<'_>>, next: Option<&Token<'_>>) -> bool {
        // The end of a `DROP`, and of one action of an `ALTER TABLE`.
        let last = t.any(&["CASCADE", "RESTRICT"]) && next.is_none_or(|t| t.punct(","));
        let own = match self.verb.as_str() {
            "ALTER" | "DROP" | "TRUNCATE" if last => true,
            "CREATE" | "ALTER" if self.object == "SEQUENCE" => {
                t.any(SEQUENCE_OPTIONS) && !prev.is_some_and(|p| p.any(&["SEQUENCE", "EXISTS", "TO"]))
            }
            "GRANT" | "REVOKE" => t.any(PRIVILEGES) && !prev.is_some_and(|p| p.any(&["ON", "TO", "FROM"])),
            "UPDATE" => t.is("SET"),
            _ => false,
        };
        own || (t.any(AFTER_GROUP) && prev.is_some_and(|p| p.punct(")")))
    }

    fn creates(&self, objects: &[&str]) -> bool {
        self.verb == "CREATE" && objects.contains(&self.object.as_str())
    }
}

/// The words to print in upper case.
fn keywords(tokens: &[Token<'_>], words: &[usize], head: &Head) -> Vec<usize> {
    let at = |n: usize| words.get(n).map(|&i| &tokens[i]);
    // Next to a dot it is part of a name, and `left(...)` is a function.
    let name = |n: usize| {
        at(n + 1).is_some_and(|t| t.punct(".") || (t.punct("(") && at(n).is_some_and(|w| w.any(&["LEFT", "RIGHT"]))))
            || (n > 0 && at(n - 1).is_some_and(|t| t.punct(".")))
    };
    let mut out: Vec<usize> = (0..head.len).collect();
    let mut depth = 0;
    let mut options = false;
    for n in 0..words.len() {
        let Some(t) = at(n) else { break };
        if t.punct("(") {
            depth += 1;
        } else if t.punct(")") {
            depth -= 1;
            options |= depth == 0 && head.creates(&["FUNCTION", "PROCEDURE"]);
        }
        if t.kind != Kind::Word || name(n) {
            continue;
        }
        let option = options && depth == 0 && t.any(ROUTINE_OPTIONS) && !at(n - 1).is_some_and(|p| p.is("LANGUAGE"));
        if option || t.any(RESERVED) || (n >= head.len && head.keyword(t, at(n - 1), at(n + 1))) {
            out.push(n);
        }
        let initial = t.text.as_bytes()[0].to_ascii_uppercase();
        for phrase in PHRASES.iter().filter(|p| p.as_bytes()[0] == initial) {
            let len = phrase.split(' ').count();
            if phrase.split(' ').enumerate().all(|(k, w)| at(n + k).is_some_and(|t| t.is(w))) && !name(n + len - 1) {
                out.extend(n..n + len);
            }
        }
    }
    out.into_iter().map(|n| words[n]).collect()
}

/// Whether each token has a space before it when it does not start a line.
fn spaces(tokens: &[Token<'_>], words: &[usize], head: &Head) -> Vec<(usize, bool)> {
    let at = |n: usize| words.get(n).map(|&i| &tokens[i]);
    // An operator between two operands.
    let binary = |n: usize| {
        n > 0
            && at(n).is_some_and(|t| (t.kind == Kind::Op && t.text != "%") || t.punct(":=") || type_of(at(n), at(n + 1)) == Some(false))
            && at(n - 1).is_some_and(Token::operand)
            && at(n + 1).is_some_and(|t| t.kind != Kind::Punct || t.punct("("))
    };
    let defines = definition(tokens, words, head);
    let mut out: Vec<(usize, bool)> = tokens.iter().enumerate().filter(|(_, t)| t.comment()).map(|(i, _)| (i, true)).collect();
    for n in 1..words.len() {
        let (a, b) = (&tokens[words[n - 1]], &tokens[words[n]]);
        let written = b.apart || words[n] - words[n - 1] > 1;
        let space = if type_of(at(n), at(n + 1)) == Some(true) || type_of(at(n - 1), at(n)) == Some(true) {
            false
        } else if binary(n) || binary(n - 1) || defines == Some(n) {
            true
        } else {
            between(a, b, written)
        };
        out.push((words[n], space));
    }
    out
}

/// For `%`, whether it is the one of `table.column%TYPE`.
fn type_of(op: Option<&Token<'_>>, next: Option<&Token<'_>>) -> Option<bool> {
    op.filter(|t| t.kind == Kind::Op && t.text == "%").map(|_| next.is_some_and(|t| t.any(&["TYPE", "ROWTYPE"])))
}

/// Whether there is a space between two tokens, neither one a binary operator; `written` says whether
/// there is one now, which is kept where both are common or it may matter.
fn between(a: &Token<'_>, b: &Token<'_>, written: bool) -> bool {
    let number = a.kind == Kind::Number || b.kind == Kind::Number;
    let opens = |t: &Token<'_>| t.punct("(") || t.punct("[");
    if opens(a) || b.punct(")") || b.punct("]") || b.punct(",") || b.punct(";") || a.punct("::") || b.punct("::") {
        return false;
    }
    if a.punct(".") || b.punct(".") {
        return number && written;
    }
    if a.punct(",") || a.punct(";") {
        return true;
    }
    if b.punct("[") {
        return written && a.kind != Kind::Word && !a.punct(")") && !a.punct("]");
    }
    if b.punct("(") {
        let call = a.any(&["ALL", "ANY", "ARRAY", "CAST", "EXISTS", "SOME"]);
        return if a.is("CAST") { false } else { written || (a.keyword && !call) };
    }
    let wordy = |t: &Token<'_>| matches!(t.kind, Kind::Word | Kind::Quoted);
    written || ((a.punct(")") || a.punct("]") || a.kind == Kind::Text || wordy(a)) && wordy(b))
}

/// The `(` that opens the columns of a `CREATE TABLE` or the attributes of a composite type, as an index
/// into `words`.
fn definition(tokens: &[Token<'_>], words: &[usize], head: &Head) -> Option<usize> {
    let open = words.iter().position(|&i| tokens[i].punct("("))?;
    let before = &words[head.len.min(open)..open];
    if head.creates(&["TYPE"]) {
        return before.last().filter(|&&i| tokens[i].is("AS")).map(|_| open);
    }
    let other = |&i: &usize| tokens[i].any(&["AS", "BY", "VALUES", "WITH"]);
    if !head.creates(&["TABLE"]) || before.iter().any(other) {
        return None;
    }
    // `CREATE TABLE t (a, b) AS SELECT ...` names columns, it does not define them.
    let mut depth = 0;
    let close = words[open..].iter().position(|&i| {
        depth += i32::from(tokens[i].punct("(")) - i32::from(tokens[i].punct(")"));
        depth == 0
    })?;
    let after = &words[open + close + 1..];
    let mut depth = 0;
    let query = after.iter().any(|&i| {
        depth += i32::from(tokens[i].punct("(")) - i32::from(tokens[i].punct(")"));
        depth == 0 && tokens[i].is("AS")
    });
    (!query).then_some(open)
}

/// A token, or what is between two brackets, by index.
#[derive(Debug, Clone)]
enum Item {
    Token(usize),
    Group { open: usize, items: Vec<Item>, close: usize },
}

impl Item {
    fn first(&self) -> usize {
        match self {
            Item::Token(i) | Item::Group { open: i, .. } => *i,
        }
    }
}

/// `None` when the brackets do not pair up.
fn tree(tokens: &[Token<'_>]) -> Option<Vec<Item>> {
    let mut stack: Vec<(usize, Vec<Item>)> = Vec::new();
    let mut items = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        if t.punct("(") || t.punct("[") {
            stack.push((i, std::mem::take(&mut items)));
        } else if t.punct(")") || t.punct("]") {
            let (open, outer) = stack.pop()?;
            if tokens[open].punct("(") != t.punct(")") {
                return None;
            }
            let group = Item::Group { open, items: std::mem::replace(&mut items, outer), close: i };
            items.push(group);
        } else {
            items.push(Item::Token(i));
        }
    }
    stack.is_empty().then_some(items)
}

struct Writer<'a> {
    tokens: &'a [Token<'a>],
    out: String,
    col: usize,
    /// The next token starts a line with this indent. A comment on the line of the token before it
    /// stays there.
    pending: Option<usize>,
    /// Keep a blank line written before the next token that starts a line.
    blank: bool,
}

impl Writer<'_> {
    fn newline(&mut self, i: usize, indent: usize) {
        self.out.push('\n');
        if std::mem::take(&mut self.blank) && self.tokens[i].newlines > 1 {
            self.out.push('\n');
        }
        self.out.push_str(&" ".repeat(indent));
        self.col = indent;
        self.pending = None;
    }

    /// Write a token; `indent` is that of the next line, should it have to be a new one.
    fn put(&mut self, i: usize, indent: usize) {
        let tokens = self.tokens;
        let t = &tokens[i];
        let same_line = t.ends_line && t.newlines == 0;
        let own_line = t.ends_line && t.newlines > 0;
        let after = self.pending.unwrap_or(indent);
        if !same_line && (own_line || self.pending.is_some()) && !self.out.is_empty() {
            self.newline(i, after);
        } else if t.space && !self.out.is_empty() {
            self.out.push(' ');
            self.col += 1;
        }
        let text = if t.kind == Kind::LineComment { t.text.trim_end() } else { t.text };
        if t.keyword {
            self.out.push_str(&text.to_ascii_uppercase());
        } else {
            self.out.push_str(text);
        }
        self.col = match text.rfind('\n') {
            Some(n) => text[n + 1..].chars().count(),
            None => self.col + text.chars().count(),
        };
        if t.ends_line {
            self.pending = Some(after);
        }
    }

    fn line(&mut self, indent: usize) {
        self.pending = Some(indent);
    }

    /// The width of `items` on one line; `None` when they cannot be on one.
    fn width(&self, items: &[Item]) -> Option<usize> {
        let mut sum = 0;
        for item in items {
            sum += match item {
                Item::Token(i) => self.token_width(*i)?,
                Item::Group { open, items, close } => self.token_width(*open)? + self.width(items)? + self.token_width(*close)?,
            };
        }
        Some(sum)
    }

    fn token_width(&self, i: usize) -> Option<usize> {
        let t = &self.tokens[i];
        (!t.ends_line && !t.text.contains('\n')).then(|| t.text.chars().count() + usize::from(t.space))
    }

    fn fits(&self, items: &[Item], indent: usize) -> bool {
        // Comments around them are not part of the line that has to fit.
        let code = |item: &Item| !self.tokens[item.first()].comment();
        let Some(from) = items.iter().position(code) else { return true };
        let to = items.iter().rposition(code).unwrap_or(from);
        let col = self.pending.unwrap_or(if self.out.is_empty() { indent } else { self.col });
        self.width(&items[from..=to]).is_some_and(|w| col + w < WIDTH)
    }

    /// The token `items[n]` is, if it is one.
    fn at(&self, items: &[Item], n: usize) -> Option<&Token<'_>> {
        match items.get(n)? {
            Item::Token(i) => Some(&self.tokens[*i]),
            Item::Group { .. } => None,
        }
    }

    /// The nearest token before `items[n]` that is not a comment.
    fn before(&self, items: &[Item], n: usize) -> Option<&Token<'_>> {
        (0..n).rev().filter_map(|k| self.at(items, k).or(Some(&self.tokens[items[k].first()]))).find(|t| !t.comment())
    }

    fn is(&self, items: &[Item], n: usize, words: &[&str]) -> bool {
        self.at(items, n).is_some_and(|t| t.any(words))
    }

    /// Write `items` as they come, breaking only the groups that do not fit.
    fn walk(&mut self, items: &[Item], indent: usize) {
        let code = items.iter().rposition(|item| !self.tokens[item.first()].comment());
        for (n, item) in items.iter().enumerate() {
            match item {
                // Comments after the last token are not a continuation of the line.
                Item::Token(i) => self.put(*i, if code.is_none_or(|last| n > last) { indent } else { indent + INDENT }),
                Item::Group { open, items, close } => self.group(*open, items, *close, indent, false),
            }
        }
    }

    fn group(&mut self, open: usize, items: &[Item], close: usize, indent: usize, always: bool) {
        self.put(open, indent);
        // Room for the closing bracket.
        if items.is_empty() || (!always && self.fits(items, indent) && self.width(items).is_some()) {
            self.walk(items, indent);
            return self.put(close, indent);
        }
        self.line(indent + INDENT);
        if self.starts_query(items) {
            self.query(items, indent + INDENT);
        } else {
            self.list(items, indent + INDENT);
        }
        self.line(indent);
        self.blank = false;
        self.put(close, indent);
    }

    /// The items between commas, a line each.
    fn list(&mut self, items: &[Item], indent: usize) {
        let mut from = 0;
        for to in 0..=items.len() {
            let comma = self.at(items, to).is_some_and(|t| t.punct(","));
            if !comma && to < items.len() {
                continue;
            }
            self.expression(&items[from..to], indent, indent);
            if comma {
                self.put(items[to].first(), indent);
                self.line(indent);
                self.blank = true;
            }
            from = to + 1;
        }
    }

    fn has_comma(&self, items: &[Item]) -> bool {
        (0..items.len()).any(|n| self.at(items, n).is_some_and(|t| t.punct(",")))
    }

    /// Write an expression, a line for each `AND` and `OR` (at `next`) when it does not fit, else for
    /// each branch of a `CASE`.
    fn expression(&mut self, items: &[Item], indent: usize, next: usize) {
        if self.fits(items, indent) {
            return self.walk(items, indent);
        }
        let (mut case, mut between) = (0, false);
        let mut cuts = Vec::new();
        let mut branches = Vec::new();
        for n in 0..items.len() {
            if self.is(items, n, &["CASE"]) {
                case += 1;
            } else if case > 0 && self.is(items, n, &["END"]) {
                case -= 1;
                if case == 0 {
                    branches.push((n, next));
                }
            } else if case == 1 && self.is(items, n, &["WHEN", "ELSE"]) {
                branches.push((n, next + INDENT));
            } else if case == 0 && self.is(items, n, &["BETWEEN"]) {
                between = true;
            } else if case == 0 && self.is(items, n, &["AND"]) && between {
                between = false;
            } else if case == 0 && n > 0 && self.is(items, n, &["AND", "OR"]) {
                cuts.push((n, next));
            }
        }
        if cuts.is_empty() {
            return self.pieces(items, &branches, indent, |w, piece, indent| w.walk(piece, indent));
        }
        self.pieces(items, &cuts, indent, |w, piece, indent| w.expression(piece, indent, indent + INDENT));
    }

    /// Write `items` with a new line before each of `cuts` (an index and the line's indent).
    fn pieces(&mut self, items: &[Item], cuts: &[(usize, usize)], indent: usize, mut write: impl FnMut(&mut Self, &[Item], usize)) {
        let mut from = 0;
        let mut at = indent;
        for &(cut, next) in cuts {
            write(self, &items[from..cut], at);
            self.line(next);
            (from, at) = (cut, next);
        }
        write(self, &items[from..], at);
    }

    fn statement(&mut self, items: &[Item], head: &Head) {
        let words = significant(self.tokens);
        if let Some(open) = definition(self.tokens, &words, head).map(|n| words[n]) {
            let n = items.iter().position(|item| item.first() == open).unwrap_or(0);
            self.walk(&items[..n], 0);
            if let Item::Group { open, items, close } = &items[n] {
                self.group(*open, items, *close, 0, true);
            }
            return self.walk(&items[n + 1..], 0);
        }
        let atomic = (1..items.len()).find(|&n| self.is(items, n, &["ATOMIC"]) && self.before(items, n).is_some_and(|t| t.is("BEGIN")));
        if atomic.is_none() && self.fits(items, 0) {
            return self.walk(items, 0);
        }
        if head.creates(&["FUNCTION", "PROCEDURE"]) {
            return self.routine(items, atomic);
        }
        if let Some(cuts) = self.clauses_of(items, head) {
            return self.pieces(items, &cuts, 0, |w, piece, indent| w.expression(piece, indent, indent + INDENT));
        }
        if self.starts_query(items) {
            return self.query(items, 0);
        }
        if head.creates(&["VIEW", "TABLE"])
            && let Some(n) = (1..items.len()).find(|&n| self.starts_query(&items[n..]) && self.before(items, n).is_some_and(|t| t.is("AS")))
        {
            self.walk(&items[..n], 0);
            self.line(0);
            return self.query(&items[n..], 0);
        }
        if head.verb == "ALTER"
            && let Some(n) =
                (head.len..items.len()).find(|&n| n > head.len && self.is(items, n, &["ADD", "ALTER", "DROP", "RENAME", "SET"]))
        {
            self.walk(&items[..n], 0);
            self.line(INDENT);
            return self.list(&items[n..], INDENT);
        }
        self.walk(items, 0);
    }

    /// Where the clauses of a trigger, an index or a policy start.
    fn clauses_of(&self, items: &[Item], head: &Head) -> Option<Vec<(usize, usize)>> {
        let words: &[&str] = match head.object.as_str() {
            _ if head.verb != "CREATE" => return None,
            "TRIGGER" => &["AFTER", "BEFORE", "EXECUTE", "FOR", "INSTEAD", "ON", "REFERENCING", "WHEN"],
            "INDEX" => &["INCLUDE", "ON", "WHERE", "WITH"],
            "POLICY" => &["AS", "FOR", "ON", "TO", "USING", "WITH"],
            _ => return None,
        };
        Some((head.len + 1..items.len()).filter(|&n| self.is(items, n, words)).map(|n| (n, INDENT)).collect())
    }

    /// A function or procedure: a line for each option, and for each statement of its `BEGIN ATOMIC`
    /// body, which starts at `atomic`.
    fn routine(&mut self, items: &[Item], atomic: Option<usize>) {
        let args = items.iter().position(|item| matches!(item, Item::Group { .. })).unwrap_or(0);
        let begin = atomic.and_then(|n| (0..n).rev().find(|&k| self.is(items, k, &["BEGIN"])));
        let end = begin.unwrap_or(items.len());
        let starts = |w: &Self, n: usize| {
            w.is(items, n, ROUTINE_OPTIONS)
                && !w.before(items, n).is_some_and(|p| {
                    p.any(&["LANGUAGE", "NOT", "RETURNS", "SECURITY", "SET", "TO"]) || p.punct(",") || p.kind == Kind::Op || p.punct(".")
                })
        };
        let cuts: Vec<(usize, usize)> = (args + 1..end).filter(|&n| starts(self, n)).map(|n| (n, 0)).collect();
        self.pieces(&items[..end], &cuts, 0, |w, piece, indent| w.expression(piece, indent, indent + INDENT));
        let (Some(begin), Some(atomic)) = (begin, atomic) else { return };
        self.line(0);
        self.walk(&items[begin..=atomic], 0);
        let mut from = atomic + 1;
        let last = (from..items.len()).rev().find(|&n| self.is(items, n, &["END"])).unwrap_or(items.len());
        let ends: Vec<usize> = (from..last).filter(|&n| self.at(items, n).is_some_and(|t| t.punct(";"))).collect();
        for n in ends {
            self.line(INDENT);
            self.query(&items[from..n], INDENT);
            self.put(items[n].first(), INDENT);
            from = n + 1;
        }
        self.line(INDENT);
        self.walk(&items[from..last], INDENT);
        self.line(0);
        self.walk(&items[last..], 0);
    }

    fn starts_query(&self, items: &[Item]) -> bool {
        let Some(n) = items.iter().position(|item| !self.tokens[item.first()].comment()) else { return false };
        match &items[n] {
            Item::Group { items, .. } => self.starts_query(items),
            // `WITH (option)` and `WITH CHECK OPTION` are no queries.
            Item::Token(_) if self.is(items, n, &["WITH"]) => {
                !matches!(items.get(n + 1), Some(Item::Group { .. }) | None) && !self.is(items, n + 1, &["CHECK", "NO", "DATA"])
            }
            Item::Token(_) => self.is(items, n, &["SELECT", "VALUES", "INSERT", "UPDATE", "DELETE", "MERGE"]),
        }
    }

    /// A query, or a statement that changes data: a line for each clause when it does not fit.
    fn query(&mut self, items: &[Item], indent: usize) {
        if self.fits(items, indent) {
            return self.walk(items, indent);
        }
        let cuts: Vec<(usize, usize)> = (1..items.len()).filter(|&n| self.starts_clause(items, n)).map(|n| (n, indent)).collect();
        self.pieces(items, &cuts, indent, Self::clause);
    }

    fn starts_clause(&self, items: &[Item], n: usize) -> bool {
        const JOINS: &[&str] = &["NATURAL", "LEFT", "RIGHT", "FULL", "INNER", "CROSS"];
        const ALWAYS: &[&str] = &["WHERE", "HAVING", "WINDOW", "LIMIT", "OFFSET", "FETCH", "UNION", "INTERSECT", "EXCEPT", "RETURNING"];
        let Some(t) = self.at(items, n).filter(|t| t.keyword || t.any(&["SET", "INSERT", "UPDATE", "DELETE"])) else { return false };
        let prev = |words: &[&str]| self.before(items, n).is_some_and(|p| p.any(words));
        if prev(&["AS"]) || self.before(items, n).is_some_and(|p| p.punct(".")) {
            return false;
        }
        let next = |words: &[&str]| self.is(items, n + 1, words);
        t.any(ALWAYS)
            || t.is("SELECT")
            || (t.is("VALUES") && matches!(items.get(n + 1), Some(Item::Group { .. })))
            || (t.is("FROM") && !prev(&["DISTINCT", "DELETE"]))
            || (t.any(&["GROUP", "ORDER"]) && next(&["BY"]))
            || (t.is("FOR") && next(&["UPDATE", "SHARE", "NO", "KEY"]))
            || (t.is("ON") && next(&["CONFLICT"]))
            || (t.is("WITH") && next(&["CHECK", "CASCADED", "LOCAL", "DATA", "NO"]))
            || (t.is("SET") && !prev(&["UPDATE", "DELETE"]))
            || (t.any(&["INSERT", "UPDATE", "DELETE"]) && matches!(items[n - 1], Item::Group { .. }))
            || (t.any(JOINS) && !prev(JOINS))
            || (t.is("JOIN") && !prev(JOINS) && !prev(&["OUTER"]))
    }

    /// One clause of a query.
    fn clause(&mut self, items: &[Item], indent: usize) {
        if self.fits(items, indent) {
            return self.walk(items, indent);
        }
        if self.is(items, 0, &["WITH"]) {
            return self.list(items, indent);
        }
        if let [item @ Item::Group { .. }] = items {
            return self.walk(std::slice::from_ref(item), indent);
        }
        if !self.has_comma(items) {
            return self.expression(items, indent, indent + INDENT);
        }
        let mut head = 1;
        while self.is(items, head, &["BY", "DISTINCT", "ALL"]) || (self.is(items, head - 1, &["ON"]) && head < items.len()) {
            head += 1;
        }
        if self.is(items, head, &["ON"]) && self.is(items, head - 1, &["DISTINCT"]) {
            head += 2;
        }
        let head = head.min(items.len());
        self.walk(&items[..head], indent);
        self.line(indent + INDENT);
        self.list(&items[head..], indent + INDENT);
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn fmt(text: &str) -> String {
        let once = format_sql(text).expect("formats");
        assert_eq!(format_sql(&once).expect("formats again"), once, "not stable, from:\n{text}");
        once
    }

    /// The corpus: real statements of every kind pgmig handles.
    fn corpus() -> Vec<(PathBuf, String)> {
        let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus")];
        let mut out = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("read corpus") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "sql") {
                    let text = std::fs::read_to_string(&path).expect("read");
                    out.push((path, text));
                }
            }
        }
        assert!(out.len() > 300, "{}", out.len());
        out
    }

    #[test]
    fn tables_have_a_line_for_each_column() {
        assert_eq!(
            fmt(
                "create table if not exists app.users(id bigint primary key,name text not null default 'x' , \"Type\" type,check(id>0)) partition by range(id)"
            ),
            "CREATE TABLE IF NOT EXISTS app.users (\n    id bigint PRIMARY KEY,\n    name text NOT NULL DEFAULT 'x',\n    \"Type\" type,\n    \
             CHECK (id > 0)\n) PARTITION BY RANGE (id);\n"
        );
        assert_eq!(fmt("create table t ( );"), "CREATE TABLE t ();\n");
        assert_eq!(fmt("create type p as (x int,y int);"), "CREATE TYPE p AS (\n    x int,\n    y int\n);\n");
        assert_eq!(fmt("create type e as enum('a','b');"), "CREATE TYPE e AS ENUM ('a', 'b');\n");
        assert_eq!(
            fmt("create table c partition of t for values from (1) to (2);"),
            "CREATE TABLE c PARTITION OF t FOR VALUES FROM (1) TO (2);\n"
        );
        assert_eq!(fmt("create table c (a, b) as select 1, 2;"), "CREATE TABLE c (a, b) AS SELECT 1, 2;\n");
    }

    #[test]
    fn short_statements_are_one_line_and_long_ones_have_a_line_for_each_clause() {
        assert_eq!(fmt("create view v\nas\n  select a\n  from t;"), "CREATE VIEW v AS SELECT a FROM t;\n");
        assert_eq!(
            fmt(
                "create view app.active_users as select u.id, u.name, count(*) as orders from app.users u left join app.orders o on o.user_id=u.id where u.active and u.id between 1 and 1000 group by u.id,u.name order by u.id"
            ),
            "CREATE VIEW app.active_users AS\nSELECT u.id, u.name, count(*) AS orders\nFROM app.users u\nLEFT JOIN app.orders o ON o.user_id = u.id\n\
             WHERE u.active AND u.id BETWEEN 1 AND 1000\nGROUP BY u.id, u.name\nORDER BY u.id;\n"
        );
        let column = |c: &str| format!("{c}_{}", "x".repeat(40));
        let (a, b, c) = (column("a"), column("b"), column("c"));
        assert_eq!(
            fmt(&format!("select {a}, {b}, {c} from t where {a} = 1 and {b} between 2 and 3 or {c} = 4")),
            format!("SELECT\n    {a},\n    {b},\n    {c}\nFROM t\nWHERE {a} = 1\n    AND {b} BETWEEN 2 AND 3\n    OR {c} = 4;\n")
        );
        assert_eq!(
            fmt(&format!("alter table app.users add column {a} int, drop column {b} cascade")),
            format!("ALTER TABLE app.users\n    ADD COLUMN {a} int,\n    DROP COLUMN {b} CASCADE;\n")
        );
    }

    #[test]
    fn functions_have_a_line_for_each_option_and_keep_their_body() {
        let body = "$$\nbegin\n  new.a  :=  1; -- set\n  return new;\nend\n$$";
        assert_eq!(
            fmt(&format!(
                "create or replace function app.f(a int,b text) returns trigger language plpgsql stable set search_path to app as {body};"
            )),
            format!(
                "CREATE OR REPLACE FUNCTION app.f(a int, b text)\nRETURNS trigger\nLANGUAGE plpgsql\nSTABLE\nSET search_path TO app\nAS {body};\n"
            )
        );
        assert_eq!(
            fmt("create function f(a int) returns int begin atomic insert into t values (a); select case when a>1 then a end; end;"),
            "CREATE FUNCTION f(a int)\nRETURNS int\nBEGIN ATOMIC\n    INSERT INTO t VALUES (a);\n    SELECT CASE WHEN a > 1 THEN a END;\nEND;\n"
        );
    }

    #[test]
    fn names_literals_and_operators_keep_their_meaning() {
        for (from, to) in [
            ("select A.Select, \"a  B\"  ,'x  y' ;", "SELECT A.Select, \"a  B\", 'x  y';\n"),
            (
                "select a=-1, a- -1, a::numeric (10,2), -1, x[1:2], f(a=>1), e'\\'  ;'",
                "SELECT a = -1, a - -1, a::numeric (10, 2), -1, x[1:2], f(a => 1), e'\\'  ;';\n",
            ),
            // Two literals on two lines are one; on one line they are an error.
            ("select 'a'\n   'b' , 'c'", "SELECT\n    'a'\n   'b',\n    'c';\n"),
            ("select 1.5e-3+.5, $1, U&'\\0061' , t.*", "SELECT 1.5e-3 + .5, $1, U&'\\0061', t.*;\n"),
            (
                "create function f(a t.c%type) returns int language sql as 'select 1'",
                "CREATE FUNCTION f(a t.c%type) RETURNS int LANGUAGE sql AS 'select 1';\n",
            ),
            ("create table comment (key int, value text)", "CREATE TABLE comment (\n    key int,\n    value text\n);\n"),
            ("select left(a, 1) from b left join c using(d)", "SELECT left(a, 1) FROM b LEFT JOIN c USING (d);\n"),
        ] {
            assert_eq!(fmt(from), to, "{from}");
        }
    }

    #[test]
    fn comments_stay_where_they_are() {
        assert_eq!(
            fmt(
                "-- head  \n\n\n\n-- pgmig:rename table public.a b\ncreate table b ( -- why\n  id int, -- the id\n\n\n  -- a section\n  /* inline */ x int\n  -- last\n) ; -- after\n/* own */\ncreate table c()\n-- pgmig:x\n;;\n\n\n-- end"
            ),
            "-- head\n\n-- pgmig:rename table public.a b\nCREATE TABLE b ( -- why\n    id int, -- the id\n\n    -- a section\n    /* inline */ x int\n    -- last\n); -- after\n/* own */\nCREATE TABLE c ()\n-- pgmig:x\n;\n\n-- end\n"
        );
        assert_eq!(fmt("select 1 -- one"), "SELECT 1 -- one\n;\n");
        assert_eq!(fmt("-- only a comment"), "-- only a comment\n");
        assert_eq!(fmt("\n\n"), "");
    }

    #[test]
    fn directives_keep_their_statement() {
        let text = "-- pgmig:a\n\n-- pgmig:sensitive\ncreate role r;-- pgmig:b\n\ncreate role s; -- pgmig:c\ncreate role q -- pgmig:d";
        let (before, after) = (split(text).expect("split"), split(&fmt(text)).expect("split"));
        let names = |d: &[crate::Directive]| d.iter().map(|d| d.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&after.directives), ["a", "b"]);
        let of = |f: &crate::File| f.statements.iter().map(|s| names(&s.directives)).collect::<Vec<_>>();
        assert_eq!(of(&after), [vec!["sensitive"], vec![], vec!["c", "d"]]);
        assert_eq!(of(&before), of(&after));
    }

    #[test]
    fn what_is_not_understood_stays_as_written() {
        for text in ["\\restrict  abc;\n", "create  rule r as on insert to t do (select 1;\n", "copy  t from  stdin;\n1\t\t'a\n\\.\n"] {
            match format_sql(text) {
                Ok(out) => assert_eq!(out, text),
                Err(e) => assert!(text.starts_with("copy"), "{e}"),
            }
        }
        assert_eq!(fmt("copy  t from  stdin;\n1\t\ta\n\\.\n"), "copy  t from  stdin;\n1\t\ta\n\\.\n");
        assert!(format_sql("select 'open").is_err());
    }

    #[test]
    fn line_endings_stay() {
        assert_eq!(fmt("create table t(\r\n a int, -- c\r\n b int);\r\n"), "CREATE TABLE t (\r\n    a int, -- c\r\n    b int\r\n);\r\n");
        assert_eq!(fmt("select  1;\r\nselect 'a\nb';\r\n"), "select  1;\r\nselect 'a\nb';\r\n");
    }

    /// Every statement of the corpus is understood, and its layout follows from its tokens alone: from
    /// one line in lower case it comes out the same.
    #[test]
    fn the_corpus_has_one_layout() {
        for (path, text) in corpus() {
            let path = path.display();
            fmt(&text);
            for s in split(&text).expect("split").statements {
                let sql = format_statement(&s.sql).unwrap_or_else(|| panic!("{path}: left as written:\n{}", s.sql));
                if lex(&s.sql).iter().any(Token::comment) {
                    continue;
                }
                let squeezed: Vec<String> = lex(&s.sql)
                    .iter()
                    .map(|t| {
                        let text = if t.kind == Kind::Word { t.text.to_ascii_lowercase() } else { t.text.to_owned() };
                        if t.apart { format!(" {text}") } else { text }
                    })
                    .collect();
                let again = format_statement(&squeezed.concat()).unwrap_or_else(|| panic!("{path}: left as written:\n{}", s.sql));
                assert_eq!(again.to_ascii_lowercase(), sql.to_ascii_lowercase(), "{path}");
            }
        }
    }

    /// Statements made of random pieces, comments in every place included: the result is stable and holds
    /// the same tokens.
    fn random_text_is_stable(seed: u64) {
        const PIECES: &[&str] = &[
            "create table",
            "create view v as",
            "create function f(a int)",
            "select",
            "from",
            "where",
            "and",
            "or",
            "between",
            "case",
            "when",
            "then",
            "else",
            "end",
            "with",
            "(",
            ")",
            "(",
            ")",
            "[",
            "]",
            ",",
            ",",
            ".",
            "::",
            "=",
            "-",
            "-1",
            "*",
            "%",
            "'a'",
            "'b\nc'",
            "$$ x $$",
            "\"Q\"",
            "a",
            "long_name_that_fills_the_line_quickly",
            "1.5",
            ":",
            ":=",
            "-- c\n",
            "-- pgmig:d e\n",
            "/* b */",
            "/* b\n b */",
            "returns",
            "language",
            "as",
            "group by",
            "order by",
            "left join",
            "on",
            "union all",
            "begin atomic",
            "values",
            "alter table t add",
            "é",
            "$1",
            "U&'x'",
        ];
        let mut state = seed;
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % n as u64).expect("small")
        };
        let mut formatted = 0;
        for _ in 0..1000 {
            let mut text = String::new();
            for _ in 0..=next(40) {
                text.push_str(PIECES[next(PIECES.len())]);
                text.push_str(["", " ", " ", "\n", "\n\n", ";"][next(6)]);
            }
            let Ok(before) = split(&text) else { continue };
            let out = fmt(&text);
            assert!(same_file(&text, &out), "{text}\n---\n{out}");
            formatted += before.statements.iter().filter(|s| format_statement(&s.sql).is_some()).count();
        }
        assert!(formatted > 1000, "{formatted}");
    }
    #[test]
    fn random_text_is_stable_1() {
        random_text_is_stable(0x2545_f491_4f6c_dd1d);
    }

    #[test]
    fn random_text_is_stable_2() {
        random_text_is_stable(0x9e37_79b9_7f4a_7c15);
    }

    #[test]
    fn random_text_is_stable_3() {
        random_text_is_stable(0xbf58_476d_1ce4_e5b9);
    }

    #[test]
    fn random_text_is_stable_4() {
        random_text_is_stable(0x94d0_49bb_1331_11eb);
    }

    #[test]
    fn words_that_may_be_names_are_keywords_in_their_place() {
        for (from, to) in [
            ("create sequence s minvalue 1 cache 2 start with 3", "CREATE SEQUENCE s MINVALUE 1 CACHE 2 START WITH 3;\n"),
            ("grant select, insert on usage to app", "GRANT SELECT, INSERT ON usage TO app;\n"),
            ("update t set a = 1", "UPDATE t SET a = 1;\n"),
            ("drop table cascade cascade", "DROP TABLE cascade CASCADE;\n"),
            (
                "select sum(a) filter (where b) over (order by c), filter from t",
                "SELECT sum(a) FILTER (WHERE b) OVER (ORDER BY c), filter FROM t;\n",
            ),
        ] {
            assert_eq!(fmt(from), to, "{from}");
        }
    }
}
