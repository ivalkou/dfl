# VS Code extension for DFL

Declarative VS Code extension that provides TextMate syntax highlighting and
basic language configuration for `.dfl` files. No build step is required.

Run `dfl resume` in the integrated terminal on macOS or Linux to browse sessions for
the current workspace. The [session controls](../../docs/runtime.md#interactive-sessions)
belong to the CLI, not the extension. Terminal tasks finish automatically on
success or failure.

## Install

From the repository root:

```sh
make install-vscode
```

This symlinks `editors/vscode` to
`~/.vscode/extensions/dfl.dfl-0.1.0`, or to
`~/.vscode-oss/extensions/dfl.dfl-0.1.0` when `~/.vscode-oss` exists (Code -
OSS/VSCodium). Reload VS Code (`Developer: Reload Window`) and open any `.dfl`
file.

For remote, portable, or custom extension directories, override
`VSCODE_EXTENSIONS`:

```sh
make install-vscode VSCODE_EXTENSIONS="$HOME/.vscode-oss/extensions"
```

Manual install without `make`:

```sh
mkdir -p ~/.vscode/extensions
ln -sfn "$PWD/editors/vscode" ~/.vscode/extensions/dfl.dfl-0.1.0
```

To uninstall, remove the symlink and reload VS Code:

```sh
rm ~/.vscode/extensions/dfl.dfl-0.1.0
```

## Scope

The extension covers comments (`;`), double-quoted strings with escapes and
line continuations, `{{...}}` templates, keywords (`:name`), booleans (`#t`,
`#f`), integers, built-in functions, forms, symbols, and parentheses. It does
not provide an LSP, diagnostics, or a Tree-sitter grammar. In a named call
such as `(run draft writer "Write a summary.")`, the grammar distinguishes
the result `draft` from the agent `writer`.
