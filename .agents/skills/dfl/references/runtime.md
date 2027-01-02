# DFL Runtime, Configuration, and CLI Reference

Use this reference to configure DFL, launch a workflow, inspect output or
resume a run. See the [language specification](language.md) for workflow
syntax and semantics.

- **Configure:** [init.dfl](#configuration-initdfl) · [Precedence](#config-lookup-and-precedence) · [Models](#model-profiles-and-defaults) · [Timeouts](#timeouts)
- **Launch:** [CLI flags](#cli) · [Format](#dfl-fmt) · [Doctor](#dfl-doctor) · [Check](#dfl-check) · [Test](#dfl-test) · [Info](#dfl-info) · [Run](#dfl-run) · [Dry run](#dry-run) · [Exec](#dfl-exec) · [Isolation](#run-isolation) · [Session controls](#interactive-sessions) · [Resume](#dfl-resume) · [Gate](#dfl-gate) · [Workflow picker](#interactive-workflow-picker)
- **Inspect:** [Paths](#path-and-log-resolution) · [Locators](#locators) · [Logs](#logs-and-run-directories) · [Run events](#runjsonl-schema) · [Journal](#journaljsonl-schema) · [Agent environment](#agent-environment) · [Shell and script environment](#shell-and-script-environment)
- **Read output:** [Console](#console-and-machine-readable-output) · [Tools](#tool-calls) · [Final response](#final-response-and-diagnostics) · [Dry-run preview](#dry-run-preview) · [JSONL events](#jsonl-events)
- **Choose an adapter:** [Option comparison](#agent-options-by-adapter) · [Pi](#built-in-pi-adapter) · [Codex](#built-in-codex-adapter) · [External command](#external-command-adapter-agent-command)

## Exit status

DFL writes diagnostics in English to stderr. Errors start with `error:` and
include the phase, line and column when available. The [doctor report](#dfl-doctor)
goes to stdout, including checks that report errors.

| Code | Meaning |
| --- | --- |
| `0` | Success, including closing a read-only result or cancellation of a picker. |
| `1` | Error, including an unhandled step timeout or failed automatic publication, or `fmt --check` found a formatting difference. |
| `3` | Execution suspended at a [gate](#dfl-gate), waiting for a decision. |
| `4` | The run ended in rejection. |
| `130` | SIGINT or SIGTERM during execution, or `[Ctrl+C]` while running. |

## Configuration (`init.dfl`)

A configuration file uses the DFL S-expression syntax and has exactly this
shape:

- Its first form must be exactly `(dfl 1)` with no header options.
- Every later form must be a `set` or `adapter` form. There are no other forms in a config
  file; unknown forms are parse errors.
- `:workspace`, `:dry-run`, and `log` are not supported in configs. Workspace is
  set by `--workspace`, the workflow header, or an agent; dry-run is a CLI flag
  only.

Use at most one section per adapter. A section configures an adapter but does
not select it. This example selects Codex. Replace the sample model IDs with
IDs available to each adapter:

```scheme
(dfl 1)
(set :adapter "codex" :agent-vars (model "default"))
(adapter pi
  :command "pi"
  :flags ("--offline")
  :models ((fast "pi-fast") (default "pi-default") (smart "pi-smart")))
(adapter codex
  :command "codex"
  :models ((fast "codex-fast") (default "codex-default") (smart "codex-smart")))
```

All three fields are optional. Each adapter has its own model list; global
`:agent-vars` defaults refer to the selected adapter's profiles. The flat Pi keys
`:pi-command`, `:pi-flags` and `:models` correspond to Pi's `:command`,
`:flags` and `:models`, respectively. Do not define the same Pi field both ways.
**Unattended Codex runs:** Selecting Codex does not change its approval or
sandbox policies. To disable both for all Codex agents using this config,
add `"--yolo"` to the Codex `:flags` list only with explicit consent.
DFL `--isolate` is not a sandbox. See the [Codex adapter](#built-in-codex-adapter).

### Configuration keys

A `set` form contains one or more keyword/value pairs:

```scheme
(set :key value :another-key value)
```

Forms are executed top to bottom. Repeating a `set` key overrides its earlier
value, except that each adapter can have only one `:models` list. Unknown keys,
wrong value types, and empty strings for string-valued keys are errors.

| Key | Value type | Rules |
| --- | --- | --- |
| `:models` | list of profiles | Pi profiles. Both adapters use the [same profile format](#model-profiles-and-defaults). |
| `:agent-vars` | list of pairs | Default model profile and thinking level for all agents, including `run-file` children. |
| `:adapter` | string | `pi` or `codex`. See [selection and overrides](#config-lookup-and-precedence). |
| `:pi-command` | string | Pi command line. DFL parses it without a shell at launch or during a dry run. |
| `:pi-flags` | list of strings | Global Pi flags. DFL checks the [agent flag allowlist](language.md) when it parses the config. |
| `:agent-command` | string | External command run through `sh -c` when no adapter is selected explicitly. Not parsed by DFL; non-empty string required. |
| `:isolate` | boolean | Select a [private Git snapshot](#run-isolation) (`#t`) or direct execution (`#f`). Default: unspecified. |
| `:auto-apply` | boolean | Publish changes after successful execution. Implies isolation. Default: `#f`. |
| `:diff-command` | list of strings | Enable [Open external](#changes-tab) with an executable and arguments. No default. |
| `:notifications` | symbol | [Interactive notifications](#interactive-notifications): `auto` (default), `native`, `terminal` or `off`. |
| `:bell` | boolean | Request a terminal bell for the same events. Default: `#t`. |
| `:format-width` | positive integer | Target columns for [`dfl fmt`](#dfl-fmt). Default: `80`. The last value wins. |
| `:agent-timeout` | duration string | Wall-clock limit per Pi, Codex or external invocation. Default: `30m` (1800 seconds). |
| `:bash-timeout` | duration string | Wall-clock limit per `shell` or `run-script` step. Default: `5m` (300 seconds). The key keeps its legacy name. |
| `:log-dir` | string | Default [log root](#path-and-log-resolution), relative to the base workspace unless absolute. |

### Interactive notifications

Only interactive foreground sessions of `dfl run`, `dfl gate` and `dfl resume`
notify you when a gate needs input or the workflow succeeds or fails. DFL
includes only the workflow name and a short event label. Suspension,
interruption, rejection and starting a retry do not trigger alerts.
DFL skips both messages and the bell when it detects a parent agent or when
`CI` is set to a nonempty value other than `0` or `false` (case-insensitive).

These are the defaults in `init.dfl`. Use an unquoted symbol for the mode.
Both settings are saved with the run and reused on resume. Neither has a CLI
flag.

```scheme
(set :notifications auto :bell #t)
```

- `auto`: In [Orca](#orca-status), leave notifications and sound to Orca.
  Elsewhere, try a local native notification, then fall back to a supported
  terminal if native delivery is unavailable.
- `native`: Use only the local desktop notifier (`osascript` on macOS or
  `notify-send` on Linux). DFL skips native notifications over SSH.
- `terminal`: Use only a recognized terminal's notification sequence
  (OSC 9 or OSC 777). DFL skips these sequences when `TERM` starts with
  `screen` or `tmux`.
- `off`: Skip DFL notification messages. This does not disable the bell.

Except for the suppression rules above and `auto` mode under Orca, `:bell #t`
sends BEL even with `:notifications off`. The terminal decides whether to play
a sound. To disable both DFL messages and BEL, use
`(set :notifications off :bell #f)`.

### Timeouts

```scheme
(set :agent-timeout "1h" :bash-timeout "45s")
```

Use a positive integer followed by lowercase `s`, `m` or `h`. Empty strings,
zero, signs, decimals, whitespace, missing or invalid suffixes, and overflow
are config errors. DFL reports the key and source span.

Each invocation has its own deadline, including in `parallel` and `run-file`.
Codex setup, MCP discovery and the app-server turn share one deadline. Neither timeout has
a CLI or environment override. Agents have no per-agent override. A `shell` or
`run-script` statement can override `:bash-timeout` with `:timeout`.

When an agent times out, DFL stops its process group with
SIGTERM, sends SIGKILL after a two-second grace period, waits until the
process group is gone, and fails the step with the runtime error
`agent '<name>' timed out after <duration>` (for example `after 1s` or
`after 30m`). A timed-out `shell` step fails with
`shell '<name>' timed out after <duration>` when named and
`shell timed out after <duration>` when unnamed. A timed-out `run-script` step
fails with `run-script '<name>' timed out after <duration>` when named and
`run-script timed out after <duration>` when unnamed. An unhandled timeout fails
the run (exit `1`). A journaled run remains resumable. DFL keeps partial step
logs and stderr logs. SIGINT/SIGTERM cancellation takes precedence and
yields `interrupted` with exit code `130`. Dry-run does not execute agents,
shell commands or scripts; it renders the effective shell timeout.

### Model profiles and defaults

Each `:models` entry is `(name "model" ["thinking"])`. Use a unique symbol
or string for `name`, non-empty after trimming. The concrete model ID must
be a non-empty string. DFL does not require the `provider/model` convention.
Each `:models` list requires only `fast` and `smart`. Other profiles are
optional. Keep `default` if a workflow uses `:model default` or if you
select it globally as in this example:

```scheme
(set :agent-vars (model "default" thinking "medium"))
```

`:agent-vars` accepts `()`, either pair, or both. Unknown or duplicate keys
and odd-length lists are parse errors. Valid thinking levels are `off`,
`minimal`, `low`, `medium`, `high`, `xhigh` and `max`.

- **Model:** An agent's `:model` overrides the global `model` default. Both
  refer to profile names, not model IDs. DFL uses the selected adapter's
  profiles, or Pi's profiles for an external command. Agents without `:model`
  inherit `model` from `:agent-vars`, including in `run-file` children. If
  neither specifies a profile, DFL lets Pi or Codex choose
  its own model. Naming a profile `default` does not select it.
- **Thinking:** An explicit agent level takes precedence over the profile's
  level, then the global `thinking` default.
- **Unknown profile:** With a profile list, an unknown reference is an error.
  Without a list, DFL warns on stderr and uses the adapter default. It passes
  no model override and sets `DFL_AGENT_MODEL` to an empty string. Explicit thinking
  still applies. `check` reports references statically; `run`, `exec` and
  `resume` report default references and resolve agent references at execution.

### Config lookup and precedence

Configuration path:

1. `--config <path>`;
2. non-empty `$DFL_CONFIG`;
3. `$XDG_CONFIG_HOME/dfl/init.dfl` when `XDG_CONFIG_HOME` is non-empty;
4. `$HOME/.config/dfl/init.dfl` when `HOME` is set;
5. no config file (built-in defaults).

`check`, `run` and `exec` load the startup config first. `fmt` does the same
unless you supply `--width`. A missing file selected by `--config` or
`$DFL_CONFIG` is an error. If the default file is missing, DFL uses built-in
defaults. A config parse or evaluation error aborts these commands.
`doctor` uses the same lookup rules and reports configuration errors as checks.

`info` and `resume` never load configuration. `resume` restores the effective adapter,
model profiles, agent defaults, agent and shell/script timeouts, log directory, and
parameters recorded in the run journal when the run started.

Runtime setting precedence is CLI flag over environment variable over config
file over built-in default:

| Setting | Precedence (first present wins) |
| --- | --- |
| Adapter | `--adapter` > `$DFL_ADAPTER` > `:adapter` > `pi` (unless an external command is selected as described below) |
| Pi command | `--pi-command` > `$DFL_PI_CMD` > Pi `:command` or `:pi-command` > `$PI_BIN` > `pi` |
| Codex command | `--codex-command` > `$DFL_CODEX_CMD` > Codex `:command` > `codex` |
| External command | `--agent-command` > `$DFL_AGENT_CMD` > `:agent-command` |
| Log root | `--log-dir` > `$DFL_LOG_DIR` > workflow header `:log-dir` > config `:log-dir` > default run logs |

DFL ignores empty or whitespace-only `DFL_ADAPTER`, `DFL_PI_CMD`,
`DFL_AGENT_CMD` and `DFL_LOG_DIR`. It ignores `DFL_CODEX_CMD` and `PI_BIN`
only when empty. A whitespace-only Codex command is invalid.

Pi command lines support whitespace-separated arguments, balanced single or
double quotes, and backslash escapes. `PI_BIN` is a single executable path,
not a command line. DFL appends global Pi flags to the command arguments and
checks the combined flag allowlist. The adapter adds agent flags later.

Adapter selection: if `--adapter`, `$DFL_ADAPTER`, or config `:adapter` selects
an adapter, it is used (`pi` or `codex`). Otherwise, if an
external command is configured via CLI/env/config, the external command is
used; otherwise built-in `pi` is used. An explicit adapter (for example
`--adapter pi` or `(set :adapter "pi")`) overrides `:agent-command`.

## CLI

Save the [first workflow](language.md#first-workflow) as `brief.dfl`. Check it
with both adapters, then preview the Codex launch without invoking it:

```sh
dfl check brief.dfl --adapter pi
dfl check brief.dfl --adapter codex
dfl run brief.dfl --adapter codex --dry-run --output jsonl
```

Commands:

- [`dfl fmt`](#dfl-fmt) — format workflows, libraries, test suites or configs.
- `dfl version` — print `dfl <package-version>` to stdout and exit with status 0.
  This command takes no arguments and does not load configuration.
- [`dfl doctor`](#dfl-doctor) — check the local setup without a workflow.
- `dfl check <file.dfl> ...` — validate a workflow, library, test suite or config.
- [`dfl test [<file.dfl> | --scope project|user|all] [--integration]`](#dfl-test) — run workflow tests.
- [dfl view](#dfl-view) — inspect a workflow as a tree, flowchart or [JSON document](#workflow-json-schema).
- `dfl info <file.dfl>` — show source type, metadata and workflow visibility and parameters.
- [`dfl run [<file.dfl> | NAME [--scope project|user]] ...`](#dfl-run) — run a
  workflow by path or name, or omit the target to open the workflow picker.
- `dfl exec <file.dfl> ...` — execute a workflow and print only its root
  `return` value on stdout.
- [`dfl gate`](#dfl-gate) — list, inspect, refresh or answer pending requests.
- `dfl resume [<run_id>] ...` — resume unfinished work from the journal.
  In an [interactive session](#interactive-sessions), you can also browse
  runs and view completed results.
- [Inspect or manage a run](#run-isolation) with `dfl workspace`,
  `dfl diff`, `dfl apply` or `dfl discard`.

`dfl`, `dfl help`, `dfl -h` and `dfl --help` list the commands. Use
`dfl help <command>`, `dfl <command> -h` or `dfl <command> --help` to see
usage, options and examples for one command. Help goes to stdout and exits
`0` without loading configuration. Unknown commands, help topics and flags
are errors. A flag requiring a value errors when
the value is missing. Only `fmt` can take multiple files.
For most single-value flags, a repeated flag keeps the last value. Specify
at most one isolation flag and one auto-apply flag. Do not repeat either. Duplicate
`--param` names are errors. `--param` accepts `name=value` (split on the first
`=`), requires a valid parameter name, reserves `on-fail`, and allows an empty
value. `--prompt <text>` sets the special `prompt` parameter. Repeating
`--prompt` or combining it with `--param prompt=...` is an error, even if
both values are identical or empty. `--workspace` and `--log-dir` expand a
leading `~`/`~/` using `HOME`.

Flag applicability (see [`doctor`](#dfl-doctor) for its separate flag list;
[`fmt`](#dfl-fmt) accepts only `--config` from this table):

| Flag / value | `check` | `run` | `exec` | `info` | `resume` |
| --- | --- | --- | --- | --- | --- |
| `--workspace <dir>` | Base workspace for static workflow and library imports | Base workspace | Base workspace | Rejected | Base directory used to locate the run |
| `--config <path>` | Startup config path | Startup config path | Startup config path | Rejected | Rejected |
| `--adapter pi` or `--adapter codex` | Adapter, profile and option validation | Adapter selection | Adapter selection | Rejected | Rejected |
| `--codex-command <exe>` | Accepted, ignored | Codex executable override | Codex executable override | Rejected | Rejected |
| `--pi-command <cmd>` | Accepted, ignored | Pi command override | Pi command override | Rejected | Rejected |
| `--agent-command <cmd>` | Accepted, ignored | External command override | External command override | Rejected | Rejected |
| `--scope <project\|user>` | Rejected | Name lookup only | Rejected | Rejected | Rejected |
| `--log-dir <dir>` | Accepted, ignored | Log root override | Log root override | Rejected | Rejected |
| `--prompt <text>` | Accepted/validated, ignored | Sets `prompt` param | Sets `prompt` param | Rejected | Rejected |
| `--param <name=value>` | Accepted/validated, ignored | Repeatable param | Repeatable param | Rejected | Rejected |
| `--isolate` | Rejected | Private snapshot | Rejected | Rejected | Rejected |
| `--no-isolate` | Rejected | Work in place | Work in place | Rejected | Rejected |
| `--auto-apply` | Rejected | Isolate and publish on success | Rejected | Rejected | Publish on success (isolated runs only) |
| `--no-auto-apply` | Rejected | Disable automatic publication | Rejected | Rejected | Disable automatic publication |
| `--dry-run` | Accepted, ignored | Dry-run mode | Rejected | Rejected | Rejected |
| `--verbose` | Rejected | Full text-mode console output | Rejected | Rejected | Full text-mode console output |
| `--output <text\|jsonl>` | Rejected | Output format | Rejected | Rejected | Output format |

`info` accepts only the workflow or library file (plus help); any other flag is an error.
`check`, `exec`, and `info` require a file argument; `run` accepts a file or
name and opens the interactive workflow picker if neither is given. `resume` requires a `<run_id>`
unless it starts the session picker. `exec` works in place only.
`--output` is supported by `run`, `resume`, `gate`, `apply`,
`discard` and `doctor`; its default is `text`, and `jsonl` selects
NDJSON stdout output. `view` accepts `--output tree|graph|json` instead. `--verbose` is supported by `run` (including `--dry-run`)
and by `resume`. It expands text output and stderr excerpts, but does not
change JSONL events. `check`, `exec` and `info` reject it.

### `dfl fmt`

Choose one mode:

| Command | Input and result |
| --- | --- |
| `dfl fmt FILE...` | Format one or more files in place. |
| `dfl fmt --check FILE...` | Do not write files. Exit with status 0 if all files are formatted, 1 if any differ or an error occurs. |
| `dfl fmt --stdout FILE` | Print one formatted file to stdout without changing it. |
| `dfl fmt --stdin` | Read source from stdin and write formatted source to stdout. Do not supply a file name. |

All four modes accept `--width N` and `--config PATH`. Use a positive integer
for the width in columns.

- With `--width N`, DFL uses that width and skips startup settings entirely,
  even if you also specify `--config PATH`. The path need not exist.
- Otherwise, DFL uses the [startup config](#config-lookup-and-precedence).
  Before reading input, `fmt` rejects any configured `:adapter` other than
  `pi` or `codex`. If the configured adapter (default: `pi`) defines `:models`,
  the `model` in `:agent-vars` must name one of its profiles. `fmt` ignores
  `$DFL_ADAPTER`.
  Add `(set :format-width 100)` to `init.dfl` to target 100 columns. Without
  this setting, the target is 80. Editor rulers do not affect the target.

For example, preview at 100 columns, then format and validate with a local config:

```sh
dfl fmt --width 100 --stdout brief.dfl
dfl fmt --config init.dfl brief.dfl init.dfl
dfl check brief.dfl --config init.dfl
```

Use `--check` in CI or a read-only review. It reports paths that need
formatting on stderr. For format on save, send the editor buffer to
`dfl fmt --stdin` and replace it only on success.

In-place formatting requires regular files, not symlinks. DFL reads and
parses all inputs before writing any file. It refuses to replace read-only
files or, on Unix, files with multiple hard links. A write failure does not
roll back earlier replacements.

The formatter uses two spaces per indentation level. Width is not a hard limit.
It preserves comments, form order and string values. It can change string notation,
using escapes when a [block string](language.md#block-strings) cannot represent
the value. It wraps long ordinary strings at spaces with a trailing `\` so the
value stays the same. It does not wrap text inside block strings or split long
words. A second pass at the same width produces identical bytes.

Within each `include`, `fmt` sorts items by parsed path (ascending, case-sensitive,
locale-independent), then by prefix (unprefixed first). It keeps duplicates
and moves attached comments with their items. A single item stays inline if
it fits. Multiple items each start on a separate indented line. Separate
includes stay separate and in place. DFL formats only the supplied files:
it does not resolve paths or locators, load resources or inline imports.

`fmt` checks only the syntax of formatting inputs. An unclosed string prevents
formatting, but an unknown form can still format successfully. Listing a config
as an input does not select it as the startup config. DFL does not run workflow
steps. Run `dfl check` separately for validation.

### `dfl doctor`

```text
dfl doctor [--workspace <dir>] [--config <path>] [--adapter pi|codex] [--output text|jsonl]
```

Check the local setup without a workflow. DFL takes no file argument, runs
no commands, makes no network requests and writes no files or directories.

- DFL reports the config path and its source, checks syntax and defaults,
  and checks model profiles and `:agent-vars`. A missing default config is
  informational. A missing explicitly selected config is an error. Missing
  model profiles produce a warning.
- DFL checks executable lookup on `PATH` and execute permissions for the active
  and configured built-in adapters. An unavailable executable is an error for
  the active adapter and a warning for an inactive one. For an external
  `sh -c` command, DFL checks only `sh`, not the command contents. The report
  names environment overrides without printing raw command values.
- DFL checks the workspace (default: current directory), `.dfl/runs`, any
  overridden log root and the optional [workflow directories](#interactive-workflow-picker).
  Like the picker, DFL looks for project workflows under the launch directory,
  not `--workspace`. Missing optional directories are informational.

These checks cannot confirm credentials, model availability or whether
writes will succeed. Use `dfl check` separately to validate a workflow.

The default report is text. With `--output jsonl`, stdout contains one JSON
object per check followed by one summary. For example:

```jsonl
{"type":"check","section":"models","name":"pi","status":"warning","message":"No model profiles configured."}
{"type":"summary","errors":0,"warnings":1}
```

Check statuses are `ok`, `info`, `warning` and `error`. The summary counts
are numbers. Exit status is `1` if any check reports an error, otherwise `0`.

### `dfl check`

DFL validates the startup configuration first. It treats the target as a
config if any top-level list after the first form starts with `set` or
`adapter`. Otherwise it checks a workflow, library or test suite. A decorated terminal replaces
`ok` with `✓` in these success lines:

| Target | Output |
| --- | --- |
| Workflow | `ok <file>  agents <A>  statements <S>` |
| Config | `ok <file>  config  forms <N>` |

**Test suite.** DFL validates the test syntax and loads the referenced workflows.
It does not execute cases or evaluate expectations.

**Workflow or library.** DFL loads all transitive [includes and locators](language.md#locators),
including resources in agent text and JSON specs, resource-located `run-script`
targets and resource-located `run-file` children, even for agents that never
run. Resource-located `run-file` children are loaded, validated and
fingerprinted at check time. It validates all spec declarations and references
without opening target documents. Diagnostics identify the source, line,
column and include chain. Conflicts identify both origins; resource and
locator errors identify the option and path. DFL checks syntax, static
semantics and all agent profile references against the selected startup
profiles, including those of imported agents in nested resource workflows.
Repeated calls to the same child do not repeat identical profile warnings.
The agent and statement counts describe only the root program.
Both adapters check the syntax of both flag lists. With Codex
selected, DFL skips three Pi conflicts: empty `:tools` with non-empty `:mcp`,
empty `:mcp` with `mcp__` tool patterns, and MCP with agent
`--no-extensions`/`-ne`. Pi and external commands retain those checks. See
[model warnings and errors](#model-profiles-and-defaults).

For static imports in workflows and libraries, `dfl check` uses `--workspace`
as the base workspace (default: launch directory). The workflow header's
`:workspace`, if present, selects a subdirectory of that base as the program
workspace. `(include "lib.dfl")` resolves from the program workspace, while
`(include #"lib.dfl")` resolves from the directory of the declaring file.

**Config.** DFL parses and evaluates the target independently. It checks
keys, types, adapter sections, section commands, flag lists, required profiles
and the selected adapter's global defaults. CLI and environment adapter
overrides apply to the target, not just to startup. `<N>` counts each `set`
key/value pair and each adapter section. A bare `(dfl 1)` is valid at startup
but has no config forms, so `check` rejects it as a workflow with no statements.

**Limits.** `check` does not load workspace- or artifact-located `run-file`
children, resolve skills, invoke adapters or build launch arguments. Use a
[dry run](#dry-run) to check the flat `:pi-command` tail, Pi's `--provider`
model requirement or conflicts between global and agent Codex flags for
reached steps.

### `dfl test`

```sh
dfl test
dfl test --scope project
dfl test --scope user
dfl test --scope all
dfl test brief.test.dfl
dfl test brief.test.dfl --integration
dfl test --scope project --integration
```

Without a file, DFL searches recursively in sorted path order. Choose one scope:

| Scope | Suite directories |
| --- | --- |
| `project` (default) | `.dfl/tests/` under the current directory |
| `user` | `~/.dfl/tests/` |
| `all` | Project first, then user. DFL visits an identical root only once. |

Scope selects suites, not workflow dependencies. See [workflow lookup](language.md#test-suites).
Discovery skips symbolic links and nested `.dfl/runs/` directories. The test
roots themselves must not be symbolic links. Each `*.test.dfl` must be a suite.
Other `.dfl` files run only if they start with `(dfl 1 :type test)`. DFL reports
read and syntax errors instead of silently skipping files. It prints each suite
path, continues after failed cases or invalid suites and prints one summary.
If no suites exist in the selected scope, DFL reports this and exits with
status `0`. Do not combine `--scope` with a file.

Specify a file to run one [test suite](language.md#test-suites). A missing
explicit file is an error. The command takes no
configuration, adapter or workspace flags. It does not load `init.dfl`.
The suite supplies the workflow path, parameters, inputs and mock responses
for each case.

Unlike a dry run, `test` evaluates conditions, loops and handlers against
supplied results. For [for-in](language.md#for-in), tests consume mocks and
record calls in input order even with `:parallel` greater than 1. This checks
results, not the timing of concurrent work.
Each case gets a fresh temporary base workspace, not a copy
of the current directory. Tests never launch agents, load adapters, resolve
adapter skills or ask for gate decisions. Use [mocks](language.md#mock-calls)
for agents, gate decisions, shell commands and scripts. Child workflows run
under the same test rules unless replaced by `mock-file`. Parallel branches
run in source order with separate output maps so call order and mock sequences
are repeatable. Tests do not check concurrency.

By default, DFL skips `:integration #t` cases, even with an explicit suite
path. **`--integration` includes both ordinary and integration cases.** It does
not enable real commands globally. Only steps explicitly allowed by
`real-shell` or `real-script` in an integration case execute. For example,
`(real-script build)` allows only the script step named `build`, while
`(real-shell)` allows unnamed shell steps. A missing or exhausted mock never
falls back to running a command. Use [expectations](language.md#expectations)
to inspect calls, file contents and results in either mode.

**Run integration cases only from trusted sources.** Review the selected
suites, workflows, child workflows and scripts first. The temporary directory
is not a sandbox. Commands run with your permissions and can access files
outside it, use available credentials and contact the network. Prefer an
explicit suite path when you only intend to authorize one suite.

DFL prints each case result and a summary to stdout. For example:

```text
PASS  return the edited draft
1 passed, 0 failed
```

DFL exits with status `0` if no tests fail and no errors occur. Invalid suites and failed
cases give a nonzero exit status.

### `dfl view`

    dfl view [<file.dfl>] [--workspace <dir>]
    dfl view <file.dfl> --output tree|graph|json [--workspace <dir>]

Omit the file to select a workflow from the launch picker. The picker does
not ask for parameter values. Interactive previews open in **Graph** view.
The hint names the destination: `[v] Tree` initially, then `[v] Graph`.
Without an interactive terminal, the default is a plain Unicode tree.
An explicit `--output` requires a file and bypasses both the picker and
interactive viewer. It prints a plain tree (`tree`), a flowchart (`graph`)
or one JSON document (`json`) and exits, even in a terminal.

- Press `[v]` (`v/V` or `м/М`), not `[Tab]`, to switch views.
  Both views use source order for `[↑/↓]`,
  including parallel branches and the condition after an `until` body.
- Arrows in the header point to content outside the viewport. Use `[←/→]`
  to pan horizontally and `[j]` or `[k]` to scroll vertically. Resizing the
  terminal brings the selected step back into view.
- Press `[Enter]` for details and `[Enter]` or `[Esc]` to go back. Press `[Esc]` to quit.
- In either view, press `[Space]` to fold or unfold a group or a step with
  details. `[-]` marks an expanded item and `[+]` a folded item. Items without
  a marker cannot fold. Switching views preserves folds and selection.
  Plain output has no fold markers.

Interactive graph cards show up to three lines of the task, command and
workflow description. Press `[Enter]` for the full text, agent instructions,
restrictions and document rules. The details distinguish parallel branches,
alternatives and failure handlers. Plain output does not shorten tasks.

Both views show all declared branches, not a predicted execution trace.
The graph splits parallel work and joins the branches. `until` checks its
condition **after** its body. A `for-in` body appears once in the static
preview; the viewer does not evaluate the list. A dot instead of an arrow separates steps
after a terminal statement. The preview shows authored model profiles,
tasks, commands, path contracts and handlers. Treat the output as source
text: prompts and commands can contain sensitive data.

DFL reads the workflow, libraries and static resource locators without loading
the adapter configuration. It skips Pi-only compatibility checks. Use `dfl check`
for the selected adapter. DFL does not evaluate conditions, expand templates,
check runtime inputs, run commands or agents, or create a run directory.

DFL resolves workspace `run-file` locators from each program workspace,
starting at the current directory or `--workspace`, and resolves resource
locators from the declaring file and its source root. For both kinds of
`run-file`, the preview marks unavailable, invalid, recursive or unsafe children
as `not expanded` at the affected call and continues. This includes children
whose `:isolate` setting conflicts with an ancestor's requirement. An omitted
`:isolate` passes the requirement through. A child's requirement does not
apply to sibling calls. These child errors do not hide the parent from the
`view` picker. `dfl check` and execution still reject
invalid static resource children. The preview stops opening additional
children after 2,000 previewed statements or at the runtime
nesting limit. Artifact locators require a run's artifacts directory and are
shown without expansion outside a run.

#### Workflow JSON schema

The repository includes `schemas/view-v1.schema.json` (JSON Schema Draft
2020-12). Use it to validate the exported document, not the DFL source.
It is self-contained and does not apply to JSONL event streams.

Run `dfl view FILE --output json` for one UTF-8 JSON object and a newline.
`--workspace` sets the base for child resolution. Root errors go
to stderr with a nonzero exit status and no document. Check the exit status
before consuming the output. The export can include sensitive source data:
resource text, prompts, parameter defaults, commands, declared environment
values and absolute paths. DFL does not read adapter credentials or merge the
process environment into the export.

`schema_version` is the integer `1`, independent of `dfl_version` (the source
header). Consumers should ignore additional fields and check the schema version.
A workflow object contains:

- `file` (canonical absolute path), `name`, `description`, `author`, `hidden`,
  `workspace`, `log_dir`, `params`, `agents`, `specs` and `steps`. Absent optional
  strings are `null`. `params` is `null` for open inputs or an array of
  `{name, default, description}` declarations.
- Agents and specs have their qualified `name` and `source` (`file`, one-based
  `line` and `column` at the declaration). Includes are resolved. Agents have
  `import_origin` (diagnostic chain or `null`), `workspace`, `system_prompt`,
  `instructions`, `restrictions`, `model` (`null` or `{profile, thinking}`),
  `tools`, `exclude_tools`, `mcp`, `skills`, `pi_flags` and `codex_flags`. The
  discovery options `tools`, `mcp` and `skills` distinguish absent (`null`)
  from explicitly empty (`[]`). Names and flags are not resolved against config.
- Specs have `format` (`markdown` or `json`). JSON specs include the literal schema text in `schema` (a string).
  Markdown specs have `title` and `sections`. Each section has
  `heading`, `required`, `nonempty`, `min_items`, `values` and `instructions`.

Every step has `type`, `source` and `step_id`. Nested statements use the same
shape. Lists preserve source order. Absent handlers and branches are `null`.

| Type | Additional fields |
| --- | --- |
| `run` | `name` (output key), `agent`, `prompt`, `reads`, `writes`, `retries`, `on_fail` |
| `gate` | `name`, `instructions` (strings), `reads`, `writes` (path arrays), `on_revise`, `on_reject` (each a step or `null`) |
| `shell` | `name`, `command`, `timeout`, `env` (array of `{name, value}`), `on_fail` |
| `validate` | `path`, `on_fail` |
| `run-file` | `name`, `target` (locator path string), `params` (object), `workflow` (nested document), `diagnostic`, `on_fail` |
| `run-script` | `name`, `target` (locator path string), `interpreter`, `args`, `timeout`, `env` (array of `{name, value}`), `on_fail` |
| `seq`, `parallel` | `steps` |
| `if` | `condition`, `then`, `else` |
| `until` | `steps`, `condition`, `max`, `on_limit` |
| `for-in` | `name` (local binding), `items` (literal array of strings or unevaluated expression), `parallel`, `steps` |
| `log`, `fail` | `message` |
| `return` | `value` (expression or `null`) |

A path has `type` (`file` or `artifact`), `path`, `optional` and `spec`.
Conditions, loop sources expressed as strings and return expressions have `type`: `string` and `bool` carry
`value`, `output` and `param` carry `name`, `artifact` carries `path`, and
`call` carries `name` and an array of expressions in `args`. Templates remain
literal. If a child cannot be expanded, `workflow` is `null` and `diagnostic`
explains why. Otherwise `diagnostic` is `null`. This is not a root error.

Match `step_id` with [JSONL events](#jsonl-events) for the same workflow
structure. This opaque string identifies a static call site, not an execution
number. Different calls to the same child have distinct child IDs. Iterations
and retries reuse the ID. Structural edits can change IDs. Use `run_id` and
`step` to correlate individual attempts where available.

### `dfl info`

`info` accepts workflows and libraries. It uses Pi compatibility rules without
loading a config or running steps. It reports the source type and, for
workflows, visibility. Library metadata is not inherited. Other fields:

```text
file: <path>
type: workflow                   # or library
hidden: #f                       # workflows only; #t if hidden
name: <escaped name>              # only if :name is present
description: <escaped text>       # only if :description is present
author: <escaped text>            # only if :author is present
params: (not declared)            # if :params is absent
params: (none)                    # if :params ()
params:
  <name>  required                # entries in declaration order
  <name>  default="<escaped>"  <escaped description>
```

Escaping for `info` and the picker turns `\` into `\\`, `"` into `\"`, LF into
`\n`, CR into `\r`, and tab into `\t`. `:description` appears on the parameter
line only when present. A workflow with `:params` entries prints the header
line `params:` followed by one line per parameter in declaration order.

### `dfl run`

```sh
dfl run review                    # Look for review.dfl in both workflow directories
dfl run review --scope project    # <launch_cwd>/.dfl/workflows/review.dfl
dfl run review --scope user       # $HOME/.dfl/workflows/review.dfl
dfl run review.dfl                # Explicit file in the launch directory
dfl run                           # Browse visible workflows
```

A bare `NAME` matches the filename without `.dfl`, not the header's `:name`.
DFL checks only regular files named `NAME.dfl` directly in the two directories
above, skipping symlinked files. Without a nonempty `HOME`, unscoped lookup
checks only the project and `--scope user` fails. `--workspace` changes the
execution base, not where DFL looks. An argument ending in `.dfl`
or containing `/` is a path, with no fallback to name lookup. Use `./review`
for an extensionless file in the current directory.

- One match runs directly, even with `:hidden #t`. No match is an error.
- If both match, DFL asks which path to run (project first, user second) on
  stderr when stdin and stderr are terminals. Otherwise it fails and suggests
  both scope options. Neither copy takes precedence. DFL loads and validates
  only the selected file.
- For scripts, pin the directory with `--scope project` or `--scope user`.
  DFL never falls back to the other directory. `run` rejects `--scope` with a
  path or no target, repeated scopes and `--scope all`.

A named launch uses the same parameter checks as an explicit path. Even when
choosing between two matches, supply required inputs with `--param` or `--prompt`.

`run`, `exec` and `run-file` accept explicit hidden workflows but reject libraries,
including during dry runs. Each workflow loads its own declarations before
its first step. Includes, libraries, resource locators and loaded resources
create no steps, outputs or adapter calls. A dry run shows the resulting agent
settings.

With a file, `run` loads the startup config, validates the workflow, requires
the effective workspace to be an existing directory, applies the parameter
contract, and executes statements. Errors before a resumable journal/run setup
exists (CLI/config/read/parse/validation/parameter errors) produce empty
stdout, `error: ...` on stderr, and exit code `1`; a startup failure after the
journal is created (for example log-file setup failure) prints the failed done
summary and resume hint. Parameters follow the
language contract: with `:params`, missing required or unknown parameters fail
before run directories are created; `:params ()` rejects any parameter;
without `:params`, open mode applies. `run-file` applies the child's contract
before the child body and reports child errors through `:on-fail` if present.

With no target, `run` enters the interactive picker described below before any
interpreter execution. All `run` flags except `--scope` remain available.
The selected workflow uses the same base
workspace (`cwd`/`--workspace`), not the
workflow file's directory, unless the header/agent changes it.

#### Dry run

A dry run uses the original workspace even with `--isolate` or `--auto-apply`.
It creates no snapshot and never publishes changes.

`dfl run <file.dfl> --dry-run` or `dfl run NAME --dry-run` follows control flow and checks effective
parameters, workspaces, model references, required reads, prompt templates,
static resource locators and skills. It creates the run directory with
`artifacts/` and `tmp/` but no logs or journal. It does not launch agents,
spawn shell or script processes, create declared outputs or verify `:writes`.
A later required read can therefore fail if it depends on a file that a skipped
step would create. For `run-script`, dry-run resolves and checks that the
target is an existing regular file and previews the interpreter, arguments,
environment and timeout without spawning the script.

Before previewing a `gate`, DFL checks that all required inputs and any
present optional inputs are regular files. It does not open a request.

Reached [contracted inputs and `validate`](#document-contracts) use real files,
even after a skipped producer. DFL previews output rules, checks adapter
support for corrections and shows the retry budget without opening a session.
Use `--verbose` or `--output jsonl` for the full task and contract block;
compact text shows only the first prompt line.

Unavailable required outputs in templates and `(output "name")` become
`<output:name>`. Unavailable optional outputs expand to an empty string.
If a `for-in` source depends on an unavailable output, DFL skips the body
rather than parsing preview text as JSON. It still checks available sources,
including real files. Missing files are not unresolved outputs.
As in a normal run, a blank `run` prompt or `shell` command after expansion
fails the step. `(param "name")` reads the effective parameter. A reached
`return` evaluates its expression, emits its event and ends the current
program. A reached `fail` stops the dry run with its message.

| Adapter | Argument checks and preview |
| --- | --- |
| Pi | Builds the argument list and checks model, provider and MCP compatibility. |
| Codex | Checks the executable, combined flags and selected skill files. Builds static `app-server --stdio` arguments without running MCP discovery. |
| External | Does not parse the shell command. No argument preview; JSONL `argv` is `null`. |

See the [text preview](#dry-run-preview) and [dry-run JSONL schema](#dry-run-jsonl).

### `dfl exec`

`exec` loads the startup config, validates the workflow, requires the
effective workspace to be an existing directory, applies the parameter
contract, and executes the workflow from an explicit file argument (no
interactive picker). Its stdout is reserved for the root program's `return`
value: it prints the returned text as-is and appends one trailing newline when
the text does not already end with one. `(return)`, an empty or
whitespace-only return value, or a run that finishes without executing
`return` prints nothing and exits `0`.

All ordinary console output is suppressed in `exec` mode: no run header, step
lines, tool previews, spinner, terminal title, `return` event, or final `done`
summary is written to stdout. Errors and warnings still go to stderr as usual,
with the same exit codes (`0`, `1`, and `130` for interrupted runs). External
`:agent-command` stdout is routed to stderr so it cannot leak into the returned
value. Logs, `artifacts/`, and `tmp/` are still created under the run directory
as in `run`, but `exec` does not create a resumable journal, lock, or locator,
so its runs cannot be resumed with `dfl resume`. `--dry-run`, `--verbose`, and
`--output` are rejected by `exec`. It runs in place only. If isolation or
automatic publication is enabled in the config, pass `--no-isolate` to
confirm direct execution. `exec` rejects both automatic publication flags.
A workflow requiring isolation (`:isolate #t`) cannot run with `exec`,
even with `--no-isolate`.

### Run isolation

By default, `dfl run` works in place. In a Git project, choose how to handle edits:

| Goal | One run | Default in `init.dfl` |
| --- | --- | --- |
| Review before publishing | `dfl run FILE --isolate --no-auto-apply` | `(set :isolate #t :auto-apply #f)` |
| Publish automatically on success | `dfl run FILE --auto-apply` | `(set :auto-apply #t)` |
| Require direct execution | `dfl run FILE --no-isolate` | `(set :isolate #f)` |

By default the mode is unspecified and automatic publication is off.
Automatic publication implies isolation.
Do not combine `:auto-apply #t` with `:isolate #f` in the same configuration,
or `--auto-apply` with `--no-isolate` on the command line.
CLI flags override configuration. `--isolate` keeps the configured publication
policy. `--no-auto-apply` disables automatic publication but keeps isolation
if enabled. `--no-isolate` disables both. If either setting enables isolation,
`dfl exec` requires explicit `--no-isolate`.

A [workflow header](language.md#program-and-header) can require isolation
(`:isolate #t`) or direct execution (`:isolate #f`). Omitting the key allows
either. Resolve the mode for `dfl run` as follows:

1. Use `--isolate`, `--auto-apply` or `--no-isolate` if supplied.
2. Otherwise use an explicit `:isolate` setting in `init.dfl` or the isolation
   implied by `(set :auto-apply #t)`. `--no-auto-apply` alone selects no mode.
3. If neither source selects a mode, use the root workflow's requirement,
   or run directly if it has none.

DFL rejects a conflict with the root requirement before running any steps.
For example, `--no-auto-apply` alone lets a workflow requiring isolation run
privately with an empty config, but not with `(set :isolate #f)`. Each
`run-file` child inherits the same mode. DFL checks compatibility when loading
the child, before executing its steps. A workflow cannot set `:auto-apply`.

DFL takes a snapshot of the resolved program workspace, not necessarily
its entire repository. It uses current file contents, including edits,
deletions and nonignored untracked files. Isolated runs keep the
original repository's `core.ignoreCase` setting and launch-time rules from
`.git/info/exclude`, the effective `core.excludesFile` (or Git's default
global ignore file), and `.gitignore` files above the workspace. Changes to
the private repository's exclude settings do not override these saved rules.

Git matches those rules and the workspace's current `.gitignore` files at
their original repository paths. If a `.gitignore` file is itself ignored,
DFL saves its rules separately for use when no private copy exists. Ignore
rules do not hide tracked files restored after they were missing at launch.

Workspace snapshots exclude ignored untracked files and `.dfl/runs`
directories at any depth, even
when Git tracks their contents. This exclusion does not extend to nested
`.dfl/runs` paths in user artifacts.

The private Git repository starts from that snapshot, not the original
commit history or staging area. If Git or the snapshot is
unavailable, an isolated run stops before executing any step. It never falls
back to the original workspace. Snapshots require UTF-8 paths, regular
files, directories or relative symlinks without `..`. Submodules and special
files are not supported. Git records executable bits, not full permissions.

Agents, shell and script steps, child workflows and parallel branches share
one private workspace. A later step sees earlier edits. **This is not a sandbox.** A
command can still access other paths, call services or change external state.
Keep run data private: even ordinary
Git runs can store copies of working files for comparison.

#### Inspect changes

Replace `ID` with a run ID. For the commands below, use the original
base directory or pass `--workspace DIR` to locate the run. You can inspect
files during execution, without waiting for the current step to finish.

For direct runs, `dfl workspace`, `dfl diff` and **[3] Changes** also work
when `.dfl` links to a directory inside the program workspace. The entire
link chain must stay inside that workspace, even if the final target is
unchanged. If `.dfl` points to `state`, snapshots exclude `state/runs` but
still include other eligible files in `state`. Isolated runs do not allow
this redirection.

- `dfl workspace ID` prints the absolute execution directory. For an isolated
  run this is `<original_program_workspace>/.dfl/runs/ID/workspace/`.
- `dfl diff ID` compares the initial snapshot with the live workspace. It
  includes new nonignored files, not artifact changes. It does not compare
  against `HEAD`. In place, it includes edits made by **any** process since
  launch. Without a Git baseline, ordinary runs still work but no patch is
  available.
  For isolated runs, this shows the overall private diff, not the result of
  merging it into the original worktree.

#### Recover or publish isolated work

After execution stops, `dfl resume ID` and dashboard Retry use the journal
and [saved sources](#source-snapshots) to skip completed work. Partial edits
remain in the workspace and artifacts. An isolated run must still be `pending`.
Resume uses the saved publication policy. Supply `--auto-apply` or
`--no-auto-apply` to change it for this and subsequent resumes. You cannot
turn on automatic publication for a direct run.

**Automatic publication requires successful execution.** Failure, interruption,
suspension at a gate and rejection all leave isolated edits private. Once the
run stops with publication `pending`, you can still review `dfl diff ID` and
explicitly publish partial edits with `dfl apply ID`. **This prevents resume
and does not approve a pending gate.** Both publication modes use the same checks.
The dashboard distinguishes execution status from publication status.
A nonzero exit does **not** mean the original workspace is unchanged. Check
whether publication is still `pending` or has reached `conflicted`.

##### Apply once

DFL publishes a run at most once. Only `pending` runs are eligible. This
also applies to older runs: even if an older version reversed a publication,
DFL cannot publish that run again. Use Git to manage published edits.

Manual and automatic publication require the original repository and branch.
If an older run did not record them at launch, DFL refuses publication and
leaves the run `pending`. You can still review it with `dfl diff ID` or
remove the private workspace with `dfl discard ID`. A saved transaction can
be used to recover an interrupted publication, not to start a new one.

For each file changed in isolation, DFL performs a three-way merge using the
**launch snapshot** (base), the **current original worktree** (ours) and the
**isolated result** (theirs). The base includes local edits at launch; it is
not necessarily `HEAD`. Independent edits to the same file can merge cleanly.

**Before writing**, DFL checks every path. It refuses unsafe paths, including
symlink changes and unsafe parent directories, an already unmerged Git index,
or a conflict that would overwrite a unique staged version of that file.
These refusals leave publication `pending`. Fix the cause before retrying
`dfl apply ID`. If automatic publication was refused, execution is already
complete. Do not rerun the workflow. DFL does not publish empty directories.

**Clean merge (`applied`).** DFL updates the worktree without touching the Git
index. It skips files that already match the result. If the Git mode is
unchanged, DFL preserves the destination's read, write and execute permissions.
Turning on owner execute grants execute permission to each class with read
access; turning it off clears all execute bits. New files keep the private
workspace's read, write and execute permissions.

##### Resolve a published conflict

**Merge conflict (`conflicted`).** DFL publishes **all** changes, including
clean merges, reports `apply_conflict` and exits `1`. Only conflicting paths
receive unmerged Git index entries: stage 1 is the base, 2 is ours and 3 is
theirs. A missing side has no entry. In the worktree, text conflicts have
markers, delete/modify conflicts keep the modified file, and binary conflicts
preserve both the local file contents and permissions.

1. Run `git status` in the original repository. Review clean changes too.
2. Edit each conflicted file or choose the version to keep. Use `git add -- PATH`
   to record the resolved file or `git rm -- PATH` to accept a deletion.
3. Check `git status` for remaining unmerged paths. DFL does not start a Git
   merge or create a merge commit. There is no `--continue` or `--abort` step.

`conflicted` is a terminal record of publication, not a live view of Git.
Resolving every path does not change it. You cannot retry apply or resume
that run.

##### Discard

`dfl discard ID` removes the private workspace, its comparison data and the
verified private directories of unfinished [correction sessions](#correction-sessions)
recorded in the run journal. It keeps the journal, logs, published changes
and history in the original `CODEX_HOME`. If cleanup is interrupted, repeat
`dfl discard ID` to finish it. Discard prevents resume and apply. The status
becomes `discarded`. Discard is not secure erasure.

DFL uses run and project locks for publication. Avoid concurrent edits:
updates are not atomic across files. After interruption, the next apply,
discard or resume on that run checks for unfinished work
before proceeding. If recovery cannot safely restore a path, preserve the
backups under `apply.pending/` for manual recovery.

`apply` and `discard` accept `--output text|jsonl`. See
[JSONL events](#jsonl-events) for the publication events.

### Interactive sessions

On 64-bit x86 and Arm macOS and Linux (glibc or musl), foreground
`dfl run` and `dfl resume` commands use session controls when
output is text (the default), stdin and stdout are both TTYs, and `TERM` is
not `dumb`. These controls do not apply to `--dry-run`, `--output jsonl` or
`dfl exec`. Outside this mode, execution never waits for a session key.
The [workflow picker](#interactive-workflow-picker) for `dfl run` without a
target has separate terminal requirements. For review keys when a workflow
suspends, see [`dfl gate`](#dfl-gate).

**Shortcut notation.** Brackets name keys: `[Enter]` means press Enter,
`[↑/↓]` means either arrow and `[Ctrl+R]` means hold Ctrl and press R.
Letter commands in the dashboard, previews, pickers and gate review accept
both cases on English and Russian layouts. Use the same physical key: for
example, `[a]` accepts `a`, `A`, `ф` or `Ф`. At a gate, `[c]` also accepts `с`
and `[r]` accepts `к`. In the pickers, press `/`, `?`, `.`, `,`, `ё` or `Ё`
to start a search.
DFL does not translate or change the case of text in search fields, gate
comments or rerun inputs. Ctrl shortcuts work only if the terminal sends
the corresponding control code for the active layout.

The default live screen fits the terminal. Follow highlights the newest running
step in Tree and Graph. With color disabled, look for the ▶ marker.
In Tree, status colors and the selection background apply only to step labels.
Connectors stay dim in the dashboard, run history and interactive previews.
The header shows `[1] Workflow`, `[2] Result`, `[3] Changes` and `[4] Artifacts`.
Workflow starts in Tree. Press `[v]` (`v/V` or `м/М`) in Workflow to switch
between Tree and Graph without changing the selected step or follow setting.
Switching tabs preserves the Workflow view, selection and follow setting.
The metadata row starts with `Run: <id>` on every tab, including Changes,
both while the workflow runs and after it finishes.
For isolated runs, the dashboard shows the original project workspace and
Git branch recorded when DFL created the run, not the private workspace or
its branch. The dashboard labels runs without isolation as `direct`.
Press a number to select a tab. `[Tab]` cycles forward and `[Shift+Tab]` cycles
backward during execution, after execution and in read-only sessions.
The ▶ marker identifies the active tab. Result shows available output while
work continues. Use `[↑/↓]` to scroll Result or select a step, `[←/→]` to pan,
`[Space]` to fold and `[Enter]` to inspect the selected step from Tree, Graph
or Result. Finishing or interrupting a run preserves the view, selection,
folds and scroll position. `[Esc]` closes Details and returns to the active tab.
In Tree and Graph, press `[f]` to follow again. [Changes](#changes-tab) has
separate controls for browsing files and managing isolated runs.

On exit, the live dashboard prints a report in terminal scrollback. It lists
calls and elapsed time by agent, reported tokens and cost, log and artifact
paths, and the applicable recovery command. `dfl resume` opens completed runs
read-only. Isolated runs show **Publication** separately from the execution
outcome and include the change summary when available.

When `(fail "message")` stops a workflow, the report shows the message once
as **Reason** below the title. Without a dashboard, DFL prints the message to
stderr. Both paths exit with code 1. Runtime errors still include their phase
and source location when available.

The report covers the current invocation, including retries and work on both
sides of a foreground gate. A fresh run or a separate `dfl resume` starts new
counters. Total time measures execution, not time spent reviewing a gate or
browsing results. Agent times can overlap. Step counts include subprocess
attempts, not subsequent document checks.

Result uses the full content area for output. It has no Activity panel.
It shows a Pi or Codex answer only after that call passes its output checks.
If all attempts fail, no answer appears for that call, even if `:on-fail`
succeeds. Streamed text, JSONL and diagnostic logs still cover every attempt.
Like Details, it opens at the end and follows new output. Press `[↑]` to read
earlier lines. Scroll back to the end with `[↓]` to resume following.
In Tree and Graph, Activity automatically shows the latest events for the
selected step alongside a preview of its answer. It never takes focus.
In Graph, Activity shrinks to keep the selected card visible. It disappears
if fewer than two rows remain for its heading and an event.
Press `[Enter]` to open Details at the end of the selected step's output.
The log starts collapsed each time. Press `[l]` to expand it or press `[l]` again
to collapse it. This works during execution, after execution and in read-only
sessions. Press `[↑]` to read earlier lines without following new output. Scroll
back to the end with `[↓]` to resume following. Activity shows the branch for
`if`, the iteration number, limit and condition result for `until`, and progress
for sequences and parallel branches. Unvisited steps show `Not visited`.
Details shows compact tool calls before the full answer, using the same
[Codex labels](#codex-events-and-usage) as Activity. For Pi, compact Details
shows paths inside the recorded session directory relative to that directory.
External paths stay absolute. Press `[l]` to see the original paths,
shell commands, formatted arguments, text results,
diffs, errors and intermediate Markdown messages. For Pi and Codex, DFL reads
the attempt's agent log when you open Details. If a Codex tool completion
has no matching start, Details uses the recorded arguments or known input
fields such as `command` and `path`. Successful results stay hidden until
you expand the log. Failed calls show error messages in both views, even
when Codex records a `null` result.

While a step runs, Details previews assistant text as it arrives. Expand the
log with `[l]` to also see partial Pi tool results and Codex command output.
DFL keeps the most recent 16 KiB per preview for up to 32 in-flight items.
Completed messages and tool results replace their previews. Partial text is
not a workflow output or a Result entry.

When the log contains a visible Pi thinking block or Codex reasoning summary,
Details offers `[t] show thinking` (`t/T` or `е/Е`). Press it again to hide
these blocks. They start hidden each time you open Details, independently of
`[l]`. They appear in log order, update as events arrive and remain available
when reviewing saved runs. DFL skips redacted blocks and does not request
additional data from the model. Activity and Result are unchanged.
If the file is unavailable, DFL shows `Log unavailable` and any saved activity.
The answer uses Markdown formatting. A spinner marks each
running step and active tool. The tree is a static preview with live status:
○ not visited, ✓ completed, ✗ failed,
■ interrupted. For `for-in`, the dashboard shows iteration progress against
the list length. With concurrent iterations, the input position is not a
count of completed items. In Tree and Graph, `until` shows the current iteration and
limit (for example, `2/5`). Each iteration starts with all steps inside that
loop marked `Not visited`. Their status, time, Activity and answers reflect
only the current iteration. On resume, completed steps in the current iteration appear
as `restored`. Read-only history keeps separate executions. Both views use
`step_addr` to show the log and duration of the attempt whose result DFL
accepted, including a resumed correction. An earlier successful process may
have failed an output check. For older logs without execution addresses,
DFL matches attempts in order by static step ID, timestamp and outcome.
Children generated during execution may not appear in the preview.

| State | Action |
| --- | --- |
| Running in any view, including Details | `[Ctrl+C]` stops active work and sets the status to Interrupted. SIGTERM exits without waiting for input. |
| Interrupted | Press `[r]` to resume from the journal. DFL skips completed work and restarts the interrupted step. Press `[Ctrl+R]` to open the rerun menu instead. |
| Failed | Press `[r]` to retry unfinished work in the same run, or `[Ctrl+R]` to start over from the rerun menu. Retry uses `dfl resume` semantics: completed steps, including successful `parallel` branches, are marked `restored`. Partial edits remain in place. Applying or discarding private changes disables Retry. |
| Completed | Press `[r]` to open the rerun menu. |
| Rerun menu | Review the previous inputs. Use `[←/→]` and `[Backspace]` to edit, `[Ctrl+U]` to clear, `[Enter]` to advance, `[↑]` to go back and `[Esc]` to cancel. Press `[Enter]` on the confirmation screen to start over with a new run ID. Without inputs, the menu opens directly on that screen. |
| Completed, Failed or Interrupted | Scroll with `[↑/↓]`. Press `[1]`–`[4]` to open Workflow, Result, Changes or Artifacts. `[Tab]` cycles forward and `[Shift+Tab]` backward. Press `[q]` or `[Ctrl+C]` to exit. DFL may [warn about pending changes](#changes-tab) first. Exit codes are 0 for success, 1 for failure and 130 for interruption. |
| Viewing a completed run | Workflow opens in Tree with recorded steps and Activity. Press `[2]` for Result. Only `[q]` appears as an exit shortcut. Both `[q]` and `[Ctrl+C]` close the view with code 0. Neither `[r]` nor `[Ctrl+R]` starts work. |

After completion, failure or interruption, a persistent status line replaces
the running steps above the statistics. A green dot next to Result and a hint
to press `[2]` appear until you view the final result. If Result is already open,
it updates without an unread marker. The marker is independent of
[interactive notifications](#interactive-notifications).

Rerun uses the same workflow path and settings but takes a fresh
[source snapshot](#source-snapshots). Use Retry to keep the previous sources.
If the workflow's `:log-dir` changed after a resume, launch with `dfl run`
instead: the journal saves the effective log directory, not its precedence.
To resume after exiting, use `dfl resume <run_id>`. Statistics stay above the
keyboard hints while you scroll or switch views. Above the statistics, each
running agent, shell or script has its own row with the elapsed time followed
by the step number and name.
A named `run` shows the call name followed by the agent in parentheses, as in
`audit (reviewer)  smart · high`. An unnamed `run` shows just the agent name
before the settings, as in `reviewer  smart · high`. The settings show the DFL
profile alias (`smart`) and the effective thinking level (`high`). DFL omits
unavailable settings. When known, the resolved model name appears in dim text
at the very end of the row, after the alias and thinking level. Active tools
appear immediately after the step name so long model names cannot push them
off the right edge. New activity does not evict a running tool from the row.
Selecting another step does not change these rows. The dashboard keeps at least half
the remaining space for the selected view. If not all steps fit, the last
available status row shows how many are hidden. The rows update as steps
finish or you resize the terminal.
During execution the `stats` footer shows elapsed time in whole seconds
(`43s`, `43m09s`, `1h02m03s`) and available usage. Hours do not reset at 24.
After execution it shows duration and step counts, plus tokens, reported cost,
tool calls and turns for built-in agents.
Successful results omit failed attempts and tool diagnostics. Inspect Activity,
step details or logs for diagnostics. Short terminals show the first statistics that fit. The normal terminal retains the summary after you close the screen.
`--verbose` streams text and exits without a result screen. `[Ctrl+C]` during
verbose execution exits with code 130.

DFL waits for child processes to stop. Before you retry, check for partial
changes: DFL does not undo them,
and restarting the step can repeat its side effects.

#### Artifacts tab

Press `[4]` to browse the current run's `artifacts/` directory, including at a gate.
Use `[↑/↓]` to select a file and `[Enter]` to toggle a directory or open a
full-width, scrollable text view. `[Esc]` returns to the tree. At 80 columns
or more, the right pane previews up to 64 KiB. Both views format `.md` files
like agent results, including headings, lists, tables and fenced code blocks.
Both views indent valid `.json` files up to 64 KiB and display escaped Unicode
as readable text. Larger files, incomplete JSON and values that would expand
beyond 512 KiB with indentation appear as plain text.
The editor opens the original source. Symbolic links are omitted.
After execution stops, press `[e]` to open the actual file in `$VISUAL`,
`$EDITOR` or `vi`, in that order. Live execution and history are read-only.
At a gate, only files declared writable by the gate can be edited.

#### Changes tab

Press `[3]` to inspect [workspace edits](#inspect-changes) as they happen.
Direct and isolated runs both show the overall diff since launch. Browsing
is read-only. **DIFF** on the right previews the selected file. Narrow
terminals use a compact layout. `No changes` means the diff is empty. A file
can show `+0 -0` for a binary edit or a permission change.
- **FILES:** Use `[↑/↓]` to select a file and update the preview. Each row shows
  added (A), modified (M) or deleted (D) and the counts of added and removed
  lines (`+N -N`). Press `[Enter]` for a full-screen diff.
- **Full-screen diff:** Scroll with `[↑/↓]`, page down with `[Space]` or up with
  `[Backspace]`, and switch files with `[←/→]`. Press `[Esc]` to return to **FILES**.

**[o] Open external** is optional. To enable it, configure a graphical
file comparison tool in `init.dfl`. For example, on macOS with Xcode:

```scheme
(set :diff-command ("opendiff" "{{before}}" "{{after}}"))
```

DFL runs the executable directly, without a shell. Supply `{{before}}` and
`{{after}}` as separate, complete arguments, not embedded in flags or paths.
There is no default command. DFL launches the GUI viewer detached. You can
open another comparison or exit DFL without closing the viewer.

Press `o`/`O` or `щ`/`Щ` in the file list or full-screen diff, on the dashboard
or at a gate, to compare **only the selected file**. Each press exports two
fresh regular files: `{{before}}` shows the file at launch and `{{after}}`
shows it now. For an addition, `{{before}}` is empty; for a deletion,
`{{after}}` is empty. Symlinks appear as text containing their targets.

These private temporary snapshots do not refresh as work continues. DFL
never writes viewer edits back. On each export, DFL removes snapshots older
than 24 hours, so copies can remain on disk after DFL exits.

The dashboard shows publication status separately from execution status.
After an isolated run stops, **Changes** offers only the publication actions
available for that status. History and the full-screen diff have none.
**Apply and Discard affect the whole run, not just the selected file.**
Review the target and effect, then press `[Enter]` to confirm or `[Esc]` to cancel.

When an isolated run stops with publication **Private**, the writable
dashboard highlights **[p] Apply to workspace** on every tab except in the
full-screen diff. Press `[p]` to open the confirmation, then `[Enter]` to apply.

In this state, pressing `[q]` or `[Ctrl+C]` to exit checks the whole workspace
against the initial snapshot, regardless of the selected file.
If DFL finds changes or cannot determine whether the workspace changed,
it shows a warning:

- Press `[Esc]` to return to the dashboard.
- Press `[3]` (**Review**) to open **Changes**.
- Press `[p]` to open the **Apply to workspace** confirmation.
- Press `[q]` again to exit without applying. DFL keeps the run and its edits.

DFL skips this warning for an empty diff, direct runs, read-only history,
other publication states and noninteractive sessions.

| Key | Action | When available |
| --- | --- | --- |
| `[p]` (з) | **Apply to workspace** merges all private changes into the original worktree. Applying partial edits disables resume. | Private |
| `[d]` (в) | Discard the private workspace. Published changes stay in place. Recovery ends. | Any isolated run not yet discarded |

For **Conflicted** runs, [resolve conflicts in Git](#resolve-a-published-conflict).
**Discarded** runs have no actions. The same [publication and recovery
checks](#recover-or-publish-isolated-work) apply as on the command line.

### `dfl gate`

```text
dfl gate [ID [approve|revise|reject|refresh] [comment]] [--file FILE] [--request RID] [--output text|jsonl] [--workspace DIR]
dfl gate ID approve [--select ID ...] [--custom TEXT] [--request RID] [--output text|jsonl] [--workspace DIR]
```

At a [gate](language.md#gate), the workflow engine saves the request, marks
the run `waiting` and releases the run lock. Only the CLI prompts for input.
No agent or polling process needs to stay connected.

For direct runs, you can review and answer requests when `.dfl` is a symlink
that resolves inside the program workspace. Isolated runs require the run
directory to stay at its original path without redirection.

**Pending gates inbox.** In a foreground terminal (TTY) with text output,
`dfl gate` opens **Pending gates**. Use `[↑/↓]` to select a request, `[/]` to
search and `[Enter]` to open the selected request. Press `[q]` or `[Esc]` to close
the inbox without answering.

**Full-screen review.** To go straight to a run’s pending request, use
`dfl gate ID`. In the same terminal mode, `dfl run` and `dfl resume` open
this screen automatically when they reach a gate. Read the instructions
and inspect the materials before deciding. The header shows whether edits
are **direct** (in the original workspace) or **isolated** (in a private
copy). For isolated runs it also shows whether publication is **manual**
or **automatic** on success. Review the private files, not the originals.
A publication override on `dfl resume` is saved before review, even if you
leave with `[q]`. If another process changes the policy while you review,
reopen the gate before submitting a decision.

| Key | Action |
| --- | --- |
| `[↑/↓]` | Scroll the selected document. |
| `[←/→]` or `[Tab]` | Switch between review materials. |
| `[3]` | Open **[3] Changes**, a read-only workspace diff. Use `[↑/↓]` to select a file, `[Enter]` to open it and `[↑/↓]` to scroll the full diff. With `:diff-command`, `[o]` [opens the selected file externally](#changes-tab) in either view. Return to review with `[Esc]` or `[3]`. |
| `[4]` | Open [Artifacts](#artifacts-tab). Press `[4]` or `[Esc]` from the tree to return to review. |
| `[d]` | Toggle the full path and document contracts for the review. |
| `[e]` | Edit the selected file if declared in `:writes`. DFL refreshes the request when the editor closes. |
| `[f]` | Refresh the request after editing elsewhere. |
| `[c]` | Request changes (`revise`). Requires `:on-revise` and a nonblank comment. |
| `[r]` | Reject, optionally giving a reason. Rejection does not undo edits. |
| `[a]` | At an ordinary gate, approve and continue the workflow if the checks pass. Approval does not itself publish changes. |
| `[q]` or `[Esc]` | Suspend without a decision. The request stays pending (exit `3`). |

**[Gate choices](language.md#gate-choices).** In the choice list, move
with `[↑/↓]`. Recommended items start selected. Use `[Space]` to toggle
items for multiple selection and `[Enter]` to confirm from the list.
Press `[Space]` on **Other** to edit a custom answer. A text-only gate
opens this field directly. While editing, `[Enter]` inserts a newline,
`[Tab]` keeps the draft and returns to the list, and `[Esc]` cancels the
edit. Confirm with `[Enter]` from the list, not the text field.
`[c]` (when available) and `[r]` still request changes and reject.
`[f]` reloads file-backed choices; review the new request before confirming.

Gate review offers no apply or discard actions. To continue a
waiting run, answer the request, not `dfl apply ID`: [publishing partial
edits](#recover-or-publish-isolated-work) prevents resume.

`[c]` and `[r]` open an inline comment field. Use `[←/→]` to move the cursor,
`[Enter]` to submit the decision or `[Esc]` to cancel and return to review.

`[e]` uses `$VISUAL`, then `$EDITOR`, then `vi`. Choose an editor that waits
until you finish editing. DFL reacquires the run lock while the editor is
open so another CLI cannot approve the file mid-edit. Use `[f]` after editing
outside DFL. The preview is bounded; inspect the full file before approval.

The CLI submits the displayed request ID under the run lock. If someone
else refreshed or answered while you were reviewing, DFL rejects the stale
reply. Neither editing nor refreshing approves a request.

**Noninteractive use.** Without a foreground TTY or with `--output jsonl`,
execution stops at a pending gate with exit `3`. `dfl gate` lists pending
requests and `dfl gate ID` only shows the request. Explicit `dfl gate ID ACTION` commands never prompt,
even if execution reaches another gate. Use JSONL for inspection without
prompting in a terminal.

`ID` is the run ID; `RID` identifies the particular request. Use the same
base `--workspace DIR` used to launch the run.

```sh
dfl gate                         # Open the inbox or list pending requests.
dfl gate ID                      # Review interactively in a foreground terminal.
dfl gate ID --output jsonl       # Inspect only, including after a lost stream.
```

After review, choose **one** permitted action, substituting the IDs from
the request:

```sh
dfl gate ID approve --request RID
dfl gate ID approve --select unit --request RID
dfl gate ID approve --select unit --select docs --custom "Check links" --request RID
dfl gate ID approve --custom "Check links" --request RID
dfl gate ID revise "Add migration steps." --request RID
dfl gate ID revise --file feedback.md --request RID
dfl gate ID reject "Out of scope." --request RID
dfl gate ID refresh --request RID
```

- `--request` is optional. Integrations should **always** send the reviewed
  request ID: stale IDs are rejected. Without it, the action targets the
  current request, which may have changed since inspection.
- For choice approval, pass `--select` once per selected **item ID**, not
  its label. Use `--custom TEXT` for Other when enabled. Supply one answer
  unless the gate allows multiple answers. Do not pass an approval comment
  or `--file`. Selections and custom text apply only to choice approval.
  For values starting with a dash, use `--select=-skip` or `--custom=-1`.
- Supply a decision comment as one argument or with `--file FILE`, not both.
  `revise` requires nonblank feedback and a declared `:on-revise` handler.
  It runs the handler and asks again with a new request ID and round.
- `approve` checks that inputs are unchanged and required outputs and their
  contracts pass. If checks fail, the request stays open. After editing a
  reviewed input, use `refresh` to replace the request in the same round.
  Inspect the new revision and use its new ID. Refresh is not approval.
- Approval continues execution immediately. `reject` runs optional cleanup
  and ends the whole run (`rejected`, exit `4`). Waiting and rejection never
  trigger automatic publication. Neither undoes changes already made.

DFL records decisions under the run lock before continuing. `dfl resume ID`
never approves a pending gate on its own. If a handler fails or is interrupted,
the live dashboard marks the gate and enclosing steps, including `run-file`,
as `failed` or `interrupted`. Resume reuses the recorded decision and skips
completed work. In particular, retrying
rejection cleanup cannot turn rejection into approval. Historical rounds do
not require their old inputs to still exist.

For integrations, use `--output jsonl` on launch and responses. Follow
[`gate_pending` and `gate_resolved`](#real-run-jsonl) and the command exit
status: a response may run several steps and reach another gate. Keep the
run ID and workspace, not a live model session. Present the request to the
reviewer and relay only an explicit decision. DFL does not authenticate the
reviewer; enforce identity and revision policy outside agent control. Keep
the workspace, sources and run data available locally. A copied run directory
is not a portable restore bundle. `dfl test` uses `mock-gate` decisions without
opening real requests. `dfl exec` cannot suspend because it has no journal.

### `dfl resume`

In an interactive session, omit the ID to browse runs in the current directory
or the base workspace selected by `--workspace`. The picker includes runs found
through locators. It shows the workflow filename, saved input parameters, run ID,
start time (UTC), status and active duration. Sessions are sorted by latest
recorded activity. Press `[/]` to search by filename, parameter name or value,
or run ID. The picker searches even the text that does not fit on screen. Use
`[↑/↓]` to select a run, `[Enter]` to open it and `[Esc]` to cancel.

Opening a completed run by ID or from the picker starts in the **read-only**
Workflow tab in Tree view with recorded steps and Activity. Press `[2]` for the summary and saved
outputs, not an exact terminal transcript. Tree and Graph show recorded steps
and condition checks in journal order, including repeated
visits. Saved checks show the Boolean result and, for loops, the iteration
number. They do not reconstruct the loop limit, the current
source or skipped branches. `[Enter]` opens a recorded step and its saved output.
DFL renders Markdown
and tables as it does for live responses. When consecutive outputs are
identical (for example, an agent response followed by `return`), a reference
replaces the repeated text. This works even if the
workflow source has changed or is missing. DFL executes nothing and does not
append to the journal or logs. Outside interactive sessions, omitting the ID
or specifying a completed run is an error.

`dfl resume <run_id>` resumes a run that was interrupted, failed, or was
terminated by a crash. The command does not take a workflow file.
The canonical root workflow path, effective parameters, base and
program workspaces, log root/base, adapter configuration, model profiles,
agent defaults, and the effective agent and shell/script timeouts are restored
from the run journal. `--config`, `--adapter`,
`--pi-command`, `--codex-command`, `--agent-command`, `--log-dir`, `--prompt`, `--param`, and
`--dry-run` are rejected; only `--workspace` (for locating the run directory),
`--verbose`, `--output`, `--auto-apply` and `--no-auto-apply` are accepted.
See [publication policy](#recover-or-publish-isolated-work) for saved overrides.

Run lookup uses the current directory or `--workspace <dir>` as the base
workspace. `dfl resume` first checks
`<base_workspace>/.dfl/runs/<run_id>/journal.jsonl`. If the workflow header
set `:workspace` to a subdirectory, the run directory lives under that program
workspace, and DFL writes a locator file
`<base_workspace>/.dfl/runs/<run_id>.locator` pointing to it; `resume` follows
that locator. A missing journal, invalid run ID or journal version mismatch
is an error. A `done` journal is for interactive viewing only.

`resume` uses the run's [source snapshot](#source-snapshots), not the current
workflow files. Older journals without snapshots retain their original checks.

An exclusive
advisory lock on `<run_dir>/.lock` rejects concurrent resume while another
process is active; the OS releases the lock automatically when that process
exits (the file itself remains, with its last PID for diagnostics). A run with
status `interrupted`, `failed`, or `running`/no final status is resumable; a
stale `running` status after `SIGKILL` is treated as interrupted.
For a `waiting` run, [review the request](#dfl-gate) interactively with
`dfl resume ID` or `dfl gate ID`. Resuming without a decision does not
advance the workflow. `rejected` is terminal.

Execution semantics:

- DFL replays the program from its first statement using the journal. Completed
  leaf statements (`run`, `validate`, `run-file`, `log`, `shell`, `run-script`,
  `return`) are skipped without invoking the adapter, shell or script runner,
  and recorded `if`/`until` decisions are reused instead of re-evaluating
  conditions.
- At each [for-in](language.md#for-in) entry, DFL saves the validated string
  list before running the body. Resume and Retry use this snapshot even if a
  source file changes. Nested execution addresses include iteration positions,
  so duplicate items and repeated inner loops have separate progress. DFL
  restores completed work even when later items finished before earlier ones.
  Sequential outputs carry forward; concurrent iterations start from the loop
  entry outputs and merge changes in input order, not journal order. Rerun
  starts a new run and evaluates the source again.
- Completed `parallel` branches and `run-file` children are skipped; unfinished
  branches and iterations resume at the interrupted operation. DFL retries
  the interrupted turn, not the whole [correction session](#correction-sessions).
  It does not recheck completed validations. Files may since have changed.
- Captured agent, named-shell, named `run-script` and named `run-file` outputs
  from completed steps are restored from the journal so later prompts and
  conditions use the same values.
- A failed `run`/`validate`/`run-file`/`shell`/`run-script` whose `:on-fail`
  fallback was recorded is
  replayed as a failure into the fallback without retrying the failed primary
  step; an error caught by `:on-fail` is therefore not repeated on every
  resume.
- An explicit `fail` is not journaled: resuming a run that stopped at a
  reached `fail` reaches and fails at the same statement again.
- Recovery is at-least-once at statement granularity: workspace files,
  `artifacts/`, and `tmp/` are kept as they were, partial files written by an
  interrupted agent are not rolled back, and the interrupted step is executed
  again. The workflow and agents should be idempotent for re-run steps.
- Dry-run is not resumable and resumes never create a dry-run.

Logs continue in the same per-run log directory:

- Before appending `run_resume` to `run.jsonl`, DFL checks the last line if it
  lacks a newline. It adds the missing newline after a complete event or discards
  an incomplete line, even if the write stopped inside a UTF-8 character.
- For an interrupted step, DFL logs `step_end` with `ok:false` and an error
  naming the interruption. It preserves
  the partial `NNN-agent.jsonl` log for inspection. If writing `step_end` fails
  during interruption, DFL warns on stderr and skips `:on-fail`. With a writable
  resume journal, the step remains unfinished and `resume` retries it. Without
  an interruption, a `step_end` write error still fails the step.
- A retried agent, shell or script step keeps its original number in `DFL_STEP`,
  console output and JSONL events, even if the process succeeded but a required
  output was missing. DFL matches the unfinished operation by execution address,
  not by the order in which parallel branches finished. New iterations, handlers
  and correction turns get new numbers after the highest one already assigned.
- DFL reserves log numbers in `.log-attempts` in the run directory before
  launch. Resume also checks existing numbered logs and `run.jsonl`. Deleting
  logs alone cannot make a new attempt reuse a reserved `NNN-agent.jsonl` path.
  Older runs without a counter rely on the surviving logs. `NNN` is an attempt
  sequence and can differ from the logical step number after a resume.
- Text mode prints `resume <id>` and an indented `logs  <dir>` line at start
  and a `done` summary with the [execution outcome](#real-run-jsonl).
  `steps`, `ok` and `failed` count agent, shell and script attempts in this
  invocation.
  `stats` covers only built-in agent attempts in this invocation. See earlier
  logs for previous attempts.

#### Interruption and recovery

On SIGINT or SIGTERM, DFL requests cooperative cancellation: no new statement
starts, active agent, shell and script process groups receive SIGTERM, remaining members
receive SIGKILL after a two-second grace period, and the command exits with
code `130`. For resumable `run` invocations the journal status becomes
`interrupted` and the advisory lock is released; `exec` runs have no journal
or lock to update. On `SIGKILL` the last complete `run` journal record remains
consistent, the OS releases the advisory lock, and a later `resume` treats
the run as interrupted.

## Path and log resolution

The language specification defines the base, program, and agent workspaces,
[locators](language.md#locators) and the path rules for `:reads`/`:writes`,
`exists?`/`read-file`, `run-file`, `run-script`, skills, and artifacts. The
runtime binds workspace and log roots as follows:

### Locators

Locators name file targets in `include`, `run-file`, `run-script` and static
agent text:

- `"path"` is a workspace locator resolved against the program workspace, with
  no `..`, `~` or absolute path, confined canonically to that workspace.
- `#"path"` is a resource locator resolved relative to the declaring DFL file
  and confined to its source root. `..` is allowed inside the source root. It is
  `#` immediately followed by an ordinary double-quoted string; block strings
  and templates are not accepted. The target must be an existing regular UTF-8
  file. In agent text it denotes the file's content; in file-target positions
  it denotes the bundled file's path.
- `(artifact "path")` resolves inside the current run's `artifacts/` root. It
  is accepted by `run-file` and `run-script`, not by `include`.

The source root of the root workflow is its file's directory. A source loaded
through a resource locator inherits its parent's source root; a source loaded
through a workspace locator uses the program workspace as its source root; a
source loaded through an artifact locator uses the run's artifacts root.
Resource locators are resolved at program load: at check time for the root and
statically loaded sources, and at runtime when a dynamically loaded child is
opened. Resumable runs save these resources in the
[source snapshot](#source-snapshots). Static `include` targets are
loaded and validated with the declaring program; resource-located `run-file`
children are also validated and fingerprinted by `check`. Workspace- and
artifact-located `run-file` children and workspace/artifact `run-script`
targets are resolved at runtime.

DFL checks resource paths against the source root when loading them.
In isolated runs, DFL first maps paths
inside the workspace to their private copies. Resources outside the workspace
remain available within their source root.

`:reads`, `:writes`, `validate`, `exists?` and `read-file` keep the path
grammar from the language reference; they do not accept `#"..."`.
`(artifact "path")` checks each existing path component against the
artifacts directory, even if the file does not yet exist. Like `exists?`
and `read-file` on absolute artifact paths, it verifies that the directory
still resolves to the canonical target saved at startup. An internal `.dfl`
symlink does not change the returned path string.

| Item | Resolution | Confinement / absolute paths |
| --- | --- | --- |
| `include` workspace locator | Program workspace | Must end in `.dfl`, start with `(dfl 1 :type library)`, and be an existing regular UTF-8 file confined to the program workspace; checked with the declaring program. |
| `include` resource locator | Relative to declaring file | Must end in `.dfl`, start with `(dfl 1 :type library)`, be an existing regular UTF-8 file confined canonically to source root; `..` allowed within source root; checked and fingerprinted. |
| Agent text `#"path"` resource | Relative to declaring file | Existing regular UTF-8 file confined canonically to source root; `..` allowed within source root; content read at load/check and fingerprinted. |
| `run-file` locator | Workspace: program workspace. Resource: declaring file/source root. Artifact: run artifacts root. | Must end in `.dfl` and name a workflow confined to its base. Resource targets are checked, validated and fingerprinted at check time; workspace and artifact targets load at runtime. |
| `run-script` locator | Workspace: program workspace. Resource: declaring file/source root. Artifact: run artifacts root. | Existing regular file. Resource targets are check-time UTF-8/fingerprint dependencies; workspace and artifact targets resolve at runtime. |
| Launch cwd | Process working directory | Becomes the base workspace unless `--workspace` is given. |
| `--workspace <dir>` | Tilde-expanded; relative to launch cwd; default launch cwd | Must exist as a directory; canonicalized; becomes the base workspace. |
| Header `(dfl 1 :workspace "rel")` | Relative to base workspace | Confined to base; must exist as a directory; becomes program workspace (default base). |
| Agent `:workspace "rel"` | Relative to program workspace | Confined to program workspace; must exist as a directory; becomes agent workspace (default program workspace). |
| Header `(dfl 1 :log-dir "rel")` | Relative to base workspace | Relative, no `..`/`~`/absolute; confined to base. |
| CLI `--log-dir` / `$DFL_LOG_DIR` | Tilde-expanded; relative to launch cwd | May be absolute, contain `..`, or lie outside the workspace; not confinement-checked. |
| Config `(set :log-dir "...")` | Tilde-expanded; relative to base workspace | May be absolute, contain `..`, or lie outside the workspace; not confinement-checked. |
| Default log directory | `<program_workspace>/.dfl/runs/<run_id>/logs` | Inside the run directory under the program workspace. |

Confinement is checked canonically: an existing component or target symlink
that resolves outside the allowed base is an error, as is a dangling symlink.
DFL checks paths before opening files but is not a sandbox and does not prevent
filesystem races.

### Source snapshots

Every resumable `dfl run`, direct or isolated, saves workflow sources under
`<run_dir>/sources/`. The files have opaque names. `journal.jsonl` maps source
paths to saved files. Keep both together and private: resources can include
prompts, scripts and other sensitive text.

- **At startup**, DFL saves the root workflow and its static dependencies
  recursively: included libraries, agent text and schema resources,
  `run-script #"…"` scripts and `run-file #"…"` workflows. These are saved
  even if execution never reaches the corresponding step.
- **On first load**, DFL saves each workspace or artifact `run-file` child
  and its own static dependencies. A step can therefore generate a child
  before its first call. Later calls use the saved version.

`dfl resume`, `dfl gate` and dashboard Retry reuse saved sources
without requiring the originals to remain unchanged or available. Rerun and
new `dfl run` invocations read current sources. This snapshot is independent
of Git isolation: it does not freeze ordinary workspace or artifact data.

Resource scripts execute from their saved paths, so `$0` or `__file__` points
inside `sources/`. Use the working directory for live project files, not paths
relative to the saved script.

If the root workflow is under `.dfl/workflows/` (including `~/.dfl/workflows/`),
DFL saves that **entire workflows directory** at startup, even for a nested
workflow. This includes unused files, binary data and Git-ignored files. Keep
secrets outside the tree. Each resource script runs in a fresh temporary copy
under `sources/` with the original relative layout and execute permissions.
For example, Bash can source a helper relative to `$0` and Python can import
sibling modules. Writes in that copy do not carry over to another invocation.
Installed tools and packages still come from the execution environment.

For standalone workflows DFL does not recursively copy the directory containing
the workflow. Put scripts and their helper files in a dedicated subdirectory
such as `lib/`: `run-script #"lib/task.sh"` captures that script directory
even with `:workspace "lib"`, provided `.dfl/runs` is not redirected.
Files saved only by this workspace scan are private to the script tree.
A workspace `run-file` still loads a generated or updated child and its
own dependencies on first use.
A script beside a standalone root workflow gets only its own saved file. Move
such scripts and sibling imports into `lib/` together. DFL does not recursively
capture standalone script directories reached through hidden directories,
`node_modules` or `__pycache__`.

Directory scans skip symbolic links, special files, `.git`, `node_modules`,
`.venv`, `__pycache__`, `.cache`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`
and nested `.dfl/runs`. Explicit resource references still follow the normal
source-root checks. A new run is required to capture files not in an older
snapshot.

Workspace and artifact `run-script` files remain live. Resume checks recorded
scripts against the declared path, canonical target and content fingerprint.
For journals created before source snapshots, the original checks still apply
to all recorded sources. Older records with only a resolved script path cannot
detect a change to the original symlink.

### Logs and run directories

Each run creates a unique run directory under the original program workspace.
Git runs can also store a baseline and private snapshot data here:

```text
<program_workspace>/.dfl/runs/<run_id>/
  artifacts/     # per-run handoff directory, initially empty
  sources/       # journal-indexed source snapshot (resumable `run` only)
  workspace/     # execution directory for isolated runs only
  tmp/           # scratch files, not validated
  logs/          # default log directory for this run
  journal.jsonl  # append-only resume journal (resumable `run` only)
  .lock          # advisory lock file (flock; PID for diagnostics; `run` only)
```

`exec` creates the run directory with `artifacts/`, `tmp/`, and `logs/`, but
writes no `journal.jsonl`, `.lock`, or locator file.

When a resumable `run` workflow header sets a different program workspace, a
locator file `<base_workspace>/.dfl/runs/<run_id>.locator` stores the absolute
path to the run directory so `dfl resume <run_id>` can find it from the base
workspace.

Log root precedence:

1. `--log-dir <dir>` (tilde-expanded; relative paths resolve against the
   launch working directory);
2. non-empty `$DFL_LOG_DIR` (same resolution);
3. workflow header `(dfl 1 :log-dir "rel")` (relative to base workspace,
   confined to base);
4. config `(set :log-dir "...")` (tilde-expanded; relative paths resolve
   against base workspace);
5. default: the run directory's `logs/` subdirectory.

For an explicit root from 1, 2, 3, or 4, logs are written to
`<root>/<run_id>/` instead of the default `<program_workspace>/.dfl/runs/<run_id>/logs/`.
CLI, environment, and config log roots may be absolute, use `~`, contain
`..`, or point outside the workspace, and are not confinement-checked; the
workflow header `:log-dir` is confined to the base workspace. `artifacts/`,
`tmp/`, and (for resumable `run`) `sources/`, `journal.jsonl` and `.lock` remain under
`<program_workspace>/.dfl/runs/<run_id>/` even when the log root is overridden.

The per-run directory under an external log root must resolve inside that root.
For CLI, environment and config overrides, DFL saves the root's canonical
path in the journal. `resume` rejects a missing or redirected root.
DFL records the canonical paths of the journal directory and the per-run log
directory independently. `resume` rejects redirection of either directory,
even within the same workspace or log root. It checks the journal directory
before writing the PID or repairing the journal. A symlink that still resolves
to the same directory is valid.
Older journals cannot detect changes to paths they did not record.

Each invocation remembers the canonical directories of the journal and logs when
it opens them. Before reopening a file for writing, DFL checks that its parent
still resolves to the same directory and that the file is a regular file, not
a symlink. On Unix, DFL also rejects files with multiple hard links, including
an existing `.lock` before writing the PID. The same file checks apply to
external logs. When you edit a file during gate review, DFL checks the journal
directory before taking the lock and reads the pending request without
truncating an incomplete record. These checks do not prevent concurrent
filesystem races.

| Command | Run directory contents with default logging | Resumable? |
| --- | --- | --- |
| `run` | `artifacts/`, `tmp/`, `logs/`, `sources/`, `journal.jsonl`, `.lock`, optional snapshot data and isolated `workspace/` | Only if unfinished and, for isolated runs, still pending |
| `exec` | `artifacts/`, `tmp/`, `logs/` | No |
| `run --dry-run` | `artifacts/`, `tmp/` only | No |

#### Attempt logs

The effective log directory contains `run.jsonl` for DFL events and a pair
of files for each agent, shell or script attempt. `NNN` is the attempt
sequence, not necessarily the logical step number after a retry.

| Agent | `NNN-agent.jsonl` | `NNN-agent.stderr.log` |
| --- | --- | --- |
| Pi | Raw `pi --mode json` stdout | Pi stderr |
| Codex | [Normalized events for this turn](#codex-events-and-usage) | Codex app-server stderr |
| External | Empty file | Empty file |

Codex MCP discovery does not write its inventory or stderr to the attempt
logs. DFL does not copy the Codex RPC transcript, resumed history, account
notifications or raw reasoning into the event log. Attempt logs can still
contain sensitive text and tool data. They are separate from the
[public JSONL event stream](#jsonl-events).

On interruption or timeout, DFL waits for the Pi process group to
stop, then appends any unread stdout to `NNN-agent.jsonl`, including an
incomplete final line. DFL does not use these bytes for events or summaries.
Keep `NNN-agent.summary-bytes` with the raw log. Both history usage totals
and Activity in Details use only complete records within this byte limit.
Without the marker, DFL reads all complete records. If the marker is invalid
or unreadable, DFL skips the log.

`NNN-bash.stdout.log` and `NNN-bash.stderr.log` — raw stdout and stderr of a
shell step attempt. Shell steps reuse the existing Bash process runner and
keep the legacy `bash` log prefix. `NNN-script.stdout.log` and
`NNN-script.stderr.log` — raw stdout and stderr of a `run-script` attempt.
Shell and script attempts share the same sequential attempt number as agent
attempts (for example after `001-agent.jsonl` a shell step uses
`002-bash.stdout.log` and a script step uses `003-script.stdout.log`), and the
sequence continues across resumes. Both files are created even if the process
fails to start.

### `run.jsonl` schema

`run.jsonl` contains DFL events, not adapter stdout. It can contain sensitive
prompts, instructions, commands and environment values.

| `type` | Fields |
| --- | --- |
| `run_start` | `ts` (Unix ms), `run_id`, `pid`, `log_dir` (per-run log directory) |
| `run_resume` | `ts` (Unix ms), `run_id`, `pid`, `log_dir` (per-run log directory) |
| `step_start` | Agent step: `ts`, `run_id`, `step`, `step_id`, `kind` (`"agent"`), `agent`, `name` (result name, defaults to `agent`), `workspace`, `prompt`, `system_prompt` (`""` if absent), `instructions` ([effective instructions](#agent-environment), `""` if absent), `model` (`""` if absent), `thinking` (`""` if absent), `tools` (`null` if option absent, otherwise array), `exclude_tools` (array), `mcp` (`null` if absent, otherwise array), `skills` (`null` if absent, `[]` if explicitly empty, otherwise resolved absolute path array), `reads` (newline-joined resolved absolute paths string), `writes` (newline-joined resolved paths string), `step_log` (absolute step log path). Shell step: `ts`, `run_id`, `step`, `step_id`, `kind` (`"bash"`, the legacy process-runner kind), `name` (output name string or `null`), `command` (template-expanded command), `workspace`, `timeout_secs` (effective positive integer seconds), `env` (JSON object of the effective environment additions/overrides, including `DFL_*` and `:env` values), `step_log` (absolute stdout log path). Script step: `ts`, `run_id`, `step`, `step_id`, `kind` (`"script"`), `name`, `script` (resolved absolute path), `interpreter` (string or `null`), `args` (array of expanded strings), `workspace`, `timeout_secs`, `env` (object as for shell), `step_log` (absolute `NNN-script.stdout.log` path). |
| `contract_error` | `ts`, `run_id`, `phase` (`read`, `write` or `validate`), `source`, `source_line`, `path` (declared path if resolution failed), `spec`, `rule`, `message`, `line` (document line or `null`). |
| `step_end` | `ts`, `run_id`, `step`, `kind` (`"agent"`, `"bash"` for shell steps or `"script"`), `ok` (bool), `duration_ms`, `step_log`, `error` (string or `null`). Shell and script steps also include `exit_code` (integer exit code, or `null` when no exit status was obtained, for example on spawn failure, timeout, or interruption). |

When an attempt would overflow the run counters, its `step_end` in `run.jsonl`
includes `stats_rejected: true`, even if another error caused the step to fail.
Read-only history skips that attempt's tokens and cost. It keeps earlier turns
when a turn overflows. If the remaining attempts still overflow the counters
(for example, in older logs without rejection markers), history omits both
usage totals rather than guessing which attempt to exclude.

All three kinds of `step_start` in `run.jsonl` also include `step_addr`, the
execution address used on resume. Unlike the static `step_id`, it distinguishes
loop iterations, gate rounds and correction turns. Older logs without addresses
retain the previous count-based numbering, which cannot reliably identify a
retried parallel branch or a failure after process success.

`run_start` is written once when a fresh run starts (real runs only); each
resume that starts execution appends a `run_resume` event. Each executed agent,
shell or script attempt writes `step_start` then `step_end`; a retried step
keeps its logical step number across resumes, while its attempt logs receive a
new `NNN` sequence number. `step_end` records the agent, shell or script
process itself; for agents, declared `:writes` verification happens after the
runner returns. For named `shell` and `run-script` steps, the runner reads
stdout from the file it created for that attempt. If the log path no longer
points directly to that file or stdout is not valid UTF-8, `step_end` reports
failure even with exit code 0. No output is published or saved in the journal
for that attempt. The interpreter trims trailing CR/LF and handles empty output.
`log`, `until`, `for_in`, `run-file`, and `return` events are not written to `run.jsonl`.

### `journal.jsonl` schema

`journal.jsonl` is DFL's internal append-only resume journal in the run
directory (never in an overridden log directory). It is a versioned JSONL
file, not part of the public `--output` event stream. Each line is one JSON
object with a string `type`; records are appended under a lock and synced, and
a trailing incomplete line after a hard crash is ignored on load.

The first record's `version` must be the JSON integer `1`. DFL rejects
other representations such as `1.0`, `1e0` and `"1"`.

| `type` | Fields / meaning |
| --- | --- |
| `meta` | The first record: `version` (currently `1`), `ts`, `run_id`, canonical `root`, `root_fingerprint`, `base_workspace`, `program_workspace`, effective `params`, `log_root`, `log_base`, optional `journal_dir_target` (canonical journal directory), `log_root_target` (canonical external log root) and `log_dir_target` (canonical per-run log directory), adapter launch data for Pi, Codex or the external command, `models`, `agent_vars`, `agent_timeout_secs` (positive integer seconds; the effective `:agent-timeout`), and `bash_timeout_secs` (positive integer seconds; the effective `:bash-timeout`, covering shell and script steps). Isolated runs add `isolate: true`. New runs set `snapshots: true` to require a saved root even after an interrupted launch. Written once at run creation. |
| `auto_apply` | Saved automatic publication policy. A resume override updates the policy. |
| `source_tree` | `anchor` identifies a saved entry by copy ID, `depth` counts path components from the tree root to that entry, and `files` lists the frozen copy IDs. Older `python_bundle` records remain readable. |
| `source` | A loaded source (root workflow, child workflow, library, resource or executed script): lexical `path`, canonical `target` and content `fingerprint` (FNV-1a). For [snapshotted sources](#source-snapshots), `copy` identifies the saved file under `sources/` and `executable` records execute permission. Live scripts and older journals retain the original fingerprint and target checks. Older records can omit `target`. |
| `script_file` | A workspace file saved only for a script tree. It requires the same `path`, `target`, `fingerprint`, `copy` and `executable` fields as a snapshotted `source`. Unlike `source`, it does not determine which version of the file a workspace `run-file` loads on first use. |
| `sources_ready` | `count` must be an unsigned integer equal to the cumulative number of `source` records with a `copy` plus all `script_file` records after loading a workflow and its dependencies. A missing, invalid or mismatched count blocks replay. |
| `for_in` | The ordered list of strings for a loop execution, keyed by its stable execution address. The list can contain sensitive data. |
| `decision` | A recorded condition result: `stmt` (stable execution address), boolean `value`. Used for `if` and `until` replay. |
| `retry` | `ts`, `stmt`, `session_dir`, `identity`, `workspace`, `remaining` (additional turns), `feedback` (correction prompt or `null` for the initial turn). |
| `retry_session` | `ts`, `stmt`, `native_id`. Pins the native session ID independently of the session directory. |
| `leaf` | A completed leaf statement: `stmt`, boolean `ok`, `output` (captured agent output, normalized named-shell or named `run-script` stdout, normalized named-`run-file`/`return` output, or `null`), `error` (string or `null` for caught failures). |
| `gate_request` | `ts`, `stmt`, `request_id`, `name`, `round`, `instructions`, `reads`, `writes`, `allow_revise`, `revision` and, for choice gates, `choices`. Refresh replaces the pending request for the same round. |
| `gate_decision` | `ts`, `request_id`, `action`, `comment` (string or `null`). Choice answers use `selected` and `custom`. Treat comments and answers as sensitive. |
| `status` | `ts`, `pid`, `status`: `running`, `interrupted`, `failed`, `waiting`, `rejected` or `done`. |

Because `leaf` records include captured agent, shell, script, `run-file`, and `return` output, `journal.jsonl`
may contain sensitive model or command text just like the step logs. Journal
format version mismatch or corruption is an error, and a run directory without
`journal.jsonl` (older runs) is not resumable. A version-1 journal whose `meta`
omits `agent_timeout_secs` (or stores `null`) resumes with the default
30-minute agent timeout, and one that omits `bash_timeout_secs` (or stores
`null`) resumes with the default 5-minute shell timeout; malformed values
(zero, negative, fractional, non-numeric, or overflow) are journal load
errors. `resume` uses the stored timeouts instead of the current `init.dfl`;
a `shell` or `run-script` statement's `:timeout` from the replayed workflow
still overrides the stored global shell timeout. The journal is created
for every fresh resumable `run` invocation produced by the CLI; `exec`,
library-embedded interpreter calls without journal setup, and dry-runs do not
create one.

## Document contracts

A [document contract](language.md#document-contracts) checks the structure
of a Markdown or JSON file, not its meaning. `dfl check` and normal loading
validate [JSON schemas](language.md#json-schemas) from inline strings or static resources. An
invalid schema is a load error, not a document failure eligible for correction.
The [source snapshot](#source-snapshots) includes inline schemas in their
declaring source and external schemas as resources. Both formats follow the
same rules for bindings, gates, dry runs,
`validate` and corrections. DFL checks paths under the usual
[confinement rules](language.md#paths-and-workspaces) on each access.

1. Before launch, DFL checks all required inputs and validates each present
   contracted input. Only an absent optional input is exempt. An invalid or
   inaccessible input prevents launch. A standalone `validate` checks the
   current file the same way, without launching an adapter.
2. After adapter success, DFL resolves the output paths again and checks
   confinement, existence and contracts. An adapter failure skips output
   checks. DFL never reads an escaping target to collect more diagnostics.
3. Only a passing turn completes the step and publishes its answer. Failure
   preserves the previous answer, not the previous files. A successful
   `:on-fail` handler continues without rechecking the file. Interruptions
   bypass handlers.

For each failed phase DFL reports independent violations in path declaration
order. For Markdown, violations follow line order, then missing sections in
spec order. JSON schema violations identify the affected value by JSON
Pointer (for example, `/findings/0`), not just a line number. DFL reports up
to 100 violations per JSON document and flags any truncation. An unreadable or
undecodable document stops checks of that target, not its peers. Each error
identifies the DFL binding, phase, target, qualified spec, rule, expected
constraint and document line when available. Diagnostics omit document bodies.
Real runs log a `contract_error` per violation before handling the failure,
including pre-launch checks and `validate`. These checks do not create agent
events. A successful `step_end` can precede a write violation.

### Effective task prompt

If a call has bindings, DFL appends one English contract block after template
expansion. It lists inputs first, then outputs, in first binding order within
each group. Each entry gives the role, absolute path and qualified spec name.
Markdown entries list the rules, exact title, ordered allowed sections,
optionality and body constraints. JSON entries include the literal schema
text, not just its path. Review schemas before use: the agent and task logs
receive their contents, including annotations.
Inputs are data to read. The block marks absent optional inputs;
absence does not require creation or cancel a separate output obligation.
Outputs are checked after success. Section instructions are context for inputs
and author guidance for outputs. DFL neither checks that guidance nor expands
templates in contract text. It does not insert document contents.

Pi, Codex, `DFL_AGENT_PROMPT`, the logged task prompt and full dry-run previews
receive the same effective task. Adapter wrappers and Codex skill references
are separate. The system prompt, agent instructions and path-only environment
lists do not change. An external command receives the environment but may
ignore it. Calls without bindings keep their original task text.

### Correction sessions

With [positive retries](language.md#corrections), DFL starts a new native
conversation for each execution of the call, including each loop iteration
and parallel branch. The external command protocol cannot resume a session;
DFL rejects it before launch. Zero retries keeps the normal session policy.

- Pi uses `--session-dir` and an explicit `--session` file instead of
  `--no-session`. Codex starts a persistent thread and uses `thread/resume` with
  the exact thread ID for corrections. DFL never selects the latest session.
- The first turn receives the full task. Each correction receives only new
  feedback listing the failed paths, specs and current errors. It asks the
  agent to create or fix those files, preserve valid work and give the final
  answer for the original task. DFL keeps the workspace, agent settings,
  model, tools and permissions. Native context limits and compaction apply.
- DFL logs each attempt and checks inputs again before each correction.
  The journal records the session locator and remaining budget, not the
  native transcript. Preserve private session state while the call is
  interrupted. Resume requires the original verified session for a pending
  correction. It fails if continuity cannot be established. Replaying an
  interrupted turn does not spend another retry or reset the budget.
  Once the call has a private session, a terminal failure is recorded as a
  failed leaf. Resuming the run replays that failure; it cannot start a new
  conversation or replenish the budget. Start a new run to try again.
- DFL keeps private session state separate from logs and removes its temporary
  state on terminal completion. With file-based Codex login, Codex manages
  its own history in the original `CODEX_HOME`. Treat history, attempt logs
  and the journal as sensitive.

## Agent environment

DFL builds the [effective instructions](language.md#agent-declarations) from
the resolved static text of `:instructions` and `:restrictions`. With both options,
the text is `<instructions>\n\nRestrictions:\n<restrictions>`. With only
`:restrictions`, it is `Restrictions:\n<restrictions>`. Without `:restrictions`,
DFL uses `:instructions` unchanged or an empty string if both options are absent.

Pi receives this text through `--append-system-prompt` and Codex through
`developerInstructions` when either option is present. The `instructions`
field in `step_start` logs and `dry_run` JSONL events contains the same text.
Use `--dry-run --verbose` to see all lines in a text preview. There is no
separate field or environment variable for restrictions.

Both built-in adapters and an external `:agent-command` receive the
following variables in addition to the inherited process environment. Empty
optional values are set as empty strings, not omitted.

| Variable | Value |
| --- | --- |
| `DFL_AGENT_NAME` | Final agent name including import prefixes, not the optional `run` result name. |
| `DFL_AGENT_PROMPT` | [Effective task](#effective-task-prompt) or correction feedback for this turn. |
| `DFL_AGENT_SYSTEM_PROMPT` | `:system-prompt` value, or empty. |
| `DFL_AGENT_INSTRUCTIONS` | Effective instructions, or empty. |
| `DFL_AGENT_MODEL` | Resolved concrete model from the selected profile, or empty. |
| `DFL_AGENT_THINKING` | Resolved thinking level, or empty. |
| `DFL_AGENT_READS` | Resolved absolute `:reads` paths for this call, one per line; missing optional reads are omitted. |
| `DFL_AGENT_WRITES` | Resolved absolute `:writes` paths for this call, one per line. |
| `DFL_AGENT_TOOLS` | Raw `:tools` values joined by `,`, or empty when absent/empty. |
| `DFL_AGENT_EXCLUDE_TOOLS` | Raw `:exclude-tools` values joined by `,`, or empty. |
| `DFL_AGENT_MCP` | Raw `:mcp` server names joined by `,`, or empty when absent/empty. |
| `DFL_AGENT_SKILLS` | Resolved absolute skill paths joined by newline. Empty when absent or explicitly empty. |
| `DFL_AGENT_TOOLS_SET` | `1` if `:tools` was present (including `()`), else `0`. |
| `DFL_AGENT_MCP_SET` | `1` if `:mcp` was present (including `()`), else `0`. |
| `DFL_AGENT_SKILLS_SET` | `1` if `:skills` was present (including `()`), else `0`. |
| `DFL_WORKSPACE` | Absolute agent workspace path. |
| `DFL_RUN_DIR` | Absolute `<program_workspace>/.dfl/runs/<run_id>` path. |
| `DFL_RUN_LOGS_DIR` | Absolute effective per-run log directory. |
| `DFL_ARTIFACTS_DIR` | Absolute `<run_dir>/artifacts` path. |
| `DFL_TMP_DIR` | Absolute `<run_dir>/tmp` path. |
| `DFL_RUN_ID` | Current run identifier (opaque unique string). |
| `DFL_STEP` | Current logical agent step number (decimal string). |
| `DFL_STEP_LOG` | Absolute path to the attempt's `NNN-agent.jsonl` log file. |
| `DFL_RUN_LOG` | Absolute path to `run.jsonl`. |

DFL does not add `DFL_LOG_DIR` to the agent environment. An existing value
in the parent environment remains inherited and can affect nested DFL runs.
`DFL_STEP_LOG` and `DFL_RUN_LOG` are log destinations, not an output protocol.
DFL captures agent output only with Pi and Codex. For example,
`(run draft writer "Summarize the changes.")` stores the result under `draft`.
Without an explicit name the key is `writer`. Replay restores the same key.
In both cases the adapter prompt and the `agent` field in events identify
`writer`. The agent supplies the workspace and settings. Each [run](language.md#run)
supplies its own prompt and file lists, even in parallel.

## Shell and script environment

Each `(shell ...)` step runs `bash -c <expanded command>` with stdin
`/dev/null`, the current program workspace as working directory, and the
inherited environment plus the following DFL variables. DFL applies `:env`
last, overriding inherited values. Validation reserves the `DFL_` prefix.
DFL does not add `DFL_LOG_DIR` but an inherited value remains available.

Each `(run-script ...)` step runs the resolved script file either directly
through the OS or as `<interpreter> <script> <expanded args...>` without a
shell. It uses the same program workspace, inherited environment, DFL
variables and `:env` precedence as `shell`. `:args` items become individual
argv entries after template expansion; the script file's contents are never
template-expanded. The same `:env` key rules, reserved `DFL_` prefix and
uniqueness checks apply.

| Variable | Value |
| --- | --- |
| `DFL_WORKSPACE` | Absolute program workspace path. |
| `DFL_RUN_DIR` | Absolute `<program_workspace>/.dfl/runs/<run_id>` path. |
| `DFL_RUN_LOGS_DIR` | Absolute effective per-run log directory. |
| `DFL_ARTIFACTS_DIR` | Absolute `<run_dir>/artifacts` path. |
| `DFL_TMP_DIR` | Absolute `<run_dir>/tmp` path. |
| `DFL_RUN_ID` | Current run identifier. |
| `DFL_STEP` | Current logical step number (shared with agent steps). |
| `DFL_STEP_LOG` | Absolute path to this attempt's stdout log file. Shell attempts use the legacy `NNN-bash.stdout.log` name; script attempts use `NNN-script.stdout.log`. |
| `DFL_RUN_LOG` | Absolute path to `run.jsonl`. |

Raw command or script stdout and stderr are written to attempt logs and are
not streamed to the console. Shell attempts reuse the existing Bash process
runner naming, so their logs keep `NNN-bash.stdout.log` and
`NNN-bash.stderr.log`; script attempts use the same attempt sequence and
supervision with `NNN-script.stdout.log` and `NNN-script.stderr.log`. Named stdout is captured as described
in [Step outputs](language.md#step-outputs) (UTF-8, trailing `\r`/`\n` removed,
whitespace-only treated as no output). A failing step echoes the last five
stderr-log lines to stderr (`stderr  step <n>  shell [<name>]  <line>` or
`stderr  step <n>  script [<name>]  <line>`), or all lines with `--verbose`.
Shell and script steps run with
the same process-group cancellation and timeout supervision as agents;
timeout errors use the effective per-step or global shell timeout and remain
resumable.

## Console and machine-readable output

`dfl exec` uses an internal output mode that suppresses every ordinary console
event and writes only the root `return` value to stdout; the modes below apply
to `run`, `resume` and dry-run. For `apply` and `discard`,
see [publication events](#publication-events).

### Text mode (`--output text`, default)

Human-readable progress goes to stdout. On an interactive terminal (`stdout`
is a TTY) with `TERM` not `dumb`, text mode uses standard terminal colors
(SGR 30-37/90-97 plus bold and dim; no RGB or 256-color codes), Unicode
markers, and an activity spinner. Colors are disabled when `NO_COLOR` is set
to a non-empty value or `TERM=dumb`; `TERM=dumb` also disables Unicode markers
and the spinner. When stdout is not a terminal (pipes, files, CI) or
`TERM=dumb`, text mode uses the legacy plain layout with ASCII markers and no
escape sequences; on a decorated terminal the final agent response gets a
Markdown-rendered block described below, and `NO_COLOR` keeps that structure
while dropping all SGR styling. Diagnostics on stderr use the same
TTY/`NO_COLOR`/`TERM` gating. Without
`--verbose`, each stdout console line on a TTY is truncated to the current
terminal width with an ellipsis (`COLUMNS` is used as a fallback when the
terminal size cannot be queried), except for agent responses, `return`,
`stats`, and the final `resume` command line. On a
decorated terminal, DFL limits child stderr lines to the terminal width.
Interactive run failures show up to five nonempty lines of the error and
list the paths of nonempty step logs.
Redirected diagnostics retain their previous layout. Without `--verbose`, long body lines of the
agent final response and decorated `return` blocks are word-wrapped to the
terminal width instead of being truncated (continuation lines keep the
block indentation, and words
longer than the available width are split by characters); result headers are not wrapped. Piped output,
`--output jsonl`, and `--verbose` keep the original unwrapped lines.

#### Orca status

In an Orca terminal, an interactive DFL run automatically reports status as
one agent via OSC 7501 (`app=dfl`). The [terminal title](#terminal-title)
identifies the workflow. At a gate, Orca shows that DFL needs input. Respond
in DFL as usual. DFL reports the run's status again when execution continues.

DFL removes Orca pane and status hook variables from Pi, Codex and external
agent commands, keeping the CLI and workspace context. It does not publish
OSC 7501 outside Orca, in noninteractive mode or when it detects a parent
agent. No DFL configuration is required. For optional Custom CLI Agent
registration, use ID `dfl`, name `DFL`, command `dfl`, argument `run` and
preset `OSC 7501`.

While reporting, DFL replaces the ordinary titles below with `DFL · workflow
· activity`, including step labels, parallel counts or the outcome, never
prompt text. DFL saves and restores the window title on terminals that
support the title stack.

#### Terminal title

These rules describe ordinary titles. [Orca status](#orca-status) uses an
activity title instead, and DFL preserves a parent agent's title in Orca.

DFL uses OSC 2 with an ST terminator to show `dfl - workflow` during execution,
resumption and read-only viewing. The name is the workflow filename without
its extension, shortened to 35 characters. The
dashboard adds ` [completed]`, ` [failed]` or ` [interrupted]` while you
inspect the outcome. A new attempt restores the running title. Ordinary
titles omit steps and input values. The session picker shows
`DFL · Resume`. Control characters become spaces.
When leaving the dashboard or finishing a streaming run, DFL sends an empty OSC 2
to clear the title. The previous title is not read or restored, tmux/screen
passthrough is not added, and cleanup cannot run on SIGKILL or abort. Title
updates share the stdout lock but do not clear the spinner status area, move
the cursor, or emit newlines. Title control uses the same gating as
decorations (`--output text`, TTY stdout, `TERM` not `dumb`); `NO_COLOR` does
not affect it, and piped output, `--output jsonl`, `check`, `info`, the workflow picker,
and `--dry-run` do not touch the title.
`--output jsonl` never emits colors, markers, the spinner, or width
truncation.

Plain-mode markers are listed first, with the decorated-TTY marker in
parentheses when it differs: step start `>` (`▶`), active tool `>` (`▸`),
completed tool `ok` (`✓`), failed tool `x` (`✗`), success `ok` (`✓`),
failure `failed` (`✗`), interruption
`interrupted` (`!`), until `~` (`↻`), run-file `->` (`↪`), log `*` (`◆`),
return `<-` (`↩`), ellipsis `...` (`…`). Bodies of `until`, `for-in` and `run-file` are
indented two spaces per nesting level.

#### Run and step markers

- Start of a fresh run: `run <run_id>` followed by an indented
  `logs  <log_dir>` line. On resume the first line is `resume <run_id>`.
- Step start:
  `> step <n>  <agent>  model <model>  thinking <thinking>  workspace <path>`,
  where `model ...` and `thinking ...` appear only when resolved. The
  workspace is always shown.

#### Tool calls

Pi and Codex share the same tool display. Each line starts two spaces under
the step, with a marker, optional parallel tag, bold tool name and dim
argument summary. Pi uses `tool_execution_start` and `tool_execution_end`;
DFL records Codex `item.started` and `item.completed` events for [recognized tools](#codex-events-and-usage).

On a decorated terminal, the active line (`▸`) appears above the spinner.
On completion, DFL replaces it with a green `✓` or red `✗` block and redraws
other active lines below it. Plain text keeps both the start and completion
lines. Updates add no output. JSONL emits one `tool` event per completion.

- Argument summaries:
  - `bash`/`shell`: command collapsed to one line and truncated at 160
    characters with `...`; `$` is not used and the tool name stays `bash`.
  - `read`/`read_file`: `<path>[:start-end]` computed from `offset`/`limit`.
  - `edit`/`edit_file`: `<path>`.
  - `write`/`write_file`: `<path>`.
  - `grep`/`search`: `/<pattern>/ in <path>` with optional `(glob)` and
    `limit N`.
  - `find`/`glob`: `<pattern> in <path>` with optional `(limit N)`.
  - `ls`/`list`: `<path>` with optional `(limit N)`.
  - `subagent`/`task`: `<summary>`.
  - other/MCP tools: `key=value ...` with a compact JSON-like argument
    summary capped at 160 characters.
- Successful completion stats on the same line: `N line|lines` for
  `read`, `N match|matches` for `grep` (`0 matches` for a "No matches"
  result), and `+A -R` diffstat for `edit` (only non-zero parts are shown).
  `write`, `bash`, and other tools add no stat.
- In compact TTY output, failed calls show up to two nonempty error lines
  in red, indented four spaces and clipped to the terminal width. For long
  tool and run errors, DFL starts at the first line containing `error`,
  `failed`, `fatal`, `exception` or `panic` (case-insensitive), or shows the
  last lines if none match. A dim line counts omitted lines. Plain output
  and `--verbose` keep full tool errors. Input contents, result bodies,
  and diffs are not printed in the collapsed view.
- The expanded `--verbose` view prints the call header followed by input
  and result lines indented four spaces (inputs dimmed, results in normal
  color, diff lines `-` red/`+` green/context dim), without preview limits.

Tool paths are relative to the workspace (a leading `.dfl/runs/<run_id>/` is
stripped so artifacts/tmp appear as such). On a TTY, long tool lines are
wrapped to the terminal width with the original leading indentation kept
on continuation lines instead of being truncated with an ellipsis; piped
output stays unwrapped. Pi supplies `result`; Codex supplies
`aggregated_output` or, if absent, `result`. DFL displays a string, text items
from a `content` array, or a `text` field if there is no such array. In streaming
output, when more than one step is active, tool lines carry a bold
`[step <n> <agent>]` tag before the tool name. The tag and the corresponding
spinner label share a color chosen by step number. `NO_COLOR` keeps the text.

JSONL `tool.detail` keeps the compact legacy summary independent of
`--verbose` and TTY detection: path/edit count/quoted command/subagent/
pattern/generic recognized field, truncated to 72/80 characters with `…`.
For unknown tools, DFL uses the first nonblank string in this order: `path`,
`file_path`, `file`, `command`, `pattern`, `query`, `url`, `prompt`, `task`,
`name`, `title`, `description`. If none qualifies, `detail` is `null`.

#### Final response and diagnostics

When a built-in adapter reports a result, DFL prints the final response if
non-empty, then `trace  <step_log>` even for an empty response. DFL echoes
the last five lines of readable UTF-8 stderr as
`stderr  step <n>  <agent>  <line>`, or all lines with `--verbose`.

| Adapter | Source of final text | When DFL prints the response, trace and stderr excerpt |
| --- | --- | --- |
| Pi | Text blocks from the last assistant message, joined with `\n` | After a valid stream, even on non-zero exit. The exit still fails the step. |
| Codex | Last completed `final_answer` message, or the last completed message without a phase if none is marked final | Only after a successful turn and a zero app-server exit. |

In text mode with both output streams on a decorated terminal, DFL also
shows the stderr excerpt when a built-in adapter fails before reporting.
Use the [attempt logs](#attempt-logs) for full output. A tool failure
can appear in the display and statistics without failing the agent step.

On a decorated terminal, blank lines separate the block from other output.
The bold cyan header shows the step number, agent and optional output name:
`◆ result step 2 writer draft` for a named call or `◆ result step 2 writer`
for an unnamed call. Plain output (including pipes and `TERM=dumb`) omits
`◆` and ends the header with a colon. The original response follows,
indented four spaces.

The body renders a small Markdown subset: ATX headings, bold/italic, inline code, fenced code blocks
(```/~~~, content indented two extra spaces, no inline parsing inside),
bullet lists (`•`), task lists (`☐` and `☑`), numbered lists, block quotes
(`›`), horizontal rules, and inline links as `label (url)`. Wrapped list
items align under the text. Pipe tables with a header and separator row
use Unicode borders and respect left, center, and right alignment. Long
cells wrap within their columns. If the columns would be too narrow,
DFL prints each record as `header: value` lines instead. Tables with more
than 64 columns or a malformed separator keep their pipe syntax.
Unsupported forms such as HTML and unclosed markers remain literal. Original ESC and
control characters from model text are neutralized in the decorated block
(`ESC` as `^[`, other controls as U+FFFD) while tabs are preserved. With
`NO_COLOR` the same decorated structure and Unicode markers are emitted
without any SGR sequences. The final response body is word-wrapped to the
terminal width on a TTY without `--verbose` (plain and decorated output),
with the original indentation kept on continuation lines and a hard
character split fallback for words wider than the line; the header lines
are not wrapped. Piped/non-TTY output, `--verbose`, and missing terminal
width keep the unwrapped lines. The full response is never truncated, and
the block is written atomically relative to the spinner status area and
active tool lines. JSONL `agent_final.text` always carries the original
unwrapped final text.

#### Step results and run summary

- Step end: `ok step <n>  <agent>  <duration>` or
  `failed step <n>  <agent>  <duration>` (decorated terminal shows a green
  `✓` or red `✗` marker instead of the status word).
- Shell steps print `> step <n>  shell [<name>]  timeout <duration>  workspace
  <path>` at start (the name is omitted when unnamed) and `ok step <n>  shell
  [<name>]  <duration>` or `failed step <n>  shell [<name>]  <duration>` at
  end, with the same markers/colors as agent step lines. Script steps print
  the same lines with `script [<name>]` (`script` without a name when unnamed).
  On failure the last five stderr-log lines are echoed to stderr as
  `stderr  step <n>  shell [<name>]  <line>` or
  `stderr  step <n>  script [<name>]  <line>`, all lines with `--verbose`.
- Control flow and statements: `~ until <i>/<max>`, `for-in` progress by
  input position and list length,
  `-> run-file [<name> ]<target>  depth <n>`, `<- return <value>` for
  `return` statements (`<- return (no output)` when the value is empty or
  absent), `* <message>` for `log` statements, and nested step/statement lines
  indented by two spaces per `until`/`for-in`/`run-file` level. On a decorated terminal, `↩ return`
  introduces the full value. DFL renders Markdown and wraps the body just as
  it does for a [final response](#final-response-and-diagnostics). In pipes
  and with `TERM=dumb`, DFL prints the full value on one line and escapes
  control characters, including newlines. `return` is not a step and does not consume a step number.
- Done summary:
  `done ok  run <run_id>  steps <n>  ok <n>  failed <n>  <duration>` (status
  may be `ok`, `failed`, `interrupted`, `waiting` or `rejected`; a decorated terminal prefixes the
  line with `✓`, `✗`, or `!`), followed by indented columns:
  `logs       <log_dir>`, `artifacts  <artifacts_dir>`, and, if any Pi or Codex steps
  ran, `stats      tools <n>  errors <n>  turns <n>  tokens <n> (in <n>,
  out <n>, cache <n>)` with `  cost <formatted>` only when the provider
  reported a cost. If the line is too wide for the terminal, DFL wraps the
  statistics instead of dropping fields. `errors` counts failed tool calls,
  including failures that the agent later fixed. External adapters do not
  produce a stats line. On a resume,
  `steps`/`ok`/`failed` count agent, shell and script attempts performed by
  this invocation, while `stats` counts only built-in agent attempts. Token counts and
  cost use compact human formatting; durations
  print seconds below one minute and `XmYYs`/`XhYYmZZs` for longer runs.
  When the run status is `failed` or `interrupted` and a resumable journal
  exists, a final `resume     dfl resume <run_id>` column is printed; it adds
  ` --workspace <dir>` (shell-quoted when needed) only when the current working
  directory is not the run's base workspace. After a successful interactive run,
  the terminal retains the same command with a `read only` label. Successful
  streaming runs, dry-runs and failures before journal creation omit it. The resume
  command line is never width-truncated so it remains copy-pasteable.

#### Live status

The [live screen](#interactive-sessions) replaces the streaming status area
for foreground interactive runs without `--verbose`. `--verbose` streams
without a spinner or in-place tool previews. For other decorated text output
while a Pi or Codex step runs, the
status area has a spinner line `⠋ step <n>  <agent>  <model>  <elapsed>`
(`<model>` is omitted when unresolved; for several parallel steps:
`⠋ <n> <agent> <model> <elapsed> · ...`) and a separate footer line
`<controls>  ·  <workspace>  <branch>  ·  <elapsed>  ·  <tokens> tok  ·  <cost>`
with a subdued keyboard hint. `<workspace>` is the workflow
workspace shortened with `~` for the home directory and, when still longer
than 24 characters, keeping the last path components with a leading `…/`.
`<branch>` is the current Git branch of the workspace (walking up to the
repository root and following a `.git` gitdir file for worktrees; a detached
HEAD shows the short commit hash), shortened in the middle with `…` above 20
characters. The branch, tokens, and cost segments are omitted when
unavailable (non-Git workspace, external adapter, or no usage yet). The
footer elapsed time is the total workflow time since the start of the
current invocation, updated live; token and cost usage is accumulated across
built-in steps. When space permits, the dashboard `stats` line and console
footer show uncached input, output and cache reads beside the total. Pi
reports usage on `turn_end`. Codex updates the live counts on
`thread/tokenUsage/updated` and records the final counts once on
`turn.completed`, without cost. On resume the footer
covers the current invocation. The terminal cursor is hidden while
the status area is drawn and restored when it is cleared. The status area is
cleared before any other console output and when the step ends; it is never
drawn in plain output or in `jsonl` mode.

`--verbose` expands tool calls and removes terminal-width truncation,
wrapping, result preview limits, stderr tail limits and dry-run field
truncation. It also works in pipes. It does not change Markdown rendering or the JSONL event schema.

### Dry-run preview

Dry-run text output emits one block per executed agent statement:

```text
> dry-run  step <n>  <agent>  workspace <abs-path>
  pi argv: <executable> <flags...> -- <prompt>   # Pi only
  codex argv: <executable> app-server --stdio <flags...>  # Codex only
  retries: <additional turns>                    # only if positive
  reads:  <original declarations>                # only if non-empty
  system prompt: <first line>                    # only if present
  instructions: <first line>                     # only if present
  model: <resolved model>                        # only if present
  thinking: <resolved thinking>                  # only if present
  writes: <original declarations>                # only if non-empty
  tools:  <names | (none)>                       # only if :tools present
  exclude tools: <names>                         # only if non-empty
  mcp:    <names | (none)>                       # only if :mcp present
  skills: <absolute paths | (none)>              # only if :skills present
  pi flags: <flags>                              # only if non-empty
  codex flags: <flags>                           # only if non-empty
  prompt: <first line>
```

and one block per shell statement:

```text
> dry-run  step <n>  shell [<name>]  workspace <abs-path>
  timeout: <effective duration>
  env: <NAME=value, ...>                         # only if :env non-empty
  command: <first line>
```

and one block per `run-script` statement:

```text
> dry-run  step <n>  script [<name>]  workspace <abs-path>
  timeout: <effective duration>
  interpreter: <executable>                     # only if :interpreter present
  args: <comma-separated expanded args>         # only if :args non-empty
  env: <NAME=value, ...>                        # only if :env non-empty
  script: <resolved script path>
```

The script target is resolved and must be an existing regular file, but the
script is not spawned.

- **Pi:** The text preview hides `--system-prompt` and `--append-system-prompt`
  values as `<elided>` unless you use `--verbose`. The positional prompt always
  appears as `<prompt>`.
- **Codex:** The argument preview shows static app-server arguments, not
  dynamic MCP overrides or RPC fields such as the model, instructions,
  prompt and `--yolo` policy. The tools, excluded tools and
  Pi flags carry `(ignored by Codex)`. Other adapters mark Codex flags `(ignored)`.
- **External:** No `argv` line appears.

These substitutions only affect the argument preview. With `--verbose`, multiline
`system prompt`, `instructions`, `prompt`, and `shell` `command`/`env` or
`run-script` `args`/`env` values print the label line followed by each value
line indented four spaces. Dry-run `log`/`until`/`for-in`/`run-file`/`return` text lines
use the same markers as real runs. Dry-run shares the logical step counter
between agents, shell statements and script statements and writes no logs.

<a id="machine-readable-mode---output-jsonl"></a>

### JSONL events

For the separate diagnostic format, see [`dfl doctor`](#dfl-doctor).
On `run`, `resume`, `gate`, `apply` and `discard`, `--output jsonl` writes NDJSON to
stdout: one JSON object per line, UTF-8, LF-terminated, flushed after each
line. Stdout contains only NDJSON event objects: no colors, no decorative
markers, no console prefixes, and no agent stdout; stderr is used for
diagnostics and errors. `--verbose` does not change JSONL events. The usual
[exit codes](#exit-status) apply. DFL does not set the terminal title in
JSONL mode or when piping text output. Each event has a
string `type`; durations (`duration_ms`) are milliseconds and counts/tokens/
cost are raw JSON numbers, not human-formatted strings. Missing
`model`/`thinking`/`cost`/`error` values are `null`; multiline strings are
escaped inside JSON strings. No schema version field is emitted; field names
and types in the tables below are the stable public schema. Internal
implementation details (such as stdout capture files) are not part of the
contract.

#### Real-run JSONL

| `type` | Fields |
| --- | --- |
| `run_start` | `run_id`, `logs`, `artifacts`, `workspace` |
| `run_resume` | `run_id`, `logs`, `artifacts`, `workspace` |
| `step_start` | `run_id`, `step`, `step_id`, `agent`, `name` (result name, defaults to `agent`), `workspace`, `model`, `thinking` |
| `bash_start` | Shell step (legacy event name): `run_id`, `step`, `step_id`, `name` (string or `null`), `command`, `workspace`, `timeout_secs` |
| `bash_end` | Shell step (legacy event name): `run_id`, `step`, `step_id`, `name` (string or `null`), `ok`, `duration_ms`, `exit_code` (number or `null`), `error` (string or `null`) |
| `script_start` | Script step: `run_id`, `step`, `step_id`, `name` (string or `null`), `script` (resolved path), `interpreter` (string or `null`), `args` (array), `workspace`, `timeout_secs` |
| `script_end` | Script step: `run_id`, `step`, `step_id`, `name` (string or `null`), `ok`, `duration_ms`, `exit_code` (number or `null`), `error` (string or `null`) |
| `tool` | `run_id`, `step`, `agent`, `tool`, `ok`, `detail` (`null` when no detail) |
| `agent_final` | `run_id`, `step`, `agent`, `text` (only emitted when non-empty; raw final text from Pi or Codex, never Markdown-rendered or control-sanitized) |
| `trace` | `run_id`, `step`, `agent`, `step_log` |
| `step_end` | `run_id`, `step`, `step_id`, `agent`, `name` (same as `step_start`), `ok`, `duration_ms`, `error` |
| `log` | `run_id`, `message` (raw message text, without a console marker prefix) |
| `until` | `run_id`, `iteration`, `max` |
| `for_in` | `run_id`, `iteration` (one-based input position), `total` (list length), `parallel` (loop limit, default 1). For unavailable dry-run sources: `run_id`, `skipped: true` instead. |
| `run_file` | `run_id`, `name` (string or `null`), `target`, `depth` |
| `return` | `run_id`, `text` (full returned string, or `null` for no output) |
| `stats` | `run_id`, `tools`, `tool_errors`, `turns`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `total_tokens`, `cost` (number or `null`), `cost_reported` (bool) |
| `gate_pending` | Run and request IDs, gate name, round, instructions, resolved reads and writes, and available actions. For choice gates, `choices` contains `items` (ordered objects with `id`, `label`, optional `description` and `recommended`), `multiple` and `custom` (booleans). |
| `gate_resolved` | Identifies the run, request and accepted decision. Choice answers include `selected` (item IDs) and `custom` (custom text or `null`). |
| `done` | `run_id`, `status` (`ok`/`failed`/`interrupted`/`waiting`/`rejected`), `steps`, `ok`, `failed`, `duration_ms`, `logs`, `artifacts`, `error` |

A fresh run starts with `run_start`; a resume starts with `run_resume`.
`done` reports the execution outcome, including failure or interruption.
With automatic publication, check [publication events](#publication-events)
and the exit status too. An error before
run setup (CLI, config, read, parse, validation or parameter failure) produces
no events: stdout is empty, stderr shows `error: ...` and the exit code is `1`.
There is no standalone `error` event. A failed attempt has `ok: false` and an
`error` on its end event. A handled failure need not fail the run.

If DFL cannot write `step_end` to `run.jsonl`, the text summary and `done`
count one failed attempt even if the process succeeded. The public `step_end`,
`bash_end` or `script_end` event reports the write error unless the attempt
was interrupted, in which case the interruption takes precedence. Later
output contract checks do not change the attempt status.

- `steps`, `ok` and `failed` count agent, shell and script attempts in this invocation.
  If at least one built-in agent attempt ran, `stats` precedes `done` (in
  text mode, the stats line follows the summary). Counts include available
  statistics from failed attempts. See [Pi events](#pi-events-and-usage) and
  [Codex events](#codex-events-and-usage). Only Pi can report cost. Without
  reported cost, `cost` is `null` and `cost_reported` is `false`.
- Pi and Codex counters accept sums up to `2^64 - 1`. If an event would
  overflow a counter, DFL rejects the event and keeps earlier statistics.
  If adding a finished attempt would overflow the run totals, DFL excludes
  that attempt's entire contribution, including cost. Either overflow fails
  the step without replacing an existing execution error. While parallel
  attempts would overflow the live total, the footer shows only completed
  attempts whose statistics were accepted.
- `tool` records completed calls. The attempt log retains adapter events,
  including starts. `agent_final.text` never receives Markdown formatting,
  control-character replacement or line wrapping.
- `step_id` identifies the static statement in the [workflow JSON](#workflow-json-schema).
- In `parallel` and concurrent `for-in`, events can interleave. DFL writes each line atomically.
  Correlate events by `run_id`, `step` and `agent`.

#### Publication events

Automatic and manual publication use the same event types:

| Command | Start | Success | Conflict | Other failure |
| --- | --- | --- | --- | --- |
| `apply` | `apply_start` | `apply_done` | `apply_conflict` | `apply_error` |

`discard` reports removal of the private workspace. Standalone publication
commands do not start a workflow. Check their exit status as well as their
events. During automatic publication, `apply_conflict` or `apply_error` leaves
`done.status` at `ok` for completed execution, but the command exits `1`.
Do not automatically retry `apply_conflict`: if publication is `conflicted`,
changes are already in the worktree. [Resolve them in Git](#resolve-a-published-conflict).
Only retry `dfl apply ID` if publication is still `pending` and the cause has
been addressed.

#### Dry-run JSONL

DFL emits one `dry_run` event per agent invocation whose dry-run
preparation succeeds, one `dry_run_shell` event per `shell` statement, one
`dry_run_script` event per `run-script` statement, a `gate` preview (`run_id`,
`name`, `instructions`) without a pending request, and `log`, `until`, `for_in`,
`run_file`, and `return` events when those execute; dry-run emits no
`run_start`, `bash_start`, `bash_end`, `script_start`, `script_end`,
`step_start`, `step_end`, `stats`, or `done`. Preparation failures, such as a
missing Pi model for `--provider` or conflicting Codex flags, produce no
`dry_run` event and do not consume a dry-run step number. Agents, shell
statements and script statements share the dry-run `step` counter. End of
stream is EOF and exit status is the result. A `dry_run` event has fields:

`type`, `step`, `step_id`, `retries` (additional turns, default `0`), `agent`, `name` (result name, defaults to `agent`), `workspace`, `argv` (`null` for an external command;
Pi executable and flags without `-- <prompt>`; Codex executable and static
`app-server --stdio` arguments as in the [text preview](#dry-run-preview)),
`reads`, `writes`, `system_prompt`, `instructions`, `model`, `thinking`,
`tools`, `exclude_tools`, `mcp`, `skills`, `pi_flags`, `codex_flags`, `prompt`.

A `dry_run_shell` event has fields: `type`, `step`, `step_id`, `name` (string
or `null`), `workspace`, `timeout_secs` (effective integer seconds), `env`
(array of `[name, value]` string pairs after template expansion), and
`command` (template-expanded command, with unavailable required outputs shown
as `<output:name>`).

A `dry_run_script` event has fields: `type`, `step`, `step_id`, `name` (string
or `null`), `workspace`, `timeout_secs` (effective integer seconds),
`interpreter` (string or `null`), `script` (resolved absolute path), `args`
(array of template-expanded strings), and `env` (array of `[name, value]`
string pairs after template expansion).

For `dry_run`, `reads` and `writes` are arrays of the original declared path
strings (for example `"in.md"`, `"(artifact \"plan.md\")"`, or
`"(optional \"x\")"`), not resolved absolute paths. Optional lists use `null`
when the option was absent and `[]` when present but empty. The fields
`exclude_tools`, `pi_flags` and `codex_flags` are always arrays (empty if none).
For both adapters, non-empty `skills` arrays contain resolved absolute paths.
String fields contain full values, not first lines. Pi `argv` includes real
system prompt and instruction values. Both adapters expose full prompt fields
even when the argument preview hides them. Treat this output as sensitive.

## Built-in `pi` adapter

DFL launches Pi directly in the agent workspace without a shell. Stdin is
null. See [agent environment](#agent-environment), [attempt logs](#attempt-logs),
[timeouts](#timeouts) and [interruption](#interruption-and-recovery) for the
shared process rules.

Pi argv is built in this order: global command tail (from the configured Pi
command plus config `:pi-flags`, validated by the allowlist), agent
`:pi-flags`, `--mode json`, `--no-session` (except for
[correction sessions](#correction-sessions)), then `--system-prompt <value>` if
`:system-prompt` is set, `--append-system-prompt <instructions>` if
`:instructions` or `:restrictions` is set, tool/MCP flags (see below),
skills flags if `:skills` is set (`--no-skills` and repeated
`--skill <absolute>`; paths and
`skill:<name>` references are resolved before the step starts, with workspace
`.agents/skills` taking precedence over `~/.agents/skills`), `--model <resolved
model>` and `--thinking <resolved thinking>` when resolved, then `--` and the
prompt argument.

Tool/MCP argv construction:

- Start with the agent's `:tools` allowlist if present. If non-empty `:mcp` is
  present and `:tools` is absent, start instead from `read,bash,edit,write`.
- For non-empty `:mcp`, add `codemode` and `tool_search` if not already
  present, then add `mcp__<server-with-dashes-replaced-by-underscores>__*` for
  each server.
- If the resulting allowlist is present and empty, emit `--no-tools`; if
  present and non-empty, emit `--tools <comma-joined>`.
- Emit `--exclude-tools <comma-joined>` when `:exclude-tools` is non-empty.
- Emit `--no-mcp` when `:mcp` is explicitly empty, or when no non-empty `:mcp`
  was used and the allowlist contains no `mcp__` pattern.

Before execution the adapter rejects (as runtime errors) a provider flag
(`--provider` in the command tail/config flags or agent `:pi-flags`) when no
model is resolved, and rejects MCP usage combined with `--no-extensions`/`-ne`
in agent or command/config Pi flags. These Pi options do not apply to Codex
or an external command.

### Agent prompt

On the initial turn Pi receives this prompt after `--`. Codex receives the same prompt in `turn/start`,
with a skill list prepended when applicable:

```text
You are DFL agent '<name>'.
Input files:
<resolved read paths, one per line>        # only when non-empty
Output files (you must create them):
<resolved write paths, one per line>       # only when non-empty
Artifacts directory: <absolute artifacts_dir>
Scratch directory (intermediate files, not validated): <absolute tmp_dir>

<effective task, including any document contracts>
```

### Pi events and usage

DFL accepts a Pi JSONL stream only under these rules:

- Each line must be valid UTF-8 and a valid JSON object with a string `type`.
  A trailing CR on a line is tolerated; empty stdout fails; the stream must
  end with LF.
- The first record's `type` must be `session`.
- There must be a terminal `agent_settled` record with boolean `"aborted":
  false`. `aborted: true` or a missing/non-boolean `aborted` is an error. No
  records may appear after `agent_settled`.
- Any invalid record, missing terminal record, or invalid stream is a runtime
  error. A non-zero Pi exit status also fails the step.

While consuming the stream the adapter emits `tool` events, and after a valid
stream finishes it emits `agent_final`/`trace` events (and text equivalents)
and aggregates stats:

- `tool_execution_end`: increments `tools`; increments `tool_errors` if
  `isError` is true; emits a `tool` event with `toolName` (default `unknown`)
  and `ok = !isError`. If a prior `tool_execution_start` with a matching
  `toolCallId` produced a recognized detail from `args`, that detail is
  attached; otherwise `detail` is `null`. The detail heuristics are described
  in Text mode above.
- `turn_end`: increments `turns`; from `message.usage` aggregates `input`,
  `output`, `cacheRead`, and `totalTokens` (falling back to input+output+
  cacheRead+cacheWrite when `totalTokens` is absent), and accumulates
  `usage.cost.total` when present (marking `cost_reported`). If any token
  count used in the calculation exceeds `2^64 - 1`, DFL rejects the entire
  turn, including its cost. This rule also applies when reading history.
- `message_end` with `message.role == "assistant"`: DFL joins all text
  items in `message.content` with `\n`. The last such message supplies the
  final response.

A valid stream can produce a [final response and diagnostics](#final-response-and-diagnostics)
even if Pi exits with a non-zero status. An invalid stream cannot.

## Built-in `codex` adapter

Select Codex with `--adapter codex`, `DFL_ADAPTER=codex` or `(set :adapter "codex")`.
The command must be a single executable name or path with no arguments,
whitespace, leading `-` or NUL. DFL runs Codex in the agent workspace.
Use a Codex CLI that supports `mcp list --json` and `app-server --stdio`
(verified with Codex 0.180.0).

After MCP discovery, DFL starts a private `codex app-server --stdio` process
for each attempt, including corrections. It initializes the JSON-RPC connection,
starts a new thread with `thread/start` and sends the [agent prompt](#agent-prompt)
in `turn/start`. Each server handles one turn. Separate calls never share a
conversation. Threads are ephemeral unless the call enables
[corrections](#correction-sessions); each correction resumes that exact thread
on a fresh server.

The adapter is noninteractive. It declines command and file approvals and MCP
elicitation, grants no requested permissions and rejects unsupported requests.
On cancellation or timeout, DFL attempts `turn/interrupt` for an active turn
before stopping the server. If you cancel while DFL stops the app-server or
MCP discovery process group after a timeout, the run ends as `interrupted`
(exit `130`). Resume retries an interrupted correction on the same thread
without spending another retry.

### Codex flags

Set defaults in `init.dfl` with `(adapter codex :flags ("--strict-config"))`.
Use `:codex-flags ("--no-subagents")` on an agent, not in `set`. Both lists
accept `--subagents`, `--no-subagents` and `--strict-config`. DFL rejects duplicate
flags and opposing subagent switches within or across the lists. An agent
cannot override a switch from the config. DFL passes `--strict-config` to the
server and translates the subagent switches into feature overrides.

**Danger:** Only `(adapter codex :flags ...)` in the config accepts `--yolo`.
It bypasses approvals and sandboxing. DFL never adds it by default. Enable it
only with explicit consent in an independently isolated environment.

### Agent options by adapter

DFL checks the syntax of all options. Both adapters support `:mcp` and `:skills`.

| Agent option | Pi | Codex |
| --- | --- | --- |
| `:instructions`, `:restrictions` | Passes the [effective instructions](#agent-environment) through `--append-system-prompt`. | Sets `developerInstructions` to the same text. |
| `:tools` | Allows only the listed tools. | Ignores the list. Even `:tools ()` leaves tools available. |
| `:exclude-tools` | Excludes the listed tools. | Does not exclude any tools. |
| `:pi-flags` | Passes validated flags to Pi. | Ignores them. |
| `:codex-flags` | Ignores them. | Applies validated switches at server startup. |
| `:skills` omitted | Uses default discovery. | Uses default discovery. |
| `:skills ()` | Passes `--no-skills`. | Suppresses the automatic skill catalog. |
| Non-empty `:skills` | Passes `--no-skills` and one `--skill` per entry. | Suppresses the catalog and lists selected skills in the prompt. |

For either adapter, DFL resolves paths and `skill:<name>` references before
launch. Name lookup skips `SKILL.md` files with unclosed frontmatter.
Dry-run output and `step_start` logs show resolved absolute paths.

For Codex, any explicit list adds `-c skills.include_instructions=false` and
`-c skills.bundled.enabled=false`. For each directory, DFL requires
a regular `SKILL.md` file that resolves inside it. A direct file path must
resolve to a regular file. Explicit Codex skill files must be readable UTF-8,
including during dry runs. DFL prepends a JSON catalog to the initial task,
not to corrections. Each entry contains the frontmatter `name`, `description`
and absolute `location`. A missing name defaults to the directory name for
`SKILL.md` or the file stem otherwise. A missing description defaults to an
empty string. DFL asks Codex to read relevant files on demand instead of
embedding their bodies. This does not isolate files or restrict tools.

### Temporary Codex configuration

MCP discovery and the app-server use the same `CODEX_HOME` for each
attempt. DFL never copies authentication files.

- For ordinary file-based authentication with `auth.json` present, DFL keeps
  the original `CODEX_HOME` without creating or selecting a profile.
  The base and project configuration layers still apply.
- Otherwise, DFL creates a private `CODEX_HOME` (mode `0700`) in the system
  temporary directory or, for corrections, in the private session directory.
  It copies `config.toml` or creates an empty one if
  absent. For default discovery on Unix, DFL links individual user skills into
  the temporary home. It skips broken links and the managed `.system` directory.

DFL cleans up the temporary home on exit, errors and handled interrupts.
[Correction sessions](#correction-sessions) retain it across turns and
interruptions. A change to the home, authentication mode or `config.toml`
prevents continuation. `SIGKILL` prevents cleanup.

### Codex settings

DFL sends these fields in `thread/start` or `thread/resume` when configured:

- `model` is the resolved model ID.
- `developerInstructions` contains the [effective instructions](#agent-environment).
- `baseInstructions` contains the `:system-prompt` text.
- `config.model_reasoning_effort` is the thinking level (`off` becomes `none`).
- `--yolo` sets `approvalPolicy` to `never` and `sandbox` to `danger-full-access`.

### MCP discovery

Before each real invocation, DFL runs the selected executable with
`mcp list --json` in the agent workspace. It disables each enabled server
outside `:mcp` by name. Omitted or empty lists disable all listed servers.
Unknown or disabled requested servers, invalid inventory and discovery failures
stop the step. Dry-run does not run discovery or show dynamic overrides.
This filters configured servers; it is not a sandbox.

### Codex events and usage

DFL matches RPC responses and notifications to the active thread and turn.
The attempt log records `thread.started`, `turn.started`, recognized
`item.started` and `item.completed` events, and `turn.completed` on success.
`item.delta` records carry assistant text, public reasoning summaries and
command output for live previews. These fragments never supply the answer.
DFL ignores unrelated threads and retryable error notifications. RPC failures,
invalid responses, unexpected turn IDs and failed or interrupted turns fail
the attempt.

**Tools.** DFL maps `command_execution` to `bash`. For `mcp_tool_call` and
`dynamic_tool_call` it uses the tool name, falling back to the item type.
It also recognizes `file_change`, `web_search`, `collab_tool_call` and
`image_view`. Tool starts require an ID. Each completed tool increments
`tools`. A status of `failed`, `declined` or `cancelled`, or a non-zero
numeric `exit_code`, also increments `tool_errors` and sets `tool.ok` to
`false`. This alone does not fail the turn.

In Activity and compact Details, DFL labels a command `read`, `search` or `list` when
Codex reports a single usable `commandActions` entry of type `read`,
`search` or `listFiles`. Missing, ambiguous or unknown actions stay `bash`.
A `file_change` with one file path appears as `edit`. These labels do not
change tool counts, JSONL tool events or the original commands in expanded Details.

**Usage.** DFL takes the latest cumulative `thread/tokenUsage/updated` totals
and subtracts the last historical turn's total once on resume. If Codex
omits `thread.turns`, DFL learns historical IDs from usage updates until
Codex identifies the new turn. Repeated or older totals do not add to usage.
If the historical total is missing or ambiguous, DFL omits usage rather than
counting prior turns again. A completed turn counts even without `usage`.
When present in the normalized `turn.completed` event,
`usage` must contain unsigned integer `input_tokens` and `output_tokens`.
`cached_input_tokens` defaults to zero and cannot exceed the input count.
DFL rejects overflow. It reports uncached input and cache reads separately:

| Codex usage | DFL `stats` example |
| --- | --- |
| `input_tokens: 10`, `cached_input_tokens: 8`, `output_tokens: 3` | `input_tokens: 2`, `cache_read_tokens: 8`, `output_tokens: 3`, `total_tokens: 13` |

Codex contributes no cost. The total includes cached input exactly once.

**Completion.** DFL requires `turn/completed` with status `completed`, no
turn error and a successful server exit. Only completed `agentMessage` items
from this turn can supply the answer. Commentary does not count. See
[final response and diagnostics](#final-response-and-diagnostics).

## External command adapter (`:agent-command`)

When no adapter is explicitly selected and an external command is configured,
DFL runs the command string with `sh -c <command>` in the agent workspace.
The command inherits stdin and receives the [agent environment](#agent-environment).
DFL does not parse the shell command or apply Pi or Codex command settings
and flags. Failure to start or a non-zero exit is a runtime error. The same
[timeout](#timeouts) applies to the command's process group. DFL creates empty
attempt logs and does not capture external stdout as an agent output.

In text mode the external command's stdout and stderr are inherited (DFL adds
only its step start/end lines). The live screen temporarily yields the terminal
to external commands. `[Ctrl+C]` still interrupts the run. In `jsonl` mode the command's stdout is
redirected to stderr so stdout remains a clean NDJSON event stream. `exec`
also routes command stdout to stderr. Stderr stays on stderr in both modes.
Dry-run does not execute the command and sets JSONL `dry_run.argv` to `null`.

## Interactive workflow picker

`dfl run` without a path or name uses the picker. It requires stdin and
stderr to be terminals; if either is not a TTY it fails immediately with a
message asking for an explicit file and does not read stdin. The entire dialog
(list, warnings, prompts, invalid input, cancellation) is written to stderr,
leaving stdout clean for normal or `--output jsonl` run output.

The picker omits libraries and workflows with `:hidden #t`. This does not
restrict explicit launches or change what the session picker shows.

Search locations and ordering:

1. `<launch_cwd>/.dfl/workflows` (the cwd from which `dfl` was launched, not
   `--workspace`);
2. global `$HOME/.dfl/workflows` if `HOME` is set.

Missing directories, unavailable `HOME`, and paths that are not directories
are ignored; missing directories are not created. The scan is non-recursive,
does not follow symlinks (symlinked directories/files are skipped), and
accepts regular files whose extension is exactly `.dfl`. Files inside each
directory are sorted by full path; local files come before global files;
duplicate paths are removed. Each file is parsed and validated: invalid files
are skipped with a `warning: ...` line on stderr; visible workflows are listed with
display name `:name` (falling back to the file stem without `.dfl`, or
`workflow` if empty) and description `:description` (or `(no description)`).
Metadata/escaping matches `dfl info` (single-line). The dialog uses the
standard terminal palette on an interactive stderr unless `NO_COLOR` is set or
`TERM=dumb`.

On supported foreground terminals, the picker opens on a temporary screen.
Use `[↑/↓]` to select a workflow and `[Enter]` to confirm. The list shows the source
(local or global), filename and author. The preview shows the description and
parameter names (`?` marks optional parameters). Press `[/]` to filter by name,
description, source, filename, author or parameter name. Matching ignores case
and includes text that does not fit on screen. `[Backspace]` edits the filter.
`[Enter]` does nothing if there are no matches. `[Esc]` clears the search; outside
search, `[Esc]` or `[q]` cancels. `[Ctrl+D]` cancels even during search. `[Ctrl+C]`
interrupts selection (exit 130). The picker
restores normal line input before asking for parameters.

On simple terminals (including `TERM=dumb`), the picker prints a numbered
list with one blank line between entries:

```text
Available workflows (2):

   1  <name>  <description>
      <full path>

   2  <name>  <description>
      <full path>
```

The selection prompt is `? Select workflow number [1-<N>] (empty line or [q] to
cancel): ` (for one candidate, `[1]`). The `?` marker, numbers, names,
descriptions, paths, and prompts are styled with standard colors when
available; descriptions and paths are dim, names/indexes are emphasized.

Selection reads lines from stdin (trailing LF and optional preceding CR are
removed before processing):

- EOF cancels. After trimming, an empty line, `q`, `Q`, `й`, `Й` or `quit`
  (case-insensitive) also cancels.
- The trimmed input must be a number from 1 to the candidate count; invalid
  input prints `Invalid selection '<escaped text>'.` and repeats the prompt.
- Cancellation returns to main, prints `Cancelled.` to stderr, and exits `0`
  without starting the interpreter or creating run directories/logs. `[Ctrl+C]`
  is left as normal SIGINT.

After selecting a workflow, missing declared `:params` are asked in
declaration order. Already supplied `--param`/`--prompt` values are skipped.
Each parameter block is preceded by a blank line and starts with
`Parameter <i>/<n>: <name> (required)` or
`Parameter <i>/<n>: <name> (optional, default: "...")`; an optional
description follows indented two spaces on its own line. The value prompt says
`Value ([q] to cancel):` or `Value (empty line uses default "...", [q] to cancel):`.
Input handling:

- EOF or an exact match for `q` or `quit` (case-insensitive) at any parameter
  prompt cancels the entire selection with the same `Cancelled.` behavior.
  Unlike numbered selection, parameter prompts treat Russian letters as literal
  input.
- An empty line uses `:default` if present; otherwise it prints
  `Parameter '<name>' is required.` and repeats that parameter.
- Any other value is stored with all characters preserved except the trailing
  line ending (`\n` or `\r\n`); spaces are not trimmed.
- Workflows without `:params` ask no questions.

If no candidate workflows exist, `dfl run` exits `1` and prints the checked
directories plus a hint to add `.dfl` files or pass a file explicitly. After
selection, execution proceeds exactly as `dfl run <selected-file>` with the
same base workspace (`cwd`/`--workspace`) and flags.
