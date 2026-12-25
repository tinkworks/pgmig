//! Reading `.test.sql` files into [`TestCase`]s, before any database is opened: every mistake in the
//! directives of any file is reported, whichever tests are selected. [`crate::sql_test`] has the format.

use std::path::{Path, PathBuf};

use pgmig_sql::{Directive, Pos, Statement};

use crate::{Error, MigrationDir, Result};

/// The end of a test file's name. Such files in a desired-state directory are not part of the state.
pub(crate) const SUFFIX: &str = ".test.sql";

pub(crate) fn is_test_file(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(SUFFIX))
}

/// One test, or one case of a table-driven test, ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TestCase {
    pub file: PathBuf,
    pub name: String,
    pub case: Option<String>,
    /// The `-- pgmig:test` line, or the `-- pgmig:case` line.
    pub pos: Pos,
    pub steps: Vec<Step>,
}

impl TestCase {
    /// What `--run` matches: `<test>` or `<test>/<case>`.
    pub fn full_name(&self) -> String {
        full_name(&self.name, self.case.as_deref())
    }
}

pub(crate) fn full_name(name: &str, case: Option<&str>) -> String {
    match case {
        Some(case) => format!("{name}/{case}"),
        None => name.to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    Statement {
        statement: Statement,
        /// Values of a case were put in, so the server's positions are not positions in the file.
        substituted: bool,
        expect: Expect,
    },
    /// Apply the next `files` migrations.
    Migrate { pos: Pos, files: usize },
}

/// What a statement must do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Expect {
    /// Not fail.
    Success,
    /// Return one row with one column that is true.
    True,
    /// Fail with an error of the server, with this SQLSTATE and this text in its message.
    Error { code: Option<String>, text: Option<String> },
    /// Return exactly these rows, in this order.
    Rows(Vec<Vec<Option<String>>>),
}

/// A statement or migration step as written, before the values of a case are put in.
enum RawStep {
    Statement { statement: Statement, expect: Vec<Directive> },
    Migrate(Directive),
}

struct RawTest {
    name: String,
    pos: Pos,
    cases: Vec<RawCase>,
    steps: Vec<RawStep>,
}

struct RawCase {
    name: String,
    pos: Pos,
    values: Vec<(String, String)>,
}

/// The tests of the file at `path`. `migrations` is the directory `-- pgmig:migrate` steps through;
/// `None` for schema tests, which have no such step.
pub(crate) fn parse(path: &Path, text: &str, migrations: Option<&MigrationDir>) -> Result<Vec<TestCase>> {
    let file = pgmig_sql::split(text).map_err(|source| Error::Split { path: path.to_owned(), source })?;
    let parser = Parser { path, migrations };
    let (shared, tests) = parser.group(text, file)?;
    if tests.is_empty() {
        return Err(parser.bad(Pos { line: 1, col: 1 }, "no tests in this file: start each with `-- pgmig:test <name>`"));
    }
    let mut out = Vec::new();
    for test in &tests {
        if test.steps.is_empty() {
            return Err(parser.bad(test.pos, "this test has no statements"));
        }
        if test.cases.is_empty() {
            out.push(parser.build(&shared, test, None)?);
        }
        for case in &test.cases {
            out.push(parser.build(&shared, test, Some(case))?);
        }
    }
    Ok(out)
}

struct Parser<'a> {
    path: &'a Path,
    migrations: Option<&'a MigrationDir>,
}

impl Parser<'_> {
    fn bad(&self, pos: Pos, message: impl Into<String>) -> Error {
        Error::Directive { path: self.path.to_owned(), pos, message: message.into() }
    }

    /// The steps before the first test, which every test starts with, and the tests.
    fn group(&self, text: &str, file: pgmig_sql::File) -> Result<(Vec<RawStep>, Vec<RawTest>)> {
        let lines: Vec<&str> = text.split('\n').collect();
        let mut shared = Vec::new();
        let mut tests: Vec<RawTest> = Vec::new();
        let mut loose = file.directives.into_iter().peekable();
        for mut statement in file.statements {
            while let Some(d) = loose.next_if(|d| d.pos < statement.pos) {
                self.directive(&lines, d, &mut shared, &mut tests)?;
            }
            let (own, above): (Vec<_>, Vec<_>) =
                std::mem::take(&mut statement.directives).into_iter().partition(|d| d.name == "expect" || d.name == pgmig_sql::SENSITIVE);
            for d in above {
                if d.pos > statement.pos {
                    return Err(self.bad(d.pos, format!("pgmig:{} must come before a statement, not inside one", d.name)));
                }
                self.directive(&lines, d, &mut shared, &mut tests)?;
            }
            let (sensitive, expect): (Vec<_>, Vec<_>) = own.into_iter().partition(|d| d.name == pgmig_sql::SENSITIVE);
            if let Some(d) = expect.iter().find(|d| d.pos < statement.pos && follows_code(&lines, d.pos)) {
                return Err(self.bad(d.pos, EXPECT_PLACE));
            }
            statement.directives = sensitive;
            steps(&mut shared, &mut tests).push(RawStep::Statement { statement, expect });
        }
        for d in loose {
            self.directive(&lines, d, &mut shared, &mut tests)?;
        }
        Ok((shared, tests))
    }

    /// Any directive but the ones that belong to a statement.
    fn directive(&self, lines: &[&str], d: Directive, shared: &mut Vec<RawStep>, tests: &mut Vec<RawTest>) -> Result<()> {
        if d.name == "expect" {
            return Err(self.bad(d.pos, EXPECT_PLACE));
        }
        if follows_code(lines, d.pos) {
            return Err(self.bad(d.pos, format!("pgmig:{} must be on a line of its own", d.name)));
        }
        match d.name.as_str() {
            "test" => {
                if d.args.is_empty() {
                    return Err(self.bad(d.pos, "pgmig:test needs a name"));
                }
                if let Some(first) = tests.iter().find(|t| t.name == d.args) {
                    return Err(self.bad(d.pos, format!("line {} already has a test named {:?}", first.pos.line, d.args)));
                }
                tests.push(RawTest { name: d.args, pos: d.pos, cases: Vec::new(), steps: Vec::new() });
            }
            "case" => {
                let Some(test) = tests.last_mut().filter(|t| t.steps.is_empty()) else {
                    return Err(self.bad(d.pos, "pgmig:case must come after a pgmig:test and before the test's first statement"));
                };
                let case = self.case(&d)?;
                if test.cases.iter().any(|c| c.name == case.name) {
                    return Err(self.bad(d.pos, format!("this test already has a case named {:?}", case.name)));
                }
                if let Some(first) = test.cases.first()
                    && !(first.values.len() == case.values.len()
                        && case.values.iter().all(|(k, _)| first.values.iter().any(|(f, _)| f == k)))
                {
                    let names: Vec<&str> = first.values.iter().map(|(k, _)| k.as_str()).collect();
                    return Err(self.bad(d.pos, format!("every case of a test sets the same names, here {}", names.join(", "))));
                }
                test.cases.push(case);
            }
            "migrate" => {
                if self.migrations.is_none() {
                    return Err(self.bad(
                        d.pos,
                        "pgmig:migrate belongs in a migration test (`migrate test`): a schema test runs on the desired state",
                    ));
                }
                if d.args.is_empty() {
                    return Err(self.bad(d.pos, "pgmig:migrate needs a version, a file name or `latest`"));
                }
                steps(shared, tests).push(RawStep::Migrate(d));
            }
            name => {
                return Err(self.bad(
                    d.pos,
                    format!("pgmig:{name} is not a directive of test files (they have test, case, expect, migrate and sensitive)"),
                ));
            }
        }
        Ok(())
    }

    /// `<name>: <key>=<value> ...`. The messages leave the values out: one may be a secret.
    fn case(&self, d: &Directive) -> Result<RawCase> {
        let syntax = || self.bad(d.pos, "expected `-- pgmig:case <name>: <key>=<value> ...`, a value with spaces in single quotes");
        let (name, rest) = d.args.split_once(':').ok_or_else(syntax)?;
        let name = name.trim();
        if name.is_empty() {
            return Err(syntax());
        }
        let mut values: Vec<(String, String)> = Vec::new();
        for word in words(rest).ok_or_else(|| self.bad(d.pos, "a single quote in this case is not closed"))? {
            let (key, value) = word.split_once('=').ok_or_else(syntax)?;
            if !is_key(key) || value.is_empty() {
                return Err(syntax());
            }
            if values.iter().any(|(k, _)| k == key) {
                return Err(self.bad(d.pos, format!("this case sets {key} twice")));
            }
            values.push((key.to_owned(), value.to_owned()));
        }
        if values.is_empty() {
            return Err(syntax());
        }
        Ok(RawCase { name: name.to_owned(), pos: d.pos, values })
    }

    fn build(&self, shared: &[RawStep], test: &RawTest, case: Option<&RawCase>) -> Result<TestCase> {
        let mut steps = Vec::with_capacity(shared.len() + test.steps.len());
        let mut applied = 0;
        let mut used = Vec::new();
        for step in shared {
            steps.push(self.step(step, None, &mut applied, &mut used)?);
        }
        for step in &test.steps {
            steps.push(self.step(step, case, &mut applied, &mut used)?);
        }
        if let Some(case) = case
            && let Some((key, _)) = case.values.iter().find(|(k, _)| !used.contains(k))
        {
            return Err(self.bad(case.pos, format!("${{{key}}} is in no statement of this test")));
        }
        if self.migrations.is_some() && !steps.iter().any(|s| matches!(s, Step::Migrate { .. })) {
            return Err(self.bad(test.pos, "this migration test has no `-- pgmig:migrate <version>`, so it tests no migration"));
        }
        Ok(TestCase {
            file: self.path.to_owned(),
            name: test.name.clone(),
            case: case.map(|c| c.name.clone()),
            pos: case.map_or(test.pos, |c| c.pos),
            steps,
        })
    }

    /// `applied` is the number of migrations applied before this step, and after it on return; the
    /// names of the case's values it needs are added to `used`.
    fn step(&self, raw: &RawStep, case: Option<&RawCase>, applied: &mut usize, used: &mut Vec<String>) -> Result<Step> {
        let mut fill = |text: &str, pos: Pos| match case {
            Some(case) => substitute(text, &case.values, used)
                .map_err(|name| self.bad(pos, format!("${{{name}}} is not set by the cases of this test"))),
            None => Ok(text.to_owned()),
        };
        match raw {
            RawStep::Statement { statement, expect } => {
                let sql = fill(&statement.sql, statement.pos)?;
                let mut filled = Vec::with_capacity(expect.len());
                for d in expect {
                    filled.push(Directive { args: fill(&d.args, d.pos)?, ..d.clone() });
                }
                let expect = self.expect(&filled, statement.is_sensitive())?;
                let substituted = sql != statement.sql;
                Ok(Step::Statement { statement: Statement { sql, ..statement.clone() }, substituted, expect })
            }
            RawStep::Migrate(d) => {
                let dir = self.migrations.expect("refused without a directory");
                let to = fill(&d.args, d.pos)?;
                let target = if to == "latest" {
                    dir.files().len()
                } else {
                    let file = dir.find(&to).map_err(|e| self.bad(d.pos, e.to_string()))?;
                    let at = dir.files().iter().position(|f| f.name == file.name);
                    at.ok_or_else(|| {
                        self.bad(d.pos, format!("{} is a checkpoint, and tests run the migrations: name one of them", file.name))
                    })? + 1
                };
                let files = target
                    .checked_sub(*applied)
                    .ok_or_else(|| self.bad(d.pos, "pgmig:migrate only goes forward, and this test is already past that version"))?;
                *applied = target;
                Ok(Step::Migrate { pos: d.pos, files })
            }
        }
    }

    fn expect(&self, directives: &[Directive], sensitive: bool) -> Result<Expect> {
        let Some(first) = directives.first() else { return Ok(Expect::Success) };
        let mut rows = Vec::new();
        for d in directives {
            let (kind, rest) = d.args.split_once(char::is_whitespace).unwrap_or((&d.args, ""));
            if kind == "row" {
                rows.push(self.row(rest, d.pos)?);
            } else if directives.len() > 1 {
                return Err(self.bad(d.pos, "a statement takes one pgmig:expect, or several `pgmig:expect row`"));
            }
        }
        if !rows.is_empty() {
            if sensitive {
                return Err(
                    self.bad(first.pos, "the rows of a sensitive statement are not shown, so they cannot be compared: use `expect true`")
                );
            }
            if let Some(i) = rows.iter().position(|r| r.len() != rows[0].len()) {
                return Err(self.bad(directives[i].pos, "this row does not have as many columns as the first"));
            }
            return Ok(Expect::Rows(rows));
        }
        let args = first.args.as_str();
        match args.split_once(char::is_whitespace).unwrap_or((args, "")) {
            ("true", "") => Ok(Expect::True),
            ("no", "rows") => Ok(Expect::Rows(Vec::new())),
            ("error", rest) => {
                let rest = rest.trim();
                let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let (code, text) = if is_sqlstate(word) { (Some(word.to_owned()), after.trim()) } else { (None, rest) };
                if sensitive && !text.is_empty() {
                    return Err(self.bad(first.pos, "the message about a sensitive statement is withheld, so only its SQLSTATE can be expected"));
                }
                Ok(Expect::Error { code, text: (!text.is_empty()).then(|| text.to_owned()) })
            }
            _ => Err(self.bad(
                first.pos,
                "expected `pgmig:expect true`, `pgmig:expect error [SQLSTATE] [text]`, `pgmig:expect row <value> | ...` or `pgmig:expect no rows`",
            )),
        }
    }

    /// `1 | ada | NULL | 'a | b'`.
    fn row(&self, text: &str, pos: Pos) -> Result<Vec<Option<String>>> {
        let mut out = Vec::new();
        let mut rest = text;
        loop {
            rest = rest.trim_start();
            let (value, after) = if rest.starts_with('\'') {
                let (value, after) = literal(rest).ok_or_else(|| self.bad(pos, "a single quote in this row is not closed"))?;
                let after = after.trim_start();
                if !(after.is_empty() || after.starts_with('|')) {
                    return Err(self.bad(pos, "after a quoted value a row goes on with `|`"));
                }
                (Some(value), after)
            } else {
                let (value, after) = rest.split_at(rest.find('|').unwrap_or(rest.len()));
                match value.trim_end() {
                    "" => return Err(self.bad(pos, "a row has an empty value: write '' for an empty string, NULL for null")),
                    "NULL" => (None, after),
                    value => (Some(value.to_owned()), after),
                }
            };
            out.push(value);
            match after.strip_prefix('|') {
                Some(after) => rest = after,
                None => return Ok(out),
            }
        }
    }
}

const EXPECT_PLACE: &str = "pgmig:expect must be on a line of its own directly above its statement (no blank line between), or inside it";

fn steps<'a>(shared: &'a mut Vec<RawStep>, tests: &'a mut [RawTest]) -> &'a mut Vec<RawStep> {
    match tests.last_mut() {
        Some(t) => &mut t.steps,
        None => shared,
    }
}

/// Whether something is before `pos` on its line: `SELECT 1; -- pgmig:expect true` would otherwise
/// be read as a directive of the next statement.
fn follows_code(lines: &[&str], pos: Pos) -> bool {
    lines[pos.line as usize - 1].chars().take(pos.col as usize - 1).any(|c| !c.is_whitespace())
}

fn is_key(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Five characters, digits and upper-case letters with at least one digit (every SQLSTATE has one).
fn is_sqlstate(s: &str) -> bool {
    s.len() == 5 && s.chars().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase()) && s.contains(|c: char| c.is_ascii_digit())
}

/// Split on whitespace outside single quotes, which stay; `None` when one is not closed.
fn words(text: &str) -> Option<Vec<&str>> {
    let mut quoted = false;
    let words = text.split(|c: char| {
        quoted ^= c == '\'';
        !quoted && c.is_whitespace()
    });
    let words = words.filter(|w| !w.is_empty()).collect();
    (!quoted).then_some(words)
}

/// The value of the SQL string literal `text` starts with, and what follows it.
fn literal(text: &str) -> Option<(String, &str)> {
    let mut value = String::new();
    let mut rest = text.strip_prefix('\'')?;
    loop {
        let (part, after) = rest.split_once('\'')?;
        value.push_str(part);
        match after.strip_prefix('\'') {
            Some(after) => {
                value.push('\'');
                rest = after;
            }
            None => return Some((value, after)),
        }
    }
}

/// `text` with each `${name}` replaced; the name when no value has it. Not a placeholder: `$${`,
/// where a dollar-quoted string starts (`$${"a": 1}$$`), and `${` before anything but a name and `}`.
fn substitute(text: &str, values: &[(String, String)], used: &mut Vec<String>) -> std::result::Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let name = from[2..].split_once('}').map(|(name, _)| name).filter(|n| is_key(n) && !out.ends_with('$'));
        let Some(name) = name else {
            out.push_str("${");
            rest = &from[2..];
            continue;
        };
        let (_, value) = values.iter().find(|(k, _)| k == name).ok_or_else(|| name.to_owned())?;
        out.push_str(value);
        if !used.iter().any(|u| u == name) {
            used.push(name.to_owned());
        }
        rest = &from[name.len() + 3..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(text: &str) -> Result<Vec<TestCase>> {
        parse(Path::new("t.test.sql"), text, None)
    }

    fn migrations() -> MigrationDir {
        let file = |name: &str| pgmig_migrate::File::new(name, "SELECT 1;").expect("file");
        MigrationDir::embedded(vec![file("1_a.sql"), file("2_b.sql"), file("3_c.sql")], None).expect("dir")
    }

    fn message(r: Result<Vec<TestCase>>) -> String {
        r.expect_err("refused").to_string()
    }

    /// The SQL and expectation of each statement.
    fn statements(t: &TestCase) -> Vec<(&str, &Expect)> {
        t.steps
            .iter()
            .filter_map(|s| match s {
                Step::Statement { statement, expect, .. } => Some((statement.sql.as_str(), expect)),
                Step::Migrate { .. } => None,
            })
            .collect()
    }

    fn row(values: &[&str]) -> Vec<Option<String>> {
        values.iter().map(|v| Some((*v).to_owned())).collect()
    }

    #[test]
    fn tests_start_with_the_shared_statements() {
        let tests = schema(
            "INSERT INTO t VALUES (1);\n\n-- pgmig:test one\n\n-- pgmig:expect true\nSELECT true;\n\
             -- pgmig:test two words\n-- pgmig:expect error 23505 duplicate key\nINSERT INTO t VALUES (1);\n\
             SELECT -- pgmig:expect row 1 | NULL | '' | 'it''s | x'\n 2;\n-- pgmig:expect no rows\nSELECT 3;\n",
        )
        .expect("parse");
        assert_eq!(tests.iter().map(TestCase::full_name).collect::<Vec<_>>(), ["one", "two words"]);
        assert_eq!(statements(&tests[0]), [("INSERT INTO t VALUES (1)", &Expect::Success), ("SELECT true", &Expect::True)]);
        let two = statements(&tests[1]);
        assert_eq!(two[1].1, &Expect::Error { code: Some("23505".into()), text: Some("duplicate key".into()) });
        let cells = vec![Some("1".to_owned()), None, Some(String::new()), Some("it's | x".to_owned())];
        assert_eq!(two[2].1, &Expect::Rows(vec![cells]));
        assert_eq!(two[3].1, &Expect::Rows(vec![]));
    }

    #[test]
    fn cases_fill_in_statements_and_expectations() {
        let tests = schema(
            "-- pgmig:test t\n-- pgmig:case zero: n=0 s='a b'\n-- pgmig:case big one: s='it''s' n=10\n\
             -- pgmig:expect row ${n} | ${s}\nSELECT ${n}, ${s}, $${n}$$, '${';\n",
        )
        .expect("parse");
        assert_eq!(tests.iter().map(TestCase::full_name).collect::<Vec<_>>(), ["t/zero", "t/big one"]);
        assert_eq!(statements(&tests[0]), [("SELECT 0, 'a b', $${n}$$, '${'", &Expect::Rows(vec![row(&["0", "a b"])]))]);
        assert_eq!(statements(&tests[1]), [("SELECT 10, 'it''s', $${n}$$, '${'", &Expect::Rows(vec![row(&["10", "it's"])]))]);
        assert_eq!(tests[1].pos.line, 3);
    }

    #[test]
    fn migrate_steps_count_files_forward() {
        let dir = migrations();
        let parse = |text: &str| parse(Path::new("m.test.sql"), text, Some(&dir));
        let tests =
            parse("-- pgmig:migrate 1\n\n-- pgmig:test t\nSELECT 1;\n-- pgmig:migrate 2_b.sql\nSELECT 2;\n-- pgmig:migrate latest\n")
                .expect("parse");
        let files: Vec<usize> = tests[0]
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Migrate { files, .. } => Some(*files),
                Step::Statement { .. } => None,
            })
            .collect();
        assert_eq!(files, [1, 1, 1]);
        for (text, expected) in [
            ("-- pgmig:test t\n-- pgmig:migrate 2\n-- pgmig:migrate 1\nSELECT 1;", "3:1: pgmig:migrate only goes forward"),
            ("-- pgmig:test t\n-- pgmig:migrate 9\nSELECT 1;", "2:1: "),
            ("-- pgmig:test t\n-- pgmig:migrate\nSELECT 1;", "needs a version"),
            ("-- pgmig:test t\nSELECT 1;", "tests no migration"),
        ] {
            let m = message(parse(text));
            assert!(m.contains(expected), "{text}: {m}");
        }
    }

    /// A checkpoint is not among the migrations a test applies, so its name gives no place to stop.
    #[test]
    fn a_checkpoint_is_no_migration_to_stop_at() {
        let file = |name: &str| pgmig_migrate::File::new(name, "SELECT 1;").expect("file");
        let files = ["1_a.sql", "2_b.sql", "2_b.checkpoint.sql", "3_c.sql"].map(file);
        let dir = MigrationDir::embedded(files.to_vec(), None).expect("dir");
        let parse = |to: &str| parse(Path::new("m.test.sql"), &format!("-- pgmig:test t\n-- pgmig:migrate {to}\nSELECT 1;"), Some(&dir));
        let m = message(parse("2_b.checkpoint.sql"));
        assert!(m.contains("2:1: 2_b.checkpoint.sql is a checkpoint"), "{m}");
        for to in ["2", "2_b.sql"] {
            assert!(matches!(parse(to).expect("parse")[0].steps[0], Step::Migrate { files: 2, .. }), "{to}");
        }
    }

    #[test]
    fn mistakes_are_errors_with_a_position() {
        for (text, expected) in [
            ("SELECT 1;", "1:1: no tests in this file"),
            ("-- pgmig:test\nSELECT 1;", "1:1: pgmig:test needs a name"),
            ("-- pgmig:test a\n", "1:1: this test has no statements"),
            ("-- pgmig:test a\nSELECT 1;\n-- pgmig:test a\nSELECT 1;", "3:1: line 1 already has a test named"),
            ("-- pgmig:test a\n-- pgmig:expect true\n\nSELECT 1;", "2:1: pgmig:expect must be on a line of its own"),
            ("-- pgmig:test a\nSELECT 1; -- pgmig:expect true\nSELECT 2;", "2:11: pgmig:expect must be on a line of its own"),
            ("-- pgmig:test a\nSELECT 1; -- pgmig:expect true", "2:11: pgmig:expect must be on a line of its own"),
            ("-- pgmig:test a\nSELECT 1; -- pgmig:test b\nSELECT 2;", "2:11: pgmig:test must be on a line of its own"),
            ("-- pgmig:test a\nSELECT\n-- pgmig:test b\n1;", "3:1: pgmig:test must come before a statement"),
            ("-- pgmig:test a\n-- pgmig:expects true\nSELECT 1;", "2:1: pgmig:expects is not a directive of test files"),
            ("-- pgmig:test a\n-- pgmig:expect false\nSELECT 1;", "2:1: expected `pgmig:expect true`"),
            ("-- pgmig:test a\n-- pgmig:expect true\n-- pgmig:expect error\nSELECT 1;", "a statement takes one pgmig:expect"),
            ("-- pgmig:test a\n-- pgmig:expect row 1\n-- pgmig:expect row 1 | 2\nSELECT 1;", "3:1: this row does not have as many"),
            ("-- pgmig:test a\n-- pgmig:expect row 1 |\nSELECT 1;", "empty value"),
            ("-- pgmig:test a\n-- pgmig:expect row 'a\nSELECT 1;", "not closed"),
            ("-- pgmig:test a\n-- pgmig:expect row 'a' b\nSELECT 1;", "goes on with `|`"),
            ("-- pgmig:test a\n-- pgmig:sensitive\n-- pgmig:expect row 1\nSELECT 1;", "sensitive"),
            ("-- pgmig:test a\n-- pgmig:sensitive\n-- pgmig:expect error 23505 x\nSELECT 1;", "withheld"),
            ("-- pgmig:test a\n-- pgmig:migrate 1\nSELECT 1;", "2:1: pgmig:migrate belongs in a migration test"),
            ("-- pgmig:case a: x=1\n-- pgmig:test a\nSELECT 1;", "1:1: pgmig:case must come after"),
            ("-- pgmig:test a\nSELECT 1;\n-- pgmig:case a: x=1\nSELECT 1;", "3:1: pgmig:case must come after"),
            ("-- pgmig:test a\n-- pgmig:case x=1\nSELECT 1;", "2:1: expected `-- pgmig:case <name>:"),
            ("-- pgmig:test a\n-- pgmig:case a: x=1 x=2\nSELECT ${x};", "sets x twice"),
            ("-- pgmig:test a\n-- pgmig:case a: x=1\n-- pgmig:case a: x=2\nSELECT ${x};", "3:1: this test already has a case"),
            (
                "-- pgmig:test a\n-- pgmig:case a: x=1\n-- pgmig:case b: y=2\nSELECT ${x};",
                "3:1: every case of a test sets the same names, here x",
            ),
            ("-- pgmig:test a\n-- pgmig:case a: x=1\nSELECT 1;", "2:1: ${x} is in no statement"),
            ("-- pgmig:test a\n-- pgmig:case a: x=1\nSELECT ${x}, ${y};", "3:1: ${y} is not set"),
        ] {
            let m = message(schema(text));
            assert!(m.starts_with("t.test.sql:") && m.contains(expected), "{text}\n{m}");
        }
    }

    #[test]
    fn sqlstates_are_told_from_words() {
        assert!(is_sqlstate("23505") && is_sqlstate("P0001") && is_sqlstate("XX000"));
        assert!(!is_sqlstate("TABLE") && !is_sqlstate("value") && !is_sqlstate("2350"));
    }
}
