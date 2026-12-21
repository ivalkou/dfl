#!/bin/sh
# DFL -> pi adapter for regular agents and the meta-agent (generate).
#
# DFL sets DFL_MODE=agent or meta.
# Agent mode env: DFL_AGENT_PROMPT, DFL_AGENT_INSTRUCTIONS, DFL_AGENT_READS,
#   DFL_AGENT_WRITES, DFL_AGENT_TOOLS, DFL_AGENT_NAME, DFL_WORKSPACE,
#   DFL_RUN_DIR, DFL_ARTIFACTS_DIR, DFL_TMP_DIR
# Meta mode env: DFL_META_TARGET, DFL_META_PROMPT, DFL_WORKSPACE
# When DFL_STEP_LOG is set, runs pi in JSON mode and writes the JSONL event
# stream to that file. Otherwise runs pi in plain print mode without a session.
set -eu

script_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
repo_dir="$(cd -- "$script_dir/.." && pwd)"
PI_BIN="${PI_BIN:-pi}"
mode="${DFL_MODE:-agent}"

if [ "$mode" = "meta" ]; then
  : "${DFL_META_TARGET:?DFL_META_TARGET is not set}"
  : "${DFL_META_PROMPT:?DFL_META_PROMPT is not set}"
  full_prompt="$(printf 'Create the DFL file %s in the current directory.\n\nTask:\n%s\n' \
    "$DFL_META_TARGET" "$DFL_META_PROMPT")"
else
  prompt="${DFL_AGENT_PROMPT:-}"
  header=""
  if [ -n "${DFL_AGENT_NAME:-}" ]; then
    header="$(printf "You are DFL agent '%s'." "$DFL_AGENT_NAME")"
  fi
  if [ -n "${DFL_AGENT_READS:-}" ]; then
    header="${header}
$(printf 'Input files:\n%s' "$DFL_AGENT_READS")"
  fi
  if [ -n "${DFL_AGENT_WRITES:-}" ]; then
    header="${header}
$(printf 'Output files (you must create them):\n%s' "$DFL_AGENT_WRITES")"
  fi
  if [ -n "${DFL_ARTIFACTS_DIR:-}" ]; then
    header="${header}
Artifacts directory: $DFL_ARTIFACTS_DIR"
  fi
  if [ -n "${DFL_TMP_DIR:-}" ]; then
    header="${header}
Scratch directory (intermediate files, not validated): $DFL_TMP_DIR"
  fi
  if [ -n "$header" ]; then
    full_prompt="$(printf '%s\n\n%s' "$header" "$prompt")"
  else
    full_prompt="$prompt"
  fi
fi

if [ "$mode" = "meta" ]; then
  set -- --tools read,write,edit,grep,find,ls \
    --append-system-prompt "$repo_dir/docs/meta-agent-system.md" \
    --append-system-prompt "$repo_dir/docs/language.md"
else
  set --
  if [ -n "${DFL_AGENT_INSTRUCTIONS:-}" ]; then
    set -- --append-system-prompt "$DFL_AGENT_INSTRUCTIONS"
  fi
  if [ -n "${DFL_AGENT_TOOLS:-}" ]; then
    set -- "$@" --tools "$DFL_AGENT_TOOLS"
  fi
fi

if [ -n "${DFL_STEP_LOG:-}" ]; then
  # shellcheck source=pi-log.sh
  . "$script_dir/pi-log.sh"
  mkdir -p "$(dirname -- "$DFL_STEP_LOG")"
  stderr_log="${DFL_STEP_LOG%.jsonl}.stderr.log"

  set -- --mode json --no-session "$@" -- "$full_prompt"
  set +e
  "$PI_BIN" "$@" >"$DFL_STEP_LOG" 2>"$stderr_log"
  status=$?
  set -e

  summarize_pi_json "$DFL_STEP_LOG" "$stderr_log"
  exit "$status"
fi

set -- --print --no-session "$@" -- "$full_prompt"
exec "$PI_BIN" "$@"
