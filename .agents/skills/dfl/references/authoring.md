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
- Prefer existing constructs (`run`, `run-file`, `log`, `seq`, `parallel`,
  `if`, `until`) and minimal changes.
- There is no runtime meta-agent or `generate` form; authoring is done by the
  external agent with this skill and the `dfl` CLI.
- Duplicate agent options and duplicate `until` options currently parse with
  the last value winning; do not rely on this. Header keys, parameters, and
  `:on-fail` reject duplicates.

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
  `(run writer)`, `{{output:writer}}` expands in later prompts or `run-file`
  parameter values, `{{output?:writer}}` is the optional empty-if-missing
  form, and `(output "writer")` works in expressions/conditions. Outputs are
  keyed by agent name, scoped per file, last successful run wins, and empty
  output errors only when referenced. Use `:tools ()` or a read-only
  tool list plus no `:writes` for pure text agents. External `:agent-command`
  does not capture output; use the built-in `pi` adapter for output handoff.
- Non-optional declared `:reads` inputs must exist before running; a read path
  marked `(optional ...)` may be absent and is then omitted from the agent's
  inputs. Declared `:writes` are verified after the agent finishes.

## Parameters and models

- If the workflow uses any valid `{{name}}` placeholder in an agent `:prompt`
  or `run-file` parameter value, declare every such name in
  `(dfl 1 :params (...))`; a parameter without `:default` is required.
  `--prompt` fills the special `prompt` parameter. `:params ()` rejects every
  passed parameter, including `prompt`.
- Placeholder names use `[A-Za-z_][A-Za-z0-9_-]*`; `on-fail` is reserved.
  Invalid names and unmatched delimiters remain literal text. Defaults and
  metadata are not template-expanded.
- Prefer omitting `:model` so config `:agent-vars` defaults apply. Include
  `:model` only when the user explicitly names a profile configured in
  `init.dfl`; never invent profile names or concrete model ids. Portable
  workflows should use the required `fast`, `default`, or `smart` profiles;
  custom profiles are allowed when the target `init.dfl` defines them. If no
  `:models` are configured, `:model` and `:agent-vars model` references emit a
  warning and fall back to pi's default model (explicit thinking still
  applies), so such workflows still run; when `:models` is configured, an
  unknown profile is an error.
- Include `:name` and `:description` in the header when they help identify the
  workflow; `dfl info` prints them with declared parameters, and `dfl run`
  without a file shows them in the interactive picker, so give every declared
  parameter a `:description` and a sensible `:default` where possible.

## Context controls

- `:tools ()` means no tools; omit `:tools` for pi defaults. Tool entries must
  not use pi `+`/`-` modifiers.
- `:mcp` names allow `[A-Za-z0-9_-]` and must be unique after normalizing
  `-` to `_`. Do not combine MCP (`:mcp` or `mcp__...` tool patterns) with
  `--no-extensions`/`-ne`. Non-empty `:mcp` conflicts with `:tools ()`, and
  `:mcp ()` conflicts with `mcp__` patterns in `:tools`.
- `:skills` paths are relative to the agent workspace and must exist; an empty
  list disables skill discovery.
- `:pi-flags` accepts only the narrow allowlist in `language.md`; `--provider`
  requires an effective model. For an external `:agent-command`, pi flags and
  pi context controls are not applied.
- `init.dfl` may set `:agent-timeout` as a positive integer duration with a
  lowercase `s`, `m`, or `h` suffix (for example `"30m"`); default is 30
  minutes and there is no per-agent or CLI override. A timed-out agent step
  fails the run (`failed`, exit 1) but remains resumable; cancellation remains
  `interrupted` (exit 130).

## Validation loop

- Validate with `dfl check path/to/file.dfl` (or `cargo run -- check ...` from
  the DFL repository root). `dfl check` loads the ambient startup config and
  also recognizes `init.dfl` configs by their `set` forms; use an explicit
  `--config <path>` when validation must be reproducible.
- Fix every reported static error and rerun until `dfl check` reports success
  (an `ok`/`✓` line).
- Use `dfl info path/to/file.dfl` to inspect metadata and parameters.
- `dfl check` resolves workflow `:model` profiles against the startup config:
  without `:models`, missing profiles print warnings and still succeed; with
  `:models`, an unknown profile is an error. Static check limits: it does not
  check `:skills` existence or `run-file` children, and for a target config
  does not validate the supported `:adapter` value or parse/check
  `:pi-command`/tail flags or the `--provider` model rule. A file containing
  only `(dfl 1)` is accepted as a startup config but `dfl check` treats it as a
  workflow and fails; include at least one `set` when checking a config file.
- `dfl resume <run_id>` resumes an interrupted/failed real run from
  `.dfl/runs/<run_id>/journal.jsonl` without taking workflow or parameter
  flags; completed statements (including branches, loop iterations, and
  `run-file` steps) are skipped and the interrupted step runs again. Steps
  should tolerate being re-run because workspace/artifacts files are not
  rolled back. Dry-runs are not resumable. Full CLI/journal details are in
  `../../../docs/runtime.md`.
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
