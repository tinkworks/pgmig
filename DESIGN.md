# pgmig design

pgmig is a Postgres schema migration tool written in Rust: you write the schema you want in plain
SQL, and pgmig plans and runs the migrations to get there. It supports both declarative
(state-based) and versioned (migration directory) workflows, with lint and drift detection. The
core is a Rust library; the CLI and the Go, Python and TypeScript packages are thin layers over it.

Status: design only. Feature IDs below (`DIF-3`, `MIG-11`, …) refer to [docs/FEATURES.md](docs/FEATURES.md);
milestones refer to [docs/ROADMAP.md](docs/ROADMAP.md).

## Goals

- **Correct plans.** The defining property: for any two states A and B, applying `plan(A, B)` to A
  produces a database whose inspected model equals B's. Everything else is secondary.
- **Postgres semantics without reimplementing Postgres.** pgmig never interprets desired-state SQL
  itself. It executes it in a shadow database and reads the catalog back.
- **No Docker.** The default shadow database is pgmem, an in-memory Postgres embedded in the
  process. A real Postgres can be used instead when needed.
- **Safe by default on live systems.** Lock- and rewrite-aware planning and lint, advisory locking,
  resumable non-transactional applies, plans that only run against the state they were reviewed on.
- **Everything as a library.** Every command is a library call with typed input and output, so the
  language packages expose the same surface as the CLI.

## Non-goals

- A custom schema language. Input is plain SQL.
- Databases other than Postgres.
- A hosted service. Anything that would live in a service (saved plans, registries, drift history)
  is a file or a URL the user controls.

## Pipeline

```
 desired-state SQL ──► shadow DB (pgmem) ──► inspect ──► Model B ─┐
                                                                 ├─► diff ──► Changes ──► plan ──► Plan ──► lint
 target database ──────────────────────────► inspect ──► Model A ─┘                                 │
                                                                                                   ▼
                                                              apply (declarative)  or  write migration file (versioned)
```

1. **Load.** Desired-state SQL (file, directory with `-- pgmig:import`, migration directory, or an
   external command) is split into statements and executed in a fresh shadow database.
2. **Inspect.** One inspector reads the catalog of the shadow database and of the target, producing
   two `Model`s. Because both go through the same queries and the same server-side deparsers
   (`pg_get_expr`, `pg_get_indexdef`, `pg_get_constraintdef`, `pg_get_viewdef`,
   `pg_get_functiondef`, `pg_get_triggerdef`, `format_type`), equal schemas produce equal models. The
   exception is a view, which pgmem and Postgres (and Postgres 15 and later versions) do not always
   print alike: see "Views from two servers" below.
3. **Diff.** `diff(A, B)` compares models object by object and returns a list of `Change`s.
4. **Plan.** The planner turns changes into ordered SQL statements, applies the diff policy (lock-safe
   rewrites, skips, concurrency), and groups statements into transactional and non-transactional units.
5. **Lint.** Rules run over the changes and the planned statements.
6. **Apply / write.** The declarative workflow executes the plan; the versioned workflow writes it as
   the next migration file and updates the sum file.

Several sources (`Source::Merged`, `SRC-7`) are one desired state: each is executed in the order given
in the same shadow database, and the result is inspected once, so merging needs no rules of its own
and a conflict is the server's error. The session's settings and role are reset between them, since
schema dumps change `search_path`. A database cannot be one of them: it has no SQL to execute. A
command (`Source::Command`, `SRC-6`) is a program and its arguments, run without a shell; sources are
read, and commands run, once per state, before the shadow database is opened.

## Crates

Cargo workspace, `crates/pgmig-*` libraries plus the CLI in `apps/pgmig`, following the layout and
build conventions of rust-build and pgmem (one version per dependency, `default-features = false`,
one integration-test binary per crate, injected clock, doctests off).

| Crate | Responsibility |
|---|---|
| `pgmig-model` | The schema model: object kinds, identities, references; canonical serialization and the schema fingerprint (`INS-4`). No I/O. |
| `pgmig-sql` | Statement splitting (dollar quotes, `-- pgmig:` directives), the layout of `schema fmt`, SQL quoting and printing helpers, source positions for diagnostics. |
| `pgmig-conn` | A synchronous `Conn` (`batch`, `query` returning text values, SQLSTATE errors) over the `postgres` crate, used for real servers and for pgmem alike. TLS on rustls (`ring`), chosen by the conninfo's `sslmode` (`disable` to `verify-full`) and `sslrootcert`. |
| `pgmig-shadow` | The shadow database: create, wipe, load SQL files with errors mapped back to file and line, and fork (`SHD-1..4`). |
| `pgmig-inspect` | Catalog queries → `Model`, per Postgres major version, scoped by include/exclude filters. |
| `pgmig-diff` | `Model × Model → Vec<Change>`. |
| `pgmig-plan` | Dependency graph, statement generation, diff policy, lock knowledge, transaction grouping → `Plan`. |
| `pgmig-lint` | Rules, configuration, suppression directives, reporters. |
| `pgmig-migrate` | Migration directory, sum file, revisions table, apply engine, down migrations, checkpoints. |
| `pgmig-config` | `pgmig.toml` parsing, environments, variables. |
| `pgmig` | Facade: one function per command with serde input/output types. Everything the CLI and bindings call. |
| `pgmig-ffi` | C ABI over `pgmig` for the Go package (and anything else that speaks C). |
| `apps/pgmig` | The CLI (clap). Formatting and prompts only; no logic. |
| `bindings/go` | Go module (cgo) over `pgmig-ffi`. Python (PyO3) and TypeScript (napi-rs) come later in `bindings/`. |

### Why synchronous

Migration work is a handful of sequential round trips; async buys nothing and complicates every
binding (no runtime to carry across the C ABI, no `Send` puzzles in PyO3/napi). The core is
synchronous. The `postgres` crate (which pgmem also uses, at the same version) gives a synchronous
client for both real servers and pgmem.

## Shadow database and pgmem

pgmem is a pure-Rust, in-memory, Postgres-compatible database. pgmig starts it in-process through
its public `pgmem::Server` API (a server on a loopback port, with its own small runtime thread) and
connects with the same `postgres` client it uses for real servers. One client code path for both
backends means the inspector, planner and tests never know which one they're on. When pgmem offers
a stable embedding API without the wire layer (tinkworks/pgmem#145), `pgmig-conn` can switch to it
without changing its callers.

Rules:

- **Fidelity is tested, not assumed.** Every corpus case and integration test runs on pgmem and, in
  CI, on real Postgres. When they disagree, it's a pgmem issue to file, not a workaround to write in
  pgmig. Workarounds that are unavoidable live in one module (`pgmig-conn::pgmem::quirks`) and each
  cites the pgmem issue it waits on.
- **Fall back to a real server.** If desired-state SQL needs something pgmem lacks (an extension like
  PostGIS, an unsupported statement), the user points `shadow` at a real Postgres DSN. Errors from
  pgmem for unsupported features say so and suggest this.
- **Stable surface.** pgmig uses only pgmem's public `Server` API, never its executor internals.
  The dependency comes from crates.io.

pgmem gaps that block pgmig features are tracked in [docs/ROADMAP.md](docs/ROADMAP.md#pgmem-dependencies).

## Schema model

The model is a set of objects keyed by identity:

```rust
pub enum ObjectId {
    Schema(Name),
    Relation { schema: Name, name: Name },            // table, view, matview, sequence, partition
    Column { rel: RelId, name: Name },
    Constraint { on: ConstraintOwner, name: Name },   // table or domain
    Index { schema: Name, name: Name },
    Type { schema: Name, name: Name },                // enum, domain, composite, range
    Routine { schema: Name, name: Name, args: Vec<TypeName> },  // identity args, so overloads are distinct
    Trigger { rel: RelId, name: Name },
    Policy { rel: RelId, name: Name },
    Extension(Name),
    Role(Name),
    // ...
}
```

- Object bodies hold exactly what the catalog says, in the deparsed form the server prints. Two
  objects are equal when their bodies are equal; there is no client-side "semantic equality" logic
  that could disagree with Postgres.
- Every object lists the objects it references (column types, foreign key targets, view and function
  dependencies, owned-by sequences). The planner's dependency graph is built from these. Where the
  catalog's `pg_depend` is reliable (real Postgres) it is the source; the inspector cross-checks it
  against references it can derive itself.
- **Fingerprint** (`INS-4`): SHA-256 of the model's canonical serialization (objects sorted by
  identity, fields in fixed order, filters applied, server-version-specific noise removed), printed
  as `h1:<base64>` by `schema fingerprint`. The serialization is hand-written and versioned
  (`pgmig-fingerprint-v1`), not the model's JSON, and holds exactly what the diff compares: columns
  and constraints by name (column order is ignored), and no server-chosen names (an identity's
  sequence) or fields derived from others (`type_ref`, `default_sequences`, constraint flags and
  references). Saved plans, checkpoints and drift checks compare fingerprints.

## Inspector

- One query module per object kind, using only `pg_catalog` (not `information_schema`, which hides
  objects the user doesn't own and loses detail).
- Queries are written for Postgres 15 and later and branch on `server_version_num` where catalogs
  differ.
- Objects belonging to extensions (`pg_depend.deptype = 'e'`) and to system schemas are excluded.
- Include/exclude filters are applied in the queries where possible and on the model otherwise, so
  every command sees the same filtered model.

## Diff

`diff(a, b)` walks both models by identity: in B only → create; in A only → drop; in both with
different bodies → a kind-specific alter. Each object kind has a diff function that knows which
differences can be altered in place and which force a drop and recreate (for example a view whose
column list changes incompatibly, a function whose return type changes, an enum losing a value).

Renames are never inferred. A drop and an add of similar objects stay a drop and an add unless the
user confirms a rename interactively or marks it with `-- pgmig:rename` (`DIF-15`); the diff only
says which hint to write.

A hint is a file-level directive in the desired-state SQL, collected when the files are loaded (the
SQL itself is still only executed, never parsed). The hints that apply to the pair of models (the
old object is in A, the new one in B, the new name is free in A and the old one is not in B) become
`Rename*` changes, planned first. The rest is diffed against A *as it is after those renames*: pgmig
runs the renames on a copy of A in a shadow database and inspects it, so everything a rename also
changes in what the server prints (an index definition naming a renamed column, a foreign key naming
a renamed table) is the server's own text and not a patch to the model. A rename plus another
change to the object is a rename followed by the usual alter. A hint that does not apply is reported
and ignored, so it can stay in the files after it ran. The copy is built like the `--verify` copy,
from what pgmig models, so a hint that applies to a schema with objects pgmig does not model
(a default calling a function, say) fails with a clear error instead of a guess.

### Reference data

The model holds no rows. A `-- pgmig:data` directive (`SRC-12`) names a table whose rows are part of the desired
state; the SQL that inserts them is only executed, and the rows are read back from the shadow database and compared with the
target's (or the replayed migrations') by key. Both sides are read as text under the same session settings, set for that
query only, with `row_security = off`, so hidden rows are an error and not missing ones. The differences are changes
like any other (`InsertRows`, `UpdateRow`, `DeleteRows`): the policy can skip them, and the planner runs them after
the table's columns have settled and before the constraints, indexes and materialized views that check or read the
rows. Among declared tables, referenced ones go first; a referenced table's deletes go last, so that an `ON DELETE`
action does not reach rows about to reference another row. A default that may vary between two loads (any call but
`nextval`) is refused unless the columns are listed: each diff would find a change. In a key it is always refused: no
row would match, and `sync` would replace them all. Enum values the plan renames are renamed in the current rows
before they are compared. Recreating an enum checks its columns before any row changes, so a plan that
removes a value a current row of a declared table holds is refused. Statements are plain
`INSERT`s and `UPDATE`s rather than `ON CONFLICT`, so a database that is not as it was planned fails instead of being overwritten.
Each current row of a partitioned table is read with its partition (`tableoid`): a declared one leaves with a partition
that the plan, after the policy, drops or detaches, so it counts as missing and its insert follows the partition.
Fingerprints do not cover rows.

### Views from two servers

When the desired state was read from a pgmem shadow, a view both sides have that differs, but only in the qualifiers of names, in
parentheses or in column types, is looked at again (`pgmig::same_views`). It is made in a new pgmem shadow from the
text the target's server printed, with what it reads, and is taken as unchanged when pgmem prints it
there as it prints the desired one, with the same columns and called functions. pgmem's column types
are trusted only while everything the view reads has the same types on both sides. Anything else is a
change. A view that could not be made there is a change too and is reported, since it may be none; so is one that
pgmem prints like another view: it prints functions (tinkworks/pgmem#282) and system relations (tinkworks/pgmem#482) without their
schema, and may read its own text of the desired view as something else. What pgmem drops from the desired view's own
text, such as `ROLLUP` (tinkworks/pgmem#482), cannot be seen. A Postgres shadow is not looked at again: use the target's major version. Nor
are two databases, which are compared by their text.

## Planner

1. **Expand.** Each change becomes one or more steps. A forced recreate of an object also schedules a
   drop and recreate of everything that depends on it (`DIF-3`).
2. **Order.** Steps are sorted topologically over the dependency graph: creates after what they
   reference, drops before what they reference is dropped. Cycles (for example mutually referencing
   foreign keys) are broken by creating the tables first and adding the constraints afterwards.
3. **Rewrite for safety.** The diff policy turns risky steps into safe sequences (`DIF-8..12`):
   - `CREATE INDEX` → `CREATE INDEX CONCURRENTLY` in its own non-transactional unit (`--concurrent-indexes`;
     indexes on tables the plan creates or drops, constraint-owned indexes and indexes on partitioned
     tables stay plain);
   - `ADD CONSTRAINT ... CHECK/FOREIGN KEY` → `NOT VALID` then `VALIDATE CONSTRAINT` in a unit of its own, so the
     scan does not hold the lock of the `ADD`;
   - `SET NOT NULL` → `CHECK (col IS NOT NULL)` added and validated the same way, `SET NOT NULL`, drop
     the check;
   - `ADD PRIMARY KEY / UNIQUE` → concurrent unique index, then `ADD CONSTRAINT ... USING INDEX`; a
     key that replaces another is built under a temporary name, then swapped for it in one transaction;
   - index on a partitioned table → `ON ONLY` on the parent, concurrent index per partition,
     `ALTER INDEX ... ATTACH PARTITION`.
4. **Group.** Statements that can't run in a transaction (`CONCURRENTLY`, `ALTER TYPE ... ADD VALUE`
   followed by a use of the new value, `VACUUM`) are put in their own units, so the apply engine and
   the versioned workflow can run or write them separately.
5. **Verify.** In tests and with `--verify`, the plan is applied to a fork of A's shadow state and the
   result is inspected and compared with B. A mismatch is a planner bug and fails loudly.

### Lock knowledge

Lock and rewrite analysis is static, so that it needs no server: a table in `pgmig-plan`
(`locks::StepKind::effects`) maps each kind of step to the locks it takes and whether it rewrites or scans the
table, per Postgres major version, and `plan_with_kinds` gives the kind of each planned statement
(for example: non-volatile `ADD COLUMN ... DEFAULT` is metadata-only; `varchar(n)` →
`text` is binary-coercible; `SET NOT NULL` skips the scan when a validated check exists). The table
is tested against real Postgres in CI by running each step in a transaction and reading `pg_locks`
and the relation's `relfilenode` and scan count before and after (a `CONCURRENTLY` step, which has no
transaction, is read while it waits for its lock). The statements of the diff corpus are run the same
way, to see that none does more than its kind says. A change does not always say which kind it is
(whether a default is volatile, say); then the plan gives the kind that does more.

## Lint

Rules see two inputs: the semantic changes (from `pgmig-diff`) and the statements (from
`pgmig-sql`). For a migration file, pgmig replays the directory up to the previous file in the
shadow database, then runs the file one statement at a time, inspecting before and after each
statement to know exactly what it changed. With fork support in the shadow database this costs one
replay per lint run, not one per statement.

Rules have IDs like `lock/index-not-concurrent`, a default severity, and a config entry
(`error`/`warn`/`off`, `force`). Suppression: `-- pgmig:nolint [rule ...]` on a file or statement.
Reporters: human text, JSON, GitHub annotations.

`schema lint` judges the desired state itself. Its rules see one model, the one the files end with,
and return the objects they object to. To say where an object comes from, pgmig asks the shadow
database for the names of its objects after each statement (one query, not an inspection): an object
is the statement's after which it first appears, and that statement's or its file's `nolint`
suppresses the finding. `--include`, `--exclude` and `--schema` choose what is reported; the rules
still see the rest.

Two kinds of rule look at text, because the catalog does not hold what they judge.
`security/dynamic-sql` reads the tokens of a PL/pgSQL body the catalog returns, follows the variables
an executed string is built from, and does not follow other functions. `statement/<name>` rules are
defined in the configuration: `deny` or `allow` patterns over a whole statement, excused by
`unless_before` or `unless_after` patterns over the file's earlier or later statements. They see the
statement on one line without its comments, and ignore letter case.

## Versioned workflow

### Directory

```
migrations/
  20261125093000_create_users.sql
  20261126101500_add_orders.sql
  pgmig.sum
```

Version = the leading timestamp; description = the rest of the name. `migrate diff <name>` and
`migrate new <name>` write the next file: its version is the UTC time (`YYYYMMDDHHMMSS`), or the
newest file's plus one when the clock does not give a greater one, and the name is sanitized to
`[a-z0-9_]`. Both refuse a directory that does not match its sum file, and rehash it after writing.
A directory holding `pgmig.sum` is also a state wherever one is accepted (`--from`, `--to`,
`SOURCE`): it is checked against the sum file and replayed in version order.

A remote directory (`git+<url>#<ref>:<dir>`, `https://<archive>#<dir>`, `oci://<name>#<dir>`) is
fetched once per command into memory, where it is the same type as migrations embedded in a binary:
one place opens every directory, and nothing after it knows the difference. Nothing is unpacked to
disk, so an archive's paths cannot escape. Git goes through the `git` program, for its credential
helpers and ssh keys, and reads blobs without line-ending conversion; the rest is HTTPS on the TLS stack
pgmig already has. Plain `http` is refused but to this machine, since what is fetched runs on a
database, and OCI content is checked against its digests. A remote directory without migrations and
without a sum file is an error, not an empty state. The crate feature `remote` keeps the HTTP client
out of library builds that do not ask for it.

### Sum file

```
h1:<base64 sha256 of the whole directory>
20261125093000_create_users.sql h1:<base64>
20261126101500_add_orders.sql h1:<base64>
```

Each file's hash is SHA-256 over the previous file's hash, its name, a zero byte and its bytes exactly
as on disk (no newline normalization), so changing, renaming or inserting a file changes every line
after it. The directory hash covers the file lines as written, so a hand-edited sum file is caught.
Versions are digits, ordered as numbers; a duplicate version or a `.sql` file not named
`<version>_<description>.sql` is an error. Two branches that each add a file both rewrite the last line, which
guarantees a version-control conflict instead of a silent merge; `migrate rebase` resolves it.

### Revisions table

`pgmig_revisions` in a configurable schema (`[migrations] revisions_schema`, default `pgmig`), one
row per migration file:

| column | type | |
|---|---|---|
| `version` | `text` primary key | |
| `description` | `text not null` | |
| `kind` | `smallint not null` | 0 normal, 1 baseline, 2 checkpoint |
| `applied` | `integer not null` | statements applied |
| `total` | `integer not null` | statements in the file |
| `executed_at` | `timestamptz not null` | when the file started (the server's `now()`) |
| `execution_ms` | `bigint not null` | time spent on this file alone (also for a file that failed, in any `--tx-mode`), not the run's |
| `error` | `text` | last error, if any |
| `error_stmt` | `text` | statement that failed |
| `hash` | `text not null` | the file's own hash (SHA-256 of its name, a zero byte and its bytes; not chained, so a non-linear insert leaves applied rows valid) |
| `partial_hashes` | `text[] not null` | hash of each applied statement, for resuming |
| `pgmig_version` | `text not null` | |
| `row_hash` | `text not null` | SHA-256 over the row, to catch hand edits |

The table is created on first use, with its schema, and is versioned by its comment:
`pgmig revisions table, format 1`. pgmig refuses a table with a newer format than it knows, and a
table of that name without the comment; an older format is where a later pgmig upgrades the table
in place.

`row_hash` covers every other column except `executed_at` (whose text depends on the session's time
zone and date style), each length-prefixed. Reading the table recomputes it and reports the first
row that does not match as edited by hand, naming its version, so an `UPDATE` that marks a file
applied is caught. It guards against accidents, not against someone who recomputes the hash;
`migrate set` (`MIG-14`) is the supported way to change rows. Values are sent as quoted literals
over the simple protocol, in the caller's transaction.

pgmig never manages the revisions schema: `schema inspect`, `schema diff`, `schema apply` and
`migrate diff` leave it and everything in it out of both sides, as if `--exclude
schema:<revisions_schema>` were always given (an exact name, not a pattern, and no `--include` brings
it back). Otherwise `schema apply` against a migrated database would drop the table.

### Apply engine

1. Take `pg_advisory_lock` (configurable key, timeout, opt-out).
2. Check the sum file, then compare the revisions table with the directory (respecting the execution
   order policy).
3. For each pending file: run session hooks, then its statements in the file's transaction mode,
   updating the revisions row as it goes. In non-transactional mode each statement's hash is
   recorded as it succeeds, so a retry resumes after the last one and refuses if those statements
   changed (`MIG-11`); each statement is marked in flight before it runs, and a retry refuses to
   guess whether a statement left in flight took effect. A `-- pgmig:commit` directive (written by
   `migrate diff` after new enum values) commits the file's transaction there and begins another;
   `--tx-mode all` refuses such a file. Hooks run around each transaction, at session level for a
   file without one. The lock is a session lock: connect directly or through a session-mode
   pooler.
4. Emit a structured report (`MIG-22`).

A statement marked `-- pgmig:sensitive` (`SRC-11`) is shown as `<sensitive statement>` everywhere, the
revisions row included, and the server's message about it is withheld (it can quote the text). It runs
through `Conn::run_sensitive`, the extended protocol without a named statement, because the driver logs
the text of the others (`Conn::query_sensitive` for an assertion, whose rows matter). The splitter refuses a mark that marks nothing, so every reader of SQL files does.

### Checkpoints

`migrate checkpoint [version]` writes `<version>_<description>.checkpoint.sql`: `schema inspect` of the
directory replayed up to that version. It is not a migration (`Dir::files` leaves it out), so replay,
lint, drift and down never see it; only `migrate apply` on a new database does.

- **Pinned.** The sum file lists it right after the migration of its version, chained like any file.
  Its first line, `-- pgmig:checkpoint h1:<hash>`, is the chained hash of the migrations it covers
  (checkpoints left out), so a change to one of them makes it stale. A stale checkpoint is never
  used, and replaying is always correct, so `apply` warns and replays; `validate` fails.
- **Checked.** Before it is written (and by `validate --shadow`) it runs in a fresh shadow database,
  which must equal the replay: the model, the facts `migrate down` compares (owners, privileges, row
  security, policies, triggers, rules), other catalogs the model leaves out (inheritance, storage,
  column statistics, ...), a digest of each table's rows (extensions' too), each sequence's position, and
  the session's settings, which later files would inherit from the covered ones in a replay. What is in
  no schema (publications, event triggers, casts, database settings, ...) survives the wipe of a Postgres shadow, so it would be on both
  sides: it is compared before and after the replay, and a shadow that has any to begin with is
  refused. A statement of a kind that is not modelled refuses it as well, since a shadow need not show
  its effect (`IF NOT EXISTS` does not excuse the rest of the statement). Roles belong to the server and
  other sessions change them too, so they are found by the words of the code that runs, not by comparing. Rows are not copied into a checkpoint: values computed by a
  migration (`now()`, a random key) would be frozen in a file and shared by every database.
- **`NOT NULL` names.** A replay can leave other names than Postgres 18 gives a new table's (written
  ones, or a table renamed since), so the checkpoint writes those out (`CONSTRAINT x NOT NULL`, which
  older versions accept and ignore), as every plan does.
- **Sensitive.** When a covered migration has a statement marked `-- pgmig:sensitive`, which part of the
  schema came from it is not known, so every statement of the checkpoint is marked, and a refusal
  names what differs without its values.
- **Used** when there is no history, no object, and the inspected model is that of an empty database
  (a schema or extension already there may be what an `IF NOT EXISTS` allows for), and the current
  schema is `public`, where the shadow put unqualified names, and no covered migration makes a schema
  that comes earlier on the `search_path`. Nor when it makes the revisions schema, which is there
  already. The newest one within the limit wins.
- **Recorded** as a row per covered migration, kind 2, with the migration's own hash, inserted in the
  checkpoint's transaction. The history then reads as after a replay, so status, drift, down, set and
  the execution order need no special case, and a failure leaves no row and no object.

### Existing databases, status and set

`migrate baseline <name> --url <db>` adopts a database that predates pgmig: it writes `schema
inspect` of it (the managed objects, schema-qualified, never the revisions schema) as the first
file of an empty directory. It refuses a directory that already has files: a fresh database replays
every file in order, so a file recreating the whole schema after them would fail.

`migrate apply` refuses a database with no history (no revisions table, or an empty one) that
already holds objects: a relation (table, view, materialized view, sequence, foreign table,
composite type), enum, domain, range type, function or procedure in a user schema, not owned by an
extension and not in the revisions schema. A schema without such objects, empty or not, does not
count. Running every file onto it would fail half way, or succeed on top of objects nobody meant to
keep. `--baseline <version>` (an exact version or file name, never a prefix, checked in every case)
records every file up to and including it as applied, kind `baseline`, without running it, in one
transaction, then applies the rest; it does so only on a database without history that holds
objects. On a database without history and without objects it is ignored and every file runs, the
baseline file included (the report's `baseline_skipped`); on one that has that version applied it is
ignored; on one with other history it is refused. So a deploy can always pass it: new databases get
the whole schema, the adopted one is baselined once. `--allow-dirty` applies every file anyway.

`migrate status` only reads (no lock): the current version (newest complete row), each file's
status, the pending files, the last error, and each problem `apply` would refuse or stop at (the
directory not matching its sum file, an applied file edited or missing, a row edited by hand, an
out-of-order file, a failure, a statement left in flight), each with how to recover. `--exit-code`
exits 3 when the database is not up to date.

`migrate set <version>` makes the history exactly the files up to and including that version,
running nothing, in one transaction under the apply lock: files without a row get one (kind normal,
every statement applied, the file's hash), rows that are not complete are recorded as complete,
rows edited by hand are rewritten, and rows after the version or without a file are deleted.
Recording a row that is not complete as complete (a failure, a file stopped part way, a statement
left in flight: some statements may not have run), deleting a row that records a complete
migration, and recording an applied file that was edited since, need `--force`; `0` clears the
history. It is the recovery path for a statement left in
flight: check whether it took effect, then finish the file by hand and `set --force` its version, or
undo what it applied and `set` the version before it so `apply` runs the file again.

### Down migrations

`migrate down` doesn't use hand-written down files. It inspects the database as it is now, replays
the directory in the shadow database up to what the revisions table says is applied and up to the
target version, and plans from the live database to the target state (`MIG-15`). Because it starts
from the real state, it works after a partial failure: a file that stopped part way is replayed as
far as its row says it ran, and a failed or stopped file counts as a version to step back over. The
history rows are deleted in the plan's last transaction (a `schema_migrations` table follows), so
the history never says more than the schema has. The diff policy (`skip`) is not applied.

A down destroys data, so the rule fails closed: **a down runs without a flag only when every statement
of the undone files, and every step of the plan that undoes them, can run no user code at all (an event trigger made by a kept file is the one exception: it runs on every
statement of the down, and is the user's own; no
function, operator, cast, domain, index expression, default, check or generated column of a user can
run while it executes), adopts no object that existed before the up, and what it undoes is shown by
the net difference between the two replays, stopped by a data check under a lock, or holds no data.**
Everything else refuses and names its flag. The list is an allow-list in code (`down_statements`):
what is not named is not covered, and what cannot be argued is `unknown_effect`. An extra mark costs a
flag; a missing one costs data. Statements are classified from their tokens (quoted text and comments
are not keywords, a quoted name is folded as the server folds it), never parsed into the model. A name
that is not a type of the server in a column definition may be a domain; a call or an operator may be
a user's; so neither is covered, and the server's own functions are not told apart from a user's.
What is covered, with its reason in one line:

| Statement | Why it runs no user code and loses nothing |
| --- | --- |
| `BEGIN`, `COMMIT`, `END`, `START`, `ROLLBACK`, `LOCK`; `SET`/`RESET` of `search_path`, the timeouts, `client_min_messages`, `check_function_bodies`; `RESET ALL` | Run nothing and store nothing. Any other `SET` (`ROLE`, `SESSION AUTHORIZATION`, `default_tablespace`) changes who owns an object or where it is, and is unmodelled. |
| `CREATE TABLE` (not `AS`, `PARTITION OF`, `INHERITS`, `TABLESPACE`, `USING`, TOAST options) | The table is new and empty: no default, check or generated expression has a row to run on. Undoing it drops it after a check that it is empty. |
| `CREATE INDEX` on plain columns | No expression, predicate, operator class or collation: only the built-in comparison of the columns' types runs over the rows. Dropping it holds no rows. |
| `CREATE VIEW`, `CREATE SEQUENCE`, `CREATE DOMAIN`, `CREATE TYPE AS ENUM`/`AS (...)`, `CREATE SCHEMA name` | New objects nothing uses yet; a view's query runs when it is read, a domain's checks when a column uses it. |
| `CREATE FUNCTION`/`PROCEDURE` in `sql` or `plpgsql` | The body is parsed, not run. Any other language loads code. |
| `ALTER TABLE ... ADD [COLUMN]` of a type of the server with `NOT NULL`, a literal default, a key or a reference | A literal default and `NOT NULL` run nothing; any other type may be a domain whose default and checks run, any other default or a `CHECK` or `GENERATED` runs an expression over every row. The new column is dropped after a check that it is all `NULL`. |
| `ALTER TABLE ... ADD` `PRIMARY KEY`, `UNIQUE` on plain columns, `FOREIGN KEY` on plain columns, a `CHECK` that is `NOT VALID` | An index on plain columns; a foreign key is checked with the equality of the columns' types; a `NOT VALID` check is not evaluated until a `VALIDATE`, which is marked. |
| `ALTER TABLE ... DROP CONSTRAINT`, `RENAME CONSTRAINT`, `ALTER CONSTRAINT`, `DETACH PARTITION`, `REPLICA IDENTITY`, `SET (...)`/`RESET (...)` (not `toast.`) | Rules and flags; no row is read or rewritten. |
| `ALTER TABLE ... ALTER COLUMN` `SET`/`DROP DEFAULT`, `SET`/`DROP NOT NULL`, `DROP EXPRESSION`, `SET STORAGE`, `SET COMPRESSION`, `ADD GENERATED`, `SET GENERATED`, identity options other than `RESTART` | A default is stored, not run; a null scan runs no code; the others are settings. |
| `ALTER INDEX ... RENAME`/`ATTACH PARTITION`; `ALTER TYPE ... ADD VALUE` and one `RENAME VALUE`; `ALTER DOMAIN ... SET`/`DROP DEFAULT`, `SET`/`DROP NOT NULL`, `DROP CONSTRAINT`; `ALTER VIEW ... SET`/`RESET (...)`; `ALTER SEQUENCE` options other than `RESTART`; `ALTER FUNCTION`/`PROCEDURE` attributes | Settings of an object that holds no rows, compared by the net difference. Undoing `ADD VALUE` removes a value, checked to be in no row. |
| `DROP INDEX`, `VIEW`, `FUNCTION`, `PROCEDURE`, `TYPE`, `DOMAIN`, `SCHEMA` (without `CASCADE`) | They hold no rows. The plan makes them again, and its own steps are judged by the same rules (an index over an expression made again is marked). |
| `COMMENT ON` a table, a column of a table or composite type, a constraint, an index, a view, a sequence, a type, a domain, a function, a procedure, a schema | A comment runs no code; the model holds it. |

Not covered, and so marked, with no exception for built-in names: a call (`now()` included), an operator, a cast, a `CHECK`,
an index over an expression or with a predicate, `ALTER COLUMN TYPE`, `SET EXPRESSION`, `ATTACH PARTITION`, `SET LOGGED`/`UNLOGGED`
(a rewrite rebuilds the indexes), `VALIDATE CONSTRAINT`, `ALTER DOMAIN ... ADD`/`VALIDATE`, `ANALYZE`, `VACUUM`, `REINDEX`
(they evaluate index expressions), `CREATE EXTENSION` (its script), every statement on a materialized view, and any `CREATE` or
`ALTER` with `IF NOT EXISTS` or `OR REPLACE`, which may adopt an object that existed before the up and would be dropped or
replaced by the down. The up does not record that an object was new, so a flag is the only way to undo one of these.

Everything else is not covered. Marked `--allow-irreversible`:
- `DROP TABLE`, `DROP COLUMN` (a generated one too), `DROP SEQUENCE`, `DROP ... CASCADE`, `DROP
  EXTENSION` (its tables), any `USING`, `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`, `COPY`, `MERGE` and a
  `WITH` that has one; `DO`, `CALL`, `SELECT`, `VALUES`, `EXECUTE`, `ALTER EXTENSION UPDATE`,
  `CREATE TABLE AS`, everything in "Not covered" above, and every statement on a materialized view (`CREATE`, with or without data, `REFRESH`,
  `DROP`, `ALTER`): it runs its query when it is made, refreshed or made again, and the query may call a
  function, or read a view that does, that changes rows (a function can do anything);
- every `RENAME` of a table, column, schema, sequence, view, function, procedure, type or domain, and a
  second renamed enum value: swapping two names leaves the data under the other name, and the net
  difference of the two states is none;
- an identity or sequence `RESTART` (anywhere in the subcommand), `DROP IDENTITY` (its position goes
  with it), a composite type's attribute added, dropped or changed;
- from the net difference of the two replays, a dropped table or column, a type not known to widen
  (`smallint` to `integer`, `varchar(n)` to a longer one or `text`, `numeric(p,s)` to a larger `p` and the
  same `s`, `real` to `double precision`) or changed with `USING`, an enum value removed, a dropped
  sequence or identity, a dropped extension;
- each statement beyond what the net difference already shows, so the list a caller accepts is not
  shorter than what was done.

Every kind of change is decided in a `match` with no wildcard, so a new one does not compile until it
is decided.

Marked `--allow-unmodelled`:
- every statement or `ALTER` subcommand not on the list: a trigger, a policy, a statistics object, a
  role, a range or base type, a schema with elements or an owner, row security (enable, disable,
  force), an owner, tablespace or schema change, `SET STATISTICS` or `SET (...)` on a column, TOAST
  options, a grant or revoke, `SET ROLE`, a comment on an extension or on a column of a view, any
  unknown first keyword; the history row would be deleted all the same;
- what the two replays hold differently that the model does not hold: the owner, privileges (a
  relation's columns' too), row security, policies and non-internal triggers (an `INSTEAD OF` trigger
  of a view too) of every relation, routine, type and schema, compared between the replay of all the
  applied files and the replay to return to. A view dropped and made again by the undone files has the
  same definition, so the plan is empty, and it has lost its grants, its owner and its trigger; an
  object the plan makes has them in the state to return to; both are named. The owner of a role is
  compared as `<me>` for the role the session runs as, so a replay is compared with a replay;
- an owner the plan cannot know: what the plan makes belongs to the role that runs the down, and when
  the database has objects owned by others the original owner, which is not recorded, was probably
  one of them;
- a range or base type that the state to return to has and the live database has not;
- what `--schema`, `--include` and `--exclude` leave out: the changes of the two replays unfiltered
  that the filtered ones do not hold, since the history row would go while those objects stay;
- a catalog query that failed: never read as nothing to report.

Five things stop a down, each overridden by its own flag and none by another: the first two are above, and:

- **Data the plan would destroy.** Before anything executes, each step of the plan that destroys
  data now present gets a query: a table dropped is empty, a column dropped is all `NULL`, a column
  whose type changes converts to the old type and back to the same value, a removed enum value is
  in no row. A failing conversion fails the check, and only a query that answers "nothing to lose"
  passes. The queries run with `row_security = off`, so a table whose policies hide its rows from the
  owner makes the server refuse the query and the check fail, not pass. The transaction that runs a
  destroying step then takes `ACCESS EXCLUSIVE` locks on its tables and repeats the checks, so a row
  inserted since is not lost; the step fails and rolls back. `--no-checks` skips both (an up/down/up
  test without data needs no flag: the checks pass).
- **Drift.** The live schema is compared with the replay of the applied files first; a difference
  means the plan would revert what the migrations did not make, so it is refused without
  `--allow-drift`, which is also how a down that failed part way is finished.
- **A history that cannot be trusted.** An applied file edited or missing, a row edited by hand, a
  statement left in flight, a directory that does not match its sum file, or a newest version that
  changed while the down waited for the lock (another down ran first): refused, no flag. Two downs
  at once undo one version, not two.

Statements that cannot run in a transaction (`CREATE INDEX CONCURRENTLY` when asked for) and the
commit point of an added enum value are in the plan as for `schema apply`. A plan of several units
is not atomic; the history is deleted with the last one, so after a failure the database no longer
matches it and `--allow-drift` finishes the job.

The `.down.sql` files of the up/down layout are ignored, as before, and `migrate import` leaves them on
disk. Keeping them as an option (running a hand-written down instead of the computed one) is not
built; a hand-written down can undo a data change, so it is a decision for the owner and is left
open.

## Declarative workflow

`schema apply` = inspect target, load desired state, diff, plan, lint, confirm, execute (in units,
with the same advisory lock and hooks as the versioned engine). `schema plan` saves the plan with its
from- and to-fingerprints; `schema apply --plan <file>` re-inspects the target and refuses unless the
fingerprint matches (`DEC-4`).

Policy rules (`DEC-5`, `pgmig-plan`'s `statement_rules`) judge the statements about to run, not the
changes: a plan may be edited or saved, and a migration file has no changes. A statement's kinds are
read from its tokens, as `migrate down` does, and what is not recognized is `other`, so an `allow` rule
fails closed. The CLI checks before it asks for approval, and `api::apply` checks again with the time
at which it runs. `migrate apply` checks under the advisory lock, before the revisions table is made.

### Formatting

`schema fmt` (`INS-6`) works on tokens, not on parsed SQL, so there is no grammar that could disagree
with the server's. It changes whitespace and the case of unquoted keywords, which the server folds, and
nothing else. Each statement's result is compared with the original token by token, and the file's
statements and directives with those it had; what differs is left as written. A statement is laid out
until the result no longer changes, so formatting twice is formatting once. Tests check both over the
corpus, and that each case's desired state inspects as the same model once formatted.

## Drift

`drift check` computes the expected state (the migration directory replayed to the version recorded
in the revisions table, or the desired-state files) and the live state, and diffs them. The output is
the plan that would bring the live database back to the expected state, plus a non-zero exit code.

`--webhook` posts that report once, on drift only. Its URL may be a secret as a whole, so messages name
the host alone, and redirects are not followed. The URL is checked before the comparison runs: a webhook
that can never work should fail the first run, not the first drift. A failed delivery exits `1`, not `3`:
whoever waits for the post would otherwise not learn that it is missing. The HTTP client is that of
remote migration directories, in the same crate feature.

## Tests in SQL

`schema test` and `migrate test` run `.test.sql` files (TST-1 to TST-3; the README has the format). They
are SQL with `-- pgmig:` directives, like every other input. All files are parsed and checked before a
database is opened, and an unknown or misplaced directive is an error, so that a typo never leaves a
test that checks nothing.

- **Isolation.** The desired state is loaded once and each test gets a `Shadow::fork` of it, not a
  transaction to roll back: a test can commit, and can expect an error without a savepoint. Forks are
  made one at a time (a Postgres template must have no other session) and used in parallel.
- **Migrations.** `-- pgmig:migrate` goes through the apply engine, not the shadow's replay, so
  transactions, hooks, assertions and the revisions table behave as in production. The session is reset
  around it, because a real apply has a connection of its own. Checkpoints are off: one would stand in for
  the migrations under test.
- **Cases** are text replacement, which also works where SQL takes no parameter (a type, a column name,
  an expected SQLSTATE).

## Configuration

`pgmig.toml`, TOML so it needs no new language:

```toml
shadow = "pgmem"                       # or a DSN
to = "schema/"                         # the desired state; an array merges several sources
exclude = ["public.tmp_*"]

[migrations]
dir = "migrations"

[env.local]
url = "postgres://localhost/app"

[env.prod]
url = "host=db user=app password=${PGPASSWORD}"
schema = "app"
```

Keys are named after the flags they stand for: `url`, `shadow`, `from`, `to` (also the source of
`schema inspect`, `schema lint` and `schema validate`), `include`, `exclude`, `schema` (the `--schema` scope),
`format`, `migrations.dir` (`--dir`), and `migrations.revisions_schema` (the schema of the
revisions table; no flag). Top-level keys apply to every environment;
`[env.<name>]`, selected with `--env`, overrides them key by key (arrays replace), and a flag wins
over both. `--dry-run`, `--auto-approve` and `--exit-code` stay on the command line. Unknown keys
are errors, so a typo never silently falls back to a default.

`${VAR}` interpolates `--var VAR=value`, or else the environment variable; `$${` is a literal `${`.
Only the top level and the selected environment are interpolated, so another environment's
variables need not be set. Errors name keys and variables, never values (URLs hold passwords).
The file is `--config <path>`, or `pgmig.toml` in the current directory; parent directories are not
searched. `pgmig config validate` checks it.

`[[rollout.stages]]` lists the stages of `migrate apply --rollout`: each a `name` and `envs`. Stages name
environments rather than URLs, so that each database keeps its own settings and a name to report. An
environment there must set its own `url`: with the top level's, a forgotten one would migrate some other
database. A failing stage is finished before the rollout stops, so that one run shows every database
with the problem; put databases that must not be tried after a failure in a later stage.

Later sections, rejected as unknown keys until they exist:

```toml
[env.local.migrations]
tx_mode = "file"

[diff]
skip = ["drop_table"]
concurrent_indexes = true
if_exists = true
cascade = false

[drift]
webhook = "https://hooks.example.com/pgmig/${DRIFT_TOKEN}"

[lint.rules]
"lock/*" = "error"
"naming/table" = { level = "warn", pattern = "^[a-z_]+$" }
"statement/lock-timeout" = { level = "error", deny = "ALTER TABLE *", unless_before = "SET lock_timeout*" }

[policy.rules.no-index-builds-by-day]
deny = ["build_index"]
between = "08:00-18:00"
```

## Errors

Libraries return `thiserror` enums; the CLI uses `anyhow`. Errors from Postgres or pgmem keep their
SQLSTATE and message verbatim and carry the source file and line when the statement came from a file.

## Language packages

All packages call the `pgmig` facade, whose inputs and outputs are serde types.

- **Go (M5):** `pgmig-ffi` exposes a C ABI: opaque handles for long-lived things (a configured
  project), and functions that take and return JSON for commands. Memory is freed by an exported
  `pgmig_free`. `unsafe` is confined to this crate. The Go module (`bindings/go`) wraps it with
  idiomatic types and links prebuilt static libraries for each supported platform, published with
  each release, so users don't need a Rust toolchain.
- **Python and TypeScript (M7):** PyO3 and napi-rs packages over the same facade, built as wheels and
  npm prebuilt binaries.

## Testing

- **Diff corpus.** `corpus/<area>/<case>/{from.sql,to.sql,plan.sql}`. The test loads `from` and `to`,
  diffs, compares with `plan.sql` (blessable with an env var), then applies the plan to `from` and
  checks the result equals `to` (the round-trip invariant) and that `diff(to, to)` is empty.
- **Two backends.** Every corpus case and integration test runs on pgmem by default and on real
  Postgres when `PGMIG_TEST_DSN` is set. CI runs every supported Postgres major version (15 and later).
- **Known-failures ratchet.** Cases that fail only on pgmem are listed in `corpus/pgmem_known_failures.txt`,
  each with the pgmem issue it waits on. CI fails if the list is out of date in either direction.
- **Apply engine.** Fault injection (fail statement *k*, kill the connection) to test resume and the
  revisions table.
- **Generated pairs.** Random schemas from a seeded generator, random edits, the round-trip
  invariant and the target's fingerprint, shrunk to a small pair on failure. See
  [docs/GENERATED_PAIRS.md](docs/GENERATED_PAIRS.md).

## Open questions

1. **Release tooling.** Releases use the same hand-written workflow as pgmem
   (`.github/workflows/release.yml`: native runners, crates.io trusted publishing, binaries on the
   GitHub release). The Go package's prebuilt static libraries and later the wheels and npm
   binaries still need a place in it, as do SBOMs, attestations and a Homebrew tap. Decide before M5.
2. **Lint configuration from code.** Whether `pgmig.toml` is enough or rule configuration also needs
   to be settable from the language packages at call time.
3. **Oldest supported Postgres.** Proposed: 15, since 14 reaches end of community support in November 2026.
