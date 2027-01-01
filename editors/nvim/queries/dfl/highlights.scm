; inherits: scheme

; DFL forms and declarations.
((symbol) @keyword
  (#any-of? @keyword
    "dfl" "agent" "include" "spec" "section" "file" "validate" "gate" "run" "run-file" "shell" "run-script" "return" "until" "for-in" "seq"
    "parallel" "if" "log" "fail" "set" "adapter" "optional"
    "test" "fixture" "mock" "mock-shell" "mock-script" "mock-gate" "mock-run" "mock-file"
    "real-script" "real-shell" "expect"))

((list (symbol) @_option . (symbol) @constant)
  (#eq? @_option ":decision")
  (#any-of? @constant "approve" "reject" "revise"))

((list (symbol) @_option . (symbol) @constant)
  (#eq? @_option ":status")
  (#eq? @constant "rejected"))

((list (symbol) @_option . (symbol) @constant)
  (#eq? @_option ":notifications")
  (#any-of? @constant "auto" "native" "terminal" "off"))

; Built-in pure predicates and functions.
((symbol) @function.builtin
  (#any-of? @function.builtin
    "exists?" "read-file" "equal?" "starts-with?" "contains?" "selected?" "not"
    "and" "or" "concat" "artifact" "output" "param"))

; A run takes a positional prompt. :prompt is a generic run-file argument.
((symbol) @property
  (#any-of? @property
    ":reads" ":writes" ":on-fail" ":on-revise" ":on-reject" ":spec" ":retries"
    ":format" ":schema" ":title" ":sections" ":required" ":nonempty" ":min-items" ":enum"
    ":system-prompt" ":instructions" ":restrictions" ":model"
    ":tools" ":exclude-tools" ":mcp" ":skills" ":pi-flags" ":codex-flags" ":max" ":parallel"
    ":on-limit" ":timeout" ":env" ":args" ":interpreter" ":workspace" ":log-dir" ":auto-apply" ":diff-command" ":format-width" ":models" ":agent-vars"
    ":notifications" ":bell"
    ":adapter" ":command" ":flags" ":pi-command" ":agent-command" ":agent-timeout" ":bash-timeout"
    ":type" ":hidden" ":isolate" ":name" ":description" ":author" ":params" ":default"
    ":workflow" ":output" ":outputs" ":error" ":status" ":calls" ":order" ":return" ":artifact"
    ":choices" ":recommended" ":multiple" ":custom" ":select"
    ":decision" ":comment" ":responses" ":integration" ":prompt-contains"
    ":file" ":file-contains" ":artifact-contains" ":exists" ":absent"))

; Named run-file parameters and other keyword-like options.
((symbol) @property
  (#match? @property "^:[A-Za-z_][A-Za-z0-9_-]*$"))
