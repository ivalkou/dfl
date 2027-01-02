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

# The examples index uses inline Markdown links, sometimes several per line.
# Keep directories and resources in the existence check, not just DFL files.
index=examples/README.md
if [[ -f "$index" ]]; then
  links=$(awk '
    /^```/ { fenced = !fenced; next }
    !fenced {
      while (match($0, /\]\([^)]+\)/)) {
        path = substr($0, RSTART + 2, RLENGTH - 3)
        $0 = substr($0, RSTART + RLENGTH)
        if (path ~ /^([[:alpha:]][[:alnum:]+.-]*:|\/\/)/) continue
        sub(/[?#].*$/, "", path)
        sub(/^\.\//, "", path)
        if (path != "") print path
      }
    }
  ' "$index")
  while IFS= read -r path; do
    if [[ -n "$path" && ! -e "examples/$path" ]]; then
      printf '%s: broken local link: %s\n' "$index" "$path" >&2
      exit 1
    fi
  done <<< "$links"

  for file in "${files[@]}"; do
    [[ "$file" == ./examples/* ]] || continue
    path=${file#./examples/}
    case "$path" in
      */lib/*) continue ;;
      learn/*|recipes/*|workflows/*) ;;
      */*) continue ;;
    esac
    if ! grep -Fxq -- "$path" <<< "$links"; then
      printf '%s: missing link to %s\n' "$index" "$path" >&2
      exit 1
    fi
  done
fi

printf 'Checking formatting of %d DFL files.\n' "${#files[@]}"
dfl fmt --config examples/init.dfl --check "${files[@]}"

for file in "${files[@]}"; do
  if [[ "$file" == ./examples/* ]]; then
    for adapter in pi codex; do
      dfl check "$file" --config examples/init.dfl --adapter "$adapter"
    done
  else
    dfl check "$file" --config examples/init.dfl
  fi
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
