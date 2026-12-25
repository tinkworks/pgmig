#!/usr/bin/env bash
# The pgmem issues that `corpus/` and `docs/` cite (`tinkworks/pgmem#N`, or a link to one) are gaps pgmig
# still waits on. Asks GitHub about each, and fails when one was closed before the pgmem release that
# Cargo.lock pins: pgmig has the fix then, and what cites the issue is out of date. An issue closed after
# that release is only noted: the pinned pgmem still has the gap, until a newer one is taken.
# Run from the repository root; needs `gh` with a token (GH_TOKEN) and `jq`.
set -euo pipefail
export LC_ALL=C

# api <path>: GitHub's answer, tried three times. No answer fails the check: it can't tell. `gh` prints the
# body of an error too, so only a successful answer is passed on.
api() {
  local try out
  for try in 1 2 3; do
    if out=$(gh api "repos/tinkworks/pgmem/$1"); then
      printf '%s\n' "$out"
      return
    fi
    [ "$try" -eq 3 ] || sleep "$try"
  done
  echo "error: GitHub did not answer for tinkworks/pgmem $1" >&2
  return 1
}

version=$(awk '/^name = "pgmem"$/ { getline; gsub(/version = |"/, ""); print }' Cargo.lock)
if [ -z "$version" ]; then
  echo "error: Cargo.lock has no pgmem" >&2
  exit 1
fi
# The commit's date, not the release's: what was merged while the release was built is not in it.
commit=$(api "commits/v$version")
released=$(jq -er .commit.committer.date <<<"$commit")

pattern='tinkworks/pgmem(#|/issues/)[0-9]+'
# grep exits 1 when nothing is cited, which is fine.
cited=$({ grep -rhoE "$pattern" corpus docs || [ $? -eq 1 ]; } | sed 's/.*[^0-9]//' | sort -nu)

status=0
count=0
for n in $cited; do
  count=$((count + 1))
  issue=$(api "issues/$n")
  state=$(jq -er .state <<<"$issue")
  [ "$state" = closed ] || continue
  closed=$(jq -er .closed_at <<<"$issue")
  if [[ $closed > $released ]]; then
    echo "note: tinkworks/pgmem#$n is closed, after pgmem $version was released: cited until pgmig takes a newer one"
    continue
  fi
  echo "error: tinkworks/pgmem#$n was closed on $closed, before pgmem $version, but is still cited:" >&2
  grep -rnE "tinkworks/pgmem(#|/issues/)$n([^0-9]|\$)" corpus docs | cut -c1-160 | sed 's/^/  /' >&2
  echo "  fix: remove the citation, or cite the open issue for what is left" >&2
  status=1
done
[ "$status" -eq 0 ] && echo "pgmem-issues: none of the $count cited pgmem issues was closed before pgmem $version"
exit "$status"
