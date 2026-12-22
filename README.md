# DFL — Dark Factory Language

DFL — это небольшой S-выражение DSL для описания процессов (workflow) из ИИ-агентов.
Процесс описывается как данные: его можно парсить, валидировать, запускать
интерпретатором и со временем генерировать или править моделью.

Идея и обсуждение дизайна лежат в [docs/design-draft.md](docs/design-draft.md),
актуальная спецификация языка — в [docs/language.md](docs/language.md).

## Статус

Ранний bootstrap (`0.1.0`): парсер S-выражений, типизированный AST, валидатор,
интерпретатор с подключаемым запуском агентов, CLI и конфиг на самом DFL.
Язык намеренно маленький: без пользовательских функций, макросов и `eval`.
Для авторинга workflow внешним ИИ-агентом в репозитории есть skill
`.agents/skills/dfl/SKILL.md`.

## Установка

DFL собирается без внешних зависимостей; нужны только `rustc` и `cargo`.

Вручную из корня репозитория:

```sh
cargo install --path . --root "$HOME/.local" --force
```

Бинарник появится в `~/.local/bin/dfl`; убедитесь, что `~/.local/bin` есть в
`PATH`, и проверьте:

```sh
dfl --help
dfl check examples/hello.dfl
```

### Установка и настройка ИИ-агентом

Если вы предоставляете внешнему ИИ-агенту доступ к репозиторию, попросите
его следовать инструкции [AI_INSTALL.md](AI_INSTALL.md). Например, такой
запрос:

> Установи DFL из репозитория `/path/to/dfl` и настрой `~/.config/dfl/init.dfl`
> по инструкции `AI_INSTALL.md`. Проверь наличие `cargo`, выполни
> `cargo install --path . --root "$HOME/.local" --force`, проверь что `dfl`
> доступен и работает, затем подбери модели `fast`, `default` и `smart` по
> `pi --list-models` и проверь конфиг через `dfl check`.

Агент должен сам:

- проверить `cargo --version` и не менять окружение без согласия пользователя;
- установить бинарник в `~/.local/bin/dfl`;
- проверить `PATH` и работоспособность `dfl --help`;
- прочитать существующий `init.dfl`, если он есть;
- выбрать реальные модели из pi и записать один `set :models` со списком
  профилей `fast`, `default`, `smart`;
- проверить результат командой `dfl check ~/.config/dfl/init.dfl`.

## Быстрый старт

```sh
cargo test
cargo run -- check examples/feature-with-review.dfl
cargo run -- check examples/hello.dfl
cargo run -- check examples/file-options.dfl
cargo run -- check examples/external-prompt.dfl
cargo run -- check examples/run-file.dfl
cargo run -- check examples/params.dfl
cargo run -- info examples/params.dfl
cargo run -- check examples/parallel.dfl
cargo run -- check examples/control-flow.dfl
cargo run -- check examples/init.pi.dfl
cargo run -- run examples/hello.dfl --dry-run
```

Длинные строки в `.dfl` можно визуально переносить через `\` в конце
строки: перевод строки и отступы вокруг него не попадают в значение, а
пробел перед `\` сохраняется. Обычный перевод строки внутри кавычек,
наоборот, становится частью строки. Подробнее — в `docs/language.md`.

Агенты запускаются встроенным адаптером `pi` (по умолчанию) или внешней
командой `:agent-command` / `$DFL_AGENT_CMD` / `--agent-command` (если
адаптер не выбран явно).
Внешняя команда выполняется через `sh -c` в рабочей директории
(`--workspace`, по умолчанию текущая), а описание агента передаётся в
переменных:

| Переменная           | Значение                                  |
| -------------------- | ----------------------------------------- |
| `DFL_AGENT_NAME`     | имя агента                                |
| `DFL_AGENT_PROMPT`   | промпт агента (задача шага)               |
| `DFL_AGENT_SYSTEM_PROMPT` | системный промпт из `:system-prompt` (может быть пусто) |
| `DFL_AGENT_INSTRUCTIONS` | роль/системные инструкции из `:instructions` (может быть пусто) |
| `DFL_AGENT_MODEL`    | разрешённая модель профиля из `:model` / `:agent-vars` (может быть пусто) |
| `DFL_AGENT_THINKING` | уровень thinking из `:model` / `:agent-vars` (может быть пусто) |
| `DFL_AGENT_READS`    | разрешённые абсолютные входные пути, по одному на строку |
| `DFL_AGENT_WRITES`   | разрешённые абсолютные выходные пути, по одному на строку |
| `DFL_AGENT_TOOLS`    | allowlist инструментов через запятую (пусто, если ключ не задан) |
| `DFL_AGENT_EXCLUDE_TOOLS` | исключаемые инструменты через запятую |
| `DFL_AGENT_MCP`      | MCP-серверы через запятую (пусто, если MCP отключён/не задан) |
| `DFL_AGENT_SKILLS`   | абсолютные пути skills, по одному на строку |
| `DFL_AGENT_TOOLS_SET` / `DFL_AGENT_MCP_SET` / `DFL_AGENT_SKILLS_SET` | `1`, если соответствующий ключ задан (включая пустой список), иначе `0` |
| `DFL_WORKSPACE`      | абсолютный путь рабочей директории (шага)  |
| `DFL_RUN_DIR`        | `.dfl/runs/<run_id>` текущего запуска      |
| `DFL_RUN_LOGS_DIR`   | `.dfl/runs/<run_id>/logs` текущего запуска |
| `DFL_ARTIFACTS_DIR`  | `.dfl/runs/<run_id>/artifacts`             |
| `DFL_TMP_DIR`        | `.dfl/runs/<run_id>/tmp` (scratch, не проверяется) |

Эти переменные передаются внешней команде через `:agent-command` (а также процессу `pi` при встроенном адаптере). Дополнительно агенту передаются логгер-переменные `DFL_RUN_ID`, `DFL_STEP`, `DFL_STEP_LOG`, `DFL_RUN_LOG`; переменная `DFL_LOG_DIR` агенту не выставляется: это глобальный override корня логов для CLI/конфига, и его экспорт приводил бы к вложенным run-директориям при вызове `dfl` из агента.

Перед запуском агента интерпретатор проверяет, что все объявленные `:reads` существуют (путь можно пометить `(optional ...)`, тогда отсутствие файла допустимо и такой путь не передаётся агенту); после завершения — что все объявленные `:writes` существуют. В `--dry-run` проверка `:reads` и создание run-директорий (`artifacts/`, `tmp/`) сохраняются, логи не пишутся, а `:writes` не создаются и не проверяются, поэтому цепочка с handoff-входом может упасть в dry-run, если вход ещё не существует. Для `pi`-адаптера dry-run также валидирует эффективную команду и печатает эффективный argv шага (с сокращёнными системными промптами/промптом). Обычные пути считаются относительно рабочей директории агента. В `:reads`/`:writes` и выражениях можно использовать `(artifact "review.md")` — это путь внутри `artifacts/` текущего запуска:

```scheme
(agent reviewer
  :prompt "Сделай ревью."
  :reads ((artifact "plan.md"))
  :writes ((artifact "review.md")))

(until (approved? (artifact "review.md"))
  :max 5
  (run reviewer))
```

`artifacts/` создаётся заново для каждого `run_id`, поэтому старые файлы не проходят проверки нового запуска. Промежуточные файлы агентов можно складывать в `$DFL_TMP_DIR` — эта директория не проверяется. Логи запуска по умолчанию лежат рядом, в `.dfl/runs/<run_id>/logs/`. Финальные результаты, которые нужны после запуска, пишите в обычные пути workspace. Пример:

```sh
DFL_AGENT_CMD='my-agent "$DFL_AGENT_PROMPT"' \
  cargo run -- run examples/feature-with-review.dfl --workspace /tmp/project
```

DFL отклоняет лексические выходы за workspace (абсолютные пути, `..`, `~`) и
симлинки, ведущие наружу, но это не песочница: `sh -c` даёт команде полные
права. Изоляцию (контейнер, отдельный пользователь, лимиты) должен
обеспечивать сам запускающий.

## Внешний промпт, параметры и запуск другого файла

Внешний промпт передаётся из CLI:

```sh
dfl run examples/external-prompt.dfl --prompt "Добавь поддержку X"
```

Именованные параметры передаются повторяемым `--param name=value`:

```sh
dfl run examples/params.dfl --param service=api --param env=prod
```

`--prompt` — специальный параметр `prompt`. В агентских промптах и
значениях параметров `run-file` поддерживаются плейсхолдеры `{{name}}` — они
заменяются значениями переданных параметров.
Замена не рекурсивная; отсутствие нужного параметра — ошибка исполнения.

Шапка `(dfl 1 ...)` может нести метаданные (`:name`, `:description`,
`:author`) и контракт входных параметров `:params`:

```scheme
(dfl 1
  :name "service-report"
  :description "Готовит отчёт по сервису в выбранном окружении."
  :params (
    (service :description "Имя сервиса")
    (env :default "dev" :description "Окружение: dev или prod")))
```

Без `:default` параметр обязателен; с `:default` — необязателен. При
объявленном `:params` команда `check` проверяет, что все плейсхолдеры
`{{name}}` объявлены, а `run` до первого шага отклоняет неизвестные
параметры, требует обязательные и подставляет значения по умолчанию.
`run-file` проверяет параметры по контракту дочернего файла. Файлы без
`:params` сохраняют прежнее открытое поведение. Метаданные и список
параметров печатает команда `dfl info <file.dfl>` (она только парсит и
валидирует файл, не загружая `init.dfl` и не запуская процесс):

```sh
dfl info examples/params.dfl
```

### Интерактивный выбор workflow

`dfl run` без файла ищет обычные `*.dfl` без рекурсии и переходов по
симлинкам в `<cwd>/.dfl/workflows` и глобальном
`$XDG_CONFIG_HOME/dfl/workflows` (или `~/.config/dfl/workflows`), показывает
в stderr нумерованный список с именем, описанием и путём и предлагает выбрать
номер. Для выбранного workflow недостающие объявленные `:params` спрашиваются
по одному в порядке объявления (Enter берёт `:default`; уже переданные
`--param`/`--prompt` пропускаются). Пустая строка, `q`, `quit`, EOF или
`Ctrl-C` прерывают выбор или ввод без создания run-директорий; отмена через
`q`/EOF возвращает код `0` и `Cancelled.` в stderr. Диалог требует TTY для
stdin и stderr, поэтому в скриптах и при `--output jsonl` stdout остаётся
чистым, а без TTY команда сразу просит передать файл явно.

```sh
mkdir -p .dfl/workflows
cp examples/params.dfl .dfl/workflows/
dfl run --dry-run
```

```text
Available workflows:
  1. service-report
     description: Готовит отчёт по сервису в выбранном окружении.
     path: /project/.dfl/workflows/params.dfl
Select workflow number (empty line or q to cancel): 1
Parameter: service (required)
  description: Имя сервиса
Value (q to cancel): api
Parameter: env (optional, default: "dev")
  description: Окружение: dev или prod
Value (empty line uses default "dev", q to cancel):
```

Невалидные `.dfl` в каталогах пропускаются с предупреждением в stderr;
база workspace и относительных путей остаётся `cwd`/`--workspace`, а не
каталогом файла. `dfl check` и `dfl info` по-прежнему требуют файл.

Из DFL можно запустить другой `.dfl` файл с промптом или именованными
параметрами:

```scheme
(run-file "examples/external-prompt.dfl" "{{prompt}}")
(run-file "examples/params.dfl" :service "api" :env "prod")
```

`run-file` принимает путь (относительно текущей рабочей директории программы,
без `..`, только `.dfl`), необязательный строковый промпт (устаревшая форма,
эквивалентная `:prompt "..."`) и/или именованные параметры `:имя "значение"`.
Дочерний файл выполняется в том же запуске и разделяет `artifacts/`, `tmp/`,
логи и `run_id`; рекурсивные включения запрещены. Примеры:
[examples/external-prompt.dfl](examples/external-prompt.dfl),
[examples/run-file.dfl](examples/run-file.dfl) и
[examples/params.dfl](examples/params.dfl).

## Ошибки шагов, `:on-fail` и параллельные ветки

У `run` и `run-file` можно указать `:on-fail <statement>`: если
шаг упал (ошибка агента, отсутствие `:reads`/`:writes`, ошибка чтения или
валидации), выполняется fallback-инструкция, после чего процесс
продолжается. Ошибка внутри fallback фатальна:

```scheme
(run coder :on-fail (log "coder failed, continuing with fallback"))
```

Форма `parallel` теперь действительно запускает ветки одновременно в
отдельных потоках и дожидается их завершения. Пример:
[examples/parallel.dfl](examples/parallel.dfl).

## Файлы в выражениях

Кроме `approved?`, `exists?` и `contains?` доступны `(read-file path)`,
`(string=? a b)`, `(starts-with? s prefix)` и `(string-contains? s needle)`.
Они позволяют ветвиться по точному содержимому файлов, оставаясь в типах
`string`/`bool`:

```scheme
(if (string=? (read-file (artifact "kind.md")) "BUG")
  (run bugfix)
  (run feature))
```

## Примеры

| Файл | Что показывает |
| ---- | -------------- |
| [hello.dfl](examples/hello.dfl) | минимальный агент, `:instructions` и `:writes` в workspace |
| [file-options.dfl](examples/file-options.dfl) | файловые `:workspace` и `:log-dir` |
| [feature-with-review.dfl](examples/feature-with-review.dfl) | метаданные, `:params` с default, `(artifact ...)`, `:reads`/`:writes`, `until`, `approved?`, `:on-limit` |
| [external-prompt.dfl](examples/external-prompt.dfl) | `{{prompt}}`, `--prompt` и контракт `:params` |
| [params.dfl](examples/params.dfl) | метаданные, `:params` (обязательный/default), `--param`, `dfl info`, интерактивный ввод в `dfl run` без файла |
| [run-file.dfl](examples/run-file.dfl) | `run-file` с параметром `:prompt` и контрактом родителя/ребёнка |
| [control-flow.dfl](examples/control-flow.dfl) | `seq`, `if`, `exists?`, `contains?`, `not`, `and`, `log` |
| [parallel.dfl](examples/parallel.dfl) | `parallel`, `read-file`, `starts-with?`, `:on-fail` |
| [init.dfl](examples/init.dfl) | шаблон `init.dfl` с необязательными ключами конфига (это конфиг, не workflow) |
| [init.pi.dfl](examples/init.pi.dfl) | пример конфига для работы через pi |

## Конфигурация на самом DFL

При старте CLI (для `check` и `run`) исполняется файл конфигурации на DFL.
Путь выбирается так: `--config <path>` → `$DFL_CONFIG` →
`$XDG_CONFIG_HOME/dfl/init.dfl` → `~/.config/dfl/init.dfl`. Если путь не
задан явно и файл отсутствует, DFL стартует с настройками по умолчанию.

```scheme
;; ~/.config/dfl/init.dfl
(dfl 1)

(set :models
  ((fast    "provider/fast-model"    "low")
   (default "provider/default-model" "medium")
   (smart   "provider/smart-model"   "high")
   (review  "provider/reviewer"      "high")))
(set :agent-vars (model "default" thinking "medium"))
(set :pi-flags ("--no-approve"))
(set :log-dir "~/.local/state/dfl/logs")
```

Формы конфига закрыты: доступна только `set` с ключами `:log-dir`, `:models`,
`:agent-vars`, `:adapter`, `:pi-command`, `:pi-flags`, `:agent-command`.
Формы исполняются сверху вниз; повторный `set` переопределяет значение
(кроме `:models`: он задаётся одним `set` со списком профилей). В конфиге
нет `:workspace` и `:dry-run`: рабочая директория задаётся `--workspace` или
шапкой/агентом workflow, dry-run — только CLI-флагом.

- `:models` задаёт профили одним `set` со списком:
  ```scheme
  (set :models
    ((fast    "provider/fast-model"    "low")
     (default "provider/default-model" "medium")
     (smart   "provider/smart-model"   "high")))
  ```
  Формат профиля — `(имя "конкретная-модель" ["thinking"])`. Если `:models`
  задан, профили `fast`, `default`, `smart` обязательны; свои профили
  (например, `review`) можно добавить в тот же список. Повторный
  `set :models` и дубликаты имён — ошибка. Thinking в профиле опционален.
  Workflow ссылается только на имя профиля: `(agent reviewer :model "smart"
  ...)` или переопределяет thinking: `(agent reviewer :model ("smart"
  "max") ...)`; конкретные модели остаются в `init.dfl`. Сырые имена
  моделей в `.dfl` не поддерживаются: без `:models` или с неизвестным
  профилем — ошибка исполнения. Приоритет thinking: у агента `:model
  ("профиль" "уровень")` → thinking профиля → thinking из `:agent-vars`.
- `:agent-vars` задаёт значения по умолчанию для всех агентов одним списком:
  ```scheme
  (set :agent-vars (model "default" thinking "medium"))
  ```
  Агентский `:model` переопределяет профиль и/или thinking; defaults
  наследуются и агентами из `run-file`.
- `:pi-flags` задаёт редкие флаги pi глобально для агентов
  из узкого allowlist (`--no-context-files`/`-nc`, `--no-extensions`/`-ne`,
  `--no-prompt-templates`/`-np`, `--no-approve`/`-na`, `--approve`/`-a`,
  `--offline`, `--provider <name>`), например
  `(set :pi-flags ("--no-context-files" "--no-extensions" "--offline"))`.
  Остальные флаги, позиционные аргументы и adapter-owned флаги отклоняются;
  хвост `:pi-command` проверяется тем же allowlist. `--provider <name>`
  требует эффективной модели (`:model`/`:agent-vars`).
  `--no-extensions`/`-ne` отключает и встроенный MCP/codemode, поэтому
  несовместим с `:mcp`.
- `:adapter` явно выбирает встроенный адаптер (сейчас только `"pi"`); CLI-флаг
  `--adapter` и `$DFL_ADAPTER` переопределяют его. `pi` используется по
  умолчанию, если адаптер не выбран и внешняя команда не задана.
- Команда вызова pi для адаптера `pi`: `--pi-command` → `$DFL_PI_CMD` →
  `:pi-command` → `$PI_BIN` (путь к бинарнику) → `"pi"`. Строка
  `:pi-command` разбирается на аргументы без shell; хвост после бинарника
  проверяется allowlist `:pi-flags` (например, `"pi --offline"`).
- `:agent-command` (`--agent-command`, `$DFL_AGENT_CMD`) — внешний адаптер;
  применяется, только если адаптер не выбран явно (`:adapter`, `--adapter`,
  `$DFL_ADAPTER`). Явный `:adapter "pi"` перекрывает `:agent-command`. Он
  запускается через `sh -c` и получает `DFL_AGENT_*` и остальные
  env-переменные.

Рабочая директория
по умолчанию — cwd, из которой запущен `dfl`; `--workspace` переопределяет её
глобально, `(dfl 1 :workspace ...)` — для файла, а `:workspace` агента —
вложенно (см. [docs/language.md](docs/language.md#рабочие-директории)).
Примеры лежат в [examples/init.dfl](examples/init.dfl) и
[examples/init.pi.dfl](examples/init.pi.dfl), полное описание — в
[docs/language.md](docs/language.md#конфигурация). `dfl check` распознаёт
конфиг по форме `set` и проверяет его как конфиг (парсинг, ключи, типы,
ссылки на профили моделей). Пошаговая инструкция по установке и настройке — в
[AI_INSTALL.md](AI_INSTALL.md).

### Авторинг workflow ИИ-агентом (skill)

Встроенного мета-агента и формы `generate` нет: DFL только исполняет
workflow, а создаёт и правит `.dfl` внешний ИИ-агент. Для этого в
репозитории лежит skill по стандарту Agent Skills:

```text
.agents/skills/dfl/
├── SKILL.md
└── references/
    ├── authoring.md   # чеклист авторинга
    └── language.md    # копия docs/language.md (сверяется тестом)
```

Для `pi`, запущенного из репозитория или его подкаталога, установка не
требуется: проектный `.agents/skills/` обнаруживается автоматически, skill
доступен как `/skill:dfl`. Другим агентам нужно включить эту директорию в
свои skill-локации или просто прочитать `SKILL.md` и следовать ему. Skill
описывает цикл авторинга: прочитать `references/language.md` и примеры,
написать `.dfl`, прогнать `dfl check <file.dfl>` и исправлять ошибки до
чистого результата; для проверки и инспекции доступны `dfl check`,
`dfl info <file.dfl>` и `dfl run <file.dfl> --dry-run`. Бинарник `dfl` при
этом должен быть установлен или запускаться через `cargo run --`.

## Работа через pi

Встроенный адаптер `pi` написан на Rust: он не требует bash или jq и
запускает `pi` напрямую. Он используется по умолчанию; явно выбрать его
можно строкой `(set :adapter "pi")` (например, чтобы перекрыть
`:agent-command`).

Адаптер запускает агента как `pi --mode json --no-session`, добавляет
заголовок с именами входных/выходных файлов и каталогов artifacts/scratch,
`:instructions` через `--append-system-prompt` (или полную замену через
`:system-prompt`), `:tools`/`:exclude-tools` через
`--tools`/`--exclude-tools`, `:mcp` через нормализованные паттерны
`mcp__<server>__*` (+ `codemode`, `tool_search`; по умолчанию `--no-mcp`),
`:skills` через `--no-skills`/`--skill`, `:pi-flags` как дополнительные
аргументы из узкого allowlist, `:model` (разрешённые через `:models` модель
и thinking) через `--model`/`--thinking`.

JSONL-поток и stderr пишутся в логи, в терминал выводится краткая сводка
средствами Rust.

Команду вызова pi можно переопределить (по умолчанию `"pi"`):

```scheme
(set :pi-command "pi --offline")
```

или из CLI/окружения: `--pi-command "..."`, `$DFL_PI_CMD`, либо `$PI_BIN`
(путь к исполняемому файлу). Строка команды разбирается на аргументы без
запуска shell. Приоритет: `--pi-command` → `$DFL_PI_CMD` → `:pi-command` →
`$PI_BIN` → `"pi"`.

Внешний адаптер (на любом языке) можно по-прежнему задать через
`:agent-command` / `$DFL_AGENT_CMD` / `--agent-command`; он запускается
через `sh -c`, получает `DFL_AGENT_*` и лог-переменные. Он используется,
только если адаптер не выбран явно (`:adapter`, `--adapter`, `$DFL_ADAPTER`).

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

## Наблюдаемость

При реальном запуске (не `--dry-run`) каждое выполнение получает `run_id` и
пишет логи в `<workspace>/.dfl/runs/<run_id>/logs/` по умолчанию. Явный
`--log-dir`, `$DFL_LOG_DIR`, `(dfl 1 :log-dir ...)` в файле или `:log-dir`
в `init.dfl` переопределяет место логов на `<log-dir>/<run_id>/`
(приоритет: `--log-dir` > `$DFL_LOG_DIR` > файл > конфиг > run-директория
по умолчанию):

- `run.jsonl` — события самого DFL: `run_start`, `step_start`, `step_end` с
  агентом, рабочей директорией, промптом, `reads`/`writes`, временем
  выполнения и ошибкой;
- `001-agent.jsonl` — полный JSONL-поток `pi --mode json` для каждого шага;
- `*.stderr.log` — stderr соответствующего запуска pi.

По умолчанию (и с `--output text`) DFL выводит ход выполнения в консоль в
реальном времени в человекочитаемом виде; для машинной интеграции
используйте `dfl run <file.dfl> --output jsonl` (см. ниже):

```text
[dfl] run_id=... logs=...
[dfl] step 1 start agent=researcher workspace=/path model=provider/model thinking=high
[pi] tool read ok step=1 agent=researcher
  src/main.rs
[pi] step 1 agent=researcher final:
<финальный текст ассистента>
[pi] trace: .../001-agent.jsonl step=1 agent=researcher
[dfl] step 1 ok agent=researcher duration=12.345s
[dfl] until iteration=2/5
[dfl] run-file target=child.dfl depth=1
[dfl] done ok run_id=... steps=2 ok=2 failed=0 duration=15.555s logs=... artifacts=...
[dfl] stats: tools=5 errors=0 turns=4 tokens=12.3k (in 10k, out 2k, cache 300) cost=$0.012
```

- Для каждого агентского шага печатаются `start` (номер, агент, workspace и,
  если заданы, модель/thinking) и `ok|failed` с длительностью; номер
  совпадает с `DFL_STEP`, событиями `step_start`/`step_end` в `run.jsonl` и
  именем `NNN-agent.jsonl`.
- Встроенный адаптер `pi` читает JSONL-поток по мере поступления: события
  `tool_execution_end` выводятся сразу как `[pi] tool ... step=N agent=...`;
  если для вызова был получен `tool_execution_start.args`, следующей строкой
  с отступом в 2 пробела печатается короткое английское описание: путь
  файла (`read`/`write`/`edit`, пути сокращаются относительно workspace и
  `.dfl/runs/<run_id>/` → `artifacts/...`/`tmp/...`), число правок (`edit`),
  команда в кавычках (`bash`), агент и фрагмент задачи (`subagent`),
  паттерн/запрос (`grep`/`find`/`tool_search`/MCP); длинные значения
  обрезаются с `…`. Если `args` нет или тул неизвестен, остаётся только
  строка заголовка. После завершения шага печатаются атрибутированные
  финальный текст, `[pi] trace:` и последние 5 строк stderr. Полный JSONL и
  stderr остаются в `NNN-agent.jsonl` / `*.stderr.log` без изменений.
- Внешний `:agent-command` (`sh -c`) получает строки `start`/`ok|failed`. В
  режиме `text` его stdout/stderr наследуются без перехвата; в режиме `jsonl`
  stdout агента перенаправляется в stderr, чтобы не загрязнять NDJSON-поток.
- `until` печатает номер итерации, `run-file` — цель и глубину вложенности.
- В конце (в том числе при ошибке) печатается итоговая строка `done ok|failed`
  с `run_id`, числом агентских шагов (`steps`, `ok`, `failed`), общей длительностью,
  путями к логам и артефактам; длительность меньше минуты печатается в секундах,
  больше — как `36m09s` / `1h02m03s`. Для встроенного адаптера `pi` добавляется
  строка `stats:` с числом вызовов инструментов и ошибок, ходами (`turns`),
  токенами (total/in/out/cache) и стоимостью `cost=`, если провайдер её сообщил;
  статистика считается из JSONL-потока `pi`, формат `run.jsonl` и
  `NNN-agent.jsonl` не меняется. Для внешнего `:agent-command` строка `stats:`
  не печатается. Причина ошибки по-прежнему выводится в stderr как `error: ...`.
- В `--dry-run` блок шага содержит его номер (`step=N`), но логи не пишутся.

### Машинно-читаемый вывод (`--output jsonl`)

`--output <text|jsonl>` — CLI-флаг только команды `run` (для `check` и `info`
он отклоняется; в `init.dfl` и переменных окружения не задаётся).
Значение по умолчанию — `text`: без флага и с `--output text` stdout остаётся
прежним человекочитаемым. `jsonl` — поток NDJSON: ровно один JSON-объект на
строку в stdout, UTF-8, `\n` после каждого объекта и flush после каждой
строки. В stdout не попадают префиксы `[dfl]`/`[pi]`/`[dry-run]` и вывод
агентов; диагностика и ошибки идут в stderr, коды выхода — `0` (успех) и `1`
(ошибка). Файл результата создаётся shell-редирекцией: `--output` не принимает
путь. Формат логов `run.jsonl`/`NNN-agent.jsonl` не меняется.

События реального запуска (обязательное поле `type`; длительности —
`duration_ms`; счётчики и токены — сырые числа; отсутствующие
`model`/`thinking`/`cost`/`error` — `null`; многострочный текст экранируется
внутри JSON-строки):

| `type` | Поля |
| --- | --- |
| `run_start` | `run_id`, `logs`, `artifacts`, `workspace` |
| `step_start` | `run_id`, `step`, `agent`, `workspace`, `model`, `thinking` |
| `tool` | `run_id`, `step`, `agent`, `tool`, `ok`, `detail` (`null`, если описание недоступно) |
| `agent_final` | `run_id`, `step`, `agent`, `text` (при непустом финальном тексте) |
| `trace` | `run_id`, `step`, `agent`, `step_log` |
| `step_end` | `run_id`, `step`, `agent`, `ok`, `duration_ms`, `error` |
| `log` | `run_id`, `message` |
| `until` | `run_id`, `iteration`, `max` |
| `run_file` | `run_id`, `target`, `depth` |
| `stats` | `run_id`, `tools`, `tool_errors`, `turns`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `total_tokens`, `cost`, `cost_reported` |
| `done` | `run_id`, `status` (`ok`/`failed`), `steps`, `ok`, `failed`, `duration_ms`, `logs`, `artifacts`, `error` |

- `run_start` — первое событие реального запуска, `done` — последнее (в том
  числе при ошибке шага: `step_end.ok=false`, `done.status="failed"`,
  ненулевой код выхода и `error: ...` в stderr). `stats` печатается перед
  `done` и только если были pi-шаги; `cost` — число или `null`. Ошибки CLI,
  конфига, чтения, парсинга, валидации и параметров до `start_run()` дают
  пустой stdout, `error: ...` в stderr и код 1.
- `--dry-run --output jsonl` печатает события `dry_run` (по одному на агента:
  `step`, `agent`, `workspace`, `argv`, `reads`, `writes`, `system_prompt`,
  `instructions`, `model`, `thinking`, `tools`, `exclude_tools`, `mcp`,
  `skills`, `pi_flags`, `prompt`) плюс `log`/`until`/`run_file`, если они
  исполняются; `run_start`/`step_start`/`step_end`/`stats`/`done` отсутствуют,
  конец потока — EOF. `argv` равен `null` для внешней команды; для
  опциональных списков `null` — «не задано», `[]` — «задан пустой список».
- В `parallel` порядок событий из разных веток не гарантируется; корреляция
  — по `run_id`, `step`, `agent`, атомарна каждая строка целиком.

```sh
# сохранить поток событий
dfl run workflow.dfl --output jsonl > events.jsonl
# только завершения шагов
dfl run workflow.dfl --output jsonl 2> errors.log | jq -c 'select(.type == "step_end")'
# проверить успех с учётом кода выхода dfl (нужен pipefail)
set -o pipefail
dfl run workflow.dfl --output jsonl | jq -e -s 'last | .type == "done" and .status == "ok"'
# собрать весь поток в один JSON-массив
jq -s . events.jsonl
```

`pipefail` и проверка `done.status` нужны потому, что код последней команды
pipeline (`jq`) сам по себе не отражает ошибку DFL.

```sh
ls -t .dfl/runs | head -1
# последний шаг pi
jq -r 'select(.type=="tool_execution_end") | [.toolName, .isError] | @tsv' .dfl/runs/<run>/logs/001-agent.jsonl
# финальный текст ассистента
jq -rs '[.[] | select(.type=="message_end" and .message.role=="assistant") | .message.content[]? | select(.type=="text") | .text] | last' .dfl/runs/<run>/logs/001-agent.jsonl
```

## Структура репозитория

```
src/sexp.rs      парсер S-выражений с позициями
src/parser.rs    преобразование S-выражений в AST
src/ast.rs       типы Program / AgentSpec / Stmt / Expr
src/validate.rs  статическая проверка (агенты, лимиты, типы условий, пути)
src/interp.rs    интерпретатор AST и вычисление предикатов
src/config.rs    парсер и исполнитель init.dfl
src/console.rs   потокобезопасный вывод строк/блоков и формат длительности
src/report.rs    выбор формата вывода (text/jsonl) и JSON-сериализация событий
src/runner.rs    реализации AgentRunner: dry-run, внешний процесс и выбор адаптера
src/adapters/    встроенные адаптеры (pi: запуск, JSONL-логи и сводка)
examples/        примеры DFL-файлов и конфигов
docs/            черновик дизайна и спецификация языка
.agents/skills/  skill dfl для авторинга workflow внешним ИИ-агентом
editors/         минимальная поддержка .dfl в Emacs и Neovim
tests/           интеграционные тесты
```

## Дорожная карта

- [x] параллельное исполнение `parallel` (ветки запускаются одновременно);
- [ ] чекпоинты и возобновление с шага (`.dfl/state.json`);
- [ ] бюджеты на токены/время и подтверждение человеком перед запуском
  (формы `ask-human` сейчас нет);
- [ ] строгая проверка потока артефактов (кто пишет и кто читает файл);
- [ ] условные формы и `include` в init.dfl, библиотека шаблонов процессов;
- [ ] LSP/диагностика валидатора в редакторе;
- [ ] собственная Tree-sitter грамматика для `.dfl`.

## Лицензия

Пока не выбрана.
