//! Tests written in SQL: `.test.sql` files that run statements and say what each must do.
//!
//! [`schema_test`] runs each test in its own copy of the desired state; [`migrate_test`] runs each in
//! its own empty database, which the test migrates step by step, with data between the steps.
//!
//! # Files
//!
//! ```sql
//! -- Statements before the first test run at the start of every test.
//! INSERT INTO users (id, email) VALUES (1, 'ada@example.com');
//!
//! -- pgmig:test emails are unique
//! -- pgmig:expect error 23505
//! INSERT INTO users (id, email) VALUES (2, 'ada@example.com');
//! -- pgmig:expect true
//! SELECT count(*) = 1 FROM users;
//!
//! -- pgmig:test names are tidied
//! -- pgmig:case spaces: input='  ada ' name=ada
//! -- pgmig:case nothing: input='' name=NULL
//! -- pgmig:expect row ${name}
//! SELECT tidy_name(${input});
//! ```
//!
//! `-- pgmig:test <name>` starts a test, which goes on to the next one or the end of the file. Each
//! statement commits by itself, unless the test says `BEGIN`. A statement must not fail; a
//! `-- pgmig:expect` directly above it (or inside it) asks for more:
//!
//! - `true`: one row with one column that is true (NULL is not);
//! - `error [SQLSTATE] [text]`: the server refuses it, with that SQLSTATE and that text in the message;
//! - `row <value> | <value> ...`, repeated for each row: exactly these rows in this order. A value is
//!   compared with the text the server prints; `NULL` is null, and quotes make any value a string
//!   (`'NULL'`, `''`, `'a | b'`);
//! - `no rows`.
//!
//! `-- pgmig:case <name>: <key>=<value> ...` lines under the `test` line make it table-driven: it runs
//! once for each, with `${key}` replaced in its statements and expectations by the value as written,
//! quotes included. Each case is a test of its own, in its own database.
//!
//! In a migration test, `-- pgmig:migrate <version>` (a version, a file name, or `latest`) applies
//! the files up to and including that one as `migrate apply` does, `-- pgmig:assert`, transactions and
//! revisions table included. A checkpoint is never used: every file runs. Settings and the role of the test's session are reset before and after.
//!
//! # Isolation
//!
//! A database is made with [`Shadow::fork`], so a test may commit, and leaves nothing behind for
//! another. On a real Postgres shadow that takes a role that may create databases, and what belongs to
//! the whole server (roles, tablespaces) is shared by the tests and stays.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use pgmig_sql::{Pos, Statement};
use serde::{Deserialize, Serialize};

use crate::source::RESET_SESSION;
use crate::test_file::{self, Expect, Step, TestCase};
use crate::{ApplyOptions, Conn, Error, Loaded, MigrationDir, Prepared, Result, Shadow, ShadowSpec, Source, api::ApiError, migrate_apply};

/// Which tests run, and how many at a time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SqlTestOptions {
    /// Run only the tests whose name (`<test>`, or `<test>/<case>`) this regular expression matches
    /// somewhere. That none matches is an error.
    pub run: Option<String>,
    /// How many tests run at a time; `None` is the number of CPUs.
    pub parallel: Option<usize>,
}

/// What [`schema_test`] and [`migrate_test`] found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlTestReport {
    pub passed: usize,
    pub failed: usize,
    /// The tests that ran, in the order of the files and of the tests in them.
    pub tests: Vec<SqlTestResult>,
}

impl SqlTestReport {
    pub fn is_success(&self) -> bool {
        self.failed == 0
    }
}

/// One test, or one case of a table-driven test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlTestResult {
    pub file: PathBuf,
    /// 1-based line of its `-- pgmig:test`, or of its `-- pgmig:case`.
    pub line: u32,
    pub name: String,
    /// The case's name, in a table-driven test.
    pub case: Option<String>,
    /// Making its database included.
    pub duration_ms: u64,
    /// Why it failed; `None` when it passed. A test stops at its first failure.
    pub failure: Option<SqlTestFailure>,
}

impl SqlTestResult {
    /// `<test>`, or `<test>/<case>`: what [`SqlTestOptions::run`] matches.
    pub fn full_name(&self) -> String {
        test_file::full_name(&self.name, self.case.as_deref())
    }
}

/// The step that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlTestFailure {
    /// 1-based position in the test file: where the server located the error, or where the statement
    /// (or the `-- pgmig:migrate`) starts.
    pub line: u32,
    pub col: u32,
    /// The statement, with the values of the case; a placeholder when it is marked
    /// `-- pgmig:sensitive`, and `None` for a migration step.
    pub statement: Option<String>,
    pub message: String,
    /// The SQLSTATE of the server's error, when there is one.
    pub sqlstate: Option<String>,
}

/// `schema test`: run the tests of `tests` (`.test.sql` files, or directories holding them), each in
/// its own copy of the `desired` state.
///
/// A failing test is in the report. An `Err` means the tests could not be run: a test file with a
/// mistake, a desired state that does not load, no test to run.
pub fn schema_test(desired: &Source, tests: &[PathBuf], shadow: &ShadowSpec, opts: &SqlTestOptions) -> Result<SqlTestReport> {
    if matches!(desired, Source::Database(_)) {
        return Err(Error::Options("schema tests run on a desired state made from SQL, not on a database".into()));
    }
    let cases = select(tests, None, opts)?;
    match Prepared::new(desired)?.load(shadow)? {
        Loaded::Shadow(base) => run(base, &cases, None, opts),
        Loaded::Database(_) => unreachable!("a database was refused above"),
    }
}

/// `migrate test`: run the tests of `tests`, each in its own empty database, with the migration
/// directory at `dir`, which must match its sum file.
///
/// Of `apply`, `tx_mode`, `before_sql`, `after_sql` and `revisions_schema` count: the test says which
/// files run, and nothing else uses its database.
pub fn migrate_test(
    dir: &Path,
    tests: &[PathBuf],
    shadow: &ShadowSpec,
    apply: &ApplyOptions,
    opts: &SqlTestOptions,
) -> Result<SqlTestReport> {
    let dir = crate::open_checked(dir)?;
    let cases = select(tests, Some(&dir), opts)?;
    let apply = ApplyOptions {
        tx_mode: apply.tx_mode,
        before_sql: apply.before_sql.clone(),
        after_sql: apply.after_sql.clone(),
        revisions_schema: apply.revisions_schema.clone(),
        lock: false,
        // A test may hold data before its first migration.
        allow_dirty: true,
        // The migrations are what is tested: a checkpoint would stand in for them.
        checkpoints: false,
        ..ApplyOptions::default()
    };
    run(shadow.open()?, &cases, Some(&Migrations { dir, apply }), opts)
}

/// What the `-- pgmig:migrate` steps apply.
struct Migrations {
    dir: MigrationDir,
    apply: ApplyOptions,
}

/// The tests to run. Every file is read and checked, whatever `opts` selects.
fn select(paths: &[PathBuf], dir: Option<&MigrationDir>, opts: &SqlTestOptions) -> Result<Vec<TestCase>> {
    if opts.parallel == Some(0) {
        return Err(Error::Options("at least one test must run at a time".into()));
    }
    let filter = match &opts.run {
        Some(p) => Some(regex::Regex::new(p).map_err(|e| Error::Options(format!("the regular expression of --run is not valid: {e}")))?),
        None => None,
    };
    let mut cases = Vec::new();
    for path in test_files(paths)? {
        let text = std::fs::read_to_string(&path).map_err(|source| Error::Io { path: path.clone(), source })?;
        cases.extend(test_file::parse(&path, &text, dir)?);
    }
    if let Some(filter) = filter {
        cases.retain(|c| filter.is_match(&c.full_name()));
        if cases.is_empty() {
            return Err(Error::Options(format!("no test has a name that matches {:?}", filter.as_str())));
        }
    }
    Ok(cases)
}

/// The files given, and the `.test.sql` files directly in the directories given, each once.
fn test_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    if paths.is_empty() {
        return Err(Error::Options("no test files: give at least one `.test.sql` file or a directory of them".into()));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for path in paths {
        let io = |source| Error::Io { path: path.clone(), source };
        let mut files = Vec::new();
        if path.is_dir() {
            for entry in std::fs::read_dir(path).map_err(io)? {
                files.push(entry.map_err(io)?.path());
            }
            files.retain(|f| test_file::is_test_file(f));
            if files.is_empty() {
                return Err(Error::Options(format!("{}: no {} files", path.display(), test_file::SUFFIX)));
            }
            files.sort();
        } else {
            files.push(path.clone());
        }
        for file in files {
            if seen.insert(std::fs::canonicalize(&file).map_err(|source| Error::Io { path: file.clone(), source })?) {
                out.push(file);
            }
        }
    }
    Ok(out)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run every case in a fork of `base`, on as many threads as `opts` says.
fn run(base: Shadow, cases: &[TestCase], migrations: Option<&Migrations>, opts: &SqlTestOptions) -> Result<SqlTestReport> {
    let cpus = || std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let threads = opts.parallel.unwrap_or_else(cpus).min(cases.len());
    let base = Mutex::new(base);
    let next = AtomicUsize::new(0);
    // By index into `cases`, in the order they finish.
    let done: Mutex<Vec<(usize, Result<SqlTestResult>)>> = Mutex::new(Vec::with_capacity(cases.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some((i, case)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| Some((i, cases.get(i)?))) {
                    let result = run_case(&base, case, migrations);
                    if result.is_err() {
                        // No database for this test, so there is none for the ones left.
                        next.store(cases.len(), Ordering::Relaxed);
                    }
                    lock(&done).push((i, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(i, _)| *i);
    let tests = done.into_iter().map(|(_, result)| result).collect::<Result<Vec<_>>>()?;
    let failed = tests.iter().filter(|t| t.failure.is_some()).count();
    Ok(SqlTestReport { passed: tests.len() - failed, failed, tests })
}

fn run_case(base: &Mutex<Shadow>, case: &TestCase, migrations: Option<&Migrations>) -> Result<SqlTestResult> {
    let began = Instant::now();
    // One at a time: a Postgres template must have no other session while it is copied.
    let mut db = lock(base).fork()?;
    let failure = case.steps.iter().find_map(|step| run_step(db.conn(), step, migrations).err());
    Ok(SqlTestResult {
        file: case.file.clone(),
        line: case.pos.line,
        name: case.name.clone(),
        case: case.case.clone(),
        duration_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        failure,
    })
}

fn run_step(conn: &mut Conn, step: &Step, migrations: Option<&Migrations>) -> std::result::Result<(), SqlTestFailure> {
    match step {
        Step::Statement { statement, substituted, expect } => check(conn, statement, expect).map_err(|m| {
            let server = m.position.filter(|_| !substituted).map(|n| statement.locate(n));
            let Pos { line, col } = server.unwrap_or(statement.pos);
            SqlTestFailure { line, col, statement: Some(statement.shown().to_owned()), message: m.message, sqlstate: m.sqlstate }
        }),
        Step::Migrate { files: 0, .. } => Ok(()),
        Step::Migrate { pos, files } => {
            let m = migrations.expect("a schema test has no migrate step");
            migrate(conn, m, *files).map_err(|e| {
                let e = ApiError::from(&e);
                SqlTestFailure { line: pos.line, col: pos.col, statement: None, message: e.message, sqlstate: e.sqlstate }
            })
        }
    }
}

/// Apply the next `files` files, in a session as `migrate apply` would open it.
fn migrate(conn: &mut Conn, m: &Migrations, files: usize) -> Result<()> {
    conn.batch(RESET_SESSION)?;
    migrate_apply::apply_with_conn(conn, &m.dir, &ApplyOptions { limit: Some(files), ..m.apply.clone() })?;
    conn.batch(RESET_SESSION)?;
    Ok(())
}

/// Why a statement did not do what was expected.
struct Mismatch {
    message: String,
    sqlstate: Option<String>,
    /// The server's position in the statement, for an error it was not expected to give.
    position: Option<u32>,
}

impl From<String> for Mismatch {
    fn from(message: String) -> Mismatch {
        Mismatch { message, sqlstate: None, position: None }
    }
}

impl From<pgmig_conn::Error> for Mismatch {
    fn from(e: pgmig_conn::Error) -> Mismatch {
        Mismatch { message: e.to_string(), position: e.position, sqlstate: e.code }
    }
}

fn check(conn: &mut Conn, s: &Statement, expect: &Expect) -> std::result::Result<(), Mismatch> {
    match expect {
        Expect::Success => Ok(migrate_apply::run_statement(conn, s)?),
        Expect::True => {
            let rows = if s.is_sensitive() { conn.query_sensitive(&s.sql)? } else { conn.query(&s.sql)? };
            match rows.as_slice() {
                [row] if row.len() == 1 => match row[0].as_deref() {
                    Some("t") => Ok(()),
                    Some("f") => Err("expected true, but it returned false".to_owned().into()),
                    None => Err("expected true, but it returned NULL".to_owned().into()),
                    Some(_) if s.is_sensitive() => Err("expected true, but it did not return a boolean".to_owned().into()),
                    Some(other) => Err(format!("expected true, but it returned {other:?}, which is not a boolean").into()),
                },
                rows => {
                    let columns = rows.first().map_or(String::new(), |r| format!(" of {} column(s)", r.len()));
                    Err(format!("expected one row with one boolean column, but it returned {} row(s){columns}", rows.len()).into())
                }
            }
        }
        Expect::Error { code, text } => {
            let e = match migrate_apply::run_statement(conn, s) {
                Ok(()) => return Err(format!("expected {}, but it succeeded", expected_error(code, text)).into()),
                Err(e) => e,
            };
            // Without a SQLSTATE it is the connection that failed, not the statement.
            let same_code = e.code.is_some() && code.as_ref().is_none_or(|c| e.code.as_ref() == Some(c));
            if same_code && text.as_ref().is_none_or(|t| e.message.contains(t.as_str())) {
                return Ok(());
            }
            let found = Mismatch::from(e);
            Err(Mismatch { message: format!("expected {}, but it failed with: {}", expected_error(code, text), found.message), ..found })
        }
        // Only `no rows` can be expected of it.
        Expect::Rows(_) if s.is_sensitive() => match conn.query_sensitive(&s.sql)?.len() {
            0 => Ok(()),
            n => Err(format!("expected no rows, but it returned {n} row(s)").into()),
        },
        Expect::Rows(expected) => {
            let rows = conn.query(&s.sql)?;
            if rows == *expected {
                return Ok(());
            }
            Err(format!("expected {}\nbut it returned {}", show_rows(expected), show_rows(&rows)).into())
        }
    }
}

fn expected_error(code: &Option<String>, text: &Option<String>) -> String {
    let code = code.as_ref().map(|c| format!(" {c}")).unwrap_or_default();
    let text = text.as_ref().map(|t| format!(" saying {t:?}")).unwrap_or_default();
    format!("error{code}{text}")
}

/// How many rows a message shows of a result.
const SHOWN_ROWS: usize = 20;

/// Rows as `-- pgmig:expect row` takes them.
fn show_rows(rows: &[Vec<Option<String>>]) -> String {
    if rows.is_empty() {
        return "no rows".to_owned();
    }
    let value = |v: &Option<String>| match v {
        None => "NULL".to_owned(),
        Some(s) if s.is_empty() || s == "NULL" || s.trim() != s || s.contains(['|', '\'']) => format!("'{}'", s.replace('\'', "''")),
        Some(s) => s.clone(),
    };
    let mut out = format!("{} row{}:", rows.len(), if rows.len() == 1 { "" } else { "s" });
    for row in rows.iter().take(SHOWN_ROWS) {
        out.push_str("\n  ");
        out.push_str(&row.iter().map(value).collect::<Vec<_>>().join(" | "));
    }
    if rows.len() > SHOWN_ROWS {
        out.push_str(&format!("\n  ... and {} more", rows.len() - SHOWN_ROWS));
    }
    out
}
