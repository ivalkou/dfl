---
name: dfl
description: "Write, edit, validate, and review DFL (Dark Factory Language) workflow files and init.dfl configs using the dfl CLI. Use when creating, changing, debugging, or reviewing .dfl files or turning a plain-language process description into a DFL workflow."
compatibility: "Requires the dfl CLI (an installed dfl binary or `cargo run --` in the DFL repository) for validation."
metadata:
  version: "0.1.0"
---

# DFL

Author, edit, and validate DFL workflow files (`.dfl`) and configuration files
(`init.dfl`). Workflow authoring is done by the external agent; DFL itself
has no runtime meta-agent or `generate` form.

## When to use

- The user asks to create, modify, review, or debug a `.dfl` workflow or
  `init.dfl` config.
- The user describes a multi-agent process and wants it expressed as a DFL
  workflow.
- You need to validate or inspect an existing `.dfl` file or its parameters.

## Instructions

1. Read `references/authoring.md` for the authoring checklist and
   `references/language.md` for the complete language specification. In the
   DFL repository, `../../../examples/` contains patterns and
   `../../../docs/runtime.md` documents configuration, CLI, logging, JSONL,
   and adapter contracts. Those repository-relative paths are a convenience
   and may not exist if this skill is copied elsewhere; `references/` remains
   self-contained for language and authoring guidance.
2. For review-only requests, do not modify files. Validate the existing
   file(s) with `dfl check <file.dfl>` (or `cargo run -- check <file.dfl>`
   from the DFL repository root), report the actual validation outcome and
   any authoring issues, and stop here unless the user also asked for edits.
3. For create or edit requests, write the requested `.dfl` file directly with
   file tools, then validate it and fix every static error until `dfl check`
   reports success (`ok <file>  agents <A>  statements <S>` in plain output,
   or a `✓` success line on a terminal).
4. When relevant, inspect metadata and parameters with `dfl info <file.dfl>`
   and check runtime readiness with `dfl run <file.dfl> --dry-run` in an
   isolated workspace; read `references/authoring.md` for dry-run caveats.
   The file argument can be omitted only for an interactive `dfl run`: it
   lists `.dfl` files from `<cwd>/.dfl/workflows` and `~/.dfl/workflows` on
   stderr,
   prompts for a number and missing `:params`, and requires TTY stdin/stderr
   (`q`/EOF cancels; see `../../../docs/runtime.md` when available). For
   scripts or pipelines, `dfl run <file.dfl> --output jsonl` emits one JSON
   event per stdout line; the schema is in `../../../docs/runtime.md`.
   To run a workflow as a script and capture only its root `return` value,
   use `dfl exec <file.dfl> [launch flags]`: ordinary console output is
   suppressed, stdout contains only the returned text (nothing when no value
   is returned), logs and artifacts are still written, and no journal is
   created; `--output`, `--verbose`, and `--dry-run` are rejected.
   Agents with `:tools ()` and no `:writes` can still hand off their final
   text via `{{output:<agent>}}` and `(output "<agent>")` in later steps.
   Inline `(bash [name] "command" [:timeout "..."] [:env (...)] [:on-fail ...])`
   statements run shell steps in the program workspace; a named step captures
   its stdout into the same output mechanism (`{{output:name}}`,
   `(output "name")`), and `:env` is the safe place to pass parameter/output
   values into the shell. Bash steps are not declared and are not run with
   `run`; they are workflow statements and are dry-run rendered without
   execution. Bash timeout defaults to 5 minutes via
   `(set :bash-timeout "5m")`, overridable per step with `:timeout`.
   In configs only, use `(adapter pi ...)` and `(adapter codex ...)` for per-adapter
   commands, flags and profiles. Select with `(set :adapter "codex")` or `--adapter codex`.
   Codex ignores `:tools`, `:exclude-tools` and `:pi-flags`. Pi ignores agent
   `:codex-flags` (`--subagents`, `--no-subagents`, `--strict-config`). Avoid
   duplicates and opposing switches within or across agent flags and Codex
   config `:flags`. Only the latter accepts `--yolo`; never put it in a workflow.
   Both adapters resolve `:skills` paths relative to the agent workspace and
   `"skill:<name>"` from workspace `.agents/skills` before `~/.agents/skills`.
   Omit the option for default discovery. An explicit list suppresses the
   automatic catalog. Codex receives selected `SKILL.md` paths in the prompt;
   this does not restrict filesystem or tool access.
   Child workflows can return a value with `(return <string-expr>)` or
   `(return)`; the parent captures it by naming the step:
   `(run-file result "child.dfl" ...)`, then uses `{{output:result}}` or
   `(output "result")`. A child that does not execute `return` succeeds with
   no output; `return` inside `parallel` is rejected by validation.
   `(param "name")` reads an effective workflow parameter in expressions
   (declared by `:params` when present), and `(fail "message")` aborts the
   current program with an explicit error (a parent `run-file :on-fail` can
   catch a child's `fail`).
   Runs that are interrupted or fail (including agent timeout, 30 minutes per
   invocation by default and configurable via `(set :agent-timeout "30m")` in
   `init.dfl`) can be resumed with `dfl resume <run_id>`; the journal under
   `.dfl/runs/<run_id>/journal.jsonl` restores launch settings including the
   effective timeout and skips completed steps, so workflow steps should be
   safe to re-run from the interrupted step. See
   `../../../docs/runtime.md` for the journal and resume contract.
5. Report which files changed and confirm that `dfl check` passed. Static
   check success is not proof of runtime readiness for skills or `run-file`
   children; `dfl check` resolves workflow `:model` references against the
   startup config (warnings with adapter-default fallback when no `:models` are
   configured, errors for unknown profiles when `:models` is present) but does
   not perform every run-time config check (`:pi-command` parsing/tail flags,
   supported `:adapter` value in a checked target config, or `--provider`
   requiring a model).
