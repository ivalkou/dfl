#!/bin/sh
# DFL -> pi adapter for a regular agent.
#
# Expects the environment variables set by DFL:
#   DFL_AGENT_PROMPT, DFL_AGENT_READS, DFL_AGENT_WRITES, DFL_AGENT_TOOLS,
#   DFL_AGENT_NAME, DFL_WORKSPACE, DFL_RUN_DIR, DFL_ARTIFACTS_DIR, DFL_TMP_DIR
# When DFL_STEP_LOG is set, runs pi in JSON mode and writes the JSONL event
# stream to that file. Otherwise runs pi in plain print mode without a session.
set -eu

script_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
PI_BIN="${PI_BIN:-pi}"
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

if [ -n "${DFL_STEP_LOG:-}" ]; then
  # shellcheck source=pi-log.sh
  . "$script_dir/pi-log.sh"
  mkdir -p "$(dirname -- "$DFL_STEP_LOG")"
  stderr_log="${DFL_STEP_LOG%.jsonl}.stderr.log"

  set -- --mode json --no-session
  if [ -n "${DFL_AGENT_TOOLS:-}" ]; then
    set -- "$@" --tools "$DFL_AGENT_TOOLS"
  fi
  set -- "$@" -- "$full_prompt"

  set +e
  "$PI_BIN" "$@" >"$DFL_STEP_LOG" 2>"$stderr_log"
  status=$?
  set -e

  summarize_pi_json "$DFL_STEP_LOG" "$stderr_log"
  exit "$status"
fi

set -- --print --no-session
if [ -n "${DFL_AGENT_TOOLS:-}" ]; then
  set -- "$@" --tools "$DFL_AGENT_TOOLS"
fi
set -- "$@" -- "$full_prompt"
exec "$PI_BIN" "$@"
