" The Scheme parser treats quotes and backslashes in a DFL block as syntax.
" Use native regions instead, including when a block spans many screens.
if exists('b:current_syntax')
  finish
endif
syntax sync fromstart
syntax iskeyword @,48-57,_,?,!,+,-,*,/,<,>,=,.
syntax keyword dflForm dfl agent include spec section file validate gate run run-file shell run-script return until for-in seq parallel if log fail set adapter optional test fixture mock mock-shell mock-script mock-gate mock-run mock-file real-script real-shell expect
syntax keyword dflBuiltin exists? read-file equal? starts-with? contains? selected? not and or concat artifact output param
syntax match dflProperty /:[A-Za-z_][A-Za-z0-9_-]*/
syntax match dflProperty /:decision\>/ nextgroup=dflDecision skipwhite skipnl
syntax match dflProperty /:status\>/ nextgroup=dflStatus skipwhite skipnl
syntax match dflProperty /:notifications\>/ nextgroup=dflNotification skipwhite skipnl
syntax keyword dflNotification auto native terminal off contained
syntax keyword dflDecision approve reject revise contained
syntax keyword dflStatus rejected contained
syntax match dflBoolean /#[tf]\>/
syntax match dflNumber /\<-\=\d\+\>/
syntax match dflComment /;.*/
syntax region dflResource start=/#"/ skip=/\\./ end=/"/
syntax region dflString start=/"/ skip=/\\./ end=/"/
syntax region dflBlock start=/"""$/ end=/^[ \t]*"""\ze\%([[:space:]();]\|$\)/
" Scan opening braces in pairs. Only the last pair can start a template.
syntax match dflTemplate /{\@<!\%({{\)*\zs{{\%(output?\=:\)\=\%(on-fail}}\)\@![A-Za-z_][A-Za-z0-9_-]*}}/ contained containedin=dflString,dflBlock
" Include the non-ASCII whitespace recognized by Rust's char::is_whitespace.
let s:boundaries = "[:space:]\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000();"
" Inside an atom, consume the rest before a quote or #" can open a region.
" A closing string quote can be followed immediately by another literal.
execute 'syntax match dflSymbol /[^' . s:boundaries . '"]\@<=#\="[^' . s:boundaries . ']*/'
" Split at the first dot. A quote cannot start either symbol, and only
" ordinary strings decode escapes.
let s:output = 'syntax match dflTemplate /{\@<!\%({{\)*\zs{{output?\=:'
let s:prefix = '\%([#:''`]\|\\"\|-\=\d\+\.\)\@!\%(\\[\\0"]\|\%({{\|}}\)\@![^' . s:boundaries . '".\\]\)\+\.'
let s:agent = '\%([#:''`]\|\\"\|-\=\d\+}}\)\@!\%(\\[\\0"]\|\%({{\|}}\)\@![^' . s:boundaries . '"\\]\)\+'
execute s:output . s:prefix . s:agent . '}}/ contained containedin=dflString'
let s:prefix = '\%([#:''`"]\|-\=\d\+\.\)\@!\%(\%({{\|}}\)\@![^' . s:boundaries . '.]\)\+\.'
let s:agent = '\%([#:''`"]\|-\=\d\+}}\)\@!\%(\%({{\|}}\)\@![^' . s:boundaries . ']\)\+'
execute s:output . s:prefix . s:agent . '}}/ contained containedin=dflBlock'

highlight default link dflForm Keyword
highlight default link dflBuiltin Function
highlight default link dflProperty Identifier
highlight default link dflDecision Constant
highlight default link dflStatus Constant
highlight default link dflNotification Constant
highlight default link dflBoolean Boolean
highlight default link dflNumber Number
highlight default link dflComment Comment
highlight default link dflTemplate Special
highlight default link dflResource String
highlight default link dflString String
highlight default link dflBlock String
let b:current_syntax = 'dfl'
