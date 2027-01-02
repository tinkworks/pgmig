# pgmig

A Postgres schema migration tool in Rust: desired state in plain SQL, planned and applied
migrations, lint and drift detection, with a library surface for Go, Python and TypeScript
packages. Design: [DESIGN.md](DESIGN.md). Features: [docs/FEATURES.md](docs/FEATURES.md).
Milestones: [docs/ROADMAP.md](docs/ROADMAP.md).

## Working rules

- New dependencies go in root `[workspace.dependencies]` with `default-features = false` and only
  the features used; crates reference them with `{ workspace = true }`.
- One version of every crate (`deny.toml`, enforced by the CI `deny` job). Versions shared with
  pgmem (`postgres`, `tokio`) must match pgmem's. No OpenSSL and no system libraries: Rust crates only, except
  build-time C compiled by `cc` (`ring`, for TLS).
- pgmem comes from crates.io. Bump it in root `Cargo.toml` when pgmig needs a newer release.
- Every behaviour is checked against real Postgres: tests run on pgmem by default and on real
  Postgres when `PGMIG_TEST_DSN` is set (CI job `postgres`, versions 15 and later). A test that
  passes on pgmem but fails on Postgres is a bug in the test or in pgmig.
- When pgmem disagrees with Postgres, file an issue on tinkworks/pgmem and reference it
  (`tinkworks/pgmem#N`) wherever pgmig works around it or skips a check. Don't write around a pgmem gap
  silently.
- After a pgmem bump, remove what cites an issue it fixes: `scripts/check-pgmem-issues.sh` (CI job `policy`)
  fails while `corpus/` or `docs/` cites one closed before the pinned release. The gaps pgmig waits on are
  listed in docs/ROADMAP.md, "pgmem dependencies".
- Never parse desired-state SQL into the model in pgmig: execute it in the shadow database and
  inspect the catalog. Model fields hold what the server prints (`format_type`, `pg_get_expr`, ...).
- The diff corpus (`corpus/<area>/<case>/{from.sql,to.sql,plan.sql}`) is the planner's spec. Every
  case must round-trip: apply the plan to `from` and nothing is left to change. `make bless`
  rewrites `plan.sql`; review the diff. The runner is `SHARDS` tests (`corpus::shard_N`, case `i` in shard
  `i % SHARDS`) so nextest runs them side by side; a case needs no list entry. Cases failing only on pgmem go in
  `corpus/pgmem_known_failures.txt` with their pgmem issue; the corpus test fails when that list is
  out of date in either direction.
- `plan.before-18.sql` is a case's plan on a server that does not name `NOT NULL` constraints (Postgres 15 to
  17), and is there only when it is another; `make bless` writes it with `plan.sql`.
- A case's optional `after.sql` runs on the migrated target and must not fail: use it for what the data
  must still do. `corpus/pgmem_shadow_drift.txt` lists the cases a pgmem shadow sees differently from
  Postgres (checked by the `postgres` job, in either direction).
- The core is synchronous. No async in library crates.
- Libraries use `thiserror` enums; the CLI uses `anyhow`. Keep Postgres SQLSTATEs and messages
  verbatim.
- `unsafe` is denied workspace-wide; only the C ABI crate for language packages may allow it.
- Integration tests live in one binary per crate (`crates/<x>/tests/it/`, one module per area).
  Unit tests stay in-module. Doctests are disabled.
- Never name other migration products in code, docs, issues or pull requests; describe features
  on their own terms.

## Validate

```bash
cargo c                             # check --all-targets
cargo t                             # nextest run (or: cargo test)
cargo lint                          # clippy --all-targets -D warnings
cargo fmt --all --check
cargo deny check
make bless                          # rewrite corpus plan.sql files
make bench                          # inspect and diff at 25 to 1,000 tables (docs/BENCHMARKS.md)
PGMIG_TEST_DSN="host=127.0.0.1 port=5432 user=postgres" cargo t   # against real Postgres
```

The workspace is built with the Rust in `rust-toolchain.toml` and promises an older one, `rust-version`. CI compiles it with
that one too (`cargo +1.100.1 check`): use nothing newer.

After any change: `cargo fmt --all --check && cargo c && cargo lint && cargo t`, and the two CI clippy gates:
`cargo clippy --locked --workspace --all-targets --profile ci -- -D warnings` and
`cargo clippy --locked --workspace --lib --bins --profile ci -- -A clippy::all -D clippy::cognitive_complexity`.

While working, a quicker check of a commit or the working tree
(`cargo binstall one-unit@0.2.0`, or `cargo install one-unit --version 0.2.0 --locked`):

```bash
one-unit affected origin/main --all-features --ignore README.md --ignore DESIGN.md --ignore CHANGELOG.md --ignore AGENTS.md --ignore docs --ignore .github
```

Keep `--all-features`: the integration tests of `pgmig` need its `shadow` feature, which a workspace build gets from
`pgmig-cli`, and without it they fail when `pgmig` changed and `pgmig-cli` didn't.

It lints the changed crates and the crates that use them, and runs the tests of the changed crates only, with `cargo test`
(one process per binary, no nextest time limits). It does not replace the commands above, and CI runs everything. Exit
code 125 means "can't tell", never "passed": the last line names the files nothing checked. Never ignore `corpus/`: tests
of `pgmig` and `pgmig-sql` read it, so after a corpus change run those too. `PGMIG_TEST_DSN` works as with `cargo t`.

CI splits the pgmem tests into 4 runs and each Postgres version into 4 (nextest `--partition slice:i/n`, the
`part:` matrices of `ci.yml`; `scripts/check-ci-partitions.sh` fails when a matrix lacks a part). The required
check is still `ci`. The `postgres` job runs the integration tests only, so a test that needs a server belongs in
`tests/it/`. CI also runs `cargo deny --locked check`, `cargo shear`, `lock-rules`, `repo-rules` (rules in `repo-rules.toml`),
actionlint, zizmor, shellcheck and typos; `ci` is the one check to require. A new top-level file or folder needs a
rule in `ci-verdict.toml`, and the same line in `mek/pull-request.js` (`scripts/check-mek-plan.sh` compares them).
`ci.yml` can run one job at a commit: `gh workflow run ci.yml -f job=rust -f ref=<sha> -f test='test(=name)'`.

## Releasing

Add user-visible changes to `CHANGELOG.md` under `## [Unreleased]`. `CHANGELOG.md` is kept by hand: the bump
pull request does not write it, so move the Unreleased entries under the new version's heading before dispatching
a release. A release is dispatched by hand from `main` (`gh workflow run release.yml`): it picks the newest green
`main` commit, builds the seven CLI archives, packages and publishes the workspace crates with
`scripts/publish.sh`, tags the commit and opens a bump pull request that raises the workspace version, the
internal `=X.Y.Z` pins and `Cargo.lock` to the next patch. See `RELEASING.md` for the limits, locks, owner setup
and what each failure means. Run the workflow by hand for a dry run on a branch.

## Main is red

A red `main` is fixed forward by one lane while every other green pull request keeps merging: the release workflow
picks the newest `main` commit whose own `ci.yml` push run is green, so a red tip does not block a release from a
green commit. The `ci` job's `ci-verdict/red-main` step lists the commands that find the merge to blame. Run the
failed test alone at a commit in that range until you find the one that broke it, then fix forward:

```bash
gh workflow run ci.yml -f job=rust -f ref=<full sha> -f test='test(=name)'
```

Or on your machine, one command for the whole range, without touching the checkout (the test's name is the one nextest
prints; it builds each commit in turn, oldest first, and stops at the first that fails):

```bash
one-unit test <crate>::<target> <test name> --range <last green sha>..<red sha>
one-unit test pgmig::it corpus::shard_3 --range <last green sha>..<red sha> -- --features shadow   # pgmig needs the feature
```

## Map

- `crates/pgmig-model` — schema model (`Model`, `Table`, `Column`, `QualName`), `quote_ident`.
- `crates/pgmig-conn` — synchronous `Conn` over the `postgres` crate (simple protocol, text values,
  SQLSTATE errors). Used for targets and for pgmem.
- `crates/pgmig-shadow` — `Shadow`: embedded pgmem or an empty real Postgres, wiped after use.
- `crates/pgmig-config` — `pgmig.toml`: environments, `${VAR}` interpolation, `config validate`.
- `crates/pgmig-sql` — `split`: SQL text → statements with positions and `-- pgmig:` directives; `format_sql`: the layout of `schema fmt`.
- `crates/pgmig-inspect` — catalog queries → `Model`.
- `crates/pgmig-diff` — `diff(a, b) -> Vec<Change>`; `rename`: `-- pgmig:rename` hints (parse, which apply, suggestions).
- `crates/pgmig-plan` — `plan(changes) -> Plan` (ordered SQL); `locks`: what each kind of step locks, rewrites and scans.
- `crates/pgmig` — library surface (`schema_diff`, `schema_inspect`, `Source`, `ShadowSpec`) and the
  integration tests, including the corpus runner (`tests/it/corpus.rs`).
- `apps/pgmig` — the `pgmig` CLI (package `pgmig-cli`); `lsp.rs`: the language server.
- `examples/shop` — schema, migrations and `.test.sql` tests of both; `sql_test::the_example_suite_passes` runs them.
- `corpus/` — diff corpus and `pgmem_known_failures.txt`.
- `ci-verdict.toml` — which paths need the Rust checks and which need none; the `policy` job checks it, and `ci.yml` runs every
  job whatever it says.
- `mek/pull-request.js` — what mek (tinkworks/mek) checks on a pull request beside `ci.yml`: `repoRules`, and `lockRules`,
  skipped when only paths that need no check changed. Nothing requires mek's checks.
