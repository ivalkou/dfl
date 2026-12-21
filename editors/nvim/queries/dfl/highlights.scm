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

; Keyword arguments such as :prompt, :reads, :writes, :workspace.
((symbol) @property
  (#match? @property "^:"))
