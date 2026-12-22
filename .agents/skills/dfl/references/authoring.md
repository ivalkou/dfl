# DFL authoring checklist

Read this checklist and `references/language.md` before writing or changing
a workflow. Outside the skill directory the same specification is available
at `../../../docs/language.md` from the skill root.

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

## Paths and files

- Paths inside `.dfl` files (`:workspace`, `:log-dir`, `:reads`, `:writes`,
  `:skills`, `run-file` targets, artifacts, predicates) are relative, without
  `..` or `~`.
- Absolute paths and `~` are allowed only in `init.dfl`, CLI flags, and
  environment variables.
- Use `(artifact "name")` for run-scoped handoff files; write final results
  needed after the run to ordinary workspace paths.
- Non-optional declared `:reads` inputs must exist before running; a read path
  marked `(optional ...)` may be absent and is then omitted from the agent's
  inputs. Declared `:writes` are verified after the agent finishes.

## Parameters and models

- If the workflow uses any `{{name}}` placeholders, declare every one in
  `(dfl 1 :params (...))`; a parameter without `:default` is required.
  `--prompt` fills the special `prompt` parameter.
- Prefer omitting `:model` so config `:agent-vars` defaults apply. Include
  `:model` only when the user explicitly names a profile configured in
  `init.dfl`; never invent profile names or concrete model ids. Portable
  workflows should use the required `fast`, `default`, or `smart` profiles;
  custom profiles are allowed when the target `init.dfl` defines them.
- Include `:name` and `:description` in the header when they help identify the
  workflow; `dfl info` prints them with declared parameters, and `dfl run`
  without a file shows them in the interactive picker, so give every declared
  parameter a `:description` and a sensible `:default` where possible.

## Validation loop

- Validate with `dfl check path/to/file.dfl` (or `cargo run -- check ...` from
  the DFL repository root). `dfl check` also recognizes `init.dfl` configs by
  their `set` forms and loads the ambient startup config; use an explicit
  `--config <path>` when validation must be reproducible.
- Fix every reported static error and rerun until `OK`.
- Use `dfl info path/to/file.dfl` to inspect metadata and parameters.
- For runtime readiness (configured model profiles, skills, `run-file`
  children), use an isolated workspace and:
  `dfl run path/to/file.dfl --dry-run --workspace DIR [--prompt TEXT] [--param name=value]...`
  Dry run skips `:writes` checks, still checks non-optional `:reads`, requires
  required parameters, and creates `.dfl/runs/<run_id>/{artifacts,tmp}`. A
  producer/consumer chain can therefore fail in dry run when the producer has
  not created a handoff input yet; that is a dry-run limitation, not
  necessarily a workflow error.
- For create/edit work, report which files changed and confirm `dfl check`
  passed; never report success without a clean validation.
- For review-only work, do not modify files; run `dfl check` and report its
  actual outcome (including errors) and any authoring issues without
  attempting fixes unless the user requested them.
