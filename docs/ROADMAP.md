# pgmig roadmap

Milestones in order. Each one ends with something usable and is tested on pgmem and on real
Postgres. Feature IDs refer to [FEATURES.md](FEATURES.md); architecture is in [../DESIGN.md](../DESIGN.md).

## M0: Workspace

- Cargo workspace (`crates/`, `apps/pgmig`, `bindings/`), toolchain, rustfmt, clippy, deny, nextest
  and bacon configs, Makefile, `AGENTS.md`, Apache-2.0 `LICENSE` (now `LICENSE-FSL.md`).
- CI: fmt, clippy, deny, tests on pgmem, tests on real Postgres (version matrix), SHA-pinned actions.
- pgmem from crates.io, behind `pgmig-conn`.
- Corpus test harness with the round-trip check and the pgmem known-failures ratchet.

**Done when:** an empty `pgmig` CLI builds, and one corpus case (create a table) passes on both
backends in CI.

## M1: Inspect, diff, declarative apply for core objects

- `pgmig-conn`, `pgmig-shadow`, `pgmig-sql`: shadow database on pgmem or a DSN, file loading with
  `-- pgmig:import`, errors with file and line. (SRC-1..4, SRC-8, SRC-9, SHD-1..3)
- `pgmig-model`, `pgmig-inspect`: schemas, tables, columns, constraints, indexes, sequences, enums,
  extensions, comments. (INS-1..3, INS-5, INS-9)
- `pgmig-diff`, `pgmig-plan`: dependency ordering, `USING` casts. (DIF-1, DIF-2, DIF-4, DIF-16)
- `schema inspect`, `schema diff`, `schema validate`, `schema apply [--dry-run]`. (DEC-1, DEC-2)
- JSON output and exit codes; Rust library surface. (OUT-1, LIB-1)

**Done when:** a typical app schema (tables, FKs, indexes, enums, identity columns) can be edited
and applied repeatedly, and every plan round-trips on both backends.

## M2: Versioned migrations and configuration

- Migration directory, sum file, `migrate new/diff/hash/validate/edit/rm/ls/show/rebase`. (SRC-5,
  MIG-1..6)
- Revisions table, advisory lock, transaction modes, partial-apply resume, execution order,
  baseline, status/set, hooks, JSON report. (MIG-7..14, MIG-18, MIG-22)
- Fingerprint. (INS-4)
- `pgmig.toml` with environments and variables. (CFG-1..4)
- Skip policy, `$EDITOR`, auto-approve with review policy, `schema clean`. (DIF-7, DIF-17, DEC-3, DEC-6)

**Done when:** a project can be run entirely through `pgmig migrate` in CI and production, and a
non-transactional migration that fails halfway resumes correctly after a fix.

## M3: All schema objects, safe plans, drift

- Domains, composite types, views, materialized views, functions, procedures, triggers, partitions.
- Drop and recreate of dependents; enum value removal; function overloads. (DIF-3, DIF-5, DIF-6)
- Lock-safe rewrites: concurrent indexes, `NOT VALID` + `VALIDATE`, lock-safe NOT NULL, `USING
  INDEX`, partitioned indexes, `WITH NO DATA`, `IF EXISTS`/`CASCADE`. (DIF-8..14)
- Shadow fork. (SHD-4)
- `drift check`. (DRF-1..3)

**Done when:** the corpus covers every object kind in FEATURES §13 marked M1 or M3, and lock-safe
plans are verified against real Postgres with the lock table test.

## M4: Lint, security objects

- Lint engine, configuration, suppression, reporters; all M4 rules in FEATURES §7. Schema lint. (DEC-7)
- Row-level security policies, roles, grants, default privileges; ownership modes; sensitive
  statements. (SRC-10, SRC-11)

**Done when:** `pgmig migrate lint --git-base main` runs in a pull request and reports annotations.

## M5: Go package and advanced workflows

- `pgmig-ffi` and `bindings/go` with prebuilt static libraries per platform. (LIB-2)
- Saved plans with fingerprint check. (DEC-4)
- Computed down migrations (done, MIG-15), checkpoints (done, MIG-16), pre-migration assertions. (MIG-16, MIG-17)
- Rename hints, external schema commands, merged sources. (DIF-15, SRC-6, SRC-7)
- First tagged release with prebuilt CLI binaries (needs the release tooling decision in DESIGN.md).

## M6: Testing framework and the rest of lint

- Schema and migration tests. (TST-1..3)
- Remaining lint rules (restrictive changes, integer key overflow, column alignment, dynamic SQL,
  custom statement rules). Pre-apply policy checks. (DEC-5)
- `schema fmt` (done, INS-6), other directory layouts and import, event triggers, GitHub Action. (INS-6, MIG-19, OUT-2)

## M7: More languages and fleet operations

- Python (PyO3) and TypeScript (napi-rs) packages. (LIB-3, LIB-4)
- Reference data sync (done, SRC-12), schema statistics (done, INS-7), ER diagrams (done, INS-8). (SRC-12, INS-7, INS-8)
- Remote migration directories, multi-database fan-out (done, MIG-21), drift webhook. (MIG-20, MIG-21, DRF-4)

## M8: Long tail

- Plan profiling on real Postgres, language server (done, OUT-3). (TST-4, OUT-3)
- Range types, collations, statistics objects, casts, aggregates, foreign data wrappers, publications.

## pgmem dependencies

Open pgmem issues that a pgmig issue, test or known failure cites. pgmig features that need them either
wait for the fix or document using a real Postgres shadow in the meantime.

| pgmem issue | Needed by |
|---|---|
| [tinkworks/pgmem#341](https://github.com/tinkworks/pgmem/issues/341) `CREATE EXTENSION ... WITH SCHEMA` leaves the members where they were | M1: extensions (known failure `extensions/into_new_schema`) |
| [tinkworks/pgmem#344](https://github.com/tinkworks/pgmem/issues/344) Names of extension members print without their schema | M1: extensions (known failure `extensions/create_and_use`) |
| [tinkworks/pgmem#387](https://github.com/tinkworks/pgmem/issues/387) SQL-standard function bodies (`BEGIN ATOMIC`) | M3: functions (tests in `functions.rs` skip pgmem) |
| [tinkworks/pgmem#393](https://github.com/tinkworks/pgmem/issues/393) Transition tables of triggers | M3: triggers, [#43](https://github.com/tinkworks/pgmig/issues/43) and [#45](https://github.com/tinkworks/pgmig/issues/45) |
| [tinkworks/pgmem#394](https://github.com/tinkworks/pgmem/issues/394) Constraint triggers | M3: triggers, [#43](https://github.com/tinkworks/pgmig/issues/43) and [#45](https://github.com/tinkworks/pgmig/issues/45) |
| [tinkworks/pgmem#395](https://github.com/tinkworks/pgmem/issues/395) Dependencies of a trigger's `WHEN` | M3: triggers, [#43](https://github.com/tinkworks/pgmig/issues/43) and [#45](https://github.com/tinkworks/pgmig/issues/45) |
| [tinkworks/pgmem#413](https://github.com/tinkworks/pgmem/issues/413) Printed definitions that differ from Postgres | M3: views (known failure `views/view_with_join`), generated columns (known failure `columns/generated_expression_function`) |
| [tinkworks/pgmem#464](https://github.com/tinkworks/pgmem/issues/464) Views lose the `numeric(p,s)` and `varchar(n)` of what they read | M3: views (test in `same_views.rs`) |
| [tinkworks/pgmem#477](https://github.com/tinkworks/pgmem/issues/477) A sequence owned by an identity column is recorded as the identity's own | M3: generated pairs, [#226](https://github.com/tinkworks/pgmig/issues/226) (known failure `sequences/identity_to_serial_used_by_view`) |
| [tinkworks/pgmem#482](https://github.com/tinkworks/pgmem/issues/482) View definitions lose clauses | M3: views (known failure `enums/remove_value_used_by_view_as_array`) |
| [tinkworks/pgmem#503](https://github.com/tinkworks/pgmem/issues/503) No table statistics, and a rewrite keeps `relfilenode` | M3: the lock table test (`locks.rs` needs real Postgres) |
| [tinkworks/pgmem#502](https://github.com/tinkworks/pgmem/issues/502) A view's dependency on an enum used through an uncast literal | M5: checkpoints (test in `checkpoint.rs`) |
| [tinkworks/pgmem#505](https://github.com/tinkworks/pgmem/issues/505) `CREATE SCHEMA` in a `DO` block | M5: checkpoints (test in `checkpoint.rs`) |
| [tinkworks/pgmem#528](https://github.com/tinkworks/pgmem/issues/528) Renaming a partitioned table's `NOT NULL` constraint leaves its partitions' | M1: constraint names (worked around in `partition_names.rs`; test in `not_null_names.rs`) |
| [tinkworks/pgmem#531](https://github.com/tinkworks/pgmem/issues/531) `ADD PRIMARY KEY` gives a `NOT NULL` constraint a name the table already has | M1: constraint names (skipped in the random trees of `not_null_names.rs`) |
| [tinkworks/pgmem#542](https://github.com/tinkworks/pgmem/issues/542) `ADD COLUMN` on an `INHERITS` parent does not mark a child's `NOT NULL` as inherited | M1: constraint names (part of a test skipped in `not_null_names.rs`) |
| [tinkworks/pgmem#159](https://github.com/tinkworks/pgmem/issues/159) Remaining schema object types | M6: event triggers, [#80](https://github.com/tinkworks/pgmig/issues/80); M8: remaining object kinds, [#91](https://github.com/tinkworks/pgmig/issues/91) |
| [tinkworks/pgmem#117](https://github.com/tinkworks/pgmem/issues/117) `CREATE AGGREGATE` | M8: remaining object kinds, [#91](https://github.com/tinkworks/pgmig/issues/91) (test in `functions.rs`) |
| [tinkworks/pgmem#527](https://github.com/tinkworks/pgmem/issues/527) Dependencies on functions of an exclusion constraint's index | M3: functions (known failure `functions/return_type_change_used_by_exclusion`) |
| [tinkworks/pgmem#536](https://github.com/tinkworks/pgmem/issues/536) Dependencies on functions of a domain's default | M3: functions (known failure `functions/return_type_change_used_by_domain`) |
| [tinkworks/pgmem#512](https://github.com/tinkworks/pgmem/issues/512) An option to refuse file access from SQL | M8: the language server (test in `lsp.rs`) |
| [tinkworks/pgmem#540](https://github.com/tinkworks/pgmem/issues/540) `SET EXPRESSION` and `DROP EXPRESSION` do not reach partitions | M3: generated columns, [#247](https://github.com/tinkworks/pgmig/issues/247) (known failures `partitions/generated_expression`, `partitions/generated_to_plain` and `functions/return_type_change_with_own_expressions`) |
| [tinkworks/pgmem#869](https://github.com/tinkworks/pgmem/issues/869) The bound of a partition with a `bigint`, `smallint`, `numeric`, float or `oid` key prints without quotes | M3: partitions: with a pgmem shadow and a Postgres target, each plan detaches and attaches such a partition again (avoided in `partitions/replaced_partition` with an `int` key) |
| [tinkworks/pgmem#342](https://github.com/tinkworks/pgmem/issues/342) No `pg_depend` rows for the members of an extension | M1: column type changes (`pgmem_lacks_casts` in `crates/pgmig/src/lib.rs`) |
| [tinkworks/pgmem#543](https://github.com/tinkworks/pgmem/issues/543) `citext` and `hstore` lack most of their casts | M1: column type changes, [#250](https://github.com/tinkworks/pgmig/issues/250) (test in `casts.rs`) |
| [tinkworks/pgmem#544](https://github.com/tinkworks/pgmem/issues/544) User-defined casts to a domain and between arrays | M1: column type changes, [#250](https://github.com/tinkworks/pgmig/issues/250) (tests in `casts.rs`) |
| [tinkworks/pgmem#547](https://github.com/tinkworks/pgmem/issues/547) Reading and converting an array of a domain over an array | M1: column type changes, [#250](https://github.com/tinkworks/pgmig/issues/250) (test in `casts.rs`) |
| [tinkworks/pgmem#769](https://github.com/tinkworks/pgmem/issues/769) A partition's row type does not convert to its parent's | M1: column type changes, [#323](https://github.com/tinkworks/pgmig/issues/323) (test in `casts.rs`) |
| [tinkworks/pgmem#865](https://github.com/tinkworks/pgmem/issues/865) `CREATE TABLE` rejects a table constraint marked `NOT VALID` | M1: constraints, [#249](https://github.com/tinkworks/pgmig/issues/249) (known failure `constraints/not_valid_in_create_table`) |

Fixed in pgmem but not in a release pgmig has taken: [tinkworks/pgmem#282](https://github.com/tinkworks/pgmem/issues/282) (M3: views that call functions,
[#204](https://github.com/tinkworks/pgmig/issues/204), and known failures of tables that do, [#246](https://github.com/tinkworks/pgmig/issues/246)), [tinkworks/pgmem#286](https://github.com/tinkworks/pgmem/issues/286) (M3: known failures `views/recreated_with_function` and
`views/replaced_away_from_recreated`), [tinkworks/pgmem#298](https://github.com/tinkworks/pgmem/issues/298) (M1: column type changes, test in `casts.rs`)
and [tinkworks/pgmem#116](https://github.com/tinkworks/pgmem/issues/116) (M8: range types, [#91](https://github.com/tinkworks/pgmig/issues/91)).

`scripts/check-pgmem-issues.sh` (CI job `policy`) fails when an issue cited here or in `corpus/` was closed
before the pgmem release in `Cargo.lock`.
