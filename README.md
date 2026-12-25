# DFL — Dark Factory Language

DFL is a small language for AI agent workflows. It uses Lisp-style
S-expressions. For example, `(run reviewer "Review the diff.")` gives the
`reviewer` agent a task.

Write the workflow in a file and run it from the terminal.
Agents edit and review code. Shell commands run your checks. You decide which
results count as success, what to retry and when to stop.

**One agent writes code. Another reviews it. DFL decides when they're done.**

[![fix.dfl: the developer addresses review feedback until approval or a limit of three rounds.](docs/assets/fix.png)](examples/fix.dfl)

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

Preview the workflow without running it: `dfl view examples/fix.dfl`.

<img src="docs/assets/fix-graph.png" width="416" alt="Graph of fix.dfl: approval returns the developer’s summary. Three rounds without approval end in failure.">

Run the same workflow with `dfl run examples/fix.dfl`.

![DFL switches between Tree and Graph as the developer fixes a price calculation. The result shows the reviewer’s approval and the developer’s summary.](docs/assets/fix.gif)

[View the workflow](examples/fix.dfl) · [Install DFL](#installation)

*The live terminal replays recorded events from two Pi agents at an accelerated
pace. The reviewer approved the first fix. The green dot marks the unread
result. Press **3** to open it.
If the reviewer requests changes, DFL passes that feedback to the developer
for the next round.*

See the [changelog](CHANGELOG.md) for release notes and the
[versioning policy](CHANGELOG.md#versioning-policy).

## Contents

- **Get started:** [Philosophy](#philosophy) · [Requirements](#requirements) · [Installation](#installation) · [Authoring skill](#install-the-authoring-skill) · [Editor support](#editor-support) · [Update DFL](#update-dfl)
- **Run workflows:** [Starter workflows](#ready-to-run-developer-workflows) · [Save workflows](#save-workflows-for-reuse) · [Interrupt, resume or inspect a run](#interrupt-resume-or-inspect-a-run)
- **Write workflows:** [Worked example](#example-add-a-cli-command-test-it-and-review-the-diff) · [Reuse an agent](#reuse-an-agent) · [Share agents](#share-agents-between-workflows) · [Check a Markdown handoff](#check-a-markdown-handoff)
- **Authoring tools:** [Test workflows](#test-workflows-without-agents) · [Format files](#format-workflows-libraries-and-configuration-files) · [Ask an agent to write DFL](#you-dont-have-to-write-dfl-yourself)
- **Explore:** [More examples](#what-to-try-next) · [Development](#development) · [Guides and references](#guides-and-references)

## Philosophy

DFL is deliberately small. It is a language for describing agent workflows, not a
general-purpose programming language.

Agents do the reasoning. Shell commands do the computation. DFL defines the order
of work, the conditions for success and what happens when something fails.

DFL deliberately has no step that waits for human input or approval. If you
need to make a decision, split the work into separate workflows. For example,
run one workflow to draft a plan. Review or edit the plan, then start the next
workflow to implement it.

The goal is not to express everything in DFL. The goal is to make the workflow
easy to read, verify and change.

## Requirements

- **Build from source:** Rust 1.70 or later and Cargo. Make is optional.
- **Clone and update the repository:** Git. The worked example also uses Git
  to capture the patch for review.
- **Run shell steps:** Bash.
- **Run agents:** Install and sign in to [Pi](https://pi.dev/) or
  [Codex](https://developers.openai.com/codex/). You only need the one you use.

Formatting, validation and dry runs do not require a signed-in agent.
`dfl doctor` checks for the selected executable but does not start it.

## Installation

First, clone the repository and enter its directory:

```sh
git clone https://github.com/ivalkou/dfl.git
cd dfl
```

Then [install with an agent](#install-with-an-agent) or [install manually](#install-manually).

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

Run `make install` from the repository root. This builds DFL with
Cargo, installs or replaces `~/.local/bin/dfl` and links the [authoring skill](#install-the-authoring-skill)
to `~/.agents/skills/dfl`. Keep the checkout in place for the link to work.
Use `make install-cli` for the CLI alone. Bare `make` lists the targets.

```sh
make install
```

Without Make, install the CLI with Cargo, then [copy the skill](#install-the-authoring-skill):

```sh
cargo install --path . --root "$HOME/.local" --force
```

For a custom location, use `make install PREFIX="$HOME/tools"` or change
Cargo's `--root` to `"$HOME/tools"`. Use `$HOME/tools/bin` instead of
`$HOME/.local/bin` in the steps below.

### Configure PATH

If `dfl` is not on `PATH`, use `"$HOME/.local/bin/dfl"` directly or run the
command for your shell in the current session:

| Shell | Command |
| --- | --- |
| Bash, Zsh, sh | `export PATH="$HOME/.local/bin:$PATH"` |
| Fish | `set -gx PATH "$HOME/.local/bin" $PATH` |

### Verify the installation

Run `dfl version`. Use `dfl help` to list commands and `dfl help run` to see
launch options and an example. Then choose **one** of the following checks for your adapter.
No config file is required. Pi is the default unless you
[select another adapter](docs/runtime.md#configuration-initdfl).

**Pi:**

```sh
dfl doctor --adapter pi
dfl run examples/hello.dfl --adapter pi --dry-run
```

**Codex:**

```sh
dfl doctor --adapter codex
dfl run examples/hello.dfl --adapter codex --dry-run
```

[`dfl doctor`](docs/runtime.md#dfl-doctor) checks settings, executables and
paths without running commands or writing files. It does not verify credentials
or model availability. The dry run previews the workflow without model requests.

### Install starter workflows (optional)

Copy the starter workflows and their shared library to `~/.dfl/workflows`:

```sh
make install-workflows
```

To install the CLI, skill and starter workflows in one step, use
`make install install-workflows` instead of `make install`. The workflow target
skips identical files and stops before copying if a destination conflicts.
Without Make, follow the [manual steps](AI_INSTALL.md#install-the-starter-workflows).

### Install the authoring skill

The [DFL skill](.agents/skills/dfl/SKILL.md) helps coding agents write and
check workflows. `make install` includes it by default. To add it to an
existing CLI installation, run `make install-skill` from the repository root.

Both targets link the entire `.agents/skills/dfl/` directory, including
`references/`, to `~/.agents/skills/dfl`. `PREFIX` affects only the CLI.
If the destination already exists, Make leaves it untouched. If Make reports
a skipped path, check the existing skill before replacing it.

Without Make, or if you plan to remove the checkout, copy the entire
`.agents/skills/dfl/` directory to `~/.agents/skills/dfl/` instead. Do not
copy into an existing symlink.

## Editor support

DFL includes optional syntax highlighting and formatting for `.dfl` files in
VS Code, Neovim and Emacs. Highlighting works without the CLI. Formatting
uses `dfl fmt --stdin` and does not run the workflow.

The instructions below use files from your local DFL checkout. Keep it in
place and replace `/path/to/dfl` with its absolute path.

### VS Code

From the DFL repository root, link the extension to your checkout:

```sh
make install-vscode
```

After an upgrade, rerun `make install-vscode` to update the versioned link.
Run **Developer: Reload Window** from the Command Palette, then open a `.dfl`
file. In a trusted workspace, use **Format Document**. The extension host must
find `dfl` on `PATH`. No npm packages or build step are required.

See the [VS Code guide](editors/vscode/README.md) for custom installation
paths, installation without Make and format on save.

### Neovim

Add this line to `init.lua`, restart Neovim and open a `.dfl` file:

```lua
vim.opt.runtimepath:prepend("/path/to/dfl/editors/nvim")
```

No plugin manager is required. With Neovim 0.10 or later and `dfl` on `PATH`,
run `:DflFormat` to format the current buffer. To enable formatting on save,
add `vim.g.dfl_format_on_save = true` to `init.lua`.

See the [Neovim guide](editors/nvim/README.md) for manual installation and
terminal session controls.

### Emacs

For Emacs 28 or later, add this line to your init file and restart Emacs:

```elisp
(load "/path/to/dfl/editors/emacs/dfl-mode.el")
```

Open a `.dfl` file and run `M-x dfl-format-buffer` to format it. Emacs must
find `dfl` in `exec-path`. To enable formatting on save, add
`(setq dfl-format-on-save t)` after the `load` line.

See the [Emacs guide](editors/emacs/README.md) for details.

## Update DFL

### Update with an agent

Open your existing DFL checkout in the agent and paste this prompt:

```text
Read ./AI_INSTALL.md before updating DFL. Check git status --short --branch.
Stop unless the working tree is clean and master tracks origin/master.
Run git pull --ff-only. Stop on failure. Read the updated ./AI_INSTALL.md
and ./CHANGELOG.md. Explain any required migration before replacing the CLI.
Keep the existing installation prefix, config, workflows and skill edits.
Verify the installed binary with dfl version and dfl doctor using my selected
adapter. Do not start any agents or model runs.
```

### Update manually

From the root of your DFL checkout, run `git status --short --branch`.
Continue only on a clean `master` branch that tracks `origin/master`.

```sh
git pull --ff-only
```

Read the updated [changelog](CHANGELOG.md) for migration steps. Then reinstall
and check the binary. For the default installation path, run the commands
below. **For Codex, replace `--adapter pi` with `--adapter codex`.**

```sh
make install-cli
"$HOME/.local/bin/dfl" version
"$HOME/.local/bin/dfl" doctor --adapter pi
```

For a custom prefix, pass the original `PREFIX` to `make install-cli` and
check the binary under that prefix. Without Make, repeat the Cargo command
from [manual installation](#install-manually).

`make install-cli` replaces only the CLI. It leaves your configuration and workflows
alone. [Check existing workflows](AI_INSTALL.md#check-existing-workflows-after-an-upgrade)
after the update. If you copied the skill or starter workflows, compare them
with the new files before merging changes. A skill symlink to this checkout
already uses the updated files.

## Ready-to-run developer workflows

[Install the starter files](#install-starter-workflows-optional), then run `dfl run` in your project
root. Select a workflow with ↑/↓, press Enter and answer the prompts.
Use `dfl run --adapter codex` if you want Codex instead of Pi.

| Workflow | What to provide | What it does |
| --- | --- | --- |
| [Research a codebase](examples/workflows/research.dfl) | A question, e.g. “Where does the CLI resolve model profiles?” | Trace the implementation and check tests and docs in parallel, then reconcile the evidence. |
| [Implement a feature](examples/workflows/implement-feature.dfl) | Acceptance criteria and a check command | Repeat the entire cycle up to three times: research → plan → implement → test → review. |
| [Investigate and fix a bug](examples/workflows/fix-bug.dfl) | Describe the symptoms and expected behavior. An extra check command is optional. | Establish the cause before editing, then fix and independently verify the behavior. |
| [Review local changes](examples/workflows/review-changes.dfl) | A review focus, or press Enter for the default | Inspect staged and unstaged diffs separately and check relevant new files. No changes are requested. |

For a first run, try **Research a codebase**. The feature and bug workflows
edit your working tree. Start on a clean branch. Enter only **trusted Bash
commands** at the check prompt (for example, `cargo test`). DFL runs the command
with your permissions on every attempt.

For a bug, you can start with a report like “The cart loses its discount when
I go back from checkout. It should keep the discount until I remove the code.”
Press Enter at the check prompt if you have no command. The investigator can
use code, logs, tests or UI steps. If the cause is unclear, the workflow stops
before editing and records what is missing in `diagnosis.md`.

Agents share notes, plans, check logs and reviews through files in
`.dfl/runs/<run_id>/artifacts/`. If a check fails or the reviewer requests changes, the
feature workflow starts a new round of research and planning using the previous
patch summary, check log and review. The bug workflow retries the fix up to
three attempts total. If verification needs unavailable data or manual action,
it stops and records the next steps in `review.md`. Inspect the patch before
committing, even on success.

## Example: add a CLI command, test it and review the diff

Suppose you maintain a Rust CLI and want to add a `count-lines` command.
A coding agent changes the CLI and adds a regression test. DFL runs
`cargo test` and gives a second agent the test log and the diff. **The workflow succeeds only if
the tests pass and the reviewer approves the same attempt.** It allows up to
three attempts.

Save this as `feature.dfl` in a clean Git checkout of your Rust project.
The example assumes that `src/main.rs` and `tests/program.rs` are tracked.
If your paths differ, update `:reads`, `:writes` and `git diff` below.

```scheme
;; Set a default task so the workflow also runs without command-line parameters.
(dfl 1
  :params ((task
             :default
               "Add count-lines FILE. Print the number of lines in a UTF-8 \
                file, including a final line without a newline. Test empty \
                files and files with and without a trailing newline.")))

;; The developer edits the CLI and integration tests in the working tree.
;; The test log and review are absent on the first attempt.
(agent developer
  :model (default "medium")
  :tools ("read" "edit" "write")
  :instructions "Keep the patch focused. DFL runs the tests."
  :restrictions "Do not commit.")

;; The reviewer gets the actual patch and test log, not the developer's summary.
(agent reviewer
  :model (smart "high")
  :tools ("read")
  :restrictions "Do not edit files.")

;; Check both results after each attempt. Stop after three unsuccessful passes.
(until
  (and (equal? (output "tests") "PASS") (equal? (output "reviewer") "APPROVED"))
  :max 3
  :on-limit
    (fail
      "Tests or review still failing. Inspect the working tree and test log.")

  ;; 1. Implement the feature or address the previous review.
  (run developer
    """
    {{task}}
    Add an integration test.
    On retries:
      - Fix the failures in tests.log.
      - Address this review: {{output?:reviewer}}
    """
    :reads ("Cargo.toml"
            "src/main.rs"
            "tests/program.rs"
            (optional (artifact "tests.log")))
    :writes ("src/main.rs" "tests/program.rs"))

  ;; 2. Capture the patch against HEAD, including changes from earlier attempts.
  (bash
    "git diff HEAD -- src/main.rs tests/program.rs > \
     \"$DFL_ARTIFACTS_DIR/changes.diff\"")

  ;; 3. Keep the full log as a file. Return PASS or FAIL so a failed test
  ;;    triggers another iteration instead of aborting the workflow.
  (bash tests
    """
    if cargo test > "$DFL_ARTIFACTS_DIR/tests.log" 2>&1; then
      echo PASS
    else
      echo FAIL
    fi
    """
    :timeout "5m")

  ;; 4. Review this attempt. Feedback goes back to the developer on the next pass.
  (run reviewer
    """
    Task: {{task}}
    Check changes.diff and tests.log. Verify the behavior and regression test.
    Reply with exactly APPROVED or list specific fixes.
    """
    :reads ((artifact "changes.diff") (artifact "tests.log"))))

;; 5. Leave the patch uncommitted for a human to inspect.
(log "Tests passed and review approved. Inspect the patch with git diff HEAD.")
```

The [block strings](docs/language.md#block-strings) above keep line breaks
and relative indentation. The closing `"""` sets the indentation to remove.
Backslashes are literal, so you can quote shell variables directly.

After [installation](#installation), format and validate the workflow. Run it in a
disposable branch or worktree. It **modifies source files** and runs tests.
DFL does not roll back changes if an attempt fails.

```sh
dfl fmt feature.dfl
dfl check feature.dfl
dfl view feature.dfl
dfl run feature.dfl --adapter pi
git diff HEAD
```

Use `--adapter codex` instead for Codex. **Only Pi enforces the tool lists.**
The `default` and `smart` profiles come from [your configuration](examples/init.dfl).
Without a model list, DFL warns and uses the CLI's default model.

## Preview a workflow

Run `dfl view` to pick a workflow, or supply a file. The preview opens
in **Graph** view. Press Tab for **Tree**, Enter for details, Space to fold
or unfold a step, and Esc to quit. The preview shows
both branches of each condition without running commands or agents.

Redirected output defaults to a tree. Use `--output tree`, `--output graph`
or `--output json` to print once and exit, even in a terminal.

```sh
dfl view examples/parallel.dfl
dfl view examples/feature-with-review.dfl --output graph
dfl view examples/parallel.dfl > workflow.txt
```

For scripts, export the [workflow structure](docs/runtime.md#workflow-json-schema)
as one JSON document. Validate it against the [JSON Schema for version 1](schemas/view-v1.schema.json)
with a Draft 2020-12 validator. The optional `jq` example lists all agent calls, including
those in nested workflows:

```sh
dfl view examples/parallel.dfl --output json > workflow.json
jq '.. | objects | select(.type == "run") | {step_id, agent}' workflow.json
```

Match `step_id` with agent and shell events from `dfl run --output jsonl`.
The export includes prompts and declared environment values. Treat it as
sensitive source code. See [workflow preview](docs/runtime.md#dfl-view) for
navigation and path rules.

## Test workflows without agents

Run `dfl test` to find all suites under `.dfl/tests/` in the current directory.
Use `dfl test --scope user` for `~/.dfl/tests/` or `dfl test --scope all` for both.
If there are no suites, DFL reports this and exits successfully.

For example, `.dfl/tests/review.test.dfl` can use `:workflow "review.dfl"`
without copying `.dfl/workflows/review.dfl`. DFL looks beside the suite first,
then in project and user workflow directories. User suites skip the project
workflow directory.

To run just the [example suite](examples/feature.test.dfl) from the repository root:

```sh
dfl check examples/feature.test.dfl
dfl test examples/feature.test.dfl
```

`check` validates the suite and loads its workflows. `test` runs their control
flow in a fresh temporary workspace per case. It uses mock replies instead of
starting agents or shell commands. For example, give a reviewer two replies
with `(mock reviewer :outputs ("REVISE" "APPROVED"))` and verify the loop with
`(expect :calls reviewer 2)`. See [Test suites](docs/language.md#test-suites).

See [five commented workflow and test pairs](examples/tests/) for branching,
review loops, Bash errors, file handoffs and parallel calls.

## Reuse an agent

Use `agent` to describe **how the agent works**. For rules that apply to every
assignment, put what to do in `:instructions` and what to avoid in `:restrictions`.
You can use either option alone. Neither option restricts access to files or tools.

Use [run](docs/language.md#run) to say **what to do this time** and specify
the inputs and expected files.
Give each call a name before the agent to keep its answer separate:

```scheme
(dfl 1)

(agent reviewer
  :tools ("read")
  :instructions "Cite a file and line for each finding."
  :restrictions "Do not edit files.")

(parallel
  (run api reviewer "Check the public API for breaking changes.")

  (run tests reviewer "Identify gaps in test coverage."))

(return (concat (output "api") "\n" (output "tests")))
```

Both calls use `reviewer`. Without an explicit name, a call replaces the
agent's previous answer on success. Explicit names must be unique across
`run`, `bash` and `run-file` and cannot match agent names. To migrate older
files, move the `:prompt` value (without the keyword), `:reads` and `:writes`
from each declaration to its calls. The old syntax is no longer accepted.

## Share agents between workflows

Use [include](docs/language.md#libraries-and-include) to reuse declarations,
not to run another workflow. In [this example](examples/include.dfl),
`(include (team "lib/team.dfl"))` imports `team.writer` and
`team.qa.reviewer`. The [team library](examples/lib/team.dfl) imports the
reviewer with the prefix `qa`. Its [instructions](examples/lib/quality/reviewer.md)
load from a file next to the declaring library, not from the workspace.
The writer drafts a pull request, the reviewer checks it against the same
Git diff, and the writer returns corrected Markdown. Nothing is posted.
The patch may contain private data. Inspect the diff before sharing it with
an adapter. Untracked files are not included.

```sh
dfl check examples/lib/team.dfl
dfl check examples/include.dfl
# From a checkout with tracked changes against HEAD:
dfl exec examples/include.dfl --param task="Explain the CLI changes"
```

Start a library with `(dfl 1 :type library)`. It can contain `agent`, `spec` and
`include` declarations but no steps. The launch picker skips libraries and
[workflows with `:hidden #t`](examples/include-hidden.dfl). You can still
run a hidden workflow by path or call it with `run-file`.

## Check a Markdown handoff

Bind a [document contract](docs/language.md#document-contracts) to a file or
artifact. DFL adds the rules to the task and checks the result before the next
step. This example allows one correction in the same Pi or Codex conversation:

```scheme
(dfl 1)

(spec summary
  :format markdown
  :title "Summary"
  :sections ((section "Key points" :min-items 2)))

(agent writer)

(run writer
  "Summarize notes.md."
  :reads ("notes.md")
  :writes ((file "summary.md" :spec summary))
  :retries 1)
```

To check an existing file without a model, replace the agent and call with
`(validate summary "summary.md")`. DFL checks the title, sections and items,
not the accuracy of the summary. `dfl check` checks the workflow, not the file.
See the [shared review contracts](examples/README.md#check-a-review).

## Format workflows, libraries and configuration files

[`dfl fmt`](docs/runtime.md#dfl-fmt) formats files in place without running
steps. It uses two spaces per level and targets 80 columns by default.
It keeps comments and string values and sorts items inside each `include`.
Use `dfl check` separately to validate each file and its imports.

```sh
dfl fmt feature.dfl examples/init.dfl          # Edit both files
dfl fmt --check feature.dfl examples/init.dfl  # Fail if either needs formatting
dfl fmt --stdout feature.dfl          # Preview one file
dfl fmt --stdin < feature.dfl         # Read stdin and write stdout
```

Formatting `examples/init.dfl` does not select it as the startup config.
Use `dfl fmt --config examples/init.dfl feature.dfl` to apply its settings.
To target 100 columns by default, add `(set :format-width 100)` to your
[startup config](docs/runtime.md#config-lookup-and-precedence).
For example, `dfl fmt --width 100 feature.dfl` skips settings even if you
supply `--config`. Editor rulers are independent.

## Save workflows for reuse

Keep workflows you run often in one of two places:

| Location | Use it for |
| --- | --- |
| `.dfl/workflows/` in your project | Tasks specific to this repository, such as adding a CLI flag or running its release checks. |
| `~/.dfl/workflows/` in your home directory | Personal workflows you want to use across projects, such as reviewing a Git diff. |

Move `feature.dfl` from the [worked example](#example-add-a-cli-command-test-it-and-review-the-diff)
into your project’s workflow directory and open the picker:

```sh
mkdir -p .dfl/workflows
mv feature.dfl .dfl/workflows/
dfl run
```

Run `dfl run` **without a filename** from the project root. Press `/` to
search by name, description, file, author or parameter. Use ↑/↓
to select a workflow and Enter to confirm. Esc clears the search or closes
the picker. Simple terminals use a numbered list. DFL lists local workflows
first, then personal ones. Add `:name` and `:description` to the workflow header to make
it easy to recognize in the list.

The [picker](docs/runtime.md#interactive-workflow-picker) looks directly in
those two directories, not in subdirectories. The local search starts where
you launch `dfl`, not at `--workspace`. For scripts or CI, skip the picker
and pass the path directly: `dfl run .dfl/workflows/feature.dfl`.

## Interrupt, resume or inspect a run

These controls work for foreground text `run` and `resume` commands on macOS
and Linux (64-bit x86 and Arm, glibc or musl on Linux). Both stdin and stdout
must be terminals and `TERM` must not be `dumb`.

- The header shows **[1] Tree**, **[2] Graph** and **[3] Result**; **▶** marks
  the active tab. Press a number to select a tab. **Tab** cycles forward and
  **Shift+Tab** cycles backward. Result shows available output before the
  workflow finishes. Use **↑/↓** to select a step, **Enter** for details,
  **Space** to fold, and **f** to follow active work. Activity scrolls
  automatically. Result and Details open at the end and follow new output.
  Press **↑** to read earlier lines, or scroll back to the end with **↓** to
  resume following. **Esc** closes Details without switching tabs.
  Details shows compact tool calls, including in read-only sessions. Press
  **l** to expand the log with arguments and results or to collapse it again.
- **Ctrl+C** interrupts the run and keeps the current view open. Press **r**
  to resume from the journal. DFL skips completed steps and restarts the
  interrupted step. Check for partial changes before you retry.
- To start over, press **Ctrl+R** after interruption or **r** after success
  or failure. Review the inputs. **Ctrl+U** clears a field. Press **Enter** to
  advance, then **Enter** on the confirmation screen to start a **new run**.
  **Esc** cancels.
- Press **q** to exit (code 0, 1 or 130 for success, failure or interruption).
  The terminal keeps a `dfl resume` command to continue unfinished work or
  reopen a completed run read-only.
- Use `--verbose` for streaming text without a result screen.

The terminal title shows the workflow filename without its extension, for example
`dfl - research`. The dashboard adds `[completed]`, `[failed]` or
`[interrupted]` to the title. A status line above the statistics shows the
outcome. A green dot marks an unread Result. Press **3** to view it.

Run `dfl resume` in the same workspace to find a session. Press **/** to search
by workflow filename, input name or value, or run ID. Select with **↑** or **↓**,
press **Enter** to open, or **Esc** to cancel. If you know the ID, use
`dfl resume <run_id>`. Completed runs open read-only in **Tree** with recorded
steps and Activity. **Enter** opens the selected step’s history. Press **3**
for the summary and saved outputs, not a transcript. Press **q** or **Ctrl+C**
to close.

For automation, use `--output jsonl`. Noninteractive [resume](docs/runtime.md#dfl-resume)
requires an ID and rejects completed runs. Dry runs and `dfl exec` do not
create resumable sessions. Keep loaded libraries and resources unchanged:
`resume` checks their contents and canonical paths before restarting work.

## You don't have to write DFL yourself

With the [DFL skill](.agents/skills/dfl/) installed, ask your coding agent to
create a workflow for your repository. For example, in Pi:

```text
/skill:dfl Write a workflow for this Rust repository that takes a bug report
as a parameter. Have one agent reproduce the bug with a regression test and
another fix it. Run cargo test after each fix. Give the developer the test
log and a separate reviewer's feedback. Stop after three attempts. Do not
commit changes. Save it as fix-bug.dfl. Run dfl fmt, then dfl check. Do not
run the workflow.
```

## What to try next

| If you want to… | Start here |
| --- | --- |
| Get a project introduction from README.md | [First agent call](examples/hello.dfl) |
| Check a pull request draft with a shared reviewer | [Nested imports](examples/include.dfl) |
| Pass inputs and reuse answers | [Parameters](examples/params.dfl) · [Agent outputs](examples/agent-output.dfl) |
| Run a command and use its output | [Shell steps](examples/bash.dfl) |
| Run independent tasks together | [Parallel branches](examples/parallel.dfl) |
| Repeat work until a reviewer approves it | [Feature with review](examples/feature-with-review.dfl) |
| Call another workflow | [Parent and child workflows](examples/run-file.dfl) |

Browse the [example guide](examples/README.md) for commands, inputs and results. Read a workflow before running it: shell
commands and agents can change files. A separate workspace is not a sandbox.

## Development

Run `dfl test` from this checkout to test both project workflows with mocks
and fixtures. Run `(cd examples/tests && dfl test)` for the example project.

- [Check documentation copies](.dfl/workflows/check-docs.dfl): `dfl exec .dfl/workflows/check-docs.dfl` compares both skill references with `docs/` without an agent.
- [Review staged changes](.dfl/workflows/review-staged.dfl): `dfl exec .dfl/workflows/review-staged.dfl` sends the staged Git diff to an agent. Check the patch for secrets first.

Run `make` at the repository root to list the targets. Use `make verify` to check
formatting, run Clippy and run the test suite. The tests check that the CLI,
authoring skill and VS Code extension share the version in `Cargo.toml`.
After editing the language or runtime reference in `docs/`, run `make sync-docs`
before verification. It
overwrites the two bundled skill copies. See [AGENTS.md](AGENTS.md#development-rules)
for installation overrides and the equivalent Cargo commands.

### Test the feature workflow without an LLM

From the repository root, run:

```bash
cargo test feature_workflow
```

`feature_workflow` filters Rust tests by name. Look for `2 passed; 0 failed`
in the `tests/program.rs` results. You need Cargo and Bash, but not Pi, Codex
or an API key.

The tests run the actual [feature workflow](examples/workflows/implement-feature.dfl)
with `dfl exec` in a temporary workspace. A local script replaces the agents
through `--agent-command`. The workflow runs its Bash steps with a test command
that returns a preset exit status.

- **Success and retries:** The check must pass and the reviewer must return
  `APPROVED` on the same attempt. The tests cover immediate success, success
  on the third attempt and failure after three `REVISE` verdicts.
- **Review errors:** `BLOCKED`, an unknown verdict or a missing `review.md`
  stops the workflow. An earlier approval cannot replace a missing review.

Both tests check the order of calls and the number of attempts. To add a case,
pass one `(check_exit_code, review_verdict)` pair per attempt to
`run_feature_workflow` in [tests/program.rs](tests/program.rs). For example,
`&[(1, "APPROVED"), (0, "APPROVED")]` expects a retry because the first check
failed. Use `"MISSING"` to make the script skip writing `review.md`.

## Guides and references

- [Language reference](docs/language.md) — syntax and examples for each form.
- [Runtime reference](docs/runtime.md) — CLI, configuration, [adapter differences](docs/runtime.md#agent-options-by-adapter), logs and [resuming a run](docs/runtime.md#dfl-resume).
- [Installation guide for AI agents](AI_INSTALL.md) — install DFL and configure the selected CLI.
- [DFL authoring skill](.agents/skills/dfl/SKILL.md) — instructions for generating and checking workflows.
- [Editor support](editors/) — [VS Code](editors/vscode/README.md), [Neovim](editors/nvim/) and [Emacs](editors/emacs/).

[MIT license](LICENSE)
