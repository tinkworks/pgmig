// One integration-test binary for the crate: one module per area.
mod api;
mod apply;
mod casts;
mod checkpoint;
mod clean;
mod concurrent_indexes;
mod corpus;
mod drift;
// These tests hold a pgmem server directly (as the caller's database), so they need the test
// harness's pgmem, which the `shadow` feature enables.
#[cfg(feature = "shadow")]
mod embedded;
mod extensions;
mod filters;
mod fingerprint;
mod fmt;
mod fork;
mod functions;
mod generated;
mod import;
mod inspect;
mod library;
mod lint_files;
mod load;
mod lock_safe_constraints;
mod locks;
mod many_tables;
mod migrate;
mod migrate_apply;
mod migrate_diff;
mod migrate_down;
mod migrate_layouts;
mod migrate_maintain;
mod migrate_resume;
mod migrate_status;
mod not_null_names;
mod partitions;
mod policy;
mod quoting;
mod reference_data;
mod rename_hints;
mod revisions;
#[cfg(feature = "shadow")]
mod same_views;
mod saved_plan;
mod scaling;
mod schema_diagram;
mod schema_migrations;
mod schema_stats;
mod search_path;
mod sensitive;
#[cfg(unix)]
mod sources;
mod sql_test;
mod support;
mod types;
mod validate;
mod verify;
mod views;
