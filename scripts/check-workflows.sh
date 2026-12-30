#!/usr/bin/env bash
# Format-check, validate and test every DFL file in this checkout using the
# working-tree binary, not an older installed release.
set -euo pipefail

cd "$(dirname "$0")/.."

dfl() {
  cargo run --quiet -- "$@"
}

# A standalone assignment propagates pipeline failures before we use any paths.
file_list=$(
  find . \
    -path ./.git -prune -o \
    -path ./target -prune -o \
    -path '*/.dfl/runs' -prune -o \
    -name '*.dfl' -type f -print |
    LC_ALL=C sort
)

if [[ -z "$file_list" ]]; then
  printf 'No DFL files found.\n' >&2
  exit 1
fi

files=()
while IFS= read -r file; do
  files+=("$file")
done <<< "$file_list"

printf 'Checking formatting of %d DFL files.\n' "${#files[@]}"
dfl fmt --config examples/init.dfl --check "${files[@]}"

for file in "${files[@]}"; do
  dfl check "$file" --config examples/init.dfl
done

# Let DFL discover project suites by header as well as by suffix.
if [[ -d .dfl/tests ]]; then
  dfl test
fi

external_suites=0
for file in "${files[@]}"; do
  case "$file" in
    ./.dfl/tests/*) continue ;;
    *.test.dfl)
      dfl test "$file"
      external_suites=$((external_suites + 1))
      ;;
  esac
done

printf '%d DFL files checked. Outside .dfl/tests/: %d test suites passed.\n' \
  "${#files[@]}" "$external_suites"
