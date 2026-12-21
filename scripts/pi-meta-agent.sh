#!/bin/sh
# Адаптер DFL -> pi для мета-агента (форма generate).
#
# DFL выставляет DFL_META_TARGET и DFL_META_PROMPT. Мета-агент получает
# инструкцию и спецификацию DFL и должен создать файл DFL_META_TARGET.
set -eu

PI_BIN="${PI_BIN:-pi}"
: "${DFL_META_TARGET:?DFL_META_TARGET не задан}"
: "${DFL_META_PROMPT:?DFL_META_PROMPT не задан}"

script_dir="$(cd -- "$(dirname -- "$0")" && pwd)"
repo_dir="$(cd -- "$script_dir/.." && pwd)"

prompt="$(printf 'Создай DFL-файл %s в текущей директории.\n\nЗадача:\n%s\n' \
  "$DFL_META_TARGET" "$DFL_META_PROMPT")"

exec "$PI_BIN" --print --no-session \
  --tools read,write,edit,grep,find,ls \
  --append-system-prompt "$repo_dir/docs/meta-agent-system.md" \
  --append-system-prompt "$repo_dir/docs/language.md" \
  -- "$prompt"
