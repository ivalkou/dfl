# Run and inspect workflows

[DFL](../README.md) · [Language reference](language.md) · [Runtime reference](runtime.md)

[Starters](#ready-to-run-developer-workflows) · [Preview](#preview-a-workflow) · [Save workflows](#save-workflows-for-reuse) · [Controls and recovery](#interrupt-resume-or-inspect-a-run)

## Ready-to-run developer workflows

[Install the starter files](installation.md#install-starter-workflows-optional), then run `dfl run` in your project
root. Select a workflow with `[↑/↓]`, press `[Enter]` and answer the prompts.
Use `dfl run --adapter codex` if you want Codex instead of Pi.

| Workflow | What to provide | What it does |
| --- | --- | --- |
| [Research a codebase](../examples/workflows/research.dfl) | A question, e.g. “Where does the CLI resolve model profiles?” | Trace the implementation and check tests and docs in parallel, then reconcile the evidence. |
| [Implement a feature](../examples/workflows/implement-feature.dfl) | Acceptance criteria and a check command | Repeat the entire cycle up to three times: research → plan → implement → test → review. |
| [Investigate and fix a bug](../examples/workflows/fix-bug.dfl) | Describe the symptoms and expected behavior. An extra check command is optional. | Establish the cause before editing, then fix and independently verify the behavior. |
| [Review local changes](../examples/workflows/review-changes.dfl) | A review focus, or press `[Enter]` for the default | Inspect staged and unstaged diffs separately and check relevant new files. No changes are requested. |

For a first run, try **Research a codebase**. The feature and bug workflows
edit your working tree by default. Start on a clean branch or use
`dfl run --isolate --no-auto-apply` to [review changes before applying them](#review-isolated-changes).
**Review local changes** requires direct execution to inspect the original Git
index. If your configuration enables isolation, use `dfl run --no-isolate`.
The workflow skips `.dfl/runs` and the current run's log directory. If you set
`--log-dir` inside the working tree, other files under that log root remain
in scope. With no changes to review, the workflow returns without calling an agent.

Enter only **trusted shell commands** at the check prompt (for example,
`cargo test`). DFL runs the command
with your permissions on every attempt.

For a bug, you can start with a report like “The cart loses its discount when
I go back from checkout. It should keep the discount until I remove the code.”
Press `[Enter]` at the check prompt if you have no command. The investigator can
use code, logs, tests or UI steps. If the cause is unclear, the workflow stops
before editing and records what is missing in `diagnosis.md`.

Agents share notes, plans, check logs and reviews through files in
`.dfl/runs/<run_id>/artifacts/`. A `BLOCKED` review stops the feature workflow
even if the check failed. Otherwise, a failed check or a `REVISE` verdict
starts another round if attempts remain. The agents use the previous patch
summary, check log and review. The bug workflow retries the fix up to
three attempts total. If verification needs unavailable data or manual action,
it stops and records the next steps in `review.md`. Inspect the patch before
committing, even on success.

Both editing workflows require a fresh `review.md` on every reviewer call,
including a retry after interruption. If you use an external agent command,
write the verdict on line one and `Review attempt: ` followed by the exact
value of `DFL_STEP_LOG` on line two. The [attempt log path](runtime.md#attempt-logs)
changes on retry even when `DFL_STEP` stays the same. A missing or mismatched
line stops the workflow before it can accept the verdict or auto-apply edits.

## Preview a workflow

From the DFL checkout, run `dfl view examples/fix.dfl` to see the review loop:

<img src="assets/fix-graph.png" width="416" alt="Graph of fix.dfl: approval returns the developer’s summary. Three rounds without approval end in failure.">

Run `dfl view` to pick a workflow, or supply a file. The preview opens
in **Graph** view. Press `[v]` for **Tree**, `[Enter]` for details, `[Space]`
to fold or unfold a step, and `[Esc]` to quit. The preview shows
both branches of each condition without running commands or agents.

Redirected output defaults to a tree. Use `--output tree`, `--output graph`
or `--output json` to print once and exit, even in a terminal.

```sh
dfl view examples/learn/parallel/agents.dfl
dfl view examples/recipes/review-feature/feature-with-review.dfl --output graph
dfl view examples/learn/parallel/agents.dfl > workflow.txt
```

For scripts, export the [workflow structure](runtime.md#workflow-json-schema)
as one JSON document. Validate it against the [JSON Schema for version 1](../schemas/view-v1.schema.json)
with a Draft 2020-12 validator. The optional `jq` example lists all agent calls, including
those in nested workflows:

```sh
dfl view examples/learn/parallel/agents.dfl --output json > workflow.json
jq '.. | objects | select(.type == "run") | {step_id, agent}' workflow.json
```

Match `step_id` with agent events from `dfl run examples/learn/parallel/agents.dfl --output jsonl`.
The export includes prompts and declared environment values. Treat it as
sensitive source code. See [workflow preview](runtime.md#dfl-view) for
navigation and path rules.

## Save workflows for reuse

Keep workflows you run often in one of two places:

| Location | Use it for |
| --- | --- |
| `.dfl/workflows/` in your project | Tasks specific to this repository, such as adding a CLI flag or running its release checks. |
| `~/.dfl/workflows/` in your home directory | Personal workflows you want to use across projects, such as reviewing a Git diff. |

Move `feature.dfl` from the [worked example](writing.md#example-add-a-cli-command-test-it-and-review-the-diff)
into your project’s workflow directory and open the picker:

```sh
mkdir -p .dfl/workflows
mv feature.dfl .dfl/workflows/
dfl run
```

Run `dfl run` **without a path or name** from the project root. Press `[/]` to
search by name, description, file, author or parameter. Use `[↑/↓]`
to select a workflow and `[Enter]` to confirm. `[Esc]` clears the search or closes
the picker. Simple terminals use a numbered list. DFL lists local workflows
first, then personal ones. Add `:name` and `:description` to the workflow header to make
it easy to recognize in the list.

The [picker](runtime.md#interactive-workflow-picker) looks directly in
those two directories, not in subdirectories. The local search starts where
you launch `dfl`, not at `--workspace`. To skip the picker, use the
[filename without `.dfl`](runtime.md#dfl-run): `dfl run feature`. If both
directories contain `feature.dfl`, DFL asks which copy to use or fails without
a terminal. For scripts or CI, use `dfl run feature --scope project`,
`dfl run feature --scope user` or an explicit path such as
`dfl run .dfl/workflows/feature.dfl`. Pass required inputs with `--param`.

## Review isolated changes

Use `dfl run FILE --isolate --no-auto-apply` in a Git project.
All steps work in one private copy of your current files, including
uncommitted changes. Press `[3]` to open [Changes](runtime.md#changes-tab).
The file list shows all changes since launch, not changes against `HEAD`.
Use `[↑/↓]` to preview a file, `[Enter]` to read its diff full screen
and `[Esc]` to go back. With [`:diff-command`](runtime.md#changes-tab) in
`init.dfl`, press `[o]` in either view to compare the selected file at launch
with its current contents. Each press opens fresh copies in a GUI viewer.
You can exit DFL without closing the viewer. DFL never writes edits back.

![Changes shows the isolated fix to src/lib.rs, replacing addition with subtraction.](assets/changes.png)

After the run stops, press `[p]` (з) on the dashboard or in its exit warning
for **Apply to workspace**. Press `[3]` in the warning to review changes instead.
In **Changes**, press `[d]` to discard the private copy. Apply and discard
affect the whole run, not just the selected file. Press `[Enter]` to confirm
or `[Esc]` to cancel. Reopened history is read-only.

At a [gate](runtime.md#dfl-gate), `[3]` opens a read-only workspace diff.
Scroll with `[↑/↓]` and return with `[Esc]` or `[3]`. `[a]` continues the workflow;
it does not publish edits. If you quit with a gate pending, `dfl apply ID`
publishes partial work and prevents resume without approving the request.

From another terminal, use `dfl workspace ID` to locate the copy or `dfl diff ID`
to watch edits. Replace `ID` with the run ID. After the run stops, you can
also use the following commands:

- **Keep the edits:** After success, review `dfl diff ID`, then run
  `dfl apply ID` on the original branch. DFL merges the isolated edits with
  your current worktree using the launch snapshot as the base. A clean merge
  leaves the Git index untouched. A run can publish only once. To publish
  partial edits after failure or interruption, use the same command instead
  of resuming. You cannot resume afterward.
- **Continue unfinished work:** Before publication, use `dfl resume ID` or
  dashboard Retry. Both skip completed work and keep partial edits in place.
- **Remove the copy:** Use `dfl discard ID`. DFL keeps the logs and leaves
  published edits in place. You can no longer resume or apply.

To publish automatically after success, use `dfl run FILE --auto-apply`.
This enables isolation and uses the same [merge checks](runtime.md#recover-or-publish-isolated-work).
If either kind of apply exits with an error, check publication status:

- **Pending:** DFL has not published the changes. Fix the reported problem,
  then retry `dfl apply ID`, not `dfl resume ID`.
- **Conflicted:** DFL published all changes, including clean merges. Run
  `git status`, resolve each unmerged file and use `git add -- PATH` or
  `git rm -- PATH`. There is no merge commit or `--continue` or `--abort`
  step. [The status remains conflicted](runtime.md#resolve-a-published-conflict)
  after resolution. You cannot retry publication or resume that run.

[Isolation](runtime.md#run-isolation) is not a security
sandbox. Only run trusted commands.

## Interrupt, resume or inspect a run

These controls work for foreground text `run` and `resume` commands on macOS
and Linux (64-bit x86 and Arm, glibc or musl on Linux). Both stdin and stdout
must be terminals and `TERM` must not be `dumb`.

Letter commands work in either case on English and Russian layouts. For
example, `[r]` accepts `r`, `R`, `к` or `К`. DFL preserves text in search,
comment and rerun fields. Ctrl shortcuts depend on the terminal sending the
corresponding control code.

- The header shows **[1] Workflow**, **[2] Result**, **[3] Changes** and **[4] Artifacts**.
  In [Artifacts](runtime.md#artifacts-tab), press `[Enter]` for full-width text or `[e]` to edit.
  **▶** marks the active tab. Press a number to select a tab. `[Tab]` cycles
  forward and `[Shift+Tab]` backward. Workflow starts in Tree. Press `[v]`
  (`v/V` or `м/М`) there to switch between Tree and Graph without changing
  the selected step or follow setting. Both settings and the view persist
  across tabs. Result shows available output before the
  workflow finishes. In Tree and Graph, use `[↑/↓]` to select a step, `[Enter]`
  for details, `[Space]` to fold, and `[f]` to follow active work. Activity scrolls
  automatically. Result and Details open at the end and follow new output.
  Press `[↑]` to read earlier lines, or scroll back to the end with `[↓]` to
  resume following. `[Esc]` closes Details without switching tabs.
  Details shows compact tool calls, including in read-only sessions. Press
  `[l]` to expand the log with arguments and results or to collapse it again.
- `[Ctrl+C]` interrupts the run and keeps the current view open. Press `[r]`
  to resume from the journal. DFL skips completed steps and restarts the
  interrupted step. Check for partial changes before you retry.
- After failure, press `[r]` to retry unfinished work in the same run. DFL
  marks completed steps as `restored`, including successful branches of a
  failed `parallel`. Partial edits remain in place. Retry is unavailable
  after you apply or discard private changes.
- To start over, press `[Ctrl+R]` after interruption or failure, or `[r]`
  after success. Review the inputs. `[Ctrl+U]` clears a field. Press `[Enter]` to
  advance, then `[Enter]` on the confirmation screen to start a **new run**.
  `[Esc]` cancels.
- Press `[q]` to exit (code 0, 1 or 130 for success, failure or interruption).
  The terminal keeps a `dfl resume` command to continue unfinished work or
  reopen a completed run read-only.
- Use `--verbose` for streaming text without a result screen.

The terminal title shows the workflow filename without its extension, for example
`dfl - research`. The dashboard adds `[completed]`, `[failed]` or
`[interrupted]` to the title. A status line above the statistics shows the
outcome. A green dot marks an unread Result. Press `[2]` to view it.

Run `dfl resume` in the same workspace to find a session. Press `[/]` to search
by workflow filename, input name or value, or run ID. Select with `[↑/↓]`,
press `[Enter]` to open, or `[Esc]` to cancel. If you know the ID, use
`dfl resume <run_id>`. Completed runs open read-only in **Workflow** (Tree view)
with recorded steps and Activity. `[Enter]` opens the selected step’s history. Press `[2]`
for the summary and saved outputs, not a transcript. Press `[q]` or `[Ctrl+C]`
to close.

For automation, use `--output jsonl`. Noninteractive [resume](runtime.md#dfl-resume)
requires an ID and rejects completed runs. Dry runs and `dfl exec` do not
create resumable sessions. Resume and Retry use [saved workflow sources](runtime.md#source-snapshots).
To pick up source edits, start a new run or choose Rerun. Keep workspace and
artifact scripts unchanged for resume, and preserve original sources for older
runs without snapshots.
