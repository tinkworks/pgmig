# pgmig-lint

pgmig's lint engine: rules over the semantic change each migration statement makes, run in the shadow database, with configuration, suppression and reporters (text, JSON, GitHub annotations).

An internal crate of [pgmig](https://crates.io/crates/pgmig); depend on `pgmig` instead. Its API
follows pgmig's version and may change in any release.

Rule levels are configured in `pgmig.toml`:

```toml
[lint.rules]
"destructive/drop-table" = "error"
"lock/index-not-concurrent" = { level = "warn", force = true }
"naming/table" = { level = "error", pattern = "t_*" }
```

A rule is `error`, `warn` or `off`; `force = true` means `-- pgmig:nolint` cannot suppress it.
Suppression is `-- pgmig:nolint [rule...]` on a file (separated from the next statement by a
blank line) or directly above (or inside) a statement.

## Schema rules

`schema lint` judges the schema a desired state describes instead of the statements that change it:

- `schema/missing-primary-key` (warn): a table without a primary key. Only the partitioned table is
  reported, not its partitions.
- `schema/unindexed-foreign-key` (warn): a foreign key whose columns no btree or hash index of the
  table starts with (in any order; a primary key or unique constraint counts). A partial index
  counts only when its predicate is `<column> IS NOT NULL` on one of them.
- the `naming/*` rules below, over every object of the schema.

A finding points at the statement that created the object, and `-- pgmig:nolint` on that statement or
its file suppresses it.

## Built-in rules

`destructive/*` rules are errors by default, `compat/restrictive` is off, the others are warnings. Each compares the schema before
and after a statement, and follows objects by their catalog identity (oid, `attnum`): a renamed
table is not a dropped one, and a column dropped and added again is another column.

| Rule | Reports | Leaves alone |
|---|---|---|
| `destructive/drop-schema` | a schema is gone | a renamed schema |
| `destructive/drop-table` | a table is gone | a renamed or moved table |
| `destructive/drop-column` | a stored column is gone | a virtual generated column; a column gone with its table |
| `compat/rename-table` | a table's qualified name changed (`RENAME`, `SET SCHEMA`, its schema renamed) | a table the file made |
| `compat/rename-column` | a column's name changed | a column the file made |
| `compat/narrowed-type` | a column's new type does not hold every value of the old one, or is not known to | a wider type; an enum with the same labels and more; a column the file made |
| `compat/restrictive` | a write the previous app version may make is refused: a column is `NOT NULL` that was not, or has no default for rows that leave it out; a table or domain has a new check, `NOT VALID` or not | a table the file made; a check over columns the file added; a check of a definition that was there |
| `constraint/drop-foreign-key` | a foreign key is gone, also through `CASCADE` | one the same statement replaces, by name or definition; one gone with its table |
| `constraint/drop-check` | a table's or domain's check is gone | as for foreign keys |
| `constraint/drop-primary-key` | a table has no primary key any more | one the same statement replaces |
| `data/unique-on-existing` | a unique index, unique constraint or primary key is added over columns that were there | a column the statement adds; `USING INDEX` of a unique index; a table the file made |
| `data/make-unique` | an index gives way to a unique one of the same name or over the same columns, within a file | a table the file made |
| `data/not-null-no-default` | a `NOT NULL` column is added with no default, identity or generation expression | a table the file made |
| `data/set-not-null` | a nullable column becomes `NOT NULL`, also through a primary key | a table the file made |
| `ops/int-key-overflow` | a primary key or foreign key column is an `integer`, also through a domain | a key that was there; a column of a longer primary key that no sequence numbers; a foreign key to a `smallint` |
| `ops/column-alignment` | a new table's rows get smaller with its columns in the order the message gives | a table that was there; a gap that only moves to the end of the row; a gap after a column of variable length, whose size is not known |
| `security/dynamic-sql` | a new or changed PL/pgSQL function or procedure executes a string concatenated (`\|\|`, `concat`, `concat_ws`), also through variables, from a part that is not quoted | a part that is a literal, a `quote_*` or `format` call, or of a type such as a number or `regclass`; a string another function returns; `%s` in `format` |

A change to a partitioned table is reported on it, not again for each partition.

## Naming rules

`naming/schema`, `naming/table`, `naming/column`, `naming/index`, `naming/foreign-key` and
`naming/check` judge the names of the objects each statement creates (schema, table, newly added
columns, non-constraint indexes, foreign keys and check constraints, including domain checks)
against the rule's configured `pattern`. Without a `pattern` the rule does nothing.

A pattern is a case-sensitive glob matched against the whole name: `*` matches any run of
characters, `?` matches one character, `[...]` matches one character from a set (ranges such as
`a-z` and a leading `!` or `^` negation are supported), and `\` escapes the next character. For
example, `[a-z][a-z0-9_]*` accepts lowercase snake_case names.

## Statement rules

A table in `[lint.rules]` named `statement/<name>` defines a rule over the statements themselves:

```toml
[lint.rules]
"statement/no-truncate" = { level = "error", deny = "TRUNCATE*" }
"statement/lock-timeout" = { deny = ["ALTER TABLE *", "DROP *"], allow = "DROP FUNCTION *", unless_before = "SET lock_timeout*", message = "set lock_timeout first" }
```

- `deny`: a statement matching one of these patterns is reported, unless `allow` matches it too.
- `allow` without `deny`: a statement matching none of these is reported.
- `unless_before`, `unless_after`: not when an earlier, or a later, statement of the same file matches
  one of these.
- `message`: the finding's text, in place of one that names the patterns.

Each option but `message` is a pattern or an array of them. A pattern is a glob as for the naming
rules, but matches without regard to letter case, and matches the whole statement on one line: no
comments, no final `;`, and one space where there is whitespace or a comment. The level is `warn` when
neither the rule nor a broader entry (`statement/*`) sets one. An environment that names a rule
replaces all of it; `"statement/<name>" = "off"` turns it off.

## History rule

`history/non-linear` (error by default) runs when `migrate lint --git-base <ref>` is given: only
migration files not present in that commit are linted statements-wise, new files whose version
sorts before the newest merged migration are flagged, and edits to already-merged files are
flagged. Without `--git-base` the rule does nothing. A library caller can give the base's files in
memory instead (`lint_against`).
