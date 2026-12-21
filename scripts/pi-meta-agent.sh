#!/bin/sh
# DFL -> pi adapter for the meta-agent (generate form).
#
# DFL sets DFL_META_TARGET and DFL_META_PROMPT. The meta-agent receives
# instructions and the DFL specification and must create the DFL_META_TARGET file.
# When DFL_STEP_LOG is set, runs pi in JSON mode and writes the JSONL event
# stream to that file. Otherwise runs pi in plain print mode without a session.
set -eu

PI_BIN="${PI_BIN:-pi}"
: "${DFL_META_TARGET:?DFL_META_TARGET is not set}"
: "${DFL_META_PROMPT:?DFL_META_PROMPT is not set}"

script_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
repo_dir="$(cd -- "$script_dir/.." && pwd)"

prompt="$(printf 'Create the DFL file %s in the current directory.\n\nTask:\n%s\n' \
  "$DFL_META_TARGET" "$DFL_META_PROMPT")"

if [ -n "${DFL_STEP_LOG:-}" ]; then
  # shellcheck source=pi-log.sh
  . "$script_dir/pi-log.sh"
  mkdir -p "$(dirname -- "$DFL_STEP_LOG")"
  stderr_log="${DFL_STEP_LOG%.jsonl}.stderr.log"

  set +e
  "$PI_BIN" --mode json --no-session \
    --tools read,write,edit,grep,find,ls \
    --append-system-prompt "$repo_dir/docs/meta-agent-system.md" \
    --append-system-prompt "$repo_dir/docs/language.md" \
    -- "$prompt" >"$DFL_STEP_LOG" 2>"$stderr_log"
  status=$?
  set -e

  summarize_pi_json "$DFL_STEP_LOG" "$stderr_log"
  exit "$status"
fi

exec "$PI_BIN" --print --no-session \
  --tools read,write,edit,grep,find,ls \
  --append-system-prompt "$repo_dir/docs/meta-agent-system.md" \
  --append-system-prompt "$repo_dir/docs/language.md" \
  -- "$prompt"
