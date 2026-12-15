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
