#!/usr/bin/env bash
# Verify that Cargo.toml, the bundled DFL skill and the VS Code extension
# share one package version.
set -euo pipefail

cd "$(dirname "$0")/.."

cargo_version=$(awk -F '"' '/^version[[:space:]]*=/ {print $2; exit}' Cargo.toml)
skill_version=$(awk -F '"' '
  /^metadata:[[:space:]]*$/ { in_metadata = 1; next }
  in_metadata && /^[^[:space:]]/ { exit }
  in_metadata && /^[[:space:]]+version[[:space:]]*:/ { print $2; exit }
' .agents/skills/dfl/SKILL.md)
extension_version=$(awk -F '"' '
  /^[[:space:]]*"version"[[:space:]]*:/ { print $4; exit }
' editors/vscode/package.json)

if [[ -z "$cargo_version" || -z "$skill_version" || -z "$extension_version" ]]; then
  printf 'Cannot read all package versions:\n' >&2
  printf '  Cargo.toml: %s\n' "${cargo_version:-missing}" >&2
  printf '  SKILL.md: %s\n' "${skill_version:-missing}" >&2
  printf '  package.json: %s\n' "${extension_version:-missing}" >&2
  exit 1
fi

if [[ "$cargo_version" != "$skill_version" || "$cargo_version" != "$extension_version" ]]; then
  printf 'Version mismatch: Cargo.toml=%s SKILL.md=%s package.json=%s\n' \
    "$cargo_version" "$skill_version" "$extension_version" >&2
  exit 1
fi

printf 'Package versions match: %s\n' "$cargo_version"
