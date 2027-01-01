# DFL Project Rules (AGENTS.md)

DFL (Dark Factory Language) is a minimal S-expression DSL for describing
workflows of AI agents. The runtime and CLI use Rust with no external
dependencies.

`docs/language.md` is the current language specification. `docs/runtime.md`
defines the operational contracts for configuration, the CLI, the environment,
logs, JSONL, adapters, and the picker.

## Core invariants

- **One source file = one workflow, library or test suite.** No `(process ...)`
  form. Do not restore it without an explicit request. There is no `--process`
  option or `:process` configuration key.
- **Minimalism.** Do not add forms, keys, functions, dependencies, or layers of
  abstraction without both a clear need and a user request. First check whether
  the existing forms are sufficient.
- **Closed language.** There is no `define`, `lambda`, `eval`, or support for
  user-defined functions or macros. The parser or validator must reject anything
  outside the allowlist of forms and expressions.
- **No `ask-human`.** Use `gate` for external decisions. The engine saves the
  request and releases the lock. Only the foreground CLI prompts for a
  decision. Use `dfl gate` to respond later. Approval (`A`) continues the
  workflow without directly publishing changes. Rejection does not undo edits.
  Show direct or isolated execution and the isolated publication policy in
  the gate header. Use **[3] Changes** consistently across the dashboard and
  gate review. Keep gate review read-only (↑/↓ scroll, Esc or `3` returns).
  In Changes (dashboard and gate, including full screen), **[o] Open external**
  (`o/O`, `щ/Щ`) requires `(set :diff-command ("opendiff" "{{before}}" "{{after}}"))`
  or another GUI viewer in `init.dfl`. No default or shell. Require both
  placeholders as standalone arguments. Each press exports only the selected
  file as fresh regular files (launch and current, missing side empty,
  symlink targets as text). Launch detached; never wait for the viewer on exit
  or the next press. Prune private temporary snapshots older than 24 hours
  on the next export. Never write viewer edits back.
  Use **[4] Artifacts** across the dashboard and gate. At gates, allow editing
  only declared writable files. Do not offer apply or discard in gate review.
- **English only.** Use English for all error messages, logs, CLI usage text,
  dry-run output, source comments, parser, validator, and interpreter messages,
  and script prompts and instructions. Write all project instructions and user
  documentation (`docs/`, `README.md`, `AI_INSTALL.md`, `.agents/skills/dfl/`)
  in English. All prompts, comments, and instructions in `examples/*.dfl` must
  also be in English.

## Syntax and semantics

Each file starts with `(dfl 1)`. The header can include options:

```scheme
(dfl 1 :workspace "sub" :log-dir "logs")

(agent writer
  :system-prompt "Basic rules."
  :instructions "Cite the source for each claim."
  :restrictions "Do not alter source files."
  :model ("review" "high")
  :workspace "agent-sub"
  :tools ("read" "write")
  :exclude-tools ("bash")
  :mcp ("docs")
  :skills ("skills/writer")
  :pi-flags ("--no-context-files")
  :codex-flags ("--no-subagents" "--strict-config"))

(run draft writer "Write out.md and review.md using in.md and plan.md."
  :reads ("in.md" (artifact "plan.md"))
  :writes ("out.md" (artifact "review.md")))
```

- Ordinary strings support the escape sequences `\n`, `\t`, `\r`, `\\`, `\"`, and `\0`.
  A literal newline inside quotes is part of the value. A `\` before a newline
  continues the line. DFL ignores the newline and surrounding spaces and tabs
  but preserves the space before `\`.
- Prefer [block strings](docs/language.md#block-strings) for multiline prompts.
  Start `"""` immediately before LF or CRLF. Each nonempty body line must start
  with the exact spaces and tabs that precede the closing `"""` on its line.
  DFL strips that prefix and joins lines with LF. No implicit outer newlines,
  escapes or continuations. Template rules do not change.
- A workflow (default or `:type workflow`) requires a step. `:hidden #t` omits it
  from the launch picker only. A `:type library` file requires at least one
  `agent`, `spec` or `include`, no steps and no workflow-only options. Libraries cannot run.
- [Test suites](docs/language.md#test-suites) start with `(dfl 1 :type test)`.
  `dfl test` discovers project suites in `.dfl/tests/` by default. Scope
  `user` selects `~/.dfl/tests/` and `all` selects both. No suites is success.
  Resolve targets beside the suite, then in project and user workflow roots.
  User suites skip project workflows.
  `dfl test FILE` skips `:integration #t` cases. No test loads config or starts
  adapters. Mock gates with `mock-gate` (`:status rejected` for rejection).
  Prefer `mock-run` over the agent mock for a matching alias; run children
  transparently unless intercepted by `mock-file`. Keep existing counts and
  order. Missing or exhausted required mocks always fail the case.
  `--integration` includes both kinds of cases. Only explicit `real-shell`
  and `real-script` clauses in integration cases permit real commands. Review
  trusted code before opting in: temporary workspaces are not sandboxes.
- [include](docs/language.md#libraries-and-include) imports agents and specs at top level
  before execution: `(include #"lib/common.dfl" (qa #"lib/review.dfl"))`.
  Libraries re-export imports. Prefixes stack outermost first and form part
  of the agent identity and default output key. Deduplicate only the same
  origin under the same name. Reject collisions, cycles and depth over 16.
- Resolve `(include "lib.dfl")` from the program workspace. For static imports
  in workflows and libraries, `dfl check` uses `--workspace` as the base
  (default: launch directory) and resolves the workflow header's `:workspace`
  relative to it. Resolve resource locators `#"path"`, including those in
  `include`, from the declaring file's directory. Allow `..` in resources only
  inside the source root; require existing regular UTF-8 files, literal relative paths
  without `~` or placeholders, and `.dfl` for libraries. Plain `"path"` is a
  workspace locator; `(artifact "path")` is the current run's artifacts.
  `include` accepts only workspace/resource locators and libraries; `run-file`
  accepts all three locators. Agent text uses strings, `#"file"` contents or
  nested `(concat ...)`; templates do not expand in resources.
- `agent` declares reusable settings. All options are optional. Keep
  `:workspace` here. Reject `:prompt`, `:reads` and `:writes` on `agent`.
  - `:system-prompt` replaces the Pi system prompt (`--system-prompt`) and
    does not expand `{{prompt}}`. Use `:instructions` for what to do and
    `:restrictions` for what to avoid. All three options accept strings,
    `#"file"` or nested `(concat part ...)`. Preserve UTF-8 resource
    contents, insert no separators and require nonblank final values.
    Each can appear alone. The last value of each option wins. None of these
    options expand templates or enforce permissions.
  - With `:restrictions`, append `Restrictions:\n<value>` after a blank line
    in `:instructions`, or use that section alone if `:instructions` is absent.
    Pass the same effective text to Pi (`--append-system-prompt`), Codex
    (`developerInstructions`), `DFL_AGENT_INSTRUCTIONS`, logs and dry-run
    output. Do not add a separate restrictions field.
  - `:model` refers to a profile in `:models` in `init.dfl`, not a specific
    model. Use `:model smart` or `:model ("smart" "max")`. The second item is
    the thinking level: `off|minimal|low|medium|high|xhigh|max`. DFL passes the
    resolved values as `DFL_AGENT_MODEL` and `DFL_AGENT_THINKING`. Set global
    defaults with `(set :agent-vars (model "default" thinking "level"))`.
    Agents without `:model` inherit the `:agent-vars` model, including in
    `run-file` children. If neither specifies a model, omit Pi's `--model`
    and the Codex thread's `model` field. Treat `:model default` like any other profile reference.
    Without `:models`, warn on references and use the adapter's default model.
    With `:models`, an unknown profile is an error.
  - `:tools` lists the allowed tools. Omit it to use the Pi defaults.
    `:tools ()` sets `--no-tools`. `:exclude-tools` sets `--exclude-tools`.
  - `:mcp` lists allowed MCP servers by name. DFL adds `mcp__<server>__*`
    (replacing `-` with `_`), `codemode`, and `tool_search` to `--tools`.
    `:mcp ()` sets `--no-mcp`. Omitting `:mcp` also sets `--no-mcp` if
    `:tools` contains no `mcp__` patterns. Validation rejects `:tools ()` with
    a nonempty `:mcp` and `:mcp ()` with `mcp__` patterns. If `:mcp` is
    nonempty and `:tools` is omitted, DFL uses the standard `read,bash,edit,write`
    tools plus discovery and MCP tools. MCP server settings and credentials
    stay in Pi's `mcp.json`.
  - `:skills` lists paths or names of the form `"skill:<name>"` for both
    adapters. Omit it to use normal discovery. For Pi, an explicit list sets
    `--no-skills` plus `--skill <abs>` for each item. For Codex, even `()`
    disables the automatic catalog (`-c skills.include_instructions=false` and
    `-c skills.bundled.enabled=false`). For a nonempty list, DFL adds names,
    descriptions and absolute paths to the initial Codex prompt, not skill
    bodies. Codex reads relevant UTF-8 skill files on demand. This does not restrict access to files or tools. Dry-run
    output and logs show the resolved paths. Paths must exist, be relative to
    the agent's directory, contain neither `..` nor `~`, and stay within that
    directory after canonicalization. For names (`[a-z0-9-]`, up to 64
    characters), DFL looks up `name:` in the frontmatter, first under
    `<agent_workspace>/.agents/skills`, then under `~/.agents/skills`.
    Workspace skills override global skills. A duplicate name within one root
    or a name not found in either root causes an error before the agent starts.
    Write a path that literally starts with `skill:` as `./skill:...`.
  - `:pi-flags` allows only these less common Pi flags: `--no-context-files`/`-nc`,
    `--no-extensions`/`-ne`, `--no-prompt-templates`/`-np`,
    `--no-approve`/`-na`, `--approve`/`-a`, `--offline`, `--provider <name>`.
    All other flags, positional arguments, and adapter-controlled flags
    (`--tools`, `--model`, `--skill`, `--no-mcp`, `--mode`, `--help`,
    `--list-models`, etc.) are prohibited. The same allowlist applies to the
    arguments after the executable in `:pi-command`. `--provider` requires an
    effective model. `:pi-flags` does not apply to an external `:agent-command`.
  - `:codex-flags` is an agent-only option that accepts `--subagents`,
    `--no-subagents`, and `--strict-config`. Pi ignores this option. The Codex
    section also accepts these flags in `:flags`. Duplicate or conflicting
    switches are prohibited both within and across the two lists.
- Supply an external prompt with `dfl run file.dfl --prompt <text>` on the CLI
  or `(run-file "other.dfl" ["prompt"])` in DFL. In `run` prompts
  and `run-file` arguments, DFL replaces `{{prompt}}` with the external prompt.
  Using the placeholder without supplying a prompt is a runtime error.
- Use `(run [name] agent "prompt" [:reads (...)] [:writes (...)] [:retries N] [:on-fail statement])`.
  Each call requires a nonblank prompt. Its output key defaults to the agent
  name. Explicit names must be unique across `run`, `gate`, `shell`, `run-script` and `run-file` in
  the file and cannot match any agent name. They never change the agent's
  identity. Use distinct names for independent calls, including in parallel.
- Refer to the result by its key: `{{output:draft}}` for required text,
  `{{output?:draft}}` for optional text (empty if absent) or `(output "draft")`
  in expressions.
  DFL does not write outputs to separate files but saves them in `journal.jsonl`
  for resumption. The journal can contain sensitive model text. DFL does not
  expand outputs recursively. An agent's output is visible only after the agent
  runs in the current file. Each `run-file` has its own namespace. The parent
  can pass its output as an argument. A later success with the same key
  replaces its output; a failed run does not. Empty output is valid if nothing
  references it. DFL does not capture output from an external `:agent-command`.
  A dry run substitutes `<output:draft>` for unavailable output.
- `run-file` runs a separate workflow with the same `run_id`, `artifacts`, `tmp`,
  and logs. The path must be relative to the current program workspace and
  must not contain `..`. Recursion and nesting deeper than 16 are prohibited.
  `(return [string-expr])` ends the innermost program and returns a string to
  its parent. `return` is prohibited in `parallel`. DFL does not expand
  `{{...}}` templates in `return`.
- [Document contracts](docs/language.md#document-contracts) use top-level
  `spec` declarations in workflows and libraries. Apply import rules separately
  to agents and specs. Bind `(file "p" :spec name)` or `(artifact "p" :spec name)`
  per call. Append literal rules to the task and check inputs before launch and
  outputs after success. `(validate name path [:on-fail statement])` checks an
  ordinary program-relative path or unannotated artifact without an agent.
  `check` checks declarations only. Dry runs check reached inputs and validations.
- `:retries` requires a contracted output. Positive budgets allow only missing
  contracted outputs and content violations to trigger corrections in the same
  private Pi or Codex session. Preserve session identity and budget on resume.
  Publish only the passing answer. Log `contract_error` per violation before
  the terminal handler. Never retry unrelated errors or start a replacement
  conversation for a correction.
- `run` checks that all declared `:reads` exist before starting the agent.
  Missing paths are errors unless marked `(optional ...)`. After the agent
  finishes, `run` checks that all declared `:writes` exist.
- In `:reads`, `:writes`, and expressions, `(artifact "name")` refers to
  `<workspace>/.dfl/runs/<run_id>/artifacts/name` for the current run.
  DFL creates a fresh `artifacts/` directory for each `run_id`. `tmp/` is
  unchecked scratch space. Plain string paths are relative to the agent's
  directory. Write final results to ordinary paths, not just to artifacts.
- `until` requires a positive `:max` and at least one step in its body.
- [for-in](docs/language.md#for-in) takes a literal string list or a string
  expression yielding a strict JSON array of strings. Validate the entire list
  once before the nonempty body. Preserve order and duplicates. Allow zero
  iterations in output analysis. The immutable local binding works in templates
  and `param`, cannot shadow inputs or outer bindings and must be passed
  explicitly to children.
- `:parallel` on `for-in` is a positive integer literal. Omitted or 1 means
  sequential execution with carried outputs. Larger values bound simultaneous
  iterations per loop; refill free slots, share files, isolate bindings and
  outputs from the entry snapshot, and merge changes in input order. Apply
  `parallel` gate and return rules, including the ban on child gates. On error
  stop scheduling, wait for started work and report the lowest failing index
  unless interrupted. Consume test mocks in input order. Dry runs skip loops
  whose sources depend on unresolved outputs.
- The validator requires version 1, unique agent names and
  a declared agent for every `run`. It statically checks the types and arity
  of built-in functions.
- In workflow `.dfl` files, artifact paths, `:workspace`, and `:log-dir` must
  be relative and contain neither `..` nor `~`. The configuration `:log-dir`,
  `--workspace`, `--log-dir`, and environment variables accept absolute paths
  and `~`.
- DFL checks the canonical form of every path it resolves (workspace, agents,
  artifacts, predicates, `run-file`, and run directories). A symlink that
  points outside the allowed base is an error. In expressions, `(artifact "...")`
  returns an absolute path inside the run's `artifacts/` directory.
- Pure built-in functions: `exists?`, `read-file`, `equal?` (two values of the
  same type, either `string` or `bool`), `starts-with?`, `contains?`, `not`,
  `and`, `or`, `concat`, `(artifact ...)`, `(output "agent")`.

## Run isolation and publication

- Only workflow headers accept `:isolate #t` (require isolation) or `#f`
  (require direct execution). Omission permits either. Resolve explicit CLI
  mode over config; if neither selects a mode, use the root requirement or
  default to direct. Reject conflicts before execution. Check `run-file`
  children against the inherited mode when loaded. Never accept `:auto-apply`
  in a workflow. `--no-auto-apply` alone does not select a mode.
- Keep automatic publication off by default. `--isolate` keeps the configured
  publication policy. `--auto-apply` implies isolation. `--no-auto-apply`
  retains isolation; `--no-isolate` disables both. Reject contradictory flags
  or config. Keep `exec` direct. Never publish dry runs. Only explicit
  manual apply may publish partial edits from stopped runs. `dfl apply ID`
  prevents resume and does not approve a pending gate. Use `p` (з) for
  dashboard Apply and for Apply in the exit warning, and `d` (в) for Discard.
- All steps share the private workspace. Keep a single launch baseline for
  `dfl diff ID` and Changes, not per-step Git checkpoints. Resume uses the
  journal, keeps partial edits and saves publication overrides. Discard ends
  recovery without undoing published changes.
- Separate execution and publication status. One-time apply (manual or automatic)
  requires the original repository and branch. Three-way merge the launch
  snapshot, current worktree (ours) and isolated result (theirs). Check all
  paths before writing. Refuse unsafe paths, an already unmerged index or loss
  of unique staged changes on conflicting paths.
- Clean publication leaves the index untouched. Keep interrupted publication
  recoverable. Published changes are managed externally through Git. Never
  republish a run, including an older run whose publication was undone.
- On merge conflicts, publish all changes, write unmerged Git stages only for
  conflicting paths and report `apply_conflict` with a nonzero exit. Mark text
  conflicts, keep the modified side for delete/modify and ours for binary.
  `conflicted` remains terminal after Git resolution: no apply or resume. See [publication rules](docs/runtime.md#recover-or-publish-isolated-work).

## Working directories and logs

- The default base is the current working directory (cwd) from which `dfl`
  was started.
- Workspace precedence: `--workspace` → `(dfl 1 :workspace ...)` →
  `agent :workspace` (default: cwd).
- Log directory precedence: `--log-dir` → `$DFL_LOG_DIR` →
  `(dfl 1 :log-dir ...)` → `:log-dir` in `init.dfl` → the default,
  `<workspace>/.dfl/runs/<run_id>/logs`. An explicit override uses
  `<log_dir>/<run_id>`.
- Run logs default to `<workspace>/.dfl/runs/<run_id>/logs/`. This directory
  contains `run.jsonl` (DFL events), `NNN-agent.jsonl` (raw Pi events or
  normalized Codex events), and `*.stderr.log`.
- Each run has `<workspace>/.dfl/runs/<run_id>/{artifacts,tmp,logs}` plus
  `journal.jsonl` (an append-only journal for resumption) and `.lock` (an
  advisory `flock` file with the PID for diagnostics). The OS releases the
  lock when the process exits. The agent receives `DFL_RUN_DIR`,
  `DFL_ARTIFACTS_DIR`, and `DFL_TMP_DIR`.
- For resumable direct and isolated runs, keep opaque source files in
  `<run_dir>/sources/` indexed by `journal.jsonl`. Snapshot the root and all
  transitive static dependencies at startup, including `run-script #"…"` and
  `run-file #"…"`. Snapshot workspace and artifact `run-file` children and
  their static dependencies on first load. Resume, gate and Retry reuse
  saved sources; Rerun loads fresh sources. Keep live checks for workspace and
  artifact scripts and preserve the original checks for older journals.
- Journal the validated `for-in` list and track nested progress by input index,
  not value or completion order. Resume and Retry restore partially completed
  loops and deterministic outputs. Rerun evaluates the list afresh.
- `dfl resume <run_id> [--workspace <dir>] [--output ...] [--auto-apply|--no-auto-apply]` restores the
  parameters, workspace, log directory, models, and adapter settings saved in
  `journal.jsonl`. It does not reread the configuration or environment. It
  skips completed steps
  and retries the interrupted step. On SIGINT or
  SIGTERM, DFL sets a cancellation flag, sends SIGTERM/SIGKILL to the child
  process group, records status `interrupted`, and exits with code 130.
  If the header specifies `:workspace`, DFL writes a locator at
  `<base>/.dfl/runs/<run_id>.locator`. Execution is guaranteed at least once:
  DFL does not roll back file changes and runs the interrupted step again.

## Configuration and adapters

- The configuration is also a DFL file: `(dfl 1)` followed by `set` and
  `adapter` forms. The `set` keys are `:format-width`, `:log-dir`, `:isolate`, `:auto-apply`,
  `:diff-command`, `:notifications`, `:bell`, `:agent-timeout`, `:bash-timeout`,
  `:models`, `:agent-vars`,
  `:adapter`, `:pi-command`, `:pi-flags`, and `:agent-command`. The configuration
  does not support `:workspace` or `:dry-run`. Set the workspace with
  `--workspace`, the header, or the agent. Dry runs are CLI-only.
  `:pi-flags` sets global flags for agents from the allowlist of less common
  Pi flags.
- `:models` defines one list of profiles per adapter. Each profile has the form
  `(name "specific-model" ["thinking"])`. If `:models` is present, the list
  must include `fast` and `smart`. Other profiles, including `default`, are
  optional. Repeated `set :models` forms and duplicate names are errors.
  Keep specific models and default thinking levels in `init.dfl`. Workflows
  refer to profile names. Thinking level precedence: the agent's explicit
  `:model ("name" "level")` → the profile's level → the level in `:agent-vars`.
- Write built-in adapters in Rust (`src/adapters/<name>.rs`) without Bash, jq,
  or external crates. The built-in adapters are `pi` (default) and `codex`.
  `:agent-command` runs an external adapter through `sh -c` only when no
  adapter is explicitly selected.
- Only configuration files support `(adapter pi ...)` and `(adapter codex ...)`.
  Both accept optional `:command`, `:flags`, and `:models` fields. Do not
  duplicate Pi fields with the top-level `:pi-command`, `:pi-flags`, or
  `:models` keys. `:agent-vars` is global. Adapter sections do not select an
  adapter. To select Codex, use `(set :adapter "codex")`.
- Codex command precedence: `--codex-command` → `$DFL_CODEX_CMD` → `:command`
  in the Codex section → `codex`. Specify only an executable with no spaces.
  Only `:flags` in the Codex section accepts `--yolo`. It disables confirmations
  and sandboxing. Do not enable it without explicit consent. Codex ignores
  `:tools`, `:exclude-tools`, and `:pi-flags`. DFL uses the results of
  `mcp list --json` to disable servers not listed in `:mcp`.
- Start a private `codex app-server --stdio` per attempt. Each call starts
  its own thread, ephemeral unless corrections are enabled. Corrections use
  `thread/resume` with the exact ID on a fresh server. Send model and
  instructions in the thread request and the prompt in `turn/start`.
  MCP discovery and the server share the original `CODEX_HOME` without a
  profile when `auth.json` exists. Otherwise use a private temporary home
  with copied or empty `config.toml` and individual user skill links for
  default discovery. Never copy credentials. Preserve the home and check
  configuration continuity for corrections.
- Log normalized Codex events for the current turn, not the RPC transcript,
  resumed history or raw reasoning. Keep live Pi and Codex previews bounded
  in Details. Show partial tool output only in expanded logs and public
  thinking summaries only on request. Never publish previews as answers.
- Explicit adapter selection: CLI `--adapter` → `$DFL_ADAPTER` → `:adapter`.
  Without an explicit selection, DFL uses `:agent-command` if set, otherwise
  `pi`. Pi command precedence: CLI `--pi-command` → `$DFL_PI_CMD` →
  `:pi-command` → `$PI_BIN` → `"pi"`. DFL parses the command string into
  arguments without a shell and checks all arguments after the executable
  against the `:pi-flags` allowlist.
- `check`, `run`, `exec` and `fmt` (unless `--width` is set) load the
  configuration at startup. Path precedence: `--config` →
  `$DFL_CONFIG` → `$XDG_CONFIG_HOME/dfl/init.dfl` → `~/.config/dfl/init.dfl`.
- Settings precedence: CLI → environment variables (`DFL_ADAPTER`,
  `DFL_PI_CMD`, `DFL_AGENT_CMD`, `DFL_LOG_DIR`) → configuration file.
- The built-in `pi` adapter starts `pi` directly with `--mode json` and
  `--no-session` unless corrections are enabled,
  adds system prompts, instructions, and tools, writes JSONL and stderr to
  logs, and prints a summary without jq. The agent receives `DFL_AGENT_NAME`,
  `DFL_AGENT_PROMPT`, `DFL_AGENT_SYSTEM_PROMPT`, `DFL_AGENT_INSTRUCTIONS`,
  `DFL_AGENT_MODEL`, `DFL_AGENT_THINKING`, `DFL_AGENT_READS` and
  `DFL_AGENT_WRITES` (resolved absolute paths), `DFL_AGENT_TOOLS`,
  `DFL_AGENT_EXCLUDE_TOOLS`, `DFL_AGENT_MCP`, `DFL_AGENT_SKILLS` (absolute
  paths), `DFL_AGENT_TOOLS_SET`, `DFL_AGENT_MCP_SET`, `DFL_AGENT_SKILLS_SET`,
  `DFL_WORKSPACE`, `DFL_RUN_DIR`, `DFL_RUN_LOGS_DIR`, `DFL_ARTIFACTS_DIR`,
  `DFL_TMP_DIR`, and the logging variables `DFL_RUN_ID`, `DFL_STEP`,
  `DFL_STEP_LOG`, and `DFL_RUN_LOG`. DFL does not pass `DFL_LOG_DIR` to the
  agent so that nested `dfl` runs do not write logs inside the parent run's
  log directory.

## Versioning and releases

- Follow the [versioning policy](CHANGELOG.md#versioning-policy). Record
  user-visible changes under `Unreleased` in the same change. Do not bump
  versions, create a release commit, tag or push as part of normal development.
  A request to commit or push is not a request to release.
- When asked to prepare a release, choose one bump for all changes since the
  last release. Flag any incompatibility and describe the migration. Confirm
  the target before a breaking release or the first stable release.
- Use `Cargo.toml` as the source of truth. Update the package version there
  and let Cargo refresh the `dfl` entry in `Cargo.lock`. For every release, set
  `metadata.version` in `.agents/skills/dfl/SKILL.md` and `version` in
  `editors/vscode/package.json` to the same package version, even if only
  one component changed. `make verify` checks both values. Do not hardcode versions in install paths.
  Do not change the lockfile format, Rust toolchain requirement, language
  header or journal version just to match the package version.
- Move the released entries under `## X.Y.Z — YYYY-MM-DD` using the release
  date. Keep an empty `## Unreleased` above it. Run the development checks
  below, verify `dfl version` after installation and check the bundled versions
  and install paths. If tagging is requested, tag the release commit `vX.Y.Z`.
  Never move a published tag or reuse a released number.

## Development rules

- **Rust standard library only.** Do not add crates without an explicit
  request. The project must build without external dependencies. Implement
  new adapters as modules in `src/adapters/`, not as Bash scripts.
- Route all errors through `src/error.rs` (`Error` with a phase and `Span`).
  Write new messages in English and give clear context.
- After changing workflows, libraries, test suites or configuration, run `dfl fmt FILE...`, then
  `dfl check FILE` for each file. For read-only reviews use `dfl fmt --check`.
  The [formatter](docs/runtime.md#dfl-fmt) checks input syntax without running
  steps. Preserve comments, form order and parsed values. Sort items within
  each `include` by path then prefix. Keep it idempotent with
  two-space indentation. All modes target 80 columns by default. In `init.dfl`,
  `(set :format-width 100)` sets a positive integer target (last value wins).
  `--width N` skips all settings, even with `--config`.
- Run Make targets from the repository root. Bare `make` prints help only.
  Use Cargo directly for individual builds and tests. Use `cargo run -- doctor`
  to check the working tree rather than an older installed binary.
- Edit `docs/language.md` and `docs/runtime.md` as the originals. Before running
  `make sync-docs`, check for independent edits in both skill copies. Reconcile
  them first: the target overwrites both copies, not the originals.
- After changes, run `cargo fmt`, then `make verify`. Verification checks formatting,
  runs Clippy with warnings as errors and runs all tests. It does not fix files,
  sync docs or install anything. Without Make, run `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings` and `cargo test`. Fix failures and
  repeat verification before pushing.
- Put unit tests in the modules and integration tests in `tests/program.rs`.
  When changing behavior, add or update tests, including negative cases.
- An external AI agent writes workflows using `.agents/skills/dfl/SKILL.md`
  (the Agent Skills standard). There is no built-in meta-agent or `generate`
  form.
- When changing the language, CLI, or configuration, update all of the
  following in the same change: `docs/language.md`, `docs/runtime.md`,
  `README.md`, `AI_INSTALL.md`, `examples/*.dfl`, `.agents/skills/dfl/SKILL.md`,
  `.agents/skills/dfl/references/authoring.md`, the standalone copies of
  `language.md` and `runtime.md` from `docs/` in `.agents/skills/dfl/references/`
  (tests compare both copies with their originals), `editors/emacs/dfl-mode.el`,
  `editors/nvim/`, `editors/vscode/`, and the tests.
- After verification, use `make install` for the CLI and authoring skill.
  `make install-skill` links the entire skill directory to `~/.agents/skills/dfl`
  independently of `PREFIX`. Review skipped paths; never replace a user copy
  or redirect an existing link without permission. For CLI-only updates, use
  `make install-cli` (`cargo install --path . --root "$HOME/.local" --force`). To use a different
  root, pass `make install PREFIX="/path/to/root"` and verify the resulting
  `/path/to/root/bin/dfl version`. `PREFIX` is not the `bin` directory.
- Only install starter workflows on request. Run `make install-workflows`
  separately or `make install install-workflows` for both CLI and starters.
  The destination is `~/.dfl/workflows`, independent of `PREFIX`. On conflict,
  compare files and ask before replacing anything. Follow the checks in
  [AI_INSTALL.md](AI_INSTALL.md#install-the-starter-workflows).
- The user's Neovim highlighting files are in `~/.config/nvim` (`ftdetect/`,
  `ftplugin/`, `queries/dfl`, and `lua/plugins/dfl.lua`). The repository copies
  are in `editors/nvim/`. Update both locations when changing language keywords.
- The declarative VS Code extension (TextMate grammar) is in `editors/vscode/`.
  Install it locally with `make install-vscode`. For a custom location, pass
  `VSCODE_EXTENSIONS="/path/to/extensions"` on the Make command line. This
  links to the checkout; do not overwrite unrelated installations. Update the
  grammar when changing language keywords.
- Intentionally deferred: budgets, templates, LSP, and a custom
  Tree-sitter grammar. Do not implement these without a request.
