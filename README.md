# DFL — Dark Factory Language

**Agents do the work. DFL runs the process.**

DFL is a local workflow engine for AI coding agents. Combine [Pi](https://pi.dev/)
or [Codex](https://developers.openai.com/codex/) agents, shell commands,
automated checks and human decisions in a workflow you can test and keep in Git.

Follow each step in a terminal dashboard, review edits before applying them
and resume interrupted work. Start with a ready-made workflow or ask your
coding agent to write one. You don't need to learn the language first.

DFL runs as a single binary. It needs no orchestration server, database or
extra model to decide what runs next.

[Install](#installation) · [First run](#first-run) · [Demo](#demo) · [Why DFL?](#why-dfl) · [Workflows](#ready-to-use-workflows) · [Documentation](#documentation)

## Installation

DFL supports **macOS and Linux**. To run AI agents, install and sign in to
**either Pi or Codex**. You can preview and test workflows without a model.

### With an AI agent

Paste this prompt into your coding agent:

```text
Clone https://github.com/ivalkou/dfl and follow AI_INSTALL.md.
Install the CLI, authoring skill and starter workflows. Install DFL
support for each detected editor (VS Code, Neovim, Emacs).
Help me choose Pi or Codex. Offer to configure fast, worker and smart
model aliases using available models. Confirm before saving and leave
the default model unchanged. Preserve existing settings and workflows.
Ask before replacing files. Verify with dfl doctor and a dry run using
the selected adapter. Do not start a paid model run.
```

### Manually

With Git, Rust 1.70+, Cargo and Make:

```sh
git clone https://github.com/ivalkou/dfl.git
cd dfl
make install install-workflows
export PATH="$HOME/.local/bin:$PATH"
dfl doctor               # For Codex: dfl doctor --adapter codex
```

Keep the checkout: the authoring skill links to it. Without Make, install
[the CLI and skill](docs/installation.md#install-manually) and then
[the starter workflows](AI_INSTALL.md#install-the-starter-workflows).

Optional: [enable automation suggestions](docs/installation.md#global-automation-suggestions)
with `make install-context AGENT=pi` or `AGENT=codex`. Regular installation
leaves global agent instructions alone.

[Set PATH permanently](docs/installation.md#configure-path) · [Editor support](docs/installation.md#editor-support) · [Update DFL](docs/installation.md#update-dfl)

## First run

Open a terminal in **your project's root**. Choose one command:

```sh
dfl run                  # Open the workflow picker (Pi by default)
dfl run --adapter codex  # Open the picker with Codex instead
```

Select **Research a codebase**, press `Enter` and ask a question such as
*Where does this project load its configuration?* Agents check the code,
tests and documentation in parallel. Open **[2] Result** to read the report.

## Demo

In [fix.dfl](examples/fix.dfl), one agent fixes a bug and another reviews
the diff. DFL passes feedback to the developer until the reviewer approves
or three rounds have failed.

[![Source of fix.dfl showing the developer, reviewer and three-round review loop.](docs/assets/fix.png)](examples/fix.dfl)

To try it in a Rust Git project with a failing test, replace `/path/to/dfl`
with the path to your DFL checkout. Add `--adapter codex` to `dfl run` for Codex.

```sh
# Preview the graph without running agents. Press Esc to exit.
dfl view /path/to/dfl/examples/fix.dfl

# Run real agents. By default, the developer edits your working tree directly.
dfl run /path/to/dfl/examples/fix.dfl
```

The recording uses [isolation](#review-changes-before-applying) instead.
It shows the real dashboard with simulated replies, tool activity and token counts.

![DFL shows the developer and reviewer in Tree and Graph views, the price calculation fix in Changes and the verdict in Result.](docs/assets/fix.gif)

Here the developer is *asked* to run tests. Only the reviewer's verdict
controls the loop. Agent instructions and restrictions are prompts, not
permissions. To enforce a test result, run the tests as a workflow step.

## Why DFL?

**Same tasks. Different control flow.** On the left, an agent follows a
skill and decides what to do after each result. On the right, DFL checks
the test outcome and the review verdict without asking another model what
to do next.

![A coordinating model chooses between implementation, tests and review. In DFL, failed tests or a rejected review send the workflow back to implementation.](docs/assets/skills-vs-dfl.svg)

| | Agent following a skill | DFL |
| --- | --- | --- |
| Process definition | Markdown instructions | Executable `.dfl` workflow |
| Step order | Interpreted by the model | Defined by steps and branches |
| Agent context | Managed by the coordinating agent | Fresh conversation per `run` |
| Retries | Instructions to the agent | Explicit conditions and limits |
| Verification | Agent interprets results | Shell checks can block progress |
| Workflow tests | Custom checks or harness | Built-in mocks with `dfl test` |
| Recovery | Depends on the agent or tooling | `dfl resume` skips completed steps |
| Coordination cost | Model tokens | Local execution |
| Version control | Git | Git |

The diagram shows one policy: skip review when tests fail. This
[worked example](docs/writing.md#example-add-a-cli-command-test-it-and-review-the-diff)
uses another: collect review feedback even when tests fail, require both
checks to pass on the same attempt and stop after three attempts.

**Use skills and DFL together.** A skill tells the reviewer what to look
for. DFL decides when to request a review and what to do with the verdict.

## Ready-to-use workflows

![The workflow picker shows four starters and the inputs for the selected workflow.](docs/assets/picker.png)

| Workflow | What it does |
| --- | --- |
| [Research a codebase](examples/workflows/research.dfl) | Trace the implementation and compare it with tests and documentation. |
| [Review local changes](examples/workflows/review-changes.dfl) | Review staged, unstaged and relevant new files. Requires direct execution (`--no-isolate`). |
| [Investigate and fix a bug](examples/workflows/fix-bug.dfl) | Establish the cause before editing, then independently verify the fix. |
| [Implement a feature](examples/workflows/implement-feature.dfl) | Research, plan, implement, test and review in up to three rounds. |

To skip the picker, use the filename without `.dfl` and supply required inputs:

```sh
dfl run research --param 'question=How is configuration loaded?'
```

**The bug and feature workflows edit your working tree by default.** Failure
does not undo edits. Use [isolation](#review-changes-before-applying) to review
first. Only supply check commands you trust: they run with your permissions.

## Monitor and control a run

| Dashboard tab | What you can do |
| --- | --- |
| **[1] Workflow** | Switch between Tree and Graph with `v`. Press `Enter` for step details and `l` for tool output. |
| **[2] Result** | Read agent answers and the workflow's final result. |
| **[3] Changes** | Review file changes since launch. |
| **[4] Artifacts** | Inspect plans, reports and intermediate files. |

The [dashboard](docs/runtime.md#interactive-sessions) shows elapsed time,
token usage and cost when reported. Interrupt with `Ctrl+C`. Check for
side effects before [resuming](docs/running.md#interrupt-resume-or-inspect-a-run):
`dfl resume ID` skips completed steps but retries the interrupted step
without undoing partial edits.

## Human decisions

A [gate](docs/gates.md) pauses a workflow so you can inspect a proposal,
request changes, approve or reject it. A workflow can also offer choices
or ask for a custom answer. Run `dfl gate` to return to pending decisions.
Approving a gate continues execution; it does not apply changes.

![A gate lets you review a CSV export proposal and request revisions.](docs/assets/gate.png)

## Review changes before applying

In a Git project, open the picker in isolated mode with automatic publication
disabled. All steps work in a private copy of your current files.

```sh
dfl run --isolate --no-auto-apply
```

![Changes shows the proposed fix in a private workspace.](docs/assets/changes.png)

Inspect **[3] Changes** or run `dfl diff ID`. After execution stops, choose
`dfl apply ID` to merge edits into your working tree or `dfl discard ID` to
remove the private copy. Either choice prevents resume. If applying reports
`conflicted`, the changes are already published. [Resolve conflicts in Git](docs/runtime.md#resolve-a-published-conflict).

**Isolation is not a sandbox.** Agents and commands can still write outside
the workspace or contact external services.

## Create your own workflows

The [DFL skill](.agents/skills/dfl/SKILL.md) helps your coding agent turn
recurring work into workflows, review existing ones and explain changes with
short DFL examples. It favors native DFL over scripts. You can ask for a
read-only design or audit before making changes. For example, to build one:

```text
Use the DFL skill to create a workflow that reviews my local Git changes.
Run three reviewers in parallel: one for correctness and regressions,
one for security and one for code quality. Have another agent consolidate
their findings into a report. Do not modify the code under review.

Save the workflow as .dfl/workflows/review.dfl. Add mock tests in .dfl/tests/.
Format and check both files. Run only the new tests, not the workflow.
```

```sh
dfl view .dfl/workflows/review.dfl  # Preview the workflow
dfl test                           # Run project workflow tests without models
dfl run review                     # Start the real review
```

You can [reuse agents](docs/writing.md#share-agents-between-workflows),
[run child workflows](examples/learn/composition/run-file.dfl) and validate handoffs against
[Markdown requirements](docs/writing.md#check-a-markdown-handoff) or
[JSON schemas](docs/language.md#json-schemas).

## Configuration and files

No config file is required. To use Codex by default, change the existing
`:adapter` value to `"codex"` in [init.dfl](docs/runtime.md#configuration-initdfl)
(default: `~/.config/dfl/init.dfl`). If `:adapter` is absent, add
`(set :adapter "codex")` after the `(dfl 1)` header.
[Model profiles](docs/runtime.md#model-profiles-and-defaults) are optional.
Without a model override, Pi or Codex chooses its own model.

| Suggested profile | Use it for |
| --- | --- |
| `fast` | Quick checks, extraction and classification |
| `worker` | Everyday coding and tests |
| `smart` | Planning, architecture and complex reviews |

Each `:models` list requires `fast` and `smart`. `worker` is optional.
None of these names automatically sets the default model.

| Default location | Contents |
| --- | --- |
| `~/.config/dfl/init.dfl` | Personal settings |
| `~/.dfl/workflows/` | Personal workflows available across projects |
| `.dfl/workflows/` | Project workflows |
| `.dfl/tests/` | Project workflow tests |
| `.dfl/runs/` | Run history, source snapshots, logs and artifacts |

Keep project workflows and tests in Git. Add `.dfl/runs/` to `.gitignore`:
logs, artifacts and saved sources can contain sensitive data.

## Automation and CI

Choose one command depending on what your script needs:

```sh
dfl exec workflow.dfl                # Print only the return value
dfl run workflow.dfl --output jsonl  # Stream execution events
```

[`exec`](docs/runtime.md#dfl-exec) runs in place and cannot be resumed.
For [automated gate handling](docs/gates.md#review-from-ci-or-another-client),
use `run` with JSONL and check for exit code `3` (waiting for a decision).

## Documentation

- [Install and update](docs/installation.md) · [Agent installation guide](AI_INSTALL.md) · [Editor support](docs/installation.md#editor-support)
- [Run and inspect workflows](docs/running.md) · [Human decisions](docs/gates.md) · [Write and test workflows](docs/writing.md) · [Examples](examples/README.md)
- [Language reference](docs/language.md) · [CLI and configuration](docs/runtime.md) · [Pi and Codex differences](docs/runtime.md#agent-options-by-adapter)
- [Development](docs/development.md) · [Changelog](CHANGELOG.md) · [MIT license](LICENSE)
