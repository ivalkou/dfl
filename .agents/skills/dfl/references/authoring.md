# DFL authoring checklist

Read this checklist and `language.md` in this directory before writing or
changing a workflow. In the DFL repository, the language specification is
also `../../../docs/language.md`, runtime/config/CLI contracts are
`../../../docs/runtime.md`, and examples are in `../../../examples/`; those
repository-relative paths may not exist if the skill is copied elsewhere.

## Language and file structure

- One `.dfl` file is one workflow; there is no `(process ...)` wrapper.
- Start with `(dfl 1)`; declare agents and statements at the top level.
- The language is closed: use only forms, options, and expressions from the
  specification. Never invent keys, variables, functions, macros, or
  `ask-human`.
- Prefer existing constructs (`run`, `run-file`, `log`, `fail`, `bash`,
  `return`, `seq`, `parallel`, `if`, `until`) and minimal changes. Use inline `(bash ...)`
  statements only for deterministic shell steps; they run arbitrary host
  commands (not sandboxed) in the program workspace.
- There is no runtime meta-agent or `generate` form; authoring is done by the
  external agent with this skill and the `dfl` CLI.
- Duplicate agent options and duplicate `until` options currently parse with
  the last value winning; do not rely on this. Header keys, parameters,
  `:on-fail`, and `bash` options (`:timeout`, `:env`, `:on-fail`) reject
  duplicates.

## Paths and files

- Paths inside `.dfl` files (`:workspace`, `:log-dir`, `:reads`, `:writes`,
  `:skills`, `run-file` targets, artifacts, `exists?`/`read-file` paths) are
  relative, without `..` or `~`; header and agent workspaces are confined to
  their parent base.
- Keep the bases straight: `:reads`/`:writes` strings and `:skills` resolve
  from the agent workspace; `exists?` and `read-file` paths resolve from the
  program workspace; `(artifact "name")` resolves inside the current run's
  artifacts directory. String predicates (`equal?`, `starts-with?`, `contains?`,
  `concat`) operate on values, including `(read-file ...)` and `(output ...)`.
- Absolute paths and `~` are allowed only in `init.dfl`, CLI flags, and
  environment variables. Explicit CLI/env/config log roots are not confined;
  a workflow-header `:log-dir` is relative to the base workspace and confined.
- Use `(artifact "name")` for run-scoped handoff files; write final results
  needed after the run to ordinary workspace paths.
- Agents can also pass their final answer without files: after a successful
  `(run writer)`, `{{output:writer}}` expands in later prompts, `bash`
  commands, `:env` values, or `run-file` parameter values,
  `{{output?:writer}}` is the optional empty-if-missing form, and
  `(output "writer")` works in expressions/conditions. Outputs are keyed by
  agent name, scoped per file, last successful run wins, and empty output
  errors only when referenced. Use `:tools ()` or a read-only tool list plus
  no `:writes` for pure text agents. External `:agent-command` does not
  capture output; use `pi` or `codex` for output handoff.
- A bash step is written inline where a statement is allowed:
  `(bash [name] "command" [:timeout "5m"] [:env (("NAME" "value") ...)]
  [:on-fail <stmt>])`. The optional name captures stdout as an output;
  names share the agent output namespace, use `[A-Za-z_][A-Za-z0-9_-]*`
  (`on-fail` reserved), and must be unique in the file. Stdout must be UTF-8;
  trailing `\r`/`\n` is removed and empty/whitespace-only stdout means no
  output. Non-zero exit or timeout is a step error; `:on-fail` catches it and
  the failed step does not update its output. Command and `:env` values are
  template-expanded. Prefer `:env` for parameters/model outputs that may
  contain shell metacharacters, and quote shell variables (`"$NAME"`);
  `:env` names must match `[A-Za-z_][A-Za-z0-9_]*`, be unique, and not start
  with `DFL_`. Bash steps run with stdin `/dev/null` in the program workspace;
  stdout/stderr go to `NNN-bash.stdout.log`/`NNN-bash.stderr.log`, and the
  named output is saved in the journal for resume.
- A child workflow returns a value to its parent with `return`:
  `(return)` exits successfully without output, and `(return <string-expr>)`
  stops the current program and returns the evaluated expression (for example
  `(return (output "review"))`, `(return (concat ...))`, or a literal).
  Templates (`{{...}}`) are not expanded in `return`; use expressions such as
  `(output "name")`. The parent captures the value by naming the step:
  `(run-file result "child.dfl" ...)`; the name shares the output namespace
  with agents and named `bash` steps and is used as `{{output:result}}` /
  `(output "result")`. A child without an executed `return`, or with an
  empty/whitespace value, succeeds with no output (required references fail
  at runtime, optional ones expand empty). `return` is not allowed inside
  `parallel`; it is valid in `if`, `seq`, `until`, and `:on-fail` fallbacks.
- Non-optional declared `:reads` inputs must exist before running; a read path
  marked `(optional ...)` may be absent and is then omitted from the agent's
  inputs. Declared `:writes` are verified after the agent finishes.

## Parameters and models

- If the workflow uses any valid `{{name}}` placeholder in an agent `:prompt`,
  a `bash` `command` or `:env` value, or a `run-file` parameter value, declare
  every such name in `(dfl 1 :params (...))`; a parameter without `:default`
  is required.
  `--prompt` fills the special `prompt` parameter. `:params ()` rejects every
  passed parameter, including `prompt`.
- Placeholder names use `[A-Za-z_][A-Za-z0-9_-]*`; `on-fail` is reserved.
  Invalid names and unmatched delimiters remain literal text. Defaults and
  metadata are not template-expanded.
- Expressions can read effective parameter values with `(param "name")`
  (string, defaults applied). With `:params`, the name must be declared by
  `:params` (validation error otherwise); without `:params`, a missing value
  fails at runtime. `(fail "message")` aborts the current program with an
  explicit error; the message is non-empty literal text, not template-expanded.
  A parent `run-file :on-fail` can catch a child's `fail`; `fail` is allowed in
  `parallel` and fails that branch.
- Prefer omitting `:model` so config `:agent-vars` defaults apply. Include
  `:model` only when the user explicitly names a profile configured in
  `init.dfl`; never invent profile names or concrete model ids. Portable
  workflows should use the required `fast`, `default`, or `smart` profiles;
  custom profiles are allowed when the target `init.dfl` defines them. If no
  `:models` are configured, `:model` and `:agent-vars model` references emit a
  warning and fall back to the selected adapter's default model (explicit thinking still
  applies), so such workflows still run; when `:models` is configured, an
  unknown profile is an error.
- Include `:name` and `:description` in the header when they help identify the
  workflow; `dfl info` prints them with declared parameters, and `dfl run`
  without a file shows them in the interactive picker, so give every declared
  parameter a `:description` and a sensible `:default` where possible.

## Context controls

- In `init.dfl` only, define `(adapter pi :command "subpi" :flags ("--offline"))`
  or `(adapter codex :command "subcodex")`. Each field is optional. Add `:models`
  per adapter; keep `:agent-vars` global. Do not duplicate Pi fields with flat
  `:pi-command`, `:pi-flags` or `:models`. Select with `--adapter pi` or `--adapter codex`.
  Codex takes one executable without whitespace. Only Codex config `:flags`
  accepts `--yolo`. It bypasses approvals and sandboxing; require explicit consent.
- Use `:codex-flags ("--no-subagents" "--strict-config")` on an agent only.
  These flags and `--subagents` also work in Codex config `:flags`. Never repeat
  a flag or combine opposing switches, even across the two lists.
- Pi ignores `:codex-flags`. Codex ignores `:tools`, `:exclude-tools` and
  `:pi-flags`. Even `:tools ()` leaves Codex tools available. Both adapters
  support `:mcp` and `:skills`.
- For Pi, `:tools ()` means no tools; omit `:tools` for pi defaults. Tool entries must
  not use pi `+`/`-` modifiers.
- `:mcp` names allow `[A-Za-z0-9_-]` and must be unique after normalizing
  `-` to `_`. For Pi, do not combine MCP (`:mcp` or `mcp__...` tool patterns) with
  `--no-extensions`/`-ne`. Non-empty `:mcp` conflicts with `:tools ()`, and
  `:mcp ()` conflicts with `mcp__` patterns in `:tools`.
- `:skills` accepts paths relative to the agent workspace (must exist and be
  confined) or `"skill:<name>"` references. Names use Agent Skills syntax
  (lowercase letters, digits, hyphens, up to 64 chars); DFL resolves them from
  `<agent_workspace>/.agents/skills/**/SKILL.md` first, then
  `~/.agents/skills/**/SKILL.md`, and errors if missing or duplicated in one
  root. Write `./skill:...` for a literal path starting with `skill:`.
  Omit `:skills` for default discovery. Use `:skills ()` to suppress the
  automatic catalog or `:skills ("skill:dfl")` to select a skill instead.
  Pi loads only selected skills. Codex gets absolute `SKILL.md` paths in the
  prompt to read when relevant. This does not restrict file or tool access.
  Verify resolved paths in dry-run output or `step_start` logs.
- `:pi-flags` accepts only the narrow allowlist in `language.md`; `--provider`
  requires an effective model. For an external `:agent-command`, pi flags and
  pi context controls are not applied.
- `init.dfl` may set `:agent-timeout` and `:bash-timeout` as positive integer
  durations with a lowercase `s`, `m`, or `h` suffix (for example `"30m"`);
  defaults are 30 minutes for agents and 5 minutes for bash, with no CLI/env
  override. A `bash` statement may override the global bash timeout with
  `:timeout "<duration>"` (same syntax; `:timeout` is validated by `dfl
  check`). Timed-out agent or bash steps fail the run (`failed`, exit 1) but
  remain resumable; cancellation remains `interrupted` (exit 130).

## Validation loop

- Validate with `dfl check path/to/file.dfl` (or `cargo run -- check ...` from
  the DFL repository root). `dfl check` loads the ambient startup config and
  also recognizes `init.dfl` configs by their `set` or `adapter` forms; use an explicit
  `--config <path>` when validation must be reproducible.
- Fix every reported static error and rerun until `dfl check` reports success
  (an `ok`/`✓` line).
- Use `dfl info path/to/file.dfl` to inspect metadata and parameters.
- `dfl check` validates `bash` command presence, `:timeout` syntax, `:env`
  names/duplicates, template placeholders, output-name uniqueness, `fail`
  message presence, and `(param ...)` names/declarations; it cannot execute
  the shell command.
- `dfl check` resolves workflow `:model` profiles against the startup config:
  without `:models`, missing profiles print warnings and still succeed; with
  `:models`, an unknown profile is an error. Static check limits: it does not
  check `:skills` existence or `run-file` children, and for a target config
  does not validate the supported `:adapter` value or parse/check
  `:pi-command`/tail flags or the `--provider` model rule. A file containing
  only `(dfl 1)` is accepted as a startup config but `dfl check` treats it as a
  workflow and fails; include at least one `set` or `adapter` when checking a config file.
- `dfl resume <run_id>` resumes an interrupted/failed real run from
  `.dfl/runs/<run_id>/journal.jsonl` without taking workflow or parameter
  flags; completed statements (including branches, loop iterations, and
  `run-file` steps) are skipped and the interrupted step runs again. Steps
  should tolerate being re-run because workspace/artifacts files are not
  rolled back. Dry-runs are not resumable. Full CLI/journal details are in
  `../../../docs/runtime.md`.
- `dfl exec <file.dfl> [launch flags]` runs a workflow as a script: stdout
  contains only the root `return` value (or nothing when no value is
  returned), ordinary console output is suppressed, logs and artifacts are
  still written, and no resumable journal is created. `--output`,
  `--verbose`, and `--dry-run` are rejected; external `:agent-command` stdout
  is routed to stderr.
- For runtime readiness (configured model profiles, skills, `run-file`
  children), use an isolated workspace and:
  `dfl run path/to/file.dfl --dry-run --workspace DIR [--prompt TEXT] [--param name=value]...`
  Dry run skips `:writes` checks, still checks non-optional `:reads`, requires
  required parameters, creates `.dfl/runs/<run_id>/{artifacts,tmp}`, and for
  the pi adapter validates the effective pi command/argv. A producer/consumer
  chain can therefore fail in dry run when the producer has not created a
  handoff input yet; that is a dry-run limitation, not necessarily a workflow
  error.
- For create/edit work, report which files changed and confirm `dfl check`
  passed; never report success without a clean validation.
- For review-only work, do not modify files; run `dfl check` and report its
  actual outcome (including errors) and any authoring issues without
  attempting fixes unless the user requested them.
