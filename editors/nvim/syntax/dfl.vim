" The Scheme parser treats quotes and backslashes in a DFL block as syntax.
" Use native regions instead, including when a block spans many screens.
if exists('b:current_syntax')
  finish
endif
syntax sync fromstart
syntax iskeyword @,48-57,_,?,!,+,-,*,/,<,>,=,.
syntax keyword dflForm dfl agent include spec section file validate gate run run-file shell run-script return until seq parallel if log fail set adapter optional test fixture mock mock-shell mock-script mock-gate mock-run mock-file real-script real-shell expect
syntax keyword dflBuiltin exists? read-file equal? starts-with? contains? not and or concat artifact output param
syntax match dflProperty /:[A-Za-z_][A-Za-z0-9_-]*/
syntax match dflProperty /:decision\>/ nextgroup=dflDecision skipwhite skipnl
syntax match dflProperty /:status\>/ nextgroup=dflStatus skipwhite skipnl
syntax keyword dflDecision approve reject revise contained
syntax keyword dflStatus rejected contained
syntax match dflBoolean /#[tf]\>/
syntax match dflNumber /\<-\=\d\+\>/
syntax match dflComment /;.*/
syntax match dflTemplate /{{[^{}]\+}}/ contained
syntax region dflResource start=/#"/ skip=/\\./ end=/"/
syntax region dflString start=/"/ skip=/\\./ end=/"/ contains=dflTemplate
syntax region dflBlock start=/"""$/ end=/^[ \t]*"""\ze\%([[:space:]();]\|$\)/ contains=dflTemplate

highlight default link dflForm Keyword
highlight default link dflBuiltin Function
highlight default link dflProperty Identifier
highlight default link dflDecision Constant
highlight default link dflStatus Constant
highlight default link dflBoolean Boolean
highlight default link dflNumber Number
highlight default link dflComment Comment
highlight default link dflTemplate Special
highlight default link dflResource String
highlight default link dflString String
highlight default link dflBlock String
let b:current_syntax = 'dfl'
