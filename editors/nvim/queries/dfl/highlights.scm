; inherits: scheme

; DFL forms and declarations.
((symbol) @keyword
  (#any-of? @keyword
    "dfl" "process" "agent" "run" "generate" "until" "seq"
    "parallel" "if" "log" "set"))

; Built-in pure predicates and functions.
((symbol) @function.builtin
  (#any-of? @function.builtin
    "approved?" "exists?" "contains?" "not" "and" "or" "string-append"))

; Keyword arguments such as :prompt, :reads, :writes, :workspace.
((symbol) @property
  (#match? @property "^:"))
