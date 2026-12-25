//! `migrate apply --rollout`: the migrations applied to many databases, in stages.
//!
//! Stages run in order, and a stage's databases one after another in theirs. Every database of a
//! stage is tried, also after one failed, so one run tells which of them have the problem; the stage
//! then failed, and no later stage starts. Nothing is undone: a database that was migrated stays so,
//! and running the rollout again after a fix finds nothing to do there.
//!
//! A migration directory is opened once, however many databases use it: a git branch or a tag that moves
//! while the rollout runs does not give a later stage other migrations than the first one had.
//!
//! A stage of dry runs changes nothing, so a failure in it does not stop the ones after it: a dry run
//! of a rollout reports on every database.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::api::{ApiError, MigrateApplyRequest};
use crate::migrate_apply::{apply_dir, check_options};
use crate::{MigrateApplyReport, MigrationDir, Result};

/// Databases migrated before the next stage starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolloutStage {
    pub name: String,
    pub databases: Vec<RolloutDatabase>,
}

/// One database of a stage, and what to run there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolloutDatabase {
    /// What the report calls it (the CLI: its environment).
    pub name: String,
    pub apply: MigrateApplyRequest,
}

/// What a rollout did: every stage it was given, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateRollout {
    /// Whether every stage succeeded.
    pub succeeded: bool,
    pub stages: Vec<StageReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageReport {
    pub name: String,
    pub status: StageStatus,
    pub databases: Vec<DatabaseReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Succeeded,
    /// At least one of its databases failed.
    Failed,
    /// An earlier stage failed: none of its databases was connected to.
    NotRun,
}

/// One database's result: `report` when the run succeeded, `error` when it failed (a migration's
/// failure carries the report as far as it got), neither when its stage did not run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseReport {
    pub name: String,
    /// Its connection string, the password replaced by `***`.
    pub target: String,
    pub report: Option<MigrateApplyReport>,
    pub error: Option<ApiError>,
}

impl DatabaseReport {
    fn not_run(db: &RolloutDatabase) -> DatabaseReport {
        DatabaseReport { name: db.name.clone(), target: crate::config::redact(&db.apply.target), report: None, error: None }
    }
}

/// How a rollout is going, for [`migrate_rollout`]'s caller to show.
#[derive(Debug, Clone, Copy)]
pub enum RolloutEvent<'a> {
    Started { stage: &'a RolloutStage, database: &'a RolloutDatabase },
    Finished { stage: &'a RolloutStage, database: &'a DatabaseReport },
}

/// Applies each database's pending migrations ([`crate::migrate_apply`]), stage by stage, up to and
/// including the first stage that fails. Failures are in the result, not an `Err`.
pub fn migrate_rollout(stages: &[RolloutStage], on_event: &mut dyn FnMut(RolloutEvent<'_>)) -> MigrateRollout {
    let mut reports = Vec::with_capacity(stages.len());
    let mut stopped = false;
    let mut dirs = BTreeMap::new();
    for stage in stages {
        let mut status = if stopped { StageStatus::NotRun } else { StageStatus::Succeeded };
        let mut databases = Vec::with_capacity(stage.databases.len());
        for db in &stage.databases {
            let mut report = DatabaseReport::not_run(db);
            if !stopped {
                on_event(RolloutEvent::Started { stage, database: db });
                match apply(&db.apply, &mut dirs) {
                    Ok(r) => report.report = Some(r),
                    Err(e) => {
                        report.error = Some(e.into());
                        status = StageStatus::Failed;
                    }
                }
                on_event(RolloutEvent::Finished { stage, database: &report });
            }
            databases.push(report);
        }
        let dry_run = stage.databases.iter().all(|db| db.apply.options.dry_run);
        stopped |= status == StageStatus::Failed && !dry_run;
        reports.push(StageReport { name: stage.name.clone(), status, databases });
    }
    MigrateRollout { succeeded: reports.iter().all(|s| s.status == StageStatus::Succeeded), stages: reports }
}

/// [`crate::migrate_apply`] with the directory from `dirs`, the ones already open, by path.
fn apply<'a>(req: &'a MigrateApplyRequest, dirs: &mut BTreeMap<&'a Path, MigrationDir>) -> Result<MigrateApplyReport> {
    check_options(&req.options)?;
    if !dirs.contains_key(req.dir.as_path()) {
        dirs.insert(&req.dir, crate::open_migrations(&req.dir)?);
    }
    apply_dir(&req.target, &dirs[req.dir.as_path()], &req.options)
}
