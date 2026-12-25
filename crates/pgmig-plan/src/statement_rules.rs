//! Policy checks over planned statements: named rules that deny a plan before anything runs.
//!
//! A [`StatementPolicy`] judges the statements about to run, whether pgmig planned them, someone
//! edited them or they come from migration files. A rule has exactly one condition:
//!
//! - `deny`: no statement does any of these kinds of thing;
//! - `allow`: every statement does only these kinds of thing;
//! - `max_statements`: the run has at most this many statements (0: none at all, a freeze).
//!
//! `between` (`"08:00-18:00"`, UTC, the end excluded, past midnight when the end is before the start)
//! and `days` (`["mon", "fri"]`; for a window past midnight, the day it starts on) limit when a rule
//! applies. A rule that applies and is broken is a [`Violation`] with the rule's `message`.
//!
//! # Kinds
//!
//! What a statement does is read from its tokens ([`pgmig_sql::tokens`]), never by parsing it, and
//! named by [kinds](kinds): `<create|alter|drop>_<object>` (`create_index`, `drop_table`), the
//! statement's word (`insert`, `do`, `reindex`), what a subcommand of `ALTER TABLE` does
//! (`drop_column`, `add_constraint`), and `build_index` for every statement that builds an index on a
//! table that may hold rows: `CREATE INDEX`, `REINDEX`, and a primary key, unique or exclusion
//! constraint added to a table without `USING INDEX`. What is not recognized is `other`. `*` in a
//! rule's kind matches any run of characters (`drop_*`).
//!
//! `allow` must cover each thing a statement does, by any of its names. The subcommands of an `ALTER
//! TABLE` are a thing each, and so is the index one of them builds: `ADD COLUMN a int UNIQUE` needs
//! `add_column` (or `alter_table`) and `build_index`. `CREATE INDEX` and `REINDEX` only build an index,
//! so `create_index` or `reindex` covers them without `build_index`.
//!
//! A rule sees the statement, not its consequences: what `CASCADE` drops, what the code of a `DO`
//! block or a function runs, or the indexes a type change rebuilds are not judged.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use pgmig_sql::{tokens, withhold};
use serde::{Deserialize, Serialize};

/// The objects of the kinds `create_<object>`, `alter_<object>` and `drop_<object>`. `USER` and
/// `GROUP` are `role`; `DROP ROUTINE` is both `drop_function` and `drop_procedure`.
const OBJECTS: &[&str] = &[
    "access_method",
    "aggregate",
    "cast",
    "collation",
    "conversion",
    "database",
    "domain",
    "event_trigger",
    "extension",
    "foreign_data_wrapper",
    "foreign_table",
    "function",
    "index",
    "language",
    "materialized_view",
    "operator",
    "operator_class",
    "operator_family",
    "policy",
    "procedure",
    "publication",
    "role",
    "rule",
    "schema",
    "sequence",
    "server",
    "statistics",
    "subscription",
    "table",
    "tablespace",
    "text_search",
    "transform",
    "trigger",
    "type",
    "user_mapping",
    "view",
];

/// The kinds that are not `<create|alter|drop>_<object>`.
const OTHER_KINDS: &[&str] = &[
    "add_column",
    "add_constraint",
    "alter_column",
    "alter_column_type",
    "alter_constraint",
    "analyze",
    "attach_partition",
    "build_index",
    "call",
    "cluster",
    "comment",
    "copy",
    "delete",
    "detach_partition",
    "do",
    "drop_column",
    "drop_constraint",
    "drop_owned",
    "grant",
    "insert",
    "lock",
    "merge",
    "other",
    "refresh_materialized_view",
    "reindex",
    "rename_column",
    "rename_table",
    "revoke",
    "select",
    "set",
    "set_not_null",
    "transaction",
    "truncate",
    "update",
    "vacuum",
    "validate_constraint",
];

/// Words between `CREATE`, `ALTER` or `DROP` and the object.
const MODIFIERS: &[&str] = &[
    "OR",
    "REPLACE",
    "UNIQUE",
    "TEMP",
    "TEMPORARY",
    "LOCAL",
    "GLOBAL",
    "UNLOGGED",
    "RECURSIVE",
    "TRUSTED",
    "PROCEDURAL",
    "DEFAULT",
    "CONSTRAINT",
];

const DAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// Statements named in a [`Violation`].
const SHOWN: usize = 5;

/// Every kind a rule can name, sorted.
pub fn kinds() -> Vec<String> {
    let objects = ["create", "alter", "drop"].iter().flat_map(|verb| OBJECTS.iter().map(move |o| format!("{verb}_{o}")));
    let mut out: Vec<String> = objects.chain(OTHER_KINDS.iter().map(|k| (*k).to_owned())).collect();
    out.sort();
    out
}

/// One rule. Exactly one of `deny`, `allow` and `max_statements` is given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StatementRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_statements: Option<usize>,
    /// The rule applies only in this window of the day, `HH:MM-HH:MM` in UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub between: Option<String>,
    /// The rule applies only on these days (`mon` to `sun`), in UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<Vec<String>>,
    /// What a refusal says; without it, what the rule asks for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The rules in force, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StatementPolicy {
    pub rules: BTreeMap<String, StatementRule>,
}

/// A statement to judge.
#[derive(Debug, Clone, Copy)]
pub struct Judged<'a> {
    pub sql: &'a str,
    /// Where it is, for the message (`2_users.sql:3`).
    pub place: &'a str,
    /// Its text must not be shown.
    pub sensitive: bool,
}

/// A rule that denies the statements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    pub rule: String,
    /// The rule's message, or what it asks for.
    pub message: String,
    /// The first statements that break it, each with where it is and the kind that broke it; empty for
    /// `max_statements`.
    pub statements: Vec<String>,
    /// How many more break it.
    pub more: usize,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "refused by policy rule {:?}: {}", self.rule, self.message)?;
        for s in &self.statements {
            write!(f, "\n  {s}")?;
        }
        if self.more > 0 {
            write!(f, "\n  and {} more", self.more)?;
        }
        Ok(())
    }
}

/// A rule that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("policy rule {rule:?}: {key}: {message}")]
pub struct InvalidRule {
    pub rule: String,
    pub key: String,
    pub message: String,
}

impl StatementRule {
    /// What is wrong with the rule, by key (`deny[0]`); an empty key is the rule itself.
    pub fn problems(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let conditions = [self.deny.is_some(), self.allow.is_some(), self.max_statements.is_some()];
        if conditions.iter().filter(|c| **c).count() != 1 {
            out.push((String::new(), "expected exactly one of `deny`, `allow` and `max_statements`".to_owned()));
        }
        let known = kinds();
        for (key, patterns) in [("deny", &self.deny), ("allow", &self.allow)] {
            let Some(patterns) = patterns else { continue };
            if patterns.is_empty() {
                out.push((key.to_owned(), "expected at least one kind of statement".to_owned()));
            }
            for (i, p) in patterns.iter().enumerate() {
                if !known.iter().any(|k| glob(p, k)) {
                    out.push((
                        format!("{key}[{i}]"),
                        format!(
                            "no kind of statement matches {p:?} (expected one such as \"create_index\", \"drop_*\" or \"build_index\")"
                        ),
                    ));
                }
            }
        }
        if self.between.as_deref().is_some_and(|b| window(b).is_none()) {
            out.push(("between".to_owned(), "expected a window such as \"08:00-18:00\" (UTC), its ends different".to_owned()));
        }
        if self.days.as_ref().is_some_and(Vec::is_empty) {
            out.push(("days".to_owned(), "expected at least one day".to_owned()));
        }
        for (i, d) in self.days.iter().flatten().enumerate() {
            if !DAYS.contains(&d.as_str()) {
                out.push((format!("days[{i}]"), "expected \"mon\", \"tue\", \"wed\", \"thu\", \"fri\", \"sat\" or \"sun\"".to_owned()));
            }
        }
        out
    }

    /// Whether the rule applies at `now`.
    fn applies(&self, now: SystemTime) -> bool {
        let minutes = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 60);
        // 1970-01-01 was a Thursday.
        let (weekday, minute) = ((minutes / 1440 + 4) % 7, minutes % 1440);
        let on =
            |day: u64| self.days.as_ref().is_none_or(|days| days.iter().any(|d| DAYS.iter().position(|x| x == d) == Some(day as usize)));
        match self.between.as_deref().and_then(window) {
            None => on(weekday),
            Some((start, end)) if start < end => (start..end).contains(&minute) && on(weekday),
            Some((start, end)) => (minute >= start && on(weekday)) || (minute < end && on((weekday + 6) % 7)),
        }
    }

    fn violation(&self, name: &str, statements: &[(Judged, Vec<Vec<String>>)]) -> Option<Violation> {
        let mut broken = Vec::new();
        let when = match (&self.between, &self.days) {
            (None, None) => String::new(),
            (b, d) => {
                let parts = [b.clone(), d.as_ref().map(|d| d.join(", "))];
                format!(" ({} UTC)", parts.into_iter().flatten().collect::<Vec<_>>().join(", "))
            }
        };
        let default = if let Some(max) = self.max_statements {
            if statements.len() <= max {
                return None;
            }
            format!("{} statements to run, more than the {max} allowed{when}", statements.len())
        } else {
            let matches = |patterns: &[String], action: &[String]| action.iter().find(|k| patterns.iter().any(|p| glob(p, k))).cloned();
            for (s, actions) in statements {
                let kind = match (&self.deny, &self.allow) {
                    (Some(deny), _) => actions.iter().find_map(|a| matches(deny, a)),
                    // The most specific name of what is not allowed.
                    (_, Some(allow)) => actions.iter().find(|a| matches(allow, a).is_none()).and_then(|a| a.last().cloned()),
                    _ => None,
                };
                if let Some(kind) = kind {
                    broken.push(format!("{}: {kind}: {}", s.place, shown(s)));
                }
            }
            if broken.is_empty() {
                return None;
            }
            match (&self.deny, &self.allow) {
                (Some(deny), _) => format!("denied kinds of statement: {}{when}", deny.join(", ")),
                (_, allow) => format!(
                    "only these kinds of statement are allowed: {}{when}",
                    allow.iter().flatten().cloned().collect::<Vec<_>>().join(", ")
                ),
            }
        };
        let more = broken.len().saturating_sub(SHOWN);
        broken.truncate(SHOWN);
        Some(Violation { rule: name.to_owned(), message: self.message.clone().unwrap_or(default), statements: broken, more })
    }
}

impl StatementPolicy {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The rules that deny running `statements` at `now`, in name order. An item holding several
    /// statements counts as that many.
    pub fn check_at(&self, statements: &[Judged], now: SystemTime) -> Result<Vec<Violation>, InvalidRule> {
        for (name, rule) in &self.rules {
            if let Some((key, message)) = rule.problems().into_iter().next() {
                let key = if key.is_empty() { "rule".to_owned() } else { key };
                return Err(InvalidRule { rule: name.clone(), key, message });
            }
        }
        if self.is_empty() {
            return Ok(Vec::new());
        }
        let mut judged = Vec::new();
        for s in statements {
            match pgmig_sql::split(s.sql) {
                Ok(file) => judged.extend(file.statements.iter().map(|one| (*s, classify(&one.sql)))),
                Err(_) => judged.push((*s, classify(s.sql))),
            }
        }
        Ok(self.rules.iter().filter(|(_, r)| r.applies(now)).filter_map(|(name, r)| r.violation(name, &judged)).collect())
    }
}

/// The statement in one line, cut short; a sensitive one is withheld.
fn shown(s: &Judged) -> String {
    let text =
        if s.sensitive { pgmig_sql::WITHHELD.to_owned() } else { withhold(s.sql).unwrap_or_else(|_| pgmig_sql::WITHHELD.to_owned()) };
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 120 { format!("{}...", line.chars().take(117).collect::<String>()) } else { line }
}

/// `HH:MM-HH:MM` as minutes of the day; the end may be `24:00`.
fn window(s: &str) -> Option<(u64, u64)> {
    let time = |t: &str| -> Option<u64> {
        let (h, m) = t.split_once(':')?;
        if h.len() != 2 || m.len() != 2 || !(h.bytes().chain(m.bytes())).all(|b| b.is_ascii_digit()) {
            return None;
        }
        let (h, m): (u64, u64) = (h.parse().ok()?, m.parse().ok()?);
        (m < 60 && h * 60 + m <= 1440).then_some(h * 60 + m)
    };
    let (start, end) = s.split_once('-')?;
    let (start, end) = (time(start)?, time(end)?);
    (start < 1440 && start != end).then_some((start, end))
}

/// Whether `name` matches `pattern`, where `*` is any run of characters.
fn glob(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((head, rest)) => {
            name.strip_prefix(head).is_some_and(|tail| (0..=tail.len()).any(|i| tail.is_char_boundary(i) && glob(rest, &tail[i..])))
        }
    }
}

/// What the statement `sql` does: one entry per thing, each with its kinds from general to specific.
fn classify(sql: &str) -> Vec<Vec<String>> {
    // `U&"name"` is a quoted identifier.
    let mut t: Vec<String> = Vec::new();
    for token in tokens(sql) {
        if token.starts_with('"') && t.ends_with(&["U".to_owned(), "&".to_owned()]) {
            t.truncate(t.len() - 2);
        }
        t.push(token);
    }
    let t = &t[t.iter().take_while(|x| *x == "(").count()..];
    let one = |kind: &str| vec![vec![kind.to_owned()]];
    match t.first().map_or("", String::as_str) {
        verb @ ("CREATE" | "ALTER" | "DROP") => definition(verb, t),
        "INSERT" => one("insert"),
        "UPDATE" => one("update"),
        "DELETE" => one("delete"),
        "MERGE" => one("merge"),
        "WITH" => {
            let writes = ["INSERT", "UPDATE", "DELETE", "MERGE"].into_iter().filter(|w| t.iter().any(|x| x == w));
            let into = selects_into(t).then(|| vec!["create_table".to_owned()]);
            let writes: Vec<_> = writes.map(|w| vec![w.to_ascii_lowercase()]).chain(into).collect();
            if writes.is_empty() { one("select") } else { writes }
        }
        // `SELECT ... INTO t` is another way to write `CREATE TABLE t AS`.
        "SELECT" if selects_into(t) => one("create_table"),
        "SELECT" | "VALUES" | "TABLE" => one("select"),
        "SET" | "RESET" => one("set"),
        "BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK" | "ABORT" | "SAVEPOINT" | "RELEASE" => one("transaction"),
        "REFRESH" => one("refresh_materialized_view"),
        "REINDEX" => vec![vec!["reindex".to_owned(), "build_index".to_owned()]],
        word @ ("ANALYZE" | "CALL" | "CLUSTER" | "COMMENT" | "COPY" | "DO" | "GRANT" | "LOCK" | "REVOKE" | "TRUNCATE" | "VACUUM") => {
            one(&word.to_ascii_lowercase())
        }
        _ => one("other"),
    }
}

/// Whether a query has the `INTO` that makes a table: not `INSERT INTO` or `MERGE INTO`, nor a name
/// (`t.into`, `AS into`).
fn selects_into(t: &[String]) -> bool {
    top_level(t, |w| w == "INTO").into_iter().any(|i| i > 0 && !matches!(t[i - 1].as_str(), "INSERT" | "MERGE" | "." | "AS"))
}

/// `CREATE`, `ALTER` or `DROP`.
fn definition(verb: &str, t: &[String]) -> Vec<Vec<String>> {
    let modifiers = t[1..].iter().take_while(|x| MODIFIERS.contains(&x.as_str())).count();
    let rest = &t[1 + modifiers..];
    let kind = |object: &str| format!("{}_{object}", verb.to_ascii_lowercase());
    let is = |object: &&&str| object.split('_').enumerate().all(|(i, w)| rest.get(i).is_some_and(|x| x.eq_ignore_ascii_case(w)));
    let object = OBJECTS.iter().filter(is).max_by_key(|o| o.len()).copied();
    match (verb, object) {
        (_, None) => match rest.first().map(String::as_str) {
            Some("USER" | "GROUP") => vec![vec![kind("role")]],
            Some("ROUTINE") => vec![vec![kind("function")], vec![kind("procedure")]],
            Some("OWNED") if verb == "DROP" => vec![vec![kind("owned")]],
            _ => vec![vec!["other".to_owned()]],
        },
        ("CREATE", Some("index")) => vec![vec![kind("index"), "build_index".to_owned()]],
        ("CREATE", Some("schema")) => {
            // `CREATE SCHEMA s CREATE TABLE ... GRANT ...`: the elements are statements without a `;`.
            let mut out = vec![vec![kind("schema")]];
            let elements = top_level(&rest[1..], |w| matches!(w, "CREATE" | "GRANT"));
            for (i, at) in elements.iter().enumerate() {
                let element = &rest[1 + at..elements.get(i + 1).map_or(rest.len(), |next| 1 + next)];
                out.extend(if element[0] == "GRANT" { vec![vec!["grant".to_owned()]] } else { definition("CREATE", element) });
            }
            out
        }
        ("ALTER", Some(object @ ("table" | "foreign_table"))) => alter_table(&kind(object), &rest[object.split('_').count()..]),
        (_, Some(object)) => vec![vec![kind(object)]],
    }
}

/// The subcommands of `ALTER TABLE`; `t` starts after `TABLE`.
fn alter_table(general: &str, t: &[String]) -> Vec<Vec<String>> {
    let word = |i: usize| t.get(i).map_or("", String::as_str);
    let mut at = 0;
    if word(at) == "IF" && word(at + 1) == "EXISTS" {
        at += 2;
    }
    if word(at) == "ONLY" {
        at += 1;
    }
    at += 1;
    while word(at) == "." {
        at += 2;
    }
    if word(at) == "*" {
        at += 1;
    }
    let rest = t.get(at..).unwrap_or_default();
    let commas = top_level(rest, |w| w == ",");
    let starts = std::iter::once(0).chain(commas.iter().map(|c| c + 1));
    let ends = commas.iter().copied().chain(std::iter::once(rest.len()));
    starts
        .zip(ends)
        .flat_map(|(start, end)| {
            let (index, specific): (Vec<_>, Vec<_>) = subcommand(&rest[start..end]).into_iter().partition(|k| *k == "build_index");
            let does = std::iter::once(general).chain(specific).map(str::to_owned).collect();
            // Building an index is a second thing done, not another name for the subcommand.
            std::iter::once(does).chain(index.into_iter().map(|k| vec![k.to_owned()]))
        })
        .collect()
}

/// The kinds of one `ALTER TABLE` subcommand besides `alter_table`, from general to specific.
fn subcommand(t: &[String]) -> Vec<&'static str> {
    let word = |i: usize| t.get(i).map_or("", String::as_str);
    match (word(0), word(1)) {
        ("ADD", "CONSTRAINT") => constraint(&t[3.min(t.len())..]),
        ("ADD", "PRIMARY" | "UNIQUE" | "CHECK" | "FOREIGN" | "NOT") => constraint(&t[1..]),
        // `EXCLUDE` can also name a column.
        ("ADD", "EXCLUDE") if matches!(word(2), "USING" | "(") => constraint(&t[1..]),
        ("ADD", _) => {
            let indexed = !top_level(t, |w| matches!(w, "PRIMARY" | "UNIQUE")).is_empty();
            if indexed { vec!["add_column", "build_index"] } else { vec!["add_column"] }
        }
        ("DROP", "CONSTRAINT") => vec!["drop_constraint"],
        ("DROP", _) => vec!["drop_column"],
        ("ALTER", "CONSTRAINT") => vec!["alter_constraint"],
        ("ALTER", second) => {
            let i = if second == "COLUMN" { 3 } else { 2 };
            match (word(i), word(i + 1), word(i + 2)) {
                ("TYPE", ..) | ("SET", "DATA", "TYPE") => vec!["alter_column", "alter_column_type"],
                ("SET", "NOT", "NULL") => vec!["alter_column", "set_not_null"],
                _ => vec!["alter_column"],
            }
        }
        ("RENAME", "TO") => vec!["rename_table"],
        ("RENAME", "CONSTRAINT") => vec!["alter_constraint"],
        ("RENAME", _) => vec!["rename_column"],
        ("VALIDATE", _) => vec!["validate_constraint"],
        ("ATTACH", _) => vec!["attach_partition"],
        ("DETACH", _) => vec!["detach_partition"],
        _ => Vec::new(),
    }
}

/// An added constraint; `t` starts at its type.
fn constraint(t: &[String]) -> Vec<&'static str> {
    let word = |i: usize| t.get(i).map_or("", String::as_str);
    let after = match word(0) {
        "PRIMARY" => 2,
        "UNIQUE" => 1,
        "EXCLUDE" => return vec!["add_constraint", "build_index"],
        _ => return vec!["add_constraint"],
    };
    // `UNIQUE USING INDEX i` takes an index that is there; `UNIQUE (a) USING INDEX TABLESPACE t` builds one.
    if word(after) == "USING" { vec!["add_constraint"] } else { vec!["add_constraint", "build_index"] }
}

/// Where the tokens for which `is` holds are, outside parentheses and brackets.
fn top_level(t: &[String], is: impl Fn(&str) -> bool) -> Vec<usize> {
    let mut depth = 0_u32;
    let mut out = Vec::new();
    for (i, token) in t.iter().enumerate() {
        match token.as_str() {
            "(" | "[" => depth += 1,
            ")" | "]" => depth = depth.saturating_sub(1),
            w if depth == 0 && is(w) => out.push(i),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(day: u64, hour: u64, minute: u64) -> SystemTime {
        // Day 0 is Sunday 2026-12-20.
        UNIX_EPOCH + Duration::from_secs((20_807 + day) * 86_400 + hour * 3600 + minute * 60)
    }

    fn names(list: &[&str]) -> Option<Vec<String>> {
        Some(list.iter().map(|s| (*s).to_owned()).collect())
    }

    fn violations(rule: StatementRule, sql: &[&str], now: SystemTime) -> Vec<Violation> {
        let policy = StatementPolicy { rules: BTreeMap::from([("r".to_owned(), rule)]) };
        let judged: Vec<_> = sql.iter().map(|sql| Judged { sql, place: "statement", sensitive: false }).collect();
        policy.check_at(&judged, now).expect("valid rule")
    }

    fn denies(kind: &str, sql: &str) -> bool {
        !violations(StatementRule { deny: names(&[kind]), ..StatementRule::default() }, &[sql], at(1, 0, 0)).is_empty()
    }

    #[test]
    fn statements_are_named_by_what_they_do() {
        for (sql, want) in [
            ("CREATE UNIQUE INDEX CONCURRENTLY i ON t (a)", "create_index build_index"),
            ("/* x */ reindex table t", "reindex build_index"),
            ("CREATE TABLE t (index int, a int PRIMARY KEY)", "create_table"),
            ("CREATE OR REPLACE TEMP VIEW v AS SELECT 1", "create_view"),
            ("CREATE TABLE \"index\" (a int)", "create_table"),
            ("DROP MATERIALIZED VIEW v", "drop_materialized_view"),
            ("DROP ROUTINE f", "drop_function|drop_procedure"),
            ("CREATE USER u", "create_role"),
            ("CREATE USER MAPPING FOR u SERVER s", "create_user_mapping"),
            ("CREATE OPERATOR CLASS c FOR TYPE t USING btree AS STORAGE t", "create_operator_class"),
            ("ALTER TABLE t ADD a int, DROP COLUMN b", "alter_table add_column|alter_table drop_column"),
            ("ALTER TABLE IF EXISTS ONLY s.\"T\" ADD COLUMN IF NOT EXISTS a numeric(4,2)", "alter_table add_column"),
            ("ALTER TABLE U&\"t\" DROP b", "alter_table drop_column"),
            ("ALTER TABLE t ADD a int UNIQUE", "alter_table add_column|build_index"),
            ("ALTER TABLE t ADD a int PRIMARY KEY, DROP b", "alter_table add_column|build_index|alter_table drop_column"),
            ("ALTER TABLE t ADD CONSTRAINT k PRIMARY KEY (a)", "alter_table add_constraint|build_index"),
            ("ALTER TABLE t ADD CONSTRAINT k UNIQUE USING INDEX i", "alter_table add_constraint"),
            ("ALTER TABLE t ADD UNIQUE (a) USING INDEX TABLESPACE x", "alter_table add_constraint|build_index"),
            ("ALTER TABLE t ADD EXCLUDE USING gist (a WITH =)", "alter_table add_constraint|build_index"),
            ("ALTER TABLE t ADD exclude int", "alter_table add_column"),
            ("ALTER TABLE t ADD CHECK (a > 0) NOT VALID", "alter_table add_constraint"),
            ("ALTER TABLE t ALTER COLUMN a SET DATA TYPE bigint", "alter_table alter_column alter_column_type"),
            ("ALTER TABLE t ALTER a SET NOT NULL", "alter_table alter_column set_not_null"),
            ("ALTER TABLE t RENAME TO u", "alter_table rename_table"),
            ("ALTER TABLE t RENAME a TO b", "alter_table rename_column"),
            ("ALTER TABLE t ENABLE ROW LEVEL SECURITY", "alter_table"),
            ("ALTER FOREIGN TABLE t DROP COLUMN a", "alter_foreign_table drop_column"),
            ("CREATE SCHEMA s CREATE TABLE t (a int) CREATE INDEX i ON t (a)", "create_schema|create_table|create_index build_index"),
            ("WITH d AS (DELETE FROM t RETURNING *) INSERT INTO u SELECT * FROM d", "insert|delete"),
            ("WITH d AS (SELECT 1) SELECT * INTO t FROM d", "create_table"),
            ("(SELECT 1)", "select"),
            ("SELECT a INTO TEMP t FROM u", "create_table"),
            ("(SELECT 1 INTO t)", "create_table"),
            ("SELECT u.into, 1 AS into, \"INTO\" FROM u", "select"),
            ("DROP OWNED BY r CASCADE", "drop_owned"),
            ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO r", "other"),
            ("ALTER TABLE", "alter_table"),
            ("CREATE", "other"),
            ("", "other"),
        ] {
            let got = classify(sql);
            assert_eq!(got.iter().map(|a| a.join(" ")).collect::<Vec<_>>().join("|"), want, "{sql}");
            let known = kinds();
            assert!(got.iter().flatten().all(|k| known.contains(k)), "{sql}: {got:?}");
        }
    }

    #[test]
    fn deny_finds_any_thing_done_and_allow_covers_every_one() {
        assert!(denies("drop_*", "ALTER TABLE t ADD a int, DROP COLUMN b"));
        assert!(!denies("drop_*", "ALTER TABLE t ADD a int"));
        // Several statements in one item are judged one by one.
        assert!(denies("drop_table", "CREATE TABLE t (a int); DROP TABLE u"));
        let allow = |sql| {
            let rule = StatementRule { allow: names(&["create_*", "add_column"]), ..StatementRule::default() };
            violations(rule, &[sql], at(1, 0, 0))
        };
        assert_eq!(allow("CREATE TABLE t (a int)"), []);
        assert_eq!(allow("ALTER TABLE t ADD a int"), []);
        let v = allow("ALTER TABLE t ADD a int, DROP COLUMN b");
        assert_eq!(v[0].statements, ["statement: drop_column: ALTER TABLE t ADD a int, DROP COLUMN b"]);
        assert_eq!(v[0].message, "only these kinds of statement are allowed: create_*, add_column");
    }

    #[test]
    fn allow_covers_an_index_build_and_what_it_is_part_of() {
        let refused = |kinds: &[&str], sql: &str| {
            let v = violations(StatementRule { allow: names(kinds), ..StatementRule::default() }, &[sql], at(1, 0, 0));
            v.first().map(|v| v.statements[0].split(": ").nth(1).expect("a kind").to_owned())
        };
        let (column, key) = ("ALTER TABLE t ADD COLUMN a int UNIQUE", "ALTER TABLE t ADD PRIMARY KEY (a)");
        let (index, reindex) = ("CREATE INDEX i ON t (a)", "REINDEX TABLE t");
        for (kinds, sql, want) in [
            (&["create_*", "add_column"][..], column, Some("build_index")),
            (&["alter_table"], column, Some("build_index")),
            (&["build_index"], column, Some("add_column")),
            (&["add_column", "build_index"], column, None),
            (&["add_constraint"], key, Some("build_index")),
            (&["build_index"], key, Some("add_constraint")),
            (&["alter_table", "build_index"], key, None),
            (&["add_constraint"], "ALTER TABLE t ADD UNIQUE USING INDEX i", None),
            // Only an index build: either name covers it.
            (&["create_index"], index, None),
            (&["build_index"], index, None),
            (&["reindex"], reindex, None),
            (&["build_index"], reindex, None),
            (&["create_table"], index, Some("build_index")),
        ] {
            assert_eq!(refused(kinds, sql).as_deref(), want, "{kinds:?}: {sql}");
        }
        assert!(denies("build_index", column) && denies("add_column", column));
    }

    #[test]
    fn the_cap_counts_statements_and_zero_is_a_freeze() {
        let cap = |n| StatementRule { max_statements: Some(n), message: Some("split it".into()), ..StatementRule::default() };
        assert_eq!(violations(cap(2), &["SELECT 1", "SELECT 2"], at(1, 0, 0)), []);
        let v = violations(cap(2), &["SELECT 1", "SELECT 2; SELECT 3"], at(1, 0, 0));
        assert_eq!(v[0].to_string(), "refused by policy rule \"r\": split it");
        assert_eq!(violations(cap(0), &[], at(1, 0, 0)), []);
        assert_eq!(violations(cap(0), &["SELECT 1"], at(1, 0, 0)).len(), 1);
    }

    #[test]
    fn windows_and_days_are_utc_and_the_end_is_excluded() {
        let rule = |between: Option<&str>, days: Option<&[&str]>| StatementRule {
            max_statements: Some(0),
            between: between.map(str::to_owned),
            days: days.and_then(names),
            ..StatementRule::default()
        };
        let work = rule(Some("08:00-18:00"), Some(&["mon", "fri"]));
        for (now, want) in [
            (at(1, 8, 0), true),
            (at(1, 17, 59), true),
            (at(1, 18, 0), false),
            (at(1, 7, 59), false),
            (at(5, 12, 0), true),
            (at(2, 12, 0), false),
        ] {
            assert_eq!(work.applies(now), want, "{now:?}");
        }
        // Friday's night ends on Saturday morning.
        let night = rule(Some("22:00-06:00"), Some(&["fri"]));
        for (now, want) in [(at(5, 23, 0), true), (at(6, 5, 59), true), (at(6, 6, 0), false), (at(5, 5, 0), false), (at(6, 23, 0), false)] {
            assert_eq!(night.applies(now), want, "{now:?}");
        }
        assert!(rule(Some("00:00-24:00"), None).applies(at(3, 23, 59)));
        assert!(rule(None, Some(&["sun"])).applies(at(0, 0, 0)));
        assert!(!rule(None, Some(&["sun"])).applies(at(1, 0, 0)));
    }

    #[test]
    fn unusable_rules_are_errors_even_when_nothing_would_run() {
        let bad = |rule: StatementRule| rule.problems().into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(bad(StatementRule::default()), [""]);
        assert_eq!(bad(StatementRule { deny: names(&["do"]), max_statements: Some(1), ..StatementRule::default() }), [""]);
        assert_eq!(bad(StatementRule { deny: names(&["drop_*", "create_indexes"]), ..StatementRule::default() }), ["deny[1]"]);
        assert_eq!(bad(StatementRule { allow: names(&[]), ..StatementRule::default() }), ["allow"]);
        let when = |between: &str, day: &str| {
            bad(StatementRule { max_statements: Some(1), between: Some(between.into()), days: names(&[day]), ..StatementRule::default() })
        };
        assert_eq!(when("08:00-24:00", "mon"), [""; 0]);
        for between in ["8:00-18:00", "08:00", "08:00-08:00", "24:00-01:00", "08:60-09:00", "08:00-24:01", "+8:00-09:00"] {
            assert_eq!(when(between, "mon"), ["between"], "{between}");
        }
        assert_eq!(when("08:00-18:00", "Monday"), ["days[0]"]);
        let policy = StatementPolicy { rules: BTreeMap::from([("r".to_owned(), StatementRule::default())]) };
        let err = policy.check_at(&[], at(0, 0, 0)).expect_err("no condition");
        assert_eq!(err.to_string(), "policy rule \"r\": rule: expected exactly one of `deny`, `allow` and `max_statements`");
    }

    #[test]
    fn a_violation_lists_a_few_statements_and_never_a_sensitive_one() {
        let policy = StatementPolicy {
            rules: BTreeMap::from([("r".to_owned(), StatementRule { deny: names(&["*_role"]), ..StatementRule::default() })]),
        };
        let secret = Judged { sql: "CREATE ROLE a PASSWORD 'hunter2'", place: "1_a.sql:2", sensitive: true };
        let v = policy.check_at(&[secret; 7], at(0, 0, 0)).expect("valid");
        assert_eq!((v[0].statements.len(), v[0].more), (5, 2));
        let text = v[0].to_string();
        assert!(!text.contains("hunter2") && text.contains("1_a.sql:2: create_role: <sensitive statement>"), "{text}");
        assert!(text.ends_with("\n  and 2 more"), "{text}");
    }
}
