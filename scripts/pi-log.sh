# Shared helper: print a short summary of a pi JSONL trace.
summarize_pi_json() {
  log="$1"
  stderr_log="$2"

  if command -v jq >/dev/null 2>&1; then
    jq -r 'select(.type == "tool_execution_end") | "[pi] tool \(.toolName) \(if .isError then "error" else "ok" end)"' "$log" 2>/dev/null || true

    text="$(jq -rs '[.[] | select(.type == "message_end" and .message.role == "assistant") | .message.content[]? | select(.type == "text") | .text] | last // ""' "$log" 2>/dev/null || true)"
    if [ -n "$text" ]; then
      printf '%s\n' "$text"
    fi
  fi

  printf '[pi] trace: %s\n' "$log"
  if [ -s "$stderr_log" ]; then
    tail -n 5 "$stderr_log" >&2
  fi
}
