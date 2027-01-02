# DFL in Neovim

Add this directory to your runtime path in `init.lua`:

```lua
vim.opt.runtimepath:prepend("/path/to/dfl/editors/nvim")
```

Alternatively, copy `ftdetect/`, `ftplugin/`, `syntax/` and `queries/` into your
Neovim configuration directory. Restart Neovim and open a `.dfl` file. Native
syntax highlighting treats raw `"""` blocks and resource locators `#"..."` as
strings, including embedded quotes and semicolons. You do not need a Scheme
parser or a plugin manager. In `(agent a"b)` and `(run a"b "Write a summary.")`,
the quote inside `a"b` belongs to the name and does not start a string.

Ordinary strings and raw blocks highlight both `{{output:qa.review}}` and
`{{output?:qa.review}}`. Qualified names can contain single braces, as in
`{{output:q{a.x}}`. Opening braces are read in pairs, so `{{{output:q{a.x}}`
stays literal. In `{{output:q.a\nb}}`, `\n` is part of the name only in a raw
block. In an ordinary string it becomes a newline, which invalidates the name.
Neither part of a qualified name may start with a quote or contain Unicode
whitespace. An internal quote is valid: write `{{output:q.a\"b}}` in an
ordinary string or `{{output:q.a"b}}` in a raw block.

## Format a buffer

Run `:!dfl version` to check which CLI release Neovim finds.
Run `:!dfl help fmt` to see formatter options.
Use `:terminal dfl view %` to preview the saved file.
Press `v` to switch between Graph and Tree.
Use `:!dfl view % --output tree` to print a static tree.
Use `:!dfl view % --output json` to inspect source locations and step IDs.
Run `:!dfl doctor` to check the local setup without running a workflow.

With Neovim 0.10 or later and `dfl` on your PATH, use `:DflFormat`.
To format DFL buffers on save, add this line to `init.lua`:

```lua
vim.g.dfl_format_on_save = true
```

Formatting on save is off by default. The command sends the buffer to
`dfl fmt --stdin`. If the formatter fails, the buffer stays unchanged.

## Sessions

From the project root, `:terminal dfl run review --scope project` launches
`.dfl/workflows/review.dfl`. Save the buffer first.

On supported macOS and Linux systems, use `:terminal dfl resume` to browse sessions in the current workspace.
Press `i` to send keys to DFL. Use the arrow keys to select a run and Enter
to open it. To return to Neovim's Normal mode, press `Ctrl+\` followed by `Ctrl+N`.

In the interactive dashboard, `Esc` closes Details and `Ctrl+C` interrupts
active work. After success, failure or interruption, the dashboard stays
open. Press `q` or `Ctrl+C` to exit. Noninteractive runs do not wait for a
keypress.

See [interactive sessions](../../docs/runtime.md#interactive-sessions) for
terminal requirements and retry behavior.
