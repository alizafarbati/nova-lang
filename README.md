# Nova

A small, complete scripting language and bytecode compiler written from scratch in Rust. Zero dependencies.
Designed for LLM ergonomics: tiny grammar, explicit keywords, f-strings, first-class maps + JSON,
match expressions, file imports, closures and higher-order functions, structs, 192 builtins, an LSP, an MCP server, an embedding
API, a C backend, and a full toolchain
(`run` · `check` · `ast` · `disasm` · `explain` · `build` · `fmt` · `test` · `bench` · `cc` · `lsp` · `mcp` · `repl` · `doc` · `gen-guide` · `version`).

The binary is the source of truth for the version number:

```
$ nova version
nova 0.10.0
```

```
$ nova run examples/fib.nova
fib(0) = 0
...
fib(9) = 34
```

## Build

```powershell
cargo build --release        # rust-toolchain.toml pins stable-x86_64-pc-windows-gnu
# binary: target\release\nova.exe (and libnova rlib for embedding)
cargo test --release         # 1,135 tests (1,132 passed + 3 ignored, 0 failed)
```

> Note: this machine's MSVC toolchain has no Windows SDK (`kernel32.lib`), and MSYS2's `link.exe`
> shadows the real one on PATH — so the project pins the GNU toolchain via `rust-toolchain.toml`.

## Quick start

```nova
// hello.nova
print("Hello from Nova!");
```

```
$ nova run hello.nova
Hello from Nova!
```

Match expressions: literal patterns, range patterns (`1..5`, `5..=7`), or-patterns (`|`), guards (`if`), wildcard `_`, nested matches.

```nova
// match.nova
fn classify(n) {
    return match n {
        0 => "zero",
        1 | 2 | 3 => "small",
        n if n < 0 => "negative",
        _ => "big",
    };
}
print(classify(0));   // zero
print(classify(2));   // small
print(classify(-5));  // negative
print(classify(42));  // big
```

Imports: paths resolve relative to the importing file, and each file is inlined exactly once.
v0.8 adds scoped forms: `import "m.nova" as ns;` binds a namespace map (`ns.fn(...)`, nothing leaks
unprefixed) and `import { square, add as plus } from "m.nova";` binds only the listed names.

```nova
// math_helpers.nova
fn square(x) { return x * x; }
print("math_helpers loaded");
```

```nova
// import.nova
import "math_helpers.nova";
import "math_helpers.nova";   // already inlined: no effect
print(square(7));
```

```
$ nova run import.nova
math_helpers loaded
49
```

Closures and higher-order functions:

```nova
// closure.nova
fn make_adder(n) {
    return fn(x) { x + n; };
}
let add10 = make_adder(10);
print(add10(5));                          // 15
print(map([1, 2, 3], fn(x) { x * x; }));   // [1, 4, 9]
```

## CLI

| Command | Description |
|---|---|
| `nova run [--json] [--limit-ops N] [--timeout MS] [--sandbox\|--allow-fs\|--allow-net] <file>` | Compile + execute a `.nova` source or `.novac` bytecode file; flags must precede the file, later tokens go to the program |
| `nova check [--json] <file.nova>` | Parse + compile + optimize only; prints chunk/function/instruction counts |
| `nova ast <file.nova>` | Print the parsed AST (pretty-printed debug tree) |
| `nova disasm [--json] <file>` | Dump the compiled bytecode (`.nova` or `.novac`) |
| `nova explain <CODE>` | Explain an error code; with no argument print the full code table |
| `nova build <file.nova> [-o out.novac]` | Compile to validated `.novac` bytecode (CRC32, v2 format, −53% size) |
| `nova fmt [--check] <file.nova>` | Canonical formatter (comments preserved, f-strings re-sugared, idempotent) |
| `nova test [dir\|file] [--json]` | Discover and run `*_test.nova` files (`tests_nova/` = 68 files); flags `--filter`, `--list`, `--fail-fast` live inside the target argument: `nova test "tests_nova --filter struct --list"` |
| `nova bench [pattern] [--runs N] [--json]` | In-process benchmark runner for `bench/**/*.nova` |
| `nova cc <file.nova> [-o out.exe] [--emit-c]` | AST → C99 transpiler + gcc build → native executable |
| `nova lsp` | Language server over stdio (diagnostics, hover, completion, formatting, references/rename, quick fixes, semantic tokens, workspace symbols) |
| `nova mcp` | MCP server over stdio (tools: `nova_run`, `nova_check`, `nova_test`, `nova_doc`) |
| `nova repl` | Interactive REPL (persistent globals, meta-commands, pipe-safe non-TTY) |
| `nova doc [--json\|--html] [-o file]` | Builtin documentation (175-entry JSON catalog / markdown guide / HTML page) |
| `nova gen-guide [--html] [-o file]` | Regenerate the guide markdown (or HTML) from the builtin catalog |
| `nova version` | Print version |
| `nova <file>` | Shorthand for `nova run <file>` |

Env: `NOVA_NO_OPT=1` disables the optimizer · `NOVA_OPT_TRACE=1` prints optimizer stats to stderr ·
`NOVA_SANDBOX=1` default-disables filesystem + network access (the `NOVA_SANDBOX` value is read once;
`--allow-fs` / `--allow-net` re-enable a capability for one run).

## Language Tour

```nova
// variables (top-level = globals, inside fn = locals)
let x = 42;
let pi = 3.14;
let items = [1, 2, 3];
let user = {"name": "ada", "age": 36, "tags": ["math", "code"]};   // map literal
let nothing = nil;

// f-string interpolation (Python-style prefix; plain strings keep braces literal)
print(f"x = {x}, doubled = {x * 2}");
print("plain {braces} are literal");   // plain {braces} are literal

// functions (hoisted — recursion + mutual recursion work)
fn fib(n) {
    if n < 2 { return n; }
    return fib(n - 1) + fib(n - 2);
}

// closures: `fn(params) { body }` is an expression; captures visible locals by value
let double = fn(n) { n * 2 };
print(map([1, 2, 3], double));      // [2, 4, 6]
fn make_counter() {
    let n = 0;
    return fn() { n += 1; return n; };
}

// control flow: if / elif / else, while, loop, for
if x > 50 { print("big"); } elif x > 10 { print("medium"); } else { print("small"); }

let i = 0;
loop { i += 1; if i >= 3 { break; } }          // loop = while true

for n in 0..10 { print(n); }        // range (end-exclusive)
for n in 0..=10 { print(n); }       // inclusive range
for idx, item in items { print(f"{idx}: {item}"); }   // index + element
for ch in "abc" { print(ch); }      // strings yield characters
for k in user { print(k); }         // maps yield keys (insertion order)

// match expressions: literal patterns, or-patterns, guards, wildcard, nesting.
// Arms are expressions; `_` matches anything.
let score = 95;
let grade = match score {
    100 => "perfect",
    _ if score >= 90 => "A",
    _ if score >= 80 => "B",
    _ => "F",
};
print(grade);

fn describe(v) {
    return match v {
        0 | 1 => "tiny",
        n if n < 0 => "negative",
        _ => match v {
            "x" => "string x",
            _ => "other",
        },
    };
}

// imports: resolved relative to the importing file, inlined once, cycles harmless
import "modules/stats.nova";

// maps
user["age"] += 1;                   // insert / update / compound assign
print(len(user), has(user, "tags"), get(user, "missing", "none"));
print(keys(user));                  // ["name", "age", "tags"] (insertion order)
del(user, "tags");

// operators
let big = 2 ** 10;                  // 1024  (right-assoc: 2 ** 3 ** 2 == 512)
let neg = -2 ** 2;                  // -4
let ok = true and not false or false;
let msg = x > 10 ? "big" : "small"; // ternary
let rem = 17 % 5;                   // 2 (numeric: 7.5 % 2 == 1.5 too)
let sq = 3; sq **= 2;               // 9

// v0.7: bitwise (ints only), const, labeled loops, destructuring
let flags = 0;
flags = flags | (1 << 3);          // set bit 3 -> 8
print(flags & 8, flags ^ 8, ~flags);   // 8 0 -9
const LIMIT = 3;                  // reassignment is a compile error
'search: for i in 0..5 {
    for j in 0..5 {
        if i * j == 6 { print("hit", i, j); break 'search; }   // hit 2 3
    }
}
let [lo, hi] = [1, 10];            // array destructuring
let {host, port} = {"host": "localhost", "port": 8080};
print(lo, hi, host, port);        // 1 10 localhost 8080

// v0.8: nested destructuring, scoped imports, range patterns
let [first, [second, third]] = [1, [2, 3]];
let {title, meta: {author}} = {"title": "Nova", "meta": {"author": "ada"}};
print(first, second, third, title, author);   // 1 2 3 Nova ada
import "modules/stats.nova" as stats;         // namespace map: stats.mean(...)
import { mean } from "modules/stats.nova";    // selective import
let band = match 7 { 0..5 => "low", 5..=10 => "mid", _ => "high" };   // mid

// indexing (negative indexes count from the end)
print(items[-1]);
print("hello"[1]);                  // e

// string concatenation
print("x = " + str(x));
```

### Builtins - 192 documented

`nova doc --json` is the authoritative catalog (names, signatures, descriptions, categories).
Counts below are the catalog grouped by category:

- **string (32):** `split join upper lower trim replace contains starts_with ends_with index_of substr chars ord chr repeat lines split_whitespace split_once trim_start trim_end pad_left pad_right count find_last is_digit is_alpha is_alnum is_space is_upper is_lower capitalize truncate`
- **encoding (6):** `base64_encode base64_decode hex_encode hex_decode url_encode url_decode`
- **array (5):** `slice sort reverse sum find`
- **map (6):** `map keys values has del get`
- **math (26):** `abs min max floor ceil round sqrt pow sin cos tan asin acos atan atan2 ln log10 log2 exp trunc sign clamp lerp hypot deg rad`
- **json (4):** `json_parse json_stringify json_pretty json_valid`
- **crypto (6):** `sha256 sha1 md5 crc32 adler32 hmac_sha256`
- **random (5):** `rand_seed rand_int rand_float rand_hex rand_below`
- **regex (6):** `re_match re_find re_find_all re_replace re_split re_groups`
- **io (13):** `read_file write_file append_file file_exists remove_file list_dir read_line read_all args exit cwd mkdir temp_dir`
- **path (6):** `path_join basename dirname extension path_normalize path_absolute`
- **time (5):** `now_ms date_parts time_format days_in_month is_leap`
- **system (10):** `platform arch cpu_count sleep_ms env_all hostname username home_dir exe_path pid`
- **bits (11):** `popcount clz ctz bit_length rotl rotr bit_get bit_set bit_clear swap_bytes reverse_bits`
- **misc (4):** `time_ms eprint env uuid4`
- **net (9):** `tcp_connect tcp_send tcp_recv tcp_close tcp_shutdown http_get dns_lookup local_ip set_timeout`
- **text (9):** `csv_parse csv_format format_float parse_float hex_dump levenshtein slugify truncate_words percent`
- **format (12):** `format pad_center commafy bytes plural title_case snake_case camel_case kebab_case wrap indent center_block`

Plus 10 VM-native primitives: `print len push pop str int float type assert range`; and 4
compiler-desugared higher-order functions: `map filter reduce for_each` (callbacks may be named
functions, lambdas/closures, or builtins).

### Types

`int` (i64) · `float` (f64) · `bool` · `string` (UTF-8) · `array` (mutable reference) · `map` (insertion-ordered, mutable reference) · `nil` · `range` · `function`

## Architecture

```
src/
  lexer.rs          tokenizer: line tracking, escapes, f-string interpolation, comments
  ast.rs            AST node definitions (incl. Match, FnLit closures, Import)
  parser.rs         recursive-descent parser (precedence climbing)
  value.rs          16-byte tagged Value (manual Rc refcounting), display, equality, map API
  bytecode.rs       instruction set, Chunk/Program, disassembler
  compiler.rs       AST -> bytecode: scopes, slots, jumps, loops, hoisting, closure capture
  modules.rs        import expansion: relative paths, once-only inlining, `as ns` / `{a as b} from` scoping
  optimizer.rs      constant folding, peephole passes, jump threading, DCE (v2)
  vm.rs             stack VM: shared locals stack, zero-alloc calls, inline int fast paths, op/deadline limits
  capabilities.rs   process-wide fs/net capability gates (NOVA_SANDBOX + run flags)
  builtins.rs       core stdlib + extension dispatch table (OnceLock)
  builtins_map.rs   6 map builtins
  builtins_encode.rs 6 encoding builtins
  builtins_json.rs  4 JSON builtins
  builtins_crypto.rs 6 hash builtins
  builtins_mathx.rs 26 math builtins
  builtins_io.rs    13 I/O builtins (NOVA_SANDBOX=1 disables filesystem access)
  builtins_re.rs    6 regex builtins (hand-rolled backtracking engine)
  builtins_fmtx.rs  12 formatting builtins (format pad_center commafy bytes plural ...)
  builtins_path.rs  6 path builtins
  builtins_time.rs  5 time builtins
  builtins_system.rs 10 system builtins
  builtins_bits.rs  11 bit builtins
  builtins_net.rs   9 net builtins (NOVA_SANDBOX=1 disables them)
  fmt.rs            canonical source formatter (comments, f-string sugar)
  docgen.rs         builtin doc catalog (JSON + markdown guide)
  repl.rs           REPL with meta-commands (:bench :save :history :builtins :doc ...)
  serialize.rs      .novac v2 binary bytecode format (CRC32, varints, validation)
  testrunner.rs     *_test.nova discovery + runner (--json)
  benchcmd.rs       in-process benchmark runner (nova bench)
  codegen_c.rs      AST -> C99 transpiler (nova cc)
  lsp.rs            stdio LSP server (JSON-RPC 2.0, hand-rolled)
  mcp.rs            MCP server over stdio (`nova mcp`: nova_run / nova_check / nova_test / nova_doc)
  diagnostics.rs    error-code registry (E0001..E0700) behind `nova explain`
  lib.rs            embedding API (compile / run / Engine)
  main.rs           CLI dispatch
```

### Example disassembly

```
$ nova disasm examples/hello.nova
--- chunk 0 '<main>' (arity 0, locals 0) ---
0000 GetGlobal(0) ; print
0001 Const(1) ; Hello from Nova!
0002 Call(1)
0003 Pop
```

## Testing

```powershell
cargo test --release                    # 1,135 tests (1,132 passed + 3 ignored, 0 failed)
nova test tests_nova                    # 68 language test files
powershell examples\run_all.ps1         # 61 golden-output examples
powershell scripts\bench_v6.ps1         # bench/v6 suite
nova cc examples\hello.nova -o hello.exe ; .\hello.exe
```

All suites are green on v0.10.0: `cargo test --release` (1,256 passed + 3 ignored, 0 failed),
`nova test tests_nova` (68 files, 68 passed), and `examples/run_all.ps1` (61 examples, 61 passed).

## Benchmarks

v0.1.0 → v0.2.0 rewrite speedups (median of 3, identical outputs): fib **7.97x**, nested **9.77x**,
arrays **7.22x**, collatz **6.82x**, primes **6.70x**, loop **6.01x**, strings **3.02x**.

v0.3.0 vs v0.2.0 (`scripts/bench_v3.ps1`, 8 new benches): geomean **0.99x** — performance parity with
maps/JSON/encoding/crypto/stdlib growth. See `bench/RESULTS_V03.md`.

v0.8.0 VM round 3 (global read cache, leaner call path, faster string/map iteration): geomean
**~1.06x** on the bench/v5 suite. Run any suite with `nova bench v6` (or a file pattern) -
`scripts/bench_v6.ps1` drives the v6 suite.

## REPL

```
$ nova repl
nova> 1 + 2
3
nova> let m = {"a": 1};
nova> m["a"] += 4; m["a"]
5
nova> :doc sha256
nova> :bench fib(20)
```

On a TTY the REPL has a full line editor (v0.8): Tab completion, `Up`/`Down` history persisted to
`~/.nova_history`, cursor keys, `Ctrl-C` discards the line, `Ctrl-D` exits. Non-TTY input (a pipe)
falls back to plain line reading with no prompt.

Meta-commands: `:help :quit :exit :vars :funcs :type :doc :complete :time :ast :disasm :reset :load :import :save :bench :builtins :history :version :clear`
(non-TTY pipes get clean, prompt-free output). `:complete rea` lists completion candidates by prefix.

## Limits (as of v0.10.0)

Shipped: `match` (incl. range patterns), `import` (plain, namespaced, selective), `try`/`catch`/`throw`,
closures, structs/records, maps + JSON, bitwise operators, float `%`, float exponent literals, `const`,
labeled loops, nested destructuring `let`, and 175 builtins. The CLI adds agent-runtime controls:
JSON envelopes on `run`/`check`/`disasm`, `nova explain`, the `--sandbox`/`--allow-fs`/`--allow-net`
capability flags, `--limit-ops`/`--timeout` VM limits, and `nova mcp`.

Still missing or restricted:

- **C backend (`nova cc`)** compiles match, closures, `try`/`catch`/`throw`, maps and ranges, but
  rejects destructuring `let` and builtins beyond the C prelude set (ids 0-47); `..=` behaves as an
  exclusive range there.
- **No package manager.** Modules are plain files; `as ns` / `{a, b as c} from` scope names, but there
  is no dependency resolution or registry.
- **No classes or inheritance** - structs are map constructors (a struct declaration desugars to a
  hoisted function returning a map).
- **No bitwise compound assignment** (`&= |= ^= <<= >>=`); destructuring has no rest or defaults and
  works only after `let` (patterns do nest since v0.8).
- **Map operations are O(n)** (insertion-ordered assoc list), and string concatenation in a loop is
  O(n²) - build with an array + `join` when it matters.
- **`.novac` v1 bytecode files are rejected** - rebuild them with `nova build`.

## Docs

- `docs/LLM_GUIDE.md` — complete guide written for LLM code generation
- `docs/CHEATSHEET.md` — one-page reference (syntax, precedence, builtins, CLI, gotchas)
- `docs/COOKBOOK.md` — recipes
- `docs/ERRORS.md` — error messages and what causes them
- `docs/EMBEDDING.md` — using Nova as a Rust library (`Engine`, `compile`, `run`)
- `docs/PROMPT.md` — system-prompt snippet for LLMs
- `docs/LLM_TASKS.md` + `docs/llm_tasks/` — graded tasks with verified solutions & goldens
- `docs/AGENTS.md` — Nova for agents (CLI surface, JSON envelopes, exit codes, MCP, sandbox, limits)
- `docs/WHATS_NEW_0.9.md` / `docs/WHATS_NEW_0.8.md` / `docs/WHATS_NEW_0.7.md` / `docs/WHATS_NEW_0.6.md` / `docs/WHATS_NEW_0.5.md` / `docs/WHATS_NEW_0.4.md` / `docs/WHATS_NEW_0.3.md` / `docs/WHATS_NEW_0.2.md` — shipped deltas
- `spec/nova.ebnf` — grammar
