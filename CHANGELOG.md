# Changelog

Notable changes to pgmig. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and versions follow [Semantic Versioning](https://semver.org/). Add entries under
`## [Unreleased]`; a release's section is written by hand before dispatching Release.

## [Unreleased]

### License

- pgmig is now licensed under FSL-1.1-ALv2 (`LICENSE-FSL.md`), not Apache-2.0: the source is available and each version becomes Apache-2.0 two years after its release. Versions already on crates.io (0.1.0, 0.2.0, 0.2.1) keep their Apache-2.0 license.

### Added

- `pgmig_conn::ring_provider` is the rustls provider pgmig's own TLS uses, for a caller that builds a
  `ClientConfig` for `Conn::connect_with_tls`.
- Changes to generated columns that Postgres makes in place (#247). A stored generated column that becomes a
  plain one plans `ALTER COLUMN ... DROP EXPRESSION`, which keeps its values. A new expression plans
  `ALTER COLUMN ... SET EXPRESSION AS (...)` on Postgres 17 or later (18 for a virtual column), and is refused
  otherwise with the version it needs and the server's. The version is that of the database compared from, or of
  the Postgres shadow when there is none; with the embedded shadow alone it is not known, and the change is
  refused. The new change kinds are `set_expression` and `drop_expression`, which `skip` takes in place of
  `unsupported_generated_change` for these. A partition's expression of its own is now compared too: a new
  partition is created with it, and a change to a parent's sets it again on the partitions below that keep
  theirs. Library: `PlanOptions::server_version`.
- `api::migrate_lint_files` lints migrations held in memory (#228): `(file name, bytes)` pairs, and the base
  branch's pairs in place of `--git-base`. The report is that of `migrate lint`, with no directory, no git and,
  with the crate feature `shadow`, no database server. Library: `api::lint_config` reads the rules' levels from a
  `pgmig.toml`, `pgmig::lint` is the lint engine, and `pgmig_lint::lint_against` takes the base's files.
- Reference data (SRC-12, #84): `-- pgmig:data <insert|upsert|sync> <schema>.<table> [(<column>, ...)] [key (<column>, ...)]`
  in a desired-state SQL file makes the rows the file inserts into the table part of the desired state.
  `schema diff`, `schema apply`, `schema plan` and `migrate diff` plan the rows to insert, with `upsert` also
  to update, and with `sync` also to delete; `drift check` against files reports them. The new change kinds
  are `insert_rows`, `update_row` and `delete_rows`. Tables without a directive are not read. `--verify` of
  `schema apply` no longer runs `INSERT`, `UPDATE` and `DELETE` statements of the plan, since its copy has no
  rows. Library: `declared_data`, `reference_data_changes`, `pgmig_diff::rows`.
- `pgmig lsp` (OUT-3, #90) is a language server on stdin and stdout: editors show the errors of `schema
  validate`, the findings of `migrate lint` and the problems of `pgmig.toml` as diagnostics, checked at
  the start and after each save. A schema, a migration directory or a shadow server that only the config
  file names needs `--trust-workspace`, because checking runs its SQL. Library: `is_remote`.
- `pgmig schema lint [SOURCE ...]` (DEC-7, #61) judges the desired state itself: SQL files, migration
  directories or the output of commands are loaded into the shadow database and the rules run over the
  schema they describe. `schema/missing-primary-key` reports a table without a primary key,
  `schema/unindexed-foreign-key` a foreign key whose columns no index starts with (both `warn`), and
  the `naming/*` rules every name that does not match its pattern. A finding points at the statement
  that created the object. `[lint.rules]`, `-- pgmig:nolint`, the output formats and the exit code are
  those of `migrate lint`; `--include`, `--exclude` and `--schema` choose what is reported. Library:
  `schema_steps`, `Model::objects`, `pgmig_inspect::object_names` and `pgmig_lint::SchemaLint`.
- `pgmig drift check --webhook <url>` (DRF-4, #88; config: `[drift] webhook`) posts the JSON report to a URL
  when the database drifted. A report that cannot be delivered is still printed, and the exit code is then
  `1`. Library: `DriftWebhook` (crate feature `remote`); the new error code is `webhook`.
- `pgmig migrate apply --rollout` (MIG-21, #87) applies the migrations to many databases in stages:
  `[[rollout.stages]]` in `pgmig.toml` lists each stage's `name` and `envs`. Every database of a stage is
  tried, and the rollout stops at the first stage where one failed. With `--dry-run` every stage is
  checked. Library: `migrate_rollout`, `api::migrate_rollout`, `Config::rollout` and the
  `migrate_rollout` method of the C ABI.
- Remote migration directories (MIG-20, #86): wherever a migration directory is read, it can be a git ref
  (`git+https://host/repo.git#<ref>:<dir>`), a tar archive (`https://host/app.tar.gz#<dir>`) or an OCI
  artifact (`oci://registry/repository:<tag>#<dir>`). It is fetched once per command, checked against
  its `pgmig.sum` (and an artifact against its digests), and never written to disk; commands that write
  to the directory refuse it. Library: the crate feature `remote` (off by default), `open_migrations`,
  `Error::Remote`, `pgmig_migrate::Dir::in_memory` and `pgmig_lint::lint_migrations`; the new error code
  is `remote`. A source that starts with `git+...://`, `http://`, `https://` or `oci://` was a path before.
- `pgmig schema stats [SOURCE ...]` (INS-7, #85) prints the number of objects of each kind and, for a
  database, the size of each table and index, in OpenMetrics format. Library: `schema_stats`,
  `api::schema_stats` and the `schema_stats` method of the C ABI.
- `pgmig schema diagram [SOURCE ...] [--syntax mermaid|graphviz]` (INS-8, #85) prints an entity-relationship
  diagram: tables, columns with their keys, and foreign keys with their cardinality. Library:
  `schema_diagram`, `api::schema_diagram` and the `schema_diagram` method of the C ABI.
- Policy rules (DEC-5, #77): `[policy.rules.<name>]` in `pgmig.toml` denies a run by its number of
  statements (`max_statements`) or their kinds (`deny`, `allow`: `drop_*`, `build_index`, ...), always
  or in a time window (`between`, `days`, in UTC). `schema apply`, `schema apply --plan`, `schema
  clean`, `migrate apply` and `migrate down` check the rules before anything runs, dry runs included,
  and refuse with the rule's `message`. Library: `StatementPolicy`, `StatementRule`, `check_policy`,
  `check_plan_policy`, a `policy` field on `ApplyOptions`, `DownOptions`, `api::ApplyRequest` and
  `api::ApplySavedRequest`, and `api::check_policy` (also a method of the C ABI); the new error code
  is `policy_denied`.
- `pgmig schema fmt [SOURCE ...]` (INS-6, #78) rewrites schema files, and the files they import, in one
  format: a line for each column of a table, other statements on one line or with a line for each clause,
  keywords in upper case. Only whitespace and the case of unquoted keywords change, so the schema stays
  the same, and formatting again changes nothing. `--check` writes nothing and exits with status 3 when
  a file is not formatted. Migrations are refused. Library: `schema_fmt`, `api::schema_fmt`,
  `pgmig_sql::format_sql` and the `schema_fmt` method of the C ABI.
- `pgmig migrate checkpoint [VERSION]` (MIG-16, #71) writes the full schema the migrations make up to a
  version as `<version>_<description>.checkpoint.sql`, and `migrate apply` starts a new database from the
  newest one, recording the migrations it covers as applied (kind `checkpoint`) in the same
  transaction and running only the files after it. The checkpoint is compared with a replay in the
  shadow database before it is written, and refused when a database made from it would differ (rows,
  a moved sequence, objects pgmig does not model); `migrate validate --shadow` compares it again. A
  checkpoint whose migrations changed is stale: not used, and an error in `migrate validate`.
  `migrate apply --no-checkpoint` runs every file. The apply report has `checkpoint` and
  `checkpoint_skipped`, `migrate ls` has `checkpoints`. Library: `migrate_checkpoint`,
  `ApplyOptions::checkpoints`, `api::migrate_checkpoint` and the C ABI method; the new error codes are
  `checkpoint_mismatch`, `checkpoint_stale` and `checkpoint_covers`. A file named `*.checkpoint.sql`
  was an ordinary migration before.
- `pgmig migrate down [N] [--to <version>]` (MIG-15, #70) undoes the newest migrations with SQL
  computed from the database: the directory is replayed in the shadow database to what the history
  says is applied and to the target version, and the plan goes from the live database to the
  latter, so it works after a partial failure. The history rows are deleted in the plan's last
  transaction. It fails closed: it runs without a flag only when every statement of the undone files and every
  step of its plan can run no user code at all (no function, operator, cast, domain, index expression,
  default, check or generated column of a user), adopts nothing that existed before the up, and what it
  undoes is shown by the net difference, stopped by a data check under a lock, or holds no data (DESIGN.md
  gives the reason for each statement on the short list). The rest stops it, each kind under its own
  flag: what the undone migrations destroyed or may have, or may run code of a user (any dropped table,
  column or sequence, `USING`, any rename of a table, column or schema, an identity `RESTART` or `DROP
  IDENTITY`, a data statement, `DO`, `SELECT`, `CREATE TABLE AS`, any statement on a materialized view,
  an index over an expression, a default, check or generated column that is not a literal, a type
  change, `REINDEX`, `ANALYZE`, `IF NOT EXISTS`, `OR REPLACE`) is marked `IRREVERSIBLE` and needs
  `--allow-irreversible`; what pgmig does not model (triggers, policies, row security,
  grants, roles, statistics, range types, objects the undone files made again or the plan makes without
  their owner, privileges, column privileges, row security, policies or triggers, objects left out by
  `--schema` or `--include`) needs
  `--allow-unmodelled`; rows the plan would destroy are checked first with row security off, and again
  under a table lock in the transaction that destroys them (`--no-checks`); a database that is not as
  the history says needs `--allow-drift`; a history the replay cannot be trusted with, or one that moved while the
  down waited for the lock, is always refused. `--dry-run`
  prints the plan and runs the checks. Library: `migrate_down`, `DownOptions`, `DownTarget`,
  `Migrator::down`, `api::migrate_down` and the `migrate_down` method of the C ABI; the new error
  code is `down_blocked`.
- Library: `pgmig::locks`, a table of the locks each kind of planned step takes and whether it rewrites or
  scans a table, per Postgres major version, checked against Postgres 15 to 18 (#52). `plan_with_kinds`
  plans like `plan_with` and also gives the kind of each statement; `locks::keeps_values` says whether a
  column type change needs no rewrite.
- The remaining lint rules (#76). `compat/restrictive` (off by default) reports a write of the previous
  app version that is now refused: a new `NOT NULL` or a new check. `ops/int-key-overflow` reports a new
  `integer` primary key or foreign key, `ops/column-alignment` a new table whose column order wastes
  space, with a better one, and `security/dynamic-sql` a PL/pgSQL body that executes a string
  concatenated from unquoted parts; these three warn by default, so `migrate lint` can report more than
  before. `"statement/<name>"` tables under `[lint.rules]` define rules over statements with `deny`,
  `allow`, `unless_before`, `unless_after` and `message`. Library: `StatementContext::statements`,
  `StatementRule`, `LintConfig::define`, `pgmig_sql::one_line` and `pgmig_inspect::ColumnLayout`.
- External schema commands and merged sources (SRC-6, SRC-7, #74). `exec:<program> [argument ...]`
  is a source wherever one is accepted: its standard output is the SQL, for an ORM's schema dump. It
  runs without a shell; failing or printing no SQL statement is an error (code `command`). `--to`,
  `--from` and the `SOURCE` argument can be repeated, and `to` and `from` in `pgmig.toml` can be
  arrays, to merge SQL files, migration directories and commands, in order, into one state. Library:
  `Source::Command`, `Source::Merged`, `Source::parse_all`, `Error::Command`.
- `-- pgmig:sensitive` above or inside a statement of a migration or desired-state file (SRC-11, #64)
  keeps its text out of errors, JSON reports, `migrate show`, `migrate down`, the driver's log and the
  revisions table: `<sensitive statement>` stands for it, and when it fails the SQLSTATE and position
  are reported without the server's message. A mark that applies to no statement, has arguments or
  is not in lower case is an error.
- Library: `Migrator::set(version, &SetOptions)` runs `migrate set` (`--force`, `--dry-run`, and a
  step back to an earlier version) on the caller's connection, under the same advisory lock as
  `apply`, so a service that embeds its migrations can apply, read status and fix its history over
  the connection and TLS it already has (#215).
- Library: `embedded_sum(files)` computes the `pgmig.sum` of in-memory migrations, so a service
  generates its embedded sum, or checks in a test that it is current, without a directory.
- Lint rules for destructive, incompatible, constraint and data changes (#57), on by default in
  `migrate lint`: `destructive/drop-schema` and `destructive/drop-column` (errors, like
  `destructive/drop-table`), and as warnings `compat/rename-table`, `compat/rename-column`,
  `compat/narrowed-type`, `constraint/drop-foreign-key`, `constraint/drop-check`,
  `constraint/drop-primary-key`, `data/unique-on-existing`, `data/make-unique`,
  `data/not-null-no-default` and `data/set-not-null`. Objects are followed by their catalog
  identity, so a rename is not a drop; the `compat/*` and `data/*` rules leave alone what the
  migration file made itself.
- `pgmig schema test` and `pgmig migrate test` (TST-1, TST-2, TST-3, #75) run tests written in SQL,
  `.test.sql` files: `-- pgmig:test <name>` starts one, `-- pgmig:expect` says that a statement returns
  true, certain rows or none, or fails with a SQLSTATE, and `-- pgmig:case` lines make a test
  table-driven. A schema test runs in a fresh copy of the desired state. A migration test starts empty
  and applies migrations with `-- pgmig:migrate <version>`, with data in between. Tests run in parallel
  (`--parallel <n>`), each in its own database, and `--run <regex>` selects them. `examples/shop` is an
  example. Library: `schema_test`, `migrate_test`, `SqlTestOptions`, `SqlTestReport`, also in `api` and
  the C ABI.

### Changed

- With `--concurrent-indexes`, a primary key or unique constraint that replaces another key of its table no longer
  builds its index under an `ACCESS EXCLUSIVE` lock (#248): the index is built `CONCURRENTLY` under a temporary name
  (`<constraint>_pgmig_new`) while the old key is there, then one transaction drops the old key and the foreign keys to
  it, and adds the new key `USING INDEX` and the foreign keys. `schema diff --help` says which changes of a key keep
  the plain statements.
- `schema inspect` and `schema diff` are faster on schemas with many `serial` columns (#223): their sequences are
  read with one query, not one each, and `schema diff` loads two sources that are not databases at the same
  time in embedded shadows, which takes more memory. 1,000 tables diff in 8.1 s, before 126 s
  ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- Inspecting a database runs up to 13 fewer catalog queries: the details of views, routines, domains, composite types
  and expression indexes are read only where there are any (#220).
- A directory of SQL files used as a desired state leaves out files named `*.test.sql`: they are tests.
- Library: `from` and `to` of `pgmig_config::Settings` are lists of sources (`Option<Vec<String>>`).
- `pgmig` and `pgmig-conn` take their own TLS (rustls on `ring`, bundled roots, `sslmode` and
  `sslrootcert` in a conninfo, `Conn::connect_with_tls`) from a new `tls` feature, on by default.
  With `default-features = false` neither pulls rustls, `ring`, tokio-rustls or webpki-roots:
  `Conn::connect` then connects in plaintext (`sslmode=disable` and `prefer`) and refuses
  `require`, `verify-ca` and `verify-full`, and a service brings its TLS through its own
  `postgres::Client` and `Conn::from_client`. CI checks that `aws-lc-rs` is in no configuration's
  dependency tree (`scripts/check-library-deps.sh`).
- pgmem 0.2.2, which lifts seven of the gaps listed in `corpus/pgmem_known_failures.txt`.

### Fixed

- A declared row (`-- pgmig:data`) in a partition that the plan drops or detaches was lost until the next plan when the
  row itself did not change, as when `t_2` replaces `t_1` and takes its bounds. It is now inserted again once the partition
  has left (#337). A new row that fits such a partition was lost the same way, and now goes in after it has left,
  unless rows that reference the partition may have to move to the new row first, also through a foreign key to a
  partition that is itself partitioned (#349). The order of declared rows now counts foreign keys to a partition of a
  declared table too: its new rows go in before the rows that move to them, and its deletes come after. An update that
  leaves such a key alone does not change the order (#355). Another declared table's delete that cascades to the table
  with the key, or that changes the key through `ON DELETE SET NULL` or `SET DEFAULT` (#358), does when the plan also
  updates rows of that table, or neither inserts nor updates rows of the referenced one (#357). That other delete then
  goes before the referenced table's, whichever table is declared first (#361). JSON:
  `insert_rows` has `left_with`, the partitions that leave the table before the insert. Library: `diff_rows` takes the
  partitions that leave (`leaving_partitions`), and `Rows` has `partitions`.
- A plan in which a partition takes the bounds another leaves failed with `partition ... would overlap partition ...`
  or `conflicts with existing default partition` (`42P17`). Partitions that are detached, dropped or get new bounds
  now leave before others are created or attached under the same parent (#252). When a view or function moves from a
  dropped partition to one that comes in, the dropped one is detached first.
- A plan that detaches a partition before it drops it failed with `the changes depend on each other in a cycle` when a
  function that the partition's own index calls is dropped and created again, and a default of a table above it calls
  the function too (#336). The partition now leaves before that default is set again.
- With `concurrent_indexes`, a new index on a partitioned table is the plain `CREATE INDEX` also when the plan attaches
  or drops a partition further down, not only one of the table's own (#252).
- While partitions of a table are replaced or get new bounds, rows declared on a table further up, SQL functions whose
  string body names a new partition, and new materialized views wait until the partitions are in place (#252).
  Rows that a new foreign key on a re-bound partition or its parent waits for go before the partition is detached
  instead. JSON: `detach_partition` has `ancestors`.
- A dropped or re-bound partition that a foreign key still references is detached after the declared rows that are
  updated or deleted, which can stop referencing it (#252). JSON: `detach_partition` has `referenced`.
- A declared row that an update moves out of a dropped partition is moved before the partition is dropped, and declared
  rows leave a re-bound partition further down before it is attached again (#252).
  When the dropped partition cannot wait for the update, the plan is refused with `the changes depend on each other in a
  cycle` (#336, #346), but not when the updated rows are in other partitions (#345). JSON: `update_row` has `held_by`, the
  partitions that hold the row before the plan.
- The names Postgres 18 gives `NOT NULL` constraints are part of the schema (#244). A name left behind by a renamed
  table or column or a detached partition, and a written one (`CONSTRAINT x NOT NULL`), are planned as `RENAME
  CONSTRAINT`, with the new change kind `rename_not_null`; new tables and columns get the written name. They are
  compared only when both servers name them. **`migrate diff` leaves the renames out unless you pass
  `--rename-not-null`** (library: `Options::rename_not_null`): a database that is older than Postgres 18, was
  upgraded to it or was restored from an older server's dump does not have the names a replay gives, and the
  statement fails there. `schema diff` with a migration directory and no database as `--from` does not compare the
  names either, so a directory still matches its desired state after a rename. For the same reason `drift check`
  and `migrate down` do not take a difference between the names in the database and those of its migrations for
  drift. A new column is not given a name that another constraint of the table, a partition or an `INHERITS` child
  keeps, or is given by the same plan: it gets the next free one. A name that has to wait for the next diff does not
  fail `--verify` or `schema apply --plan`; a saved plan lists its column in `unnamed_not_null`. A saved plan or
  fingerprint of a schema with such names changes. Library:
  `Column::not_null_name`, `Inherited::not_null`, `Table::kept_not_null`, `Table::children`, `Model::names_not_null` and
  `with_reachable_names` are new, and
  `PlanOptions::not_null_names` is gone.
- A column type change between types Postgres has no cast for no longer plans a statement that fails when applied
  (#250). Values of an enum convert to another enum through `text` (`USING c::text::public.e2`), as when the type
  moves to another schema, and so do those of a composite type to one with the same attributes. Any other such
  change (`bigint` to `timestamptz`) is refused when planning, with the column and both types. Library:
  `cast_between` replaces `assignment_castable`, `add_casts` takes a `Cast` for a `CastFrom`, and
  `AlterColumnType` has a new `no_cast_from` field. `migrate down` checks such a conversion by the values the enum
  has, so moving a type to another schema can be undone. A cast made with `CREATE CAST` that only the target has is
  used (`USING c::public.b`), though the desired state lacks it: `Model` has a new `casts` field, which is not compared.
  A pgmem shadow lacks most casts of `citext` and `hstore`, so there a change to or from one is planned `USING` a cast.
  A change to or from a type pgmig does not manage is not refused either: the target can define it differently from the
  desired state, so it is planned `USING` a cast and fails when applied if there is none.
- Two more type changes are refused when planning, not when applied (#323). A column that leaves the row type of a table
  or view the plan drops, for a type nothing converts it to, was planned `USING` a cast Postgres does not have (a
  dropped partition's row type still converts to that of a table above it). An
  enum, domain, composite type, table or view replaced by another of these under the same name, while a column, an
  attribute or a domain keeps using it, was planned as a drop that Postgres refuses: the new change kind is
  `unsupported_type_change`. A domain that itself gets another base type no longer counts as such a use, so a domain
  under it can be dropped and created again.
- A column that changes from a type the plan drops to a shorter `varchar` no longer has its values cut (`USING
  c::character varying(3)`): the change has no `USING`, so a value that is too long fails when applied (#250). The same
  goes for a type pgmig does not manage (left out by a filter, or an extension's) whose schema the desired state lacks.
  When the desired state has the schema but not the type, a change to a character or bit string type with a length
  (or an array or domain of one) has no `USING` either (#321).
- `--not-valid-constraints` and `--set-not-null-via-check` no longer scan under the lock that added the
  constraint (#245). `ADD ... NOT VALID` is committed before `VALIDATE CONSTRAINT`, which runs outside a
  transaction as a unit of its own, listed in the plan's `non_transactional`; `migrate diff` writes it as a
  file of its own and refuses `--edit` for such a plan. A failed `VALIDATE` leaves the constraint `NOT VALID`,
  and the next plan (or the next `migrate apply`) starts from there. A change planned while something writes
  rely on (a constraint, unique index, default, identity, column type, function or view, for example) is being
  replaced keeps its plain statement, so the replacement stays in one transaction. The README names what is held
  this way. Other combinations, above all what a function's body reads or calls, can refuse some writes during
  the scan and after a failed `VALIDATE`.
- An identity that becomes the `nextval` of a sequence that is there already, or that shares one new sequence with
  another identity, loses its position, and the next insert can hit a duplicate key (#257). `schema diff`, `schema
  plan`, `schema apply`, `migrate diff` and `migrate down` now warn and name the column and the sequence. JSON:
  `sequence_warnings`. Library: `SequenceWarning`, `sequence_warnings`.
- A plan that turns an identity into a `serial` column locks the table before the identity's sequence, as an insert
  does (#257): the two could deadlock. The lock is that of a `SET NOT NULL` on the identity column, which changes nothing.
- With the pgmem shadow, a view made under another `search_path` had the column types of the wrong table when two
  schemas have one of that name, so a changed type below the view could be missed (#257).
- A view whose only change is a row type that pgmem leaves out of its text (`ROW(id)::s1.t`) was taken as the same (#257).
- `--verify` compares a view over a table the options do not manage together with that table (#257). `verify_plan`
  and `verify_migration_sql` take the whole desired model now; one with only the managed objects works as before.
- A plan that changes a column's type, recreates an enum, or drops and creates a domain, view or function again failed
  when a view, materialized view or function that stayed used it (`cannot alter type of a column used by a view or
  rule`, `2BP01`), or did not plan at all (`the changes depend on each other in a cycle`). What is in the way is now
  dropped before the change and created again after it, in order, with its comment, options and indexes (#45).
  A view or function that changes so that it no longer uses what is in the way is replaced in place first.
  One that moves off a table, domain or composite type that is dropped for good, to something made only after that
  drop (a recreated enum's column, say), is dropped and created again.
  The same holds for a sequence that a table, view or other sequence replaces under its name. What uses a `serial`
  column's sequence when the column becomes an identity, or back, is replaced in place (a materialized view is
  created again).
  What pgmig does not manage is lost with it, as with any view or function that is dropped and created again: its
  grants and owner, and a view's `INSTEAD OF` triggers and column comments. Not yet: triggers (#43) and
  policies (#62), which pgmig does not manage yet.
- A plan that drops a function, also to create it again with another return type, failed with `2BP01` when a check, column
  default, index, exclusion constraint, generated column, domain check or domain default called it (#246). Those now go
  before the function and come back after it. A generated column is dropped and added again, with the views, indexes, constraints and foreign
  keys that need it: its values are computed again, it becomes the table's last column, and grants on it are lost. One
  whose expression changes too is dropped and added again when the new expression also calls a recreated function.
  `--skip` of any of these changes also skips the function's. A new table or domain whose check calls a new
  function is now created after the function. The model has the functions that checks, indexes and domain
  defaults call (`functions`, `default_functions`).
- On Postgres 18, a partition's own `NOT NULL` on a generated column that is dropped and added again, because the
  function it calls is recreated, gets its declared name in the same plan (#335). It was left with the server's name,
  which `--verify` refused every time, or the plan renamed a constraint that was gone.
- With `--skip`, a declared row replaced under another key is no longer deleted while its replacement is left out: when
  a table's `insert_rows` is skipped for another change, its `delete_rows` is skipped with it. With `insert_rows` itself
  skipped, rows that are not declared are still deleted.
- With `--skip`, a table's `delete_rows` that is skipped for another change now holds back what needs those rows gone (#333):
  the `delete_rows` of the tables its foreign keys reference, which failed, or with `ON DELETE CASCADE` deleted the row
  that was to stay, and the primary keys, unique and exclusion constraints and unique indexes added to the table, which
  failed with `23505`. A foreign key that stays because its drop is skipped counts too, also on a table in between. In the
  JSON changes, `delete_rows` has `references`, `partitions` and `through_dropped`.
- With `--skip`, an `update_row` that is skipped for another change and was to move a declared row to another parent now
  holds back the `delete_rows` of the tables its foreign key references (#342). The old parent's delete failed, or with
  `ON DELETE CASCADE` deleted the declared row. In the JSON changes, such an `update_row` has `references`, `partitions`
  and `through_dropped` too.
- With `create_index` or `drop_index` skipped, a table whose replica identity index changed had its replica identity reset
  and not set again. It is now left alone.
- With `create_index`, `add_constraint` or `add_domain_constraint` skipped, by its own kind or with a function it calls, an
  index, constraint or domain check that is dropped and added again under another name was dropped only. It now stays
  under its old name, also when its definition changes and the new one uses a function that is dropped and created again
  or a generated column that calls it, or when it calls a function replaced by one with another name or other argument
  types that is not created.
- With the drop of a check, exclusion constraint, foreign key, domain check or index skipped, by its own kind or with a
  function, a plan failed when it also gave a column of it another type, removed an enum value or type it uses, attached
  a partition to the check's table, or made a table of the foreign key logged or unlogged. Those changes are now skipped
  too, with what needs the new type: the column's default, storage, compression and identity, declared rows with a
  value for it, and the attach of its table. In the JSON changes, `alter_column_type` has `partitions` and
  `attach_partition` has `ancestors`.
- With the drop of a primary key skipped, by its own kind or with a function its columns need, a plan that adds another
  one to the table failed with `42P16`. The new key is now skipped too.
- A foreign key added or dropped together with the key it uses did not plan when the two share a column, as in a table
  that references itself (`the changes depend on each other in a cycle`). The key is now added first, and the foreign
  key dropped first (#251).
- With `if_exists` and `concurrent_indexes`, a new index on a partitioned table was planned with `ALTER INDEX IF EXISTS
  ... ATTACH PARTITION`, which Postgres refuses as a syntax error. The statement is now written without `IF EXISTS` (#253).
- `destructive/drop-table` no longer reports a table that is renamed or moved to another schema; `compat/rename-table` does.
- Dropping a partition of a table that a foreign key references failed with `2BP01` (#254). The
  partition is now detached first when the key stays, and dropped after the key when the key, or its
  table, goes too.
- With the default pgmem shadow and a Postgres target, every `schema apply` dropped and created every
  view over a table again, and with it the view's grants (#241): pgmem gives such a view's columns the
  type `text` during inspection. pgmig now reads their types itself. A view that the two servers print
  differently (Postgres 15's `SELECT t.id FROM t` (#203), a join (tinkworks/pgmem#413), a call of a function in a
  user schema (#204, tinkworks/pgmem#282)) or whose `numeric(p,s)` or `varchar(n)` pgmem loses (tinkworks/pgmem#464) is made
  from Postgres' text in a second pgmem shadow and compared there. One that cannot be made there, or that pgmem
  prints like another view (one that calls two functions of one name in two schemas, or a function named like a
  built-in one, or has a `WITH` query named like a system relation, such as `columns` or `tables`), stays a change,
  with a warning (`uncompared_views` in the JSON output). Two databases are compared by
  their text, as before. `schema diff`, `schema plan`, `schema apply`, `migrate diff`,
  `migrate down`, `drift check` and `--verify` all do this. Still replaced by every apply: a view pgmem prints in
  other words, such as one that calls `substring(s, 1, 2)` (tinkworks/pgmem#413). Still not seen: a change to
  something pgmem leaves out of the desired view's own text (tinkworks/pgmem#482). Those we know of are `ROLLUP`, `CUBE`,
  `GROUPING SETS`, `WITH TIES`, `FOR UPDATE`, `TABLESAMPLE`, `ORDER BY ... USING`, an `ORDER BY` after a query in
  parentheses, `ORDER BY` and `LIMIT` of a `VALUES` list, the precision of `timestamp(0)`, `time(0)` and `interval(0)`,
  the `(p,s)` of a cast of an `ARRAY[...]`, the `::text` of a `ROW(...)`, which table the column of a `RIGHT
  JOIN ... USING` comes from, and the schema of a function where the current view calls the built-in one of that name.
  There may be more; a Postgres shadow sees them all.
- Changing a `serial` column to an identity, or an identity to `serial`, restarted the numbers at 1, so
  the next insert repeated a key. The new sequence now goes on from the old one's position, read when
  the plan runs (#242). If the plan also changes the sequence's start, a position that the new start is already
  past is not copied.
- An index is created after the type changes of the columns it uses, also when a change waits for a view on the
  column to be dropped (#322). The plan had the index first, which failed when its expression or predicate needs the
  new type. A partition's own index waits for the type changes of the partitioned tables above it too. Library:
  `Change::CreateIndex` has a new `ancestors` field.
- With the change of a function skipped (`--skip drop_function`), a generated column that calls it stays, and so does
  the name of its `NOT NULL` constraint on Postgres 18. A constraint that was to take the name is now skipped too; it
  was planned and failed with `constraint ... already exists` (`42710`) (#334). JSON: `drop_column` has
  `not_null_names`.

## [0.2.1] - 2026-12-16

### Added

- Up/down pair migration directories: `<version>_<description>.up.sql` files are read as
  migrations (version and description without the `.up` suffix, original file name kept in
  `pgmig.sum` and reports), while `.down.sql` files are left on disk and ignored by
  `Dir::open`, `Migrator::embedded`, `migrate hash/apply/diff/validate/lint/ls/show/edit/rm`,
  and the shadow replay. Plain `<version>_<description>.sql` files keep working and mixed
  directories are allowed when no version duplicates. Other `.sql` files remain name errors.

- `migrate import --from golang-migrate --dir <dir>` converts the up/down pair layout in place:
  each `<version>_<name>.up.sql` becomes `<version>_<name>.sql` with the version digits unchanged,
  `.down.sql` files stay untouched, and `pgmig.sum` is written. `migrate import --from prefixed`
  converts single-file migrations with an all-digit version prefix and a `_` or `-` separator
  (`1_init.sql`, `0001-add.sql`, `20240101_x.sql`) to `<version>_<name>.sql`; `_` files keep their
  names and `-` files are renamed. Invalid names, duplicate versions and occupied target files are
  refused before any change. `--dry-run` and `--format json` are supported; library API
  `migrate_import`, `ImportLayout` (`GolangMigrate`/`Prefixed`) and `api::migrate_import`. The
  fixture from the sibling service's migration directory is covered by integration tests.

- `schema_migrations(version bigint, dirty boolean)` compatibility: inspection excludes that table
  from the managed schema (and an otherwise empty schema holding only it), so `schema diff`,
  fingerprints, `schema clean`, `--verify` and `migrate apply` adoption never see or drop it. When
  the table exists in a target, `migrate apply` refuses a dirty row naming its version, refuses a
  clean version with no matching directory file or a conflicting/ahead `pgmig_revisions` history,
  baselines every file up to that numeric version as `Kind::Baseline` (trusted even without other
  objects), and applies later files. After each successfully applied file it updates the single
  row to that file's numeric version with `dirty = false` (in the file transaction where there is
  one), leaving the previous version on failure. `--dry-run` never writes.

- `--lock-mode golang-migrate` on `migrate apply` and `migrate set`, `[migrations] lock_mode` in
  `pgmig.toml`, and `ApplyOptions::lock_mode` / `SetOptions::lock_mode` (`pgmig::LockMode`): use
  the `schema_migrations` layout's advisory lock key
  `crc32_ieee("<current_schema>\0schema_migrations\0<current_database>") * 1486364155` in
  wrapping `u32` as `i64` instead of pgmig's SHA-256 lock name. Conflicts with `--lock-name` and
  `--no-lock`. The CRC-32 implementation is tableless (no new dependency) and tested against known
  values.

- Service TLS connections: `Conn::connect_with_tls` connects with a caller-built `postgres::Config`
  and an optional caller-built `rustls::ClientConfig`, so a service reuses its own CA, roots,
  verifier, ALPN and `ssl_mode` without pgmig parsing a conninfo or adding roots. The config's
  `ssl_mode` is honored (`disable` is plaintext, `prefer` tries TLS and falls back to plaintext
  after a failed handshake, `require` needs TLS; with no TLS config, `prefer` is plaintext and
  `require` fails). The caller's rustls config is used verbatim, and `rustls` is re-exported
  (`pgmig_conn::rustls`, `pgmig::rustls`) next to `postgres` so callers name the same version. The
  README documents the async `tokio::task::spawn_blocking` pattern for a service wrapping
  `Migrator` methods (`status`, `up_all`, `up_one`, `force`).

- Functions and procedures are inspected, diffed and planned. Inspection reads `pg_proc` for
  functions (`prokind = 'f'`) and procedures (`'p'`) in user schemas, excluding extension-owned
  routines and ignoring aggregates (`'a'`) and window functions (`'w'`); signatures are compared by
  schema, name and input argument types, so overloads are distinct. The model records arguments
  (mode, name, type), result (`pg_get_function_result`), language, volatility, strictness, security
  definer, leakproof, parallel safety, cost, rows, `SET` options (`proconfig`), body (`prosrc`, or
  the SQL-standard `BEGIN ATOMIC ... END` body from `pg_get_function_sqlbody` with `sql_body =
  true`), comments and the types their signature depends on; argument defaults are not modeled yet
  (tinkworks/pgmem#384). pgmem flattens `BEGIN ATOMIC` into `prosrc` and lacks
  `pg_get_function_sqlbody` (tinkworks/pgmem#387), so there such bodies are modeled as string
  bodies and round-trip through `AS $function$...$function$`. A body or attribute change plans
  `CREATE OR REPLACE FUNCTION` / `CREATE OR REPLACE PROCEDURE` when the return type and argument
  list are unchanged; a changed return type, argument name or mode, or a function becoming a
  procedure is dropped and created again, and a changed input argument type is a new signature with
  the old one dropped. Comments plan `COMMENT ON FUNCTION` / `COMMENT ON PROCEDURE`. Routines are
  created after their schema and user-defined types and dropped before them, a table or column
  default calls functions after they exist (from `pg_attrdef`'s `pg_depend`), views and
  materialized views wait for the functions they call (from their `_RETURN` rule's `pg_depend`) and
  drop before them, and `schema clean` and `--verify` include routines and the types they need.
  Plans qualify unqualified function calls in view definitions for pgmem (tinkworks/pgmem#282), so
  a view using a function round-trips on both backends; cross-backend drift between pgmem and
  PostgreSQL view definitions remains #204. `--include`/`--exclude` gained `function:`
  and `procedure:` kind prefixes. The corpus covers overloads, body and attribute changes, `SET`
  options, rows, return-type and argument changes, procedures, comments, type and view/function
  dependencies; pgmem omits the `IN` keyword on procedures in `pg_get_function_arguments`
  (tinkworks/pgmem#385), so inspection reads `pg_proc`'s argument arrays directly.

## [0.2.0] - 2026-12-15

### Changed

- Releases are dispatched from `main` (`gh workflow run release.yml`) and decided by the pinned `release-plan`:
  it picks the newest green `main` commit, takes the `release-in-progress` lock, builds the seven CLI archives,
  packages every workspace crate, publishes the crates with `scripts/publish.sh`, tags the commit with an
  App-made annotated tag, creates the GitHub release and opens the `release-bump` pull request. `scripts/release.sh`
  and the push/tag triggers are gone; see `RELEASING.md`.

### Fixed

- TLS connections now advertise the `postgresql` ALPN protocol, matching the sibling tinkworks services' clients.

### Added

- Views and materialized views are inspected, diffed and planned. A view's body is compared via
  `pg_get_viewdef` with options `security_barrier`, `security_invoker` and `check_option`; a body
  change plans `CREATE OR REPLACE VIEW` when existing columns keep their names and types and new
  columns only append, and drops and creates the view otherwise. Option changes plan
  `ALTER VIEW ... SET/RESET`. Materialized views carry their `WITH [NO] DATA` populated state,
  storage options and indexes: a body or storage-option change drops its indexes and the view and
  recreates both; `PlanOptions::matview_no_data` creates materialized views `WITH NO DATA`.
  Materialized view comments plan `COMMENT ON MATERIALIZED VIEW` (tinkworks/pgmem#374).
  `--include`/`--exclude` gained `view:` and `materialized_view:` kind prefixes.

- `--concurrent-indexes` builds a new index on an existing partitioned table without blocking
  writes: `CREATE [UNIQUE] INDEX ... ON ONLY` on the parent and any partitioned partition,
  `CREATE [UNIQUE] INDEX CONCURRENTLY` on each existing leaf partition (plain for a partition the
  plan creates), and `ALTER INDEX ... ATTACH PARTITION` bottom-up, so the parent index becomes
  valid after the last attach. `Change::CreateIndex` carries the partitions' index copies in
  `partitions` (left out when empty).

- Lint naming rules and migration history checks: `naming/schema`, `naming/table`,
  `naming/column`, `naming/index`, `naming/foreign-key` and `naming/check` flag the names of
  objects each statement creates that do not match the rule's configured `pattern` option in
  `[lint.rules]` (a case-sensitive glob: `*`, `?`, `[...]` character classes, `\` escapes; a rule
  with no pattern does nothing). `history/non-linear` (error by default) and
  `migrate lint --git-base <ref>` compare the migration directory with a git commit: only new
  migration files are linted, new files whose version sorts before an already-merged migration
  are flagged, edits to already-merged files are flagged, and old files' findings are skipped.
  A missing repository or unknown ref is a usage error.

- `Shadow::fork` copies a loaded shadow database instead of replaying its DDL: pgmem shares the
  committed state copy-on-write, and a real Postgres shadow runs `CREATE DATABASE ... TEMPLATE` on
  the same server and drops the copy when it is dropped. The original and any fork are independent
  and can be dropped in any order. `migrate diff --verify` now verifies against a fork of the
  replayed migration directory rather than replaying it a second time.

- Table and column attributes: tables compare `UNLOGGED` (`SET LOGGED` / `SET UNLOGGED`),
  storage parameters (`WITH (...)`: `SET` / `RESET`), and replica identity (`DEFAULT`,
  `NOTHING`, `FULL`, `USING INDEX`, ordered around the index's creation/drop and reset before
  a replaced index is dropped). Columns compare `COLLATE` (via `ALTER COLUMN ... TYPE
  ... COLLATE ...`), generated columns (`GENERATED ALWAYS AS (...) STORED | VIRTUAL`; a change
  to an expression or kind is refused by the planner), storage (`SET STORAGE`) and compression
  (`SET COMPRESSION`) — only non-default storage/compression values are modeled, and
  `ALTER COLUMN TYPE` resets them as Postgres does. Column order cannot be altered: a diff
  never plans a rewrite, and `schema diff`, `schema plan`, `schema apply` and `migrate diff`
  report a warning (and a `warnings` JSON field) naming the table, current and desired order.
  Corpus cases cover unlogged tables, storage parameters, replica identity, and column
  collation, generated, storage and compression (collation alter is known-failing on pgmem,
  tinkworks/pgmem#360).

- Extensions are managed: inspection reads `pg_extension` (name, schema, version; `plpgsql`,
  present in every database, is not managed), and objects an extension owns
  (`pg_depend.deptype = 'e'`) never enter the model, so a schema using `citext` or `pgcrypto`
  diffs empty against itself and their types and functions are never planned. Plans create
  extensions before the objects that use them (naming an explicitly chosen schema with
  `WITH SCHEMA`, never a backend-default one), move them with
  `ALTER EXTENSION ... SET SCHEMA` when their schema drifts, and drop them after those
  objects. Extension *versions* are recorded for visibility but are neither diffed nor
  fingerprinted: a version read from a shadow replay is that shadow's default, which a
  target on another Postgres version may have no upgrade path to, so version drift is never
  planned. The installed schema is likewise canonical everywhere (diff, fingerprint, filter
  and scope retention, plan emission): the backend-default namespaces `public` and
  `pg_catalog` are one key (each backend installs an extension's objects in its own
  default), while an explicitly chosen schema compares and retains normally. An extension
  follows that canonical schema under filters and in single-schema mode — excluding it (for
  a default-key extension, excluding either default name) unmanages it on both sides (no
  drop is planned for it) — with one exception: default-key extensions are managed even
  when neither default name is included, since any managed schema may use what they provide;
  `--exclude schema:pg_catalog` (or `schema:public`) opts out of that.


- The `pgmig-ffi` crate: pgmig over a C ABI (`pgmig_version`, `pgmig_call`, `pgmig_free`,
  JSON request/response envelopes around the library's `api` commands), building static and
  dynamic libraries with a checked-in `pgmig.h`, for the Go package and other language
  bindings. Every returned buffer is freed with `pgmig_free`.

- `schema apply --plan` now refuses a saved plan (`plan_stale`, naming the copy) when a detached
  partition's copy of its parent's index or constraint that the plan names (to rename, drop,
  alter or comment on) was renamed out of band after the plan was saved. The names are recorded
  in the plan file (`partition_copies`) and checked against the target before anything applies;
  they are not part of the schema fingerprint, whose meaning is unchanged. Plans saved before
  this carry no copies and are checked by fingerprint only, as before.
- The lint engine: `pgmig migrate lint [DIR]` (also `--dir`, `--last <n>`, `--shadow`) replays a
  migration directory in the shadow database and runs lint rules over the semantic change each
  statement makes, judging the schema inspected before and after it; earlier files are replayed
  without being linted under `--last`. Rules are configured under `[lint.rules]` in `pgmig.toml`
  (a level — `"error"`, `"warn"` or `"off"` — by rule name or pattern such as `"lock/*"` or a bare
  category, or `{ level = ..., force = true }`, where `force` means the rule cannot be suppressed),
  and `-- pgmig:nolint [rule...]` suppresses rules on a file or a statement. Output is text
  (`file:line:col: level [rule]: message`), JSON (`--format json`), or GitHub annotations
  (`--format github`); the command exits 1 when an error-level finding is reported. The first
  built-in rule is `destructive/drop-table`; the rest of the rule catalogue follows on this engine.

- Rename hints: `-- pgmig:rename <kind> <old> <new>` anywhere in a desired-state SQL file (`table
  <schema>.<old> <new>`, `column <schema>.<table>.<old> <new>`, `enum`, `domain`, `type` (composite),
  `sequence` and `index`, each `<schema>.<old> <new>`) plans a `RENAME` instead of a drop and an add,
  so a renamed column or table keeps its data. Names follow SQL quoting (`"Mixed Case"`); the new
  name is bare or qualified with the same schema (a rename never changes the schema). The table of a
  column hint is named as in the desired state, after any table hint. What else differs between the
  renamed object and the desired one is diffed as usual (a rename and a type change plan `RENAME
  COLUMN` then `ALTER COLUMN ... TYPE`). A hint that does not apply (the object is already renamed,
  or is not there) is not an error: it is reported as a warning on stderr and in `unused_hints`
  (`directive`, `file`, `line`, `column`, `reason`) of `schema diff`, `schema apply`, `schema plan`
  and `migrate diff` responses, so hints can stay in the files after they ran. Without a hint
  nothing is renamed: when the diff drops a table and creates another with the same columns, or
  drops a column and adds another of the same type to one table, or drops a sequence and creates
  another owned by the same column, a note on stderr and in `hints` (`directive`, `message`) gives
  the line to write. The new change kinds `rename_table`,
  `rename_column`, `rename_enum`, `rename_sequence`, `rename_domain`, `rename_composite_type` and
  `rename_index` can be listed in `--skip` (what names the renamed object, or casts to the renamed
  type, is skipped with it). A table or column hint also renames the sequence `OWNED BY` the
  column (a `serial`'s) when the desired state names it after the new table or column, so its
  current value carries on instead of starting over; skipping `rename_table` or `rename_column`
  skips that sequence rename with it (reported as `rename_sequence`, because of the rename), while
  a `rename sequence` hint is its own `rename_sequence` and is not. `migrate diff` writes the `RENAME` statements into the migration. A hint that applies copies the
  current schema into a shadow database to diff what is left, as `--verify` does, so objects pgmig
  does not model make it fail with `rename_hint` (`Error::RenameSetup`) rather than guess. A
  malformed hint is a directive error naming file and line, also in `schema validate`. The
  interactive offer of a rename is not done yet.

- Pre-migration assertions: a `-- pgmig:assert` line directly above a query (`SELECT`, `WITH`, `VALUES`, `TABLE`) at the top
  of a migration file makes it an assertion, and `-- pgmig:assert any` puts it in the file's one-of
  group. Before `migrate apply` runs a pending file (and on every run that starts it, resumes
  included) it evaluates them read-only on the target: each plain assertion must return true and,
  when there are `any` assertions, at least one of them; NULL counts as false. Otherwise the run
  stops with `Error::AssertionFailed` (error code `assertion_failed`) naming the assertion and what
  it returned: nothing of the file runs and no revisions row is written. Assertions are not
  statements (not counted in `total`, `applied` or the reports); replay in the shadow database
  (`migrate diff`, drift, `--verify`, fingerprints), `--dry-run` and `--baseline` skip them. A
  misplaced or malformed assertion is a directive error; one that errors or returns another shape
  stops the run like a false one (`error` and `sqlstate` on the failed assertion). Assertions run
  read-only (also with `--tx-mode all`, in a rolled-back read-only savepoint) and must be
  side-effect free; they run before a file's `before_sql` hook in the per-file modes.
- `--if-exists` and `--cascade` on `schema diff`, `schema apply`, `schema plan` and `migrate diff`
  (or `[diff] if_exists = true` and `[diff] cascade = true`; `--no-if-exists` and `--no-cascade`
  override), as `PlanOptions::if_exists` / `cascade` and the `if_exists` / `cascade` fields of the
  options (left out of the JSON when false, carried in a saved plan's `options`). `--if-exists`
  writes `IF NOT EXISTS` on `CREATE SCHEMA`, `CREATE TABLE`, `CREATE SEQUENCE`, `CREATE INDEX
  [CONCURRENTLY]` and `ADD COLUMN`, and `IF EXISTS` on `DROP SCHEMA`/`TABLE`/`SEQUENCE`/`INDEX`/
  `TYPE`/`DOMAIN`, `DROP COLUMN`, `DROP CONSTRAINT` and `DROP ATTRIBUTE`; `CREATE TYPE`, `CREATE
  DOMAIN` and `ADD CONSTRAINT` have no such form in Postgres and are unchanged. `--cascade` writes
  `CASCADE` on those drops except `DROP ATTRIBUTE` and `DROP INDEX CONCURRENTLY` (which has none).
  `CASCADE` makes Postgres drop what depends on the object, including views, functions and objects
  pgmig does not manage or the filters leave out, without listing them: it is off by default. `schema
  clean` and `--verify` do not use either.
- Declarative partitioning: range, list and hash partitioned tables, sub-partitions and default
  partitions are inspected, diffed and planned. The model gains `Table.partition_key`
  (`pg_get_partkeydef`) and `Table.partition_of` (`parent`, and `bound` as `pg_get_expr(relpartbound)`
  prints it), left out of the JSON and the fingerprint when unset. A partition's model holds only
  what is its own: the columns that differ from its parent's, and the constraints and indexes the
  catalog does not mark as its parent's (an index or key of its own stays even when defined like
  the parent's), so a partition reads the same whether it was created with `PARTITION OF` or
  attached. Plans write `CREATE TABLE ... PARTITION BY ...` and `CREATE TABLE ... PARTITION OF ...
  <bound>`, create partitions after their parent and drop them before it (`schema clean` too),
  `DETACH PARTITION` a partition kept as a standalone table before its parent changes, make a
  standalone table's columns and checks match its parent's and then `ATTACH PARTITION` it, and
  detach and attach again a partition whose bound changes, after the changes to its parent reach
  it. A comment on a partition's column is set with `COMMENT ON COLUMN`. A partition's own column
  default and `NOT NULL` (other than its parent's) are planned with `ALTER TABLE <partition> ALTER
  COLUMN ... SET/DROP DEFAULT` and `SET/DROP NOT NULL`, for new, kept and attached partitions,
  after the changes to its parents' column that Postgres applies to it (a partition that keeps its
  own default while the parent's changes sets it again); those changes carry the partition's
  `ancestors`, left out of the JSON when empty. A detached partition keeps its copies of its
  parent's indexes and primary key, unique and exclusion constraints under the names Postgres gave
  them: the model holds them as `Table.inherited` (`constraints`, `indexes`; left out of the JSON
  when empty, and of the fingerprint), and the plan renames a copy the desired table has under
  another name (`ALTER INDEX ... RENAME`, `ALTER TABLE ... RENAME CONSTRAINT`) and drops one it
  lacks. `detach_partition` names what the table has from its parent (`inherited_indexes`,
  `inherited_constraints`: its copies, and its parent's checks and foreign keys; left out of the
  JSON when empty): the renames, drops and alterations of those run after the detach (a rename
  after the drop of whatever else in the schema had the name), and a skipped detach skips them
  too. A parent's dropped `NOT NULL` is dropped on each kept partition to be without it as well:
  Postgres 18 keeps a partition's `NOT NULL` that is its own as well as its parent's (a table
  attached with it), Postgres 15 to 17 drop it with the parent's. A column the filter excludes from
  a partitioned table is excluded from its partitions too, with their constraints, indexes and
  copies over it. A changed partition key, a table becoming partitioned or not, a partition moving to
  another parent, a partition column of another type than its parent's or without `NOT NULL` when
  its parent's has it, and a detach planned from a model without the partition's copies (read by
  an older pgmig) are refused as unsupported, naming the table. An index on a partitioned table is
  created on its partitions too (Postgres prints it `ON ONLY`). New kinds of change:
  `attach_partition`, `detach_partition`, `unsupported_partition_change`.

- Saved plans: `pgmig schema plan --url <db> --to <desired> --out plan.json` writes the plan
  `schema apply` would run (same flags, `--verify` included) as a versioned JSON file with its SQL
  and the `h1:` fingerprints of the database it was planned for (`from`) and of the desired state
  (`to`), plus the options that scope them. `pgmig schema apply --url <db> --plan plan.json` runs it
  only if the database's managed schema still has fingerprint `from`: otherwise it is refused with
  `plan_stale` (naming both fingerprints) and nothing is applied. A file whose `sql` is not its
  plan's script is refused (`saved_plan`), so the reviewed SQL is the SQL that runs; after applying,
  a result that is not `to` fails with `plan_diverged`. `--plan` conflicts with `--to`, the filter,
  schema and policy flags, `--verify` and `--edit`. Library: `pgmig::SavedPlan`, `schema_plan_saved`,
  `check_saved`, `apply_saved`; `api::schema_plan`, `api::apply_saved` (`SchemaPlanRequest`,
  `ApplySavedRequest`).

- `pgmig drift check --url <db>`: compare a live database with the migration directory at the
  version its revisions table records (`--dir`, or `[migrations] dir`: the applied files are replayed
  in the shadow database in the order they ran, a file that stopped part way only as far as it was
  applied) or with any
  state (`--to`: SQL files, a migration directory, or another database). Prints the SQL that brings
  the database back (schema-qualified) and a summary on stderr; `--format json` prints `drifted`,
  `changes`, `skipped`, `plan`, `sql`, `unsupported` and `history` (current version, replayed,
  partial and pending files, and the history's problems with how to recover, as `migrate status`
  reports them, and warnings when the plan targets a directory the history disagrees with). Pending
  files are not drift; history problems are. Exits `3` on drift, `0`
  without. Filters, `--schema` and `--skip` work as for `schema diff`. Library: `pgmig::drift_check`
  and `api::drift_check` (`DriftCheckRequest`, `DriftCheckResponse`).

- Lock-safe constraints and `NOT NULL`, off by default: `--not-valid-constraints` on `schema diff`,
  `schema apply`, `schema plan` and `migrate diff` (and the `not_valid_constraints` fields of
  `PlanOptions` and the options, left out of their JSON when false; `--no-not-valid-constraints`
  overrides the flag) adds a `CHECK` or `FOREIGN KEY` constraint to a table that exists before the
  plan as `NOT VALID` and then runs `VALIDATE CONSTRAINT`, so the validation scan runs without
  blocking writes. `--set-not-null-via-check` (likewise `set_not_null_via_check`;
  `--no-set-not-null-via-check` overrides) sets a column `NOT NULL` by adding a temporary
  `CHECK (<column> IS NOT NULL)` constraint `NOT VALID` under the name
  `pgmig_not_null_<column>`, validating it (the scan asserting no NULLs, which fails before
  anything is set while a null is present), running `SET NOT NULL`, and dropping the check: the
  scan proving there are no nulls no longer runs under the exclusive lock `SET NOT NULL` would
  otherwise hold. Every step of either sequence runs in a transaction with the rest of the plan,
  and skipping the `add_constraint`/`set_not_null` change (see `--skip`) leaves out its whole
  sequence. Constraints that are `NOT VALID` in the desired state, primary keys, uniques and
  exclusions, constraints on partitioned tables, and constraints on tables the plan creates or
  drops keep the plain statement; `SET NOT NULL` on a table the plan creates or drops, and on a
  partition's own column, keeps the plain statement too (a partitioned parent's takes the
  sequence like any other table's).

- `--concurrent-indexes` on `schema diff`, `schema apply` and `migrate diff` (or `[diff]
  concurrent_indexes = true`; `--no-concurrent-indexes` overrides): indexes are created and dropped
  `CONCURRENTLY`, each such statement in a unit of its own that runs outside a transaction. Indexes on
  a table the plan creates or drops, indexes a constraint owns and indexes on partitioned tables keep
  the plain statement. A plan is now an ordered list of transactional and non-transactional units
  (`Plan::units`); its JSON gains `non_transactional` (statement indexes, left out when empty, so
  existing plans read and write as before) and the text of a plan marks each such statement with
  `-- pgmig:notx`. `schema apply` and `--verify` run non-transactional statements one by one outside
  a transaction; a failed `CONCURRENTLY` build says an `INVALID` index may be left behind and how to
  remove it (`DROP INDEX CONCURRENTLY <name>`), with the server's SQLSTATE and message. `migrate
  diff` writes such a plan as one file per unit with consecutive versions, a concurrent statement's
  file starting with `-- pgmig:txmode none`, and lists every file it wrote (JSON: `files`; `file`
  and `version` stay the first); combining it with `--edit` is a usage error. `-- pgmig:notx` is
  only for the text of a plan: a migration file holding it is refused with a message that says to use a
  file of its own that starts with `-- pgmig:txmode none`. A `migrate apply` statement that fails
  while building an index `CONCURRENTLY` says how to remove the `INVALID` index it may have left. The apply report
  gains `non_transactional`, and an apply error `outcome` `statement_failed`.

- Under the same `concurrent_indexes` policy, a primary key or unique constraint added to a table
  that exists before the plan is built in two steps: `CREATE UNIQUE INDEX CONCURRENTLY` under the
  constraint's name, in a unit of its own outside a transaction, then `ALTER TABLE ... ADD
  CONSTRAINT <name> {PRIMARY KEY | UNIQUE} USING INDEX <name>` (keeping `DEFERRABLE` and `INITIALLY
  DEFERRED`) in a transaction. The build runs after the columns the key uses are added and set, and
  the foreign keys that reference the key are added after it is attached. Keys on tables the plan
  creates, on tables that lose a key in the same plan (a replaced key stays in one transaction),
  keys `USING INDEX TABLESPACE`, keys on partitioned tables, and exclusion constraints keep the
  plain `ADD CONSTRAINT`. A
  failed build says how to remove the `INVALID` index it may leave, as for other concurrent builds.
  Skipping `add_constraint` skips both steps; skipping `create_index` does not touch them. The
  inspected `Constraint` gains `index_definition` (`pg_get_indexdef` of the index a primary key or
  unique constraint owns) and `on_partitioned_table`, both left out of the JSON when empty.

- `--verify` on `schema apply` and `migrate diff` (or `[diff] verify = true`; `--no-verify`
  overrides): the plan, or the edited SQL, first runs in the shadow database on a copy of the
  current schema, and the result must equal the desired schema (changes the diff policy skips
  aside). A failing statement or a remaining difference aborts before the target is changed or a
  migration written; JSON errors carry code `verify_failed` and a `verify` object. The copy is
  schema only (no rows), so failures that depend on data (`SET NOT NULL` over NULLs, a unique
  index over duplicates, `USING` casts) are not caught. `migrate diff` replays the migration
  directory for it; `schema apply` rebuilds it from what pgmig models: the objects it
  manages, what they need (foreign-key target tables, types, sequences and their schemas) and the
  unmanaged tables with a foreign key to a managed table, so an unmanaged object using something
  unmodelled does not break setup and dropping a table that an unmanaged one references fails
  verification as it does for real (extensions, functions and views are not copied). Statements outside any
  schema (`CREATE ROLE`, `ALTER SYSTEM`, ...) in an edited plan or a migration really run, on the
  shadow's server.

- Domains and composite types: inspected (base type, collation, default, `NOT NULL`, named checks
  with `NOT VALID`, attributes, comments) and planned in dependency order with the tables, enums,
  domains and composites that use them: create, drop, `ALTER DOMAIN` defaults, `NOT NULL`, checks
  (`NOT VALID` / `VALIDATE`), `ALTER TYPE` add, drop and retype attributes. A domain's new base
  type is a drop and recreate while nothing uses it; changes Postgres cannot make in place are
  refused with the objects in the way. Filter kinds `domain:` and `composite:`; new skip kinds; the
  JSON model gains `domains` and `composites`.

- `schema clean` warns before cleaning a database that is not on this machine (the target names a
  host other than a Unix socket, `localhost` or a loopback address, and the server does not report
  a loopback address); the JSON response carries `local` and `server_address`.
- Migration files and `pgmig.sum` are written crash-safely: synced temporary files moved into
  place, so a file never appears partly written under its final name. Commands that write into
  the migration directory (`migrate diff`, `new`, `baseline`, `hash`, `edit`, `rm`, `rebase`) lock it (`.pgmig.lock`, safe to ignore in version
  control), so concurrent runs get distinct versions.

- Indexes: inspected with `pg_get_indexdef` (access methods, expressions, partial, covering,
  operator classes, collation, sort order, `NULLS NOT DISTINCT`, storage parameters) and planned as
  drop and create, with comments; indexes owned by constraints are left to the constraints. Skip
  kinds `create_index` and `drop_index`.
- `pgmig schema clean --url <db>` drops every managed object in a database (for local
  development), leaving it equal to a new one: `public` stays with its standard comment, the
  revisions schema is never touched, and extensions are not dropped (tables an extension created,
  such as `spatial_ref_sys`, are not yet told apart: the clean then fails and rolls back, see #18;
  indexes are not modelled, so dropping a column drops indexes on it). It shows the drops and the target, and asks
  for the database name to be typed; `--auto-approve` (required without a terminal), `--dry-run`,
  `--format json`. Filters and `--schema` apply; managed objects that a kept object needs (its
  schema, enum, sequence, referenced table) are kept and reported.
- `--edit` on `schema apply` and `migrate diff` opens the planned SQL in `$VISUAL`/`$EDITOR`; what
  you save is what runs or is written. An emptied plan applies or writes nothing, a failing editor
  aborts, and the temp file is always removed. Needs a terminal; refused with `--format json`.
- Diff policy: `--skip <kind>` (repeatable, on `schema diff`, `schema apply` and `migrate diff`) or
  `[diff] skip` in the config never plans that kind of change (`drop_table`, `drop_column`, ...).
  Changes that need a skipped one are skipped too, and every skipped change is reported: on stderr,
  and as `skipped` (`kind`, `object`, `statement`, `because`) in the JSON responses. `--exit-code`
  ignores skipped changes.
- `pgmig schema fingerprint <source>`: a stable `h1:` hash of the managed schema, the same for a
  live database, SQL files or a migration replay, on pgmem and Postgres 15–18.
- `migrate apply --format json` reports pending files, per-file status and per-statement timings
  (index, line, hash, milliseconds; no SQL text), and a failure carries the partial report.
- Adopting existing databases: `pgmig migrate baseline <name>` writes the live schema as the first
  migration; `migrate apply --baseline <version>` records files up to it as applied on a populated
  database with no history (and runs everything on an empty one), and refuses other populated
  databases unless `--allow-dirty`. `pgmig migrate status` shows the current version, pending files
  and problems with recovery hints; `pgmig migrate set <version>` repairs the history (`--force` for
  failed, partial or later complete rows).
- `pgmig migrate ls`, `show`, `edit`, `rm` and `rebase`: list files (with applied status given
  `--url`), print, edit in `$VISUAL`/`$EDITOR`, remove, or move out-of-order files to the end with new
  versions after a merge, each keeping `pgmig.sum` valid. `rm` and `rebase` refuse applied files
  unless `--force`.
- `pgmig migrate apply --url <target> --dir <dir>`: applies pending migrations under an advisory
  lock (`--lock-name`, `--lock-timeout`, `--no-lock`), in `--tx-mode file` (default), `all` or
  `none` (or `-- pgmig:txmode none` per file), with `--exec-order linear`, `linear-skip` or
  `non-linear`, session hooks (`--before-sql`, `--after-sql`), resume of partly applied files, and
  refusal when the directory or the recorded history does not match. `--dry-run` lists pending files.
- Revisions table library (`pgmig_revisions` in the `pgmig` schema, configurable with
  `[migrations] revisions_schema`): versioned format, per-row hashes that reveal hand edits.
- `pgmig migrate diff <name>` writes the next migration from the desired state (nothing when there
  are no changes) and `pgmig migrate new <name>` writes an empty one; both rehash `pgmig.sum`. A
  directory holding `pgmig.sum` is read as a migration directory wherever a state is accepted.
- `pgmig.toml`: every command's options can come from a config file with top-level defaults and
  `[env.<name>]` sections (`--env`, `--config`), `${VAR}` interpolation and `--var NAME=VALUE`;
  flags win over the selected environment, which wins over the top level. `pgmig config validate`
  checks the file. `schema apply` now shows the target (password redacted) and where it came from.
- Migration directories: `<version>_<description>.sql` files and a `pgmig.sum` whose per-file
  hashes chain, so an edit, insertion or deletion is detected and parallel additions conflict in
  version control. `pgmig migrate hash` writes the sum file; `pgmig migrate validate` checks it and,
  with `--shadow`, replays every migration. Migrations cannot use `-- pgmig:import`.
- SQL files are loaded one statement at a time, and load errors report `file:line:col` with the
  SQLSTATE and server message. Dollar-quoted bodies, quoted strings and identifiers, comments and
  `BEGIN ATOMIC` bodies may contain `;`.
- `pgmig schema validate <source>`: load SQL files into the shadow database and report the first
  error as `file:line:col`; prints nothing on success.
- `-- pgmig:import <path>` above a file's first statement loads that file, or every `.sql` file in
  that directory, first. Paths are relative to the importing file, each file loads once, and an
  import cycle is an error naming the files. Files without imports keep lexical order.
- `-- pgmig:<name> args` directive comments are parsed (new crate `pgmig-sql`).
- `pgmig schema apply --url <target> --to <desired>`: plan, show, confirm and execute. Each batch
  runs in a transaction; a failure rolls it back and names the statement and how many earlier
  batches stayed applied. `--dry-run` prints the plan; without a terminal it needs
  `--auto-approve`.
- `--format json` on `schema inspect`, `diff`, `validate` and `apply`, and documented exit codes:
  0 success, 1 error, 2 usage, 3 when `--exit-code` is given and the plan is not empty.
- Library API with serde types (`pgmig::api`): one request and response per command, `Model`,
  `Change` and `Plan` serializable, structured errors (including apply outcomes), and unknown request
  fields refused. The CLI is a thin formatter over it.
- TLS for target and shadow connections (rustls, no OpenSSL): `sslmode` disable, prefer (the new
  default; falls back to plaintext when the handshake fails), require, verify-ca and verify-full,
  with `sslrootcert` or the bundled Mozilla roots. Building now needs a C compiler (for `ring`).
- `--include` / `--exclude` globs over `[kind:]schema.object[.column]` on `schema diff`, `inspect`
  and `apply`, applied to both sides. `--schema <name>` manages one schema and prints unqualified
  names; `apply` always executes qualified names.
- A column type change with no assignment cast (`text` to `integer`) is planned `USING` an explicit
  cast, with a blocking default dropped before and set again after. Castability is asked of the
  server.
- Table constraints: primary key, unique (`NULLS NOT DISTINCT`, `INCLUDE`), check (`NO INHERIT`),
  foreign key (match type, actions, deferrability) and exclusion, plus their comments. Changes are
  drop and add, except renames and foreign-key deferrability. Foreign keys are added after the
  tables they join, so tables can reference each other, and are dropped and re-added around type
  changes of their columns.
- Sequences, identity columns and serial columns: sequence options and `OWNED BY` (the current
  value is never compared), identity `ALWAYS`/`BY DEFAULT` and options, and serial columns as a
  default plus an owned sequence, so switching between serial and identity plans cleanly.
- Enum types: create, drop, add values at a position, and rename a value (planned only when one
  label changes in place; the statement carries a comment saying stored values change). Removing
  or reordering values is reported as unsupported. `ADD VALUE` is planned first, and the plan marks
  a commit point (`-- commit:` line) before statements that may use a new value.
- Comments on schemas, tables and columns are inspected and planned (`COMMENT ON`), after the
  object they describe.

- Library API for services: embedded migrations and the caller's own connection. `Migrator::embedded`
  takes migrations as in-memory `(name, bytes)` pairs (for example `include_str!` files) plus the
  embedded `pgmig.sum` bytes, with the same name, duplicate-version, sum-file and import checks as a
  directory, and no directory on disk; `Migrator::apply` and `Migrator::status` run them over a
  `Conn` built from a caller-made client. `Conn::from_client` wraps a `postgres::Client` the caller
  built (its own TLS, CA and `sslmode`; no conninfo parsed), and the `postgres` crate is re-exported
  (`pgmig_conn::postgres`, `pgmig::postgres`) so the client is built against the same version. The
  declarative path has the same shape: `schema_plan_apply_conn`, `schema_diff_conn` and `apply_conn`
  take a `&mut Conn`. All of it is synchronous (call it from `spawn_blocking` in async code), and the
  connection must be a direct session (or a session-pinned pooler session), never a transaction-mode
  pooler: the advisory lock and inspection's session `search_path` are per session, so route those
  through a pooler's direct URL instead. `pgmig_migrate::Dir::embedded` holds the same migrations and
  sum in memory for the migrate crate's own callers; its file-changing operations (sum file, remove,
  rehash, rebase) refuse it with an error naming the operation.
- Removing or reordering enum values: the type is recreated instead of refused. A pre-check fails
  the apply while a row still holds a removed value (naming the value, table and column); then the
  new type is created under a temporary name, the columns of the type (and arrays of it) are
  converted through `text` with their defaults and the constraints and indexes that cast to the type
  (and the foreign keys touching a converted column on either side) dropped and restored around it,
  the old type is dropped and the new one renamed into place, all
  in one transaction. A domain over the type, a composite type's attribute of it, or a partition's
  own default on a column of it still refuses the plan, naming the use. Skipping `recreate_enum`
  leaves the type (and the conversions) out as one change.

### Changed

- Breaking library changes: `ApplyOptions` and `SetOptions` gained `lock_mode: LockMode` (use
  `..Default::default()` in struct literals), `pgmig_migrate::Error` gained `DownFile`/name errors,
  `ImportTargetExists` and `NoImports`, `pgmig::Error` gained `SchemaMigrationsDirty`,
  `SchemaMigrationsMissingVersion`, `SchemaMigrationsConflict` and `SchemaMigrationsVersion`,
  and `api::ErrorCode` gained `NoMigrations`, `SchemaMigrationsDirty`, `SchemaMigrationsMissing`,
  `SchemaMigrationsConflict` and `SchemaMigrationsVersion`.

- The embedded pgmem shadow is now behind the `shadow` feature of the `pgmig` library crate, and off
  by default there: `pgmig` without default features no longer depends on pgmem (or sqlparser through
  it), so a build that only runs `migrate apply`, `status` and `set` against a real database, or uses
  an empty real Postgres as its shadow, does not carry it. The `pgmig` CLI is unchanged (it enables
  the feature). Library consumers who relied on the default embedded shadow (`ShadowSpec::Pgmem`,
  the default) must now enable `features = ["shadow"]`; without it, opening `ShadowSpec::Pgmem` is an
  error (code `shadow`) saying the embedded shadow is not included in the build, while
  `ShadowSpec::Postgres` works in every build. In `pgmig-shadow` the dependency is the `pgmem`
  feature, on by default there for its own consumers. Note Cargo's feature unification: a downstream
  dependency graph containing both `pgmig-cli` and `pgmig` gets `shadow` turned on for `pgmig` too, so
  the pgmem-free tree above is only for graphs without the CLI. `pgmig_shadow::Error` also gained a
  `PgmemDisabled` variant, so an exhaustive match on it downstream needs a new arm.

- A malformed `-- pgmig:` directive (`txmode`, `assert`, `rename`, ...) is now a diagnostic of
  `schema validate` and `migrate validate` (`diagnostics`, code `directive`, with file, line and
  column, in an `Ok` response) instead of an error response.

- `pgmig_plan::Plan::batches` is replaced by `Plan::units` (and `Plan::unit_sql`): a plan is an
  ordered list of transactional and non-transactional units, and a statement run outside a
  transaction is a unit of its own. A `Plan` literal needs the new `non_transactional` field (use
  `..Plan::default()`), `migrate_diff`'s `written` is a list of the files written,
  `Error::Apply` carries `committed_outside_transaction` and `outside_transaction`, and the `apply`
  report's JSON has `non_transactional` when some statement ran outside a transaction. An apply
  error's JSON `apply` object gains `committed_outside_transaction` (left out when zero), from the
  new pub field `api::ApplyFailure::committed_outside_transaction`, so an `ApplyFailure` literal
  needs it. A `pgmig_model::Constraint` literal needs the new `index_definition` and
  `on_partitioned_table` fields.

- Replaying a migration directory in the shadow (`migrate diff`, `--verify`, fingerprints and
  other `migrate` sources) runs each file as `migrate apply` does: one transaction per stretch
  between `-- pgmig:commit` points, or statement by statement under `-- pgmig:txmode none`, with
  the same directive checks. A file whose transaction layout fails on a real database now fails
  replay too.

- Literals in plans (comments, enum labels) containing a backslash render as escape strings
  (`E'...'`), so they read back the same whatever `standard_conforming_strings` the target has (#116).

- Plans mark commit points with a `-- pgmig:commit` directive line after the explanatory comment.
- The revisions schema (`pgmig` by default) is never managed by `schema` commands: it is left out
  of inspect, diff and apply on both sides. A project with its own schema named `pgmig` must set
  `[migrations] revisions_schema` to another name.
- Inspection runs with `search_path = pg_catalog`, so names inside server-printed definitions
  (defaults, types, constraint definitions) are always schema-qualified, and the same schema reads
  the same whatever the connection's search path.
- Plans are ordered by a dependency graph: each statement runs after what it references, and drops
  run before what they reference. A table whose column uses another table's row type is now
  created after that table and dropped before it.
- Breaking library changes: `pgmig_plan::plan` returns `Result<Plan, Error>` (an error names a
  dependency cycle); `Change::DropTable` carries the dropped `Table`; `DropColumn` and
  `AlterColumnType` carry the referenced types; `Column` has a new `type_ref` field; `DropTable` and `DropColumn` carry the sequences they drop; `Table` has new `constraints` and `indexes` fields; `AlterColumnType` has a new `using` field; `schema_diff`, `schema_inspect` and `schema_plan_apply` take `&Options`; `Plan` has a new `commit_after` field and `plan` can fail
  with `Error::Unsupported`.

### Fixed

- Attaching a table that has two indexes defined like the same parent index is refused, naming them:
  Postgres adopts only one, and which one is not known from the model, so the other would have been
  planned for dropping afterwards. Drop all but one first.

## [0.1.0] - 2026-11-26

### Added

- `pgmig schema diff` and `pgmig schema inspect` for schemas, tables and columns, with desired-state
  SQL executed in embedded pgmem or an empty real Postgres.
- Crates `pgmig` (library), `pgmig-cli` (the `pgmig` binary) and the internal crates `pgmig-model`,
  `pgmig-conn`, `pgmig-shadow`, `pgmig-inspect`, `pgmig-diff`, `pgmig-plan`.
- Prebuilt binaries for Linux (glibc and static musl), macOS and Windows on each GitHub release;
  `cargo binstall pgmig-cli` installs them.

[Unreleased]: https://github.com/tinkworks/pgmig/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/tinkworks/pgmig/releases/tag/v0.2.1
[0.2.0]: https://github.com/tinkworks/pgmig/releases/tag/v0.2.0
[0.1.0]: https://github.com/tinkworks/pgmig/releases/tag/v0.1.0
