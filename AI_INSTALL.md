# AI install and configure DFL (`init.dfl`)

Use this checklist when the user asks an AI agent to install DFL and/or
create, update, or explain a DFL configuration file
(`~/.config/dfl/init.dfl` or another `--config` path). It is separate from
the workflow authoring documentation; see `README.md`, `docs/language.md`,
and `docs/runtime.md`.

## Install DFL

1. Verify the Rust toolchain is available:

   ```sh
   cargo --version
   ```

   DFL uses only Rust std and has no external crates. If `cargo` is missing,
   ask the user how to install Rust before changing their environment.

2. From the DFL repository root, install the binary into the user's home:

   ```sh
   cargo install --path . --root "$HOME/.local" --force
   ```

3. Make sure `$HOME/.local/bin` is on `PATH`. If it is missing, tell the
   user which shell startup line to add (for example
   `export PATH="$HOME/.local/bin:$PATH"`); do not silently rewrite their
   shell configuration. In the current session use the full path
   `~/.local/bin/dfl` or the updated `PATH`.

4. Verify the installation. The example paths below assume the current
   directory is the DFL repository root; use an explicit `--config` when the
   result must not depend on the user's ambient config:

   ```sh
   dfl --help
   dfl check examples/hello.dfl --config examples/init.dfl
   ```

   Both commands must succeed. If `dfl` is still not found, check `PATH`
   and the installed path `~/.local/bin/dfl`.

## Rules

- A config is a DFL file whose first form is exactly `(dfl 1)` followed only
  by `set` and `adapter` forms. Header options are not allowed in a config file.
- `set` keys are `:models`, `:agent-vars`, `:log-dir`, `:adapter`,
  `:pi-command`, `:pi-flags`, `:agent-command`, `:agent-timeout`, and
  `:bash-timeout`. Other keys, unknown forms, and wrong value types are
  errors.
- `:workspace`, `:dry-run`, and `(log ...)` are not config keys/forms.
  Workspace belongs in `--workspace` or the workflow header/agent; dry-run is
  a CLI flag only.
- Pi is the default. Select Codex with `(set :adapter "codex")` or `--adapter codex`.
  Config-only sections such as `(adapter pi :command "subpi" :flags ("--offline"))`
  and `(adapter codex :command "subcodex")` do not select an adapter. Use only
  installed executables. All fields are optional, including each section's
  `:models`. Keep `:agent-vars` global. Do not duplicate Pi section fields with
  flat `:pi-command`, `:pi-flags` or `:models`.
- Codex command precedence: `--codex-command` > `DFL_CODEX_CMD` > Codex `:command`
  > `codex`. Supply one executable without whitespace. It must support
  `mcp list --json`, `exec` and `--profile`. See [temporary Codex configuration](docs/runtime.md#temporary-codex-configuration).
- Codex adapter `:flags` and agent-only `:codex-flags` accept `--subagents`,
  `--no-subagents` and `--strict-config`. Reject duplicates and opposing switches
  within or across lists. Only the adapter config accepts `--yolo`. Never enable
  it without explicit consent: it bypasses approvals and sandboxing.
- Pi ignores `:codex-flags`. Codex ignores `:tools`, `:exclude-tools` and
  `:pi-flags`. Both support `:skills`. Omit it for default discovery, use `()` to
  suppress the automatic catalog, or list skills. Codex receives absolute
  `SKILL.md` paths in the prompt, not a filesystem or tool restriction.
- `:agent-timeout` is an optional string duration: a positive integer with a
  mandatory lowercase suffix `s`, `m`, or `h` (for example `"45s"`, `"30m"`,
  `"2h"`). Default is `30m`; repeated `set` keeps the last value. There is no
  CLI, environment, or per-agent override.
- `:bash-timeout` uses the same duration syntax for each `(bash ...)`
  statement. Default is `5m` (shorter than agents); repeated `set` keeps the
  last value. A statement's `:timeout "..."` overrides it; there is no CLI or
  environment override.
- `:models` is optional. Use one list per adapter. The flat Pi equivalent is:
  `(set :models ((fast "provider/fast" "low") (default "provider/default" "medium") (smart "provider/smart" "high")))`.
- When `:models` is present, the profiles `fast`, `default`, and `smart` are
  mandatory. Additional profiles (for example `review`) are allowed only in
  the same list. A second `set :models` or duplicate profile names are
  errors.
- Without `:models`, a config is valid. Workflow `:model` references and an
  `:agent-vars (model "profile" ...)` setting emit warnings and fall back to
  the selected adapter's default model (no `--model`; explicit thinking still applies). When
  `:models` is present, a reference to an unknown profile is an error.
- The model string inside a profile is the concrete pi model identifier.
  DFL validates only that it is a non-empty string; the `provider/model`
  form is a convention, not a DFL validation rule. Time/token thinking is
  optional and must be one of `off`, `minimal`, `low`, `medium`, `high`,
  `xhigh`, `max`.
- Workflows may reference `:model` only by profile name. Raw concrete model
  IDs inside `.dfl` workflows are not supported. Portable workflows should
  use only `fast`, `default`, and `smart`; custom profiles are portable only
  to machines whose config defines the same profile name. Without configured
  profiles the reference warns and uses pi's default model.
- Never invent provider/model IDs. If the mapping is not obvious, ask the
  user or inspect pi's available models first.
- Do not put secrets, API keys, or tokens in `init.dfl`.
- `dfl resume <run_id>` resumes an interrupted or failed run using the launch
  settings stored in its journal; it does not read `init.dfl` or environment
  adapter/log overrides and accepts only `--workspace`, `--verbose`, and
  `--output`.
- `dfl exec <file.dfl> ...` runs a workflow as a script: stdout contains only
  the root `return` value (or nothing when no value is returned), ordinary
  console output is suppressed, and no resumable journal is created; it
  rejects `--output`, `--verbose`, and `--dry-run`.

## Setup procedure

1. Inspect the machine's available pi models, if `pi` is available:

   ```sh
   pi --list-models
   ```

   `~/.pi/agent/settings.json` may help with the user's default model
   (`defaultProvider`, `defaultModel`, `enabledModels`,
   `defaultThinkingLevel`). `~/.pi/agent/aliases.json` is provided by a
   local pi extension, not by standard pi; you may use it as a hint, but do
   not assume every pi installation has it.

2. Optional: if the user wants named model profiles (or the setup checklist
   requires concrete model selection), choose concrete models for the three
   required profiles. Otherwise a config without `:models` is valid and
   workflows run on pi's default model; skip to step 3 and omit `:models` from
   the config template:
   - `fast` — cheapest/fastest suitable model, usually `low` or `medium`
     thinking;
   - `default` — balanced everyday model, usually `medium` thinking;
   - `smart` — strongest model for complex work, usually `high` thinking.

   If the choice is ambiguous, propose a mapping to the user instead of
   writing guessed IDs.

3. Read the existing config file first (if it exists) and preserve unrelated
   settings and user comments. If it uses an obsolete form (repeated
   `set :models` or a flat `(set :models (name "model"))`), convert it to one
   nested list.

4. Write the config with comments that explain the model choices, for
   example:

   ```scheme
   (dfl 1)

   ;; Profiles are defined by one set :models list.
   ;; fast, default and smart are required; custom profiles belong here too.
   (set :models
     ((fast    "provider/fast-model"    "low")
      (default "provider/default-model" "medium")
      (smart   "provider/smart-model"   "high")))

   ;; Defaults for agents that do not specify :model.
   (set :agent-vars (model "default" thinking "medium"))
   ```

   Add only the optional keys the user actually needs (`:log-dir`,
   `:pi-flags`, `:pi-command`, `:agent-command`, `:adapter`,
   `:agent-timeout`, `:bash-timeout`).

5. Validate the config. Use an explicit `--config` when the startup config
   should not depend on the ambient environment:

   ```sh
   dfl check ~/.config/dfl/init.dfl --config ~/.config/dfl/init.dfl
   ```

   `dfl check <path>` also loads the startup config (`--config`,
   `$DFL_CONFIG`, or the default `init.dfl`) before checking the target,
   so ambient configuration can affect the command. On success the output
   reports `ok <file>  config  forms <N>` (or `✓ <file>  config  forms <N>` on
   a decorated terminal). Static checking validates config structure,
   keys/types, `:agent-timeout` and `:bash-timeout` duration syntax/value, one `:models` per adapter with
   required profiles when present, thinking values, and `:agent-vars` profile
   references when `:models` is present (without `:models` such references are
   warnings). It does not parse or validate the config's `:pi-command`, verify
   the `:adapter` value against supported adapters in the target file, or
   enforce the `--provider` requires-model rule; those are checked by
   `dfl run`/dry-run. Report the path changed, the profile mapping (or default
   warning fallback), and the validation result.
