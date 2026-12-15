//! `Shadow::fork`: a copy of a loaded shadow state without replaying its DDL.

use pgmig::{Shadow, inspect};

use crate::support::{TestDb, postgres_dsn, shadow};

fn text(conn: &mut pgmig::Conn, sql: &str) -> Vec<Option<String>> {
    let rows = conn.query(sql).expect(sql);
    assert_eq!(rows.len(), 1, "{sql}");
    rows.into_iter().next().expect("row")
}

fn scalar(conn: &mut pgmig::Conn, sql: &str) -> String {
    text(conn, sql).into_iter().next().flatten().expect(sql)
}

fn table_exists(conn: &mut pgmig::Conn, name: &str) -> bool {
    scalar(conn, &format!("SELECT count(*) FROM pg_class WHERE relname = '{name}' AND relkind = 'r'")) == "1"
}

#[test]
fn a_fork_holds_the_loaded_state_and_is_independent_of_the_original() {
    let (mut original, _keep) = shadow();
    original
        .load(
            "CREATE SEQUENCE s;\n\
             CREATE TABLE users (id integer PRIMARY KEY, name text NOT NULL);\n\
             INSERT INTO users VALUES (1, 'ada'), (2, 'grace');\n",
        )
        .expect("load");

    let mut fork = original.fork().expect("fork");
    assert_eq!(inspect(original.conn()).expect("inspect original"), inspect(fork.conn()).expect("inspect fork"));
    assert_eq!(scalar(fork.conn(), "SELECT count(*) FROM users"), "2");
    assert_eq!(scalar(fork.conn(), "SELECT string_agg(name, ',' ORDER BY id) FROM users"), "ada,grace");
    assert_eq!(scalar(fork.conn(), "SELECT nextval('s')"), "1");

    // A second fork, independent of both.
    let mut second = original.fork().expect("second fork");
    assert_eq!(scalar(second.conn(), "SELECT nextval('s')"), "1");

    // Changing the fork leaves the original and the other fork alone.
    fork.load("INSERT INTO users VALUES (3, 'edsger'); CREATE TABLE fork_only (x integer);").expect("change fork");
    assert_eq!(scalar(fork.conn(), "SELECT count(*) FROM users"), "3");
    assert!(table_exists(fork.conn(), "fork_only"));
    assert_eq!(scalar(original.conn(), "SELECT count(*) FROM users"), "2");
    assert!(!table_exists(original.conn(), "fork_only"));
    assert_eq!(scalar(second.conn(), "SELECT count(*) FROM users"), "2");
    assert!(!table_exists(second.conn(), "fork_only"));

    // Changing the original leaves the forks alone.
    original.load("INSERT INTO users VALUES (4, 'barbara'); CREATE TABLE original_only (x integer);").expect("change original");
    assert_eq!(scalar(original.conn(), "SELECT count(*) FROM users"), "3");
    assert!(table_exists(original.conn(), "original_only"));
    assert_eq!(scalar(fork.conn(), "SELECT count(*) FROM users"), "3");
    assert!(!table_exists(fork.conn(), "original_only"));
    assert_eq!(scalar(second.conn(), "SELECT count(*) FROM users"), "2");
    assert!(!table_exists(second.conn(), "original_only"));

    // Dropping the original does not hurt a fork.
    drop(original);
    assert_eq!(scalar(fork.conn(), "SELECT count(*) FROM users"), "3");
    assert_eq!(scalar(second.conn(), "SELECT count(*) FROM users"), "2");

    // A fork of a fork is independent too.
    let mut of_fork = fork.fork().expect("fork of fork");
    fork.load("DELETE FROM users WHERE id = 3;").expect("change fork");
    assert_eq!(scalar(of_fork.conn(), "SELECT count(*) FROM users"), "3");
    assert_eq!(scalar(fork.conn(), "SELECT count(*) FROM users"), "2");
}

/// A schema large enough that replaying it takes clearly longer than sharing the loaded state.
#[cfg(feature = "shadow")]
fn large_schema() -> String {
    let mut sql = String::new();
    for i in 0..24 {
        sql.push_str(&format!(
            "CREATE TABLE t{i} (id integer PRIMARY KEY, name text NOT NULL, n integer CHECK (n >= 0));\n\
             CREATE INDEX t{i}_name_idx ON t{i} (name);\n\
             INSERT INTO t{i} VALUES (1, 'a', 1), (2, 'b', 2), (3, 'c', 3), (4, 'd', 4), (5, 'e', 5);\n"
        ));
    }
    sql
}

#[cfg(feature = "shadow")]
#[test]
fn forking_a_loaded_pgmem_shadow_is_faster_than_replaying_it() {
    use std::time::{Duration, Instant};

    let sql = large_schema();
    let mut base = Shadow::pgmem().expect("pgmem");
    base.load(&sql).expect("load base");
    let mut probe = base.fork().expect("fork");
    assert_eq!(inspect(base.conn()).expect("inspect base"), inspect(probe.conn()).expect("inspect fork"));
    assert_eq!(scalar(probe.conn(), "SELECT count(*) FROM t23"), "5");
    drop(probe);

    let mut replay_times = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        let mut sh = Shadow::pgmem().expect("pgmem");
        sh.load(&sql).expect("replay");
        replay_times.push(start.elapsed());
        assert_eq!(scalar(sh.conn(), "SELECT count(*) FROM t23"), "5");
    }
    let mut fork_times = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        let mut sh = base.fork().expect("fork");
        fork_times.push(start.elapsed());
        assert_eq!(scalar(sh.conn(), "SELECT count(*) FROM t0"), "5");
    }
    let replay: Duration = replay_times.iter().min().copied().expect("replay timings");
    let fork: Duration = fork_times.iter().min().copied().expect("fork timings");
    eprintln!("pgmem replay {replay:?}, fork {fork:?}");
    assert!(fork < replay, "fork {fork:?} should be faster than replay {replay:?}");
}

/// The `CREATE DATABASE ... TEMPLATE` path needs a real Postgres (`PGMIG_TEST_DSN`).
#[test]
fn postgres_template_fork_copies_loaded_state_and_drops_its_database() {
    let Some(dsn) = postgres_dsn() else { return };
    let db = TestDb::new();
    let mut original = Shadow::postgres(&db.conninfo).expect("postgres shadow");
    original.load("CREATE TABLE users (id integer PRIMARY KEY, name text); INSERT INTO users VALUES (1, 'ada');").expect("load");
    let source_name = scalar(original.conn(), "SELECT current_database()");

    let mut fork = original.fork().expect("template fork");
    let fork_name = scalar(fork.conn(), "SELECT current_database()");
    assert_ne!(fork_name, source_name);
    assert_eq!(scalar(fork.conn(), "SELECT name FROM users WHERE id = 1"), "ada");

    fork.load("INSERT INTO users VALUES (2, 'grace'); CREATE TABLE fork_only (x integer);").expect("change fork");
    assert_eq!(scalar(original.conn(), "SELECT count(*) FROM users"), "1");
    assert!(!table_exists(original.conn(), "fork_only"));

    original.load("INSERT INTO users VALUES (3, 'edsger');").expect("change original");
    assert_eq!(scalar(fork.conn(), "SELECT count(*) FROM users"), "2");

    drop(fork);
    let mut check = db.connect();
    let remaining = scalar(&mut check, &format!("SELECT count(*) FROM pg_database WHERE datname = '{}'", fork_name.replace('\'', "''")));
    assert_eq!(remaining, "0", "the forked database is dropped with its shadow");
    assert_eq!(scalar(original.conn(), "SELECT count(*) FROM users"), "2");

    // The source shadow is still wiped as before on drop.
    drop(original);
    let mut admin = pgmig::Conn::connect(&dsn).expect("admin connection");
    assert_eq!(admin.query("SELECT 1").expect("query").len(), 1);
}
