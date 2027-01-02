---
name: dfl
description: "Write, edit, validate, and review DFL (Dark Factory Language) workflow files and init.dfl configs using the dfl CLI. Use when creating, changing, debugging, or reviewing .dfl files or turning a plain-language process description into a DFL workflow."
compatibility: "Requires the dfl CLI (an installed dfl binary or `cargo run --` in the DFL repository) for formatting and validation."
metadata:
  version: "0.10.0"
---

# Author and check DFL files

Read [the authoring checklist](references/authoring.md) and
[the language reference](references/language.md) first. Use the checklist
for adapter differences and validation limits. Consult the bundled
[runtime reference](references/runtime.md) for CLI flags, configuration,
logs, adapter behavior and recovery. No repository checkout is required.

## Choose the task

- **Review or diagnose:** Do not edit files. Check each target and report
  the actual result, warnings and authoring issues. Stop unless the user
  also requested changes.
- **Write or edit a workflow:** Write the file directly. DFL has no
  `generate` form or runtime authoring agent. Start with one workflow per
  file, declare inputs, and add only the steps the task needs. Share agents and specs
  with [libraries](references/language.md#libraries-and-include), not `run-file`.
  Use `(include (qa #"lib/agents.dfl"))` for names like `qa.reviewer`.
  Use `#"rules.md"` for static agent text and bundled resources. Locators
  differ: `"path"` resolves from the program workspace, `#"path"` resolves
  relative to the declaring file and is confined to its source root, and
  `(artifact "path")` resolves in the current run's artifacts. Use `shell` for
  inline `bash -c` commands, `run-script` to execute a script file (with
  optional `:interpreter` and `:args`), and `:hidden #t` only to omit a
  workflow from the launch picker. Omit `:isolate` unless the workflow
  requires a private Git snapshot (`#t`) or direct execution (`#f`). Child
  workflows must accept the inherited mode. `exec` is direct only.
- **Launch by name:** `dfl run NAME` uses the filename without `.dfl`, not
  `:name`. Pin the intended copy with `--scope project` or `--scope user`.
  Use an explicit path to run the exact file you edited.
- **Test a workflow:** Write a separate [test suite](references/language.md#test-suites).
  Use `dfl test` for project suites, `--scope user` for user suites or
  `--scope all` for both. No suites is not an error.
  After `fmt` and `check`, run `dfl test FILE` with mocked agents, gates,
  shell commands and scripts. Target a named call with `mock-run` or replace a
  child with `mock-file`. Tests use no adapters or startup config. Ordinary runs
  skip `:integration #t` cases. Use `--integration` only when authorized to run
  trusted commands: `real-shell` and `real-script` execute outside a sandbox.
- **Configure DFL:** Read the existing `init.dfl` first. Preserve unrelated
  settings and comments. Use `(set :adapter "pi")` or `(set :adapter "codex")`
  to select a built-in adapter. Put commands, flags and model profiles in
  config-only `adapter` sections. Do not invent model IDs. Each `:models`
  list requires `fast` and `smart`. Offer `worker` for everyday coding and
  confirm model IDs and thinking levels before saving. `default` is an optional profile, not
  an automatic selection. Agents without `:model` inherit the `:agent-vars`
  model. Omit both model settings to let Pi or Codex choose the model.
  Set [interactive notifications](references/runtime.md#interactive-notifications)
  only in `init.dfl`: `(set :notifications auto :bell #t)` are
  the defaults. Use `(set :notifications off :bell #f)` to disable both.
  Select [run isolation](references/runtime.md#run-isolation)
  with `dfl run --isolate` or `(set :isolate #t)` in `init.dfl`. CLI mode
  overrides config; without either, `run` follows the workflow requirement.
  A conflict fails before execution. For manual review, add `--no-auto-apply`.
  Publication is operator-only; never put `:auto-apply` in a workflow.
  `--auto-apply` or `(set :auto-apply #t)` enables isolation and publishes
  after success. Use `dfl diff ID` to inspect all edits since launch. Each run
  can publish only once. Ask before enabling automatic publication, applying
  or discarding changes. A `conflicted` publication means all
  changes reached the original worktree despite a nonzero exit. Do not retry
  or resume. [Resolve conflicts in Git](references/runtime.md#resolve-a-published-conflict)
  only with the operator's approval.

Example `summary.dfl` for either built-in adapter:

```scheme
(dfl 1 :params ((prompt :description "Text to summarize")))
(agent writer
  :instructions "Preserve the source meaning."
  :restrictions "Do not add unsupported claims.")
(run writer """
  Summarize the following text in one sentence:
  {{prompt}}
  """)
(return (output "writer"))
```

Before you write a workflow, separate the role from the assignment:

- **Agent:** Put reusable methods and quality criteria in `:instructions`.
  Use `:restrictions` for what to avoid. Either can stand alone. Neither
  enforces permissions. A name alone does not define a role.
  For implementation and tests, prefer `:model worker` when that profile
  exists for all intended adapters. Otherwise omit `:model` unless the
  workflow calls for a specific configured profile.
- **Run:** Give the current task, inputs, destination and any output format that
  later steps check. Keep placeholders here, not in `:instructions` or
  `:restrictions`. Declare file dependencies with `:reads` and `:writes`.
- For human decisions, use a [gate](references/language.md#gate) in a
  resumable workflow. In foreground terminal text mode, `dfl gate` opens the
  **Pending gates** inbox. `dfl run`, `dfl resume` and `dfl gate ID` open
  [full-screen review](references/runtime.md#dfl-gate). For automation, use
  `--output jsonl`. On exit `3`, inspect `dfl gate ID --output jsonl` and
  present the materials and available actions. Never infer approval. Relay
  only the user's explicit decision with `--request RID` for the reviewed
  request. Approval continues execution; it does not itself publish edits.
  Rejection ends the run (exit `4`) without undoing edits. Never use
  `dfl apply ID` to answer a gate: publishing partial edits prevents resume.
- For [gate choices](references/language.md#gate-choices), offer inline IDs
  and labels or a JSON file with `:choices`. Enable `:multiple #t` for several
  answers and `:custom #t` for Other or text alone. Branch with
  `(selected? "checks" "unit")`, not a substring test. Relay explicit choices
  with `approve --select unit` or `--custom TEXT`, not an approval comment.
  Test with `(mock-gate checks :decision approve :select (unit))`.
- For Markdown or JSON, declare a [spec](references/language.md#document-contracts)
  and bind it on each relevant call. For example, use
  `(spec review :format json :schema #"schemas/review.schema.json")` with
  `:writes ((file "review.json" :spec review))`. For short schemas, `:schema` also
  accepts literal JSON in an ordinary or block string. Use the [supported subset](references/language.md#json-schemas);
  DFL appends the literal schema to the task. Use `(validate review "review.json")`
  for a standalone check. `dfl check` checks schemas, not documents. A dry run
  checks reached inputs and validations but skips producers.
- Prefer [block strings](references/language.md#block-strings) for multiline
  prompts. Keep the closing `"""` aligned with the body text. Extra indentation
  and line breaks stay in the value. Backslashes are literal.
- Repeat steps with [for-in](references/language.md#for-in):
  `(for-in task ("A" "B") :parallel 2 (run worker "Check {{task}}"))`.
  A string source such as `(output "plan")` must be a JSON array of strings.
  Keep `task` local, not in `:params`. Omit `:parallel` for sequential work,
  especially gates or steps that depend on the preceding iteration. Outputs
  are not collected into a list. A dry run skips unresolved output sources.
- Reuse one agent when only the assignment changes. Use `(run brief writer "...")`
  to save a separate answer as `brief`.

## Configure unattended Codex runs

Ask whether the user wants full access before changing permissions. Explain
that `--yolo` disables approvals and sandboxing for every Codex agent using
this config. DFL `--isolate` does not protect the host. Only with explicit
consent, merge `"--yolo"` into `:flags` in the `init.dfl` Codex section,
never into workflow `:codex-flags`. Preserve the selected adapter and models.

## Format and check the result

Use `dfl help <command>` to check the installed CLI options.
Use `dfl version` to identify the installed CLI. For setup issues, run
[`dfl doctor`](references/runtime.md#dfl-doctor) without a workflow file.

Use `dfl` or substitute `cargo run --` from the DFL repository root.

1. **After writing or editing**, run `dfl fmt FILE...` on all changed workflows,
   test suites and configs, including child files and libraries. **For review only**, use
   `dfl fmt --check FILE...` instead. Do not rewrite files during review.
   All modes use the startup config (`:format-width`, default 80). To skip
   settings even with `--config`, specify a positive integer with `--width`.
2. **Then run `dfl check` for each file.** Formatting does not validate it.
   `check` follows includes and static resource locators and validates
   resource-located `run-file` children, but does not open workspace- or
   artifact-located children. Check the intended adapter and config. For a
   portable workflow, check both selections. Replace the example paths with
   actual files.

   ```sh
   dfl check init.dfl --config init.dfl
   dfl check summary.dfl --config init.dfl --adapter pi
   dfl check summary.dfl --config init.dfl --adapter codex
   dfl info summary.dfl
   dfl view summary.dfl --output tree  # Print once without entering the viewer.
   dfl view summary.dfl --output json  # Inspect structure without running steps.
   ```

3. For edits, fix errors and repeat `fmt` then `check` until `check` reports `ok`
   or `✓`. If validation is blocked, report why. A successful check does
   not verify skill files, workspace/artifact child workflows or effective
   agent arguments.
4. When needed, preview the workflow in a temporary directory with the
   necessary inputs. For example:

   ```sh
   dfl run summary.dfl --config init.dfl --adapter codex --dry-run \
     --workspace "$(mktemp -d)" --prompt "The build passed."
   ```

   Substitute `--adapter pi` for Pi. Inspect `codex argv` or `pi argv`,
   resolved skills, model and thinking. Codex requires `app-server --stdio`;
   its argv omits thread settings. Dry-run creates directories but
   does not run agents, shell commands or scripts. Do not launch a real workflow
   just to validate it. For requested unattended runs, supply the file and
   `--output jsonl` to avoid terminal prompts. Noninteractive `resume` needs
   an unfinished run ID. See [interactive sessions](references/runtime.md#interactive-sessions)
   for the session picker, run controls and completed results. Press `[q]` to
   close the dashboard after execution. `[2]` opens Result without starting work.
   The header shows `[1] Workflow`, `[2] Result`, `[3] Changes` and `[4] Artifacts`.
   In Workflow, `[v]` switches between Tree and Graph. The view, selected step
   and follow setting persist across tabs.
   `[Tab]` cycles forward and `[Shift+Tab]` backward. In [Changes](references/runtime.md#changes-tab),
   use `[↑/↓]` to preview a file and `[Enter]` to open its diff full screen.
   With `:diff-command` configured in `init.dfl`, `[o]` opens fresh copies of
   only the selected file in a GUI viewer, including at gates. DFL never waits
   for the viewer or writes edits back.
   In the other tabs, `[Enter]` opens Details. Press `[l]` to toggle the log.
   `[Esc]` closes Details. `[Ctrl+C]` interrupts work. Press `[r]` to resume
   after interruption or retry after failure. `[Ctrl+R]` opens the rerun menu
   in either case. After success, `[r]` opens that menu. Confirm with `[Enter]`.
   Resume, gate and Retry reuse [saved workflow sources](references/runtime.md#source-snapshots)
   in direct and isolated runs. Keep secrets outside `.dfl/workflows/`: DFL
   saves the whole workflow tree. Choose Rerun to load edits. Workspace and
   artifact scripts remain live. Older journals still check original sources.
   Letter commands accept either case on English and Russian layouts. Input
   fields preserve typed text. Ctrl shortcuts depend on the terminal sending
   the corresponding control code.
5. Report changed paths, which checks ran, their outcomes and any remaining
   warnings or runtime assumptions. Distinguish static checks from previews
   and real runs.
