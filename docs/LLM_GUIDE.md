# Nova v0.8 - LLM Reference Guide

Ultra-compact reference for generating Nova programs. Sections 1-14 describe the core language, verified against the implementation and executed on the reference binary; section 15 onward records later additions (`match` and `import` are in sections 16-17, v0.7 language features and the new builtin categories in section 22, v0.8 additions - namespaced/selective imports, nested destructuring, range patterns, new builtins - in section 23). Full grammar in `spec/nova.ebnf`, error catalog in `docs/ERRORS.md`.

## 1. Program structure

- Flat sequence of statements; the VM runs chunk `<main>`; the first error aborts the whole run (exit 1).
- `;` required after `let`, assignment / compound assignment, expression statements, `return <expr>;`, `break;`, `continue;`. **No** `;` after blocks (`fn`, `if`/`else if`/`else`, `while`, `for`, `{ }`).
- Newlines are whitespace; no automatic semicolon insertion; no empty statement (a stray `;` is a parse error).
- Comments: `// to end of line` and `/* non-nested, may span lines */`. No classes, string methods or macros. Imports, closures/lambdas and `match` exist in v0.5 (sections 16-17); functions are named `fn` or anonymous `fn(x) { ... }`.

## 2. Grammar (EBNF; lexical spec in `spec/nova.ebnf`)

```ebnf
program    = { stmt } EOF ;
stmt       = "let" IDENT "=" expr ";"
           | "fn" IDENT "(" [ IDENT { "," IDENT } [ "," ] ] ")" block
           | "if" expr block { "else" "if" expr block } [ "else" block ]
           | "while" expr block | "for" IDENT "in" expr block
           | "return" [ expr ] ";" | "break" ";" | "continue" ";"
           | block
           | "import" STRING [ "as" IDENT ] ";"
           | "import" "{" [ IDENT [ "as" IDENT ] { "," IDENT [ "as" IDENT ] } ] "}" "from" STRING ";"
           | expr [ ( "=" | "+=" | "-=" | "*=" | "/=" ) expr ] ";" ;
block      = "{" { stmt } "}" ;
expr       = or_expr [ ".." or_expr ] ;                 (* range: lowest, non-assoc *)
or_expr    = and_expr { "||" and_expr } ;
and_expr   = equality { "&&" equality } ;
equality   = comparison { ( "==" | "!=" ) comparison } ;
comparison = term { ( "<" | "<=" | ">" | ">=" ) term } ;
term       = factor { ( "+" | "-" ) factor } ;
factor     = unary { ( "*" | "/" | "%" ) unary } ;
unary      = ( "-" | "!" ) unary | postfix ;
postfix    = primary { "(" [ expr { "," expr } [ "," ] ] ")" | "[" expr "]" } ;
primary    = INT | FLOAT | STRING | "true" | "false" | "nil" | IDENT
           | "(" expr ")" | "[" [ expr { "," expr } [ "," ] ] "]"
           | "match" expr "{" [ match_arm { "," match_arm } [ "," ] ] "}" ;
match_arm  = pattern { "|" pattern } [ "if" expr ] "=>" expr ;
```

- Assignment is a **statement**, not an expression; target must be a variable or an index (`a[i] = v`); `1 = 2;` / `f() = 3;` -> `line N: invalid assignment target`.
- `..` may appear once per expression (`0..1..2` -> `expected ';', found DotDot`). Trailing commas allowed in `fn` params, call arguments and array literals; `()` and `[]` may be empty.

## 3. Types & truthiness

| `type(x)` | Literal / source | Falsy when | Notes |
|---|---|---|---|
| `nil` | `nil` | always | `type(nil)` -> `nil` |
| `bool` | `true`, `false` | `false` | no arithmetic: `true + true` errors |
| `int` | `42` (i64, decimal) | `0` | wraps on overflow; `/` truncates toward zero |
| `float` | `3.14` (f64, digits both sides) | `0.0` | integral values print without `.0` |
| `string` | `"..."` (immutable UTF-8) | `""` | index/len are char-based |
| `array` | `[1, 2, 3]` | never (even `[]` is truthy) | reference type, mutable |
| `range` | `a..b`, `range(a, b)` | never | end-exclusive; ints only |
| `function` | a `fn` name as value | never | first-class, exact arity |
| `builtin` | `print`, `len`, ... | never | ordinary globals |

Everything not listed as falsy is truthy (`[]`, `0..0`, functions, builtins, non-empty strings). Numbers and strings are value types; arrays are shared references. `type(print)` -> `"builtin"`, `type(sq)` -> `"function"`.

## 4. Operators & precedence (highest -> lowest, from `parser.rs`)

| # | Level | Operators | Assoc | Semantics |
|---|---|---|---|---|
| 1 | primary | literals, `( )`, `[ ]`, `f(args)`, `x[i]` | - | index requires an int index |
| 2 | unary | `-x`, `!x`, `~x` | prefix, stackable | negate int/float (wraps); `!` -> bool; `~` bitwise NOT (int only) |
| 3 | factor | `*`, `/`, `%` | left | numeric, int/float mix -> float; `%` numeric too (float remainder if either side is float); int `/0` and `%0` runtime error |
| 4 | term | `+`, `-` | left | numeric; `+` concatenates if **either** side is string |
| 5 | shift | `<<`, `>>` | left | int only; count mod 64; `>>` arithmetic (sign-propagating) |
| 6 | comparison | `<`, `<=`, `>`, `>=` | left | numbers (mixed ok) or string-string; else runtime error |
| 7 | equality | `==`, `!=` | left | any types; numeric cross-type; arrays deep; mismatched types -> `false` |
| 8 | bit and | `&` | left | int only (v0.7) |
| 9 | bit xor | `^` | left | int only (v0.7) |
| 10 | bit or | `\|` | left | int only (v0.7) |
| 11 | and | `&&` | left, short-circuit | always yields `bool` |
| 12 | or | `\|\|` | left, short-circuit | always yields `bool` |
| 13 | range | `a..b` | non-assoc | ints only; `b` excluded; lowest precedence |

- `&&`/`||` yield `true`/`false`, **not** the operand: `1 && 2` -> `true`, `"" || "fallback"` -> `true`.
- Bitwise precedence is C-like: `1 + 2 << 3` -> 24, `1 << 2 < 5` -> `true`, `6 & 3 == 3` parses `6 & (3 == 3)` -> runtime type error, `1 | 2 & 3` -> 3, `~1 + 1` -> -1.
- Range is lower than everything: `1 + 1 .. 2 * 2` -> `2..4`; `a == b..c` parses as `(a == b)..c`; write `(0..2) == (0..2)` -> `true`. No unary `+` (`+1` -> `unexpected token Plus`); no `**`/`and`/`or`/`not`/ternary `[v0.2]`. `%` has the precedence of `*` and `/`: `2 * 3 % 4` -> `2`; `10 - 4 - 3` -> `3`.

## 5. Literals & lexing

- **Int**: decimal digits only, i64; leading `-` is unary minus; no `_`, hex, binary, octal. Out-of-range -> `line N: invalid integer '<digits>'`. `-9223372036854775808` cannot be written literally; use `-9223372036854775807 - 1`.
- **Float**: `DIGITS "." DIGITS` - digits required on both sides. `.5` and `1.` -> `line N: unexpected character '.'`. Exponent form (v0.7): `1e3`, `1E3`, `1.5e2`, `2e-2`, `1e+3` (the exponent needs at least one digit; `1e` lexes as `1` then identifier `e` -> parse error). A literal with an exponent is a FLOAT even without a dot: `type(1e3)` -> `float`, and it prints `1000`.
- **Range lexing quirk**: `1..4` lexes `Int(1) DotDot Int(4)` because the dot is not followed by a digit; spaces are optional (`1 .. 4`); bounds are arbitrary int expressions.
- **String**: double quotes only; UTF-8; no raw newline (`unterminated string literal`, opening line reported). Escapes: `\n \t \r \\ \" \0 \'`; any other -> `line N: unknown escape '\x'`. Single quotes are not strings.
- **Bool / nil / array**: `true`, `false`, `nil`; `[e1, e2, ...]` heterogeneous, trailing comma allowed.
- **Identifiers**: `[A-Za-z_][A-Za-z0-9_]*`; keywords: `let const fn if else elif while loop for in return break continue true false nil match import try catch throw struct and or not`. Any other character (`@ # $` ...) -> `line N: unexpected character '<c>'`. `|` is bitwise or (v0.7) and separates match or-patterns; `||` is logical or. `'` starts a loop label (`'outer:`), not a char literal.

## 6. Statements

| Statement | Rules |
|---|---|
| `let x = e;` | Top level: creates/overwrites a **global**. Inside `fn`: new local slot (same scope may be redeclared). Initializer mandatory. Destructuring: `let [a, b] = arr;` / `let {x, y} = map;` - v0.8 patterns nest (`let [a, [b, c]]` / `let {x, y: {z}}`); runtime errors on shape mismatch. |
| `const C = e;` | v0.7: like `let`, but assigning to `C` later (including `+=`) is a compile error `cannot assign to constant 'C'`. Top-level consts are constant for the whole program. |
| `import "path.nova";` | v0.5: inline another file before compilation. String literal path, relative to the **importing file**, top-level statements only, each canonical file inlined once (cycles skipped). v0.8 adds `import "path.nova" as ns;` (namespace map: `ns.fn(...)`, no unprefixed leak) and `import { greet, add as plus } from "path.nova";` (selective import). See section 17.
| `x = e;` `x += e;` `x -= e;` `x *= e;` `x /= e;` | Target `IDENT` or `target[index]`. Locals first, else global (assigning a new name inside a `fn` creates a **global**). `a[i] += v` evaluates target and index **once**. Compound ops: `+= -= *= /= %= **=`. |
| `fn name(a, b) { ... }` | **Hoisted**: all `fn`s become globals before `<main>` runs (call before definition, mutual recursion, and fns in never-taken branches all work). Duplicate -> `duplicate function 'name'`. Exact arity at call time (`expects N argument(s), got M`); <= 255 params; no defaults/varargs. Implicit `nil` return. Bodies see params, own locals, globals - no closures. |
| `if c { } else if c2 { } else { }` | Braces mandatory; `else if` chains; `else` takes a block only; truthiness condition. |
| `while c { }` | Condition re-evaluated each iteration. |
| `for v in it { }` | `it` is range / array / string, else runtime `X is not iterable`. Range end-exclusive; string yields 1-char strings. `v` is a loop-local slot, invisible after the loop. Array iteration is **live**: length is re-read each pass (push extends the loop, shrink can end it early). |
| `return;` / `return e;` | Only inside `fn` (top level -> `'return' outside of a function`); `return;` yields `nil`. |
| `break;` / `continue;` | Innermost loop by default; v0.7: `break 'label;` / `continue 'label;` targets the enclosing loop with that label. Outside a loop -> compile error; unknown label -> compile error. `continue` in `for` jumps to the increment step. |
| `{ ... }` | Standalone block: top level groups statements with **no new scope**; inside `fn` creates a lexical scope. |
| `expr;` | Expression statement; value discarded. |

**Scoping gotcha:** top-level `let` always writes a global, even inside `if`/`for`/`{}`; block scoping exists only inside functions. In a function, a name read before its local `let` resolves to a global (or `undefined variable`).

## 7. Strings

- Immutable UTF-8. `s[i]` returns a **1-char string**; negative index from the end; out-of-range -> runtime error; `len(s)` counts Unicode chars (`len("héllo")` -> 5); `for ch in s` yields 1-char strings.
- `+` with a string on either side renders the other side via display: `"n=" + 42` -> `"n=42"`, `"x" + [1, 2]` -> `"x[1, 2]"`, `nil + "x"` -> `"nilx"`, `1 + "a"` -> `"1a"`.
- `< <= > >=` compare code-point-wise (`"Z" < "a"` true); `==`/`!=` compare content.
- No mutation (`s[0] = "z"` errors), no `*` repeat (`"a" * 2` errors), no methods, no string builtins beyond `len`/`str`/`int`/`float` in v0.1.

## 8. Arrays

- `[1, 2, 3]`, heterogeneous; display `[1, a, true, nil]` (strings unquoted, elements via display, separator `", "`).
- **Reference semantics**: `let b = a;` aliases; `push`, `b[i] = x`, `b[i] += x` mutate the shared storage; nested arrays alias too. `==`/`!=` are **deep structural** (numeric cross-type elements compare numerically).
- Index must be an int (`a[1.0]` -> `index must be an int, got float`); negative counts from end; out-of-range -> `index K out of range (length L)`; ordering `<` on arrays -> runtime error.
- `push(a, v)` appends, returns `a`; `pop(a)` removes + returns the last element (`pop from empty array` if empty). No slice/sort/reverse builtins in v0.1; `for` sees the live length (see section 6).

## 9. Ranges

- `a..b`; bounds must be ints (`range bounds must be ints, got X and Y`); end-exclusive; `len(a..b)` = `max(0, b - a)`, so `b <= a` is empty (`len(5..2)` -> 0; `for i in 5..2` runs 0 times).
- Iterable (`for i in 2..5` -> 2, 3, 4), indexable (`(10..20)[3]` -> 13, `(10..20)[-1]` -> 19), `==` by `(a, b)`, display `a..b`; `for i in -3..0` works; `range(a, b)` returns the same value.

## 10. Builtins (ids 0..=9, globals, first-class values)

| Builtin | Signature | Semantics | Example -> result |
|---|---|---|---|
| `print` | `print(...)` -> nil | prints args via display, space-separated + newline; no args = blank line | `print("a", 1, true)` -> `a 1 true` |
| `len` | `len(x)` -> int | string chars, array elements, range `max(0, b-a)`; else error | `len("héllo")` -> 5 |
| `push` | `push(array, v)` -> array | appends `v`, returns the same array | `push(a, 4)` -> `a` |
| `pop` | `pop(array)` -> value | removes + returns last; empty array -> error | `pop([1, 2])` -> 2 |
| `str` | `str(x)` -> string | `display()` form | `str(42)` -> `"42"`, `str(1.0)` -> `"1"` |
| `int` | `int(x)` -> int | float truncates toward zero; bool 0/1; trimmed decimal string (`"1.5"` errors); nil -> 0; array/range error | `int(2.9)` -> 2, `int(" 42 ")` -> 42 |
| `float` | `float(x)` -> float | int/bool; trimmed string; nil/array/range error | `float(" 2.5 ")` -> 2.5 |
| `type` | `type(x)` -> string | `nil bool int float string array range function builtin` | `type(1.0)` -> `"float"` |
| `assert` | `assert(cond, msg?)` -> nil | falsy -> runtime error `assertion failed` or `assertion failed: <msg>` | `assert(1 == 2, "bad")` -> `assertion failed: bad` |
| `range` | `range(a, b)` -> range | same as `a..b`; two ints required | `len(range(0, 3))` -> 3 |

Builtins are plain globals: aliasable (`let f = len; f("abcd")` -> 4) and shadowable (`let len = 5;`). They use the first N args and ignore extras; too few -> runtime error (`len expects 1 argument`). User `fn`s require exact arity.

Beyond these 10 native builtins, v0.8 ships **175 documented stdlib builtins** (string, array, math, map, encoding, json, crypto, random, io, regex, format, path, time, system, bits, misc, net, text) - 185 callable builtin names in total. `nova doc --json` is the authoritative catalog; the table above covers only the VM-native core.

## 11. Runtime semantics gotchas (all verified)

1. **Int overflow wraps**: `9223372036854775807 + 1` -> `-9223372036854775808`; `*`, `-`, unary `-` wrap too; `i64::MIN / -1` -> `division overflow`; `i64::MIN % -1` -> `0`.
2. **`int / int` truncates toward zero** (`10 / 3` -> 3, `-10 / 3` -> -3, `10 / -3` -> -3); **`%` sign follows the dividend** (`-10 % 3` -> -1, `10 % -3` -> 1). Int `/0` -> `division by zero`; int `%0` -> `modulo by zero`. `%` is numeric since v0.7: any float operand gives the float remainder (`7.5 % 2` -> 1.5, `7 % 2.5` -> 2 as a float), `1.0 % 0.0` -> `NaN`; non-numeric operands -> `cannot mod string and int`.
3. **Float `/ 0` never errors**: `1.0 / 0.0` -> `inf`, `-1.0 / 0.0` -> `-inf`, `0.0 / 0.0` -> `NaN`.
4. **Promotion**: mixed int/float `+ - * /` and comparisons produce float/numeric results; `1 == 1.0` -> `true`, `1 != 1.0` -> `false`.
5. **`+` string rule**: if either side is a string the other side is rendered with display. No other coercion: `"a" * 2`, `"a" - 1`, `1 + [1]`, `true + true` -> runtime errors (`cannot add int and array`, ...).
6. **Equality never errors**: numeric cross-type compares numerically; arrays deep; ranges by bounds; functions/builtins by identity; all other mixed types -> `false` (`1 == "1"` -> `false`, `nil == false` -> `false`).
7. **Ordering errors** on bools, arrays, ranges, nil and mixed types: `cannot compare string and int`, `cannot compare bool and bool`, ...
8. **Float display**: finite integral floats with `|x| < 1e15` print with no decimals (`print(1.0)` -> `1`, `2.0 + 2.0` -> `4`, `str(-0.0)` -> `-0`); otherwise shortest round-trip (`1.5`, `0.1 + 0.2` -> `0.30000000000000004`, `999999999999999.0` -> `999999999999999`, `1000000000000000.0` -> `1000000000000000`), plus `inf`, `-inf`, `NaN`.
9. **Logic**: `!` -> bool; `&&`/`||` short-circuit (`false && (1/0 == 0)` never errors) and yield bool only.
10. **Hoisting/names**: user `fn`s and builtins share globals; a user `fn` overrides a same-named builtin; `let` can overwrite a function name (`later = 5;` then `later()` -> `int is not callable`).
11. **Closures capture by value**: `fn(...) { ... }` inside a function captures enclosing locals by value at creation (v0.5+). Mutable shared state must live in an array/map cell; top-level globals stay late-bound (see sections 19 and 20).
12. **Recursion**: VM frames are heap-allocated; depth 20000 verified (`down(20000)` -> 20000); no TCO.
13. **Evaluation order** is left-to-right (call args, binary operands, array literals); `a[idx()] += 5` calls `idx()` once.
14. `print(print("x"))` prints `x` then `nil` (print returns `nil`).

## 12. Errors & exit codes

- Lex/parse/compile: stderr `error: line N: <msg>`, exit 1. E.g. `error: line 2: expected ';', found identifier 'print'`.
- Runtime: stderr `error: runtime error in <chunk> at line N: <msg>`, exit 1. `<chunk>` is `<main>` or the function whose instruction faulted; a failing `Call` reports the **caller** chunk. E.g. `error: runtime error in g at line 2: division by zero`.
- CLI: `error: cannot read '<path>': ...`; missing operand prints `usage: nova run <file.nova>` (also `check`, `disasm`), exit 1. Full catalog with fixes: `docs/ERRORS.md`.

## 13. CLI (v0.1.0) & REPL

| Command | Behavior / output |
|---|---|
| `nova run <file.nova>` | compile + run; exit 0 / 1. Shorthand: `nova <file.nova>`. |
| `nova check <file.nova>` | compile only: `ok: 1 chunk(s), 0 function(s), 4 instruction(s)` |
| `nova disasm <file.nova>` | dump: `--- chunk 0 '<main>' (arity 0, locals 0) ---` then lines like `0000 GetGlobal(0) ; print` |
| `nova repl` | interactive; banner `Nova 0.1.0 REPL — type :quit to exit` (em-dash), prompt `nova> `, continuation `  ...> ` |
| `nova version` / `--version` / `-V` | `nova 0.1.0` |
| `nova help` / `--help` / `-h` | usage text, exit 0. No arguments -> usage text, exit 1. |

REPL: a bare expression echoes via `print` (a bare `print(...)` call is not double-printed); statements and functions execute; globals/functions persist across inputs; incomplete input (any error containing `unexpected end of input`) keeps buffering; other errors print and clear the buffer; `:quit` / `:exit` end the session. No other meta-commands in v0.1 (`:help` -> `error: line 1: unexpected character ':'`). Each input is compiled from line 1, so REPL errors always say `line 1`.

## 14. Verified micro-examples

`// ->` shows stdout; `|` separates output lines. Every block was run on the reference binary (exit 0, output = annotation).

```nova
// M1 - hello
print("Hello from Nova!");              // -> Hello from Nova!
```
```nova
// M2 - arithmetic & precedence
print(1 + 2 * 3);                       // -> 7
print((1 + 2) * 3);                     // -> 9
print(10 / 3, 10 % 3);                  // -> 3 1
print(1.5 + 2);                         // -> 3.5
```
```nova
// M3 - if / else if / else, while, break, continue
let x = 5;
if x > 10 { print("big"); } else if x > 0 { print("small"); } else { print("non-positive"); }  // -> small
let n = 0;
while n < 5 {
    n += 1;
    if n == 2 { continue; }
    if n == 4 { break; }
    print("n =", n);                    // -> n = 1 | n = 3
}
```
```nova
// M4 - for over range, array, string
for i in 0..3 { print("i", i); }        // -> i 0 | i 1 | i 2
for v in ["a", "b"] { print("v", v); }  // -> v a | v b
for ch in "hi" { print("ch", ch); }     // -> ch h | ch i
```
```nova
// M5 - functions: hoisting, mutual recursion
fn is_even(n) { if n == 0 { return true; } return is_odd(n - 1); }
fn is_odd(n)  { if n == 0 { return false; } return is_even(n - 1); }
print(is_even(10), is_odd(7));          // -> true true
print(sq(6));                           // -> 36   (sq is hoisted: defined below)
fn sq(n) { return n * n; }
```
```nova
// M6 - arrays: reference semantics, negative index, compound index assign
let a = [1, 2, 3];
let b = a;                              // same array (reference)
push(b, 4);
a[0] += 10;
a[-1] = 0;
print(a);                               // -> [11, 2, 3, 0]
print(a == b, len(a), pop(a), a);       // -> true 4 0 [11, 2, 3]
```
```nova
// M7 - strings: char indexing, concat with display, iteration
let s = "hello";
print(s[0], s[-1], len(s));             // -> h o 5
print("n=" + 42 + " ok");               // -> n=42 ok
let out = "";
for ch in "abc" { out = ch + out; }
print(out);                             // -> cba
```
```nova
// M8 - ranges, types
let r = 2..6;
print(r, len(r), r[0], r[-1]);          // -> 2..6 4 2 5
print(len(5..2));                       // -> 0
print(type(1), type(1.0), type("s"), type([]), type(nil), type(print));
// -> int float string array nil builtin
```
```nova
// M9 - numeric quirks: float display, int division, equality, overflow
print(1.0, 2.0 + 2.0, 1.5);             // -> 1 4 1.5
print(7 / 2, 7.0 / 2);                  // -> 3 3.5
print(1 == 1.0, [1, [2]] == [1, [2]]);  // -> true true
let m = 9223372036854775807;
print(m + 1);                           // -> -9223372036854775808
```
```nova
// M10 - assert-based self test
assert(1 + 1 == 2, "math works");
fn add(a, b) { return a + b; }
assert(add(2, 3) == 5);
print("ok");                            // -> ok
```

## 15. v0.2 additions (see `docs/WHATS_NEW_0.2.md`)

Shipped in v0.2.0 (rejected by v0.1): f-string interpolation `f"a {expr} b"` (plain `"..."` stays literal), `**` power, `and` `or` `not`, `elif`, `loop { }`, ternary `c ? a : b`, 32 stdlib builtins at the time (`split`, `join`, `sort`, `sqrt`, ... - 175 documented today, run `nova doc --json` for the full catalog), CLI `fmt` / `test` / `build` / `doc` / `gen-guide`, REPL meta-commands (`:vars`, `:doc`, `:time`, ...).

## 16. v0.5 additions: `match` expressions

`match` is an **expression** (usable in `let`, `return`, arguments; a bare `match ...;` is a statement whose value is discarded). Arms are comma-separated; a trailing comma is allowed.

```nova
let code = 404;
print(match code {
    200 => "ok",
    301 | 302 => "redirect",
    400 | 401 | 403 | 404 => "client error",
    _ => "other"
});                                     // -> client error
```

Rules (each verified):

| Rule | Detail |
|---|---|
| Scrutinee | Evaluated **once**, then tested against patterns in arm order. |
| Patterns | Ordinary **expressions**, compared with `==` (deep for arrays/maps, numeric cross-type: `1` matches `1.0`). `a \| b` is an or-pattern. `_` is the wildcard. |
| No binding | A name in a pattern is an existing variable, not a capture; guards cannot bind either: `match 5 { n if n > 3 => ... }` -> `undefined variable 'n'`. |
| Guards | `pat if cond => body`; `cond` runs only after `pat` matched; false -> **next arm**. |
| Ranges | No range patterns: `match 3 { 1..5 => ... }` compares an int to a Range value and never matches. Use `_ if n >= 1 && n < 5` (or `and`). |
| Arm bodies | Expressions only - no `let`, assignment or `return`. `{ ... }` in an arm is a **map literal**, not a block: `_ => { print("x"); 1 }` is a parse error. |
| Exhaustiveness | Not checked. Without `_` an unmatched value aborts: `assertion failed: no matching arm in match` at the `match` line. `match x { }` always fails. |
| Unreachable arms | Allowed silently: an earlier `_` arm wins over later arms. |

```nova
fn sign(n) {
    return match n { _ if n < 0 => "negative", 0 => "zero", _ => "positive" };
}
print(sign(-4), sign(0), sign(9));      // -> negative zero positive
```

```nova
print(1 + match 2 { 2 => 10, _ => 0 }); // -> 11
print(match 9 { 1 => "one" });          // -> error: runtime error in <main> at line 2: assertion failed: no matching arm in match
```

`match` compiles to `Eq` + jumps (scrutinee stored in a temp local). `nova cc` rejects it: `cc: match expressions are not supported by the C backend yet`. `nova fmt` formats it.

## 17. v0.5 additions: `import` statements

`import "path.nova";` inlines another source file **before compilation** (string literal path + `;`). v0.8 adds two scoped forms: `import "path.nova" as ns;` binds a map `ns` of the file's top-level definitions, and `import { greet, add as plus } from "path.nova";` binds only the listed names. In both scoped forms nothing leaks unprefixed.

```nova
// lib/util.nova
let libname = "util";
fn twice(n) { return n * 2; }
```

```nova
// lib/helper.nova
import "util.nova";
fn quad(n) { return twice(twice(n)); }
```

```nova
// main.nova
import "lib/helper.nova";
import "lib/util.nova";
print(twice(3), quad(2), libname);      // -> 6 8 util
```

| Rule | Detail |
|---|---|
| Path base | Relative to the **importing file's directory**, never the CWD. |
| Once-only | Each canonical path inlines at most once per program (`counter.nova` == `./counter.nova`); duplicate imports are silently skipped. |
| Cycles | Terminate. A back-edge to a file already inlined is skipped, so an ordinary cycle runs each file's top level once (`main` -> a -> b -> a prints b, a). The entry file is the exception: it is not pre-seeded, so a module importing the entry file re-inlines its top level (see Edge case). Keep module top level side-effect free. |
| Order | Textual inlining at the import site: top-level `let`/`print` run in inline order (a later inlined `let` can overwrite an earlier global); `fn`s are hoisted as usual. |
| Placement | Top-level statements only. `import` inside a `fn` or `if` block -> `import must be expanded before compilation`. |
| REPL | Expanded relative to the **CWD** (the REPL has no file context): all three forms work, e.g. `import "lib.nova" as ns;` then `ns.fn(...)`. |
| Errors | Missing file: `line 1: cannot import 'nope.nova': The system cannot find the file specified. (os error 2)`. Errors inside an imported file are wrapped: `line 1: in import 'bad.nova': line 1: unexpected token Semi`. |
| Edge case | The entry file itself is not pre-seeded in the once-only set: a module importing the entry file can inline its top-level code a second time. |

Works with `nova run/check/build`; `nova cc` expands imports and (v0.8) compiles `match`, closures and `try`/`catch`. Imports cannot be dynamic (`import name;` -> `expected a string path after 'import', found Ident("name")`). A selective import of a name the file does not define: `line 1: 'lib.nova' has no top-level definition 'missing'`.

## 18. What to prefer (LLM codegen heuristics)

- **Prefer `match` over long `if`/`elif` chains** when dispatching on the literal values of one expression: it evaluates the scrutinee once and reads as a table.
  ```nova
  fn kind(n) {
      if n == 0 { return "zero"; }
      elif n == 1 { return "one"; }
      else { return "many"; }
  }
  fn kind2(n) {
      return match n { 0 => "zero", 1 => "one", _ => "many" };
  }
  print(kind(0), kind2(0), kind(5), kind2(5));   // -> zero zero many many
  ```
- **Always include `_`** unless the patterns provably cover every value; otherwise a surprise input aborts the program.
- **Use `if`/`elif` when you need to name the value or bind it.** Since match patterns cannot bind, `match n { x if x > 10 => ... }` is a bug (`x` must already exist). Guards can only read outer names.
- **Range patterns are fine since v0.8.** `match n { 1..5 => ... }` tests membership (`..` end-exclusive, `..=` end-inclusive, int or float scrutinee); bounds are expressions evaluated in the enclosing scope. Before v0.8 they compared a Range value and never matched.
- **Do not use block bodies in arms.** `_ => { ... }` is a map literal. If you need statements, use `if`/`elif` or a helper `fn`.
- **Prefer `import` for multi-file programs**, with all imports at the top of the entry file. Use `import "m.nova" as m;` or `import { name } from "m.nova";` to keep names scoped; plain imports share one global namespace, so prefix names to avoid collisions.
- **Imports in the REPL** resolve relative to the CWD. `match`, closures and `try`/`catch` are fine when targeting `nova cc` (v0.8), but destructuring `let` and builtins outside the C prelude set are not.
- Prefer `match type(v) { ... }` for type dispatch and `_ if ...` guards for numeric buckets.


## 19. v0.5 exceptions (try / catch / throw)

- `throw expr;` raises an error carrying the message `str(expr)`.
- `try { ... } catch e { ... }` runs the block; if anything inside raises, `e` is bound to the message string and the catch block runs.
- Runtime errors (division by zero, failed `assert`, bad index, unknown variable, ...) are catchable exactly like `throw`.
- `return`, `break` and `continue` inside `try` work and clean up the handler.
- An uncaught error aborts with `error: runtime error in <chunk> at line N: ...` and exit code 1.
- Rethrow from a catch with `throw e;`.

```
fn checked_div(a, b) {
    try {
        return a / b;
    } catch e {
        return f"error: {e}";
    }
}
print(checked_div(10, 2));  // 5
print(checked_div(1, 0));   // error: division by zero
```

Heuristics:
- return a result value for expected failures; reserve `throw` for exceptional paths.
- wrap only the statements that can fail.
- the caught value is the plain message string, not an object.

## 20. v0.6 additions: structs (records)

`struct Name { field, field = default };` declares a **record**. A struct declaration is a hoisted constructor function; calling it returns an ordinary **map**. There are no classes, methods, inheritance or type identity - `p == {"x": 1, "y": 2}` is `true`.

```nova
struct Point { x, y };
let p = Point(1, 2);
p.x += 10;
print(p, p == {"x": 11, "y": 2});      // -> {"x": 11, "y": 2} true

struct Config { host = "localhost", port = 8080 };
print(Config(nil, 443));              // -> {"host": localhost, "port": 443}
print(Config("example.com", nil));    // -> {"host": example.com, "port": 8080}

struct Span { start = 0, end = start + 1 };
print(Span(nil, nil), Span(5, nil));   // -> {"start": 0, "end": 1} {"start": 5, "end": 6}

struct Empty {};
print(Empty(), len(Empty()));         // -> {} 0

let mk = Point;                      // the constructor is a first-class function
print(mk(7, 8).y);                    // -> 8

let pts = [Point(1, 2), Point(3, 4)];
print(pts[1].x, map(pts, fn(pt) { pt.y; }));   // -> 3 [2, 4]
```

| Rule | Detail |
|---|---|
| Field sugar | `p.x` is exactly `p["x"]`: read, write (`p.x = 1`), compound assign (`p.x += 1`) and chained access (`r.origin.x`) all work because the record is a map. |
| Defaults | A field declared `= value` uses it when the argument is `nil` (functions have fixed arity - pass `nil`). Defaults can reference earlier fields (`end = start + 1`). |
| Hoisting | Constructors are hoisted like `fn`: usable before the declaration, and declared structs inside functions are hoisted too. |
| Arity | Exact: `Point(1)` -> `function 'Point' expects 2 argument(s), got 1`. |
| Missing field | Reading an unset field is a runtime error `key not found: z` (catchable); use `get(p, "z", default)` for optional fields. |
| Identity | No nominal typing: any map with the right keys "is" the struct; `type(p)` is `"map"`. |
| Nested | Structs hold structs, live in arrays/maps, and are passed/captured like any map (reference semantics). |

## 21. v0.6 additions: format builtins

12 formatting builtins (`src/builtins_fmtx.rs`), part of the 175 documented catalog. All take and return strings except the numeric ones.

| Builtin | Signature | Semantics | Example -> result |
|---|---|---|---|
| `format` | `format(template, ...args)` | fills `{}` in order with the display form of each arg; `{{`/`}}` are literal braces; placeholder count must equal value count | `format("{} + {} = {}", 1, 2, 3)` -> `1 + 2 = 3` |
| `pad_center` | `pad_center(s, width, fill)` | centers `s` in `width` chars, padding with `fill` (repeated/truncated); unchanged if already wide enough | `pad_center("hi", 6, "-")` -> `--hi--` |
| `commafy` | `commafy(n)` | groups the integer part in threes; a float keeps its fraction | `commafy(1234567)` -> `1,234,567` |
| `bytes` | `bytes(n)` | human size, 1024-based up to EB; below 1 KB -> `N B` | `bytes(1536)` -> `1.5 KB` |
| `plural` | `plural(n, word)` | count + English plural: 1 and -1 singular; -s/-es, consonant+y -> -ies | `plural(2, "item")` -> `2 items` |
| `title_case` | `title_case(s)` | first letter of each whitespace word up, rest down | `title_case("hello wORLD")` -> `Hello World` |
| `snake_case` | `snake_case(s)` | lower words joined with `_`, splits separators and camel/acronym boundaries | `snake_case("HTTPServer")` -> `http_server` |
| `camel_case` | `camel_case(s)` | lower camel: first word lower, later words capitalized | `camel_case("hello world")` -> `helloWorld` |
| `kebab_case` | `kebab_case(s)` | lower words joined with `-` | `kebab_case("Hello World")` -> `hello-world` |
| `wrap` | `wrap(s, width)` | word-wraps to `width` per line; keeps existing newlines, collapses whitespace, never breaks a word longer than width | `wrap("the quick brown fox", 10)` -> multi-line |
| `indent` | `indent(s, n)` | prefixes every non-empty line with `n` spaces; empty lines untouched | `indent("a\nb", 2)` -> `  a\n  b` |
| `center_block` | `center_block(s, width)` | left-pads each non-empty line to center it in `width`; longer lines unchanged | `center_block("a\nbb", 6)` -> `  a\n  bb` |

```nova
print(format("{} + {} = {}", 1, 2, 3));      // 1 + 2 = 3
print(format("[{{id}}] {}", 7));             // [{id}] 7
print(commafy(1234.5678));                   // 1,234.5678
print(bytes(999), bytes(1073741824));        // 999 B 1.0 GB
print(plural(-1, "item"), plural(21, "berry"));   // -1 item 21 berries
print(wrap("the quick brown fox jumps", 10));
// the quick
// brown fox
// jumps
```

Errors: wrong value count (`format: 2 placeholder(s) but 1 value(s)`), dangling `{` (`format: unterminated placeholder at end of template`), stray `}` (`format: unmatched '}' at char 0 (use }} for a literal brace)`).

## 22. v0.7 additions: bitwise, float `%`, exponent literals, `const`, labeled loops, destructuring, new builtins

### Bitwise operators (int only)

`&` `|` `^` `<<` `>>` and unary `~`, C-like precedence (`==` > `&` > `^` > `|` > `&&` > `||`; shifts between `+` and comparisons; `~` with unary `-`/`!`).

```nova
print(6 & 3, 6 | 3, 6 ^ 3);      // 2 7 5
print(1 << 4, 256 >> 3, ~5);     // 16 32 -6
print(1 + 2 << 3, 8 >> 1 + 1);    // 24 2
print(1 | 2 & 3, 1 ^ 2 & 3);      // 3 3
print(5 & ~3, -8 >> 1);          // 4 -4
print(1 << 64, 1 << -1);         // 1 -9223372036854775808
```

- Non-int operands are runtime errors: `cannot apply '&' to float and int`, `cannot apply '~' to float`, `cannot apply '|' to bool and bool`.
- `~` is bitwise NOT (`~5` -> -6); `!` / `not` stay logical (`!5` -> false).
- `>>` is arithmetic (sign-propagating); shift counts are taken mod 64; no bitwise compound assignment exists.

### Float `%` and exponent literals

```nova
print(7.5 % 2.0, 5 % 2);         // 1.5 1
print(1e3, 1.5e2, 2e-2);         // 1000 150 0.02
print(type(1e3), type(7 % 2.5)); // float float
```

`%` is numeric: int `%` int stays int, any float operand gives the f64 remainder. `1e3` / `1E3` / `1e+3` / `2e-2` are FLOAT literals (exponent needs digits; `1e` is `1` + ident `e`).

### `const`

`const NAME = expr;` - reassignment (including `+=`) is a compile error: `line N: cannot assign to constant 'NAME'`. Duplicate declarations keep the last value; `const` does not destructure.

### Labeled loops

`'name: while|for|loop ... { }` with `break 'name;` / `continue 'name;`. Unknown label -> compile error `no enclosing loop labeled 'name' for 'break'`.

```nova
let found = -1;
'outer: for i in 0..5 {
    for j in 0..5 {
        if i * j == 6 { found = i * 10 + j; break 'outer; }
    }
}
print(found);                   // 23
```

### Destructuring `let`

`let [a, b] = array_expr;` and `let {x, y} = map_expr;` - v0.8 patterns nest to any depth, arrays and maps mixed (`let [a, [b, c]] = v;`, `let {x, y: {z}} = v;`; map entry `key` or `key: pattern`). Extra elements/keys are ignored; mismatches are runtime errors: `cannot destructure array of length 1 into 2 element(s)`, `key not found: x`, `cannot destructure string as array`, `cannot destructure array as map`, `cannot destructure int as array`.

### New builtin categories (156 total at the time, was 124 - now 175, see section 23)

| Category | Builtins |
|---|---|
| path (6) | `path_join basename dirname extension path_normalize path_absolute` |
| time (5) | `now_ms date_parts time_format days_in_month is_leap` |
| system (10) | `platform arch cpu_count sleep_ms env_all hostname username home_dir exe_path pid` |
| bits (11) | `popcount clz ctz bit_length rotl rotr bit_get bit_set bit_clear swap_bytes reverse_bits` |

```nova
print(path_join("docs", "a.md"));     // docs\a.md
print(basename("C:/x/y/z.txt"));      // z.txt
print(extension("z.txt"));            // txt
print(days_in_month(2024, 2));         // 29
print(time_format(0, "%Y-%m-%d"));     // 1970-01-01
print(platform(), arch());            // windows x86_64
print(popcount(255), rotl(1, 4));      // 8 16
print(bit_get(5, 0), bit_set(0, 3, true), bit_clear(15, 3));   // true 8 7
```

### Tooling

- `nova doc --html [-o file]` / `nova gen-guide --html [-o file]`: HTML output to stdout or a file.
- `nova test` flags: `--filter <substr>`, `--list`, `--fail-fast` - quoted inside the target: `nova test "tests_nova --filter struct --list"`; `--json` may be passed separately.
- REPL `:complete [prefix]` lists sorted completion candidates.
- Engine API in `src/lib.rs`: `compile`, `run`, and `Engine::{new, eval, get, vm, call, get_global, globals, functions, eval_file, reset}` for embedding with persistent state.
- LSP v3: references, prepareRename/rename, quick fixes from diagnostics, semantic tokens, workspace symbols.

### Hardening

Parser nesting cap 320 (`nesting too deep (max 320)`), display/equality depth cap 100 (deeper values print `...`), iterative Drop (deep values free without stack overflow).

## 23. v0.8 additions: scoped imports, nested destructuring, range patterns, new builtins, C backend, REPL

### Imports: three forms

```nova
import "lib.nova";                              // plain: inline (unchanged)
import "lib.nova" as ns;                         // namespace map
import { greet, add as plus } from "lib.nova";   // selective (+ alias)
print(ns.greet("ada"), plus(1, 2));              // hi ada 3
```

- `ns` is a plain map of the file's top-level definitions: `type(ns)` is `map`, `ns.greet(x)` is sugar for `ns["greet"](x)`, `keys(ns)` works. Nothing leaks unprefixed - a bare `greet(...)` is a runtime `undefined variable 'greet'` error.
- Selective imports bind only the listed names (aliased with `as`), same no-leak rule. A name missing from the file is a compile error: `line 1: 'lib.nova' has no top-level definition 'missing'`. Empty braces are legal; trailing comma allowed.
- Plain imports are unchanged: textual inlining at the import site, once per canonical file, resolved relative to the importing file.

### Nested destructuring

```nova
let [a, [b, c]] = [1, [2, 3]];
let {x, y: {z}} = {"x": 10, "y": {"z": 20}};
let [p, {q: [r, s]}] = [7, {"q": [8, 9]}];
print(a, b, c, x, z, p, r, s);   // 1 2 3 10 20 7 8 9
```

A map entry is `key` (binds the same name) or `key: pattern`. Patterns nest to any depth, arrays and maps mixed, only after `let`. Shape mismatches keep the flat-pattern error family (`cannot destructure int as array`, `... as map`, `cannot destructure array of length 1 into 2 element(s)`, `key not found: x`).

### Ranges: fmt fidelity and range patterns

```nova
let r = 1..=5;
print(r, len(r), r[4]);                         // 1..6 5 5
for i in 0..=2 { print(i); }                    // 0 1 2
print(match 4 { 1..5 => "in", _ => "out" });    // in
print(match 5 { 1..5 => "in", _ => "out" });    // out
print(match 5 { 5..=7 => "in", _ => "out" });   // in
```

- `nova fmt` keeps `..=` exactly as written; the runtime value is still `a..(b + 1)` (no inclusive flag), so `1..=5` displays as `1..6` while `len` is 5.
- Range patterns now test membership instead of comparing a Range value: `..` is end-exclusive, `..=` end-inclusive, int and float scrutinees work, and bounds are expressions evaluated in the enclosing scope (`let lo = 10; match 15 { lo..20 => ... }` matches). Precedence trap: `==` binds tighter than `..`, so `a == 1..=5` is `(a == 1)..=5`.

### New builtins (175 documented, was 156)

| Category | New builtins |
|---|---|
| net (9) | `tcp_connect tcp_send tcp_recv tcp_close tcp_shutdown http_get dns_lookup local_ip set_timeout` |
| text (9) | `csv_parse csv_format format_float parse_float hex_dump levenshtein slugify truncate_words percent` |
| misc (+1) | `uuid4` |

```nova
print(csv_parse("a,b\n1,2"));             // [[a, b], [1, 2]]
let out = csv_format([["a", "b"], [1, 2]]);
print(out);                              // a,b
                                         // 1,2
print(slugify("Hello, World! 42"));       // hello-world-42
print(levenshtein("kitten", "sitting"));  // 3
print(percent(1, 4), format_float(3.14159, 2));   // 25% 3.14
print(parse_float("2.5") + 1.0);          // 3.5
print(truncate_words("the quick brown fox jumps", 3));  // the quick brown...
print(hex_dump("AB"));                   // 00000000  41 42 ... |AB|
print(len(uuid4()));                     // 36
```

All net builtins are `NOVA_SANDBOX`-gated: with the env var set, every call raises `<name>: net: disabled by NOVA_SANDBOX`. `dns_lookup("localhost")` returns loopback addresses; `local_ip()` is machine-specific.

### C backend (`nova cc`)

- Now compiles `match`, closures, `try`/`catch`/`throw`, map literals and ranges.
- Remaining gaps: destructuring `let` is rejected (`cc: destructuring lets are not supported by the C backend yet`); builtins beyond the C prelude set (ids 0-47) build but fail at runtime in the exe (`undefined variable 'pad_left'`) - e.g. `pad_left`, `format`, `json_*`, `re_*`.
- `..=` in `cc` behaves as an exclusive range (`for i in 0..=2` iterates 0 1 2).

### REPL

On a TTY: full line editor - Tab completion, persisted history (`~/.nova_history`), cursor keys, Ctrl-C (discard line), Ctrl-D (exit). Piped stdin falls back to plain line reading with no prompt.

