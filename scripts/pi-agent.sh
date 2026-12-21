#!/bin/sh
# Адаптер DFL -> pi для обычного агента.
#
# Ожидает переменные окружения, которые выставляет DFL:
#   DFL_AGENT_PROMPT, DFL_AGENT_READS, DFL_AGENT_WRITES, DFL_AGENT_TOOLS,
#   DFL_AGENT_NAME, DFL_PROCESS, DFL_WORKSPACE
# Запускает pi в print-режиме без сохранения сессии (чистый контекст на шаг).
set -eu

PI_BIN="${PI_BIN:-pi}"
prompt="${DFL_AGENT_PROMPT:-}"

header=""
if [ -n "${DFL_AGENT_NAME:-}" ]; then
  header="$(printf "Ты — DFL-агент '%s'." "$DFL_AGENT_NAME")"
fi
if [ -n "${DFL_AGENT_READS:-}" ]; then
  header="${header}
$(printf 'Входные файлы:\n%s' "$DFL_AGENT_READS")"
fi
if [ -n "${DFL_AGENT_WRITES:-}" ]; then
  header="${header}
$(printf 'Выходные файлы (обязательно создай их):\n%s' "$DFL_AGENT_WRITES")"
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
