//! The lint engine: rules over the semantic change each migration statement makes.
//!
//! For every linted migration file the engine replays the earlier files in the shadow
//! database, then runs the file one statement at a time, inspecting the schema before
//! and after each statement. A [`Rule`] sees the statement, its position and those two
//! models (from the catalog, via `pgmig-inspect` — never a parse of the SQL), and
//! returns a message for everything it objects to. The engine attaches the rule's
//! configured level ([`LintConfig`]), honours `-- pgmig:nolint` suppression unless the
//! rule is forced, and collects [`Finding`]s into a [`Report`] with text, JSON and
//! GitHub-annotation reporters.
//!
//! A [`SchemaRule`] judges a desired state instead (see [`schema`]): the schema its SQL files
//! describe, whatever statements describe it.
//!
//! Rule configuration comes from `[lint.rules]` in `pgmig.toml` (parsed by
//! `pgmig-config` into its `Settings`); see `config` for the shape this crate consumes.
//!
//! With [`Options::git_base`], the directory is also compared with a git base ref: only new
//! migration files (not in the base tree) are linted, and `history/non-linear` flags new files
//! that sort before an already-merged migration and edits to already-merged files. [`lint_against`]
//! does the same with the base's files in memory ([`BaseFiles`]), without git or a directory.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use pgmig_shadow::Shadow;

pub mod config;
mod fits;
mod history;
mod pattern;
pub mod report;
pub mod rules;
pub mod schema;
mod statement;

pub use config::{Level, LintConfig, RuleConfig};
pub use history::BaseFiles;
/// The migration-directory error an [`Error::Migrate`] wraps, re-exported so callers can
/// classify it without depending on `pgmig-migrate` themselves.
pub use pgmig_migrate::Error as MigrateDirError;
/// What a [`SchemaRule`] finds fault with.
pub use pgmig_model::Object;
pub use report::{Finding, Report};
pub use rules::default_rules;
pub use schema::{SchemaContext, SchemaLint, SchemaRule, default_schema_rules};
pub use statement::StatementRule;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{path}: not UTF-8: {source}")]
    Utf8 { path: PathBuf, source: std::string::FromUtf8Error },
    #[error("{path}:{source}")]
    Split { path: PathBuf, source: pgmig_sql::Error },
    /// A statement failed in the shadow database; `pos` is where the server located the error.
    #[error("{path}:{pos}: {source}")]
    Load { path: PathBuf, pos: pgmig_sql::Pos, source: pgmig_conn::Error },
    #[error(transparent)]
    Migrate(#[from] pgmig_migrate::Error),
    #[error(transparent)]
    Shadow(#[from] pgmig_shadow::Error),
    #[error(transparent)]
    Inspect(#[from] pgmig_inspect::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("unknown lint rule {name:?} in config (known rules: {known})")]
    UnknownRule { name: String, known: String },
    #[error("duplicate lint rule {name:?}")]
    DuplicateRule { name: String },
    #[error("lint rule {name:?}: {message}")]
    StatementRule { name: String, message: &'static str },
    /// `--git-base` could not be resolved: not a git repository, an unknown ref, or git failed.
    #[error("{dir}: {message}")]
    Git { dir: PathBuf, message: String },
}

pub type Result<T> = std::result::Result<T, Error>;

/// The schema at one point of the replay, by name and by identity.
struct Snapshot {
    model: pgmig_model::Model,
    ids: pgmig_inspect::Identities,
}

impl Snapshot {
    fn read(conn: &mut pgmig_conn::Conn) -> Result<Rc<Snapshot>> {
        Ok(Rc::new(Snapshot { model: pgmig_inspect::inspect(conn)?, ids: pgmig_inspect::identities(conn)? }))
    }
}

/// What one statement did to the schema, as a rule sees it.
pub struct StatementContext<'a> {
    /// The migration file the statement is in.
    pub file: &'a Path,
    /// The statement as written, with its position and `-- pgmig:` directives. A message that quotes
    /// it uses [`pgmig_sql::Statement::shown`]: a `-- pgmig:sensitive` one must not be echoed.
    pub statement: &'a pgmig_sql::Statement,
    /// 0-based index of the statement in its file.
    pub index: usize,
    /// All statements of the file, in order: `statement` is the one at `index`.
    pub statements: &'a [pgmig_sql::Statement],
    /// The schema before the statement ran.
    pub before: &'a pgmig_model::Model,
    /// The schema after the statement ran.
    pub after: &'a pgmig_model::Model,
    /// The catalog identities behind the names of [`StatementContext::before`]: what tells a
    /// rename from a drop and a create.
    pub before_ids: &'a pgmig_inspect::Identities,
    /// The catalog identities behind the names of [`StatementContext::after`].
    pub after_ids: &'a pgmig_inspect::Identities,
    /// The schema before the file's first statement. What the file itself made is not in it: no
    /// running code uses that, and it holds only the rows the file put there.
    pub start: &'a pgmig_model::Model,
    /// The catalog identities behind the names of [`StatementContext::start`].
    pub start_ids: &'a pgmig_inspect::Identities,
    /// The rule's configured `pattern` option, when the config set one (the `naming/*` rules'
    /// name glob).
    pub pattern: Option<&'a str>,
}

/// What a file-level rule sees about one migration file.
pub struct FileContext<'a> {
    /// The file's path.
    pub file: &'a Path,
    /// The rule's configured `pattern` option.
    pub pattern: Option<&'a str>,
    /// The `--git-base` ref, or the name of the [`BaseFiles`], when one was given; file-level
    /// comparisons with the base are off otherwise.
    pub git_base: Option<&'a str>,
    /// The file was already merged in `git_base` and its contents changed.
    pub git_edited: bool,
    /// A new file whose version sorts before this already-merged migration at `git_base`.
    pub git_out_of_order_before: Option<&'a str>,
}

/// A lint rule over the semantic change one statement makes, and optionally over files.
pub trait Rule {
    /// `category/name`, e.g. `destructive/drop-table`.
    fn name(&self) -> &str;
    /// The level when the config file does not say.
    fn default_level(&self) -> Level {
        Level::Warn
    }
    /// Messages for what this statement did wrong; empty when it is fine.
    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String>;
    /// Messages about the file itself, such as `history/non-linear`; empty when it is fine.
    fn check_file(&self, _ctx: &FileContext<'_>) -> Vec<String> {
        Vec::new()
    }
}

/// Which migration files to lint: all of them (the default), only the last `n`, and/or only
/// files new compared with a git base ref. Every file is still replayed in version order in the
/// shadow database; files that are not linted are replayed only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub last: Option<usize>,
    /// `--git-base`: lint only migration files not present at this git ref, and let
    /// `history/non-linear` judge new files' order and edits to already-merged files. A bad
    /// repository or ref is [`Error::Git`].
    pub git_base: Option<String>,
}

/// Lint the migration directory at `dir`: replay in the shadow database named by
/// `shadow` (`pgmem` or the URL of an empty Postgres) and run `rules` over each
/// statement of the linted files (see [`Options`]), together with the `statement/*` rules `config`
/// defines.
///
/// The directory's sum file is not checked: lint reads the files as they are on disk,
/// so an unhashed new migration can be linted before `migrate hash`; `migrate validate`
/// owns the checksum. A statement that fails in the shadow database aborts the run with
/// [`Error::Load`], whether it was being linted or only replayed.
pub fn lint_dir(dir: &Path, config: &LintConfig, rules: &[Box<dyn Rule>], shadow: &str, options: &Options) -> Result<Report> {
    lint_migrations(&pgmig_migrate::Dir::open(dir)?, config, rules, shadow, options)
}

/// [`lint_dir`] for a directory already read. With [`Options::git_base`] its path must be in a git
/// work tree.
pub fn lint_migrations(
    dir: &pgmig_migrate::Dir,
    config: &LintConfig,
    rules: &[Box<dyn Rule>],
    shadow: &str,
    options: &Options,
) -> Result<Report> {
    let load = || options.git_base.as_ref().map(|reference| history::Base::from_git(&dir.path, reference)).transpose();
    lint(dir, load, config, rules, shadow, options.last)
}

/// [`lint_migrations`] with the base's files in memory in place of [`Options::git_base`]: `dir` need not
/// be on disk ([`pgmig_migrate::Dir::in_memory`]), and git is not run. `last` is [`Options::last`].
pub fn lint_against(
    dir: &pgmig_migrate::Dir,
    base: Option<&BaseFiles>,
    config: &LintConfig,
    rules: &[Box<dyn Rule>],
    shadow: &str,
    last: Option<usize>,
) -> Result<Report> {
    lint(dir, || Ok(base.map(|b| history::Base::from_files(b, dir.files()))), config, rules, shadow, last)
}

/// `load_base` runs once `config` is known to be valid.
fn lint(
    dir: &pgmig_migrate::Dir,
    load_base: impl FnOnce() -> Result<Option<history::Base>>,
    config: &LintConfig,
    rules: &[Box<dyn Rule>],
    shadow: &str,
    last: Option<usize>,
) -> Result<Report> {
    let defined = config.statement_rules();
    let rules: Vec<&dyn Rule> = rules.iter().map(AsRef::as_ref).chain(defined.iter().map(|r| r as &dyn Rule)).collect();
    let rules = rules.as_slice();
    config.validate(&rules.iter().map(|r| r.name()).collect::<Vec<_>>())?;
    let start = match last {
        Some(n) => dir.files().len().saturating_sub(n),
        None => 0,
    };
    let base = load_base()?;
    let statuses = base.as_ref().map(|b| b.statuses(dir.files()));
    let linted: Vec<bool> = (0..dir.files().len()).map(|i| i >= start && statuses.as_ref().is_none_or(|s| s[i].new)).collect();
    let history_findings = file_findings(dir, base.as_ref(), statuses.as_deref(), config, rules)?;
    if !linted.iter().any(|&l| l) {
        return Ok(Report::new(history_findings));
    }
    let mut sh = open_shadow(shadow)?;
    let mut before = Snapshot::read(sh.conn())?;
    let mut findings = history_findings;
    for (file_index, file) in dir.files().iter().enumerate() {
        let path = dir.path.join(&file.name);
        let text = String::from_utf8(file.bytes.clone()).map_err(|source| Error::Utf8 { path: path.clone(), source })?;
        let split = pgmig_sql::split(&text).map_err(|source| Error::Split { path: path.clone(), source })?;
        let file_nolint = nolint_patterns(&split.directives);
        let is_linted = linted[file_index];
        let start = Rc::clone(&before);
        for (index, statement) in split.statements.iter().enumerate() {
            let ran = if statement.is_sensitive() { sh.conn().run_sensitive(&statement.sql) } else { sh.conn().batch(&statement.sql) };
            ran.map_err(|source| Error::Load {
                path: path.clone(),
                pos: source.position.map_or(statement.pos, |n| statement.locate(n)),
                source,
            })?;
            if !is_linted {
                continue;
            }
            let after = Snapshot::read(sh.conn())?;
            let stmt_nolint = nolint_patterns(&statement.directives);
            for rule in rules {
                let effective = config.effective(rule.name(), rule.default_level());
                if effective.level == Level::Off {
                    continue;
                }
                let ctx = StatementContext {
                    file: &path,
                    statement,
                    index,
                    statements: &split.statements,
                    before: &before.model,
                    after: &after.model,
                    before_ids: &before.ids,
                    after_ids: &after.ids,
                    start: &start.model,
                    start_ids: &start.ids,
                    pattern: effective.pattern,
                };
                for message in rule.check(&ctx) {
                    if !effective.force && (file_nolint.iter().chain(&stmt_nolint).any(|p| config::rule_matches(p, rule.name()))) {
                        continue;
                    }
                    findings.push(Finding {
                        file: path.clone(),
                        line: statement.pos.line,
                        col: statement.pos.col,
                        rule: rule.name().to_owned(),
                        level: effective.level,
                        message,
                    });
                }
            }
            before = after;
        }
        if !is_linted && linted.iter().skip(file_index + 1).any(|&l| l) {
            // The replayed prefix is in place; the next linted file's first statement is
            // judged against it.
            before = Snapshot::read(sh.conn())?;
        }
    }
    Ok(Report::new(findings))
}

/// File-level rule findings (`history/non-linear`), with the file's `-- pgmig:nolint` honoured.
fn file_findings(
    dir: &pgmig_migrate::Dir,
    base: Option<&history::Base>,
    statuses: Option<&[history::FileStatus]>,
    config: &LintConfig,
    rules: &[&dyn Rule],
) -> Result<Vec<Finding>> {
    let Some(base) = base else { return Ok(Vec::new()) };
    let statuses = statuses.unwrap_or(&[]);
    let mut findings = Vec::new();
    for (file, status) in dir.files().iter().zip(statuses) {
        let path = dir.path.join(&file.name);
        for rule in rules {
            let effective = config.effective(rule.name(), rule.default_level());
            if effective.level == Level::Off {
                continue;
            }
            let ctx = FileContext {
                file: &path,
                pattern: effective.pattern,
                git_base: Some(&base.reference),
                git_edited: status.edited,
                git_out_of_order_before: status.out_of_order_before.as_deref(),
            };
            let messages = rule.check_file(&ctx);
            if messages.is_empty() {
                continue;
            }
            let nolint = if effective.force { Vec::new() } else { read_file_nolint(file, &path)? };
            for message in messages {
                if nolint.iter().any(|p| config::rule_matches(p, rule.name())) {
                    continue;
                }
                findings.push(Finding {
                    file: path.clone(),
                    line: 1,
                    col: 1,
                    rule: rule.name().to_owned(),
                    level: effective.level,
                    message,
                });
            }
        }
    }
    Ok(findings)
}

/// The file-level `-- pgmig:nolint` patterns of a migration file.
fn read_file_nolint(file: &pgmig_migrate::File, path: &Path) -> Result<Vec<String>> {
    let text = String::from_utf8(file.bytes.clone()).map_err(|source| Error::Utf8 { path: path.to_owned(), source })?;
    let split = pgmig_sql::split(&text).map_err(|source| Error::Split { path: path.to_owned(), source })?;
    Ok(nolint_patterns(&split.directives))
}

fn open_shadow(shadow: &str) -> Result<Shadow> {
    Ok(if shadow == "pgmem" { Shadow::pgmem()? } else { Shadow::postgres(shadow)? })
}

/// The rule patterns of the `-- pgmig:nolint [rule...]` directives among `directives`:
/// empty arguments suppress in the caller as a pattern matching every rule.
fn nolint_patterns(directives: &[pgmig_sql::Directive]) -> Vec<String> {
    directives
        .iter()
        .filter(|d| d.name == "nolint")
        .flat_map(|d| {
            let mut patterns: Vec<String> = d.args.split_whitespace().map(ToOwned::to_owned).collect();
            if patterns.is_empty() {
                patterns.push("*".to_owned());
            }
            patterns
        })
        .collect()
}

/// The set of rule names seen twice in `names`, if any: a registry mistake.
fn duplicate<'a>(mut names: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut seen = BTreeSet::new();
    names.find(|name| !seen.insert(*name)).map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nolint(text: &str) -> Vec<String> {
        let split = pgmig_sql::split(text).expect("split");
        let stmt = split.statements.first().map(|s| nolint_patterns(&s.directives)).unwrap_or_default();
        let file = nolint_patterns(&split.directives);
        stmt.into_iter().chain(file).collect()
    }

    #[test]
    fn nolint_patterns_are_read_from_file_and_statement_directives() {
        assert_eq!(nolint("-- pgmig:nolint sample/x\n\nSELECT 1;"), ["sample/x"]);
        assert_eq!(nolint("-- pgmig:nolint sample/x sample/y\nSELECT 1;"), ["sample/x", "sample/y"]);
        assert_eq!(nolint("-- pgmig:nolint\nSELECT 1;"), ["*"]);
        assert_eq!(nolint("-- a comment\nSELECT 1;"), Vec::<String>::new());
        assert_eq!(nolint("SELECT 1 -- pgmig:nolint sample/x\n;"), ["sample/x"]);
    }

    #[test]
    fn duplicate_rule_names_are_found() {
        assert_eq!(duplicate(["a/b", "c/d", "a/b"].into_iter()).as_deref(), Some("a/b"));
        assert_eq!(duplicate(["a/b", "c/d"].into_iter()), None);
    }
}
