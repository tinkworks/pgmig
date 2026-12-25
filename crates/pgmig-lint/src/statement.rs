//! `statement/*`: rules a configuration defines over the statements themselves.
//!
//! These look at the text of a statement, not at what it changed: [`pgmig_sql::one_line`] of it,
//! without regard to letter case, matched as a whole by globs (see `pattern`).

use crate::{Rule, StatementContext, pattern};

/// What a `statement/<name>` rule refuses. Every list holds patterns over a whole statement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatementRule {
    /// A statement matching one of these is refused, unless `allow` matches it too.
    pub deny: Vec<String>,
    /// Without `deny`: a statement matching none of these is refused.
    pub allow: Vec<String>,
    /// A refused statement is fine after a statement of the same file that matches one of these.
    pub unless_before: Vec<String>,
    /// A refused statement is fine before a statement of the same file that matches one of these.
    pub unless_after: Vec<String>,
    /// The finding's message, in place of the one that names the patterns.
    pub message: Option<String>,
}

pub(crate) const UNDEFINED: &str = "a statement rule needs `deny` or `allow` patterns";

/// Whether `name` can only be that of a rule a configuration defines: `statement/<name>`.
pub(crate) fn is_rule_name(name: &str) -> bool {
    name.strip_prefix("statement/").is_some_and(|name| !name.is_empty() && name != "*")
}

pub(crate) fn validate(name: &str, rule: &StatementRule) -> crate::Result<()> {
    let message = if !is_rule_name(name) {
        "only a rule named `statement/<name>` takes `deny`, `allow`, `unless_before`, `unless_after` and `message`"
    } else if rule.deny.is_empty() && rule.allow.is_empty() {
        UNDEFINED
    } else {
        return Ok(());
    };
    Err(crate::Error::StatementRule { name: name.to_owned(), message })
}

/// A [`StatementRule`] ready to run.
pub(crate) struct NamedStatementRule {
    name: String,
    deny: Patterns,
    allow: Patterns,
    unless_before: Patterns,
    unless_after: Patterns,
    message: Option<String>,
}

impl NamedStatementRule {
    pub fn new(name: &str, rule: &StatementRule) -> NamedStatementRule {
        NamedStatementRule {
            name: name.to_owned(),
            deny: Patterns::new(&rule.deny),
            allow: Patterns::new(&rule.allow),
            unless_before: Patterns::new(&rule.unless_before),
            unless_after: Patterns::new(&rule.unless_after),
            message: rule.message.clone(),
        }
    }

    /// Why `statement` is refused, whatever its neighbors are.
    fn refusal(&self, statement: &pgmig_sql::Statement) -> Option<String> {
        let text = fold(&pgmig_sql::one_line(&statement.sql));
        let allowed = self.allow.find(&text).is_some();
        if self.deny.0.is_empty() {
            return (!allowed).then(|| "the statement matches none of the allowed patterns".to_owned());
        }
        let denied = self.deny.find(&text).filter(|_| !allowed)?;
        Some(format!("the statement matches the denied pattern {denied:?}"))
    }
}

impl Rule for NamedStatementRule {
    fn name(&self) -> &str {
        &self.name
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let Some(mut message) = self.refusal(ctx.statement) else { return Vec::new() };
        let (earlier, rest) = ctx.statements.split_at(ctx.index);
        for (unless, neighbors, side) in [(&self.unless_before, earlier, "earlier"), (&self.unless_after, &rest[1..], "later")] {
            if neighbors.iter().any(|s| unless.find(&fold(&pgmig_sql::one_line(&s.sql))).is_some()) {
                return Vec::new();
            }
            if !unless.0.is_empty() {
                message.push_str(&format!(", and no {side} statement of the file matches {}", unless.list()));
            }
        }
        vec![self.message.clone().unwrap_or(message)]
    }
}

/// Patterns as written, and as they are matched.
struct Patterns(Vec<(String, String)>);

impl Patterns {
    fn new(patterns: &[String]) -> Patterns {
        let folded = |p: &str| fold(&p.split_whitespace().collect::<Vec<_>>().join(" "));
        Patterns(patterns.iter().map(|p| (p.clone(), folded(p))).collect())
    }

    /// The first pattern that matches `text`.
    fn find(&self, text: &str) -> Option<&str> {
        self.0.iter().find(|(_, folded)| pattern::matches(folded, text)).map(|(written, _)| written.as_str())
    }

    fn list(&self) -> String {
        self.0.iter().map(|(written, _)| format!("{written:?}")).collect::<Vec<_>>().join(" or ")
    }
}

fn fold(text: &str) -> String {
    text.to_lowercase()
}
