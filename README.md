# DFL — Dark Factory Language

**Turn repeatable AI coding tasks into workflows you can test and keep in Git.**

DFL is a small language for orchestrating AI agents. It uses Lisp-style
S-expressions. Write a workflow or [ask your coding agent to write it](#you-dont-have-to-write-dfl-yourself).
Run it from the terminal with [Pi](https://pi.dev/) or [Codex](https://developers.openai.com/codex/).

**Deterministic control flow · Separate agent contexts · Lower orchestration costs · Testable workflows**

## Contents

- **Install:** [Install with an agent](#install-with-an-agent) · [Install manually](#install-manually) · [Requirements](docs/installation.md#requirements) · [Install the authoring skill](docs/installation.md#install-the-authoring-skill) · [Editor support](docs/installation.md#editor-support) · [Update DFL](docs/installation.md#update-dfl)
- **Explore:** [Demo](#demo) · [You don't have to write DFL yourself](#you-dont-have-to-write-dfl-yourself) · [Why DFL?](#why-dfl) · [Philosophy](#philosophy) · [What DFL does not do](#what-dfl-does-not-do)
- **[Quick start](#quick-start):** [Try DFL without a model](#try-dfl-without-a-model) · [Run your first agent](#run-your-first-agent) · [Ready-to-run developer workflows](#ready-to-run-developer-workflows) · [Share workflows across machines](#share-workflows-across-machines)
- **Write workflows:** [Worked example](docs/writing.md#example-add-a-cli-command-test-it-and-review-the-diff) · [Reuse an agent](docs/writing.md#reuse-an-agent) · [Share agents between workflows](docs/writing.md#share-agents-between-workflows) · [Check Markdown](docs/writing.md#check-a-markdown-handoff) · [Check JSON](docs/language.md#json-schemas)
- **Authoring tools:** [Test workflows without agents](docs/writing.md#test-workflows-without-agents) · [Format DFL files](docs/writing.md#format-dfl-files) · [Examples](examples/README.md)
- **Run workflows:** [Preview a workflow](docs/running.md#preview-a-workflow) · [Save workflows for reuse](docs/running.md#save-workflows-for-reuse) · [Interrupt, resume or inspect a run](docs/running.md#interrupt-resume-or-inspect-a-run)
- **[Guides and references](#guides-and-references):** [Language](docs/language.md) · [CLI and configuration](docs/runtime.md) · [Model profiles](docs/runtime.md#model-profiles-and-defaults) · [Development](docs/development.md) · [Changelog](CHANGELOG.md)

## Demo

**One agent writes code. Another reviews it. DFL decides when they're done.**

[![The developer addresses review feedback until approval or a limit of three rounds.](docs/assets/fix.png)](examples/fix.dfl)

<details>
<summary>Copy the workflow</summary>

```scheme
(dfl 1)

(agent developer
  :model smart
  :instructions "Run cargo test after each fix."
  :restrictions "Do not edit tests.")

(agent reviewer
  :model fast
  :instructions "Reply with APPROVED alone or explain what to fix."
  :restrictions "Do not edit files.")

(until (equal? (output "reviewer") "APPROVED")
  :max 3
  (run developer "Fix the code. Summarize in one line. {{output?:reviewer}}")
  (run reviewer "Review the git diff for bugs."))

(return (output "developer"))
```

</details>

![DFL switches between Tree and Graph as the developer fixes a price calculation. The result shows the reviewer’s approval and the developer’s summary.](docs/assets/fix.gif)

*Accelerated replay of two Pi agents. The reviewer approved the first fix.
If the reviewer requests changes, DFL passes the feedback to the developer.*

[View the source](examples/fix.dfl) · [Preview the graph](docs/running.md#preview-a-workflow)

## You don't have to write DFL yourself

Describe your process to a coding agent. The [DFL skill](.agents/skills/dfl/SKILL.md)
helps it write a workflow and test the logic with mocks. [Install DFL](#quick-start),
then try this in Pi:

```text
/skill:dfl Write a workflow for this Rust project. Take a bug report as input.
Have one agent write a regression test and another fix the bug. Run cargo test
after each fix. Ask a reviewer to check the diff. Retry with the test log and
review feedback until both checks pass or three attempts fail. Do not commit.

Save the workflow as .dfl/workflows/fix-bug.dfl. Add a suite in .dfl/tests/
for immediate success, a successful retry and failure after three attempts.
Format and check both files. Run only the new suite, not the workflow.
```

Inspect the result with `dfl view .dfl/workflows/fix-bug.dfl` before you run it.

## Why DFL?

**Keep your skills. Put orchestration in code.**

When a skill describes a process in prose, the agent interprets the instructions
on each run. With DFL, agents still use their skills to write code or review a
patch. The runtime evaluates explicit rules to decide what runs next.

In the [worked example](docs/writing.md#example-add-a-cli-command-test-it-and-review-the-diff),
a reviewer can approve a patch while the tests fail. DFL still retries. Both
checks must pass on the same attempt. After three unsuccessful attempts, DFL
stops with an error. Agent answers can vary, but the same sequence of check
results and verdicts always leads to the same retry decisions.

| What you want to do | How DFL helps |
| --- | --- |
| Spend fewer tokens on orchestration | DFL handles branching and retries locally. In long workflows, this can significantly reduce token usage compared with calling an orchestrator agent at each step. |
| Keep agent contexts focused | Pass selected outputs and files between agents instead of forwarding the entire conversation. |
| Match model cost to the task | Use [model profiles](#share-workflows-across-machines) to assign a cheaper model to routine work and a stronger one to complex problems. |
| Verify results directly | Run tests, linters and builds as [shell steps](examples/shell.dfl). Check the outcome instead of relying on an agent's report. |
| Limit retries | Set a maximum number of attempts and define what happens when the workflow reaches it. |
| Test the retry rule without spending tokens | [Mock agent replies and shell results](docs/writing.md#test-workflows-without-agents) with `dfl test`. |
| Repeat checks for each file | Use [for-in](examples/for-in.dfl) with a literal list or a JSON array of strings. Add `:parallel 3` to check up to three files at once. |
| Get an independent review | Give a separate reviewer the diff and test log without the developer’s conversation history. Run multiple reviews in [parallel](examples/parallel.dfl). |
| Check a handoff before the next agent starts | Require [Markdown sections](docs/writing.md#check-a-markdown-handoff) or a [JSON schema](docs/language.md#json-schemas) and allow corrections. |
| Wait for an external decision | A [gate](docs/gates.md) pauses the workflow until a person or an external system approves, requests changes or rejects the step. |
| See what happened | In **[1] Workflow**, press `[v]` to switch between Tree and Graph. Open **[2] Result** for [saved output](docs/running.md#interrupt-resume-or-inspect-a-run). |
| Inspect run artifacts | Open **[4] Artifacts** in the [dashboard or gate](docs/runtime.md#artifacts-tab). Press Enter for full-width text or `e` to edit a writable file. |
| Compare the selected file externally | Configure [`:diff-command`](docs/runtime.md#changes-tab) in `init.dfl`, then press **[o] Open external** in **[3] Changes** on the dashboard or at a gate. DFL never writes viewer edits back. |
| Review edits before applying them | Use [`dfl run --isolate --no-auto-apply`](docs/running.md#review-isolated-changes) in a Git project. Review the diff since launch in **[3] Changes**, then [apply or discard](docs/runtime.md#changes-tab). |
| Require an execution mode | Use [`(dfl 1 :isolate #t)`](examples/isolated.dfl) for a private Git snapshot or `:isolate #f` to work in place. Omit the key to allow either. [Conflicting mode choices](docs/runtime.md#run-isolation) stop execution. |
| Publish on success | Use `dfl run --auto-apply`. DFL [merges private edits once](docs/runtime.md#recover-or-publish-isolated-work). Review the result in Git. |
| Retry after failure or resume after interruption | Press `[r]` in the dashboard or use [`dfl resume`](docs/runtime.md#dfl-resume) to skip completed steps and reuse [saved workflow sources](docs/runtime.md#source-snapshots). Choose Rerun to pick up source edits. Keep secrets outside `.dfl/workflows/`: runs there save the whole workflow tree. |
| Version your process | Keep workflows alongside the code, review changes in pull requests and revert them with Git. |
| Share workflows across tools | Run the same workflow with Pi or Codex using local model settings. Check [adapter differences](docs/runtime.md#agent-options-by-adapter) for tool restrictions. |
| Get notified at gates and on workflow success or failure | [Interactive notifications](docs/runtime.md#interactive-notifications) default to `auto` and a terminal bell. In Orca, `auto` leaves both to Orca. To silence DFL, add `(set :notifications off :bell #f)` to `init.dfl`. |
| Track a run in Orca | [Interactive runs](docs/runtime.md#orca-status) automatically report status as one agent and signal when a gate needs input. No DFL configuration is required. |
| Integrate with CI/CD | Use [`dfl exec`](docs/runtime.md#dfl-exec) for return values and exit codes, or `dfl run FILE --output jsonl` for machine-readable events. |
| Avoid extra infrastructure | DFL is a single local binary with no external Rust dependencies. It needs no orchestration server or database. |

[Interactive shortcuts](docs/runtime.md#interactive-sessions) work in either case
on English and Russian layouts. At an ordinary gate, use `[a]` to approve.
For [gate choices](docs/gates.md#choose-an-answer), confirm with `[Enter]`.
Use `[c]` to request changes when available or `[r]` to reject.
DFL leaves typed text unchanged. Shortcuts such as
`[Ctrl+R]` depend on the terminal sending the corresponding control code.

Try [one choice](examples/gate-choice.dfl), [multiple selections](examples/gate-multiple.dfl),
[custom text](examples/gate-custom.dfl) or [choices loaded from JSON](examples/gate-dynamic.dfl).
Use `(selected? "checks" "unit")` to branch on an exact ID. The
[choice tests](examples/gate-choices.test.dfl) show how to mock answers.

## Philosophy

DFL is deliberately small. It is a language for describing agent workflows, not a
general-purpose programming language.

Agents do the reasoning. Shell commands do the computation. DFL defines the order
of work, the conditions for success and what happens when something fails.

The goal is not to express everything in DFL. The goal is to make the workflow
easy to read, verify and change.

## Quick start

Clone the repository, then [install with an agent](#install-with-an-agent)
or [install manually](#install-manually).

```sh
git clone https://github.com/ivalkou/dfl.git
cd dfl
```

### Install with an agent

Open the DFL repository in your agent and paste this prompt. It uses the
local [installation guide](AI_INSTALL.md).

```text
Install and configure DFL for me. Follow ./AI_INSTALL.md in the repository root.
Check which agent CLIs I have installed. Ask which one to use if both are
available. Use the selected adapter for doctor and the dry run.
Preserve my existing settings. Install the DFL skill with all its
references. Install examples/workflows/ including lib/patch.dfl under
~/.dfl/workflows/ without overwriting existing files. Check each copy and
preview the setup with a dry run. Do not start a paid model run.
```

### Install manually

With Rust 1.70 or later, Cargo and Make, run the command below.
[Without Make, use Cargo directly](docs/installation.md#install-manually).

```sh
make install
```

This installs `~/.local/bin/dfl` and links the [authoring skill](docs/installation.md#install-the-authoring-skill)
to your checkout. Keep the checkout and [add the binary directory to PATH](docs/installation.md#configure-path).

### Try DFL without a model

From the checkout, preview the demo workflow,
then run two tests for a [separate review loop](examples/feature.test.dfl).
Neither command starts agents or runs shell steps.

```sh
dfl view examples/fix.dfl       # Press [Esc] to close the preview
dfl test examples/feature.test.dfl
```

The [step tests](examples/steps.test.dfl) also show how to mock a gate,
override one named run and replace a child workflow. Run them with
`dfl test examples/steps.test.dfl`. By default, DFL skips integration cases.
[`--integration`](docs/runtime.md#dfl-test) includes them alongside ordinary
cases and runs explicitly allowed commands. Review the code first: the
temporary workspace is not a sandbox.

### Run your first agent

Sign in to Pi or Codex. The [Codex adapter](docs/runtime.md#built-in-codex-adapter)
requires `mcp list --json` and `app-server --stdio` (tested with Codex 0.180.0).
Choose one command to ask
an agent to introduce the project using its README:

```sh
dfl run examples/hello.dfl                  # Pi (default)
dfl run examples/hello.dfl --adapter codex  # Codex
```

In the dashboard, open Details with `[Enter]` to watch assistant text arrive.
Press `[l]` for live tool output or `[t]` for available Pi thinking blocks or
Codex reasoning summaries. Only checked answers appear in Result.

## Ready-to-run developer workflows

If the agent already installed the starters, skip `make install-workflows`.
Otherwise, run it from the DFL checkout. Then run `dfl run` in your
project root, or `dfl run --adapter codex` for Codex. Select a workflow and
answer the prompts. To skip the picker, use the [filename without `.dfl`](docs/runtime.md#dfl-run),
not the display title. For example, to run the installed user copy:

```sh
dfl run research --scope user --param 'question=How is config loaded?'
```

![Workflow picker with four starters, a description and the parameters for the selected workflow.](docs/assets/picker.png)

| Workflow | What it does |
| --- | --- |
| [Research a codebase](examples/workflows/research.dfl) | Trace the implementation and compare it with tests and documentation. |
| [Review local changes](examples/workflows/review-changes.dfl) | Review staged and unstaged changes separately and inspect relevant new files. |
| [Investigate and fix a bug](examples/workflows/fix-bug.dfl) | Establish the cause before editing, then independently verify the fix. |
| [Implement a feature](examples/workflows/implement-feature.dfl) | Research, plan, implement, test and review in up to three rounds. |

Start with **Research a codebase**. For the bug and feature workflows, use a
clean branch and supply only trusted shell commands. [See inputs and retry rules](docs/running.md).

## Share workflows across machines

Use model profiles instead of provider-specific model names in workflows:

```scheme
(agent developer :model smart)
(agent reviewer :model fast)
```

Each developer can map these profiles to different models in their own
[`init.dfl`](examples/init.dfl). Each `:models` list requires only `fast` and
`smart`. A profile named `default` is optional and is never selected implicitly.
An agent without `:model` inherits the `:agent-vars` model. If neither names a
profile, Pi or Codex chooses the model. A profile reference
without a model list produces a warning and the same fallback.
See [model profiles](docs/runtime.md#model-profiles-and-defaults).

## What DFL does not do

- **Windows is not yet supported.** Use macOS or Linux.
- DFL does not replace your coding agent or guarantee that its answers are correct.
- **Isolation is not a sandbox.** Agents and shell commands can still modify
  files outside the workspace or call external services.
- DFL does not automatically undo edits when a step fails. With `--isolate`,
  those edits stay in the private workspace unless you apply them.
- Manual and automatic apply merge isolated edits into the current worktree
  on the original branch, using the launch snapshot as the base. A clean merge
  leaves the Git index untouched. Publishing partial edits from a stopped run
  with `dfl apply ID` prevents resume.
  **`conflicted` means all changes were published despite a nonzero exit.**
  [Resolve the conflicts in Git](docs/runtime.md#resolve-a-published-conflict).
  You cannot publish again or resume that run.

## Guides and references

- [Install and update DFL](docs/installation.md) · [Installation guide for AI agents](AI_INSTALL.md)
- [Write and test workflows](docs/writing.md) · [Examples](examples/README.md) · [Authoring skill](.agents/skills/dfl/SKILL.md)
- [Run and inspect workflows](docs/running.md) · [External decisions with gates](docs/gates.md) · [Controls and recovery](docs/running.md#interrupt-resume-or-inspect-a-run)
- [Language reference](docs/language.md) · [CLI and configuration](docs/runtime.md) · [Adapter differences](docs/runtime.md#agent-options-by-adapter)
- Editor support: [VS Code](editors/vscode/README.md) · [Neovim](editors/nvim/README.md) · [Emacs](editors/emacs/README.md)
- [Development](docs/development.md) · [Changelog](CHANGELOG.md) · [Versioning policy](CHANGELOG.md#versioning-policy) · [MIT license](LICENSE)
