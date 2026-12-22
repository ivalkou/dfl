; inherits: scheme

; DFL forms and declarations.
((symbol) @keyword
  (#any-of? @keyword
    "dfl" "agent" "run" "run-file" "generate" "until" "seq"
    "parallel" "if" "log" "set" "optional"))

; Built-in pure predicates and functions.
((symbol) @function.builtin
  (#any-of? @function.builtin
    "approved?" "exists?" "contains?" "read-file" "string=?"
    "starts-with?" "string-contains?" "not" "and" "or" "string-append"
    "artifact"))

; Keyword arguments such as :prompt, :model, :reads, :writes, :workspace.
((symbol) @property
  (#any-of? @property
    ":prompt" ":system-prompt" ":instructions" ":model" ":reads" ":writes"
    ":tools" ":exclude-tools" ":mcp" ":skills" ":pi-flags" ":max"
    ":on-limit" ":on-fail" ":workspace" ":log-dir" ":models" ":agent-vars"
    ":meta-vars" ":adapter" ":pi-command" ":agent-command" ":dry-run"
    ":name" ":description" ":author" ":params" ":default"))

; Named run-file parameters and other keyword-like options.
((symbol) @property
  (#match? @property "^:[A-Za-z_][A-Za-z0-9_-]*$"))
