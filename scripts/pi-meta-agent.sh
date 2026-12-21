#!/bin/sh
# DFL -> pi adapter for the meta-agent (generate form).
#
# DFL sets DFL_META_TARGET and DFL_META_PROMPT. The meta-agent receives
# instructions and the DFL specification and must create the DFL_META_TARGET file.
set -eu

PI_BIN="${PI_BIN:-pi}"
: "${DFL_META_TARGET:?DFL_META_TARGET is not set}"
: "${DFL_META_PROMPT:?DFL_META_PROMPT is not set}"

script_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
repo_dir="$(cd -- "$script_dir/.." && pwd)"

prompt="$(printf 'Create the DFL file %s in the current directory.\n\nTask:\n%s\n' \
  "$DFL_META_TARGET" "$DFL_META_PROMPT")"

exec "$PI_BIN" --print --no-session \
  --tools read,write,edit,grep,find,ls \
  --append-system-prompt "$repo_dir/docs/meta-agent-system.md" \
  --append-system-prompt "$repo_dir/docs/language.md" \
  -- "$prompt"
