# DFL — Dark Factory Language

DFL — это небольшой S-выражение DSL для описания процессов (workflow) из ИИ-агентов.
Процесс описывается как данные: его можно парсить, валидировать, запускать
интерпретатором и со временем генерировать или править моделью.

Идея и обсуждение дизайна лежат в [docs/design-draft.md](docs/design-draft.md),
актуальная спецификация языка — в [docs/language.md](docs/language.md).

## Статус

Ранний bootstrap (`0.1.0`): парсер S-выражений, типизированный AST, валидатор,
интерпретатор с подключаемым запуском агентов, CLI, конфиг на самом DFL и
мета-агент для генерации DFL-файлов. Язык намеренно маленький: без
пользовательских функций, макросов и `eval`.

## Быстрый старт

```sh
cargo test
cargo run -- check examples/feature-with-review.dfl
cargo run -- check examples/hello.dfl
cargo run -- run examples/feature-with-review.dfl --dry-run
cargo run -- run examples/build.dfl --dry-run
```

Реальный запуск агентов идёт через внешнюю команду из переменной окружения
`DFL_AGENT_CMD`. Команда выполняется через `sh -c` в рабочей директории
(`--workspace`, по умолчанию текущая), а описание агента передаётся в переменных:

| Переменная           | Значение                                  |
| -------------------- | ----------------------------------------- |
| `DFL_PROCESS`        | имя процесса                              |
| `DFL_AGENT_NAME`     | имя агента                                |
| `DFL_AGENT_PROMPT`   | промпт агента                             |
| `DFL_AGENT_READS`    | входные пути, по одному на строку         |
| `DFL_AGENT_WRITES`   | выходные пути, по одному на строку        |
| `DFL_AGENT_TOOLS`    | инструменты через запятую                 |
| `DFL_WORKSPACE`      | абсолютный путь рабочей директории (шага)  |

После завершения агента интерпретатор проверяет, что все объявленные `:writes`
существуют. Пример:

```sh
DFL_AGENT_CMD='my-agent "$DFL_AGENT_PROMPT"' \
  cargo run -- run examples/feature-with-review.dfl --workspace /tmp/project
```

Это не песочница: `sh -c` даёт команде полные права. Изоляцию (контейнер,
отдельный пользователь, лимиты) должен обеспечивать сам запускающий.

## Конфигурация на самом DFL

При старте CLI (для `check` и `run`) исполняется файл конфигурации на DFL.
Путь выбирается так: `--config <path>` → `$DFL_CONFIG` →
`$XDG_CONFIG_HOME/dfl/init.dfl` → `~/.config/dfl/init.dfl`. Если путь не
задан явно и файл отсутствует, DFL стартует с настройками по умолчанию.

```scheme
;; ~/.config/dfl/init.dfl
(dfl 1)

(set :workspace "~/code/project"
     :log-dir "~/.local/state/dfl/logs"
     :agent-command "my-agent --prompt \"$DFL_AGENT_PROMPT\""
     :meta-agent-command "my-meta-agent"
     :process "feature-with-review"
     :dry-run #f)

(log "DFL config loaded")
```

Формы конфига закрыты: `set` (ключи `:workspace`, `:log-dir`, `:agent-command`,
`:meta-agent-command`, `:process`, `:dry-run`) и `log`. Формы исполняются
сверху вниз; повторный `set` переопределяет значение. Приоритет настроек:
аргументы CLI → переменные окружения (`DFL_AGENT_CMD`,
`DFL_META_AGENT_CMD`) → конфиг → значения по умолчанию. Рабочая директория
по умолчанию — cwd, из которой запущен `dfl`; `:workspace` в конфиге и
`--workspace` переопределяют её глобально, а `:workspace` у процесса и
агента — вложенно (см. [docs/language.md](docs/language.md#рабочие-директории)).
Пример лежит в [examples/init.dfl](examples/init.dfl), полное описание — в
[docs/language.md](docs/language.md#конфигурация).

### Мета-агент и форма `generate`

Мета-агент пишет DFL сам. В процессе его вызывает форма
`(generate "run.dfl" "промпт")`:

```scheme
(dfl 1)
(process "build"
  (generate "run.dfl"
    "Создай процесс из planner, coder и reviewer с until :max 5..."))
```

Мета-агент запускается через `:meta-agent-command` (или
`DFL_META_AGENT_CMD` / `--meta-agent-command`) в рабочей директории и
получает `DFL_META_TARGET` и `DFL_META_PROMPT`. После его завершения DFL
проверяет, что файл создан, и прогоняет его через парсер и валидатор;
невалидный сгенерированный DFL — ошибка. Пример: [examples/build.dfl](examples/build.dfl).

## Работа через pi

В репозитории есть готовые адаптеры:

- `scripts/pi-agent.sh` — запускает `pi --print --no-session` для обычного агента,
  добавляя в промпт имена входных/выходных файлов и передавая `:tools` в `--tools`;
- `scripts/pi-meta-agent.sh` — запускает pi как мета-агента с инструкцией
  `docs/meta-agent-system.md` и спецификацией `docs/language.md`.

Пример конфига — [examples/init.pi.dfl](examples/init.pi.dfl):

```sh
mkdir -p ~/.config/dfl
cp examples/init.pi.dfl ~/.config/dfl/init.dfl
```

Проверка на самом простом процессе:

```sh
mkdir -p /tmp/dfl-hello
cd /home/niambo/code/dfl
cargo run -- run examples/hello.dfl --workspace /tmp/dfl-hello
cat /tmp/dfl-hello/hello.txt
```

Если `DFL_AGENT_CMD`/`DFL_META_AGENT_CMD` не заданы, используются команды из
`~/.config/dfl/init.dfl`. В адаптерах можно переопределить бинарник pi
переменной `PI_BIN` (удобно для тестов).

## Наблюдаемость

При реальном запуске (не `--dry-run`) каждое выполнение получает `run_id` и
пишет логи в `<workspace>/.dfl/logs/<run_id>/` (переопределяется `--log-dir`,
`DFL_LOG_DIR`, `:log-dir` процесса, `(dfl 1 :log-dir ...)` в файле или
`:log-dir` в `init.dfl`; приоритет: `--log-dir` > `$DFL_LOG_DIR` > процесс >
файл > конфиг > значение по умолчанию):

- `run.jsonl` — события самого DFL: `run_start`, `step_start`, `step_end` с
  процессом, агентом, рабочей директорией, промптом, `reads`/`writes`, временем
  выполнения и ошибкой;
- `001-agent.jsonl` / `001-meta.jsonl` — полный JSONL-поток `pi --mode json` для
  каждого шага;
- `*.stderr.log` — stderr соответствующего запуска pi.

В терминал при этом выводятся короткая сводка (вызванные инструменты, финальный
текст) и путь к trace-файлу.

```sh
ls -t .dfl/logs | head -1
# последний шаг pi
jq -r 'select(.type=="tool_execution_end") | [.toolName, .isError] | @tsv' .dfl/logs/<run>/001-agent.jsonl
# финальный текст ассистента
jq -rs '[.[] | select(.type=="message_end" and .message.role=="assistant") | .message.content[]? | select(.type=="text") | .text] | last' .dfl/logs/<run>/001-agent.jsonl
```

## Структура репозитория

```
src/sexp.rs      парсер S-выражений с позициями
src/parser.rs    преобразование S-выражений в AST
src/ast.rs       типы Program / Process / AgentSpec / Stmt / Expr
src/validate.rs  статическая проверка (агенты, лимиты, типы условий, пути)
src/interp.rs    интерпретатор AST и вычисление предикатов
src/config.rs    парсер и исполнитель init.dfl
src/runner.rs    реализации AgentRunner: dry-run и внешний процесс
scripts/         адаптеры для pi (обычный и мета-агент)
examples/        примеры процессов и конфигов
docs/            черновик дизайна, спецификация, промпт мета-агента
editors/         минимальная поддержка .dfl в Emacs и Neovim
tests/           интеграционные тесты
```

## Дорожная карта

- [ ] параллельное исполнение `parallel` (сейчас ветки выполняются последовательно);
- [ ] чекпоинты и возобновление с шага (`.dfl/state.json`);
- [ ] бюджеты на токены/время и подтверждение человеком перед запуском
  (формы `ask-human` сейчас нет);
- [ ] строгая проверка потока артефактов (кто пишет и кто читает файл);
- [ ] автоповтор генерации с передачей ошибки валидатора мета-агенту;
- [ ] условные формы и `include` в init.dfl, библиотека шаблонов процессов;
- [ ] LSP/диагностика валидатора в редакторе;
- [ ] собственная Tree-sitter грамматика для `.dfl`.

## Лицензия

Пока не выбрана.
