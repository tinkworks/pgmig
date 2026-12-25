/*
 * pgmig C ABI.
 *
 * One command function, `pgmig_call`, takes a JSON request and returns a JSON
 * response. The request is an envelope naming the command and carrying that
 * command's request object as its parameters:
 *
 *     {"method": "schema_diff", "params": {"from": {...}, "to": {...}}}
 *
 * The response is an envelope holding either the command's response object
 * ("result") or the error the command failed with ("error", the same shape
 * the `pgmig` library's JSON API reports: `code`, `message`, `sqlstate`,
 * `file`, `line`, `col`, and command-specific detail):
 *
 *     {"result": {...}}
 *     {"error": {"code": "load", "message": "...", "sqlstate": "42704", ...}}
 *
 * Commands (method names and request/response shapes) are exactly those of
 * the `pgmig` Rust library's `api` module:
 *
 *     schema_diff         schema_inspect      schema_fingerprint
 *     schema_validate     schema_plan_apply   schema_plan_clean
 *     schema_plan         schema_check_saved  schema_verify
 *     edit_plan           apply               apply_saved
 *     migrate_hash        migrate_validate    migrate_diff
 *     migrate_new         migrate_apply       migrate_ls
 *     migrate_show        migrate_edit        migrate_rm
 *     migrate_rebase      migrate_baseline    migrate_checkpoint
 *     migrate_status      migrate_set         migrate_down
 *     drift_check         config_validate     check_policy
 *     schema_fmt          schema_stats        schema_diagram
 *     schema_test         migrate_test        migrate_rollout
 *
 * Ownership: every `char*` returned by `pgmig_call` is owned by the caller
 * and must be released exactly once with `pgmig_free`. `pgmig_free(NULL)`
 * does nothing. The string returned by `pgmig_version` is borrowed from the
 * library: never free it, and it stays valid for the life of the process.
 * A NULL or non-UTF-8 request, malformed JSON, an unknown method, or a
 * request that does not fit the method's shape returns an "error" envelope
 * (code "usage") rather than failing. `pgmig_call` never returns NULL
 * except when the response itself cannot be allocated.
 *
 * All functions are thread-safe to call concurrently; each call is
 * independent and carries no shared state.
 */
#ifndef PGMIG_H
#define PGMIG_H

#ifdef __cplusplus
extern "C" {
#endif

/* The pgmig version this library was built from, e.g. "0.1.0". Borrowed:
 * do not free, do not modify. */
const char *pgmig_version(void);

/* Run one pgmig command. `request` is a NUL-terminated UTF-8 JSON envelope
 * (see above) and is not retained. Returns a NUL-terminated UTF-8 JSON
 * response envelope owned by the caller: release it with pgmig_free. */
char *pgmig_call(const char *request);

/* Release a buffer returned by pgmig_call. NULL is a no-op. Buffers from
 * any other source (including pgmig_version's return) must not be freed
 * here. */
void pgmig_free(char *ptr);

#ifdef __cplusplus
}
#endif

#endif /* PGMIG_H */
