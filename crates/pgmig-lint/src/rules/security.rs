//! `security/*`: code that an input can turn into other code.

use std::collections::BTreeSet;

use pgmig_model::{ArgMode, Routine, RoutineArg, RoutineId};

use crate::{Rule, StatementContext};

/// `security/dynamic-sql`: a PL/pgSQL function or procedure the statement makes or changes runs
/// (`EXECUTE`) a string put together with `||`, `concat` or `concat_ws` from a part that is not
/// quoted.
///
/// This reads the tokens of the body, so it follows a string through the variables it is put
/// together in, but not through another function. A part is fine when it is a literal, goes through
/// `quote_ident`, `quote_literal`, `quote_nullable` or `format`, or has a type that prints nothing
/// to inject (a number, a boolean, a date, `regclass`, ...).
pub struct DynamicSql;

impl Rule for DynamicSql {
    fn name(&self) -> &str {
        "security/dynamic-sql"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let functions = (&ctx.before.functions, &ctx.after.functions, "function");
        let procedures = (&ctx.before.procedures, &ctx.after.procedures, "procedure");
        let mut out = Vec::new();
        for (before, after, kind) in [functions, procedures] {
            for (id, routine) in after.iter().filter(|(_, r)| r.language == "plpgsql") {
                // Unchanged, or the same body under the name of one that is gone: renamed.
                let same = |(old_id, old): (&RoutineId, &Routine)| {
                    old.body == routine.body && (old_id == id || !after.contains_key(old_id)) && old.args == routine.args
                };
                if !before.iter().any(same) && Body::read(&routine.body, &routine.args).runs_concatenated_sql() {
                    out.push(format!(
                        "{kind} {id} runs SQL concatenated from unquoted parts, which can inject SQL; \
                         use format() with %I and %L, or EXECUTE ... USING"
                    ));
                }
            }
        }
        out
    }
}

/// Types whose values print as nothing that can end a literal or a name: as `format_type` and as
/// SQL write them, up to the first space or parenthesis.
const INERT_TYPES: &[&str] = &[
    "bigint",
    "bigserial",
    "boolean",
    "bool",
    "date",
    "decimal",
    "double",
    "float",
    "float4",
    "float8",
    "int",
    "int2",
    "int4",
    "int8",
    "integer",
    "interval",
    "numeric",
    "oid",
    "real",
    "regclass",
    "regnamespace",
    "regoper",
    "regoperator",
    "regproc",
    "regprocedure",
    "regrole",
    "regtype",
    "smallint",
    "time",
    "timestamp",
    "timestamptz",
    "uuid",
];

/// Tokens after which a PL/pgSQL statement or declaration can start.
const STATEMENT_STARTS: &[&str] = &[";", "BEGIN", "DECLARE", "THEN", "ELSE", "LOOP"];

/// An expression, as [`pgmig_sql::tokens`].
type Expr<'a> = &'a [String];

/// What a routine's body says about its variables.
struct Body {
    tokens: Vec<String>,
    /// Every `name := expression` (also a declared default), the expression as a range of `tokens`.
    assignments: Vec<(String, std::ops::Range<usize>)>,
    /// Variables of an inert type.
    inert: BTreeSet<String>,
    /// Variables that hold something from outside the body: arguments, and targets of `INTO` and `FOR`.
    foreign: BTreeSet<String>,
}

/// The variables already followed, so that one put together from itself ends. An unsafe part ends the
/// search at once, so a variable seen before was fine.
#[derive(Default)]
struct Seen {
    fine: BTreeSet<String>,
    concatenated: BTreeSet<String>,
}

impl Body {
    fn read(body: &str, args: &[RoutineArg]) -> Body {
        let mut read = Body { tokens: pgmig_sql::tokens(body), assignments: Vec::new(), inert: BTreeSet::new(), foreign: BTreeSet::new() };
        for arg in args {
            let Some(name) = arg.name.as_deref().map(argument_token) else { continue };
            if is_inert(&arg.type_name) {
                read.inert.insert(name);
            } else if arg.mode != ArgMode::Out {
                read.foreign.insert(name);
            }
        }
        for i in 0..read.tokens.len() {
            if i == 0 || STATEMENT_STARTS.contains(&read.tokens[i - 1].as_str()) {
                read.read_statement(i);
            }
            if read.tokens[i] == "INTO" {
                read.read_into(i + 1);
            }
        }
        read
    }

    /// An assignment, a declaration or a `FOR` loop that starts at `start`.
    fn read_statement(&mut self, start: usize) {
        let statement = until(&self.tokens[start..], &[";"]);
        if statement.first().is_some_and(|t| matches!(t.as_str(), "FOR" | "FOREACH")) {
            let Some((name, rest)) = path(&statement[1..]) else { return };
            // `FOR i IN 1..n`: an integer.
            let counts = until(rest, &["LOOP"]).windows(2).any(|w| w[0] == "." && w[1] == ".");
            if counts { &mut self.inert } else { &mut self.foreign }.insert(name);
            return;
        }
        let Some((name, rest)) = path(statement) else { return };
        let ty = rest.iter().position(|t| t != "CONSTANT").map_or(rest, |n| &rest[n..]);
        if ty.first().is_some_and(|t| is_inert(t)) && !ty.iter().any(|t| t == "[") {
            self.inert.insert(name.clone());
        }
        let end = start + statement.len();
        let rest_start = end - rest.len();
        if rest.first().is_some_and(|t| t == "=") {
            self.assignments.push((name, rest_start + 1..end));
        } else if let Some((at, operator)) = top_level(rest).find_map(|i| assignment_operator(&rest[i..]).map(|len| (i, len))) {
            self.assignments.push((name, rest_start + at + operator..end));
        }
    }

    /// The targets of an `INTO`.
    fn read_into(&mut self, mut at: usize) {
        if self.tokens.get(at).is_some_and(|t| t == "STRICT") {
            at += 1;
        }
        while let Some((name, rest)) = self.tokens.get(at..).and_then(path) {
            self.foreign.insert(name);
            if rest.first().is_none_or(|t| t != ",") {
                break;
            }
            at = self.tokens.len() - rest.len() + 1;
        }
    }

    fn runs_concatenated_sql(&self) -> bool {
        (0..self.tokens.len()).any(|i| {
            // `GRANT EXECUTE ON` runs nothing.
            self.tokens[i] == "EXECUTE"
                && self.tokens.get(i + 1).is_some_and(|next| next != "ON")
                && self.is_concatenated(until(&self.tokens[i + 1..], &[";", "INTO", "USING", "LOOP"]), &mut Seen::default())
        })
    }

    fn assigned(&self, name: &str) -> impl Iterator<Item = Expr<'_>> {
        self.assignments.iter().filter(move |(target, _)| target == name).map(|(_, range)| &self.tokens[range.clone()])
    }

    /// Whether the value of `expr` is put together from a part that is not fine.
    fn is_concatenated(&self, expr: Expr<'_>, seen: &mut Seen) -> bool {
        match Shape::of(expr) {
            Shape::Concatenated(parts) => parts.into_iter().any(|part| !self.is_fine(part, seen)),
            Shape::Call(function, args) => match function {
                "CONCAT" | "CONCAT_WS" => args.into_iter().any(|arg| !self.is_fine(arg, seen)),
                "FORMAT" => args.first().is_some_and(|template| self.is_concatenated(template, seen)),
                _ => args.into_iter().any(|arg| self.is_concatenated(arg, seen)),
            },
            Shape::Case(results) => results.into_iter().any(|result| self.is_concatenated(result, seen)),
            Shape::Variable(name) => {
                seen.concatenated.insert(name.clone()) && self.assigned(&name).any(|value| self.is_concatenated(value, seen))
            }
            Shape::Inert | Shape::Other => false,
        }
    }

    /// Whether `expr` can be a part of a statement as it is.
    fn is_fine(&self, expr: Expr<'_>, seen: &mut Seen) -> bool {
        match Shape::of(expr) {
            Shape::Inert => true,
            Shape::Concatenated(parts) | Shape::Case(parts) => parts.into_iter().all(|part| self.is_fine(part, seen)),
            Shape::Call(function, args) => match function {
                "QUOTE_IDENT" | "QUOTE_LITERAL" | "QUOTE_NULLABLE" | "LENGTH" | "COUNT" => true,
                "FORMAT" => args.first().is_some_and(|template| self.is_fine(template, seen)),
                "COALESCE" | "NULLIF" | "CONCAT" | "CONCAT_WS" | "STRING_AGG" => args.into_iter().all(|arg| self.is_fine(arg, seen)),
                _ => false,
            },
            Shape::Variable(name) => self.is_fine_variable(&name, seen),
            Shape::Other => false,
        }
    }

    fn is_fine_variable(&self, name: &str, seen: &mut Seen) -> bool {
        if self.inert.contains(name) || seen.fine.contains(name) {
            return true;
        }
        seen.fine.insert(name.to_owned());
        let mut values = self.assigned(name).peekable();
        !self.foreign.contains(name) && values.peek().is_some() && values.all(|value| self.is_fine(value, seen))
    }
}

/// An expression by its outermost operation.
enum Shape<'a> {
    /// A literal, or a cast to an inert type.
    Inert,
    /// The operands of `||`.
    Concatenated(Vec<Expr<'a>>),
    /// A function's name without its schema, and its arguments.
    Call(&'a str, Vec<Expr<'a>>),
    /// The results of a `CASE`.
    Case(Vec<Expr<'a>>),
    Variable(String),
    Other,
}

impl<'a> Shape<'a> {
    fn of(mut expr: Expr<'a>) -> Shape<'a> {
        loop {
            let parts = split(expr, &["|", "|"]);
            if parts.len() > 1 {
                return Shape::Concatenated(parts);
            }
            let casts = split(expr, &[":", ":"]);
            if let [value, .., ty] = casts.as_slice() {
                let name = ty.strip_prefix(["PG_CATALOG".to_owned(), ".".to_owned()].as_slice()).unwrap_or(ty);
                if name.first().is_some_and(|t| is_inert(t)) && !name.iter().any(|t| t == "[") {
                    return Shape::Inert;
                }
                expr = value;
            } else if expr.first().is_some_and(|t| t == "(") && closes_at_end(expr) {
                expr = &expr[1..expr.len() - 1];
            } else {
                break;
            }
        }
        match expr {
            [] => Shape::Inert,
            [one] if one == "'" || one.starts_with(|c: char| c.is_ascii_digit()) => Shape::Inert,
            [one] if matches!(one.as_str(), "NULL" | "TRUE" | "FALSE") => Shape::Inert,
            [first, .., last] if first == "CASE" && last == "END" => Shape::Case(case_results(&expr[1..expr.len() - 1])),
            _ => Shape::named(expr),
        }
    }

    fn named(expr: Expr<'a>) -> Shape<'a> {
        let Some((name, rest)) = path(expr) else { return Shape::Other };
        if rest.is_empty() {
            Shape::Variable(name)
        } else if rest[0] == "(" && closes_at_end(rest) {
            let function = &expr[expr.len() - rest.len() - 1];
            Shape::Call(function, split(&rest[1..rest.len() - 1], &[","]))
        } else {
            Shape::Other
        }
    }
}

/// What a `CASE` without its `CASE` and `END` gives: the expressions after `THEN` and `ELSE`.
fn case_results(inner: Expr<'_>) -> Vec<Expr<'_>> {
    let starts = top_level(inner).filter(|&i| matches!(inner[i].as_str(), "THEN" | "ELSE"));
    starts.map(|i| until(&inner[i + 1..], &["WHEN", "ELSE"])).collect()
}

/// The indexes of the tokens outside any parentheses, brackets and `CASE ... END`.
fn top_level(expr: Expr<'_>) -> impl Iterator<Item = usize> + '_ {
    let mut depth = 0usize;
    expr.iter().enumerate().filter_map(move |(i, token)| {
        let outside = depth == 0;
        match token.as_str() {
            "(" | "[" | "CASE" => depth += 1,
            ")" | "]" | "END" => depth = depth.saturating_sub(1),
            _ => {}
        }
        outside.then_some(i)
    })
}

/// `expr` up to the first of `ends` outside parentheses.
fn until<'a>(expr: Expr<'a>, ends: &[&str]) -> Expr<'a> {
    let end = top_level(expr).find(|&i| ends.contains(&expr[i].as_str()));
    &expr[..end.unwrap_or(expr.len())]
}

/// The parts of `expr` between the `separator`s outside parentheses.
fn split<'a>(expr: Expr<'a>, separator: &[&str]) -> Vec<Expr<'a>> {
    let mut parts = Vec::new();
    let mut start = 0;
    for i in top_level(expr) {
        let here = expr[i..].iter().zip(separator).filter(|(token, want)| token == want).count() == separator.len();
        if here && i >= start {
            parts.push(&expr[start..i]);
            start = i + separator.len();
        }
    }
    parts.push(&expr[start..]);
    parts
}

/// Whether the parenthesis that opens `expr` is closed by its last token.
fn closes_at_end(expr: Expr<'_>) -> bool {
    expr.last().is_some_and(|t| t == ")") && top_level(expr).nth(1).is_none()
}

/// The length of the assignment operator `rest` starts with.
fn assignment_operator(rest: Expr<'_>) -> Option<usize> {
    match rest {
        [colon, equals, ..] if colon == ":" && equals == "=" => Some(2),
        [default, ..] if default == "DEFAULT" => Some(1),
        _ => None,
    }
}

/// The name `expr` starts with (`a`, `"A".b`), and what follows it.
fn path(expr: Expr<'_>) -> Option<(String, Expr<'_>)> {
    let is_name = |t: &String| t.starts_with(|c: char| c == '"' || c == '_' || c.is_alphabetic());
    let mut len = usize::from(expr.first().is_some_and(is_name));
    if len == 0 {
        return None;
    }
    while expr.get(len).is_some_and(|t| t == ".") && expr.get(len + 1).is_some_and(is_name) {
        len += 2;
    }
    Some((expr[..len].concat(), &expr[len..]))
}

/// An argument's name as [`pgmig_sql::tokens`] gives it where the body uses it unquoted.
fn argument_token(name: &str) -> String {
    if name.chars().any(|c| c.is_ascii_uppercase()) { format!("\"{name}") } else { name.to_ascii_uppercase() }
}

fn is_inert(type_name: &str) -> bool {
    let word = type_name.split([' ', '(']).next().unwrap_or_default();
    !type_name.ends_with(']') && INERT_TYPES.iter().any(|t| t.eq_ignore_ascii_case(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arg(name: &str, type_name: &str) -> RoutineArg {
        RoutineArg { mode: ArgMode::In, name: Some(name.to_owned()), type_name: type_name.to_owned(), type_ref: None }
    }

    fn flagged(body: &str) -> bool {
        Body::read(body, &[arg("p", "text"), arg("n", "integer"), arg("Mixed", "text")]).runs_concatenated_sql()
    }

    #[test]
    fn an_unquoted_part_of_executed_sql_is_found() {
        for body in [
            "BEGIN EXECUTE 'DROP TABLE ' || p; END",
            "BEGIN EXECUTE 'DROP TABLE ' || \"Mixed\"; END",
            "BEGIN EXECUTE ('SELECT ' || quote_ident(p) || p) INTO x; END",
            "BEGIN EXECUTE concat('DROP TABLE ', p); END",
            "BEGIN EXECUTE format('SELECT %L FROM ' || p, n); END",
            "BEGIN EXECUTE 'SELECT ' || p::text; END",
            "BEGIN EXECUTE 'SELECT ' || lower(p) USING n; END",
            "BEGIN EXECUTE 'SELECT ' || CASE WHEN n > 1 THEN 'a' ELSE p END; END",
            "BEGIN RETURN QUERY EXECUTE 'SELECT ' || p; END",
            "BEGIN FOR r IN EXECUTE 'SELECT ' || p LOOP NULL; END LOOP; END",
            "BEGIN FOR r IN SELECT relname FROM pg_class LOOP EXECUTE 'DROP TABLE ' || r.relname; END LOOP; END",
            "BEGIN IF n > 1 THEN EXECUTE 'DROP TABLE ' || p; END IF; END",
            "DECLARE q text := 'SELECT ' || p; BEGIN EXECUTE q; END",
            "DECLARE q text DEFAULT 'SELECT ' || p; BEGIN EXECUTE q; END",
            "DECLARE q text; BEGIN q := 'SELECT 1'; q := q || ' WHERE a = ' || p; EXECUTE q; END",
            "DECLARE q text; BEGIN q = 'SELECT ' || p; EXECUTE q; END",
            "DECLARE q text; w text; BEGIN w := p; q := 'SELECT ' || w; EXECUTE q; END",
            "DECLARE q text; w text; BEGIN SELECT a, b INTO STRICT n, w FROM t; q := 'SELECT ' || w; EXECUTE q; END",
        ] {
            assert!(flagged(body), "{body}");
        }
    }

    #[test]
    fn quoted_and_inert_parts_are_fine() {
        for body in [
            "BEGIN EXECUTE 'DROP TABLE x'; END",
            "BEGIN EXECUTE 'DROP TABLE ' || quote_ident(p) || ' -- ' || pg_catalog.quote_literal(p); END",
            "BEGIN EXECUTE format('DROP TABLE %I', p); END",
            "BEGIN EXECUTE 'SELECT 1 ' || format('WHERE a = %L', p); END",
            "BEGIN EXECUTE 'SELECT $1' USING 'a' || p; END",
            "BEGIN EXECUTE 'DROP TABLE t_' || n || E'\\'' || 1; END",
            "BEGIN EXECUTE 'DROP TABLE ' || p::regclass || (p)::pg_catalog.regtype; END",
            "BEGIN EXECUTE 'SELECT ' || CASE WHEN p = 'x' THEN 'a' ELSE 'b' END || coalesce(quote_literal(p), 'NULL'); END",
            "BEGIN FOR i IN 1..12 LOOP EXECUTE 'DROP TABLE t_' || i; END LOOP; END",
            "DECLARE i bigint; BEGIN SELECT 1 INTO i; EXECUTE 'DROP TABLE t_' || i; END",
            "DECLARE q text := 'SELECT 1'; BEGIN q := q || ' WHERE a = ' || quote_literal(p); EXECUTE q; END",
            // Concatenated, but not run.
            "DECLARE m text; BEGIN m := 'hello ' || p; RAISE NOTICE '%', m; EXECUTE 'SELECT 1'; END",
            "BEGIN GRANT EXECUTE ON FUNCTION f() TO x; m := 'a' || p; END",
            "BEGIN -- EXECUTE 'a' || p;\n RAISE NOTICE 'EXECUTE %', 'a' || p; END",
            // Run, but not concatenated.
            "BEGIN EXECUTE p; END",
            "",
        ] {
            assert!(!flagged(body), "{body}");
        }
    }

    #[test]
    fn variables_built_from_each_other_end() {
        assert!(!flagged("BEGIN a := b || 'x'; b := a || 'y'; EXECUTE a; END"));
        assert!(flagged("BEGIN a := b || 'x'; b := a || p; EXECUTE a; END"));
        let doubling: String = (0..64).map(|i| format!("v{i} := v{0} || v{0}; ", i + 1)).collect();
        assert!(!flagged(&format!("BEGIN {doubling} v64 := 'x'; EXECUTE v0; END")));
    }
}
