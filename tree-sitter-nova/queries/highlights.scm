; Nova highlights for tree-sitter-nova

; ---- keywords -------------------------------------------------------------
[
  "let"
  "fn"
  "if"
  "else"
  "elif"
  "while"
  "loop"
  "for"
  "in"
  "return"
  "match"
  "import"
  "throw"
  "try"
  "catch"
  "struct"
] @keyword

[
  "and"
  "or"
  "not"
] @keyword.operator

(match_guard "if" @keyword.control)

; `break` / `continue` are single-token statements whose token is inlined,
; so the statement node itself carries the keyword capture.
[
  (break_statement)
  (continue_statement)
] @keyword

; ---- operators ------------------------------------------------------------
[
  "+"
  "-"
  "*"
  "/"
  "%"
  "**"
  "=="
  "!="
  "<"
  "<="
  ">"
  ">="
  "<<"
  ">>"
  "&&"
  "||"
  "&"
  "|"
  "^"
  "~"
  "!"
  "="
  "+="
  "-="
  "*="
  "/="
  "%="
  "**="
  "?"
  "=>"
] @operator

(range_operator) @operator
".." @operator
"..=" @operator

; ---- punctuation ----------------------------------------------------------
[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

[
  ","
  ";"
  ":"
  "."
] @punctuation.delimiter

; ---- comments -------------------------------------------------------------
[
  (line_comment)
  (block_comment)
] @comment

; ---- literals -------------------------------------------------------------
(integer) @number
(float) @number.float
(boolean) @boolean
(nil) @constant.builtin

(string) @string
(escape_sequence) @string.escape
(f_string) @string.special
(interpolation "{" @punctuation.special)
(interpolation "}" @punctuation.special)

; ---- names ----------------------------------------------------------------
(identifier) @variable

(let_statement name: (identifier) @variable)
(parameter_list (identifier) @variable.parameter)
(struct_field name: (identifier) @property)
(field_expression field: (identifier) @property)

(fn_declaration name: (identifier) @function)
(lambda_expression) @function
(call_expression function: (identifier) @function.call)
(call_expression function: (field_expression field: (identifier) @function.method))

(struct_declaration name: (identifier) @type)

(wildcard) @variable.builtin

; ---- match ----------------------------------------------------------------
(match_expression "match" @keyword)
(match_arm pattern: (match_pattern) @variable)
