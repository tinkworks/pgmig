//! `schema fmt`: the files are rewritten in one format and describe the same schema.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pgmig::{Error, SUM_FILE, Source, inspect, schema_fmt};

use crate::support::shadow;

/// A temporary directory of files, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(files: &[(&str, &str)]) -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("pgmig-fmt-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        for (name, text) in files {
            let file = path.join(name);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("create temp dir");
            std::fs::write(file, text).expect("write file");
        }
        Dir(path)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).expect("read")
    }

    fn source(&self) -> Source {
        Source::Sql(self.0.clone())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn changed(source: &Source, check: bool) -> Vec<String> {
    let res = schema_fmt(source, check).expect("formats");
    res.changed().map(|p| p.file_name().expect("name").to_string_lossy().into_owned()).collect()
}

const FORMATTED: &str = "CREATE TABLE b (\n    id int\n);\n";

#[test]
fn rewrites_what_is_not_formatted_and_what_it_imports() {
    let d = Dir::new(&[
        ("s/a.sql", "-- pgmig:import ../types\ncreate table a(k e);"),
        ("s/b.sql", FORMATTED),
        ("types/e.sql", "create type e as enum('x');"),
    ]);
    let source = Source::Sql(d.0.join("s"));
    assert_eq!(changed(&source, true), ["e.sql", "a.sql"]);
    assert_eq!(d.read("types/e.sql"), "create type e as enum('x');", "a check writes nothing");
    assert_eq!(changed(&source, false), ["e.sql", "a.sql"]);
    assert_eq!(d.read("s/a.sql"), "-- pgmig:import ../types\nCREATE TABLE a (\n    k e\n);\n");
    assert_eq!(d.read("types/e.sql"), "CREATE TYPE e AS ENUM ('x');\n");
    assert_eq!(changed(&source, false), [""; 0]);
    let all = schema_fmt(&Source::Merged(vec![source.clone(), source]), true).expect("checks");
    assert_eq!(all.files.len(), 3, "a file two sources name is one file");
}

#[test]
fn writes_nothing_when_a_file_is_broken() {
    let d = Dir::new(&[("a.sql", "create table a(id int);"), ("b.sql", "select 'open")]);
    let err = schema_fmt(&d.source(), false).expect_err("unterminated");
    assert!(matches!(&err, Error::Split { path, .. } if path.ends_with("b.sql")), "{err}");
    assert_eq!(d.read("a.sql"), "create table a(id int);");
}

#[test]
fn refuses_what_is_not_a_schema_file() {
    let d = Dir::new(&[("1_a.sql", "create table a(id int);"), (SUM_FILE, "")]);
    let schema = Dir::new(&[("a.sql", "create table a(id int);")]);
    for source in [
        Source::Migrations(d.0.clone()),
        // One file of a migration directory.
        Source::Sql(d.0.join("1_a.sql")),
        Source::Merged(vec![schema.source(), d.source()]),
        Source::Merged(vec![schema.source(), Source::Database("host=localhost".into())]),
        Source::Command(vec!["dump".into()]),
    ] {
        assert!(matches!(schema_fmt(&source, false), Err(Error::Options(_))), "{source:?}");
    }
    assert_eq!(d.read("1_a.sql"), "create table a(id int);");
    assert_eq!(schema.read("a.sql"), "create table a(id int);");
}

#[cfg(unix)]
#[test]
fn keeps_links_and_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let d = Dir::new(&[("real/a.sql", "create table a(id int);")]);
    let (real, link) = (d.0.join("real/a.sql"), d.0.join("link.sql"));
    symlink(&real, &link).expect("symlink");
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    assert_eq!(changed(&Source::Sql(link.clone()), false), ["link.sql"]);
    assert!(std::fs::symlink_metadata(&link).expect("link").is_symlink());
    assert_eq!(std::fs::metadata(&real).expect("file").permissions().mode() & 0o777, 0o640);
    assert_eq!(d.read("real/a.sql"), "CREATE TABLE a (\n    id int\n);\n");
}

const SHARDS: usize = 8;

/// Each desired state of the corpus describes the same schema once formatted.
fn corpus(shard: usize) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus");
    let list = |dir: &Path| {
        let mut v: Vec<PathBuf> =
            std::fs::read_dir(dir).expect("read dir").map(|e| e.expect("entry").path()).filter(|p| p.is_dir()).collect();
        v.sort();
        v
    };
    let cases: Vec<PathBuf> = list(&root).iter().flat_map(|area| list(area)).collect();
    let mut compared = 0;
    for case in cases.iter().skip(shard).step_by(SHARDS) {
        let text = std::fs::read_to_string(case.join("to.sql")).unwrap_or_default();
        let d = Dir::new(&[("to.sql", &text)]);
        changed(&d.source(), false);
        let load = |sql: &str| {
            let (mut sh, _db) = shadow();
            sh.load(sql).map_err(|e| e.to_string())?;
            Ok::<_, String>(inspect(sh.conn()).expect("inspect"))
        };
        // What pgmem cannot load (corpus/pgmem_known_failures.txt) cannot be compared on it.
        let Ok(before) = load(&text) else { continue };
        let after = load(&d.read("to.sql")).unwrap_or_else(|e| panic!("{}: {e}\n{}", case.display(), d.read("to.sql")));
        assert_eq!(after, before, "{}", case.display());
        compared += 1;
    }
    assert!(compared > 15, "{compared} cases compared");
}

#[test]
fn corpus_keeps_its_model_0() {
    corpus(0);
}

#[test]
fn corpus_keeps_its_model_1() {
    corpus(1);
}

#[test]
fn corpus_keeps_its_model_2() {
    corpus(2);
}

#[test]
fn corpus_keeps_its_model_3() {
    corpus(3);
}

#[test]
fn corpus_keeps_its_model_4() {
    corpus(4);
}

#[test]
fn corpus_keeps_its_model_5() {
    corpus(5);
}

#[test]
fn corpus_keeps_its_model_6() {
    corpus(6);
}

#[test]
fn corpus_keeps_its_model_7() {
    corpus(7);
}
