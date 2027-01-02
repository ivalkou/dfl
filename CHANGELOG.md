# Changelog

See the [versioning policy](#versioning-policy) for release and compatibility rules.

## Unreleased

## 0.11.0 — 2027-01-02

### Breaking changes

- **Publication is final for each run.** `dfl apply ID` and automatic
  publication now use a three-way merge into the current worktree on the
  original branch, with the launch snapshot as the base. Clean merges leave
  the Git index untouched. **A nonzero exit no longer guarantees that nothing
  was published.** If the state is `conflicted` (`apply_conflict`), DFL has
  published all changes. [Resolve unmerged paths in Git](docs/runtime.md#resolve-a-published-conflict);
  do not retry. You cannot resume a conflicted run or reapply a previously
  rolled-back run, even one created before this release. Older isolated runs
  without a recorded repository and branch can only be reviewed or discarded,
  not published manually or automatically.
- **Per-step checkpoints are gone.** Remove `dfl fork`, `dfl rollback`,
  `dfl diff --step` and `dfl diff --applied` from scripts. Event consumers
  should no longer expect checkpoint or rollback events. Use `dfl diff ID` or
  **[3] Changes** to review edits since launch. Use `dfl resume ID` or Retry
  to continue with partial edits, or start a new run for a fresh attempt.
  Manage published changes in Git.
- **Bare names now select workflows.** `dfl run review` looks up `review.dfl`.
  Use `dfl run ./review` for a local extensionless file. Pass `--prompt` only
  once; repeated flags now fail instead of using the last value.
- **Codex requires `app-server --stdio`.** Use a compatible CLI (verified
  with Codex 0.180.0). Update log readers to expect normalized events and
  dry-run consumers to expect static server arguments in argv.
- **Update external reviewers** for the feature and bug-fix starters. Put the
  current attempt's `DFL_STEP_LOG` on [line two of `review.md`](docs/running.md#ready-to-run-developer-workflows).
  Resume no longer accepts approval from an interrupted attempt.
- **Update shortcuts.** Discard moved from `[x]` to `[d]`. Use `[3]` for
  Changes and `[4]` for Artifacts. In interactive `dfl view`, use `[v]`
  instead of `[Tab]` to switch between Tree and Graph.

### Examples, installation and development

- [Bugfix and feature benchmarks](benchmarks/README.md) compare Pi and Codex
  with and without DFL, reporting model IDs, elapsed time, token usage and test results.
- Maintainers can [release from dev](docs/development.md#release-from-dev)
  with version checks and a single approval before Git and GitHub publication.
- The [examples index](examples/README.md) now separates `learn/` lessons from `recipes/`
  and installable `workflows/`. Update old example paths using the index.
  New lessons cover control flow, parallel commands and validated handoffs.
  `make verify` checks the index, both adapters and mock suites.
- The research starter rejects whitespace-only questions before calling agents.
  The PR draft example requires direct execution to see changes against HEAD.
- Optional `make install-context` and `make uninstall-context` manage
  [global DFL suggestions](docs/installation.md#global-automation-suggestions)
  for Pi, Codex or both. `make install` does not change global instructions.

### Dashboard and notifications

- Live `stats` and the console footer show input, output and cached tokens
  for Pi and Codex when space permits. Codex updates counts during a turn.
- Interactive foreground runs now [notify you](docs/runtime.md#interactive-notifications)
  when a gate needs input or a workflow succeeds or fails. Configure
  `:notifications` and `:bell` in `init.dfl`. By default, Orca handles its
  own notifications and sound.
- Interactive runs in [Orca](docs/runtime.md#orca-status) automatically report
  workflow status and pending gates as one DFL agent, suppressing separate
  status updates from nested Pi and Codex calls.
- Configure `:diff-command` in `init.dfl` to compare the selected file with
  `[o]` in [Changes](docs/runtime.md#changes-tab) on the dashboard or at a gate.
  Each press opens fresh copies in a detached GUI viewer. DFL never writes
  edits back and removes copies older than 24 hours on the next export.
- The Artifacts tab indents valid `.json` files up to 64 KiB and displays escaped
  Unicode as readable text in both the preview and full-width reader.
- Details previews Pi and Codex assistant text as it arrives. Expand the log
  with `l` to see live Pi tool results and Codex command output.
- Press `t` in Details to show or hide available Pi thinking blocks and Codex
  reasoning summaries independently of the expanded log.
- The live dashboard leaves a run report in terminal scrollback on exit,
  including per-agent calls, time, reported usage and recovery commands.
- Press `[r]` after a failure to retry unfinished work in the dashboard.
  Completed steps appear as `restored`. Press `[Ctrl+R]` for a fresh run.

### Workflows, recovery and testing

- [Run a workflow by filename stem](docs/runtime.md#dfl-run) with `dfl run NAME`.
  Use `--scope project` or `--scope user` to select a workflow directory.
- DFL 1 [for-in](docs/language.md#for-in) runs steps for each string in a
  literal list or JSON array, sequentially or with bounded `:parallel` concurrency.
  Resume and Retry reuse the original list and completed work by position.
- Direct and isolated runs now [save workflow sources](docs/runtime.md#source-snapshots)
  under `sources/`. Resume, gate and Retry reuse saved copies even if
  originals change. Rerun reads fresh sources. Workspace and artifact scripts
  remain live, and older journals retain their original checks.
- Gates can offer inline or JSON choices, recommended defaults, multiple
  selections and custom text. Branch on exact IDs with `selected?`, answer
  with `dfl gate ID approve --select` or `--custom`, and test answers with
  `mock-gate :select` and `:custom`.
- Workflows under `.dfl/workflows/` now snapshot the entire workflow tree,
  including unused and Git-ignored regular files. **Keep secrets outside it.**
  Resource scripts can use relative imports, helpers and data files in any
  language after resume. Standalone workflows can use a dedicated script
  subdirectory without snapshotting the entire project.
- Workflow headers can require isolated execution (`:isolate #t`) or direct
  execution (`:isolate #f`). Omit the key to allow either. `run-file` children
  must accept the inherited mode. Publication remains an operator choice.
- [JSON document contracts](docs/language.md#json-schemas) accept an inline
  `:schema` string or a local resource using a strict subset of JSON Schema Draft 2020-12.
  Agents receive the literal schema. DFL rejects duplicate object keys and
  reports constraint violations with JSON Pointers. Bindings, `validate` and
  corrections work as for Markdown.
- Workflow tests can mock gate decisions, named runs and child workflows,
  vary results and file writes per call, and check rejection, arguments,
  environment entries, prompts and files. Existing agent counts and call
  order still work.
- `dfl test --integration` includes cases marked `:integration #t` alongside
  ordinary tests. Only commands explicitly selected with `real-shell` or
  `real-script` can run. The temporary workspace is not a sandbox.

### Agents and model profiles

- The [Codex adapter](docs/runtime.md#built-in-codex-adapter) starts a private
  server for each attempt. Corrections resume the same thread. File-based
  login uses the original home without a generated profile.
- Codex receives names and descriptions alongside explicit skill paths so it
  can choose which files to read. DFL checks that selected Codex skill files
  are readable UTF-8, including during dry runs.
- Compact Pi Details now shows workspace-relative paths like Activity.
  Press `[l]` to see the original paths.
- [Codex Activity](docs/runtime.md#codex-events-and-usage) now labels recognized
  commands as `read`, `search` or `list` and single-file changes as `edit`.
  Details uses the same labels. Press `[l]` to see the original commands.
- The [DFL skill](.agents/skills/dfl/SKILL.md) now guides workflow design,
  testing and diagnosis, favors native DFL over scripts, and explains changes
  with short examples. It can suggest improvements from available evidence
  and use permitted host memory without requiring a memory service.
- [Model profile lists](docs/runtime.md#model-profiles-and-defaults) now require
  only `fast` and `smart`. Keep `default` if a workflow or `:agent-vars`
  references it. Without either model setting, DFL leaves the choice to Pi
  or Codex.

### Navigation and run reports

- The live dashboard shows `stats` above the active steps and draws separators
  within the `Activity` and `stats` headings when space permits.
- The dashboard exit report shows an explicit `(fail ...)` message once as
  **Reason** below the title and labels isolated publication state **Publication**.
  Without a dashboard, the message goes to stderr without a runtime prefix.
- The dashboard now has four tabs: `[1] Workflow`, `[2] Result`,
  `[3] Changes` and `[4] Artifacts`. `[Tab]` cycles through them. In Workflow, `[v]` switches
  between Tree and Graph without changing selection or follow mode. The view
  persists across tabs. Press `[3]` to review pending edits before exiting or
  to open and close Changes at a gate. Markdown artifacts (`.md`) use the same
  formatting as agent results in both preview and full view.
  Use `[4]` to browse run artifacts
  on the dashboard or at a gate, `[Enter]` for full-width text and `[e]` to
  edit a file after execution stops. Gates restrict editing to declared writable files.
  Interactive `dfl view` starts in Graph and uses `[v]` instead of `[Tab]`
  to switch views.
- Pi and Codex response headers now say `result` instead of `final` and show
  the step, agent and optional output name, e.g. `◆ result step 2 writer draft`.
- Active agent rows at the bottom of the dashboard show `call (agent)` for
  named runs and just the agent name for unnamed runs. They include the DFL
  profile alias and effective thinking level when available, as in
  `audit (reviewer)  smart · high`. When known, the resolved model name
  appears in dim text at the end of the row.
- The dashboard now shows `Run: <id>` first in the metadata row on every tab,
  including Changes, during execution and after completion.
- For isolated runs, the dashboard shows the original project workspace and
  Git branch recorded at run creation instead of the private repository’s
  path and branch. Runs without isolation are labeled `direct`.
- Interactive screens now use consistent shortcut hints such as `[a]`, `[Enter]`,
  `[↑/↓]` and `[Ctrl+R]`. Letter commands accept either case on English and
  Russian layouts. Input fields preserve typed text. Ctrl shortcuts depend on
  the terminal sending the corresponding control code.

### Fixed

- VS Code and Neovim no longer treat a quote inside a symbol such as `a"b`
  as the start of a string, so subsequent forms keep their highlighting.
- [Dynamic workflow](examples/recipes/generate-workflow.dfl) now publishes `draft.dfl`
  only after static checks pass. Resuming an interrupted shell step reuses
  the generator's answer without overwriting an existing file or symlink.
- `dfl resume` now rejects fractional `sources_ready.count` values in the
  journal instead of truncating them when checking source snapshots.
- Pi and Codex now ignore unclosed `SKILL.md` frontmatter during `skill:<name>`
  lookup, so incomplete files no longer hide global skills or cause false
  duplicate matches.
- Errors loading a JSON schema resource now identify the `spec` name and
  `:schema` alongside the resource path and original cause.
- Codex corrections no longer fail when a server omits `thread.turns` and
  replays [token totals](docs/runtime.md#codex-events-and-usage) for several
  past turns. DFL reports only the new turn's usage when it can determine it.
- Resource scripts now keep their [saved helpers](docs/runtime.md#source-snapshots)
  when the workflow sets `:workspace` to the script subdirectory. This
  snapshot does not freeze workspace `run-file` children before first use.
- Cancelling while DFL stops a timed-out Codex app-server or MCP discovery
  process now reports `interrupted` (exit `130`). Resume keeps the original
  thread and remaining correction budget.
- [Discard](docs/runtime.md#discard) now removes private Pi and Codex session
  directories left by interrupted corrections. It keeps the journal, logs and
  history in the original `CODEX_HOME`.
- Publishing an isolated run now preserves local file permissions as well as
  contents when binary edits conflict.
- JSONL `tool.detail` now returns `null` for unknown tools without a recognized
  string argument instead of exposing an arbitrary argument value.
- Validation now accepts `selected?` after a conditional `gate`. It returns
  false if the gate was skipped and no selection was recorded.
- DFL requests disambiguated keyboard input during Orca runs and confirms
  the active step after navigation Esc to prevent false interruption reports.
- Isolated runs stop before the next step if the private `.git` directory
  has been replaced with a symlink or a `gitdir:` file.
- `dfl workspace`, `dfl diff` and **[3] Changes** now recognize direct runs
  when `.dfl` links to a directory inside the program workspace. Git comparisons
  show changes since launch without including run data.
- When a gate handler fails or is interrupted, the live dashboard now marks
  the gate and enclosing steps as `failed` or `interrupted` instead of `done`.
- `dfl fmt` now rejects unknown `:adapter` names in the startup config and
  checks the `:agent-vars` model against the adapter's `:models` list, if
  present, before writing files or printing output. `--width` still skips
  the config.
- Run history and the restored dashboard now show the log and duration of
  the accepted attempt, even if an earlier attempt exited successfully but
  failed an output check.
- Text and JSONL output now report a failed agent, shell or script attempt
  when DFL cannot write `step_end` to `run.jsonl`, even if the process succeeded.
- `dfl resume` now repairs an interrupted write to `run.jsonl` before appending
  `run_resume`. It keeps complete events and restores step numbers even when
  the last write stopped inside a UTF-8 character.
- If the OS cannot start a `parallel` branch thread, DFL waits for the
  branches already running and records the failure instead of panicking
  and leaving the run marked `running`.
- After a timeout or interruption, Activity in Details no longer shows agent
  messages, reasoning or tool calls logged only for diagnostics.
- The dashboard’s compact Details log no longer shows Codex tool results as
  arguments when a completion has no matching start or explicit arguments.
  Both compact and expanded logs show Codex tool errors even when the result
  is `null`.
- The dashboard’s Result tab now shows only Pi and Codex answers that pass
  output checks. Streamed text, JSONL and logs still include rejected attempts.
- `dfl view` now reports inherited `:isolate` conflicts at the affected
  `run-file` call in Tree, Graph and JSON without hiding other branches.
- `check_source` and `check_source_for_adapter` now reject direct imports of
  workflows and count the first `include` toward the 16-edge limit, just as
  file-based checks do.
- Isolated runs preserve Git ignore rules from the original
  repository, including `.git/info/exclude` and parent `.gitignore` files.
  Ignored files stay out of diffs and publication even when
  the workspace is a subdirectory.
- Interactive screens now redraw in a single synchronized update on supported
  terminals to prevent flicker during navigation.
- VS Code and Neovim now highlight qualified output references such as
  `{{output:q{a.x}}` and `{{output?:q{a.x}}` in ordinary and block strings.
  They skip overlapping opening braces, allow internal quotes and reject
  Unicode whitespace in names. The escapes `\n`, `\t` and `\r` count as
  whitespace in ordinary strings only. VS Code no longer highlights templates
  in unquoted symbols.
- Corrected the [helper scripts guide](examples/README.md#try-without-a-model):
  the example executes `examples/scripts/count-lines.sh` from the selected
  workspace. Review that file before running the example.
- `examples/run-script.dfl --param path=-` now counts nonblank lines in the
  file named `-` instead of reading standard input.
- The [line counter](examples/learn/composition/scripts/count-lines.sh) now preserves `grep`'s
  exit status on read errors so `:on-fail` runs instead of reporting a count.
- Corrected the [model profile documentation](docs/language.md#model-profiles):
  without `:models`, DFL omits `--model`, sets `DFL_AGENT_MODEL` to an empty
  string and preserves explicit thinking levels.
- The editor guides and `examples/parallel.dfl` now correctly identify `v`
  as the key to switch between Graph and Tree in interactive `dfl view`.
- The [development guide](docs/development.md) now selects the integration
  tests for both patch starters.
- `dfl resume` now rejects fractional journal versions such as `1.5` instead
  of truncating them to `1`.
- [Git history](examples/learn/basics/shell.dfl) now requires direct execution so `git log`
  shows project commits instead of the isolated workspace snapshot.
- `review-changes.dfl` and `param-fail.dfl` now reject isolated runs instead
  of checking a snapshot that hides local changes. If isolation is enabled
  by default, pass `--no-isolate` to inspect the original Git index and working tree.
- The **Review local changes** starter skips the current run's data even when
  `.dfl` or `.dfl/runs` is an internal symlink. It also skips the current
  run's logs in a custom directory without hiding neighboring files.
- `make install-vscode` now updates only registry entries that clearly match
  this checkout's versioned links, leaving other DFL installations untouched.
  If `extensions.json` exists but Python 3 is missing, the installer warns
  and keeps old links so registered paths remain valid.
- DFL now rejects paths that leave the allowed directory, even within a
  chain of symlinks that leads back inside or when the final file does not
  exist. This also applies to imports and resources.
- Workflow tests again count agents such as `run:1` by their literal names
  in `:calls` and `:order`. The escaped key `agent:run:1` still works.
- A parent `run-file :on-fail` now catches template and input errors before
  a child `gate` opens its first request. Failed approval or refresh still
  leaves the request open without running the fallback.
- Inside `parallel`, `run-file` now rejects workspace and artifact workflows
  before their first step if they contain a `gate`, even in an unreachable
  branch or a nested resource workflow.
- If logging `step_end` fails during an interruption, `run`, `shell` and
  `run-script` now skip `:on-fail` and exit with code `130`. Resume retries
  the interrupted step, preserving the correction session and retry budget.
- Named `shell` and `run-script` steps now reject replaced stdout logs instead
  of publishing the replacement's contents or saving them in the resume journal.
- DFL now detects forbidden `..` components in literal and computed paths
  even when `/` and `\` appear on opposite sides of `..`.
- `exists?` and `read-file` now reject absolute artifact paths if the run's
  artifacts directory has been redirected, even for computed paths.
- `artifact` expressions now reject redirected artifact directories and
  dangling or escaping symlinks even in `return` and `concat`. Paths to
  files that have not yet been created remain valid.
- Tree connectors stay dim instead of taking on the step's status color or
  selection background in interactive previews, the dashboard and run history.
- The live dashboard `stats` timer now matches the console timer, showing
  `1h02m03s` instead of `62:03` for runs longer than an hour.
- The dashboard now shows each running step and its active tools on the same
  row, with separate rows for parallel steps and a count of steps that do not fit.
  Long model names and a full activity history no longer hide active tools.
- **Graph** and **Changes** now show `No changes` for empty comparisons.
  Binary edits, mode changes and renames remain visible even at `+0 -0`.
- Tree and Graph show the current `until` iteration and limit (for example,
  `2/5`). Steps not yet visited in that iteration no longer show status,
  elapsed time, Activity or answers from the previous iteration.
- Resume reserves distinct attempt log paths even after log cleanup, preventing
  patch workflows from accepting an earlier review as a fresh approval.
- Isolation excludes run data reached through nested `.dfl` symlinks.
- `run-script` and `run-file` now reject resources redirected outside their
  source root after loading, in both direct and isolated runs. The Rust API
  stores this root in `Program::source_root` so `run_program` uses the same
  boundary even when the execution workspace differs.
- History excludes stdout drained after interruption or timeout from token
  and cost totals.
- Corrected the Neovim, VS Code and Emacs guides: `[Esc]` closes Details and
  `[Ctrl+C]` interrupts active work. After a run, the interactive dashboard
  stays open until you press `[q]` or `[Ctrl+C]`.
- Corrected the documentation for `dfl check --workspace`: plain `include`
  paths resolve from the program workspace, while resource paths resolve
  from the declaring file's directory.
- `include` now accepts `artifact` as a prefix in `(artifact #"lib.dfl")`
  while still rejecting the artifact locator `(artifact "lib.dfl")`.
- Pi and Codex now report counter overflow across events and attempts,
  including parallel calls, instead of panicking or wrapping the totals.
  Pi also rejects individual token counts above `2^64 - 1` instead of
  silently capping them. DFL keeps the last valid totals and any original
  execution error.
  Read-only history excludes rejected usage, including its cost, and hides
  totals it cannot reconstruct safely from older logs.
- `dfl test` skips nested `.dfl/runs/` directories so it no longer runs
  test suites left over from previous runs.
- `dfl view` now reports missing, invalid, recursive or unsafe resource
  `run-file` children at the affected call instead of losing the entire
  preview. `dfl check` and execution still reject invalid static children.
- `return` now rejects recognized placeholders in `artifact` paths, even
  when the `artifact` expression is nested inside another call.
- `run` and `shell` now reject prompts and commands that are blank after
  template expansion, including in dry runs.
- Interrupted Pi and Codex attempts now retain all captured stdout in
  `NNN-agent.jsonl`, including an incomplete final line.
- `dfl resume` now preserves the original `DFL_STEP` and console and JSONL
  step numbers after a missing output or a partially completed `parallel`
  block. Each attempt still gets new log files.
- `dfl check` now checks model profiles for local and imported agents in
  resource `run-file` children at every depth, using the selected adapter.
- Publishing content-only edits from an isolated run now preserves the original
  file's execute permissions instead of deriving them from read permissions.
- Workspace snapshots, diffs and new publications now exclude `.dfl/runs`
  directories at any depth, even when Git tracks their contents.
- DFL now rechecks journal and log files before reopening them for writing,
  so a step cannot redirect later writes through a symlink or a changed
  parent directory. This also covers gate editing and Codex MCP discovery.
  `resume` rejects redirected external log roots for new runs.
  `resume` checks the journal and per-run log directories independently,
  even when redirected within the same workspace or log root. On Unix,
  DFL refuses to write the PID to a hard-linked `.lock`.
- `dfl gate` and terminal review now let you inspect and answer requests
  for direct runs when `.dfl` is a symlink inside the program workspace.
- `dfl resume` now detects retargeted symlinks for executed workspace and
  artifact scripts, even when the new target has identical contents.
- The v1 schema and reference for `dfl view FILE --output json` now cover
  `gate` steps and their revision and rejection handlers.
- `dfl run --dry-run` now rejects directories and other non-regular files
  in `gate` inputs, including optional inputs that are present.

## 0.10.0 — 2026-12-28

### Added

- DFL 1 workflows can pause at a `gate` for a decision from a person or
  an external system. Use `dfl gate`
  to list, inspect, refresh or answer requests. Decisions and revision handlers
  survive resume. Foreground terminals offer a searchable inbox and full-screen
  document review by default. Press Q to suspend; JSONL and explicit actions
  never prompt.
  Waiting exits 3 and rejection exits 4.

### Changed

- Use `p` (з) instead of `a` to apply or reapply changes to the original
  workspace in the dashboard. `A` approves a workflow step. Gate review
  shows the publication policy and offers a read-only Changes view (`4`).
  The `dfl apply` command and publication rules are unchanged.
- Refresh gate reviews in place (`F`) and return directly from the editor
  (`E`) without flashing the workflow dashboard. Keep the selected document,
  scroll position and details view.

## 0.9.1 — 2026-12-28

### Development

- Add `make check-versions` and `make check-workflows`, the scripts behind
  them in `scripts/`, and the `.dfl/workflows/check-repo.dfl` wrapper.
  `make check-repo` runs both deterministic checks.

### Examples

- Add a `run-script` example and test suite, rename `bash.dfl` to `shell.dfl`,
  and expand the bundled examples with workspace and resource locators,
  `:exclude-tools`, `:codex-flags`, model thinking levels and shell timeout
  wording.

## 0.9.0 — 2026-12-28

### Breaking changes

- Pre-release syntax changes keep the `(dfl 1)` language header because DFL
  has no public release yet. No language version bump is part of this change.
  Existing files using the old forms need the syntax updates below.
- Replace the old `(resource "path")` agent-text form with the resource
  locator `#"path"`. In `:system-prompt`, `:instructions` and `:restrictions`
  it means the file's contents; in file-target positions it means the file
  path. Agent text accepts strings, `#"path"` and nested `(concat ...)`.
- Use locators instead of declaration-relative paths. `"path"` is a workspace
  locator resolved from the program workspace, `#"path"` is a resource
  locator resolved relative to the declaring file and confined to its source
  root (`..` is allowed inside the source root), and `(artifact "path")`
  resolves in the current run's artifacts directory. `include` accepts only
  workspace and resource locators; `run-file` accepts all three. The root
  workflow's source root is its file directory, resource-loaded sources
  inherit their parent source root, workspace-loaded sources use the program
  workspace and artifact-loaded sources use the run's artifacts root.
  Resource locators must name existing regular UTF-8 files, are checked
  canonically and are fingerprinted as journal dependencies. `dfl check`
  validates resource-located `run-file` children; workspace and artifact
  children load at runtime.
- The inline `(bash ...)` statement is renamed to `(shell ...)`. It still
  runs `bash -c`, expands templates in the command and `:env`, captures named
  UTF-8 stdout, and keeps the same timeout and `:on-fail` behavior. It has no
  `:args` option. `bash` remains a Pi tool name only, not a DFL statement.
- Test suites replace `mock-bash` with `mock-shell` and use `shell` or
  `"shell:<name>"` call keys. Agents named `shell` or starting with `shell:`
  use the `agent:` prefix in expectations.

### Added

- `(run-script [name] locator [:interpreter "exe"] [:args ("..." ...)]
  [:env ...] [:timeout "..."] [:on-fail statement])` executes a script file via
  direct OS execution or an optional interpreter. Each `:args` item becomes
  one template-expanded argv element, script contents are not templated,
  `:env` is applied after DFL variables, and named stdout capture, timeouts,
  process-group cancellation and `:on-fail` match `shell` steps. Dry runs do
  not spawn the script.
- Resource locators `#"path"` and source-root confinement for bundled files,
  libraries, agent text and child workflows. Resource sources, resource
  children and resource-located scripts are load/check dependencies with
  canonical targets and fingerprints; `dfl resume` rejects changed or moved
  resources.

### Changed

- `shell` and `run-script` share the existing process runner, DFL environment
  variables, timeout supervision and attempt-log mechanism. Shell attempts may
  keep the legacy `NNN-bash.*` log names; `:bash-timeout` keeps its key name and
  applies to both statement kinds. Runtime dry-run previews and JSONL events
  cover shell and script steps.

## 0.8.0 — 2026-12-27

### Internal architecture

- Separated the core library from the terminal frontend. Core modules emit
  output and progress through the `Backend` seam; terminal rendering, live
  status and interactive UI live in binary-only modules under `src/tui/`.
- Split workflow discovery (`dfl::workflows`) from the interactive picker and
  extracted stateless text (`text`) and presentation (`style`) modules.
- The Rust library module layout changed: `dfl::console` and the interactive
  picker are no longer part of the library, and workflow discovery moved to
  `dfl::workflows`. DFL files, configuration, the CLI and run data are
  unchanged.

## 0.7.0 — 2026-12-25

### Run isolation and recovery

- Inspect live Git workspace edits in **[4] Changes** or with `dfl diff ID`.
  Browse files by checkpoint, preview line counts and diffs, or press Enter
  on a file for a full-screen diff. `dfl workspace ID` prints the working directory.
- After an isolated run stops, use **Changes** to apply or reapply (`a`),
  roll back (`u`), discard (`x`) or fork from a selected checkpoint (`f`).
  Each action requires confirmation. Session history stays read-only.
- Apply pending changes from any dashboard tab with `a` and Enter. Before
  exiting, DFL warns if the isolated workspace has changes or the diff is
  unavailable. Review the edits, apply them or leave the run intact for later.
- Use `dfl run --isolate` or `(set :isolate #t)` in `init.dfl` for a private
  snapshot. Runs still work in place by default. Use `--no-isolate` to
  override the setting, including for `dfl exec`.
- Inspect a checkpoint with `dfl diff ID --step N` or start an independent
  run with `dfl fork ID --from N`. Use `dfl apply ID` to copy changes back
  without staging them, or `dfl discard ID` to remove the isolated workspace.
- Use `--auto-apply` or `(set :auto-apply #t)` to isolate a run and publish
  changes on success. Resume remembers the policy. Forks default to manual
  publication. `--no-auto-apply` keeps isolation and disables automatic publication.
- Inspect `dfl diff ID --applied` and undo manual or automatic publication
  with `dfl rollback ID`. DFL preserves unrelated commits and refuses conflicts.
  Reapply the saved changes with `dfl apply ID` or fork from a checkpoint.
- Track checkpoints and publication with `--output jsonl`. Execution remains
  complete if automatic publication fails.

## 0.6.0 — 2026-12-25

### Interactive dashboard

- Details shows compact tool calls like Activity, including in saved Pi and
  Codex sessions. Press `l` to expand or collapse formatted arguments, results,
  diffs and intermediate messages.

- On short terminals, Graph shrinks or hides Activity to keep the selected
  card visible.

- The Result tab now lays out Markdown tables at the available width and
  rebuilds them when the terminal shrinks or grows, including in saved sessions.

- Interactive shortcuts now work with a Russian keyboard layout.

- The dashboard marks interrupted steps and runs with a yellow `■` instead of a pause icon.
- Removed the dashboard pause key. Ctrl+C interrupts the run. Press `r` to
  resume or Ctrl+R to rerun after interruption. After success or failure,
  `r` still opens the rerun menu. Enter now confirms a new run. Read-only
  sessions show only `q` for exit, but Ctrl+C still closes them.

- Completed sessions open read-only in Tree with recorded steps and Activity.
  Press `3` to see the saved Result.
- Result and Details open at the end and follow new output. Details also
  follows new activity. Scroll up to read earlier lines, then scroll to the
  end to resume following.
- The dashboard shows numbered tabs for Tree, Graph and Result in the header.
  Press `1`, `2` or `3` to select a tab; Tab cycles forward and Shift+Tab
  backward. The active tab is highlighted. Switching tabs preserves selection,
  folds, panning and scroll position. Esc closes Details and no longer undoes
  tab switches.
- Activity now follows the latest events without taking focus. Use Enter and
  ↑/↓ to scroll the event history in Details instead of pressing `a`.

## 0.5.0 — 2026-12-24

### Added

- Interactive `run` and `resume` show live Tree, Graph and step details.
  Tab cycles through Tree, Graph and Result, including during execution and
  in read-only sessions. Press `1`, `2` or `3` to open a view directly.
  The title and footer show the final status without switching views. A green
  dot marks an unread Result. Result shows available output as work progresses.
  `step_start` in `run.jsonl` includes `step_id` to match saved steps to logs.
  Activity stays visible in Tree and Graph after completion. Result uses
  the full content area for output.
  Details shows activity before the selected step's output. Activity reports
  branch choices, loop iterations and condition results. Saved sessions show
  recorded checks without reevaluating them.
  Press `a` to scroll Activity independently with ↑/↓. Esc restores focus.
  The footer shows running steps and active tools independently of selection.
  Successful results omit tool diagnostics and failed attempts before resume.
  Graph marks the selected card with a muted background and an inner arrow.
  The border keeps its original color. Spinners mark running steps and tools.
  Details shows formatted output; Esc returns to the previous view.
  Statistics stay above the keyboard hints. Narrow dashboards and rerun forms
  wrap whole shortcuts instead of cutting them off.
  The current view, selection and scroll position survive pause, completion,
  failure and Ctrl+C. Enter opens details from all three views. Esc goes back
  without pausing or exiting the dashboard. Press `p` to pause and `r` to
  resume on pause. The rerun editor lists parameters together, highlights the
  current field and keeps previous run statistics above the shortcuts.
  After execution, `q` exits and `r` proposes a fresh run. The terminal retains
  a `dfl resume` command when you exit. Use `--verbose` or
  `--output jsonl` for streaming output without the result screen.

- Add `dfl view FILE --output json` for versioned workflow exports with
  source locations and nested steps. Validate exports with the standalone
  JSON Schema in `schemas/view-v1.schema.json`. Match `step_id` with agent and Bash
  start, end and dry-run events in CLI JSONL.
- Add `dfl view` to preview a workflow as a nested tree or flowchart.
  Interactive previews open in Graph view. The Tab hint names the next view.
  Redirected output defaults to a tree. Use `--output tree|graph|json`
  with a file to print once and exit, even in a terminal.
  Graph cards separate tasks, inputs, outputs and settings with blank lines.
  The graph colors each full card. A muted background marks the selected
  step without changing the text color. All views use green for returns,
  magenta for shell commands, yellow for handlers and red for failures.
  Space folds `[-]` and unfolds `[+]` groups and step details in both views.
  The preview and workflow picker redraw only changed rows to avoid flicker.
  Both views follow source order and keep the selection visible on resize.
  Press Enter for full prompts, instructions and contract rules.
- `dfl help`, `dfl`, `dfl -h` and `dfl --help` show the CLI version and list
  commands. Use
  `dfl help <command>` or `dfl <command> -h` / `--help` for command-specific
  usage and examples, including `test` and `version`.

## 0.4.0 — 2026-12-24

### Added

- `dfl test` runs project suites by default. Select `--scope project|user|all`
  to choose test directories. No suites is a successful result. Suites can
  reference files in the corresponding `.dfl/workflows/` without copying them.
  `dfl test FILE` runs one suite with mock agents and shell commands.
  Check call counts, order, errors, return values and artifacts without an AI
  provider. Use `dfl check` to validate a suite without running its cases.
  In a terminal, DFL highlights passing and failing cases and the summary.
  See [five commented workflow and test pairs](examples/tests/).
- Project workflows and suites for checking documentation copies and reviewing
  staged changes. Git ignores `.dfl/runs/` but tracks workflow and test sources.
- Test suite highlighting for Emacs, Neovim and VS Code.

## 0.3.1 — 2026-12-24

### Changed

- The CLI, authoring skill and VS Code extension now share one version.
  `make verify` checks both bundled versions against `Cargo.toml`.
- Run `make install-vscode` after an upgrade to replace old version links
  to this checkout. Other installations are left intact.

### Added

- The README now shows `examples/fix.dfl` passing review feedback to the
  developer for up to three rounds and returning the approved fix summary.

### Fixed

- The final `stats` line wraps on narrow terminals so token counts and cost
  remain visible.
- `dfl run` now shows the full `return` value. On a decorated terminal, it
  renders Markdown and wraps long lines just like an agent’s final response.

## 0.3.0 — 2026-12-24

### Added

- Run `make verify` to check formatting, lint and run tests, or `make sync-docs`
  to refresh the bundled skill references. Bare `make` now prints help.

- `make install` now installs the CLI and links the DFL authoring skill.
  Use `make install-cli` or `make install-skill` to install just one component.
- `make install-workflows` copies the starter workflows and their shared
  library without replacing existing files.
- `dfl version` prints the package version without loading configuration.
- [`dfl doctor`](docs/runtime.md#dfl-doctor) checks the local setup without
  running commands or writing files. It supports color in terminals and
  JSONL output for scripts.

### Compatibility

Existing workflows still use `(dfl 1)`. For a CLI-only installation, use
`make install-cli` instead of `make install`. Existing skill paths are preserved.

## 0.2.0 — 2026-12-24

### Added

- Define [Markdown document contracts](docs/language.md#document-contracts)
  with `spec` in workflows or shared libraries. Check the title, section
  order, required content, list sizes and allowed values. Use `:instructions`
  for guidance that DFL does not verify.
- Bind a contract to a file or artifact in `:reads` or `:writes`. DFL adds
  the rules to the agent's task, checks inputs before launch and checks
  outputs before publishing the result. Use `validate` to check an existing
  document without starting an agent.
- Set `:retries` on `run` to let Pi or Codex correct invalid outputs in the
  [same conversation](docs/runtime.md#correction-sessions). Each correction
  receives the validation errors. Resume preserves the remaining budget and
  rejects missing or inconsistent session history.
- Added contract diagnostics to `run.jsonl`, editor highlighting, authoring
  guidance and [examples](examples/README.md).

### Compatibility

Keep `(dfl 1)`. Existing workflows need no changes. Retries default to zero.
External agent commands receive contract instructions in `DFL_AGENT_PROMPT`
but do not support automatic corrections.

## Versioning policy

DFL uses `MAJOR.MINOR.PATCH`. Bump the version once per release, not once
per change. Use the highest applicable bump and reset lower numbers to zero.

The CLI, authoring skill and VS Code extension ship together. Use the
package version in `Cargo.toml` for all three, even when only one changes.
Set `metadata.version` in `.agents/skills/dfl/SKILL.md` and `version` in
`editors/vscode/package.json` to that value. Let Cargo update `Cargo.lock`.

| Change | Before 1.0 | From 1.0 onward |
| --- | --- | --- |
| Compatible fix, performance improvement or display change | Patch | Patch |
| New compatible feature, such as a CLI command or an optional language form | Minor | Minor |
| Incompatible change to a public contract | Minor, with migration notes | Major, with migration notes |

Documentation, tests and internal refactoring alone do not require a release.
A deprecation that preserves behavior is a minor change. Removing the deprecated
behavior is a breaking change. Release `1.0.0` only when the maintainers explicitly
commit to stable public contracts.

Public contracts include accepted workflows and libraries, configuration,
CLI arguments and exit codes, documented machine-readable output, adapter
interfaces and the ability to resume saved runs. For example, adding a new
optional JSONL field is compatible. Renaming a required field, changing a
workflow default in a way that changes existing behavior, or dropping support
for existing journals is breaking. Terminal colors and spacing are not a
machine-readable interface.

List breaking changes under **Breaking changes** and explain how to migrate
before users upgrade. If existing runs cannot resume, say so explicitly.

The package version printed by `dfl version` is separate from the language
header and journal format. Keep `(dfl 1)` for compatible language additions.
Use a new language version for incompatible syntax or semantics. Because DFL
has no public release yet, pre-release incompatible syntax changes keep the
`(dfl 1)` header and do not bump the language version. Change
`JOURNAL_VERSION` only for an incompatible journal format change.
