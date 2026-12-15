//! Extensions: inspected into the model, their owned objects never modeled, and a schema using
//! them diffs empty against itself.

use pgmig::{Model, diff, inspect};
use pgmig_model::QualName;

use crate::support::TestDb;

#[test]
fn extensions_are_inspected_and_their_objects_never_enter_the_model() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE EXTENSION pgcrypto; CREATE EXTENSION citext; \
         CREATE TABLE users (id integer, email citext, digest bytea DEFAULT digest('x', 'sha256'))",
    )
    .expect("setup");

    let model = inspect(&mut conn).expect("inspect");
    let names: Vec<&str> = model.extensions.keys().map(String::as_str).collect();
    assert_eq!(names, ["citext", "pgcrypto"], "plpgsql (in every database) is not managed: {model:?}");
    for ext in model.extensions.values() {
        // citext installs in `public` on both backends; pgcrypto's namespace is backend-made
        // (`pg_catalog` on Postgres, `public` on pgmem).
        let expected: &[&str] = if ext.name == "citext" { &["public"] } else { &["pg_catalog", "public"] };
        assert!(expected.contains(&ext.schema.as_str()), "{ext:?}");
        assert!(!ext.version.is_empty(), "{ext:?}");
    }
    // citext's type and pgcrypto's functions are extension-owned: not modeled objects.
    assert!(model.enums.is_empty() && model.domains.is_empty() && model.composites.is_empty(), "{model:?}");
    assert_eq!(model.tables.keys().collect::<Vec<_>>(), [&QualName::new("public", "users")]);
    let email = model.tables[&QualName::new("public", "users")].column("email").expect("email column");
    // Postgres qualifies the extension member under inspection's search_path; pgmem prints it bare.
    assert!(email.type_name == "citext" || email.type_name == "public.citext", "{}", email.type_name);

    assert!(diff(&model, &model).is_empty(), "a schema using extensions diffs empty against itself");
    assert_eq!(pgmig::fingerprint(&model), pgmig::fingerprint(&model.clone()));
    // A different recorded version (another backend's default) is not drift: no diff, same
    // fingerprint (see `Extension::version`).
    let mut other = model.clone();
    for ext in other.extensions.values_mut() {
        ext.version = "0.0".into();
    }
    assert!(diff(&model, &other).is_empty(), "{:?}", diff(&model, &other));
    assert_eq!(pgmig::fingerprint(&model), pgmig::fingerprint(&other));
    // The backend-default namespaces likewise: another backend recording `pg_catalog` where
    // this one recorded `public` (pgcrypto) is no drift (see `extension_schema_key`).
    let mut flipped = model.clone();
    for ext in flipped.extensions.values_mut() {
        ext.schema = if ext.schema == "pg_catalog" { "public".into() } else { "pg_catalog".into() };
    }
    assert!(diff(&model, &flipped).is_empty(), "{:?}", diff(&model, &flipped));
    assert_eq!(pgmig::fingerprint(&model), pgmig::fingerprint(&flipped));
}

/// Objects carrying an extension dependency (`pg_depend.deptype = 'e'`) are left out of the model.
///
/// pgmem records no `e` dependencies for its built-in extensions and refuses catalog inserts into
/// `pg_depend`, so the rows are inserted by hand where the server allows it (real Postgres, as
/// superuser) and the test steps aside where it cannot.
#[test]
fn extension_owned_objects_are_excluded_from_the_model() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch(
        "CREATE EXTENSION pgcrypto; CREATE TABLE owned_by_ext (id integer); \
         CREATE TABLE keep_me (id integer); CREATE TYPE mood AS ENUM ('sad'); CREATE TYPE pair AS (a integer)",
    )
    .expect("setup");
    let owned = conn
        .batch(
            "INSERT INTO pg_depend (classid, objid, objsubid, refclassid, refobjid, refobjsubid, deptype) \
             SELECT 'pg_class'::regclass, c.oid, 0, 'pg_extension'::regclass, e.oid, 0, 'e' \
               FROM pg_class c, pg_extension e WHERE c.relname = 'owned_by_ext' AND e.extname = 'pgcrypto'; \
             INSERT INTO pg_depend (classid, objid, objsubid, refclassid, refobjid, refobjsubid, deptype) \
             SELECT 'pg_type'::regclass, t.oid, 0, 'pg_extension'::regclass, e.oid, 0, 'e' \
               FROM pg_type t, pg_extension e WHERE t.typname IN ('mood', 'pair') AND e.extname = 'pgcrypto'",
        )
        .is_ok();
    if !owned {
        return;
    }
    let model = inspect(&mut conn).expect("inspect");
    assert!(!model.tables.contains_key(&QualName::new("public", "owned_by_ext")), "{model:?}");
    assert!(model.tables.contains_key(&QualName::new("public", "keep_me")), "{model:?}");
    assert!(!model.enums.contains_key(&QualName::new("public", "mood")), "{model:?}");
    assert!(!model.composites.contains_key(&QualName::new("public", "pair")), "{model:?}");
    assert!(model.extensions.contains_key("pgcrypto"), "{model:?}");
}

/// Dropping the extensions from the desired state drops them after the column using them goes.
#[test]
fn dropping_an_extension_plans_after_its_users() {
    let db = TestDb::new();
    let mut conn = db.connect();
    conn.batch("CREATE EXTENSION citext; CREATE TABLE users (id integer, email citext)").expect("setup");
    let from = inspect(&mut conn).expect("inspect");
    let mut to = from.clone();
    to.extensions.clear();
    to.tables.get_mut(&QualName::new("public", "users")).expect("users").columns.retain(|c| c.name != "email");

    let plan = pgmig::plan(&diff(&from, &to)).expect("plan");
    let drop_column = plan.statements.iter().position(|s| s.contains("DROP COLUMN email")).expect("drop column");
    let drop_ext = plan.statements.iter().position(|s| s.contains("DROP EXTENSION citext")).expect("drop extension");
    assert!(drop_column < drop_ext, "{:?}", plan.statements);
    assert!(diff(&Model::default(), &Model::default()).is_empty());
}
