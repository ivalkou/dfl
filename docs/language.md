# DFL language reference

A UTF-8 `.dfl` source defines one workflow, library or test suite. Start a
workflow with `(dfl 1)`. Declare agents with `agent` or import them with
`include`. Invoke them with `run`, `shell` or `run-script`. Statements execute
in file order unless a control-flow form specifies otherwise. Workflow
statements do not prompt for input.
The CLI provides [interactive session controls](runtime.md#interactive-sessions)
outside the language.

This is the language specification. For `init.dfl`, CLI flags, logs and adapter
commands, see the [runtime reference](runtime.md). Use [`dfl doctor`](runtime.md#dfl-doctor)
to check the local setup and `dfl check` to validate a source file.
Use [dfl view](runtime.md#dfl-view) to inspect all branches without running
steps. Add `--output tree` or `--output graph` to print a static preview. For a structured
export of declarations, steps and expressions, see the [workflow JSON schema](runtime.md#workflow-json-schema).

## Find a form

| Task | Reference |
| --- | --- |
| Write a file | [First workflow](#first-workflow) · [Header](#program-and-header) · [Strings and comments](#lexical-syntax) · [Block strings](#block-strings) |
| Track versions | [Language versions and compatibility](#language-versions-and-compatibility) |
| Pass data | [Parameters and templates](#parameters-and-templates) · [Step outputs](#step-outputs) · [Locators](#locators) · [Paths and workspaces](#paths-and-workspaces) |
| Check Markdown or JSON | [Document contracts](#document-contracts) · [JSON schemas](#json-schemas) · [validate](#validate) · [Corrections](#corrections) |
| Share agents | [Libraries and include](#libraries-and-include) · [Static agent text](#static-agent-text) |
| Define an agent | [Agent options](#agent-declarations) · [Models](#model-profiles) · [Tools and MCP](#tools-and-mcp) · [Skills](#skills) · [Flags](#adapter-flags) |
| Run a step | [run](#run) · [gate](#gate) · [shell](#shell) · [run-script](#run-script) · [run-file](#run-file) · [return](#return) |
| Control execution | [seq](#seq) · [parallel](#parallel) · [if](#if) · [until and :on-limit](#until) · [for-in](#for-in) |
| Report or handle a failure | [log](#log) · [fail](#fail) · [:on-fail](#on-fail) |
| Compute a value | [Functions and types](#expressions) · [Output availability](#output-availability) |
| Check behavior | [Test suites](#test-suites) · [Execution and recovery](#execution-model) · [Review loop](#example-review-loop) · [Grammar](#grammar) |

## First workflow

Save this as `brief.dfl`. It takes one parameter, passes the first answer to a
second agent and returns the edited text.

```scheme
(dfl 1 :params ((topic :default "Rust")))

(agent writer)
(agent editor)
(run writer "Explain {{topic}} in two sentences.")
(run editor "Shorten this draft: {{output:writer}}")
(return (output "editor"))
```

```sh
dfl fmt brief.dfl
dfl check brief.dfl
dfl run brief.dfl --param topic=SQLite --dry-run
dfl exec brief.dfl --param topic=SQLite
```

[`fmt`](runtime.md#dfl-fmt) formats the file in place. `check` validates it.
The preview does not call either agent. The last
command runs both agents and prints the final value. Use Pi or Codex for
agent output capture. See [CLI](runtime.md#cli) for adapter selection.

The language is closed: DFL rejects unknown forms, keys, functions and
literals. There are no mutable variables, user functions, macros, `define`, `lambda`,
`eval`, `ask-human` or `process` wrappers. Configuration forms `set` and
`adapter` belong in [init.dfl](runtime.md#configuration-initdfl), not workflows.
For example, `(set :format-width 100)` changes the formatter target from 80
to 100 columns. It does not change the meaning of workflow strings.
[Interactive notifications](runtime.md#interactive-notifications) and the
terminal bell are also config-only: `(set :notifications auto :bell #t)` are the defaults.

## Program and header

```scheme
(dfl 1
  :name "Release notes"
  :description "Write release notes for a component."
  :author "Documentation team"
  :params ((component :description "Component name")
           (format :default "Markdown")))

(agent writer)
(run writer "Write {{format}} notes for {{component}}.")
```

The first form must be `(dfl 1 ...)`. The language version is the integer `1`,
not the package version that `dfl version` prints. For CLI options, use
`dfl help <command>` (for example, `dfl help check`). All header
options are optional. Supply each keyword once, followed by its value.
Unknown keys, duplicate keys and missing values are parse errors.

| Header key | Value and effect |
| --- | --- |
| `:type` | Symbol `workflow` (default), `library` or `test`. The header determines the type, not the file name or location. |
| `:hidden` | Boolean `#t` or `#f` (default). `#t` hides a workflow from the launch picker only. |
| `:name`, `:description`, `:author` | Nonblank strings shown by `dfl info` and the picker. No expansion or effect on execution. [`dfl run NAME`](runtime.md#dfl-run) uses the filename stem, not `:name`. |
| `:isolate` | Workflows only. Require a private Git snapshot (`#t`) or direct execution (`#f`). Omit to allow either mode. |
| `:params` | A list of `(name [:default "value"] [:description "text"])` declarations. Omit for open mode. |
| `:workspace` | Existing directory relative to the base workspace. See [Paths](#paths-and-workspaces). |
| `:log-dir` | Log root relative to the base workspace. See [precedence](runtime.md#path-and-log-resolution). |

A workflow needs at least one statement. It can also contain top-level `agent`,
`spec` and `include` declarations in any order. DFL resolves and validates all
of them before the first statement, even those after a step. Hidden workflows
still work with explicit `run`, `exec` and `run-file` paths. Visibility does not
restrict access or hide sessions.

A library starts with `(dfl 1 :type library)`. Only `:name`, `:description` and
`:author` may accompany `:type`. This metadata stays in the library. Supply
at least one `agent`, `spec` or `include` and no statements. A library of just includes is valid. You cannot run a library, even in a dry run.

A [test suite](#test-suites) starts with `(dfl 1 :type test)`. Put test cases
in this file, not in the workflow under test.

## Language versions and compatibility

The current language version is `1`. The integer in `(dfl 1)` identifies the
language contract of one source file. It is independent from the package
version printed by `dfl version`, the journal format version, and
`schema_version` in the [workflow JSON schema](runtime.md#workflow-json-schema).
Every workflow, library and test suite declares its version, and `init.dfl`
requires the exact bare header `(dfl 1)`. A binary rejects a language version
it does not implement; it does not interpret that file under the rules of
another version.

All syntax in this reference belongs to language version `1`, including
locators (`#"path"` and `(artifact "path")`), `shell`, `run-script`, and test
`mock-shell` expectations. DFL keeps language version `1` for compatible
additions. An addition is compatible when every previously valid `(dfl 1)`
file keeps the same validation result and runtime behavior. Examples include a
new optional header key, form or built-in function, and an optional key on an
existing form whose keyword set is closed.

An optional key is compatible only when omitting it preserves the previous
behavior and the new syntax was not previously valid. A required key, a
changed default or meaning, rejecting a previously valid file, or removing an
accepted form or key is incompatible. Incompatible syntax or semantics uses a
new language version and also follows the package versioning policy in
`CHANGELOG.md`. The journal format has its own version; change it only for an
incompatible journal change.

Keyword sets are closed for most forms: an unknown key is a parse error.
`run-file` is the exception because it accepts arbitrary parameter names for
the child workflow. Adding a special keyword to `run-file` can collide with an
existing parameter of that name and is therefore incompatible unless the name
was already reserved; `:on-fail` is reserved for the fallback clause and
cannot be used as a parameter name.

The language header protects files from binaries for another language
version. A compatible addition also means that an older binary may reject a
file that uses it, for example with `unknown key`, because that binary
implements the same language version without the extension. There is no
automatic migration between language versions; incompatible changes require
migration notes under the package versioning policy.

## Libraries and include

Save this as `lib/review.dfl` next to a UTF-8 file named `rules.md`:

```scheme
(dfl 1 :type library)
(agent reviewer
  :instructions (concat #"rules.md" "\nCite the affected lines."))
```

In the workflow, import the agent with the prefix `qa`:

```scheme
(dfl 1)
(include (qa #"lib/review.dfl"))
(run qa.reviewer "Check the current diff for regressions.")
(return (output "qa.reviewer"))
```

`include` is a top-level declaration, not a step or expression. Supply one or
more items. Each item is a locator or a pair that puts a prefix (one nonempty
symbol without dots) **before** the locator. There is no `:as` key. `include`
accepts only workspace locators (`"path"`) and resource locators
(`#"path"`); artifact locators are not allowed. The target must be a regular
UTF-8 file ending in `.dfl` whose header is `(dfl 1 :type library)`. You can
mix both locator forms:

```scheme
(include
  "lib/common.dfl"
  (qa #"lib/review.dfl"))
```

In `(include (artifact #"lib/review.dfl"))`, `artifact` is a prefix, so the
agent is named `artifact.reviewer`. Without `#`, `(artifact "lib/review.dfl")`
is an artifact locator and `include` rejects it.

`"lib/common.dfl"` resolves from the current program workspace. `#"lib/review.dfl"`
resolves relative to the declaring DFL file and is confined to its
[source root](#locators). Static includes are loaded and checked with the
declaring program; includes inside dynamically loaded `run-file` children are
resolved at load time. Resource locators must name existing regular UTF-8
files and are fingerprinted as dependencies. See [Locators](#locators).

Each item works like a separate include. Libraries export all local and
imported agents and specs. Apply the same naming and import rules separately
to each kind. An agent and a spec may share a name. Specs never create
output keys. If `team.dfl` contains the mixed include above, then
`(include (team "team.dfl"))` gives `team.qa.reviewer`. Outer prefixes
come first. The final name
identifies the agent in validation, calls, logs and the adapter environment.
It is also the default [output key](#step-outputs): use
`{{output:team.qa.reviewer}}`, `{{output?:team.qa.reviewer}}` or
`(output "team.qa.reviewer")`. An explicit step name replaces only the key.

- Declare each local name once. In one file, do not give different libraries
  the same explicit prefix. There are no overrides or selective imports.
- Repeated imports under the same final name count once if they reach the
  same original declaration (canonical file and original name), even
  through different libraries. Different declarations under one final name
  conflict, even with identical text. Different prefixes can expose the same
  declaration under several names.
- Only libraries can be imported, never workflows or configs. DFL rejects
  cycles by canonical path regardless of prefix. Each path from the entry
  file can have at most 16 include edges, separate from the `run-file` limit.
- Only [run-file](#run-file) executes another workflow. DFL loads the child's
  own declarations before its first step. It inherits neither agents nor specs.

### Static agent text

In local or imported agents, `:system-prompt`, `:instructions` and
`:restrictions` accept ordinary or block strings, a resource locator
`#"path"`, or `(concat part ...)` with one or more such values, including
nested `concat`. The old `(resource "path")` form is removed and is
rejected. DFL joins the parts without separators. Each final option must be
nonblank. DFL reads resource locators as UTF-8 at load or check time,
preserving trailing newlines. It neither parses the content as DFL nor
expands templates. In agent text, `#"..."` means the file's content; in
file-target positions the same syntax means the path to a bundled source file.
Runtime expressions such as `read-file`, `param`, `output` and `artifact`
are invalid here. Conversely, resource locators are not runtime expressions.

Resolve each resource locator from the directory of the file containing it,
confined to that source's [source root](#locators), even after re-export.
`..` is allowed if every component stays inside the source root.
Targets must be existing regular files inside the source root after
canonicalization; source symlinks are checked canonically. DFL does not search
or expand globs, `~`, absolute paths or templates. Libraries require `.dfl`;
resource files can have any extension. Imports do not change the bases for
workspaces, reads or writes. **Review libraries and resources before use:**
they can change agent settings and instructions.

## Parameters and templates

```scheme
(dfl 1 :params ((topic) (tone :default "neutral")))
(agent writer)
(if (equal? (param "topic") "")
    (fail "Provide a non-empty topic.")
    (run writer "Explain {{topic}} in a {{tone}} tone."))
```

Pass `--param topic=Rust` on the command line. `--prompt TEXT` is shorthand
for `--param prompt=TEXT`. Supplying the same name twice is an error.

| Header | Accepted inputs |
| --- | --- |
| No `:params` | Any valid names. Missing values fail only when evaluated. |
| `:params ()` | No parameters, including `prompt`. Output placeholders still work. |
| `:params ((topic) (tone :default "neutral"))` | Only the declared names. `topic` is required. An explicit empty string counts as supplied. |

Parameter names, parameter placeholders, `--param` names, and `run-file` parameter
keys use the grammar `[A-Za-z_][A-Za-z0-9_-]*`; the name `on-fail` is reserved
and invalid as a parameter name. `:params` declaration names must be symbols;
CLI and `run-file` names are validated separately.

A declaration accepts only `:default` and `:description`, each at most once.
Malformed declarations and unknown or repeated keys fail parsing. Duplicate
names, invalid names and blank descriptions fail validation. Defaults are
literal strings, including the empty string.

With `:params`, `dfl check` rejects undeclared references in templates and
`(param "name")`, including nested branches and fallbacks. Before creating run
directories, DFL rejects unknown inputs, applies defaults and reports any
missing required values. A child workflow checks its own inputs.
A [for-in](#for-in) binding is local to the body, not a workflow input. It
works even with `:params ()`.

### Where templates expand

| Syntax | Meaning |
| --- | --- |
| `{{topic}}` | Required input parameter. `{{prompt}}` is an ordinary parameter reference. |
| `{{output:writer}}` | Required result of a named step. |
| `{{output?:writer}}` | Previous result if available, otherwise an empty string. |
| `(param "topic")`, `(output "writer")` | String expressions for conditions and `return`, not templates. |

Template expansion applies only to:

- `run` prompts and `gate` instructions, using the current scope's parameters and
  captured outputs;
- `shell` command strings and `:env` values, using the current scope's
  effective parameters and captured outputs;
- `run-script` `:args` items and `:env` values, using the current scope's
  effective parameters and captured outputs (the script file's contents are
  never template-expanded); and
- `run-file` parameter values, using the parent scope's effective parameters
  and captured outputs.

A `run` prompt or `shell` command must remain nonblank after expansion.
DFL checks the prompt before adding document contracts. A blank result
fails the step and can trigger `:on-fail`. Individual substitutions,
`:env` values and `:args` items may be empty.

`:system-prompt`, `:instructions`, `:restrictions`, locators and paths,
metadata, defaults, descriptions, `log`, `fail` and expression strings are
literal. Resource locators (`#"..."`) never expand templates. A recognized
placeholder inside a `return` expression is an error. Use `(param ...)` or
`(output ...)`.

Placeholders are recognized by scanning for `{{` followed by the next `}}`
whose enclosed text is either:

- a valid parameter name (not `on-fail`) — `{{name}}`; or
- `output:` or `output?:` followed by an output name, including a prefixed
  agent name — `{{output:qa.reviewer}}` or `{{output?:qa.reviewer}}`.

Any other content, including invalid names and unmatched or unclosed
delimiters, remains literal text. Parameter placeholders must resolve to a
parameter at runtime or execution fails (with a hint about `--prompt` for the
special `prompt` parameter). An explicitly passed empty parameter value is
valid. Replacement is not recursive: inserted values are not scanned again.

## Agent declarations

```scheme
(agent reviewer
  :model (smart "high")
  :instructions "Check facts and cite evidence."
  :restrictions "Do not edit the draft.")
(run reviewer "Review draft.md. Write your findings to $DFL_ARTIFACTS_DIR/review.md."
  :reads ("draft.md" (optional "style.md"))
  :writes ((artifact "review.md")))
```

An agent declaration does not start a process. Use [run](#run) to invoke it.

**Would the rule still apply to a different assignment?** Put what the agent
should do in `:instructions` and what it should avoid in `:restrictions`.
You can use either option alone. Both guide the model. Neither limits access
to files or tools.

Use the [run](#run) prompt to identify the draft and the requested report.
Keep parameters, previous outputs and any exact verdict that a later step checks
in the prompt. DFL expands templates there, not in either agent option.

`(agent reviewer)` is valid. It uses the defaults. The name alone does not tell
the model how to review or restrict what it can do.

The name must be a unique, nonblank symbol. All agent options are optional.
Keep reusable settings here, including `:workspace`. DFL rejects `:prompt`,
`:reads` and `:writes` on `agent`. Move the prompt string (without the
`:prompt` keyword) and file lists to each `run` that needs them.
Unknown keys, missing values and wrong types are parse errors. Do not repeat
options: duplicate `:codex-flags` is a parse error; for other options, the last
value replaces the previous one, even for lists.

| Option | Value | Rules and semantics |
| --- | --- | --- |
| `:system-prompt` | [static text](#static-agent-text) | Must not be empty after trimming if present. Supplies the base instructions for Pi or Codex. Not template-expanded. |
| `:instructions` | [static text](#static-agent-text) | What to do on every call. Literal text; must not be empty after trimming. |
| `:restrictions` | [static text](#static-agent-text) | What to avoid on every call. Literal text; must not be empty after trimming. |
| `:model` | model-ref | Model-profile reference with optional thinking override (see [Model profiles](#model-profiles)). |
| `:workspace` | string | Relative path of the agent working directory, resolved inside the program workspace and required to exist at run time. |
| `:tools` | list of tool names/patterns | Allowed Pi tools. Absent: Pi defaults; empty list: no tools (`--no-tools`). Entries must be non-empty and must not start with `+` or `-`. |
| `:exclude-tools` | list of tool names/patterns | Passed as Pi tool exclusions after the allowlist. Same non-empty/no-modifier rules. |
| `:mcp` | list of server names | Allowlist of MCP servers (see MCP rules below). Each name must be non-empty and contain only `[A-Za-z0-9_-]`. |
| `:skills` | list of paths or `skill:<name>` references | Both adapters: omit for default discovery, use `()` to suppress the automatic catalog, or list skills to select them explicitly. See below for adapter differences. |
| `:pi-flags` | list of flag strings | Extra Pi flags from the allowlist below. Only Pi applies them. |
| `:codex-flags` | list of flag strings | Agent-only option. Only Codex applies these flags: `--subagents`, `--no-subagents`, `--strict-config`. |

DFL combines `:instructions` and `:restrictions` into **effective instructions**.
For the reviewer above, both adapters receive this text:

```text
Check facts and cite evidence.

Restrictions:
Do not edit the draft.
```

DFL adds `\n\nRestrictions:\n` between the two values. With only `:restrictions`,
the text starts with `Restrictions:\n`. Without `:restrictions`, DFL leaves
`:instructions` unchanged.

Pi receives `:system-prompt` through `--system-prompt` and the effective
instructions through `--append-system-prompt`. Pi may interpret either value
as text or a file path. Codex receives the text in `baseInstructions` and
`developerInstructions`, respectively. See the [adapter comparison](runtime.md#agent-options-by-adapter).

### Model profiles

```scheme
(agent draft :model fast)
(run draft "Draft a summary.")
(agent review :model ("smart" "high"))
(run review "Check {{output:draft}}.")
```

`:model` refers to a named profile from the startup configuration (`:models`
in `init.dfl`), never to a raw provider/model ID in a workflow file. Accepted
forms are a profile name as symbol or string, or `(profile "thinking")` where
the first element is a symbol or string and the second is the thinking level.
The profile name must be non-empty; thinking must be one of `off`, `minimal`,
`low`, `medium`, `high`, `xhigh`, `max`. Both built-in adapters receive the resolved
model as `DFL_AGENT_MODEL` and thinking as `DFL_AGENT_THINKING`.
Pi uses `--model` and `--thinking`. Codex receives `model` and
`config.model_reasoning_effort` in its thread request (`off` becomes `none`).

The config-only forms `(adapter pi ...)` and `(adapter codex ...)` define separate
profile lists. Flat `(set :models ...)` configures Pi. Each list must include
`fast` and `smart`. The name `default` is optional: `:model default` requests
that profile by name, not the adapter's own model. DFL checks references
against the selected adapter's `:models`:

- If `:models` is present, every referenced profile must exist; an unknown
  profile is a runtime error and `dfl check` reports it as an error.
- If `:models` is absent, DFL warns on stderr when a profile is referenced
  and uses the adapter's default model. DFL omits Pi's `--model` or the
  Codex `model` field and sets `DFL_AGENT_MODEL` to an empty string. An explicit thinking level still
  applies. `dfl check` prints the same warning. This lets portable
  examples and workflows run without a model configuration.

`dfl check` applies these rules to all agents in the root file and in every
resource child (`run-file #"child.dfl"`), including nested children and imported
agents. It does not load workspace or artifact `run-file` targets.

Global defaults come from `(set :agent-vars (model "profile" thinking "level"))`
in the configuration and apply to all agents, including agents entered through
`run-file`. Resolution order for thinking is: explicit thinking in the agent's
`:model ("profile" "level")` tuple, then the profile's configured thinking,
then `:agent-vars` thinking.

An agent without `:model` inherits `model` from `:agent-vars`. If neither
specifies a profile, DFL lets Pi or Codex choose, even
if the list includes `default`. Without `:models`, a global model reference
triggers the same fallback and warning at config load, `dfl check` and
`dfl resume`. Explicit thinking still applies.
See [the runtime reference](runtime.md) for profile configuration and CLI/env precedence.

### Tools and MCP

```scheme
(agent researcher
  :tools ("read")
  :exclude-tools ("bash")
  :mcp ("docs"))
(run researcher "Check the local guide against the documentation server.")
```

**Codex ignores `:tools` and `:exclude-tools`.** Even `:tools ()` leaves tools
available. Both adapters accept `:mcp`. Names match `[A-Za-z0-9_-]+` and must
be unique after replacing `-` with `_`. Codex filters enabled servers by their
original names; an omitted or empty list disables all listed servers.

For **Pi**:

- `:tools` is the tool allowlist (`--tools`); absent means Pi defaults and
  `:tools ()` means `--no-tools`. `:exclude-tools` becomes `--exclude-tools`.
  Entries must be non-empty and may not start with `+` or `-` (Pi's modifier
  syntax is not supported).
- `:mcp` lists MCP server names. For each server the adapter
  adds `mcp__<normalized>__*` to the tool allowlist, plus `codemode` and
  `tool_search` when not already listed. If `:mcp` is non-empty and `:tools`
  is absent, the standard built-in tools `read,bash,edit,write` are included
  in the allowlist together with those discovery tools and MCP patterns. If
  `:mcp` is empty, or absent when `:tools` has no `mcp__` pattern, the adapter
  passes `--no-mcp`. `:tools ()` conflicts with a non-empty `:mcp`; `:mcp ()`
  conflicts with any `mcp__` pattern in `:tools`; both are validation errors.
  Explicit `mcp__...` entries in `:tools` enable MCP filtering without
  declaring `:mcp` (discovery tools are then not added automatically). MCP
  servers and credentials remain in Pi's `mcp.json`; DFL only filters tools.
- MCP usage (non-empty `:mcp` or an `mcp__` tool pattern) cannot be combined
  with `--no-extensions`/`-ne`: the combination is rejected when present in
  agent `:pi-flags` at validation time, and again at run time if it appears
  in the effective Pi configuration or command.

### Skills

```scheme
(agent reviewer
  :skills ("skill:editor" "skills/fact-check"))
(run reviewer "Review the draft for factual errors.")
```

- Omit `:skills` for default discovery. Use `:skills ()` to suppress the automatic catalog.
- DFL resolves paths relative to the agent workspace. They must exist and
  remain inside it. Write `"./skill:foo"` for a literal path starting with `skill:`.
- A `skill:<name>` reference matches the `name:` field in `SKILL.md` frontmatter.
  The frontmatter must open with `---` and close with `---` or `...`.
  DFL searches `<agent_workspace>/.agents/skills` before `~/.agents/skills`.
  A local match wins. No match or multiple matches within the selected root
  fail before launch, including in dry-run. See [path rules](#paths-and-workspaces).
- For explicit lists, Pi receives `--no-skills` and one `--skill` per entry.
  Codex replaces automatic discovery with the selected names, descriptions
  and absolute file paths. Files must be readable UTF-8. A directory must
  contain `SKILL.md`. Codex is asked to read relevant files on demand.
  This is not a filesystem sandbox or a tool restriction.
- DFL reports resolved paths in dry-run, JSONL and `DFL_AGENT_SKILLS`.

### Adapter flags

```scheme
(agent reviewer
  :pi-flags ("--offline")
  :codex-flags ("--no-subagents"))
(run reviewer "Review the changes.")
```

DFL checks both lists even if the selected adapter ignores one. Pi ignores
`:codex-flags`. Codex ignores `:pi-flags`.

**Codex.** Use `:codex-flags ("--no-subagents" "--strict-config")` on an agent, not in
`set`. The same flags and `--subagents` are available in the Codex adapter's
`:flags` in `init.dfl`. DFL rejects repeated flags and the combination of
`--subagents` and `--no-subagents` within or across the two lists. Only the
config list accepts `--yolo`, which bypasses approvals and sandboxing.

**Pi.** `:pi-flags` and the command arguments after the Pi executable accept
only the following flags:

| Flag | Short form | Effect |
| --- | --- | --- |
| `--no-context-files` | `-nc` | Skip context files. |
| `--no-extensions` | `-ne` | Disable extensions. Incompatible with Pi MCP tools. |
| `--no-prompt-templates` | `-np` | Disable Pi prompt templates. |
| `--no-approve` | `-na` | Disable approval prompts. |
| `--approve` | `-a` | Enable approval prompts. |
| `--offline` | — | Request Pi offline mode. |
| `--provider <name>` | — | Select a provider. Requires a model at launch or dry-run. |

Do not put whitespace around flag names. The provider value must be nonblank
and must not start with `-`. DFL rejects positional arguments and flags it
manages itself, such as `--model`, `--tools`, `--skill` and `--mode`.

An external `:agent-command` receives the [agent environment](runtime.md#agent-environment),
not the built-in adapters' command-line flags.

## Document contracts

Use a top-level `spec` to describe a Markdown or [JSON](#json-schemas) document.
Bind it to a path on a particular `run` to tell the agent the rules and
check the file. To
check an existing document without an agent, use [validate](#validate).

```scheme
(dfl 1)
(spec review
  :format markdown
  :title "Review"
  :sections
  ((section "Verdict" :enum ("PASS" "FAIL"))
   (section "Findings" :min-items 1
     :instructions "Give evidence for each finding.")
   (section "Next steps" :required #f :nonempty #t)))
(agent reviewer)
(run reviewer "Review the changes in patch.diff."
  :reads ("patch.diff")
  :writes ((file "review.md" :spec review))
  :retries 2)
```

This file passes. DFL checks structure, not the verdict, quality of evidence
or whether the agent changed the file. A contract grants no file permissions.

```markdown
# Review
## Verdict
FAIL
## Findings
- The new option has no test for an empty argument.
```

### Contract definition

The format selects the rules, not the file extension. A Markdown `spec`
requires exactly `:format markdown`, `:title` and `:sections`. A JSON `spec`
requires exactly `:format json` and `:schema`. Do not mix the two sets of keys.

For Markdown, define the title and sections inline.
The sections value is a nonempty ordered list of `(section "heading" ...)`.
Each section accepts only these optional keys:

| Key | Value and default |
| --- | --- |
| `:required` | Boolean, default `#t`. If false, only absence is exempt. |
| `:nonempty` | Boolean, default `#f`. Require content when true. |
| `:min-items` | Positive DFL integer. Require at least this many list items. |
| `:enum` | Nonempty list of distinct strings. Require exactly one listed value. |
| `:instructions` | Nonblank ordinary or block string. Guidance only. |

Use at most one of `:nonempty`, `:min-items` and `:enum` per section, even
if `:nonempty` is false. Counts and enums already require content. Titles,
headings and enum values are literal nonempty single lines without leading
or trailing spaces or tabs. Reject NUL in all contract strings. Compare text
exactly, including case, with no Unicode normalization. Section names must
be unique per spec. Enum values must be representable as ordinary body lines:
reject values recognized as H1–H6 headings or opening fences below.

`dfl check` and normal loading reject invalid declarations even when unused,
unknown or repeated keys, invalid types, conflicting rules, duplicate names,
invalid bindings and unknown spec references, including in untaken branches.
Diagnostics identify the DFL source and location. `check` does not read the
target documents.
A containing file's static errors cannot be caught by its `:on-fail`.

### JSON schemas

```scheme
(dfl 1)
(spec review :format json :schema #"schemas/review.schema.json")
(validate review "review.json")
```

`:schema` accepts a resource locator or literal JSON in an ordinary or block
string. A string is always the schema itself, never a path. No templates,
`concat`, artifacts or network lookups are allowed. For short workflows:

```scheme
(dfl 1)
(spec verdict
  :format json
  :schema """
    {"enum": ["PASS", "FAIL"]}
    """)
(validate verdict "verdict.json")
```

Use `:schema "true"` to check only JSON syntax and document limits.
DFL resolves `schemas/review.schema.json` relative to
the declaring workflow or library and confines it to the source root.
`dfl check` loads and validates the schema even if the spec is unused. It does
not open `review.json`. If DFL cannot load the schema resource, the error
identifies the spec, `:schema` and the resource path.

For example, use this schema:

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "type": "object",
  "required": ["verdict", "findings"],
  "properties": {
    "verdict": {"enum": ["PASS", "FAIL"]},
    "findings": {"type": "array", "items": {"type": "string", "minLength": 1}}
  },
  "additionalProperties": false
}
```

`{"verdict":"PASS","findings":[]}` passes. An empty string in the first
array slot violates `minLength` at JSON Pointer `/findings/0`. Pointers use
zero-based array indexes and escape `~` as `~0` and `/` as `~1`. The empty
pointer denotes the root. Both schema and document must contain one strict
UTF-8 JSON value. Duplicate object keys, comments, trailing commas and
Markdown fences are errors. Nesting is limited to 128 arrays or objects.
DFL compares decimal values exactly. Exponents and normalized decimal point
positions must fit signed 64-bit integers; item and length bounds must fit
an unsigned machine word.

DFL supports a **strict subset of JSON Schema Draft 2020-12**. A schema is
`true` (accept any JSON value), `false` (accept none) or an object using only
these keywords. The same rules apply to nested schemas.

| Keywords | Meaning |
| --- | --- |
| `$schema` | Root only. Use the Draft 2020-12 URI shown above, optionally followed by `#`. DFL does not fetch it. |
| `title`, `description` | String annotations, not constraints. |
| `type` | One type name or a nonempty array of distinct names: `null`, `boolean`, `object`, `array`, `number`, `integer`, `string`. Any listed type matches. |
| `enum`, `const` | `enum` matches one value from a nonempty array of distinct JSON values. `const` matches one specified value. |
| `properties` | Map property names to schemas. Only present properties are checked. |
| `required` | Array of distinct property names that must be present. |
| `additionalProperties` | Schema for unlisted properties. They are allowed by default; `false` rejects them. |
| `items` | One schema for every array element. |
| `minItems`, `maxItems` | Inclusive nonnegative integer bounds on array size. |
| `minLength`, `maxLength` | Inclusive nonnegative integer bounds on string length in Unicode code points. |
| `minimum`, `maximum` | Inclusive numeric bounds. |
| `exclusiveMinimum`, `exclusiveMaximum` | Strict numeric bounds. |

Type-specific keywords do not require that type: use `"type": "object"`
with `required` to reject non-objects. DFL rejects any other schema keyword,
including `$ref`, `$defs`, `format`, `pattern` and `oneOf`, rather than
ignoring it. This restriction does not apply to property names.

### Bindings

- Use `(file "review.md" :spec review)` relative to the agent workspace
  (program workspace for a [gate](#gate)) or
  `(artifact "draft.md" :spec docs.draft)` inside the run's artifacts.
  Without a contract, use a plain string or `(artifact "draft.md")`.
  The `file` form requires `:spec`. Expressions do not accept bindings.
- In `:reads`, `(optional (file "review.md" :spec review))` permits absence
  only. A present document must pass. DFL checks bound inputs before launch
  and all bound outputs after adapter success. A later call must repeat any
  binding it needs. No contract follows the file automatically.
- Within each list, use only one qualified spec name per path, even if two
  names refer to the same declaration. DFL compares kind and literal path
  at load time, then resolved absolute paths before launch and again for
  outputs after success. It does not compare inodes. Duplicate bindings count
  once. A plain entry cannot cancel a binding. Any required read makes that
  input required. Reads and writes are separate: a rewrite may use different
  input and output specs on the same path.

DFL appends the rules to the expanded task prompt, not to the agent's
instructions. Contract text stays literal. For prompt delivery, diagnostics
and recovery, see the [runtime reference](runtime.md#document-contracts).

### Markdown profile

This is a line-based subset, not CommonMark. File extensions do not select
rules. DFL requires a readable regular UTF-8 file. It accepts LF and CRLF,
with or without a final newline. It strips one initial UTF-8 BOM and rejects
NUL and bare CR.
Blank means only ASCII spaces or tabs. Trim only those characters where
specified below.

1. Outside fences, recognize one to six `#` at column one followed by a
   space, tab or end of line. Trim the remainder for the heading text.
   Do not strip closing hashes, markup or punctuation. Require the first
   nonblank line to be the exact H1 title. No second H1 is allowed.
2. H2 headings delimit sections through the next H1, H2 or EOF. Allow only
   declared H2 names, at most once, in declaration order. Omit only optional
   sections. Allow introductory text after the title. H3–H6 do not start
   new sections and do not by themselves satisfy `:nonempty`.
3. An opening fence has zero to three leading spaces and a run of at least
   three backticks or tildes, with any suffix. Close with the same character,
   at least the opening length, zero to three leading spaces and only spaces
   or tabs after the run. Reject an unclosed fence. Inside a fence, headings
   and list markers are literal. A nonblank code line counts as content;
   the delimiters do not.
4. `:nonempty` needs a nonblank body line other than a recognized heading
   or fence delimiter. `:min-items` counts lines outside fences at column
   one with a marker (`-`, `+`, `*`, or one or more ASCII digits followed
   by `.` or `)`), then at least one space or tab and nonblank text. Indented
   items do not count. Other text is allowed, including text under H3–H6.
5. For `:enum`, discard blank lines only. Require exactly one remaining
   body line, trimmed, equal to a declared value. No code wrappers, extra
   headings or explanations. All other syntax, including HTML comments,
   is ordinary text; DFL does not render Markdown or detect placeholders.

## Statements and control flow

A statement performs an action. Statements can appear at the top level or
inside another statement. An agent declaration is not a statement. In syntax
lines, brackets mark optional parts and `...` means repetition. Examples
without a `(dfl 1 ...)` header are fragments.

### run

`(run [name] agent "prompt" [:reads (...)] [:writes (...)] [:retries N] [:on-fail statement])`

```scheme
(agent writer)
(run writer "Write a one-line greeting.")
(return (output "writer"))
```

The agent must be declared in this file. Each call requires a nonblank prompt
string. DFL expands [templates](#parameters-and-templates) when it executes the
call. The optional name selects the [output](#step-outputs), not the agent.
For example, `(run greeting writer "Say hello.")` produces `greeting` instead of
`writer`. It does not change the agent's identity, settings or workspace.

Each call can declare its own [paths](#paths-and-workspaces). DFL checks
`:reads` before launch and `:writes` after success (except in a dry run).
Use `(optional ...)` only in `:reads`. Options may appear in any order.
DFL rejects duplicate options.
Missing required files fail the step. An absent [optional input](#paths-and-workspaces)
is checked for confinement but omitted from the resolved inputs. The dry-run
preview shows all declared paths, including missing optional inputs.

### Corrections

Use `:retries N` once on a `run` with at least one contracted output. N is
an integer ≥ 0 (default 0). It counts additional turns, not the initial
attempt. With a positive budget, Pi or Codex uses a private conversation
for this call. External commands cannot continue a conversation.

Only missing contracted outputs and document content violations after
adapter success qualify. Any other error takes precedence, including an
input, file type, permission, confinement, I/O or unbound output error.
DFL sends the failures together, checks inputs again before each correction
and checks all outputs after each successful turn. Only the final passing
answer replaces the previous output. DFL does not roll back file changes.
On terminal failure, `:on-fail` runs once, never between turns.

### validate

`(validate name path [:on-fail statement])`

```scheme
(validate docs.draft (artifact "draft.md"))
(validate review "review.md" :on-fail (fail "Invalid review"))
```

Check the current file like a required contracted input. Supply a spec
name and a plain string relative to the **program** workspace or an
unannotated artifact. No `optional`, `file` or second `:spec` is allowed.
This statement runs no agent and produces neither a value nor an output key.

### gate

```scheme
(gate name "instructions"
  [:choices source] [:multiple #t] [:custom #t]
  [:reads (...)] [:writes (...)]
  [:on-revise statement] [:on-reject statement])
```

A gate suspends the **whole run** for an external decision. The workflow
engine saves the request and releases the run lock without reading input or
keeping an agent alive. In foreground terminal text mode, the CLI offers
[full-screen review](runtime.md#dfl-gate) on `dfl run`, `dfl resume` and
`dfl gate ID`. Use `dfl gate` to browse the **Pending gates** inbox.
In noninteractive mode, execution exits `3` with the request pending.
The same decision rules apply whether you answer interactively or with an
explicit `dfl gate` action.

```scheme
(gate review "Check the migration plan for {{topic}}."
  :reads ("plan.md")
  :writes ("plan.md")
  :on-revise (run editor "Update plan.md: {{output:review}}"
               :reads ("plan.md")
               :writes ("plan.md"))
  :on-reject (log "Migration cancelled."))
```

The name is a required [output name](#step-outputs). Instructions must be
nonblank and support the same templates as a `run` prompt. Revision, rejection and ordinary approval
set the output to the comment **before** any handler starts. Without a
comment they clear earlier feedback. [Choice approval](#gate-choices)
replaces feedback with the answer instead. Use `{{output?:review}}`
when a comment is optional. The output is not the action name.

- **Approve** checks the required writes and their contracts, then continues
  with the next statement. There is no `:on-approve` or `:on-fail` option.
- **Revise** requires `:on-revise` and a nonblank comment. After the handler
  succeeds, DFL checks the inputs again and opens a new round. Approval can
  skip this handler entirely, so its outputs are not guaranteed afterward.
- **Reject** runs `:on-reject` if present, then ends the entire run as
  rejected. Neither suspension nor rejection triggers a parent `run-file`
  fallback. Use `seq` for multiple handler steps. A handler cannot use
  `return` to leave the program; a child it calls can return normally.

A gate controls execution, not publication. Approval does not itself publish
changes, and rejection does not undo edits. [Automatic publication](runtime.md#recover-or-publish-isolated-work)
requires the entire workflow to succeed.

Use the same path forms and [bindings](#bindings) as `run`, but resolve
ordinary paths from the current **program** workspace. Artifacts remain
run-scoped. Before each round DFL checks reads, including input contracts,
and records the reviewed inputs, which must be regular files if present.
Only reads can be optional. Approval requires unchanged inputs and unchanged
write targets; after an intentional edit, **refresh and review again**.
Refresh keeps the round but replaces the request ID. It checks read contracts
again except for files also declared as writes: a reviewer may have transformed
a draft into a different output format. Bind a write spec to check that format
on approval. Invalid writes leave the request open.

A parent `run-file :on-fail` can catch template, path and input contract
errors while a child prepares the first request for a gate. Once the gate
opens, a failed approval, refresh or revision cannot trigger that fallback.

Gates can occur in sequences, branches, loops and child workflows, but not
in `parallel` or `for-in` with `:parallel` greater than 1, even through a child.
When a parallel branch or concurrent iteration loads a workflow from the
workspace or artifacts, DFL checks it and its nested resource workflows
for gates before the child's first step, including branches that never run.

Real decisions require resumable execution, not `dfl exec`.
A dry run previews the gate without opening a request, choosing
a decision or executing handlers. [Tests](#mock-calls) use `mock-gate`.

#### Gate choices

Use stable IDs for branching and labels for display:

```scheme
(gate checks "Which checks should run?"
  :choices ((unit "Unit tests" "Fast local checks" :recommended #t)
            (docs "Documentation"))
  :multiple #t
  :custom #t)
(if (selected? "checks" "unit") (log "Run unit tests"))
(return (output "checks"))
```

Each inline item is `(id "Label" ["Description"] [:recommended #t])`.
Use a nonempty list with distinct symbol IDs without dots or control characters.
Labels and descriptions must not be blank. Only multiple-choice gates may
recommend more than one item. Recommendations preselect items
in the terminal; they never approve a request. By default, choose one
answer. `:multiple #t` requires `:choices` and allows several answers.
`:custom #t` adds **Other** for a nonblank, possibly multiline answer.
Omit `:choices` and set `:custom #t` for text alone.
Revision and rejection still use comments, not selections.

For options produced by an earlier step, use `:choices "checks.json"`
(program workspace) or `:choices (artifact "checks.json")`. The file must
contain a JSON array in display order. Each object requires string fields
`id` and `label`; `description` (string) and `recommended` (boolean) are
optional. Unknown and duplicate fields are errors. Refresh reloads the file. For example:

```json
[
  {"id":"unit","label":"Unit tests","description":"Fast local checks","recommended":true},
  {"id":"docs","label":"Documentation"}
]
```

Approval takes an answer **instead of a comment**. The gate output joins
selected IDs in declaration order, then any custom text, with newlines.
Selecting `docs` then `unit` and adding `Check links` yields
`unit\ndocs\nCheck links`. Use `(selected? "checks" "unit")` for exact ID
membership, not a substring search on the output. It returns false when
no selection is recorded or only the custom text matches the ID.
Unlike `(output "checks")`, `selected?` can follow an `if` that may skip
the `checks` gate. The name must still be declared in the file.

### shell

`(shell [name] "command" [:env (("KEY" "value") ...)] [:timeout "30s"] [:on-fail statement])`

```scheme
(dfl 1 :params ((topic :default "Rust")))
(shell title "printf 'Guide to %s' \"$TOPIC\""
  :env (("TOPIC" "{{topic}}"))
  :timeout "10s")
(return (output "title"))
```

`shell` is the inline command statement. It has no `:args` list. With the
default input, `dfl exec` prints `Guide to Rust`. The optional name captures
[stdout](#step-outputs). The command must be a nonblank string.

**Pass untrusted data through `:env` and quote shell variables.** DFL expands
templates in the command and environment values before execution. It does
not shell-escape inserted text. Commands run with the caller's privileges;
DFL path checks do not sandbox shell commands.

- DFL invokes `bash -c` in the program workspace with stdin from `/dev/null`.
  It inherits the process environment, adds [DFL variables](runtime.md#shell-and-script-environment),
  then applies `:env`. Keys must be unique, match `[A-Za-z_][A-Za-z0-9_]*`
  and not start with `DFL_`. Values may be empty.
- `:timeout` overrides `:bash-timeout` (default five minutes). Use a positive
  integer followed by `s`, `m` or `h`. Duplicate or malformed options fail parsing.
- Exit code zero means success. A nonzero exit, spawn error or timeout fails
  the step. Named stdout is captured as UTF-8 with trailing CR/LF removed;
  invalid UTF-8 fails capture. Timeout and interruption terminate the process
  group. Only ordinary failures can trigger [`:on-fail`](#on-fail).

### run-script

`(run-script [name] locator [:interpreter "exe"] [:args ("..." ...)] [:env (("KEY" "value") ...)] [:timeout "30s"] [:on-fail statement])`

```scheme
(dfl 1 :params ((name :default "world")))
(run-script greeting #"scripts/greet.sh" :args ("{{name}}"))
(return (output "greeting"))
```

Executes a script file named by any [locator](#locators): workspace `"path"`,
resource `#"path"`, or artifact `(artifact "path")`. The optional name
captures [stdout](#step-outputs) using the same UTF-8 and trailing-newline
rules as `shell`. Script contents are never template-expanded.

- **Locator.** The target must be an existing regular file. Resource locators
  are resolved, checked as UTF-8 and fingerprinted at load or check time;
  workspace and artifact locators are resolved at runtime. Scripts are executed
  as supplied; DFL does not parse them as DFL.
- **Execution.** Without `:interpreter`, DFL executes the script file directly
  through the operating system (the shebang and executable bit apply as usual).
  With `:interpreter "exe"`, DFL runs `<interpreter> <script> <args...>` by
  direct OS execution without a shell. The interpreter must be one nonblank
  executable name or path without whitespace; DFL does not split it or apply
  shell expansion.
- **Arguments.** `:args` is a list of zero or more strings. After template
  expansion, each item becomes exactly one argv element; whitespace and quotes
  remain part of that element rather than being shell-split.
- **Environment and workspace.** The script runs in the program workspace with
  the inherited environment plus [DFL variables](runtime.md#shell-and-script-environment),
  then `:env` last. `:env` keys follow the same rules as `shell`; values are
  template-expanded. `:env` and `:args` may be empty. The script has `DFL_STEP`,
  `DFL_STEP_LOG`, `DFL_RUN_DIR`, `DFL_ARTIFACTS_DIR`, `DFL_TMP_DIR` and the
  other DFL variables described in the runtime reference.
- **Failures.** Exit code zero means success. A nonzero exit, spawn error or
  timeout fails the step; a timeout overrides `:bash-timeout` like `shell`.
  Timeouts and interruption terminate the process group. Only ordinary
  failures can trigger [`:on-fail`](#on-fail). A dry run does not spawn the
  script.

### run-file

`(run-file [name] locator ["prompt"] [:key "value" ...] [:on-fail statement])`

Save both files in the same directory and run `dfl exec parent.dfl` from there.
The parent receives `Hello, Ada`. No agent is needed.

**parent.dfl**

```scheme
(dfl 1 :params ((person :default "Ada")))
(run-file greeting "child.dfl" :name "{{person}}")
(return (output "greeting"))
```

**child.dfl**

```scheme
(dfl 1 :params ((name)))
(return (concat "Hello, " (param "name")))
```

- **Locator.** Accepts all three [locators](#locators). A workspace locator
  (`"child.dfl"`) resolves inside the current program workspace and may not use
  `..`. A resource locator (`#"child.dfl"`) resolves relative to the declaring
  file and its source root, is checked, validated and fingerprinted at check
  time, and requires `.dfl`. An artifact locator (`(artifact "child.dfl")`)
  resolves inside the current run's artifacts directory. Workspace and
  artifact children are loaded and validated at runtime; a resource child
  inside a dynamically loaded child is resolved when that child loads. All
  targets require `.dfl` and must be workflows, not libraries. The child's
  header workspace is relative to the parent workspace. Its `:log-dir` is
  ignored.
- **Inputs.** The parent expands the argument strings. The child receives only
  these arguments and its own defaults. A positional string after the locator
  means `:prompt "value"`. Do not pass the same key twice. `:on-fail` is reserved.
- **Result.** An optional leading symbol names the child's [return value](#return).
  Without a name, DFL discards the value. No return or a blank string means
  success without output. The child starts with a separate output namespace.
- **Shared state.** Both files use the same run ID, artifacts, scratch space,
  logs, model profiles and agent defaults. DFL rejects direct and indirect
  recursion and more than 16 nested `run-file` levels below the root.

### return

`(return [string-expression])`

```scheme
(dfl 1 :params ((name :default "Ada")))
(if (equal? (param "name") "") (return))
(return (concat "Hello, " (param "name")))
```

Ends the nearest workflow successfully. A named [run-file](#run-file) receives
the child's string. For the root file, [dfl exec](runtime.md#dfl-exec) prints
that string on stdout. `(return)` and blank strings produce no output.
On a decorated terminal, `dfl run` displays the full return value as Markdown,
just like an agent’s final response. This does not change the returned string.

Use expressions rather than placeholders: `(return (output "writer"))` is
valid; `(return "{{output:writer}}")` is not. Recognized placeholders in any
string literal inside the expression fail validation, including in artifact
paths such as `(return (read-file (artifact "{{topic}}.md")))`.

A return propagates out of `seq`, `if`, `until`, sequential `for-in` and
fallbacks. Later statements are still validated but do not run. A return in a
`parallel` branch or a concurrent `for-in` body is invalid.
If evaluating a child's return fails, the parent can catch the failure.

### seq

`(seq statement ...)`

```scheme
(if (exists? "draft.md")
    (seq (log "Reviewing draft") (run reviewer "Review draft.md."))
    (log "No draft"))
```

Groups one or more statements where a single statement is expected. They run
in order until a statement fails or returns. Top-level statements already run
in sequence.

### parallel

`(parallel statement ...)`

```scheme
(dfl 1)
(agent researcher)
(agent editor)
(parallel
  (run facts researcher "List the main facts about SQLite.")
  (run risks researcher "List the risks of using SQLite."))
(run editor "Combine these notes: {{output:facts}} / {{output:risks}}")
(return (output "editor"))
```

Supply at least one branch. DFL starts one thread per branch. If a thread
cannot start, DFL stops launching branches and counts that branch as failed.
DFL waits for all started branches and reports the first error in source
order, not the first to finish. An interruption takes precedence over other
errors. Step numbers can vary between runs.

Each branch starts with the outputs available before `parallel`. It sees its
own updates, not updates from siblings. At the join, DFL merges only changed
keys in source order. If several branches successfully run the same agent
without naming the calls, the last such branch in source order determines its
output, regardless of completion order. Use distinct names as above to keep both.

Branches share the workspace, artifacts, scratch space and logs. Use separate file paths:
DFL does not synchronize writes. A branch may [fail](#fail) but not [return](#return).

### if

`(if boolean-expression then-statement [else-statement])`

```scheme
(if (and (exists? "review.md")
         (starts-with? (read-file "review.md") "Approved"))
    (log "Approved")
    (log "Review needed"))
```

Evaluates the condition and executes only the selected branch. A false
condition without an else branch does nothing. Here `and` skips the file read
if the file does not exist. Use [seq](#seq) to group statements.

### until

`(until boolean-expression :max N [:on-limit statement] statement ...)`

```scheme
(dfl 1)
(agent check)
(until (equal? (output "check") "OK")
  :max 3
  :on-limit (fail "Not ready after three attempts")
  (run check "Reply OK if ready. Previous answer: {{output?:check}}"))
```

Runs the body **before** testing the condition, even if it is already true.
Each iteration emits an event. Statements run in order. A true condition
ends the loop. A body error aborts it; it does not count as a retry.

- Supply at least one statement. Options precede the body. `:max` is required
  and must be an integer from 1 to 4,294,967,295. For repeated options the
  last value wins.
- If the condition is still false after the last iteration, DFL executes
  `:on-limit` once. A successful handler allows execution to continue. An
  absent or failing handler fails the loop. Use `(log "...")` to continue
  after reporting the limit, or `(fail "...")` to stop with a specific error.

### for-in

`(for-in name source [:parallel N] statement ...)`

```scheme
(dfl 1 :params ())
(agent reviewer)
(for-in task ("Check examples" "Check links" "Check spelling")
  :parallel 2
  (run reviewer "{{task}} in README.md. Report findings without editing files."))
```

Give at least one body statement. DFL evaluates the source once on entry and
checks the **entire** list before starting any iteration. It preserves input
order and duplicates. An empty list succeeds without running the body.

- A literal list contains only strings: `("A" "B" "A")` or `()`. These are
  values, not templates or a new general expression type.
- A string expression such as `(output "plan")` or
  `(read-file (artifact "tasks.json"))` must yield a strict JSON array of
  strings, for example `["A","B","A"]`. Prose, Markdown fences, trailing
  commas and non-string elements are errors. An empty string is not `[]`.

The name follows the parameter naming rules. It binds one immutable string
inside the body, including nested steps and handlers. Use `{{task}}` where
[templates expand](#where-templates-expand) and `(param "task")` in expressions.
Do not declare it in `:params`. It cannot shadow a parameter or an enclosing
loop binding. Nested loops can read outer bindings. Children receive values
only through explicit arguments, for example:

```scheme
(for-in task (output "plan")
  (for-in mode ("quick" "full")
    (run-file "check.dfl" :task "{{task}}" :mode "{{mode}}")))
```

`:parallel` takes a positive integer literal before the body.

- **Omitted or 1:** run one iteration at a time. Outputs carry forward just
  as in `until`. A gate can pause execution and `return` can end the workflow
  wherever the surrounding context permits them.
- **Greater than 1:** start iterations in input order, up to the smaller of
  `N` and the list length. Start the next item as soon as a slot opens, not
  in fixed batches. The limit applies to this loop, not to nested work.
  Statements within each iteration run in order. Each iteration gets its own
  bindings and outputs based on the loop entry state, not a sibling's changes.
  As in [parallel](#parallel), files are shared; avoid concurrent writes to
  the same path. A body cannot `return` or reach a `gate`, even a gate in a
  child workflow. A child can still return its own result to `run-file`.
  On error, stop starting iterations, wait for those already started and
  report the error with the lowest input index. Interruption takes precedence.

At a successful concurrent join, DFL merges changed outputs in input order,
not completion order. If several iterations update a key, the last such
iteration wins. Neither mode collects results into an array. Only a nonempty
literal list guarantees at least one iteration. For an empty list or a string
expression, use an optional reference such as `{{output?:reviewer}}` for new
body outputs after the loop.

### log

`(log "message")`

```scheme
(log "Starting review")
```

Emits a nonblank literal message. It does not expand templates or produce
a named output.

### fail

`(fail "message")`

```scheme
(if (not (exists? "draft.md")) (fail "Missing draft.md"))
```

Raises a runtime error with a nonblank literal message. It does not expand
templates. In a parallel branch this fails the branch and thus the group.
A parent can catch a child workflow failure with `run-file :on-fail`.

### :on-fail

`:on-fail statement`

```scheme
(dfl 1)
(shell "test -f draft.md"
  :on-fail (seq (log "Skipping review") (return "No draft")))
(return "Ready for review")
```

Available once on `run`, `validate`, `run-file`, `shell` and `run-script`. A
failure runs the handler in the current context. Execution continues if the
handler succeeds. A handler can also return or fail. A handler error
propagates to the caller.

This covers preparation errors (model, template, workspace, skill or path),
missing inputs or outputs, contract violations, adapter failures, shell and
script errors, timeouts, and child loading, validation, parameter or execution
errors. It cannot catch validation errors in the containing file or an
interruption by SIGINT/SIGTERM.

## Expressions

Expressions produce a string or a boolean. They do not execute statements or
expand templates. DFL checks function names, argument counts and types before
execution. There is no implicit conversion between strings and booleans.

```scheme
(dfl 1 :params ((format :default "text")))
(if (or (equal? (param "format") "text")
        (equal? (param "format") "markdown"))
    (return (concat "Selected: " (param "format")))
    (fail "Unsupported format"))
```

| Expression | Arity / argument types | Result | Semantics |
| --- | --- | --- | --- |
| `(exists? path)` | 1 string | bool | True if the path exists as a file or directory; `false` if absent. Confinement and symlink errors are runtime errors. |
| `(read-file path)` | 1 string | string | Full UTF-8 file contents; a missing file or read error is a runtime error. |
| `(equal? a b)` | 2 values of the same type (`string` or `bool`) | bool | Exact equality. Arguments of different types are a validation error. |
| `(starts-with? s prefix)` | 2 strings | bool | True if `s` starts with `prefix`. |
| `(contains? s needle)` | 2 strings | bool | True if `s` contains `needle`. |
| `(selected? "gate" "id")` | 2 literal strings | bool | Exact membership in the [gate choices](#gate-choices) selected by ID. Absent selections and custom text do not match. |
| `(not e)` | 1 bool | bool | Logical negation. |
| `(and e...)` | at least 1 bool | bool | Left-to-right conjunction with short-circuiting. |
| `(or e...)` | at least 1 bool | bool | Left-to-right disjunction with short-circuiting. |
| `(concat s...)` | at least 1 string | string | Concatenates all arguments. |
| `(artifact "path")` | 1 literal relative path | string | Absolute path inside this run's artifacts directory. The file need not exist. |
| `(output "name")` | 1 literal output name | string | Required value from `run`, `gate`, named `shell`, named `run-script` or named `run-file`. See [availability](#output-availability). |
| `(param "name")` | 1 literal parameter name | string | Effective [parameter](#parameters-and-templates), including defaults. An empty string is valid. |

Only `exists?` and `read-file` accept computed paths. For example,
`(read-file (concat (artifact "reports") "/final.md"))` reads a file in this
run. DFL checks confinement when the function uses the resulting path.
`artifact` also checks confinement when evaluated, even in `return` or
`concat`. All three functions reject absolute artifact paths if the
artifacts directory no longer resolves to its original target.

## Step outputs

| Producer | Output name | Value |
| --- | --- | --- |
| `(run writer "Draft a guide.")` | `writer` | Final assistant text. Pi joins text blocks with newlines. Codex uses the [completed answer](runtime.md#final-response-and-diagnostics), not live previews. An external `:agent-command` does not capture an answer. |
| `(gate review "Check the draft.")` | `review` | Decision comment, if supplied, or selected IDs and custom text on choice approval. |
| `(run draft writer "Draft a guide.")` | `draft` | Same capture rules. Does not update `writer`. |
| `(shell version "git --version")` | `version` | UTF-8 stdout without trailing CR or LF. Invalid UTF-8 fails capture. The shell stdout log retains the raw bytes. |
| `(run-script version #"scripts/version.sh")` | `version` | UTF-8 stdout without trailing CR or LF. Invalid UTF-8 fails capture. The script stdout log retains the raw bytes. |
| `(run-file summary "child.dfl")` | `summary` | The string returned by the child. No other child outputs are visible to the parent. |

```scheme
(dfl 1)
(shell version "git --version")
(agent writer)
(run writer "Explain this version string: {{output:version}}")
(return (concat (output "version") ": " (output "writer")))
```

Names share a single namespace in each file. Agent names must be nonblank
symbols. Every explicit `run`, `gate`, `shell`, `run-script` or `run-file` name must
be unique in the file, must not match any agent name (even its own), and must
match `[A-Za-z_][A-Za-z0-9_-]*` other than `on-fail`. An output template also accepts a symbol prefix, a dot and an agent symbol.
The agent symbol may itself contain dots. For names that conflict with template
delimiters, use an explicit step name or the `output` expression.

- `{{output:name}}` in a template and `(output "name")` in an expression require
  a value. A successful step may still produce no value, for example when
  its answer is blank. A required read then fails at runtime.
- `{{output?:name}}` expands to an empty string when no value exists. The
  producer must still be declared. This is useful on the first loop iteration.
- Unnamed calls to the same agent share its output. Use distinct names to
  keep results independent, especially in [parallel](#parallel).
- A successful repeat replaces the previous output under that name, clearing it
  when the new result is blank. A failed step does not overwrite the previous
  value. Each child starts with an empty output map. To send a parent's value
  to a child, pass it as a [run-file](#run-file) argument.
- DFL keeps results in memory. It also saves completed outputs in the
  [resume journal](runtime.md#journaljsonl-schema) for resumable runs. Treat
  the journal and logs as sensitive. Use ordinary files for lasting results.

### Output availability

The validator checks whether a producer has run on every path that reaches a
required reference. It cannot guarantee that the producer returned nonblank text.

| Construct | When a required reference is valid |
| --- | --- |
| Sequential steps | After the producer completes. |
| `if` | After the branch if every continuing path produces the value. A missing else counts as a path. |
| `parallel` | After the join, not in a sibling branch. A branch that always fails prevents continuation. |
| `until` | Body results are visible in the condition, in `:on-limit` and after the loop because the body runs at least once. |
| `for-in` | Inside the body after the producer. A nonempty literal also makes guaranteed body outputs available after the loop. Otherwise only entry guarantees survive. |
| `:on-fail` | After the step only if a continuing fallback also guarantees the output. A fallback that always returns or fails leaves only the success path. |

Paths ending in `return` or `fail` do not reach later statements. The validator
still checks those statements. Use an optional placeholder if a producer may
not have run.

## Locators

A locator names a file relative to one of three bases. Locators are used for
file targets of `include`, `run-file` and `run-script`, and for static agent
text resources. They are distinct from the read/write path grammar described
under [Paths and workspaces](#paths-and-workspaces).

| Locator | Base | Rules |
| --- | --- | --- |
| `"path"` | Current program workspace | Nonempty relative path; no absolute path, `~` or `..`; confined canonically to the program workspace. |
| `#"path"` | Declaring DFL file, confined to its source root | `#` immediately followed by an ordinary double-quoted string. Block strings, `~`, absolute paths and template syntax are not accepted. Nonempty relative path; `..` is allowed if every component stays inside the source root. Target must be an existing regular UTF-8 file. In agent text, `#"..."` means the file's content; in file-target positions it means the bundled file's path. |
| `(artifact "path")` | Current run's `artifacts/` root | Relative path; no absolute path, `~` or `..`; confined to the artifacts directory; resolved at runtime. Accepted by `run-file` and `run-script`, not by `include` or agent text. |

Each loaded DFL source has a **source root** for its resource locators:

- The root workflow's source root is the canonical directory containing its
  file. Resource locators resolve from the canonical directory of the
  declaring file.
- A source loaded through a resource locator inherits its parent's source root.
- A source loaded through a workspace locator uses the program workspace as its
  source root.
- A source loaded through an artifact locator uses the run's artifacts root as
  its source root.

Resource locators are resolved at program load: during `check` for the root
workflow and statically loaded sources, and at runtime when a dynamically
loaded child is opened. DFL requires an existing regular UTF-8 file and checks
each component against the source root. A `..` or symlink that leaves the
root is an error even if the path returns inside. Dangling symlinks are also
errors. Resumable runs use [saved copies](runtime.md#source-snapshots) of
resources, including `run-file #"child.dfl"` and `run-script #"task.sh"` targets.
Workspace and artifact locators in
`run-file` and `run-script` resolve at runtime; workspace-located `include`
targets load and check with the declaring program. `#"..."` is not accepted by
`:reads`, `:writes`, `validate`, `exists?` or `read-file`; those keep the
workspace and artifact path grammar below.

## Paths and workspaces

```scheme
(dfl 1 :workspace "project")
(agent writer :workspace "docs")
(run writer "Turn notes.md into guide.md. Use review notes if available."
  :reads ("notes.md" (optional (artifact "review.md")))
  :writes ("guide.md"))
```

With `--workspace /work`, the agent reads `/work/project/docs/notes.md` and
writes `/work/project/docs/guide.md`. The optional review belongs to this run,
not to the agent's directory. The workspaces and required input must exist.

Path strings in `:reads`, `:writes`, `:skills`, artifacts, and the header
`(dfl 1 :workspace ...)`/`:log-dir` are validated as non-empty relative paths:
no leading `/`, `\`, or `~`, and no `..` component. This check treats both
`/` and `\` as separators, even in the same path. Names such as `a..b` are valid.
In `:skills`, an entry beginning with `skill:` is a skill name reference, not
a path. See [Skills](#skills).
`(artifact "name")` refers to a path inside the current run's artifacts
directory; its inner string follows the same relative-path rules. A plain
string path on `run` is relative to the agent working directory. Locator
syntax (`#"..."`) is not used in `:reads`, `:writes`, `validate`, `exists?`
or `read-file` paths. `(optional path)` can wrap any `:reads` path once,
including a [binding](#bindings).

By default, DFL works in place. With [run isolation](runtime.md#run-isolation),
DFL resolves the program workspace first, then runs steps in a private Git
snapshot of that directory. Agents, shell and script steps and child workflows share it,
including parallel branches. Run data and artifacts stay under the original
program workspace.

Use `(dfl 1 :isolate #t)` if the workflow must run in a private snapshot, or
`(dfl 1 :isolate #f)` if it must work in place. CLI mode flags take precedence
over `init.dfl`. If neither selects a mode, `dfl run` uses the root workflow's
requirement, falling back to direct execution. A conflicting selection fails
before execution. `dfl exec` is direct only. Each `run-file` child inherits
the run's mode; DFL checks its requirement when loading it, before its steps run.

Only the operator can enable automatic publication. `--auto-apply` or
`(set :auto-apply #t)` implies isolation and publishes changes after success.
`--no-auto-apply` alone does not select a mode. `:auto-apply` is not a workflow
header option. Manual and automatic publication both merge isolated edits
into the current worktree on the original branch, using the launch snapshot
as the base. Both require the repository and branch identity saved at launch.
Each run can publish only once. [Published conflicts](runtime.md#resolve-a-published-conflict)
are resolved in Git, not by resuming the workflow.

Three workspace levels are distinguished:

- **Base workspace**: the launch working directory by default, or the
  `--workspace` directory (see [the runtime reference](runtime.md)). It must exist and be a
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
| Header `(dfl 1 :log-dir ...)` | Base workspace | Relative, no `..`/`~`/absolute; confined to base. Full log root precedence is in [the runtime reference](runtime.md). |
| Agent `:workspace` | Program workspace | Relative, no `..`/`~`/absolute; confined to program workspace; must exist as a directory. |
| `validate` ordinary strings | Program workspace | Same relative path and confinement rules as `run`, with the program as base. |
| `gate` `:reads` / `:writes` ordinary strings and `(file ...)` | Program workspace | Relative, no `..`/`~`/absolute; confined to program workspace. |
| `run` `:reads` / `:writes` ordinary strings and `(file ...)` | Agent workspace | Relative, no `..`/`~`/absolute; confined to agent workspace. |
| `run` and `validate` artifact paths | Current run's `artifacts/` directory | Relative, no `..`/`~`/absolute; confined to artifacts directory. |
| Predicate / `read-file` path | Current program workspace | Relative, no `..`; confined to program workspace. Absolute only inside current run's `artifacts/` directory. |
| `run-file` target | Workspace: program workspace. Resource: declaring file/source root. Artifact: current run's `artifacts/` directory. | Must end in `.dfl` and name a workflow, not a library. Workspace path: no `..`/`~`/absolute. Resource path: `..` allowed within source root; existing regular UTF-8; checked at check time. Artifact: relative to artifacts root. |
| `run-script` target | Workspace: program workspace. Resource: declaring file/source root. Artifact: current run's `artifacts/` directory. | Existing regular file. Resource locator: `..` allowed within source root; existing regular UTF-8; fingerprint dependency. Workspace/artifact resolved at runtime. |
| `include` target | Workspace: program workspace. Resource: declaring file/source root. | Must end in `.dfl` and start with `(dfl 1 :type library)`. Artifact locators are rejected. Resource path: `..` allowed within source root; existing regular UTF-8; checked/fingerprinted. |
| Agent text `#"path"` | Declaring file/source root | Existing regular UTF-8 file; `..` allowed within source root; content read at load/check; fingerprint dependency. |
| Agent `:skills` paths | Agent workspace | Relative, no `..`/`~`/absolute; must exist; confined to agent workspace. |
| Agent `:skills` `"skill:<name>"` | Standard Agent Skills roots | Lowercase ASCII name (`[a-z0-9-]`, up to 64 chars, no leading/trailing or consecutive `-`); resolved from `<agent_workspace>/.agents/skills/**/SKILL.md` first, then `~/.agents/skills/**/SKILL.md`. |
| `(artifact "p")` in an expression | Current run's `artifacts/` directory | Checks existing components and returns the original absolute path. The file need not exist. |

Every path DFL resolves is checked canonically: existing path components and
the final target, including symlinks, must stay inside the allowed base
directory. A symlink that escapes the base or a dangling symlink is an error.
Checks happen before DFL opens a file; they are not a sandbox and do not protect
against a concurrent filesystem race. Explicit log roots from the CLI,
environment, or configuration are the documented exception: they may be
absolute or outside the workspace and are not confined ([the runtime reference](runtime.md)).

The current run's artifacts directory is
`<program_workspace>/.dfl/runs/<run_id>/artifacts/`. `(artifact "p")` in `run`
paths or expressions refers to `<artifacts>/p`. `tmp/` is available through
`DFL_TMP_DIR` for scratch files and is not validated.

## Execution model

DFL validates the program, applies the [parameter contract](#parameters-and-templates),
resolves workspaces and creates the run directories. It then executes top-level
statements in order. Each run gets a unique
`run_id`. The run directory is
`<program_workspace>/.dfl/runs/<run_id>/` with `artifacts/` and `tmp/`
subdirectories (and the default `logs/` subdirectory). `artifacts/` is
per-run and initially empty; `tmp/` is scratch with no validation. Final
results needed after the run should be written to ordinary workspace paths.

### Preview and errors

[Dry-run](runtime.md#dry-run) resolves parameters, models, workspaces and skills.
It checks reached inputs and `validate` statements against real files.
It creates `artifacts/` and `tmp/` but does not execute
agents, shell commands or scripts, check or create declared writes, or write
logs. Both built-in
adapters build a preview of the command arguments. No external command runs.

Required outputs become `<output:name>`. A `for-in` whose source depends on
an unresolved output skips its body rather than parsing the placeholder as JSON.
Conditions, `param`, `return` and `fail` still execute. A branch can therefore differ from a real run. A consumer can
fail on an input that an earlier step would have created.

Uncaught errors stop execution. [`:on-fail`](#on-fail) handles step failures,
not interruptions. SIGINT or SIGTERM stops the run with status `interrupted`
and exit code 130.

### Recovery

Resume and Retry recover execution progress, not earlier file contents.
For isolated runs, `dfl diff ID` shows the overall workspace changes since
launch. [Publishing partial edits or discarding the private workspace](runtime.md#recover-or-publish-isolated-work)
prevents resume.

Real `dfl run` launches are resumable through an internal run journal (operational details in
[dfl resume](runtime.md#dfl-resume)); `dfl exec` runs do not create a journal and are not
resumable. The interactive dashboard shows `[1] Workflow`, `[2] Result`,
`[3] Changes` and `[4] Artifacts`. Press a number to select a tab or cycle with `[Tab]` and
`[Shift+Tab]`. In Workflow, `[v]` switches between Tree and Graph. The view,
selection and follow setting persist across tabs. In Workflow and Result, `[Enter]`
opens step details at the end. `[Esc]` closes them without switching tabs. In
[Changes](runtime.md#changes-tab), select a file to preview its diff or press
`[Enter]` for a full-screen view. Set `:diff-command` in `init.dfl`, not a
workflow, to enable `[o] Open external`. It compares only the selected file
from either view, including at gates. `[Ctrl+C]` interrupts work. The
[current view](runtime.md#interactive-sessions) stays open after success,
failure or interruption. Press `[2]` to see the result. Press `[r]` to resume
after interruption or retry unfinished steps after failure. Both reuse the
journal. `[Ctrl+R]` opens the rerun menu in either case. After success, `[r]`
opens that menu. Confirm a new run with `[Enter]`. Press `[q]` to exit.
`dfl resume` lists sessions. A completed run
opens read-only; noninteractive `resume` requires an ID and rejects completed
runs. An isolated run must still have pending publication to resume execution.
For an unfinished run, `dfl resume <run_id>` replays the program from the start,
skips completed top-level and nested operations, reuses recorded `if`/`until`
decisions and saved `for-in` lists, and re-runs the operation that was in
progress when execution stopped. `fail` is not a journaled step, so resuming a run that stopped at an
explicit `fail` reaches the same `fail` again. Recovery is at-least-once:
filesystem changes are not rolled back, and an interrupted turn can run again. A pending
correction needs its original session. Completed validations are skipped. Completed agent outputs are restored from the
journal for replay.

Direct and isolated runs save the root workflow and all transitive static
dependencies at startup. A workspace or artifact `run-file` child and its
static dependencies are saved on first load. Resume, gate decisions and Retry
reuse these [source snapshots](runtime.md#source-snapshots). Rerun
reads current sources. Runs launched under `.dfl/workflows/` save that whole
workflow tree, including script helpers and data files. For standalone workflows,
keep resource scripts and helpers together in a dedicated subdirectory.
Workspace and artifact `run-script` files remain live
and subject to resume checks. Older journals retain their original checks.

## Example: review loop

The writer revises a draft using the previous review. The reviewer returns a
short verdict. A successful run returns the draft. The third rejection fails
the workflow instead of publishing an unapproved draft.

```scheme
(dfl 1 :params ((topic :default "SQLite indexes")))

(agent writer)
(agent reviewer)

(until (equal? (output "reviewer") "APPROVED")
  :max 3
  :on-limit (fail "Draft not approved")
  (run writer """
    Write a short guide to {{topic}}.
    Address any previous review:
    {{output?:reviewer}}
    """)
  (run reviewer """
    If the draft is clear, reply with exactly APPROVED.
    Otherwise, explain what to fix.

    Draft:
    {{output:writer}}
    """))

(return (output "writer"))
```

In a dry-run, the placeholder verdict is not `APPROVED`, so this example reaches
`:on-limit`. Use `dfl check` for a static check.

## Test suites

`dfl test` simulates the root workflow's required mode (direct if omitted)
when checking child workflows. It does not create an isolated Git snapshot.

Save this as `brief.test.dfl` beside the [first workflow](#first-workflow).
Run it with [`dfl test brief.test.dfl`](runtime.md#dfl-test). To include it in
`dfl test` without arguments, put the suite under `.dfl/tests/` and the
workflow under `.dfl/workflows/`.

```scheme
(dfl 1 :type test)

(test "return the edited draft"
  :workflow "brief.dfl"
  :params ((topic "SQLite"))
  (mock writer :output "SQLite stores the database in a file.")
  (mock editor :output "SQLite uses a file.")
  (expect :order (writer editor))
  (expect :return "SQLite uses a file."))
```

Supply one or more `test` forms with unique names. Each case needs a
`:workflow` path and at least one `expect`. Use `:params` to pass string values
to the workflow, not to declare parameters.

For `:workflow "brief.dfl"`, both `dfl check` and `dfl test` look for the file
in this order:

1. Beside the suite.
2. For a suite under `.dfl/tests/`, in the sibling `.dfl/workflows/` directory.
   For other suites, in `.dfl/workflows/` under the current directory.
   User suites under `~/.dfl/tests/` skip this step.
3. In `~/.dfl/workflows/`.

The first match wins. The same rules apply to explicit suite files.
Subdirectories such as `docs/brief.dfl` are valid. Do not use absolute paths,
`..`, `~` or symlinks that escape a search directory.

Each case starts with an empty temporary base workspace. Use
`(fixture "inputs/task.txt" "Review this.")` to create a file there before
execution. The workflow's `:workspace` is relative to this base. Use relative
paths without `..` or `~` for fixtures, writes and artifacts.

### Mock calls

Define at most one mock per key. A named run uses `mock-run` in preference
to the agent's `mock`. For example, `(mock-run draft :output "First")`
handles `(run draft writer "...")` without consuming a reply from `mock writer`.
Other calls to `writer` still use the agent mock.

| Mock | Matches | Expectation key |
| --- | --- | --- |
| `(mock writer ...)` | Agent `writer`, including named runs | `writer` |
| `(mock-run draft ...)` | Run named `draft` | `"run:draft"` |
| `(mock-shell check ...)` | Shell step named `check` | `"shell:check"` |
| `(mock-script build ...)` | Script step named `build` | `"run-script:build"` |
| `(mock-file "plan.dfl" ...)` | `run-file` by path, not output name | `"run-file:plan.dfl"` |
| `(mock-gate review ...)` | Gate named `review` | `"gate:review"` |

Omit the name in `mock-shell` or `mock-script` to match unnamed steps only;
the corresponding keys are `shell` and `run-script`. Without `mock-file`,
DFL executes the child workflow normally under the case's test rules. Its
internal calls remain visible. With `mock-file`, DFL uses the mock result
instead of running the child. Matching uses the literal path, so workspace,
resource and artifact locators with the same spelling share a key.

For agents, named runs, shell commands, scripts and child files, choose one:

- `:output "text"` returns the same text on every call.
- `:outputs ("REVISE" "APPROVED")` returns one item per call, in order.
- `:error "message"` simulates a failed call. The workflow can handle it
  with `:on-fail` where supported.
- `:responses ((:output "first" :writes (("out.txt" "v1"))) (:error "busy"))`
  consumes one response per call. Here only the first call writes a file.
  Use this form when files or success and failure vary between attempts.

A successful mock can also write files on each call:

```scheme
(mock writer
  :output "done"
  :writes (((artifact "draft.txt") "Draft") ("result.txt" "Result")))
```

Use `artifact` for a path in the run's artifact directory and a string for a
path in the call's working directory. A missing mock or an exhausted response
list always fails the test, even with `:on-fail` or an expected failure.

A gate takes a decision rather than output text. Use `(mock-gate review
:decision reject :comment "Out of scope")` with `(expect :status rejected)`
to check rejection, including `:on-reject`. Rejection is not an ordinary
failure. To exercise a revision handler, supply feedback and a decision for
the next round:

```scheme
(mock-gate review
  :responses ((:decision revise :comment "Explain the risk")
              (:decision approve)))
(expect :calls "gate:review" 2)
```

For [gate choices](#gate-choices), mock approval with `:select` (a list
of IDs), `:custom` (text), or both if the gate allows it. Do not supply
`:comment` on choice approval. The same fields work inside `:responses`.

```scheme
(mock-gate checks :decision approve :select (unit docs) :custom "Check links")
```

A single `approve` or `reject` repeats. A single `revise` is consumed once:
supply a sequence for the next round. Each round consumes one entry. Use
`revise` only with `:on-revise` and a nonblank comment. The handler sees the
comment as the gate output; ordinary approval without a comment clears it. A decision
can include `:writes`, but approval still requires unchanged reviewed inputs
and write targets. Mock gates do not support refresh. Use `:error` instead of a decision to simulate a gate
error. Tests never ask a person to decide or answer a pending real request.

### Expectations

The test interpreter visits `for-in` iterations in input order even with
`:parallel`. Mocks and `:order` are deterministic; tests do not measure
concurrency or completion order.

Each `expect` checks one condition. Existing agent counts and `:order` use
the agent identity even when a run is named. A named run does not add a
second event. Use `"run:draft"` to check a particular call site and
`"run-file:plan.dfl"` to count child invocations without adding a wrapper
step to an ordinary child workflow's internal call sequence. Mocked children
always appear in `:order`. Include any `run-file:` key in `:order` to also
include all unmocked child calls before their internal steps. Prefix an agent
name that collides with a special key with `agent:`. For example,
`(mock shell :output "ok")` matches the agent, and
`(expect :calls "agent:shell" 1)` checks its call count. `bash` is only a Pi
tool name, not a DFL statement or a test call key.

Only `run:` followed by a valid run name reserves a key for a named run.
Use `"agent:run:draft"` for the agent `run:draft` and `"run:draft"` for the
run named `draft`. Since `1` is not a valid run name, both `run:1` and
`"agent:run:1"` match the agent `run:1`.

`:args`, `:env` and `:prompt-contains` each need **at least one** matching
call, not necessarily the last one. Separate expectations may match different
calls. Inspect expanded argument strings, declared `:env` entries and prompt
text, not the source templates or inherited process environment. File checks inspect the final state. A string path
in `:file`, `:file-contains`, `:exists` or `:absent` starts at the **case
base**, so include any workspace prefix. `:artifact` and `:artifact-contains`
take a path relative to the artifact directory.

| Example | Check |
| --- | --- |
| `(expect :status success)` | Workflow succeeds (the default). Use `failure` for an unhandled failure. |
| `(expect :calls reviewer 2)` | Exactly two calls. Use `0` to check that a branch skipped a call. |
| `(expect :order (writer "shell:check" reviewer))` | Complete sequence of calls, including repetitions. |
| `(expect :return "done")` | Exact workflow return value. |
| `(expect :error "rejected")` | Workflow fails and its error contains this substring. Implies `:status failure`. |
| `(expect :status rejected)` | A gate rejected the workflow. |
| `(expect :args "run-script:build" ("a b" "c"))` | Exact script argument list, in order. |
| `(expect :env "shell:check" "MODE" "strict")` | Exact value for one environment entry. |
| `(expect :prompt-contains "run:draft" "SQLite")` | Prompt contains the substring. |
| `(expect :file "out.txt" "Done\n")` | Exact file contents, including any final newline. |
| `(expect :file-contains "out.txt" "Done")` | File contains the substring. |
| `(expect :artifact "draft.txt" "Draft")` | Exact artifact contents, including any final newline. |
| `(expect :artifact-contains "draft.txt" "raf")` | Artifact contains the substring. |
| `(expect :exists (artifact "draft.txt"))` | Artifact exists. Also accepts a string for a case path. |
| `(expect :absent "pending.txt")` | Case path is absent. Also accepts an artifact locator. |

### Integration cases

Set `:integration #t` on a `test` to skip execution in ordinary runs.
DFL still resolves and validates the workflow before skipping it. Inside
that case, `(real-script build)` allows the named script step `build` to run;
`(real-shell check)` does the same for a named shell command. Omit the name
to allow **unnamed steps of that kind**, not every step. These clauses require
an integration case. Do not both mock and allow the same command key. Other
commands still need mocks, as do agents and gates.

[`dfl test --integration`](runtime.md#dfl-test) includes both ordinary and
integration cases. Review the suite, workflows and scripts first: a temporary
workspace is **not a sandbox**.

## Lexical syntax

Input is UTF-8 text. Whitespace separates tokens. A `;` outside a string starts
a comment through the end of the line.

Lists, atoms and delimiters:

- Lists: `(` forms `)`; an unclosed list or unmatched `)` is a parse error.
- Symbols: any atom token that is not classified as another literal.
- Keywords: `:` followed by a non-empty name, for example `:reads`. An empty
  keyword `:` is a parse error.
- [Block strings](#block-strings): triple double quotes around raw text.
- Ordinary strings: double-quoted strings with escapes `\n`, `\t`, `\r`, `\\`, `\"`,
  and `\0`. A literal newline inside a string is part of the string value.
  Unknown escapes and unterminated strings are parse errors.
- Resource locators: `#"..."` is `#` immediately followed by an ordinary
  double-quoted string. It uses ordinary string escapes and line continuation,
  but block strings (`#"""`) and template expansion are not accepted.
- Booleans: exactly `#t` and `#f`. Any other `#...` atom other than a resource
  locator is a parse error.
- Integers: optional `-` followed by one or more decimal digits, within the
  signed 64-bit `i64` range. A leading `+` is not accepted as an integer
  prefix; such tokens are symbols. Out-of-range integers are parse errors.
- Quote `'` and quasiquote `` ` `` are not supported and are parse errors.

Ordinary strings support R7RS-style line continuation. A backslash `\` followed by
zero or more spaces/tabs, then LF (`\n`) or CRLF (`\r\n`), then zero or more
spaces/tabs at the start of the next line removes all of those whitespace
characters and the line ending from the value. A lone CR after `\` is a parse
error. Spaces before the backslash are ordinary characters and are preserved:

```scheme
(agent writer)
(run writer "First line \
           continues here")
;; value: "First line continues here"
```

### Block strings

Use a block string wherever a string is allowed, including in configuration
files, except after `#` in a resource locator. For example, this prompt has
three lines. The second and third lines start with two spaces:

```scheme
(run reviewer """
  For each finding, give:
    - the file and line
    - the proposed fix
  """)
```

- Start with `"""` immediately followed by LF or CRLF. DFL reserves `"""` at
  the start of a string. Separate adjacent strings with whitespace, for
  example `(concat "" "x")` instead of `(concat """x")`. To close the block,
  put `"""` first on a line after any spaces and tabs. A token boundary must
  follow it: whitespace, `(`, `)`, `;` or the end of the file. Elsewhere
  in the body, three double quotes are ordinary text.
- The spaces and tabs before the closing delimiter set the exact prefix.
  DFL removes that prefix from each nonempty body line. A missing or mismatched
  prefix is a parse error, even on a line containing only whitespace. Empty
  lines need no prefix. DFL keeps all additional spaces and tabs.
- DFL joins the resulting lines with LF, including for CRLF input. Neither
  delimiter adds a newline. Add an empty body line at the beginning or end
  to keep a leading or trailing newline. A block with no body lines is empty.
- Backslashes are literal. For example, `\n` is two characters, not a newline.
  There are no escapes or line continuations. Quotes and semicolons in the
  text need no escaping. [Template expansion](#parameters-and-templates)
  still depends on where the string appears, not on how it is quoted.

Use an ordinary string with escapes if the text needs a line that would
close the block. The [formatter](runtime.md#dfl-fmt) can change the quoting
style but preserves the value.

## Grammar

This appendix summarizes the forms above. In this notation, `?` means optional,
`*` means zero or more, and `+` means one or more. The semantic rules above
also apply. In particular a workflow needs a statement, a `run` needs a
prompt and an `until` loop needs a positive limit.

```ebnf
suite        = "(dfl" "1" ":type" "test" ")" case+ ;
case         = "(test" string ":workflow" string case-opt* case-clause* ")" ;
case-opt     = ":params" "(" ("(" symbol string ")")* ")" | ":integration" ("#t" | "#f") ;
case-clause  = "(fixture" string string ")" | mock | expect
             | ("(real-script" | "(real-shell") symbol? ")" ;
mock         = ("(mock" symbol | "(mock-run" symbol | "(mock-file" string
             | "(mock-shell" symbol? | "(mock-script" symbol?) replies ")"
             | "(mock-gate" symbol (gate-reply | ":responses" "(" ("(" gate-reply ")")+ ")") ")" ;
gate-reply   = ":decision" ("approve" | "reject" | "revise") (":comment" string)? writes?
             | ":decision" "approve" ((":select" "(" symbol+ ")") (":custom" string)? | ":custom" string) writes?
             | ":error" string ;
replies      = response | ":outputs" "(" string+ ")" writes?
             | ":responses" "(" ("(" response ")")+ ")" ;
response     = ":output" string writes? | ":error" string ;
writes       = ":writes" "(" ("(" (string | "(artifact" string ")") string ")")* ")" ;
expect       = "(expect" assertion ")" ;
assertion    = ":status" ("success" | "failure" | "rejected") | ":calls" call-key integer
             | ":order" "(" call-key* ")" | ":return" string | ":error" string
             | ":args" call-key "(" string* ")" | ":env" call-key string string
             | ":prompt-contains" call-key string
             | (":file" | ":file-contains" | ":artifact" | ":artifact-contains") string string
             | (":exists" | ":absent") (string | "(artifact" string ")") ;
call-key     = symbol | string ;

program      = "(dfl" "1" header-opt* ")" top* ;
header-opt   = ":type" ("workflow" | "library")
             | ":hidden" ("#t" | "#f")
             | ":isolate" ("#t" | "#f")
             | ":workspace" string
             | ":log-dir" string
             | ":name" string
             | ":description" string
             | ":author" string
             | ":params" "(" param-decl* ")" ;
param-decl   = "(" symbol param-opt* ")" ;
param-opt    = ":default" string | ":description" string ;
top          = agent | spec | include | stmt ;
spec         = "(" "spec" symbol spec-opt+ ")" ;
spec-opt     = ":format" ("markdown" | "json") | ":schema" (resource | string)
             | ":title" string
             | ":sections" "(" section+ ")" ;
section      = "(" "section" string section-opt* ")" ;
section-opt  = (":required" | ":nonempty") ("#t" | "#f")
             | ":min-items" integer | ":enum" "(" string+ ")"
             | ":instructions" string ;
include      = "(" "include" include-item+ ")" ;
include-item = include-locator | "(" symbol include-locator ")" ;
include-locator = workspace | resource ;
```

```ebnf
agent        = "(" "agent" symbol agent-opt* ")" ;
agent-text   = string | resource | "(" "concat" agent-text+ ")" ;
agent-opt    = ":system-prompt" agent-text
             | ":instructions" agent-text
             | ":restrictions" agent-text
             | ":model" model-ref
             | ":workspace" string
             | ":tools" "(" tool* ")"
             | ":exclude-tools" "(" tool* ")"
             | ":mcp" "(" server* ")"
             | ":skills" "(" string* ")"
             | ":pi-flags" "(" string* ")"
             | ":codex-flags" "(" string* ")" ;
workspace    = string ;
resource     = "#" string ;
locator      = workspace | resource | "(" "artifact" string ")" ;
path         = string | "(" "artifact" string ")" ;
run-path     = path | "(" ("file" | "artifact") string ":spec" symbol ")" ;
read-path    = run-path | "(" "optional" run-path ")" ;
model-ref    = symbol | string | "(" (symbol | string) string ")" ;
tool         = symbol | string ;
server       = symbol | string ;
```

```ebnf
stmt         = run | gate | validate | run-file | log | fail | shell | run-script | return | seq | parallel | if | until | for-in ;
run          = "(" "run" symbol? symbol string run-opt* ")" ;
run-opt      = ":reads" "(" read-path* ")"
             | ":writes" "(" run-path* ")"
             | ":retries" integer | on-fail ;
gate         = "(" "gate" symbol string gate-opt* ")" ;
gate-opt     = ":reads" "(" read-path* ")"
             | ":writes" "(" run-path* ")"
             | ":choices" (path | "(" choice+ ")")
             | (":multiple" | ":custom") ("#t" | "#f")
             | (":on-revise" | ":on-reject") stmt ;
choice       = "(" symbol string string? (":recommended" ("#t" | "#f"))? ")" ;
validate     = "(" "validate" symbol path on-fail? ")" ;
run-file     = "(" "run-file" symbol? locator string? (param | on-fail)* ")" ;
return       = "(" "return" expr? ")" ;
param        = keyword string ;
on-fail      = ":on-fail" stmt ;
log          = "(" "log" string ")" ;
fail         = "(" "fail" string ")" ;
shell        = "(" "shell" (symbol string | string) shell-opt* ")" ;
shell-opt    = ":timeout" string
             | ":env" "(" env-decl* ")"
             | on-fail ;
run-script   = "(" "run-script" symbol? locator script-opt* ")" ;
script-opt   = ":interpreter" string
             | ":args" "(" string* ")"
             | ":timeout" string
             | ":env" "(" env-decl* ")"
             | on-fail ;
env-decl     = "(" string string ")" ;
seq          = "(" "seq" stmt+ ")" ;
parallel     = "(" "parallel" stmt+ ")" ;
if           = "(" "if" expr stmt stmt? ")" ;
until        = "(" "until" expr until-opt* stmt+ ")" ;
until-opt    = ":max" integer | ":on-limit" stmt ;
for-in       = "(" "for-in" symbol items (":parallel" integer)? stmt+ ")" ;
items        = "(" string* ")" | expr ;
```

```ebnf
expr         = string | "#t" | "#f"
             | "(" ("artifact" | "output" | "param") string ")"
             | "(" "selected?" string string ")"
             | "(" function expr+ ")" ;
function     = "exists?" | "read-file" | "equal?" | "starts-with?"
             | "contains?" | "not" | "and" | "or" | "concat" ;
```

In the grammar, `resource = "#" string` means `#` immediately followed by an
ordinary double-quoted string; block strings and templates are not allowed.
See [Expressions](#expressions) for the argument count and types of each function.
