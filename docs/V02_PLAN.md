# Nova v0.2 - Planned Additions (SHIPPED — see docs/WHATS_NEW_0.2.md)

> **STATUS: SHIPPED in v0.2.0.** One change vs this plan: interpolation requires an `f` prefix
> (`f"a {x} b"`); plain strings keep braces literal. See `docs/WHATS_NEW_0.2.md` for the shipped delta.
>
> This document describes the v0.2 delta over v0.1.0. The v0.1.0
> tree rejects everything below (`nova check` errors, exact v0.1 messages in `docs/ERRORS.md`).
> Each feature is being built on its own branch and merged after review. When the merge lands,
> `LLM_GUIDE.md`, `COOKBOOK.md`, `ERRORS.md`, `spec/nova.ebnf` and `README.md` get regenerated from the
> merged build; this file records the target contract. `nova version` is the source of truth for what
> a given binary supports.

## 1. Syntax additions

### 1.1 String interpolation

```nova
let name = "nova";
let n = 3;
print("hello {name}, n+1 = {n + 1}, list = {[1, 2]}");
// hello nova, n+1 = 4, list = [1, 2]
```

- `{expr}` inside a string literal is lexed as an embedded Nova expression and compiled as concatenation
  (`"" + "lit" + (expr) + "lit"`), i.e. each expression is rendered with `display()` - the same rule as
  `"x" + expr`. Any expression is allowed (comparisons, calls, ranges, ternary, nested strings).
- Braces inside `{...}` are balanced by depth and quoted strings inside the expression are tracked, so
  `"len={len("ab")}"` and nested interpolated strings work; `{` and `}` can never appear literally
  unescaped inside an interpolation.
- New escapes `\{` and `\}` emit literal braces: `"a \{b\} c"` -> `a {b} c`.
- Compile errors: `line N: unterminated interpolation`, `line N: empty interpolation '{}'`,
  `line N: in interpolation: <inner error>`, `line N: in interpolation: unexpected trailing input`.
- **Backward incompatibility:** v0.1 printed `"a {b}"` literally; in v0.2 it interpolates. Escape literal
  braces as `\{` / `\}`. Strings with no `{...}` compile exactly as before.

### 1.2 Power operator `**`

- Lexed as `StarStar` (maximal munch; `*= ` stays `StarEq`; `**=` does not exist).
- **Right-associative**, binds **tighter than unary `-`/`!`** and tighter than `* / %`:
  `2 ** 3 ** 2` = `2 ** (3 ** 2)` = `512`; `-2 ** 2` = `-(2 ** 2)` = `-4`; `2 ** -3` = `2 ** (-3)` (the right
  operand is parsed as a unary expression, so negative exponents are valid); `2 * 3 ** 2` = `18`.
- Compiled as a call to the global builtin `pow(left, right)` (so a user `fn pow(a, b)` shadows it, same
  as any builtin).
- `pow` semantics: int `**` int with exponent `>= 0` -> int via wrapping power; otherwise both sides are
  converted to float and `powf` is used (`2 ** -1` -> `0.5`, `9.0 ** 0.5` -> `3`); non-numbers ->
  `pow expects numbers, got <type>`. A float result prints under v0.1 float display rules.

### 1.3 Keyword aliases `and` `or` `not`

- Lexer maps `and` -> `&&`, `or` -> `||`, `not` -> `!`: identical precedence, associativity,
  short-circuit behaviour and `bool` result as the symbol forms. Mixing is allowed: `a and b || not c`.
- Pitfall: `not` is prefix unary, so `not a == b` parses as `(not a) == b`; write `not (a == b)`.
- **Backward incompatibility:** `and`, `or`, `not` become keywords and stop being valid identifiers.

### 1.4 `elif`

- `if c1 { } elif c2 { } elif c3 { } else { }` - `elif cond { ... }` is an `else if` branch. Chains
  arbitrarily and may end with `else { }`. `elif` cannot start a statement.
- **Backward incompatibility:** `elif` becomes a keyword.

### 1.5 `loop { }`

- `loop { ... }` is exactly `while true { ... }` (desugared to `while true`); `break` exits,
  `continue` restarts the body. No condition, and no `while`-style post-test form.
- **Backward incompatibility:** `loop` becomes a keyword.

### 1.6 Ternary `cond ? a : b`

- Lowest-precedence expression operator, **below range `..`**: `c ? a : b` parses as
  `c ? (a) : (b)` where `cond`, `a` and `b` are full expressions (`parse_expr`), so
  `x > 0 ? "pos" : "neg"` and right-nested `a ? b : c ? d : e` (== `a ? b : (c ? d : e)`) work.
- Short-circuits: only the selected branch is evaluated. `cond` uses the same truthiness as `if`.
- Branches must be expressions (assignment is a statement and is not allowed inside them).
- New tokens `?` and `:`. Example: `let m = a > b ? a : b;` and `print(n == 0 ? "zero" : n > 0 ? "+" : "-");`
- Note: because range binds tighter than `?:`, `0..n` works inside branches without parens, but a
  range *condition* must be parenthesized as usual for boolean context.

### 1.7 v0.2 expression grammar (changes only)

```ebnf
expression     = range_expr [ "?" expression ":" expression ] ;   (* ternary: lowest, right-nested *)
range_expr     = or_expr [ ".." or_expr ] ;
or_expr        = and_expr { ( "||" | "or" ) and_expr } ;
and_expr       = equality { ( "&&" | "and" ) equality } ;
...
unary          = ( "-" | "!" | "not" ) unary | power ;
power          = postfix [ "**" unary ] ;                         (* right-assoc, tighter than unary *)
postfix        = primary { "(" [ arg_list ] ")" | "[" expression "]" } ;
primary        = ... | STRING | INTERP_STRING;                    (* INTERP_STRING = "..{expr}.." *)
statement      = ... | "elif"-tail inside if_stmt | "loop" block ; (* loop desugars to while true *)
if_stmt        = "if" expression block
                 { ( "elif" expression block ) | ( "else" "if" expression block ) }
                 [ "else" block ] ;
```

### 1.8 Merged operator precedence (v0.2, highest -> lowest)

| # | Level | Operators | Assoc |
|---|---|---|---|
| 1 | primary/postfix | literals, `( )`, `[ ]`, `f(args)`, `x[i]` | - |
| 2 | power | `**` | right (rhs is unary, so `2 ** -3` is valid) |
| 3 | unary | `-`, `!`, `not` | prefix |
| 4 | factor | `* / %` | left |
| 5 | term | `+ -` | left |
| 6 | comparison | `< <= > >=` | left |
| 7 | equality | `== !=` | left |
| 8 | and | `&&`, `and` | left, short-circuit |
| 9 | or | `\|\|`, `or` | left, short-circuit |
| 10 | range | `..` | non-assoc |
| 11 | ternary | `? :` | right-nested, short-circuit |

Assignment stays a statement; `if`/`while`/`for` bodies stay braced; semicolon rules are unchanged.

## 2. New stdlib builtins (32; ids 10+ per the frozen `builtins.rs` contract)

Native builtins stay ids 0..=9 (`print len push pop str int float type assert range`). The extended table
lives in `builtins.rs` (`FIRST_ID = 10`, `names()`/`docs()` index-aligned) and only uses the frozen
`Value` accessor API so it is independent of the value representation. Builtins are added as globals
after the native ten; user `fn`s with the same name still override them, as in v0.1.

### string (16)

| Name | Signature | One-liner |
|---|---|---|
| `split` | `split(s, sep) -> array` | Split `s` on the non-empty separator `sep` into an array of substrings. |
| `join` | `join(arr, sep) -> string` | Join array elements (converted with display) using `sep` between them. |
| `upper` | `upper(s) -> string` | `s` with all characters uppercased. |
| `lower` | `lower(s) -> string` | `s` with all characters lowercased. |
| `trim` | `trim(s) -> string` | `s` with leading and trailing whitespace removed. |
| `replace` | `replace(s, from, to) -> string` | `s` with every occurrence of `from` replaced by `to`. |
| `contains` | `contains(hay, needle) -> bool` | String `hay` contains substring `needle`, or array `hay` has an element equal to `needle`. |
| `starts_with` | `starts_with(s, prefix) -> bool` | True if `s` starts with `prefix`. |
| `ends_with` | `ends_with(s, suffix) -> bool` | True if `s` ends with `suffix`. |
| `index_of` | `index_of(hay, needle) -> int` | First char index of `needle` in string `hay` (or first equal-element index in array `hay`); `-1` if missing. |
| `substr` | `substr(s, start, len?) -> string` | Char-index substring; negative `start` counts from the end; `len` clamped, defaults to end of `s`. |
| `chars` | `chars(s) -> array` | Array of one-character strings making up `s`. |
| `ord` | `ord(s) -> int` | Unicode codepoint of the first character of non-empty `s`. |
| `chr` | `chr(n) -> string` | One-character string for Unicode codepoint `n`. |
| `repeat` | `repeat(s, n) -> string` | `s` repeated `n` times (`n` int `>= 0`). |
| `lines` | `lines(s) -> array` | Split `s` on newlines; trailing newline dropped, trailing CRs stripped. |

### array (5)

| Name | Signature | One-liner |
|---|---|---|
| `slice` | `slice(x, start, end?) -> string\|array` | Slice a string by chars or an array by elements; negative indices from the end; `end` exclusive. |
| `sort` | `sort(arr) -> array` | Sort `arr` in place ascending (all numbers or all strings) and return the same array. |
| `reverse` | `reverse(x) -> array\|string` | New reversed array, or reversed string by characters. |
| `sum` | `sum(arr) -> number` | Sum of a numeric array: int if all ints (wrapping), float if any float. |
| `find` | `find(arr, value) -> int` | Index of the first element equal to `value`, or `-1`. |

### math (8)

| Name | Signature | One-liner |
|---|---|---|
| `abs` | `abs(x) -> number` | Absolute value; int stays int (wrapping), float stays float. |
| `min` | `min(x, y)` or `min(arr)` -> number | Smallest of two numbers or of a non-empty numeric array. |
| `max` | `max(x, y)` or `max(arr)` -> number | Largest of two numbers or of a non-empty numeric array. |
| `floor` | `floor(x) -> float` | Largest integer `<= x`, returned as a float. |
| `ceil` | `ceil(x) -> float` | Smallest integer `>= x`, returned as a float. |
| `round` | `round(x) -> float` | Nearest integer (halves away from zero), returned as a float. |
| `sqrt` | `sqrt(x) -> float` | Square root; errors on negative input. |
| `pow` | `pow(a, b) -> number` | `a` to the power `b`: int when both int and `b >= 0` (wrapping), else float; also the `**` target. |

### misc (3)

| Name | Signature | One-liner |
|---|---|---|
| `time_ms` | `time_ms() -> int` | Milliseconds since the Unix epoch. |
| `eprint` | `eprint(x) -> nil` | Print display form of `x` to stderr with newline; returns nil. |
| `env` | `env(name) -> string\|nil` | Value of environment variable `name`, or `nil` if unset. |

> Edge cases (wrong arg types, clamping, unicode casing) follow the builtin's own error text; once merged,
> `nova doc --json` and REPL `:doc <name>` are the authoritative catalogue.

## 3. CLI additions

| Command | Behavior |
|---|---|
| `nova fmt <file.nova>` | Rewrite the file in canonical Nova style (in place). |
| `nova fmt --check <file.nova>` | Do not write; print nothing; exit 0 if already formatted, exit 1 if formatting would change the file. |
| `nova test [file\|dir] [--json]` | Run tests through the full lex -> parse -> compile -> VM pipeline. Discovery: a file runs itself; a dir recursively collects `*_test.nova`; omitted -> `tests_nova/` in cwd if present, else `.`. Text: `PASS|FAIL <name> (<ms> ms)` per test, indented error after failures, then `<passed> passed, <failed> failed, <total> total in <ms> ms`. `--json`: one line `{"passed":N,"failed":N,"total":N,"elapsed_ms":F,"tests":[{"file":"...","ok":true,"error":null,"ms":F},...]}` (program `print` output appears before the JSON line). Exit 0 if all pass (or none found), 1 on any failure or missing target. |
| `nova build <file.nova> [-o out.novac]` | Compile to a `.novac` bytecode file (default output path derived from the input `.nova`). Prints `built '<output>': N chunk(s), M function(s), K instruction(s)`. Usage: `usage: nova build <file.nova> [-o out.novac]`. |
| `nova run <file.novac>` | A `.novac` path is decoded directly instead of compiled from source (`nova run` arm; the `nova <file>` shorthand is expected to follow the same rule after the merge). `nova disasm <file.novac>` disassembles the bytecode file too. |
| `nova doc --json` | Print the builtin catalogue as deterministic JSON: `[{"name":..,"signature":..,"description":..,"category":..}, ...]`. |
| `nova gen-guide` | Emit the auto-generated guide body (version, CLI usage, syntax summary, formatter style, precedence table, builtin tables grouped by category) deterministically from the builtin catalogue. |

Existing v0.1 commands (`run`, `check`, `disasm`, `repl`, `version`, `help`, shorthand) keep their
behaviour; `repl` banner becomes `Nova 0.2.0 REPL — type :help for commands, :quit to exit` (em-dash).

## 4. REPL v2 meta-commands

| Command | Action |
|---|---|
| `:help` | List meta-commands. |
| `:vars` | List global variables currently bound in the session. |
| `:funcs` | List user-defined functions loaded in the session. |
| `:type <expr>` | Print the type name of an expression. |
| `:doc <name>` | Show the signature/description of a builtin (or native builtin). |
| `:time <input>` | Evaluate the input and report elapsed time (ms). |
| `:ast <input>` | Print the parsed AST for the input. |
| `:disasm [name]` | Disassemble the last compiled chunk or the named function. |
| `:load <file>` | Compile and run a file into the current session (globals persist). |
| `:reset` | Clear session state (fresh VM, empty globals). |
| `:quit` / `:exit` | Leave the REPL (unchanged from v0.1). |

Unchanged REPL mechanics: bare expressions echo via `print`, `print(...)` is not double-printed,
`nova> ` prompt with `  ...> ` continuation, incomplete input (`unexpected end of input`) keeps buffering,
globals and functions persist across inputs, errors print and never end the session.

## 5. VM performance upgrades (no language semantics change)

- **NaN-boxed values**: `Value` becomes a single 64-bit word - nil/bool/int/float inline, heap types
  (string, array, range, function, builtin) behind tag bits. Programs cannot observe the representation;
  the frozen accessor API (`is_nil`, `as_bool`, `as_int`, `as_float`, `as_num`, `as_str`, `as_array`,
  `as_range`, `as_function`, `as_builtin`, `type_name`, `display`, `eq_value`) is the contract that keeps
  the extended `builtins.rs` representation-independent. Int range and float NaN handling are covered by
  the value/VM tests; `type()` output and display strings must stay byte-identical to v0.1.
- **Optimizer pass (superinstruction-free)**: a post-compile peephole pass per chunk - constant folding of
  pure literal arithmetic, jump-to-jump threading, removal of jumps to the next instruction, dead code
  elimination after unconditional `Jump`/`Return`. The ISA stays at the same 30 opcodes (no fused
  superinstructions), so `nova disasm` stays readable and the disassembler is unchanged. The constant pool
  keeps strict type equality (`1` and `1.0` never dedupe).
- **Faster calls**: cheaper frame push/pop (locals buffer reuse instead of a fresh Vec per call), direct
  `Function`/`Builtin` dispatch in `Call`, tighter argument marshalling. No TCO is promised; recursion
  depth stays heap-bounded.
- Benchmarks live under `bench/` (fib, loop, nested, primes, arrays, strings, collatz) and are run before
  and after each step; the acceptance bar is no semantic drift plus a measurable speedup on the call- and
  loop-heavy benches.

## 6. Merge checklist / compatibility summary

| Change | v0.1 programs affected |
|---|---|
| `{expr}` interpolation, `\{` `\}` escapes | **Yes** - literal braces in strings must be escaped `\{` `\}` |
| `and` `or` `not` `elif` `loop` keywords | **Yes** - identifiers with these names become syntax errors |
| `**`, ternary `? :` | No (were errors before; `?`/`:` become tokens) |
| 32 stdlib builtins | No, unless a user `fn` has the same name (user fn still wins) |
| `.novac` build/run/disasm, `fmt`, `test`, `doc`, `gen-guide` | No - additive CLI |
| REPL meta-commands | Additive - `:` lines that were errors now act |
| NaN-boxing / optimizer / call fast path | No - output and errors stay identical |

Verification gate for the merge: v0.1 corpus (`examples/*.nova`, `tests/lang.rs`) still passes, every
block in `docs/LLM_GUIDE.md` and `docs/COOKBOOK.md` still reproduces byte-identical output, and new
v0.2 examples are added to the guide once the merged binary is tagged `0.2.0`.
