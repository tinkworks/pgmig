mod lsp;

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use pgmig::api::{self, ApiError};
use pgmig::config::{Config, Settings, Vars};
use pgmig::{
    ChangeKind, ColumnOrderWarning, DriftWebhook, Filter, Options, RolloutDatabase, RolloutEvent, RolloutStage, ShadowSpec, Skipped,
    Source, StageStatus, StatementPolicy, Suggestion, UncomparedView, UnusedHint,
};
use serde::Serialize;

const AFTER_HELP: &str = "\
Exit codes:
  0  success
  1  error (also: `schema validate` or `migrate validate` found errors; `migrate lint`
     or `schema lint` reported an error-level finding; a test of `schema test` or `migrate test`
     failed)
  2  usage error (unknown flag, missing argument)
  3  `--exit-code` was given and the plan is not empty (`migrate status`: the database is not up
     to date: files pending, or problems); `drift check` (always): the database drifted

A state (--from, --to, SOURCE) is a database when it is a postgres:// URL or a key=value
connection string, a migration directory when it is a directory holding pgmig.sum (checked
against it, then replayed in version order), and otherwise a SQL file or directory of SQL files.

A migration directory that is only read can be remote: `git+https://host/repo.git#REF:DIR` (also
git+ssh, git+file), `https://host/archive.tar.gz#DIR` or `oci://registry/repository:TAG#DIR`.

With `--format json`, a command prints one JSON document on stdout, and nothing on stderr. A
failure prints the error object ({\"code\", \"message\", \"sqlstate\", \"file\", \"line\", \"col\",
\"apply\"}) on stdout and exits 1, or 2 when its code is \"usage\". Bad flags are reported by the
argument parser as text on stderr (exit 2). `migrate apply --rollout` prints its document, with
each database's error in it, when a database fails too.

Configuration: every flag except --dry-run, --auto-approve, --edit, --exit-code, --force,
--baseline, --allow-dirty, --no-checkpoint, --rollout, --no-lock, --run, --parallel and
--trust-workspace can be set in pgmig.toml (or the file given to --config), under the flag's name:
`url`, `shadow`, `from`, `to`
(also the SOURCE of the `schema` commands that take one, and the desired state of `migrate
diff` and `schema test`), `include`, `exclude`, `schema`,
`format`, and the `migrate apply` flags under `[migrations]`: `dir`, `tx_mode`, `exec_order`,
`lock_name`, `lock_mode` (`\"pgmig\"` or `\"golang-migrate\"`), `lock_timeout`, `before_sql`, `after_sql`.
`[migrations] revisions_schema`
(default `pgmig`) names the schema of the revisions table; pgmig never manages that schema. `[diff] skip`
is --skip, `[diff] verify = true` is --verify, `[diff] concurrent_indexes = true` is --concurrent-indexes, `[diff] if_exists = true` is --if-exists,
`[diff] cascade = true` is --cascade. `[drift] webhook` is --webhook. `[lint.rules]` configures `migrate lint` and `schema lint`: each key is a
lint rule name or pattern (`\"destructive/drop-table\"`, `\"lock/*\"`), its value a level
(`\"error\"`, `\"warn\"` or `\"off\"`) or a table `{ level = ..., force = true, pattern = ... }`
(`force` means `-- pgmig:nolint` cannot suppress the rule; `pattern` is the name glob for a
`naming/*` rule: `*`, `?` and `[...]` character classes). A table named `\"statement/NAME\"` defines a
rule over statements: `deny` and `allow` (patterns, matched against the whole statement without
regard to case, comments or layout), `unless_before` and `unless_after` (patterns: no finding when an
earlier or later statement of the file matches) and `message`. `[policy.rules.NAME]` is a rule the
statements about to run must pass before `schema apply`, `schema clean`, `migrate apply` or `migrate
down` runs any (a dry run fails too): one of `deny` or `allow` (kinds of statement: `\"drop_*\"`,
`\"build_index\"`, ...) and `max_statements`, with `between` (`\"08:00-18:00\"`, UTC), `days`
(`[\"mon\"]`) and `message`; `\"off\"` turns it off in an environment. `[env.NAME]` sections, selected with --env NAME,
override the top level. `[[rollout.stages]]`, each a `name` and `envs` (names of environments with a
`url` of their own), lists what `migrate apply --rollout` migrates, in order. A flag wins over both. `${KEY}` in a value is replaced by --var KEY=VALUE,
or else by the environment variable KEY; `$${` is a literal `${`.";

#[derive(Parser)]
#[command(name = "pgmig", version, about = "Postgres schema migrations from plain SQL", after_help = AFTER_HELP)]
struct Cli {
    /// Read settings from this file instead of ./pgmig.toml (only the current directory is searched).
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Use the config file's [env.NAME] section over its top-level settings.
    #[arg(long, global = true, value_name = "NAME")]
    env: Option<String>,
    /// A value for `${KEY}` in the config file (repeatable); wins over the environment variable KEY.
    #[arg(long = "var", global = true, value_name = "KEY=VALUE")]
    vars: Vec<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Work with schema states (SQL files or live databases).
    #[command(subcommand)]
    Schema(SchemaCommand),
    /// Work with a migration directory (`<version>_<description>.sql` or `.up.sql` files and pgmig.sum).
    #[command(subcommand)]
    Migrate(MigrateCommand),
    /// Compare a live database with what it should be.
    #[command(subcommand)]
    Drift(DriftCommand),
    /// Work with the configuration file (pgmig.toml).
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Run a language server on stdin and stdout, for an editor to start: the errors of `schema
    /// validate` and the findings of `migrate lint` as diagnostics, checked at the start and after
    /// each save. The config file and relative paths are looked up in the workspace folder the editor
    /// opened.
    Lsp(LspArgs),
}

#[derive(clap::Args)]
struct LspArgs {
    /// The schema to validate: SQL file, directory of SQL files, migration directory, or
    /// `exec:<command>` whose output is SQL (config: `to`). Several are merged, in order.
    source: Vec<String>,
    #[command(flatten)]
    dir: DirArg,
    #[command(flatten)]
    shadow: ShadowArg,
    /// Also check the schema (`to`) and the migrations (`[migrations] dir`) that the config file names,
    /// and use its shadow server. Checking runs their SQL, which can read and write your files, and the
    /// commands in `to`. Without it only what is given as arguments is used, and the config file itself is
    /// checked, because an editor starts the server in any directory you open.
    #[arg(long)]
    trust_workspace: bool,
    /// Accepted because some editors add it: stdin and stdout are the only transport.
    #[arg(long, hide = true)]
    stdio: bool,
}

#[derive(Subcommand)]
enum DriftCommand {
    /// Compare a live database with what it should be and print the SQL that brings it back (on
    /// stdout; a summary on stderr). Expected is the migration directory at the version the
    /// database's revisions table records (--dir: every file recorded as applied is replayed in
    /// the shadow database, and of a file that stopped part way the statements recorded as
    /// applied), or any state (--to: SQL files, a migration directory, another database). With
    /// neither flag, `[migrations] dir` from the config file, else `to`. Pending files are listed
    /// and are not drift; problems with the history (an applied file edited or missing, a failed or
    /// interrupted file, a row edited by hand, ...) are reported with how to recover and are drift.
    /// Exits 3 on drift, 0 without. Only reads the database. With --webhook the report of a
    /// database that drifted is also posted to a URL.
    Check {
        /// The database to check (config: `url`).
        #[arg(long)]
        url: Option<String>,
        /// The migration directory, at the version the database records (config: `[migrations] dir`).
        #[arg(long, conflicts_with = "to")]
        dir: Option<PathBuf>,
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL, to compare with (config: `to`, when there is no
        /// `[migrations] dir`). Repeat it to merge several, in order (no database).
        #[arg(long, value_name = "SOURCE")]
        to: Vec<String>,
        /// On drift, POST the report to this URL as JSON, as --format json prints it (config:
        /// `[drift] webhook`, where `${KEY}` keeps a secret out of the command line). https, or http to this
        /// machine. When it cannot be delivered, the report is still printed and the exit status is 1.
        #[arg(long, value_name = "URL")]
        webhook: Option<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        skip: PolicyArg,
        #[command(flatten)]
        format: FormatArg,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Check the file: syntax, unknown keys, `${KEY}` placeholders, and with --env that the
    /// environment exists and resolves. Prints nothing on success.
    Validate {
        #[command(flatten)]
        format: FormatArg,
    },
}

#[derive(Subcommand)]
enum MigrateCommand {
    /// Write or update the directory's sum file (pgmig.sum).
    Hash {
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Write the next migration: replay the directory in the shadow database, diff it against the
    /// desired state, and write the plan to `<version>_<NAME>.sql` (version: the UTC time
    /// YYYYMMDDHHMMSS, after every existing file), then update pgmig.sum. With no changes nothing
    /// is written. The directory must match its sum file.
    Diff {
        /// The migration's description: lowercased, anything but a-z, 0-9 and _ becomes _.
        name: String,
        #[command(flatten)]
        dir: DirArg,
        /// The desired state: SQL file, directory of SQL files, migration directory, database URL,
        /// or `exec:<command>` whose output is SQL (config: `to`). Repeat it to merge several, in
        /// order (no database).
        #[arg(long, value_name = "SOURCE")]
        to: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        skip: PolicyArg,
        /// Open the plan in $VISUAL, else $EDITOR, else vi (split on whitespace; no shell) before
        /// writing it: what you save is what is written (a file left without statements writes nothing), with no new diff. Needs a terminal; not with
        /// --format json.
        #[arg(long)]
        edit: bool,
        #[command(flatten)]
        verify: VerifyArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Adopt an existing database: write its schema (`schema inspect` of it, schema-qualified;
    /// --include, --exclude and --schema apply, the revisions schema never) as the first migration
    /// `<version>_<NAME>.sql` of an empty or missing directory, then update pgmig.sum. Then mark it
    /// applied there with `migrate apply --baseline <version>`; fresh databases run it as usual.
    Baseline {
        /// The migration's description: lowercased, anything but a-z, 0-9 and _ becomes _.
        name: String,
        /// The database to read (config: `url`).
        #[arg(long)]
        url: Option<String>,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Write a checkpoint: the full schema the migrations make up to VERSION (default: the newest), as
    /// `<version>_<description>.checkpoint.sql`, then update pgmig.sum. `migrate apply` starts a new
    /// database from the newest checkpoint and runs only the files after it; other databases and
    /// the migrations themselves are not affected.
    ///
    /// Refused, with the reasons, when a database made from it would not equal a replay: the
    /// migrations leave rows in a table or move a sequence, or use what pgmig does not model (a
    /// trigger, a policy, a grant, ...).
    Checkpoint {
        /// The last migration to cover: its version or file name.
        version: Option<String>,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Write an empty migration `<version>_<NAME>.sql` to fill in by hand, then update pgmig.sum.
    New {
        /// The migration's description: lowercased, anything but a-z, 0-9 and _ becomes _.
        name: String,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Convert an existing migration directory layout to pgmig's `<version>_<description>.sql`
    /// files and pgmig.sum in place. Nothing changes when a target file already exists, a file
    /// name is invalid or two migrations share a version.
    Import {
        /// The layout to convert from: `golang-migrate` (up/down pairs: each
        /// `<version>_<name>.up.sql` becomes `<version>_<name>.sql`, `.down.sql` files stay
        /// untouched) or `prefixed` (single files `<digits>_<name>.sql` / `<digits>-<name>.sql`,
        /// the latter renamed to `<digits>_<name>.sql`); pgmig.sum is written.
        #[arg(long, value_enum)]
        from: ImportLayoutArg,
        #[command(flatten)]
        dir: DirArg,
        /// Show the renames and sum file that would be made, changing nothing.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Apply the pending migrations to a database, in version order. Refuses when the directory
    /// does not match pgmig.sum or the database's revisions table does not match the directory (an
    /// applied file edited or deleted, a row edited by hand, an older pending file under the
    /// linear order). Holds an advisory lock for the whole run, so concurrent runs wait.
    ///
    /// A database without migration history that already holds objects is refused unless
    /// --baseline or --allow-dirty is given.
    Apply {
        /// Apply at most N pending files.
        n: Option<usize>,
        /// The database to migrate (config: `url`).
        #[arg(long)]
        url: Option<String>,
        #[command(flatten)]
        dir: DirArg,
        /// `file` (default): each file in its own transaction; `all`: every pending file in one;
        /// `none`: no transaction, each statement recorded as it commits so a re-run resumes after
        /// the last one. `-- pgmig:txmode none` before a file's first statement runs it without a
        /// transaction.
        #[arg(long, value_enum)]
        tx_mode: Option<TxModeArg>,
        /// For pending files older than the newest applied one: `linear` (default) refuses,
        /// `linear-skip` skips them with a warning, `non-linear` applies them.
        #[arg(long, value_enum)]
        exec_order: Option<ExecOrderArg>,
        /// The advisory lock's name (default `pgmig:<revisions schema>`).
        #[arg(long, value_name = "NAME")]
        lock_name: Option<String>,
        /// Which advisory lock key to take: `pgmig` (default: SHA-256 of the lock name) or
        /// `golang-migrate` (the schema_migrations table lock key of current_schema() and
        /// current_database()).
        #[arg(long, value_enum, conflicts_with_all = ["lock_name", "no_lock"])]
        lock_mode: Option<LockModeArg>,
        /// How long to wait for the lock: `500ms`, `10s` (default), `2m`; `0` tries once.
        #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
        lock_timeout: Option<u64>,
        /// Do not take the advisory lock.
        #[arg(long, conflicts_with_all = ["lock_name", "lock_timeout"])]
        no_lock: bool,
        /// SQL run right after each BEGIN, e.g. "SET LOCAL lock_timeout = '5s'".
        #[arg(long, value_name = "SQL")]
        before_sql: Option<String>,
        /// SQL run right before each COMMIT.
        #[arg(long, value_name = "SQL")]
        after_sql: Option<String>,
        /// On a database without history that holds objects: record every file up to and including
        /// VERSION (exact version or file name) as applied, kind baseline, without running it, then
        /// apply the files after it. Ignored on an empty database (every file runs, VERSION's
        /// included) and when the database already has VERSION applied, so it is safe to always
        /// pass; refused when the database has other history.
        #[arg(long, value_name = "VERSION", conflicts_with = "allow_dirty")]
        baseline: Option<String>,
        /// Apply every file onto a database without history even though it already holds objects.
        #[arg(long)]
        allow_dirty: bool,
        /// Run every file on a new database too, instead of starting it from the newest checkpoint.
        #[arg(long)]
        no_checkpoint: bool,
        /// Migrate the databases of every environment in `[[rollout.stages]]` of the config file, stage
        /// by stage. Every database of a stage is tried; when one fails, the later stages do not run
        /// and the exit status is 1. The other flags hold for each database, over its environment's
        /// settings. With --dry-run every stage is checked, also after a failure.
        #[arg(long, conflicts_with = "url")]
        rollout: bool,
        /// List the pending files and change nothing.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Show a database's migration history against the directory: the current version (newest
    /// complete), each file's status, the pending files, the last error, and each problem that
    /// makes `migrate apply` refuse or stop (a file failed or left in flight, an applied file
    /// edited or missing, a row edited by hand) with how to recover. Only reads.
    Status {
        /// The database to read (config: `url`).
        #[arg(long)]
        url: Option<String>,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        format: FormatArg,
        /// Exit with status 3 when the database is not up to date (files pending, or problems).
        #[arg(long)]
        exit_code: bool,
    },
    /// Undo the newest migrations with SQL computed from the database: replay the directory in the
    /// shadow database to what the history says is applied and to the version to return to, and
    /// plan from the live database to the latter. Steps back one version (a failed or stopped
    /// file included, so a dirty state is undone to the state before it); N steps, or --to VERSION
    /// (`0`: all). The history rows go in the plan's last transaction. Holds `migrate apply`'s
    /// advisory lock.
    ///
    /// Nothing runs unless every statement of the undone files is of a kind the model covers and is
    /// known to lose nothing; the rest is refused, each kind under a flag of its own. What the
    /// undone migrations destroyed or may have (a dropped table or column, any USING, a narrowed
    /// type, a removed enum value, a composite type's attribute, a dropped sequence, a data
    /// statement, a DO block or a function call) cannot come back, so the plan is marked
    /// IRREVERSIBLE and refused without --allow-irreversible; what pgmig does not model (a trigger,
    /// a policy, row security, a grant, a role, statistics, ...) is not undone by the plan and is
    /// refused without --allow-unmodelled; data the plan would destroy (rows in a table to drop,
    /// values in a column to drop, a value that does not convert back) is checked first, and again
    /// under a lock in the transaction that destroys it, and refused without --no-checks; a database
    /// that is not as the history says is refused without --allow-drift.
    /// Statements that cannot run in a transaction are marked in the printed plan.
    Down {
        /// Undo this many versions (default 1).
        #[arg(value_name = "N", conflicts_with = "to")]
        n: Option<u32>,
        /// Undo every version after VERSION (an exact version or file name); `0` undoes all.
        #[arg(long, value_name = "VERSION")]
        to: Option<String>,
        /// The database to change (config: `url`).
        #[arg(long)]
        url: Option<String>,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        /// Skip the data checks: rows the plan destroys are destroyed.
        #[arg(long)]
        no_checks: bool,
        /// Run although the undone migrations destroyed data the plan cannot restore.
        #[arg(long)]
        allow_irreversible: bool,
        /// Run although an undone migration did what pgmig does not model (a trigger, a policy, row
        /// security, a grant, a role, ...): the plan does not undo it.
        #[arg(long)]
        allow_unmodelled: bool,
        /// Plan from the live database although it is not as the history says (it also reverts what
        /// the migrations did not make). Needed to finish a down that failed part way.
        #[arg(long)]
        allow_drift: bool,
        /// The advisory lock's name (default `pgmig:<revisions schema>`).
        #[arg(long, value_name = "NAME")]
        lock_name: Option<String>,
        /// Which advisory lock key to take, as for `migrate apply`.
        #[arg(long, value_enum, conflicts_with_all = ["lock_name", "no_lock"])]
        lock_mode: Option<LockModeArg>,
        /// How long to wait for the lock: `500ms`, `10s` (default), `2m`; `0` tries once.
        #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
        lock_timeout: Option<u64>,
        /// Do not take the advisory lock.
        #[arg(long, conflicts_with_all = ["lock_name", "lock_timeout"])]
        no_lock: bool,
        /// Print the plan and run the checks; change nothing and take no lock. Exits 1 when
        /// something would stop the down.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Fix up the revisions table by hand, running nothing: make the history exactly the files up
    /// to and including VERSION. Files without a row are recorded as applied; rows not complete
    /// (failed, stopped part way, a statement left in flight) are recorded as complete; rows edited
    /// by hand are rewritten; rows after VERSION or without a file are deleted. Recording a row
    /// that is not complete as complete (its remaining statements may not have run), deleting a
    /// row of a complete migration, or recording an applied file that was edited since, needs
    /// --force.
    /// `0` clears the history. One transaction, under `migrate apply`'s advisory lock.
    ///
    /// After a statement left in flight: check whether it took effect, then finish the file by hand
    /// and set its version with --force, or undo what it applied and set the version before it
    /// (`migrate apply` then runs the file again).
    Set {
        /// The exact version or file name the history ends at; `0` for none.
        version: String,
        /// The database to change (config: `url`).
        #[arg(long)]
        url: Option<String>,
        #[command(flatten)]
        dir: DirArg,
        /// Record rows that are not complete as complete, delete rows of complete migrations and
        /// rehash edited applied files.
        #[arg(long)]
        force: bool,
        /// The advisory lock's name (default `pgmig:<revisions schema>`).
        #[arg(long, value_name = "NAME")]
        lock_name: Option<String>,
        /// Which advisory lock key to take, as for `migrate apply`.
        #[arg(long, value_enum, conflicts_with_all = ["lock_name", "no_lock"])]
        lock_mode: Option<LockModeArg>,
        /// How long to wait for the lock: `500ms`, `10s` (default), `2m`; `0` tries once.
        #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
        lock_timeout: Option<u64>,
        /// Do not take the advisory lock.
        #[arg(long, conflicts_with_all = ["lock_name", "lock_timeout"])]
        no_lock: bool,
        /// Show what would change and change nothing.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        format: FormatArg,
    },
    /// List the migrations in version order: version and description, and with --url their status
    /// in that database (applied, pending, partial, changed), read from its revisions table without
    /// writing. Applied versions without a file are listed as missing.
    Ls {
        #[command(flatten)]
        dir: DirArg,
        /// Read this database's revisions table for each file's status (only the flag: `migrate ls`
        /// connects only when asked).
        #[arg(long)]
        url: Option<String>,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Print a migration file.
    Show {
        /// The file name, the version, or the start of exactly one file's version.
        migration: String,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Open a migration in $VISUAL, else $EDITOR, else vi (split on whitespace: `code -w` works;
    /// no shell), then update pgmig.sum. Needs a terminal; the directory must match pgmig.sum.
    Edit {
        /// The file name, the version, or the start of exactly one file's version.
        migration: String,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Delete a migration and update pgmig.sum. With a database (--url, or `url` in the config
    /// file), refuses a file its revisions table records unless --force.
    Rm {
        /// The file name, the version, or the start of exactly one file's version.
        migration: String,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        guard: GuardArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Move migrations after every other file with new versions (descriptions kept), then update
    /// pgmig.sum. After a merge in which both branches added files: keep the other branch's
    /// pgmig.sum, then rebase your own files. With a database (--url, or `url` in the config file),
    /// refuses a file its revisions table records unless --force.
    Rebase {
        /// The files to move: file names, versions, or unique version prefixes.
        #[arg(required = true)]
        migrations: Vec<String>,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        guard: GuardArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Check the files against the sum file and that no checkpoint is stale, and with --shadow
    /// replay them in order and compare each checkpoint with the replay; prints nothing on success.
    Validate {
        #[command(flatten)]
        dir: DirArg,
        /// Also replay every migration in order into this shadow database: `pgmem` (embedded) or
        /// the URL of an empty Postgres database. A `shadow` in the config file turns it on too.
        #[arg(long)]
        shadow: Option<String>,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Run migration tests: `.test.sql` files in which each test migrates an empty database to a
    /// version, adds data, migrates further and says what must be there.
    ///
    /// The format is that of `schema test`, and `-- pgmig:migrate <version>` (a version, a file name
    /// or `latest`) between statements applies the files up to and including that one as `migrate
    /// apply` does, with `tx_mode`, `before_sql`, `after_sql` and `revisions_schema` of the config
    /// file. The directory must match pgmig.sum. Exits 1 when a test fails.
    Test {
        /// `.test.sql` files, or directories holding them.
        #[arg(required = true, value_name = "PATH")]
        tests: Vec<PathBuf>,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        select: TestArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Lint the migration files: replay them in the shadow database and run the lint rules
    /// over the semantic change each statement makes. Findings print as
    /// `file:line:col: level [rule]: message` (text), one JSON document, or GitHub
    /// annotations (`--format github`). Rule levels and `force` come from `[lint.rules]` in
    /// the config file; `-- pgmig:nolint [rule...]` on a file or a statement suppresses a
    /// rule there unless it is forced. Exits 1 when an error-level finding is reported.
    Lint {
        /// The migration directory (config: `[migrations] dir`).
        #[arg(conflicts_with = "dir")]
        path: Option<PathBuf>,
        #[command(flatten)]
        dir: DirArg,
        #[command(flatten)]
        shadow: ShadowArg,
        /// Lint only the last N migration files; earlier files are replayed only.
        #[arg(long, value_name = "N")]
        last: Option<usize>,
        /// Compare the migration directory with this git ref (branch, tag or commit): lint only
        /// migration files that are not in that commit, and report `history/non-linear` for new
        /// files that sort before an already-merged migration and for edits to already-merged
        /// files. Errors when the directory is not in a git repository or the ref is unknown.
        #[arg(long, value_name = "REF", conflicts_with = "last")]
        git_base: Option<String>,
        #[command(flatten)]
        format: LintFormatArg,
    },
}

#[derive(clap::Args)]
struct GuardArgs {
    /// Check this database's revisions table (read only) for the files first (config: `url`).
    #[arg(long)]
    url: Option<String>,
    /// Go ahead even when the database records the file.
    #[arg(long)]
    force: bool,
}

impl GuardArgs {
    fn guard(self, s: &Settings) -> pgmig::Guard {
        pgmig::Guard {
            target: self.url.or_else(|| s.url.clone()),
            force: self.force,
            revisions_schema: s.migrations_revisions_schema.clone().unwrap_or_else(|| pgmig::revisions::DEFAULT_SCHEMA.to_owned()),
        }
    }
}

/// `--edit` needs a terminal for the editor, and text output: refused (usage error, exit 2) before
/// any work otherwise.
fn check_edit(format: Format) -> anyhow::Result<()> {
    if format == Format::Json {
        return Err(ApiError::usage("--edit opens an editor, which --format json never does; drop one of them").into());
    }
    if !std::io::stdin().is_terminal() {
        return Err(ApiError::usage("stdin is not a terminal, so pgmig cannot run an editor for --edit").into());
    }
    Ok(())
}

/// The editor of `migrate edit` and `--edit`: $VISUAL, else $EDITOR, else `vi`, split on whitespace.
fn editor() -> Vec<String> {
    let var = |k| std::env::var(k).ok().filter(|v: &String| !v.trim().is_empty());
    let cmd = var("VISUAL").or_else(|| var("EDITOR")).unwrap_or_else(|| "vi".to_owned());
    cmd.split_whitespace().map(str::to_owned).collect()
}

#[derive(Clone, Copy, ValueEnum)]
enum TxModeArg {
    File,
    All,
    None,
}

#[derive(Clone, Copy, ValueEnum)]
enum DiagramSyntaxArg {
    Mermaid,
    Graphviz,
}

#[derive(Clone, Copy, ValueEnum)]
enum ExecOrderArg {
    Linear,
    LinearSkip,
    NonLinear,
}

#[derive(Clone, Copy, ValueEnum)]
enum LockModeArg {
    Pgmig,
    #[value(name = "golang-migrate")]
    GolangMigrate,
}

#[derive(Clone, Copy, ValueEnum)]
enum ImportLayoutArg {
    #[value(name = "golang-migrate")]
    GolangMigrate,
    #[value(name = "prefixed")]
    Prefixed,
}

fn parse_duration(s: &str) -> Result<u64, String> {
    pgmig::config::parse_duration_ms(s).ok_or_else(|| "expected a duration such as 500ms, 10s or 2m".to_owned())
}

#[derive(clap::Args)]
struct DirArg {
    /// The migration directory, or a remote one for commands that only read it (config: `[migrations] dir`).
    #[arg(long)]
    dir: Option<PathBuf>,
}

#[derive(Subcommand)]
enum SchemaCommand {
    /// Print the SQL that turns one state into another.
    Diff {
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL. Repeat it to merge several, in order (no database).
        #[arg(long, value_name = "SOURCE")]
        from: Vec<String>,
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL. Repeat it to merge several, in order (no database).
        #[arg(long, value_name = "SOURCE")]
        to: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        skip: PolicyArg,
        #[command(flatten)]
        format: FormatArg,
        /// Exit with status 3 when there are changes (skipped ones do not count).
        #[arg(long)]
        exit_code: bool,
    },
    /// Print SQL that recreates a state's schema in a new database.
    Inspect {
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL (config: `to`). Several are merged, in order (no
        /// database).
        source: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Print the fingerprint of a state's schema: `h1:<base64 SHA-256>` of its managed objects, the
    /// same for a database and for SQL or migrations describing the same schema.
    Fingerprint {
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL (config: `to`). Several are merged, in order (no
        /// database).
        source: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Print statistics of a state's schema in OpenMetrics format: how many objects of each kind it has
    /// and, for a database, the size of each table and index. The database is only read.
    Stats {
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL (config: `to`). Several are merged, in order (no
        /// database).
        source: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Print an entity-relationship diagram of a state's tables and foreign keys, as Mermaid or
    /// Graphviz text.
    Diagram {
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL (config: `to`). Several are merged, in order (no
        /// database).
        source: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        /// The language of the diagram.
        #[arg(long, value_enum, default_value = "mermaid")]
        syntax: DiagramSyntaxArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Plan what `schema apply` would do and save it as a plan file: the SQL, and the fingerprints
    /// of the database it was planned for and of the desired state. `schema apply --plan` runs the
    /// file only if the database still has that fingerprint, so the SQL that was reviewed is the SQL
    /// that runs. The database is only read. Prints the file to stdout without --out.
    Plan {
        /// The database to plan for.
        #[arg(long)]
        url: Option<String>,
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL. Repeat it to merge several, in order (no database).
        #[arg(long, value_name = "SOURCE")]
        to: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        skip: PolicyArg,
        #[command(flatten)]
        verify: VerifyArg,
        /// Write the plan file here instead of printing it.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Change a live database to match a desired state: show the plan, ask, execute.
    Apply {
        /// The database to change.
        #[arg(long)]
        url: Option<String>,
        /// SQL file, directory of SQL files, migration directory, database URL, or
        /// `exec:<command>` whose output is SQL. Repeat it to merge several, in order (no database).
        #[arg(long, value_name = "SOURCE")]
        to: Vec<String>,
        /// Run a plan file written by `schema plan` instead of planning: refused, with nothing
        /// applied, when the database's managed schema is no longer the one the file was planned
        /// for. The file carries its own filters, schema mode and policy, so none of those flags,
        /// nor --to, --edit or --verify, can be given. Between the check and the first statement
        /// the database is not locked.
        #[arg(
            long,
            value_name = "FILE",
            conflicts_with_all = ["to", "shadow", "include", "exclude", "schema", "skip", "concurrent_indexes", "no_concurrent_indexes", "if_exists", "no_if_exists", "cascade", "no_cascade", "not_valid_constraints", "no_not_valid_constraints", "set_not_null_via_check", "no_set_not_null_via_check", "edit", "verify", "no_verify"]
        )]
        plan: Option<PathBuf>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        skip: PolicyArg,
        /// Print the plan and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Apply without asking. Required when stdin is not a terminal.
        #[arg(long)]
        auto_approve: bool,
        /// Open the plan in $VISUAL, else $EDITOR, else vi (split on whitespace; no shell) before
        /// showing and applying it: what you save is what runs (a `-- pgmig:commit` line marks one commit point), with no new diff. Needs a terminal; not with
        /// --format json.
        #[arg(long)]
        edit: bool,
        #[command(flatten)]
        verify: VerifyArg,
        #[command(flatten)]
        format: FormatArg,
        /// With --dry-run, exit with status 3 when there are changes.
        #[arg(long, requires = "dry_run")]
        exit_code: bool,
    },
    /// Drop every managed object in a database, leaving it as a new database holds it: for local
    /// development. Shows the plan and asks for the database name to be typed. `public` stays (with
    /// its standard comment), and so do the revisions schema, unmanaged objects and the managed
    /// objects they need (reported as kept); extensions are not touched.
    Clean {
        /// The database to clean.
        #[arg(long)]
        url: Option<String>,
        #[command(flatten)]
        scope: ScopeArgs,
        /// Print the plan and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Clean without asking. Required when stdin is not a terminal.
        #[arg(long)]
        auto_approve: bool,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Lint the desired state itself: load it into the shadow database and run the schema rules
    /// (`schema/missing-primary-key`, `schema/unindexed-foreign-key` and `naming/*`) over the
    /// schema it describes. A finding points at the statement that created the object, and prints
    /// as `migrate lint`'s do. Rule levels and `force` come from `[lint.rules]` in the config file;
    /// `-- pgmig:nolint [rule...]` on that file or statement suppresses a rule there unless it is
    /// forced. Exits 1 when an error-level finding is reported.
    Lint {
        /// SQL file, directory of SQL files, migration directory, or `exec:<command>` whose output
        /// is SQL (config: `to`). Several are merged, in order.
        source: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        scope: ScopeArgs,
        #[command(flatten)]
        format: LintFormatArg,
    },
    /// Load SQL files into the shadow database and report errors; prints nothing on success.
    Validate {
        /// SQL file, directory of SQL files, migration directory, or `exec:<command>` whose output
        /// is SQL (config: `to`). Several are merged, in order.
        source: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Run schema tests: `.test.sql` files whose tests each run in a fresh copy of the desired state.
    ///
    /// `-- pgmig:test <name>` starts a test; statements before the first one run in every test. A
    /// statement must not fail, and a line above it can say more: `-- pgmig:expect true`, `--
    /// pgmig:expect error [SQLSTATE] [text]`, `-- pgmig:expect row <value> | ...` (one line for each
    /// row) or `-- pgmig:expect no rows`. `-- pgmig:case <name>: <key>=<value> ...` lines under the
    /// `test` line run it once for each, with `${key}` replaced. Exits 1 when a test fails.
    Test {
        /// `.test.sql` files, or directories holding them.
        #[arg(required = true, value_name = "PATH")]
        tests: Vec<PathBuf>,
        /// The desired state: SQL file, directory of SQL files (its `.test.sql` files are left out),
        /// migration directory, or `exec:<command>` whose output is SQL (config: `to`). Repeat it to
        /// merge several, in order.
        #[arg(long, value_name = "SOURCE")]
        to: Vec<String>,
        #[command(flatten)]
        shadow: ShadowArg,
        #[command(flatten)]
        select: TestArgs,
        #[command(flatten)]
        format: FormatArg,
    },
    /// Rewrite SQL files in a canonical format, and print the files that changed. Only whitespace and
    /// the case of keywords change, so the schema stays the same; no database is used.
    Fmt {
        /// SQL file or directory of SQL files, with the files they import (config: `to`).
        source: Vec<String>,
        /// Write nothing: print the files that are not formatted, and exit with status 3 when there
        /// are any.
        #[arg(long)]
        check: bool,
        #[command(flatten)]
        format: FormatArg,
    },
}

#[derive(clap::Args)]
struct TestArgs {
    /// Run only the tests whose name, `<test>` or `<test>/<case>`, this regular expression matches
    /// (anywhere in it: use `^` and `$` for the whole name). It is an error when none does.
    #[arg(long, value_name = "REGEX")]
    run: Option<String>,
    /// How many tests run at a time (default: the number of CPUs).
    #[arg(long, value_name = "N")]
    parallel: Option<usize>,
}

impl TestArgs {
    fn options(self) -> pgmig::SqlTestOptions {
        pgmig::SqlTestOptions { run: self.run, parallel: self.parallel }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Text,
    Json,
}

#[derive(clap::Args)]
struct FormatArg {
    /// Output format: `text` (the default), or `json` (one JSON document on stdout; errors too).
    #[arg(long, value_enum)]
    format: Option<Format>,
}

/// `migrate lint` and `schema lint` also print GitHub workflow annotations.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum LintFormat {
    Text,
    Json,
    Github,
}

#[derive(clap::Args)]
struct LintFormatArg {
    /// Output format: `text` (the default), `json` (one JSON document on stdout), or
    /// `github` (one `::error`/`::warning` annotation per finding on stdout).
    #[arg(long, value_enum)]
    format: Option<LintFormat>,
}

#[derive(clap::Args)]
struct ShadowArg {
    /// Where SQL files are executed: `pgmem` (embedded, the default) or the URL of an empty Postgres
    /// database.
    #[arg(long)]
    shadow: Option<String>,
}

impl ShadowArg {
    fn spec(self, settings: &Settings) -> ShadowSpec {
        ShadowSpec::parse(self.shadow.as_deref().or(settings.shadow.as_deref()).unwrap_or("pgmem"))
    }
}

#[derive(clap::Args)]
struct ScopeArgs {
    /// Manage only objects matching this pattern (repeatable): `[kind:]schema[.object[.column]]`,
    /// kind one of schema, table, enum, domain, composite, sequence, view, materialized_view,
    /// function or procedure; `*` and `?` match unquoted names.
    #[arg(long, value_name = "PATTERN")]
    include: Vec<String>,
    /// Leave objects matching this pattern alone (repeatable; same syntax as --include).
    #[arg(long, value_name = "PATTERN")]
    exclude: Vec<String>,
    /// Manage only this schema's objects (not the schema itself). `inspect` and `diff` print their
    /// names unqualified; `apply` always prints and runs schema-qualified SQL.
    #[arg(long, value_name = "NAME")]
    schema: Option<String>,
}

impl ScopeArgs {
    /// The flags, or where none are given, the config file's values (a flag replaces the whole list).
    fn options(self, settings: &Settings) -> anyhow::Result<Options> {
        let list = |flags: Vec<String>, config: &Option<Vec<String>>| {
            if flags.is_empty() { config.clone().unwrap_or_default() } else { flags }
        };
        let include = list(self.include, &settings.include);
        let exclude = list(self.exclude, &settings.exclude);
        Ok(Options {
            filter: Filter::parse(&include, &exclude).map_err(ApiError::from)?,
            schema: self.schema.or_else(|| settings.schema.clone()),
            revisions_schema: revisions_schema(settings),
            skip: Vec::new(),
            concurrent_indexes: false,
            if_exists: false,
            cascade: false,
            not_valid_constraints: false,
            set_not_null_via_check: false,
        })
    }
}

/// The diff policy: what plans leave out (`--skip`) how they build indexes, and `IF EXISTS` and `CASCADE`.
#[derive(clap::Args)]
struct PolicyArg {
    /// Never plan this kind of change (repeatable): one of the `kind` names of the JSON changes,
    /// such as drop_table, drop_column, drop_schema, drop_constraint, drop_default. A change that
    /// needs a skipped one is skipped too. Skipped changes are reported on stderr (in JSON:
    /// `skipped`) and found again by every later diff (config: `[diff] skip`).
    #[arg(long, value_name = "KIND", value_parser = parse_kind)]
    skip: Vec<ChangeKind>,
    /// Create and drop indexes CONCURRENTLY, so writes to the table are not blocked. Postgres
    /// refuses these statements in a transaction, so each runs on its own outside one: `schema
    /// apply` commits the statements before it first, and `migrate diff` writes one file per such
    /// statement (`-- pgmig:txmode none`) and cannot be combined with --edit. A failed build leaves
    /// an INVALID index to drop (DROP INDEX CONCURRENTLY). A primary key or unique constraint is
    /// added by building its index that way and then attaching it (ADD CONSTRAINT ... USING
    /// INDEX). Indexes and keys on tables the plan creates or drops, and on partitioned tables,
    /// keep the plain statement (config: `[diff] concurrent_indexes`).
    #[arg(long, overrides_with = "no_concurrent_indexes")]
    concurrent_indexes: bool,
    /// Plain CREATE INDEX and DROP INDEX, whatever `[diff] concurrent_indexes` says.
    #[arg(long)]
    no_concurrent_indexes: bool,
    /// Write IF NOT EXISTS on the statements that create a schema, table, sequence, index or column
    /// and IF EXISTS on the ones that drop a schema, table, sequence, index, type, domain, function,
    /// procedure, column, constraint or composite type attribute, so a plan that was partly applied
    /// can run again.
    /// Postgres has no IF NOT EXISTS for CREATE TYPE, CREATE DOMAIN or ADD CONSTRAINT: those stay
    /// as they are (config: `[diff] if_exists`).
    #[arg(long, overrides_with = "no_if_exists")]
    if_exists: bool,
    /// No IF [NOT] EXISTS, whatever `[diff] if_exists` says.
    #[arg(long)]
    no_if_exists: bool,
    /// Write CASCADE on the statements that drop a schema, table, sequence, index, type, domain,
    /// function, procedure, column or constraint. WARNING: Postgres then also drops everything that
    /// depends on the object, such as views and objects pgmig does not manage, or objects --include,
    /// --exclude and --skip leave out, and the plan does not list them. Not written on DROP INDEX
    /// CONCURRENTLY, which has no CASCADE. Off by default (config: `[diff] cascade`).
    #[arg(long, overrides_with = "no_cascade")]
    cascade: bool,
    /// No CASCADE, whatever `[diff] cascade` says.
    #[arg(long)]
    no_cascade: bool,
    /// Add CHECK and FOREIGN KEY constraints to tables that already exist as NOT VALID, then
    /// VALIDATE CONSTRAINT, so the validation scan does not block writes to the table. Both
    /// statements run in a transaction with the rest of the plan. Constraints that are NOT VALID
    /// in the desired state, primary keys, uniques and exclusions, constraints on partitioned
    /// tables, and constraints on tables the plan creates or drops keep the plain statement.
    #[arg(long, overrides_with = "no_not_valid_constraints")]
    not_valid_constraints: bool,
    /// Plain ADD CONSTRAINT, whatever --not-valid-constraints says.
    #[arg(long)]
    no_not_valid_constraints: bool,
    /// Set NOT NULL on a column of an existing table via a validated temporary CHECK constraint
    /// (add it NOT VALID, validate it — the scan that asserts no NULLs, without the exclusive
    /// lock — then SET NOT NULL, then drop the check), so large tables are not scanned under an
    /// exclusive lock. The whole sequence runs in a transaction. Tables the plan creates or
    /// drops, and a partition's own column, keep the plain SET NOT NULL.
    #[arg(long, overrides_with = "no_set_not_null_via_check")]
    set_not_null_via_check: bool,
    /// Plain SET NOT NULL, whatever --set-not-null-via-check says.
    #[arg(long)]
    no_set_not_null_via_check: bool,
}

fn parse_kind(s: &str) -> Result<ChangeKind, String> {
    s.parse().map_err(|e: pgmig::UnknownKind| e.to_string())
}

impl PolicyArg {
    /// `options` with the policy: the flags, or where none are given, `[diff] skip` (checked when
    /// the file was read), `[diff] concurrent_indexes`, `[diff] if_exists` and `[diff] cascade`.
    fn add_to(self, mut options: Options, settings: &Settings) -> anyhow::Result<Options> {
        options.skip = if self.skip.is_empty() {
            let names = settings.diff_skip.iter().flatten();
            names.map(|n| n.parse().map_err(|e: pgmig::UnknownKind| ApiError::usage(e.to_string()))).collect::<Result<_, _>>()?
        } else {
            self.skip
        };
        options.concurrent_indexes = match (self.concurrent_indexes, self.no_concurrent_indexes) {
            (true, _) => true,
            (_, true) => false,
            _ => settings.diff_concurrent_indexes.unwrap_or(false),
        };
        options.if_exists = match (self.if_exists, self.no_if_exists) {
            (true, _) => true,
            (_, true) => false,
            _ => settings.diff_if_exists.unwrap_or(false),
        };
        options.cascade = match (self.cascade, self.no_cascade) {
            (true, _) => true,
            (_, true) => false,
            _ => settings.diff_cascade.unwrap_or(false),
        };
        // No `[diff]` config keys for these two (yet): the flags alone turn them on, and the
        // --no- forms turn them back off.
        options.not_valid_constraints = matches!((self.not_valid_constraints, self.no_not_valid_constraints), (true, _));
        options.set_not_null_via_check = matches!((self.set_not_null_via_check, self.no_set_not_null_via_check), (true, _));
        Ok(options)
    }
}

#[derive(clap::Args)]
struct VerifyArg {
    /// Check the plan first (with --edit, as edited): apply it in the shadow database to a copy of
    /// the current state and compare the result with the desired state (changes --skip leaves out
    /// may remain). A failure stops before the target is changed or a migration written (config:
    /// `[diff] verify`). The copy is schema only, with no rows: failures that depend on data (SET NOT
    /// NULL over NULLs, a unique index over duplicates, a USING cast) are not caught. `migrate diff`
    /// replays the directory; `schema apply` rebuilds the copy from what pgmig models (tables, types,
    /// sequences, constraints, indexes, views, functions, procedures, comments), without objects
    /// pgmig does not model.
    /// Statements outside any schema (CREATE ROLE, ALTER SYSTEM, ...) in an edited plan or a
    /// migration really run, on the shadow's server.
    #[arg(long, overrides_with = "no_verify")]
    verify: bool,
    /// Do not check the plan, whatever `[diff] verify` says.
    #[arg(long)]
    no_verify: bool,
}

impl VerifyArg {
    /// The flags, or where neither is given, `[diff] verify`.
    fn on(self, settings: &Settings) -> bool {
        match (self.verify, self.no_verify) {
            (true, _) => true,
            (_, true) => false,
            _ => settings.diff_verify.unwrap_or(false),
        }
    }
}

/// One notice per skipped change, on stderr.
fn print_skipped(skipped: &[Skipped]) {
    for s in skipped {
        eprintln!("skipped {s}");
    }
}

/// Notes on rename hints, on stderr: a warning for each hint that did not apply, and for each drop
/// and add that look like a rename the hint to write. Nothing is renamed without a hint.
fn print_hints(suggestions: &[Suggestion], unused: &[UnusedHint]) {
    for u in unused {
        eprintln!("warning: {u}");
    }
    for s in suggestions {
        eprintln!("note: {}; add `{}` to the desired state", s.message, s.directive);
    }
}

/// On stderr: views that could not be compared, and column orders that differ (Postgres cannot reorder
/// columns, so no change is planned).
fn print_warnings(warnings: &[ColumnOrderWarning], uncompared: &[UncomparedView]) {
    for v in uncompared {
        eprintln!("warning: {v}");
    }
    for w in warnings {
        eprintln!("warning: {w}");
    }
}

/// `[migrations] revisions_schema`, or the default.
fn revisions_schema(s: &Settings) -> String {
    s.migrations_revisions_schema.clone().unwrap_or_else(|| pgmig::revisions::DEFAULT_SCHEMA.to_owned())
}

/// The rules of `[policy.rules]` in force.
fn statement_policy(s: &Settings) -> StatementPolicy {
    let rules = s.policy_rules.iter().flatten().filter_map(|(name, rule)| Some((name.clone(), rule.clone()?)));
    StatementPolicy { rules: rules.collect() }
}

/// The database a command connects to (--url, else `url` in the config file), and how to show it.
fn target(url: Option<String>, loaded: &Loaded) -> anyhow::Result<(String, Target)> {
    let source = match &url {
        Some(_) => "--url".to_owned(),
        None => loaded.url_source.clone().unwrap_or_else(|| "`url` in the config file".to_owned()),
    };
    let target = need(url, loaded.settings.url.clone(), "--url", "url")?;
    let shown = Target { display: pgmig::config::redact(&target), source };
    Ok((target, shown))
}

/// A value that must be given: the flag, else the config file's key; a usage error (exit 2) names both.
fn need<T>(flag: Option<T>, config: Option<T>, name: &str, key: &str) -> anyhow::Result<T> {
    match flag.or(config) {
        Some(v) => Ok(v),
        None => Err(ApiError::usage(format!("missing {name}: pass it, or set `{key}` in pgmig.toml (see --config, --env)")).into()),
    }
}

/// The state a command reads: the sources given on the command line, else the config file's; several
/// are merged.
fn sources(given: Vec<String>, config: &Option<Vec<String>>, name: &str, key: &str) -> anyhow::Result<Source> {
    let given = Some(given).filter(|g| !g.is_empty());
    Ok(Source::parse_all(&need(given, config.clone(), name, key)?))
}

/// The settings in use, and where their `url` came from (`env.prod.url in pgmig.toml`).
#[derive(Default)]
struct Loaded {
    settings: Settings,
    url_source: Option<String>,
    /// The file itself and the `--var` values, for the environments of a rollout.
    config: Option<(Config, Vars)>,
}

/// The settings from the config file (--config, or ./pgmig.toml when there is one) for --env.
fn load_settings(cli: &Cli) -> anyhow::Result<Loaded> {
    let vars = Vars::from_args(&cli.vars).map_err(ApiError::from)?;
    match Config::discover(cli.config.as_deref(), Path::new("")).map_err(ApiError::from)? {
        // A rollout reads the settings of each of its environments itself (`rollout_stages`). Of the top
        // level alone it uses `format`; a value there that every environment replaces need not resolve.
        Some(config) if matches!(cli.command, Command::Migrate(MigrateCommand::Apply { rollout: true, .. })) => {
            let top = Settings { format: config.top.format.clone(), ..Settings::default() };
            let settings = Config { top, ..config.clone() }.resolve(None, &vars).map_err(ApiError::from)?;
            Ok(Loaded { settings, url_source: None, config: Some((config, vars)) })
        }
        Some(config) => Ok(Loaded {
            settings: config.resolve(cli.env.as_deref(), &vars).map_err(ApiError::from)?,
            url_source: config.url_key(cli.env.as_deref()).map(|key| format!("`{key}` in {}", config.path.display())),
            config: Some((config, vars)),
        }),
        None if cli.env.is_some() => Err(ApiError::usage(format!(
            "--env needs a config file: there is no {} in the current directory (pass --config)",
            pgmig::config::FILE_NAME
        ))
        .into()),
        None => Ok(Loaded::default()),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // The language server loads the config file itself, after the editor named the directory.
    if let Command::Lsp(args) = &cli.command {
        return lsp::serve(&cli, args).unwrap_or_else(|e| {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        });
    }
    // `config validate` reports the file's problems itself, so it does not load it first.
    let loaded = if matches!(cli.command, Command::Config(_)) { Ok(Loaded::default()) } else { load_settings(&cli) };
    let config_format = loaded.as_ref().ok().and_then(|l| match l.settings.format.as_deref() {
        Some("json") => Some(Format::Json),
        Some("text") => Some(Format::Text),
        _ => None,
    });
    let format = cli.format_flag().or(config_format).unwrap_or(Format::Text);
    match loaded.and_then(|loaded| run(cli, &loaded, format)) {
        Ok(code) => code,
        Err(e) => {
            // A usage error found after parsing (no approval in a non-interactive shell) exits 2,
            // like the usage errors clap reports.
            let usage = e.downcast_ref::<ApiError>().is_some_and(|a| a.code == api::ErrorCode::Usage);
            if format == Format::Json {
                let err = match e.downcast::<ApiError>() {
                    Ok(err) => err,
                    Err(e) => ApiError::usage(e.to_string()),
                };
                match serde_json::to_string_pretty(&err) {
                    Ok(json) => println!("{json}"),
                    Err(e) => eprintln!("error: {e}"),
                }
            } else {
                // Library errors already include their cause in their message; `{e:#}` would repeat it.
                eprintln!("error: {e}");
            }
            if usage { ExitCode::from(2) } else { ExitCode::FAILURE }
        }
    }
}

impl Cli {
    fn format_flag(&self) -> Option<Format> {
        match &self.command {
            Command::Schema(
                SchemaCommand::Diff { format, .. }
                | SchemaCommand::Inspect { format, .. }
                | SchemaCommand::Fingerprint { format, .. }
                | SchemaCommand::Stats { format, .. }
                | SchemaCommand::Diagram { format, .. }
                | SchemaCommand::Plan { format, .. }
                | SchemaCommand::Apply { format, .. }
                | SchemaCommand::Clean { format, .. }
                | SchemaCommand::Validate { format, .. }
                | SchemaCommand::Test { format, .. }
                | SchemaCommand::Fmt { format, .. },
            )
            | Command::Migrate(
                MigrateCommand::Hash { format, .. }
                | MigrateCommand::Diff { format, .. }
                | MigrateCommand::New { format, .. }
                | MigrateCommand::Import { format, .. }
                | MigrateCommand::Baseline { format, .. }
                | MigrateCommand::Checkpoint { format, .. }
                | MigrateCommand::Apply { format, .. }
                | MigrateCommand::Status { format, .. }
                | MigrateCommand::Set { format, .. }
                | MigrateCommand::Down { format, .. }
                | MigrateCommand::Ls { format, .. }
                | MigrateCommand::Show { format, .. }
                | MigrateCommand::Edit { format, .. }
                | MigrateCommand::Rm { format, .. }
                | MigrateCommand::Rebase { format, .. }
                | MigrateCommand::Validate { format, .. }
                | MigrateCommand::Test { format, .. },
            )
            | Command::Drift(DriftCommand::Check { format, .. })
            | Command::Config(ConfigCommand::Validate { format }) => format.format,
            // Only lint's json is the shared json (its errors print as JSON too); github
            // annotations and text both report failures as text.
            Command::Migrate(MigrateCommand::Lint { format, .. }) | Command::Schema(SchemaCommand::Lint { format, .. }) => {
                match format.format {
                    Some(LintFormat::Json) => Some(Format::Json),
                    Some(_) => Some(Format::Text),
                    None => None,
                }
            }
            Command::Lsp(_) => None,
        }
    }
}

fn print_json<T: Serialize>(value: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Status 3: `--exit-code` and a plan with statements, or `schema fmt --check` and a file to format.
const CHANGES: u8 = 3;

/// Builds each command's request from the flags and the config file's settings, calls the library
/// and prints the response in `format`.
fn run(cli: Cli, loaded: &Loaded, format: Format) -> anyhow::Result<ExitCode> {
    let settings = &loaded.settings;
    let command = match cli.command {
        Command::Schema(command) => command,
        Command::Migrate(MigrateCommand::Apply {
            n,
            url,
            dir,
            tx_mode,
            exec_order,
            lock_name,
            lock_mode,
            lock_timeout,
            no_lock,
            before_sql,
            after_sql,
            baseline,
            allow_dirty,
            no_checkpoint,
            rollout,
            dry_run,
            format: _,
        }) => {
            // The request for the database `target`, under the settings `s`.
            let request = |target: String, s: &Settings| -> anyhow::Result<api::MigrateApplyRequest> {
                // Values in the config file were checked when it was read.
                let tx_mode = match tx_mode {
                    Some(TxModeArg::File) => pgmig::TxMode::File,
                    Some(TxModeArg::All) => pgmig::TxMode::All,
                    Some(TxModeArg::None) => pgmig::TxMode::None,
                    None => s.migrations_tx_mode.as_deref().and_then(pgmig::TxMode::parse).unwrap_or_default(),
                };
                let exec_order = match exec_order {
                    Some(ExecOrderArg::Linear) => pgmig::ExecOrder::Linear,
                    Some(ExecOrderArg::LinearSkip) => pgmig::ExecOrder::LinearSkip,
                    Some(ExecOrderArg::NonLinear) => pgmig::ExecOrder::NonLinear,
                    None => s.migrations_exec_order.as_deref().and_then(pgmig::ExecOrder::parse).unwrap_or_default(),
                };
                let lock_timeout_ms = lock_timeout
                    .or_else(|| s.migrations_lock_timeout.as_deref().and_then(pgmig::config::parse_duration_ms))
                    .unwrap_or(pgmig::migrate_apply::DEFAULT_LOCK_TIMEOUT_MS);
                let lock_mode = match lock_mode {
                    Some(LockModeArg::Pgmig) => pgmig::LockMode::Pgmig,
                    Some(LockModeArg::GolangMigrate) => pgmig::LockMode::GolangMigrate,
                    None => s.migrations_lock_mode.as_deref().and_then(pgmig::LockMode::parse).unwrap_or_default(),
                };
                Ok(api::MigrateApplyRequest {
                    target,
                    dir: need(dir.dir.clone(), s.migrations_dir.clone().map(PathBuf::from), "--dir", "migrations.dir")?,
                    options: pgmig::ApplyOptions {
                        tx_mode,
                        exec_order,
                        lock: !no_lock,
                        lock_name: lock_name.clone().or_else(|| s.migrations_lock_name.clone()),
                        lock_mode,
                        lock_timeout_ms,
                        before_sql: before_sql.clone().or_else(|| s.migrations_before_sql.clone()),
                        after_sql: after_sql.clone().or_else(|| s.migrations_after_sql.clone()),
                        limit: n,
                        dry_run,
                        revisions_schema: revisions_schema(s),
                        baseline: baseline.clone(),
                        allow_dirty,
                        checkpoints: !no_checkpoint,
                        policy: statement_policy(s),
                    },
                })
            };
            if rollout {
                return migrate_rollout(&rollout_stages(cli.env.as_deref(), loaded, &request)?, format);
            }
            let (target, shown) = target(url, loaded)?;
            return migrate_apply(&request(target, settings)?, &shown, format);
        }
        Command::Migrate(MigrateCommand::Status { url, dir, format: _, exit_code }) => {
            let (target, shown) = target(url, loaded)?;
            let req = api::MigrateStatusRequest {
                target,
                dir: need(dir.dir, settings.migrations_dir.clone().map(PathBuf::from), "--dir", "migrations.dir")?,
                revisions_schema: revisions_schema(settings),
            };
            return migrate_status(&req, &shown, format, exit_code);
        }
        Command::Migrate(MigrateCommand::Set {
            version,
            url,
            dir,
            force,
            lock_name,
            lock_mode,
            lock_timeout,
            no_lock,
            dry_run,
            format: _,
        }) => {
            let s = settings;
            let (target, shown) = target(url, loaded)?;
            let lock_mode = match lock_mode {
                Some(LockModeArg::Pgmig) => pgmig::LockMode::Pgmig,
                Some(LockModeArg::GolangMigrate) => pgmig::LockMode::GolangMigrate,
                None => s.migrations_lock_mode.as_deref().and_then(pgmig::LockMode::parse).unwrap_or_default(),
            };
            let req = api::MigrateSetRequest {
                target,
                dir: need(dir.dir, s.migrations_dir.clone().map(PathBuf::from), "--dir", "migrations.dir")?,
                version,
                options: pgmig::SetOptions {
                    force,
                    dry_run,
                    lock: !no_lock,
                    lock_name: lock_name.or_else(|| s.migrations_lock_name.clone()),
                    lock_mode,
                    lock_timeout_ms: lock_timeout
                        .or_else(|| s.migrations_lock_timeout.as_deref().and_then(pgmig::config::parse_duration_ms))
                        .unwrap_or(pgmig::migrate_apply::DEFAULT_LOCK_TIMEOUT_MS),
                    revisions_schema: revisions_schema(s),
                },
            };
            return migrate_set(&req, &shown, format);
        }
        Command::Migrate(MigrateCommand::Down {
            n,
            to,
            url,
            dir,
            shadow,
            scope,
            no_checks,
            allow_irreversible,
            allow_unmodelled,
            allow_drift,
            lock_name,
            lock_mode,
            lock_timeout,
            no_lock,
            dry_run,
            format: _,
        }) => {
            let s = settings;
            let (target, shown) = target(url, loaded)?;
            let lock_mode = match lock_mode {
                Some(LockModeArg::Pgmig) => pgmig::LockMode::Pgmig,
                Some(LockModeArg::GolangMigrate) => pgmig::LockMode::GolangMigrate,
                None => s.migrations_lock_mode.as_deref().and_then(pgmig::LockMode::parse).unwrap_or_default(),
            };
            let req = api::MigrateDownRequest {
                target,
                dir: need(dir.dir, s.migrations_dir.clone().map(PathBuf::from), "--dir", "migrations.dir")?,
                shadow: shadow.spec(s),
                options: scope.options(s)?,
                down: pgmig::DownOptions {
                    to: match to {
                        Some(version) => pgmig::DownTarget::Version(version),
                        None => pgmig::DownTarget::Steps(n.unwrap_or(1)),
                    },
                    dry_run,
                    no_checks,
                    allow_irreversible,
                    allow_unmodelled,
                    allow_drift,
                    lock: !no_lock,
                    lock_name: lock_name.or_else(|| s.migrations_lock_name.clone()),
                    lock_mode,
                    lock_timeout_ms: lock_timeout
                        .or_else(|| s.migrations_lock_timeout.as_deref().and_then(pgmig::config::parse_duration_ms))
                        .unwrap_or(pgmig::migrate_apply::DEFAULT_LOCK_TIMEOUT_MS),
                    policy: statement_policy(s),
                },
            };
            return migrate_down(&req, &shown, format);
        }
        Command::Migrate(command) => return migrate(command, settings, format),
        Command::Drift(DriftCommand::Check { url, dir, to, webhook, shadow, scope, skip, format: _ }) => {
            let s = settings;
            let webhook = webhook.or_else(|| s.drift_webhook.clone());
            // Before the check: a mistake in the URL should not wait for drift to show.
            let webhook = webhook.map(|url| DriftWebhook::parse(&url)).transpose().map_err(ApiError::from)?;
            let (target, shown) = target(url, loaded)?;
            // A flag wins; then `[migrations] dir`, then `to`.
            let (dir, to) = match (dir, Some(to).filter(|to| !to.is_empty())) {
                (None, None) => match (&s.migrations_dir, &s.to) {
                    (Some(d), _) => (Some(PathBuf::from(d)), None),
                    (None, Some(t)) => (None, Some(t.clone())),
                    (None, None) => {
                        return Err(ApiError::usage(
                            "missing --dir or --to: pass one, or set `[migrations] dir` or `to` in pgmig.toml (see --config, --env)",
                        )
                        .into());
                    }
                },
                given => given,
            };
            let req = api::DriftCheckRequest {
                target,
                dir,
                to: to.as_deref().map(Source::parse_all),
                shadow: shadow.spec(s),
                options: skip.add_to(scope.options(s)?, s)?,
            };
            return drift_check(&req, &shown, webhook.as_ref(), format);
        }
        Command::Config(ConfigCommand::Validate { .. }) => {
            let req = api::ConfigValidateRequest {
                path: cli.config.unwrap_or_else(|| PathBuf::from(pgmig::config::FILE_NAME)),
                env: cli.env,
                vars: pgmig::config::parse_vars(&cli.vars).map_err(ApiError::from)?,
            };
            let res = api::config_validate(&req)?;
            match format {
                Format::Text => {
                    for d in &res.diagnostics {
                        eprintln!("error: {d}");
                    }
                }
                Format::Json => print_json(&res)?,
            }
            return Ok(if res.is_valid() { ExitCode::SUCCESS } else { ExitCode::FAILURE });
        }
        Command::Lsp(_) => unreachable!("lsp is run by `main`"),
    };
    let s = settings;
    match command {
        SchemaCommand::Plan { url, to, shadow, scope, skip, verify, out, format: _ } => {
            let (target, shown) = target(url, loaded)?;
            let req = api::SchemaPlanRequest {
                target,
                desired: sources(to, &s.to, "--to", "to")?,
                shadow: shadow.spec(s),
                options: skip.add_to(scope.options(s)?, s)?,
                verify: verify.on(s),
            };
            return schema_plan(&req, &shown, out.as_deref(), format);
        }
        SchemaCommand::Apply { url, to, plan: Some(file), dry_run, auto_approve, format: _, exit_code, .. } => {
            debug_assert!(to.is_empty());
            let (target, shown) = target(url, loaded)?;
            let saved = pgmig::SavedPlan::read(&file).map_err(ApiError::from)?;
            return schema_apply_saved(
                api::ApplySavedRequest { target, plan: saved, policy: statement_policy(s) },
                &shown,
                dry_run,
                auto_approve,
                exit_code,
                format,
            );
        }
        SchemaCommand::Apply { url, to, plan: None, shadow, scope, skip, dry_run, auto_approve, edit, verify, format: _, exit_code } => {
            if edit {
                check_edit(format)?;
            }
            let source = match &url {
                Some(_) => "--url".to_owned(),
                None => loaded.url_source.clone().unwrap_or_else(|| "`url` in the config file".to_owned()),
            };
            let target = need(url, s.url.clone(), "--url", "url")?;
            let shown = Target { display: pgmig::config::redact(&target), source };
            let req = api::PlanApplyRequest {
                target,
                desired: sources(to, &s.to, "--to", "to")?,
                shadow: shadow.spec(s),
                options: skip.add_to(scope.options(s)?, s)?,
                verify: false,
            };
            let flags = ApplyFlags { dry_run, auto_approve, edit, verify: verify.on(s), exit_code, policy: statement_policy(s) };
            return schema_apply(req, &shown, flags, format);
        }
        SchemaCommand::Clean { url, scope, dry_run, auto_approve, format: _ } => {
            let (target, shown) = target(url, loaded)?;
            let req = api::CleanPlanRequest { target, options: scope.options(s)? };
            return schema_clean(req, statement_policy(s), &shown, dry_run, auto_approve, format);
        }
        SchemaCommand::Diff { from, to, shadow, scope, skip, format: _, exit_code } => {
            let req = api::DiffRequest {
                from: sources(from, &s.from, "--from", "from")?,
                to: sources(to, &s.to, "--to", "to")?,
                shadow: shadow.spec(s),
                options: skip.add_to(scope.options(s)?, s)?,
            };
            let res = api::schema_diff(&req)?;
            match format {
                Format::Text => {
                    print!("{}", res.plan.to_sql());
                    std::io::stdout().flush()?;
                    print_skipped(&res.skipped);
                    print_hints(&res.hints, &res.unused_hints);
                    print_warnings(&res.warnings, &res.uncompared_views);
                }
                Format::Json => print_json(&res)?,
            }
            if exit_code && !res.plan.is_empty() {
                return Ok(ExitCode::from(CHANGES));
            }
        }
        SchemaCommand::Validate { source, shadow, format: _ } => {
            let req = api::ValidateRequest { source: sources(source, &s.to, "SOURCE", "to")?, shadow: shadow.spec(s) };
            let res = api::schema_validate(&req)?;
            match format {
                Format::Text => {
                    for d in &res.diagnostics {
                        eprintln!("error: {d}");
                    }
                }
                Format::Json => print_json(&res)?,
            }
            if !res.is_valid() {
                return Ok(ExitCode::FAILURE);
            }
        }
        SchemaCommand::Test { tests, to, shadow, select, format: _ } => {
            let desired = sources(to, &s.to, "--to", "to")?;
            let req = api::SchemaTestRequest { desired, tests, shadow: shadow.spec(s), options: select.options() };
            return print_tests(&api::schema_test(&req)?, format);
        }
        SchemaCommand::Lint { source, shadow, scope, format: lf } => {
            let source = sources(source, &s.to, "SOURCE", "to")?;
            let report = schema_lint(&source, &shadow.spec(s), &scope.options(s)?, s)?;
            return print_report(&report, lf, format);
        }
        SchemaCommand::Fmt { source, check, format: _ } => {
            let res = api::schema_fmt(&api::FmtRequest { source: sources(source, &s.to, "SOURCE", "to")?, check })?;
            match format {
                Format::Text => res.changed().for_each(|path| println!("{}", path.display())),
                Format::Json => print_json(&res)?,
            }
            if check && res.changed().next().is_some() {
                return Ok(ExitCode::from(CHANGES));
            }
        }
        SchemaCommand::Inspect { source, shadow, scope, format: _ } => {
            let req =
                api::InspectRequest { source: sources(source, &s.to, "SOURCE", "to")?, shadow: shadow.spec(s), options: scope.options(s)? };
            let res = api::schema_inspect(&req)?;
            match format {
                Format::Text => print!("{}", res.plan.to_sql()),
                Format::Json => print_json(&res)?,
            }
        }
        SchemaCommand::Fingerprint { source, shadow, scope, format: _ } => {
            let req = api::FingerprintRequest {
                source: sources(source, &s.to, "SOURCE", "to")?,
                shadow: shadow.spec(s),
                options: scope.options(s)?,
            };
            let res = api::schema_fingerprint(&req)?;
            match format {
                Format::Text => println!("{}", res.fingerprint),
                Format::Json => print_json(&res)?,
            }
        }
        SchemaCommand::Stats { source, shadow, scope, format: _ } => {
            let source = sources(source, &s.to, "SOURCE", "to")?;
            let res = api::schema_stats(&api::StatsRequest { source, shadow: shadow.spec(s), options: scope.options(s)? })?;
            match format {
                Format::Text => print!("{}", res.openmetrics),
                Format::Json => print_json(&res)?,
            }
        }
        SchemaCommand::Diagram { source, shadow, scope, syntax, format: _ } => {
            let syntax = match syntax {
                DiagramSyntaxArg::Mermaid => pgmig::DiagramSyntax::Mermaid,
                DiagramSyntaxArg::Graphviz => pgmig::DiagramSyntax::Graphviz,
            };
            let source = sources(source, &s.to, "SOURCE", "to")?;
            let res = api::schema_diagram(&api::DiagramRequest { source, shadow: shadow.spec(s), options: scope.options(s)?, syntax })?;
            match format {
                Format::Text => print!("{}", res.diagram),
                Format::Json => print_json(&res)?,
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn migrate(command: MigrateCommand, s: &Settings, format: Format) -> anyhow::Result<ExitCode> {
    let dir = |d: DirArg| need(d.dir, s.migrations_dir.clone().map(PathBuf::from), "--dir", "migrations.dir");
    match command {
        MigrateCommand::Hash { dir: d, format: _ } => {
            let res = api::migrate_hash(&api::MigrateHashRequest { dir: dir(d)? })?;
            match format {
                Format::Text if res.written => {
                    let n = res.files.len();
                    eprintln!("wrote {} ({n} file{})", res.sum_file.display(), if n == 1 { "" } else { "s" });
                }
                Format::Text => eprintln!("{} is up to date", res.sum_file.display()),
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Diff { name, dir: d, to, shadow, scope, skip, edit, verify, format: _ } => {
            if edit {
                check_edit(format)?;
            }
            let req = api::MigrateDiffRequest {
                dir: dir(d)?,
                name,
                to: sources(to, &s.to, "--to", "to")?,
                shadow: shadow.spec(s),
                options: skip.add_to(scope.options(s)?, s)?,
                editor: edit.then(editor),
                verify: verify.on(s),
            };
            migrate_diff(&req, format)?;
        }
        MigrateCommand::Baseline { name, url, dir: d, scope, format: _ } => {
            let req = api::MigrateBaselineRequest {
                dir: dir(d)?,
                name,
                target: need(url, s.url.clone(), "--url", "url")?,
                options: scope.options(s)?,
            };
            let res = api::migrate_baseline(&req)?;
            match format {
                Format::Text => eprintln!(
                    "wrote {}; on that database, record it as applied with `pgmig migrate apply --baseline {}`",
                    res.file.display(),
                    res.version
                ),
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Test { tests, dir: d, shadow, select, format: _ } => {
            let req = api::MigrateTestRequest {
                dir: dir(d)?,
                tests,
                shadow: shadow.spec(s),
                apply: pgmig::ApplyOptions {
                    tx_mode: s.migrations_tx_mode.as_deref().and_then(pgmig::TxMode::parse).unwrap_or_default(),
                    before_sql: s.migrations_before_sql.clone(),
                    after_sql: s.migrations_after_sql.clone(),
                    revisions_schema: revisions_schema(s),
                    ..pgmig::ApplyOptions::default()
                },
                options: select.options(),
            };
            return print_tests(&api::migrate_test(&req)?, format);
        }
        MigrateCommand::Checkpoint { version, dir: d, shadow, format: _ } => {
            let res = api::migrate_checkpoint(&api::MigrateCheckpointRequest { dir: dir(d)?, version, shadow: shadow.spec(s) })?;
            match format {
                Format::Text => eprintln!(
                    "wrote {}; a new database starts from it instead of running {} migration{}",
                    res.file.display(),
                    res.covers.len(),
                    if res.covers.len() == 1 { "" } else { "s" }
                ),
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::New { name, dir: d, format: _ } => {
            let res = api::migrate_new(&api::MigrateNewRequest { dir: dir(d)?, name })?;
            match format {
                Format::Text => eprintln!("wrote {}", res.file.display()),
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Import { from, dir: d, dry_run, format: _ } => {
            migrate_import_command(from, dir(d)?, dry_run, format)?;
        }
        MigrateCommand::Ls { dir: d, url, format: _ } => {
            let req = api::MigrateLsRequest { dir: dir(d)?, target: url, revisions_schema: revisions_schema(s) };
            let res = api::migrate_ls(&req)?;
            match format {
                Format::Text => {
                    for f in &res.files {
                        match f.status {
                            Some(st) => println!("{:<8} {}  {}", st.as_str(), f.version, f.description),
                            None => println!("{}  {}", f.version, f.description),
                        }
                    }
                    for m in &res.missing {
                        println!("{:<8} {}  {}", "missing", m.version, m.description);
                    }
                    for c in &res.checkpoints {
                        match &c.stale {
                            Some(why) => eprintln!("warning: {}: stale checkpoint, not used: {why}", c.file),
                            None => eprintln!("checkpoint: {}", c.file),
                        }
                    }
                    if !res.missing.is_empty() {
                        let n = res.missing.len();
                        eprintln!("warning: {n} applied version{} without a file", if n == 1 { "" } else { "s" });
                    }
                }
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Show { migration, dir: d, format: _ } => {
            let res = api::migrate_show(&api::MigrateShowRequest { dir: dir(d)?, migration })?;
            match format {
                Format::Text => {
                    let mut out = std::io::stdout().lock();
                    out.write_all(res.sql.as_bytes())?;
                    out.flush()?;
                }
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Edit { migration, dir: d, format: _ } => {
            let dir = dir(d)?;
            if !std::io::stdin().is_terminal() {
                return Err(ApiError::usage(
                    "stdin is not a terminal, so pgmig cannot run an editor; edit the file, then run `pgmig migrate hash`",
                )
                .into());
            }
            let res = api::migrate_edit(&api::MigrateEditRequest { dir, migration, editor: editor() })?;
            match format {
                Format::Text if res.changed => eprintln!("updated {} for {}", res.sum_file.display(), res.file.display()),
                Format::Text => eprintln!("{} unchanged", res.file.display()),
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Rm { migration, dir: d, guard, format: _ } => {
            let res = api::migrate_rm(&api::MigrateRmRequest { dir: dir(d)?, migration, guard: guard.guard(s) })?;
            match format {
                Format::Text => {
                    eprintln!("removed {}", res.file.display());
                    if res.recorded {
                        eprintln!("warning: the database records version {}; `migrate apply` refuses until that row is fixed", res.version);
                    }
                }
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Rebase { migrations, dir: d, guard, format: _ } => {
            let res = api::migrate_rebase(&api::MigrateRebaseRequest { dir: dir(d)?, migrations, guard: guard.guard(s) })?;
            match format {
                Format::Text if res.moved.is_empty() => eprintln!("nothing to move: already after every other file"),
                Format::Text => {
                    for m in &res.moved {
                        eprintln!("moved {} -> {}", m.from.display(), m.to.display());
                    }
                }
                Format::Json => print_json(&res)?,
            }
        }
        MigrateCommand::Lint { path, dir: d, shadow, last, git_base, format: lf } => {
            let dir = need(path.or(d.dir), s.migrations_dir.clone().map(PathBuf::from), "DIR", "migrations.dir")?;
            let shadow = shadow.shadow.or_else(|| s.shadow.clone()).unwrap_or_else(|| "pgmem".to_owned());
            let options = pgmig_lint::Options { last, git_base };
            let migrations = pgmig::open_migrations(&dir)?;
            if options.git_base.is_some() && !dir.exists() {
                anyhow::bail!(pgmig::Error::Options("--git-base needs a migration directory on disk, in a git work tree".into()));
            }
            let report = pgmig_lint::lint_migrations(&migrations, &lint_config(s)?, &pgmig_lint::default_rules(), &shadow, &options)
                .map_err(lint_error)?;
            return print_report(&report, lf, format);
        }
        // Handled by `run`, which knows where `url` came from.
        MigrateCommand::Apply { .. } | MigrateCommand::Status { .. } | MigrateCommand::Set { .. } | MigrateCommand::Down { .. } => {
            unreachable!("migrate apply, status, set and down are run by `run`")
        }
        MigrateCommand::Validate { dir: d, shadow, format: _ } => {
            // The config file's `shadow` turns the replay on too.
            let shadow = shadow.or_else(|| s.shadow.clone());
            let req = api::MigrateValidateRequest { dir: dir(d)?, shadow: shadow.as_deref().map(ShadowSpec::parse) };
            let res = api::migrate_validate(&req)?;
            match format {
                Format::Text => {
                    for d in &res.diagnostics {
                        eprintln!("error: {d}");
                    }
                }
                Format::Json => print_json(&res)?,
            }
            if !res.is_valid() {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `migrate import`: the renames and sum file on stderr, or the response as JSON.
fn migrate_import_command(from: ImportLayoutArg, dir: PathBuf, dry_run: bool, format: Format) -> anyhow::Result<()> {
    let from = match from {
        ImportLayoutArg::GolangMigrate => pgmig::ImportLayout::GolangMigrate,
        ImportLayoutArg::Prefixed => pgmig::ImportLayout::Prefixed,
    };
    let res = api::migrate_import(&api::MigrateImportRequest { dir, from, dry_run })?;
    match format {
        Format::Json => print_json(&res)?,
        Format::Text if dry_run => {
            for r in &res.renamed {
                eprintln!("would rename {} -> {}", r.from.display(), r.to.display());
            }
            let n = res.renamed.len();
            eprintln!("would write {} ({n} file{})", res.sum_file.display(), if n == 1 { "" } else { "s" });
        }
        Format::Text => {
            for r in &res.renamed {
                eprintln!("renamed {} -> {}", r.from.display(), r.to.display());
            }
            let n = res.renamed.len();
            if res.sum_written {
                eprintln!("wrote {} ({n} file{})", res.sum_file.display(), if n == 1 { "" } else { "s" });
            } else {
                eprintln!("{} is up to date", res.sum_file.display());
            }
        }
    }
    Ok(())
}

/// Print a lint report. The lint flag wins; without it, the shared format (a config `format =
/// "json"` included) decides between text and json. Fails when there is an error-level finding.
fn print_report(report: &pgmig_lint::Report, flag: LintFormatArg, format: Format) -> anyhow::Result<ExitCode> {
    let lint_format = flag.format.unwrap_or(match format {
        Format::Json => LintFormat::Json,
        Format::Text => LintFormat::Text,
    });
    match lint_format {
        LintFormat::Text => print!("{}", report.to_text()),
        LintFormat::Github => print!("{}", report.to_github()),
        LintFormat::Json => print_json(report)?,
    }
    std::io::stdout().flush()?;
    Ok(if report.has_errors() { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

/// `schema lint`: load the desired state statement by statement and judge the schema it describes.
fn schema_lint(source: &Source, shadow: &ShadowSpec, options: &Options, s: &Settings) -> anyhow::Result<pgmig_lint::Report> {
    options.validate().map_err(|e| ApiError::from(&e))?;
    let (config, rules) = (lint_config(s)?, pgmig_lint::default_schema_rules());
    let mut lint = pgmig_lint::SchemaLint::new(&config, &rules).map_err(lint_error)?;
    let model = pgmig::schema_steps(source, shadow, &mut |step| lint.step(step.path, step.file, step.index, step.objects))
        .map_err(|e| ApiError::from(&e))?;
    Ok(lint.finish(&model, &options.managed(&model)))
}

/// `[lint.rules]` as the lint engine reads it: levels were checked when the config file was
/// read, so a bad one here is a usage error.
fn lint_config(s: &Settings) -> anyhow::Result<pgmig_lint::LintConfig> {
    let mut config = pgmig_lint::LintConfig::default();
    for (name, entry) in s.lint_rules.iter().flatten() {
        let level = entry
            .level
            .as_deref()
            .map(str::parse::<pgmig_lint::Level>)
            .transpose()
            .map_err(|e| ApiError::usage(format!("lint rule {name:?}: {e}")))?;
        config.set(name.clone(), pgmig_lint::RuleConfig { level, force: entry.force.unwrap_or(false), pattern: entry.pattern.clone() });
        let statement = &entry.statement;
        if *statement != pgmig::config::LintStatementSetting::default() {
            let patterns = |v: &Option<Vec<String>>| v.clone().unwrap_or_default();
            let rule = pgmig_lint::StatementRule {
                deny: patterns(&statement.deny),
                allow: patterns(&statement.allow),
                unless_before: patterns(&statement.unless_before),
                unless_after: patterns(&statement.unless_after),
                message: statement.message.clone(),
            };
            config.define(name.clone(), rule);
        }
    }
    Ok(config)
}

/// A lint engine failure as the CLI reports it: the same codes the library's own errors get.
fn lint_error(e: pgmig_lint::Error) -> ApiError {
    use api::ErrorCode;
    let mut err = ApiError {
        code: ErrorCode::Usage,
        message: e.to_string(),
        sqlstate: None,
        file: None,
        line: None,
        col: None,
        apply: None,
        migration: None,
        verify: None,
    };
    match &e {
        pgmig_lint::Error::Io { path, .. } | pgmig_lint::Error::Utf8 { path, .. } => {
            err.code = ErrorCode::Io;
            err.file = Some(path.clone());
        }
        pgmig_lint::Error::Split { path, source } => {
            err.code = ErrorCode::Split;
            err.file = Some(path.clone());
            err.line = Some(source.pos.line);
            err.col = Some(source.pos.col);
        }
        pgmig_lint::Error::Load { path, pos, source } => {
            err.code = ErrorCode::Load;
            err.file = Some(path.clone());
            err.line = Some(pos.line);
            err.col = Some(pos.col);
            err.sqlstate = source.code.clone();
        }
        pgmig_lint::Error::Migrate(m) => {
            err.code = match m {
                pgmig_lint::MigrateDirError::Io { path, .. } => {
                    err.file = Some(path.clone());
                    ErrorCode::Io
                }
                pgmig_lint::MigrateDirError::Name { path, .. } | pgmig_lint::MigrateDirError::Exists { path } => {
                    err.file = Some(path.clone());
                    ErrorCode::MigrationName
                }
                pgmig_lint::MigrateDirError::DuplicateVersion { second, .. } => {
                    err.file = Some(second.clone());
                    ErrorCode::MigrationName
                }
                pgmig_lint::MigrateDirError::NotFound { .. } => ErrorCode::MigrationNotFound,
                pgmig_lint::MigrateDirError::Ambiguous { .. } => ErrorCode::MigrationAmbiguous,
                pgmig_lint::MigrateDirError::ImportTargetExists { to, .. } => {
                    err.file = Some(to.clone());
                    ErrorCode::MigrationName
                }
                pgmig_lint::MigrateDirError::NoImports { .. } => ErrorCode::NoMigrations,
                pgmig_lint::MigrateDirError::InMemory { .. } => ErrorCode::Usage,
            };
        }
        pgmig_lint::Error::Shadow(_) => err.code = ErrorCode::Shadow,
        pgmig_lint::Error::Inspect(_) => err.code = ErrorCode::Inspect,
        pgmig_lint::Error::Json(_)
        | pgmig_lint::Error::UnknownRule { .. }
        | pgmig_lint::Error::DuplicateRule { .. }
        | pgmig_lint::Error::StatementRule { .. }
        | pgmig_lint::Error::Git { .. } => {
            err.code = ErrorCode::Usage;
        }
    }
    err
}

/// `migrate diff`: what was skipped, verified and written on stderr, or the response as JSON.
fn migrate_diff(req: &api::MigrateDiffRequest, format: Format) -> anyhow::Result<()> {
    let res = api::migrate_diff(req)?;
    if format == Format::Json {
        return print_json(&res);
    }
    print_skipped(&res.skipped);
    print_hints(&res.hints, &res.unused_hints);
    print_warnings(&res.warnings, &res.uncompared_views);
    if req.verify && res.file.is_some() {
        eprintln!("verified: in the shadow database the migration makes the desired state");
    }
    match &res.file {
        Some(file) if res.edited => eprintln!("wrote {} (as edited)", file.display()),
        Some(_) if res.files.len() > 1 => {
            eprintln!(
                "wrote {} files, one per unit of the plan (a statement outside a transaction has a file of its own):",
                res.files.len()
            );
            for f in &res.files {
                eprintln!("  {}", f.path.display());
            }
        }
        Some(file) => {
            let n = res.plan.statements.len();
            eprintln!("wrote {} ({n} statement{})", file.display(), if n == 1 { "" } else { "s" });
        }
        None if res.edited => eprintln!("the edited migration has no statements: nothing written"),
        None => eprintln!("no changes"),
    }
    Ok(())
}

/// What `migrate apply --format json` prints: the target and the report.
#[derive(Serialize)]
struct MigrateApplyOutput<'a> {
    target: &'a Target,
    #[serde(flatten)]
    report: api::MigrateApplyResponse,
}

/// `migrate apply`: the files applied (or with --dry-run pending) on stdout, one per line; skipped
/// files and the summary on stderr.
fn migrate_apply(req: &api::MigrateApplyRequest, target: &Target, format: Format) -> anyhow::Result<ExitCode> {
    if format == Format::Text {
        eprintln!("Target: {} (from {})", target.display, target.source);
    }
    let report = api::migrate_apply(req)?;
    if format == Format::Json {
        print_json(&MigrateApplyOutput { target, report })?;
        return Ok(ExitCode::SUCCESS);
    }
    print_migrate_apply(&report, "");
    Ok(ExitCode::SUCCESS)
}

/// The text of a `migrate apply` report; `on` starts each line (a rollout: the database's name).
fn print_migrate_apply(report: &api::MigrateApplyResponse, on: &str) {
    use pgmig::FileStatus;
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    if report.baseline_skipped {
        eprintln!("{on}--baseline skipped: the database is empty (no history, no objects), so every file runs");
    }
    if let Some(why) = &report.checkpoint_skipped {
        eprintln!("{on}warning: newest checkpoint not used: {why}");
    }
    let covered = report.files.iter().filter(|f| f.status == FileStatus::Checkpointed).count();
    if let Some(c) = &report.checkpoint {
        let would = if report.dry_run { "would start from it, " } else { "" };
        println!("{on}{} (checkpoint: {would}{covered} migration{} recorded as applied, not run)", c.file, plural(covered));
    }
    for f in &report.files {
        match f.status {
            FileStatus::Skipped => {
                eprintln!("{on}warning: skipped {}: older than the newest applied migration (--exec-order linear-skip)", f.file);
            }
            FileStatus::Applied => {
                let resumed = if f.resumed_after > 0 { format!(", resumed after {}", f.resumed_after) } else { String::new() };
                println!("{on}{} ({} statement{}{resumed}, {} ms)", f.file, f.statements, plural(f.statements), f.execution_ms);
            }
            FileStatus::Baselined if report.dry_run => println!("{on}{} (baseline: would be recorded as applied, not run)", f.file),
            FileStatus::Baselined => println!("{on}{} (baseline: recorded as applied, not run)", f.file),
            FileStatus::Pending if report.dry_run => println!("{on}{}", f.file),
            FileStatus::Checkpointed
            | FileStatus::Pending
            | FileStatus::AlreadyApplied
            | FileStatus::Failed
            | FileStatus::RolledBack
            | FileStatus::Unknown => {}
        }
    }
    let pending = report.files.iter().filter(|f| f.status == FileStatus::Pending).count();
    if report.dry_run {
        match pending {
            0 if covered == 0 => eprintln!("{on}nothing to apply"),
            n => eprintln!("{on}{n} migration{} pending (dry run: nothing applied)", plural(n)),
        }
    } else if report.applied == 0 && covered == 0 {
        eprintln!("{on}nothing to apply");
    } else {
        let left = if pending > 0 { format!("; {pending} left pending") } else { String::new() };
        eprintln!(
            "{on}applied {} migration{} ({} statement{}){left}",
            report.applied,
            plural(report.applied),
            report.statements,
            plural(report.statements)
        );
    }
}

/// The stages of `migrate apply --rollout`. Every environment's settings are read here, so a wrong one
/// stops the rollout before it starts.
fn rollout_stages(
    env: Option<&str>,
    loaded: &Loaded,
    request: &dyn Fn(String, &Settings) -> anyhow::Result<api::MigrateApplyRequest>,
) -> anyhow::Result<Vec<RolloutStage>> {
    if env.is_some() {
        return Err(ApiError::usage("--rollout runs the environments of `[[rollout.stages]]`: it does not take --env").into());
    }
    let Some((config, vars)) = loaded.config.as_ref().filter(|(config, _)| !config.rollout.is_empty()) else {
        return Err(ApiError::usage("--rollout needs `[[rollout.stages]]` in pgmig.toml (see --config)").into());
    };
    let database = |name: &String| -> anyhow::Result<RolloutDatabase> {
        let s = config.resolve(Some(name), vars).map_err(ApiError::from)?;
        let target = need(None, s.url.clone(), "--url", "url")?;
        Ok(RolloutDatabase { name: name.clone(), apply: request(target, &s)? })
    };
    let stage = |s: &pgmig::config::RolloutStage| -> anyhow::Result<RolloutStage> {
        Ok(RolloutStage { name: s.name.clone(), databases: s.envs.iter().map(database).collect::<anyhow::Result<_>>()? })
    };
    config.rollout.iter().map(stage).collect()
}

/// `migrate apply --rollout`: each database as `migrate apply` prints it, its name before every line,
/// as the rollout goes; then a line for each stage on stderr. Exits 1 when a stage failed.
fn migrate_rollout(stages: &[RolloutStage], format: Format) -> anyhow::Result<ExitCode> {
    let text = format == Format::Text;
    let res = pgmig::migrate_rollout(stages, &mut |event| match event {
        RolloutEvent::Started { stage, database } if text => {
            let shown = pgmig::config::redact(&database.apply.target);
            eprintln!("Target: {shown} (stage {}, environment {})", stage.name, database.name);
        }
        RolloutEvent::Finished { database, .. } if text => {
            if let Some(report) = &database.report {
                print_migrate_apply(report, &format!("{}: ", database.name));
            }
            if let Some(e) = &database.error {
                eprintln!("{}: error: {e}", database.name);
            }
        }
        _ => {}
    });
    if text {
        for stage in &res.stages {
            let total = stage.databases.len();
            let failed: Vec<&str> = stage.databases.iter().filter(|d| d.error.is_some()).map(|d| d.name.as_str()).collect();
            match stage.status {
                StageStatus::Succeeded => eprintln!("stage {}: succeeded ({total} of {total})", stage.name),
                StageStatus::Failed => {
                    eprintln!("stage {}: failed ({} of {total}): {}", stage.name, failed.len(), failed.join(", "));
                }
                StageStatus::NotRun => eprintln!("stage {}: not run", stage.name),
            }
        }
    } else {
        print_json(&res)?;
    }
    Ok(if res.succeeded { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// What `migrate status --format json` and `migrate set --format json` print: the target and the
/// result.
#[derive(Serialize)]
struct TargetOutput<'a, T: Serialize> {
    target: &'a Target,
    #[serde(flatten)]
    result: T,
}

/// `migrate status`: the files with their status on stdout, then the problems and their hints.
fn migrate_status(req: &api::MigrateStatusRequest, target: &Target, format: Format, exit_code: bool) -> anyhow::Result<ExitCode> {
    let res = api::migrate_status(req)?;
    let code = if exit_code && !res.is_up_to_date() { ExitCode::from(CHANGES) } else { ExitCode::SUCCESS };
    if format == Format::Json {
        print_json(&TargetOutput { target, result: res })?;
        return Ok(code);
    }
    println!("Target: {} (from {})", target.display, target.source);
    match (&res.revisions_table, &res.current) {
        (None, _) => println!("no revisions table: nothing applied"),
        (Some(_), None) => println!("current version: none"),
        (Some(_), Some(v)) => println!("current version: {v}"),
    }
    for f in &res.files {
        let kind = match f.kind.as_deref() {
            Some(k) if k != "normal" => format!(" ({k})"),
            _ => String::new(),
        };
        println!("{:<8} {}  {}{kind}", f.status.as_str(), f.version, f.description);
    }
    for m in &res.missing {
        println!("{:<8} {}  {}", "missing", m.version, m.description);
    }
    let n = res.pending.len();
    match n {
        0 => println!("nothing pending"),
        n => println!("{n} migration{} pending", if n == 1 { "" } else { "s" }),
    }
    if let Some(e) = &res.last_error {
        println!("last error: {e}");
    }
    for i in &res.issues {
        println!(
            "problem: {}
  {}",
            i.message, i.hint
        );
    }
    Ok(code)
}

/// What became of the report `drift check` posted.
#[derive(Serialize)]
struct Delivery<'a> {
    /// The scheme and host of the webhook's URL: the rest may be a secret.
    host: &'a str,
    delivered: bool,
    error: Option<String>,
}

/// What `drift check --format json` prints: the report, as posted, and what became of posting it.
#[derive(Serialize)]
struct DriftOutput<'a> {
    #[serde(flatten)]
    report: &'a TargetOutput<'a, &'a pgmig::DriftCheck>,
    /// Absent when nothing was posted: no webhook, or no drift.
    #[serde(skip_serializing_if = "Option::is_none")]
    webhook: Option<Delivery<'a>>,
}

/// `drift check`: posts the report when there is drift and a webhook, then prints it. Exits 3 on
/// drift, 1 when the report could not be posted.
fn drift_check(req: &api::DriftCheckRequest, target: &Target, webhook: Option<&DriftWebhook>, format: Format) -> anyhow::Result<ExitCode> {
    let res = api::drift_check(req)?;
    let report = TargetOutput { target, result: &res };
    let webhook = webhook.filter(|_| res.drifted).map(|w| {
        let error = w.send(&report).err().map(|e| e.to_string());
        Delivery { host: w.host(), delivered: error.is_none(), error }
    });
    let code = match &webhook {
        Some(d) if !d.delivered => ExitCode::FAILURE,
        _ if res.drifted => ExitCode::from(CHANGES),
        _ => ExitCode::SUCCESS,
    };
    if format == Format::Json {
        print_json(&DriftOutput { report: &report, webhook })?;
        return Ok(code);
    }
    print_drift(&res, target)?;
    match webhook {
        Some(Delivery { error: Some(e), .. }) => eprintln!("error: {e}"),
        Some(d) => eprintln!("report posted to {}", d.host),
        None => {}
    }
    Ok(code)
}

/// `drift check` as text: the plan on stdout; the history's problems and warnings (before the plan),
/// pending files, skipped and unsupported changes and a one-line verdict on stderr.
fn print_drift(res: &pgmig::DriftCheck, target: &Target) -> anyhow::Result<()> {
    eprintln!("Target: {} (from {})", target.display, target.source);
    if let Some(h) = &res.history {
        match (&h.revisions_table, &h.current) {
            (None, _) => eprintln!("no revisions table: nothing applied, expected an empty database"),
            (Some(_), None) => eprintln!("current version: none"),
            (Some(_), Some(v)) => eprintln!("current version: {v}"),
        }
        for f in &h.partial {
            eprintln!("{f}: replayed only as far as it was applied");
        }
        for f in &h.pending {
            eprintln!("pending {f} (not applied; not drift)");
        }
        for i in &h.issues {
            eprintln!("problem: {}\n  {}", i.message, i.hint);
        }
        for w in &h.warnings {
            eprintln!("warning: {w}");
        }
    }
    print!("{}", res.sql);
    std::io::stdout().flush()?;
    print_skipped(&res.skipped);
    print_warnings(&[], &res.uncompared_views);
    for u in &res.unsupported {
        eprintln!("cannot plan: {u}");
    }
    let n = res.changes.len();
    let issues = res.history.as_ref().map_or(0, |h| h.issues.len());
    match (n, issues) {
        (0, 0) => eprintln!("no drift"),
        (n, i) => {
            let mut parts = Vec::new();
            if n > 0 {
                parts.push(format!("{n} change{} to bring the database back", if n == 1 { "" } else { "s" }));
            }
            if i > 0 {
                parts.push(format!("{i} history problem{}", if i == 1 { "" } else { "s" }));
            }
            eprintln!("drift: {}", parts.join(", "));
        }
    }
    Ok(())
}

/// `migrate set`: each row changed, on stdout.
fn migrate_set(req: &api::MigrateSetRequest, target: &Target, format: Format) -> anyhow::Result<ExitCode> {
    use pgmig::SetAction;
    if format == Format::Text {
        eprintln!("Target: {} (from {})", target.display, target.source);
    }
    let res = api::migrate_set(req)?;
    if format == Format::Json {
        print_json(&TargetOutput { target, result: res })?;
        return Ok(ExitCode::SUCCESS);
    }
    for c in &res.changes {
        let what = match c.action {
            SetAction::Insert => "recorded as applied",
            SetAction::Resolve => "recorded as complete",
            SetAction::Rehash => "recorded with the file as it is now",
            SetAction::Repair => "rewritten (was edited by hand)",
            SetAction::Delete => "deleted",
        };
        println!("{}: {what}", c.file.as_deref().unwrap_or(&c.version));
    }
    let end = res.version.as_deref().unwrap_or("none");
    match (res.changes.is_empty(), res.dry_run) {
        (true, _) => eprintln!("history already ends at {end}: nothing to change"),
        (false, true) => eprintln!("dry run: nothing changed"),
        (false, false) => eprintln!("history now ends at {end}"),
    }
    Ok(ExitCode::SUCCESS)
}

/// `migrate down`: the plan on stdout, marked where it cannot undo or cannot run in a transaction;
/// what was found, on stderr. A dry run that something would stop exits 1.
fn migrate_down(req: &api::MigrateDownRequest, target: &Target, format: Format) -> anyhow::Result<ExitCode> {
    if format == Format::Text {
        eprintln!("Target: {} (from {})", target.display, target.source);
    }
    let res = api::migrate_down(req)?;
    let code = if res.blockers.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    if format == Format::Json {
        print_json(&TargetOutput { target, result: &res })?;
        return Ok(code);
    }
    for r in &res.rolled_back {
        let state = if r.complete { String::new() } else { format!(" (stopped after {} of {} statements)", r.applied, r.total) };
        eprintln!("undo {}{state}", r.file.as_deref().unwrap_or(&r.version));
    }
    print!("{}", res.sql);
    std::io::stdout().flush()?;
    for i in &res.irreversible {
        eprintln!("irreversible: {} {}: {}", i.kind, i.object, i.detail);
    }
    for u in &res.unmodelled {
        eprintln!("unmodelled: {}: {}", u.object, u.detail);
    }
    for c in &res.checks {
        match (&c.error, c.passed) {
            (Some(e), _) => eprintln!("check failed: {}: {}: {e}", c.object, c.message),
            (None, false) => eprintln!("check failed: {}: {}", c.object, c.message),
            (None, true) => {}
        }
    }
    for w in &res.warnings {
        eprintln!("warning: {w}");
    }
    for b in &res.blockers {
        eprintln!("not run: {}\n  {}", b.message, b.hint);
    }
    let end = res.to.as_deref().unwrap_or("none");
    match (res.rolled_back.is_empty(), res.applied, res.dry_run) {
        (true, ..) => eprintln!("history already ends at {end}: nothing to undo"),
        (_, true, _) => {
            let n = res.report.map_or(0, |r| r.non_transactional);
            let outside = if n > 0 { format!(" ({n} statement(s) ran outside a transaction)") } else { String::new() };
            eprintln!("history now ends at {end}{outside}");
        }
        (_, _, true) => eprintln!("dry run: nothing changed"),
        _ => {}
    }
    Ok(code)
}

/// A line for each test on stdout, with what went wrong under the ones that failed, and the counts.
fn print_tests(report: &pgmig::SqlTestReport, format: Format) -> anyhow::Result<ExitCode> {
    if format == Format::Json {
        print_json(report)?;
    } else {
        let mut out = std::io::stdout().lock();
        for t in &report.tests {
            let (name, file) = (t.full_name(), t.file.display());
            match &t.failure {
                None => writeln!(out, "ok    {file}: {name} ({} ms)", t.duration_ms)?,
                Some(f) => {
                    writeln!(out, "FAIL  {file}: {name} ({} ms)", t.duration_ms)?;
                    writeln!(out, "      {file}:{}:{}: {}", f.line, f.col, f.message.replace('\n', "\n      "))?;
                    if let Some(statement) = &f.statement {
                        writeln!(out, "      in: {}", statement.replace('\n', "\n          "))?;
                    }
                }
            }
        }
        writeln!(out, "{} passed, {} failed", report.passed, report.failed)?;
    }
    Ok(if report.is_success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// The database `schema apply` changes, as shown: password redacted, and where it was set.
#[derive(Serialize)]
struct Target {
    /// The connection string with its password replaced by `***`.
    display: String,
    /// `--url`, or the config key and file (`` `env.prod.url` in pgmig.toml ``).
    source: String,
}

/// What `schema apply --format json` prints: the target, the plan, and the report when it was applied.
#[derive(Serialize)]
struct ApplyOutput<'a> {
    target: &'a Target,
    #[serde(flatten)]
    plan: api::PlanApplyResponse,
    applied: bool,
    report: Option<pgmig::ApplyReport>,
}

/// The flags of `schema apply` that decide what [`schema_apply`] does with the plan.
struct ApplyFlags {
    dry_run: bool,
    auto_approve: bool,
    edit: bool,
    verify: bool,
    exit_code: bool,
    /// Rules the plan must pass.
    policy: StatementPolicy,
}

/// Asks before a plan of `n` statements is applied, unless `auto_approve`; an error when it cannot
/// ask (no terminal, or JSON output) or the answer is not yes.
fn confirm_apply(n: usize, auto_approve: bool, json: bool) -> anyhow::Result<()> {
    if auto_approve {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        anyhow::bail!("stdin is not a terminal, so pgmig cannot ask before applying; pass --auto-approve to apply without asking");
    }
    if json {
        anyhow::bail!("--format json never asks before applying; pass --auto-approve to apply without asking, or --dry-run");
    }
    eprint!("Apply these {n} statements to this database? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes" | "YES") {
        anyhow::bail!("not applied");
    }
    Ok(())
}

/// `schema plan`: saves the plan to `out`, or prints the file's text.
fn schema_plan(req: &api::SchemaPlanRequest, target: &Target, out: Option<&Path>, format: Format) -> anyhow::Result<ExitCode> {
    let saved = api::schema_plan(req)?;
    let text = saved.to_json();
    if format == Format::Text {
        print_skipped(&saved.skipped);
        print_hints(&saved.hints, &saved.unused_hints);
        print_warnings(&saved.warnings, &saved.uncompared_views);
        if req.verify {
            eprintln!("verified: in the shadow database the plan makes the desired state");
        }
    }
    match out {
        Some(path) => {
            std::fs::write(path, &text).map_err(|e| anyhow::anyhow!("writing {}: {e}", path.display()))?;
            if format == Format::Json {
                print!("{text}");
            } else {
                let n = saved.plan.statements.len();
                eprintln!(
                    "wrote {}: {n} statement{} planned for {} ({} -> {})",
                    path.display(),
                    if n == 1 { "" } else { "s" },
                    target.display,
                    saved.from,
                    saved.to
                );
            }
        }
        None => print!("{text}"),
    }
    std::io::stdout().flush()?;
    Ok(ExitCode::SUCCESS)
}

/// What `schema apply --plan --format json` prints.
#[derive(Serialize)]
struct SavedApplyOutput<'a> {
    target: &'a Target,
    from: &'a str,
    to: &'a str,
    plan: &'a pgmig::Plan,
    sql: &'a str,
    applied: bool,
    report: Option<pgmig::ApplyReport>,
    /// The target's fingerprint after applying.
    fingerprint: Option<String>,
}

/// `schema apply --plan`: checks the target against the file, shows its SQL, asks (unless told not
/// to), applies it and checks the result.
fn schema_apply_saved(
    req: api::ApplySavedRequest,
    target: &Target,
    dry_run: bool,
    auto_approve: bool,
    exit_code: bool,
    format: Format,
) -> anyhow::Result<ExitCode> {
    let json = format == Format::Json;
    api::schema_check_saved(&req)?;
    let saved = &req.plan;
    let output = |applied, applied_to: Option<api::ApplySavedResponse>| SavedApplyOutput {
        target,
        from: &saved.from,
        to: &saved.to,
        plan: &saved.plan,
        sql: &saved.sql,
        applied,
        fingerprint: applied_to.as_ref().map(|a| a.fingerprint.clone()),
        report: applied_to.map(|a| a.report),
    };
    if saved.plan.is_empty() {
        if json {
            print_json(&output(false, None))?;
        } else {
            eprintln!("no changes");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !json {
        print!("{}", saved.sql);
        std::io::stdout().flush()?;
        eprintln!("Target: {} (from {})", target.display, target.source);
        eprintln!("checked: the target still has the fingerprint the plan was made from ({})", saved.from);
    }
    api::check_policy(&api::CheckPolicyRequest { plan: saved.plan.clone(), policy: req.policy.clone() })?;
    if dry_run {
        if json {
            print_json(&output(false, None))?;
        }
        return Ok(if exit_code { ExitCode::from(CHANGES) } else { ExitCode::SUCCESS });
    }
    confirm_apply(saved.plan.statements.len(), auto_approve, json)?;
    let done = api::apply_saved(&req)?;
    let report = done.report;
    if json {
        print_json(&output(true, Some(done)))?;
    } else {
        match report.non_transactional {
            0 => eprintln!("applied {} statements in {} transaction(s)", report.statements, report.batches),
            k => eprintln!(
                "applied {} statements: {} in {} transaction(s), {k} outside a transaction",
                report.statements,
                report.statements - k,
                report.batches
            ),
        }
        if done.compared {
            eprintln!("the target now has the planned schema ({})", saved.to);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Shows the plan (with --edit, as edited), asks (unless told not to), then applies it. In JSON
/// mode it never asks and prints one document at the end.
fn schema_apply(req: api::PlanApplyRequest, target: &Target, flags: ApplyFlags, format: Format) -> anyhow::Result<ExitCode> {
    let ApplyFlags { dry_run, auto_approve, edit, verify, exit_code, policy } = flags;
    let json = format == Format::Json;
    // An edited plan is checked once edited, below; otherwise as it is planned.
    let req = api::PlanApplyRequest { verify: verify && !edit, ..req };
    let mut res = api::schema_plan_apply(&req)?;
    if !json {
        print_skipped(&res.skipped);
        print_hints(&res.hints, &res.unused_hints);
        print_warnings(&res.warnings, &res.uncompared_views);
    }
    if res.plan.is_empty() {
        if json {
            print_json(&ApplyOutput { target, plan: res, applied: false, report: None })?;
        } else {
            eprintln!("no changes");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if edit {
        // What the editor saves is the plan from here on: `changes` still says what the diff found.
        let edited = api::edit_plan(&api::EditPlanRequest { plan: res.plan, editor: editor() })?;
        if edited.plan.is_empty() {
            eprintln!("the edited plan has no statements: nothing to apply");
            return Ok(ExitCode::SUCCESS);
        }
        res.sql = edited.plan.to_sql();
        res.plan = edited.plan;
        if verify {
            api::schema_verify(&api::VerifyRequest {
                target: req.target.clone(),
                desired: req.desired.clone(),
                plan: res.plan.clone(),
                shadow: req.shadow.clone(),
                options: req.options.clone(),
            })?;
        }
    }
    if verify && !json {
        eprintln!("verified: in the shadow database the plan makes the desired state");
    }
    let dry_code = if dry_run && exit_code { ExitCode::from(CHANGES) } else { ExitCode::SUCCESS };
    if !json {
        print!("{}", res.plan.to_sql());
        std::io::stdout().flush()?;
        // On stderr, like the prompt: stdout stays the plan.
        eprintln!("Target: {} (from {})", target.display, target.source);
    }
    // Before asking, and again when it is applied: the answer may come in another time window.
    api::check_policy(&api::CheckPolicyRequest { plan: res.plan.clone(), policy: policy.clone() })?;
    if dry_run {
        if json {
            print_json(&ApplyOutput { target, plan: res, applied: false, report: None })?;
        }
        return Ok(dry_code);
    }
    confirm_apply(res.plan.statements.len(), auto_approve, json)?;
    let report = api::apply(&api::ApplyRequest { target: req.target, plan: res.plan.clone(), policy })?;
    if json {
        print_json(&ApplyOutput { target, plan: res, applied: true, report: Some(report) })?;
    } else {
        match report.non_transactional {
            0 => eprintln!("applied {} statements in {} transaction(s)", report.statements, report.batches),
            k => eprintln!(
                "applied {} statements: {} in {} transaction(s), {k} outside a transaction",
                report.statements,
                report.statements - k,
                report.batches
            ),
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// What `schema clean --format json` prints: the target, the plan, and the report when it was applied.
#[derive(Serialize)]
struct CleanOutput<'a> {
    target: &'a Target,
    #[serde(flatten)]
    plan: api::CleanPlanResponse,
    applied: bool,
    report: Option<pgmig::ApplyReport>,
}

/// Shows the drops and what is kept, asks for the database name (unless told not to), then
/// applies them. In JSON mode it never asks and prints one document at the end.
fn schema_clean(
    req: api::CleanPlanRequest,
    policy: StatementPolicy,
    target: &Target,
    dry_run: bool,
    auto_approve: bool,
    format: Format,
) -> anyhow::Result<ExitCode> {
    let json = format == Format::Json;
    let res = api::schema_plan_clean(&req)?;
    if !json {
        for k in &res.kept {
            eprintln!("kept {}: {}", k.object, k.because);
        }
    }
    if res.plan.is_empty() {
        if json {
            print_json(&CleanOutput { target, plan: res, applied: false, report: None })?;
        } else {
            eprintln!("nothing to clean");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !json {
        print!("{}", res.plan.to_sql());
        std::io::stdout().flush()?;
        eprintln!("Target: {} (from {}), database {}", target.display, target.source, res.database);
    }
    if !res.local && !json {
        eprintln!(
            "warning: database {} is not on this machine (server address {}); check this is not a shared or production database",
            res.database,
            res.server_address.as_deref().unwrap_or("unknown"),
        );
    }
    api::check_policy(&api::CheckPolicyRequest { plan: res.plan.clone(), policy: policy.clone() })?;
    if dry_run {
        if json {
            print_json(&CleanOutput { target, plan: res, applied: false, report: None })?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !auto_approve {
        if json {
            return Err(ApiError::usage(
                "--format json never asks before cleaning; pass --auto-approve to clean without asking, or --dry-run",
            )
            .into());
        }
        if !std::io::stdin().is_terminal() {
            return Err(ApiError::usage(
                "stdin is not a terminal, so pgmig cannot ask before cleaning; pass --auto-approve to clean without asking",
            )
            .into());
        }
        eprint!("This drops the objects above from database {}. Type its name to confirm: ", res.database);
        std::io::stderr().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if !pgmig::clean_confirmed(&answer, &res.database) {
            anyhow::bail!("not cleaned: the answer is not the database name {}", res.database);
        }
    }
    let report = api::apply(&api::ApplyRequest { target: req.target.clone(), plan: res.plan.clone(), policy })?;
    if json {
        print_json(&CleanOutput { target, plan: res, applied: true, report: Some(report) })?;
    } else {
        eprintln!("cleaned: {} statements in {} transaction(s)", report.statements, report.batches);
    }
    Ok(ExitCode::SUCCESS)
}
