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
table has one more column. Both run in the embedded shadow database; `diff` loads its two files at the
same time, each in a shadow of its own, so it takes about as long as `inspect` and more memory.

Each run is a process of its own and calls the library function behind the command. A number is the
median of three processes, or of fewer once they took 20 seconds together (the mean of two). Peak memory is the most
the process had resident (`VmHWM`; Linux only).

## Results

2026-12-25, `make bench` on a cloud VM with 4 vCPUs (Intel Xeon, 2.10 GHz) and 15 GB of memory, Linux
x86-64, pgmem 0.2.2:

| Tables | `schema inspect` | peak memory | `schema diff` | peak memory |
| --: | --: | --: | --: | --: |
| 25 | 98 ms | 29 MiB | 91 ms | 36 MiB |
| 100 | 310 ms | 46 MiB | 282 ms | 69 MiB |
| 1,000 | 8,418 ms | 253 MiB | 8,142 ms | 520 MiB |

Before, on a similar VM (2.60 GHz) the same day, 1,000 tables took 63,350 ms to inspect and 126,347 ms to diff (287 MiB): the sequence
of each `bigserial` default was looked up with a query of its own, and `diff` loaded its files one after
the other. Most of what is left is pgmem running the 2,000 statements.

Shadow start-up, including the connection and one query: 2.11 ms for the first in a process, 0.79 ms
for a later one (median of 100).
