# DFL in Neovim

In `(run draft writer "Write summary.md." :writes ("summary.md"))`, `draft`
is the output name and `writer` is the agent. The prompt is positional.
The query still highlights `:prompt` as a named `run-file` parameter.

## Sessions

On supported macOS and Linux systems, use `:terminal dfl resume` to browse sessions in the current workspace.
Press `i` to send keys to DFL. Use the arrow keys to select a run and Enter
to open it. During execution, Esc cancels active work; it does not switch
to Normal mode. Use `Ctrl+\` followed by `Ctrl+N` for Normal mode.
DFL exits automatically on success or failure. Only the read-only result
view stays open after completion.

See [interactive sessions](../../docs/runtime.md#interactive-sessions) for
terminal requirements and retry behavior.
