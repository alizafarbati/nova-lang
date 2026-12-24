# Nova v0.2.0 — What's New (shipped 2026-12-17)

v0.2 is a superset of v0.1. Everything in `LLM_GUIDE.md` still works. This file is the authoritative
list of additions and the one syntax difference vs `docs/V02_PLAN.md`.

## 1. Syntax additions

### 1.1 F-string interpolation — `f"..."`

```nova
let name = "nova";
let n = 3;
print(f"hello {name}, n+1 = {n + 1}, list = {[1, 2]}");
// hello nova, n+1 = 4, list = [1, 2]
```

- Interpolation is **opt-in** via the `f` prefix (Python-style). Plain strings `"a {b} c"` are literal —
  JSON, HTML, CSS and brainfuck strings stay safe without escaping.
- `{expr}` inside `f"..."` is lexed as a Nova expression and compiled to a left-assoc `+` chain seeded
  with `""` (same rendering rule as `"x" + expr`, i.e. `display()`).
- Braces inside `{...}` are depth-balanced and quoted strings inside the expression are tracked, so
  `f"len={len("ab")}"` and nested f-strings `f"outer {f"inner {x}"}"` work.
- `\{` and `\}` escape literal braces in any string: `f"literal \{x\} and {x}"` → `literal {x} and 10`.
- Errors: `line N: unterminated interpolation`, `line N: empty interpolation '{}'`,
  `line N: in interpolation: <inner error>`.

### 1.2 Power operator `**`

- Right-associative, binds tighter than unary minus: `2 ** 10` → `1024`, `2 ** 3 ** 2` → `512`,
  `-2 ** 2` → `-4`, `2.5 ** 2` → `6.25`.
- Compiles to a `pow(a, b)` call: int^int(≥0) stays int (`wrapping_pow`), otherwise float (`powf`).

### 1.3 Ternary `cond ? a : b`

- Lowest precedence, right-associative chains: `0 ? "a" : 1 ? "b" : "c"` → `"b"`.
- Value semantics (both branches are expressions).

### 1.4 `elif`, `loop`, word operators

- `if c { } elif d { } else { }` — same as `else if`.
- `loop { ... }` — infinite loop (desugars to `while true`; exit with `break`).
- `and` / `or` / `not` — aliases of `&&` / `||` / `!` (lexed to the same tokens; short-circuit intact).

### 1.5 BOM tolerance

A leading UTF-8 BOM in source files is skipped.

## 2. Standard library — 32 new builtins (ids 10..41)

Core 10 remain: `print len push pop str int float type assert range`.

| Category | Builtins |
|---|---|
| string (16) | `split(s, sep) join(arr, sep) upper(s) lower(s) trim(s) replace(s, from, to) contains(hay, needle) starts_with(s, prefix) ends_with(s, suffix) index_of(hay, needle) substr(s, start, len?) chars(s) ord(s) chr(n) repeat(s, n) lines(s)` |
| array (5) | `slice(x, start, end?) sort(arr) reverse(x) sum(arr) find(arr, value)` |
| math (8) | `abs(x) min(x, y)\|min(arr) max(x, y)\|max(arr) floor(x) ceil(x) round(x) sqrt(x) pow(a, b)` |
| misc (3) | `time_ms() eprint(x) env(name)` |

`nova doc --json` prints the authoritative catalog: `{name, signature, description, category}`.

## 3. Toolchain

| Command | What it does |
|---|---|
| `nova build <file.nova> [-o out.novac]` | Compile to validated `.novac` bytecode (magic `NOVB`, full validation on decode) |
| `nova run <file.novac>` | Execute bytecode directly |
| `nova disasm <file.novac>` | Disassemble bytecode file |
| `nova fmt [--check] <file>` | Canonical 4-space formatter (idempotent, AST-preserving; f-strings format as `+` chains) |
| `nova test [dir\|file] [--json]` | Run `*_test.nova` files (text or single-line JSON report) |
| `nova doc [--json]` | Builtin docs (markdown guide / JSON catalog) |
| `nova gen-guide` | Regenerate builtin guide markdown |
| `NOVA_NO_OPT=1` env | Disable the optimizer pass (differential testing) |

## 4. Optimizer (`src/optimizer.rs`)

Runs automatically before execution: constant folding with VM-exact semantics, peepholes
(`Const;Pop`, `GetLocal(s);SetLocal(s)`, `Not;JumpIfFalse` → `JumpIfTrue`, jump-to-next removal),
jump threading, unreachable-code pruning with index remap; ≤10-round fixpoint; idempotent.

## 5. VM + Value (`src/value.rs`, `src/vm.rs`)

- 16-byte tagged `Value` with manual reference counting; full-range `i64` ints.
- Shared locals stack, zero-allocation user-function calls, slice-based native builtin dispatch,
  allocation-free global reads, inline int fast paths.
- Unknown-variable errors include a Levenshtein suggestion: `undefined variable 'lenght' (did you mean 'length'?)`.
- Measured vs v0.1.0 (median ms, 3 runs, identical outputs): **3.0x–9.8x faster**
  (fib 7.97x, nested 9.77x, arrays 7.22x, collatz 6.82x, primes 6.70x, loop 6.01x, strings 3.02x).

## 6. REPL v2 (`src/repl.rs`)

- Persistent globals + functions; expression echo (bare `print(...)` is a statement, no duplicate output);
  multiline buffering on `unexpected end of input`.
- Meta-commands: `:help :quit :exit :vars :funcs :type :doc :time :ast :disasm :reset :load`.
- Non-TTY stdin gets clean, prompt-free output (pipe-friendly); TTY gets colored prompt + history
  (`%USERPROFILE%\.nova_history`).

## 7. Examples & bench

- 15 new examples (quicksort, mergesort, sieve, binary_search, matrix, ackermann, mandelbrot, life,
  rpn, bf, wordcount, gcd_lcm, hanoi, bst, pascals) with golden outputs in `examples/expected/` and
  `examples/run_all.ps1`.
- `bench/*.nova` + `scripts/bench.ps1` (baseline vs candidate, median ms, speedup, output check).

## 8. Delta vs `docs/V02_PLAN.md`

`V02_PLAN.md` describes the target contract as planned before implementation. One deliberate change
landed: string interpolation requires the `f` prefix (`f"a {x}"`), NOT implicit interpolation in plain
strings. This keeps literal braces in JSON/HTML/embedded-language strings safe by default.
