# Nova v0.8 - Error Catalog

Sections 0-7 are the original v0.1.0 catalog: every message there was produced by the v0.1.0
reference binary (or quoted verbatim from `src/lexer.rs`, `src/parser.rs`, `src/compiler.rs`,
`src/vm.rs`). Line numbers in examples are real. Section 8 covers the v0.5 features (`match`,
`import`, `try`/`catch`/`throw`, closures): every message there was produced by the v0.5.0
reference binary on scratch files under `D:\Temp\opencode\s6\`. Section 9 covers v0.6 additions
(structs, `format`, map keys, indexing variants, regex limits, import cycles, exception details):
every message there was produced by the v0.6.0 reference binary on scratch files in the S9
sandbox (`D:\Temp\opencode\swarm7\S9\`). Section 10 covers v0.7 additions (bitwise operators,
`const`, labeled loops, destructuring, the parser nesting cap): every message there was produced
by the v0.7.0 reference binary on scratch files under `D:\Temp\opencode\swarm10\D1\verify\`.
Section 11 covers v0.8 additions (namespaced/selective imports, nested destructuring, ranges and
range patterns, sandboxed net builtins, C backend limits): every message there was produced by the
v0.8.0 reference binary on scratch files under `D:\Temp\opencode\swarm12\D2\_verify\`.

## 0. Error formats

| Stage | stderr format | Exit |
|---|---|---|
| Lex / parse / compile | `error: line N: <message>` | 1 |
| Runtime | `error: runtime error in <chunk> at line N: <message>` | 1 |
| CLI (file / usage) | `error: cannot read '<path>': <os error>` or `usage: nova <cmd> <file.nova>` | 1 |

- `main.rs` prefixes every compile and runtime message with `error: `; the raw compiler/VM strings do not carry it.
- `<chunk>` is `<main>` for top-level code or the **function name** whose instruction faulted.
  A bad call reports the **caller** chunk: `fn go() { return sq(); }` errors as `runtime error in go at line N: function 'sq' expects 1 argument(s), got 0` (N = line of the `sq()` call).
- `N` is the 1-based source line of the offending token / instruction. In the REPL every input is compiled
  fresh from line 1, so REPL errors always say `line 1`.
- A runtime error aborts the whole program immediately (no stack trace) - unless a `try`/`catch`
  is active (section 8.3), in which case the innermost handler catches it.
  The REPL prints the error on stderr and keeps the session alive.

---

## 1. Lexical errors (`src/lexer.rs`)

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line N: unterminated block comment` | `/*` with no closing `*/` (reports the opening line) | close the comment; block comments do not nest |
| `line N: unterminated string literal` | raw newline inside `"..."`, or EOF before the closing quote (reports the opening line) | close the string on the same line; use `\n` for newlines |
| `line N: unknown escape '\q'` | escape outside the valid set | valid escapes: `\n \t \r \\ \" \0 \'` |
| `line N: invalid integer '9223372036854775808'` | integer literal does not fit i64 | use a float, or build `i64::MIN` as `-9223372036854775807 - 1` |
| `line N: unexpected character '.'` | a lone `.` outside a float (`1.`, `.5`, `"s".len`) — v0.1.0–v0.12 only; since v0.13 `.` lexes as a token (UFCS) | floats need digits on both sides (`1.0`, `0.5`); use UFCS `s.len()` / `x.f(a)` (lowers to `f(x, a)`; map field calls are `m["f"](a)`) or plain `len(s)` |
| `line N: unexpected character '&' (did you mean '&&'?)` | v0.1-v0.6 only: single `&`. v0.7: `&` is the bitwise-and operator (use `&&` / `and` for logic) | - |
| `line N: unexpected character '\|' (did you mean '\|\|'?)` | v0.1-v0.6 only: single `\|` outside a match pattern. v0.7: `\|` is bitwise-or (use `\|\|` / `or` for logic) | - |
| `line N: unexpected character ':'` | `:` (`let x := 1`, `:help` in REPL, ternary in v0.1) | use `=`; ternary/`:` arrive in v0.2 |
| `line N: unexpected character '?'` | ternary `c ? a : b` in v0.1 | `if c { ... } else { ... }` (or a helper `fn pick(c, a, b)`); `?:` arrives in v0.2 |
| `line N: unexpected character '''` | a `'` not followed by an identifier - single-quoted char/string like `'a'` (v0.7: the first `'a` lexes as the loop label `Label("a")`, the trailing `'` errors) | use double-quoted strings: `"a"`, and compare single characters as 1-char strings |

Note: `1e3` is no longer a lexical/parse error: since v0.7 it is a FLOAT literal (exponent syntax,
also `1E3`, `1.5e2`, `2e-2`). `1e` still lexes as `1` then identifier `e` and fails in the parser
(`expected ')', found identifier 'e'` or similar).

---

## 2. Parse errors (`src/parser.rs`)

`err_expected()` produces two shapes:

- At EOF: `line N: unexpected end of input, expected <what>`
- Otherwise: `line N: expected <what>, found <token>`

`<what>` is a quoted punctuation string such as `';'` `')'` `'}'` `'{'` `']'` `'='` `'('` `'in'` or `identifier`.
`<token>` is rendered as `identifier 'name'`, `<int>`, `<float>`, `"<string>"`, or the Rust token name
(`Semi`, `RBrace`, `RBracket`, `RParen`, `Else`, `Let`, `Fn`, `If`, `While`, `For`, `Return`, `Break`,
`Continue`, `Comma`, `DotDot`, `Plus`, `Minus`, `Star`, `Slash`, `Percent`, `Eq`, `EqEq`, `Bang`, ...).

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 2: expected ';', found identifier 'print'` | missing `;` after `let x = 1` (or after `return e`, assignment, expression stmt) | add `;` at end of the previous simple statement |
| `line 1: unexpected end of input, expected ';'` | file ends after a statement needing `;` (`let x = 1`) | add `;` |
| `line 2: expected ';', found Let` | same, next line starts with a keyword token | add `;` to line 1 |
| `line 1: unexpected token Semi` | empty statement (`;;`, or `print(1);;`), or `;` right after a block (`if c { } ;`), or `let x = ;` | delete the `;`; `let`, `return` need an expression before `;` (except `return;`) |
| `line 1: expected ')', found Semi` | `print(1;` | close the argument list: `print(1);` |
| `line 1: unexpected end of input, expected ')'` | `print(1` | add `)` |
| `line 1: expected '{', found identifier 'print'` | `if true print(1);` | braces are mandatory: `if true { print(1); }` |
| `line 1: unexpected end of input, expected '}'` | unclosed block `if true { print(1);` | add the closing `}` |
| `line 1: unexpected token LBrace` | `if { }` (no condition) | supply a condition expression |
| `line 1: expected identifier, found LParen` | `fn (x) { ... }` | name the function: `fn f(x) { ... }` |
| `line 1: expected identifier, found Eq` | `let = 5;` | `let x = 5;` |
| `line 1: expected identifier, found 1` | `let 1 = 2;` | identifiers cannot start with a digit |
| `line 1: expected 'in', found 0` | `for i 0..3 { ... }` | `for i in 0..3 { ... }` |
| `line 1: expected ']', found 2` | `[1 2]` (missing comma) | `[1, 2]` |
| `line 1: unexpected token Else` | `else { }` without a preceding `if` (top of file or after a non-`if` statement) | attach it: `if c { } else { }` |
| `line 1: unexpected token RBrace` | stray `}` at top level | remove or match with `{` |
| `line 1: unexpected token Comma` | `print(1, , 2);` | remove the empty argument |
| `line 1: unexpected token Star` | `print(*);` or `print(2 ** 3)` in v0.1 (`**` is v0.2) | remove the stray operator; use `pow` only in v0.2 |
| `line 1: unexpected token Plus` | unary plus `print(+1);` | write `print(1);` |
| `line 1: unexpected token RParen` | `print(true &&);` - missing right operand before `)` | supply the operand: `print(true && false);` |
| `line 1: invalid assignment target` | `1 = 2;` or `f() = 3;` | only variables and indexes are assignable: `x = 2;`, `a[i] = 3;` |
| `line 1: expected ';', found DotDot` | chained range `0..1..2` | a range may appear once: `let r = 0..2;` |
| `line 3: expected ';', found identifier 'x'` | v0.2 syntax in v0.1: `elif x == 2 { ... }` (`elif` is an identifier in v0.1) | use `else if x == 2 { ... }` |
| `line 1: expected ';', found LBrace` | v0.2 syntax in v0.1: `loop { break; }` (`loop` is an identifier in v0.1) | use `while true { break; }` |
| `line 1: expected ')', found identifier 'and'` | v0.2 syntax in v0.1: `print(true and false);` | use `&&` (same for `or` -> `\|\|`, `not` -> `!`) |
| `line 1: unexpected token after expression` | REPL-only (`parse_expression`): trailing tokens after a REPL expression | REPL falls back to statement parsing automatically; in files you never see this |

---

## 3. Compile errors (`src/compiler.rs`, after successful parse)

| Message | Cause | Fix |
|---|---|---|
| `line N: 'return' outside of a function` | `return` at top level | move it into a `fn`, or delete it |
| `line N: 'break' outside of a loop` | `break` outside `while`/`for` | wrap in a loop or remove |
| `line N: 'continue' outside of a loop` | `continue` outside `while`/`for` | wrap in a loop or remove |
| `line N: duplicate function 'f'` | two `fn f` declarations anywhere in the program (functions are hoisted globally, even from blocks) | rename one |
| `line N: function 'f' has too many parameters` | more than 255 parameters | pass an array or split the function |
| `line N: too many arguments (max 255)` | a call with more than 255 arguments | pass an array |

---

## 4. Runtime errors (`src/vm.rs`)

Full form: `error: runtime error in <chunk> at line N: <message>`. The table lists the `<message>` part.

### 4.1 Variables, calls, arity

| Message | Cause | Fix |
|---|---|---|
| `undefined variable 'nope'` | read of a name that is not a local and not a global | define it first (`let nope = ...;`). Note: inside a function, a read *before* the local `let` resolves to a global and fails here if none exists |
| `function 'add' expects 2 argument(s), got 1` | user function called with wrong number of args (exact arity required) | pass the right count; there are no defaults/varargs |
| `int is not callable` / `string is not callable` / `nil is not callable` | calling a non-function value (`let x = 5; x();`, or a function name that was reassigned `f = 5;`) | call a function/builtin; don't overwrite the name |
| `len expects 1 argument` | builtin called with too few args (`len()`) | pass the required args (`str`, `int`, `float`, `type`, `pop` say `expects 1 argument`; `push`/`range` say `expects 2 arguments`; `assert` says `expects at least 1 argument`) |
| `unknown builtin <id>` | internal: invalid builtin id | not reachable from source |

### 4.2 Indexing

| Message | Cause | Fix |
|---|---|---|
| `index 5 out of range (length 3)` | `a[5]` on a 3-element array/string/range, or `a[5] = v` | index in `0..len-1` or negative in `-len..-1`; use `len(a)` |
| `index -4 out of range (length 3)` | negative index past the start | `-1` is the last element; check `len` |
| `index must be an int, got float` | `a[1.0]` (a float is not an int, even if integral), or string key on read | use an int index: `a[1]` |
| `index must be an int, got string` | `a["x"]` on read | use an int index |
| `array index must be an int, got string` | `a["x"] = 1` on write | use an int index |
| `int is not indexable` (also `nil`, `bool`, `float`, `function`, `builtin`) | indexing a non-container (`let x = 5; x[0]`) | only arrays, strings and ranges are indexable |
| `cannot assign into int value` (also `string`, `nil`, `bool`, ...) | `x[0] = 1` where `x` is not an array; strings are immutable (`s[0] = "z"`) | assign into arrays only; rebuild strings with `+` |
| `iteration index out of range` | internal `IterGet` miss (array shrank after the length check) | avoid mutating the array being iterated |

### 4.3 Arithmetic, comparison, logic

| Message | Cause | Fix |
|---|---|---|
| `division by zero` | int `/ 0` | guard: `if d != 0 { q = n / d; }` |
| `modulo by zero` | int `% 0` | guard the divisor |
| `division overflow` | `i64::MIN / -1` | special-case (float division gives the right magnitude) |
| `cannot mod float and float` | v0.1-v0.6 only: `%` on floats (`5.5 % 2.0`). v0.7: float `%` works (-> 1.5); only non-numeric operands error (`cannot mod string and int`) | convert non-numbers first |
| `cannot add int and array` | `+` with non-string mismatched types (`1 + [1]`, `true + true`, `nil + nil`) | `+` works on numbers, or concatenates if **either** side is a string. Use `str(x)` to force text: `"" + [1]` |
| `cannot subtract string and int` | `-` with non-numbers (`"a" - 1`) | convert with `int()`/`float()` first |
| `cannot multiply string and int` | `"a" * 2` | no string repetition in v0.1: loop `out = out + s;` |
| `cannot divide string and int` | `/` with non-numbers | convert first |
| `cannot mod string and int` | `%` with non-numbers | convert first |
| `cannot negate string` (also `bool`, `nil`, `array`, ...) | unary `-` on a non-number | only int/float can be negated |
| `cannot compare string and int` | `< <= > >=` across incompatible types | compare same kinds, or convert; note: mixed int/float comparisons work |
| `cannot compare bool and bool` | ordering on bools (`true < false`), arrays, ranges, nil | only numbers and strings order; use `==` for the rest (never errors) |

### 4.4 Iteration, ranges, builtins, assert

| Message | Cause | Fix |
|---|---|---|
| `int is not iterable` (also `bool`, `nil`, `float`, ...) | `for i in 5 { }` | iterate a range (`0..5`), array, or string |
| `range bounds must be ints, got int and float` | `1..2.5` | convert bounds: `1..int(2.5)` or float loop with `while` |
| `range bounds must be ints, got int and string` | `1.."a"` | use ints |
| `iteration index out of range` | see 4.2 | do not mutate the iterated array's length |
| `assertion failed` | `assert(cond)` with falsy `cond` | fix the invariant or the input; add a message: `assert(cond, "why")` |
| `assertion failed: boom 3` | `assert(false, "boom " + str(3))` | the second arg is displayed after `assertion failed: ` |
| `pop from empty array` | `pop([])` | check `len(a) > 0` before popping |
| `len expects string or array, got int` | `len(5)` (also bool/float/nil/function) | `len` accepts string, array, range only |
| `push expects an array, got int` | `push(5, 1)` | first arg must be an array |
| `pop expects an array, got int` | `pop(5)` | pass an array |
| `cannot convert 'abc' to int` | `int("abc")` or `int("1.5")` (decimal integer strings only; input is trimmed) | validate digits; `int(float("1.5"))` to truncate a float string |
| `cannot convert range to int` | `int(0..2)` (also array) | convert elements individually |
| `cannot convert 'abc' to float` | `float("abc")` (trimmed; `"inf"` is accepted) | check input first |
| `cannot convert nil to float` | `float(nil)` (also array/range: `cannot convert range to float`) | guard first: `if x != nil { y = float(x); }` |
| `range expects two ints` | `range("a", 1)` | pass ints |
| `range expects 2 arguments` | `range(1)` | `range(1, 5)` |

---

## 5. CLI errors (`src/main.rs`)

| Output | Cause | Fix |
|---|---|---|
| `error: cannot read 'nope.nova': The system cannot find the file specified. (os error 2)` | file missing (also what an unknown subcommand looks like, because the first arg becomes a path) | check the path; use `nova help` |
| `usage: nova run <file.nova>` | `nova run` with no file | pass a file |
| `usage: nova check <file.nova>` | `nova check` with no file | pass a file |
| `usage: nova disasm <file.nova>` | `nova disasm` with no file | pass a file |
| usage text, exit code 1 | `nova` with no arguments | use `nova help` for exit 0 |
| `error: line N: ...` or `error: runtime error in ...` | compile or runtime failure from `nova run` / `nova check` (exit code 1) | see sections 1-4 |

---

## 6. REPL behaviour

- Incomplete input (any error message containing `unexpected end of input`) is **not** reported; the prompt
  changes to `  ...> ` and the buffer keeps accumulating until the construct parses.
  `fn sq(n) {` then `return n * n;` then `}` completes the function.
- Any other compile/runtime error prints `error: ...` and clears the buffer; the session continues.
- No meta-command other than `:quit` / `:exit` in v0.1. `:help`, `:vars`, `:doc`, etc. are v0.2 REPL features;
  v0.1 replies `error: line 1: unexpected character ':'`.
- Because each REPL input is compiled as a new program from line 1, errors always say `line 1`, and a
  multi-line buffered block also reports relative-to-buffer line numbers starting at 1.

---

## 7. Before / after fixes

```nova
// error: line 2: expected ';', found identifier 'print'
let x = 1
print(x);
// fix
let x = 1;
print(x);
```

```nova
// error: runtime error in <main> at line 1: cannot add int and array
print(1 + [1]);
// fix: force string concatenation with a string on either side
print("" + [1]);            // [1]
print([1] + "x");           // [1]x
```

```nova
// error: runtime error in <main> at line 2: function 'add' expects 2 argument(s), got 1
fn add(a, b) { return a + b; }
add(1);
// fix
add(1, 2);
```

```nova
// error: runtime error in <main> at line 1: index 3 out of range (length 3)
let a = [1, 2, 3];
print(a[3]);
// fix
print(a[2], a[-1]);          // 3 3
```

```nova
// error: runtime error in sum at line 2: undefined variable 'total'
fn sum(a) {
    for v in a { total += v; }   // reads global 'total' (none exists) before any local let
    return total;
}
// fix: declare the local before the loop
fn sum(a) {
    let total = 0;
    for v in a { total += v; }
    return total;
}
print(sum([1, 2, 3]));           // 6
```

---

## 8. v0.5 features: match, import, try/catch, closures

Every message in this section was produced by the v0.5.0 reference binary on scratch files under
`D:\Temp\opencode\s6\`. Formats are unchanged from section 0: `error: line N: <message>` for
parse/compile errors, `error: runtime error in <chunk> at line N: <message>` for runtime errors.

### 8.1 `match` - parse errors

`match` is an expression: `match <scrutinee> { <pat> [| <pat>] [if <guard>] => <expr>, ... }`.
Arm bodies are expressions only, and `{` in an arm body is a map literal.

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 1: expected '}', found 2` | missing comma between arms (`match 1 { 1 => "a" 2 => "b", _ => "c" }`) | add `,` after every arm (a trailing comma is allowed) |
| `line 1: expected '=>', found "a"` | arm without `=>` (`match 1 { 1 "a", _ => "c" }`) | `<pattern> => <expression>` |
| `line 1: expected '}', found RParen` | unclosed arm list (`match 1 { 1 => "a", _ => "c" );`) | close it with `}` |
| `line 1: unexpected token FatArrow` | empty pattern (`match 1 { => "a" }`) or `_ if` with no guard expression | put a pattern before `=>`; a guard needs an expression |
| `line 1: unexpected token Comma` | empty arm body (`match 1 { 1 => , _ => "c" }`) | every arm needs an expression |
| `line 1: unexpected token Return` | `return` in an arm body (`match 1 { 1 => return 2, _ => 0 }`) | arms are expressions: return the arm value, or call a function that returns |
| `line 1: unexpected token Throw` | `throw` in an arm body (`match 1 { 1 => throw "x", _ => "y" }`) | wrap the throw in a function |
| `line 1: expected ':', found Semi` | `{ ... }` arm body (`match 1 { 1 => { print("x"); 42 }, _ => 0 }`) | `{` there is a map literal; use `{"k": v}` or an if/else helper |
| `line 1: expected '{', found 2` | `match 1 2` (no arm braces) | `match 1 { ... }` |
| `line 1: expected identifier, found Match` | `let match = 1;` - `match` is reserved in v0.5 (same for `import`) | rename the variable |

### 8.2 `match` - runtime errors

| Message (in `runtime error in <chunk> at line N:`) | Cause | Fix |
|---|---|---|
| `assertion failed: no matching arm in match` | nothing matched: no `_` arm, every guard false, or an empty `match x { }` (the parser accepts it) | add `_ => ...` or cover the value |
| `undefined variable 'n' (did you mean 'ln'?)` | a pattern/guard uses a name that is not defined (`match 5 { n if n > 3 => "big", _ => "small" }`) - a name is a variable reference, not a binding | use `_ if <outer var> > 3`, or declare the variable first |

- The error is reported at the line of the `match`, not of the arm:
  ```nova
  fn pick(n) {
      return match n {
          1 => "one"
      };
  }
  pick(2);
  ```
  → `error: runtime error in pick at line 2: assertion failed: no matching arm in match` (the arm is on line 3).
- Patterns compare with `==`, so `1` matches `1.0` and arrays/maps compare deep. A range pattern never matches an int (`1..5` is a Range value).
- The suggestion in `(did you mean 'ln'?)` is best-effort and depends on the name.

### 8.3 `import`

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 1: cannot import 'nope.nova': The system cannot find the file specified. (os error 2)` | missing file; the path is relative to the importing file | fix the path |
| `line 1: cannot import 'proj': Access is denied. (os error 5)` | the path is a directory | import a `.nova` file |
| `line 1: in import 'bad.nova': line 1: unexpected token Semi` | parse/compile error inside the imported file | fix the inner file; the wrapper names it and the inner line is relative to it |
| `line 2: import must be expanded before compilation` | `import` inside a function or block (the REPL prints the same message with `line 1`) | imports are top-level statements only |
| `line 2: expected a string path after 'import', found Ident("name")` | computed path (`let name = "x.nova"; import name;`) | import takes a string literal only |
| `line 2: expected ';', found identifier 'print'` | missing `;` after the import | add `;` |
| `line 1: duplicate function 'twice'` | two imported files declare the same function | rename one - imports have no namespaces |

- Runtime errors in imported top-level code report the imported file's line number but the chunk of the inlined code, usually `<main>`: importing a file whose line 2 is `let x = 1 / 0;` gives `error: runtime error in <main> at line 2: division by zero`.
- There is no include guard for the entry file: `self.nova` containing `import "self.nova"; print("hello");` prints `hello` twice.
- Imports are textual inlining, so a later imported `let` overwrites an earlier global of the same name.

### 8.4 `try` / `catch` / `throw`

`try { ... } catch e { ... }` is a statement, not an expression; `throw <expr>;` is a statement.

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 1: unexpected token Catch` | `catch e { }` without a `try` | wrap it: `try { ... } catch e { ... }` |
| `line 2: unexpected end of input, expected 'catch'` | `try { ... }` with no `catch` at EOF | add `catch e { ... }` |
| `line 1: expected 'catch', found identifier 'print'` | another statement between the try block and the catch | the catch must follow immediately |
| `line 1: expected '{', found Throw` | `try throw "x";` (no block) | `try { throw "x"; }` |
| `line 1: expected '{', found identifier 'print'` | `catch e print(e);` (no block) | `catch e { print(e); }` |
| `line 1: expected identifier, found LBrace` | `catch { }` with no name | `catch e { }` |
| `line 1: expected identifier, found 5` | `catch 5 { }` | the catch name must be an identifier |
| `line 1: unexpected token Try` | `let v = try { 1 } catch e { 2 };` | try/catch is a statement: assign inside the blocks |
| `line 1: unexpected token Semi` | `throw;` with no value | `throw "msg";` |

Uncaught at runtime:

```
error: runtime error in <main> at line 2: boom      // throw "boom"; outside any try
error: runtime error in <main> at line 1: 42        // throw 42; - non-strings are displayed
error: runtime error in <main> at line 1: re: a     // rethrow: catch e { throw "re: " + e; }
error: runtime error in boom at line 1: from fn     // throw inside fn boom(), called from main
```

What is caught: `throw` and ordinary runtime errors (division by zero, failed `assert`, bad index, conversion failures, ...). `try { print(1 / 0); } catch e { print("caught:", e); }` prints `caught: division by zero`; `assert(false, "boom 3")` is caught as `assertion failed: boom 3`. Handlers are cleaned up on `return`/`break`/`continue` inside `try`.

The catch name is scoped to the catch block:

```nova
try { throw "x"; } catch e { print(e); }
print(e);
```

→ `x` then `error: runtime error in <main> at line 2: undefined variable 'e' (did you mean 'deg'?)`.

### 8.5 Closures

`fn(...) { ... }` lambdas capture enclosing **locals by value at creation**. Two consequences:

| Symptom | Cause | Fix |
|---|---|---|
| a counter closure returns `1 1 1` (never increments) | every call gets a fresh copy of the captured int; writes are discarded | keep mutable state in an array or map: `let cell = [0]; cell[0] += 1` |
| `undefined variable 'fact'` in `let fact = fn(n) { ... fact(n - 1) ... };` | at creation `fact` is not a local yet, so the name resolves to a missing global | use a named `fn fact(...)` (hoisted) or a cell: `let cell = [nil]; cell[0] = fn(n) { ... cell[0](n - 1) ... };` |

Verbatim:

```
error: runtime error in <closure@2> at line 2: undefined variable 'fact'
error: runtime error in <closure@2> at line 2: undefined variable 'n' (did you mean 'ln'?)
```

- `<closure@N>` names an anonymous function; N is the line of its `fn` literal. Nested lambdas get their own names (a lambda on line 3 is `<closure@3>`).
- Top-level globals are late-bound, not captured: `let n = 1; let f = fn() { return n; }; n = 2; print(f());` prints `2`.
- A captured array/map is a reference, so mutating its contents inside the closure persists (`1 2 3`); rebinding the variable does not.
- A loop variable is captured per iteration: pushing `fn() { return i; }` for `i in 0..3` yields `0 1 2`.

---

## 9. v0.6 additions: structs, format, map keys, regex, import cycles, exceptions

Every message in this section was produced by the v0.6.0 reference binary. Formats are unchanged
from section 0: `error: line N: <message>` for parse/compile errors,
`error: runtime error in <chunk> at line N: <message>` for runtime errors.

### 9.1 Structs (records)

A struct declaration is a hoisted constructor function returning a map; field access is map indexing.

| Message (in `runtime error in <chunk> at line N:`) | Cause | Fix |
|---|---|---|
| `function 'Point' expects 2 argument(s), got 1` | struct constructor called with the wrong arity (`struct Point { x, y }; Point(1);`) | pass one argument per field; pass `nil` to take a default |
| `key not found: z` | reading a field the record does not have (`Point(1, 2).z`) | set it first (`p.z = 0;`) or use `get(p, "z", default)` |
| `index must be an int, got string` | field sugar on a non-map (`let n = 5; n.x;`) - `.x` is exactly `["x"]` | only maps accept string keys; check the value's `type` |

```nova
struct Point { x, y };
let p = Point(1);
// error: runtime error in <main> at line 2: function 'Point' expects 2 argument(s), got 1
```

A missing field is catchable like any runtime error:

```nova
struct Point { x, y };
let p = Point(1, 2);
try { p.z; } catch e { print("caught:", e); }   // caught: key not found: z
```

### 9.2 `format` (the fmtx builtin)

`format(template, ...values)` fills `{}` placeholders in order; `{{` and `}}` are literal braces.

| Message (in `runtime error in <chunk> at line N:`) | Cause | Fix |
|---|---|---|
| `format: 2 placeholder(s) but 1 value(s)` | fewer values than `{}` placeholders | pass one value per placeholder |
| `format: 1 placeholder(s) but 2 value(s)` | extra values | drop the extras or add placeholders |
| `format: unterminated placeholder at end of template` | template ends inside a `{` (`format("{", 1)`) | close it: `"{}"`, or escape: `"{{"` |
| `format: unmatched '}' at char 0 (use }} for a literal brace)` | a `}` with no opening `{` (`format("}", 1)`) | write `}}` for a literal brace |

### 9.3 Maps and indexing

| Message (in `runtime error in <chunk> at line N:`) | Cause | Fix |
|---|---|---|
| `key not found: b` | `m["b"]` where the map has no key `b` (`let m = {"a": 1}; m["b"];`) - also what a missing struct field reports | `get(m, "b", default)` or check `has(m, "b")` first |
| `key not found: 0` | numeric index into a map (`m[0]`) - maps are keyed by their own keys, never by position | iterate `keys(m)` for positional access |
| `bool is not indexable` (also `nil`, `float`, `function`, `builtin`) | indexing a non-container (`true[0]`) | only arrays, strings, ranges and maps are indexable |
| `cannot assign into bool value` (also `int`, `string`, `nil`) | index-assign on a non-container (`let b = true; b[0] = 1;`) | assign into arrays and maps only |

### 9.4 Regex engine limits (`src/builtins_re.rs`)

| Message (in `runtime error in <chunk> at line N:`) | Cause | Fix |
|---|---|---|
| `re: missing ')' at char 1` | unbalanced group in the pattern (`re_match("(", "x")`) | fix the pattern - the message names the position |
| `re: pattern step limit exceeded` | catastrophic backtracking (`re_match("(a+)+b", "aaaa...")` with 40 a's) | rewrite to avoid nested quantifiers (`a+b`), shorten or anchor the input |

### 9.5 Import cycles

A cycle is **not** an error, but it is not harmless either: the import cache only skips a file after
it finishes, so a cyclic file is inlined and executed again on the way back. `a.nova` importing
`b.nova` importing `a.nova` terminates, with the entry file's body run twice:

```
$ nova run cyc_a.nova
A start
B start
A start
A end
B end
A end
```

Self-import (`self.nova` containing `import "self.nova"; print("hello");`) prints `hello` twice.
Fix: keep module top level side-effect free (only `fn`/`struct` declarations) and import each file
from one place.

### 9.6 Exceptions: uncaught throw and catch scope

- An uncaught `throw` aborts with the thrown value displayed - a non-string keeps its display form:
  `error: runtime error in <main> at line 1: 42` for `throw 42;`.
- A throw inside a lambda reports the lambda chunk: `error: runtime error in <closure@5> at line 5: from lambda`.
- The catch binding shadows an outer variable only inside the catch block:
  ```nova
  let e = "outer";
  try { throw "inner"; } catch e { print("caught:", e); }
  print("after:", e);
  ```
  prints `caught: inner` then `after: outer`.
- A `throw` from inside a catch is uncaught unless an outer `try` wraps it (`try { ... } catch e { throw "wrapped: " + e; }` re-raised from a nested call).

## 10. v0.7 additions: bitwise, `const`, labeled loops, destructuring, nesting cap

Every message in this section was produced by the v0.7.0 reference binary on scratch files under
`D:\Temp\opencode\swarm10\D1\verify\`. Formats are unchanged from section 0.

### 10.1 `const` (compile errors)

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 2: cannot assign to constant 'C'` | assigning to a `const` name - plain (`C = 1;`) or compound (`C += 1;`), anywhere in the program | use a different name, or declare it with `let` if it must change |

```nova
const C = 1;
C += 1;
// error: line 2: cannot assign to constant 'C'
```

Note: `const` is a compile-time property of the name, not of a slot - a function-local
`const K = 10; K = 11;` reports the same message. Destructuring after `const` is a parse error:
`const [a] = [1];` -> `line 1: expected identifier, found LBracket`.

### 10.2 Labeled loops (parse + compile errors)

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 1: a label must be followed by 'loop', 'while' or 'for'` | `'name:` before anything else (`'foo: print(1);`) | attach the label to a loop |
| `line 1: no enclosing loop labeled 'nope' for 'break'` | `break 'nope;` with no matching enclosing loop | match a label on an outer loop, or drop the label |
| `line 1: no enclosing loop labeled 'nope' for 'continue'` | `continue 'nope;` with no matching enclosing loop | same |
| `line 1: unexpected token Label("foo")` | `'foo` in expression position (`let x = 'foo;`) - a label is only valid before a loop or after `break`/`continue` | remove it, or use it as `'foo: while ...` |

### 10.3 Destructuring `let` (runtime errors)

Patterns are flat identifier lists; mismatches fail at runtime with the usual prefix
`error: runtime error in <main> at line N: `.

```nova
let [a, b] = [1];
// error: runtime error in <main> at line 1: cannot destructure array of length 1 into 2 element(s)
```

| Message | Cause | Fix |
|---|---|---|
| `cannot destructure array of length 1 into 2 element(s)` | array pattern asks for more elements than the array has | pad the array, or bind fewer names (extras are ignored: `let [a] = [1, 2]` is fine) |
| `cannot destructure string as array` | `let [a, b] = "xy";` - array pattern on a non-array | pass an array |
| `cannot destructure array as map` | `let {x} = [1, 2];` - map pattern on a non-map | pass a map |
| `key not found: x` | map pattern names a key the map does not have | check `has(m, "x")` first, or use `get(m, "x", default)` |

### 10.4 Bitwise operators (runtime errors)

All bitwise operators are int-only; any other operand type is:
`cannot apply '<op>' to <type> and <type>`. Unary `~` reports a single operand:
`cannot apply '~' to <type>`.

| Message | Cause | Fix |
|---|---|---|
| `cannot apply '&' to float and int` | `5.5 & 1` (same for `\| ^ << >>` with a float) | convert to int: `int(5.5) & 1` |
| `cannot apply '\|' to bool and bool` | `true \| false` - use logic, not bitwise, on bools | `true \|\| false` / `or` |
| `cannot apply '>>' to string and int` | `"x" >> 1` | convert first |
| `cannot apply '~' to float` | `~5.5` | `~int(5.5)` is `~5` -> -6 |

```nova
let [op, msg] = ["&", "float and int"];
try { 5.5 & 1; } catch e { print(e); }   // cannot apply '&' to float and int
```

Notes:
- Shift counts are taken modulo 64: `1 << 64` -> `1`, `1 << -1` -> `-9223372036854775808`.
  `>>` is arithmetic (sign-propagating): `-8 >> 1` -> `-4`.
- `~` is bitwise NOT (`~5` -> -6); `!` / `not` is logical (`!5` -> false).
- No bitwise compound assignment exists (`x &= 1;` is a parse error:
  `line 2: unexpected token Eq`).

### 10.5 Parser nesting cap

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 1: nesting too deep (max 320)` | a source expression nested more than 320 levels (parentheses, arrays, calls, blocks, ...) | flatten the expression - the cap exists so pathological input fails cleanly instead of overflowing the stack |

```nova
print(((((...)))));   // 400 nested parens
// error: line 1: nesting too deep (max 320)
```

300 nested parentheses still parse and run. The same cap applies to arrays, calls, `if` blocks,
`try`/`catch`, ternaries and f-string interpolations.

### 10.6 Hardening notes (no error message)

- Display stops at depth 100: deeper values print `[[[[...]]]]` with `...` at the cut instead of
  recursing without bound.
- Equality is capped at depth 100 too: past the cap two distinct objects compare as unequal (a
  value always equals itself), so two independently built but structurally identical 150-deep
  chains are `false`. Do not rely on `==` for very deep structures.
- Dropping deeply nested values is iterative: a 20,000-deep array chain is freed without a stack
  overflow.

## 11. v0.8 additions: namespaced/selective imports, nested destructuring, ranges, sandboxed net, C backend

Every message in this section was produced by the v0.8.0 reference binary on scratch files under
`D:\Temp\opencode\swarm12\D2\_verify\`. Formats are unchanged from section 0.

### 11.1 Import forms (parse + compile errors)

| Message (after `error: `) | Cause | Fix |
|---|---|---|
| `line 1: expected a string path after 'import', found LBracket` | `import [1, 2];` - the token after `import` is neither `{` nor a string | use `import "file.nova";`, `import "file.nova" as ns;` or `import {a} from "file.nova";` |
| `line 1: expected a string path after 'from', found LBracket` | `import { greet } from [1];` - selective import without a string path | quote the path |
| `line 1: expected identifier, found If` | `import "lib.nova" as if;` - `as` must be followed by a plain identifier (keywords are reserved) | pick a non-keyword alias: `as lib` |
| `line 1: 'lib.nova' has no top-level definition 'missing'` | selective import names something the file does not define at top level | fix the name, or define it in the imported file |

```nova
import { missing } from "lib.nova";
// error: line 1: 'lib.nova' has no top-level definition 'missing'
```

### 11.2 Namespaced imports do not leak (runtime)

After `import "lib.nova" as ns;` only `ns` is bound; an unprefixed name is a plain undefined-variable runtime error
(the suggestion in parentheses is a best-guess edit distance, not a statement that the name exists somewhere):

```nova
import "lib.nova" as ns;
print(ns.add(1, 2));      // 3
print(greet("leak"));
// error: runtime error in <main> at line 3: undefined variable 'greet' (did you mean 'get'?)
```

Same for a selective import: `import { greet } from "lib.nova";` then `add(1, 2)` ->
`undefined variable 'add' (did you mean 'abs'?)`.

### 11.3 Nested destructuring (runtime errors)

Nesting uses the same error family as section 10.3; the shape error names the value that was not the expected container:

| Message | Cause | Fix |
|---|---|---|
| `cannot destructure int as array` | `let [a, [b, c]] = [1, 2];` - the inner pattern wants an array, the element is an int | nest only where the data actually nests |
| `cannot destructure int as map` | `let {x, y: {z}} = {"x": 1, "y": 2};` - inner map pattern on an int | same |
| `cannot destructure array of length 1 into 2 element(s)` | inner array pattern longer than the inner array | bind fewer names |
| `key not found: z` | nested map pattern names a missing key | check `has` first |

```nova
let [a, [b, c]] = [1, 2];
// error: runtime error in <main> at line 1: cannot destructure int as array
```

### 11.4 Ranges and range patterns

| Message | Cause | Fix |
|---|---|---|
| `range bounds must be ints, got bool and int` | a range's bound evaluated to a non-number, e.g. `a == 1..=5` parses as `(a == 1)..=5` | parenthesize: `(a) == (1..=5)` |
| `line 1: expected ')', found DotDotEq` | chaining `..=` in one expression, e.g. `print(1..=5 == 1..=5)` - range is non-associative | parenthesize each range |

Note: `match x { 1..5 => ... }` no longer silently never matches - a range pattern tests membership
(end-exclusive for `..`, end-inclusive for `..=`, int or float scrutinee, bounds evaluated in the
enclosing scope). The runtime value of `1..=5` is `1..6` (display shows the exclusive bound).

### 11.5 Net builtins under `NOVA_SANDBOX=1` (runtime)

Every `net` builtin is gated: with the env var set, the call raises `<name>: net: disabled by NOVA_SANDBOX`.

| Message | Cause |
|---|---|
| `dns_lookup: net: disabled by NOVA_SANDBOX` | `dns_lookup("localhost")` with `NOVA_SANDBOX=1` |
| `local_ip: net: disabled by NOVA_SANDBOX` | `local_ip()` with `NOVA_SANDBOX=1` |
| `tcp_connect: net: disabled by NOVA_SANDBOX` | `tcp_connect(host, port)` with `NOVA_SANDBOX=1` |

Fix: unset `NOVA_SANDBOX`, or wrap the call in `try`/`catch` to degrade gracefully.

### 11.6 C backend (`nova cc`) limits

| Message | Stage | Cause | Fix |
|---|---|---|---|
| `cc: destructuring lets are not supported by the C backend yet` | cc (CLI) | `let [a, b] = ...;` in a program compiled with `nova cc` | destructure in the VM path, or rewrite as plain lets |
| `undefined variable 'pad_left'` | runtime in the compiled exe | a builtin outside the C prelude set (ids 0-47) - e.g. `pad_left`, `format`, `json_*`, `re_*` | run it with `nova run`, or stick to the prelude builtins |

Note: `match`, closures, `try`/`catch`/`throw`, map literals and ranges do compile in v0.8; `..=` in
`nova cc` behaves as an exclusive range (`for i in 0..=2` iterates `0 1 2`, not `0 1 2 3`).
