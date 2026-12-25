#!/usr/bin/env bash
# mek/pull-request.js gives `plan()` the lists `nothing` and `[check.rust] paths` of ci-verdict.toml,
# copied by hand, as mek's pipeline can't read a file. Fails when the two differ.
# Run from the repository root; prints what it checked.
set -euo pipefail

# The entries of each list, one a line, under the list's name. Both files have one entry a line.
lists() {
  awk '
    /^[[:space:]]*(nothing|paths)[[:space:]]*[=:][[:space:]]*\[$/ { sub(/[=:].*/, ""); gsub(/[[:space:]]/, ""); name = $0; print name ":"; next }
    /^[[:space:]]*\]/ { name = "" }
    name != "" && /^[[:space:]]*"/ { sub(/^[[:space:]]*/, ""); sub(/,[[:space:]]*$/, ""); print "  " $0 }
  ' "$1"
}

toml=$(lists ci-verdict.toml)
js=$(lists mek/pull-request.js)
for name in nothing paths; do
  if ! grep -qx "$name:" <<<"$toml"; then
    echo "error: ci-verdict.toml has no '$name' list with one entry a line; update scripts/check-mek-plan.sh if its layout changed." >&2
    exit 1
  fi
done
if ! diff -u --label ci-verdict.toml --label mek/pull-request.js <(echo "$toml") <(echo "$js") >&2; then
  echo "error: mek/pull-request.js and ci-verdict.toml list different paths; make them the same." >&2
  exit 1
fi
echo "mek-plan: mek/pull-request.js has the $(grep -c '^  ' <<<"$toml") paths of ci-verdict.toml"
