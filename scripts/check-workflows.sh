#!/usr/bin/env bash
# Format-check, validate and test every DFL file in this checkout using the
# working-tree binary, not an older installed release.
set -euo pipefail

cd "$(dirname "$0")/.."

dfl() {
  cargo run --quiet -- "$@"
}

mapfile -t files < <(
  find . \
    -path ./.git -prune -o \
    -path ./target -prune -o \
    -path '*/.dfl/runs' -prune -o \
    -name '*.dfl' -type f -print |
    LC_ALL=C sort
)

if ((${#files[@]} == 0)); then
  printf 'No DFL files found.\n' >&2
  exit 1
fi

printf 'Checking formatting of %d DFL files.\n' "${#files[@]}"
dfl fmt --config examples/init.dfl --check "${files[@]}"

for file in "${files[@]}"; do
  dfl check "$file" --config examples/init.dfl
done

suites=()
for file in "${files[@]}"; do
  case "$file" in
    *.test.dfl) suites+=("$file") ;;
  esac
done

for suite in "${suites[@]}"; do
  dfl test "$suite"
done

printf '%d DFL files and %d test suites passed.\n' "${#files[@]}" "${#suites[@]}"
