# Benchmarks

`crates/pgmig/benches/many_tables.rs` measures how `schema inspect` and `schema diff` grow with the
schema, and how long the embedded shadow database takes to start:

```bash
make bench                               # 25, 100 and 1,000 tables
make bench BENCH_TABLES="25 100"         # other sizes
cargo bench -p pgmig --features shadow --bench many_tables   # what `make bench` runs
```

The schema is generated (`crates/pgmig/tests/it/many_tables.rs`): every table has a bigserial key,
text, timestamptz and numeric columns, a foreign key to the table before it and an index. `inspect`
prints the SQL that recreates it from its SQL file. `diff` compares that file with a copy whose last
table has one more column. Both run in the embedded shadow database.

Each run is a process of its own and calls the library function behind the command. A number is the
median of three processes, or of fewer once they took 20 seconds together. Peak memory is the most
the process had resident (`VmHWM`; Linux only).

## Results

2026-12-25, `make bench` on a cloud VM with 4 vCPUs (Intel Xeon, 2.60 GHz) and 15 GB of memory, Linux
x86-64, pgmem 0.2.2:

| Tables | `schema inspect` | peak memory | `schema diff` | peak memory |
| --: | --: | --: | --: | --: |
| 25 | 160 ms | 30 MiB | 298 ms | 32 MiB |
| 100 | 830 ms | 47 MiB | 1,701 ms | 52 MiB |
| 1,000 | 63,350 ms | 298 MiB | 126,347 ms | 287 MiB |

The 1,000-table numbers are one process each.

Shadow start-up, including the connection and one query: 1.38 ms for the first in a process, 0.81 ms
for a later one (median of 100).
