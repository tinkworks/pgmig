//! Saved plans: the plan `schema apply` would run, written to a file together with the
//! fingerprints of the schema it was made from and the schema it makes, so that applying the file
//! runs exactly the SQL that was reviewed, and only on a database that is still as it was planned.
//!
//! The file is JSON (see [`SavedPlan`]). Applying it ([`apply_saved`]) fingerprints the target's
//! managed schema under the file's own options and refuses when that is not `from`. Between that
//! check and the plan's first statement another session can still change the schema: pgmig takes no
//! lock, so the check narrows the window (it is repeated right before the apply) without closing it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use pgmig_diff::CommentTarget;
use pgmig_model::{Model, QualName};
use serde::{Deserialize, Serialize};

use crate::{
    ApplyReport, Change, ColumnOrderWarning, Error, Options, Plan, Result, SequenceWarning, ShadowSpec, Skipped, Source, Suggestion,
    UncomparedView, UnusedHint,
};

/// The version of the file layout, `format` in the file. A file with another number is refused.
pub const FORMAT: u32 = 1;

/// A saved plan. Serialized as `{"format": 1, "pgmig_version": ..., "from": "h1:...", "to":
/// "h1:...", "options": {...}, "plan": {...}, "sql": "..."}`, with `"skipped"` after `to` when the
/// options' policy left changes out.
///
/// `plan` is what runs. `sql` is [`Plan::to_sql`] of it, there for whoever reads the file:
/// applying refuses a file whose `sql` is not its plan's, so editing one of them by hand cannot
/// make the reviewed text differ from the executed statements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedPlan {
    /// Always [`FORMAT`] for a file this version writes.
    pub format: u32,
    /// The version of pgmig that wrote the file. A refusal by another version says so.
    pub pgmig_version: String,
    /// The fingerprint ([`pgmig_model::fingerprint`]) of the target's managed objects when planned.
    pub from: String,
    /// The fingerprint of the desired state's managed objects.
    pub to: String,
    /// The changes the options' policy (`skip`) left out of the plan. When there are some, the
    /// result of applying is not expected to have fingerprint `to`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<Skipped>,
    /// Rename hints to consider (see [`crate::Rename`]), as the diff noted them when planning.
    /// Notes for the reader: not part of what runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<Suggestion>,
    /// `-- pgmig:rename` hints of the desired state that did not apply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unused_hints: Vec<UnusedHint>,
    /// Tables whose desired column order differs from the target's (Postgres cannot reorder
    /// columns, so no change is planned for them). Notes for the reader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ColumnOrderWarning>,
    /// Views planned as changed because they could not be compared. Notes for the reader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncompared_views: Vec<UncomparedView>,
    /// Identities replaced by a sequence that does not go on from their position ([`crate::SequenceWarning`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequence_warnings: Vec<SequenceWarning>,
    /// What is managed and how: the plan and both fingerprints are relative to these options.
    pub options: Options,
    /// The statements to run, schema-qualified, with their transaction units.
    pub plan: Plan,
    /// `plan` as a SQL script.
    pub sql: String,
    /// What `plan` names of a detached partition's copies of its parent's indexes and
    /// constraints: their names are not in `from`'s fingerprint (see [`partition_copies`]), so
    /// [`check_saved`] checks them against the target itself. Left out where there are none, and
    /// absent (hence unchecked) in files written before it was recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partition_copies: Vec<PartitionCopy>,
    /// The `NOT NULL` constraints whose name `plan` leaves to the next one, as the server picks it: `to` does not
    /// have their names, and [`apply_saved`] does not compare them. Left out where there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unnamed_not_null: Vec<UnnamedNotNull>,
}

/// One of [`SavedPlan::unnamed_not_null`]: a column and its table, as the plan leaves them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnnamedNotNull {
    pub table: QualName,
    pub column: String,
}

/// The columns of `to`, which a plan from `from` makes, whose names are not compared there but are in `from`.
pub(crate) fn unnamed_not_null(from: &Model, to: &Model) -> Vec<UnnamedNotNull> {
    let is_kept = |table: &QualName, column: &String| from.tables.get(table).is_some_and(|t| t.kept_not_null.contains(column));
    let of = |t: &pgmig_model::Table| {
        let columns = t.kept_not_null.iter().filter(|c| !is_kept(&t.name, c));
        columns.map(|c| UnnamedNotNull { table: t.name.clone(), column: c.clone() }).collect::<Vec<_>>()
    };
    to.tables.values().flat_map(of).collect()
}

/// One of [`SavedPlan::partition_copies`]: a copy the plan renames, drops, alters or comments on
/// after detaching its partition, named as the target has it while the table is still a partition
/// ([`pgmig_model::Table::inherited`]; a check or foreign key copy under its parent's name).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PartitionCopy {
    /// The detached partition.
    pub table: QualName,
    pub kind: PartitionCopyKind,
    /// The copy's name, in `table`'s schema.
    pub name: String,
}

/// Whether a [`PartitionCopy`] is an index or a constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartitionCopyKind {
    Index,
    Constraint,
}

impl PartitionCopy {
    /// The copy as a reader names it, for a refusal: `index public.t_2_v_idx`,
    /// `constraint public.t_2.t_2_pkey`.
    fn describe(&self) -> String {
        match self.kind {
            PartitionCopyKind::Index => format!("index {}", QualName::new(self.table.schema.clone(), self.name.clone())),
            PartitionCopyKind::Constraint => format!("constraint {}.{}", self.table, pgmig_model::quote_ident(&self.name)),
        }
    }
}

impl SavedPlan {
    /// Read a saved plan from JSON text: an unknown `format` is refused by name before anything
    /// else is read.
    pub fn parse(text: &str) -> Result<SavedPlan> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|e| Error::SavedPlan(format!("not valid JSON: {e}")))?;
        match value.get("format") {
            Some(f) if f.as_u64() == Some(u64::from(FORMAT)) => {}
            Some(f) => return Err(Error::SavedPlan(format!("format {f} is not supported (this pgmig reads format {FORMAT})"))),
            None => return Err(Error::SavedPlan("not a saved plan: it has no `format`".into())),
        }
        let saved: SavedPlan = serde_json::from_value(value).map_err(|e| Error::SavedPlan(e.to_string()))?;
        saved.check_consistent()?;
        Ok(saved)
    }

    /// Read the file at `path` ([`SavedPlan::parse`]).
    pub fn read(path: &Path) -> Result<SavedPlan> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Io { path: path.to_owned(), source })?;
        SavedPlan::parse(&text).map_err(|e| match e {
            Error::SavedPlan(m) => Error::SavedPlan(format!("{}: {m}", path.display())),
            e => e,
        })
    }

    /// The file's text: pretty JSON ending in a newline.
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("a saved plan is JSON");
        text.push('\n');
        text
    }

    /// Whether the plan is one this version runs and `sql` is its script.
    fn check_consistent(&self) -> Result<()> {
        if self.format != FORMAT {
            return Err(Error::SavedPlan(format!("format {} is not supported (this pgmig reads format {FORMAT})", self.format)));
        }
        if self.sql != self.plan.to_sql() {
            return Err(Error::SavedPlan(format!(
                "`sql` is not the SQL of `plan`: the file was edited, and what is shown would not be what runs{}",
                self.version_note()
            )));
        }
        Ok(())
    }

    /// When another version of pgmig wrote the file, a note saying so: that version may print SQL or
    /// fingerprint a schema differently, so a refusal is no sign the file or the target changed.
    fn version_note(&self) -> String {
        let this = env!("CARGO_PKG_VERSION");
        if self.pgmig_version == this {
            String::new()
        } else {
            format!(" (the plan was made with pgmig {}, this is pgmig {this}: plan again with this version)", self.pgmig_version)
        }
    }
}

/// `schema plan`: the plan `schema apply` would run for `target` and `desired`, saved with the
/// fingerprints of both sides. With `verify`, it is checked first ([`crate::verify_plan`]). `target`
/// is only read.
pub fn schema_plan_saved(target: &str, desired: &Source, shadow: &ShadowSpec, opts: &Options, verify: bool) -> Result<SavedPlan> {
    let d = crate::plan_apply_changes(target, desired, shadow, opts)?;
    if verify {
        crate::verify_plan_with(crate::Current::Model(&d.current), &d.plan, &d.to_full, &d.renames, shadow, opts)?;
    }
    Ok(SavedPlan {
        format: FORMAT,
        pgmig_version: env!("CARGO_PKG_VERSION").to_owned(),
        from: d.from_fingerprint,
        to: d.to_fingerprint,
        skipped: d.skipped,
        hints: d.suggestions,
        unused_hints: d.unused_hints,
        warnings: d.warnings,
        uncompared_views: d.uncompared_views,
        sequence_warnings: d.sequence_warnings,
        options: opts.clone(),
        sql: d.plan.to_sql(),
        plan: d.plan,
        partition_copies: partition_copies(&d.changes),
        unnamed_not_null: d.unnamed_not_null,
    })
}

/// The copies `changes` name: what a partition it detaches (without attaching it again) drops,
/// renames, alters or comments on of what it has from its parent, which a saved plan must find
/// under the same names in the target. Derived from the changes, as the planner derives its
/// ordering from the same lists ([`Change::DetachPartition`]'s `inherited_indexes` and
/// `inherited_constraints`), so the copies recorded are the ones the plan's statements name.
/// A copy is recorded under the table's name as the target has it, before any rename the plan
/// also makes ([`Change::RenameTable`]): the changes after that rename name the table as it
/// becomes, which the target does not have yet.
fn partition_copies(changes: &[Change]) -> Vec<PartitionCopy> {
    // A table's name once the plan has renamed it, by the name it has in the target.
    let mut renames = BTreeMap::<QualName, QualName>::new();
    for c in changes {
        if let Change::RenameTable { from, to } = c {
            renames.insert(QualName::new(from.schema.clone(), to.clone()), from.clone());
        }
    }
    let before = |table: &QualName| {
        let mut name = table.clone();
        for _ in 0..renames.len() {
            match renames.get(&name) {
                Some(old) => name = old.clone(),
                None => break,
            }
        }
        name
    };
    let (mut copies, mut rebound) = (BTreeMap::<QualName, (&[String], &[String])>::new(), BTreeSet::new());
    for c in changes {
        match c {
            Change::DetachPartition { table, inherited_indexes, inherited_constraints, .. } => {
                copies.insert(before(table), (inherited_indexes, inherited_constraints));
            }
            Change::AttachPartition { table, .. } => {
                rebound.insert(before(table));
            }
            _ => {}
        }
    }
    // A partition attached again keeps its copies under its parent's say-so, and the detach that
    // re-binds it names none.
    for t in &rebound {
        copies.remove(t);
    }
    let mut out = BTreeSet::new();
    for c in changes {
        let (table, name, kind) = match c {
            Change::DropIndex { table, index } => (table, &index.name, PartitionCopyKind::Index),
            Change::RenameIndex { table, from, .. } => (table, from, PartitionCopyKind::Index),
            Change::DropConstraint { table, constraint, .. } => (table, &constraint.name, PartitionCopyKind::Constraint),
            Change::RenameConstraint { table, from, .. } => (table, from, PartitionCopyKind::Constraint),
            Change::AlterConstraint { table, to } => (table, &to.name, PartitionCopyKind::Constraint),
            // A kept copy whose comment changes: `COMMENT ON INDEX`/`CONSTRAINT` names it too,
            // after the detach.
            Change::SetComment { target: CommentTarget::Index { table, name }, .. } => (table, name, PartitionCopyKind::Index),
            Change::SetComment { target: CommentTarget::Constraint { table, name }, .. } => (table, name, PartitionCopyKind::Constraint),
            _ => continue,
        };
        let table = before(table);
        let Some(&(indexes, constraints)) = copies.get(&table) else { continue };
        let names = match kind {
            PartitionCopyKind::Index => indexes,
            PartitionCopyKind::Constraint => constraints,
        };
        if names.contains(name) {
            out.insert(PartitionCopy { table, kind, name: name.clone() });
        }
    }
    out.into_iter().collect()
}

/// The model of the objects `opts` manages in the database at `target`.
fn target_managed(target: &str, opts: &Options) -> Result<Model> {
    Ok(opts.managed(&crate::load_model(&Source::Database(target.to_owned()), &ShadowSpec::default())?))
}

/// `s` as a SQL string literal.
fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Refuse `saved` unless it is consistent ([`Error::SavedPlan`]) and the managed schema of `target`
/// still has the fingerprint it was planned from ([`Error::PlanStale`]). A detached partition's
/// copies the plan names ([`SavedPlan::partition_copies`]) are not in that fingerprint, so they are
/// checked against the target too, by name ([`Error::PlanStaleCopy`]). Changes nothing.
pub fn check_saved(target: &str, saved: &SavedPlan) -> Result<()> {
    saved.check_consistent()?;
    saved.options.validate()?;
    let managed = target_managed(target, &saved.options)?;
    let actual = pgmig_model::fingerprint(&managed);
    if actual != saved.from {
        return Err(Error::PlanStale { expected: saved.from.clone(), actual, note: saved.version_note() });
    }
    // What the model proves: a key's or index's copy among the partition's inherited copies, and
    // a check copy by its parent's check of the same name — the model holds a check copy only
    // there, and the proxy is sound because a check copy cannot be renamed or dropped on the
    // partition itself, so the parent's check under that name is the copy. A foreign key copy
    // is in neither place (the model keeps only the parent's foreign key), yet it can be renamed
    // on the child alone, so those are checked against the child's own rows below.
    let in_model = |copy: &PartitionCopy| {
        managed.tables.get(&copy.table).is_some_and(|t| match copy.kind {
            PartitionCopyKind::Index => t.inherited.indexes.iter().any(|i| i.name == copy.name),
            PartitionCopyKind::Constraint => {
                t.inherited.constraints.iter().any(|c| c.name == copy.name)
                    || managed
                        .partition_ancestors(&copy.table)
                        .iter()
                        .any(|a| a.constraints.iter().any(|c| c.name == copy.name && c.kind == pgmig_model::ConstraintKind::Check))
            }
        })
    };
    let unresolved: Vec<&PartitionCopy> = saved.partition_copies.iter().filter(|c| !in_model(c)).collect();
    // The foreign key copies among them, by the names the target's child tables have them under.
    let mut child_fks: BTreeSet<(QualName, String)> = BTreeSet::new();
    let fk_tables: BTreeSet<&QualName> = unresolved.iter().filter(|c| c.kind == PartitionCopyKind::Constraint).map(|c| &c.table).collect();
    if !fk_tables.is_empty() {
        let mut conn = crate::Conn::connect(target)?;
        for table in fk_tables {
            let sql = format!(
                "SELECT c.conname FROM pg_constraint c \
                 JOIN pg_class t ON t.oid = c.conrelid \
                 JOIN pg_namespace n ON n.oid = t.relnamespace \
                 WHERE n.nspname = {} AND t.relname = {} AND c.contype = 'f'",
                literal(&table.schema),
                literal(&table.name)
            );
            for row in conn.query(&sql)? {
                if let Some(Some(name)) = row.first() {
                    child_fks.insert((table.clone(), name.clone()));
                }
            }
        }
    }
    for copy in &saved.partition_copies {
        let present =
            in_model(copy) || (copy.kind == PartitionCopyKind::Constraint && child_fks.contains(&(copy.table.clone(), copy.name.clone())));
        if !present {
            return Err(Error::PlanStaleCopy { copy: copy.describe(), note: saved.version_note() });
        }
    }
    Ok(())
}

/// What [`apply_saved`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedApplied {
    pub report: ApplyReport,
    /// The fingerprint of the target's managed schema after the plan ran.
    pub fingerprint: String,
    /// Whether `fingerprint` was compared with the plan's `to`: not when the policy skipped changes,
    /// since the result is then expected to differ.
    pub compared: bool,
}

/// `schema apply --plan`: [`check_saved`], then run the plan ([`crate::apply`]: its units, commit
/// points and statements outside a transaction), then fingerprint the target again. When that is not
/// the plan's `to`, but for the names in [`SavedPlan::unnamed_not_null`] (and the policy skipped nothing), the changes stay applied and the result is
/// [`Error::PlanDiverged`], so that a caller notices.
pub fn apply_saved(target: &str, saved: &SavedPlan) -> Result<SavedApplied> {
    check_saved(target, saved)?;
    let report = crate::apply(target, &saved.plan)?;
    let mut made = target_managed(target, &saved.options)?;
    let fingerprint = pgmig_model::fingerprint(&made);
    let compared = saved.skipped.is_empty();
    for UnnamedNotNull { table, column } in &saved.unnamed_not_null {
        if let Some(t) = made.tables.get_mut(table) {
            t.kept_not_null.insert(column.clone());
        }
    }
    if compared && pgmig_model::fingerprint(&made) != saved.to {
        return Err(Error::PlanDiverged { expected: saved.to.clone(), actual: fingerprint, statements: report.statements });
    }
    Ok(SavedApplied { report, fingerprint, compared })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved() -> SavedPlan {
        let plan = Plan { statements: vec!["CREATE SCHEMA app".into()], ..Plan::default() };
        SavedPlan {
            format: FORMAT,
            pgmig_version: "0".into(),
            from: "h1:a".into(),
            to: "h1:b".into(),
            skipped: Vec::new(),
            hints: Vec::new(),
            unused_hints: Vec::new(),
            warnings: Vec::new(),
            uncompared_views: Vec::new(),
            sequence_warnings: Vec::new(),
            options: Options::default(),
            sql: plan.to_sql(),
            plan,
            partition_copies: Vec::new(),
            unnamed_not_null: Vec::new(),
        }
    }

    #[test]
    fn round_trips_and_checks_its_sql() {
        let s = saved();
        assert_eq!(SavedPlan::parse(&s.to_json()).expect("parse"), s);
        let tampered = s.to_json().replace("CREATE SCHEMA app;", "DROP SCHEMA app;");
        assert!(matches!(SavedPlan::parse(&tampered), Err(Error::SavedPlan(m)) if m.contains("`sql` is not the SQL of `plan`")));
    }

    #[test]
    fn refuses_other_formats_by_name() {
        let other = saved().to_json().replace("\"format\": 1", "\"format\": 2");
        assert!(matches!(SavedPlan::parse(&other), Err(Error::SavedPlan(m)) if m.contains("format 2 is not supported")));
        assert!(matches!(SavedPlan::parse("{}"), Err(Error::SavedPlan(m)) if m.contains("no `format`")));
        assert!(matches!(SavedPlan::parse("nope"), Err(Error::SavedPlan(_))));
    }
}
