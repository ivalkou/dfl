#!/bin/sh
# DFL -> pi adapter for a regular agent.
#
# Expects the environment variables set by DFL:
#   DFL_AGENT_PROMPT, DFL_AGENT_READS, DFL_AGENT_WRITES, DFL_AGENT_TOOLS,
#   DFL_AGENT_NAME, DFL_PROCESS, DFL_WORKSPACE
# Runs pi in print mode without saving a session (clean context per step).
set -eu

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
if [ -n "$header" ]; then
  full_prompt="$(printf '%s\n\n%s' "$header" "$prompt")"
else
  full_prompt="$prompt"
fi

set -- --print --no-session
if [ -n "${DFL_AGENT_TOOLS:-}" ]; then
  set -- "$@" --tools "$DFL_AGENT_TOOLS"
fi
set -- "$@" -- "$full_prompt"
exec "$PI_BIN" "$@"
