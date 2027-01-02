# Install and configure DFL

Follow only the steps the user requested. For a first install, check the
[requirements](docs/installation.md#requirements), install the CLI and requested
extras, then [verify the active config](#verify-the-active-config). For an
existing checkout, [update safely](#update-an-existing-installation) first.

DFL works without a config file. Real agent runs require an installed,
authenticated Pi or Codex CLI. **Do not start a real workflow, answer a gate,
apply changes or discard a run to verify an installation.**

## Install the binary

1. Check `rustc --version` (Rust 1.70+) and `cargo --version`. If either is
   missing or outdated, ask before installing or updating Rust.
2. From the repository root, choose one target:
   - `make install` installs the CLI and links the [authoring skill](#install-the-authoring-skill).
   - `make install-cli` installs only the CLI. Use it for updates.
   - Without Make, run `cargo install --path . --root "$HOME/.local" --force`
     and copy the skill separately if requested.

   For a custom root, pass `PREFIX="$HOME/tools"` to Make or change Cargo's
   `--root`. Use that root instead of `$HOME/.local` in the checks below.
3. Verify the installed binary. These checks do not start either adapter.
   Stop on failure.

   ```sh
   "$HOME/.local/bin/dfl" version
   "$HOME/.local/bin/dfl" --help
   "$HOME/.local/bin/dfl" check examples/hello.dfl --config examples/init.dfl --adapter pi
   "$HOME/.local/bin/dfl" check examples/hello.dfl --config examples/init.dfl --adapter codex
   ```

4. Check `command -v dfl`. If it does not resolve to the new binary, use
   the full path throughout. For this session, suggest
   `export PATH="$HOME/.local/bin:$PATH"` for Bash, Zsh or sh, or
   `set -gx PATH "$HOME/.local/bin" $PATH` for Fish. Ask if the shell is
   unknown. Do not edit [startup files](docs/installation.md#configure-path)
   without permission.

## Update an existing installation

1. Run `git status --short --branch` in the checkout. Stop for local changes
   or a branch other than `master` tracking `origin/master`. Do not reset or
   stash the user's changes.
2. Locate the binary with `command -v dfl`. Confirm the prefix if ambiguous.
   Run `git pull --ff-only` and stop on failure.
3. Reread this guide and the [changelog](CHANGELOG.md). Explain any required
   migrations before replacing the binary. Follow the [binary install steps](#install-the-binary)
   with the existing prefix, then [verify the active config](#verify-the-active-config)
   and check existing workflows below.
4. Do not overwrite config, copied skills or starters. A linked skill updates
   with the checkout; [check its contents](#install-the-authoring-skill).
   For a requested VS Code update, rerun `make install-vscode` with the
   original extension directory and verify the new link points here.

## Check existing workflows after an upgrade

Run `dfl check FILE` for existing workflows, libraries, test suites and
`init.dfl`. Ask before editing. The [language version](docs/language.md#language-versions-and-compatibility)
is independent of the CLI version. Keep `(dfl 1)`; config requires the bare
header. For older files, check these migrations:

- Replace `(resource "rules.md")` with `#"rules.md"`. Review `include` and
  `run-file` [locators](docs/language.md#locators): plain strings resolve
  from the workspace, not the declaring file.
- Replace `(bash ...)` with `(shell ...)` and `mock-bash` with `mock-shell`,
  including `shell` call keys in expectations.
- Move the prompt, `:reads` and `:writes` from the agent to each [run](docs/language.md#run),
  for example `(run writer "Draft a note." :writes ("note.md"))`.

After approved edits, run `dfl fmt FILE...`, then `dfl check FILE` for each
changed file. For read-only checks use [`dfl fmt --check FILE...`](docs/runtime.md#dfl-fmt).
Formatting does not validate a workflow.

When copying workflows, keep trusted libraries, resource scripts, child
workflows and [schemas](docs/language.md#json-schemas) in their relative
locations. Review schemas for sensitive data before running: DFL includes
the full schema text in the agent prompt. Keep credentials and unrelated
private files outside workflow directories. [Source snapshots](docs/runtime.md#source-snapshots)
can include the whole tree, even unused and Git-ignored files. For unfinished runs,
preserve `sources/`, `journal.jsonl`, [correction sessions](docs/runtime.md#correction-sessions),
live scripts and children not yet loaded. Older runs may need original sources.

For model-free smoke tests, run these from the checkout root:

```sh
dfl check examples/learn/control-flow/nested-loops.dfl
dfl test examples/recipes/review-feature/feature.test.dfl
dfl test examples/steps.test.dfl
dfl test examples/learn/gates/choices.test.dfl
dfl help gate
```

If `for-in`, `:parallel`, `approve --select` or `--custom` is missing, check
that the binary and skill match this checkout. Use explicit suite paths:
bare [`dfl test`](docs/runtime.md#dfl-test) can succeed without finding any
suites. Tests use mocks, not `init.dfl` or adapters. **Do not add
`--integration`**: opted-in cases can execute real commands. Temporary
workspaces are not sandboxes. For pending decisions, see [gate inspection](docs/runtime.md#dfl-gate).

## Install the starter workflows

Only install the [four starters](examples/workflows/) when requested. Review
them and `lib/patch.dfl` first. Both patch workflows need that library at its
original relative path. From the checkout root, run:

```sh
make install-workflows
```

Use `make install install-workflows` for the CLI, skill and starters together.
The target copies missing files to `~/.dfl/workflows` regardless of `PREFIX`.
It skips identical files and rejects conflicts and destination symlinks before
copying. Stop on failure, compare conflicting files and ask before replacing
anything. For each installed or unchanged file, run `dfl fmt --check --width 80 FILE`,
`dfl check FILE` and `dfl info FILE`.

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

Report skipped paths and failures. The script stops at the first conflict.
Suggest `dfl run` in the user's project root and **Research a codebase**
first. To bypass a project workflow of the same name, suggest
`dfl run research --scope user --param 'question=How is config loaded?'`.
[Review local changes](docs/running.md#ready-to-run-developer-workflows)
needs Git and direct execution. The patch workflows can leave edits even on
failure. Only supply trusted `check` commands: they run on the host up to
three times (required for features, optional for bugs).

## Install the authoring skill

`make install` and `make install-skill` link the entire [skill directory](.agents/skills/dfl/)
to `~/.agents/skills/dfl`, independent of `PREFIX`. Keep the checkout in place.
Report skipped paths. Never redirect a link or overwrite a copy without consent.

Without Make, or for a standalone installation, copy the entire directory to
`~/.agents/skills/dfl/` or the target project's `.agents/skills/dfl/`. Do not
copy into an existing symlink. A standalone copy needs no checkout afterward.

Verify the link target or copy and check **every bundled file**, including
`SKILL.md`, `assets/global-instructions.md` and all task guides and references
under `references/`. From the checkout root, use an absolute path for `skill`
if checking a project install:

```sh
(
  skill="$HOME/.agents/skills/dfl"
  cd .agents/skills/dfl || exit 1
  for file in SKILL.md assets/* references/*.md; do
    cmp "$file" "$skill/$file" || exit 1
  done
)
```

Report any missing or differing file; ask before fixing it. On first install,
[offer automation suggestions](#optional-automation-suggestions) unless the
user has already chosen or declined them.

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
choice, find the active config: `--config` takes precedence over `$DFL_CONFIG`,
then `$XDG_CONFIG_HOME/dfl/init.dfl` (default: `~/.config/dfl/init.dfl`).
Read it before editing. Preserve unrelated settings and comments. Never store
credentials in `init.dfl`.

A minimal config for Codex is:

```scheme
(dfl 1)
(set :adapter "codex")
```

Use `"pi"` instead for Pi. Selection order is `--adapter`, `$DFL_ADAPTER`,
then `:adapter`. Without an explicit selection, DFL looks for an external
command in this order: `--agent-command`, `$DFL_AGENT_CMD`, `:agent-command`.
If none is set, DFL uses Pi. An `adapter` section configures an adapter but
does not select it.

## Configure commands only if needed

Merge these optional sections into `init.dfl`, not a workflow. Define each
adapter at most once. Check [command precedence](docs/runtime.md#config-lookup-and-precedence)
before editing:

```scheme
(adapter pi :command "pi" :flags ("--offline"))
(adapter codex :command "codex" :flags ("--strict-config"))
```

- **Pi:** `--pi-command` > `$DFL_PI_CMD` > Pi `:command` or `:pi-command` > `$PI_BIN` > `pi`.
  `$PI_BIN` is a single executable path. DFL splits other command strings
  without a shell. Arguments and `:flags` must use the [Pi allowlist](docs/language.md#adapter-flags).
  `--provider` requires an effective model. Do not duplicate Pi fields with
  top-level `:pi-command`, `:pi-flags` or `:models`.
- **Codex:** `--codex-command` > `$DFL_CODEX_CMD` > Codex `:command` > `codex`.
  Use one executable without arguments or whitespace. It must support
  `mcp list --json` and `app-server --stdio`. Check [flag conflicts](docs/runtime.md#codex-flags)
  and [adapter differences](docs/runtime.md#agent-options-by-adapter) before
  switching. In particular, Codex ignores Pi tool lists.

### Codex permissions for unattended runs

**Ask before enabling full access.** Selecting Codex does not disable its
approval or sandbox policies. Explain that `--yolo` disables both for every
Codex agent using this config. DFL isolation separates project edits but does
not protect the host. Without explicit consent, leave the policy unchanged.

With consent, merge `"--yolo"` into the existing Codex `:flags` in `init.dfl`.
For example, the section above becomes:

```scheme
(adapter codex :command "codex" :flags ("--strict-config" "--yolo"))
```

Keep existing models and the selected adapter. Do not duplicate the section
or put `--yolo` in an agent's `:codex-flags` or on the `dfl run` command line.

## Offer optional model profiles

Offer aliases for the selected adapter. If declined, leave model settings
untouched. Never change the adapter's own default model.

1. Confirm available model IDs with the user or CLI. For Pi, use
   `pi --list-models` and consult `~/.pi/agent/settings.json` for defaults.
   For Codex, check its model picker or configured model. Do not guess IDs
   or assume the CLIs use the same names. DFL cannot verify availability.
2. Suggest `fast` for quick tasks, `worker` for coding and tests, and `smart`
   for planning and complex reviews. Each list requires `fast` and `smart`.
   One model can serve several roles. Omit thinking levels if unsure.
3. Show the proposed mapping and **confirm before saving**. Replace the
   placeholders and merge just the selected adapter's profiles into its
   existing list. Preserve existing names, including `default`, unless the
   user approves changes. For example:

   ```scheme
   (adapter pi
     :models ((fast "PI_FAST_ID" "low")
              (worker "PI_WORKER_ID" "medium")
              (smart "PI_SMART_ID" "high")))
   ```

For Codex, use `adapter codex` and Codex IDs. Workflows reference profiles,
not model IDs. Defining a profile does not select it. Only set a global
model if requested, e.g. `(set :agent-vars (model "worker"))`. Ensure the
name exists for every adapter in use. See [model profiles and defaults](docs/runtime.md#model-profiles-and-defaults)
for thinking levels, overrides and missing-profile behavior.

## Set timeouts or a log root

These optional settings show the default timeouts and an example log override:

```scheme
(set :agent-timeout "30m")
(set :bash-timeout "5m")
(set :log-dir "~/.local/state/dfl/logs")
```

Use a positive integer followed by `s`, `m` or `h`. `:bash-timeout` covers
both `shell` and `run-script`. See [timeouts](docs/runtime.md#timeouts) and
[log locations](docs/runtime.md#logs-and-run-directories).

## Verify the active config

Run [`dfl doctor`](docs/runtime.md#dfl-doctor) in the intended environment,
even without a config. Match any per-launch `--adapter` and `--config` flags.
Report warnings even on exit `0`. Doctor does not verify sign-in, model
availability or actual writes.

If using a config, set `cfg` to its actual path. **Only if you created or
edited it**, run `dfl fmt "$cfg"` before checking. Check the configured
selection without a CLI or environment adapter override:

```sh
cfg="${DFL_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/dfl/init.dfl}"
# If you changed the config: dfl fmt "$cfg"
env -u DFL_ADAPTER dfl check "$cfg" --config "$cfg"
```

[`check`](docs/runtime.md#dfl-check) identifies config by `set` or `adapter`.
A bare header works at startup but is not a standalone config check. An
adapter override can mask a bad configured selection. `check` does not build
agent arguments or validate the legacy `:pi-command` tail.

From the checkout root, preview the selected adapter in a temporary workspace.
Use `adapter=codex` for Codex. Add `--config "$cfg"` if using a custom path.

```sh
adapter=pi
work=$(mktemp -d) && cp README.md "$work/README.md" &&
  dfl run examples/hello.dfl --adapter "$adapter" --dry-run --verbose --workspace "$work"
```

- Inspect the [dry-run preview](docs/runtime.md#dry-run-preview) for `pi argv`
  or `codex argv` and `Restrictions:` below the writing instructions. These
  are prompts, not permissions. Dry runs create run directories but do not
  launch agents, discover Codex MCP servers or verify credentials.
- Leave [isolation and automatic publication](docs/runtime.md#run-isolation)
  off unless requested. For manual review in Git, suggest
  `dfl run --isolate --no-auto-apply`. For optional dashboard settings see
  [external diff viewers](docs/runtime.md#changes-tab) and [notifications](docs/runtime.md#interactive-notifications).
- A [publication conflict](docs/runtime.md#recover-or-publish-isolated-work)
  returns a nonzero exit code **after** updating the worktree and Git index.
  Resolve conflicts in Git. Never reapply or resume a `conflicted` run.
- Report the binary and config paths, adapter, profile mapping or fallback,
  checks, warnings and skipped steps. Use a **new** dry run for changed settings.
  [`dfl resume ID`](docs/runtime.md#dfl-resume) restores journaled settings.
  It accepts `--workspace`, `--verbose`, `--output`, `--auto-apply` and
  `--no-auto-apply`, not config, adapter or log overrides.
