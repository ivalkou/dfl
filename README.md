# DFL — Dark Factory Language

DFL lets you put a development workflow in a file and run it from the terminal.
Agents edit and review code. Shell commands run your checks. You decide which
results count as success, what to retry and when to stop.

See the [changelog](CHANGELOG.md) for release notes.

## Philosophy

DFL is deliberately small. It is a language for describing agent workflows, not a
general-purpose programming language.

Agents do the reasoning. Shell commands do the computation. DFL defines the order
of work, the conditions for success and what happens when something fails.

The goal is not to express everything in DFL. The goal is to make the workflow
easy to read, verify and change.

## Example: implement a CLI flag, test it and review the diff

Suppose you want to add `dfl help` to this Rust project. A coding agent
changes the CLI and adds a regression test. DFL runs `cargo test` and gives a
second agent the test log and the diff. **A reviewer cannot approve a failing
build.** Both checks must pass within three attempts.

Save this as `feature.dfl` in the root of a clean DFL checkout:

```scheme
;; Set a default task so the workflow also runs without command-line parameters.
(dfl 1
  :params ((task :default "Make dfl help print the same text as dfl --help and exit 0.")))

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
(until (and (equal? (output "tests") "PASS")
            (equal? (output "reviewer") "APPROVED"))
  :max 3
  :on-limit (fail "Tests or review still failing. Inspect the working tree and test log.")

  ;; 1. Implement the feature or address the previous review.
  (run developer """
    {{task}}
    Add an integration test.
    On retries:
      - Fix the failures in tests.log.
      - Address this review: {{output?:reviewer}}
    """
    :reads ("Cargo.toml" "src/main.rs" "tests/program.rs" (optional (artifact "tests.log")))
    :writes ("src/main.rs" "tests/program.rs"))

  ;; 2. Capture the patch against HEAD, including changes from earlier attempts.
  (bash "git diff HEAD -- src/main.rs tests/program.rs > \"$DFL_ARTIFACTS_DIR/changes.diff\"")

  ;; 3. Keep the full log as a file. Return PASS or FAIL so a failed test
  ;;    triggers another iteration instead of aborting the workflow.
  (bash tests """
    if cargo test > "$DFL_ARTIFACTS_DIR/tests.log" 2>&1; then
      echo PASS
    else
      echo FAIL
    fi
    """
    :timeout "5m")

  ;; 4. Review this attempt. Feedback goes back to the developer on the next pass.
  (run reviewer """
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
dfl run feature.dfl --adapter pi
git diff HEAD
```

Use `--adapter codex` instead for Codex. **Only Pi enforces the tool lists.**
The `default` and `smart` profiles come from [your configuration](examples/init.dfl).
Without a model list, DFL warns and uses the CLI's default model.

## Format workflows, libraries and configuration files

[`dfl fmt`](docs/runtime.md#dfl-fmt) formats files in place without running
steps. It uses two spaces per level and targets 80 columns by default.
It keeps comments and string values and sorts items inside each `include`.
Use `dfl check` separately to validate each file and its imports.

```sh
dfl fmt feature.dfl init.dfl          # Edit both files
dfl fmt --check feature.dfl init.dfl  # Fail if either needs formatting
dfl fmt --stdout feature.dfl          # Preview one file
dfl fmt --stdin < feature.dfl         # Read stdin and write stdout
```

To target 100 columns, add `(set :format-width 100)` to `init.dfl`. All modes
use the startup config unless you specify a positive integer with `--width`.
For example, `dfl fmt --width 100 feature.dfl` skips settings even if you
supply `--config`. Editor rulers are independent.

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
(run writer "Summarize notes.md."
  :reads ("notes.md")
  :writes ((file "summary.md" :spec summary))
  :retries 1)
```

To check an existing file without a model, replace the agent and call with
`(validate summary "summary.md")`. DFL checks the title, sections and items,
not the accuracy of the summary. `dfl check` checks the workflow, not the file.
See the [shared review contracts](examples/README.md#check-a-review).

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

## Ready-to-run developer workflows

[Install the starter files](#installation), then run `dfl run` in your project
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

## Save workflows for reuse

Keep workflows you run often in one of two places:

| Location | Use it for |
| --- | --- |
| `.dfl/workflows/` in your project | Tasks specific to this repository, such as adding a CLI flag or running its release checks. |
| `~/.dfl/workflows/` in your home directory | Personal workflows you want to use across projects, such as reviewing a Git diff. |

For example, save the workflow above in your project and open the picker:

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

## Pause, retry or inspect a run

These controls work for foreground text `run` and `resume` commands on macOS
and Linux (64-bit x86 and Arm, glibc or musl on Linux). Both stdin and stdout
must be terminals and `TERM` must not be `dumb`.

- Press **Esc** to stop active work and keep the session open. Press **Enter**
  after a pause to resume from the journal. The interrupted step
  starts over, so check for partial changes before you retry.
- Press **Ctrl+C** while running or paused to stop and exit with code 130.
- Execution exits automatically on success (`0`) or failure (`1`). Use
  `dfl resume <run_id>` to retry a failed run.

The terminal title shows the workflow filename without its extension, for example
`dfl - research`. Pausing adds `[paused]`. Steps and prompts stay out of the title.

Run `dfl resume` in the same workspace to find a session. Press **/** to search
by workflow filename, input name or value, or run ID. Select with **↑** or **↓**,
press **Enter** to open, or **Esc** to cancel. If you know the ID, use
`dfl resume <run_id>`. Completed runs open read-only with a summary and saved
outputs, not a transcript. Press **Ctrl+C** to close the read-only view.

For automation, use `--output jsonl`. Noninteractive [resume](docs/runtime.md#dfl-resume)
requires an ID and rejects completed runs. Dry runs and `dfl exec` do not
create resumable sessions. Keep loaded libraries and resources unchanged:
`resume` checks their contents and canonical paths before restarting work.

## Requirements

- Install and sign in to at least one supported agent CLI:
  [Pi](https://pi.dev/) or [Codex](https://developers.openai.com/codex/).
  You only need the one you plan to use.
- Install Rust and Cargo to build DFL from source.
- The example above also needs Git and Bash.

## Installation

### Ask your agent to install and configure DFL

Copy this prompt into your agent's chat. It links to the
[installation guide](AI_INSTALL.md) and asks for the authoring skill too.

```text
Install and configure DFL for me. Follow the instructions at:
https://github.com/ivalkou/dfl/blob/master/AI_INSTALL.md
Check which agent CLIs I have installed. Ask which one to use if both are
available. Preserve my existing settings. Install the DFL skill with all its
references. Install examples/workflows/ including lib/patch.dfl under
~/.dfl/workflows/ without overwriting existing files. Check each copy and preview the setup with a dry
run. Do not start a paid model run.
```

### Install manually

```sh
git clone https://github.com/ivalkou/dfl.git
cd dfl
cargo install --path . --root "$HOME/.local"
export PATH="$HOME/.local/bin:$PATH"
dfl version
dfl run examples/hello.dfl --dry-run
# First installation only. Keep the shared library beside the workflows.
mkdir -p "$HOME/.dfl"
if [ ! -e "$HOME/.dfl/workflows" ] && [ ! -L "$HOME/.dfl/workflows" ]; then
  cp -R examples/workflows "$HOME/.dfl/workflows"
fi
```

If the directory already exists, [compare and install individual files](AI_INSTALL.md#install-the-starter-workflows).
From the root of any project, run `dfl run` to
choose a [starter workflow](#ready-to-run-developer-workflows).

The preview makes no model requests. No config file is required. Pi is the
default. To choose another default, see [adapter configuration](docs/runtime.md#configuration-initdfl).

To install the skill manually, copy the entire `.agents/skills/dfl/` directory
to `~/.agents/skills/dfl/`. Keep `SKILL.md` and `references/` together.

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

## Guides and references

- [Language reference](docs/language.md) — syntax and examples for each form.
- [Runtime reference](docs/runtime.md) — CLI, configuration, [adapter differences](docs/runtime.md#agent-options-by-adapter), logs and [resuming a run](docs/runtime.md#dfl-resume).
- [Installation guide for AI agents](AI_INSTALL.md) — install DFL and configure the selected CLI.
- [DFL authoring skill](.agents/skills/dfl/SKILL.md) — instructions for generating and checking workflows.
- [Editor support](editors/) — [VS Code](editors/vscode/README.md), [Neovim](editors/nvim/) and [Emacs](editors/emacs/).

[MIT license](LICENSE)
