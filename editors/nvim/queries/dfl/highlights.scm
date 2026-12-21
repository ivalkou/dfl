; inherits: scheme

; DFL forms and declarations.
((symbol) @keyword
  (#any-of? @keyword
    "dfl" "agent" "run" "run-file" "generate" "until" "seq"
    "parallel" "if" "log" "set"))

; Built-in pure predicates and functions.
((symbol) @function.builtin
  (#any-of? @function.builtin
    "approved?" "exists?" "contains?" "not" "and" "or" "string-append" "artifact"))

; Keyword arguments such as :prompt, :model, :reads, :writes, :workspace.
((symbol) @property
  (#any-of? @property
    ":prompt" ":system-prompt" ":instructions" ":model" ":reads" ":writes"
    ":tools" ":exclude-tools" ":mcp" ":skills" ":pi-flags" ":max"
    ":on-limit" ":workspace" ":log-dir" ":models" ":agent-vars" ":meta-vars"
    ":adapter" ":pi-command" ":agent-command" ":dry-run"))
