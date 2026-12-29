<p align="center">
  <img src="assets/logo.png" width="420" alt="Nova logo">
</p>

# Nova

[![version](https://img.shields.io/badge/nova-0.13.0-blue)](https://github.com/alizafarbati/nova-lang)
[![dependencies](https://img.shields.io/badge/dependencies-0-brightgreen)](Cargo.toml)
[![tests](https://img.shields.io/badge/cargo%20tests-1%2C576%20passing-brightgreen)](CONTRIBUTING.md)
[![CI](https://github.com/alizafarbati/nova-lang/actions/workflows/ci.yml/badge.svg)](https://github.com/alizafarbati/nova-lang/actions/workflows/ci.yml)

**A complete scripting language, compiler and toolchain in one zero-dependency Rust binary.**

Nova is a small dynamically-typed language written from scratch in Rust — no external crates, just
`std`. One `nova` executable contains the lexer, parser, optimizer, bytecode compiler, stack VM,
C and WebAssembly backends, standard library, formatter, test runner, benchmark runner, REPL,
LSP/DAP/MCP servers and package manager.

It is designed for **LLMs and agents first**: a tiny grammar, explicit keywords, teachable error
messages with fuzzy "did you mean" suggestions, machine-readable `--json` output, a self-describing
builtin catalog, capability sandboxing and hard resource limits — while still being a pleasant
language for people.

```powershell
$ cargo build --release
$ .\target\release\nova.exe run examples\fib.nova
fib(0) = 0
...
fib(9) = 34
```

---

## Why Nova

| Pillar | What you get |
|---|---|
| **LLM-native** | Tiny consistent grammar · `f"..."` strings · `match` expressions · maps + JSON first-class · self-describing `nova doc --json` · graded 60-task corpus · curated prompt/guide docs |
| **Agent runtime** | JSON envelopes on `run`/`check`/`disasm` (with multi-error `diagnostics` + `column` on `check --json`) · stable error codes + `nova explain` · MCP server (`nova_run` with `dry_run` and `limit_mem`, `nova_check`, `nova_test`, `nova_doc`) · `--sandbox` / `--allow-fs-read[=DIR]` / `--allow-fs-write[=DIR]` / `--allow-net` / `--dry-run` capabilities · `--limit-ops` / `--limit-mem` / `--timeout` VM limits |
| **Batteries included** | 192 documented builtins: strings, arrays, maps, JSON, regex (hand-rolled engine), crypto hashes, encoding, file IO, paths, time, system, bits, TCP/HTTP(S), CSV/text, formatting, zip/gzip, threads/channels |
| **Real toolchain** | Formatter · test runner (coverage, filters, JSON) · bench runner · line-level profiler · REPL with Tab-completion line editor · LSP · DAP debugger · package manager · `.novac` bytecode files |
| **Two native backends** | `nova cc` transpiles to C99 and builds a native executable with gcc (full stdlib parity) · `nova wasm` emits a self-contained WASI WebAssembly module (77 builtins including JSON, SHA-256/HMAC/CRC-32/Adler-32, regex, IEEE `pow`, and Unicode case/trim) · offline browser playground in `playground/` |
| **Embeddable** | `libnova` Rust crate: `Engine` API with eval/call, output capture, interrupts, op/deadline limits |
| **Hardened** | Fuzz-tested parser/VM/serializer (zero panics across fuzz rounds) · recursion and display depth caps · cycle collector · CRC32 bytecode validation |

---

## Install (one command)

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/alizafarbati/nova-lang/main/scripts/install.ps1 | iex
```

**Linux (`x86_64`) / macOS (`arm64`):**
```sh
curl -fsSL https://raw.githubusercontent.com/alizafarbati/nova-lang/main/scripts/install.sh | sh
```

*(Installers verify `SHA256SUMS.txt` when published by the release. On other architectures, or to build locally, run `cargo install --git https://github.com/alizafarbati/nova-lang.git` or `.\scripts\install.ps1 -FromSource`.)*

### One-command quick start
```powershell
nova doctor                               # check PATH & optional tools (gcc, node, git, wasmtime)
nova -e 'print("  hi  ".trim().upper())'  # run inline code without creating a file
nova new hello                            # scaffold nova.toml + src/main.nova + tests/main_test.nova
cd hello; nova run src\main.nova          # run it (and `nova test` to test it)
nova completions powershell               # tab completions (powershell | bash | zsh | fish)
```

### Build from source

Requirements: Rust (stable) and — only for `nova cc` — `gcc`.

```powershell
cargo build --release
# binaries:
#   target\release\nova.exe        (CLI)
#   target\release\libnova.rlib    (library crate for embedding)
```

> **Toolchain note.** The repository ships no `rust-toolchain.toml`, so `cargo build --release`
> works with whatever stable toolchain you have on Linux, macOS or Windows. On the reference
> Windows machine the MSVC linker has no Windows SDK, so builds there use the GNU toolchain via a
> local rustup override (`rustup override set stable-x86_64-pc-windows-gnu`, stored in
> `~/.rustup/settings.toml`, outside the repo).

Verify the install:

```powershell
.\target\release\nova.exe version     # nova 0.13.0
cargo test --release                  # 1,576 passed, 0 failed, 5 ignored
```

---

## Quick tour

```nova
// hello.nova
print("Hello from Nova!");
```

```nova
// structs, type hints, arithmetic and bitwise operators
struct Point { x, y };
let p = Point(1, 2);
p.x += 10;
print(p);                                  // {"x": 11, "y": 2}

const LIMIT = 3;
let n: int = 5;                            // optional hints: compile-time literal check
fn add(a: int, b: int) -> int { return a + b; }
print(add(n, 2));                          // 7
print(1e3, 7.5 % 2, 2 ** 10);              // 1000 1.5 1024
```

```nova
// patterns, guards, block arms, destructuring, labels, exceptions, closures
'search: for i in 0..5 {
    for j in 0..5 { if i * j == 6 { print("hit", i, j); break 'search; } }
}                                          // hit 2 3

let [lo, hi] = [1, 10];
let [a, [b, c]] = [1, [2, 3]];
print(lo, hi, a, b, c);                    // 1 10 1 2 3

fn classify(v) {
    return match v {
        0 => { "zero" },                   // block arm: its trailing expression is the value
        1 | 2 => "small",
        n if n < 0 => "negative",
        n => "big:" + str(n),
    };
}
print(classify(0), classify(2), classify(-3), classify(42));   // zero small negative big:42

try { throw "boom"; } catch e { print("caught", e); }           // caught boom
try { print(1 / 0); } catch e { print(e); }                    // division by zero

let inc = fn(n) { n + 1 };
print(map([1, 2, 3], inc));                            // [2, 3, 4]
print(filter([1, 2, 3, 4], fn(n) { n % 2 == 0 }));     // [2, 4]
print(reduce([1, 2, 3, 4], 0, fn(acc, n) { acc + n })); // 10
print(f"answer = {6 * 7}");                            // answer = 42
```

```nova
// imports: relative paths, inlined once; namespace and selective forms
import "utils.nova";                      // plain: brings all top-level names
import "utils.nova" as utils;             // namespace map: utils.helper(...)
import { helper, WIDTH as W } from "layout.nova";   // selective with rename
```

More programs live in [`examples/`](examples) — 68 runnable files, from Brainfuck and
Mandelbrot to a JSON pipeline, Dijkstra, a Sudoku solver and mini-Lisp.

---

## CLI

Run `nova help` for the built-in summary.

| Command | Description |
|---|---|
| `nova run [flags] <file>` | Compile + run a `.nova` source or `.novac` bytecode file. Flags: `--json`, `--coverage`, `--limit-ops N`, `--limit-mem BYTES`, `--timeout MS`, `--dry-run`, `--sandbox`, `--allow-fs`, `--allow-fs-read[=DIR]`, `--allow-fs-write[=DIR]`, `--allow-net`, `--allow-env`, `--allow-process`, `--allow-threads`, `--audit-caps`, plus the global `--typecheck[=dynamic|gradual|strict]` (flags precede the file; later tokens become program `args`) |
| `nova eval [flags] <code>` / `nova -e <code>` | Run inline Nova code with the same run flags (e.g. `nova -e 'print("hi")'`) |
| `nova new <project-dir>` | Scaffold a ready-to-run project (`nova.toml` with gradual typing, `src/main.nova`, `tests/main_test.nova`, `.gitignore`); refuses non-empty directories |
| `nova doctor [--json]` | Check PATH and probe optional companion tools (`gcc`, `node`, `wasmtime`, `git`, `python`, `openssl`) |
| `nova completions <powershell\|bash\|zsh\|fish>` | Print tab completions for all subcommands and flags |
| `nova profile <file>` | Run once and print top-20 hottest source lines + total ops |
| `nova check [--json] <file>` | Parse + compile + optimize only; prints chunk / function / instruction counts |
| `nova ast <file>` | Print the parsed AST |
| `nova disasm [--json] <file>` | Dump bytecode (`.nova` or `.novac`) |
| `nova explain <CODE>` | Explain a diagnostic code (`E0001`…`E0812`, 54 codes); with no argument list all codes |
| `nova build <file> [-o out.novac]` | Compile to a validated `.novac` bytecode file (CRC32 + versioned format) |
| `nova fmt [--check] <file>` | Canonical lossless formatter (comments preserved, f-strings re-sugared, number bases/underscores/raw strings/escapes preserved, idempotent) |
| `nova test [dir\|file] [flags]` | Discover and run `*_test.nova`. Recognised flags: `--json`, `--coverage`; additional flags go **inside the target argument**: `nova test "tests_nova --filter struct --list"` (also `--fail-fast`) |
| `nova bench [pattern] [--runs N] [--json] [--compare <base>]` | In-process benchmark runner for `bench/**/*.nova` with baseline comparison |
| `nova cc <file> [-o out.exe] [--emit-c]` | AST → C99 transpiler, builds a native executable with `gcc` |
| `nova wasm <file> [-o out.wasm]` | Compile to a WASI preview1 WebAssembly module (77 pure builtins) |
| `nova pkg init\|add\|remove\|list\|install\|publish\|search` | Zero-dependency package manager (`nova.toml`, `nova.lock`, local registry, `nova_modules/`) |
| `nova lsp` | Language server over stdio: diagnostics, hover, completion, formatting, references, rename, quick fixes, semantic tokens, workspace symbols, signature help |
| `nova dap` | Debug Adapter Protocol server over stdio: breakpoints (live set/clear), step, pause, stack, scopes, variables, evaluate |
| `nova mcp` | MCP server over stdio exposing `nova_run` (with `dry_run` and `limit_mem`), `nova_check`, `nova_test`, `nova_doc` |
| `nova repl` | Interactive REPL (persistent globals, meta-commands, Tab-completion line editor on a TTY) |
| `nova doc [--json\|--html] [-o file]` | Builtin catalog: JSON, markdown guide, or a self-contained searchable HTML page |
| `nova gen-guide [--html] [-o file]` | Regenerate the language guide from the builtin catalog |
| `nova version` / `nova help` | Show version / usage |
| `nova <file>` | Shorthand for `nova run <file>` |

**Environment variables**

| Variable | Effect |
|---|---|
| `NOVA_SANDBOX=1` | Default-deny all 6 capabilities (`fs.read`, `fs.write`, `net.connect`, `env.read`, `process.spawn`, `threads.create`); individual `--allow-*` flags re-enable per run (`--allow-fs-read=DIR` / `--allow-fs-write=DIR` scope to a directory; `--audit-caps` records decisions) |
| `NOVA_TYPECHECK` | Default `--typecheck` mode: `dynamic`, `gradual`, or `strict` |
| `NOVA_DRY_RUN=1` | Same as `--dry-run`: virtual FS/net diff overlay without side effects |
| `NOVA_LIMIT_MEM` | Same as `--limit-mem`: VM-accounted heap cap (uncatchable `E0317`) |
| `NOVA_MCP_ROOT` | Workspace root for the `nova mcp` `nova_run` `path` argument (default: server cwd) |
| `NOVA_MCP_UNSAFE=1` | Drop the sandbox and limits that `nova mcp` `nova_run` applies by default |
| `NOVA_NO_OPT=1` | Disable the bytecode optimizer |
| `NOVA_OPT_TRACE=1` | Print optimizer statistics to stderr |
| `NOVA_REGISTRY` | Override the local package registry directory (default `~/.nova/registry`) |
| `NOVA_FUZZ_N` | Multiplier for the fuzz test suite (`tests/fuzz_lang.rs`) |

**Coverage & profiling**

```text
$ nova run --coverage examples/fib.nova
...
line 9: 143
line 10: 130
covered 5/5 lines (100.0%)
branches covered 4/4 (100.0%)

$ nova run --json --coverage examples/hello.nova
Hello from Nova!
{"ok":true,"covered":1,"total":1,"percent":100.000,"lines":[{"line":2,"count":4}],"branches":{"covered":0,"total":0,"percent":0.000},"branch_details":[]}
```

---

## Builtins — 192 documented

`nova doc --json` is the authoritative, self-describing catalog (name, signature, description,
category). `nova doc --html -o catalog.html` produces a searchable offline page.

| Category | Count | Category | Count |
|---|---:|---|---:|
| string | 32 | path | 6 |
| math | 26 | random | 5 |
| io | 13 | time | 5 |
| format | 12 | archive (`zip_*`, `gzip_*`) | 4 |
| bits | 11 | http (`http_request`, `url_*`) | 4 |
| system | 10 | json | 4 |
| concurrency (threads + channels) | 9 | misc (`time_ms`, `eprint`, `env`, `uuid4`) | 4 |
| net (TCP, DNS, `http_get`) | 9 | encoding | 6 |
| text (CSV, hex dump, levenshtein…) | 9 | crypto (hashes, hmac, crc32) | 6 |
| map | 6 | array | 5 |
| regex | 6 | **total** | **192** |

- **VM-native primitives** (not in the catalog): `print`, `len`, `push`, `pop`, `str`, `int`,
  `float`, `type`, `assert`, `range`.
- **Compiler-desugared higher-order forms**: `map(iter, fn)`, `filter(iter, fn)`,
  `for_each(iter, fn)`, `reduce(iter, fn)` and `reduce(iter, init, fn)`. Callbacks can be named
  functions, lambdas/closures or builtins. (`map` is also a catalog builtin that builds a map
  value from pairs — arity decides which form is used.)
- **Sandbox-gated groups**: filesystem (`io`), network (`net`, `http`), metadata builtins
  (`env_all`, `hostname`, `username`, `home_dir`, `exe_path`, `pid`, `cwd`, `temp_dir`,
  `file_exists`) and compile-time `import` reads all honour the capability flags.

Explore with `nova doc`, `nova doc --json`, or `nova explain <CODE>`.

---

## For LLMs and agents

Nova was shaped around machine consumers as much as humans.

- **Self-describing surface** — `nova doc --json` lists every builtin; `nova explain <CODE>` and
  the no-arg code table document every error family (`E0001`–`E0812`).
- **JSON output** — `nova run --json`, `nova check --json`, `nova disasm --json`,
  `nova test --json`, `nova bench --json`, `nova run --json --coverage` all append (or emit) a
  single-line JSON envelope.
- **MCP server** — `nova mcp` speaks JSON-RPC 2.0 over stdio with Content-Length framing and
  exposes four tools: `nova_run`, `nova_check`, `nova_test`, `nova_doc`. `nova_run` executes
  sandboxed by default (`--sandbox --limit-ops 50000000 --timeout 15000`), accepts `dry_run`
  and `limit_mem` arguments, and only reads `path` files inside the workspace root
  (`NOVA_MCP_ROOT`, default cwd); set `NOVA_MCP_UNSAFE=1` to opt out.
- **Capabilities & limits** — `--sandbox` (or `NOVA_SANDBOX=1`), `--allow-fs`, `--allow-fs-read[=DIR]`,
  `--allow-fs-write[=DIR]`, `--allow-net`, `--allow-env`, `--allow-process`, `--allow-threads`,
  `--audit-caps`, `--dry-run`, `--limit-ops N`, `--limit-mem BYTES`, `--timeout MS`. Limit
  violations are uncatchable by `try`/`catch`; capability checks are application-level runtime
  policy, not OS isolation.
- **LSP** (`nova lsp`) and **DAP** (`nova dap`) plug into editors; the VS Code extension is in
  [`editors/vscode`](editors/vscode) and a tree-sitter grammar is in
  [`tree-sitter-nova`](tree-sitter-nova).
- **Docs written for generation** — [`docs/PROMPT.md`](docs/PROMPT.md) (system prompt),
  [`docs/LLM_GUIDE.md`](docs/LLM_GUIDE.md) (complete guide), [`docs/CHEATSHEET.md`](docs/CHEATSHEET.md),
  [`docs/ERRORS.md`](docs/ERRORS.md), [`docs/AGENTS.md`](docs/AGENTS.md) (agent-oriented CLI,
  envelopes, sandbox, exit codes).
- **Graded corpus** — [`docs/LLM_TASKS.md`](docs/LLM_TASKS.md) holds 60 tasks (easy → hard) with
  reference solutions and byte-exact expected outputs in [`docs/llm_tasks/`](docs/llm_tasks).

```text
$ nova run --json --sandbox --limit-ops 1000000 script.nova
...program output...
{"ok":true}

$ nova run --json broken.nova
{"ok":false,"error":{"code":"E0101","message":"line 1: unexpected token Semi","hint":"Remove or replace the stray token."}}
```

---

## Embedding

`nova` is also a library crate (`src/lib.rs`). Add it to a Rust project:

```toml
[dependencies]
nova = { path = "../nova-lang" }
```

```rust
let mut engine = nova::Engine::new();
engine.eval("fn sq(x) { return x * x; }")?;
let out = engine.call("sq", vec![nova::value::Value::Int(7)])?;
println!("{}", out);          // 49
```

`Engine` API: `eval`, `call`, `eval_capture`, `get_global`, `globals`, `functions`, `eval_file`,
`reset`, `set_op_limit`, `set_deadline_ms`, `set_interrupt`, `set_output_capture`, `take_output`.
See [`docs/EMBEDDING.md`](docs/EMBEDDING.md) for details and limits.

---

## Architecture

47 source files, ~90,700 lines of dependency-free Rust.

```text
.nova source
   │  lexer.rs ─► parser.rs ─► modules.rs (import expansion)
   │                  │
   │                  ▼
   │            compiler.rs ─► optimizer.rs ─► bytecode.rs (Program / Op / Chunk)
   │                                                │
   │        ┌───────────────────┬───────────────────┼────────────────────┐
   │        ▼                   ▼                   ▼                    ▼
   │      vm.rs           serialize.rs        codegen_c.rs        codegen_wasm.rs
   │   (bytecode VM)      (.novac files)    (C99 → gcc native)   (WASI wasm module)
   │        │
   │        └─ value.rs    dynamic Value (16-byte tagged, reference-counted, cycle collector)
   │           coverage.rs line coverage counters (zero cost when disabled)
   │           capabilities.rs sandbox gates (fs/net)
   │           builtins.rs + builtins_*.rs  192 builtins across 17 modules
   │
   └─ tooling: main.rs (CLI) · cli_dx.rs · repl.rs · fmt.rs · docgen.rs · lsp.rs · dap.rs · mcp.rs
               diagnostics.rs · testrunner.rs · benchcmd.rs · pkg.rs · lib.rs
```

| Area | Files |
|---|---|
| Front end | `lexer.rs` · `ast.rs` · `parser.rs` · `modules.rs` · `typecheck.rs` |
| Compiler | `compiler.rs` · `optimizer.rs` · `bytecode.rs` |
| Runtime | `value.rs` · `vm.rs` · `capabilities.rs` · `coverage.rs` |
| Storage & backends | `serialize.rs` · `codegen_c.rs` · `codegen_wasm.rs` |
| Standard library | `builtins.rs` + `builtin_types.rs` + `builtins_{map,encode,json,crypto,mathx,io,re,fmtx,path,time,system,bits,net,misc,http,threads,zip}.rs` |
| Tooling | `main.rs` · `cli_dx.rs` · `repl.rs` · `fmt.rs` · `docgen.rs` · `lsp.rs` · `dap.rs` · `mcp.rs` · `diagnostics.rs` · `testrunner.rs` · `benchcmd.rs` · `pkg.rs` · `lib.rs` |

Extended documentation lives in [`ARCHITECTURE.md`](ARCHITECTURE.md) and
[`docs/COMPILER_INTERNALS.md`](docs/COMPILER_INTERNALS.md) (pipeline, opcode set, disassembly
walkthroughs, optimizer passes, how to add a builtin or opcode).

```text
$ nova disasm examples/hello.nova
--- chunk 0 '<main>' (arity 0, locals 0) ---
0000 GetGlobal(0) ; print
0001 Const(1) ; Hello from Nova!
0002 Call(1)
0003 Pop
```

**Runtime highlights**

- Stack VM with shared locals stack, zero-allocation user calls, inline integer fast paths, and
  per-site inline caches for globals, map keys and calls.
- Reference-counted `Value` with an automatic cycle collector (trial deletion, triggered when
  live container allocations cross a threshold; `NOVA_GC_THRESHOLD` overrides the base, and
  `value::collect_cycles(roots)` is available to hosts).
- Optimizer: constant folding (VM-exact), peepholes, jump threading, dead-code elimination,
  branch inversion, constant-index folding, proven-identity simplifications, dead-store removal —
  iterated to a fixpoint; differential-tested against the unoptimized bytecode.
- Recursion caps: parser nesting limit 320; display/equality depth 100; iterative `Drop` for deep
  containers (a 100,000-deep structure prints and drops without a stack overflow).

---

## Testing

| Suite | Command | Result |
|---|---|---|
| Cargo test suite (unit ×2 targets + 18 integration suites + doctest) | `cargo test --release` | **1,576 passed**, 0 failed, 5 ignored |
| Language test files (`*_test.nova`) | `nova test tests_nova` | **68 / 68 passed** (default & `--typecheck=gradual`) |
| Golden examples (stdout diff) | `powershell examples\run_all.ps1` | **61 / 61 passed** (default & `NOVA_TYPECHECK=gradual`) |
| Fuzz suite (token soup, mutations, `.novac` corruption, deep nesting, REPL junk) | `cargo test --release --test fuzz_lang` | **25 / 25 passed**, no panics/hangs |
| Benchmarks | `nova bench --runs 5` or `scripts/bench_v6.ps1` | suites `bench/v3`…`v6` |

The fuzz suite is multiplier-driven: `NOVA_FUZZ_N=5 cargo test --release --test fuzz_lang`
runs ~5× more iterations. Examples: `examples/<name>.nova` with expected stdout in
`examples/expected/<name>.out`.

---

## Benchmarks

All measurements are medians with byte-identical output checks; this desktop is noisy, so treat
sub-10% deltas as noise.

| Milestone | Measured effect |
|---|---|
| v0.1 → v0.2 VM rewrite | fib **7.97×**, nested loops **9.77×**, arrays **7.22×**, collatz **6.82×**, primes **6.70×**, loop **6.01×**, strings **3.02×** (`bench/RESULTS.md`) |
| Hash-indexed maps + in-place string concat | `map_build` **9.31×**; string concat became linear (2.98× at 100k chars, 18.5× at 200k) (`bench/RESULTS_V05.md`) |
| Inline caches + hoisted checks | **~1.10–1.12×** geomean across the v6 suite (`const_loop` 1.27–1.36×) |
| Compact 12B `FastOp` + flat global slots + TCO + superinstructions + O(1) zero-alloc `call_slice` + regex/fmt/time caches | **7,181.78 ms → 3,826.00 ms (1.88× overall)** across 38 common benchmarks (40/40 ok; `loop` 6.61×, `regex_scan` 6.00×, `strings` 5.47×, `collatz_big` 4.52×, `collatz` 4.16×, `b_regex` 4.04×, `format_heavy` 2.83×, `bits_builtins` 2.50× median / 2.92× min) |
| v0.13.0 VM wave (unboxed arrays, fused bitwise ops, zero-alloc `path_normalize`) | **4,030.630 ms → 3,642.377 ms (1.11× overall)** across the 40-file suite (all 40 ok, 190/190 checksum lines identical; `bits_builtins` 1.57×, `path_ops` 1.49×, `bitwise_ops` 1.41×; earlier wave run 3,421.431 ms / 1.18×) |

Run `scripts/bench_v6.ps1 -Runs 5` for the current suite, or
`scripts/bench_v3.ps1 -Baseline <old-nova.exe>` to compare two builds.

---

## Limits

Nova aims to be a complete *scripting* language and toolchain, not a systems language.

- **Language model**: dynamically typed by default. Optional type hints are checked at parse
  time for literals; with `--typecheck=gradual` (or `NOVA_TYPECHECK` / `nova.toml [types] mode`)
  a static checker enforces annotations (E0800-E0802), and `--typecheck=strict` adds full
  inference-based checking (E0803-E0812). Generic functions (`fn id<T>(x: T) -> T`) and UFCS
  method calls (`x.f(a)` dispatches to `x["f"](a)` for maps, otherwise `f(x, a)`) work across
  the VM, `.novac`, WASM and C99 backends. There are no traits/macros, no classes or inheritance
  (structs are map constructors with defaults), and imports are inlined at compile time rather
  than dynamic modules. See [`docs/TYPE_SYSTEM_DESIGN.md`](docs/TYPE_SYSTEM_DESIGN.md).
- **C backend (`nova cc`)** supports match, closures, try/catch, maps, labels, destructuring and
  the full builtin prelude — but HTTP is plaintext only there, and float formatting / Unicode
  beyond Latin-1 follow the C prelude's documented limits.
- **WASM backend (`nova wasm`)** emits a self-contained WASI preview1 module with full bytecode
  opcode parity (int/float/bool/string/range/arrays/maps/closures/try-catch-throw/destructuring),
  only importing `wasi_snapshot_preview1.fd_write`, and **77 pure stdlib builtins** (core, map,
  UTF-8 string, array, math, all 11 `bits` ops using native WASM `i64.clz/ctz/popcnt/rotl/rotr`,
  7 pure `mathx` helpers, IEEE `pow`, SHA-256 / HMAC-SHA-256 / CRC-32 / Adler-32, RFC 8259 JSON,
  the backtracking regex engine, and full Unicode `upper`/`lower`/`trim`). Host/IO/net/time/env/
  thread builtins are rejected cleanly at compile time with `wasm: <feature> is not supported by
  the WASM backend yet`. You need a WASI runtime (e.g. Node's `node:wasi`) to execute the output
  module; the offline playground in `playground/` runs prebuilt `.wasm` demos (or any local
  `.wasm`) only.
- **HTTPS** uses Windows SChannel in the VM on Windows (TLS 1.2/1.3, system trust store). On
  Linux/macOS it falls back to the system `openssl` CLI (`s_client` with chain + hostname
  verification); if `openssl` is missing the error says so. The C backend's `http_request` is
  plaintext HTTP only.
- **Regex** is a compact hand-rolled engine: literals, classes, anchors, groups, alternation,
  quantifiers (greedy and lazy), `\d \w \s` and friends. No `\b`, inline flags, or backreferences.
- **Package manager (`nova pkg`)** works with local paths and a local registry directory
  (`~/.nova/registry`, override with `NOVA_REGISTRY`); there is no hosted registry.
  `nova pkg install` validates lockfile `name`/`version` fields, verifies the recorded SHA-256
  before replacing anything, and `copy_dir` refuses symlinks and junctions.
- **Cycle collection**: reference counting frees acyclic data immediately; a trial-deletion
  cycle collector runs automatically when live container allocations cross a threshold
  (geometric growth; `NOVA_GC_THRESHOLD` overrides the base, minimum 100), and
  `value::collect_cycles(roots)` remains available to hosts.
- **Coverage** counts lines and conditional branches (`--coverage`; `--json` adds `branches`
  and `branch_details`). Branch sites are final bytecode `JumpIfFalse`/`JumpIfTrue` IPs, so
  loops, ternary, match guards and range bounds count as branches and optimizer-folded
  branches disappear from the totals.
- **Type-hint annotations** are erased before the AST reaches the compiler, and the formatter
  does not preserve hints inside lambda bodies or match block arms.
- **DAP** has no attach; debugging runs the file fresh, and line numbers refer to post-import
  expanded code.
- **Bytecode files**: `.novac` format v1 is rejected — rebuild with `nova build`.
- **Not included yet**: SQLite bindings and a timezone database.
- **License**: MIT — see [`LICENSE`](LICENSE).

---

## Documentation

| Document | Contents |
|---|---|
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | Source-accurate map of every module and subsystem |
| [`docs/LLM_GUIDE.md`](docs/LLM_GUIDE.md) | Complete language guide written for LLM code generation |
| [`docs/CHEATSHEET.md`](docs/CHEATSHEET.md) | One-page syntax, operators, CLI, REPL commands, gotchas |
| [`docs/COOKBOOK.md`](docs/COOKBOOK.md) | Task-oriented recipes |
| [`docs/ERRORS.md`](docs/ERRORS.md) | Error messages and causes |
| [`docs/AGENTS.md`](docs/AGENTS.md) | Agent/LLM usage: CLI envelopes, limits, MCP, sandbox |
| [`docs/PROMPT.md`](docs/PROMPT.md) | System-prompt snippet for LLMs |
| [`docs/LLM_TASKS.md`](docs/LLM_TASKS.md) + [`docs/llm_tasks/`](docs/llm_tasks) | 60 graded tasks with solutions and goldens |
| [`docs/EMBEDDING.md`](docs/EMBEDDING.md) | Using Nova as a Rust library |
| [`docs/COMPILER_INTERNALS.md`](docs/COMPILER_INTERNALS.md) | Bytecode, disassembly walkthroughs, optimizer, extension guide |
| [`docs/TYPE_SYSTEM_DESIGN.md`](docs/TYPE_SYSTEM_DESIGN.md) | Static type-system design, test matrix and implementation status (`--typecheck`) |
| [`docs/SECURITY_ARCHITECTURE.md`](docs/SECURITY_ARCHITECTURE.md) | Assets, trust boundaries, attack surfaces, six-capability policy, residual risks, OS-isolation guidance, reproducible security tests |
| [`docs/WHATS_NEW_0.13.0.md`](docs/WHATS_NEW_0.13.0.md) | v0.13.0 release notes: UFCS, generics, type narrowing, 77 pure-WASM builtins (JSON, SHA-256/HMAC/CRC-32/Adler-32, regex, pow, Unicode), per-VM capabilities, directory-scoped fs roots, `--dry-run`, `--limit-mem`, lossless fmt, WASM playground, perf; plus post-release one-command DX (`eval`/`-e`, `new`, `doctor`, `completions`, installers, SHA256SUMS) |
| [`docs/WHATS_NEW_0.12.0.md`](docs/WHATS_NEW_0.12.0.md) | v0.12.0 release notes: type checker, WASM parity, agent runtime/MCP hardening, capability security, performance mega-wave |
| [`docs/WHATS_NEW_0.11.0.md`](docs/WHATS_NEW_0.11.0.md) | v0.11.0 release notes: cross-platform CI/releases, openssl TLS fallback, crates.io-ready package, sandbox/MCP deep-test fixes, `NOVA_GC_THRESHOLD` |
| [`docs/WHATS_NEW_0.10.1.md`](docs/WHATS_NEW_0.10.1.md) | Security hardening release notes |
| [`docs/WHATS_NEW_0.10.md`](docs/WHATS_NEW_0.10.md) | 0.10 feature release notes (plus `0.2`–`0.9` history alongside it) |
| [`spec/nova.ebnf`](spec/nova.ebnf) | Grammar (EBNF + lexical rules) |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Build, test, style and PR checklist |
| [`editors/vscode`](editors/vscode) · [`tree-sitter-nova`](tree-sitter-nova) | Editor support and grammar |

---

## Repository layout

```text
nova-lang/
├── src/              47 Rust modules (compiler, VM, stdlib, backends, tooling)
├── tests/            integration + fuzz suites (18 files)
├── tests_nova/       68 language test files (*_test.nova)
├── examples/         68 example programs + 61 golden outputs
├── bench/            benchmark suites v3–v6 + recorded results
├── docs/             language docs, agent docs, graded LLM tasks
├── spec/             EBNF grammar
├── assets/           logo artwork (logo.png transparent, logo-black.png on black), mark, favicon
├── playground/       offline static WASM playground + 5 prebuilt demo modules
├── scripts/          installers (install.ps1, install.sh) + benchmark harnesses
├── editors/vscode/   VS Code extension (syntax, snippets, config)
├── tree-sitter-nova/ tree-sitter grammar + queries
├── ARCHITECTURE.md · CONTRIBUTING.md · README.md
└── Cargo.toml · Cargo.lock · build.bat · .github/workflows/ (ci.yml, release.yml)
```

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md). In short: `cargo build --release`,
`cargo test --release`, `nova test tests_nova` and `examples\run_all.ps1` must stay green; add a
`tests_nova/<topic>_test.nova` file for language features and a golden example for bigger
programs.
