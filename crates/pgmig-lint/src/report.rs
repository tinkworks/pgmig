//! Findings and their reporters: text, JSON and GitHub annotations.

use std::fmt::Write as _;
use std::path::PathBuf;

use serde::Serialize;

use crate::config::Level;

/// One rule firing on one statement. `level` is never [`Level::Off`]: an off rule
/// produces no findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub file: PathBuf,
    pub line: u32,
    pub col: u32,
    pub rule: String,
    pub level: Level,
    pub message: String,
}

/// Every finding of a lint run, with the counts of each level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub errors: usize,
    pub warnings: usize,
}

impl Report {
    pub fn new(findings: Vec<Finding>) -> Report {
        let errors = findings.iter().filter(|f| f.level == Level::Error).count();
        let warnings = findings.iter().filter(|f| f.level == Level::Warn).count();
        Report { findings, errors, warnings }
    }

    pub fn has_errors(&self) -> bool {
        self.errors > 0
    }

    /// `file:line:col: level [rule]: message`, one per line; empty when there are none.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(out, "{}:{}:{}: {} [{}]: {}", f.file.display(), f.line, f.col, f.level, f.rule, f.message);
        }
        out
    }

    /// One GitHub workflow command per finding (`::error file=...,line=...::...`);
    /// empty when there are none.
    pub fn to_github(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let command = match f.level {
                Level::Error => "error",
                Level::Warn | Level::Off => "warning",
            };
            let _ = writeln!(
                out,
                "::{command} file={},line={},col={},title={}::{}",
                escape_property(&f.file.display().to_string()),
                f.line,
                f.col,
                escape_property(&f.rule),
                escape_data(&f.message),
            );
        }
        out
    }

    /// The report as one JSON document: `{"findings": [...], "errors": n, "warnings": n}`.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Escapes for the data part of a workflow command: `%`, CR and LF.
fn escape_data(s: &str) -> String {
    s.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A")
}

/// Escapes for a command property value: [`escape_data`] plus `:` and `,`.
fn escape_property(s: &str) -> String {
    escape_data(s).replace(':', "%3A").replace(',', "%2C")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_follow_the_workflow_command_rules() {
        assert_eq!(escape_data("a%b\nc\rd"), "a%25b%0Ac%0Dd");
        assert_eq!(escape_property("a%b:c,d\ne"), "a%25b%3Ac%2Cd%0Ae");
    }
}
