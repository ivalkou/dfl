#!/usr/bin/env bash
# Count nonblank lines in one file. The path arrives as a separate argv item.
set -euo pipefail
if [[ ! -f "$1" ]]; then
  printf 'Not a file: %s\n' "$1" >&2
  exit 1
fi
path="$1"
# grep treats a lone dash as standard input even after --.
if [[ "$path" == - ]]; then
  path=./-
fi
count=$(grep -c '[^[:space:]]' -- "$path") || {
  status=$?
  # grep -c prints zero and exits with status 1 when no lines match.
  (( status == 1 )) || exit "$status"
}
printf '%s: %s nonblank lines\n' "${LABEL:-file}" "$count"
