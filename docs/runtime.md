# DFL Runtime, Configuration, and CLI Reference

This document specifies operational behavior: configuration files, the CLI,
path and log resolution, agent environment variables, run artifacts, console
and machine-readable output, adapters, and the interactive workflow picker.
The normative language specification is [language.md](language.md); this
document does not redefine language syntax or semantics.

All error messages, diagnostics, and CLI output are in English. Errors go to
stderr as `error: ...` (with phase/line/column where available) and exit with
code `1`. An execution interrupted by SIGINT or SIGTERM prints an interrupted
runtime error and exits with code `130`. Successful commands exit with code
`0`; interactive cancellation is also code `0`.

## Configuration (`init.dfl`)

A configuration file uses the DFL S-expression syntax and has exactly this
shape:

- Its first form must be exactly `(dfl 1)` with no header options.
- Every later form must be a `set` or `adapter` form. There are no other forms in a config
  file; unknown forms are parse errors.
- `:workspace`, `:dry-run`, and `log` are not supported in configs. Workspace is
  set by `--workspace`, the workflow header, or an agent; dry-run is a CLI flag
  only.

Adapter sections are config-only. They configure an adapter without selecting
it. Replace the sample executables and model IDs before use:

```scheme
(dfl 1)
(set :adapter "codex" :agent-vars (model "default"))
(adapter pi
  :command "subpi"
  :flags ("--offline")
  :models ((fast "pi-fast") (default "pi-default") (smart "pi-smart")))
(adapter codex
  :command "subcodex"
  :models ((fast "codex-fast") (default "codex-default") (smart "codex-smart")))
```

All three fields are optional. Each adapter has its own model list; global
`:agent-vars` defaults refer to the selected adapter's profiles. The flat Pi keys
`:pi-command`, `:pi-flags` and `:models` correspond to Pi's `:command`,
`:flags` and `:models`, respectively. Do not define the same Pi field both ways.
See the [Codex adapter](#built-in-codex-adapter) before enabling any flags.

A `set` form contains one or more keyword/value pairs:

```scheme
(set :key value :another-key value)
```

Forms are executed top to bottom. Repeating a `set` key overrides its earlier
value, except that each adapter can have only one `:models` list. Unknown keys,
wrong value types, and empty strings for string-valued keys are errors.

| Key | Value type | Rules |
| --- | --- | --- |
| `:models` | list of profiles | Flat Pi profile list. The same rules apply inside either section. Each entry is `(name "model" ["thinking"])`; `name` is a symbol or string, non-empty after trimming, unique; `"model"` is a non-empty string; optional `"thinking"` is one of `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`. If `:models` is present, profiles `fast`, `default`, and `smart` are mandatory; additional profiles (for example `review`) are allowed in the same list. |
| `:agent-vars` | flat list of alternating keys and values | Empty list or a subset of the flat pairs `(model "profile" thinking "level")` (for example `(set :agent-vars (model "default" thinking "medium"))`). Duplicate or unknown pair names and odd lists are parse errors. When `:models` is present, `model` must name a configured profile (unknown is an error); without `:models`, a `model` reference is accepted with a warning and falls back to the adapter's default model. `thinking` must be in the allowed enum. Defaults apply to all agents, including agents from `run-file`; an agent `:model` overrides them. |
| `:adapter` | string | Built-in adapter name. Use `pi` or `codex`; `pi` is also the default when no adapter and no external command are selected. The selected adapter (CLI > environment > config) is validated at CLI startup for `check`, `run`, and `exec`; an unknown name is an error. |
| `:pi-command` | string | Command line for the built-in pi adapter, parsed without a shell at run/dry-run time. Supports whitespace-separated arguments, single/double quotes, and backslash escapes; quotes must be balanced and the line non-empty. The tail after the executable is validated by the pi-flag allowlist. See precedence below. |
| `:pi-flags` | list of strings | Global rare pi flags in the same narrow allowlist as agent `:pi-flags` (see [language.md](language.md)). Entries are validated when the config is parsed. The `--provider` model requirement is checked only when building a pi argv at run/dry-run time. |
| `:agent-command` | string | External command run through `sh -c` when no adapter is selected explicitly. Not parsed by DFL; non-empty string required. |
| `:agent-timeout` | string duration | Wall-clock timeout for each agent invocation. Value is a positive integer with a mandatory lowercase suffix `s`, `m`, or `h` (for example `"45s"`, `"30m"`, `"2h"`). Default is 30 minutes (`1800` seconds). Empty strings, zero, signs/decimals/whitespace, missing or unknown/uppercase suffixes, and overflow are config errors with the key and source span. Repeated `set` keeps the last value. Applies to both built-in adapters and an external `:agent-command`; there is no CLI, environment, or per-agent override. The limit is per invocation, measured in wall-clock time from process spawn until the direct child exits; parallel branches and `run-file` agents each get their own deadline. |
| `:bash-timeout` | string duration | Wall-clock timeout for each `(bash ...)` statement. Same duration syntax and validation as `:agent-timeout`. Default is 5 minutes (`300` seconds), so it is intentionally shorter than the agent timeout. Repeated `set` keeps the last value. There is no CLI or environment override; a statement's `:timeout` overrides it per step. The limit is per bash invocation, measured from process spawn until exit; parallel branches and `run-file` children each get their own deadline. |
| `:log-dir` | string | Default log root. Non-empty; leading `~` or `~/` is expanded using `HOME`. A relative path is resolved against the base workspace; absolute paths and `~` are allowed and are not confinement-checked. Overridden by CLI/environment as described under Logs. |

`:agent-timeout` and `:bash-timeout` are global config-only settings; they are
not overridable by CLI flags or environment variables. A bash statement's own
`:timeout` overrides `:bash-timeout` for that invocation. When an agent
invocation reaches its timeout, DFL stops its whole process group with
SIGTERM, sends SIGKILL after a two-second grace period, waits until the
process group is gone, and fails the step with the runtime error
`agent '<name>' timed out after <duration>` (for example `after 1s` or
`after 30m`). A timed-out bash step fails with
`bash '<name>' timed out after <duration>` when named and
`bash timed out after <duration>` when unnamed. The run status is `failed`
with exit code `1` (it is not an interrupted run) and remains resumable;
partial step logs and stderr logs are preserved. SIGINT/SIGTERM cancellation
keeps precedence and still yields `interrupted`/exit code `130`. Dry-run does
not execute agents or bash steps; it renders the effective bash timeout.

The model string inside a `:models` profile is the concrete model identifier
passed to the selected adapter. DFL validates only that it is non-empty; the `provider/model`
form is a convention, not a DFL validation rule. Workflows may reference only
profile names, never concrete model IDs. `:models` is optional: without it, a
config is valid even if `:agent-vars` names a model profile, and workflow
`:model` references are allowed. Each such reference emits a
`warning: ...` line on stderr and falls back to the adapter's default model (no
`--model` is passed; `DFL_AGENT_MODEL` is unset) while explicit thinking still
applies. Config load, `run`/`exec`, and `dfl resume` print the `:agent-vars` warning;
runtime agent execution and `dfl check` print workflow `:model` warnings.
When `:models` is defined, it must include the required `fast`, `default`, and
`smart` profiles even if the workflow uses only one of them, and a reference to
a profile not in that map is an error (at runtime and in `dfl check`).

### Config lookup and precedence

Configuration path:

1. `--config <path>`;
2. non-empty `$DFL_CONFIG`;
3. `$XDG_CONFIG_HOME/dfl/init.dfl` when `XDG_CONFIG_HOME` is non-empty;
4. `$HOME/.config/dfl/init.dfl` when `HOME` is set;
5. no config file (built-in defaults).

`check`, `run`, and `exec` load and execute the startup config before doing their
command work. If an explicit `--config` or `$DFL_CONFIG` path is missing,
loading fails with an error. If the default path is missing, built-in defaults
are used. A config parse/evaluation error aborts the command. `info` and
`resume` never load configuration: `resume` restores the effective adapter,
model profiles, agent defaults, agent and bash timeouts, log directory, and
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

Environment values for `DFL_ADAPTER`, `DFL_PI_CMD`, `DFL_AGENT_CMD`, and
`DFL_LOG_DIR` are ignored when empty or whitespace-only (the pi command and
log directory paths are trimmed for the emptiness check; `PI_BIN` is ignored
only when empty). `PI_BIN` is used as the executable path directly when no
command override is configured. The effective pi command consists of the
parsed executable/arguments or `PI_BIN` or `pi`, plus global config `:pi-flags`
appended to the command tail; that assembled tail is validated by the pi-flag
allowlist. Agent `:pi-flags` are appended later by the adapter.

Adapter selection: if `--adapter`, `$DFL_ADAPTER`, or config `:adapter` selects
an adapter, it is used (`pi` or `codex`). Otherwise, if an
external command is configured via CLI/env/config, the external command is
used; otherwise built-in `pi` is used. An explicit adapter (for example
`--adapter pi` or `(set :adapter "pi")`) overrides `:agent-command`.

## CLI

Commands:

- `dfl check <file.dfl> ...` — parse and validate a workflow or config file.
- `dfl info <file.dfl>` — print workflow metadata and declared parameters.
- `dfl run [<file.dfl>] ...` — run a workflow, or with no file start the
  interactive workflow picker.
- `dfl exec <file.dfl> ...` — execute a workflow and print only its root
  `return` value on stdout.
- `dfl resume <run_id> ...` — resume an interrupted or failed run from its
  journal without repeating completed steps.

`dfl` with no arguments or with `-h`/`--help` prints usage and exits `0`.
`-h`/`--help` encountered as a flag also prints usage and exits `0`. Unknown
commands and unknown flags are errors. A flag requiring a value errors when
the value is missing. More than one positional file argument is an error.
For single-value flags, a repeated flag keeps the last value; duplicate
`--param` names are errors. `--param` accepts `name=value` (split on the first
`=`), requires a valid parameter name, reserves `on-fail`, and allows an empty
value. `--prompt <text>` sets the special `prompt` parameter; using it
together with `--param prompt=...` is a duplicate-parameter error. `--workspace` and `--log-dir` expand a leading `~`/`~/` using `HOME`.

Flag applicability:

| Flag / value | `check` | `run` | `exec` | `info` | `resume` |
| --- | --- | --- | --- | --- | --- |
| `--workspace <dir>` | Accepted, ignored | Base workspace | Base workspace | Rejected | Base directory used to locate the run |
| `--config <path>` | Startup config path | Startup config path | Startup config path | Rejected | Rejected |
| `--adapter pi` or `--adapter codex` | Startup adapter validation | Adapter selection | Adapter selection | Rejected | Rejected |
| `--codex-command <exe>` | Accepted, ignored | Codex executable override | Codex executable override | Rejected | Rejected |
| `--pi-command <cmd>` | Accepted, ignored | Pi command override | Pi command override | Rejected | Rejected |
| `--agent-command <cmd>` | Accepted, ignored | External command override | External command override | Rejected | Rejected |
| `--log-dir <dir>` | Accepted, ignored | Log root override | Log root override | Rejected | Rejected |
| `--prompt <text>` | Accepted/validated, ignored | Sets `prompt` param | Sets `prompt` param | Rejected | Rejected |
| `--param <name=value>` | Accepted/validated, ignored | Repeatable param | Repeatable param | Rejected | Rejected |
| `--dry-run` | Accepted, ignored | Dry-run mode | Rejected | Rejected | Rejected |
| `--verbose` | Rejected | Full text-mode console output | Rejected | Rejected | Full text-mode console output |
| `--output <text\|jsonl>` | Rejected | Output format | Rejected | Rejected | Output format |

`info` accepts only the workflow file (plus help); any other flag is an error.
`check`, `exec`, and `info` require a file argument; `run` requires one unless
it starts the interactive picker; `resume` requires one positional `<run_id>`
and accepts only `--workspace`, `--verbose`, and `--output` in addition to
help. `exec` accepts the same launch flags as `run` except `--dry-run`,
`--verbose`, and `--output`, which are rejected. `--output`
is supported by `run` and `resume`; its default is `text`, and `jsonl` selects
NDJSON stdout output. `--verbose` is supported by `run` (including `--dry-run`)
and `resume`; it affects only text mode and is rejected by `check`, `exec`, and
`info`.

### `dfl check`

`check` loads the startup config first, then reads the target file. It treats
the target as a config when, after parsing S-expressions, any top-level form
after the first is a list whose first element is `set` or `adapter`; otherwise
it treats the target as a workflow.

- Workflow: parse and validate it and print one success line
  `ok <file>  agents <A>  statements <S>` (a decorated terminal shows `✓`
  instead of `ok`). Startup config and workflow `:model` profile references
  are resolved against the config: without `:models`, missing profiles print
  `warning: ...` lines on stderr and `check` still succeeds; when `:models` is
  configured, a workflow `:model` referencing an unknown profile is an error.
- Config: parse and evaluate it and print
  `ok <file>  config  forms <N>`. A target config whose `:agent-vars` names a model
  profile without `:models` prints a warning and still succeeds.
- Static checking covers workflow syntax/validation, workflow `:model` profile
  references against the startup config, and target config structure
  (keys/types, one `:models` per adapter, required profiles, profile model/thinking
  validity, `:agent-vars` profile reference when `:models` is present,
  `:pi-flags` allowlist). It does not check workflow `:skills` path existence
  or `skill:<name>` resolution, or `run-file` children, or exercise runtime
  adapters. Checking a target config validates the selected adapter and section commands.
  It does not validate the legacy `:pi-command` tail or enforce the
  `--provider` requires-model rule; those run-time checks
  happen in `run`/dry-run. (The startup config's selected adapter name is still
  validated at CLI startup.)
- Edge case: a file containing only `(dfl 1)` has no `set` or `adapter`, so `check` treats
  it as a workflow and fails validation with “the file must contain at least
  one statement”, even though startup accepts `(dfl 1)` as a valid empty
  config with defaults.

### `dfl info`

`info` reads and statically validates a workflow file without loading any
config and without executing it. It accepts only a workflow path. Output lines:

```text
file: <path>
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

With a file, `run` loads the startup config, validates the workflow, requires
the effective workspace to be an existing directory, applies the parameter
contract, and executes statements. Errors before a resumable journal/run setup
exists (CLI/config/read/parse/validation/parameter errors) produce empty
stdout, `error: ...` on stderr, and exit code `1`; a startup failure after the
journal is created (for example log-file setup failure) prints the failed done
summary and resume hint before exiting. Parameters follow the
language contract: with `:params`, missing required or unknown parameters fail
before run directories are created; `:params ()` rejects any parameter;
without `:params`, open mode applies. `run-file` applies the child's contract
before the child body and reports child errors through `:on-fail` if present.

With no file, `run` enters the interactive picker described below before any
interpreter execution. All other `run` flags (workspace, config, adapter,
commands, log-dir, prompt, params, dry-run, verbose, output) remain available; the
selected workflow uses the same base workspace (`cwd`/`--workspace`), not the
workflow file's directory, unless the header/agent changes it.

Dry-run differences: creates the run directory and `artifacts/`/`tmp/`,
validates parameters/workspaces/models/reads/prompt templates, resolves skills, and
renders dry-run step output; does not execute adapters, does not check or
create `:writes`, and does not write logs (no `run.jsonl`, no step logs, no
`.stderr.log`). Required output placeholders and `(output "name")` evaluate to
`<output:name>` in dry-run; `(param "name")` reads effective parameters; bash
steps are rendered as `dry_run_bash` / text blocks without execution. A
`return` statement executes its expression in dry-run (using placeholders),
emits its normal text/JSONL event, and ends the current program early, and a
reached `(fail "message")` aborts the dry run with that message. External
`:agent-command` output is not captured at runtime, so workflows must use the
built-in `pi` or `codex` adapter to refer to agent outputs. For the built-in pi adapter dry-run also builds and validates each
effective pi argv (including models, MCP conflicts, and `--provider`), and
shows it in text/JSONL dry-run output. For an external `:agent-command` no
argv is constructed or validated and JSONL `argv` is `null`.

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
`--output` are rejected by `exec`.

### `dfl resume`

`dfl resume <run_id>` resumes a run that was interrupted, failed, or was
terminated by a crash. The command does not take a workflow file or any
launch flags: the canonical root workflow path, effective parameters, base and
program workspaces, log root/base, adapter configuration, model profiles,
agent defaults, and the effective agent and bash timeouts are restored from
the run journal. `--config`, `--adapter`,
`--pi-command`, `--codex-command`, `--agent-command`, `--log-dir`, `--prompt`, `--param`, and
`--dry-run` are rejected; only `--workspace` (for locating the run directory),
`--verbose`, and `--output` are accepted.

Run lookup uses the current directory or `--workspace <dir>` as the base
workspace. `dfl resume` first checks
`<base_workspace>/.dfl/runs/<run_id>/journal.jsonl`. If the workflow header
set `:workspace` to a subdirectory, the run directory lives under that program
workspace, and DFL writes a locator file
`<base_workspace>/.dfl/runs/<run_id>.locator` pointing to it; `resume` follows
that locator. A missing journal, invalid run id, journal version mismatch, or
run whose stored status is `done` is an error.

Before executing, `resume` verifies that every source file recorded in the
journal (the root workflow and any loaded `run-file` children) still exists
and matches its recorded fingerprint. A changed source file, including a
`run-file` symlink retargeted to different content, is an error. An exclusive
advisory lock on `<run_dir>/.lock` rejects concurrent resume while another
process is active; the OS releases the lock automatically when that process
exits (the file itself remains, with its last PID for diagnostics). A run with
status `interrupted`, `failed`, or `running`/no final status is resumable; a
stale `running` status after `SIGKILL` is treated as interrupted.

Execution semantics:

- DFL replays the program from its first statement using the journal. Completed
  leaf statements (`run`, `run-file`, `log`, `bash`, `return`) are skipped
  without invoking the adapter or shell, and recorded `if`/`until` decisions
  are reused instead of re-evaluating conditions.
- Completed `parallel` branches and `run-file` children are skipped; unfinished
  branches/iterations and interrupted agent steps are re-run from the start.
- Captured agent, named-bash, and named `run-file` outputs from completed steps are restored from the journal so
  later prompts and conditions use the same values.
- A failed `run`/`run-file`/`bash` whose `:on-fail` fallback was recorded is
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

- `run.jsonl` is appended with a `run_resume` event; an interrupted step has
  its `step_end` with `ok:false` and an error naming the interruption, and its
  partial `NNN-agent.jsonl` log is preserved for inspection.
- A retried step keeps its logical step number: step numbering counts
  completed steps and ignores failed or interrupted attempts that are retried,
  so the console, terminal title, and `step_start`/`step_end` events show the
  same number as the original attempt.
- Log-file sequence numbers continue after the highest existing numbered log
  in the log directory, so a retried step gets a new `NNN-agent.jsonl` and its
  earlier attempt logs are preserved. The `NNN` prefix is therefore an attempt
  sequence and can differ from the logical step number after a resume.
- Text mode prints `resume <id>` and an indented `logs  <dir>` line at start
  and a `done` summary whose status may be `ok`, `failed`, or `interrupted`.
  The `done` summary's `steps`/`ok`/`failed` counts and `stats` cover agent
  attempts performed by this invocation; earlier logs remain authoritative for
  the earlier attempts.

On SIGINT or SIGTERM, DFL requests cooperative cancellation: no new statement
starts, active adapter process groups receive SIGTERM, remaining group members
receive SIGKILL after a two-second grace period, and the command exits with
code `130`. For resumable `run` invocations the journal status becomes
`interrupted` and the advisory lock is released; `exec` runs have no journal
or lock to update. On `SIGKILL` the last complete `run` journal record remains
consistent, the OS releases the advisory lock, and a later `resume` treats
the run as interrupted.

## Path and log resolution

The language specification defines the base, program, and agent workspaces
and the path rules for `:reads`/`:writes`, `exists?`/`read-file`, `run-file`,
skills, and artifacts. The runtime binds workspace and log roots as follows:

| Item | Resolution | Confinement / absolute paths |
| --- | --- | --- |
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

### Logs and run directories

Each run creates a unique run directory under the program workspace:

```text
<program_workspace>/.dfl/runs/<run_id>/
  artifacts/     # per-run handoff directory, initially empty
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
`tmp/`, and (for resumable `run`) `journal.jsonl` and `.lock` remain under
`<program_workspace>/.dfl/runs/<run_id>/` even when the log root is overridden.
Resumable `run` invocations create the run/log directories and write logs and a
resume journal; `exec` creates the directories, artifacts, and logs but no
journal, lock, or locator; dry-runs create only `artifacts/` and `tmp/` under
the run directory, write no logs, and do not create a journal.

Log files in the effective per-run log directory:

- `run.jsonl` — DFL's own run log (one JSON object per line, fields below).
- `NNN-agent.jsonl` — per-agent attempt log, numbered sequentially (for
  example `001-agent.jsonl`); the sequence continues across resumes and is
  independent of the logical step number after a retry. For the built-in pi
  adapter this is the full stdout JSONL stream from `pi --mode json`; for Codex it is
  the JSONL stream from `codex exec --json`; for an
  external `:agent-command` an empty file is created.
- `NNN-agent.stderr.log` — stderr log for the attempt. For pi it contains pi's
  stderr; for an external command an empty file is created.
- `NNN-bash.stdout.log` and `NNN-bash.stderr.log` — raw stdout and stderr of a
  bash step attempt. Bash attempts share the same sequential attempt number as
  agent attempts (for example after `001-agent.jsonl` a bash step uses
  `002-bash.stdout.log`), and the sequence continues across resumes. Both
  files are created even if the process fails to start.

### `run.jsonl` schema

`run.jsonl` contains DFL's own events, not the pi stdout stream:

| `type` | Fields |
| --- | --- |
| `run_start` | `ts` (Unix ms), `run_id`, `pid`, `log_dir` (per-run log directory) |
| `run_resume` | `ts` (Unix ms), `run_id`, `pid`, `log_dir` (per-run log directory) |
| `step_start` | Agent step: `ts`, `run_id`, `step`, `kind` (`"agent"`), `agent`, `workspace`, `prompt`, `system_prompt` (`""` if absent), `instructions` (`""` if absent), `model` (`""` if absent), `thinking` (`""` if absent), `tools` (`null` if option absent, otherwise array), `exclude_tools` (array), `mcp` (`null` if absent, otherwise array), `skills` (`null` if absent, `[]` if explicitly empty, otherwise resolved absolute path array), `reads` (newline-joined resolved absolute paths string), `writes` (newline-joined resolved paths string), `step_log` (absolute step log path). Bash step: `ts`, `run_id`, `step`, `kind` (`"bash"`), `name` (output name string or `null`), `command` (template-expanded command), `workspace`, `timeout_secs` (effective positive integer seconds), `env` (JSON object of the effective environment additions/overrides, including `DFL_*` and `:env` values), `step_log` (absolute stdout log path). |
| `step_end` | `ts`, `run_id`, `step`, `kind` (`"agent"` or `"bash"`), `ok` (bool), `duration_ms`, `step_log`, `error` (string or `null`). Bash steps also include `exit_code` (integer exit code, or `null` when no exit status was obtained, for example on spawn failure, timeout, or interruption). |

`run_start` is written once when a fresh run starts (real runs only); each
successful `dfl resume` appends a `run_resume` event. Each executed agent or
bash attempt writes `step_start` then `step_end`; a retried step keeps its
logical step number across resumes, while its attempt logs receive a new `NNN`
sequence number. `step_end` records the agent or bash process itself; for
agents, declared `:writes` verification happens after the runner returns. For
named bash, the runner captures stdout and rejects invalid UTF-8 before
logging `step_end`, while trailing line-ending trimming and empty-output
handling happen in the interpreter. `log`, `until`, `run-file`, and `return`
events are not written to `run.jsonl`.

### `journal.jsonl` schema

`journal.jsonl` is DFL's internal append-only resume journal in the run
directory (never in an overridden log directory). It is a versioned JSONL
file, not part of the public `--output` event stream. Each line is one JSON
object with a string `type`; records are appended under a lock and synced, and
a trailing incomplete line after a hard crash is ignored on load.

| `type` | Fields / meaning |
| --- | --- |
| `meta` | The first record: `version` (currently `1`), `ts`, `run_id`, canonical `root`, `root_fingerprint`, `base_workspace`, `program_workspace`, effective `params`, `log_root`, `log_base`, adapter launch data for Pi, Codex or the external command, `models`, `agent_vars`, `agent_timeout_secs` (positive integer seconds; the effective `:agent-timeout`), and `bash_timeout_secs` (positive integer seconds; the effective `:bash-timeout`). Written once at run creation. |
| `source` | A loaded included source file: `path`, `fingerprint` (FNV-1a). Added for each `run-file` target using the lexical workspace-relative target path, so retargeting a symlink is detected; duplicated paths must keep the same fingerprint. |
| `decision` | A recorded condition result: `stmt` (stable execution address), boolean `value`. Used for `if` and `until` replay. |
| `leaf` | A completed leaf statement: `stmt`, boolean `ok`, `output` (captured agent output, normalized named-bash stdout, normalized named-`run-file`/`return` output, or `null`), `error` (string or `null` for caught failures). |
| `status` | `ts`, `pid`, `status`: `running`, `interrupted`, `failed`, or `done`. |

Because `leaf` records include captured agent, bash, `run-file`, and `return` output, `journal.jsonl`
may contain sensitive model or command text just like the step logs. Journal
format version mismatch or corruption is an error, and a run directory without
`journal.jsonl` (older runs) is not resumable. A version-1 journal whose `meta`
omits `agent_timeout_secs` (or stores `null`) resumes with the default
30-minute agent timeout, and one that omits `bash_timeout_secs` (or stores
`null`) resumes with the default 5-minute bash timeout; malformed values
(zero, negative, fractional, non-numeric, or overflow) are journal load
errors. `resume` uses the stored timeouts instead of the current `init.dfl`;
a bash statement's `:timeout` from the replayed workflow still overrides the
stored global bash timeout. The journal is created
for every fresh resumable `run` invocation produced by the CLI; `exec`,
library-embedded interpreter calls without journal setup, and dry-runs do not
create one.

## Agent environment

Both built-in adapters and an external `:agent-command` receive the
following variables in addition to the inherited process environment. Empty
optional values are set as empty strings, not omitted.

| Variable | Value |
| --- | --- |
| `DFL_AGENT_NAME` | Agent name. |
| `DFL_AGENT_PROMPT` | Template-expanded agent prompt. |
| `DFL_AGENT_SYSTEM_PROMPT` | `:system-prompt` value, or empty. |
| `DFL_AGENT_INSTRUCTIONS` | `:instructions` value, or empty. |
| `DFL_AGENT_MODEL` | Resolved concrete model from the selected profile, or empty. |
| `DFL_AGENT_THINKING` | Resolved thinking level, or empty. |
| `DFL_AGENT_READS` | Resolved absolute input paths, one per line; missing optional reads are omitted. |
| `DFL_AGENT_WRITES` | Resolved absolute output paths, one per line. |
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

DFL does not set `DFL_LOG_DIR` for agents: it is a global CLI/config log-root
override, and passing it to nested `dfl run` invocations would place their log
directories inside the parent run's logs. Inherited environment variables are
left inherited. `DFL_STEP_LOG` points to the step's `NNN-agent.jsonl` log file
(which is empty for an external adapter), while `DFL_RUN_LOG` points to
`run.jsonl`, which contains DFL's run/step events. These are log destinations,
not an output protocol for external commands.

## Bash environment

Each `(bash ...)` step runs `bash -c <expanded command>` with stdin
`/dev/null`, the current program workspace as working directory, and the
inherited process environment plus the following DFL variables. `:env` entries
are applied last and override inherited or DFL values (the `DFL_` prefix is
reserved and rejected by validation). `DFL_LOG_DIR` is not set; inherited
variables are left inherited.

| Variable | Value |
| --- | --- |
| `DFL_WORKSPACE` | Absolute program workspace path. |
| `DFL_RUN_DIR` | Absolute `<program_workspace>/.dfl/runs/<run_id>` path. |
| `DFL_RUN_LOGS_DIR` | Absolute effective per-run log directory. |
| `DFL_ARTIFACTS_DIR` | Absolute `<run_dir>/artifacts` path. |
| `DFL_TMP_DIR` | Absolute `<run_dir>/tmp` path. |
| `DFL_RUN_ID` | Current run identifier. |
| `DFL_STEP` | Current logical step number (shared with agent steps). |
| `DFL_STEP_LOG` | Absolute path to this attempt's `NNN-bash.stdout.log` file. |
| `DFL_RUN_LOG` | Absolute path to `run.jsonl`. |

Raw command stdout and stderr are written to `NNN-bash.stdout.log` and
`NNN-bash.stderr.log`; they are not streamed to the console. Named stdout is
captured as described in `docs/language.md` (UTF-8, trailing `\r`/`\n`
removed, whitespace-only treated as no output). A failing step echoes the last
five stderr-log lines to stderr (`stderr  step <n>  bash [<name>]  <line>`),
or all lines with `--verbose`. Bash steps run with the same process-group
cancellation and timeout supervision as agents; timeout errors use the
effective per-step or global bash timeout and remain resumable.

## Console and machine-readable output

`dfl exec` uses an internal output mode that suppresses every ordinary console
event and writes only the root `return` value to stdout; the modes below apply
to `run`, `resume`, and dry-run.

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
terminal size cannot be queried), except the `final:` agent response block and
the final `resume` command line, which are never width-truncated; stderr
diagnostics keep their full text. Without `--verbose`, long body lines of the
agent final response on a TTY are word-wrapped to the terminal width instead
of being truncated (continuation lines keep the block indentation, and words
longer than the available width are split by characters); the `final:` and
`◆ final  step <n>  <agent>` header lines are not wrapped. Piped output,
`--output jsonl`, and `--verbose` keep the original unwrapped lines.
Real `run` and `resume` invocations in text mode on an interactive terminal
(announced through OSC 2 with an ST terminator) set the terminal title to
`dfl run <run_id>` or `dfl resume <run_id>`. While one agent step is active
the title becomes `<base> - step <n> <agent>`; when several parallel steps are
active it becomes `<base> - <K> agents`. Control characters in the title are
replaced with spaces and the result is capped at 120 characters; prompts,
parameters, paths, and models are never included. On completion, including
cooperative failure and SIGINT/SIGTERM interruption, DFL sends an empty OSC 2
to clear the title. The previous title is not read or restored, tmux/screen
passthrough is not added, and cleanup cannot run on SIGKILL or abort. Title
updates share the stdout lock but do not clear the spinner status area, move
the cursor, or emit newlines. Title control uses the same gating as
decorations (`--output text`, TTY stdout, `TERM` not `dumb`); `NO_COLOR` does
not affect it, and piped output, `--output jsonl`, `check`, `info`, picker,
and `--dry-run` do not touch the title.
`--output jsonl` never emits colors, markers, the spinner, or width
truncation.

Plain-mode markers are listed first, with the decorated-TTY marker in
parentheses when it differs: step start `>` (`▶`), active tool `>` (`▸`),
completed tool `ok` (`✓`), failed tool `x` (`✗`), success `ok` (`✓`),
failure `failed` (`✗`), interruption
`interrupted` (`!`), until `~` (`↻`), run-file `->` (`↪`), log `*` (`◆`),
return `<-` (`↩`), ellipsis `...` (`…`). Bodies of `until` and `run-file` are
indented two spaces per nesting level.

Real runs print:

- Start of a fresh run: `run <run_id>` followed by an indented
  `logs  <log_dir>` line. On resume the first line is `resume <run_id>`.
- Step start:
  `> step <n>  <agent>  model <model>  thinking <thinking>  workspace <path>`,
  where `model ...` and `thinking ...` appear only when resolved. The
  workspace is always shown.
- Built-in pi tool events use the tool name as-is on a single line, two-space
  indented under the step: marker, optional parallel tag, bold tool name, a
  dim one-line argument summary, and a short completion stat or error text.
  Tool rendering follows pi's collapsed view by default (`--verbose`
  switches to the expanded multi-line view):
  - On an interactive text-mode terminal, the active line (marker `▸`) is
    printed to stdout as a normal line as soon as `tool_execution_start`
    arrives, so it is visible in the output stream above the spinner while the
    tool runs. Partial `tool_execution_update` output is ignored. On
    `tool_execution_end` the active line(s) are erased and the completed block
    is written in their place, with any still-active tool lines rewritten
    below it (so parallel calls keep their own lines): marker `✓` green on
    success, `✗` red on failure. In non-TTY text output only the completed line
    is emitted once on `tool_execution_end`; the active line is still printed
    once when `tool_execution_start` arrives, so the start of a running tool is
    visible in piped/captured text output as well. Update events add no output.
    JSONL mode keeps its single `tool` event per call.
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
  - Failure lines print the error text on the following line(s), indented
    four spaces and red, without truncation. Input contents, result bodies,
    and diffs are not printed in the collapsed view.
  - The expanded `--verbose` view prints the call header followed by input
    and result lines indented four spaces (inputs dimmed, results in normal
    color, diff lines `-` red/`+` green/context dim), with pi's per-tool
    preview limits replaced by full output.
  Tool paths are relative to the workspace (a leading `.dfl/runs/<run_id>/` is
  stripped so artifacts/tmp appear as such). On a TTY, long tool lines are
  wrapped to the terminal width with the original leading indentation kept
  on continuation lines instead of being truncated with an ellipsis; piped
  output stays unwrapped. Result text is taken from
  `tool_execution_end.result.content` items of type `text`. In parallel
  execution, when more than one step is active, tool lines carry a dim
  `[step <n> <agent>]` tag before the tool name.
  JSONL `tool.detail` keeps the compact legacy summary independent of
  `--verbose` and TTY detection: path/edit count/quoted command/subagent/
  pattern/generic recognized field, truncated to 72/80 characters with `…`
  (unknown tools fall back to the first recognized non-empty string argument).
- After a valid pi stream, if the last assistant text is non-empty, a final
  response block is printed, then `trace  <step_log>` is printed on stdout.
  In plain/non-TTY mode (and `TERM=dumb`) the block keeps the legacy raw
  layout: an indented `final:` line followed by the original text, indented
  four spaces. On a decorated terminal it is separated by blank lines, starts
  with a bold cyan `◆ final  step <n>  <agent>` header, and renders a small
  Markdown subset: ATX headings, bold/italic, inline code, fenced code blocks
  (```/~~~, content indented two extra spaces, no inline parsing inside),
  bullet lists (markers become `•`), ordered lists (numbering preserved),
  block quotes (`>` becomes `›`), and inline links `[label](url)` as
  `label (url)`. Unsupported forms (tables, HTML, horizontal rules, unclosed
  markers) and unknown lines fall back to literal text. Original ESC and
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
  unwrapped last assistant text. The
  last five lines of pi stderr (if the file is UTF-8 readable) are echoed to
  stderr as `stderr  step <n>  <agent>  <line>`; `--verbose` echoes all lines
  instead of the last five. These summaries are produced whenever the stream
  is valid, even if pi later exits with a non-zero status.
- Step end: `ok step <n>  <agent>  <duration>` or
  `failed step <n>  <agent>  <duration>` (decorated terminal shows a green
  `✓` or red `✗` marker instead of the status word).
- Bash steps print `> step <n>  bash [<name>]  timeout <duration>  workspace
  <path>` at start (the name is omitted when unnamed) and `ok step <n>  bash
  [<name>]  <duration>` or `failed step <n>  bash [<name>]  <duration>` at
  end, with the same markers/colors as agent step lines. On failure the last
  five stderr-log lines are echoed to stderr as
  `stderr  step <n>  bash [<name>]  <line>` (all lines with `--verbose`).
- Control flow and statements: `~ until <i>/<max>`,
  `-> run-file [<name> ]<target>  depth <n>`, `<- return <preview>` for
  `return` statements (`<- return (no output)` when the value is empty or
  absent), `* <message>` for `log` statements, and nested step/statement lines
  indented by two spaces per `until`/`run-file` level. The return preview is
  single-line: control characters and newlines are escaped, and the escaped
  preview is capped at 160 characters with an ellipsis (also under
  `--verbose`). `return` is not a step and does not consume a step number.
- Done summary:
  `done ok  run <run_id>  steps <n>  ok <n>  failed <n>  <duration>` (status
  may be `ok`, `failed`, or `interrupted`; a decorated terminal prefixes the
  line with `✓`, `✗`, or `!`), followed by indented columns:
  `logs       <log_dir>`, `artifacts  <artifacts_dir>`, and, if any pi steps
  ran, `stats      tools <n>  errors <n>  turns <n>  tokens <n> (in <n>,
  out <n>, cache <n>)` with `  cost <formatted>` only when the provider
  reported a cost. External adapters do not produce a stats line. On a resume,
  `steps`/`ok`/`failed` count agent and bash attempts performed by this
  invocation, while `stats` counts only pi agent attempts. Token counts and
  cost use compact human formatting; durations
  print seconds below one minute and `XmYYs`/`XhYYmZZs` for longer runs.
  When the run status is `failed` or `interrupted` and a resumable journal
  exists, a final `resume     dfl resume <run_id>` column is printed; it adds
  ` --workspace <dir>` (shell-quoted when needed) only when the current working
  directory is not the run's base workspace. Successful runs, dry-runs, and
  failures before journal creation do not print a resume line. The resume
  command line is never width-truncated so it remains copy-pasteable.
- While a built-in pi step runs in text mode on a decorated terminal, the
  status area has a spinner line `⠋ step <n>  <agent>  <model>  <elapsed>`
  (`<model>` is omitted when unresolved; for several parallel steps:
  `⠋ <n> <agent> <model> <elapsed> · ...`) and a separate footer line
  `Ctrl+C interrupt  ·  <workspace>  <branch>  ·  <elapsed>  ·  <tokens> tok  ·  <cost>`
  with a subdued `Ctrl+C interrupt` hint. `<workspace>` is the workflow
  workspace shortened with `~` for the home directory and, when still longer
  than 24 characters, keeping the last path components with a leading `…/`.
  `<branch>` is the current Git branch of the workspace (walking up to the
  repository root and following a `.git` gitdir file for worktrees; a detached
  HEAD shows the short commit hash), shortened in the middle with `…` above 20
  characters. The branch, tokens, and cost segments are omitted when
  unavailable (non-Git workspace, external adapter, or no usage yet). The
  footer elapsed time is the total workflow time since the start of the
  current invocation, updated live; token and cost usage is accumulated across
  pi steps and updated live from each `turn_end` event. On resume the footer
  covers the current invocation. The terminal cursor is hidden while
  the status area is drawn and restored when it is cleared. The status area is
  cleared before any other console output and when the step ends; it is never
  drawn in plain output or in `jsonl` mode.

`--verbose` is text-mode only and does not depend on TTY detection (piped
output can be verbose). It switches tool rendering to the expanded view and
disables console truncation: terminal-width line truncation/wrapping, tool
result omission (all lines are printed, with untruncated details), pi stderr
tail limiting (all lines are echoed), and dry-run prompt field truncation. The
final agent response body is word-wrapped on a TTY without `--verbose` (and
kept unwrapped with `--verbose`, piped output, or JSONL); its decorated
Markdown rendering does not depend on `--verbose`. JSONL events and schema are
affected only in that `agent_final.text` keeps the raw unwrapped original
text.

Dry-run text output emits one block per executed agent statement:

```text
> dry-run  step <n>  <agent>  workspace <abs-path>
  pi argv: <executable> <flags...> -- <prompt>   # pi adapter only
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

and one block per bash statement:

```text
> dry-run  step <n>  bash [<name>]  workspace <abs-path>
  timeout: <effective duration>
  env: <NAME=value, ...>                         # only if :env non-empty
  command: <first line>
```

The `pi argv` line shows the effective executable/flags before `-- <prompt>`;
values of `--system-prompt` and `--append-system-prompt` are elided as
`<elided>` unless `--verbose` is set, in which case their actual values are
shown (the positional prompt remains `<prompt>`). With `--verbose`, multiline
`system prompt`, `instructions`, `prompt`, and `bash` `command`/`env` values
print the label line followed by each value line indented four spaces. Dry-run
`log`/`until`/`run-file`/`return` text lines use the same markers as real runs. Dry-run
shares the logical step counter between agents and bash statements and writes
no logs.

### Machine-readable mode (`--output jsonl`)

`--output jsonl` is accepted by `run` and `resume`. It writes NDJSON to
stdout: one JSON object per line, UTF-8, LF-terminated, flushed after each
line. Stdout contains only NDJSON event objects: no colors, no decorative
markers, no console prefixes, and no agent stdout; stderr is used for
diagnostics/errors. `--verbose` has no effect on JSONL output or its schema. Exit codes are `0`/`1`/`130`
(`130` for an interrupted run). Terminal title control is disabled in JSONL
mode, so no OSC sequences are written to stdout or stderr; piped text output
likewise contains no escape sequences. Each event has a
string `type`; durations (`duration_ms`) are milliseconds and counts/tokens/
cost are raw JSON numbers, not human-formatted strings. Missing
`model`/`thinking`/`cost`/`error` values are `null`; multiline strings are
escaped inside JSON strings. No schema version field is emitted; field names
and types in the tables below are the stable public schema. Internal
implementation details (such as stdout capture files) are not part of the
contract.

Real-run events:

| `type` | Fields |
| --- | --- |
| `run_start` | `run_id`, `logs`, `artifacts`, `workspace` |
| `run_resume` | `run_id`, `logs`, `artifacts`, `workspace` |
| `step_start` | `run_id`, `step`, `agent`, `workspace`, `model`, `thinking` |
| `bash_start` | `run_id`, `step`, `name` (string or `null`), `command`, `workspace`, `timeout_secs` |
| `bash_end` | `run_id`, `step`, `name` (string or `null`), `ok`, `duration_ms`, `exit_code` (number or `null`), `error` (string or `null`) |
| `tool` | `run_id`, `step`, `agent`, `tool`, `ok`, `detail` (`null` when no detail) |
| `agent_final` | `run_id`, `step`, `agent`, `text` (only emitted when non-empty; raw last assistant text, never Markdown-rendered or control-sanitized) |
| `trace` | `run_id`, `step`, `agent`, `step_log` |
| `step_end` | `run_id`, `step`, `agent`, `ok`, `duration_ms`, `error` |
| `log` | `run_id`, `message` (raw message text, without a console marker prefix) |
| `until` | `run_id`, `iteration`, `max` |
| `run_file` | `run_id`, `name` (string or `null`), `target`, `depth` |
| `return` | `run_id`, `text` (full returned string, or `null` for no output) |
| `stats` | `run_id`, `tools`, `tool_errors`, `turns`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `total_tokens`, `cost` (number or `null`), `cost_reported` (bool) |
| `done` | `run_id`, `status` (`ok`/`failed`/`interrupted`), `steps`, `ok`, `failed`, `duration_ms`, `logs`, `artifacts`, `error` |

`run_start` is the first event of a fresh real run; on a resume the first
event is `run_resume` (with the same fields). `done` is the last event,
including on failure or interruption (`step_end.ok=false`,
`done.status="failed"`/`"interrupted"`, non-zero exit, and `error: ...` on
stderr). `steps`/`ok`/`failed` and `stats` on a resume count attempts in the
current invocation. `stats` is emitted before `done` in JSONL mode and
only if at least one pi step ran; in text mode the stats line follows `done`.
`agent_final.text` always carries the original last assistant text from pi;
the Markdown renderer, control-character neutralization, and TTY word-wrapping
apply only to the text block and never affect JSONL. `tools`, `tool_errors`,
`turns`, and token counts in `stats` are aggregated
from the pi JSONL stream; `cost` is `null` unless the provider reported a
cost, and `cost_reported` is true if any cost was reported. Errors before
`start_run()` (CLI/config/read/parse/validation/parameter errors) produce an
empty stdout, an `error: ...` line on stderr, and exit code `1`; there is no
`error` event. In `parallel`, events from different branches may interleave in
any order; correlate with `run_id`, `step`, and `agent`, and each line is
written atomically. `tool` events occur as pi reports
`tool_execution_end`; both `tool_execution_start`/`end` lines remain in the
step log.

Dry-run JSONL events: one `dry_run` event per agent invocation whose dry-run
preparation succeeds, one `dry_run_bash` event per bash statement, and `log`,
`until`, `run_file`, and `return` events when those execute; dry-run emits no
`run_start`, `bash_start`, `bash_end`, `step_start`, `step_end`, `stats`, or
`done`. Preparation failures (for example pi argv/provider checks) produce no
`dry_run` event and do not consume a dry-run step number. Agents and bash
share the dry-run `step` counter. End of stream is EOF and exit status is the
result. A `dry_run` event has fields:

`type`, `step`, `agent`, `workspace`, `argv` (`null` for an external command;
otherwise the adapter argv array *without* the positional prompt),
`reads`, `writes`, `system_prompt`, `instructions`, `model`, `thinking`,
`tools`, `exclude_tools`, `mcp`, `skills`, `pi_flags`, `codex_flags`, `prompt`.

A `dry_run_bash` event has fields: `type`, `step`, `name` (string or `null`),
`workspace`, `timeout_secs` (effective integer seconds), `env` (array of
`[name, value]` string pairs after template expansion), and `command`
(template-expanded command, with unavailable required outputs shown as
`<output:name>`).

For `dry_run`, `reads` and `writes` are arrays of the original declared path
strings (for example `"in.md"`, `"(artifact \"plan.md\")"`, or
`"(optional \"x\")"`), not resolved absolute paths. Optional lists use `null`
when the option was absent and `[]` when present but empty. The fields
`exclude_tools`, `pi_flags` and `codex_flags` are always arrays (empty if none).
For both adapters, non-empty `skills` arrays contain resolved absolute paths.
String fields are full values (not truncated to one line).

## Built-in `pi` adapter

The adapter launches the effective pi executable directly without a shell,
from the agent workspace, with stdin null and env as in Agent environment.
Stdout is written to `NNN-agent.jsonl` and parsed as a JSONL stream; stderr is
written to `NNN-agent.stderr.log`. The child runs in its own process group;
on SIGINT/SIGTERM DFL signals the group (TERM, then KILL after a two-second
grace period), reaps the process, and returns an interrupted step error while
keeping partial step logs. If the configured `:agent-timeout` expires first,
the same process-group termination runs and the step fails with a timeout
error while preserving partial logs. External `:agent-command` processes are
supervised the same way.

Pi argv is built in this order: global command tail (from configured pi
command plus config `:pi-flags`, validated by the allowlist), agent
`:pi-flags`, `--mode json`, `--no-session`, then `--system-prompt <value>` if
`:system-prompt` is set, `--append-system-prompt <instructions>` if
`:instructions` is set, tool/MCP flags (see below), skills flags if `:skills`
is set (`--no-skills` and repeated `--skill <absolute>`; paths and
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
in agent or command/config pi flags. `:pi-flags` and pi command flags are not
applied to an external `:agent-command`.

The prompt passed after `--` is:

```text
You are DFL agent '<name>'.
Input files:
<resolved read paths, one per line>        # only when non-empty
Output files (you must create them):
<resolved write paths, one per line>       # only when non-empty
Artifacts directory: <absolute artifacts_dir>
Scratch directory (intermediate files, not validated): <absolute tmp_dir>

<expanded agent prompt>
```

The adapter accepts a pi JSONL stream only under these rules:

- Each line must be valid UTF-8 and a valid JSON object with a string `type`.
  A trailing CR on a line is tolerated; empty stdout fails; the stream must
  end with LF.
- The first record's `type` must be `session`.
- There must be a terminal `agent_settled` record with boolean `"aborted":
  false`. `aborted: true` or a missing/non-boolean `aborted` is an error. No
  records may appear after `agent_settled`.
- Any invalid record, missing terminal record, or invalid stream is a runtime
  error. A non-zero exit status from pi is also a runtime error.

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
  `usage.cost.total` when present (marking `cost_reported`).
- `message_end` with `message.role == "assistant"`: the last text item in
  `message.content` becomes the final text; if non-empty it is emitted as
  `agent_final` after a valid stream finishes.
- When the stream is valid, `summary.finish()` is invoked before the process
exit status is checked, so `agent_final`, `trace`, and the stderr-tail echo
may be emitted even when pi exits with a non-zero status; the non-zero exit
then produces the step error. If the stream is invalid, these summaries are
not produced. The last five stderr lines are echoed to stderr (when stderr is
valid UTF-8); the full stream remains in the log files.

## Built-in `codex` adapter

Select Codex with `--adapter codex`, `DFL_ADAPTER=codex` or `(set :adapter "codex")`.
The command is a single executable name or path without whitespace or arguments.
DFL passes the prompt on stdin to
`codex exec --json --ephemeral --skip-git-repo-check --output-last-message <file> -`.
The final message file supplies the agent output, not the JSONL event stream.

### Codex flags

Set defaults in `init.dfl` with `(adapter codex :flags ("--strict-config"))`.
Use `:codex-flags ("--no-subagents")` on an agent, not in `set`. Both lists
accept `--subagents`, `--no-subagents` and `--strict-config`. DFL rejects duplicate
flags and opposing subagent switches within or across the lists. An agent
cannot override a switch from the config.

**Danger:** Only `(adapter codex :flags ...)` in the config accepts `--yolo`.
It bypasses approvals and sandboxing. DFL never adds it by default. Enable it
only with explicit consent in an independently isolated environment.

### Agent options by adapter

DFL checks the syntax of all options. Both adapters support `:mcp` and `:skills`.

| Agent option | Pi | Codex |
| --- | --- | --- |
| `:tools` | Allows only the listed tools. | Ignores the list. Even `:tools ()` leaves tools available. |
| `:exclude-tools` | Excludes the listed tools. | Does not exclude any tools. |
| `:pi-flags` | Passes validated flags to Pi. | Ignores them. |
| `:codex-flags` | Ignores them. | Passes validated flags to Codex. |
| `:skills` omitted | Uses default discovery. | Uses default discovery. |
| `:skills ()` | Passes `--no-skills`. | Suppresses the automatic skill catalog. |
| Non-empty `:skills` | Passes `--no-skills` and one `--skill` per entry. | Suppresses the catalog and lists selected skills in the prompt. |

For either adapter, DFL resolves paths and `skill:<name>` references before
launch. Dry-run output and `step_start` logs show resolved absolute paths.
For any explicit list, DFL passes `-c skills.include_instructions=false` and
`-c skills.bundled.enabled=false` to Codex. For a non-empty list, the prompt
asks Codex to read the selected skills at their absolute `SKILL.md` paths when
relevant. This does not isolate files or restrict tools.

### Temporary Codex configuration

DFL uses the same temporary configuration for `mcp list --json` and `exec`
within each agent invocation. It never copies authentication files.

- For ordinary file-based authentication with `auth.json` present, DFL keeps
  the original `CODEX_HOME`. It copies `config.toml` to a unique temporary
  profile there (mode `0600`) and selects it with `--profile` for both commands.
  The base and project configuration layers still apply.
- Otherwise, DFL creates a private `CODEX_HOME` (mode `0700`) in the system
  temporary directory. It copies `config.toml` or creates an empty one if
  absent. For default discovery on Unix, DFL links individual user skills into
  the temporary home. It skips broken links and the managed `.system` directory.

DFL removes the temporary profile or home on normal exit, errors and handled
interrupts. `SIGKILL` prevents cleanup.

### Codex settings

DFL passes the resolved model with `--model` and uses Codex `-c` overrides:

- `:instructions` sets `developer_instructions`.
- `:system-prompt` supplies a file via `model_instructions_file`.
- Thinking sets `model_reasoning_effort`, with `off` mapped to `none`.
- Before each real invocation, DFL runs the selected executable with
  `mcp list --json` in the agent workspace. It disables each enabled server
  outside `:mcp` by name. Omitted or empty lists disable all listed servers.
  Unknown or disabled requested servers, invalid inventory and discovery failures
  stop the step. Dry-run does not run discovery or show dynamic overrides.
  This filters configured servers; it is not a sandbox.

## External command adapter (`:agent-command`)

When no adapter is explicitly selected and an external command is configured,
DFL runs the command string with `sh -c <command>` in the agent workspace.
The command inherits stdin and receives the Agent environment variables above
including `DFL_AGENT_*` and log paths. DFL does not parse the shell command
and does not apply pi `:pi-flags`, `:pi-command`, `PI_BIN`, or pi context
flags to it. A non-zero exit status or failure to start is a runtime error,
and the configured `:agent-timeout` stops the external command's process group
the same way as the pi adapter. Empty `NNN-agent.jsonl` and
`NNN-agent.stderr.log` files are still created for the step; external command
stdout is not written to the step log.

In text mode the external command's stdout and stderr are inherited (DFL adds
only its step start/end lines). In `jsonl` mode the command's stdout is
redirected to stderr so stdout remains a clean NDJSON event stream; its stderr
also goes to stderr. In dry-run no external command is executed and the JSONL
`dry_run.argv` is `null`.

## Interactive workflow picker

`dfl run` without a file argument uses the picker. It requires stdin and
stderr to be terminals; if either is not a TTY it fails immediately with a
message asking for an explicit file and does not read stdin. The entire dialog
(list, warnings, prompts, invalid input, cancellation) is written to stderr,
leaving stdout clean for normal or `--output jsonl` run output.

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
are skipped with a `warning: ...` line on stderr; valid files are listed with
display name `:name` (falling back to the file stem without `.dfl`, or
`workflow` if empty) and description `:description` (or `(no description)`).
Metadata/escaping matches `dfl info` (single-line). The dialog uses the
standard terminal palette on an interactive stderr unless `NO_COLOR` is set or
`TERM=dumb`; prompt text is plain ASCII. The numbered list is printed in this
form, with one blank line between entries:

```text
Available workflows (2):

   1  <name>  <description>
      <full path>

   2  <name>  <description>
      <full path>
```

The selection prompt is `? Select workflow number [1-<N>] (empty line or q to
cancel): ` (for one candidate, `[1]`). The `?` marker, numbers, names,
descriptions, paths, and prompts are styled with standard colors when
available; descriptions and paths are dim, names/indexes are emphasized.

Selection reads lines from stdin (trailing LF and optional preceding CR are
removed before processing):

- Empty line, `q`, `quit` (case-insensitive after trimming), or EOF cancels.
- The trimmed input must be a number from 1 to the candidate count; invalid
  input prints `Invalid selection '<escaped text>'.` and repeats the prompt.
- Cancellation returns to main, prints `Cancelled.` to stderr, and exits `0`
  without starting the interpreter or creating run directories/logs. `Ctrl-C`
  is left as normal SIGINT.

After selecting a workflow, missing declared `:params` are asked in
declaration order. Already supplied `--param`/`--prompt` values are skipped.
Each parameter block is preceded by a blank line and starts with
`Parameter <i>/<n>: <name> (required)` or
`Parameter <i>/<n>: <name> (optional, default: "...")`; an optional
description follows indented two spaces on its own line. The value prompt says
`Value (q to cancel):` or `Value (empty line uses default "...", q to cancel):`.
Input handling:

- EOF, exact `q`/`quit` (case-insensitive), or cancellation at any parameter
  prompt cancels the entire selection with the same `Cancelled.` behavior.
- An empty line uses `:default` if present; otherwise it prints
  `Parameter '<name>' is required.` and repeats that parameter.
- Any other value is stored with all characters preserved except the trailing
  line ending (`\n` or `\r\n`); spaces are not trimmed.
- Workflows without `:params` ask no questions.

If no candidate workflows exist, `dfl run` exits `1` and prints the checked
directories plus a hint to add `.dfl` files or pass a file explicitly. After
selection, execution proceeds exactly as `dfl run <selected-file>` with the
same base workspace (`cwd`/`--workspace`) and flags.
