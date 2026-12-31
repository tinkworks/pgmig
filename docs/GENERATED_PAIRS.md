# Generated schema pairs

The diff corpus (`corpus/`) is the planner's spec: hand-written cases, each a `from` and a `to`.
Generated pairs test the same round trip on combinations no one wrote down. A seeded generator
builds a schema (`from`) and a copy of it with one to four random edits (`to`). For each pair the
test (`crates/pgmig/tests/it/generated.rs`):

1. loads `from` into a target database and `to` into a shadow, and inspects both;
2. diffs them (with the cast probe and the comparison of views `schema diff` uses) and plans with
   random plan options;
3. applies the plan to the target as the corpus does: one transaction per transactional unit, a
   non-transactional statement (`CREATE INDEX CONCURRENTLY`) on its own;
4. inspects the target again and diffs it with `to`: nothing may be left to change, and the target
   must have `to`'s fingerprint.

It runs on pgmem by default and on Postgres when `PGMIG_TEST_DSN` is set, like every other test.

## Running it

In CI the pairs are part of the test suite: `generated::shard_0` to `shard_7` run 49 fixed pairs
(about 6 pairs per shard at roughly 2 s each in the unoptimized test build on pgmem, far less on
Postgres), in the `rust` job on pgmem and in the `postgres` job on every Postgres version it runs.
Of these, 44 (`CI_SEEDS`) were chosen because they pass and for the kinds of change they have. They
must pass: a known failure among them counts as new. The other 5 (`CI_REFUSED_SEEDS`) are one plan
the planner refuses for each documented limit. A unit test fails when the 49 together no longer have
every kind of change that at least 2 of 2,000 random pairs have.

A change to the generator changes what every seed means. Choose CI's pairs again then, and paste
what it prints over the two lists:

```bash
cargo nextest run --cargo-profile release --profile generated -p pgmig --features shadow \
  --test it --run-ignored only -E 'test(=generated::pick_ci_pairs)' --success-output final
```

By hand, with a seed and a count of your own (pair `i` has seed `PGMIG_GEN_SEED + i`):

```bash
PGMIG_GEN_SEED=1000 PGMIG_GEN_COUNT=10000 \
  cargo nextest run --cargo-profile release --profile generated -p pgmig --features shadow \
  --test it -E 'test(/^generated::shard_/)' --success-output final
```

Add `PGMIG_TEST_DSN="host=127.0.0.1 port=5432 user=postgres"` to run them on Postgres. The
`generated` nextest profile has no time limit per test. The release build matters: pgmem's
inspection is several times faster optimized. On four cores, 10,000 pairs take about 30 minutes on
pgmem 0.2.0 and about 20 on Postgres 18.

In CI, by hand (any branch; `gen_count` also lifts the jobs' time limits):

```bash
gh workflow run ci.yml -f job=all -f test='test(/^generated::shard_/)' -f gen_seed=1000 -f gen_count=2000
```

| Variable | Meaning | Default |
|---|---|---|
| `PGMIG_GEN_SEED` | seed of the first pair | 226000; with no count either, CI's pairs |
| `PGMIG_GEN_COUNT` | number of pairs, over the 8 shards | 48; with no seed either, CI's pairs |
| `PGMIG_GEN_SHRINK_SECS` | time to shrink the first failing pair of each kind; 0 turns shrinking off | 60 |

Replay one pair with `PGMIG_GEN_SEED=<its seed> PGMIG_GEN_COUNT=1`: it runs in `shard_0`.

## A failure

A failing pair prints its seed, the plan options (as a corpus case's `options.toml`), `from.sql`,
`to.sql`, the plan and the error. Then it is shrunk: whole objects are removed from both sides, an
object is made the same on both sides, and columns, constraints, partitions, defaults, `NOT NULL`,
identities and comments are removed, one at a time, keeping each step that still fails the same way
(the same stage, and the same first line of the message with numbers blanked). When only the
fingerprint differs, that line names the kinds of object that differ, and the lines after it say
how. The smallest pair is printed after the first. Pairs that fail the same way are counted, with
their seeds, not printed again.

A failure is one of:

- **failed**: a new bug. The test fails. Record the shrunk pair as a corpus case (its `from.sql`,
  `to.sql` and `options.toml` are printed ready to use) and file an issue.
- **known**: it matches an entry of `KNOWN` in `generated.rs`, an open issue with a test that tells
  its failures apart (pgmem-only entries count on pgmem only). Counted under the issue; the test
  passes. When the issue is fixed, remove its entry.
- **refused**: the planner declined with `unsupported changes` for one of five documented limits
  (`LIMITS`: a column type nothing casts the old one to, a domain's base type, a composite attribute in use, an enum value in use, a table's
  partitioning), and the pair has that change. Counted; the test passes. A refusal for any other
  reason is a failure.

A failure on pgmem that passes on Postgres is pgmem's: file it on tinkworks/pgmem and add a
pgmem-only `KNOWN` entry with its number.

## What it generates

Two schemas, `public` and `app` (created when something is in it), and in them:

- **tables** with 1 to 5 columns of `smallint`, `integer`, `bigint`, `numeric(p,s)`, `text`,
  `varchar(n)`, `boolean`, `date`, `timestamptz`, or one of the schema's enums, domains and
  composite types; `NOT NULL`; literal defaults and `nextval` of a sequence; identity columns
  (`ALWAYS`, `BY DEFAULT`); comments on tables and columns;
- **constraints**: primary keys (often one integer column), unique, check (an expression that fits
  the column's type) and foreign keys to a table's single-column primary key, with `ON DELETE`
  actions; named or left to Postgres to name;
- **indexes**: b-tree on 1 to 3 columns, `DESC`, unique, hash, `lower(text)` expressions, partial;
- **sequences**: `AS` type, start, increment, cache, `CYCLE`, `OWNED BY` a column in the same schema
  (half of those in `from` are also that column's default, as `serial` makes them);
- **enums**, **domains** (base type, default, `NOT NULL`, check) and **composite types**;
- **views** and **materialized views** over a table or another view: some of its columns, `SELECT *`,
  casts to `text`, `GROUP BY` with `count(*)`, or a join or left join with another table or view; with
  or without a `WHERE`, and plain views with or without `security_barrier`;
- **functions** in SQL of one argument (`integer`, `bigint`, `text`), with volatility, `STRICT`, and
  overloads of the same name;
- **partitioned tables**, by range or list on an integer column, with partitions and a default
  partition.

Edits add, drop or change any of these, and move an object to the other schema. When a column or
table that owns a sequence goes, the sequence goes too in half of the pairs and stays in the
others. A reference to an object that is gone (a foreign key to a dropped table, an index on a
dropped column, a column of a dropped enum's type) drops the feature that holds it, or falls back to
`text` for a type, so every edited schema loads.

The plan options `concurrent_indexes`, `if_exists`, `cascade`, `not_valid_constraints` and
`set_not_null_via_check` are each on for about one pair in five.

## Not covered yet

- rows in the tables (data-dependent failures: a type change of a value that does not convert, a
  new `NOT NULL` over nulls, a unique over duplicates), and checks that data survives;
- triggers, policies, procedures, extensions, grants, rules;
- exclusion constraints, `NULLS NOT DISTINCT`, `INCLUDE`, `DEFERRABLE`, `NOT VALID` in `to`,
  generated columns, collations, storage parameters, `UNLOGGED`, identity sequence options;
- hash partitioning, sub-partitions, partition-level indexes and constraints, attach and detach;
- a change of a partition key column's type (Postgres cannot alter it; the generator does not
  try);
- functions in other languages, with more than one argument, or called from defaults, checks,
  indexes or views; views with subqueries, `WITH` or `UNION`, check options, indexes on materialized
  views;
- rename hints (`-- pgmig:rename`) and `matview_no_data`;
- a pgmem shadow against a Postgres target: both sides run on the same backend. The corpus
  shards (`corpus::shard_N`) compare the two on Postgres.
