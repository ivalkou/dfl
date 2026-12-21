; inherits: scheme

; Подсветка ключевых форм DFL поверх грамматики Scheme.
((symbol) @keyword
 (#any-of? @keyword
  "dfl" "process" "agent" "run" "until" "seq" "parallel" "if"
  "ask-human" "log" "set"))
