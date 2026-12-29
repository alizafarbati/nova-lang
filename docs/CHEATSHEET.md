# Nova v0.9 Cheat Sheet

> **Current (0.13.0):** this page is a v0.9-era snapshot kept for reference only.
> The binary now reports `nova 0.13.0`, ships **192 builtins** (`nova doc --json`),
> **54 error codes** (`E0001`–`E0812`, `nova explain`), one-command installers
> (`scripts/install.ps1`, `scripts/install.sh`), and the newer commands
> `nova eval`/`-e`, `nova new`, `nova doctor [--json]`,
> `nova completions <powershell|bash|zsh|fish>`. See README and
> `docs/WHATS_NEW_0.13.0.md` for the current contract.

> Dense reference. Every claim below was executed against `target\release\nova.exe`
> (the binary self-reports `nova 0.9.0`). Authoritative builtin catalog at runtime: `nova doc --json` (175 entries).

## 1. Build, install, run

```powershell
cargo build --release          # or build.bat; the repo ships no rust-toolchain.toml (local Windows override: stable-x86_64-pc-windows-gnu)
cargo test --release           # Rust unit + integration tests
nova test tests_nova           # language test suite (plain .nova files full of asserts)
```

- Output: `target\release\nova.exe` plus `libnova.rlib` for embedding (`docs/EMBEDDING.md`).
- No installer: put `nova.exe` on `PATH` (single self-contained exe).
- First run: `nova run examples\hello.nova` (or shorthand `nova examples\hello.nova`).

## 2. CLI (`nova help` is the source of truth)

| Command | What it does |
|---|---|
| `nova run [flags] <file>` | compile + execute `.nova` source or `.novac` bytecode; flags `--json --limit-ops N --timeout MS --sandbox --allow-fs --allow-net` must precede the file (`--limit-ops=N` form also works) |
| `nova check [--json] <file.nova>` | parse + compile + optimize only → `ok: N chunk(s), M function(s), K instruction(s)`; `--json` adds `{"ok":true,"chunks":N,"functions":M,"instructions":K}` |
| `nova ast <file.nova>` | print the parsed AST as a pretty-printed Rust debug tree (not JSON) |
| `nova disasm [--json] <file>` | dump bytecode (`.nova` or `.novac`); `--json` → `{"chunks":[{"name","arity","nlocals","code":[{"ip","op","line"}]}]}` |
| `nova explain <CODE>` | long-form explanation (Cause/Fix) for an error code; case-insensitive; no argument prints the full 40-code table (exit 1); unknown code → `unknown error code: E9999` (exit 1) |
| `nova build <file.nova> [-o out.novac]` | compile to CRC32-checked v2 bytecode; prints `built <path> (N bytes)` |
| `nova fmt [--check] <file.nova>` | print canonical source; `--check` exits 1 when not already formatted |
| `nova test [dir\|file] [--json]` | run `*_test.nova` files (default `tests_nova` if it exists, else `.`); exit 1 on any failure. `--filter <s>` / `--list` / `--fail-fast` are parsed from the target argument: `nova test "tests_nova --filter struct --list"` |
| `nova bench [pattern] [--runs N] [--json]` | time `bench/**/*.nova` under the cwd; needs a `bench/` dir |
| `nova cc <file.nova> [-o out.exe] [--emit-c]` | AST → C99, gcc `-O2`; writes `<stem>.c` next to the source |
| `nova lsp` | language server, LSP 3.17 subset over stdio (v3: references, rename, quick fixes, semantic tokens, workspace symbols) |
| `nova mcp` | MCP server over stdio (JSON-RPC 2.0, Content-Length framed out, newline-delimited JSON accepted in); tools `nova_run` `nova_check` `nova_test` `nova_doc` |
| `nova repl` | interactive session; prompt-free when stdin is a pipe |
| `nova doc [--json\|--html] [-o file]` | builtin guide markdown / 175-entry JSON catalog / HTML page |
| `nova gen-guide [--html] [-o file]` | print the same guide as markdown or HTML |
| `nova version` | `nova 0.9.0` (also `--version`, `-V`) |
| `nova <file>` | shorthand for `nova run <file>` |
| `nova help` | usage (also `--help`, `-h`); no args prints usage and exits 1 |

Env: `NOVA_NO_OPT=1` disables the optimizer · `NOVA_OPT_TRACE=1` prints optimizer stats to stderr · `NOVA_SANDBOX=1` default-disables fs + net (read once; `--allow-fs`/`--allow-net` re-enable per run).

## 3. Syntax

```nova
// line comment        /* block comment (non-nested, may span lines) */
let x = 42; let pi = 3.14; let s = "hi"; let a = [1, 2, 3]; let m = {"k": 1}; let n = nil;

fn add(a, b) { return a + b; }          // hoisted; exact arity; no defaults/varargs
if x > 100 { } elif x == 0 { } else { } // `elif` keyword, or `else if`
while cond { }                         // condition re-checked each pass
loop { if cond { break; } }             // loop == while true
for v in 0..3 { }                      // exclusive range
for v in 0..=3 { }                     // inclusive range
for i, v in a { }                      // 0-based index + element (works on range/string/map too)
for k in m { }                         // maps iterate KEYS in insertion order
break; continue; return; return expr;  // break/continue only in loops, return only in fn
break 'outer; continue 'outer;         // v0.7: labeled loops ('outer: while ... { })

const LIMIT = 100;                    // v0.7: constant - reassignment is a compile error
let [a, b] = [1, 2];                   // v0.7: array destructuring
let {x, y} = {"x": 1, "y": 2};          // v0.7: map destructuring (missing key = runtime error)
let [p, [q, r]] = [1, [2, 3]];          // v0.8: patterns nest (arrays/maps mixed, any depth)
let {m, n: {o}} = {"m": 1, "n": {"o": 2}};   // map pattern entry `key: pattern`

x = 5; x += 1; x -= 1; x *= 2; x /= 2; x %= 3; x **= 2;  // var or index target: m["k"] += 1
let big = 2 ** 10;                     // 1024
let bits = 6 & 3 | 1 << 4;             // v0.7 bitwise on ints: & | ^ << >> and unary ~
let n = ~5;                           // -6  (bitwise NOT; `!`/`not` is logical NOT)
let f = fn(n) { n * 2 };               // lambda: last expression is the return value
let g = fn(a) { return a + 1; };        // explicit return works too
let t = x > 10 ? "big" : "small";      // ternary
let msg = f"x={x} sum={add(1, 2)}";    // f-string: f prefix REQUIRED, \{ \} escape braces

let user = {"name": "ada", "tags": ["math"]};   // map literal (expression position)
user["age"] += 1;                               // insert / update / compound assign
import "lib/helper.nova";                      // resolved relative to the importing file, inlined once
import "lib/helper.nova" as ns;                // v0.8: namespace map - ns.fn(...); no unprefixed leak
import { greet, add as plus } from "lib.nova"; // v0.8: selective import; alias with `as`

struct Point { x, y };                          // constructor: Point(1, 2) returns the map {"x": 1, "y": 2}
struct Named { name = "anon", age };            // field default applies when the argument is nil
let p = Point(1, 2); p.x += 10;                 // v.field = read / write / compound-assign sugar for v["field"]
```

`match` is an expression; arms are `pattern | pattern if guard => expression`:

```nova
let size = match len(a) {
    0 => "empty",
    1 | 2 => "small",
    n if n > 2 => "big",       // `n` is NOT a binding: it is an expression compared with ==
    _ => "other",             // wildcard; without one, an unmatched value is a runtime error
};
```

## 4. Operator precedence (low → high)

| # | Operators | Notes |
|---|---|---|
| 1 | `c ? a : b` | ternary, right-assoc, lowest |
| 2 | `..` `..=` | range, non-assoc; `..=` desugars to `a..(b + 1)` |
| 3 | `\|\|` / `or` | |
| 4 | `&&` / `and` | |
| 5 | `\|` | v0.7 bitwise or (ints only) |
| 6 | `^` | v0.7 bitwise xor |
| 7 | `&` | v0.7 bitwise and |
| 8 | `==` `!=` | |
| 9 | `<` `<=` `>` `>=` | |
| 10 | `<<` `>>` | v0.7 shifts (count mod 64; `>>` arithmetic) |
| 11 | `+` `-` | `+` concatenates if either side is a string |
| 12 | `*` `/` `%` | `%` has the same precedence as `*` and `/`; numeric for int/float |
| 13 | prefix `-` `!` / `not` `~` | `~` is v0.7 bitwise NOT (int only); `!`/`not` is logical |
| 14 | `**` | right-assoc, binds tighter than unary `-`: `-2 ** 2 == -4`, `2 ** 3 ** 2 == 512`, `2 ** -1 == 0.5` |
| 15 | postfix `f(...)` `x[i]` | |
| 16 | primary | literals, `( )`, `[ ]`, `{k: v}`, `match`, `fn(...) { }`, names |

Range operands parse at the `||` level: `1 + 1 .. 2 * 2 == 2..4`; `a == b..c` is `(a == b)..c`.
Bitwise precedence is C-like: `==` binds tighter than `&`, so `1 | 2 == 3` parses as `1 | (2 == 3)` and fails at runtime (`cannot apply '|' to int and bool`). Write `(1 | 2) == 3`.

## 5. Builtins

**175 catalog builtins** (grouped as `nova doc` prints them; names only):

- **array (5):** `slice sort reverse sum find`
- **bits (11):** `popcount clz ctz bit_length rotl rotr bit_get bit_set bit_clear swap_bytes reverse_bits`
- **crypto (6):** `sha256 sha1 md5 crc32 adler32 hmac_sha256`
- **encoding (6):** `base64_encode base64_decode hex_encode hex_decode url_encode url_decode`
- **format (12):** `format pad_center commafy bytes plural title_case snake_case camel_case kebab_case wrap indent center_block`
- **io (13):** `read_file write_file append_file file_exists remove_file list_dir read_line read_all args exit cwd mkdir temp_dir`
- **json (4):** `json_parse json_stringify json_pretty json_valid`
- **map (6):** `map keys values has del get`
- **math (26):** `abs min max floor ceil round sqrt pow sin cos tan asin acos atan atan2 ln log10 log2 exp trunc sign clamp lerp hypot deg rad`
- **misc (4):** `time_ms eprint env uuid4`
- **net (9, v0.8):** `tcp_connect tcp_send tcp_recv tcp_close tcp_shutdown http_get dns_lookup local_ip set_timeout`
- **path (6):** `path_join basename dirname extension path_normalize path_absolute`
- **random (5):** `rand_seed rand_int rand_float rand_hex rand_below`
- **regex (6):** `re_match re_find re_find_all re_replace re_split re_groups`
- **string (32):** `split join upper lower trim replace contains starts_with ends_with index_of substr chars ord chr repeat lines split_whitespace split_once trim_start trim_end pad_left pad_right count find_last is_digit is_alpha is_alnum is_space is_upper is_lower capitalize truncate`
- **system (10):** `platform arch cpu_count sleep_ms env_all hostname username home_dir exe_path pid`
- **text (9, v0.8):** `csv_parse csv_format format_float parse_float hex_dump levenshtein slugify truncate_words percent`
- **time (5):** `now_ms date_parts time_format days_in_month is_leap`

**VM-native (10, not in the catalog):** `print len push pop str int float type assert range`

**Higher-order (compiler-desugared):** `map filter reduce for_each` — `map` is overloaded: `map()` / `map(pairs)` builds a map, `map(iter, f)` maps an iterable.

## 6. REPL

```
:help :quit :exit :vars :funcs :type <e> :doc <name> :complete [pfx] :time <e> :ast <e> :disasm
:reset :load <f> :import <f> :bench <e> :save <f> :history :builtins [filter] :version :clear
```

- A bare expression echoes its value; `print(...)` is not double-printed. Globals/functions persist.
- On a TTY the REPL has a full line editor (v0.8): Tab completion, `Up`/`Down` history (persisted to
  `~/.nova_history`), cursor keys, `Ctrl-C` to discard the line, `Ctrl-D` to exit. Non-TTY input
  (a pipe) falls back to plain line reading with no prompt and no editing.
- Meta-commands work only while the input buffer is empty.
- The REPL treats any `unexpected end of input` error as incomplete input and keeps buffering:
  end a final expression statement with `;` or the next line gets swallowed into the buffer.
- `:save` records executed inputs (replay with `:load`); `:bench` compiles once and runs 1000×.

## 7. Errors

- Two shapes, both exit 1 and abort on the first error: `error: line N: <msg>` (lex/parse/compile) and
  `error: runtime error in <chunk> at line N: <msg>` (runtime; `<chunk>` is `<main>` or a function name).
- v0.7 messages: `cannot assign to constant 'C'` (compile) · `no enclosing loop labeled 'x' for 'break'` (compile) ·
  `nesting too deep (max 320)` (parse) · `cannot destructure array of length 1 into 2 element(s)` ·
  `cannot destructure array as map` · `key not found: x` · `cannot apply '&' to float and int` · `cannot apply '~' to float` (runtime).
- v0.8 messages: `'lib.nova' has no top-level definition 'missing'` (compile, selective import) ·
  `expected a string path after 'import', found LBracket` (parse) · `range bounds must be ints, got bool and int` (runtime) ·
  `dns_lookup: net: disabled by NOVA_SANDBOX` (runtime, any net builtin under `NOVA_SANDBOX=1`).
- `try { ... } catch e { ... }` catches runtime errors; `throw expr;` raises one. `e` is the message string. Also `assert(cond, msg?)`, `file_exists`, and process exit codes.
- `exit(code)` flushes output and terminates with `code`.
- CLI exit codes: `run`/`check`/`build`/`disasm`/`cc` 0 on success else 1; `fmt --check` 1 when not formatted;
  `test` 1 if any test fails; `bench` 1 on failure or a missing `bench/` dir; `explain` without a code 1;
  no args → usage + 1.
- `test --json` / `bench --json` give machine-readable results for CI.
- v0.9 JSON envelopes (`run --json`, `check --json`, `disasm --json`): success `{"ok":true}` (check adds
  `chunks`/`functions`/`instructions`), failure `{"ok":false,"error":{"code","message","hint"}}`.
  `run --json` does NOT suppress program stdout - the envelope is the final stdout line.
- v0.9 error codes: every diagnostic carries `E0001`..`E0700` (40 registered). `nova explain <CODE>`
  prints title, cause and fix; `nova explain` alone prints the whole table. Branch on the code, not the prose.
- v0.9 capabilities: fs + net are gated process-wide. Default both on; `NOVA_SANDBOX=1` starts both off;
  `--sandbox` forces both off; `--allow-fs`/`--allow-net` re-enable the named one for that run (they win
  over `--sandbox` and the env var). Gated with fs: `read_file write_file append_file remove_file list_dir mkdir`,
  `file_exists`, `cwd`, `temp_dir`, the host-metadata builtins (`env_all`, `hostname`, `username`, `home_dir`,
  `exe_path`, `pid`) and compile-time `import` reads; net builtins are net-gated. `args`, `read_line`, `read_all`,
  `exit`, `platform`, `arch`, `cpu_count`, `sleep_ms` are not gated. Errors:
  `read_file: io: disabled by NOVA_SANDBOX` / `dns_lookup: net: disabled by NOVA_SANDBOX` (envelope E0400/E0401).
- v0.9 limits: `--limit-ops N` → `operation limit exceeded (N ops)` (fires at ops >= N); `--timeout MS` →
  `time limit exceeded (N ms)` with the ELAPSED ms (checked every 1024 instructions, so it can read a few
  ms off the requested value). Both are VM-level, envelope code E0300, and UNCATCHABLE by `try`/`catch`.

## 8. Gotchas (all verified)

| Trap | Reality |
|---|---|
| `"a {x}"` interpolates | It does not. Only `f"a {x}"` interpolates; plain strings keep braces literal |
| `0..=3` prints `0..=3` | It prints `0..4`: `..=` desugars to `a..(b + 1)` at runtime, so the value carries no inclusive flag (`len(0..=3)` is 4). `nova fmt` keeps the source form `0..=3` |
| `7.0 % 2` errors | v0.7: it works - `%` is numeric (`7.0 % 2` -> `1`, `7.5 % 2` -> `1.5`, `7 % 2.5` -> `2` as a float). `1.0 % 0.0` is `NaN`, int `2 % 0` errors `modulo by zero` |
| `&` `\|` are logical on bools | They are not: bitwise operators are int-only (`true & false` -> `cannot apply '&' to bool and bool`). Use `&&`/`and`, `\|\|`/`or` for logic |
| `~x` is logical not | No: `~` is bitwise NOT, int-only (`~5` -> `-6`); `!x` / `not x` is logical (`!5` -> `false`) |
| `1 << 64` shifts everything away | Shift counts are taken mod 64: `1 << 64` -> `1`, `1 << -1` -> `-9223372036854775808`. `>>` is arithmetic: `-8 >> 1` -> `-4` |
| `1e3` is an int | It is a FLOAT: `type(1e3)` -> `float` (prints `1000`); `1 == 1e0` style numeric equality still holds (`1e3 == 1000` -> `true`). `1e` is INT(1) + IDENT("e") |
| `const` is just a `let` | Reassignment (including `+=`) is a compile error: `line N: cannot assign to constant 'C'`. Duplicate `const C = ...` keeps the last value |
| Destructuring is structural | Mismatches are runtime errors: `let [a, b] = [1]` errors `cannot destructure array of length 1 into 2 element(s)`; `let {x} = {"y": 1}` errors `key not found: x`. Extra elements/keys are ignored. Patterns nest since v0.8: `let [a, [b, c]] = v` and `let {x, y: {z}} = v` work (a nested shape mismatch errors `cannot destructure int as array` / `... as map`) |
| `'outer: break` needs an outer loop | `break 'outer;` targets the nearest enclosing loop labeled `outer`; an unknown label is a compile error `no enclosing loop labeled 'outer' for 'break'` |
| `7 / 2` is exact | `int / int` truncates toward zero (`7 / 2 == 3`, `-7 / 2 == -3`); `7.0 / 2 == 3.5` |
| `print(4.0)` prints `4.0` | Integral floats print without a decimal point: `4.0` → `4`, `2.0 + 2.0` → `4`; `0.1 + 0.2` → `0.30000000000000004` |
| `{ "a": 1 };` at statement start | `{` in statement position is a BLOCK: parse error `expected ';', found Colon`. Use `let m = { "a": 1 };` |
| `match` arms can be blocks | Arms are expressions only. `_ => { ... }` parses as a MAP literal, not a block |
| `match 2 { 1..5 => ... }` matches 2 | Yes: range patterns test membership (`match 4 { 1..5 => ... }` matches; `1..5` is end-exclusive; `5..=7` includes 5 and 7). Bounds are expressions evaluated in the enclosing scope: `let lo = 10; lo..20` starts at 10. Floats work too (`4.999` matches `1..5`). Literal patterns compare with `==`; any other identifier is a binding (v0.6+) |
| `match 5 { n if n > 2 => ... }` binds 5 | Yes (v0.6+): an identifier pattern binds an arm-scoped name that shadows outer variables, and guards can use it. `_` is the wildcard. Bindings must agree across `\|` alternatives (else a compile error) |
| No wildcard is fine | Without `_`, an unmatched value raises `assertion failed: no matching arm in match` at runtime |
| `import` is per-file | Plain `import "x.nova";` is textual inlining: paths resolve relative to the importing file, each canonical file inlines once, cycles are harmless. `as ns` / `{a, b as c} from` bind only the namespace map / the listed names (no unprefixed leak) |
| `ns` from `as` is special | It is a plain map of the file's top-level definitions: `type(ns) == "map"`, `ns.fn(x)` is sugar for `ns["fn"](x)`, `keys(ns)` works. A bare `fn(x)` after `import "x" as ns;` errors `undefined variable` at runtime |
| `nova fmt` leaves imports alone | It normalizes `ns.member` to `ns["member"]` (the dot is sugar), collapses whitespace in import statements (`import   "x.nova"  as  ns;` -> `import "x.nova" as ns;`), and keeps `1..=5` as written |
| `cc` handles everything | v0.10 `nova cc` compiles match (range patterns, bindings, guards, block arms), closures, try/catch/throw, maps, inclusive ranges, labeled loops, destructuring lets and most builtins to a native exe. Not in the C prelude: the concurrency (`thread_*`), `zip_*`/`gzip_*` and `http_request` builtins (they fail at runtime). HTTPS is VM-only (C backend HTTP is plaintext); Unicode tables stop at Latin-1 |
| `try { }` | `try` needs a `catch e { }` block: `try { ... } catch e { ... }`. Uncaught errors abort the run |
| Old `.novac` runs | v1 bytecode is rejected: `corrupt bytecode: unsupported version 1 (rebuild with nova build)` |
| `&&` / `\|\|` return bools | Mixed: `a && b` → `false` if `a` is falsy, else `b`; `a \|\| b` → `true` if `a` is truthy, else `b`. So `1 && 2 == 2`, `0 && 2 == false`, `0 \|\| 7 == 7`, `1 \|\| 2 == true` |
| Closures mutate the outer variable | They capture locals BY VALUE at creation (`c(), c()` → `1 1`); top-level globals stay late-bound (`f(), g, f()` → `11 11 12`) |
| `for i, x` on a map gives the key as index | No: `i` is the 0-based position, `x` is the key (strings/ranges: `i` is the 0-based index) |
| `a[1]` is 1-based / no negatives | Indexing is 0-based and negative indexes count from the end (`a[-1]` = last) |
| Deep nesting crashes the parser | v0.7 caps at 320: `error: line 1: nesting too deep (max 320)`. Display/equality cap at depth 100 and print `...` |
| `nova doc` header describes the current version | Since 0.10.1 the markdown guide header prints the real version and a current CLI table. `nova help` is the CLI truth |
| `--json` suppresses the program's output | No: `nova run --json` still prints program stdout - the envelope is the FINAL stdout line (`Hello from Nova!` then `{"ok":true}`) |
| Flags after the file still configure the run | No: everything after the file is a script argument - `nova run p.nova --json` leaves `args()` == `[--json]` and no envelope is emitted |
| `try`/`catch` can swallow a limit error | No: `operation limit exceeded (N ops)` and `time limit exceeded (N ms)` bypass the runtime error path - uncatchable |
| `--sandbox --allow-fs` stays fully sandboxed | No: `--sandbox` sets both off, then `--allow-fs` re-enables fs (net stays off). Same for `--allow-net`, and both override `NOVA_SANDBOX=1` |
| `file_exists` is blocked under the sandbox | Yes (since 0.10.1): `file_exists`, `cwd`, `temp_dir` and the host-metadata builtins (`env_all`, `hostname`, `username`, `home_dir`, `exe_path`, `pid`) are gated with the fs builtins, and `import` is blocked too. `args`, `platform`, `arch`, `cpu_count`, `sleep_ms` stay available |
| `NOVA_SANDBOX` can be flipped at runtime | No: it is read exactly once (first capability use), process-wide; only the run flags (`--sandbox`/`--allow-fs`/`--allow-net`) change it per run |
| `nova explain` with no code exits 0 | No: it prints the full code table and exits 1 |
| `nova ast` prints JSON | No: it is a pretty-printed Rust debug tree (AGENTS.md's old `(v0.9)` marker said JSON; the real output is `ExprStmt { ... }`) |
