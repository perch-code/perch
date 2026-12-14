;; Clojure, for the clojure-orchard grammar, whose own query colours only
;; its literals. Where two patterns capture the same node the later one
;; wins, so the general patterns come first.

;; Literals

(num_lit) @number

[
  (str_lit)
  (char_lit)
] @string

(regex_lit) @string.special

(kwd_lit) @constant

[
  (nil_lit)
  (bool_lit)
  (sym_val_lit)
] @constant.builtin

(comment) @comment

;; Only the marker of `#_`: its form keeps its own colours, as anything
;; inside a capture does.
(dis_expr
  marker: "#_" @comment)

;; Symbols

;; Java classes, as `String`.
((sym_name) @type
  (#match? @type "^[A-Z]"))

;; Earmuffs, as `*out*`.
((sym_name) @variable.builtin
  (#match? @variable.builtin "^\\*.+\\*$"))

;; The head of a list, or of `#(...)`, is what it calls, its namespace
;; included.
([
  (list_lit . (sym_lit name: (sym_name) @function))
  (anon_fn_lit . (sym_lit name: (sym_name) @function))
])
([
  (list_lit . (sym_lit namespace: (sym_ns) @function delimiter: "/" @function))
  (anon_fn_lit . (sym_lit namespace: (sym_ns) @function delimiter: "/" @function))
])

;; Java classes as namespaces, as `Math/abs` and `Math/PI`. Placed after the
;; call-head rule above so `(Math/abs -1)` keeps `Math` as a type while `abs`
;; stays a function.
((sym_ns) @type
  (#match? @type "^[A-Z]"))

;; A dotted head is a package or a class, as in `(:import (java.net URI))`.
([
  (list_lit . (sym_lit !namespace name: (sym_name) @type))
  (anon_fn_lit . (sym_lit !namespace name: (sym_name) @type))
]
  (#match? @type "[^.]\\.[^.]"))

;; Interop calls: `(.close w)` and `(StringBuilder. s)`.
([
  (list_lit . (sym_lit !namespace name: (sym_name) @function.method))
  (anon_fn_lit . (sym_lit !namespace name: (sym_name) @function.method))
]
  (#match? @function.method "^\\.[^.]"))
([
  (list_lit . (sym_lit !namespace name: (sym_name) @constructor))
  (anon_fn_lit . (sym_lit !namespace name: (sym_name) @constructor))
]
  (#match? @constructor "[^.]\\.$"))

;; What a def form defines: a type for the forms that make one, a
;; function for the rest. A def form is def and a word, as below. The
;; form's own name is matched on its whole symbol, because a later
;; pattern capturing the same node would drop this match, and the
;; keyword pattern below captures its name.
(list_lit
  .
  (sym_lit) @_def
  .
  (sym_lit name: (sym_name) @function)
  (#match? @_def "^def[a-z]*-?$"))
(list_lit
  .
  (sym_lit) @_def
  .
  (sym_lit name: (sym_name) @type)
  (#any-of? @_def "defrecord" "deftype" "defprotocol" "definterface" "defstruct"))
(list_lit
  .
  (sym_lit) @_ns
  .
  (sym_lit) @type
  (#eq? @_ns "ns"))

;; Special forms and clojure.core's macros, and def and a word, as defn-
;; and defrecord but not default-config, in call position.
([
  (list_lit . (sym_lit !namespace name: (sym_name) @keyword))
  (anon_fn_lit . (sym_lit !namespace name: (sym_name) @keyword))
]
  (#match? @keyword "^def[a-z]*-?$"))
([
  (list_lit . (sym_lit !namespace name: (sym_name) @keyword))
  (anon_fn_lit . (sym_lit !namespace name: (sym_name) @keyword))
]
  (#any-of? @keyword
    "." ".." "->" "->>" "and" "as->" "assert" "binding" "case" "catch"
    "comment" "cond" "cond->" "cond->>" "condp" "declare" "delay" "do"
    "doseq" "dotimes" "doto" "extend-protocol" "extend-type" "finally"
    "fn" "fn*" "for" "future" "if" "if-let" "if-not" "if-some" "import"
    "lazy-seq" "let" "letfn" "locking" "loop" "monitor-enter"
    "monitor-exit" "new" "ns" "or" "proxy" "quote" "recur" "reify"
    "set!" "some->" "some->>" "throw" "time" "try" "var" "when"
    "when-first" "when-let" "when-not" "when-some" "while"
    "with-open" "with-redefs"))

;; `&` before the rest of the arguments.
((sym_name) @operator
  (#eq? @operator "&"))

;; Reader macros

[
  "'"
  "`"
  "~"
  "~@"
  "@"
  "#'"
  "^"
  "#^"
  "#?"
  "#?@"
  "#="
] @operator

(tagged_or_ctor_lit
  marker: "#" @type
  tag: (sym_lit) @type)

;; Brackets, with the `#` of `#{` and `#(`.

[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

(set_lit
  marker: "#" @punctuation.bracket)
(anon_fn_lit
  marker: "#" @punctuation.bracket)
(ns_map_lit
  marker: "#" @punctuation.bracket)
