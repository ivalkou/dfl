# DFL Language Specification (v1)

DFL (Dark Factory Language) is a closed S-expression DSL for describing AI-agent
workflows. One `.dfl` file is one program (one workflow). This document is the
normative specification of the language. Configuration, CLI, environment,
logging, output schemas, the interactive picker, and adapter contracts are
specified in `docs/runtime.md` from the repository root.

The language is intentionally small and closed: only the forms, options,
functions, and literals described here are accepted. There are no
user-defined variables, functions, macros, `define`, `lambda`, `eval`,
`ask-human`, or `(process ...)` wrapper. Unknown forms, keys, functions, and
literals are rejected by the parser or validator. Execution is
non-interactive.

## Lexical syntax

Input is UTF-8 text. Whitespace separates tokens. A `;` outside a string starts
a comment through the end of the line.

Atoms are:

- Lists: `(` forms `)`; an unclosed list or unmatched `)` is a parse error.
- Symbols: any atom token that is not classified as another literal.
- Keywords: `:` followed by a non-empty name, for example `:prompt`. An empty
  keyword `:` is a parse error.
- Strings: double-quoted strings with escapes `\n`, `\t`, `\r`, `\\`, `\"`,
  and `\0`. A literal newline inside a string is part of the string value.
  Unknown escapes and unterminated strings are parse errors.
- Booleans: exactly `#t` and `#f`. Any other `#...` atom is a parse error.
- Integers: optional `-` followed by one or more decimal digits, within the
  signed 64-bit `i64` range. A leading `+` is not accepted as an integer
  prefix; such tokens are symbols. Out-of-range integers are parse errors.
- Quote `'` and quasiquote `` ` `` are not supported and are parse errors.

Strings support R7RS-style line continuation. A backslash `\` followed by
zero or more spaces/tabs, then LF (`\n`) or CRLF (`\r\n`), then zero or more
spaces/tabs at the start of the next line removes all of those whitespace
characters and the line ending from the value. A lone CR after `\` is a parse
error. Spaces before the backslash are ordinary characters and are preserved:

```scheme
(agent writer
  :prompt "First line \
           continues here")
;; value: "First line continues here"
```

## Program and header

```ebnf
program      = "(dfl" "1" header-opt* ")" top* ;
header-opt   = ":workspace" string
             | ":log-dir" string
             | ":name" string
             | ":description" string
             | ":author" string
             | ":params" "(" param-decl* ")" ;
param-decl   = "(" symbol param-opt* ")" ;
param-opt    = ":default" string | ":description" string ;
top          = agent | stmt ;
```

The first form must be `(dfl 1 ...)`. The version must be the integer `1`.
Header options are keyword/value pairs after the version:

- `:workspace`: relative path to the program working directory (see Paths and
  workspaces). It must be a non-empty relative path with no `..` component.
- `:log-dir`: relative path overriding the log root for this file. It has the
  same path restrictions as `:workspace`; precedence and resolution are in
  `docs/runtime.md`.
- `:name`, `:description`, `:author`: optional workflow metadata. Non-empty
  strings (after trimming). They are not template-expanded, do not affect
  execution, and are printed by `dfl info` and the interactive picker.
- `:params`: declares the input parameter contract (see Parameters and
  templates). Each declaration is `(name [:default "value"] [:description
  "text"])`. The name is a symbol matching the parameter-name grammar below.
  Duplicate names, unknown keys, duplicate keys, and empty `:description`
  values are validation errors; `:default` is an arbitrary string. Without
  `:params`, the workflow runs in open parameter mode.

Unknown header keys, duplicate header keys, and missing header values are
parse errors. Header options are not repeated; each may appear at most once.

After the header, every top-level form is either an agent declaration or a
statement. Agents may appear before or after statements; all declared agents
are visible to every statement in the file. The validator requires at least
one statement (a file with only agent declarations is invalid). Agent names
must be non-empty, unique, and declared only at top level.

## Agent declarations

```ebnf
agent        = "(" "agent" symbol agent-opt* ")" ;
agent-opt    = ":prompt" string
             | ":system-prompt" string
             | ":instructions" string
             | ":model" model-ref
             | ":workspace" string
             | ":reads" "(" read-path* ")"
             | ":writes" "(" path* ")"
             | ":tools" "(" tool* ")"
             | ":exclude-tools" "(" tool* ")"
             | ":mcp" "(" server* ")"
             | ":skills" "(" string* ")"
             | ":pi-flags" "(" string* ")"
             | ":codex-flags" "(" string* ")" ;
path         = string | "(" "artifact" string ")" ;
read-path    = path | "(" "optional" path ")" ;
model-ref    = symbol | string | "(" (symbol | string) string ")" ;
tool         = symbol | string ;
server       = symbol | string ;
```

The agent name is a symbol and must be non-empty (after trimming) and unique.
`:prompt` is required; every other option is optional. Duplicate agent options
are currently accepted by the parser with the last occurrence winning,
including `:reads`/`:writes` lists (they are replaced, not appended). Unknown
keys, missing values, and values of the wrong type are parse errors.

| Option | Value | Rules and semantics |
| --- | --- | --- |
| `:prompt` | string | Required. Must not be empty after trimming. Template-expanded for each run (parameters and captured outputs). |
| `:system-prompt` | string | Must not be empty after trimming if present. Replaces pi's base system prompt. Not template-expanded. |
| `:instructions` | string | Must not be empty after trimming if present. Appended persistent role/system instructions. Not template-expanded. |
| `:model` | model-ref | Model-profile reference with optional thinking override (see Models and agent context controls). |
| `:workspace` | string | Relative path of the agent working directory, resolved inside the program workspace and required to exist at run time. |
| `:reads` | list of read-path | Declared inputs, resolved relative to the agent workspace or the current run's artifacts directory. Checked before the agent runs. |
| `:writes` | list of path | Declared outputs, resolved the same way. Checked after the agent completes, except in dry-run. `(optional ...)` is not allowed here. |
| `:tools` | list of tool names/patterns | Allowlisted pi tools. Absent: pi defaults; empty list: no tools (`--no-tools`). Entries must be non-empty and must not start with `+` or `-`. |
| `:exclude-tools` | list of tool names/patterns | Passed as pi tool exclusions after the allowlist. Same non-empty/no-modifier rules. |
| `:mcp` | list of server names | Allowlist of MCP servers (see MCP rules below). Each name must be non-empty and contain only `[A-Za-z0-9_-]`. |
| `:skills` | list of paths or `skill:<name>` references | Both adapters: omit for default discovery, use `()` to suppress the automatic catalog, or list skills to select them explicitly. See below for adapter differences. |
| `:pi-flags` | list of flag strings | Extra Pi flags from the allowlist below. Only Pi applies them. |
| `:codex-flags` | list of flag strings | Agent-only option. Only Codex applies these flags: `--subagents`, `--no-subagents`, `--strict-config`. |

Path strings in `:reads`, `:writes`, `:skills`, artifacts, and the header
`(dfl 1 :workspace ...)`/`:log-dir` are validated as non-empty relative paths:
no leading `/`, `\`, or `~`, and no `..` component using either `/` or `\`.
In `:skills`, an entry beginning with `skill:` is a skill name reference, not
a path; a path whose literal name starts with `skill:` can be written with a
leading `./` (for example `"./skill:foo"`).
`(artifact "name")` refers to a path inside the current run's artifacts
directory; its inner string follows the same relative-path rules. A plain
string path is relative to the agent working directory. `(optional path)` is
allowed only in `:reads`, may contain a string path or `(artifact ...)`, and
may not be nested.

`:system-prompt` and `:instructions` are passed through as strings. DFL checks
only that they are non-empty; the built-in pi adapter forwards them as flag
values, and pi itself interprets a value as text or as a file path. DFL never
template-expands either value.

## Statements and control flow

```ebnf
stmt         = run | run-file | log | fail | bash | return | seq | parallel | if | until ;
run          = "(" "run" symbol on-fail? ")" ;
run-file     = "(" "run-file" symbol? string string? (param | on-fail)* ")" ;
return       = "(" "return" expr? ")" ;
param        = ":" symbol string ;
on-fail      = ":on-fail" stmt ;
log          = "(" "log" string ")" ;
fail         = "(" "fail" string ")" ;
bash         = "(" "bash" (symbol string | string) bash-opt* ")" ;
bash-opt     = ":timeout" string
             | ":env" "(" env-decl* ")"
             | on-fail ;
env-decl     = "(" string string ")" ;
seq          = "(" "seq" stmt+ ")" ;
parallel     = "(" "parallel" stmt+ ")" ;
if           = "(" "if" expr stmt stmt? ")" ;
until        = "(" "until" expr until-opt* stmt+ ")" ;
until-opt    = ":max" integer | ":on-limit" stmt ;
```

All statement forms are valid only at top level or nested inside another
statement; an agent declaration is not a statement. Unknown statement forms,
missing values, and malformed special forms are parse errors.

- `run <agent>` runs a declared agent. The validator requires the named agent
  to exist in the file. The interpreter resolves the agent's model, workspace,
  skills, and prompt, checks all declared `:reads` before invoking the adapter,
  and verifies all declared `:writes` after the adapter returns. An optional
  read whose path is absent is allowed and is omitted from the agent's
  resolved inputs; its confinement check still runs. A missing non-optional
  read or missing output is an error.
- `run-file` reads, parses, validates, and executes another `.dfl` file in the
  same run (same `run_id`, `artifacts/`, `tmp/`, logs, model profiles, and
  agent defaults). The target must be a non-empty relative path ending in
  `.dfl`, with no `..` component, resolved relative to the current program
  workspace and confined there. The child's own header `:workspace` is resolved
  relative to the parent's program workspace; the child's header `:log-dir` is
  ignored. The child receives only the parameters passed on the `run-file`
  form (after template expansion of those values using the parent's effective
  parameters), plus defaults from the child's `:params` if declared. The child
  contract is applied before the child body executes; unknown or missing
  required parameters are errors. Without `:params` the child is in open
  parameter mode. A positional string immediately after the target is the
  legacy form equivalent to `:prompt "value"`; passing both is a duplicate
  parameter error. Parameter names in `run-file` must satisfy the parameter
  grammar; duplicates and `:on-fail` used as a parameter are parse errors. A
  direct or indirect recursive inclusion of a file already on the active
  inclusion stack is an error. Nesting depth is limited to 16 `run-file`
  levels beneath the root file; exceeding it is a runtime error.
  An optional leading symbol `name` binds the child's returned output in the
  parent (see Step outputs): `(run-file name "child.dfl" ...)`. The name uses
  the same output-name rules and shared namespace as named `bash`. Without the
  leading name the child's `return` value is ignored. A child that finishes
  without executing `return` (or returns an empty/whitespace-only value)
  succeeds with no output.
- `return` optionally takes a string-typed expression (`(return (output
  "review"))`, `(return (concat ...))`, `(return (read-file "result.txt"))`,
  `(return "literal")`); `(return)` returns no output. It immediately finishes
  the current program (the nearest `.dfl`): a child program returns the value
  to its parent `run-file`, while the root program stops successfully and its
  value is not published to any parent (`dfl exec` prints that root value to
  stdout). Template placeholders (`{{...}}`) are not expanded
  in `return`; recognized placeholders in any string literal inside the
  `return` expression are validation errors, use expressions such as
  `(output "name")` instead. The
  optional expression must be statically type `string`. An empty or
  whitespace-only result means no output. `return` is allowed in `seq`, `if`,
  `until`, and `:on-fail` fallbacks, and propagates out of nested statements;
  statements after it are not executed (they are still validated). `return`
  inside a `parallel` body is a validation error. A runtime error while
  evaluating the `return` expression fails the step/program normally and is
  catchable by an enclosing `run-file`'s `:on-fail`.
- `:on-fail <statement>` is accepted on `run`, `run-file`, and `bash`;
  duplicates are parse errors for each. If the statement fails for any reason
  (adapter, model profile, prompt template, workspace/skill/path resolution,
  read/write checks, child parse/validation, child parameters, or child body),
  the fallback statement runs in the same context and execution continues
  unless the fallback returns or fails. An error inside the fallback is fatal.
- `seq` executes its body statements in order and stops at the first error.
  The validator requires at least one nested statement.
- `parallel` starts every branch concurrently in a separate thread, waits for
  all branches to finish, and returns the first error in source-branch order.
  Branches share the program workspace, artifacts directory, `tmp/`, and logs;
  DFL provides no synchronization for files written by multiple branches.
  Step numbers are assigned when agents start and may be nondeterministic in
  parallel branches. An empty `parallel` body is rejected by the validator.
- `log <string>` emits a message. The message must be non-empty after trimming
  and is not template-expanded.
- `fail <string>` aborts the current program (or the current `parallel`
  branch) with a runtime error. The message must be non-empty after trimming
  and is not template-expanded. `fail` is allowed inside `parallel` (unlike
  `return`) and fails the branch and therefore the parallel statement. A
  parent `run-file` can catch the error with `:on-fail`; an error inside an
  `:on-fail` fallback is fatal like any other fallback error. For output
  availability and unreachable-statement checks the validator treats a path
  ending in `fail` as not continuing.
- `bash [name] "command" [options...]` is an inline shell step, not a
  declaration and not an expression; it may appear wherever a statement is
  allowed. The optional leading symbol `name` registers captured stdout as an
  output (see Step outputs); the command string must be non-empty after
  trimming. The command and `:env` values are template-expanded (parameters
  and outputs) immediately before execution. Non-interactive execution uses
  `bash -c <command>` with stdin `/dev/null` and the current program workspace
  as working directory; it inherits the process environment, adds the DFL
  variables listed in `docs/runtime.md`, and applies `:env` overrides
  afterwards. Environment variable names must match `[A-Za-z_][A-Za-z0-9_]*`,
  be unique, and not start with the reserved `DFL_` prefix; values may be
  empty. `:timeout` uses the same duration grammar as the configuration keys
  (positive integer with `s`/`m`/`h` suffix) and overrides the config
  `:bash-timeout` (default 5 minutes) for this step. Exit code 0 succeeds;
  non-zero exit, spawn failure, timeout, or interruption is a step error.
  Timeout and cancellation terminate the whole process group. `:on-fail`
  behaves like `run`/`run-file`: an error from the `bash` step runs the
  fallback statement and execution continues; an error inside the fallback is
  fatal and interruption is never caught. Duplicate options are parse errors;
  unknown options, missing values, and malformed `:env` entries are parse
  errors. `bash` executes arbitrary host commands with the caller's
  privileges: path confinement does not sandbox shell commands, and workflow
  authors are responsible for quoting interpolated values (prefer `:env` when
  passing untrusted data).
- `if <bool-expr> <then> [<else>]` requires a statically boolean condition and
  executes one branch. A false condition without an `else` branch is a no-op.
- `until <bool-expr> [:max N] [:on-limit stmt] <body>...` is a bounded
  do-while loop. The condition must be statically boolean. `:max` is required,
  must be a positive integer no greater than `u32::MAX`, and options must
  precede the body. The body must contain at least one statement. Duplicate
  `:max` or `:on-limit` options currently follow last-value-wins parsing.
  Each iteration emits an iteration event, executes the body in order, and
  then evaluates the condition. The loop stops when the condition is true.
  An error in the body aborts the loop (no further iterations). After `:max`
  iterations without a true condition, the optional `:on-limit` statement is
  executed; if it is absent, or if `:on-limit` itself fails, the error is
  fatal. The loop body always runs at least once before the condition is
  evaluated.

## Expressions

Expressions are string literals, boolean literals, or calls to the closed
function set:

```ebnf
expr = string | "#t" | "#f" | "(" "artifact" string ")" | "(" "output" string ")" | "(" "param" string ")" | "(" symbol expr* ")" ;
```

Strings in expressions are not template-expanded. The validator checks the
function name, arity, and argument types statically:

| Expression | Arity / argument types | Result | Semantics |
| --- | --- | --- | --- |
| `(exists? path)` | 1 string | bool | True if the path exists as a file or directory; `false` if absent. Confinement and symlink errors are runtime errors. |
| `(read-file path)` | 1 string | string | Full UTF-8 file contents; a missing file or read error is a runtime error. |
| `(equal? a b)` | 2 values of the same type (`string` or `bool`) | bool | Exact equality. Arguments of different types are a validation error. |
| `(starts-with? s prefix)` | 2 strings | bool | True if `s` starts with `prefix`. |
| `(contains? s needle)` | 2 strings | bool | True if `s` contains `needle`. |
| `(not e)` | 1 bool | bool | Logical negation. |
| `(and e...)` | at least 1 bool | bool | Left-to-right conjunction with short-circuiting. |
| `(or e...)` | at least 1 bool | bool | Left-to-right disjunction with short-circuiting. |
| `(concat s...)` | at least 1 string | string | Concatenates all arguments. |
| `(artifact "path")` | 1 string | string | Returns the absolute path of `path` inside the current run's artifacts directory without checking whether it exists. |
| `(output "agent")` | 1 string | string | Returns the captured final text output of a previously run agent. The agent must be declared and its output must be available at this point; an empty/absent output is a runtime error. |
| `(param "name")` | 1 parameter-name string literal | string | Effective value of workflow parameter `name` after defaults and the `:params` contract. With `:params`, the name must be declared (validation error otherwise); without `:params`, the name is accepted statically and a missing value is a runtime error. Empty values are valid. |

An unknown function, wrong arity, or wrong argument type is a validation
error. `equal?` is the only polymorphic function: its two arguments must have
the same type. `(param "name")` accepts only a valid parameter name (not
`on-fail`); with `:params`, undeclared names are validation errors. Path
arguments of `exists?` and `read-file` are resolved
relative to the current program workspace and must remain confined there. A
`..` component is always an error. An absolute path is accepted by `exists?`
and `read-file` only when it lies inside the current run's artifacts directory
and passes the same confinement check; other absolute paths are runtime
errors. `(artifact "...")` itself is validated as a non-empty relative path.
Its result may be combined with `concat`; any path eventually passed to
`exists?` or `read-file` is checked at that point.

## Execution model

A run first validates the program and applies the parameter contract (see
below), then resolves the base and program workspaces, creates the per-run
directories, and executes top-level statements in order. Each run gets a unique
`run_id`. The run directory is
`<program_workspace>/.dfl/runs/<run_id>/` with `artifacts/` and `tmp/`
subdirectories (and the default `logs/` subdirectory). `artifacts/` is
per-run and initially empty; `tmp/` is scratch with no validation. Final
results needed after the run should be written to ordinary workspace paths.

An agent's `:reads` are checked before its adapter runs. A missing
non-optional read is an error; a missing optional read is allowed and removed
from the agent's resolved input list. `:writes` are checked after the adapter
returns; a missing declared output is an error. In `--dry-run`, the interpreter
still validates parameters, resolves models/workspaces/skills, checks
non-optional reads, creates the run `artifacts/` and `tmp/` directories, and
renders per-step dry-run output, but does not run agents or `bash` steps, does
not check or create `:writes`, and does not write logs. Conditions,
`(param "name")`, `return`, and `fail` are evaluated/executed normally, so a
reached `fail` aborts the dry run; required output placeholders evaluate to
`<output:name>`. The built-in pi dry run also validates the effective pi
command/argv; an external command has no argv to validate or display.

Errors abort execution unless caught by `:on-fail` on the corresponding
`run`, `run-file`, or `bash` step. An explicit `(fail ...)` statement is an
ordinary runtime error: it can only be caught when it occurs inside a child
program invoked by a `run-file` step with `:on-fail`. `:on-fail` catches errors from the step itself
(including missing reads/writes, model/template/path errors, non-zero shell
exit/timeout, and child `run-file` errors); an error in the fallback is fatal. Interruption by SIGINT/SIGTERM is not an
`:on-fail` error: it stops the run with status `interrupted` and exit code
`130`. There is no `ask-human` form and no interactive confirmation step.

CLI runs are resumable through an internal run journal (operational details in
`docs/runtime.md`); `dfl exec` runs do not create a journal and are not
resumable. `dfl resume <run_id>` replays the program from the start,
skips completed top-level and nested operations, reuses recorded `if`/`until`
decisions, and re-runs the operation that was in progress when execution
stopped. `fail` is not a journaled step, so resuming a run that stopped at an
explicit `fail` reaches the same `fail` again. Recovery is at-least-once:
filesystem changes are not rolled back, and an interrupted agent step runs
again from the beginning. Completed agent outputs are restored from the
journal for replay.

## Paths and workspaces

Three workspace levels are distinguished:

- **Base workspace**: the launch working directory by default, or the
  `--workspace` directory (see `docs/runtime.md`). It must exist and be a
  directory.
- **Program workspace**: the base workspace, or `(dfl 1 :workspace "rel")`
  resolved relative to the base workspace and confined inside it. It must
  exist and be a directory.
- **Agent workspace**: the program workspace, or `agent :workspace "rel"`
  resolved relative to the program workspace and confined inside it. It must
  exist and be a directory.

| Path | Resolved relative to | Confinement / restrictions |
| --- | --- | --- |
| Header `(dfl 1 :workspace ...)` | Base workspace | Relative, no `..`/`~`/absolute; confined to base; must exist as a directory. |
| Header `(dfl 1 :log-dir ...)` | Base workspace | Relative, no `..`/`~`/absolute; confined to base. Full log root precedence is in `docs/runtime.md`. |
| Agent `:workspace` | Program workspace | Relative, no `..`/`~`/absolute; confined to program workspace; must exist as a directory. |
| Agent `:reads` / `:writes` ordinary strings | Agent workspace | Relative, no `..`/`~`/absolute; confined to agent workspace. |
| Agent `:reads` / `:writes` `(artifact "p")` | Current run's `artifacts/` directory | Relative, no `..`/`~`/absolute; confined to artifacts directory. |
| Predicate / `read-file` path | Current program workspace | Relative, no `..`; confined to program workspace. Absolute only inside current run's `artifacts/` directory. |
| `run-file` target | Current program workspace | Relative, no `..`/`~`/absolute, must end in `.dfl`; confined to program workspace. |
| Agent `:skills` paths | Agent workspace | Relative, no `..`/`~`/absolute; must exist; confined to agent workspace. |
| Agent `:skills` `"skill:<name>"` | Standard Agent Skills roots | Lowercase ASCII name (`[a-z0-9-]`, up to 64 chars, no leading/trailing or consecutive `-`); resolved from `<agent_workspace>/.agents/skills/**/SKILL.md` first, then `~/.agents/skills/**/SKILL.md`. |
| `(artifact "p")` in an expression | Current run's `artifacts/` directory | Returns an absolute path; no existence check. |

Every path DFL resolves is checked canonically: existing path components and
the final target, including symlinks, must stay inside the allowed base
directory. A symlink that escapes the base or a dangling symlink is an error.
Checks happen before DFL opens a file; they are not a sandbox and do not protect
against a concurrent filesystem race. Explicit log roots from the CLI,
environment, or configuration are the documented exception: they may be
absolute or outside the workspace and are not confined (`docs/runtime.md`).

The current run's artifacts directory is
`<program_workspace>/.dfl/runs/<run_id>/artifacts/`. `(artifact "p")` in agent
paths or expressions refers to `<artifacts>/p`. `tmp/` is available through
`DFL_TMP_DIR` for scratch files and is not validated.

## Parameters and templates

Parameter names, placeholder names, `--param` names, and `run-file` parameter
keys use the grammar `[A-Za-z_][A-Za-z0-9_-]*`; the name `on-fail` is reserved
and invalid as a parameter name. `:params` declaration names must be symbols;
CLI and `run-file` names are validated separately.

When `:params` is present, the parameter contract is strict:

- `:params ()` means no parameters are accepted: any provided parameter
  (including `prompt`) is a runtime error, and no valid parameter placeholder
  may appear in a template-checked string. Output placeholders are separate
  and remain valid.
- Before the first statement executes and before run directories are created,
  the interpreter rejects unknown provided parameters, fills defaults for
  missing optional parameters, and reports all missing required parameters as
  an error.
- `dfl check` statically verifies that every valid `{{name}}` placeholder in
  template-processed strings (all agent `:prompt` strings, all `bash` command
  strings and `:env` values, and all `run-file` parameter values, including
  those inside nested statements and fallbacks) is declared by `:params`;
  undeclared placeholders are validation errors. It also validates
  `(param "name")` expressions and rejects names not declared by `:params`.
- Template strings located in `:system-prompt`, `:instructions`, `log`,
  `fail` messages, metadata, paths, defaults, descriptions, and parameter
  names are not processed.

Without `:params`, the workflow is in open parameter mode: there is no static
placeholder check, no default values, unknown provided parameters are accepted
and available through template lookup and `(param "name")`, and missing
parameters referenced by a template or `(param "name")` are runtime errors.

Placeholders are recognized by scanning for `{{` followed by the next `}}`
whose enclosed text is either:

- a valid parameter name (not `on-fail`) — `{{name}}`; or
- `output:` or `output?:` followed by a valid parameter-name grammar identifier
  — `{{output:name}}` (required) or `{{output?:name}}` (optional).

Any other content, including invalid names and unmatched or unclosed
delimiters, remains literal text. Parameter placeholders must resolve to a
parameter at runtime or execution fails (with a hint about `--prompt` for the
special `prompt` parameter). An explicitly passed empty parameter value is
valid. Replacement is not recursive: inserted values are not scanned again.
Output placeholders are described in the next section.

Template expansion applies only to:

- agent `:prompt` strings, using the current scope's effective parameters and
  captured outputs;
- `bash` command strings and `:env` values, using the current scope's
  effective parameters and captured outputs; and
- `run-file` parameter values, using the parent scope's effective parameters
  and captured outputs.

For `run-file`, the expanded values become the passed values checked against
the child's `:params` contract before the child body runs. If the child has no
`:params`, those values are the child's open-mode parameters. Defaults and
metadata are never template-expanded. `return` and other expressions are
evaluated with the expression language (strings are not template-expanded);
`(param "name")` reads the effective parameter value directly and is not a
template.

## Step outputs

Every successful agent run, successful named `bash` step, and successful named
`run-file` step may produce an in-memory text output. Agent outputs are keyed
by the agent name; a `bash` output is keyed by its optional leading name; a
`run-file` output is keyed by its optional leading name and is the value
returned by the child program's `return`. Agent output is the final text of
the agent's last assistant message (for the built-in `pi` adapter, `text`
content blocks joined with `\n`; for Codex, the text captured with
`--output-last-message`). A named `bash` output is the command's
stdout: it must be valid UTF-8 (otherwise the step fails with a runtime error),
trailing `\r`/`\n` characters are removed, and stdout that is empty or
whitespace-only after that is treated as no output. Raw stdout is still
written in full to the step's `NNN-bash.stdout.log` log. Agent names, named
`bash` outputs, and named `run-file` outputs share one output namespace and
must be unique across the file; `bash` and `run-file` output names must match
`[A-Za-z_][A-Za-z0-9_-]*` (not `on-fail`), whereas agent names only need to be
non-empty. Agents do not need `:writes` or file tools to produce output;
`:tools ()` or a read-only allowlist works.
Outputs are not written to separate output files by this mechanism; the
interpreter keeps them for the current run and records completed step outputs
in the internal resume journal (`journal.jsonl`) so a resumed run sees the
same values. The journal may therefore contain sensitive model and command
output text. Outputs are not available after the run finishes (the full pi
JSONL log and bash logs remain the trace of record).

- `{{output:name}}` inserts the output of agent or named `bash`/`run-file`
  step `name` into an agent `:prompt`, a `bash` command or `:env` value, or a
  `run-file` parameter value. If no output is available, it is a runtime
  error.
- `{{output?:name}}` is optional: a missing output expands to an empty string.
  It is useful in loops where an agent has not run yet on the first iteration.
- `(output "name")` returns the output in expressions, so it can be used with
  `starts-with?`, `contains?`, `equal?`, `concat`, and `return` in conditions
  and statements. A missing output is a runtime error.
- Outputs are inserted verbatim and are not template-expanded recursively. If
  an agent's final text is empty or whitespace-only, or a named `bash` has no
  stdout after trimming line endings, the step is considered to have no
  output: leaving it unused is allowed, while referencing it via
  `{{output:name}}` or `(output "name")` is an error; `{{output?:name}}`
  expands to an empty string.
- A repeated successful run of the same agent, named `bash`, or named
  `run-file` (for example in an `until` body), overwrites the previous output
  with the latest value. A successful `run-file` whose child did not `return`
  a non-empty value removes any previous value under its name (treated as no
  output). A failed step does not update the stored output; a failed `bash`
  step or `run-file` step that is caught does not produce/overwrite its named
  output.
- Outputs are scoped to the current program execution; `run-file` starts with
  its own empty output map. The parent can pass outputs to a child through
  `run-file` parameter values; child outputs are not visible to the parent
  except the single value returned by `return` through a named `run-file`.
- Outputs are available only after the producing step completes. The
  validator checks this statically: sequential statements see outputs of
  earlier runs; `if` makes an output available afterwards only when both
  branches guarantee it; branches that always `return` or `fail` do not
  contribute to availability after the construct; `parallel` branches do not
  see each other's outputs, and outputs of branches that can complete normally
  become available after the parallel statement (an always-failing branch
  prevents the parallel statement from continuing); an `until` condition and
  `on-limit` see outputs produced by the loop body, and those outputs remain
  available after the loop, unless the body always returns or fails; a `run`,
  named `bash`, or named `run-file` with `:on-fail` makes its output available
  afterwards only if the fallback also guarantees it (a fallback that always
  returns or fails ends execution and leaves the success path's output
  available). Optional placeholders only require the referenced output name
  to be declared somewhere in the file.
- The external `:agent-command` adapter does not capture output in this
  release; referencing the output of such an agent is a runtime error.
- In dry-run mode, required output placeholders and `(output "name")` evaluate
  to the literal placeholder text `<output:name>` so workflows can be rendered
  without executing agents or commands; `bash` steps still appear in dry-run
  output but are not executed. Executing `return` in dry-run emits the usual
  return line/event with that placeholder value and stops the program early.

## Models and agent context controls

`:model` refers to a named profile from the startup configuration (`:models`
in `init.dfl`), never to a raw provider/model ID in a workflow file. Accepted
forms are a profile name as symbol or string, or `(profile "thinking")` where
the first element is a symbol or string and the second is the thinking level.
The profile name must be non-empty; thinking must be one of `off`, `minimal`,
`low`, `medium`, `high`, `xhigh`, `max`. Both built-in adapters receive the resolved
model as `DFL_AGENT_MODEL` and `--model`, and thinking as `DFL_AGENT_THINKING`.
Pi uses `--thinking`; Codex uses `-c model_reasoning_effort` (`off` becomes `none`).

The config-only forms `(adapter pi ...)` and `(adapter codex ...)` define separate
profile lists. Flat `(set :models ...)` configures Pi. Profile resolution depends
on whether the selected adapter has `:models`:

- If `:models` is present, every referenced profile must exist; an unknown
  profile is a runtime error and `dfl check` reports it as an error.
- If `:models` is absent (no profiles configured), the reference emits a
  `warning: ...` line on stderr and falls back to the adapter's default model: no
  `--model` is passed (`DFL_AGENT_MODEL` is unset), while explicit thinking
  still applies. `dfl check` prints the same warning. This lets portable
  examples and workflows run without a model configuration.

Global defaults come from `(set :agent-vars (model "profile" thinking "level"))`
in the configuration and apply to all agents, including agents entered through
`run-file`. Resolution order for thinking is: explicit thinking in the agent's
`:model ("profile" "level")` tuple, then the profile's configured thinking,
then `:agent-vars` thinking. When an agent omits `:model`, `:agent-vars` model
is used if configured; when `:agent-vars` has no model, no model is passed and
the adapter's default applies. Without `:models`, an `:agent-vars` model reference is
accepted with a warning and the same fallback (thinking still
applies); config load, `dfl check`, and `dfl resume` print that warning. An
agent `:model` overrides the default model/profile.
See `docs/runtime.md` for profile configuration and CLI/env precedence.

Codex ignores `:tools`, `:exclude-tools` and `:pi-flags`. Even `:tools ()`
leaves Codex tools available. Pi ignores `:codex-flags`. DFL checks the syntax
of all options regardless of adapter.

Use `:codex-flags ("--no-subagents" "--strict-config")` on an agent, not in
`set`. The same flags and `--subagents` are available in the Codex adapter's
`:flags` in `init.dfl`. DFL rejects repeated flags and the combination of
`--subagents` and `--no-subagents` within or across the two lists. Only the
config list accepts `--yolo`, which bypasses approvals and sandboxing.

Both adapters resolve skill paths and names as described below. Omit `:skills`
to keep default discovery. For Codex, any explicit list (including `()`)
suppresses the automatic skill catalog. For a non-empty list, DFL also adds
absolute `SKILL.md` paths to the prompt and asks Codex to read the selected
skills when relevant. This does not restrict filesystem or tool access.

Both adapters support `:mcp`. DFL disables listed Codex MCP
servers outside `:mcp` (all if omitted or empty). Requested servers must be enabled.
Codex uses `developer_instructions` for `:instructions` and
`model_instructions_file` for `:system-prompt`.

Agent context controls map to the built-in pi adapter as follows:

- `:system-prompt` replaces pi's system prompt (`--system-prompt`).
  `:instructions` is appended (`--append-system-prompt`). Both are forwarded
  verbatim and are not template-expanded; DFL validates only that they are
  non-empty.
- `:tools` is the tool allowlist (`--tools`); absent means pi defaults and
  `:tools ()` means `--no-tools`. `:exclude-tools` becomes `--exclude-tools`.
  Entries must be non-empty and may not start with `+` or `-` (pi's modifier
  syntax is not supported).
- `:mcp` lists MCP server names. Each name must match `[A-Za-z0-9_-]+` and
  names are unique after normalizing `-` to `_`. For each server the adapter
  adds `mcp__<normalized>__*` to the tool allowlist, plus `codemode` and
  `tool_search` when not already listed. If `:mcp` is non-empty and `:tools`
  is absent, the standard built-in tools `read,bash,edit,write` are included
  in the allowlist together with those discovery tools and MCP patterns. If
  `:mcp` is empty, or absent when `:tools` has no `mcp__` pattern, the adapter
  passes `--no-mcp`. `:tools ()` conflicts with a non-empty `:mcp`; `:mcp ()`
  conflicts with any `mcp__` pattern in `:tools`; both are validation errors.
  Explicit `mcp__...` entries in `:tools` enable MCP filtering without
  declaring `:mcp` (discovery tools are then not added automatically). MCP
  servers and credentials remain in pi's `mcp.json`; DFL only filters tools.
- MCP usage (non-empty `:mcp` or an `mcp__` tool pattern) cannot be combined
  with `--no-extensions`/`-ne`: the combination is rejected when present in
  agent `:pi-flags` at validation time, and again at run time if it appears
  in effective config/command pi flags.
- `:skills` absent uses pi skill discovery; `:skills ()` passes
  `--no-skills`; a non-empty list passes `--no-skills` plus one `--skill
  <absolute-path>` per entry. Entries that are not `skill:<name>` references
  are resolved as paths relative to the agent workspace, must exist, and are
  confined to that workspace. An entry `"skill:<name>"` resolves a skill by
  its Agent Skills `name:` frontmatter field: DFL scans
  `<agent_workspace>/.agents/skills/**/SKILL.md` first and falls back to
  `~/.agents/skills/**/SKILL.md`; the matching skill directory is passed as
  the absolute `--skill` path. If the name is not found, or multiple skills
  in the same root declare that name, the step fails before the agent starts
  (dry-run reports the same error). A workspace skill shadows a global skill
  with the same name. The resolved absolute path is also used in
  `DFL_AGENT_SKILLS`, JSONL, dry-run output, and external `:agent-command`
  environments.
- `:pi-flags` accepts only this allowlist: `--no-context-files`/`-nc`,
  `--no-extensions`/`-ne`, `--no-prompt-templates`/`-np`,
  `--no-approve`/`-na`, `--approve`/`-a`, `--offline`, and
  `--provider <name>`. Entries must be non-empty without surrounding
  whitespace; `--provider` requires a non-empty value not starting with `-`
  and requires an effective model at run/dry-run time. Other flags, positional
  arguments, and adapter-owned flags (`--tools`, `--model`, `--skill`,
  `--no-mcp`, `--mode`, `--help`, `--list-models`, etc.) are rejected. The
  tail of the pi command (`:pi-command`/CLI/env) is validated by the same
  allowlist. `:pi-flags` are not applied when an external `:agent-command` is
  used.

For an external `:agent-command`, DFL does not use pi flags or the pi-context
options above; the command receives the resolved values through the
`DFL_AGENT_*` environment variables documented in `docs/runtime.md`.

## Example

```scheme
(dfl 1
  :name "feature"
  :description "Plan, implement, and review until approved."
  :params ((task :default "add CSV export" :description "Task to implement")))

(agent planner
  :prompt "Task: {{task}}\nWrite the plan to plan.md."
  :writes ((artifact "plan.md")))

(agent coder
  :prompt "Implement plan.md and write task.md."
  :reads ((artifact "plan.md") (optional (artifact "review.md")))
  :writes ((artifact "task.md") "src/"))

(agent reviewer
  :model "smart"
  :prompt "Review task.md and write review.md with STATUS: approved or changes-requested."
  :reads ((artifact "plan.md") (artifact "task.md") "src/")
  :writes ((artifact "review.md")))

(run planner)
(until (and (exists? (artifact "review.md"))
            (starts-with? (read-file (artifact "review.md")) "STATUS: approved"))
  :max 5
  :on-limit (log "review did not approve after 5 iterations")
  (run coder)
  (run reviewer))
```

More examples are in `examples/`. Intentional exclusions from DFL include
`define`, `lambda`, `eval`, macros, user-defined functions/variables, maps,
`ask-human`, the old `(process ...)` wrapper, direct filesystem/network/process
access beyond confined file predicates, configured agent adapters, and inline
`bash` statements, and any unbounded loop (only `:max`-bounded `until` is
available). `run-file` is the only composition mechanism, with cycle detection
and a depth limit.
