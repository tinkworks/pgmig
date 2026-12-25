//! The `destructive/*`, `compat/*`, `constraint/*`, `data/*`, `ops/*` and `security/*` rules: what each reports, and what
//! looks like it but is fine. On pgmem, or on real Postgres with `PGMIG_TEST_DSN`.

use pgmig_lint::{Level, LintConfig, Options, RuleConfig, default_rules, lint_dir};

use crate::support::{Dir, ShadowDb, postgres_version};

/// What `rule` reports for the migration `change` on the schema `setup` makes, as
/// `<line>: <message>`.
fn findings(rule: &str, setup: &str, change: &str) -> Vec<String> {
    let dir = Dir::new(&[("1_setup.sql", setup), ("2_change.sql", change)]);
    let shadow = ShadowDb::new();
    let options = Options { last: Some(1), ..Options::default() };
    let mut config = LintConfig::default();
    if default_rules().iter().any(|r| r.name() == rule && r.default_level() == Level::Off) {
        config.set(rule, RuleConfig::new(Level::Warn));
    }
    let report =
        lint_dir(dir.path(), &config, &default_rules(), &shadow.spec, &options).unwrap_or_else(|e| panic!("{e}\n{setup}\n{change}"));
    report.findings.iter().filter(|f| f.rule == rule).map(|f| format!("{}: {}", f.line, f.message)).collect()
}

#[track_caller]
fn flags(rule: &str, setup: &str, change: &str, want: &[&str]) {
    assert_eq!(findings(rule, setup, change), want, "{rule}\n{setup}\n{change}");
}

#[track_caller]
fn passes(rule: &str, setup: &str, change: &str) {
    flags(rule, setup, change, &[]);
}

const USERS: &str = "CREATE TABLE users (id integer PRIMARY KEY, email text, age integer);";
const ORDERS: &str = "CREATE TABLE users (id integer PRIMARY KEY);\n\
     CREATE TABLE orders (id integer, user_id integer,\n\
       CONSTRAINT orders_user FOREIGN KEY (user_id) REFERENCES users (id),\n\
       CONSTRAINT orders_id CHECK (id > 0));";
const EVENTS: &str = "CREATE TABLE events (id integer, note text) PARTITION BY RANGE (id);\n\
     CREATE TABLE events_1 PARTITION OF events FOR VALUES FROM (1) TO (10);";

#[test]
fn default_levels() {
    let errors: Vec<String> = default_rules().iter().filter(|r| r.default_level() == Level::Error).map(|r| r.name().to_owned()).collect();
    assert_eq!(errors, ["destructive/drop-schema", "destructive/drop-table", "destructive/drop-column", "history/non-linear"]);
    let off: Vec<String> = default_rules().iter().filter(|r| r.default_level() == Level::Off).map(|r| r.name().to_owned()).collect();
    assert_eq!(off, ["compat/restrictive"]);
}

#[test]
fn drop_schema() {
    let rule = "destructive/drop-schema";
    flags(rule, "CREATE SCHEMA app; CREATE TABLE app.t (id integer);", "DROP SCHEMA app CASCADE;", &["1: schema app is dropped"]);
    passes(rule, "CREATE SCHEMA app;", "ALTER SCHEMA app RENAME TO app2;");
    passes(rule, "CREATE SCHEMA app; CREATE TABLE app.t (id integer);", "DROP TABLE app.t;\nCREATE SCHEMA other;");
}

#[test]
fn drop_table() {
    let rule = "destructive/drop-table";
    flags(rule, USERS, "DROP TABLE users;", &["1: table public.users is dropped"]);
    flags(
        rule,
        "CREATE SCHEMA app; CREATE TABLE app.t (id integer);",
        "SELECT 1;\nDROP SCHEMA app CASCADE;",
        &["2: table app.t is dropped"],
    );
    passes(rule, USERS, "ALTER TABLE users RENAME TO people;");
    passes(rule, USERS, "CREATE SCHEMA app;\nALTER TABLE users SET SCHEMA app;");
    passes(rule, "CREATE SCHEMA app; CREATE TABLE app.t (id integer);", "ALTER SCHEMA app RENAME TO app2;");
}

#[test]
fn drop_column() {
    let rule = "destructive/drop-column";
    flags(rule, USERS, "ALTER TABLE users DROP COLUMN email;", &["1: column public.users.email is dropped"]);
    // The same name again is another column, without the data.
    flags(rule, USERS, "ALTER TABLE users DROP COLUMN email, ADD COLUMN email integer;", &["1: column public.users.email is dropped"]);
    // Once, not again for each partition.
    flags(rule, EVENTS, "ALTER TABLE events DROP COLUMN note;", &["1: column public.events.note is dropped"]);
    passes(rule, USERS, "ALTER TABLE users RENAME COLUMN email TO mail;");
    passes(rule, USERS, "ALTER TABLE users RENAME TO people;\nALTER TABLE people ADD COLUMN x integer;");
    passes(rule, USERS, "DROP TABLE users;");
}

#[test]
fn drop_generated_column() {
    let rule = "destructive/drop-column";
    let table = |kind: &str| format!("CREATE TABLE t (id integer, v integer GENERATED ALWAYS AS (id + 1) {kind});");
    flags(rule, &table("STORED"), "ALTER TABLE t DROP COLUMN v;", &["1: column public.t.v is dropped"]);
    // Virtual generated columns came with Postgres 18.
    if postgres_version().is_none_or(|v| v >= 180_000) {
        passes(rule, &table("VIRTUAL"), "ALTER TABLE t DROP COLUMN v;");
    }
}

#[test]
fn rename_table() {
    let rule = "compat/rename-table";
    flags(rule, USERS, "ALTER TABLE users RENAME TO people;", &["1: table public.users is renamed to public.people"]);
    flags(rule, USERS, "CREATE SCHEMA app;\nALTER TABLE users SET SCHEMA app;", &["2: table public.users is renamed to app.users"]);
    flags(
        rule,
        "CREATE SCHEMA app; CREATE TABLE app.t (id integer);",
        "ALTER SCHEMA app RENAME TO app2;",
        &["1: table app.t is renamed to app2.t"],
    );
    passes(rule, USERS, "DROP TABLE users;\nCREATE TABLE people (id integer PRIMARY KEY, email text, age integer);");
    // Nothing uses a table the file made under its first name.
    passes(rule, USERS, "CREATE TABLE people_new (id integer);\nALTER TABLE people_new RENAME TO people;");
}

#[test]
fn rename_column() {
    let rule = "compat/rename-column";
    flags(rule, USERS, "ALTER TABLE users RENAME COLUMN email TO mail;", &["1: column public.users.email is renamed to mail"]);
    flags(rule, EVENTS, "ALTER TABLE events RENAME COLUMN note TO body;", &["1: column public.events.note is renamed to body"]);
    passes(rule, USERS, "ALTER TABLE users DROP COLUMN email, ADD COLUMN mail text;");
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN a text;\nALTER TABLE users RENAME COLUMN a TO b;");
    passes(rule, USERS, "ALTER TABLE users RENAME TO people;");
}

#[test]
fn narrowed_type() {
    let rule = "compat/narrowed-type";
    flags(
        rule,
        USERS,
        "ALTER TABLE users ALTER COLUMN age TYPE smallint;",
        &["1: column public.users.age is narrowed from integer to smallint"],
    );
    flags(
        rule,
        USERS,
        "ALTER TABLE users ALTER COLUMN email TYPE varchar(50);",
        &["1: column public.users.email is narrowed from text to character varying(50)"],
    );
    let amounts = "CREATE TABLE amounts (n numeric(10,2), at timestamptz, tags varchar(10));";
    flags(
        rule,
        amounts,
        "ALTER TABLE amounts ALTER COLUMN n TYPE numeric(10,4);\nALTER TABLE amounts ALTER COLUMN at TYPE date;",
        &[
            "1: column public.amounts.n is narrowed from numeric(10,2) to numeric(10,4)",
            "2: column public.amounts.at is narrowed from timestamp with time zone to date",
        ],
    );
    passes(rule, amounts, "ALTER TABLE amounts ALTER COLUMN n TYPE numeric(12,2), ALTER COLUMN tags TYPE varchar(20);");
    passes(rule, USERS, "ALTER TABLE users ALTER COLUMN age TYPE bigint, ALTER COLUMN email SET DEFAULT 'x';");
    // A column the file added is in no running code.
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN n bigint;\nALTER TABLE users ALTER COLUMN n TYPE integer;");
}

#[test]
fn narrowed_type_reads_enums_and_domains() {
    let rule = "compat/narrowed-type";
    let mood = "CREATE TYPE mood AS ENUM ('sad', 'ok');\nCREATE TABLE t (m mood);";
    flags(
        rule,
        mood,
        "CREATE TYPE mood2 AS ENUM ('ok');\nALTER TABLE t ALTER COLUMN m TYPE mood2 USING m::text::mood2;",
        &["2: column public.t.m is narrowed from public.mood to public.mood2"],
    );
    passes(rule, mood, "CREATE TYPE mood2 AS ENUM ('sad', 'ok', 'happy');\nALTER TABLE t ALTER COLUMN m TYPE mood2 USING m::text::mood2;");
    // Another name for the same type.
    passes(rule, mood, "ALTER TYPE mood RENAME TO feeling;");
    let domain =
        "CREATE DOMAIN positive AS integer CHECK (VALUE > 0);\nCREATE DOMAIN any_int AS integer;\nCREATE TABLE t (n integer, p positive);";
    flags(
        rule,
        domain,
        "ALTER TABLE t ALTER COLUMN n TYPE positive;",
        &["1: column public.t.n is narrowed from integer to public.positive"],
    );
    passes(rule, domain, "ALTER TABLE t ALTER COLUMN n TYPE any_int, ALTER COLUMN p TYPE bigint;");
    passes(rule, domain, "ALTER DOMAIN positive RENAME TO above_zero;");
}

#[test]
fn drop_foreign_key() {
    let rule = "constraint/drop-foreign-key";
    let dropped = "1: foreign key public.orders.orders_user is dropped";
    flags(rule, ORDERS, "ALTER TABLE orders DROP CONSTRAINT orders_user;", &[dropped]);
    flags(rule, ORDERS, "DROP TABLE users CASCADE;", &[dropped]);
    passes(rule, ORDERS, "DROP TABLE orders;");
    passes(rule, ORDERS, "ALTER TABLE orders DROP CONSTRAINT orders_id;");
    passes(rule, ORDERS, "ALTER TABLE orders RENAME CONSTRAINT orders_user TO orders_user_fk;");
    passes(rule, ORDERS, "ALTER TABLE orders RENAME TO purchases;");
    passes(
        rule,
        ORDERS,
        "ALTER TABLE orders DROP CONSTRAINT orders_user, \
         ADD CONSTRAINT orders_user FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE;",
    );
}

#[test]
fn drop_check() {
    let rule = "constraint/drop-check";
    flags(rule, ORDERS, "ALTER TABLE orders DROP CONSTRAINT orders_id;", &["1: check public.orders.orders_id is dropped"]);
    passes(rule, ORDERS, "ALTER TABLE orders DROP CONSTRAINT orders_user;");
    passes(rule, ORDERS, "ALTER TABLE orders RENAME CONSTRAINT orders_id TO positive_id;");
    // The type change makes the check again.
    passes(rule, ORDERS, "ALTER TABLE orders ALTER COLUMN id TYPE bigint;");
    let domain = "CREATE DOMAIN positive AS integer CONSTRAINT above CHECK (VALUE > 0);";
    flags(rule, domain, "ALTER DOMAIN positive DROP CONSTRAINT above;", &["1: check public.positive.above is dropped"]);
    passes(rule, domain, "DROP DOMAIN positive;");
}

#[test]
fn drop_primary_key() {
    let rule = "constraint/drop-primary-key";
    flags(rule, USERS, "ALTER TABLE users DROP CONSTRAINT users_pkey;", &["1: primary key public.users.users_pkey is dropped"]);
    passes(rule, USERS, "DROP TABLE users;");
    passes(rule, USERS, "ALTER TABLE users RENAME CONSTRAINT users_pkey TO users_pk;");
    passes(rule, USERS, "ALTER TABLE users DROP CONSTRAINT users_pkey, ADD CONSTRAINT users_pk PRIMARY KEY (id, age);");
}

#[test]
fn unique_on_existing() {
    let rule = "data/unique-on-existing";
    flags(
        rule,
        USERS,
        "CREATE UNIQUE INDEX users_email ON users (email);",
        &["1: unique index public.users.users_email is added over existing columns (email); it fails if they hold duplicates"],
    );
    flags(
        rule,
        USERS,
        "ALTER TABLE users ADD CONSTRAINT users_key UNIQUE (email, age);",
        &["1: unique constraint public.users.users_key is added over existing columns (email, age); it fails if they hold duplicates"],
    );
    flags(
        rule,
        "CREATE TABLE t (id integer NOT NULL);",
        "ALTER TABLE t ADD PRIMARY KEY (id);",
        &["1: primary key public.t.t_pkey is added over existing columns (id); it fails if they hold duplicates"],
    );
    passes(rule, USERS, "CREATE INDEX users_email ON users (email);");
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN code text UNIQUE;");
    // A table the file made has only the file's rows.
    passes(rule, USERS, "CREATE TABLE t (id integer);\nCREATE UNIQUE INDEX t_id ON t (id);");
}

#[test]
fn unique_on_existing_ignores_an_index_that_was_there() {
    let rule = "data/unique-on-existing";
    let unique = "CREATE TABLE t (id integer, code integer);\nCREATE UNIQUE INDEX t_code ON t (code);";
    passes(rule, unique, "ALTER INDEX t_code RENAME TO t_code2;");
    passes(rule, unique, "ALTER TABLE t RENAME TO t2;");
    passes(rule, unique, "ALTER TABLE t ADD CONSTRAINT t_code_key UNIQUE USING INDEX t_code;");
    // The type change, and the reindex, build it again.
    passes(rule, unique, "ALTER TABLE t ALTER COLUMN code TYPE bigint;");
    passes(rule, unique, "REINDEX INDEX CONCURRENTLY t_code;");
}

#[test]
fn unique_on_an_existing_materialized_view() {
    let rule = "data/unique-on-existing";
    let view = "CREATE TABLE t (id integer);\nCREATE MATERIALIZED VIEW v AS SELECT id FROM t;";
    flags(
        rule,
        view,
        "CREATE UNIQUE INDEX v_id ON v (id);",
        &["1: unique index public.v.v_id is added over existing columns (id); it fails if they hold duplicates"],
    );
    passes(rule, view, "CREATE MATERIALIZED VIEW w AS SELECT id FROM t;\nCREATE UNIQUE INDEX w_id ON w (id);");
}

#[test]
fn make_unique() {
    let rule = "data/make-unique";
    let indexed = "CREATE TABLE t (a integer, b integer);\nCREATE INDEX t_a ON t (a);";
    let message = "2: index public.t.t_a becomes unique; it fails if the columns hold duplicates";
    flags(rule, indexed, "DROP INDEX t_a;\nCREATE UNIQUE INDEX t_a ON t (a);", &[message]);
    // Over the same columns under another name, in either order, and as a constraint.
    flags(rule, indexed, "CREATE UNIQUE INDEX t_a_key ON t (a);\nDROP INDEX t_a;", &[message]);
    flags(rule, indexed, "DROP INDEX t_a;\nALTER TABLE t ADD CONSTRAINT t_a_key UNIQUE (a);", &[message]);
    passes(rule, indexed, "CREATE UNIQUE INDEX t_a_key ON t (a);");
    passes(rule, indexed, "DROP INDEX t_a;\nCREATE UNIQUE INDEX t_b ON t (b);");
    passes(rule, indexed, "DROP INDEX t_a;\nCREATE INDEX t_a ON t (a, b);");
}

#[test]
fn not_null_no_default() {
    let rule = "data/not-null-no-default";
    flags(
        rule,
        USERS,
        "ALTER TABLE users ADD COLUMN name text NOT NULL;",
        &["1: column public.users.name is added NOT NULL without a default; it fails if the table has rows"],
    );
    flags(
        rule,
        EVENTS,
        "ALTER TABLE events ADD COLUMN name text NOT NULL;",
        &["1: column public.events.name is added NOT NULL without a default; it fails if the table has rows"],
    );
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN name text NOT NULL DEFAULT '';");
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN name text;");
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN n integer GENERATED ALWAYS AS IDENTITY;");
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN n bigserial;");
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN n integer NOT NULL GENERATED ALWAYS AS (id + 1) STORED;");
    passes(rule, USERS, "CREATE TABLE t (id integer NOT NULL);\nALTER TABLE t ADD COLUMN name text NOT NULL;");
    passes(rule, USERS, "ALTER TABLE users ALTER COLUMN email SET NOT NULL;\nALTER TABLE users RENAME COLUMN email TO mail;");
}

#[test]
fn not_null_no_default_reads_domains() {
    let rule = "data/not-null-no-default";
    let domains = "CREATE DOMAIN req AS text NOT NULL;\nCREATE DOMAIN filled AS text DEFAULT 'x' NOT NULL;\nCREATE TABLE t (id integer);";
    flags(
        rule,
        domains,
        "ALTER TABLE t ADD COLUMN a req;",
        &["1: column public.t.a is added NOT NULL without a default; it fails if the table has rows"],
    );
    passes(rule, domains, "ALTER TABLE t ADD COLUMN a filled;");
}

#[test]
fn set_not_null() {
    let rule = "data/set-not-null";
    let email = "1: column public.users.email becomes NOT NULL; it fails if the column holds nulls";
    flags(rule, USERS, "ALTER TABLE users ALTER COLUMN email SET NOT NULL;", &[email]);
    flags(
        rule,
        "CREATE TABLE t (id integer);",
        "ALTER TABLE t ADD PRIMARY KEY (id);",
        &["1: column public.t.id becomes NOT NULL; it fails if the column holds nulls"],
    );
    passes(rule, USERS, "ALTER TABLE users ALTER COLUMN id SET NOT NULL;");
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN name text NOT NULL DEFAULT '';");
    passes(rule, USERS, "CREATE TABLE t (id integer);\nALTER TABLE t ALTER COLUMN id SET NOT NULL;");
    passes(rule, USERS, "ALTER TABLE users ALTER COLUMN id TYPE bigint;");
}

#[test]
fn set_not_null_is_reported_where_it_was_set() {
    let rule = "data/set-not-null";
    flags(
        rule,
        EVENTS,
        "ALTER TABLE events ALTER COLUMN note SET NOT NULL;",
        &["1: column public.events.note becomes NOT NULL; it fails if the column holds nulls"],
    );
    flags(
        rule,
        EVENTS,
        "ALTER TABLE events_1 ALTER COLUMN note SET NOT NULL;",
        &["1: column public.events_1.note becomes NOT NULL; it fails if the column holds nulls"],
    );
}

#[test]
fn restrictive_not_null() {
    let rule = "compat/restrictive";
    let null = "becomes NOT NULL; a null the previous app version writes is refused";
    let left_out = "is NOT NULL without a default; a row the previous app version writes without it is refused";
    let email = format!("1: column public.users.email {null}");
    flags(rule, USERS, "ALTER TABLE users ALTER COLUMN email SET NOT NULL;", &[&email]);
    flags(rule, USERS, "ALTER TABLE users ADD COLUMN name text NOT NULL;", &[&format!("1: column public.users.name {left_out}")]);
    // Filling the rows there are does nothing for the ones the previous version adds.
    flags(
        rule,
        USERS,
        "ALTER TABLE users ADD COLUMN name text;\nUPDATE users SET name = '';\nALTER TABLE users ALTER COLUMN name SET NOT NULL;",
        &[&format!("3: column public.users.name {left_out}")],
    );
    let filled = "CREATE TABLE t (id integer, v text NOT NULL DEFAULT 'x');";
    flags(rule, filled, "ALTER TABLE t ALTER COLUMN v DROP DEFAULT;", &[&format!("1: column public.t.v {left_out}")]);
    flags(rule, EVENTS, "ALTER TABLE events ALTER COLUMN note SET NOT NULL;", &[&format!("1: column public.events.note {null}")]);
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN name text NOT NULL DEFAULT '', ADD COLUMN note text;");
    passes(rule, USERS, "ALTER TABLE users ALTER COLUMN email SET DEFAULT 'x';");
    passes(rule, filled, "ALTER TABLE t ALTER COLUMN v DROP NOT NULL;\nALTER TABLE t ALTER COLUMN v SET NOT NULL;");
    passes(rule, filled, "ALTER TABLE t RENAME COLUMN v TO w;\nALTER TABLE t RENAME TO t2;");
    // No previous version writes to a table the file made.
    passes(rule, USERS, "CREATE TABLE t (id integer);\nALTER TABLE t ADD COLUMN v text NOT NULL, ADD CHECK (id > 0);");
}

#[test]
fn restrictive_check() {
    let rule = "compat/restrictive";
    let new = |name: &str| format!("1: check {name} is new; a value the previous app version writes may be refused");
    flags(rule, USERS, "ALTER TABLE users ADD CONSTRAINT adult CHECK (age > 17);", &[&new("public.users.adult")]);
    // It holds for new rows whether or not the old ones were looked at.
    flags(rule, USERS, "ALTER TABLE users ADD CONSTRAINT adult CHECK (age > 17) NOT VALID;", &[&new("public.users.adult")]);
    passes(rule, ORDERS, "ALTER TABLE orders DROP CONSTRAINT orders_id;\nALTER TABLE orders ADD CONSTRAINT positive CHECK (id > 0);");
    passes(rule, ORDERS, "ALTER TABLE orders RENAME CONSTRAINT orders_id TO positive;");
    passes(rule, ORDERS, "ALTER TABLE orders ALTER COLUMN id TYPE bigint;");
    passes(rule, ORDERS, "ALTER TABLE orders DROP CONSTRAINT orders_id;");
    // The previous version leaves the column out.
    passes(rule, USERS, "ALTER TABLE users ADD COLUMN n integer CHECK (n > 0);");
    let domain = "CREATE DOMAIN score AS integer;\nCREATE TABLE t (s score);";
    flags(rule, domain, "ALTER DOMAIN score ADD CONSTRAINT above CHECK (VALUE > 0);", &[&new("public.score.above")]);
    passes(rule, domain, "ALTER DOMAIN score RENAME TO points;\nCREATE DOMAIN other AS integer CHECK (VALUE > 0);");
}

#[test]
fn int_key_overflow() {
    let rule = "ops/int-key-overflow";
    let ends = "is integer, which ends at 2147483647; use bigint";
    flags(rule, "", "CREATE TABLE t (id serial PRIMARY KEY);", &[&format!("1: primary key column public.t.id {ends}")]);
    flags(
        rule,
        "CREATE TABLE t (id integer);",
        "ALTER TABLE t ADD PRIMARY KEY (id);",
        &[&format!("1: primary key column public.t.id {ends}")],
    );
    let big = "CREATE TABLE big (id bigint PRIMARY KEY);\nCREATE TABLE small (id smallint PRIMARY KEY);";
    flags(rule, big, "CREATE TABLE t (big_id integer REFERENCES big);", &[&format!("1: foreign key column public.t.big_id {ends}")]);
    flags(rule, big, "ALTER TABLE big ALTER COLUMN id TYPE integer;", &[&format!("1: primary key column public.big.id {ends}")]);
    flags(
        rule,
        "CREATE DOMAIN user_id AS integer;",
        "CREATE TABLE t (id user_id PRIMARY KEY);",
        &[&format!("1: primary key column public.t.id {ends}")],
    );
    // Of several columns, the one that is numbered.
    flags(
        rule,
        "",
        "CREATE TABLE t (part integer, id integer GENERATED ALWAYS AS IDENTITY, PRIMARY KEY (part, id));",
        &[&format!("1: primary key column public.t.id {ends}")],
    );
    passes(rule, big, "CREATE TABLE t (id bigserial PRIMARY KEY, big_id bigint REFERENCES big, n integer UNIQUE);");
    passes(rule, big, "CREATE TABLE t (small_id integer REFERENCES small);");
    passes(rule, big, "CREATE TABLE lines (big_id bigint REFERENCES big, line integer, PRIMARY KEY (big_id, line));");
    // Not once more for a key that was there.
    passes(
        rule,
        USERS,
        "ALTER TABLE users RENAME TO people;\nALTER TABLE people RENAME COLUMN id TO pid;\nALTER TABLE people ADD COLUMN x text;",
    );
    passes(rule, USERS, "ALTER TABLE users DROP CONSTRAINT users_pkey;\nALTER TABLE users ADD PRIMARY KEY (id);");
}

#[test]
fn column_alignment() {
    let rule = "ops/column-alignment";
    flags(
        rule,
        "",
        "CREATE TABLE t (a boolean, b bigint, c boolean, d timestamptz, e text, f integer);",
        &["1: table public.t loses 14 bytes of every row to alignment padding; this column order does not: b, d, f, a, c, e"],
    );
    flags(
        rule,
        "",
        "CREATE TABLE t (id integer, at timestamptz, n integer);",
        &["1: table public.t loses 8 bytes of every row to alignment padding; this column order does not: at, id, n"],
    );
    passes(rule, "", "CREATE TABLE t (b bigint, d timestamptz, f integer, s smallint, a boolean, u uuid, e text);");
    // The row is as long either way: its end is aligned too.
    passes(rule, "", "CREATE TABLE t (id integer, at timestamptz);");
    // An existing table cannot be put in another order.
    passes(
        rule,
        "CREATE TABLE t (id integer);",
        "ALTER TABLE t ADD COLUMN at timestamptz, ADD COLUMN n integer;\nALTER TABLE t RENAME TO t2;",
    );
    let parent = "CREATE TABLE p (id integer, at timestamptz, n integer) PARTITION BY RANGE (id);";
    passes(rule, parent, "CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (1) TO (10);");
}

#[test]
fn dynamic_sql() {
    let rule = "security/dynamic-sql";
    let function = |name: &str, run: &str| {
        format!("CREATE OR REPLACE FUNCTION {name}(tab text) RETURNS void LANGUAGE plpgsql AS $$ BEGIN EXECUTE {run}; END $$;")
    };
    let runs = |line: u32, what: &str| {
        format!(
            "{line}: {what} runs SQL concatenated from unquoted parts, which can inject SQL; \
             use format() with %I and %L, or EXECUTE ... USING"
        )
    };
    let (unsafe_run, quoted_run) = ("'DROP TABLE ' || tab", "'DROP TABLE ' || quote_ident(tab)");
    flags(rule, "", &function("f", unsafe_run), &[&runs(1, "function public.f(text)")]);
    // One that was fine and is replaced.
    flags(rule, &function("f", quoted_run), &function("f", unsafe_run), &[&runs(1, "function public.f(text)")]);
    flags(
        rule,
        "",
        "CREATE PROCEDURE p(tab text) LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'DROP TABLE ' || tab; END $$;",
        &[&runs(1, "procedure public.p(text)")],
    );
    passes(rule, "", &function("f", quoted_run));
    passes(rule, "", &function("f", "format('DROP TABLE %I', tab)"));
    passes(rule, &function("f", unsafe_run), "ALTER FUNCTION f(text) RENAME TO g;\nCREATE TABLE t (id bigint);");
    passes(rule, "", "CREATE FUNCTION f(a text) RETURNS text LANGUAGE sql AS $$ SELECT 'EXECUTE ' || a $$;");
}
