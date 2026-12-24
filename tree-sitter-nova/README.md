# tree-sitter-nova

A [tree-sitter](https://tree-sitter.github.io/tree-sitter/) grammar for **Nova v0.6**,
derived from the reference implementation in `src/lexer.rs` and `src/parser.rs`
(plus `spec/nova.ebnf` and `docs/CHEATSHEET.md`).

## Layout

```
tree-sitter-nova/
├── grammar.js          # grammar (no external scanner)
├── queries/
│   ├── highlights.scm  # syntax highlighting
│   └── locals.scm      # local scope tracking
├── test/corpus/
│   └── core.txt        # 15 corpus cases, one per major construct
├── package.json
└── README.md
```

## Usage

Requires the tree-sitter CLI (`devDependencies` pins `tree-sitter-cli`).

```sh
npm install                 # installs tree-sitter-cli locally
npx tree-sitter generate    # builds src/parser.c from grammar.js
npx tree-sitter test        # runs test/corpus (15/15 passing)
npx tree-sitter parse path/to/file.nova   # print the syntax tree
npx tree-sitter query queries/highlights.scm path/to/file.nova
```

On Windows the CLI defaults to MSVC; with a MinGW toolchain set
`CC=gcc` (PowerShell: `$env:CC="gcc"`) before `parse`/`test`.

## Coverage

| Construct | Grammar rule(s) |
|---|---|
| line & block comments (non-nested) | `line_comment`, `block_comment` (extras) |
| int / float incl. exponents (`1e3`, `2.5E-2`, `1e+6`) | `integer`, `float` |
| strings with escapes, f-strings with `{expr}` interpolation | `string`, `f_string`, `interpolation`, `escape_sequence` |
| `struct Name { f, g = default };` | `struct_declaration`, `struct_field` |
| `fn name(a, b,) { }` declarations | `fn_declaration`, `parameter_list` |
| `fn(a) { }` lambdas | `lambda_expression` |
| `if` / `elif` / `else if` / `else` | `if_statement` |
| `while`, `loop`, `for [i,] v in x` | `while_statement`, `loop_statement`, `for_statement` |
| `match` with `pat \| pat if guard => expr` arms | `match_expression`, `match_arm`, `match_pattern`, `match_guard`, `wildcard` |
| `import "path";` | `import_statement` |
| `try { } catch e { }`, `throw e;` | `try_statement`, `throw_statement` |
| `let`, assignment, `+= -= *= /= %= **=` | `let_statement`, `expression_statement` |
| full operator ladder with Nova precedence/associativity | `logical_or_expression` … `power_expression` |
| map literals `{k: v}`, arrays, indexing, calls, field access | `map`, `array`, `index_expression`, `call_expression`, `field_expression` |
| ternary `c ? a : b` (right assoc), ranges `..` / `..=` | `ternary_expression`, `range_expression` |

Precedence matches `parse_expr()` exactly: ternary < range < `\|\|` < `&&` <
`\|` < `^` < `&` < equality < comparison < shift < additive < multiplicative <
unary < `**` (right assoc) < postfix. In match patterns `|` separates
patterns instead of parsing as bitwise or, mirroring the parser's `no_pipe`
flag (`_pattern_or` / `_pattern_and`).

## Known deviations from the reference parser

Tree-sitter is a GLR parsing Toolkit and this is an error-tolerant grammar,
so it accepts a few things the recursive-descent parser rejects (it never
rejects valid Nova):

- `{ "a": 1 };` at statement start parses as a map expression statement;
  the real parser treats `{` as a block there and errors on `:`. A `{ }`
  followed by a postfix (`{ }(x)`) *is* resolved as a block.
- Keywords may be used as identifiers where the keyword is not expected,
  e.g. `let or = 1;` (the real lexer always reserves them).
- `return` / `break` / `continue` immediately before `}` are accepted
  without `;` (the real parser requires `return;` when returning nothing).
- String content that begins with `//` or `/*` directly after an escape or
  an interpolation `}` can be lexed as a comment (tree-sitter longest-match
  extras). A string *starting* with those characters (`"// not a comment"`)
  is handled correctly.
- `f_string` interpolation is parsed as a normal expression; the reference
  lexer accepts arbitrary balanced source there.
