# Configure DFL without changing unrelated defaults

Identify the [active config](runtime.md#config-lookup-and-precedence) first.
Read it before editing. Preserve comments, unrelated settings, the selected
adapter and model profiles unless asked to change them. Confirm specific
model IDs and thinking levels before saving. Offer `worker` for everyday
coding but do not require it. If no model is requested, let the adapter choose.
See [notifications](runtime.md#interactive-notifications) for `:notifications`
and `:bell`, [operations](operations.md) for timeouts, external diffs and
publication, and [validation](authoring.md#validate-changes) for config checks.

## Select an adapter and model

Put only `set` and `adapter` forms after the bare `(dfl 1)` config header.
For example, this `init.dfl` selects Pi and also configures Codex:

```scheme
(dfl 1)
(set :adapter "pi")
(adapter pi :command "pi" :flags ("--offline"))
(adapter codex :command "codex")
```

- Selection order: `--adapter`, `$DFL_ADAPTER`, `:adapter`, external command
  if configured, otherwise Pi. Sections alone do not select an adapter.
  Codex takes one executable without arguments or whitespace. It must support
  `mcp list --json` and `app-server --stdio`. Each attempt starts its own
  server. Corrections resume the same thread, not a new conversation.
- Each section can have one `:models` list. Only `fast` and `smart` are
  required. Keep `default` if an agent or global setting references it.
  Legacy `set` keys `:models`, `:pi-command` and `:pi-flags` populate the
  Pi section. Do not duplicate a field between `set` and that section.
- For everyday implementation and tests, prefer `:model worker` only when
  configured for all target adapters. `worker` is optional. For quick tasks
  consider `fast`; for complex planning and review consider `smart`.
  Otherwise omit `:model` to inherit the global `:agent-vars` model,
  including in child workflows. Without either setting, Pi or Codex
  chooses the model. `:model default` explicitly requests
  the profile named `default`. Never put concrete IDs in workflows or invent
  names.
- DFL resolves [model profiles and defaults](runtime.md#model-profiles-and-defaults)
  against the selected built-in adapter's list. An external `:agent-command`
  uses **Pi's profiles** for both agent and global model references, but not
  Pi's command or flags. Without a list, a reference warns and sets no model
  override. With a list, an unknown profile is an error.

## Control tools and flags

DFL checks option syntax even when the selected adapter ignores an option.

- Use `:codex-flags ("--no-subagents" "--strict-config")` on an agent only.
  These flags and `--subagents` also work in Codex config `:flags`. Never repeat
  a flag or combine opposing switches, even across the two lists.
  For unattended runs, ask before disabling approvals and sandboxing for
  every Codex agent using the config. Only with explicit consent, merge
  `"--yolo"` into the Codex config flags, e.g. `(adapter codex :flags ("--yolo"))`.
  Never add it to an agent. DFL `--isolate` is not a sandbox.
- Pi ignores `:codex-flags`. Codex ignores `:tools`, `:exclude-tools` and
  `:pi-flags`. Even `:tools ()` leaves Codex tools available. Both adapters
  support `:mcp` and `:skills`.
- For Pi, `:tools ()` means no tools. Omit `:tools` for Pi defaults.
  Tool entries must not use Pi `+`/`-` modifiers.
- `:mcp` names allow `[A-Za-z0-9_-]` and must be unique after normalizing
  `-` to `_`. For Pi, do not combine MCP (`:mcp` or `mcp__...` tool patterns) with
  `--no-extensions`/`-ne`. Non-empty `:mcp` conflicts with `:tools ()`, and
  `:mcp ()` conflicts with `mcp__` patterns in `:tools`.
  Codex disables listed servers outside `:mcp` (all if omitted or empty).
  Requested servers must be enabled. Only a real run checks the inventory.
- `:pi-flags` accepts only the [allowed flags](language.md#adapter-flags); `--provider`
  requires an effective model. For an external `:agent-command`, Pi flags and
  Pi context controls are not applied.

## Choose skills

Omit `:skills` for default discovery. Use `:skills ()` to suppress the automatic
catalog or `:skills ("skill:dfl" "skills/writer")` to specify entries.

- Resolve paths from the agent workspace. They must exist and stay inside
  it. Write `./skill:...` for a literal path starting with `skill:`.
- Names use lowercase ASCII letters, digits and hyphens, at most 64 characters,
  with no leading, trailing or consecutive hyphens. DFL matches `name:` in
  `SKILL.md` frontmatter under `<agent_workspace>/.agents/skills` first,
  then `~/.agents/skills`. A missing or ambiguous match in the search fails
  the step. Workspace matches take precedence over global ones.
- With an explicit list, Pi receives `--no-skills` and one `--skill` per
  entry. Codex gets the selected names, descriptions and absolute paths for
  on-demand reading. Use UTF-8 files and put `SKILL.md` in each skill directory.
  Skill selection does not enforce reading or restrict tools or file access.
  Inspect resolved paths in dry-run output or `step_start` logs.
