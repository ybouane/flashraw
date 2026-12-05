#!/usr/bin/env bash
# Summarise a fixture report (FLASHRAW_FIXTURE_REPORT, written by the Rust tests):
# one `status<TAB>fixture<TAB>test` line per use. A fixture that failed anywhere counts as
# failed, one that was read by any test as passed, the rest as missing. Tests that could not
# run are listed as skipped with their reason (`skipped<TAB>reason<TAB>test`).
#
#   tools/ci/fixtures.sh target/ci-logs/fixtures.tsv [--missing]
set -euo pipefail
file="${1:?usage: fixtures.sh REPORT [--missing]}"
[ -s "$file" ] || { echo "fixtures: no report ($file): nothing was verified against fixtures"; exit 0; }
awk -F'\t' -v list="${2:-}" '
  function rank(s) { return s == "failed" ? 3 : s == "passed" ? 2 : 1 }
  $1 == "skipped" { skipped[$3 ": " $2] = 1; next }
  {
    suite = ($3 == "regression") ? "regression" : "other tests"
    key = suite SUBSEP $2
    if (!(key in best) || rank($1) > rank(best[key])) best[key] = $1
  }
  END {
    for (key in best) {
      split(key, k, SUBSEP)
      count[k[1], best[key]]++
      seen[k[1]] = 1
      if (list == "--missing" && best[key] == "missing") print "missing: " k[2]
    }
    for (s in seen)
      printf "fixtures, %s: %d passed, %d failed, %d missing\n", s, count[s, "passed"], count[s, "failed"], count[s, "missing"]
    for (why in skipped) {
      n++
      print "skipped: " why
    }
    printf "skipped tests, with reason: %d\n", n
  }
' "$file"
