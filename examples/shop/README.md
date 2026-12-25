# Example: a small shop

A desired state (`schema/`), the migrations that make it (`migrations/`) and tests of both, which pgmig's
own test suite runs on pgmem and on Postgres. In this directory:

```bash
pgmig schema test tests/schema          # each test in a fresh copy of the desired state
pgmig migrate test tests/migrations     # each test migrates an empty database, with data on the way
pgmig schema test tests/schema --run '^an order'
```
