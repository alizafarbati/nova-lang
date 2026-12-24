# What's new in Nova 0.7

Nova 0.7 turns the language from "expressive" into "ergonomic for systems-ish
work": bitwise operators, float remainders and exponent literals, `const`,
labeled loops, destructuring `let`, 32 new stdlib builtins (path, time, system,
bits), HTML documentation output, test-runner filters, an embedding `Engine`
API and an LSP with refactor support.

Binary self-report: `nova version` -> `nova 0.7.0`.

## Language

### Bitwise operators on ints

`&` `|` `^` `<<` `>>` and unary `~`, with C-like precedence: `==` binds tighter
than `&`, `&` tighter than `^`, `^` tighter than `|`, `|` tighter than `&&`/`||`,
shifts sit between `+` and comparisons, and unary `~` binds tighter than `+`.

```nova
print(6 & 3, 6 | 3, 6 ^ 3);      // 2 7 5
print(1 << 4, 256 >> 3, ~5);     // 16 32 -6
print(1 + 2 << 3, 8 >> 1 + 1);    // 24 2  (+ binds tighter than shifts)
print(1 | 2 & 3, 1 ^ 2 & 3);      // 3 3  (& binds tighter than ^ and |)
print(5 & ~3, -8 >> 1);          // 4 -4
print(1 << 64, 1 << -1);         // 1 -9223372036854775808  (count mod 64)
```

- Int-only: any float, string, bool or nil operand is a runtime error, e.g.
  `cannot apply '&' to float and int`, `cannot apply '~' to float`,
  `cannot apply '|' to bool and bool`.
- `>>` is an arithmetic shift (sign-propagating). Shift counts are taken
  modulo 64; `<<` wraps the i64.
- `~` is bitwise NOT (`~5 == -6`); `!` / `not` stay logical NOT.
- There is no bitwise compound assignment (`&=` etc. do not exist).

### Float `%` and exponent literals

`%` is now numeric: `int % int` stays int (sign of the dividend), any float
operand gives the f64 remainder (`fmod` semantics).

```nova
print(7.5 % 2.0, 5 % 2);         // 1.5 1
print(1e3, 1.5e2, 2e-2);         // 1000 150 0.02
print(type(1e3), type(7 % 2.5)); // float float
print(1.0 % 0.0);                // NaN
```

- Floats accept an exponent: `1e3`, `1E3`, `1.5e2`, `2e-2`, `1e+3`. The
  exponent needs at least one digit (`1e` stays INT(1) + IDENT("e")).
- Int `% 0` is `modulo by zero`; float `% 0.0` yields `NaN` without erroring.

### `const` declarations

```nova
const LIMIT = 3;
const NAME = "nova";
print(LIMIT * 2, NAME);          // 6 nova
fn f() { const K = 10; return K + 1; }
print(f());                     // 11
```

Reassignment (including compound assignment) is a **compile error**:
`error: line 2: cannot assign to constant 'LIMIT'`. A top-level `const` is
constant for the whole program; a duplicate declaration keeps the last value.
Destructuring after `const` is not supported (`expected identifier, found
LBracket`).

### Labeled loops

Any loop can carry a `'label:` prefix; `break 'label;` / `continue 'label;`
target that loop instead of the innermost one.

```nova
let found = -1;
'outer: for i in 0..5 {
    for j in 0..5 {
        if i * j == 6 { found = i * 10 + j; break 'outer; }
    }
}
print(found);                   // 23
let n = 0;
'w: while n < 10 {
    n += 1;
    if n % 2 == 0 { continue 'w; }   // skip evens
    if n > 7 { break 'w; }           // first odd > 7 is 9
}
print(n);                       // 9
let c = 0;
'l: loop {
    c += 1;
    if c >= 3 { break 'l; }
}
print(c);                       // 3
```

`while`, `for` and `loop` all accept labels. A label must precede a loop
(`a label must be followed by 'loop', 'while' or 'for'`) and the target must be
enclosing (`no enclosing loop labeled 'x' for 'break'` - a compile error).

### Destructuring `let`

```nova
let [a, b] = [10, 20];
let {name, age} = {"name": "ada", "age": 36};
print(a + b, name, age);         // 30 ada 36
let [first] = [1, 2, 3];         // extras ignored
print(first);                   // 1
```

- Array patterns bind positionally from an array; map patterns bind by key.
  Plain identifiers only: no nesting, no rest, no defaults.
- Shape mismatches are runtime errors:
  `cannot destructure string as array`, `cannot destructure array as map`,
  `cannot destructure array of length 1 into 2 element(s)`, `key not found: x`.
- Extra array elements and extra map keys are ignored; empty patterns
  (`let [] = [];`, `let {} = {};`) are legal.

## Stdlib

**156 documented builtins** (was 124) - 32 new, all in four new categories:

| Category | New builtins |
|---|---|
| path (6) | `path_join basename dirname extension path_normalize path_absolute` |
| time (5) | `now_ms date_parts time_format days_in_month is_leap` |
| system (10) | `platform arch cpu_count sleep_ms env_all hostname username home_dir exe_path pid` |
| bits (11) | `popcount clz ctz bit_length rotl rotr bit_get bit_set bit_clear swap_bytes reverse_bits` |

```nova
print(path_join("docs", "a.md"));       // docs\a.md (platform separator)
print(basename("C:/x/y/z.txt"));        // z.txt
print(dirname("C:/x/y/z.txt"));         // C:\x\y
print(extension("z.txt"));              // txt
print(path_normalize("a/./b/../c"));    // a\c
print(path_absolute("foo") == path_join(cwd(), "foo"));  // true
print(days_in_month(2024, 2), is_leap(2024), is_leap(2100));   // 29 true false
print(time_format(0, "%Y-%m-%d"));      // 1970-01-01
print(platform(), arch(), cpu_count() >= 1);   // windows x86_64 true
print(popcount(255), clz(1), ctz(8), bit_length(255));   // 8 63 3 8
print(rotl(1, 4), rotr(16, 4));         // 16 1
print(bit_get(5, 0), bit_set(0, 3, true), bit_clear(15, 3));  // true 8 7
```

`nova doc --json` is the authoritative catalog (156 entries).

## Tooling

- **`nova doc --html [-o file]`** - the builtin catalog as a self-contained
  HTML page (stdout by default, `wrote <path>` with `-o`).
- **`nova gen-guide --html [-o file]`** - the generated guide as HTML.
- **`nova test` flags** - `--filter <substr>`, `--list`, `--fail-fast`
  (and `--json`). They are parsed from the target argument, so quote the whole
  thing: `nova test "tests_nova --filter struct --list"`.
- **REPL `:complete [prefix]`** - sorted completion candidates for a prefix
  (`:complete rea` -> `read_all read_file read_line`); `:complete` alone lists
  all 209 candidates (keywords, commands, builtins).
- **Engine API** (`src/lib.rs`) for embedding: `compile`, `run`, and
  `Engine::{new, eval, get, vm, call, get_global, globals, functions,
  eval_file, reset}` - persistent state across `eval` calls, calling Nova
  functions from Rust (`call`), and reading globals back.
- **LSP v3** (`src/lsp.rs`): `textDocument/references`, `prepareRename` and
  `rename`, `textDocument/codeAction` quick fixes derived from diagnostics,
  `textDocument/semanticTokens/full`, and `workspace/symbol`.

## Hardening

- **Parser nesting cap 320** - pathological nesting fails cleanly with
  `error: line 1: nesting too deep (max 320)` instead of overflowing the stack
  (300-level parens still parse; the deepest corpus program nests 300).
- **Display / equality depth cap 100** - printing a value nested deeper than 100
  levels shows `...` at the cut; equality is capped at the same depth (distinct
  objects beyond it compare unequal), so neither recurses without bound.
- **Iterative `Drop`** - deeply nested values are freed with an explicit
  worklist, so a 20,000-deep array chain drops in ~0.1 s with no stack
  overflow.

## Testing

- `cargo test --release`: **878 tests across 9 suites** (876 passed, 2 ignored,
  0 failed).
- `nova test tests_nova`: **63 language test files**, all passing.
- `examples/run_all.ps1`: **49 golden-output examples**, all matching.
- LLM task suite: **50 graded tasks** with verified solutions and goldens.
- Fuzz rounds 1-3 in `tests/fuzz_lang.rs`: malformed syntax, corrupted
  `.novac` bytecode, exception control flow, builtin argument abuse, and deep
  nesting - no panics, no hangs.

## Docs

`README.md`, `docs/LLM_GUIDE.md`, `docs/CHEATSHEET.md`, `docs/COOKBOOK.md`,
`docs/ERRORS.md` and `spec/nova.ebnf` are updated for v0.7 (new operators,
statements, 156 builtins, the v0.7 grammar section, and the new error
messages).

## Limits (still true)

- The C backend (`nova cc`) rejects match, closures, try/catch, and builtins
  beyond id 47.
- No package manager, no classes/inheritance (structs are map constructors).
- No bitwise compound assignment; no nested destructuring.
- Map operations are O(n); `.novac` v1 files are rejected (rebuild with
  `nova build`).
