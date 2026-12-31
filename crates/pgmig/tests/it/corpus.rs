//! The diff corpus: `corpus/<area>/<case>/{from.sql,to.sql,plan.sql}`, and optionally `options.toml`.
//!
//! For each case: load `from` into a target and `to` into a shadow, diff, compare the plan with
//! `plan.sql` (`PGMIG_BLESS=1` rewrites it), apply the plan to the target (one transaction per
//! transactional [`pgmig::Plan::units`] entry, each non-transactional statement on its own outside
//! one), and check that nothing is left to change. Then run `after.sql`, if the case has one, on the
//! target: it uses the migrated data, and an error in it fails the case. On Postgres the plan is also applied
//! to a second copy of `from`, statement by statement, to compare its locks with the lock table.
//!
//! What `to.sql` leaves in the shadow is also compared with what `to.sql` leaves once `schema fmt` rewrote it
//! (they must be the same) and, on Postgres, with what `to.sql` leaves in pgmem. That is the default setup, a
//! pgmem shadow and a Postgres target: a difference is a change each apply makes again. The cases that differ
//! must be exactly those in `corpus/pgmem_shadow_drift.txt`.
//!
//! A `-- pgmig:rename` hint in `to.sql` is applied as `schema diff` applies it: the plan starts with
//! the renames, and the rest is diffed against `from` as it is once they ran (see
//! [`pgmig_diff::rename`]). A hint that does not apply changes nothing.
//!
//! `-- pgmig:data` in `to.sql` declares rows as it does for `schema diff`: the plan gives the target the
//! rows `to.sql` leaves in the shadow, and once applied no row is left to change either.
//!
//! Postgres before 18 does not name `NOT NULL` constraints, so a plan that renames one is another there:
//! `plan.before-18.sql` holds it, and is there only when it differs from `plan.sql`. A run on a server that
//! names them checks (and blesses) both.
//!
//! `options.toml` sets the case's plan options; a missing file is the defaults, and an unknown key
//! or a value of the wrong type fails the case. The keys are those of [`pgmig::PlanOptions`]:
//! `concurrent_indexes`, `if_exists`, `cascade`, `not_valid_constraints`, `set_not_null_via_check`
//! and `matview_no_data` (booleans, default false). `min_version = 17` is for a plan that needs a statement
//! of Postgres 17: on an older server the planner must refuse the case and name that version, unless the server
//! already refuses `from.sql` as a feature it does not have (SQLSTATE 0A000).
//!
//! On pgmem, the failing cases must be exactly those in `corpus/pgmem_known_failures.txt`; on Postgres,
//! every case must pass.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use pgmig::{
    Change, Conn, Model, PlanOptions, ShadowSpec, declared_data, diff, diff_with_casts, inspect, plan_with, reference_data_changes,
    rename_hints, renamed_copy, resolve,
};

use crate::fmt::formatted;
use crate::locks::{check_corpus_plan, major};
use crate::support::{TestDb, backend_name, postgres_dsn, shadow};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus")
}

fn cases() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for area in dirs(&root()) {
        for case in dirs(&area) {
            let name = format!("{}/{}", file_name(&area), file_name(&case));
            out.push((name, case));
        }
    }
    out
}

fn dirs(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> =
        fs::read_dir(p).expect("read corpus dir").filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    v.sort();
    v
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn read_opt(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

/// The plan options of the case in `dir`: `options.toml`, or the defaults. `server_version` is the case's
/// `min_version`.
fn case_options(dir: &Path) -> Result<PlanOptions, String> {
    let text = read_opt(&dir.join("options.toml"));
    let table: toml::Table = text.parse().map_err(|e| format!("options.toml: {e}"))?;
    let mut opts = PlanOptions::default();
    for (key, value) in &table {
        match (key.as_str(), value) {
            ("concurrent_indexes", toml::Value::Boolean(b)) => opts.concurrent_indexes = *b,
            ("if_exists", toml::Value::Boolean(b)) => opts.if_exists = *b,
            ("cascade", toml::Value::Boolean(b)) => opts.cascade = *b,
            ("not_valid_constraints", toml::Value::Boolean(b)) => opts.not_valid_constraints = *b,
            ("set_not_null_via_check", toml::Value::Boolean(b)) => opts.set_not_null_via_check = *b,
            ("matview_no_data", toml::Value::Boolean(b)) => opts.matview_no_data = *b,
            ("min_version", v) => {
                let major = v.as_integer().and_then(|n| u32::try_from(n).ok());
                opts.server_version = Some(major.ok_or("options.toml: min_version: expected a Postgres major version")?);
            }
            (
                "concurrent_indexes" | "if_exists" | "cascade" | "not_valid_constraints" | "set_not_null_via_check" | "matview_no_data",
                _,
            ) => {
                return Err(format!("options.toml: {key}: expected a boolean"));
            }
            _ => {
                return Err(format!(
                    "options.toml: unknown key `{key}` (expected `concurrent_indexes`, `if_exists`, `cascade`, \
                     `not_valid_constraints`, `set_not_null_via_check`, `matview_no_data` or `min_version`)"
                ));
            }
        }
    }
    Ok(opts)
}

/// Runs one case. A desired state that pgmem sees differently does not fail it: it is added to `drifting`.
/// `Ok(false)` when the server is too old to hold the case, so nothing was compared.
fn run_case(name: &str, dir: &Path, known: &BTreeSet<String>, drifting: &mut BTreeMap<String, String>) -> Result<bool, String> {
    let target = TestDb::new();
    let mut conn = target.connect();
    let mut opts = case_options(dir)?;
    let version = major(&mut conn);
    let too_old_for = opts.server_version.replace(version).filter(|min| version < *min);
    let from = read_opt(&dir.join("from.sql"));
    if !from.trim().is_empty()
        && let Err(e) = conn.batch(&from)
    {
        // Such a server cannot hold the schema, so there is no plan to refuse.
        if too_old_for.is_some() && e.code.as_deref() == Some("0A000") {
            return Ok(false);
        }
        return Err(format!("loading from.sql into the target: {e}"));
    }
    let a = inspect(&mut conn).map_err(|e| format!("inspecting the target: {e}"))?;

    let to_sql = read_opt(&dir.join("to.sql"));
    let (mut sh, _shadow_db) = shadow();
    sh.load(&to_sql).map_err(|e| format!("loading to.sql into the shadow: {e}"))?;
    let b = inspect(sh.conn()).map_err(|e| format!("inspecting the shadow: {e}"))?;

    if let Some(difference) = pgmem_drift(&to_sql, &b, &mut sh) {
        drifting.insert(name.to_owned(), difference);
    }
    check_formatted(&to_sql, &b)?;

    let same = same_as(&a, &b)?;
    let mut changes = changes_with_hints(&a, &same, &to_sql, &mut sh)?;
    let rows = row_changes(&to_sql, &mut conn, &mut sh, &changes)?;
    let changes_of_rows = rows.clone();
    changes.extend(rows);
    if let Some(min_version) = too_old_for {
        return match plan_with(&changes, &opts) {
            Err(e) if e.to_string().contains(&format!("Postgres {min_version} is the first")) => Ok(true),
            other => Err(format!("Postgres {version} is older than min_version, but the plan is not refused for it: {other:?}")),
        };
    }
    let planned = plan_with(&changes, &opts).map_err(|e| format!("planning: {e}"))?;
    let sql = planned.to_sql();
    let plan_file = dir.join("plan.sql");
    // A server that names no `NOT NULL` constraint has a plan of its own, if the case has one.
    let unnamed_file = dir.join("plan.before-18.sql");
    let plan_file = if !a.names_not_null && unnamed_file.exists() { unnamed_file.clone() } else { plan_file };
    let write = bless() && should_write_plan(postgres_dsn().is_some(), name, known);
    if bless() && !write {
        println!("bless: skipped {name} (known pgmem failure; its plan.sql is hand-written from Postgres)");
    }
    if write {
        fs::write(&plan_file, &sql).map_err(|e| format!("writing plan.sql: {e}"))?;
    } else {
        let expected = read_opt(&plan_file);
        if expected != sql {
            return Err(format!("plan differs from plan.sql (PGMIG_BLESS=1 to update)\n--- expected\n{expected}--- actual\n{sql}"));
        }
    }

    if a.names_not_null {
        let unnamed = Model { names_not_null: false, ..a.clone() };
        // Such a shadow has none of the names that `to.sql` writes either.
        let mut changes = changes_with_hints(&unnamed, &pgmig::with_reachable_names(&unnamed, &same), &to_sql, &mut sh)?;
        changes.extend(changes_of_rows);
        let unnamed = plan_with(&changes, &opts).map_err(|e| format!("planning for a server before 18: {e}"))?.to_sql();
        check_unnamed_plan(&unnamed_file, (unnamed != sql).then_some(unnamed), write)?;
    }

    if postgres_dsn().is_some() {
        check_corpus_plan(&from, &changes, &opts).map_err(|e| format!("the plan does more than the lock table says:\n{e}"))?;
    }

    // One transaction per unit, a statement outside a transaction on its own: a new enum value is
    // only usable once committed, and `CREATE INDEX CONCURRENTLY` cannot run in a transaction.
    for unit in planned.units() {
        let script = planned.unit_sql(&unit);
        let script = if unit.transactional { format!("BEGIN;\n{script}COMMIT;") } else { script };
        conn.batch(&script).map_err(|e| format!("applying the plan: {e}\n{sql}"))?;
    }
    let applied = inspect(&mut conn).map_err(|e| format!("inspecting after apply: {e}"))?;
    let mut left = diff(&applied, &same_as(&applied, &b)?);
    left.extend(row_changes(&to_sql, &mut conn, &mut sh, &[])?);
    if !left.is_empty() {
        return Err(format!("changes left after applying the plan: {left:?}"));
    }
    if !diff(&b, &b).is_empty() {
        return Err("diff of the desired state with itself is not empty".into());
    }
    conn.batch(&read_opt(&dir.join("after.sql"))).map_err(|e| format!("running after.sql: {e}"))?;
    Ok(true)
}

/// The case has `plan.before-18.sql` only when the plan for a server without names of `NOT NULL`
/// constraints is another (`unnamed`), and it holds that plan; with `write` it is made so.
fn check_unnamed_plan(file: &Path, unnamed: Option<String>, write: bool) -> Result<(), String> {
    let found = file.exists().then(|| read_opt(file));
    if found == unnamed {
        return Ok(());
    }
    let done = match (&unnamed, write) {
        (Some(sql), true) => fs::write(file, sql),
        (None, true) => fs::remove_file(file),
        (_, false) => {
            let (expected, actual) =
                (found.unwrap_or_default(), unnamed.unwrap_or_else(|| "(the same as plan.sql: remove the file)".into()));
            return Err(format!("plan.before-18.sql differs (PGMIG_BLESS=1 to update)\n--- expected\n{expected}--- actual\n{actual}"));
        }
    };
    done.map_err(|e| format!("updating plan.before-18.sql: {e}"))
}

/// `to_sql` rewritten by `schema fmt` still describes `b`, the schema it described before.
fn check_formatted(to_sql: &str, b: &Model) -> Result<(), String> {
    let sql = formatted(to_sql);
    let (mut sh, _db) = shadow();
    sh.load(&sql).map_err(|e| format!("loading the formatted to.sql: {e}\n{sql}"))?;
    let after = inspect(sh.conn()).map_err(|e| format!("inspecting the formatted to.sql: {e}"))?;
    if after != *b {
        return Err(format!("the formatted to.sql describes another schema: {:?}\n{sql}", diff(b, &after)));
    }
    Ok(())
}

/// How `to_sql` loaded into pgmem differs from `on_postgres`, which it left in the Postgres shadow `sh`,
/// declared rows included. Nothing when the shadow is pgmem itself.
#[cfg(feature = "shadow")]
fn pgmem_drift(to_sql: &str, on_postgres: &Model, sh: &mut pgmig::Shadow) -> Option<String> {
    postgres_dsn()?;
    let mut pgmem = pgmig::Shadow::pgmem().expect("pgmem shadow");
    if let Err(e) = pgmem.load(to_sql) {
        return Some(format!("pgmem cannot load to.sql: {e}"));
    }
    let on_pgmem = inspect(pgmem.conn()).expect("inspect pgmem");
    let same = pgmig::same_views(on_postgres, &on_pgmem, &on_pgmem, &ShadowSpec::Pgmem).expect("compare views");
    let changes = diff(on_postgres, &same.to);
    if !changes.is_empty() {
        return Some(format!("{changes:?}"));
    }
    let declared = declared_data(Path::new("to.sql"), to_sql).expect("directives");
    let rows = reference_data_changes(&declared, sh.conn(), pgmem.conn(), &[]).expect("compare rows");
    (!rows.is_empty()).then(|| "declared rows are printed differently".to_owned())
}

#[cfg(not(feature = "shadow"))]
fn pgmem_drift(_: &str, _: &Model, _: &mut pgmig::Shadow) -> Option<String> {
    None
}

/// `b` with the views `a` already has, as `schema diff` compares them on this backend.
fn same_as(a: &Model, b: &Model) -> Result<Model, String> {
    let spec = postgres_dsn().map_or(ShadowSpec::Pgmem, ShadowSpec::Postgres);
    pgmig::same_views(a, b, b, &spec).map(|s| s.to).map_err(|e| format!("comparing views: {e}"))
}

/// The changes from `a` to `b` (loaded into `sh` from `to_sql`) with the hints `to_sql` carries.
fn changes_with_hints(a: &Model, b: &Model, to_sql: &str, sh: &mut pgmig::Shadow) -> Result<Vec<Change>, String> {
    let hints = rename_hints(Path::new("to.sql"), to_sql).map_err(|e| e.to_string())?;
    let renames: Vec<Change> = resolve(a, b, &hints).applied.into_iter().map(|(_, c)| c).collect();
    if renames.is_empty() {
        return Ok(diff_with_casts(a, b, sh.conn()));
    }
    // The renames run on a copy of `a` in a database of their own; a real Postgres shadow is one
    // database, so the copy gets another.
    let (spec, _db) = match postgres_dsn() {
        None => (ShadowSpec::Pgmem, None),
        Some(_) => {
            let db = TestDb::new();
            (ShadowSpec::Postgres(db.conninfo.clone()), Some(db))
        }
    };
    let renamed = renamed_copy(a, &renames, &spec).map_err(|e| format!("renaming a copy of from.sql: {e}"))?;
    let mut changes = renames;
    changes.extend(diff_with_casts(&renamed, b, sh.conn()));
    Ok(changes)
}

/// The changes that give the target the rows `to_sql` declares (and left in `sh`) once `changes` are
/// made. A renamed copy on Postgres is made in a database of its own, so `sh` still holds `to_sql`.
fn row_changes(to_sql: &str, target: &mut Conn, sh: &mut pgmig::Shadow, changes: &[Change]) -> Result<Vec<Change>, String> {
    let declared = declared_data(Path::new("to.sql"), to_sql).map_err(|e| e.to_string())?;
    reference_data_changes(&declared, target, sh.conn(), changes).map_err(|e| format!("comparing rows: {e}"))
}

fn bless() -> bool {
    std::env::var_os("PGMIG_BLESS").is_some()
}

/// Blessing on pgmem must not overwrite the hand-written plans of known pgmem failures; on real
/// Postgres every case is rewritten.
fn should_write_plan(on_postgres: bool, case: &str, known: &BTreeSet<String>) -> bool {
    on_postgres || !known.contains(case)
}

fn known_failures() -> BTreeSet<String> {
    listed("pgmem_known_failures.txt")
}

/// The cases a list in `corpus/` names, one per line with a `#` comment after it.
fn listed(file: &str) -> BTreeSet<String> {
    read_opt(&root().join(file)).lines().map(|l| l.split('#').next().unwrap_or("").trim().to_owned()).filter(|l| !l.is_empty()).collect()
}

/// The corpus runs as `SHARDS` tests, case `i` in shard `i % SHARDS` of the sorted case list, so
/// nextest runs them side by side: one test over every case was the longest test of the run by far,
/// and a run that hit its time limit started over from the first case.
const SHARDS: usize = 16;

/// Every case of shard `shard` against the backend. On Postgres each must pass, and those that drift must be
/// exactly the shard's entries of `pgmem_shadow_drift.txt`. On pgmem the failing cases of the shard must be
/// exactly its entries of `pgmem_known_failures.txt`.
fn run_shard(shard: usize) {
    let cases = cases();
    assert!(!cases.is_empty(), "no corpus cases under {}", root().display());
    // A shard past the end of a small corpus has nothing to run, which is fine.
    let mine: Vec<_> = cases.iter().enumerate().filter(|(i, _)| i % SHARDS == shard).map(|(_, case)| case).collect();

    let known = known_failures();
    let mut failed = BTreeSet::new();
    let mut drifting = BTreeMap::new();
    let mut compared: BTreeSet<&String> = mine.iter().map(|(name, _)| name).collect();
    let mut report = String::new();
    for (name, dir) in &mine {
        println!("corpus case: {name}");
        match run_case(name, dir, &known, &mut drifting) {
            Ok(true) => {}
            Ok(false) => {
                compared.remove(name);
            }
            Err(e) => {
                report.push_str(&format!("\n== {name} ({})\n{e}\n", backend_name()));
                failed.insert(name.clone());
            }
        }
    }

    let mine_names: BTreeSet<&String> = mine.iter().map(|(name, _)| name).collect();
    if postgres_dsn().is_some() {
        assert!(failed.is_empty(), "corpus cases fail on Postgres:{report}");
        if cfg!(feature = "shadow") {
            check_drift_list(&compared, &drifting);
        }
        return;
    }
    let new: Vec<_> = failed.difference(&known).collect();
    let fixed: Vec<_> = known.iter().filter(|k| mine_names.contains(k) && !failed.contains(*k)).collect();
    assert!(
        new.is_empty() && fixed.is_empty(),
        "corpus/pgmem_known_failures.txt is out of date.\nnewly failing: {new:?}\nnow passing (remove them): {fixed:?}{report}"
    );
}

/// The cases of a shard (`mine`, those the server can hold) whose desired state pgmem sees differently are its entries of
/// `pgmem_shadow_drift.txt`.
fn check_drift_list(mine: &BTreeSet<&String>, drifting: &BTreeMap<String, String>) {
    let known = listed("pgmem_shadow_drift.txt");
    let new: Vec<_> = drifting.iter().filter(|(name, _)| !known.contains(*name)).collect();
    let fixed: Vec<_> = known.iter().filter(|k| mine.contains(k) && !drifting.contains_key(*k)).collect();
    assert!(
        new.is_empty() && fixed.is_empty(),
        "corpus/pgmem_shadow_drift.txt is out of date.\nnewly drifting: {new:#?}\nno longer drifting (remove them): {fixed:?}"
    );
}

/// An entry of `pgmem_known_failures.txt` or `pgmem_shadow_drift.txt` that names no case (a renamed or
/// deleted one) is in no shard's reach, so it is checked here.
#[test]
fn known_failures_name_existing_cases() {
    let names: BTreeSet<String> = cases().into_iter().map(|(name, _)| name).collect();
    for file in ["pgmem_known_failures.txt", "pgmem_shadow_drift.txt"] {
        let missing: Vec<_> = listed(file).into_iter().filter(|k| !names.contains(k)).collect();
        assert!(missing.is_empty(), "corpus/{file} names cases that do not exist: {missing:?}");
    }
}

macro_rules! shards {
    ($($name:ident = $n:expr),* $(,)?) => {
        $(#[test] fn $name() { run_shard($n); })*
        /// Fails if `SHARDS` and the tests above disagree: a shard without a test would skip its cases.
        #[test]
        fn every_shard_has_a_test() {
            assert_eq!([$($n),*], std::array::from_fn::<usize, SHARDS, _>(|i| i));
        }
    };
}

shards!(
    shard_0 = 0,
    shard_1 = 1,
    shard_2 = 2,
    shard_3 = 3,
    shard_4 = 4,
    shard_5 = 5,
    shard_6 = 6,
    shard_7 = 7,
    shard_8 = 8,
    shard_9 = 9,
    shard_10 = 10,
    shard_11 = 11,
    shard_12 = 12,
    shard_13 = 13,
    shard_14 = 14,
    shard_15 = 15,
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_options_are_read_from_options_toml() {
        let dir = std::env::temp_dir().join(format!("pgmig-corpus-options-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        assert_eq!(case_options(&dir), Ok(PlanOptions::default()));
        for (text, want) in [
            ("concurrent_indexes = true\n", Ok(true)),
            ("# plain\nconcurrent_indexes = false\n", Ok(false)),
            ("concurrent_indexes = 1\n", Err("options.toml: concurrent_indexes: expected a boolean")),
            (
                "concurent_indexes = true\n",
                Err(
                    "options.toml: unknown key `concurent_indexes` (expected `concurrent_indexes`, `if_exists`, `cascade`, `not_valid_constraints`, `set_not_null_via_check`, `matview_no_data` or `min_version`)",
                ),
            ),
            ("if_exists = 1\n", Err("options.toml: if_exists: expected a boolean")),
            ("min_version = \"17\"\n", Err("options.toml: min_version: expected a Postgres major version")),
            ("cascade = \"yes\"\n", Err("options.toml: cascade: expected a boolean")),
        ] {
            fs::write(dir.join("options.toml"), text).expect("write");
            let got = case_options(&dir).map(|o| o.concurrent_indexes);
            assert_eq!(got, want.map_err(str::to_owned), "{text}");
        }
        fs::write(dir.join("options.toml"), "if_exists = true\ncascade = true\n").expect("write");
        let both = case_options(&dir).expect("both");
        assert!(both.if_exists && both.cascade && !both.concurrent_indexes);
        fs::write(dir.join("options.toml"), "not_valid_constraints = true\nset_not_null_via_check = true\n").expect("write");
        let lock_safe = case_options(&dir).expect("lock-safe");
        assert!(lock_safe.not_valid_constraints && lock_safe.set_not_null_via_check && !lock_safe.concurrent_indexes);
        fs::write(dir.join("options.toml"), "matview_no_data = true\n").expect("write");
        assert!(case_options(&dir).expect("no data").matview_no_data);
        fs::write(dir.join("options.toml"), "matview_no_data = 1\n").expect("write");
        assert_eq!(case_options(&dir), Err("options.toml: matview_no_data: expected a boolean".to_owned()));
        fs::write(dir.join("options.toml"), "set_not_null_via_check = 1\n").expect("write");
        assert_eq!(case_options(&dir), Err("options.toml: set_not_null_via_check: expected a boolean".to_owned()));
        fs::write(dir.join("options.toml"), "concurrent_indexes = \n").expect("write");
        assert!(case_options(&dir).expect_err("syntax").starts_with("options.toml: "));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bless_skips_known_failures_only_on_pgmem() {
        let known: BTreeSet<String> = ["a/b".to_owned()].into();
        assert!(!should_write_plan(false, "a/b", &known));
        assert!(should_write_plan(false, "a/c", &known));
        assert!(should_write_plan(true, "a/b", &known));
    }
}
