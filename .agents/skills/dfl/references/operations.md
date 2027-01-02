# Launch or resume when requested

Confirm the target, inputs, execution mode and effective publication policy.
For manual review use `--isolate --no-auto-apply` when compatible. Do not
silently enable automatic publication or change the workflow's requirements.
Use an explicit file and `--output jsonl` for unattended `run`. Keep the
run ID and workspace. On exit 3 follow the [gate procedure](authoring.md#ask-for-an-external-decision),
including request IDs, choices and refresh after edits. Never infer approval.
See [diagnosis](debugging.md) before proposing a retry.

## Select and inspect the workflow

- For static analysis, `dfl view brief.dfl --output json` exports one document.
  Match `step_id` with agent, shell and script events in JSONL. See the [schema](runtime.md#workflow-json-schema).
- `dfl run brief --scope project` selects `<cwd>/.dfl/workflows/brief.dfl`;
  `--scope user` selects `~/.dfl/workflows/brief.dfl`. Use the filename stem,
  not `:name`. `--workspace` changes the execution base, not the lookup root.
  Without a scope, two matches require a terminal choice or fail in scripts.
  Pass required inputs explicitly, just as for a file path.
- For scripts, `dfl run brief.dfl --param topic=DFL --output jsonl` emits
  one event per stdout line. Interactive `dfl run` without a target lists
  workflows from `<cwd>/.dfl/workflows` and `~/.dfl/workflows` on stderr.
  It requires terminal stdin and stderr. Select with arrows and Enter
  (numbered input in the simple fallback), then supply missing parameters.
- `dfl exec <file.dfl> [launch flags]` runs a workflow as a script: stdout
  contains only the root `return` value (or nothing when no value is
  returned), ordinary console output is suppressed, logs and artifacts are
  still written, and no resumable journal is created. `--output`,
  `--verbose`, and `--dry-run` are rejected; external `:agent-command` stdout
  is routed to stderr.

## Timeouts and interactive controls

- `init.dfl` may set `:agent-timeout` and `:bash-timeout` as positive integer
  durations with a lowercase `s`, `m`, or `h` suffix (for example `"30m"`);
  defaults are 30 minutes for agents and 5 minutes for shells and scripts,
  with no CLI/env override. `:bash-timeout` keeps its legacy name and applies
  to both `shell` and `run-script`. A `shell` or `run-script` statement may
  override the global timeout with `:timeout "<duration>"` (same syntax;
  `:timeout` is validated by `dfl check`). Unhandled timeouts fail the run.
  Execution exits with code 0 on success, 1 on failure, 3 while waiting for
  a gate, 4 on rejection or 130 on interruption.
- [Notifications](runtime.md#interactive-notifications) are for interactive
  foreground `run`, `gate` and `resume` only. In `init.dfl`, use an unquoted
  symbol for `:notifications` (`auto`, `native`, `terminal` or `off`) and a
  boolean for `:bell`. Defaults: `auto` and `#t`. In Orca, `auto` delegates
  both messages and sound. Otherwise `off` still allows the terminal bell;
  use `:bell #f` to suppress it. Resume reuses both saved settings. Do not
  add CLI flags or workflow keys for either setting.
- On supported macOS and Linux systems, [interactive sessions](runtime.md#interactive-sessions)
  require foreground text `run` or `resume`, terminal stdin and stdout, and
  `TERM` other than `dumb`. Dry runs and JSONL have no session controls.
  `--verbose` streams execution without a result screen. The dashboard shows
  `[1] Workflow`, `[2] Result`, `[3] Changes` and `[4] Artifacts`.
  In Workflow, `[v]` switches between Tree and Graph. The view, selected step
  and follow setting persist across tabs.
  Press a number to select a tab. `[Tab]` cycles forward and `[Shift+Tab]` backward.
  Letter commands accept either case on English and Russian layouts. In search,
  comments and rerun inputs, DFL preserves typed text. Ctrl shortcuts depend
  on the terminal sending the corresponding control code.
  In [Changes](runtime.md#changes-tab), use `[↑/↓]` to browse files changed
  since launch in either execution mode.
  `[Enter]` on a file opens its diff full screen. `[Esc]` returns to the list.
  To enable `[o] Open external` in either view on the dashboard and at gates,
  configure a GUI file comparison tool in `init.dfl` only. Example for macOS:
  `(set :diff-command ("opendiff" "{{before}}" "{{after}}"))`.
  Both placeholders must be standalone arguments. There is no default or shell.
  Each press opens fresh snapshots of the selected file only, with an empty
  file for a missing side. DFL never waits for the viewer or writes edits back.
  Each export removes private snapshots older than 24 hours.
  After an isolated run stops, Apply and Discard affect the whole run, not
  just the selected file. History stays read-only.
  In the other tabs, `[Enter]` opens Details at the end.
  The log starts collapsed. Press `[l]` to expand or collapse it.
  Scroll up to read older lines or back to the end to resume following. `[Esc]`
  closes Details. A dot marks unread results. `[Ctrl+C]` interrupts work.
  Press `[r]` to resume after interruption or retry after failure. To rerun,
  press `[Ctrl+R]` in either case or `[r]` after success. Confirm a new run
  with `[Enter]`. Press `[q]` to exit the dashboard.
- In an interactive session, [`dfl resume`](runtime.md#dfl-resume) without an
  ID opens the session picker. Opening a completed run by ID or from the picker
  starts in read-only Workflow (Tree) with recorded steps and Activity. Press
  `[2]` for the summary and saved outputs. Nothing runs; retry and rerun are
  unavailable. Outside interactive sessions, `resume` requires an ID and
  rejects completed runs.

## Isolation, publication and recovery

- The default [execution mode](runtime.md#run-isolation) is **unspecified**,
  not explicitly direct. Automatic publication defaults to off.
  Only workflows can require a mode in the header: `(dfl 1 :isolate #t)`
  requires a private snapshot; `:isolate #f` requires direct execution.
  Omit the key to allow either. CLI mode overrides config. If neither selects
  a mode, `run` follows the root requirement or defaults to direct execution.
  Conflicts fail before execution. Each `run-file` child inherits the mode
  and must accept it when loaded. `exec` cannot run an isolation-only workflow.
  Keep `:auto-apply` out of workflow headers.
- Use `dfl run --isolate` for a private Git snapshot or `--no-isolate` to
  work in place. `--isolate` retains the configured publication policy.
  `--auto-apply` or `(set :auto-apply #t)` implies isolation and publishes
  after success. `--no-auto-apply` disables automatic publication without
  selecting a mode or removing configured isolation. `--no-isolate` disables
  both. If configuration enables isolation, `exec` needs explicit
  `--no-isolate`. Isolation is not a sandbox.
  Inspect the workspace with `dfl workspace ID` and edits with `dfl diff ID`.
  Resume remembers the publication policy, including explicit overrides.
  If automatic publication fails, execution is complete. Retry `dfl apply ID`
  only if publication is still
  `pending` and the cause has been addressed.
- Manual or automatic apply merges the isolated result with the current
  worktree on the original branch, using the launch snapshot as the base.
  Clean merges leave the Git index untouched. A run can publish only once.
  If publication is `conflicted`, all changes were published despite a nonzero
  exit. Ask before
  [resolving unmerged paths in Git](runtime.md#resolve-a-published-conflict).
  Even after `git add` or `git rm`, the status stays `conflicted`; do not
  retry publication or resume.
- In the foreground dashboard or exit warning, `[p]` (з) opens **Apply to
  workspace**. `dfl discard ID` removes the private workspace, prevents resume
  and leaves published edits in place. Only [publish or discard](runtime.md#recover-or-publish-isolated-work)
  on request.
- `dfl resume <run_id>` resumes an interrupted/failed real run from
  `.dfl/runs/<run_id>/journal.jsonl` without taking workflow or parameter
  flags; completed statements (including branches, loop iterations, and
  `run-file`, `shell` and `run-script` steps) are skipped and the interrupted
  step runs again. Direct and isolated runs save the root workflow and all
  static dependencies recursively at startup, including resource scripts and
  children. Workspace and artifact `run-file` children and their dependencies
  are saved on first load. Resume, gate and Retry reuse the
  [saved sources](runtime.md#source-snapshots); Rerun reads current sources.
  Launches under `.dfl/workflows/` capture the whole workflow directory,
  including Git-ignored files. Keep secrets elsewhere. For standalone workflows,
  put resource scripts and their helpers in a dedicated subdirectory.
  Older journals still check the originals. Steps should tolerate being re-run
  because workspace/artifacts files are not rolled back. Dry-runs are not
  resumable. Full CLI/journal details are in
  [the runtime reference](runtime.md#dfl-resume).
