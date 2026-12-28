; inherits: scheme

; DFL forms and declarations.
((symbol) @keyword
  (#any-of? @keyword
    "dfl" "agent" "include" "spec" "section" "file" "validate" "gate" "run" "run-file" "shell" "run-script" "return" "until" "seq"
    "parallel" "if" "log" "fail" "set" "adapter" "optional"
    "test" "fixture" "mock" "mock-shell" "mock-script" "expect"))

; Built-in pure predicates and functions.
((symbol) @function.builtin
  (#any-of? @function.builtin
    "exists?" "read-file" "equal?" "starts-with?" "contains?" "not"
    "and" "or" "concat" "artifact" "output" "param"))

; A run takes a positional prompt. :prompt is a generic run-file argument.
((symbol) @property
  (#any-of? @property
    ":reads" ":writes" ":on-fail" ":on-revise" ":on-reject" ":spec" ":retries"
    ":format" ":title" ":sections" ":required" ":nonempty" ":min-items" ":enum"
    ":system-prompt" ":instructions" ":restrictions" ":model"
    ":tools" ":exclude-tools" ":mcp" ":skills" ":pi-flags" ":codex-flags" ":max"
    ":on-limit" ":timeout" ":env" ":args" ":interpreter" ":workspace" ":log-dir" ":isolate" ":auto-apply" ":format-width" ":models" ":agent-vars"
    ":adapter" ":command" ":flags" ":pi-command" ":agent-command" ":agent-timeout" ":bash-timeout"
    ":type" ":hidden" ":name" ":description" ":author" ":params" ":default"
    ":workflow" ":output" ":outputs" ":error" ":status" ":calls" ":order" ":return" ":artifact"))

; Named run-file parameters and other keyword-like options.
((symbol) @property
  (#match? @property "^:[A-Za-z_][A-Za-z0-9_-]*$"))
