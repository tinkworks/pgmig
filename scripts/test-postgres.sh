#!/usr/bin/env bash
# The throwaway Postgres of a CI job, on 127.0.0.1:5432. A service container starts before the job's first step
# and the job waits for it; this one starts while the job compiles, which takes longer.
#   scripts/test-postgres.sh start VERSION [SERVER-ARGUMENT...]   returns at once
#   scripts/test-postgres.sh wait                                 returns when the server answers, else fails
set -euo pipefail

name=pgmig-test-postgres
log=${RUNNER_TEMP:-/tmp}/$name.log

run() {
  local image=postgres:$1
  shift
  # A registry sometimes refuses or times out; a pull that succeeded is not repeated by `docker run`.
  for attempt in 1 2 3; do
    docker pull --quiet "$image" && break
    echo "pull $attempt of $image failed"
    sleep "$((attempt * 2))"
  done
  # The data lives in memory: every test creates and drops databases, a few hundred files each.
  docker run --detach --name "$name" --publish 127.0.0.1:5432:5432 --tmpfs /pgdata \
    --env PGDATA=/pgdata/data --env POSTGRES_HOST_AUTH_METHOD=trust "$image" "$@"
}

fail() {
  echo "error: $1; what starting it printed:" >&2
  cat "$log" >&2 || true
  docker logs "$name" >&2 || true
  exit 1
}

case "${1:-}" in
  start)
    shift
    : "${1:?usage: test-postgres.sh start VERSION [SERVER-ARGUMENT...]}"
    # `failed` in the log ends `wait` early.
    { run "$@" || echo failed; } >"$log" 2>&1 </dev/null &
    ;;
  wait)
    deadline=$((SECONDS + 180))
    # Over TCP: the server the image sets the database up with listens on the Unix socket only.
    until pg_isready --quiet --host 127.0.0.1 --port 5432; do
      if grep -qx failed "$log"; then fail "Postgres did not start"; fi
      state=$(docker inspect --format '{{.State.Status}}' "$name" 2>/dev/null || true)
      if [ "$state" = exited ]; then fail "Postgres stopped"; fi
      if [ "$SECONDS" -ge "$deadline" ]; then fail "Postgres did not answer within 3 minutes"; fi
      sleep 0.2
    done
    psql --host 127.0.0.1 --username postgres --no-align --tuples-only --command "SELECT version()"
    ;;
  *)
    echo "usage: test-postgres.sh start VERSION [SERVER-ARGUMENT...] | wait" >&2
    exit 2
    ;;
esac
