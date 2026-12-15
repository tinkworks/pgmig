/*
 * Runs a schema diff through the pgmig C ABI, entirely in-process: the
 * request names two SQL files and the pgmem shadow, so no Postgres needs
 * to be running. Also checks the version string and the error paths
 * (null request, malformed JSON, unknown method), freeing every buffer
 * pgmig_call returns.
 */
#define _POSIX_C_SOURCE 200809L
#define _DEFAULT_SOURCE

#include "pgmig.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures;

static void check(int ok, const char *what) {
    printf("%s: %s\n", ok ? "ok" : "FAIL", what);
    if (!ok)
        failures++;
}

static int write_file(const char *path, const char *text) {
    FILE *f = fopen(path, "w");
    if (!f)
        return 0;
    int ok = fputs(text, f) >= 0;
    return fclose(f) == 0 && ok;
}

int main(void) {
    const char *tmp = getenv("TMPDIR");
    if (!tmp || !*tmp)
        tmp = "/tmp";
    char dir[512];
    snprintf(dir, sizeof(dir), "%s/pgmig-ffi-test-%ld", tmp, (long)getpid());
    if (mkdir(dir, 0700) != 0) {
        perror("mkdir");
        return 1;
    }
    char from[512], to[512];
    snprintf(from, sizeof(from), "%s/from.sql", dir);
    snprintf(to, sizeof(to), "%s/to.sql", dir);
    if (!write_file(from, "-- empty\n") || !write_file(to, "CREATE TABLE widgets (id bigint);\n")) {
        fprintf(stderr, "cannot write test SQL in %s\n", dir);
        return 1;
    }

    const char *version = pgmig_version();
    check(version != NULL && version[0] != '\0', "pgmig_version is non-empty");
    printf("version: %s\n", version ? version : "(null)");

    char request[1024];
    snprintf(request, sizeof(request),
             "{\"method\":\"schema_diff\",\"params\":{"
             "\"from\":{\"kind\":\"sql\",\"data\":\"%s\"},"
             "\"to\":{\"kind\":\"sql\",\"data\":\"%s\"},"
             "\"shadow\":{\"kind\":\"pgmem\"}}}",
             from, to);

    char *res = pgmig_call(request);
    check(res != NULL, "pgmig_call(diff) returns a buffer");
    if (res) {
        check(strstr(res, "\"result\"") != NULL, "diff response has a result");
        check(strstr(res, "widgets") != NULL, "diff SQL creates the widgets table");
        if (strstr(res, "widgets") == NULL)
            printf("response: %s\n", res);
        pgmig_free(res);
    }

    res = pgmig_call(NULL);
    check(res != NULL && strstr(res, "\"usage\"") != NULL, "null request is a usage error");
    pgmig_free(res);

    res = pgmig_call("not json");
    check(res != NULL && strstr(res, "\"usage\"") != NULL, "malformed JSON is a usage error");
    pgmig_free(res);

    res = pgmig_call("{\"method\":\"nope\",\"params\":{}}");
    check(res != NULL && strstr(res, "unknown method") != NULL, "unknown method is an error");
    pgmig_free(res);

    pgmig_free(NULL); /* must be a no-op */
    check(1, "pgmig_free(NULL) is a no-op");

    remove(from);
    remove(to);
    rmdir(dir);

    if (failures) {
        printf("%d check(s) failed\n", failures);
        return 1;
    }
    printf("all checks passed\n");
    return 0;
}
