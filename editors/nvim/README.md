# DFL in Neovim

Add this directory to your runtime path in `init.lua`:

```lua
vim.opt.runtimepath:prepend("/path/to/dfl/editors/nvim")
```

Alternatively, copy `ftdetect/`, `ftplugin/`, `syntax/` and `queries/` into your
Neovim configuration directory. Restart Neovim and open a `.dfl` file. Native
syntax highlighting treats raw `"""` blocks and resource locators `#"..."` as
strings, including embedded quotes and semicolons. You do not need a Scheme
parser or a plugin manager.

## Format a buffer

Run `:!dfl version` to check which CLI release Neovim finds.
Run `:!dfl help fmt` to see formatter options.
Use `:terminal dfl view %` to preview the saved file. Press Tab for a tree.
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

On supported macOS and Linux systems, use `:terminal dfl resume` to browse sessions in the current workspace.
Press `i` to send keys to DFL. Use the arrow keys to select a run and Enter
to open it. During execution, Esc cancels active work; it does not switch
to Normal mode. Use `Ctrl+\` followed by `Ctrl+N` for Normal mode.
DFL exits automatically on success or failure. Only the read-only result
view stays open after completion.

See [interactive sessions](../../docs/runtime.md#interactive-sessions) for
terminal requirements and retry behavior.
