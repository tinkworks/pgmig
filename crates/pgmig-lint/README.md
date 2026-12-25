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

## Destructive, compatibility, constraint and data rules

`destructive/*` rules are errors by default, the others warnings. Each compares the schema before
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
| `constraint/drop-foreign-key` | a foreign key is gone, also through `CASCADE` | one the same statement replaces, by name or definition; one gone with its table |
| `constraint/drop-check` | a table's or domain's check is gone | as for foreign keys |
| `constraint/drop-primary-key` | a table has no primary key any more | one the same statement replaces |
| `data/unique-on-existing` | a unique index, unique constraint or primary key is added over columns that were there | a column the statement adds; `USING INDEX` of a unique index; a table the file made |
| `data/make-unique` | an index gives way to a unique one of the same name or over the same columns, within a file | a table the file made |
| `data/not-null-no-default` | a `NOT NULL` column is added with no default, identity or generation expression | a table the file made |
| `data/set-not-null` | a nullable column becomes `NOT NULL`, also through a primary key | a table the file made |

A change to a partitioned table is reported on it, not again for each partition.

## Naming rules

`naming/schema`, `naming/table`, `naming/column`, `naming/index`, `naming/foreign-key` and
`naming/check` judge the names of objects each statement creates (schema, table, newly added
columns, non-constraint indexes, foreign keys and check constraints, including domain checks)
against the rule's configured `pattern`. Without a `pattern` the rule does nothing.

A pattern is a case-sensitive glob matched against the whole name: `*` matches any run of
characters, `?` matches one character, `[...]` matches one character from a set (ranges such as
`a-z` and a leading `!` or `^` negation are supported), and `\` escapes the next character. For
example, `[a-z][a-z0-9_]*` accepts lowercase snake_case names.

## History rule

`history/non-linear` (error by default) runs when `migrate lint --git-base <ref>` is given: only
migration files not present in that commit are linted statements-wise, new files whose version
sorts before the newest merged migration are flagged, and edits to already-merged files are
flagged. Without `--git-base` the rule does nothing.
