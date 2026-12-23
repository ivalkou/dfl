# DFL — Dark Factory Language

DFL is a small, closed S-expression DSL for describing workflows made of AI
agents. One `.dfl` file is one workflow (one program); files can be parsed,
validated, and executed by a Rust runtime and CLI with no external
dependencies. The language deliberately omits user-defined variables,
functions, macros, `eval`, and `ask-human`.

## Status

Early bootstrap (`0.1.0`): S-expression parser, typed AST, static validator,
interpreter with pluggable agent adapters and inline `(bash ...)` steps, CLI,
built-in `pi` and `codex` adapters, resumable runs with an append-only journal, and
configuration written in DFL itself. Workflow authoring is done by an external
agent using the repository skill at `.agents/skills/dfl/SKILL.md`; there is no
built-in meta-agent or `generate` form.

## Installation

Requires only `rustc` and `cargo`. From the repository root:

```sh
cargo install --path . --root "$HOME/.local" --force
```

The binary is installed at `~/.local/bin/dfl`; make sure `~/.local/bin` is on
your `PATH`, then verify:

```sh
dfl --help
dfl check examples/hello.dfl
```

To have an AI agent install DFL and create or configure `init.dfl`, point it at
[AI_INSTALL.md](AI_INSTALL.md).

### Editor support

Repository copies of editor integrations live under `editors/`:

- **VS Code**: run `make install-vscode` to symlink `editors/vscode` into
  `~/.vscode/extensions/dfl.dfl-0.1.0` (or `~/.vscode-oss/extensions/...` when
  `~/.vscode-oss` exists, e.g. Code - OSS/VSCodium; override
  `VSCODE_EXTENSIONS` for custom paths), then reload VS Code. See
  [editors/vscode/README.md](editors/vscode/README.md) for manual install and
  uninstall commands.
- **Neovim**: copy the contents of `editors/nvim/` (or symlink its
  directories) into `~/.config/nvim`; highlighting requires the `scheme`
  Tree-sitter parser.
- **Emacs**: add `editors/emacs/dfl-mode.el` to `load-path` and `(require
  'dfl-mode)` (Emacs 28+ for `lisp-data-mode`).

## Quick start

From the repository root:

```sh
cargo test
cargo run -- check examples/hello.dfl --config examples/init.dfl
cargo run -- info examples/params.dfl
mkdir -p /tmp/dfl-hello
cargo run -- run examples/hello.dfl --config examples/init.dfl \
  --workspace /tmp/dfl-hello --dry-run
```

`--dry-run` validates parameters, workspaces, models, skills, inputs, and pi
argv without running agents or writing logs. A minimal workflow looks like:

```scheme
(dfl 1)

(agent writer
  :prompt "Create hello.txt with the text: Hello from DFL!"
  :writes ("hello.txt"))

(run writer)
```

Runs are resumable: an interrupted or failed run (including `Ctrl-C`/SIGTERM)
can be continued with `dfl resume <run_id>`. The command restores the stored
workflow, parameters, workspaces, log directory, models, and adapter settings
from `<run_dir>/journal.jsonl`, skips completed steps, and re-runs only the
interrupted or failed step. It accepts only `--workspace` (to locate the run),
`--verbose`, and `--output`; configuration and parameters are not re-read from
the environment or CLI. Text-mode console output uses terminal colors, Unicode
markers, and a spinner with a live status footer (shortened workspace and Git
branch, total workflow time, cumulative pi token/cost usage) when stdout is a
TTY; `NO_COLOR` disables colors, `TERM=dumb` disables decorations, and piped
output stays plain ASCII.
During real text-mode runs on an interactive terminal, DFL temporarily sets
the terminal title to `dfl run <run_id>` (or `dfl resume <run_id>`, with the
active step or parallel count) and clears it on exit; piped output,
`--output jsonl`, and `TERM=dumb` leave the title untouched.
Tool events are printed as one line per tool: marker, bold tool name, a dim
one-line argument summary, and a short stat (`✓` green for completed tools,
`✗` red for failures with the full error text on the following indented
line(s); on an interactive text terminal the `▸` active line is printed to
stdout as soon as the tool starts and is replaced by `✓`/`✗` when it
finishes). Inputs, result bodies, and diffs are not printed. On a TTY, long tool lines wrap onto continuation lines with
their indentation preserved instead of being cut with an ellipsis. Piped text
output and JSONL emit the tool once at completion. `--verbose` switches to the
expanded view (full results and inputs), echoes all pi stderr, expands dry-run
prompt fields, and disables terminal-width truncation/wrapping. On a decorated TTY terminal, the final agent response is shown as a prominent Markdown-rendered block with a `◆ final  step <n>  <agent>` header (structure and markers remain under `NO_COLOR`, without ANSI); plain/non-TTY, `TERM=dumb`, and JSONL output keep the raw response and existing contracts. Agent final responses and the `resume` command hint are never width-truncated. On a TTY without `--verbose`, long lines of the final response body are word-wrapped to the terminal width with their indentation preserved (long words split by characters), while the response header lines, piped/non-TTY output, `--verbose`, and JSONL keep the original unwrapped lines (see [docs/runtime.md](docs/runtime.md)). Failed or interrupted
runs print a copy-paste `dfl resume` hint at the bottom when a journal exists.
The interactive `dfl run` picker lists workflows compactly on stderr with the
same standard colors and clear prompts for selection and declared parameters.
Recovery is at-least-once at statement granularity: workspace files are not
rolled back, so re-run steps should be idempotent.

`dfl exec <file.dfl> [launch flags]` runs a workflow for scripts: ordinary
console output is suppressed and stdout contains only the root `return` value
(or nothing when no value is returned). Logs and `artifacts/` are still
written, but no resumable journal is created; `--output`, `--verbose`, and
`--dry-run` are rejected. External `:agent-command` stdout is routed to
stderr.

Pi is the default. Use `--adapter pi` or `--adapter codex` for one launch, or
set `(set :adapter "codex")` in `init.dfl`. Config-only `(adapter pi ...)` and
`(adapter codex ...)` sections can each set `:command`, `:flags` and `:models`.
See [examples/init.dfl](examples/init.dfl) for both sections and legacy Pi settings.

Both adapters support `:mcp` and `:skills`. Omit `:skills` for default discovery,
use `:skills ()` to suppress the automatic catalog, or list paths and names.
Codex receives the selected `SKILL.md` paths in its prompt. This does not
restrict file or tool access.

Only Pi applies `:tools`, `:exclude-tools` and `:pi-flags`. Only Codex applies
agent `:codex-flags`, for example `:codex-flags ("--no-subagents" "--strict-config")`.
Do not repeat flags or combine `--subagents` with `--no-subagents`, even across
config and workflow. Only the Codex adapter's config `:flags` accepts `--yolo`;
it bypasses approvals and sandboxing. See [Codex flags](docs/runtime.md#codex-flags).

An external command can be used through
`:agent-command`, `$DFL_AGENT_CMD`, or `--agent-command` when no adapter is
selected explicitly. Each agent invocation has a 30-minute wall-clock timeout
by default; override it in `init.dfl` with `(set :agent-timeout "30m")`
(positive integer plus `s`, `m`, or `h`). Inline `(bash ...)` steps have a
separate shorter 5-minute default (`(set :bash-timeout "5m")`), and a step's
`:timeout` overrides it; named bash stdout is reusable through `{{output:name}}`
and `(output "name")` just like agent output. `(param "name")` reads an effective
workflow parameter (with defaults applied) inside expressions, and
`(fail "message")` intentionally aborts the current program with an explicit
error. A child workflow can return a
string expression with `return`; `(run-file name "child.dfl" ...)` captures
that value into the parent's output namespace, and `dfl exec` prints the root
program's `return` value to stdout. Configuration (`init.dfl`) is itself
a DFL file, loaded from `--config`, `$DFL_CONFIG`,
`$XDG_CONFIG_HOME/dfl/init.dfl`, or `~/.config/dfl/init.dfl`.

## Documentation

- [docs/language.md](docs/language.md) — normative DFL language specification
  (lexical syntax, forms, validation, execution semantics, paths, parameters,
  templates, models, context controls).
- [docs/runtime.md](docs/runtime.md) — configuration, CLI, environment
  variables, log/output schemas, adapters, and the interactive workflow picker.
- [AI_INSTALL.md](AI_INSTALL.md) — installation and `init.dfl` setup checklist
  for an AI agent.
- [.agents/skills/dfl/SKILL.md](.agents/skills/dfl/SKILL.md) — Agent Skills
  entry point for authoring and validating workflows.

## Examples

All workflow examples are safe to run in an isolated workspace such as
`--workspace /tmp/dfl-example`; files are then written only under `/tmp`.
They also run without configured `:models`: a `:model` profile reference then
emits a warning and falls back to the adapter's default model with the explicit
thinking kept. To select concrete models, configure `:models` in `init.dfl`
(`examples/init.dfl` shows a commented template and contains no placeholder
model IDs). In dry-run, producer/consumer examples that read an artifact
created by an earlier agent can stop on the missing producer file; that is a
dry-run limitation, not a workflow error.

### Basics

| File | Demonstrates |
| --- | --- |
| [hello.dfl](examples/hello.dfl) | Minimal agent with `:instructions` and `:writes`. |
| [params.dfl](examples/params.dfl) | Required/default parameters, `--param`, `dfl info`, and picker metadata. |
| [param-fail.dfl](examples/param-fail.dfl) | `(param "name")` in conditions, `(fail "message")` explicit abort, and default parameters. |
| [control-flow.dfl](examples/control-flow.dfl) | `seq`, `if`, `exists?`, `read-file`, `contains?`, `not`, `and`, `or`, `equal?`, `concat`, `log`. |
| [bash.dfl](examples/bash.dfl) | Inline `(bash ...)` steps, `:env`, `:timeout`, captured stdout via `{{output:...}}` and `(output "...")`. |
| [parallel.dfl](examples/parallel.dfl) | `parallel`, `:on-fail` on `run`, `read-file`, `starts-with?`, and artifacts. |

### Composition and workspaces

| File | Demonstrates |
| --- | --- |
| [file-options.dfl](examples/file-options.dfl) | Base/program/agent `:workspace` levels and header `:log-dir` resolution. |
| [external-prompt.dfl](examples/external-prompt.dfl) | `{{prompt}}`, `--prompt`, declared `prompt` parameter, artifacts and normal `:writes`. |
| [run-file.dfl](examples/run-file.dfl) | `run-file` with parent/child parameters, named child output, and `return` in a shared run. |
| [dynamic-workflow.dfl](examples/dynamic-workflow.dfl) | Agent with the `dfl` skill generates a new workflow in artifacts; parent invokes it via `run-file` and consumes its `return` output. |

### Advanced

| File | Demonstrates |
| --- | --- |
| [feature-with-review.dfl](examples/feature-with-review.dfl) | Metadata, `:params` default, artifacts, `optional` reads, `until`, `exists?`, `read-file`, `starts-with?`, `:on-limit`, `:model` profile reference. |
| [agent-output.dfl](examples/agent-output.dfl) | `:model` with thinking override, `{{output:...}}`, `{{output?:...}}`, `(output "...")`, `:tools ()`; built-in pi adapter. |
| [agent-context.dfl](examples/agent-context.dfl) | `:system-prompt`, `:instructions`, `:tools` allowlist, `:exclude-tools`, `:mcp`, `:skills`, `:pi-flags`, `:codex-flags`. |

### Configuration

| File | Demonstrates |
| --- | --- |
| [init.dfl](examples/init.dfl) | Config template (not a workflow): optional `:models` example and commented options. |

## Repository layout

```text
src/sexp.rs       S-expression parser with source positions
src/parser.rs     conversion of S-expressions to the typed AST
src/ast.rs        Program / AgentSpec / Stmt / Expr types and validators
src/validate.rs   static validation (agents, limits, conditions, paths, arity)
src/interp.rs     AST interpreter, parameters, templates, predicates, run dirs
src/config.rs     init.dfl parser/evaluator and config lookup
src/console.rs    thread-safe console output and formatting
src/report.rs     text/JSONL output selection and JSON serialization
src/runner.rs     runners: dry-run, external shell commands, adapter selection
src/journal.rs    run journal, run locator, lock, and source fingerprints
src/cancel.rs     SIGINT/SIGTERM cancellation and child process groups
src/json.rs       minimal JSON parser shared by the pi adapter and journal
src/adapters/     built-in adapters (pi and codex)
examples/         example workflows and configs
docs/             language and runtime specifications
.agents/skills/   DFL authoring skill
editors/          Emacs, Neovim, and VS Code editing support
tests/            unit and integration tests
```

## Roadmap

- [x] Concurrent `parallel` branches.
- [x] Checkpoints, interruption handling, and `dfl resume <run_id>` with an
  append-only `.dfl/runs/<run_id>/journal.jsonl` journal.
- [ ] Token/time budgets and human approval before launch.
- [ ] Strict artifact-flow checks (which steps produce/consume files).
- [ ] Conditional config forms, `include` in `init.dfl`, workflow templates.
- [ ] LSP/editor diagnostics and a native Tree-sitter grammar.

## License

MIT — see [LICENSE](LICENSE). Copyright (c) 2026 Ivan Valkou.
