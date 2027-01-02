# pgmig

Postgres schema migrations from plain SQL. Write the schema you want; pgmig works out the
migration, checks it, and runs it. No Docker: desired-state SQL runs in
[pgmem](https://github.com/tinkworks/pgmem), an in-memory Postgres embedded in the process, and
pgmig reads the result back from the catalog, so the plan follows Postgres' own semantics.

Status: core schema management is implemented: inspect, diff, plan and apply of schemas, tables,
columns and their attributes, constraints, indexes (including concurrent and partitioned), sequences,
enums, domains, composite types, extensions, partitions, views and materialized views, functions and
procedures; saved plans, drift checks, versioned migrations, `pgmig.toml` configuration, the lint
engine with its first rules, the library API and the `pgmig-ffi` C ABI crate. Triggers, policies,
roles and grants, the rest of the lint rules, language bindings and tooling are in progress: see
[docs/ROADMAP.md](docs/ROADMAP.md), [CHANGELOG.md](CHANGELOG.md) and the full feature list in
[docs/FEATURES.md](docs/FEATURES.md). The design is in [DESIGN.md](DESIGN.md).

## Install

```bash
cargo binstall pgmig-cli       # the `pgmig` binary, prebuilt (or: cargo install pgmig-cli)
cargo add pgmig                # the library
```

Prebuilt binaries for Linux (glibc and static musl), macOS and Windows are attached to each
[GitHub release](https://github.com/tinkworks/pgmig/releases).

## Try it

```bash
cargo run -p pgmig-cli -- schema diff --from postgres://localhost/app --to schema.sql
cargo run -p pgmig-cli -- schema diff --from old.sql --to new.sql
cargo run -p pgmig-cli -- schema inspect postgres://localhost/app
cargo run -p pgmig-cli -- schema fingerprint schema.sql   # h1:..., the same for the database it describes
```

Flags can live in `pgmig.toml` under their own names, with `[env.<name>]` sections selected by
`--env` (see [DESIGN.md](DESIGN.md#configuration)); `pgmig config validate` checks the file:

```toml
shadow = "pgmem"
to = "schema/"

[env.local]
url = "postgres://localhost/app"
```

A source can also be a command whose standard output is SQL, such as an ORM's schema dump, and
several sources merge into one desired state: repeat `--to` (or `--from`, or the `SOURCE` argument),
or give the key an array:

```bash
pgmig schema diff --from "$DATABASE_URL" --to 'exec:python manage.py dump_schema' --to extra.sql
```

```toml
to = ["exec:python manage.py dump_schema", "extra.sql"]
```

- `exec:<program> [argument ...]` is split on whitespace outside single or double quotes and run
  without a shell, in the current directory; for a pipe, write `exec:sh -c '...'`. Its standard error
  is passed through. A command that fails or prints no SQL statement is an error, never an empty
  schema. Errors name the program, not its arguments. A `pgmig.toml` with an `exec:` source runs
  that program, so read the file before using one you did not write.
- Merged sources (SQL files, migration directories and commands, not databases) run in the order given
  in one shadow database, so a later one can refer to what an earlier one made; an object two of them
  make is an error. A file that several of them name or import runs once. `SET search_path` and other
  session settings do not carry over to the next source. So a file that has a `SET` (or `RESET`, or
  `SELECT set_config(...)`) is refused when a later source needs it too: give each source its own.

`--shadow <url>` runs SQL files in an empty real Postgres database instead of pgmem (for
extensions pgmem doesn't have).

`--include` / `--exclude` (repeatable) limit what `diff`, `inspect`, `fingerprint` and `apply` manage, by
`[kind:]schema[.object[.column]]` globs (`*`, `?`; kind `schema`, `table`, `enum`, `domain`,
`composite`, `sequence`, `view`, `materialized_view`, `function` or `procedure`):
`--exclude 'public.tmp_*'` leaves those objects alone on both sides. A managed object may reference
an unmanaged one (a foreign key to an excluded table); the plan assumes it exists. `--schema <name>`
manages one schema's objects (not the schema itself); `inspect` and `diff` print their names
unqualified (types, defaults and constraint definitions keep their schema), while `apply` prints
and runs schema-qualified SQL so the target's `search_path` cannot redirect a statement to another
schema. Without it, every schema is managed and names are qualified.
Databases are inspected with `search_path` set to `pg_catalog` alone, so a role's or session's
`search_path` does not change how a schema prints.

`--skip <kind>` (repeatable; on `schema diff`, `schema apply` and `migrate diff`; config: `[diff]
skip = ["drop_table", ...]`, used when no flag is given) never plans that kind of change. Kinds are
the `kind` names of the JSON changes (`drop_table`, `drop_column`, `drop_schema`, `drop_sequence`,
`drop_constraint`, `alter_column_type`, `add_enum_value`, ...). A change that cannot run without a
skipped one, or only clears the way for it, is skipped too: a schema whose table is kept, the
foreign keys of a kept table and its place as a partition, a partition of a table that a kept
foreign key references, a column or identity whose sequence is
kept (`drop_sequence`), a foreign key over a column keeping its type, a default naming an enum
value not added. Skipped changes are printed on stderr (`skipped drop_schema app (because
drop_table app.t is skipped)`), and since the difference stays, every later diff finds them again.

| `skipped[]` field | Meaning |
| --- | --- |
| `kind` | The change's kind. |
| `object` | What it is about: `app`, `public.t`, `public.t.c`. |
| `statement` | The SQL it would have run (null for an unsupported enum change). |
| `because` | Null when its kind is skipped; otherwise `{kind, object}` of the skipped change it needs. |

The JSON responses of `schema diff`, `schema apply` and `migrate diff` carry `skipped` (empty
without a policy); `changes` and the plan leave those changes out.

`--concurrent-indexes` (same three commands; config: `[diff] concurrent_indexes = true`;
`--no-concurrent-indexes` overrides the config) creates and drops indexes with `CREATE [UNIQUE] INDEX
CONCURRENTLY` and `DROP INDEX CONCURRENTLY`, so writes to the table are not blocked. Postgres refuses
these statements inside a transaction, so a plan becomes an ordered list of *units*: runs of statements
that share a transaction, and each concurrent statement on its own outside one (the plan's
`non_transactional` JSON field lists their statement indexes; the text of a plan marks each with
`-- pgmig:notx`). Indexes on a table the plan creates or drops, indexes a constraint owns and
`DROP INDEX` on a partitioned table keep the plain statement; a new index on an existing partitioned
table is built without blocking writes: `CREATE [UNIQUE] INDEX ... ON ONLY` on the parent (and any
partitioned partition), `CREATE [UNIQUE] INDEX CONCURRENTLY` on each existing leaf partition (plain
for a partition the plan creates), and `ALTER INDEX ... ATTACH PARTITION` bottom-up, so the parent
index becomes valid after the last attach (the plain statement is kept when the plan attaches or
drops a partition). A new primary key or unique constraint is built as a concurrent unique index and
attached with `ADD CONSTRAINT ... USING INDEX`. One that replaces another key of its table is built under a
temporary name (`<constraint>_pgmig_new`) while the old key is there; one transaction then drops the old key
and the foreign keys to it, and adds the new key and the foreign keys. A replaced key keeps the plain `DROP
CONSTRAINT` and `ADD CONSTRAINT`, which block reads and writes while the index is built, when a column of
both keys changes type or its generated expression, when a column of the new key changes type and is in a foreign key to another replaced
key, when declared rows of the table change (for a partition, these changes count on its partitioned table too), on a partitioned table, on a partition the plan attaches or detaches, for a new key `USING INDEX TABLESPACE` or `WITHOUT OVERLAPS`, and
when another constraint, a view or a routine that the plan drops and adds back (a changed `CHECK`, or a view of a column
that changes type, say), or a column's default or identity that it replaces or drops with the `NOT NULL`, must go before the build
and can only come back after it. `schema apply` commits each unit before the next, so a
failure leaves the earlier units applied; a failed `CONCURRENTLY` build can leave an `INVALID` index,
and the error names it and says to remove it with `DROP INDEX CONCURRENTLY`. `migrate diff` writes a
plan with such statements as one file per unit with consecutive versions (`<name>.sql`,
`<name>_2.sql`, ...), a concurrent statement's file starting with `-- pgmig:txmode none`, all hashed
into the sum file together; its JSON response lists them in `files` (`file` and `version` are the
first). Such a plan cannot be combined with `--edit`. `-- pgmig:notx` belongs to the text of a plan
(`schema diff` output, `--edit`); a migration file holding it is refused, so save such a plan with
`migrate diff` rather than from `schema diff`.

`--not-valid-constraints` and `--set-not-null-via-check` (same commands and `schema plan`, off by
default) keep the scan of an existing table from blocking writes: a `CHECK` or `FOREIGN KEY` is added
`NOT VALID` and then validated, and `SET NOT NULL` is proven by a temporary check added and validated
the same way. The `VALIDATE CONSTRAINT` is a unit of its own outside a transaction, as a concurrent
statement is, so the lock of the `ADD` is released before the scan; `migrate diff` writes it as a file
of its own, and `--edit` is refused there. When a `VALIDATE` fails, its constraint stays, `NOT VALID`:
mend the rows and plan again or, with migration files, run `migrate apply` again, which resumes at the
`VALIDATE`. A change planned between the drop and the add of something writes rely on (a constraint,
unique index, default, identity, `NOT NULL`, column, column type, replica identity or partition) keeps
its plain statement, so the replacement stays in one transaction. The new one can have another name, be
of another kind (a `CHECK` for a `NOT NULL`, a foreign key, the limit of a `varchar(n)`, the bound of a
partition or a value removed from an enum; a unique index for a case-insensitive type or collation), or
be on the partition, parent or domain instead. The same goes for a default, identity or generated expression
and the `NOT NULL` or check of its column: a column that becomes an identity, for example, gets a plain
`SET NOT NULL`. A changed default, a `NOT NULL`, a check and any other change to what fills or checks a column are held
with declared rows inserted or updated after them, because a foreign key can need such a row for a default, and a
function that a default calls can read it. A renamed table or column is held with a view, table or column that
gets its old name and with replaced functions, whose bodies can use it. A function replaced in place is also held with a changed default, a `NOT NULL`,
a check and any other change to what fills or checks a column, because a default or check can call it, and a view
replaced in place with a changed default, which its `CHECK OPTION` can refuse. pgmig does not look at which column
calls the function or which view has the option. It matches columns by name here, also across tables, so
a plan can keep a plain statement that did not need it.

Only the combinations above are held together. With others, some writes that the old and the new schema both
accept can be refused during the scan, and after a failed `VALIDATE` until the rest is applied. This is above
all so for what a function's body reads or calls, which pgmig does not look into. Two examples, where a column
gets a `NOT NULL` and keeps a default that calls a function `f()`:

- `f()` calls a function that the plan drops and creates again, because its return type or a parameter name
  changes. Until it is created again, `f()` gives what the old one gave (a null, for example, which the
  temporary check refuses). When its old body names a table that the plan has renamed by then, inserts that
  use `f()` fail in any table, whether or not a column gets a `NOT NULL`.
- `f()` reads a view that the plan replaces in place. Until then, it reads the old view.

Other objects the plan drops and creates again, such as a view, are missing during the scan, and stay missing
after a failed `VALIDATE` until the rest is applied. When every write has to succeed throughout, plan such
changes without these flags, or change the function or view first, in a migration of its own.

`--if-exists` and `--cascade` (on `schema diff`, `schema apply`, `schema plan` and `migrate diff`;
config: `[diff] if_exists = true` and `[diff] cascade = true`; `--no-if-exists` and `--no-cascade`
override the config) change the statements a plan writes, and are off by default. With
`--if-exists`, `CREATE SCHEMA`, `CREATE TABLE` (also `PARTITION OF`), `CREATE SEQUENCE`, `CREATE
INDEX` (also `CONCURRENTLY`) and `ALTER TABLE ... ADD COLUMN` get `IF NOT EXISTS`, and `DROP
SCHEMA`/`TABLE`/`SEQUENCE`/`INDEX`/`TYPE`/`DOMAIN`/`FUNCTION`/`PROCEDURE`, `ALTER TABLE ... DROP
COLUMN`, `DROP CONSTRAINT` and `ALTER TYPE ... DROP ATTRIBUTE` get `IF EXISTS`, so a plan that was
partly applied can run again.
Postgres has no `IF NOT EXISTS` for `CREATE TYPE` (enums and composite types), `CREATE DOMAIN` or `ADD
CONSTRAINT`, and no `IF EXISTS` for `ALTER INDEX ... ATTACH PARTITION`, so those stay as they are,
and so does every statement whose effect does not depend on
whether the object exists. Note that `IF NOT EXISTS` skips an object that exists with a different
definition (including an `INVALID` index a failed `CONCURRENTLY` build left), without comparing
them. With `--cascade`, `DROP SCHEMA`/`TABLE`/`SEQUENCE`/`INDEX`/`TYPE`/`DOMAIN`/`FUNCTION`/
`PROCEDURE`, `DROP COLUMN` and `DROP CONSTRAINT` get `CASCADE`. **`CASCADE` makes Postgres drop
everything that depends on the object, including views and other objects pgmig does not manage or
that `--include`, `--exclude` and `--skip` leave out, and the plan does not list them.** Use it only
when that is what you want. `DROP INDEX CONCURRENTLY` has no `CASCADE` form and keeps the plain
statement.

`--edit` (on `schema apply` and `migrate diff`) opens the planned SQL in `$VISUAL`, else `$EDITOR`,
else `vi` (split on whitespace, run without a shell) on a private temp file, removed afterwards.
What you save is what runs or is written, with no new diff: drop statements, add your own, or keep
one `-- pgmig:commit` line as the plan's commit point. `schema apply` then shows the edited plan and
asks as usual; with no statements left it applies nothing. `migrate diff` writes the saved text
as-is once it splits and its directives are well placed; with no statements left it writes
nothing. An editor that exits non-zero aborts both. `--edit` needs a terminal and is refused with
`--format json` (usage error, exit `2`). The edited text is not checked against `--skip`: a statement
the skip policy left out runs if you add it back.

Pre-migration assertions: in a migration file, a `-- pgmig:assert` line directly above a statement
makes it an assertion, and `-- pgmig:assert any` makes it part of the file's one-of group. Each is
a single query (`SELECT`, `WITH`, `VALUES`, `TABLE` or a parenthesized one) returning one row of one boolean column, and all of them come before
the file's first other statement (`migrate diff` never writes them; add them by hand, e.g. with
`migrate edit`). Before `migrate apply` runs a pending file, and again each time a run starts it
(a resume included), it evaluates them on the target in a read-only transaction: every plain
assertion must be true and, if the group exists, at least one `any` assertion; NULL counts as false.
Otherwise the run stops with error code `assertion_failed`, naming the assertion and its value (an
assertion that errors or returns another shape stops it the same way, with the server's SQLSTATE
for a query error and the run report in the JSON); nothing of that file runs and no revisions row is written, while earlier files of the run stay
applied (`--tx-mode all` rolls the whole run back). Assertions are not migration statements: they
are not counted in a revisions row, and the file's hash still covers them. Replay in the shadow
database (`migrate diff`, drift checks, `--verify`, fingerprints) and `--dry-run`, `status` and
`--baseline` do not evaluate them, as the shadow has no data. Assertions must be side-effect free:
`READ ONLY` makes the server refuse writes (SQLSTATE 25006, data-modifying `WITH` included) and
`nextval`, but not functions with outside effects (`pg_terminate_backend`, advisory locks,
`set_config`, ...). They run with the session's settings, before a file's `--before-sql` hook in
the per-file modes; with `--tx-mode all` they run inside the run's transaction, after the run's
hook, in a read-only savepoint that is rolled back.

Sensitive statements: a `-- pgmig:sensitive` line directly above a statement (or inside it), in a
migration or a desired-state file, keeps its text out of what pgmig prints, reports, logs and
records:

```sql
-- pgmig:sensitive
ALTER ROLE app PASSWORD '...';
```

`<sensitive statement>` stands for it in errors, JSON, `migrate show`, `migrate down` and the revisions
table. When it fails you get the SQLSTATE and the position, not the server's message, which can quote
the statement. A mark that would apply to no statement (a blank line after it, or on the same line
after a `;`), that has arguments or that is not in lower case is an error before anything runs; a block
comment (`/* pgmig:sensitive */`) is no mark. A marked statement that returns a column of a type without
binary output (`aclitem`) fails with SQLSTATE 42883: cast the column to text. A marked assertion that
fails and returns an enum, a domain or another type of the database's own can be reported without its
SQLSTATE. It does not hide what the
statement leaves in the catalog, which pgmig reads back: a function body or a default it creates is in
`schema inspect` and in plans. The revisions table and the report keep the unsalted SHA-256 of the
statement, and the server's own log follows the server's settings (`log_statement`,
`log_min_error_statement`). Two things matter only to a program that embeds the library: with its own
connection, the notices the statement raises go to its own notice callback; and the embedded shadow
database's SQL parser logs what it parses at debug level (`sqlparser` target of the `log` crate), so
leave that target off.

`--format json` (on `inspect`, `diff`, `validate` and `apply`) prints the command's response as one
pretty-printed JSON document on stdout and nothing on stderr; a failure prints the error object
(`code`, `message`, `sqlstate`, `file`, `line`, `col`, `apply`) on stdout instead. Bad flags are
still reported as text on stderr. `apply` never asks
in JSON mode: pass `--auto-approve` or `--dry-run`.

### `schema fmt`

`pgmig schema fmt schema/` rewrites schema files (and the files they import; `to` in `pgmig.toml` without
an argument) in one format, and prints the files that changed. `--check` writes nothing and exits
with status `3` when a file is not formatted, for CI; with `--format json` the response has `files`, each
with `path` and `changed`.

```sql
CREATE TABLE app.users (
    id bigint PRIMARY KEY,
    -- shown in the header
    name text NOT NULL DEFAULT ''
);
CREATE INDEX users_name_idx ON app.users (lower(name)) WHERE name <> '';
```

- Only whitespace and the case of unquoted keywords change, so the files describe the same schema,
  and formatting again changes nothing. No database is used.
- The columns of a table and the attributes of a composite type have a line each. Another statement is
  one line when it fits in 100 columns, and else has a line for each clause, list item or condition.
- Names, types, literals, function bodies and comments stay as written, and so does one blank line
  between statements. A statement the formatter does not understand is left alone.
- Migrations are refused: `pgmig.sum` and the revisions table hold hashes of their text.

Library: `pgmig::schema_fmt`, `api::schema_fmt`.

### `schema stats`

`pgmig schema stats postgres://localhost/app` prints statistics in OpenMetrics format, for a scrape target
or a textfile collector. The database is only read.

| Metric (gauge) | Labels | Value |
| --- | --- | --- |
| `pgmig_schema_objects` | `kind` | How many objects of the kind the schema has, 0 included: `schema`, `extension`, `table` (partitions too), `column` (of tables; a partition's are its parent's), `constraint`, `index` (those of constraints too), `view`, `materialized_view`, `sequence`, `enum`, `domain`, `composite`, `function`, `procedure`. |
| `pgmig_table_size_bytes` | `schema`, `table` | `pg_table_size` of a table or materialized view: with its TOAST table, without its indexes. |
| `pgmig_index_size_bytes` | `schema`, `table`, `index` | `pg_relation_size` of an index. |

Partitioned tables and indexes hold nothing and have no size; their partitions do. SQL files and
migrations have counts only. `--include`, `--exclude` and `--schema` choose the objects. With `--format json`
the response has `objects`, `sizes` (`tables` and `indexes`, or null) and `openmetrics`, the text.

Library: `pgmig::schema_stats`, `api::schema_stats`.

### `schema diagram`

`pgmig schema diagram schema/` prints an entity-relationship diagram of the tables: their columns, marked
`PK`, `FK` and `UK` (unique on its own), and a line for each foreign key, labeled with its columns.
`--syntax mermaid` (the default) or `--syntax graphviz`, for `dot -Tsvg`.

```mermaid
erDiagram
    "app.posts" {
        bigint id PK
        bigint author_id FK
    }
    "app.users" {
        bigint id PK
        text email UK
    }
    "app.users" ||--o{ "app.posts" : "author_id"
```

- The end at the referenced table is "exactly one", or "zero or one" when a referencing column is nullable. The
  other end is "zero or more", or "zero or one" when a key makes the referencing columns unique.
- A partition is not drawn: its foreign keys are drawn at its partitioned table. A table that `--include`,
  `--exclude` or `--schema` leaves out has no columns, and is there only when a foreign key references it.
- Mermaid has no escapes: what it refuses in a type or name is written as `_` (`numeric(10_2)`), with
  a column's real name after it.

With `--format json` the response has `syntax` and `diagram`, the text. Library: `pgmig::schema_diagram`,
`api::schema_diagram`.

### Rename hints: `-- pgmig:rename`

pgmig never guesses a rename: a column that disappears while another of the same type appears is a
`DROP COLUMN` and an `ADD COLUMN`, which loses the data. Say it is a rename with a hint anywhere in
a desired-state SQL file:

```sql
-- pgmig:rename table public.users accounts
-- pgmig:rename column public.accounts.name full_name
CREATE TABLE accounts (id integer PRIMARY KEY, full_name text);
```

The plan is `ALTER TABLE public.users RENAME TO accounts;` and `ALTER TABLE public.accounts RENAME
COLUMN name TO full_name;`, and the rows stay. The kinds are `table`, `column`
(`<schema>.<table>.<old> <new>`, the table named as in the desired state), `enum`, `domain`, `type`
(a composite type), `sequence` and `index` (`<schema>.<old> <new>`). Names follow SQL: unquoted
ones are lower-cased, `"Mixed Case"` keeps its case. The new name is bare or qualified with the
same schema: a rename never moves an object to another schema. A constraint renamed with the same
definition is already planned as `RENAME CONSTRAINT`; a schema cannot be renamed with a hint.

Postgres 18 names `NOT NULL` constraints after the table and column (`users_id_not_null`), and a rename leaves
those names behind. When both the current state and the shadow database have such names, the plan ends with
`ALTER TABLE public.accounts RENAME CONSTRAINT users_id_not_null TO accounts_id_not_null;`, as it does for any
name that differs (`CONSTRAINT id_required NOT NULL`). `schema plan`, `schema apply` and a `schema diff` from a
database read the names there. `migrate diff` only knows those that replaying the migrations gives, and a database has
others when it is older than Postgres 18, was upgraded to it (`pg_upgrade`), or was restored from an older
server's dump: every table and partition then has the default names. The rename would fail there, so **`migrate
diff` leaves these renames out unless you pass `--rename-not-null`**, which is for databases that ran every
migration on Postgres 18 or later. Without it a new column whose written name another column's constraint may
have gets the server's name. `schema diff` between a migration directory and another state that is not a database
does not compare the names either, so it finds nothing after `migrate diff`. `drift check` does not compare the
names with a migration directory's, alone or merged with other sources, and
`migrate down` does not take a difference in them for drift. The names stay as they are where Postgres cannot
rename them: on a partitioned table while a partition attached with a name of its own stays, and on tables that
share a column through `INHERITS` under different names. When another constraint in the schema already has the
name that `SET NOT NULL` would give, or the same plan makes one that gets it, the server picks another one: the
name is then a difference of its own, which the next diff plans. `--verify` and `schema apply --plan` accept a
name that is left to the next diff. A new column whose name for it stays with another constraint of the table, of a
partition or of a child gets the next free one, written out
(`ADD COLUMN name text CONSTRAINT users_name_not_null1 NOT NULL`). A column that replaces a dropped one of a
partitioned table keeps its own name for it while the dropped one's cannot be renamed out of the way; the next
diff plans the rename. So does a column whose new name `SET NOT NULL` gives to another column in the same plan, when
that one cannot be renamed first: on a partitioned table or a partition, when the plan also adds a column to the
table, or when another constraint in the schema has the name or is to have it. So does a rename that would meet a
name on a partition which the same plan makes or sets `NOT NULL`. A column of an `INHERITS` parent that becomes
`NOT NULL` keeps the server's name when a child's column is set `NOT NULL` first, as the child has a name of its own then.

`migrate baseline` of a Postgres 18 database writes out each name that a new database might not give by itself: one
that was written or left by a rename, one that another constraint in the schema has too, and those its partitions
have (`CREATE TABLE c PARTITION OF p (id CONSTRAINT c_id_not_null NOT NULL) ...`). Replay such a directory with pgmem
or a Postgres 18 shadow: an older server runs it, but has no names to compare.

What else differs between the renamed object and its desired state is planned as usual, after the
rename. A hint applies when the old object exists in the current state, the new one in the desired
state, the new name is free in the current one and the old name is gone from the desired one.
Otherwise it is ignored and reported as a warning (`unused_hints` in JSON), so a hint can stay in
the file after it ran. A malformed hint is an error at its line, also in `schema validate`. In a
migration file a hint does nothing. `--skip rename_table` (or `rename_column`, `rename_enum`,
`rename_domain`, `rename_composite_type`, `rename_sequence`, `rename_index`) leaves a rename out with
the changes that name the renamed object.

When there is a hint to write, `schema diff`, `schema apply`, `schema plan` and `migrate diff` say
so on stderr, and in `hints` in JSON: a table dropped while another with the same columns is
created, and a column dropped while another of the same type is added to the same table.

Applying a hint copies the current state into a shadow database, renames there and inspects the
result, so the rest of the diff compares what the server prints after the rename. The copy is
rebuilt from what pgmig models (the same one `--verify` uses), so a current schema with objects
pgmig does not model that a copied statement needs (a default calling a function, a type from an
extension) fails with error code `rename_hint` and the statement that failed. Remove the hint then,
or rename the object by hand.

### Reference data: `-- pgmig:data`

Rows are data, and pgmig leaves them alone. For a small lookup table whose rows belong to the schema, say so
in a desired-state SQL file and insert them there:

```sql
-- pgmig:data sync public.statuses
CREATE TABLE statuses (code text PRIMARY KEY, label text NOT NULL);
INSERT INTO statuses VALUES ('open', 'Open'), ('closed', 'Closed');
```

`schema diff`, `schema apply`, `schema plan` and `migrate diff` then plan the `INSERT`, `UPDATE` and `DELETE`
statements that bring the table to those rows, with the rest of the plan and in its transaction. The mode says
how far that goes:

| Mode | Missing rows | Rows that differ | Rows not declared |
| --- | --- | --- | --- |
| `insert` | inserted | left alone | left alone |
| `upsert` | inserted | updated | left alone |
| `sync` | inserted | updated | deleted |

The full form is `-- pgmig:data <mode> <schema>.<table> [(<column>, ...)] [key (<column>, ...)]`. It may stand
anywhere in the file, once per table; names follow SQL, as in a rename hint.

- Rows are matched by the primary key, or by the columns after `key`. A key must not be NULL or repeated.
- All columns but generated ones are compared and written, or only the key and the columns listed. A column left out
  takes its default in a new row and is never compared. List the columns when a default changes from one load
  to the next (`now()`, `gen_random_uuid()`): without a list that is an error. A key column with such a default is
  always an error, even when the rows give its value: name other columns with `key`.
- A new row gets the default the plan sets for a column left out. When the default stays and the plan only replaces a
  function it calls, the row can still get the value of the old function: replace the function first.
- `upsert` and `sync` refuse a `GENERATED ALWAYS AS IDENTITY` column outside the key, which an `UPDATE` cannot
  set: list the other columns.
- The SQL that makes the rows is run in the shadow database, not parsed, so any statement will do. Values
  are compared as the server prints them.
- A table is synced after the declared tables its foreign keys reference, also when they reference a partition of one. Rows
  of a table that foreign keys reference are deleted last, once the rows that referenced them have moved on. That goes for
  a key to a partition too when the plan deletes rows of the table with the key, updates a column of the key or moves rows
  between partitions that differ in the key or in how they generate a column of it, unless the plan inserts rows after a
  partition leaves and first moves a row out of it: then the delete stays first. When only the delete of another table can
  make the rows with such a key go, by a cascade, or change the key, through another key's `ON DELETE SET NULL` or
  `SET DEFAULT`, the delete is last if the plan also updates rows of the table with the key, or neither inserts nor updates
  rows of the referenced one; otherwise it stays first, so that a new row can take a unique value of a deleted one. Of
  two deletes that go last, that of the other table goes first, whichever is declared first, unless the referenced table
  has a foreign key to it, or one without an `ON DELETE` action to a table that its delete cascades to: in this last case
  the delete of the table declared last goes first. A row something else still references makes the delete fail or cascade,
  as the foreign key says.
- Rows are updated one at a time, in key order, so two rows cannot swap their values of a `UNIQUE` column. In a
  table that foreign keys reference, a new or updated row cannot take a unique value from a row the plan deletes
  either, since deletes run last. Such a plan fails and is rolled back: make the change in two steps.
- Renaming an enum value renames it in the rows. Removing one that a row of a declared table still holds is refused:
  first apply a desired state that keeps the value and gives no row it, then remove the value.
- Rows of a partitioned table are changed after a table is attached to it, but before when the same plan adds an index, a
  constraint or `NOT NULL` to it. A row only the new partition accepts then fails: attach first.
  If the plan also drops a column of the partitioned table, or makes a column the rows leave out an identity, while it attaches, detaches or drops a partition, it can end in
  a cycle: change the rows on their own.
- A declared row in a partition that the plan drops or detaches is inserted again once the partition has left, in every mode;
  its columns that are not declared take their defaults. With `upsert` and `sync`, a row whose partition key changes is
  updated before instead, which keeps those columns; when its new key still fits the old partition, it leaves with that and
  the next diff inserts it.
- New rows are inserted once the partitions have left, too. Only in a table that foreign keys reference (or reference a
  partition of, itself partitioned, that the leaving one is in), when the plan also
  updates or deletes declared rows, new rows can go first, for those changes to use: one that fits a partition that leaves
  is then lost with it until the next diff inserts it.
- A partition cannot be detached while a foreign key references one of its rows. When the plan inserts rows of the
  referenced table again, its changes to the referencing rows come after the detach, which then fails, on every try: apply
  the changes to the referencing rows on their own first.
- Rows are matched by the key as the database prints it now. Change the type of a key column in one step and the rows in
  another: a value that prints differently in the new type (`1` and `1.00`) looks like another row.
- The rows must be the same on each load. Only defaults are checked: a call such as `gen_random_uuid()` in the `INSERT`
  itself is not seen, and makes other rows every time.
- A sequence is not moved: when rows are declared with values for a `serial` or identity column, the
  application's next insert may take the same value. Leave the column out and use another key.
- `--skip insert_rows`, `--skip update_row` and `--skip delete_rows` leave those changes out.
- The whole table is read from both sides, so keep this to small tables. The plan shows the declared values: a desired
  state with a `-- pgmig:sensitive` statement cannot declare rows.

`drift check` against desired-state files reports declared rows that differ; those of a table that lacks a
key column are not compared, and the missing column is reported. A directive in a migration does
nothing. `schema inspect`, fingerprints and `--verify` cover the schema only: a saved plan is not stale when only rows
changed since, and `--verify` of `schema apply` does not run statements that change rows.

### Tests in SQL: `schema test` and `migrate test`

`.test.sql` files hold tests of the desired state and of migrations. [examples/shop](examples/shop) is a
complete example.

```bash
pgmig schema test tests/schema --to schema/            # each test in a fresh copy of the desired state
pgmig migrate test tests/migrations --dir migrations   # each test in an empty database it migrates
```

```sql
-- Statements before the first test run at the start of every test.
INSERT INTO customers (id, email) VALUES (1, 'ada@example.com');

-- pgmig:test an order is refused
-- pgmig:case of nothing: customer=1 cents=0 code=23514
-- pgmig:case of nobody: customer=9 cents=100 code=23503
-- pgmig:expect error ${code}
INSERT INTO orders (id, customer_id, cents) VALUES (1, ${customer}, ${cents});
-- pgmig:expect true
SELECT count(*) = 0 FROM orders;
```

A `-- pgmig:test <name>` line starts a test. Its statements run one after another, each committed by
itself, and must not fail. `-- pgmig:expect` lines directly above a statement ask for more:

| Expectation | The statement must |
| --- | --- |
| `true` | return one row with one column that is true (NULL is not). |
| `error [SQLSTATE] [text]` | fail, with that SQLSTATE and that text in the message when they are given. |
| `row <value> \| <value> ...` | return exactly the rows of these lines, one line for each, in this order (use `ORDER BY`). A value is the text the server prints; `NULL` is null, and `'NULL'`, `''` and `'a \| b'` are strings. |
| `no rows` | return none. |

`-- pgmig:case <name>: <key>=<value> ...` lines under the `test` line run the test once for each, with
`${key}` replaced in its statements and expectations by the value as written. A value with spaces goes
in single quotes, which stay: `name='Ada Lovelace'` puts a SQL string in. `$${` is left alone, since a
dollar-quoted string can start there.

In a migration test, `-- pgmig:migrate <version>` (a version, a file name or `latest`) applies the files up to
and including that one as `migrate apply` does, `-- pgmig:assert` included, so data added before it
meets the migration:

```sql
-- pgmig:test names are split
-- pgmig:migrate 20260101000000
INSERT INTO customers (id, email, name) VALUES (1, 'ada@example.com', 'Ada Lovelace');
-- pgmig:migrate 20260201000000
-- pgmig:expect row Ada | Lovelace
SELECT first_name, last_name FROM customers;
```

- Tests run in parallel, one per CPU (`--parallel <n>`), each test and each case in a database of its own.
  `--run <regex>` selects by name, `<test>` or `<test>/<case>`. A failing test exits `1`. A mistake in a test
  file, or no test to run, is an error, and then no test runs.
- With `--shadow <url>` the databases are made on that server with `CREATE DATABASE ... TEMPLATE`, so
  the role must be allowed to. Roles and other objects of the whole server are shared by the tests, and
  stay.
- Test files can lie next to the schema: a directory of SQL files leaves its `.test.sql` files out of the
  desired state. In a directory of tests, only the files directly in it run.
- `migrate test` uses `tx_mode`, `before_sql`, `after_sql` and `revisions_schema` of `pgmig.toml`. The test's
  own `SET` and `SET ROLE` do not reach the migrations. Checkpoints are not used: every migration runs.

Library: `pgmig::schema_test`, `pgmig::migrate_test`, `SqlTestOptions`, `SqlTestReport`;
`api::schema_test`, `api::migrate_test` and the C ABI methods of those names.

### Saved plans: `schema plan` and `schema apply --plan`

`pgmig schema plan --url <db> --to <desired> --out plan.json` plans what `schema apply` would do
(same `--shadow`, `--include`, `--exclude`, `--schema`, `--skip`, `--concurrent-indexes`,
`--if-exists`, `--cascade` and `--verify`, and the same config settings) and saves it as a plan file; without `--out` the file
goes to stdout. The database is only read. A plan with no statements is saved too.

The file is pretty-printed JSON: `format` (`1`; another number is refused), `pgmig_version`, `from`
(the `h1:` fingerprint of the database's managed objects when planned, as `schema fingerprint`
prints it), `to` (the fingerprint of the desired state's managed objects), `skipped` (changes
`--skip` left out, when there are any), `options` (filters, schema mode, revisions schema, skip
policy, `concurrent_indexes`, `if_exists`, `cascade`: the scope both fingerprints are relative to), `plan` (the statements,
commit point and statements outside a transaction: what runs) and `sql` (the plan as a script, for
reviewing).

`pgmig schema apply --url <db> --plan plan.json` runs it only if the database still matches. It
reads the file, fingerprints the database's managed objects under the file's own options and, when
that is not `from`, stops with a `plan_stale` error naming both fingerprints and applies nothing;
a change outside the planned scope (another schema, an excluded table) does not make a plan stale,
and is not checked either: a plan that needs an object outside the scope (a foreign key to an
excluded table) can still fail part way when that object changed. `options` itself is not covered
by these checks, and a plan made by another version of pgmig is refused (its fingerprints or SQL may
differ) with a note saying to plan again with this version.
It also refuses a file whose `sql` is not the script of its `plan` (`saved_plan`), so the SQL that
was reviewed is the SQL that runs. Otherwise it shows the SQL and asks as `schema apply` does
(`--auto-approve`, `--dry-run`, `--exit-code`, `--format json`, no prompt without a terminal), runs
the plan's units (a statement outside a transaction on its own, as planned), then fingerprints the
database again: when it is not `to` the changes stay applied and the command fails with
`plan_diverged` ("applied, but the result does not match the planned state") so that CI notices.
That last check is skipped when `skipped` is not empty, since the result is then expected to differ.
`--plan` cannot be combined with `--to`, `--shadow`, `--include`, `--exclude`, `--schema`, `--skip`,
`--concurrent-indexes`, `--if-exists`, `--cascade`, `--verify` or `--edit` (usage error, exit `2`): the file carries its scope
and was verified when planned. With `--format json` the response has `target`, `from`, `to`, `plan`,
`sql`, `applied`, `report` and `fingerprint` (the database's after applying).

pgmig takes no lock: between the check (made again right before the first statement) and the end
of the apply, another session can still change the schema. Use it to keep a reviewed plan from
running against a database that has moved on, not as mutual exclusion. Library: `pgmig::SavedPlan`,
`api::schema_plan`, `api::apply_saved`.

### Policy rules: `[policy.rules]`

Rules in `pgmig.toml` judge the statements about to run, before `schema apply` (saved plans
included), `schema clean`, `migrate apply` or `migrate down` runs any of them:

```toml
[policy.rules.small-changes]
max_statements = 50
message = "split this change: at most 50 statements in one run"

[policy.rules.no-index-builds-by-day]
deny = ["build_index"]
between = "08:00-18:00"                  # UTC; past midnight when the end is before the start
days = ["mon", "tue", "wed", "thu", "fri"]
message = "index builds wait for the evening"

[env.prod.policy.rules.additive]
allow = ["create_*", "add_column", "build_index"]

[env.local.policy.rules]
small-changes = "off"
```

A rule has one of `deny` (no statement does this), `allow` (every statement does only this) and
`max_statements` (`0`: a freeze); `between` and `days` limit when it applies, by the clock of the
machine running pgmig. A denied run changes nothing and exits `1` with the rule's `message` and the
statements that broke it (error code `policy_denied`; `migrate down` lists it with its other
blockers), a dry run too. No flag overrides a rule. An environment's rule replaces the top level's
rule of the same name.

What a statement does is named by kind: `create_`, `alter_` or `drop_` and the object
(`create_table`, `drop_index`, `alter_type`); its word (`insert`, `update`, `delete`, `truncate`,
`do`, `reindex`, `grant`, ...; `SELECT ... INTO` is `create_table`, `DROP OWNED` is `drop_owned`);
for `ALTER TABLE` also what each subcommand does (`add_column`, `drop_column`, `alter_column_type`,
`set_not_null`, `add_constraint`, `validate_constraint`, `rename_column`, `attach_partition`, ...);
`build_index` for `CREATE INDEX`, `REINDEX`, and a primary key, unique or exclusion constraint added
to an existing table without `USING INDEX`; and `other`.
An `allow` rule must cover each thing a statement does, and an index built by `ALTER TABLE` is a thing
of its own: `ADD COLUMN a int UNIQUE` needs `add_column` and `build_index`, `ADD PRIMARY KEY` needs
`add_constraint` and `build_index` (`alter_table` covers the subcommand, not the index). `CREATE INDEX`
and `REINDEX` do nothing else, so `create_index` (or `create_*`) and `reindex` cover them without
`build_index`; to stop every index build, use `deny = ["build_index"]`.
`*` matches any run of characters. A name that matches no kind is an error (`pgmig config validate`).
Rules see statements, not their consequences: what `CASCADE` drops, what the code in a `DO` block or
a function runs, and indexes rebuilt by a type change are not judged, nor are the `before_sql` and
`after_sql` hooks. `migrate apply` judges the statements of every file the run would apply together; on a new database
that starts from a checkpoint, the checkpoint's instead of those of the migrations it covers.

### `schema clean`

`pgmig schema clean --url <db>` (or `url` in `pgmig.toml`) drops every managed object in a
database, for local development: afterwards it equals a new database. It prints the drops and the
target (password redacted, and where it came from) and asks for the database name to be typed;
`--auto-approve` skips the question (needed without a terminal: otherwise usage error, exit `2`),
`--dry-run` only prints. `public` stays, with its standard comment. `--include`, `--exclude` and
`--schema` limit what is dropped (`--schema app` empties `app` and keeps it); an unmanaged object
stays with the managed objects it needs (its schema, an enum a column uses, a sequence a default
uses, a table a foreign key references), each reported as `kept` (on stderr; in JSON, `kept`
with `object` and `because`). The revisions schema (`pgmig`) is never dropped, so drop it yourself
for a full reset. Extensions, and objects pgmig does not model, are not dropped; one that depends
on a dropped object makes the plan fail and roll back. With `--format json` the response has
`target`, `database`, `plan`, `changes`, `kept`, `sql`, `applied` and `report`.

### `migrate apply` report

`pgmig migrate apply --format json` prints the report below on success (`target`, then the fields).
A failure prints the usual error object (`code` `migration`, `message`, `sqlstate`, `file`, `line`,
`col`, `migration`) and exits `1`; its `migration` object (`statement_index`, `statement`,
`applied_files`, `outcome`) also holds the same report as `report`, as far as the run got.

| Field | Meaning |
| --- | --- |
| `dry_run` | Nothing was run. |
| `pending` | File names pending when the run started (to run, or beyond `n`), in run order. |
| `files[]` | Every file of the directory, in version order: `file`, `version`, `status`, `tx_mode` (`file`, `all` or `none`: how the file is to run or ran, set for every file this run was to run, i.e. the pending files up to the limit `n`, in a dry run and after a failure too; null for files beyond `n` and for `already_applied`, `skipped` and `baselined` files), `statements` (to run), `resumed_after`, `execution_ms`, `statement_timings[]`. |
| `files[].status` | `already_applied`, `applied` (by this run), `pending`, `skipped`, `baselined`, `checkpointed` (its changes came with `checkpoint`); after a failure also `failed` (a statement of this file, or its own bookkeeping, failed), `rolled_back` (ran in `--tx-mode all`, undone because a later file, `after_sql` or `COMMIT` failed) and `unknown` (ran in `--tx-mode all` and `COMMIT`'s outcome is not known: it may be applied). Files not reached stay `pending`. |
| `files[].statement_timings[]` | The statements this run ran, in order: `index` (0-based), `line` (1-based), `hash` (as in the revisions table), `execution_ms`. After a failure: those before the failing statement. The SQL text is left out, as statements may hold secrets; `migration.statement` has the failing one. |
| `applied`, `statements` | Files applied and statements run by this run. |
| `execution_ms` | The run, hooks and bookkeeping included. Times are whole milliseconds. |
| `baseline_skipped` | `--baseline` was ignored because the database is empty. |
| `checkpoint` | The checkpoint this new database started from, with the fields of `files[]`; else null. It is not in `files[]` or `applied`; its statements are in `statements`. |
| `checkpoint_skipped` | Why the newest checkpoint was not used on this new database; else null. |

### `migrate apply --rollout`

`pgmig migrate apply --rollout` applies the migrations to many databases, in stages. A stage is a list
of environments in `pgmig.toml`:

```toml
[migrations]
dir = "migrations"

[env.staging]
url = "${STAGING_URL}"
[env.eu]
url = "${EU_URL}"
[env.us]
url = "${US_URL}"

[[rollout.stages]]
name = "canary"
envs = ["staging"]

[[rollout.stages]]
name = "production"
envs = ["eu", "us"]
```

Stages run in order, and the databases of a stage one after another. Every database of a stage is
tried, also after one failed; when any failed, the later stages do not run and the exit status is 1.
What was applied stays applied: after a fix, run the same command again, and it finds nothing to do in
the databases that are done. Every environment's settings are read before the first database is
touched, so an undefined variable in the last stage stops the rollout at once. An environment is in one
stage at most and needs a `url` of its own (the top level's would be some other database). Its other
settings apply as with `--env`, and the flags of `migrate apply` hold for every database; `--url` and
`--env` are refused. With `--dry-run` every stage is checked, also after a failure. A migration directory is
read once for the whole rollout, so a remote one that changes meanwhile is the same for every database.

For tenants in schemas of one database, give each its own environment, with the schema in the `url`
(`options=-csearch_path%3Dtenant_a`) and a `migrations.revisions_schema` of its own.
The schemas must exist, and a new tenant's first run needs `--allow-dirty`: the database already holds the
other tenants' objects.

`--format json` prints `succeeded` and `stages[]`: `name`, `status` (`succeeded`, `failed` or `not_run`)
and `databases[]` with `name`, `target` (the password as `***`), `report` (as above) or `error` (the
usual error object); both are null for a database that was not run. Library: `migrate_rollout`,
`api::migrate_rollout`.

### `migrate checkpoint`

`pgmig migrate checkpoint [VERSION] --dir migrations/` writes the full schema the migrations make up
to `VERSION` (default: the newest) as `<version>_<description>.checkpoint.sql`, and adds it to
`pgmig.sum`. `migrate apply` starts a new database from the newest checkpoint and runs only the files
after it. The result is the one a replay gives, history included: every covered migration is recorded
as applied, kind `checkpoint`, in the checkpoint's transaction. Keep the migrations: databases with
history, `migrate diff`, `migrate down`, `drift check` and `migrate lint` use them as before.

A checkpoint is only written when it equals the migrations. It is run in a fresh shadow database and
compared with a replay, and refused (`checkpoint_mismatch`, with the reasons) when the migrations
leave rows in a table (an extension's tables included), move a sequence, use what pgmig does not
model (a trigger, a policy, a grant, inheritance, ...), or leave a session setting such as
`search_path` changed for the files after them (use `SET LOCAL`, or `RESET` it). Data and those objects
are not written to a checkpoint. If a later migration is the first
to do that, a checkpoint at the version before it still works.

- **Used** only on a database without history that is like a new one: no objects, and no schema or
  extension of its own; the session's current schema must be `public`, and stay so (no covered migration
  makes a schema named like the role, which the default `search_path` puts first). Otherwise every file runs and
  `checkpoint_skipped` says why. `migrate apply N` uses a checkpoint only if it covers at most N files.
  `--no-checkpoint` never uses one.
- **Assertions** (`-- pgmig:assert`) of the covered migrations are not evaluated, as with `--baseline`.
  If `--before-sql` changes the `search_path` that unqualified names in your migrations rely on, pass
  `--no-checkpoint`: a checkpoint's names are schema-qualified, as the shadow database made them.
- **Roles and database settings** are not part of a schema, so a migration that changes them cannot be
  covered. Statements say so themselves; in a `DO` block, or a function when a migration runs code, pgmig looks for the words
  (`CREATE ROLE`, `ALTER DATABASE`, `GRANT a TO b`, ...). It cannot see a role made by SQL that is put
  together from smaller pieces.
- **`NOT NULL` constraints** have names on Postgres 18, which a checkpoint keeps. Postgres 17 and older
  don't, so if your databases are on 18, use pgmem or Postgres 18 as the shadow; an older one refuses a
  migration that writes such a name, and can't see one that a rename left behind.
- **Sensitive statements** (`-- pgmig:sensitive`) in a covered migration: every statement of the checkpoint
  is marked too, and a refusal leaves out their text and the values that differ.
- **Shadow**: a Postgres shadow keeps what is in no schema (a publication, an event trigger, ...) after a
  refused run. The next run refuses the database until you drop it.
- **Stale**: its first line has the hash of the migrations it covers. `migrate edit`, `rm` and `rebase`
  refuse a covered migration (`checkpoint_covers`): remove the checkpoint first with `migrate rm
  <file name>`. When one was changed some other way, `migrate validate` fails (`checkpoint_stale`) and
  `migrate apply` warns and does not use the checkpoint. `migrate validate --shadow` compares every
  checkpoint with a replay again.

Library: `pgmig::migrate_checkpoint`, `ApplyOptions::checkpoints`, `api::migrate_checkpoint`; embedded
migrations include a checkpoint like any other file.

### Remote migration directories

Wherever a migration directory is read (`--dir`, `[migrations] dir`, or a state such as `--to`), it can
be a URL. `migrate apply`, `status`, `set`, `down`, `ls`, `show`, `validate` and `lint`, and `drift
check`, then run without a checkout:

| from | written as |
|---|---|
| a git branch, tag or full commit id | `git+https://github.com/acme/app.git#v1.4.0:db/migrations` |
| a tar archive, plain or gzipped | `https://example.com/app-1.4.0.tar.gz#app-1.4.0/db/migrations` |
| an OCI artifact | `oci://ghcr.io/acme/app-migrations:1.4.0` or `oci://...@sha256:<digest>` |

After `#` comes the directory inside, the root when left out; for git the ref comes first (`#main`,
`#main:db/migrations`, `#:db/migrations` for the default branch). A tag or branch can move between two
commands: name a commit or a digest to run exactly what you reviewed.

- The directory is fetched once per command and kept in memory. It is checked against its `pgmig.sum` as
  a directory on disk is. One without any migrations is an error.
- Commands that write to the directory (`migrate new`, `diff`, `hash`, ...) refuse a remote one, and
  `migrate lint --git-base` needs one on disk.
- Git runs the `git` program, so its credential helpers and ssh keys work (`git+ssh://git@host/repo.git`,
  `git+file:///path`); it never prompts. Files are read as committed, without line-ending conversion.
- An archive's URL can hold `user:password@` (percent-encoded: `/` is `%2F`), sent to that host only. pgmig prints URLs
  without the user, the password and the query.
- An OCI artifact's layers are archives, or single files named by their
  `org.opencontainers.image.title`, as `oras push` makes them. A private registry uses the login in the
  Docker config file (`auths` in `$DOCKER_CONFIG/config.json`, by default `~/.docker/config.json`);
  credential helpers are not run.
- Plain `http` is refused except to this machine. `HTTPS_PROXY` and `NO_PROXY` are honoured, and
  `SSL_CERT_FILE` names a PEM file of root certificates to trust instead of the bundled ones.

A failure to fetch has error code `remote`. Library: these are paths like any other with the crate
feature `remote` (off by default; the CLI and the C ABI have it), and `pgmig::open_migrations` opens
one.

### Migration directory layouts and `migrate import`

A migration directory holds `<version>_<description>.sql` files directly in the directory plus
`pgmig.sum`. The up/down pair layout is read too: `<version>_<description>.up.sql` is the migration
(version and description as in its plain name, file name kept in `pgmig.sum` and in reports), and a
matching `<version>_<description>.down.sql` is left on disk and ignored. Plain and up files can be
mixed as long as no two migrations share a version; other `.sql` files are still a name error.
`migrate rm` and `migrate edit` act on the up file only and leave down files untouched.

`pgmig migrate import --from golang-migrate --dir <dir>` converts that up/down pair layout to
pgmig's format in place: each `<version>_<name>.up.sql` is renamed to `<version>_<name>.sql` (the
version digits stay as written, so `000001_users.up.sql` becomes `000001_users.sql`), `.down.sql`
files stay untouched, and `pgmig.sum` is written over the resulting migrations.

`pgmig migrate import --from prefixed --dir <dir>` converts single-file migrations whose version is an
all-digit prefix followed by `_` or `-`, at any zero-padding width (`1_init.sql`, `0001-add.sql`,
`20240101_x.sql`), to `<version>_<name>.sql` and writes `pgmig.sum`; files using `_` keep their
names and `-` files are renamed.

Nothing changes if a target file already exists, a file name is invalid, or two migrations share a
version; invalid names and duplicate versions are refused before any rename. `--dry-run` only
reports what would change and `--format json` prints `dir`, `from`, `dry_run`, `renamed` (`from`,
`to`, `version`, `description`), `down_files`, `sum_file` and `sum_written`. Library:
`pgmig::migrate_import`, `ImportLayout` (`GolangMigrate`/`Prefixed`), `api::migrate_import`.

### `schema_migrations` history and `--lock-mode`

A target that holds the `schema_migrations(version bigint, dirty boolean)` table (in `public` or
another user schema) is integrated with pgmig's own history. The table is never a managed object:
`schema inspect`, `schema diff`, `schema fingerprint`, `schema clean` and `--verify` leave it out,
and `migrate apply` does not count it as an existing user object when adopting a database. When it
exists, `migrate apply` reads its single row:

- a dirty row is refused (`schema_migrations_dirty`) naming the dirty version, applying nothing;
- a clean version `N` must match a directory file's numeric version (`000001` is `1`; otherwise
  `schema_migrations_missing`), and pgmig's revisions table must agree with it (no complete rows
  newer than `N`, no changed or incomplete rows at or before it; otherwise
  `schema_migrations_conflict`). Every file up to and including `N` is recorded as a complete
  `baseline` row in `pgmig_revisions` without running it (reported as `baselined`), even when the
  database holds no other objects, and the files after `N` apply normally;
- an empty table, no row, or `-1` is no history, and a missing table keeps the usual pgmig behavior
  (pgmig never creates `schema_migrations`).

After each file pgmig applies, when `schema_migrations` exists, its single row is updated to that
file's numeric version with `dirty = false` in the same transaction as the file (or its own
transaction for a non-transactional file), so other tools using the table see the same version; a
failure leaves the previous version. `--dry-run` reads but never writes.

`--lock-mode golang-migrate` (config: `[migrations] lock_mode = "golang-migrate"`, or `"pgmig"`,
the default) makes `migrate apply` and `migrate set` take the advisory lock of the
`schema_migrations` layout instead of pgmig's SHA-256 lock name: key
`crc32_ieee("<current_schema>\0schema_migrations\0<current_database>") * 1486364155` in wrapping
`u32`, widened to `i64`. It conflicts with `--lock-name` and `--no-lock`. Library:
`ApplyOptions::lock_mode`, `SetOptions::lock_mode`, `pgmig::LockMode`.

### `migrate down`

`pgmig migrate down [N] [--to <version>] --url <db> --dir migrations/` undoes the newest migrations
with SQL computed from the database, not written by hand (the `.down.sql` files of the up/down
layout are still ignored). It replays the directory in the shadow database to what the revisions
table says is applied and to the version to return to, and plans from the live database to the
latter, so a file that stopped part way is undone from exactly the statements that ran. No argument
steps back one version; `N` steps back N, `--to <version>` (an exact version or file name) goes back
to it, `--to 0` undoes everything. A failed or stopped file counts as a version, so from a dirty
state one step restores the state before the file. The history rows go in the plan's last
transaction, under `migrate apply`'s advisory lock (`--lock-name`, `--lock-mode`, `--lock-timeout`,
`--no-lock`); a `schema_migrations` table follows. `--include`, `--exclude` and `--schema` choose the
managed objects; `--skip` and the other diff policies do not apply, as a down must reach the target
state exactly.

A down destroys data, so it fails closed: it runs without a flag only when every statement of the undone
files and every step of its plan can run no user code at all (no function, operator, cast, domain, index
expression, default, check or generated column of a user), adopts nothing that existed before the up, and
what it undoes is shown by the net difference, stopped by a data check under a lock, or holds no data
(DESIGN.md gives the reason for each statement on the short list; anything not named is not covered); everything else stops it, prints the plan and what it found, and names its flag. Each flag overrides one kind of stop and no other:

| Found | Meaning | To go on |
| --- | --- | --- |
| `irreversible` | The migrations being undone destroyed data, or may have, or may run code of a user, and the plan cannot restore or rule it out: a dropped table, column, sequence or extension, `DROP ... CASCADE`, `USING`, an identity `RESTART` or `DROP IDENTITY`, any rename of a table, column, schema, sequence, view, function, type or domain and a second renamed enum value (two names swapped leave the data under the other), an enum value removed, a composite attribute changed, a data statement (`INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`, `COPY`, `MERGE`, also inside a `WITH`); and `unknown_effect`, what can run user code or adopt what existed before the up: `DO`, `CALL`, `SELECT`, `CREATE TABLE AS`, every statement on a materialized view, an index over an expression or with a predicate, an `ADD COLUMN` with a call, an operator, a non-literal default, a `CHECK`, a generated column or a type that is not one of the server's, `ADD CONSTRAINT ... CHECK` (not `NOT VALID`), `VALIDATE CONSTRAINT`, `ALTER COLUMN TYPE`, `ATTACH PARTITION`, `SET LOGGED`/`UNLOGGED`, `ALTER DOMAIN ... ADD`, `ANALYZE`, `VACUUM`, `REINDEX`, `CREATE EXTENSION`, and any `CREATE` or `ALTER` with `IF NOT EXISTS` or `OR REPLACE`. The same is asked of each step of the plan (an expression index made again is marked). The printed plan is headed by an `-- IRREVERSIBLE` line for each. | `--allow-irreversible` |
| `unmodelled` | An undone file does what pgmig does not model, so the plan does not undo it: a trigger, a policy, row security enabled, disabled or forced, a grant or revoke, statistics (also `SET STATISTICS` on a column), column or TOAST options, a range or base type, a role, `SET ROLE`, an owner change, a comment on an extension or on a view's column, or any other statement or `ALTER` subcommand not on the list of what is covered ([DESIGN.md](DESIGN.md#down-migrations) says why each covered one loses nothing). What the two replays hold differently that the plan does not restore: the owner, privileges (a view's columns' too), row security, policies and triggers (`INSTEAD OF` too) of a relation, routine, type or schema that the undone files made again (a view dropped and made again has the same definition and an empty plan, and has lost its grants and trigger) or that the plan makes; what the plan makes while the database has objects owned by other roles (the owner of what was dropped is not recorded); changes to objects that `--schema`, `--include` or `--exclude` leave out, which the history row would hide; and a catalog query that failed. Each is named in the output. | undo it by hand, or `--allow-unmodelled` |
| data checks | The plan would destroy data that is there now, checked by a query before anything runs: a table to drop holds rows, a column to drop has a non-`NULL` value, a column's values do not convert to the old type and back to the same value, a removed enum value is in a row. A conversion that fails, or a query the server refuses (row security that hides rows from the owner), fails the check. The transaction that destroys data locks the tables and checks again, so a row inserted in between is not lost. | empty them, or `--no-checks` |
| drift | The live schema is not what the applied files make, so the plan would also revert what the migrations never made. | `--allow-drift` (also to finish a down that failed part way) |
| history | An applied file was edited or is missing, a row was edited by hand, a statement is left in flight, the directory does not match `pgmig.sum`, or the newest version changed while the down waited for the lock: the replay cannot be trusted. | fix it (`migrate status` says how); no flag |

`--dry-run` prints the plan, runs the checks and takes no lock; it exits 1 when something would
stop the down. A plan can have statements that cannot run in a transaction (`CREATE INDEX
CONCURRENTLY` with `--concurrent-indexes`, each run on its own, marked `-- pgmig:notx` in the
printed plan) and a commit point (an enum value added back, marked `-- pgmig:commit`); a plan with
more than one unit is not atomic: a failure leaves the earlier units committed and the history
unchanged, and running the down again with `--allow-drift` finishes it. The printed plan leaves out
the locks and repeated checks that run in its transactions. Limits: the checks look at the live
tables, so a table that the migrations dropped and created again has no rows to report (its statement
is `irreversible` all the same); a down with more than one unit locks each table only in the
transaction of its step; the position of a sequence is not restored; the model's gaps (triggers,
policies, grants, roles) are what `unmodelled` lists.

`--format json` prints `from`, `to`, `rolled_back[]`, `changes[]`, `plan`, `sql`, `irreversible[]`,
`unmodelled[]`, `checks[]`, `blockers[]` (`kind`: `history`, `drift`, `irreversible`, `unmodelled` or `data_loss`), `warnings[]`,
`applied` and `report`; a refused down (without `--dry-run`) is the error `down_blocked`. Library:
`pgmig::migrate_down`, `DownOptions`, `DownTarget`, `Migrator::down`, `api::migrate_down`.

### `drift check`

`pgmig drift check --url <db> --dir migrations/` compares a live database with the migration
directory at the version its revisions table records: every file recorded as applied (baselines
included) is replayed in the shadow database, in the order it ran (execution time, not version, so a file run last by
`--exec-order non-linear` is replayed last), and of a file that stopped part way
only the statements recorded as applied. Files not applied yet are listed as pending and are not
drift. The history is checked as `migrate status` checks it (an applied file edited or missing, a
failed or interrupted file, a statement left in flight, a row edited by hand, a file out of order,
a directory that does not match `pgmig.sum`); each problem is printed with how to recover, and counts
as drift; the plan then targets the directory as it is now, so a warning says to resolve the
problems first (the same for a missing revisions table, which means an empty expected database;
JSON `history.warnings`). `--to <state>` compares with any state instead: SQL files, a migration directory replayed
to its newest file, or another database (staging against production, say). With neither flag,
`[migrations] dir` is used, else `to`. `--include`, `--exclude`, `--schema` and `--skip` work as for
`schema diff`.

The SQL that turns the database back into the expected state goes to stdout (schema-qualified: it
is meant to be run), a summary to stderr. A change the planner cannot plan is listed (`cannot plan:`;
JSON `unsupported`) and the plan is then empty. `--format json` prints `target`, `drifted`,
`changes`, `skipped`, `plan`, `sql`, `unsupported` and `history` (`dir`, `revisions_table`,
`current`, `replayed`, `partial`, `pending` (not the partial ones), `warnings`, `issues` with `kind`, `version`, `message` and `hint`;
null with `--to`). It exits `3` on drift and `0` without; it only reads the database.

For cron or CI, `--webhook <url>` posts the report to a URL when the database drifted (never without
drift): one `POST` whose body is the document `--format json` prints. In `pgmig.toml` a secret in the URL
stays out of the file and the command line. Put it under the environment the job uses: every command reads
the top-level `[drift]`, and fails where `DRIFT_TOKEN` is not set:

```toml
[env.prod.drift]
webhook = "https://hooks.example.com/pgmig/${DRIFT_TOKEN}"
```

- The report holds the target (password redacted) and the SQL of the difference, so the receiver learns
  that much of the schema.
- `user:password@` in the URL (percent-encoded) is sent as basic authentication. Only the URL's scheme and
  host are ever printed.
- Plain `http` is refused except to this machine, and a URL that cannot be used is a usage error before the
  check starts. `HTTPS_PROXY`, `NO_PROXY` and `SSL_CERT_FILE` work as for remote migration directories.
- Any answer but 2xx is a failure (redirects are not followed), and so is none within a minute; there is no
  retry. The report is then still printed, with the error, and the exit code is `1` instead of `3`.
- With `--format json`, the printed document has one more field when a post was tried: `webhook` (`host`,
  `delivered`, `error`).

Library: `pgmig::DriftWebhook` (crate feature `remote`).

Exit codes: `0` success; `1` error (including `validate` finding errors); `2` usage (bad flags, or `apply` with no way to approve);
`3` with `--exit-code` (`diff`, or `apply --dry-run`) when the plan is not empty (skipped changes
do not count: a diff with only skipped changes exits `0`), and from `drift check` (always) when the
database drifted (`1` when its `--webhook` could not be reached).

### `lsp`: diagnostics in an editor

`pgmig lsp` is a language server on stdin and stdout, for an editor to start for SQL files. It shows the errors
of `schema validate` (of `to`) and the findings of `migrate lint` (of `[migrations] dir`, with the levels
of `[lint.rules]`) at their place, and what is wrong with `pgmig.toml`. In Neovim, for example:

```lua
vim.lsp.config("pgmig", { cmd = { "pgmig", "lsp" }, filetypes = { "sql", "toml" }, root_markers = { "pgmig.toml" } })
vim.lsp.enable("pgmig")
```

- `pgmig.toml` and relative paths are looked up in the workspace folder the editor opened (its first one).
  `pgmig lsp [SOURCE ...] --dir migrations/ --shadow <url>` works without a config file; `--config`, `--env`
  and `--var` work as for every command.
- The files are checked as they are on disk: at the start and after each save, not while you type. The
  schema check stops at the first error, and so does lint at a statement that fails.
- An editor starts the server in any directory you open, and a check runs the SQL it finds there. That SQL can
  read and write your files (`COPY`), and `to` can name a command (`exec:`) or a remote directory. So a schema,
  a migration directory or a shadow server that only `pgmig.toml` names is not used, and a message says so:
  without arguments the server checks `pgmig.toml` alone. `--trust-workspace` allows the rest; add it to `cmd`
  when you trust every directory you open with a `pgmig.toml` in it.
- Only a migration directory on disk is linted. A message says so when `[migrations] dir` or `--dir` is a remote
  one, with `--trust-workspace` too, or cannot be read.
- An error that is in no file, such as an import cycle, is shown as a message.

## Library for services

`pgmig` is synchronous, and a service that already has its Postgres connection and TLS setup runs
`apply`, `status` and `set` on them. Three pieces:

- **Migrations from memory.** `Migrator::embedded` takes `(file name, bytes)` pairs, such as
  `include_str!` of each `<version>_<name>.sql` (up/down pairs work: `.down.sql` entries are
  ignored), and the bytes of the embedded `pgmig.sum`. The sum is verified as for a directory: a
  missing, malformed or stale sum is refused, and so is a name or version that is not a migration's.
  `pgmig::embedded_sum(files)` computes the sum from the same pairs, to generate it or to test that
  the embedded one is current. No directory is read.
- **Lint from memory.** `api::migrate_lint_files` gives the report of `migrate lint` for
  `(file name, bytes)` pairs, such as a pull request's files read through an API. `base` holds the
  base branch's files in place of `--git-base`, and `api::lint_config` reads the levels from a
  `pgmig.toml` (`Config::parse`). No directory is read and git is not run; with the `shadow` feature
  the migrations run in pgmem, in the process. Their SQL can read and write its files (`COPY`) and
  take any time, so lint a stranger's pull request only in a sandbox.
- **The caller's connection.** `Conn::from_client` wraps a `postgres::Client` the service built
  itself, with whatever `MakeTlsConnect` it already uses for the rest of its database access (for
  example `tokio-postgres-rustls`'s): its CA, roots, verifier and `sslmode` are in effect, and pgmig
  parses no conninfo. A service whose TLS is a rustls `ClientConfig` can instead give it to
  `Conn::connect_with_tls`, with its `postgres::Config`. A connected `tokio_postgres::Client` cannot
  be handed over: pgmig runs everything on one blocking session, so build the sync client from the
  same `postgres::Config` and connector, on a blocking thread.
- **No TLS stack of pgmig's own.** TLS from a `sslmode`/`sslrootcert` conninfo and
  `Conn::connect_with_tls` are the `tls` feature (on by default: rustls on `ring`, bundled roots).
  `pgmig = { version = "...", default-features = false }` pulls no rustls, `ring`, tokio-rustls or
  webpki-roots, and `aws-lc-rs` is in no configuration (`scripts/check-library-deps.sh`, run in CI).
  Without `tls`, `Conn::connect` connects in plaintext (`sslmode=disable` or `prefer`) and refuses
  `require`, `verify-ca` and `verify-full`.

```rust
use pgmig::postgres::tls::{MakeTlsConnect, TlsConnect};
use pgmig::postgres::{self, Socket};
use pgmig::revisions::DEFAULT_SCHEMA;
use pgmig::{ApplyOptions, Conn, Migrator, SetOptions};

const MIGRATIONS: [(&str, &str); 2] = [
    ("20260101000000_create_users.sql", include_str!("migrations/20260101000000_create_users.sql")),
    ("20260102000000_create_posts.sql", include_str!("migrations/20260102000000_create_posts.sql")),
];
const SUM: &str = include_str!("migrations/pgmig.sum");

/// Blocking: from async code call it in `tokio::task::spawn_blocking`, with a clone of the
/// service's `postgres::Config` (the *direct* URL, not a pooler's) and of its TLS connector.
fn migrate<T>(direct: &postgres::Config, tls: T) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
where
    T: MakeTlsConnect<Socket> + 'static + Send,
    T::TlsConnect: Send,
    T::Stream: Send,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    let client = direct.connect(tls)?; // the service's connector: its TLS, its CA
    let mut migrator = Migrator::embedded(MIGRATIONS, Some(SUM.as_bytes()), Conn::from_client(client))?;
    let status = migrator.status(DEFAULT_SCHEMA)?; // only reads, takes no lock
    if !status.is_up_to_date() {
        migrator.apply(&ApplyOptions::default())?; // takes the advisory lock
    }
    // Operator commands, for a `status`/`force`/`down` surface (`migrator.down(&shadow, &opts, &DownOptions::default())?`):
    //   migrator.set("20260102000000", &SetOptions { force: true, ..SetOptions::default() })?;
    Ok(())
}
```

`Migrator::set` is `migrate set`: it makes the history exactly the files up to a version, running
nothing. With `force` it records a file that failed or stopped part way as complete (after the
service finished it by hand), and setting an earlier version drops the later rows, the history half
of a down by hand, so the next `apply` runs those files again. `Migrator::down` computes the whole
down instead: the SQL and the history, with the checks of `migrate down` (see above). A database that golang-migrate left at version N is read
from its `schema_migrations` table: `apply` records the files up to N as baseline without running
them, and runs the rest; `ApplyOptions::baseline` adopts a database that has no history at all.

Each call opens one session, and pgmig relies on that. `apply` and `set` take a session advisory
lock, `pg_try_advisory_lock` on a key derived from the revisions schema (`pgmig:<schema>`, or
`ApplyOptions::lock_name`), retried for `lock_timeout_ms` (10 s) and released when the call
returns, so two service instances starting together run the files once. A session lock only excludes
other runs when every run holds it on the same server session, so give pgmig a direct connection (or
a pooler session pinned to one backend), never a transaction-mode pooler: on Neon, that is the
direct URL, not the pooled one the service queries with. For plaintext use `NoTls` with
`ssl_mode(SslMode::Disable)`.

## Layout

| Path | What |
| --- | --- |
| `crates/pgmig-model` | Schema model and identifier quoting. |
| `crates/pgmig-conn` | Synchronous Postgres connection with SQLSTATE errors. |
| `crates/pgmig-shadow` | Shadow database: embedded pgmem or an empty Postgres. |
| `crates/pgmig-inspect` | Catalog → model. |
| `crates/pgmig-diff` | Model × model → changes. |
| `crates/pgmig-plan` | Changes → ordered SQL. |
| `crates/pgmig` | Library surface: one function per command. |
| `apps/pgmig` | The `pgmig` CLI. |
| `corpus/` | Diff corpus: `from.sql`, `to.sql`, expected `plan.sql` per case. |

## Development

See [AGENTS.md](AGENTS.md). Tests run on pgmem by default; set `PGMIG_TEST_DSN` to run them on real
Postgres.

## License

Licensed under the [Functional Source License, Version 1.1, ALv2 Future License](LICENSE-FSL.md)
(FSL-1.1-ALv2): the source is available, you may use it for anything except a competing service, and
each version becomes Apache-2.0 two years after its release. Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in this project by you is licensed the same way.
Versions already on crates.io (0.1.0, 0.2.0, 0.2.1) keep their Apache-2.0 license.
