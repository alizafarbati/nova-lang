# Nova v0.5.0 — What's New

v0.5 is a superset of v0.4. Everything in `WHATS_NEW_0.4.md` still works.

Two language features landed in v0.5:

1. **`match` expressions** — value dispatch with or-patterns, guards and a wildcard arm.
2. **`import` statements** — split a program across files, expanded before compilation.

Both were verified against `target\release\nova.exe` on 2026-12-23. Each sample below is an
actual program and its actual output (or actual error).

> Build note: this build still reports `nova 0.4.0` (`Cargo.toml` has not been bumped yet),
> but the `match`/`import` features are compiled in.

## 1. Match expressions

`match` is an **expression**: it produces a value, so it works in `let`, in `return`, as a
function argument, and as an expression statement (value discarded).

Syntax:

```
match <scrutinee> {
    <pattern> [| <pattern> ...] [if <guard>] => <expression>,
    ...
    _ => <expression>
}
```

```nova
let x = 2;
let name = match x {
    1 => "one",
    2 => "two",
    3 => "three",
    _ => "many"
};
print(name);
print(match 99 { 1 => "one", _ => "other" });
```

```
two
other
```

### Or-patterns and guards

```nova
print(match 7 { 1 | 2 | 7 => "hit", _ => "miss" });
print(match "b" { "a" | "b" => "ab", _ => "other" });
```

```
hit
ab
```

```nova
let limit = 10;
let n = 17;
print(match n { _ if n > limit => "big", _ => "small" });
print(match 3 { 1 => "one", _ if 3 > 2 => "guarded", _ => "fallback" });
print(match 3 { _ if 3 > 5 => "never", _ => "fallback" });
```

```
big
guarded
fallback
```

A guard is evaluated only after one of its arm's patterns matched, and a failed guard falls
through to the **next arm** (not the next pattern of the same arm).

### Match is an expression

```nova
print(1 + match 2 { 2 => 10, _ => 0 });
let v = match 1.0 { 1 => "int-pattern-hits-float", _ => "no" };
print(v);
print(match 1 { 1.0 => "float-pattern-hits-int", _ => "no" });
```

```
11
int-pattern-hits-float
float-pattern-hits-int
```

Patterns compare with `==`, so numeric cross-type equality applies (`1` matches `1.0` and
vice versa), arrays and maps compare deep, and `nil`/`true`/`false`/strings compare by value.

### Typical uses

Dispatch on `type(x)`:

```nova
fn describe(v) {
    return match type(v) {
        "int" => "integer " + str(v),
        "float" => "float " + str(v),
        "string" => "string of len " + str(len(v)),
        "array" => "array of " + str(len(v)),
        "map" => "map with " + str(len(keys(v))) + " keys",
        "nil" => "nil",
        _ => "other: " + type(v)
    };
}
print(describe(42));
print(describe(3.5));
print(describe("hi"));
print(describe([1, 2]));
print(describe({"a": 1}));
print(describe(nil));
print(describe(true));
```

```
integer 42
float 3.5
string of len 2
array of 2
map with 1 keys
nil
other: bool
```

Nested match inside a function:

```nova
fn classify(n) {
    return match n {
        0 => "zero",
        1 | 2 | 3 => "small",
        _ => match n % 2 { 0 => "even", _ => "odd" }
    };
}
for n in [0, 2, 4, 7] { print(n, classify(n)); }
```

```
0 zero
2 small
4 even
7 odd
```

### Semantics notes (all verified)

- **The scrutinee is evaluated once**, then compared against each pattern in order.
- **Patterns are ordinary expressions**, evaluated top-to-bottom until one matches. They can
  be literals, variables, calls, ranges, maps, arrays… with normal evaluation side effects:

  ```nova
  let a = 2;
  print(match 2 { a => "var-match", _ => "no" });
  print(match 3 { a => "var-match", _ => "no" });
  ```

  ```
  var-match
  no
  ```

  ```nova
  fn p(x) { print("pat", x); return x; }
  print(match 2 { p(1) => "one", p(2) => "two", _ => "other" });
  ```

  ```
  pat 1
  pat 2
  two
  ```

- **No binding.** A name in a pattern is just a variable reference; there is no capture and
  guards cannot bind either:

  ```nova
  print(match 5 { n if n > 3 => "big", _ => "small" });
  ```

  ```
  error: runtime error in <main> at line 1: undefined variable 'n' (did you mean 'ln'?)
  ```

- **`_` is the wildcard** and matches anything without testing. It does not bind a value.
  A wildcard arm placed before other arms makes those arms unreachable (no warning).
- **Arm bodies are expressions only** (no `let`, assignment or `return` statements):

  ```nova
  fn f() { return match 1 { 1 => return 2, _ => 0 }; }
  print(f());
  ```

  ```
  error: line 1: unexpected token Return
  ```

- **`{ }` in an arm body is a map literal, not a block**:

  ```nova
  print(match 1 { 1 => { print("block?"); 42 }, _ => 0 });
  ```

  ```
  error: line 1: expected ':', found Semi
  ```

  ```nova
  print(match 1 { 1 => {"k": 1}, _ => {} });
  ```

  ```
  {"k": 1}
  ```

- **No exhaustiveness checking.** Without a `_` arm (or sufficient patterns) an unmatched
  value is a runtime error that aborts the run:

  ```nova
  print(match 9 { 1 => "one" });
  ```

  ```
  error: runtime error in <main> at line 1: assertion failed: no matching arm in match
  ```

  The error is reported at the line of the `match`, not of the arm. An empty `match x { }`
  is accepted by the parser and always fails at runtime.

- **No range patterns.** A range pattern is just a `Range` value compared with `==`, so it
  never matches an `int`. Use guards for numeric intervals:

  ```nova
  print(match 3 { 1..5 => "in-range", _ => "other" });
  print(match 1..5 { 1..5 => "range-eq", _ => "other" });
  ```

  ```
  other
  range-eq
  ```

  ```nova
  fn bucket(n) {
      return match n { _ if n < 10 => "small", _ if n < 100 => "medium", _ => "large" };
  }
  print(bucket(5), bucket(50), bucket(500));
  ```

  ```
  small medium large
  ```

- **No duplicate-arm detection.** Overlapping patterns are allowed; the first matching arm
  wins. Missing commas between arms are a parse error (`expected '}', found ...`).

- **`match` and `import` are now reserved keywords**: `let match = 1;` fails with
  `error: line 1: expected identifier, found Match`.

## 2. Import statements

```nova
import "lib/helper.nova";
```

- `import` takes a **string literal** path followed by `;`. A computed path is a parse error:
  `error: line 2: expected a string path after 'import', found Ident("name")`.
- Imports are **expanded before compilation**: the imported file's statements are inlined at
  the import site. There are no namespaces, no `as` aliases, and no export lists.

Multi-file example (three files):

`lib/util.nova`

```nova
let libname = "util";
fn twice(n) { return n * 2; }
```

`lib/helper.nova`

```nova
import "util.nova";
fn quad(n) { return twice(twice(n)); }
```

`main.nova`

```nova
import "lib/helper.nova";
import "lib/util.nova";
print(twice(3), quad(2), libname);
```

```
$ nova run main.nova
6 8 util
```

- **Relative to the importing file**, not the working directory: `helper.nova` imports
  `util.nova` from its own folder. Running `main.nova` from any CWD gives the same result.
- **Once-only**: each file is inlined at most once per program. Here `util.nova` arrives via
  `helper.nova` and is silently skipped by the second import. Paths are canonicalized first,
  so `counter.nova` and `./counter.nova` count as one file.
- **Cycle-safe**: `a.nova` imports `b.nova` which imports `a.nova`; the back-edge is skipped
  and execution terminates.
- **Textual inlining at the import site**: top-level statements (including `let` and `print`)
  run in inline order, so a later inlined `let` can overwrite an earlier global of the same
  name. Functions are hoisted as usual, so imports order does not matter for `fn` names.

Once-only proof (`counter.nova` prints when loaded):

```nova
// counter.nova
print("loading counter");
let counter_val = 1;
```

```nova
// main_once.nova
import "counter.nova";
import "counter.nova";
import "./counter.nova";
print("done", counter_val);
```

```
loading counter
done 1
```

Cycle proof:

```nova
// a.nova
import "b.nova";
fn a_fn() { return "a"; }
print("a body", b_fn());
```

```nova
// b.nova
import "a.nova";
fn b_fn() { return "b"; }
print("b body");
```

```nova
// main_cycle.nova
import "a.nova";
print("main", a_fn(), b_fn());
```

```
b body
a body b
main a b
```

### Limitations and errors

- **Top-level only.** `import` inside a function or an `if` block is not expanded and fails at
  compile time:

  ```nova
  fn f() {
      import "counter.nova";
  }
  f();
  ```

  ```
  error: line 2: import must be expanded before compilation
  ```

- **Not supported in the REPL** (the REPL does not run the module expansion step):
  `import "counter.nova";` typed into `nova repl` gives the same
  `import must be expanded before compilation` error.
- **Missing file** aborts with the OS error:
  `error: line 1: cannot import 'nope.nova': The system cannot find the file specified. (os error 2)`
- **Errors inside an imported file are wrapped** with the import location:
  `error: line 1: in import 'bad.nova': line 1: unexpected token Semi`.
- **No include guard for the entry file**: the file you run is not pre-seeded in the once-only
  set, so a module that imports the entry file can inline its top-level code a second time
  (`self.nova` containing `import "self.nova"; print("hello");` prints `hello` twice).
- **No import of `.novac` bytecode** (imports parse source text) and no conditional imports.
- `nova check` and `nova build` work with imports; `nova cc` expands imports too, but see the
  `match` limitation below.

## 3. C backend

`nova cc` rejects `match` expressions:

```
error: cc: match expressions are not supported by the C backend yet
```

`import` statements are expanded before C codegen, so they are fine as long as the imported
code does not use `match`. Map literals and closures are also still rejected by `cc`.

## 4. Exceptions

`throw expr;` raises an error; `try { ... } catch e { ... }` catches it and binds `e` to the
error message. Runtime errors (division by zero, failed `assert`, bad index, ...) are
catchable the same way, handlers are cleaned up on `return`/`break`/`continue` inside `try`,
and an uncaught error still aborts the program.

```
try {
    throw "boom";
} catch e {
    print(f"caught: {e}");
}
// prints: caught: boom
```

Everything else from the spec's v0.5 notes (`loop`, `for i, x`, `elif`, `..=`, `%=`, `**=`,
ternary, `**`, `and`/`or`/`not`) shipped earlier and is unchanged.

## 5. Builtins

The builtin total did not change in v0.5: `nova doc --json` lists **112 documented builtins**
(plus the 10 VM-native `print len push pop str int float type assert range`, which are not in
the catalog).

## 6. Upgrade notes from 0.4

- One breaking change: `match` and `import` are now reserved words. Any v0.4 program that
  used either as an identifier (`let match = ...;`, `fn import() ...`) must rename it.
- No other syntax or runtime changes: every v0.4 program that compiles today still
  behaves identically.
- `nova fmt` knows how to format `match` and `import`.
- The `.novac` binary format is unchanged (version 2, CRC32); the v0.5 language additions
  do not require rebuilding existing bytecode files.
