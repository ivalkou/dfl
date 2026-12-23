; inherits: scheme

; DFL forms and declarations.
((symbol) @keyword
  (#any-of? @keyword
    "dfl" "agent" "run" "run-file" "bash" "return" "until" "seq"
    "parallel" "if" "log" "fail" "set" "adapter" "optional"))

; Built-in pure predicates and functions.
((symbol) @function.builtin
  (#any-of? @function.builtin
    "exists?" "read-file" "equal?" "starts-with?" "contains?" "not"
    "and" "or" "concat" "artifact" "output" "param"))

; Keyword arguments such as :prompt, :model, :reads, :writes, :workspace.
((symbol) @property
  (#any-of? @property
    ":prompt" ":system-prompt" ":instructions" ":model" ":reads" ":writes"
    ":tools" ":exclude-tools" ":mcp" ":skills" ":pi-flags" ":codex-flags" ":max"
    ":on-limit" ":on-fail" ":timeout" ":env" ":workspace" ":log-dir" ":models" ":agent-vars"
    ":adapter" ":command" ":flags" ":pi-command" ":agent-command" ":agent-timeout" ":bash-timeout"
    ":name" ":description" ":author" ":params" ":default"))

; Named run-file parameters and other keyword-like options.
((symbol) @property
  (#match? @property "^:[A-Za-z_][A-Za-z0-9_-]*$"))
