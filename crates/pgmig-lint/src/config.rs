//! Rule configuration: level, force and per-rule options (such as a `naming/*` pattern), per
//! rule name or pattern.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// How badly a rule's finding counts. `Off` produces no findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warn,
    Off,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Off => "off",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown lint level {0:?} (expected \"error\", \"warn\" or \"off\")")]
pub struct ParseLevelError(pub String);

impl FromStr for Level {
    type Err = ParseLevelError;
    fn from_str(s: &str) -> Result<Level, ParseLevelError> {
        match s {
            "error" => Ok(Level::Error),
            "warn" => Ok(Level::Warn),
            "off" => Ok(Level::Off),
            _ => Err(ParseLevelError(s.to_owned())),
        }
    }
}

/// One rule's configured level (`None` keeps the rule's own default), whether
/// `-- pgmig:nolint` may suppress it, and its `pattern` option (the name glob for `naming/*`
/// rules; unused by other rules).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleConfig {
    pub level: Option<Level>,
    pub force: bool,
    pub pattern: Option<String>,
}

impl RuleConfig {
    pub fn new(level: Level) -> RuleConfig {
        RuleConfig { level: Some(level), force: false, pattern: None }
    }

    pub fn forced(mut self) -> RuleConfig {
        self.force = true;
        self
    }

    pub fn with_pattern(mut self, pattern: impl Into<String>) -> RuleConfig {
        self.pattern = Some(pattern.into());
        self
    }
}

/// The `[lint.rules]` settings: keyed by rule name (`category/name`) or pattern
/// (`category/*`, a bare `category`, `*/name`, `*/*`, `*`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LintConfig {
    pub rules: BTreeMap<String, RuleConfig>,
}

impl LintConfig {
    pub fn set(&mut self, rule: impl Into<String>, config: RuleConfig) {
        self.rules.insert(rule.into(), config);
    }

    /// Refuse a registry (`rules`, by name) with a rule twice, and a configured name or pattern
    /// that matches no rule (a typo must not silence a rule unnoticed). `migrate lint` and `schema
    /// lint` share one configuration, so the built-in rules of both are known to either.
    pub(crate) fn validate(&self, rules: &[&str]) -> crate::Result<()> {
        if let Some(name) = crate::duplicate(rules.iter().copied()) {
            return Err(crate::Error::DuplicateRule { name });
        }
        let (migrate, schema) = (crate::default_rules(), crate::default_schema_rules());
        let mut known = rules.to_vec();
        for name in migrate.iter().map(|r| r.name()).chain(schema.iter().map(|r| r.name())) {
            if !known.contains(&name) {
                known.push(name);
            }
        }
        for name in self.rules.keys() {
            if !known.iter().any(|r| rule_matches(name, r)) {
                return Err(crate::Error::UnknownRule { name: name.clone(), known: known.join(", ") });
            }
        }
        Ok(())
    }

    /// The level and force in effect for `rule`: the exact key wins, then `category/*`,
    /// the bare category (its shorthand, so it ranks just below it), `*/name`, `*/*` and
    /// `*`; absent that, the rule's default level and no force. A configured entry with no
    /// level keeps the default level.
    pub(crate) fn effective(&self, rule: &str, default: Level) -> Effective<'_> {
        let (category, name) = rule.split_once('/').unwrap_or((rule, ""));
        let candidates =
            [rule.to_owned(), format!("{category}/*"), category.to_owned(), format!("*/{name}"), "*/*".to_owned(), "*".to_owned()];
        let config = candidates.iter().find_map(|key| self.rules.get(key));
        Effective {
            level: config.and_then(|c| c.level).unwrap_or(default),
            force: config.is_some_and(|c| c.force),
            pattern: config.and_then(|c| c.pattern.as_deref()),
        }
    }
}

/// A rule's level, force and pattern option once the config file has had its say.
pub(crate) struct Effective<'a> {
    pub level: Level,
    pub force: bool,
    pub pattern: Option<&'a str>,
}

/// Whether `pattern` names `rule` (`category/name`): exact, `*` for a whole part
/// or a whole name, or a bare category meaning every rule in it.
pub(crate) fn rule_matches(pattern: &str, rule: &str) -> bool {
    if pattern == "*" || pattern == rule {
        return true;
    }
    let Some((category, name)) = rule.split_once('/') else { return false };
    match pattern.split_once('/') {
        None => pattern == category,
        Some((pc, pn)) => (pc == "*" || pc == category) && (pn == "*" || pn == name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_rules() {
        for (pattern, rule, want) in [
            ("*", "a/b", true),
            ("a/b", "a/b", true),
            ("a/b", "a/c", false),
            ("a/*", "a/b", true),
            ("a/*", "b/b", false),
            ("*/b", "a/b", true),
            ("*/*", "a/b", true),
            ("a", "a/b", true),
            ("a", "b/a", false),
            ("a/b/c", "a/b", false),
        ] {
            assert_eq!(rule_matches(pattern, rule), want, "{pattern} vs {rule}");
        }
    }

    #[test]
    fn the_exact_key_wins_over_patterns() {
        let mut config = LintConfig::default();
        config.set("*", RuleConfig::new(Level::Off));
        config.set("a/*", RuleConfig::new(Level::Warn).forced());
        config.set("a/b", RuleConfig::new(Level::Error));
        let e = config.effective("a/b", Level::Warn);
        assert_eq!((e.level, e.force), (Level::Error, false));
        let e = config.effective("a/c", Level::Error);
        assert_eq!((e.level, e.force), (Level::Warn, true));
        let e = config.effective("z/b", Level::Error);
        assert_eq!((e.level, e.force), (Level::Off, false));
        let empty = LintConfig::default();
        let e = empty.effective("z/b", Level::Warn);
        assert_eq!((e.level, e.force), (Level::Warn, false));
        // A force-only entry keeps the rule's default level.
        let mut config = LintConfig::default();
        config.set("a/b", RuleConfig { level: None, force: true, pattern: None });
        let e = config.effective("a/b", Level::Error);
        assert_eq!((e.level, e.force), (Level::Error, true));
    }

    #[test]
    fn a_bare_category_ranks_with_category_star_below_the_exact_key() {
        // `a/*` wins over the bare category (its shorthand), which wins over `*/b`.
        let mut config = LintConfig::default();
        config.set("a", RuleConfig::new(Level::Off));
        config.set("a/*", RuleConfig::new(Level::Error));
        config.set("*/b", RuleConfig::new(Level::Warn));
        assert_eq!(config.effective("a/b", Level::Warn).level, Level::Error);
        config.rules.remove("a/*");
        assert_eq!(config.effective("a/b", Level::Warn).level, Level::Off);
        config.rules.remove("a");
        assert_eq!(config.effective("a/b", Level::Warn).level, Level::Warn);
        // Force comes from the winning entry alone.
        let mut config = LintConfig::default();
        config.set("a", RuleConfig { level: None, force: true, pattern: None });
        let e = config.effective("a/b", Level::Error);
        assert_eq!((e.level, e.force), (Level::Error, true));
    }

    #[test]
    fn the_pattern_comes_from_the_winning_entry() {
        let mut config = LintConfig::default();
        config.set("naming/*", RuleConfig::new(Level::Warn).with_pattern("*_*"));
        config.set("naming/table", RuleConfig::new(Level::Error).with_pattern("[a-z][a-z0-9_]*"));
        assert_eq!(config.effective("naming/table", Level::Warn).pattern, Some("[a-z][a-z0-9_]*"));
        assert_eq!(config.effective("naming/column", Level::Warn).pattern, Some("*_*"));
        assert_eq!(config.effective("destructive/drop-table", Level::Error).pattern, None);
        let mut config = LintConfig::default();
        config.set("naming/table", RuleConfig { level: None, force: true, pattern: None });
        assert_eq!(config.effective("naming/table", Level::Warn).pattern, None);
    }

    #[test]
    fn levels_parse_and_print() {
        for (text, level) in [("error", Level::Error), ("warn", Level::Warn), ("off", Level::Off)] {
            assert_eq!(text.parse::<Level>().expect("level"), level);
            assert_eq!(level.to_string(), text);
        }
        assert_eq!(
            "warning".parse::<Level>().expect_err("bad").to_string(),
            "unknown lint level \"warning\" (expected \"error\", \"warn\" or \"off\")"
        );
    }
}
