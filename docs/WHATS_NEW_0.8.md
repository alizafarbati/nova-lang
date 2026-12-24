# What's new in Nova 0.8

Nova 0.8 makes modules scoped and matching sharper: namespaced and selective
imports, nested destructuring, range patterns that actually match, 19 new
builtins (networking + text), a full REPL line editor, and a C backend that now
handles `match`, closures and exceptions.

Binary self-report: `nova version` -> `nova 0.8.0`.

## Language

### Scoped imports - three forms

```nova
// lib.nova
fn greet(name) { return "hi " + name; }
fn add(a, b) { return a + b; }
let lib_const = 41;
```

```nova
import "lib.nova";                              // plain: unchanged - textual inline
import "lib.nova" as ns;                         // namespace map
import { greet, add as plus } from "lib.nova";   // selective import (+ alias)

print(ns.greet("ada"), ns.add(20, 22), ns.lib_const);   // hi ada 42 41
print(greet("bob"), plus(1, 2));                        // hi bob 3
```

- `ns` is a plain map of the file's top-level definitions: `type(ns)` is
  `map`, `ns.greet(x)` is sugar for `ns["greet"](x)`, `keys(ns)` lists the
  names. Nothing leaks unprefixed: a bare `greet(...)` after
  `import "lib.nova" as ns;` is a runtime `undefined variable 'greet'` error.
- Selective imports bind only the listed names (aliased with `as`), same
  no-leak rule. A name the file does not define is a compile error:
  `line 1: 'lib.nova' has no top-level definition 'missing'`. Empty braces are
  legal; a trailing comma is allowed.
- Plain `import "x.nova";` is unchanged: resolved relative to the importing
  file, each canonical file inlined once, cycles terminate.
- The REPL expands imports relative to the CWD, and all three forms work
  there.

### Nested destructuring

```nova
let [a, [b, c]] = [1, [2, 3]];
let {x, y: {z}} = {"x": 10, "y": {"z": 20}};
let [p, {q: [r, s]}] = [7, {"q": [8, 9]}];
print(a, b, c, x, z, p, r, s);   // 1 2 3 10 20 7 8 9
```

A map entry is `key` (binds the same name) or `key: pattern`. Patterns nest to
any depth, arrays and maps mixed, only after `let` (`const [a] = [1];` is still
`expected identifier, found LBracket`). Shape mismatches keep the flat-pattern
error family: `cannot destructure int as array`, `cannot destructure int as map`,
`cannot destructure array of length 1 into 2 element(s)`, `key not found: y`.

### Inclusive ranges keep fidelity

`nova fmt` now prints an inclusive range exactly as written - `a..=b` stays
`a..=b`:

```nova
let r = 1..=5;
print(r, len(r), r[4]);   // 1..6 5 5
for i in 0..=2 { print(i); }   // 0 1 2
```

At runtime `..=` is still `a..(b + 1)` (the value carries no inclusive flag),
so it displays with the exclusive bound (`1..=5` prints `1..6`) while `len` and
iteration are inclusive.

### Range patterns really match

```nova
fn bucket(n) {
    return match n {
        0..10 => "low",      // 0-9 (end-exclusive)
        10..=99 => "mid",    // 10-99 (end-inclusive)
        _ => "high",
    };
}
print(bucket(9), bucket(10), bucket(99), bucket(100));   // low mid mid high
print(match 4.999 { 1..5 => "in", _ => "out" });          // in
```

Before v0.8 a range pattern compared a Range value with `==` and never
matched an int. Now a range pattern tests membership of the matched value (int
or float). Bounds are ordinary expressions evaluated in the enclosing scope
(`let lo = 10; match 15 { lo..20 => ... }` matches). `..` is end-exclusive,
`..=` end-inclusive. Gotcha: `==` binds tighter than `..`, so `a == 1..=5` is
`(a == 1)..=5` - parenthesize when comparing ranges.

## Stdlib

**175 documented builtins** (was 156) - 19 new:

| Category | New builtins |
|---|---|
| net (9) | `tcp_connect tcp_send tcp_recv tcp_close tcp_shutdown http_get dns_lookup local_ip set_timeout` |
| text (9) | `csv_parse csv_format format_float parse_float hex_dump levenshtein slugify truncate_words percent` |
| misc (+1) | `uuid4` |

```nova
print(csv_parse("a,b\n1,2"));                    // [[a, b], [1, 2]]
print(csv_format([["a", "b"], [1, 2]]));         // a,b  then  1,2
print(slugify("Hello, World! 42"));              // hello-world-42
print(truncate_words("the quick brown fox jumps", 3));   // the quick brown...
print(levenshtein("kitten", "sitting"));          // 3
print(percent(1, 4), format_float(3.14159, 2));  // 25% 3.14
print(parse_float("2.5") + 1.0);                 // 3.5
print(hex_dump("AB"));   // 00000000  41 42                                            |AB|
print(len(uuid4()));                            // 36
```

All `net` builtins are `NOVA_SANDBOX`-gated: with the env var set, every call
raises `<name>: net: disabled by NOVA_SANDBOX`. `dns_lookup("localhost")`
returns loopback addresses; `local_ip()` is machine-specific.

## Tooling

### C backend (`nova cc`) grows up

`nova cc` now compiles `match`, closures, `try`/`catch`/`throw`, map literals
and ranges to a native executable:

```nova
fn make_adder(n) { return fn(x) { x + n; }; }
fn safe_div(a, b) { if b == 0 { throw "div by zero"; } return a / b; }
let add10 = make_adder(10);
print(match add10(5) { 15 => "fifteen", _ => "other" });
try { print(safe_div(9, 3)); print(safe_div(1, 0)); }
catch e { print("caught:", e); }
```

```
$ nova cc native.nova -o native.exe
cc: built native.exe
$ .\native.exe
fifteen
3
caught: div by zero
```

Remaining cc gaps: destructuring `let` is rejected (`cc: destructuring lets are
not supported by the C backend yet`), and builtins beyond the C prelude set
(ids 0-47) build but fail at runtime - `pad_left`, `format`, `json_*`, `re_*`
raise `undefined variable 'pad_left'`. `..=` in cc behaves as an exclusive
range (`for i in 0..=2` iterates 0 1 2).

### REPL line editor

On a TTY the REPL now edits in place: Tab completion, `Up`/`Down` history
persisted to `~/.nova_history`, cursor keys, `Ctrl-C` to discard the line and
`Ctrl-D` to exit. Non-TTY input (pipes, redirected stdin) falls back to plain
line reading with no prompt and no editing - scripts that pipe into
`nova repl` keep working.

## Performance

VM round 3: global read cache, a leaner call path, and faster string/map
iteration - geomean **~1.06x** on the bench/v5 suite.

## Testing

- `cargo test --release`: **1,059 tests** (1,056 passed, 3 ignored, 0 failed).
- `nova test tests_nova`: **68 language test files**, all passing.
- `examples/run_all.ps1`: **55 golden-output examples**, all matching.
- LLM task suite: **60 graded tasks** with verified solutions and goldens.
- Benchmarks: **bench/v6 suite** (8 benchmarks: bits_builtins, bitwise_ops,
  const_loop, destructure_loop, format_heavy, labeled_search, path_ops,
  time_format_ops).

## Docs

`README.md`, `docs/LLM_GUIDE.md`, `docs/CHEATSHEET.md`, `docs/COOKBOOK.md`,
`docs/ERRORS.md` and `spec/nova.ebnf` are updated for v0.8 (scoped imports,
nested destructuring, range patterns, 175 builtins, the v0.8 grammar section,
the new error messages, and 10 new cookbook recipes R68-R77).

## Limits (still true)

- `nova cc`: destructuring `let` unsupported; builtins outside the C prelude
  set unavailable at runtime; `..=` acts exclusive.
- No package manager (scoped imports, but no dependency resolution or registry).
- No classes/inheritance (structs are map constructors).
- No bitwise compound assignment; destructuring has no rest or defaults.
- Map operations are O(n); `.novac` v1 files are rejected (rebuild with
  `nova build`).
