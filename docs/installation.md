# Install and update DFL

[DFL](../README.md) · [Language reference](language.md) · [Runtime reference](runtime.md)

[Install](#installation) · [Starter workflows](#install-starter-workflows-optional) · [Authoring skill](#install-the-authoring-skill) · [Editors](#editor-support) · [Update](#update-dfl)

## Requirements

- **Operating system:** macOS or Linux. Windows is not yet supported.
- **Build from source:** Rust 1.70 or later and Cargo. Make is optional.
- **Clone and update the repository:** Git. The worked example also uses Git
  to capture the patch for review.
- **Run shell steps:** Bash.
- **Run agents:** Install and sign in to [Pi](https://pi.dev/) or
  [Codex](https://developers.openai.com/codex/). You only need the one you use.

Formatting, validation, workflow tests and dry runs do not require a signed-in agent.
`dfl doctor` checks for the selected executable but does not start it.

## Installation

Use the [installation prompt](../README.md#with-an-ai-agent) to let your agent
clone the repository and handle setup. If you already have a checkout, use
[the shorter prompt below](#install-with-an-agent).

For manual installation, clone the repository and enter its directory:

```sh
git clone https://github.com/ivalkou/dfl.git
cd dfl
```

Then [install manually](#install-manually).

### Install with an agent

Open the DFL repository in your agent and paste this prompt. It uses the
local [installation guide](../AI_INSTALL.md).

```text
Install and configure DFL for me. Follow ./AI_INSTALL.md in the repository root.
Check which agent CLIs I have installed. Ask which one to use if both are
available. Use the selected adapter for doctor and the dry run.
Install the CLI, skill, starter workflows and DFL support for each installed
editor (VS Code, Neovim, Emacs). Preserve existing settings and files.
Offer fast, worker and smart model profiles using available models and
supported thinking levels. Confirm before saving and keep the default model
unchanged. Do not start a paid model run.
```

### Install manually

Run `make install` from the repository root. This builds DFL with
Cargo, installs or replaces `~/.local/bin/dfl` and links the [authoring skill](#install-the-authoring-skill)
to `~/.agents/skills/dfl`. Keep the checkout in place for the link to work.
Use `make install-cli` for the CLI alone. Bare `make` lists the targets.

```sh
make install
```

Without Make, install the CLI with Cargo, then [copy the skill](#install-the-authoring-skill):

```sh
cargo install --path . --root "$HOME/.local" --force
```

For a custom location, use `make install PREFIX="$HOME/tools"` or change
Cargo's `--root` to `"$HOME/tools"`. Use `$HOME/tools/bin` instead of
`$HOME/.local/bin` in the steps below.

### Configure PATH

If `dfl` is not on `PATH`, use `"$HOME/.local/bin/dfl"` directly or run the
command for your shell in the current session:

| Shell | Command |
| --- | --- |
| Bash, Zsh, sh | `export PATH="$HOME/.local/bin:$PATH"` |
| Fish | `set -gx PATH "$HOME/.local/bin" $PATH` |

### Verify the installation

Run `dfl version`. Use `dfl help` to list commands and `dfl help run` to see
launch options and an example. Then choose **one** of the following checks for your adapter.
No config file is required. Pi is the default unless you
[select another adapter](runtime.md#configuration-initdfl).

**Pi:**

```sh
dfl doctor --adapter pi
dfl run examples/hello.dfl --adapter pi --dry-run
```

**Codex:**

```sh
dfl doctor --adapter codex
dfl run examples/hello.dfl --adapter codex --dry-run
```

[`dfl doctor`](runtime.md#dfl-doctor) checks settings, executables and
paths without running commands or writing files. It does not verify credentials
or model availability. The dry run previews the workflow without model requests.

### Install starter workflows (optional)

Copy the starter workflows and their shared library to `~/.dfl/workflows`:

```sh
make install-workflows
```

To install the CLI, skill and starter workflows in one step, use
`make install install-workflows` instead of `make install`. The workflow target
skips identical files and stops before copying if a destination conflicts.
Without Make, follow the [manual steps](../AI_INSTALL.md#install-the-starter-workflows).

### Install the authoring skill

The [DFL skill](../.agents/skills/dfl/SKILL.md) helps coding agents write and
check workflows. `make install` includes it by default. To add it to an
existing CLI installation, run `make install-skill` from the repository root.

Both targets link the entire `.agents/skills/dfl/` directory, including
`references/` and `assets/`, to `~/.agents/skills/dfl`. `PREFIX` affects only the CLI.
If the destination already exists, Make leaves it untouched. If Make reports
a skipped path, check the existing skill before replacing it.

Without Make, or if you plan to remove the checkout, copy the entire
`.agents/skills/dfl/` directory to `~/.agents/skills/dfl/` instead. Do not
copy into an existing symlink.

### Global automation suggestions

With the skill installed, you can ask Pi or Codex to notice repeated work
and suggest DFL workflows even when you do not mention DFL. This adds a
[short instruction](../.agents/skills/dfl/assets/global-instructions.md) across
projects. It does not start a monitor. Ordinary `make install` never changes
global instructions.

```sh
make install-context AGENT=pi        # Pi only
make install-context AGENT=codex     # Codex only
make install-context                 # Both (AGENT=all)
make uninstall-context AGENT=pi      # Remove only Pi's managed block
make uninstall-context               # Remove both managed blocks
```

The targets use `rustc` and write `AGENTS.md` in `~/.pi/agent` and
`~/.codex`, respecting absolute `PI_CODING_AGENT_DIR` and `CODEX_HOME`
overrides. Without Make, from the checkout run:

```sh
(
  set -e
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  rustc --edition 2021 scripts/context.rs -o "$tmp/context"
  AGENT=pi "$tmp/context" install-context
)
```

Choose `pi`, `codex` or `all`; use `uninstall-context` to remove instead.
Reload Pi with `/reload` and start a new Codex session.

Avoid concurrent edits during installation or removal. Each file is updated
separately, not as a transaction across both agents. The installer uses
system `cp` to preserve metadata on replacement (`--preserve=all` on Linux).
Rerun installation to refresh an unchanged managed block. An exact standalone
copy of the instruction is adopted without duplication. Other content is
preserved. Edited or ambiguous blocks, linked files and conflicting
`AGENTS.override.md` files require manual review before installation. If
removal leaves no content, the installer removes the file. Uninstall before
editing the managed block if you want to maintain your own copy.

## Editor support

DFL includes optional syntax highlighting and formatting for `.dfl` files in
VS Code, Neovim and Emacs. Highlighting works without the CLI. Formatting
uses `dfl fmt --stdin` and does not run the workflow.

The instructions below use files from your local DFL checkout. Keep it in
place and replace `/path/to/dfl` with its absolute path.

### VS Code

From the DFL repository root, link the extension to your checkout:

```sh
make install-vscode
```

After an upgrade, rerun `make install-vscode` to update the versioned link.
Run **Developer: Reload Window** from the Command Palette, then open a `.dfl`
file. In a trusted workspace, use **Format Document**. The extension host must
find `dfl` on `PATH`. No npm packages or build step are required.

See the [VS Code guide](../editors/vscode/README.md) for custom installation
paths, installation without Make and format on save.

### Neovim

Add this line to `init.lua`, restart Neovim and open a `.dfl` file:

```lua
vim.opt.runtimepath:prepend("/path/to/dfl/editors/nvim")
```

No plugin manager is required. With Neovim 0.10 or later and `dfl` on `PATH`,
run `:DflFormat` to format the current buffer. To enable formatting on save,
add `vim.g.dfl_format_on_save = true` to `init.lua`.

See the [Neovim guide](../editors/nvim/README.md) for manual installation and
terminal session controls.

### Emacs

For Emacs 28 or later, add this line to your init file and restart Emacs:

```elisp
(load "/path/to/dfl/editors/emacs/dfl-mode.el")
```

Open a `.dfl` file and run `M-x dfl-format-buffer` to format it. Emacs must
find `dfl` in `exec-path`. To enable formatting on save, add
`(setq dfl-format-on-save t)` after the `load` line.

See the [Emacs guide](../editors/emacs/README.md) for details.

## Update DFL

### Update with an agent

Open your existing DFL checkout in the agent and paste this prompt:

```text
Read ./AI_INSTALL.md before updating DFL. Check git status --short --branch.
Stop unless the working tree is clean and master tracks origin/master.
Run git pull --ff-only. Stop on failure. Read the updated ./AI_INSTALL.md
and ./CHANGELOG.md. Explain any required migration before replacing the CLI.
Keep the existing installation prefix, config, workflows and skill edits.
Verify the installed binary with dfl version and dfl doctor using my selected
adapter. Do not start any agents or model runs.
```

### Update manually

From the root of your DFL checkout, run `git status --short --branch`.
Continue only on a clean `master` branch that tracks `origin/master`.

```sh
git pull --ff-only
```

Read the updated [changelog](../CHANGELOG.md) for migration steps. Then reinstall
and check the binary. For the default installation path, run the commands
below. **For Codex, replace `--adapter pi` with `--adapter codex`.**

```sh
make install-cli
"$HOME/.local/bin/dfl" version
"$HOME/.local/bin/dfl" doctor --adapter pi
```

For a custom prefix, pass the original `PREFIX` to `make install-cli` and
check the binary under that prefix. Without Make, repeat the Cargo command
from [manual installation](#install-manually).

`make install-cli` replaces only the CLI. It leaves your configuration and workflows
alone. [Check existing workflows](../AI_INSTALL.md#check-existing-workflows-after-an-upgrade)
after the update. If you copied the skill or starter workflows, compare them
with the new files before merging changes. A skill symlink to this checkout
already uses the updated files.
