//! Project configuration: `pgmig.toml`.
//!
//! Every key is named after the command-line flag it stands for, so a flag and its key never
//! disagree about what they mean:
//!
//! | key | flag | type |
//! |---|---|---|
//! | `url` | `--url` (the target database) | string |
//! | `shadow` | `--shadow` | string |
//! | `from` | `--from` | string, or array of strings (sources to merge, in order) |
//! | `to` | `--to`; also the `SOURCE` of `schema inspect` and `schema validate` | string, or array of strings (sources to merge, in order) |
//! | `include` | `--include` | array of strings |
//! | `exclude` | `--exclude` | array of strings |
//! | `schema` | `--schema` (manage only this schema's objects) | string |
//! | `format` | `--format` | `"text"` or `"json"` |
//! | `migrations.dir` | `--dir` | string |
//! | `migrations.revisions_schema` | (none) the schema of the revisions table, never managed | string |
//! | `migrations.tx_mode` | `--tx-mode` | `"file"`, `"all"` or `"none"` |
//! | `migrations.exec_order` | `--exec-order` | `"linear"`, `"linear-skip"` or `"non-linear"` |
//! | `migrations.lock_name` | `--lock-name` | string |
//! | `migrations.lock_mode` | `--lock-mode` | `"pgmig"` (default) or `"golang-migrate"` |
//! | `migrations.lock_timeout` | `--lock-timeout` | duration: `"500ms"`, `"10s"`, `"2m"`, `"0"` ([`parse_duration_ms`]) |
//! | `migrations.before_sql` | `--before-sql` | string |
//! | `migrations.after_sql` | `--after-sql` | string |
//! | `diff.skip` | `--skip` | array of kinds of change (`"drop_table"`, ...; [`pgmig_diff::ChangeKind`]) |
//! | `diff.verify` | `--verify` (`schema apply`, `migrate diff`) | boolean |
//! | `diff.concurrent_indexes` | `--concurrent-indexes` | boolean |
//! | `diff.if_exists` | `--if-exists` | boolean |
//! | `diff.cascade` | `--cascade` | boolean |
//! | `drift.webhook` | `--webhook` (`drift check`) | string |
//! | `lint.rules.<rule>` | (none) a lint rule's level (`lint`, below) | `"error"`, `"warn"` or `"off"`, or `{ level = ..., force = ..., pattern = ... }`, or a `statement/*` rule (below) |
//! | `policy.rules.<name>` | (none) a rule over the statements about to run ([`pgmig_plan::statement_rules`]) | a table of `deny`, `allow` or `max_statements`, with `between`, `days` and `message`; or `"off"` |
//!
//! Policy rules, under `[policy.rules.<name>]`, are checked before `schema apply`, `schema clean`,
//! `migrate apply` and `migrate down` run anything. An environment's rule replaces the top level's rule
//! of the same name whole (`"off"` turns it off there); rules it does not name stay in force.
//!
//! Lint rules are configured under `[lint.rules]`, one key per rule name or pattern
//! (`"destructive/drop-table"`, `"lock/*"`, a bare `"destructive"`, `"*"`): a string is the
//! rule's level, and a table may give `level` (the same three strings; absent keeps the rule's
//! own level), `force` (a boolean: the rule cannot be suppressed with `-- pgmig:nolint`) and
//! `pattern` (a string: the name glob for `naming/*` rules, consumed by `pgmig-lint`). A table named
//! `"statement/<name>"` defines a rule over statements, with `deny`, `allow`, `unless_before` and
//! `unless_after` (each a pattern or an array of them) and `message`. An environment's
//! `[lint.rules]` overrides the top level rule by rule; rules it does not name keep the top
//! level's setting. Whether a configured name matches a rule is checked when linting runs
//! (the catalogue lives in `pgmig-lint`), not here.
//!
//! `[[rollout.stages]]` (top level only; `--rollout` of `migrate apply`) lists the stages of a rollout
//! in order: each a `name` and `envs`, the environments whose databases it migrates. An environment is
//! in one stage at most and has a `url` of its own.
//!
//! Top-level keys apply everywhere; an `[env.<name>]` section overrides them key by key (an array
//! replaces the one below it, it does not extend it). [`Config::resolve`] applies the precedence
//! below the command line (`[env.<name>]` over top level); the caller puts its flags on top and
//! its built-in defaults underneath. Any other key is an error naming its path
//! (`env.prod.urll`).
//!
//! `${NAME}` in a string value is replaced by a `--var NAME=value`, or else by the environment
//! variable `NAME` ([`Vars`]); an undefined name is an error naming the key. `$${` is a literal
//! `${`, and a `$` not followed by `{` is itself. Placeholders are checked for syntax in every
//! section when the file is parsed, but only the values in use (the top level and the selected
//! environment) are interpolated, so an environment's variables need only be set when it is
//! selected.
//!
//! Values may hold secrets (a password in a URL): errors name keys and variables, never values.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use pgmig_plan::StatementRule;

/// The file looked for in the current directory when no path is given.
pub const FILE_NAME: &str = "pgmig.toml";

/// One level of settings (the top level or an environment), or the merged result. Its `Debug`
/// redacts passwords in the values that may be connection strings.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub url: Option<String>,
    pub shadow: Option<String>,
    /// The sources of `from`: one for a string, those of an array (never empty) in order.
    pub from: Option<Vec<String>>,
    /// The sources of `to`, like `from`.
    pub to: Option<Vec<String>>,
    pub include: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
    pub schema: Option<String>,
    /// `"text"` or `"json"` (checked when parsed).
    pub format: Option<String>,
    pub migrations_dir: Option<String>,
    /// `[migrations] revisions_schema`: where the revisions table lives (pgmig's default is `pgmig`).
    pub migrations_revisions_schema: Option<String>,
    /// `[migrations] tx_mode` (checked when parsed).
    pub migrations_tx_mode: Option<String>,
    /// `[migrations] exec_order` (checked when parsed).
    pub migrations_exec_order: Option<String>,
    pub migrations_lock_name: Option<String>,
    /// `[migrations] lock_mode` (checked when parsed).
    pub migrations_lock_mode: Option<String>,
    /// `[migrations] lock_timeout`, as written (checked when parsed; see [`parse_duration_ms`]).
    pub migrations_lock_timeout: Option<String>,
    pub migrations_before_sql: Option<String>,
    pub migrations_after_sql: Option<String>,
    /// `[diff] skip`: kinds of change never planned (each checked to be a kind when parsed).
    pub diff_skip: Option<Vec<String>>,
    /// `[diff] verify`: check plans in a shadow database before applying or writing them.
    pub diff_verify: Option<bool>,
    /// `[diff] concurrent_indexes`: create and drop indexes `CONCURRENTLY`.
    pub diff_concurrent_indexes: Option<bool>,
    /// `[diff] if_exists`: `IF [NOT] EXISTS` on generated statements.
    pub diff_if_exists: Option<bool>,
    /// `[diff] cascade`: `CASCADE` on generated drops.
    pub diff_cascade: Option<bool>,
    /// `[drift] webhook`: where `drift check` posts its report when the database drifted.
    pub drift_webhook: Option<String>,
    /// `[lint.rules]`: a lint rule's level and force, by rule name or pattern (`"lock/*"`).
    /// Merged per rule between the top level and an environment when resolved.
    pub lint_rules: Option<BTreeMap<String, LintRuleSetting>>,
    /// `[policy.rules]`: rules over the statements about to run, by name; `None` is `"off"`. Merged
    /// per rule between the top level and an environment when resolved, without those that are off.
    pub policy_rules: Option<BTreeMap<String, Option<StatementRule>>>,
}

/// One `[lint.rules]` entry: a level (`"error"`, `"warn"` or `"off"`; checked when parsed and
/// again once interpolated), whether the rule cannot be suppressed (`force`), and the rule's
/// `pattern` option (a `naming/*` name glob, opaque to this crate).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LintRuleSetting {
    pub level: Option<String>,
    pub force: Option<bool>,
    pub pattern: Option<String>,
    /// What a `statement/*` rule refuses (opaque to this crate).
    pub statement: LintStatementSetting,
}

/// The options that define a `statement/*` lint rule, consumed by `pgmig-lint`: patterns over
/// statements, and the message of a finding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LintStatementSetting {
    pub deny: Option<Vec<String>>,
    pub allow: Option<Vec<String>>,
    pub unless_before: Option<Vec<String>>,
    pub unless_after: Option<Vec<String>>,
    pub message: Option<String>,
}

impl LintStatementSetting {
    fn patterns_mut(&mut self) -> [(&'static str, &mut Option<Vec<String>>); 4] {
        [
            ("deny", &mut self.deny),
            ("allow", &mut self.allow),
            ("unless_before", &mut self.unless_before),
            ("unless_after", &mut self.unless_after),
        ]
    }

    /// The setting with its placeholders replaced.
    fn interpolated(&self, path: &str, lookup: &dyn Fn(&str) -> Option<String>, problems: &mut Vec<Problem>) -> LintStatementSetting {
        let mut setting = self.clone();
        for (key, patterns) in setting.patterns_mut() {
            for v in patterns.iter_mut().flatten() {
                interpolate_in_place(v, &format!("{path}.{key}"), lookup, problems);
            }
        }
        if let Some(v) = &mut setting.message {
            interpolate_in_place(v, &format!("{path}.message"), lookup, problems);
        }
        setting
    }
}

fn interpolate_in_place(v: &mut String, path: &str, lookup: &dyn Fn(&str) -> Option<String>, problems: &mut Vec<Problem>) {
    match interpolate(v, path, lookup) {
        Ok(replaced) => *v = replaced,
        Err(p) => problems.push(p),
    }
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = |v: &Option<String>| v.as_deref().map(redact);
        let sources = |v: &Option<Vec<String>>| v.as_ref().map(|v| v.iter().map(|s| redact_source(s)).collect::<Vec<_>>());
        f.debug_struct("Settings")
            .field("url", &r(&self.url))
            .field("shadow", &r(&self.shadow))
            .field("from", &sources(&self.from))
            .field("to", &sources(&self.to))
            .field("include", &self.include)
            .field("exclude", &self.exclude)
            .field("schema", &self.schema)
            .field("format", &self.format)
            .field("migrations_dir", &self.migrations_dir.as_deref().map(redact_dir))
            .field("migrations_revisions_schema", &self.migrations_revisions_schema)
            .field("migrations_tx_mode", &self.migrations_tx_mode)
            .field("migrations_exec_order", &self.migrations_exec_order)
            .field("migrations_lock_name", &self.migrations_lock_name)
            .field("migrations_lock_mode", &self.migrations_lock_mode)
            .field("migrations_lock_timeout", &self.migrations_lock_timeout)
            .field("migrations_before_sql", &self.migrations_before_sql)
            .field("migrations_after_sql", &self.migrations_after_sql)
            .field("diff_skip", &self.diff_skip)
            .field("diff_verify", &self.diff_verify)
            .field("diff_concurrent_indexes", &self.diff_concurrent_indexes)
            .field("diff_if_exists", &self.diff_if_exists)
            .field("diff_cascade", &self.diff_cascade)
            // The whole URL may be a secret.
            .field("drift_webhook", &self.drift_webhook.as_ref().map(|_| "***"))
            .field("lint_rules", &self.lint_rules)
            .field("policy_rules", &self.policy_rules)
            .finish()
    }
}

/// A parsed `pgmig.toml`: values not yet interpolated. `Debug` is safe to print: [`Settings`]
/// redacts its connection strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub path: PathBuf,
    pub top: Settings,
    pub envs: BTreeMap<String, Settings>,
    /// `[[rollout.stages]]`, in order; empty when there is none.
    pub rollout: Vec<RolloutStage>,
}

/// One `[[rollout.stages]]` entry: the environments whose databases are migrated before the next
/// stage starts. Each is defined, has a `url` of its own and is in no other stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutStage {
    pub name: String,
    pub envs: Vec<String>,
}

/// One thing wrong with a file. `key` is the dotted path of the offending key, when there is one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Problem {
    pub key: Option<String>,
    pub message: String,
    /// 1-based position in the file, for syntax errors.
    pub line: Option<u32>,
    pub col: Option<u32>,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let (Some(line), Some(col)) = (self.line, self.col) {
            write!(f, "{line}:{col}: ")?;
        }
        if let Some(key) = &self.key {
            write!(f, "{key}: ")?;
        }
        f.write_str(&self.message)
    }
}

impl Problem {
    /// `pgmig.toml:2:5: message` or `pgmig.toml: key: message`.
    pub fn in_file(&self, path: &Path) -> String {
        let sep = if self.line.is_some() { "" } else { " " };
        format!("{}:{sep}{self}", path.display())
    }

    fn key(key: &str, message: impl Into<String>) -> Problem {
        Problem { key: Some(key.to_owned()), message: message.into(), line: None, col: None }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    /// Everything wrong with the file, in key order.
    #[error("{}", render(path, problems))]
    Invalid { path: PathBuf, problems: Vec<Problem> },
    /// A `--var` argument without `=`. Its text is not kept: it may be a secret.
    #[error("--var expects NAME=VALUE")]
    VarSyntax,
    /// A `--var NAME=value` whose name is not valid.
    #[error("--var {name:?}: expected NAME=value, NAME made of letters, digits and `_`, not starting with a digit")]
    Var { name: String },
}

fn render(path: &Path, problems: &[Problem]) -> String {
    let lines: Vec<String> = problems.iter().map(|p| p.in_file(path)).collect();
    lines.join("\n")
}

/// Where `${NAME}` placeholders get their values: `--var` first, then (unless disabled) the
/// process environment. `Debug` shows the names only.
#[derive(Clone)]
pub struct Vars {
    vars: BTreeMap<String, String>,
    environment: bool,
}

impl fmt::Debug for Vars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vars").field("names", &self.vars.keys().collect::<Vec<_>>()).field("environment", &self.environment).finish()
    }
}

impl Default for Vars {
    fn default() -> Vars {
        Vars { vars: BTreeMap::new(), environment: true }
    }
}

impl Vars {
    /// From `--var NAME=value` arguments, falling back to the environment.
    pub fn from_args<S: AsRef<str>>(args: &[S]) -> Result<Vars, ConfigError> {
        parse_vars(args).map(Vars::new)
    }

    /// These values, falling back to the environment.
    pub fn new(vars: BTreeMap<String, String>) -> Vars {
        Vars { vars, environment: true }
    }

    /// Only these values; the environment is not consulted.
    pub fn only(vars: BTreeMap<String, String>) -> Vars {
        Vars { vars, environment: false }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        match self.vars.get(name) {
            Some(v) => Some(v.clone()),
            None if self.environment => std::env::var(name).ok(),
            None => None,
        }
    }
}

/// Parses `--var NAME=value` arguments (a later one wins).
pub fn parse_vars<S: AsRef<str>>(args: &[S]) -> Result<BTreeMap<String, String>, ConfigError> {
    let mut vars = BTreeMap::new();
    for arg in args {
        let arg = arg.as_ref();
        // Only the name goes into the error, and without `=` nothing: the value may be a secret.
        let Some((name, value)) = arg.split_once('=') else {
            return Err(ConfigError::VarSyntax);
        };
        if !valid_name(name) {
            return Err(ConfigError::Var { name: name.to_owned() });
        }
        vars.insert(name.to_owned(), value.to_owned());
    }
    Ok(vars)
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Replaces `${NAME}` placeholders; `$${` is a literal `${`. `key` names the value in errors.
fn interpolate(s: &str, key: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String, Problem> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some(after) = rest.strip_prefix("$${") {
            out.push_str("${");
            rest = after;
        } else if let Some(after) = rest.strip_prefix("${") {
            let Some(end) = after.find('}') else {
                return Err(Problem::key(key, "unterminated `${` (write `$${` for a literal `${`)"));
            };
            let name = &after[..end];
            if !valid_name(name) {
                return Err(Problem::key(key, "invalid variable name in `${...}`: use letters, digits and `_`, not starting with a digit"));
            }
            match lookup(name) {
                Some(value) => out.push_str(&value),
                None => {
                    return Err(Problem::key(
                        key,
                        format!("undefined variable `{name}` (set it in the environment or pass --var {name}=...)"),
                    ));
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push('$');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Writes a key the way TOML would need it in a dotted path.
fn key_segment(key: &str) -> String {
    if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        key.to_owned()
    } else {
        format!("{key:?}")
    }
}

fn join(prefix: &str, key: &str) -> String {
    if prefix.is_empty() { key_segment(key) } else { format!("{prefix}.{}", key_segment(key)) }
}

const SETTING_KEYS: &[&str] =
    &["url", "shadow", "from", "to", "include", "exclude", "schema", "format", "migrations", "diff", "drift", "lint", "policy"];

/// Reads one level's settings from `table`, recording what is wrong. `top` allows `env`.
fn settings(table: &toml::Table, prefix: &str, problems: &mut Vec<Problem>) -> Settings {
    let mut s = Settings::default();
    for (key, value) in table {
        let path = join(prefix, key);
        let string = |problems: &mut Vec<Problem>| match value {
            toml::Value::String(v) => {
                // Syntax only: values are looked up when the level is in use.
                if let Err(p) = interpolate(v, &path, &|_| Some(String::new())) {
                    problems.push(p);
                }
                Some(v.clone())
            }
            _ => {
                problems.push(Problem::key(&path, "expected a string"));
                None
            }
        };
        let strings = |problems: &mut Vec<Problem>| match value {
            toml::Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (i, item) in items.iter().enumerate() {
                    match item {
                        toml::Value::String(v) => {
                            if let Err(p) = interpolate(v, &format!("{path}[{i}]"), &|_| Some(String::new())) {
                                problems.push(p);
                            }
                            out.push(v.clone());
                        }
                        _ => problems.push(Problem::key(&format!("{path}[{i}]"), "expected a string")),
                    }
                }
                Some(out)
            }
            _ => {
                problems.push(Problem::key(&path, "expected an array of strings"));
                None
            }
        };
        match key.as_str() {
            "url" => s.url = string(problems),
            "shadow" => s.shadow = string(problems),
            "from" => s.from = sources_setting(value, &path, problems),
            "to" => s.to = sources_setting(value, &path, problems),
            "schema" => s.schema = string(problems),
            "include" => s.include = strings(problems),
            "exclude" => s.exclude = strings(problems),
            "format" => {
                s.format = string(problems);
                // A value with a placeholder is checked once interpolated.
                if s.format.as_deref().is_some_and(|f| !f.contains('$') && f != "text" && f != "json") {
                    problems.push(Problem::key(&path, "expected \"text\" or \"json\""));
                    s.format = None;
                }
            }
            "migrations" => match value {
                toml::Value::Table(m) => {
                    for (k, v) in m {
                        let path = join(&path, k);
                        let Some(slot) = migrations_slot(&mut s, k) else {
                            let keys = MIGRATIONS_KEYS.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ");
                            problems.push(Problem::key(&path, format!("unknown key (expected one of {keys})")));
                            continue;
                        };
                        let toml::Value::String(v) = v else {
                            problems.push(Problem::key(&path, "expected a string"));
                            continue;
                        };
                        if let Err(p) = interpolate(v, &path, &|_| Some(String::new())) {
                            problems.push(p);
                        }
                        // A value with a placeholder is checked once interpolated.
                        match check_migrations_value(k, v).filter(|_| !v.contains('$')) {
                            Some(message) => problems.push(Problem::key(&path, message)),
                            None => *slot = Some(v.clone()),
                        }
                    }
                }
                _ => problems.push(Problem::key(&path, "expected a table")),
            },
            "diff" => match value {
                toml::Value::Table(d) => {
                    for (k, v) in d {
                        let path = join(&path, k);
                        if matches!(k.as_str(), "verify" | "concurrent_indexes" | "if_exists" | "cascade") {
                            match (v, k.as_str()) {
                                (toml::Value::Boolean(b), "verify") => s.diff_verify = Some(*b),
                                (toml::Value::Boolean(b), "concurrent_indexes") => s.diff_concurrent_indexes = Some(*b),
                                (toml::Value::Boolean(b), "if_exists") => s.diff_if_exists = Some(*b),
                                (toml::Value::Boolean(b), _) => s.diff_cascade = Some(*b),
                                _ => problems.push(Problem::key(&path, "expected a boolean")),
                            }
                            continue;
                        }
                        if k != "skip" {
                            problems.push(Problem::key(
                                &path,
                                "unknown key (expected `skip`, `verify`, `concurrent_indexes`, `if_exists` or `cascade`)",
                            ));
                            continue;
                        }
                        let toml::Value::Array(items) = v else {
                            problems.push(Problem::key(&path, "expected an array of kinds of change"));
                            continue;
                        };
                        let mut kinds = Vec::with_capacity(items.len());
                        for (i, item) in items.iter().enumerate() {
                            let path = format!("{path}[{i}]");
                            let toml::Value::String(item) = item else {
                                problems.push(Problem::key(&path, "expected a string"));
                                continue;
                            };
                            if let Err(p) = interpolate(item, &path, &|_| Some(String::new())) {
                                problems.push(p);
                            }
                            // A value with a placeholder is checked once interpolated.
                            match check_kind(item).filter(|_| !item.contains('$')) {
                                Some(message) => problems.push(Problem::key(&path, message)),
                                None => kinds.push(item.clone()),
                            }
                        }
                        s.diff_skip = Some(kinds);
                    }
                }
                _ => problems.push(Problem::key(&path, "expected a table")),
            },
            "drift" => s.drift_webhook = drift_settings(value, &path, problems),
            "lint" => s.lint_rules = lint_settings(value, &path, problems),
            "policy" => s.policy_rules = policy_settings(value, &path, problems),
            "env" | "rollout" if prefix.is_empty() => {} // handled by the caller
            _ => problems.push(Problem::key(&path, unknown_key_message(prefix.is_empty()))),
        }
    }
    s
}

/// Parses `from` or `to`: a source, or an array of sources to merge.
fn sources_setting(value: &toml::Value, path: &str, problems: &mut Vec<Problem>) -> Option<Vec<String>> {
    let items = match value {
        toml::Value::String(_) => std::slice::from_ref(value),
        toml::Value::Array(items) if !items.is_empty() => items,
        toml::Value::Array(_) => {
            problems.push(Problem::key(path, "expected at least one source"));
            return None;
        }
        _ => {
            problems.push(Problem::key(path, "expected a string or an array of strings"));
            return None;
        }
    };
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let path = source_path(path, i, items.len());
        match item {
            toml::Value::String(v) => {
                if let Err(p) = interpolate(v, &path, &|_| Some(String::new())) {
                    problems.push(p);
                }
                out.push(v.clone());
            }
            _ => problems.push(Problem::key(&path, "expected a string")),
        }
    }
    Some(out)
}

/// The key of source `i` of `n` in `path`: a single one is the key itself, as when written as a string.
fn source_path(path: &str, i: usize, n: usize) -> String {
    if n == 1 { path.to_owned() } else { format!("{path}[{i}]") }
}

/// Parses `[drift]`: only `webhook` is known, a string.
fn drift_settings(value: &toml::Value, base: &str, problems: &mut Vec<Problem>) -> Option<String> {
    let toml::Value::Table(d) = value else {
        problems.push(Problem::key(base, "expected a table"));
        return None;
    };
    let mut webhook = None;
    for (k, v) in d {
        let path = join(base, k);
        match (k.as_str(), v) {
            ("webhook", toml::Value::String(v)) => {
                problems.extend(interpolate(v, &path, &|_| Some(String::new())).err());
                webhook = Some(v.clone());
            }
            ("webhook", _) => problems.push(Problem::key(&path, "expected a string")),
            _ => problems.push(Problem::key(&path, "unknown key (expected `webhook`)")),
        }
    }
    webhook
}

/// Parses `[lint]`: only `rules` is known, a table of rule name/pattern entries.
fn lint_settings(value: &toml::Value, base: &str, problems: &mut Vec<Problem>) -> Option<BTreeMap<String, LintRuleSetting>> {
    let toml::Value::Table(l) = value else {
        problems.push(Problem::key(base, "expected a table"));
        return None;
    };
    for (k, v) in l {
        let path = join(base, k);
        if k != "rules" {
            problems.push(Problem::key(&path, "unknown key (expected `rules`)"));
            continue;
        }
        let toml::Value::Table(rules) = v else {
            problems.push(Problem::key(&path, "expected a table ([lint.rules])"));
            continue;
        };
        let mut map = BTreeMap::new();
        for (rule, rv) in rules {
            let path = join(&path, rule);
            if !valid_rule_pattern(rule) {
                problems.push(Problem::key(&path, "invalid lint rule name (expected category/name)"));
                continue;
            }
            if let Some(setting) = lint_rule_setting(rv, &path, problems) {
                map.insert(rule.clone(), setting);
            }
        }
        return Some(map);
    }
    Some(BTreeMap::new())
}

/// Parses one `[lint.rules]` entry: a level string, or a table of `level`, `force` and `pattern`.
fn lint_rule_setting(rv: &toml::Value, path: &str, problems: &mut Vec<Problem>) -> Option<LintRuleSetting> {
    match rv {
        toml::Value::String(v) => {
            if let Err(p) = interpolate(v, path, &|_| Some(String::new())) {
                problems.push(p);
            }
            // A value with a placeholder is checked once interpolated.
            if !v.contains('$') && check_lint_level(v).is_some() {
                problems.push(Problem::key(path, "expected \"error\", \"warn\" or \"off\""));
                return None;
            }
            Some(LintRuleSetting { level: Some(v.clone()), ..LintRuleSetting::default() })
        }
        toml::Value::Table(t) => {
            let mut setting = LintRuleSetting::default();
            for (tk, tv) in t {
                let tpath = join(path, tk);
                match (tk.as_str(), tv) {
                    ("level", toml::Value::String(v)) => {
                        if let Err(p) = interpolate(v, &tpath, &|_| Some(String::new())) {
                            problems.push(p);
                        }
                        if !v.contains('$') && check_lint_level(v).is_some() {
                            problems.push(Problem::key(&tpath, "expected \"error\", \"warn\" or \"off\""));
                        } else {
                            setting.level = Some(v.clone());
                        }
                    }
                    ("level", _) => problems.push(Problem::key(&tpath, "expected a string")),
                    ("force", toml::Value::Boolean(b)) => setting.force = Some(*b),
                    ("force", _) => problems.push(Problem::key(&tpath, "expected a boolean")),
                    ("pattern", toml::Value::String(v)) => {
                        if let Err(p) = interpolate(v, &tpath, &|_| Some(String::new())) {
                            problems.push(p);
                        }
                        setting.pattern = Some(v.clone());
                    }
                    ("pattern", _) => problems.push(Problem::key(&tpath, "expected a string")),
                    _ => lint_statement_setting(tk, tv, &tpath, &mut setting.statement, problems),
                }
            }
            // Only the syntax of its placeholders is checked here.
            setting.statement.interpolated(path, &|_| Some(String::new()), problems);
            Some(setting)
        }
        _ => {
            problems.push(Problem::key(path, "expected a string or a table"));
            None
        }
    }
}

/// Parses one key of a `[lint.rules]` table that defines a `statement/*` rule: `message`, or patterns
/// (one string, or an array of them).
fn lint_statement_setting(key: &str, value: &toml::Value, path: &str, setting: &mut LintStatementSetting, problems: &mut Vec<Problem>) {
    if key == "message" {
        match value {
            toml::Value::String(v) => setting.message = Some(v.clone()),
            _ => problems.push(Problem::key(path, "expected a string")),
        }
    } else if let Some((_, slot)) = setting.patterns_mut().into_iter().find(|(name, _)| *name == key) {
        let patterns: Option<Vec<String>> = match value {
            toml::Value::String(v) => Some(vec![v.clone()]),
            toml::Value::Array(vs) => vs.iter().map(|v| v.as_str().map(ToOwned::to_owned)).collect(),
            _ => None,
        };
        if patterns.is_none() {
            problems.push(Problem::key(path, "expected a string or an array of strings"));
        }
        *slot = patterns;
    } else {
        problems.push(Problem::key(
            path,
            "unknown key (expected `level`, `force` or `pattern`, or for a `statement/*` rule `deny`, `allow`, `unless_before`, \
             `unless_after` or `message`)",
        ));
    }
}

/// Parses `[policy]`: only `rules` is known, a table of named rules.
fn policy_settings(value: &toml::Value, base: &str, problems: &mut Vec<Problem>) -> Option<BTreeMap<String, Option<StatementRule>>> {
    let toml::Value::Table(p) = value else {
        problems.push(Problem::key(base, "expected a table"));
        return None;
    };
    let mut out = BTreeMap::new();
    for (k, v) in p {
        let path = join(base, k);
        match (k.as_str(), v) {
            ("rules", toml::Value::Table(rules)) => {
                for (name, rule) in rules {
                    let path = join(&path, name);
                    match rule {
                        toml::Value::String(off) if off == "off" => {
                            out.insert(name.clone(), None);
                        }
                        toml::Value::Table(t) => {
                            out.insert(name.clone(), Some(policy_rule(t, &path, problems)));
                        }
                        _ => problems.push(Problem::key(&path, "expected a table or \"off\"")),
                    }
                }
            }
            ("rules", _) => problems.push(Problem::key(&path, "expected a table ([policy.rules.<name>])")),
            _ => problems.push(Problem::key(&path, "unknown key (expected `rules`)")),
        }
    }
    Some(out)
}

/// Parses one `[policy.rules.<name>]`. A rule with a placeholder is checked once interpolated.
fn policy_rule(t: &toml::Table, base: &str, problems: &mut Vec<Problem>) -> StatementRule {
    let before = problems.len();
    let mut rule = StatementRule::default();
    let mut placeholder = false;
    let mut string = |v: &toml::Value, path: &str, problems: &mut Vec<Problem>| match v {
        toml::Value::String(v) => {
            problems.extend(interpolate(v, path, &|_| Some(String::new())).err());
            placeholder |= v.contains("${");
            Some(v.clone())
        }
        _ => {
            problems.push(Problem::key(path, "expected a string"));
            None
        }
    };
    for (k, v) in t {
        let path = join(base, k);
        match k.as_str() {
            "deny" | "allow" | "days" => {
                let toml::Value::Array(items) = v else {
                    problems.push(Problem::key(&path, "expected an array of strings"));
                    continue;
                };
                let items = items.iter().enumerate().filter_map(|(i, item)| string(item, &format!("{path}[{i}]"), problems)).collect();
                match k.as_str() {
                    "deny" => rule.deny = Some(items),
                    "allow" => rule.allow = Some(items),
                    _ => rule.days = Some(items),
                }
            }
            "max_statements" => match v.as_integer().and_then(|n| usize::try_from(n).ok()) {
                Some(n) => rule.max_statements = Some(n),
                None => problems.push(Problem::key(&path, "expected a whole number, 0 or more")),
            },
            "between" => rule.between = string(v, &path, problems),
            "message" => rule.message = string(v, &path, problems),
            _ => problems
                .push(Problem::key(&path, "unknown key (expected `deny`, `allow`, `max_statements`, `between`, `days` or `message`)")),
        }
    }
    // One wrong key can make the rule look wrong in another way: say the first thing only.
    if problems.len() == before && !placeholder {
        problems.extend(policy_rule_problems(&rule, base));
    }
    rule
}

fn policy_rule_problems(rule: &StatementRule, base: &str) -> Vec<Problem> {
    let key = |k: &str| if k.is_empty() { base.to_owned() } else { format!("{base}.{k}") };
    rule.problems().into_iter().map(|(k, message)| Problem::key(&key(&k), message)).collect()
}

/// The policy rules in force: the environment's (whose key is `prefix`) over the top level's, rule by
/// rule. Only a rule in force is interpolated.
fn resolve_policy(
    top: &Settings,
    env: &Settings,
    prefix: &str,
    vars: &Vars,
    problems: &mut Vec<Problem>,
) -> Option<BTreeMap<String, Option<StatementRule>>> {
    if top.policy_rules.is_none() && env.policy_rules.is_none() {
        return None;
    }
    let mut merged = BTreeMap::new();
    for (rules, base) in [(&top.policy_rules, "policy".to_owned()), (&env.policy_rules, join(prefix, "policy"))] {
        for (name, rule) in rules.iter().flatten() {
            merged.insert(name.clone(), (rule.clone(), join(&join(&base, "rules"), name)));
        }
    }
    let mut out = BTreeMap::new();
    for (name, (rule, base)) in merged {
        let Some(mut rule) = rule else { continue };
        let before = problems.len();
        let mut fill = |v: &mut String, path: String| match interpolate(v, &path, &|name| vars.get(name)) {
            Ok(value) => *v = value,
            Err(p) => problems.push(p),
        };
        for (key, list) in [("deny", &mut rule.deny), ("allow", &mut rule.allow), ("days", &mut rule.days)] {
            for (i, v) in list.iter_mut().flatten().enumerate() {
                fill(v, format!("{base}.{key}[{i}]"));
            }
        }
        for (key, value) in [("between", &mut rule.between), ("message", &mut rule.message)] {
            if let Some(v) = value {
                fill(v, format!("{base}.{key}"));
            }
        }
        if problems.len() == before {
            problems.extend(policy_rule_problems(&rule, &base));
        }
        out.insert(name, Some(rule));
    }
    Some(out)
}

/// Parses `[rollout]`: only `stages` is known, an array of tables with `name` and `envs`.
fn rollout_stages(value: &toml::Value, envs: &BTreeMap<String, Settings>, problems: &mut Vec<Problem>) -> Vec<RolloutStage> {
    let toml::Value::Table(rollout) = value else {
        problems.push(Problem::key("rollout", "expected a table"));
        return Vec::new();
    };
    for key in rollout.keys().filter(|k| *k != "stages") {
        problems.push(Problem::key(&join("rollout", key), "unknown key (expected `stages`)"));
    }
    let stages = match rollout.get("stages") {
        Some(toml::Value::Array(stages)) if !stages.is_empty() => stages,
        _ => {
            problems.push(Problem::key("rollout.stages", "expected at least one stage ([[rollout.stages]])"));
            return Vec::new();
        }
    };
    let mut out: Vec<RolloutStage> = Vec::with_capacity(stages.len());
    for (i, stage) in stages.iter().enumerate() {
        let path = format!("rollout.stages[{i}]");
        let toml::Value::Table(stage) = stage else {
            problems.push(Problem::key(&path, "expected a table of `name` and `envs`"));
            continue;
        };
        for key in stage.keys().filter(|k| !matches!(k.as_str(), "name" | "envs")) {
            problems.push(Problem::key(&format!("{path}.{}", key_segment(key)), "unknown key (expected `name` or `envs`)"));
        }
        let name = match stage.get("name") {
            Some(toml::Value::String(name)) if !name.is_empty() => name.clone(),
            _ => {
                problems.push(Problem::key(&format!("{path}.name"), "expected a name for the stage"));
                String::new()
            }
        };
        if !name.is_empty() && out.iter().any(|s| s.name == name) {
            problems.push(Problem::key(&format!("{path}.name"), format!("another stage is named `{name}`")));
        }
        let names = match stage.get("envs") {
            Some(toml::Value::Array(names)) if !names.is_empty() => names.as_slice(),
            _ => {
                problems.push(Problem::key(&format!("{path}.envs"), "expected an array of at least one environment"));
                &[]
            }
        };
        let mut stage = RolloutStage { name, envs: Vec::with_capacity(names.len()) };
        for (j, env) in names.iter().enumerate() {
            match rollout_env(env, envs) {
                Ok(env) if out.iter().chain([&stage]).any(|s| s.envs.contains(&env)) => {
                    let message = format!("environment `{env}` is already in the rollout");
                    problems.push(Problem::key(&format!("{path}.envs[{j}]"), message));
                }
                Ok(env) => stage.envs.push(env),
                Err(message) => problems.push(Problem::key(&format!("{path}.envs[{j}]"), message)),
            }
        }
        out.push(stage);
    }
    out
}

/// The environment `value` names, or why a rollout cannot use it.
fn rollout_env(value: &toml::Value, envs: &BTreeMap<String, Settings>) -> Result<String, String> {
    let toml::Value::String(name) = value else {
        return Err("expected the name of an environment".to_owned());
    };
    let Some(settings) = envs.get(name) else {
        return Err(format!("no environment `{name}`"));
    };
    // With the top level's `url`, a forgotten one would migrate some other database.
    if settings.url.is_none() {
        return Err(format!("environment `{name}` has no `url` of its own"));
    }
    Ok(name.clone())
}

/// The keys of `[migrations]`.
const MIGRATIONS_KEYS: &[&str] =
    &["dir", "revisions_schema", "tx_mode", "exec_order", "lock_name", "lock_mode", "lock_timeout", "before_sql", "after_sql"];

fn migrations_slot<'a>(s: &'a mut Settings, key: &str) -> Option<&'a mut Option<String>> {
    Some(match key {
        "dir" => &mut s.migrations_dir,
        "revisions_schema" => &mut s.migrations_revisions_schema,
        "tx_mode" => &mut s.migrations_tx_mode,
        "exec_order" => &mut s.migrations_exec_order,
        "lock_name" => &mut s.migrations_lock_name,
        "lock_mode" => &mut s.migrations_lock_mode,
        "lock_timeout" => &mut s.migrations_lock_timeout,
        "before_sql" => &mut s.migrations_before_sql,
        "after_sql" => &mut s.migrations_after_sql,
        _ => return None,
    })
}

/// What is wrong with the value of `[migrations] <key>`, if anything.
fn check_migrations_value(key: &str, v: &str) -> Option<&'static str> {
    match key {
        "revisions_schema" if v.is_empty() => Some("expected a schema name, not an empty string"),
        "lock_name" if v.is_empty() => Some("expected a lock name, not an empty string"),
        "lock_mode" if !matches!(v, "pgmig" | "golang-migrate") => Some("expected \"pgmig\" or \"golang-migrate\""),
        "tx_mode" if !matches!(v, "file" | "all" | "none") => Some("expected \"file\", \"all\" or \"none\""),
        "exec_order" if !matches!(v, "linear" | "linear-skip" | "non-linear") => {
            Some("expected \"linear\", \"linear-skip\" or \"non-linear\"")
        }
        "lock_timeout" if parse_duration_ms(v).is_none() => Some("expected a duration such as \"500ms\", \"10s\" or \"2m\""),
        _ => None,
    }
}

/// What is wrong with a `[lint.rules]` level, if anything.
fn check_lint_level(v: &str) -> Option<&'static str> {
    (!matches!(v, "error" | "warn" | "off")).then_some("expected \"error\", \"warn\" or \"off\"")
}

/// Whether `name` can name a lint rule or pattern: `category`, `category/name`, or either
/// part (or the whole name) as `*`; each part starts with a letter and otherwise holds
/// lowercase letters, digits, `_` and `-`.
fn valid_rule_pattern(name: &str) -> bool {
    if name == "*" {
        return true;
    }
    let valid_part = |part: &str| {
        part == "*"
            || (part.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'))
    };
    match name.split_once('/') {
        Some((category, rest)) => !rest.contains('/') && valid_part(category) && valid_part(rest),
        None => valid_part(name),
    }
}

/// What is wrong with a `[diff] skip` entry, if anything: it must name a kind of change.
fn check_kind(v: &str) -> Option<String> {
    v.parse::<pgmig_diff::ChangeKind>().err().map(|e| e.to_string())
}

/// A duration in milliseconds: digits followed by `ms`, `s` or `m`, or `0`.
pub fn parse_duration_ms(s: &str) -> Option<u64> {
    if s == "0" {
        return Some(0);
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    let (n, unit) = s.split_at(digits);
    let n: u64 = n.parse().ok()?;
    let scale = match unit {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        _ => return None,
    };
    n.checked_mul(scale)
}

fn unknown_key_message(top: bool) -> String {
    let mut keys: Vec<&str> = SETTING_KEYS.to_vec();
    if top {
        keys.extend(["env", "rollout"]);
    }
    format!("unknown key (expected one of {})", keys.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", "))
}

/// 1-based line and character column of byte offset `at`.
fn position(text: &str, at: usize) -> (u32, u32) {
    let before = &text[..text.floor_char_boundary(at.min(text.len()))];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (u32::try_from(line).unwrap_or(u32::MAX), u32::try_from(col).unwrap_or(u32::MAX))
}

impl Config {
    /// Parses `text`; `path` is where it came from, for messages.
    pub fn parse(text: &str, path: impl Into<PathBuf>) -> Result<Config, ConfigError> {
        let path = path.into();
        let table = match text.parse::<toml::Table>() {
            Ok(t) => t,
            Err(e) => {
                // The message only: the rendered error would quote the line, which may hold a secret.
                let (line, col) = e.span().map(|s| position(text, s.start)).unzip();
                let problem = Problem { key: None, message: e.message().to_owned(), line, col };
                return Err(ConfigError::Invalid { path, problems: vec![problem] });
            }
        };
        let mut problems = Vec::new();
        let top = settings(&table, "", &mut problems);
        let mut envs = BTreeMap::new();
        match table.get("env") {
            None => {}
            Some(toml::Value::Table(sections)) => {
                for (name, section) in sections {
                    let prefix = join("env", name);
                    match section {
                        toml::Value::Table(t) => {
                            envs.insert(name.clone(), settings(t, &prefix, &mut problems));
                        }
                        _ => problems.push(Problem::key(&prefix, "expected a table ([env.<name>])")),
                    }
                }
            }
            Some(_) => problems.push(Problem::key("env", "expected a table of environments ([env.<name>])")),
        }
        let rollout = table.get("rollout").map(|v| rollout_stages(v, &envs, &mut problems)).unwrap_or_default();
        problems.sort_by(|a, b| a.key.cmp(&b.key));
        if problems.is_empty() { Ok(Config { path, top, envs, rollout }) } else { Err(ConfigError::Invalid { path, problems }) }
    }

    /// Reads and parses the file at `path`.
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io { path: path.to_owned(), source })?;
        Config::parse(&text, path)
    }

    /// `path` if given (it must exist), else `pgmig.toml` in `dir` if there is one.
    pub fn discover(path: Option<&Path>, dir: &Path) -> Result<Option<Config>, ConfigError> {
        match path {
            Some(path) => Config::load(path).map(Some),
            None => {
                let path = dir.join(FILE_NAME);
                if path.is_file() { Config::load(&path).map(Some) } else { Ok(None) }
            }
        }
    }

    /// The key `url` is read from for `env`: `env.<name>.url` or `url`; `None` when neither is set.
    pub fn url_key(&self, env: Option<&str>) -> Option<String> {
        match env.and_then(|name| self.envs.get(name).map(|s| (name, s))) {
            Some((name, s)) if s.url.is_some() => Some(join(&join("env", name), "url")),
            _ => self.top.url.is_some().then(|| "url".to_owned()),
        }
    }

    /// The settings in use for `env` (none: the top level only): the environment's keys over the
    /// top level's, interpolated with `vars`. Reports every problem at once.
    pub fn resolve(&self, env: Option<&str>, vars: &Vars) -> Result<Settings, ConfigError> {
        let empty = Settings::default();
        let (section, prefix) = match env {
            None => (&empty, String::new()),
            Some(name) => match self.envs.get(name) {
                Some(s) => (s, join("env", name)),
                None => {
                    let known = if self.envs.is_empty() {
                        "the file defines none".to_owned()
                    } else {
                        format!("defined: {}", self.envs.keys().map(String::as_str).collect::<Vec<_>>().join(", "))
                    };
                    let message = format!("no environment `{name}` (--env); {known}");
                    return Err(ConfigError::Invalid {
                        path: self.path.clone(),
                        problems: vec![Problem::key(&join("env", name), message)],
                    });
                }
            },
        };
        let mut problems = Vec::new();
        let lookup = |name: &str| vars.get(name);
        let mut one = |env: &Option<String>, top: &Option<String>, key: &str| -> Option<String> {
            let (value, path) = match (env, top) {
                (Some(v), _) => (v, join(&prefix, key)),
                (None, Some(v)) => (v, key.to_owned()),
                (None, None) => return None,
            };
            interpolate(value, &path, &lookup).map_err(|p| problems.push(p)).ok()
        };
        let url = one(&section.url, &self.top.url, "url");
        let shadow = one(&section.shadow, &self.top.shadow, "shadow");
        let schema = one(&section.schema, &self.top.schema, "schema");
        let format = one(&section.format, &self.top.format, "format");
        let migrations_dir = one(&section.migrations_dir, &self.top.migrations_dir, "migrations.dir");
        let migrations_revisions_schema =
            one(&section.migrations_revisions_schema, &self.top.migrations_revisions_schema, "migrations.revisions_schema");
        let migrations_tx_mode = one(&section.migrations_tx_mode, &self.top.migrations_tx_mode, "migrations.tx_mode");
        let migrations_exec_order = one(&section.migrations_exec_order, &self.top.migrations_exec_order, "migrations.exec_order");
        let migrations_lock_name = one(&section.migrations_lock_name, &self.top.migrations_lock_name, "migrations.lock_name");
        let migrations_lock_mode = one(&section.migrations_lock_mode, &self.top.migrations_lock_mode, "migrations.lock_mode");
        let migrations_lock_timeout = one(&section.migrations_lock_timeout, &self.top.migrations_lock_timeout, "migrations.lock_timeout");
        let migrations_before_sql = one(&section.migrations_before_sql, &self.top.migrations_before_sql, "migrations.before_sql");
        let migrations_after_sql = one(&section.migrations_after_sql, &self.top.migrations_after_sql, "migrations.after_sql");
        let drift_webhook = one(&section.drift_webhook, &self.top.drift_webhook, "drift.webhook");
        let mut many = |env: &Option<Vec<String>>, top: &Option<Vec<String>>, key: &str| -> Option<Vec<String>> {
            let (values, path) = match (env, top) {
                (Some(v), _) => (v, join(&prefix, key)),
                (None, Some(v)) => (v, key.to_owned()),
                (None, None) => return None,
            };
            let mut out = Vec::with_capacity(values.len());
            for (i, v) in values.iter().enumerate() {
                let path = if matches!(key, "from" | "to") { source_path(&path, i, values.len()) } else { format!("{path}[{i}]") };
                match interpolate(v, &path, &lookup) {
                    Ok(v) => out.push(v),
                    Err(p) => problems.push(p),
                }
            }
            Some(out)
        };
        let from = many(&section.from, &self.top.from, "from");
        let to = many(&section.to, &self.top.to, "to");
        let include = many(&section.include, &self.top.include, "include");
        let exclude = many(&section.exclude, &self.top.exclude, "exclude");
        let diff_skip = many(&section.diff_skip, &self.top.diff_skip, "diff.skip");
        // `[lint.rules]` merges rule by rule: the environment's entry for a rule replaces
        // the top level's, rules it does not name keep theirs. Only the winning entry per
        // rule is interpolated (like a scalar setting), so a placeholder in a shadowed
        // top-level entry need not resolve.
        let lint_present = self.top.lint_rules.is_some() || section.lint_rules.is_some();
        let mut merged: BTreeMap<String, (LintRuleSetting, String)> = BTreeMap::new();
        for (source, base) in [(&self.top.lint_rules, "lint".to_owned()), (&section.lint_rules, join(&prefix, "lint"))] {
            for (name, entry) in source.iter().flatten() {
                merged.insert(name.clone(), (entry.clone(), base.clone()));
            }
        }
        let mut lint_rules: BTreeMap<String, LintRuleSetting> = BTreeMap::new();
        for (name, (entry, base)) in &merged {
            let path = format!("{}.{}", join(base, "rules"), key_segment(name));
            let level = entry.level.as_deref().and_then(|v| {
                let path = format!("{path}.level");
                match interpolate(v, &path, &lookup) {
                    Ok(v) if check_lint_level(&v).is_none() => Some(v),
                    Ok(_) => {
                        problems.push(Problem::key(&path, "expected \"error\", \"warn\" or \"off\""));
                        None
                    }
                    Err(p) => {
                        problems.push(p);
                        None
                    }
                }
            });
            let pattern = entry.pattern.as_deref().and_then(|v| {
                let path = format!("{path}.pattern");
                match interpolate(v, &path, &lookup) {
                    Ok(v) => Some(v),
                    Err(p) => {
                        problems.push(p);
                        None
                    }
                }
            });
            let statement = entry.statement.interpolated(&path, &lookup, &mut problems);
            lint_rules.insert(name.clone(), LintRuleSetting { level, force: entry.force, pattern, statement });
        }
        let lint_rules = lint_present.then_some(lint_rules);
        let policy_rules = resolve_policy(&self.top, section, &prefix, vars, &mut problems);
        if !problems.is_empty() {
            return Err(ConfigError::Invalid { path: self.path.clone(), problems });
        }
        if format.as_deref().is_some_and(|f| f != "text" && f != "json") {
            let key = if section.format.is_some() { join(&prefix, "format") } else { "format".to_owned() };
            return Err(ConfigError::Invalid {
                path: self.path.clone(),
                problems: vec![Problem::key(&key, "expected \"text\" or \"json\"")],
            });
        }
        // Values that held a placeholder are checked now.
        let checked = [
            ("revisions_schema", &migrations_revisions_schema, &section.migrations_revisions_schema),
            ("tx_mode", &migrations_tx_mode, &section.migrations_tx_mode),
            ("exec_order", &migrations_exec_order, &section.migrations_exec_order),
            ("lock_name", &migrations_lock_name, &section.migrations_lock_name),
            ("lock_mode", &migrations_lock_mode, &section.migrations_lock_mode),
            ("lock_timeout", &migrations_lock_timeout, &section.migrations_lock_timeout),
        ];
        let mut problems = Vec::new();
        for (key, value, in_env) in checked {
            if let Some(message) = value.as_deref().and_then(|v| check_migrations_value(key, v)) {
                let path = if in_env.is_some() { join(&join(&prefix, "migrations"), key) } else { format!("migrations.{key}") };
                problems.push(Problem::key(&path, message));
            }
        }
        for (i, kind) in diff_skip.iter().flatten().enumerate() {
            if let Some(message) = check_kind(kind) {
                let path = if section.diff_skip.is_some() { join(&join(&prefix, "diff"), "skip") } else { "diff.skip".to_owned() };
                problems.push(Problem::key(&format!("{path}[{i}]"), message));
            }
        }
        if !problems.is_empty() {
            return Err(ConfigError::Invalid { path: self.path.clone(), problems });
        }
        Ok(Settings {
            url,
            shadow,
            from,
            to,
            include,
            exclude,
            schema,
            format,
            migrations_dir,
            migrations_revisions_schema,
            migrations_tx_mode,
            migrations_exec_order,
            migrations_lock_name,
            migrations_lock_mode,
            migrations_lock_timeout,
            migrations_before_sql,
            migrations_after_sql,
            diff_skip,
            diff_verify: section.diff_verify.or(self.top.diff_verify),
            diff_concurrent_indexes: section.diff_concurrent_indexes.or(self.top.diff_concurrent_indexes),
            diff_if_exists: section.diff_if_exists.or(self.top.diff_if_exists),
            diff_cascade: section.diff_cascade.or(self.top.diff_cascade),
            drift_webhook,
            lint_rules,
            policy_rules,
        })
    }
}

/// What `config validate` checks: the file parses, has only known keys, its placeholders are
/// well formed, and the settings for `env` (the top level when `None`) resolve. Returns the
/// problems; an unreadable file is an error.
pub fn validate(path: &Path, env: Option<&str>, vars: &Vars) -> Result<Vec<Problem>, ConfigError> {
    match Config::load(path).and_then(|c| c.resolve(env, vars)) {
        Ok(_) => Ok(Vec::new()),
        Err(ConfigError::Invalid { problems, .. }) => Ok(problems),
        Err(e) => Err(e),
    }
}

/// A connection string fit to print: the password replaced by `***`. A URL
/// (`postgres://user:pw@host/db?password=pw`) keeps everything else as written; a key/value string
/// (`host=h password='p w'`) is re-rendered with `password=***`. A string that is neither is
/// returned as is, except a key/value string that does not parse, which is `***` whole.
pub fn redact(target: &str) -> String {
    if let Some(i) = target.find("://") {
        return redact_url(target, i + 3);
    }
    if !target.contains('=') {
        return target.to_owned();
    }
    redact_kv(target).unwrap_or_else(|| "***".to_owned())
}

/// [`redact`] for a value of `from` or `to`: a command's arguments may be anything, so none is shown.
fn redact_source(source: &str) -> String {
    if source.starts_with("exec:") {
        "exec:***".to_owned()
    } else if ["git+", "http://", "https://", "oci://"].iter().any(|scheme| source.starts_with(scheme)) {
        redact_dir(source)
    } else {
        redact(source)
    }
}

/// A migration directory fit to print. In a remote one's URL a token can be the user or in the query, so
/// everything up to the last `@` is hidden, and the query whole.
fn redact_dir(dir: &str) -> String {
    let Some((scheme, rest)) = dir.split_once("://") else { return dir.to_owned() };
    let (user, rest) = rest.rsplit_once('@').map_or(("", rest), |(_, rest)| ("***@", rest));
    let (url, fragment) = rest.find('#').map_or((rest, ""), |at| rest.split_at(at));
    let (url, query) = url.split_once('?').map_or((url, ""), |(url, _)| (url, "?***"));
    format!("{scheme}://{user}{url}{query}{fragment}")
}

fn redact_url(s: &str, start: usize) -> String {
    let (head, rest) = s.split_at(start);
    let (main, query) = match rest.split_once('?') {
        Some((m, q)) => (m, Some(q)),
        None => (rest, None),
    };
    let mut out = head.to_owned();
    // The last `@` before the query ends the user info: an unencoded `@` in the password stays hidden.
    match main.rfind('@') {
        Some(at) => {
            let userinfo = &main[..at];
            match userinfo.split_once(':') {
                Some((user, _)) => {
                    out.push_str(user);
                    out.push_str(":***");
                }
                None => out.push_str(userinfo),
            }
            out.push_str(&main[at..]);
        }
        None => out.push_str(main),
    }
    if let Some(query) = query {
        let params: Vec<String> = query
            .split('&')
            .map(|p| match p.split_once('=') {
                Some((k, _)) if k == "password" => format!("{k}=***"),
                _ => p.to_owned(),
            })
            .collect();
        out.push('?');
        out.push_str(&params.join("&"));
    }
    out
}

/// libpq's `key = value` syntax: values unquoted or in single quotes, `\` escaping.
fn redact_kv(s: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    let skip_ws = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| while chars.next_if(|c| c.is_whitespace()).is_some() {};
    loop {
        skip_ws(&mut chars);
        if chars.peek().is_none() {
            break;
        }
        let mut key = String::new();
        while let Some(c) = chars.next_if(|c| *c != '=' && !c.is_whitespace()) {
            key.push(c);
        }
        skip_ws(&mut chars);
        if key.is_empty() || chars.next() != Some('=') {
            return None;
        }
        skip_ws(&mut chars);
        let mut value = String::new();
        if chars.next_if_eq(&'\'').is_some() {
            loop {
                match chars.next()? {
                    '\\' => value.push(chars.next()?),
                    '\'' => break,
                    c => value.push(c),
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
                if c == '\\' { value.push(chars.next()?) } else { value.push(c) }
            }
        }
        match key.as_str() {
            "password" => out.push("password=***".to_owned()),
            // `dbname` may itself be a connection string.
            "dbname" => out.push(format!("dbname={}", quote_kv(&redact(&value)))),
            _ => out.push(format!("{key}={}", quote_kv(&value))),
        }
    }
    Some(out.join(" "))
}

fn quote_kv(v: &str) -> String {
    if !v.is_empty() && !v.chars().any(|c| c.is_whitespace() || c == '\'' || c == '\\') {
        return v.to_owned();
    }
    format!("'{}'", v.replace('\\', "\\\\").replace('\'', "\\'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Config {
        Config::parse(text, "pgmig.toml").expect("parse")
    }

    fn problems(text: &str) -> Vec<String> {
        match Config::parse(text, "pgmig.toml") {
            Err(ConfigError::Invalid { problems, .. }) => problems.iter().map(ToString::to_string).collect(),
            other => panic!("expected problems, got {other:?}"),
        }
    }

    fn vars(pairs: &[(&str, &str)]) -> Vars {
        Vars::only(pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect())
    }

    fn resolve_err(config: &Config, env: Option<&str>, vars: &Vars) -> Vec<String> {
        match config.resolve(env, vars) {
            Err(ConfigError::Invalid { problems, .. }) => problems.iter().map(ToString::to_string).collect(),
            other => panic!("expected problems, got {other:?}"),
        }
    }

    const FILE: &str = r#"
url = "host=top"
shadow = "pgmem"
to = "schema/"
include = ["app"]
format = "json"

[migrations]
dir = "migrations"

[env.local]
url = "host=local"
include = ["app", "audit"]

[env.ci.migrations]
dir = "ci/migrations"
revisions_schema = "ci_${CI_JOB}"
"#;

    #[test]
    fn parses_every_key() {
        let c = parse(
            r#"url = "u"
shadow = "s"
from = "f"
to = "t"
include = ["i"]
exclude = ["e"]
schema = "app"
format = "text"
migrations = { dir = "m", revisions_schema = "ops", tx_mode = "none", exec_order = "linear-skip", lock_name = "l", lock_mode = "golang-migrate", lock_timeout = "5s", before_sql = "SET LOCAL lock_timeout = '1s'", after_sql = "SELECT 1" }
diff = { skip = ["drop_table", "drop_column"], verify = true, concurrent_indexes = true, if_exists = true, cascade = true }
drift = { webhook = "w" }
lint = { rules = { "destructive/drop-table" = "error", "lock/*" = { level = "warn", force = true }, "ops/*" = { force = true } } }
"#,
        );
        let s = c.resolve(None, &Vars::only(BTreeMap::new())).expect("resolve");
        let want = Settings {
            url: Some("u".into()),
            shadow: Some("s".into()),
            from: Some(vec!["f".into()]),
            to: Some(vec!["t".into()]),
            include: Some(vec!["i".into()]),
            exclude: Some(vec!["e".into()]),
            schema: Some("app".into()),
            format: Some("text".into()),
            migrations_dir: Some("m".into()),
            migrations_revisions_schema: Some("ops".into()),
            migrations_tx_mode: Some("none".into()),
            migrations_exec_order: Some("linear-skip".into()),
            migrations_lock_name: Some("l".into()),
            migrations_lock_mode: Some("golang-migrate".into()),
            migrations_lock_timeout: Some("5s".into()),
            migrations_before_sql: Some("SET LOCAL lock_timeout = '1s'".into()),
            migrations_after_sql: Some("SELECT 1".into()),
            diff_skip: Some(vec!["drop_table".into(), "drop_column".into()]),
            diff_verify: Some(true),
            diff_concurrent_indexes: Some(true),
            diff_if_exists: Some(true),
            diff_cascade: Some(true),
            drift_webhook: Some("w".into()),
            lint_rules: Some(
                [
                    ("destructive/drop-table".to_owned(), LintRuleSetting { level: Some("error".into()), ..Default::default() }),
                    ("lock/*".to_owned(), LintRuleSetting { level: Some("warn".into()), force: Some(true), ..Default::default() }),
                    ("ops/*".to_owned(), LintRuleSetting { level: None, force: Some(true), ..Default::default() }),
                ]
                .into(),
            ),
            policy_rules: None,
        };
        assert_eq!(s, want);
        assert!(c.envs.is_empty());
        assert_eq!(parse("").resolve(None, &vars(&[])).expect("empty"), Settings::default());
    }

    #[test]
    fn an_environment_overrides_the_top_level_key_by_key() {
        let c = parse(FILE);
        let top = c.resolve(None, &vars(&[])).expect("top");
        assert_eq!((top.url.as_deref(), top.include.as_deref()), (Some("host=top"), Some(&["app".to_owned()][..])));
        assert_eq!(top.migrations_dir.as_deref(), Some("migrations"));

        let local = c.resolve(Some("local"), &vars(&[])).expect("local");
        assert_eq!(local.url.as_deref(), Some("host=local"));
        // Arrays replace, they do not extend.
        assert_eq!(local.include, Some(vec!["app".to_owned(), "audit".to_owned()]));
        // Inherited from the top level.
        assert_eq!(
            (local.shadow.as_deref(), local.to.as_deref(), local.format.as_deref()),
            (Some("pgmem"), Some(&["schema/".to_owned()][..]), Some("json"))
        );
        assert_eq!(local.migrations_dir.as_deref(), Some("migrations"));

        assert_eq!((top.migrations_revisions_schema.as_deref(), local.migrations_revisions_schema.as_deref()), (None, None));
        let ci = c.resolve(Some("ci"), &vars(&[("CI_JOB", "7")])).expect("ci");
        assert_eq!((ci.url.as_deref(), ci.migrations_dir.as_deref()), (Some("host=top"), Some("ci/migrations")));
        assert_eq!(ci.migrations_revisions_schema.as_deref(), Some("ci_7"));
    }

    #[test]
    fn the_drift_webhook_is_interpolated_and_never_printed() {
        let c = parse("[drift]\nwebhook = \"https://h/${T}\"\n[env.dev.drift]\nwebhook = \"https://dev/s3cret\"\n[env.qa]\n");
        assert!(!format!("{c:?}").contains("s3cret"), "{c:?}");
        for (env, want) in [(None, "https://h/t0k"), (Some("qa"), "https://h/t0k"), (Some("dev"), "https://dev/s3cret")] {
            let s = c.resolve(env, &vars(&[("T", "t0k")])).expect("resolve");
            assert_eq!(s.drift_webhook.as_deref(), Some(want));
            assert!(!format!("{s:?}").contains(want), "{s:?}");
        }
        let got = problems("[drift]\nwebhook = 1\nurl = \"u\"\n[env.dev]\ndrift = \"u\"\n");
        assert_eq!(
            got,
            ["drift.url: unknown key (expected `webhook`)", "drift.webhook: expected a string", "env.dev.drift: expected a table"]
        );
    }

    #[test]
    fn an_unknown_environment_is_an_error_listing_the_defined_ones() {
        let c = parse(FILE);
        assert_eq!(resolve_err(&c, Some("prod"), &vars(&[])), ["env.prod: no environment `prod` (--env); defined: ci, local"]);
        assert_eq!(resolve_err(&parse(""), Some("x"), &vars(&[])), ["env.x: no environment `x` (--env); the file defines none"]);
    }

    #[test]
    fn unknown_keys_are_errors_with_their_path() {
        let got = problems(
            r#"
urll = "x"
[migrations]
dri = "m"
[env.prod]
url = "u"
env = "nested"
[env."my env".lint]
skip = true
"#,
        );
        assert_eq!(got.len(), 4, "{got:?}");
        assert_eq!(got[0], "env.\"my env\".lint.skip: unknown key (expected `rules`)", "{got:?}");
        assert!(got[1].starts_with("env.prod.env: unknown key"), "{got:?}");
        assert!(!got[1].contains("`env`)"), "env is a top-level key only: {got:?}");
        assert_eq!(
            got[2],
            "migrations.dri: unknown key (expected one of `dir`, `revisions_schema`, `tx_mode`, `exec_order`, `lock_name`, `lock_mode`, `lock_timeout`, `before_sql`, `after_sql`)"
        );
        assert!(got[3].starts_with("urll: unknown key") && got[3].contains("`env`"), "{got:?}");
    }

    #[test]
    fn diff_skip_names_kinds_of_change() {
        let got = problems("[diff]\nskip = [\"drop_table\", \"drop_tables\", 1]\nskipp = []\n[env.prod.diff]\nskip = \"drop_table\"\n");
        assert_eq!(got.len(), 4, "{got:?}");
        assert!(got[0].starts_with("diff.skip[1]: unknown kind of change \"drop_tables\" (expected one of create_schema,"), "{got:?}");
        assert_eq!(got[1], "diff.skip[2]: expected a string");
        assert_eq!(got[2], "diff.skipp: unknown key (expected `skip`, `verify`, `concurrent_indexes`, `if_exists` or `cascade`)");
        assert_eq!(got[3], "env.prod.diff.skip: expected an array of kinds of change");
        // An environment replaces the list; a placeholder is checked once interpolated.
        let c = parse("[diff]\nskip = [\"drop_table\"]\n[env.prod.diff]\nskip = [\"${KIND}\"]\n");
        let top = c.resolve(None, &vars(&[])).expect("top");
        assert_eq!(top.diff_skip, Some(vec!["drop_table".to_owned()]));
        let prod = c.resolve(Some("prod"), &vars(&[("KIND", "drop_column")])).expect("prod");
        assert_eq!(prod.diff_skip, Some(vec!["drop_column".to_owned()]));
        let got = resolve_err(&c, Some("prod"), &vars(&[("KIND", "drop_col")]));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("env.prod.diff.skip[0]: unknown kind of change \"drop_col\""), "{got:?}");
    }

    #[test]
    fn diff_verify_is_a_boolean_an_environment_overrides() {
        let got = problems("[diff]\nverify = \"yes\"\n");
        assert_eq!(got, ["diff.verify: expected a boolean"]);
        let c = parse("[diff]\nverify = true\n[env.dev.diff]\nverify = false\n");
        assert_eq!(c.resolve(None, &vars(&[])).expect("top").diff_verify, Some(true));
        assert_eq!(c.resolve(Some("dev"), &vars(&[])).expect("dev").diff_verify, Some(false));
        assert_eq!(parse("").resolve(None, &vars(&[])).expect("empty").diff_verify, None);
    }

    #[test]
    fn diff_concurrent_indexes_is_a_boolean_an_environment_overrides() {
        let got = problems("[diff]\nconcurrent_indexes = \"yes\"\n[env.dev.diff]\nconcurrent_indexes = 1\n");
        assert_eq!(got, ["diff.concurrent_indexes: expected a boolean", "env.dev.diff.concurrent_indexes: expected a boolean"]);
        let c = parse("[diff]\nconcurrent_indexes = true\n[env.dev.diff]\nconcurrent_indexes = false\n[env.qa]\n");
        assert_eq!(c.resolve(None, &vars(&[])).expect("top").diff_concurrent_indexes, Some(true));
        assert_eq!(c.resolve(Some("dev"), &vars(&[])).expect("dev").diff_concurrent_indexes, Some(false));
        assert_eq!(c.resolve(Some("qa"), &vars(&[])).expect("qa").diff_concurrent_indexes, Some(true));
        assert_eq!(parse("").resolve(None, &vars(&[])).expect("empty").diff_concurrent_indexes, None);
    }

    #[test]
    fn diff_if_exists_and_cascade_are_booleans_an_environment_overrides() {
        let got = problems("[diff]\nif_exists = \"yes\"\ncascade = 0\n[env.dev.diff]\nif_exists = 1\ncascade = \"no\"\n");
        assert_eq!(
            got,
            [
                "diff.cascade: expected a boolean",
                "diff.if_exists: expected a boolean",
                "env.dev.diff.cascade: expected a boolean",
                "env.dev.diff.if_exists: expected a boolean"
            ]
        );
        let c = parse("[diff]\nif_exists = true\ncascade = true\n[env.dev.diff]\nif_exists = false\ncascade = false\n[env.qa]\n");
        let top = c.resolve(None, &vars(&[])).expect("top");
        assert_eq!((top.diff_if_exists, top.diff_cascade), (Some(true), Some(true)));
        let dev = c.resolve(Some("dev"), &vars(&[])).expect("dev");
        assert_eq!((dev.diff_if_exists, dev.diff_cascade), (Some(false), Some(false)));
        let qa = c.resolve(Some("qa"), &vars(&[])).expect("qa");
        assert_eq!((qa.diff_if_exists, qa.diff_cascade), (Some(true), Some(true)));
        let empty = parse("").resolve(None, &vars(&[])).expect("empty");
        assert_eq!((empty.diff_if_exists, empty.diff_cascade), (None, None));
    }

    #[test]
    fn lint_rules_levels_force_and_per_rule_environment_merge() {
        let got = problems(
            "[lint.rules]\n\"destructive/drop-table\" = \"errorr\"\n\"lock/index-not-concurrent\" = { level = \"warning\", force = \"yes\", forc = true }\n\"Not A Rule\" = \"warn\"\n1bad = \"off\"\n[env.dev.lint.rules]\n\"scan/set-not-null\" = 1\n",
        );
        assert_eq!(got.len(), 7, "{got:?}");
        assert!(
            got.iter().any(|p| p.starts_with("lint.rules.\"destructive/drop-table\": expected \"error\", \"warn\" or \"off\"")),
            "{got:?}"
        );
        assert!(
            got.iter().any(|p| p.starts_with("lint.rules.\"lock/index-not-concurrent\".level: expected \"error\", \"warn\" or \"off\"")),
            "{got:?}"
        );
        assert!(got.iter().any(|p| p.starts_with("lint.rules.\"lock/index-not-concurrent\".force: expected a boolean")), "{got:?}");
        assert!(
            got.iter()
                .any(|p| p
                    .starts_with("lint.rules.\"lock/index-not-concurrent\".forc: unknown key (expected `level`, `force` or `pattern`, or")),
            "{got:?}"
        );
        assert!(got.iter().any(|p| p.starts_with("lint.rules.\"Not A Rule\": invalid lint rule name")), "{got:?}");
        assert!(got.iter().any(|p| p.starts_with("lint.rules.1bad: invalid lint rule name")), "{got:?}");
        assert_eq!(problems("[lint]\nrules = []\n"), ["lint.rules: expected a table ([lint.rules])"]);
        assert!(got.iter().any(|p| p.starts_with("env.dev.lint.rules.\"scan/set-not-null\": expected a string or a table")), "{got:?}");

        // An environment overrides the rules it names and keeps the others; a placeholder
        // level is checked once interpolated.
        let c = parse(
            "[lint.rules]\n\"destructive/drop-table\" = \"error\"\n\"lock/*\" = { level = \"warn\", force = true }\n[env.dev.lint.rules]\n\"destructive/drop-table\" = \"off\"\n\"scan/set-not-null\" = \"${LEVEL}\"\n",
        );
        let top = c.resolve(None, &vars(&[])).expect("top");
        assert_eq!(top.lint_rules.as_ref().and_then(|m| m.get("destructive/drop-table")).and_then(|r| r.level.as_deref()), Some("error"));
        let dev = c.resolve(Some("dev"), &vars(&[("LEVEL", "warn")])).expect("dev");
        let rules = dev.lint_rules.expect("rules");
        assert_eq!(rules["destructive/drop-table"].level.as_deref(), Some("off"));
        assert_eq!(rules["scan/set-not-null"].level.as_deref(), Some("warn"));
        // Untouched by the environment.
        assert_eq!(rules["lock/*"], LintRuleSetting { level: Some("warn".into()), force: Some(true), ..Default::default() });
        let got = resolve_err(&c, Some("dev"), &vars(&[("LEVEL", "warning")]));
        assert_eq!(got, ["env.dev.lint.rules.\"scan/set-not-null\".level: expected \"error\", \"warn\" or \"off\""], "{got:?}");
        assert_eq!(parse("").resolve(None, &vars(&[])).expect("empty").lint_rules, None);

        // Only the winning entry is interpolated: a shadowed top-level placeholder whose
        // variable is unset does not fail resolving the environment that overrides it.
        let c =
            parse("[lint.rules]\n\"destructive/drop-table\" = \"${LEVEL}\"\n[env.dev.lint.rules]\n\"destructive/drop-table\" = \"off\"\n");
        let dev = c.resolve(Some("dev"), &vars(&[])).expect("dev needs no LEVEL");
        assert_eq!(dev.lint_rules.expect("rules")["destructive/drop-table"].level.as_deref(), Some("off"));
        // The top level still needs it, and the environment's own bad value names its key.
        assert_eq!(
            resolve_err(&c, None, &vars(&[])),
            ["lint.rules.\"destructive/drop-table\".level: undefined variable `LEVEL` (set it in the environment or pass --var LEVEL=...)"]
        );
        let c = parse(
            "[lint.rules]\n\"destructive/drop-table\" = \"error\"\n[env.dev.lint.rules]\n\"destructive/drop-table\" = \"${LEVEL}\"\n",
        );
        assert_eq!(
            resolve_err(&c, Some("dev"), &vars(&[("LEVEL", "warning")])),
            ["env.dev.lint.rules.\"destructive/drop-table\".level: expected \"error\", \"warn\" or \"off\""]
        );
    }

    #[test]
    fn policy_rules_are_checked_and_merge_rule_by_rule() {
        let c = parse(
            "[policy.rules.cap]\nmax_statements = 20\nmessage = \"split it, see ${WIKI}\"\n\
             [policy.rules.quiet]\ndeny = [\"build_index\"]\nbetween = \"08:00-18:00\"\ndays = [\"mon\"]\n\
             [env.dev.policy.rules]\ncap = \"off\"\n[env.prod.policy.rules.quiet]\nallow = [\"${KIND}\"]\n",
        );
        let quiet = StatementRule {
            deny: Some(vec!["build_index".into()]),
            between: Some("08:00-18:00".into()),
            days: Some(vec!["mon".into()]),
            ..StatementRule::default()
        };
        let cap = StatementRule { max_statements: Some(20), message: Some("split it, see W".into()), ..StatementRule::default() };
        let rules = |env, given: &[(&str, &str)]| c.resolve(env, &vars(given)).expect("resolve").policy_rules.expect("rules");
        let top = rules(None, &[("WIKI", "W")]);
        assert_eq!(top, BTreeMap::from([("cap".into(), Some(cap.clone())), ("quiet".into(), Some(quiet.clone()))]));
        // Off in dev, so its placeholder is not needed there.
        assert_eq!(rules(Some("dev"), &[]), BTreeMap::from([("quiet".into(), Some(quiet))]));
        // Replaced whole in prod.
        let allow = StatementRule { allow: Some(vec!["create_*".into()]), ..StatementRule::default() };
        let prod = rules(Some("prod"), &[("WIKI", "W"), ("KIND", "create_*")]);
        assert_eq!(prod, BTreeMap::from([("cap".into(), Some(cap)), ("quiet".into(), Some(allow))]));
        let got = resolve_err(&c, Some("prod"), &vars(&[("WIKI", "W"), ("KIND", "nope")]));
        assert!(got.len() == 1 && got[0].starts_with("env.prod.policy.rules.quiet.allow[0]: no kind of statement"), "{got:?}");
        assert_eq!(resolve_err(&c, None, &vars(&[])).len(), 1);

        for (text, want) in [
            ("[policy]\nrule = 1\n", "policy.rule: unknown key (expected `rules`)"),
            ("[policy]\nrules = 1\n", "policy.rules: expected a table ([policy.rules.<name>])"),
            ("[policy.rules]\na = \"on\"\n", "policy.rules.a: expected a table or \"off\""),
            ("[policy.rules.a]\nmessage = \"m\"\n", "policy.rules.a: expected exactly one of `deny`, `allow` and `max_statements`"),
            ("[policy.rules.a]\nmax_statements = -1\n", "policy.rules.a.max_statements: expected a whole number, 0 or more"),
            ("[policy.rules.a]\ndeny = \"do\"\n", "policy.rules.a.deny: expected an array of strings"),
            ("[policy.rules.a]\ndeny = [\"do\", 1]\n", "policy.rules.a.deny[1]: expected a string"),
            (
                "[policy.rules.a]\nmax = 1\n",
                "policy.rules.a.max: unknown key (expected `deny`, `allow`, `max_statements`, `between`, `days` or `message`)",
            ),
            (
                "[env.x.policy.rules.a]\nmax_statements = 1\nbetween = \"8-18\"\n",
                "env.x.policy.rules.a.between: expected a window such as \"08:00-18:00\" (UTC), its ends different",
            ),
        ] {
            assert_eq!(problems(text), [want]);
        }
    }

    #[test]
    fn lint_rule_pattern_is_a_string_and_interpolated() {
        let c = parse(
            "[lint.rules]\n\"naming/table\" = { pattern = \"${PREFIX}*\", level = \"error\" }\n[env.dev.lint.rules]\n\"naming/column\" = { pattern = \"[a-z]*\" }\n",
        );
        let top = c.resolve(None, &vars(&[("PREFIX", "t_")])).expect("top");
        let rules = top.lint_rules.expect("rules");
        assert_eq!(rules["naming/table"].pattern.as_deref(), Some("t_*"));
        assert_eq!(rules["naming/table"].level.as_deref(), Some("error"));
        let dev = c.resolve(Some("dev"), &vars(&[("PREFIX", "t_")])).expect("dev");
        let rules = dev.lint_rules.expect("rules");
        assert_eq!(rules["naming/table"].pattern.as_deref(), Some("t_*"));
        assert_eq!(rules["naming/column"].pattern.as_deref(), Some("[a-z]*"));
        assert_eq!(
            problems("[lint.rules]\n\"naming/table\" = { pattern = 1 }\n"),
            ["lint.rules.\"naming/table\".pattern: expected a string"]
        );
        assert_eq!(
            resolve_err(&c, None, &vars(&[])),
            ["lint.rules.\"naming/table\".pattern: undefined variable `PREFIX` (set it in the environment or pass --var PREFIX=...)"]
        );
    }

    #[test]
    fn a_lint_statement_rule_takes_patterns_and_a_message() {
        let c = parse(
            "[lint.rules]\n\"statement/timeout\" = { level = \"error\", deny = [\"ALTER *\", \"${KIND} *\"], unless_before = \"SET lock_timeout*\", message = \"see ${DOC}\" }\n",
        );
        let rules = c.resolve(None, &vars(&[("KIND", "DROP"), ("DOC", "the wiki")])).expect("resolve").lint_rules.expect("rules");
        let want = LintStatementSetting {
            deny: Some(vec!["ALTER *".into(), "DROP *".into()]),
            unless_before: Some(vec!["SET lock_timeout*".into()]),
            message: Some("see the wiki".into()),
            ..LintStatementSetting::default()
        };
        assert_eq!(rules["statement/timeout"].statement, want);
        let unset = "undefined variable `KIND` (set it in the environment or pass --var KIND=...)";
        assert_eq!(resolve_err(&c, None, &vars(&[("DOC", "x")])), [format!("lint.rules.\"statement/timeout\".deny: {unset}")]);

        let expected = "expected a string or an array of strings";
        for (options, want) in [
            ("deny = 1", format!("deny: {expected}")),
            ("allow = [1]", format!("allow: {expected}")),
            ("unless_after = {}", format!("unless_after: {expected}")),
            ("message = [\"x\"]", "message: expected a string".to_owned()),
        ] {
            let got = problems(&format!("[lint.rules]\n\"statement/x\" = {{ {options} }}\n"));
            assert_eq!(got, [format!("lint.rules.\"statement/x\".{want}")]);
        }
        let got = problems("[lint.rules]\n\"statement/x\" = { message = \"m\", deny = \"${\" }\n");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("lint.rules.\"statement/x\".deny: "), "{got:?}");
    }

    #[test]
    fn wrong_types_name_the_key() {
        let got = problems("url = 1\ninclude = \"app\"\nexclude = [\"a\", 2]\nformat = \"yaml\"\nmigrations = \"m\"\nenv = []\n");
        assert_eq!(
            got,
            [
                "env: expected a table of environments ([env.<name>])",
                "exclude[1]: expected a string",
                "format: expected \"text\" or \"json\"",
                "include: expected an array of strings",
                "migrations: expected a table",
                "url: expected a string",
            ]
        );
        assert_eq!(problems("[env]\nlocal = 1\n"), ["env.local: expected a table ([env.<name>])"]);
        assert_eq!(
            problems("[migrations]\nrevisions_schema = 1\n[env.a.migrations]\nrevisions_schema = \"\"\n"),
            [
                "env.a.migrations.revisions_schema: expected a schema name, not an empty string",
                "migrations.revisions_schema: expected a string"
            ]
        );
    }

    #[test]
    fn migrations_values_are_checked() {
        assert_eq!(
            problems(
                "[migrations]\ntx_mode = \"some\"\nexec_order = \"random\"\nlock_timeout = \"10\"\nlock_name = \"\"\nlock_mode = \"other\"\nbefore_sql = 1\n"
            ),
            [
                "migrations.before_sql: expected a string",
                "migrations.exec_order: expected \"linear\", \"linear-skip\" or \"non-linear\"",
                "migrations.lock_mode: expected \"pgmig\" or \"golang-migrate\"",
                "migrations.lock_name: expected a lock name, not an empty string",
                "migrations.lock_timeout: expected a duration such as \"500ms\", \"10s\" or \"2m\"",
                "migrations.tx_mode: expected \"file\", \"all\" or \"none\"",
            ]
        );
        // A placeholder is checked once interpolated.
        let c = parse("[env.a.migrations]\ntx_mode = \"${MODE}\"\nlock_mode = \"${LOCK}\"\n");
        assert_eq!(
            c.resolve(Some("a"), &vars(&[("MODE", "all"), ("LOCK", "golang-migrate")])).expect("resolve").migrations_tx_mode.as_deref(),
            Some("all")
        );
        assert_eq!(
            c.resolve(Some("a"), &vars(&[("MODE", "all"), ("LOCK", "golang-migrate")])).expect("resolve").migrations_lock_mode.as_deref(),
            Some("golang-migrate")
        );
        assert_eq!(
            resolve_err(&c, Some("a"), &vars(&[("MODE", "both"), ("LOCK", "golang-migrate")])),
            ["env.a.migrations.tx_mode: expected \"file\", \"all\" or \"none\""]
        );
        assert_eq!(
            resolve_err(&c, Some("a"), &vars(&[("MODE", "all"), ("LOCK", "other")])),
            ["env.a.migrations.lock_mode: expected \"pgmig\" or \"golang-migrate\""]
        );
        for (text, ms) in [
            ("0", Some(0)),
            ("250ms", Some(250)),
            ("10s", Some(10_000)),
            ("2m", Some(120_000)),
            ("10", None),
            ("s", None),
            ("-1s", None),
            ("1h", None),
        ] {
            assert_eq!(parse_duration_ms(text), ms, "{text}");
        }
    }

    #[test]
    fn syntax_errors_have_a_position_and_no_snippet() {
        let got = problems("shadow = \"pgmem\"\nurl = \"host=h password=hunter2\n");
        assert_eq!(got.len(), 1);
        assert!(got[0].starts_with("2:"), "{got:?}");
        assert!(!got[0].contains("hunter2"), "{got:?}");
        assert_eq!(position("ab\ncdé\nf", 7), (2, 4));
    }

    #[test]
    fn placeholders_come_from_vars_then_the_environment() {
        let c = parse("url = \"host=${HOST} user=${USER_NAME}\"\nto = \"${PATH}/schema\"\n");
        let v = vars(&[("HOST", "db"), ("USER_NAME", "app"), ("PATH", "p")]);
        assert_eq!(c.resolve(None, &v).expect("resolve").url.as_deref(), Some("host=db user=app"));

        // PATH comes from the environment; --var wins over it.
        let path = std::env::var("PATH").expect("PATH is set");
        let env = Vars::from_args(&["HOST=db", "USER_NAME=app"]).expect("vars");
        assert_eq!(c.resolve(None, &env).expect("resolve").to, Some(vec![format!("{path}/schema")]));
        let over = Vars::from_args(&["HOST=db", "USER_NAME=app", "PATH=mine"]).expect("vars");
        assert_eq!(c.resolve(None, &over).expect("resolve").to, Some(vec!["mine/schema".to_owned()]));
        // A value may contain `=`.
        assert_eq!(Vars::from_args(&["A=b=c"]).expect("vars").get("A").as_deref(), Some("b=c"));
    }

    #[test]
    fn interpolation_escapes_and_literals() {
        let lookup = |n: &str| (n == "X").then(|| "1".to_owned());
        let i = |s: &str| interpolate(s, "k", &lookup);
        assert_eq!(i("a${X}b${X}").expect("ok"), "a1b1");
        assert_eq!(i("$${X}").expect("ok"), "${X}");
        // Left to right: a `$`, then the escape.
        assert_eq!(i("$$${X}").expect("ok"), "$${X}");
        assert_eq!(i("cost $5 $").expect("ok"), "cost $5 $");
        assert_eq!(i("{X}").expect("ok"), "{X}");
        assert_eq!(i("${X").expect_err("open").to_string(), "k: unterminated `${` (write `$${` for a literal `${`)");
        assert!(i("${1X}").expect_err("bad name").message.starts_with("invalid variable name"));
        assert!(i("${}").is_err());
        assert_eq!(
            i("${Y}").expect_err("undefined").to_string(),
            "k: undefined variable `Y` (set it in the environment or pass --var Y=...)"
        );
    }

    #[test]
    fn undefined_variables_name_the_key_and_never_the_value() {
        let c = parse("url = \"password=${PW}\"\n[env.prod]\nurl = \"password=${PROD_PW}\"\nexclude = [\"a\", \"${PAT}\"]\n");
        assert_eq!(resolve_err(&c, None, &vars(&[])), ["url: undefined variable `PW` (set it in the environment or pass --var PW=...)"]);
        let got = resolve_err(&c, Some("prod"), &vars(&[("PW", "secret")]));
        assert_eq!(got.len(), 2);
        assert!(got[0].starts_with("env.prod.url: undefined variable `PROD_PW`"), "{got:?}");
        assert!(got[1].starts_with("env.prod.exclude[1]: undefined variable `PAT`"), "{got:?}");
        assert!(got.iter().all(|m| !m.contains("secret")));
        // The overridden top-level url is not interpolated, so PW need not be set for prod.
        let ok = c.resolve(Some("prod"), &vars(&[("PROD_PW", "p"), ("PAT", "x")])).expect("prod");
        assert_eq!((ok.url.as_deref(), ok.exclude), (Some("password=p"), Some(vec!["a".to_owned(), "x".to_owned()])));
        // Unused sections are checked for syntax only.
        assert!(problems("[env.other]\nurl = \"${\"\n")[0].starts_with("env.other.url: unterminated"));
    }

    #[test]
    fn interpolated_format_is_checked() {
        let c = parse("[env.a]\nformat = \"${F}\"\n");
        assert_eq!(c.resolve(Some("a"), &vars(&[("F", "json")])).expect("ok").format.as_deref(), Some("json"));
        assert_eq!(resolve_err(&c, Some("a"), &vars(&[("F", "yaml")])), ["env.a.format: expected \"text\" or \"json\""]);
    }

    #[test]
    fn bad_var_arguments_hide_their_value() {
        let e = Vars::from_args(&["NOEQUALS_secret"]).expect_err("no =");
        assert_eq!(e.to_string(), "--var expects NAME=VALUE");
        let e = Vars::from_args(&["1X=secret"]).expect_err("bad name");
        assert!(e.to_string().starts_with("--var \"1X\":") && !e.to_string().contains("secret"));
    }

    #[test]
    fn redact_hides_passwords() {
        // URLs: with and without a password, percent-encoded, an `@` in the password, in the query.
        assert_eq!(redact("postgres://app:hunter2@db.prod:5432/app"), "postgres://app:***@db.prod:5432/app");
        assert_eq!(redact("postgresql://app@db/app?sslmode=require"), "postgresql://app@db/app?sslmode=require");
        assert_eq!(redact("postgres://db/app"), "postgres://db/app");
        assert_eq!(redact("postgres://a%40b:p%3Ass%40w@db/app"), "postgres://a%40b:***@db/app");
        assert_eq!(redact("postgres://app:p@ss@db/app"), "postgres://app:***@db/app");
        assert_eq!(
            redact("postgres://db/app?user=a&password=hunter2&sslmode=require"),
            "postgres://db/app?user=a&password=***&sslmode=require"
        );
        // Key/value: plain, quoted with escapes and spaces, around `=`, none, a URL as dbname.
        assert_eq!(redact("host=db password=hunter2 user=app"), "host=db password=*** user=app");
        assert_eq!(redact("host=db password = 'hun ter\\'2' user='a b'"), "host=db password=*** user='a b'");
        assert_eq!(redact("host=127.0.0.1 port=5432 user=postgres"), "host=127.0.0.1 port=5432 user=postgres");
        assert_eq!(redact("dbname=postgres://u:hunter2@h/d"), "dbname=postgres://u:***@h/d");
        // Not a connection string, and one that does not parse.
        assert_eq!(redact("pgmem"), "pgmem");
        assert_eq!(redact("host=db password='hunter2"), "***");
        let s = Settings {
            url: Some("host=h password=hunter2".into()),
            to: Some(vec![
                "postgres://u:hunter2@h/d".into(),
                "exec:dump --password hunter2".into(),
                "https://hunter2@h/a.tgz?sig=hunter2#m".into(),
            ]),
            migrations_dir: Some("git+https://u:hunter2@h/r.git#v1:m".into()),
            ..Settings::default()
        };
        assert!(!format!("{s:?} {:?}", Vars::only([("PW".to_owned(), "hunter2".to_owned())].into())).contains("hunter2"));
    }

    #[test]
    fn url_key_names_where_url_comes_from() {
        let c = parse(FILE);
        assert_eq!(c.url_key(None).as_deref(), Some("url"));
        assert_eq!(c.url_key(Some("local")).as_deref(), Some("env.local.url"));
        assert_eq!(c.url_key(Some("ci")).as_deref(), Some("url"));
        assert_eq!(parse("").url_key(None), None);
    }

    #[test]
    fn validate_and_discover_read_files() {
        let dir = std::env::temp_dir().join(format!("pgmig_config_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert!(Config::discover(None, &dir).expect("no file").is_none());
        let path = dir.join(FILE_NAME);
        std::fs::write(&path, "url = \"${PGMIG_CONFIG_TEST_UNSET}\"\nshadow = \"pgmem\"\n").expect("write");
        let found = Config::discover(None, &dir).expect("found").expect("some");
        assert_eq!(found.top.shadow.as_deref(), Some("pgmem"));
        let v = vars(&[]);
        assert_eq!(validate(&path, None, &v).expect("validate").len(), 1);
        assert!(validate(&path, None, &vars(&[("PGMIG_CONFIG_TEST_UNSET", "x")])).expect("validate").is_empty());
        assert!(matches!(validate(&dir.join("missing.toml"), None, &v), Err(ConfigError::Io { .. })));
        assert!(matches!(Config::discover(Some(&dir.join("missing.toml")), &dir), Err(ConfigError::Io { .. })));
        std::fs::remove_file(&path).expect("rm");
        std::fs::remove_dir(&dir).expect("rmdir");
    }

    #[test]
    fn rollout_stages_name_environments_with_a_url_of_their_own() {
        let envs = "[env.a]\nurl = \"x\"\n[env.b]\nurl = \"y\"\n[env.none]\n";
        let c = parse(&format!(
            "url = \"top\"\n{envs}[[rollout.stages]]\nname = \"one\"\nenvs = [\"b\"]\n[[rollout.stages]]\nname = \"two\"\nenvs = [\"a\"]\n"
        ));
        let stage = |name: &str, env: &str| RolloutStage { name: name.to_owned(), envs: vec![env.to_owned()] };
        assert_eq!(c.rollout, [stage("one", "b"), stage("two", "a")]);
        assert!(parse(envs).rollout.is_empty());

        let of = |stages: &str| problems(&format!("url = \"top\"\nrollout.stages = {stages}\n{envs}"));
        assert_eq!(
            of(r#"[1, { name = "s", envs = ["a", "a", "none", "x", 1] }, { name = "s", envs = ["a"], every = 1 }, { envs = [] }]"#),
            [
                "rollout.stages[0]: expected a table of `name` and `envs`",
                "rollout.stages[1].envs[1]: environment `a` is already in the rollout",
                "rollout.stages[1].envs[2]: environment `none` has no `url` of its own",
                "rollout.stages[1].envs[3]: no environment `x`",
                "rollout.stages[1].envs[4]: expected the name of an environment",
                "rollout.stages[2].envs[0]: environment `a` is already in the rollout",
                "rollout.stages[2].every: unknown key (expected `name` or `envs`)",
                "rollout.stages[2].name: another stage is named `s`",
                "rollout.stages[3].envs: expected an array of at least one environment",
                "rollout.stages[3].name: expected a name for the stage",
            ]
        );
        assert_eq!(of("[]"), ["rollout.stages: expected at least one stage ([[rollout.stages]])"]);
        assert_eq!(problems("rollout = 1"), ["rollout: expected a table"]);
        assert_eq!(
            problems("[rollout]\nstage = 1"),
            ["rollout.stage: unknown key (expected `stages`)", "rollout.stages: expected at least one stage ([[rollout.stages]])"]
        );
        // Only at the top level.
        assert!(problems("[env.a.rollout]\n")[0].starts_with("env.a.rollout: unknown key"));
    }

    #[test]
    fn sources_are_a_string_or_an_array_to_merge() {
        let text = "from = \"a.sql\"\nto = [\"exec:dump\", \"${DIR}/b.sql\"]\n[env.one]\nto = \"c.sql\"\n";
        let c = Config::parse(text, "pgmig.toml").expect("parse");
        let strings = |v: &[&str]| Some(v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        let top = c.resolve(None, &vars(&[("DIR", "schema")])).expect("top");
        assert_eq!((top.from, top.to), (strings(&["a.sql"]), strings(&["exec:dump", "schema/b.sql"])));
        // An environment's value replaces the array; the shadowed one is not interpolated.
        assert_eq!(c.resolve(Some("one"), &vars(&[])).expect("one").to, strings(&["c.sql"]));
        let e = c.resolve(None, &vars(&[])).expect_err("undefined").to_string();
        assert!(e.starts_with("pgmig.toml: to[1]: undefined variable `DIR`"), "{e}");
        let problems = |text: &str| Config::parse(text, "pgmig.toml").expect_err("invalid").to_string();
        assert_eq!(problems("to = []"), "pgmig.toml: to: expected at least one source");
        assert_eq!(problems("to = 1"), "pgmig.toml: to: expected a string or an array of strings");
        assert_eq!(problems("from = [\"a\", 1]"), "pgmig.toml: from[1]: expected a string");
    }
}
