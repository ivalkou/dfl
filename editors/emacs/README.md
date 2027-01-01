# DFL in Emacs

Load the mode for Emacs 28 or later from your init file:

```elisp
(load "/path/to/dfl/editors/emacs/dfl-mode.el")
```

The mode opens `.dfl` files and highlights raw `"""` blocks. Quotes, semicolons
and backslashes in a block are part of the string.

To format the current buffer, use `M-x dfl-format-buffer`. Emacs must find
`dfl` in `exec-path`. To format DFL buffers on save, add this line to your
init file:

```elisp
(setq dfl-format-on-save t)
```

Formatting on save is off by default. The mode replaces the buffer only
when `dfl fmt --stdin` succeeds. It does not run the workflow.

From `M-x shell` in the project root, `dfl run review --scope project`
launches the saved `.dfl/workflows/review.dfl`, not the current buffer.
