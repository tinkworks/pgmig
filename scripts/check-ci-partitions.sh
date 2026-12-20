#!/usr/bin/env bash
# Every test matrix of .github/workflows/ci.yml that splits a job with nextest's `--partition count:i/n`
# lists `part: ["1/n", ..., "n/n"]`: all parts of one n. A matrix that lacks one runs a part of the
# suite less, and nothing else would notice. Run from the repository root; prints what it checked.
set -euo pipefail

file=.github/workflows/ci.yml
status=0
found=0
while IFS= read -r line; do
  found=$((found + 1))
  list=${line#*[}
  list=${list%]*}
  parts=$(tr -d ' "' <<<"$list" | tr ',' '\n')
  total=$(head -n1 <<<"$parts" | cut -d/ -f2)
  want=$(seq 1 "$total" | sed "s|\$|/$total|")
  if [ "$parts" != "$want" ]; then
    echo "error: $file: '$line' must list every part 1/$total .. $total/$total in order." >&2
    mapfile -t list <<<"$want"
    printf -v fixed '"%s", ' "${list[@]}"
    echo "  fix: write part: [${fixed%, }]" >&2
    status=1
  fi
done < <(grep -E '^[[:space:]]+part: \[' "$file")

if [ "$found" -eq 0 ]; then
  echo "error: $file has no 'part: [...]' matrix; update scripts/check-ci-partitions.sh if the tests are no longer split." >&2
  exit 1
fi
[ "$status" -eq 0 ] && echo "ci-partitions: $found matrices list all their parts"
exit "$status"
