//! Time and peak memory of `schema inspect` and `schema diff` on a schema of 25, 100 and 1,000
//! tables, and the start-up time of the embedded shadow database. How to run it and what it
//! measured: docs/BENCHMARKS.md.
//!
//! ```text
//! cargo bench -p pgmig --features shadow --bench many_tables            # 25, 100 and 1,000 tables
//! cargo bench -p pgmig --features shadow --bench many_tables -- 25 100  # other sizes
//! ```
//!
//! Each run is a process of its own (this program again, with [`RUN`] set), so that its peak memory
//! is that of one command, as the CLI's is.

#[path = "../tests/it/many_tables.rs"]
mod many_tables;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use many_tables::{many_tables, many_tables_edited};
use pgmig::{Options, Shadow, ShadowSpec, Source, schema_diff, schema_inspect};

/// Set in a child process: which measurement it makes.
const RUN: &str = "PGMIG_BENCH_RUN";
/// Every number is the median of this many processes, or of fewer when they take longer than
/// [`ENOUGH`] together.
const RUNS: usize = 3;
const ENOUGH: Duration = Duration::from_secs(20);
const STARTS: usize = 100;

fn main() {
    if let Ok(run) = std::env::var(RUN) {
        return child(&run);
    }
    // Cargo passes `--bench`; the rest are table counts.
    let mut sizes: Vec<usize> =
        std::env::args().skip(1).filter(|a| !a.starts_with("--")).map(|a| a.parse().expect("a number of tables")).collect();
    if sizes.is_empty() {
        sizes = vec![25, 100, 1_000];
    }

    println!("Median of {RUNS} processes, fewer once they took {} s.\n", ENOUGH.as_secs());
    let (first, _) = measure("start", Path::new("."));
    let (later, _) = measure("restart", Path::new("."));
    println!("Shadow start-up: {:.2} ms for the first in a process, {:.2} ms for a later one (median of {STARTS})\n", ms(first), ms(later));

    println!("| Tables | `schema inspect` | peak memory | `schema diff` | peak memory |");
    println!("| --: | --: | --: | --: | --: |");
    let dir = std::env::temp_dir().join(format!("pgmig-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    for n in sizes {
        std::fs::write(dir.join("from.sql"), many_tables(n)).expect("write from.sql");
        std::fs::write(dir.join("to.sql"), many_tables_edited(n)).expect("write to.sql");
        let (inspect, inspect_peak) = measure("inspect", &dir);
        let (diff, diff_peak) = measure("diff", &dir);
        println!("| {n} | {:.0} ms | {} | {:.0} ms | {} |", ms(inspect), mib(inspect_peak), ms(diff), mib(diff_peak));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn mib(kib: Option<u64>) -> String {
    kib.map_or_else(|| "n/a".to_owned(), |k| format!("{} MiB", k / 1024))
}

/// The median time and the median peak memory (KiB) of up to [`RUNS`] processes that each do `run` once.
fn measure(run: &str, dir: &Path) -> (Duration, Option<u64>) {
    let exe = std::env::current_exe().expect("this program's path");
    let mut times = Vec::new();
    let mut peaks = Vec::new();
    let start = Instant::now();
    while times.len() < RUNS && (times.is_empty() || start.elapsed() < ENOUGH) {
        let out = Command::new(&exe).env(RUN, run).current_dir(dir).output().expect("run the benchmark");
        assert!(out.status.success(), "{run} failed: {}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8(out.stdout).expect("UTF-8");
        let (nanos, peak) = text.trim().split_once(' ').expect("`<nanoseconds> <KiB>`");
        times.push(Duration::from_nanos(nanos.parse().expect("nanoseconds")));
        peaks.push(peak.parse().ok());
    }
    (median(times, |a, b| (a + b) / 2), median(peaks, |a, b| Some((a? + b?) / 2)))
}

/// The middle value, or `mean` of the middle two.
fn median<T: Ord + Copy>(mut values: Vec<T>, mean: impl Fn(T, T) -> T) -> T {
    values.sort_unstable();
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) { mean(values[middle - 1], values[middle]) } else { values[middle] }
}

/// One measurement, in the directory of the two SQL files: prints its nanoseconds and the
/// process's peak memory in KiB (`-` where the system does not say).
fn child(run: &str) {
    let source = |name: &str| Source::Sql(name.into());
    let start = Instant::now();
    let time = match run {
        "start" => shadow_start(),
        "restart" => {
            shadow_start();
            median((0..STARTS).map(|_| shadow_start()).collect(), |a, b| (a + b) / 2)
        }
        "inspect" => {
            let plan = schema_inspect(&source("from.sql"), &ShadowSpec::Pgmem, &Options::default()).expect("inspect");
            assert!(!plan.to_sql().is_empty());
            start.elapsed()
        }
        "diff" => {
            let plan = schema_diff(&source("from.sql"), &source("to.sql"), &ShadowSpec::Pgmem, &Options::default()).expect("diff");
            assert!(plan.to_sql().contains("ADD COLUMN"), "{}", plan.to_sql());
            start.elapsed()
        }
        other => panic!("unknown measurement {other}"),
    };
    let peak = peak_kib().map_or_else(|| "-".to_owned(), |k| k.to_string());
    println!("{} {peak}", time.as_nanos());
}

/// Start an embedded shadow, connect and get one answer from it.
fn shadow_start() -> Duration {
    let start = Instant::now();
    let mut shadow = Shadow::pgmem().expect("start the shadow");
    shadow.conn().query("SELECT 1").expect("query the shadow");
    start.elapsed()
}

/// The most memory this process has had resident (Linux only).
fn peak_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?.trim().strip_suffix("kB")?.trim().parse().ok()
}
