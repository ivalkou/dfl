# VS Code extension for DFL

The extension provides TextMate syntax highlighting and a document formatter
for `.dfl` files. It needs no build step or npm packages.

Run `dfl resume` in the integrated terminal on macOS or Linux to browse sessions for
the current workspace. The [session controls](../../docs/runtime.md#interactive-sessions)
belong to the CLI, not the extension.

In the interactive dashboard, `Esc` closes Details and `Ctrl+C` interrupts
active work. After success, failure or interruption, the dashboard stays
open. Press `q` or `Ctrl+C` to exit. Noninteractive runs do not wait for a
keypress.

## Install

From the repository root:

```sh
make install-vscode
```

This creates a `dfl.dfl-<version>` symlink to `editors/vscode`. Make checks
that `editors/vscode/package.json` matches the release version in `Cargo.toml`.
After an upgrade, rerun the command. It removes obsolete version links to
this checkout only after the new link is in place. It refuses to overwrite
a conflicting file, directory or link. With Python 3 available, it also updates
existing `extensions.json` entries whose `location.path` names a versioned
link to this checkout in the selected directory. The installer resolves
symlinks in the directory path but matches the link name exactly. If
`relativeLocation` is present, it must agree with that name. Other entries
are left unchanged.

If `extensions.json` exists but Python 3 is unavailable, the installer warns
and keeps the old links so the registry paths still work. Rerun
`make install-vscode` with Python 3 on `PATH` to update the registry and
remove obsolete links to this checkout.

The default location is `~/.vscode/extensions`, or `~/.vscode-oss/extensions` when
`~/.vscode-oss` exists. Reload VS Code (`Developer: Reload Window`) and open
any `.dfl` file.

For remote, portable, or custom extension directories, override
`VSCODE_EXTENSIONS`:

```sh
make install-vscode VSCODE_EXTENSIONS="$HOME/.vscode-oss/extensions"
```

Manual install without `make`:

```sh
version=$(awk -F '"' '/^[[:space:]]*"version"[[:space:]]*:/ {print $4; exit}' editors/vscode/package.json)
mkdir -p ~/.vscode/extensions
ln -s "$PWD/editors/vscode" "$HOME/.vscode/extensions/dfl.dfl-${version:?}"
```

To uninstall, remove only the `dfl.dfl-<version>` symlink that points to
this checkout and reload VS Code. After a manual upgrade, check for stale links.

## Format a document

Run `dfl version` in the integrated terminal to check the CLI on `PATH`.
Run `dfl help fmt` to see formatter options.

The grammar highlights `:isolate` in workflow headers and `init.dfl`.
`:auto-apply` and `:diff-command` are config-only. The grammar highlights
`{{before}}` and `{{after}}` as placeholders but does not check option scope.
In `:diff-command`, pass them as separate arguments for the selected file's
launch and current snapshots. Press `[o]` in Changes to open the GUI viewer.
Use `dfl check init.dfl` to validate configuration.
Run `dfl view FILE` in the terminal to open a flowchart.
Press `v` to switch between Graph and Tree.
Use `dfl view FILE --output graph` to print the flowchart and exit.
Use `dfl view FILE --output json` for structured data with source locations.
Run `dfl doctor` there to check the local setup without running a workflow.
From the project root, `dfl run review --scope project` launches the saved
`.dfl/workflows/review.dfl`, regardless of the active editor tab.

Make sure the VS Code extension host can find `dfl` on its PATH. In a trusted
workspace, use **Format Document** to run `dfl fmt --stdin` on the current text.
In Restricted Mode, highlighting still works, but the extension runs no command.

This repository enables format on save for DFL files in its workspace settings.
To enable it in another project, copy [examples/settings.json](examples/settings.json)
to `.vscode/settings.json` in the project root. If the file already exists, merge
the `[dfl]` settings below instead of replacing the file:

```json
{
  "[dfl]": {
    "editor.defaultFormatter": "dfl.dfl",
    "editor.formatOnSave": true,
    "editor.formatOnSaveMode": "file",
    "editor.rulers": [80]
  }
}
```

The ruler is only a visual guide. To change the formatter target from 80 to
100 columns, add `(set :format-width 100)` to the DFL startup config.

If `dfl fmt` fails or returns no text for nonblank input, the formatter
reports an error to VS Code, using stderr when available. It returns no edits
if you cancel formatting or close or change the document while the command runs.

## Scope

The extension covers comments (`;`), double-quoted strings with escapes and
line continuations, resource locators (`#"..."`), raw `"""` blocks, `{{...}}`
templates, keywords (`:name`), booleans (`#t`, `#f`), integers, built-in
functions, forms (`shell`, `run-script`, `mock-shell` and others), symbols, and
parentheses. It does not provide an LSP, diagnostics, or a Tree-sitter grammar.
In a named call such as `(run draft writer "Write a summary.")`, the grammar
distinguishes the result `draft` from the agent `writer`.
In `(agent a"b)` and `(run a"b "Write a summary.")`, the quote inside `a"b`
belongs to the name and does not start a string.

Only ordinary strings and raw blocks highlight templates such as
`{{output:qa.review}}` and `{{output?:qa.review}}`. In `(agent {{output:q{a.x}})`,
the agent name is a symbol. Qualified names can contain single braces, as in
`{{output:q{a.x}}`. Opening braces are read in pairs, so `{{{output:q{a.x}}`
stays literal. In `{{output:q.a\nb}}`, `\n` is part of the name only in a raw
block. In an ordinary string it becomes a newline, which invalidates the name.
Neither part of a qualified name may start with a quote or contain Unicode
whitespace. An internal quote is valid: write `{{output:q.a\"b}}` in an
ordinary string or `{{output:q.a"b}}` in a raw block.
