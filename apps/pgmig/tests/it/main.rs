// One integration-test binary for the crate: one module per area.
mod apply;
mod apply_report;
mod attributes;
mod clean;
mod concurrent_indexes;
mod config;
mod drift;
mod drift_webhook;
#[cfg(unix)]
mod edit;
mod filters;
mod fmt;
mod json;
mod lint;
mod lock_safe_constraints;
mod lsp;
mod migrate;
mod migrate_down;
mod plan_options;
mod policy;
mod policy_rules;
mod remote;
mod rename_hints;
mod rollout;
mod saved_plan;
mod schema_lint;
mod schema_views;
#[cfg(unix)]
mod sources;
mod sql_test;
mod support;
