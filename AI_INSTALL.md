# Install and configure DFL

Use only the steps the user requested. DFL needs no config file to start.
For a real agent run, the selected CLI must be installed and authenticated.
See [workflow examples](examples/), the [language](docs/language.md), and
[CLI and adapter contracts](docs/runtime.md).

## Install the binary

1. Run `cargo --version`. DFL uses only Rust std. If Cargo is missing, ask
   how to install Rust before you change the user's environment.
2. From the repository root, install and verify DFL:

   ```sh
   make install
   "$HOME/.local/bin/dfl" version
   "$HOME/.local/bin/dfl" --help
   "$HOME/.local/bin/dfl" check examples/hello.dfl --config examples/init.dfl --adapter pi
   "$HOME/.local/bin/dfl" check examples/hello.dfl --config examples/init.dfl --adapter codex
   ```

   For a first installation, `make install` includes the [authoring skill](#install-the-authoring-skill).
   For updates or CLI-only requests, use `make install-cli` instead. Without
   Make, run `cargo install --path . --root "$HOME/.local" --force` and copy
   the skill separately for a first installation unless the user opted out.
   For a custom root, pass `PREFIX="$HOME/tools"` to Make or change Cargo’s
   `--root` to `"$HOME/tools"`. Substitute
   `"$HOME/tools/bin/dfl"` in the checks. Bare `make` only prints help.
   These checks do not start Pi or Codex. Stop on failure.
3. If `dfl` is not on `PATH`, use the full path for verification. Suggest a
   session-only command for the user’s shell: `set -gx PATH "$HOME/.local/bin" $PATH`
   for Fish or `export PATH="$HOME/.local/bin:$PATH"` for Bash, Zsh or sh.
   If the shell is unknown, ask before suggesting a command. Do not edit
   shell startup files without permission.

4. On first installation with the skill, [offer automation suggestions](#optional-automation-suggestions)
   unless the user already chose or declined them. Never enable them silently.

## Update an existing installation

1. In the DFL checkout, run `git status --short --branch`. Stop if there are
   local changes or the branch is not `master` tracking `origin/master`.
   Do not reset or stash the user's changes.
2. Locate the installed binary with `command -v dfl`. Confirm the installation
   prefix if the path is ambiguous. Run `git pull --ff-only` and stop on failure.
3. Read the updated [changelog](CHANGELOG.md) and this guide. Explain any
   required workflow syntax updates before replacing the binary. Follow the
   [binary install steps](#install-the-binary) with the existing prefix, then
   run the installed `dfl version` and `dfl doctor` with the intended adapter
   as described in [Verify the active config](#verify-the-active-config).
   Report warnings and errors.
4. Check existing workflows as described below. Do not overwrite the user's
   configuration, copied skills or starter workflows. A skill linked to this
   checkout does not need to be copied again. If the user also requested a
   VS Code update, rerun `make install-vscode` with the original extension
   directory. Verify that the link for the new version points to this checkout.

## Check existing workflows after an upgrade

DFL has no public release and the language header remains `(dfl 1)`. This
pre-release syntax change does not bump the language version. Existing
workflows written against earlier syntax must be updated to the current forms.
Check existing workflows, libraries, test suites and `init.dfl` with
`dfl check <file.dfl>` and ask before editing. Replace
`(resource "rules.md")` with `#"rules.md"`, replace the inline `(bash ...)`
statement with `(shell ...)`, review `include` and `run-file` targets that
used source-relative paths (workspace locators are `"path"`, resource locators
are `#"path"`, and artifact locators are `(artifact "path")`), and change test
mocks from `mock-bash` to `mock-shell` with `shell` call keys. Every workflow,
library, test suite and `init.dfl` uses `(dfl 1)`; configuration requires the
bare `(dfl 1)` header. Old workflows with prompts on agents also need their
prompt string (without `:prompt`), `:reads` and `:writes` moved to each call,
for example `(run writer "Draft a note." :writes ("note.md"))`. An unnamed call
keeps the agent's output key. See [run](docs/language.md#run) for independent
results. Use [block strings](docs/language.md#block-strings) for prompts that
need line breaks. After approved edits, run `dfl fmt FILE...`, then
`dfl check FILE` for each changed workflow, child, library and config.

When copying [workflows with imports](examples/include.dfl), review and copy
trusted libraries and resource files with their relative paths intact. `dfl
check` loads nested includes and static resource locators, validates
resource-located `run-file` children, and fingerprints them; `fmt` only formats
the files you give it.
Use `dfl view FILE` to inspect a workflow without running it. Interactive previews
open in Graph view. Press `[v]` to switch to Tree and back.
Use `--output tree` or `--output graph` to print once.
Use `dfl view FILE --output json` for noninteractive inspection. Do not share
exports that contain sensitive source data. This does not replace `dfl check`.
Use `dfl info FILE` to distinguish a library (`:type library`, not runnable)
from a workflow. The picker skips both libraries and workflows with
`:hidden #t`. You can still run a hidden workflow by path.

Keep credentials and unrelated private files outside project and user
`.dfl/workflows/` directories. Launching a workflow there saves the whole
workflow tree, including Git-ignored files, in the run directory.

When updating workflows, preserve each unfinished run's `sources/` directory
and `journal.jsonl`. Direct and isolated runs [save workflow sources](docs/runtime.md#source-snapshots)
at startup, except workspace and artifact `run-file` children and their
dependencies, which are saved on first load. Keep not-yet-loaded children and
live workspace or artifact scripts intact. Older runs without snapshots still
check original sources on resume.

For [document contracts](docs/language.md#document-contracts), copy libraries
that declare `spec` even if they contain no agents. For [JSON specs](docs/language.md#json-schemas),
copy each `:schema` resource with its path relative to the declaring file
intact. Review the schema before running: DFL sends its literal text to the
agent. `dfl check` checks schemas and bindings, not the documents. A dry run checks reached inputs and `validate`
against real files but skips producers. Positive `:retries` requires Pi or
Codex with native session support, not an external command. Preserve private
session state as well as the journal for interrupted corrections.

[`dfl fmt`](docs/runtime.md#dfl-fmt) also formats `init.dfl`. It does not
validate workflows or run steps. Use `dfl fmt --check FILE...`
for read-only checks or `dfl fmt --stdout FILE` to preview a change. For editor
integration, `dfl fmt --stdin` reads the buffer and writes formatted text to stdout.

All modes use the startup config. To change the default 80-column target,
set a positive integer in `init.dfl`, for example `(set :format-width 100)`.
For a single invocation, `dfl fmt --width 100 FILE` skips settings entirely,
even with `--config`. Editor rulers do not set the formatter width.

To check the installed CLI without an AI provider, run the example suite
from the repository root with `dfl test examples/feature.test.dfl`. The command
uses mocks, not the configured adapters. It does not read `init.dfl`. Use the
explicit path for this check: bare `dfl test` searches `.dfl/tests/` and
succeeds even if no suites exist. Use `dfl test --scope user` to run suites
in `~/.dfl/tests/` against user workflows, or `--scope all` for both scopes.

To check [for-in](docs/language.md#for-in) support without executing commands
from the workflow, run `dfl check examples/for-in.dfl`. If the CLI rejects
`for-in` or `:parallel`, check that the binary and skill match this checkout.

Use `dfl test examples/steps.test.dfl` to check simulated gate decisions,
named runs and child calls. Run `dfl test examples/gate-choices.test.dfl`
for simulated selections and custom answers. Check `dfl help gate` for
`approve --select` and `--custom` if the workflow uses [gate choices](docs/language.md#gate-choices).
These checks skip `:integration #t` cases. Do not
add `--integration` for an installation check: it includes those cases and
can execute real commands selected by `real-shell` and `real-script`.
The temporary workspace is not a sandbox.

For workflows with human review, check `dfl help gate` and use `dfl check FILE`
to verify syntax. Do not start a real run or answer an outstanding request to
verify an installation. Keep the original workspace and sources available.
[`dfl gate ID --output jsonl`](docs/runtime.md#dfl-gate) inspects a request
without advancing it. A run waiting for review exits `3`; rejection exits `4`.
Neither is an installation failure. Approval continues execution, not
publication. Never use `dfl apply ID` to answer a gate: on a stopped isolated
run with publication pending it publishes partial edits and prevents resume.

## Install the starter workflows

Only install the [four workflows](examples/workflows/) when requested.
Review them and their shared library first. Both patch workflows resolve
`lib/patch.dfl` relative to their own files. From the checkout root, run:

```sh
make install-workflows
```

Use `make install install-workflows` to install the CLI, skill and workflows together.
The workflow target copies missing files to `~/.dfl/workflows` regardless of
`PREFIX`. It skips identical files and rejects conflicts and destination
symlinks before copying. Stop on failure and ask before replacing anything.
For each installed or unchanged path, run `dfl fmt --check --width 80 FILE`,
`dfl check FILE` and `dfl info FILE`. Use the installed binary’s full path if needed.

Without Make, run this alternative in a POSIX shell with `dfl` on `PATH`:

```sh
(
  set -e
  root="$HOME/.dfl/workflows"
  for dir in "$HOME/.dfl" "$root" "$root/lib"; do
    if [ -L "$dir" ]; then
      printf 'Refusing destination symlink: %s\n' "$dir" >&2
      exit 1
    fi
    mkdir -p "$dir"
  done
  for src in examples/workflows/lib/*.dfl examples/workflows/*.dfl; do
    dest="$root/${src#examples/workflows/}"
    if [ -L "$dest" ] || [ -e "$dest" ]; then
      printf 'Skipped existing path: %s\n' "$dest"
      if [ -L "$dest" ] || [ ! -f "$dest" ] || ! cmp -s "$src" "$dest"; then
        exit 1
      fi
    else
      cp -n "$src" "$dest"
    fi
    dfl fmt --check --width 80 "$dest"
    dfl check "$dest"
    dfl info "$dest"
  done
)
```

Report skipped paths and failures. The script accepts identical files but stops
on a conflict to avoid mixing incompatible versions. Ask before replacing
anything. Do not run workflows during installation.

Tell the user to run `dfl run` in their project root. Suggest **Research a
codebase** first. To launch the installed starter directly, suggest
`dfl run research --scope user --param 'question=How is config loaded?'`.
The scope selects `~/.dfl/workflows/research.dfl` even if the project has
its own `research.dfl`. **Review local changes** needs Git. The other two workflows
edit files and can leave changes even on failure. Use only a trusted shell
command for `check` (required for features, optional for bugs). It runs on
the host, once per attempt, up to three times. Review the working tree before
committing.

## Install the authoring skill

`make install` and `make install-skill` link the full skill directory from this
checkout to `~/.agents/skills/dfl`, independent of `PREFIX`. Keep the checkout
in place. Report any skipped destination. Do not redirect an existing link or
overwrite a copy. Verify `SKILL.md` and `references/{authoring,language,runtime}.md`
are present for a new installation.

Without Make or for a standalone copy, copy the entire [dfl skill directory](.agents/skills/dfl/) to
`~/.agents/skills/dfl/` or to `.agents/skills/dfl/` in the target project.
Keep `SKILL.md`, `assets/` and `references/` together. The skill includes the
task guides, language reference and runtime reference. A standalone
copy needs no checkout after installation. Do not overwrite an existing installation or
follow an existing destination symlink without checking with the user.

### Optional automation suggestions

Ask once: “Should your coding agent suggest DFL automation when it notices
repeated work? This adds a short instruction to global `AGENTS.md` across
projects. Choose Pi, Codex, both, or skip.” The skill runs no background
monitor and needs no memory service. If unanswered, skip this step.

Show the [instruction](.agents/skills/dfl/assets/global-instructions.md) and
resolved destinations if requested. Only after explicit consent, run
`make install-context AGENT=pi`, `AGENT=codex` or `AGENT=all` as selected.
Without Make use the [standalone installer](docs/installation.md#global-automation-suggestions).
Check the reported paths. On conflict, stop and ask before any manual merge.
Do not replace unrelated instructions, links or overrides. Explain how to
reload and remove the block. On upgrades only refresh it if requested.

## Install editor support

When requested, detect installed editors, including graphical apps not on
`PATH`. Follow the guides for each one found: [VS Code](editors/vscode/README.md#install),
[Neovim](editors/nvim/README.md) and [Emacs](editors/emacs/README.md).
Do not install missing editors. Check for existing DFL support first. Avoid
duplicate entries and preserve unrelated settings and plugins. Ask before
replacing files or choosing between multiple configurations. Report which
integrations were installed or skipped and any restart steps.

## Select an adapter

For one launch, use `--adapter pi` or `--adapter codex`. For a persistent
choice, first find the active config: `--config` takes precedence over
`$DFL_CONFIG`, then `$XDG_CONFIG_HOME/dfl/init.dfl` (default:
`~/.config/dfl/init.dfl`). Read it before editing. Preserve unrelated settings
and comments. Never store credentials in `init.dfl`.

A minimal config for Codex is:

```scheme
(dfl 1)
(set :adapter "codex")
```

Use `"pi"` instead for Pi. Selection order is `--adapter`, `$DFL_ADAPTER`,
then `:adapter`. Without an explicit selection, DFL uses an external
`:agent-command` if configured, otherwise Pi. An `adapter` section configures
an adapter but does not select it.

## Configure commands only if needed

Append sections to the config, not to a workflow. Each section and each
field is optional. Define each adapter at most once.

```scheme
(adapter pi :command "pi" :flags ("--offline"))
(adapter codex :command "codex" :flags ("--strict-config"))
```

- **Pi:** `--pi-command` > `$DFL_PI_CMD` > Pi `:command` > `$PI_BIN` > `pi`.
  DFL splits the command without a shell. Arguments after the executable and
  `:flags` must use the [Pi allowlist](docs/language.md). `--provider`
  requires an effective model. Legacy `set` keys `:pi-command`, `:pi-flags`
  and `:models` configure Pi only. Do not define the same field both ways.
- **Codex:** `--codex-command` > `$DFL_CODEX_CMD` > Codex `:command` > `codex`.
  Use one executable without arguments or whitespace. It must support
  `mcp list --json` and `app-server --stdio` (verified with Codex 0.180.0).
  With `auth.json`, DFL uses the original home without a profile. Otherwise
  it uses a [temporary home](docs/runtime.md#temporary-codex-configuration).
  Config `:flags` and agent `:codex-flags` accept `--subagents`,
  `--no-subagents` and `--strict-config`. Do not repeat the agent key, repeat
  a flag or combine opposing switches, even across lists.
- Pi ignores `:codex-flags`. Codex ignores `:pi-flags`, `:tools` and
  `:exclude-tools`, even `:tools ()`. Both support `:mcp` and `:skills`.
  Omit `:skills` for default discovery. An explicit list suppresses the
  automatic catalog. Pi gets `--skill` for each entry; Codex gets names,
  descriptions and paths, not skill bodies. Neither selection nor `:skills ()`
  restricts file or tool access.

### Codex permissions for unattended runs

**Ask before enabling full access.** Selecting Codex does not disable its
approval or sandbox policies. When setting up unattended workflows, explain
that `--yolo` disables both for every Codex agent using this config. DFL
`--isolate` separates project edits but does not protect the host. Without
explicit consent, leave the policy unchanged.

With consent, merge `"--yolo"` into the existing Codex `:flags` in `init.dfl`.
For example, the section above becomes:

```scheme
(adapter codex :command "codex" :flags ("--strict-config" "--yolo"))
```

Keep existing models and the selected adapter. Do not duplicate the section
or put `--yolo` in an agent's `:codex-flags` or on the `dfl run` command line.

## Offer optional model profiles

During setup, offer aliases for the selected adapter. If the user declines,
leave model settings untouched. Never change the adapter's default model.

1. Confirm available model IDs with the user or the selected CLI. For Pi,
   use `pi --list-models` and consult `~/.pi/agent/settings.json` for defaults.
   `aliases.json` is extension-specific. For Codex, check its model picker or
   the user's configured model. Do not guess IDs or assume the two CLIs use
   the same names. DFL checks for non-empty IDs, not model availability.
2. Suggest `fast` for quick, inexpensive tasks, `worker` for everyday coding
   and tests, and `smart` for planning, complex analysis and review. Only
   `fast` and `smart` are required in each `:models` list. The same model can
   serve several roles with different thinking levels. Suggest only levels
   the model supports; omit the level if unsure. Show the proposed mapping
   and ask for confirmation before saving. Preserve existing profiles,
   including `default`, unless the user approves changes. Replace the
   placeholders and merge into the selected adapter's existing list.

   ```scheme
   (dfl 1)
   (adapter pi
     :models ((fast "PI_FAST_ID" "low")
              (worker "PI_WORKER_ID" "medium")
              (smart "PI_SMART_ID" "high")))
   (adapter codex
     :models ((fast "CODEX_FAST_ID" "low")
              (worker "CODEX_WORKER_ID" "medium")
              (smart "CODEX_SMART_ID" "high")))
   ```

3. Omit unused adapter sections. Put all profiles for each adapter in one
   list; duplicate names are errors. Only set a global model if requested,
   for example `(set :agent-vars (model "worker"))`. Keep the referenced
   profile in each adapter's list.

Workflow `:model` names a profile, never a concrete ID. DFL uses the selected
adapter's list only. An agent's profile overrides the global `:agent-vars`
model, including in child workflows. Without either reference, Pi or Codex
chooses the model. `:model default` requests the optional
profile named `default` just like any other profile.

If a reference has no profile list to look up, DFL warns and omits the model override;
the adapter chooses its model. With a list, an unknown name is an error.
Thinking still applies in this order: agent override (for example
`:model ("smart" "high")`), profile, then global `thinking`. Allowed levels:
`off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`.

## Set timeouts or a log root

A config starts with exactly `(dfl 1)` and accepts only `set` and `adapter`
forms after it. Use `--workspace` or a workflow workspace, not a config key.
Use `--dry-run` on `run` only. These optional settings show the default
timeouts and an example log override:

```scheme
(set :agent-timeout "30m")
(set :bash-timeout "5m")
(set :log-dir "~/.local/state/dfl/logs")
```

Use a positive integer followed by `s`, `m` or `h`. The last timeout setting
wins. Neither timeout has a CLI or environment override. Only a `shell` or
`run-script` statement can override its timeout with `:timeout`. The
`:bash-timeout` key keeps its legacy name and applies to both.

## Verify the active config

Use `dfl help doctor` to see the diagnostic options.
Run [`dfl doctor`](docs/runtime.md#dfl-doctor) in the intended environment,
even if there is no config file. If the user selects an adapter per launch,
use `dfl doctor --adapter pi` or `dfl doctor --adapter codex` to match that
launch. Without a configured adapter or external command, DFL defaults to Pi.
Doctor checks the local setup without running commands or writing files.
Report warnings even when it exits `0`. It does
not verify sign-in, model availability or actual writes.

If you use a config file, substitute its path and run these checks from the
repository root in a POSIX shell. Run only the dry-run lines for the intended
adapters. First check the configured selection without a CLI or environment
adapter override. If you created or edited the config, run
`dfl fmt "$cfg"` after setting `cfg` and before `dfl check`.

```sh
cfg="${DFL_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/dfl/init.dfl}"
env -u DFL_ADAPTER dfl check "$cfg" --config "$cfg"
work=$(mktemp -d)
cp README.md "$work/README.md"
dfl run examples/hello.dfl --config "$cfg" --adapter pi --dry-run --verbose --workspace "$work"
dfl run examples/hello.dfl --config "$cfg" --adapter codex --dry-run --verbose --workspace "$work"
```

- `check` loads the startup config before the target. It recognizes configs
  by `set` or `adapter`; a header alone works at startup but fails as a
  workflow check. Expect `ok <file>  config  forms <N>` or a terminal `✓`.
  It validates the selected adapter, section commands and flags, durations,
  profile lists and global model reference for that selection. An override
  can mask a bad configured selection. It does not validate the legacy
  `:pi-command` tail or build agent arguments.
- In both previews, check the `instructions` block for `Restrictions:` below
  the writing instructions. The workflow sets `:restrictions` on `agent`, not
  in `init.dfl`. It guides the model but does not restrict file access.
- Leave isolation and automatic publication off unless requested. For manual
  review in a Git project, use `dfl run --isolate --no-auto-apply`. In
  `init.dfl`, `(set :isolate #t)` enables isolation. `(set :auto-apply #t)`
  also enables isolation and publishes edits after success. With either
  setting, `dfl exec` requires explicit `--no-isolate` to work in place.
  Check workflow requirements before launch: `:isolate #t` requires a private
  snapshot and rules out `exec`; `:isolate #f` requires direct execution.
  With no explicit mode, `run` follows the root requirement. A conflicting
  mode fails rather than overriding the workflow. `--no-auto-apply` alone
  does not select a mode. Never put `:auto-apply` in a workflow.
  Never apply or discard a run as an installation check. Manual
  and automatic publication can leave [unmerged paths](docs/runtime.md#resolve-a-published-conflict)
  in the original Git index even when the command exits nonzero. Do not retry
  a `conflicted` publication.
- Dry-run creates run directories and previews `pi argv` or `codex argv`.
  It checks Pi's effective command and `--provider` rule or the combined
  Codex flags. Codex argv shows static server arguments, not thread settings.
  Dry-run does not launch either CLI, discover Codex MCP servers or
  verify credentials. JSONL `dry_run.argv` excludes the prompt and is `null`
  for external commands.
- [Interactive notifications](docs/runtime.md#interactive-notifications) need
  no configuration. The defaults are `(set :notifications auto :bell #t)`. In Orca, `auto` delegates messages and sound to Orca.
  Elsewhere it tries `osascript` on macOS or `notify-send` on Linux, then
  a recognized terminal. To disable both DFL messages and the terminal bell,
  use `(set :notifications off :bell #f)` in `init.dfl`.
- Report the path, adapter, profile mapping or fallback, checks and warnings.
  Use a **new** run to test changes. `dfl resume <run_id>` uses journaled
  settings, not the current config or adapter/log overrides. It accepts only
  `--workspace`, `--verbose` and `--output`. In an interactive text
  session, `dfl resume` opens a picker and completed runs open read-only.
  The header shows `[1] Workflow`, `[2] Result`, `[3] Changes` and `[4] Artifacts`.
  In Workflow, `[v]` switches between Tree and Graph. The view, selected step
  and follow setting persist across tabs.
  Press a number to select a tab. `[Tab]` cycles forward and `[Shift+Tab]` backward.
  Letter commands accept either case on English and Russian layouts. Input
  fields preserve typed text. Ctrl shortcuts depend on the terminal sending
  the corresponding control code.
  A dot marks unread results. In [Changes](docs/runtime.md#changes-tab),
  select a file with `[↑/↓]` to preview its diff. `[Enter]` opens it full screen.
  To enable `[o] Open external` on the dashboard and at gates, configure a
  GUI file comparison tool in `init.dfl`, for example on macOS:
  `(set :diff-command ("opendiff" "{{before}}" "{{after}}"))`.
  There is no default. Keep both placeholders as standalone arguments.
  DFL uses no shell. Each press opens fresh copies of the selected file only.
  DFL never waits for the viewer or writes edits back. Private snapshots older
  than 24 hours are removed on the next export.
  In the other tabs, `[Enter]` opens Details with live assistant previews.
  Press `[l]` for tool output or `[t]` for available thinking summaries.
  `[Esc]` closes Details. `[Ctrl+C]` interrupts work. Press `[r]` to resume
  after interruption or retry after failure. `[Ctrl+R]` opens the rerun menu
  in either case. After success, `[r]` opens that menu. Confirm with `[Enter]`.
  Press `[q]` to close the dashboard.
  Use `--verbose` for streaming text or `--output jsonl`
  for machine-readable events. Noninteractive `resume` requires an unfinished run ID.
  `dfl exec <file.dfl>` prints only
  the root return value, creates no resumable journal and rejects `--output`,
  `--verbose` and `--dry-run`.
