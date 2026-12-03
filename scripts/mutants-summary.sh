#!/usr/bin/env bash
# The Markdown summary of one or more cargo-mutants output folders (mutants.out), for a CI job
# summary: how many mutants were caught, missed, timed out or unviable, then the missed and
# timed-out ones, grouped by file.
#
#   scripts/mutants-summary.sh [<mutants.out>...]
#
# A folder that doesn't exist (a run that stopped before testing) counts as no mutants.
set -euo pipefail

# The lines of <name>.txt from every folder given, sorted.
lines() {
  for dir in "$@"; do
    if [ -f "$dir/$name.txt" ]; then cat "$dir/$name.txt"; fi
  done | sort -V
}

count() { name=$1; shift; lines "$@" | grep -c . || true; }

caught=$(count caught "$@")
missed=$(count missed "$@")
timeout=$(count timeout "$@")
unviable=$(count unviable "$@")

echo "## Mutation testing"
echo
if [ $((caught + missed + timeout + unviable)) -eq 0 ]; then
  echo "No mutants were tested."
  exit 0
fi
echo "| Caught | Missed | Timed out | Unviable |"
echo "| ---: | ---: | ---: | ---: |"
echo "| $caught | $missed | $timeout | $unviable |"

# A list, grouped by file, in a <details> block when it is long.
list() {
  local title=$1 n=$2 kind=$3
  shift 3
  [ "$n" -eq 0 ] && return
  echo
  echo "### $title ($n)"
  echo
  [ "$n" -gt 50 ] && echo "<details><summary>Show all</summary>" && echo
  # A step summary holds 1 MiB: past 3000, the rest is in the uploaded mutants.out.
  name=$kind lines "$@" | awk 'NR <= 3000' | awk -F: '
    $1 != file { if (file != "") print ""; file = $1; print "**" file "**"; print "" }
    { sub(/^[^:]*:/, ""); print "- `" $0 "`" }'
  [ "$n" -gt 3000 ] && echo && echo "... and $((n - 3000)) more, in the uploaded mutants.out."
  [ "$n" -gt 50 ] && echo && echo "</details>"
  return 0
}

list "Missed: no test failed" "$missed" missed "$@"
list "Timed out" "$timeout" timeout "$@"
