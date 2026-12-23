# DFL Project Rules (AGENTS.md)

DFL (Dark Factory Language) — минималистичный S-выражение DSL для описания
процессов (workflow) из ИИ-агентов. Рантайм и CLI написаны на Rust без
внешних зависимостей.

Актуальная спецификация языка — `docs/language.md`; эксплуатационные
контракты (конфиг, CLI, окружение, логи, JSONL, адаптеры, picker) —
`docs/runtime.md`. `docs/design-draft.md` — историческая заглушка, не
источник истины.

## Главные инварианты

- **Один `.dfl` файл = одна программа (один workflow).**
  Формы `(process ...)` нет и возвращать её без явного запроса не нужно.
  Нет `--process` и ключа `:process` в конфиге.
- **Минимализм.** Не добавлять новые формы, ключи, функции, зависимости или
  уровни абстракции без явной необходимости и запроса пользователя. Сначала
  проверить, можно ли обойтись существующими формами.
- **Закрытый язык.** Нет `define`, `lambda`, `eval`, пользовательских функций
  и макросов. Всё, что не входит в белый список форм и выражений, должно
  отклоняться парсером или валидатором.
- **Нет `ask-human`.** Форма удалена; процесс исполняется неинтерактивно.
- **Английский в коде и пользовательской документации.** Все сообщения об
  ошибках, логи, CLI usage, dry-run выводы, комментарии в исходниках,
  сообщения парсера/валидатора/интерпретатора и промпты в скриптах — только
  на английском. Пользовательская документация (`docs/`, `README.md`,
  `AI_INSTALL.md`, `.agents/skills/dfl/`) — на английском. Комментарии и
  промпты в `examples/*.dfl` могут оставаться на русском — это явное
  исключение.

## Синтаксис и семантика

Файл начинается с `(dfl 1)` и может содержать опции:

```scheme
(dfl 1 :workspace "sub" :log-dir "logs")

(agent writer
  :system-prompt "Базовые правила."
  :instructions "Ты аккуратный исполнитель."
  :model ("review" "high")
  :prompt "..."
  :workspace "agent-sub"
  :reads ("in.md" (artifact "plan.md"))
  :writes ("out.md" (artifact "review.md"))
  :tools ("read" "write")
  :exclude-tools ("bash")
  :mcp ("docs")
  :skills ("skills/writer")
  :pi-flags ("--no-context-files")
  :codex-flags ("--no-subagents" "--strict-config"))

(run writer)
```

- Строки: escape-последовательности `\n`, `\t`, `\r`, `\\`, `\"`, `\0`;
  буквальный перевод строки внутри кавычек входит в значение; `\` перед
  переводом строки — line continuation (перевод строки и пробелы/табы вокруг
  него игнорируются, пробел перед `\` сохраняется). Примеры используют его
  для визуального переноса длинных строк.
- Агенты и шаги (`run`, `run-file`, `log`, `bash`, `return`, `seq`,
  `parallel`, `if`, `until`) объявляются на верхнем уровне файла.
- `agent` обязателен `:prompt`; остальные опции опциональны:
  - `:system-prompt` заменяет системный промпт pi (`--system-prompt`), не
    раскрывает `{{prompt}}`; `:instructions` добавляется через
    `--append-system-prompt` (`DFL_AGENT_INSTRUCTIONS`);
  - `:model` ссылается на профиль из `:models` в `init.dfl`, а не на конкретную
    модель: `:model smart` или `:model ("smart" "max")` (второй элемент —
    thinking из `off|minimal|low|medium|high|xhigh|max`). Разрешённые значения
    передаются как `DFL_AGENT_MODEL`/`DFL_AGENT_THINKING`. Глобальные defaults —
    `(set :agent-vars (model "default" thinking "level"))`. Сырые имена
    моделей в `.dfl` не подставляются: без `:models` — предупреждение и модель
    адаптера по умолчанию; с `:models` неизвестный профиль — ошибка. Defaults наследуются и агентами из `run-file`;
  - `:tools` — allowlist инструментов; не указан — дефолт pi; `:tools ()` —
    `--no-tools`; `:exclude-tools` — `--exclude-tools`;
  - `:mcp` — allowlist MCP-серверов по именам: `mcp__<server>__*` с заменой
    `-` → `_` плюс `codemode` и `tool_search` в `--tools`; `:mcp ()` или
    отсутствие `:mcp` без `mcp__`-паттернов в `:tools` даёт `--no-mcp`.
    `:tools ()` с непустым `:mcp` и `:mcp ()` с `mcp__`-паттернами — ошибка
    валидации. Без `:tools` при непустом `:mcp` используются стандартные
    `read,bash,edit,write` + discovery + MCP. MCP-серверы/креды остаются в
    `mcp.json` pi;
  - `:skills` — список путей или имён `"skill:<name>"` для обоих адаптеров.
    Без него действует штатный поиск. В Pi явный список → `--no-skills`
    плюс `--skill <abs>` на каждый элемент. В Codex даже `()` отключает
    автоматический каталог (`-c skills.include_instructions=false` и
    `-c skills.bundled.enabled=false`). Для непустого списка DFL добавляет
    в промпт абсолютные пути к `SKILL.md` с просьбой читать их по необходимости.
    Это не ограничивает доступ к файлам и инструментам. Dry-run и логи
    показывают разрешённые пути. Пути относительные, без `..`/`~`, существуют,
    считаются от директории агента, канонически ограничены. Имена
    (`[a-z0-9-]`, до 64 символов) ищутся в `<agent_workspace>/.agents/skills`
    (frontmatter `name:`), затем в `~/.agents/skills`; workspace перекрывает
    глобальный корень, дубликат в одном корне и отсутствие имени — ошибка до
    старта агента; путь, буквально начинающийся с `skill:`, пишется как
    `./skill:...`;
  - `:pi-flags` — узкий allowlist редких флагов pi: `--no-context-files`/`-nc`,
    `--no-extensions`/`-ne`, `--no-prompt-templates`/`-np`,
    `--no-approve`/`-na`, `--approve`/`-a`, `--offline`, `--provider <name>`.
    Остальные флаги, позиционные аргументы и adapter-owned флаги
    (`--tools`, `--model`, `--skill`, `--no-mcp`, `--mode`, `--help`,
    `--list-models` и т.п.) запрещены; хвост `:pi-command` проверяется тем же
    allowlist; `--provider` требует эффективной модели; для внешнего
    `:agent-command` `:pi-flags` не применяются.
  - `:codex-flags` — только у агента: `--subagents`, `--no-subagents` и
    `--strict-config`. Pi игнорирует эту опцию. Те же флаги доступны в
    `:flags` секции Codex; повторы и противоположные переключатели запрещены
    как внутри каждого списка, так и между ними.
- Внешний промпт: CLI `dfl run file.dfl --prompt <text>` и форма
  `(run-file "other.dfl" ["prompt"])` в DFL. В строках промптов
  (`agent :prompt`, `run-file`) `{{prompt}}` заменяется на
  внешний промпт; без переданного промпта плейсхолдер — ошибка исполнения.
  Вывод агента: успешный запуск сохраняет финальный текст агента в памяти
  под его именем; в промптах и параметрах `run-file` доступны
  `{{output:agent}}` (обязательно) и `{{output?:agent}}` (пусто, если вывода
  ещё нет), а в выражениях — `(output "agent")`. Выводы не пишутся в отдельные
  выходные файлы, но сохраняются в `journal.jsonl` для возобновления (журнал
  может содержать чувствительный текст модели), не раскрываются рекурсивно и видны только после run агента в текущем файле
  (у `run-file` своё пространство; родитель может передать свой вывод как
  параметр); повторный успешный run перезаписывает вывод, неуспешный — нет.
  Пустой вывод допустим, если на него не ссылаются; внешний
  `:agent-command` вывод не захватывает. В dry-run вместо недоступного вывода
  подставляется `<output:agent>`.
  `run-file` запускает другой `.dfl` в том же `run_id`/`artifacts`/`tmp`/
  логах, путь относительный от директории текущей программы, без `..`;
  рекурсия и глубина > 16 запрещены. `(return [string-expr])` завершает
  ближайшую программу и возвращает строку родителю; в `parallel` запрещён,
  шаблоны `{{...}}` в `return` не раскрываются.
- `run` проверяет наличие всех объявленных `:reads` перед запуском агента
  (отсутствие — ошибка; пути `(optional ...)` могут отсутствовать) и всех
  `:writes` после его завершения.
- `(artifact "name")` в `:reads`/`:writes` и выражениях указывает на
  `<workspace>/.dfl/runs/<run_id>/artifacts/name` текущего запуска.
  `artifacts/` создаётся заново на каждый `run_id`; `tmp/` — scratch без
  проверок. Обычные строковые пути — относительно директории агента;
  финальные результаты пишутся в обычные пути, а не только в artifacts.
- `until` обязан иметь положительный `:max` и хотя бы один шаг в теле.
- В валидаторе: версия 1, минимум один шаг, уникальные имена агентов,
  каждый `run` ссылается на объявленного агента, статическая проверка типов
  и арности встроенных функций.
- Пути артефактов, `:workspace` и `:log-dir` в `.dfl` файле — только
  относительные, без `..` и `~`. В `:log-dir` конфига, `--workspace`,
  `--log-dir` и переменных окружения допустимы абсолютные пути и `~`.
- Все пути, разрешаемые DFL (workspace, агенты, артефакты, предикаты,
  `run-file`, run-директории), проверяются канонически:
  симлинк, ведущий за пределы разрешённой базы, — ошибка. `(artifact "...")`
  в выражениях возвращает абсолютный путь внутри `artifacts/` запуска.
- Встроенные чистые функции: `exists?`, `read-file`, `equal?`
  (`string`/`bool` одного типа), `starts-with?`, `contains?`, `not`, `and`,
  `or`, `concat`, `(artifact ...)`, `(output "agent")`.

## Рабочие директории и логи

- База по умолчанию — cwd, из которой запущен `dfl`.
- Приоритет workspace: `--workspace` → `(dfl 1 :workspace ...)` →
  `agent :workspace` (по умолчанию cwd).
- Приоритет логов: `--log-dir` → `$DFL_LOG_DIR` →
  `(dfl 1 :log-dir ...)` → `:log-dir` в `init.dfl` → по умолчанию
  `<workspace>/.dfl/runs/<run_id>/logs` (при явном override — `<log_dir>/<run_id>`).
- Логи запуска: по умолчанию `<workspace>/.dfl/runs/<run_id>/logs/`;
  внутри `run.jsonl` (события DFL) и `NNN-agent.jsonl`
  (JSONL-поток `pi --mode json`), `*.stderr.log`.
- Run-директории: `<workspace>/.dfl/runs/<run_id>/{artifacts,tmp,logs}`
  плюс `journal.jsonl` (append-only журнал возобновления) и `.lock`
  (advisory flock-файл с PID для диагностики; ОС снимает блокировку при
  завершении процесса); агент получает `DFL_RUN_DIR`, `DFL_ARTIFACTS_DIR`,
  `DFL_TMP_DIR`.
- Возобновление: `dfl resume <run_id> [--workspace <dir>] [--output ...]`
  восстанавливает сохранённые в `journal.jsonl` параметры, workspace, log-dir,
  модели и настройки адаптера (конфиг и env не перечитываются), проверяет
  отпечатки workflow и `run-file` файлов, пропускает завершённые шаги и
  повторяет прерванный. Поддержка при прерывании по SIGINT/SIGTERM: флаг
  отмены, SIGTERM/SIGKILL группе дочерних процессов, статус `interrupted`,
  код выхода 130. Для `:workspace` в шапке пишется locator
  `<base>/.dfl/runs/<run_id>.locator`. Гарантия at-least-once: файлы не
  откатываются, прерванный шаг выполняется заново.

## Конфигурация и адаптеры

- Конфиг — тоже DFL-файл: `(dfl 1)` + формы `set` и `adapter`. Ключи
  `set`: `:log-dir`, `:models`, `:agent-vars`, `:adapter`, `:pi-command`,
  `:pi-flags`, `:agent-command`. `:workspace` и `:dry-run` в конфиге не
  поддерживаются (workspace — `--workspace`/шапка/агент, dry-run — только CLI).
  `:pi-flags` — глобальные редкие флаги pi из allowlist для агентов.
  `:models` — список профилей `(имя "конкретная-модель" ["thinking"])` в
  одном списке на адаптер; если `:models` задан, профили `fast`, `default`,
  `smart` обязательны, дополнительные профили разрешены в том же списке
  (повторный `set :models` и дубликаты имён — ошибка). Конкретные модели и
  thinking по умолчанию держатся в `init.dfl`, а workflow ссылается на имена
  профилей. Приоритет thinking: у агента явный `:model ("имя" "уровень")` →
  thinking профиля → thinking из `:agent-vars`.
- Встроенные адаптеры пишутся на Rust (`src/adapters/<name>.rs`), без
  bash/jq и внешних crates; есть `pi` (по умолчанию) и `codex`.
  `:agent-command` — внешний адаптер через `sh -c`, используется, только если
  адаптер не выбран явно.
- Только в конфиге: `(adapter pi ...)` и `(adapter codex ...)` с необязательными
  `:command`, `:flags` и `:models`. Не дублировать поля pi через плоские
  `:pi-command`, `:pi-flags` и `:models`. `:agent-vars` глобальны.
  Секции не выбирают адаптер; для Codex — `(set :adapter "codex")`.
- Codex: `--codex-command` → `$DFL_CODEX_CMD` → `:command` секции → `codex`;
  только исполняемый файл без пробелов. Только в `:flags` секции Codex
  разрешён `--yolo`: отключает подтверждения и песочницу, не включать без
  явного согласия. Codex игнорирует `:tools`, `:exclude-tools` и `:pi-flags`;
  серверы вне `:mcp` отключаются по результатам `mcp list --json`.
- Временная конфигурация Codex общая для `mcp list` и `exec` одного вызова
  агента. При обычной файловой авторизации с `auth.json` DFL копирует
  `config.toml` в уникальный профиль (0600) в исходном `CODEX_HOME` и передаёт
  `--profile`; базовые и проектные настройки по-прежнему действуют. Иначе
  DFL создаёт `CODEX_HOME` (0700) во временном каталоге ОС, копирует
  `config.toml` или создаёт пустой и при наличии пользовательских скиллов
  добавляет ссылку на их каталог. Файлы авторизации не копируются. Очистка
  при выходе, ошибке и обработанном прерывании, но не при SIGKILL.
- Выбор адаптера: CLI `--adapter` → `$DFL_ADAPTER` → `:adapter` (явный выбор;
  без него при наличии `:agent-command` работает внешняя команда, иначе `pi`).
  Команда pi: CLI `--pi-command` → `$DFL_PI_CMD` → `:pi-command` → `$PI_BIN` →
  `"pi"`; строка разбирается на аргументы без shell; хвост после бинарника
  проверяется allowlist `:pi-flags`.
- Конфиг исполняется при старте `dfl`; путь: `--config` → `$DFL_CONFIG` →
  `$XDG_CONFIG_HOME/dfl/init.dfl` → `~/.config/dfl/init.dfl`.
- Приоритет настроек: CLI → переменные окружения (`DFL_ADAPTER`,
  `DFL_PI_CMD`, `DFL_AGENT_CMD`, `DFL_LOG_DIR`) → конфиг.
- Встроенный адаптер `pi` сам запускает `pi` напрямую с `--mode json
  --no-session`, добавляет системные промпты/инструкции/инструменты,
  пишет JSONL и stderr в логи и печатает сводку без jq. Агент получает
  `DFL_AGENT_NAME`, `DFL_AGENT_PROMPT`,
  `DFL_AGENT_SYSTEM_PROMPT`, `DFL_AGENT_INSTRUCTIONS`, `DFL_AGENT_MODEL`,
  `DFL_AGENT_THINKING`, `DFL_AGENT_READS`, `DFL_AGENT_WRITES` (разрешённые
  абсолютные пути), `DFL_AGENT_TOOLS`, `DFL_AGENT_EXCLUDE_TOOLS`,
  `DFL_AGENT_MCP`, `DFL_AGENT_SKILLS` (абсолютные пути),
  `DFL_AGENT_TOOLS_SET`, `DFL_AGENT_MCP_SET`, `DFL_AGENT_SKILLS_SET`,
  `DFL_WORKSPACE`,
  `DFL_RUN_DIR`, `DFL_RUN_LOGS_DIR`, `DFL_ARTIFACTS_DIR`, `DFL_TMP_DIR`, а
  также лог-переменные `DFL_RUN_ID`, `DFL_STEP`, `DFL_STEP_LOG`,
  `DFL_RUN_LOG`. `DFL_LOG_DIR` агенту не пробрасывается, чтобы вложенные
  запуски `dfl` не писали логи внутрь логов родительского запуска.

## Правила разработки

- **Rust только std.** Не подключать crates без явного запроса; проект
  должен собираться без внешних зависимостей. Новые адаптеры — модули в
  `src/adapters/`, без bash-скриптов.
- Все ошибки идут через `src/error.rs` (`Error` с фазой и `Span`), новые
  сообщения — на английском, с понятным контекстом.
- После изменений обязательно:
  ```sh
  cargo fmt
  cargo clippy --all-targets -- -D warnings
  cargo test
  ```
- Тесты: юнит-тесты в модулях, интеграционные — `tests/program.rs`.
  Меняешь поведение — обновляй/добавляй тесты, включая негативные случаи.
- Авторинг workflow выполняется внешним ИИ-агентом по skill
  `.agents/skills/dfl/SKILL.md` (стандарт Agent Skills); встроенного
  мета-агента и формы `generate` нет.
- Меняешь язык/CLI/конфиг — синхронно обновляй:
  `docs/language.md`, `docs/runtime.md`, `README.md`, `AI_INSTALL.md`,
  `examples/*.dfl`, `.agents/skills/dfl/SKILL.md`,
  `.agents/skills/dfl/references/authoring.md` и
  `.agents/skills/dfl/references/language.md` (копия `docs/language.md`,
  сверяется тестом), `editors/emacs/dfl-mode.el`, `editors/nvim/` и
  `editors/vscode/`, а также тесты.
- Локальная установка бинарника после изменений:
  `cargo install --path . --root "$HOME/.local" --force`.
- Пользовательская подсветка Neovim лежит в `~/.config/nvim` (ftdetect/
  ftplugin/queries/dfl + `lua/plugins/dfl.lua`); репозиторные копии — в
  `editors/nvim/`. При изменении ключевых слов языка обновлять оба места.
- VS Code-расширение — декларативное (TextMate-грамматика), лежит в
  `editors/vscode/`; локальная установка — `make install-vscode`. При
  изменении ключевых слов языка обновлять его грамматику.
- Осознанно отложено (не реализовывать без запроса): бюджеты, `include` и
  шаблоны, LSP, собственная Tree-sitter-грамматика.
