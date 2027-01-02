# DFL authoring checklist

Use the [language reference](language.md) for syntax and examples. See the
[runtime reference](runtime.md) for CLI flags, config, logs and adapter contracts.

Keep [roles and assignments](prompts.md) separate. See [configuration](configuration.md)
for adapter differences, [testing](testing.md) for mock suites and
[operations](operations.md) for launching and recovery.

## Start a workflow

This example passes text between agents without a handoff file. Both Pi
and Codex capture the final answer.

```scheme
(dfl 1 :name "Brief" :params ((topic :description "Subject of the brief")))
(agent writer
  :instructions "Write for readers who are new to the subject. Define technical terms.")
(agent editor
  :instructions "Remove repetition. Preserve the facts and qualifications."
  :restrictions "Do not add claims.")
(run writer "Draft a paragraph about {{topic}}.")
(run editor """
  Shorten this draft to two sentences:
  {{output:writer}}
  """)
(return (output "editor"))
```

- One workflow file defines one workflow; there is no `(process ...)` wrapper.
- Start with `(dfl 1)`; declare agents and statements at the top level.
- The language is closed: use only forms, options, and expressions from the
  specification. Never invent keys, variables, functions, macros, or
  `ask-human`.
- Include at least one statement. Use `seq` for ordered steps, `parallel`
  for independent branches, `if` for a choice and `until` with a positive
  `:max` for bounded retries. Use `log` for progress. There is no `generate`.
- Write each option once. Duplicate handling depends on the [form](language.md#find-a-form).
  For [agents](language.md#agent-declarations), repeated `:codex-flags` is a
  parse error; other options take the last value. Repeated [until](language.md#until)
  options also take the last value. Do not rely on this for other forms.

## Share agents and specs

- Start a [library](language.md#libraries-and-include) with `(dfl 1 :type library)`.
  Add at least one `agent`, `spec` or `include`, no steps. Only metadata may accompany
  `:type`. Use `:hidden #t` on a workflow to omit it from the launch picker,
  not to restrict access. Libraries are never runnable.
- Import all agents and specs unchanged with `(include #"lib/team.dfl")` or add a prefix
  with `(include (team #"lib/team.dfl"))`. Put the prefix first, without dots
  or `:as`. Multiple items can share one top-level `include`. Prefixes stack:
  use `(run team.qa.reviewer "Check the diff.")` and `{{output:team.qa.reviewer}}`.
  `include` accepts only workspace `"path"` and resource `#"path"` locators
  targeting `.dfl` files with `(dfl 1 :type library)`; artifact locators are
  rejected. Use `run-file` to execute another workflow; children import their
  own agents and specs.
- For `:system-prompt`, `:instructions` or `:restrictions`, use strings, a
  resource locator `#"rules.md"`, or `(concat #"rules.md" "Cite sources.")`.
  The old `(resource "path")` form is removed. UTF-8 resources keep
  trailing newlines. No separators or template expansion. Keep runtime
  expressions out of these options. In agent text `#"..."` means file contents;
  in file-target positions it means the bundled file's path.
- Review trusted dependencies. Locators are literal and relative: `"path"`
  resolves from the program workspace without `..`; `#"path"` resolves from
  the declaring file and is confined to its source root (`..` allowed inside
  the source root). The root workflow's source root is its file directory;
  resource-loaded sources inherit their parent source root; workspace-loaded
  sources use the program workspace; artifact-loaded sources use the run's
  artifacts root. Targets must be existing regular UTF-8 files, canonically
  confined, with no `~` or templates. Use `run-script #"task.sh"` to save a
  bundled script with the workflow. Workspace and artifact scripts remain
  live and must pass the original content and canonical target checks on resume.

## Write multiline prompts

Use [block strings](language.md#block-strings) to keep paragraphs and lists
readable. Put a newline immediately after the opening `"""`. Align the closing
`"""` with the least indented text. Each nonempty line must start with exactly
that prefix of spaces and tabs. DFL removes it, keeps extra indentation and
joins lines with LF. It adds no outer newlines. Write actual line breaks, not
`\n`: backslashes are literal. Use an ordinary quoted string with escapes if
a line of text would close the block. The same template rules apply to both.

## Declare inputs

- Prefer `:params`. Declare every external parameter used in prompts, gate
  instructions, `shell` commands, script arguments, `:env` values, child
  arguments and `param` expressions. Without a `:default`, a declared parameter is required. Pass `--param topic=DFL` or
  use `--prompt TEXT` for `prompt`. An empty `:params ()` rejects all inputs.
  Omit `:params` for open mode; a missing value fails when used.
- Parameter names use `[A-Za-z_][A-Za-z0-9_-]*`; `on-fail` is reserved.
  Invalid names and unmatched delimiters remain literal text. Defaults and
  metadata are not template-expanded.
- Expressions can read effective parameter values with `(param "name")`
  (string, defaults applied). With `:params`, the name must be declared by
  `:params` or bound by `for-in`; without `:params`, a missing value
  fails at runtime. `(fail "message")` aborts the current program with an
  explicit error; the message is non-empty literal text, not template-expanded.
  A parent `run-file :on-fail` can catch a child's `fail`; `fail` is allowed in
  `parallel` and fails that branch.
- Include `:name` and `:description` in the header when they help identify the
  workflow; `dfl info` prints them with declared parameters, and `dfl run`
  without a file shows them in the interactive picker, so give every declared
  parameter a `:description` and a sensible `:default` where possible.

## Repeat steps for each item

```scheme
(for-in task (read-file (artifact "tasks.json"))
  :parallel 3
  (run worker "Review {{task}} without editing files."))
```

- Use [for-in](language.md#for-in) with a literal list like `("A" "B")` or a
  string expression. For `(output "plan")`, ask for just a JSON array of
  strings, without fences or commentary. DFL validates the whole list once,
  keeps duplicates and skips the body for `[]`. Supply at least one step.
- Use `{{task}}` in templates or `(param "task")` in expressions. Choose a
  fresh name, distinct from parameters and enclosing bindings. Pass it to a
  child explicitly: `(run-file "check.dfl" :task "{{task}}")`.
- Omit `:parallel` or use `1` for sequential steps that need previous results.
  Use a larger positive literal only for independent iterations. They share
  files but not output updates. Keep gates (including child gates) and body
  returns out of concurrent loops. The last update in input order wins;
  there is no automatic collection. After a possibly empty loop, use
  `{{output?:worker}}` rather than requiring a body-only output.
- Dry runs skip unresolved output sources. Use `dfl test` for mock lists and
  responses in input order. Resume and Retry reuse the saved list; Rerun
  reads a new one.

## Pass text or files between steps

- Keep `:workspace` and other reusable settings on `agent`. Put the nonblank
  prompt string (no `:prompt` keyword), `:reads`, `:writes` and `:on-fail` on
  each `run`. Only the prompt is required after the agent name.
- After `(run writer "Draft a note.")`, use `{{output:writer}}` in later prompts,
  `shell` commands, `run-script` `:args`/`:env` values or `run-file`
  arguments. Use `(output "writer")` in expressions. Missing or empty output
  fails a required reference; `{{output?:writer}}` expands to an empty string
  instead.
- To keep independent answers, name calls: `(run intro writer "Write an intro.")`
  sets only `intro`, not `writer`. Explicit names must be unique across `run`,
  `gate`, `shell`, `run-script` and `run-file` and cannot match agent names. Read sibling results only
  after `parallel` finishes. Use separate file paths for concurrent writes.
- Outputs belong to the current file. The last success for a given name
  replaces its previous value. DFL does not capture external `:agent-command` output.
  Omitting `:writes` does not prevent file changes.
- Paths inside `.dfl` files (`:workspace`, `:log-dir`, `:reads`, `:writes`,
  `:skills`, artifacts, `exists?`/`read-file` paths) are relative, without
  `..` or `~`; header and agent workspaces are confined to their parent base.
  Workspace locators `"path"` also forbid `..`; resource locators `#"path"`
  resolve from the declaring file, may use `..` inside the source root, and
  are canonical-confinement checked; `(artifact "path")` resolves in the
  run's artifacts root.
- Keep the bases straight: `run` reads/writes and agent `:skills` resolve
  from the agent workspace; `gate` and `validate` ordinary strings, `exists?` and
  `read-file` paths resolve from the program workspace; `(artifact "name")`
  resolves inside the current run's artifacts directory. `run-file` and
  `run-script` accept workspace, resource and artifact locators; `include`
  accepts workspace and resource locators only. String operations (`equal?`,
  `starts-with?`, `contains?`, `concat`) operate on values, including
  `(read-file ...)` and `(output ...)`.
- Absolute paths and `~` are allowed only in `init.dfl`, CLI flags, and
  environment variables. Explicit CLI/env/config log roots are not confined;
  a workflow-header `:log-dir` is relative to the base workspace and confined.
- Use `(artifact "name")` for run-scoped handoff files; write final results
  needed after the run to ordinary workspace paths.
- Non-optional declared `:reads` inputs must exist before running; a read path
  marked `(optional ...)` may be absent and is then omitted from the agent's
  inputs. Declared `:writes` are verified after the agent finishes.

## Check Markdown or JSON documents

```scheme
(dfl 1)
(spec decision
  :format markdown
  :title "Review"
  :sections ((section "Verdict" :enum ("PASS" "FAIL"))
             (section "Findings" :nonempty #t)))
(agent reviewer)
(run reviewer "Review the changes in patch.diff."
  :reads ("patch.diff")
  :writes ((file "review.md" :spec decision))
  :retries 1)
```

- Use a [spec](language.md#document-contracts) when exact H1 and ordered H2
  headings matter. Choose at most one body rule per section: `:nonempty`,
  `:min-items` or `:enum`. Use `:required #f` to permit omission. Section
  `:instructions` guide the writer but are not checked. A valid `FAIL` verdict
  is not approval. Keep the decision separate from structural validation.
- For JSON, use `(spec review :format json :schema #"schemas/review.schema.json")`
  instead of Markdown options. Bundle the schema relative to the declaring
  file or use inline JSON in an ordinary or block string. Review its literal text: DFL includes
  it in the task. `dfl check` rejects unsupported [schema keywords](language.md#json-schemas).
  Set `type` explicitly, list mandatory fields under `required` and use
  `additionalProperties: false` to reject extra fields. Require strict UTF-8
  JSON without duplicate keys or code fences. Use JSON Pointers in errors
  to locate failing values. Bind with `(file "review.json" :spec review)`.
- Bind the spec on each producer and consumer. Use `file` for the agent
  workspace or `(artifact "review.md" :spec decision)` for a handoff. DFL
  adds the rules to the task. An optional read may be absent, not invalid.
  For a standalone check, use `(validate decision "review.md")` relative to
  the program workspace or `(validate decision (artifact "review.md"))`.
- Use `:retries` only with a contracted output. Positive counts allow Pi or
  Codex to correct missing or invalid documents in the same conversation,
  not to recover from adapter errors. External commands cannot continue.
  `:on-fail` runs once after terminal failure. A dry run checks inputs and
  reached validations against real files. It cannot supply skipped writes.

## Ask for an external decision

Place a [gate](language.md#gate) before the work that requires approval:

```scheme
(gate review "Check the scope of plan.md."
  :reads ("plan.md")
  :on-revise (run writer "Update plan.md: {{output:review}}"
               :reads ("plan.md")
               :writes ("plan.md")))
```

- Use `:reads` for reviewed inputs and `:writes` for files required on
  approval. Bind contracts as needed. Only offer revisions when a handler
  can act on feedback. Use `{{output?:review}}` for optional comments:
  approval without a comment clears revision feedback. Rejection runs
  optional `:on-reject` cleanup and stops the entire run.
- Keep gates out of `parallel`, including children, and do not `return`
  from a handler. Use `dfl run`, not `exec`. Dry runs do not suspend.
  In tests use `mock-gate`, never a real decision.
- In foreground terminal text mode, `dfl gate` opens **Pending gates**.
  Use `[↑/↓]` to select, `[/]` to search, `[Enter]` to open and `[q]` or `[Esc]`
  to close.
  `dfl run`, `dfl resume` and `dfl gate ID` open full-screen review after
  the engine releases the run lock. Scroll with `[↑/↓]` and switch materials
  with `[←/→]` or `[Tab]`. `[d]` toggles details. `[e]` edits the selected declared
  write and refreshes afterward. `[f]` refreshes directly. Review the new request.
- Check the header for direct or isolated execution and, if isolated, manual
  or automatic publication. **[3] Changes** opens a read-only workspace diff.
  Scroll with `[↑/↓]`; press `[Esc]` or `[3]` to return. Gate review has no
  apply or discard actions. **[4] Artifacts** lets you inspect run files;
  only files declared writable by the current gate may be edited.
- For [gate choices](language.md#gate-choices), use stable IDs, for example
  `:choices ((unit "Unit tests" :recommended #t) (docs "Documentation"))`.
  Alternatively use a workspace string or `(artifact "checks.json")` for a
  JSON array of `id`, `label` and optional `description`, `recommended` fields.
  Use `:multiple #t` for several answers or `:custom #t` for multiline Other
  (also valid alone). Refresh reloads the list. Recommendations preselect
  items, not decisions. Toggle multiple items with `[Space]`, then confirm
  with `[Enter]`. Output joins IDs in declaration order and any custom text
  with newlines. Use `(selected? "checks" "unit")` for exact membership;
  absent selections and custom answers do not match.
- At ordinary gates `[a]` approves without directly publishing changes.
  `[c]` requests changes with required feedback, `[r]` rejects
  with an optional reason and `[q]` suspends (exit `3`). In the inline field
  for `[c]` or `[r]`, use `[←/→]` to move, `[Enter]` to submit and `[Esc]` to cancel.
- For automation, use `--output jsonl` throughout. Explicit gate actions and
  non-TTY commands never prompt for decisions. On `gate_pending` (exit `3`),
  retain the workspace and run ID. Inspect
  [`dfl gate ID --output jsonl`](runtime.md#dfl-gate), present the actual
  materials, instructions and choices, and wait for an explicit decision.
  Questions are not decisions. Get permission before editing. Refresh after
  changing inputs, then show the new revision before asking again.
- For choice approval, inspect `choices.items`, `choices.multiple` and
  `choices.custom`. Pass `--select ID` once per chosen ID and `--custom TEXT`
  for Other as permitted. Do not send an approval comment or `--file`.
- Relay the chosen action and faithful feedback with `--request RID`. Never
  apply an earlier answer to a new request. Follow execution until another
  request or a terminal outcome. Rejection exits `4` without undoing edits.
  Never substitute `dfl apply ID` for approval: on a stopped isolated run
  with publication pending it publishes partial edits and prevents resume.

## Run a shell command or script

Check [native forms](language.md#find-a-form) first. Use `if` and `exists?`
for presence, `spec` and `validate` for supported document checks, `for-in`
for iteration and `until` for bounded review. Do not implement those in a
shell loop, Python driver or agent prompt. Use `shell` for an external
operation such as `(shell "cargo test")`. Commands are not sandboxed.
Put input in the environment, not directly in the command string:

```scheme
(dfl 1 :params ((revision :default "HEAD")))
(shell commit "git rev-parse --verify --end-of-options \"$REVISION\""
  :env (("REVISION" "{{revision}}")))
(return (output "commit"))
```

- A shell step is written inline where a statement is allowed:
  `(shell [name] "command" [:timeout "5m"] [:env (("NAME" "value") ...)]
  [:on-fail <stmt>])`. There is no `:args` option. The optional name captures
  stdout as an output; names share the agent output namespace, use
  `[A-Za-z_][A-Za-z0-9_-]*` (`on-fail` reserved), and must be unique in the
  file. Stdout must be UTF-8; trailing `\r`/`\n` is removed and
  empty/whitespace-only stdout means no output. Non-zero exit or timeout is a
  step error; `:on-fail` catches it and the failed step does not update its
  output. Command and `:env` values are template-expanded. Prefer `:env` for
  parameters/model outputs that may contain shell metacharacters, and quote
  shell variables (`"$NAME"`); `:env` names must match
  `[A-Za-z_][A-Za-z0-9_]*`, be unique, and not start with `DFL_`. Shell steps
  run `bash -c` with stdin `/dev/null` in the program workspace; the runner
  reuses the legacy Bash log naming (`NNN-bash.stdout.log`/`.stderr.log` may
  remain), and the named output is saved in the journal for resume.

Only introduce a script when native forms and existing commands do not
suffice. Explain the missing operation, keep its interface small and test
its failure path. For example, a helper can extract a JSON string array
from a proprietary format; DFL should still iterate over it. `run-script`
passes arguments directly. The following illustrates argument passing to
an existing bundled script, not a reason to create a greeting script:

```scheme
(dfl 1 :params ((name :default "world")))
(run-script greeting #"scripts/greet.sh" :interpreter "bash" :args ("{{name}}"))
(return (output "greeting"))
```

- `(run-script [name] locator [:interpreter "exe"] [:args ("..." ...)]
  [:env (("NAME" "value") ...)] [:timeout "5m"] [:on-fail <stmt>])` accepts
  workspace `"path"`, resource `#"path"` or artifact `(artifact "path")`
  locators. The target must be an existing regular file; resource locators are
  checked and fingerprinted at load/check time, while workspace and artifact
  locators resolve at runtime. Script contents are never template-expanded.
- With `:interpreter`, DFL runs `<interpreter> <script> <args...>` by direct
  OS execution. The interpreter is one nonblank executable name or path without
  whitespace; DFL does not split it or invoke a shell. Without `:interpreter`,
  DFL executes the script file directly (OS shebang and executable bit apply).
- Each `:args` string is template-expanded and becomes exactly one argv item;
  spaces and quotes stay inside that item. `:env` values are template-expanded
  and applied after DFL variables, with the same `:env` key rules as `shell`.
  The script runs in the program workspace under the same process-group
  timeout/cancellation supervision as `shell`; named stdout capture follows
  the same UTF-8 and trimming rules. Failures and timeouts can use `:on-fail`.
  Dry-run resolves and previews the step without spawning the script.

## Call a child workflow

```scheme
(dfl 1)
(run-file result "brief.dfl" :topic "DFL")
(return (output "result"))
```

Resolve a workspace child `"brief.dfl"` from the current program workspace;
`#"child.dfl"` resolves from the declaring file and source root, and
`(artifact "child.dfl")` resolves in the current run's artifacts directory.
Resource children are loaded, validated and fingerprinted at check time;
workspace and artifact children are loaded at runtime. All targets must end in
`.dfl` and name a workflow, not a library. Pass the child's parameters
explicitly. It shares the run directories and agent defaults, not the parent's
outputs. Recursion is forbidden; nesting is limited to 16 levels.

- A child workflow returns a value to its parent with `return`:
  `(return)` exits successfully without output, and `(return <string-expr>)`
  stops the current program and returns the evaluated expression (for example
  `(return (output "review"))`, `(return (concat ...))`, or a literal).
  Recognized placeholders in `return` are invalid; use expressions such as
  `(output "name")`. The parent captures the value by naming the step:
  `(run-file result "child.dfl" ...)`; the name shares the output namespace
  with agents, named `run`, named `shell`, named `run-script` and named
  `run-file` steps and is used as `{{output:result}}` /
  `(output "result")`. A child without an executed `return`, or with an
  empty/whitespace value, succeeds with no output (required references fail
  at runtime, optional ones expand empty). `return` is not allowed inside
  `parallel` or a concurrent `for-in` body; it is valid in `if`, `seq`,
  `until`, sequential `for-in` and `:on-fail` fallbacks outside those contexts.

## Validate changes

After creating or editing files, run [`dfl fmt`](runtime.md#dfl-fmt) on the
changed files first, for example `dfl fmt brief.dfl init.dfl`. For review only,
use `dfl fmt --check brief.dfl init.dfl` instead. Do not edit files in a review.
Formatting checks input syntax without executing steps. All modes use the
startup config (`--config`, then `$DFL_CONFIG`, then the standard path).
Use `(set :format-width 100)` in `init.dfl` to change the 80-column target.
Use a positive integer. The last setting wins. `dfl fmt --width 100 brief.dfl`
skips settings entirely, even if you also pass `--config`.

Then run `dfl check` for each file. After each fix, repeat formatting and
validation. Report changed paths, checks and issues. From the repository root,
`cargo run --` can replace `dfl`.

```sh
dfl check init.dfl --config init.dfl
dfl check brief.dfl --config init.dfl --adapter pi
dfl check brief.dfl --config init.dfl --adapter codex
dfl info brief.dfl
dfl view brief.dfl --output graph  # Print a flowchart without opening the viewer.
```

- Expect `ok` or `✓`. Check each intended adapter. DFL loads the startup
  config first. Use `--config` to avoid ambient settings. A target with a
  top-level `set` or `adapter` is a config. A header alone is valid at startup
  but fails as a workflow check.
- Config checks validate section commands and flags, the selected adapter
  and its global model reference. CLI or environment adapter overrides also
  apply to the target config. Workflow checks use the startup selection.
- `dfl doctor --config init.dfl --adapter pi` checks local setup, not workflow
  files. Select the intended adapter. Report warnings even on exit `0`; the
  check does not verify credentials, model availability or actual writes.
- `dfl help` lists commands. Use `dfl help test` for suite discovery options.
- `dfl version` reports the CLI package version, not the `(dfl 1)` language version.
- `dfl check` validates `shell` command presence, `run-script` target
  locator/interpreter/args, `:timeout` syntax, `:env` names/duplicates,
  template placeholders, output-name uniqueness, `fail` message presence, and
  `(param ...)` names/declarations; it cannot execute shell commands or
  scripts.
- `fmt` sorts items within each `include` without loading dependencies.
  `check` validates all nested libraries and resources and validates
  resource-located `run-file` children. Check workspace/artifact child files
  separately. `check` does not resolve skills, open workspace/artifact child
  workflows, build agent arguments or validate the legacy `:pi-command` tail.

### Preview the steps

```sh
dfl run brief.dfl --config init.dfl --adapter codex --dry-run \
  --workspace "$(mktemp -d)" --param topic=DFL
```

- Supply required parameters and stage inputs, skills and child files in
  the isolated workspace. Dry-run creates `.dfl/runs/<run_id>/{artifacts,tmp}`.
  It resolves skills and checks required reads for reached steps. It runs no
  agents, shell commands or scripts and skips write checks. A downstream read
  can fail because its producer did not write the file. Output placeholders
  can affect control flow.
- Inspect `pi argv` (including `--provider` and MCP conflicts) or `codex argv`
  (static app-server arguments). Check model and instructions separately:
  Codex argv excludes RPC fields and dynamic MCP overrides. With `--output jsonl`, `dry_run.argv`
  excludes the prompt for either built-in adapter and is `null` for external
  commands. A preview cannot verify executable or model availability.
