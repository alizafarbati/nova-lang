# Nova for Agents

How an agent (an LLM, an MCP client, or a harness) uses Nova as its execution language.

- **Baseline in this document: nova 0.8.0.** Every command, output, JSON envelope and exit code below was executed against `target\release\nova.exe` when this was written.
- **`(v0.9)` means the feature is not in this tree.** It is landing in parallel, so it is named for orientation but never demonstrated with invented output. Where a `(v0.9)` flag exists today only as an inert argument, the real current behaviour is shown instead.
- Paths: examples use `demo.nova`, `tests\`, `data\`; `nova` stands for the CLI binary (`target\release\nova.exe` in this repo). Shell examples are PowerShell 5.1 (no `&&`; use `;` and `$LASTEXITCODE`). Inside Nova string literals use `/` in paths - `\` is an escape character.

> **Update for nova 0.13.0.** This document was written against 0.8.0; the
> `(v0.9)` labels and the 0.8.0 examples below are historical. Current features:
> one-command installers (`scripts/install.ps1`, `scripts/install.sh`),
> `nova eval`/`-e`, `nova new`, `nova doctor [--json]`,
> `nova completions <powershell|bash|zsh|fish>`,
> and (0.17) the host-side agent runtime: `nova plan`/`apply`/`undo`/`recover`,
> `nova fix`, `nova memory`, `nova flow`, `nova tools`, `nova ai extract`,
> `nova jobs`, `nova agent run|catalog|status|logs` — state lives in
> `.nova-agent/`, see `docs/AGENT_RUNTIME.md`; `nova mcp` now speaks
> newline-delimited JSON-RPC and adds `nova_catalog` (five tools).
> `run`/`check`/`disasm --json`, `--typecheck[=dynamic|gradual|strict]`,
> `--sandbox` with six capability flags (`--allow-fs-read[=DIR]`,
> `--allow-fs-write[=DIR]`, `--allow-fs`, `--allow-net`, `--allow-env`,
> `--allow-process`, `--allow-threads`), directory-scoped fs roots, per-VM
> capability contexts, `--dry-run` (virtual FS/net diff overlay), `--audit-caps`,
> `--limit-ops N`, `--limit-mem BYTES`, `--timeout MS`,
> `--stats`, `--coverage`, `nova mcp` (with `dry_run` and `limit_mem`),
> `nova explain <CODE>`, `nova wasm`, `nova dap`, `nova pkg`. See README,
> `nova help`, `docs/WHATS_NEW_0.13.0.md` (plus §9, the post-release
> one-command DX update) and `docs/SECURITY_ARCHITECTURE.md` for the current
> contract.
>
> **MCP trust model.** `nova_run` runs sandboxed by default (`--sandbox
> --limit-ops 50000000 --timeout 15000`), accepts `path` files only inside the
> workspace root (`NOVA_MCP_ROOT`, default the server's cwd), and writes inline
> source with `create_new` so an existing file is never overwritten.
> `NOVA_MCP_UNSAFE=1` restores the old unrestricted behavior.
>
> **Sandbox scope (0.13.0).** `--sandbox` / `NOVA_SANDBOX=1` denies all six
> capability groups: `fs.read`, `fs.write`, `net.connect`, `env.read`,
> `process.spawn`, `threads.create` (including host-metadata builtins and
> compile-time `import` reads). Grant only what a run needs with `--allow-*`;
> `--allow-fs-read=DIR` / `--allow-fs-write=DIR` scope filesystem access to a
> directory (traversal-safe); `--limit-mem N` caps VM-accounted heap (uncatchable
> `E0317`); `--dry-run` overlays virtual FS/net and reports diffs without side
> effects; `--audit-caps` records allow/deny events. These checks are
> **application-level policy inside the Rust runtime, not OS isolation** — for
> hostile native code use an OS/VM sandbox (see `docs/SECURITY_ARCHITECTURE.md`).

---

## 0. TL;DR for agents

1. `nova check prog.nova` gates every generation; `nova run prog.nova` executes. Both exit 0 or 1.
2. Exit code is the contract - scripts can print the word `error:` themselves.
3. Machine-readable output exists today for `test`, `bench` and `doc` (`--json`). `run`/`check`/`disasm --json` are `(v0.9)`.
4. `NOVA_SANDBOX=1` is the only capability control in 0.8.0: it blocks file and network builtins (all-or-nothing). `--sandbox`/`--allow-fs`/`--allow-net` are `(v0.9)`.
5. There are no per-process CPU/time limits in 0.8.0 (`--limit-ops`/`--timeout` are `(v0.9)`); enforce them from the OS when running untrusted code.

---

## 1. Toolchain surface

| Command | Status | What an agent uses it for |
|---|---|---|
| `nova run <file>` | 0.8.0 | execute `.nova` source or `.novac` bytecode |
| `nova check <file.nova>` | 0.8.0 | parse + compile + optimize only - the fast gate before `run` |
| `nova ast <file>` | (v0.9) | dump the AST as JSON |
| `nova disasm <file>` | 0.8.0 | dump bytecode for `.nova` or `.novac` |
| `nova explain <code>` | (v0.9) | human-readable explanation of an error code |
| `nova test [dir\|file] [--json]` | 0.8.0 | run `*_test.nova` files (or one file) |
| `nova bench [pattern] [--runs N] [--json]` | 0.8.0 | time `bench/**/*.nova` |
| `nova doc [--json\|--html] [-o file]` | 0.8.0 | builtin reference (175 entries in 0.8.0) |
| `nova fmt [--check] <file.nova>` | 0.8.0 | format source / verify formatting |
| `nova mcp` | (v0.9) | MCP server - see section 3 |
| `nova repl` | 0.8.0 | interactive session (works line-by-line on piped stdin) |
| `nova build <file.nova> [-o out.novac]` | 0.8.0 | compile to bytecode artifact |
| `nova cc <file.nova> [-o out.exe] [--emit-c]` | 0.8.0 | transpile to C99 and build a native exe (needs `gcc`) |
| `nova lsp` | 0.8.0 | language server over stdio (LSP 3.17 subset) |
| `nova gen-guide [--html] [-o file]` | 0.8.0 | regenerate the language guide |
| `nova version` | 0.8.0 | version line |

`nova <file>` is shorthand for `nova run <file>`. Bare `nova` prints usage and exits 1; `nova help` prints usage and exits 0.

### 1.1 Reference program used throughout

```nova
// demo.nova
fn fib(n) {
    if n < 2 { return n; }
    return fib(n - 1) + fib(n - 2);
}
print(fib(10));
```

### 1.2 run / check / disasm

```
> nova check demo.nova
ok: 2 chunk(s), 1 function(s), 24 instruction(s)

> nova run demo.nova
55
```

`disasm` accepts source or `.novac`:

```
> nova disasm demo.nova
--- chunk 0 '<main>' (arity 0, locals 0) ---
0000 GetGlobal(0) ; print
0001 GetGlobal(1) ; fib
0002 Const(2) ; 10
0003 Call(1)
0004 Call(1)
0005 Pop
--- chunk 1 'fib' (arity 1, locals 1) ---
...
```

**`nova ast` is `(v0.9)`.** In 0.8.0 `ast` is not a subcommand - it falls through to file shorthand: `nova ast demo.nova` fails with `error: cannot read 'ast': The system cannot find the file specified. (os error 2)`.

### 1.3 build

```
> nova build demo.nova -o demo.novac
built demo.novac (147 bytes)

> nova run demo.novac
55
```

The default output is the input path with `.novac` appended (`.nova` replaced). Bytecode is versioned with a CRC; a corrupt file is rejected at decode time.

### 1.4 fmt

```
> nova fmt --check demo.nova
demo.nova: not formatted        (exit 1)
```

`--check` is an exact byte comparison against `nova fmt` output and exits 0 when the file is already formatted. It is also a strictly idempotent formatter. Beware: redirecting `nova fmt` output through PowerShell (`Out-File`, `Set-Content`) rewrites line endings, and the converted file will then fail `--check`. Write the bytes unchanged.

### 1.5 test

```
> nova test tests --json
{"passed":1,"failed":0,"total":1,"elapsed_ms":0.853,"tests":[{"file":"math_test.nova","ok":true,"error":null,"ms":0.542}]}
```

A directory target discovers `*_test.nova` recursively (a file in `tests\nested\` appears as `nested/extra_test.nova`); a file target runs that one file. Human output for a failing test:

```
> nova test tests\failing_test.nova
FAIL failing_test.nova (1.311 ms)
    runtime error in <main> at line 3: assertion failed: deliberately wrong

0 passed, 1 failed, 1 total in 1.643 ms
```

Exit code is 0 only when every test passes.

### 1.6 bench

```
> nova bench fib --runs 1 --json
121393
{"total":1,"failed":0,"benches":[{"name":"fib","path":"bench/fib.nova","ok":true,"median_ms":73.067,"min_ms":73.067,"runs":[73.067],"error":null}]}
```

The benchmarked program's own output (`121393`) is printed first: the JSON envelope is the **last line** of stdout. Times vary per machine and run.

### 1.7 doc

```
> nova doc --json
[
  {
    "name": "split",
    "signature": "split(s, sep) -> array",
    "description": "Split string s on the non-empty separator sep into an array of substrings.",
    "category": "string"
  },
  ...
]
```

A pretty-printed array (about 39 KB in 0.8.0). Categories present: `string`, `array`, `math`, `misc`, `map`, `encoding`, `json`, `crypto`, `random`, `io`, `regex`, `format`, `path`, `time`, `system`, `bits`, `net`, `text`. `nova doc` without flags prints the Markdown guide; `--html` emits the HTML page; `-o file` writes it.

### 1.8 repl

```
> "let x = 6 * 7;`nx;`n" | nova repl
42
```

(the escapes in that string are PowerShell newlines). Useful for quick expression probes; state persists across lines in one session.

### 1.9 cc

```
> nova cc demo.nova --emit-c
cc: wrote demo.c

> nova cc demo.nova -o demo.exe
cc: built demo.exe

> .\demo.exe
55
```

Requires `gcc` on `PATH` (verified with gcc 16.1.0). `--emit-c` only writes `demo.c`. Map literals are not supported by the C backend yet.

---

## 2. JSON envelopes

| Command | Status | Notes |
|---|---|---|
| `nova test --json` | 0.8.0 | one-line envelope on stdout |
| `nova bench --json` | 0.8.0 | envelope is the **last** line (program output precedes it) |
| `nova doc --json` | 0.8.0 | multi-line, pretty-printed array |
| `nova run --json` | (v0.9) | not in this tree |
| `nova check --json` | (v0.9) | not in this tree |
| `nova disasm --json` | (v0.9) | not in this tree |

For the `(v0.9)` rows, 0.8.0 does not reject the flag - it forwards it to the script: `nova run args.nova --json -x` with `print(args());` prints `[--json, -x]`, and `run`/`check`/`disasm` still emit their normal human output. Do not parse them as JSON today.

### 2.1 `test --json` schema

```json
{
  "passed": 0, "failed": 1, "total": 1, "elapsed_ms": 0.734,
  "tests": [
    {"file": "failing_test.nova", "ok": false,
     "error": "runtime error in <main> at line 3: assertion failed: deliberately wrong",
     "ms": 0.555}
  ]
}
```

`error` is `null` when `ok` is true. Exit code 0 iff `failed == 0`.

### 2.2 `bench --json` schema

```json
{
  "total": 1, "failed": 0,
  "benches": [
    {"name": "fib", "path": "bench/fib.nova", "ok": true,
     "median_ms": 73.067, "min_ms": 73.067, "runs": [73.067], "error": null}
  ]
}
```

Parse the last stdout line in PowerShell: `(& nova bench fib --runs 1 --json | Select-Object -Last 1) | ConvertFrom-Json`.

### 2.3 `doc --json` schema

Array of `{"name": string, "signature": string, "description": string, "category": string}`.

---

## 3. MCP server - `nova mcp` (v0.9)

`nova mcp` will serve Nova over the Model Context Protocol, exposing `nova_run`, `nova_check`, `nova_test` and `nova_doc`.

**Not in this tree.** In 0.8.0 `mcp` is not a subcommand - `nova mcp` falls through to file shorthand and fails with `error: cannot read 'mcp': ...`. Until it lands, give an agent access by one of:

1. Calling the CLI (`nova run` / `check` / `test --json`) from the harness.
2. Embedding the library - `Engine` (section 6, `docs\EMBEDDING.md`).
3. Parsing the JSON envelopes (section 2).

---

## 4. Sandbox and capability flags

### 4.1 What exists today: `NOVA_SANDBOX`

`NOVA_SANDBOX=1` disables the filesystem and network builtins for the whole process. It is all-or-nothing and read at every call:

```powershell
$env:NOVA_SANDBOX="1"
nova run untrusted.nova
Remove-Item Env:\NOVA_SANDBOX
```

With `untrusted.nova`:

```nova
write_file("proof.txt", "hello");
```

```
error: runtime error in <main> at line 1: write_file: io: disabled by NOVA_SANDBOX
(exit 1)
```

```nova
let h = tcp_connect("127.0.0.1", 9);
```

```
error: runtime error in <main> at line 1: tcp_connect: net: disabled by NOVA_SANDBOX
(exit 1)
```

Without the variable the same `write_file("proof.txt", "hello")` succeeds and prints `wrote: hello`. `NOVA_SANDBOX` does **not** limit CPU, memory or wall time - it only removes file and network access.

### 4.2 Capability flags `(v0.9)`

`--sandbox`, `--allow-fs[=path]`, `--allow-net` are planned for a per-capability model. They are not in this tree: in 0.8.0 they are passed through to the script unchanged - `nova run flags.nova --sandbox --allow-fs=x` with `print("args=" + str(args()));` prints `args=[--sandbox, --allow-fs=x]`. Use `NOVA_SANDBOX=1` today.

### 4.3 `NOVA_NO_OPT`

`NOVA_NO_OPT=1` skips the bytecode optimizer (set it before `run`, `check` or `disasm`). Useful when you need to see unoptimized bytecode; not a security control.

---

## 5. Resource limits - `(v0.9)` flags, OS limits today

`--limit-ops N` (instruction budget) and `--timeout MS` are not in this tree.

Today, bound a Nova process from the outside:

```powershell
$p = Start-Process -FilePath .\target\release\nova.exe -ArgumentList "run","spin.nova" -PassThru -NoNewWindow
if (-not $p.WaitForExit(2000)) { $p.Kill(); "killed after 2s" }
```

With `spin.nova` = `while true { }` this prints `killed after 2s`. Related real limits inside the language: network builtins default to a 5 s connect timeout and 5 s read/write timeouts; `set_timeout(handle, ms)` tunes a TCP handle (`0` = block forever). Recursion is heap-bounded, not stack-bounded.

---

## 6. Embedding via Engine

Nova is also a library crate (zero external dependencies). The public surface, from `docs\EMBEDDING.md`:

| Item | Signature |
|---|---|
| `Engine::new` | `fn() -> Engine` - session with all builtins |
| `Engine::eval` | `fn(&mut self, src: &str) -> Result<(), String>` |
| `Engine::call` | `fn(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String>` |
| `Engine::get` / `get_global` | borrow a global by name / owned snapshot |
| `Engine::globals` / `functions` | `Vec<(String, Value)>` / `Vec<(String, usize)>` |
| `Engine::eval_file` | `fn(&mut self, path: &str) -> Result<(), String>` |
| `Engine::reset` | drop session state, keep builtins |
| `Engine::vm` | read-only access to the VM |
| `nova::compile` / `nova::run` | free functions: source → `bytecode::Program` / run on a fresh VM |

Verified minimal program (compiled and run against this tree):

```rust
use nova::value::Value;

fn main() -> Result<(), String> {
    let mut engine = nova::Engine::new();
    engine.eval("fn sq(x) { return x * x; }")?;
    let out = engine.call("sq", vec![Value::Int(7)])?;
    println!("sq(7) = {}", out.display());
    Ok(())
}
```

```
sq(7) = 49
```

`Value` is `!Send + !Sync` (Rc-backed): keep an `Engine` on one thread. `Engine::call` is a convenience bridge (it compiles a tiny program per call), not a zero-cost ABI. Full details and limitations: `docs\EMBEDDING.md`.

---

## 7. Errors, exit codes and explain

Nova messages are text, with no numeric error codes in 0.8.0:

| Situation | Output | Exit |
|---|---|---|
| compile error | `error: line 1: unexpected token Semi` | 1 |
| runtime error | `error: runtime error in <main> at line 1: division by zero` | 1 |
| missing file | `error: cannot read 'nope.nova': The system cannot find the file specified. (os error 2)` | 1 |
| `test` with a failing test | envelope / `FAIL ...` | 1 |
| success | program output / `ok: ...` | 0 |

Match on the message text (the catalogue is `docs\ERRORS.md`) and on the exit code - stdout is program-controlled and may contain anything, including the word `error:`.

**`nova explain <code>` is `(v0.9)`.** In 0.8.0 `nova explain E0001` is treated as a file name: `error: cannot read 'explain': ...`.

---

## 8. Agent workflow recipes

### Recipe 1 - Code-generation loop (write → check → run)

```powershell
& nova check demo.nova
if ($LASTEXITCODE -ne 0) {
    "compile gate failed - return stderr to the model and regenerate"
} else {
    & nova run demo.nova
}
```

```
ok: 2 chunk(s), 1 function(s), 24 instruction(s)
55
```

Rules: gate on `check` before spending a `run`; feed the exact `error: line N: ...` text back into the next generation; require a clean exit before accepting code. `check` catches syntax/compile errors only - see Recipe 4 for behaviour.

### Recipe 2 - Data pipeline (JSONL in → JSON out)

`data\users.jsonl`:

```json
{"name":"ada","active":true}
{"name":"bob","active":false}
{"name":"cy","active":true}
```

`pipeline.nova`:

```nova
// parse JSONL, keep active users, emit a JSON summary
let active = [];
for line in lines(read_file("data/users.jsonl")) {
    if trim(line) == "" { continue; }
    let u = json_parse(line);
    if u["active"] { push(active, u); }
}
let names = [];
for u in active { push(names, u["name"]); }
print(json_stringify({"count": len(active), "names": names}));
```

```
> nova run pipeline.nova
{"count":2,"names":["ada","cy"]}
```

Gotcha (verified): `json_parse` rejects a UTF-8 BOM - `json_parse: unexpected character '\u{feff}' at byte 0`. PowerShell 5.1's `Set-Content -Encoding utf8` writes a BOM, so generate JSON inputs with `[IO.File]::WriteAllText()` (or `-Encoding ascii`) when the consumer is Nova.

### Recipe 3 - Tool-calling router

`router.nova`:

```nova
fn route(raw) {
    if !json_valid(raw) { return "error: invalid json"; }
    let req = json_parse(raw);
    let tool = get(req, "tool");
    return match tool {
        "add" => str(get(req, "a") + get(req, "b")),
        "echo" => str(get(req, "text")),
        _ => "error: unknown tool " + str(tool)
    };
}
print(route("{\"tool\":\"add\",\"a\":2,\"b\":3}"));
print(route("{\"tool\":\"echo\",\"text\":\"hi\"}"));
print(route("{\"tool\":\"nope\"}"));
print(route("{oops"));
```

```
> nova run router.nova
5
hi
error: unknown tool nope
error: invalid json
```

Validate with `json_valid` before `json_parse`; `match` on the tool name with a `_` fallback keeps unknown tools from crashing the router. The process still exits 0 here - a router that must signal failure should call `exit(1)` (the `exit(code) -> never` builtin sets the process exit code: `exit(3);` gives `$LASTEXITCODE` 3) or let an error escape.

### Recipe 4 - Test-driven loop

`tests\math_test.nova`:

```nova
fn add(a, b) { return a + b; }
assert(add(2, 3) == 5, "add");
assert(add(-1, 1) == 0, "add neg");
```

```powershell
$r = (& nova test tests --json | Select-Object -Last 1) | ConvertFrom-Json
if ($r.failed -gt 0) { exit 1 }
```

```
{"passed":1,"failed":0,"total":1,"elapsed_ms":0.853,"tests":[{"file":"math_test.nova","ok":true,"error":null,"ms":0.542}]}
```

A failing test file returns the same envelope with `"ok":false` and the assertion text in `error`, plus exit 1. The `tests` array holds one entry per `*_test.nova` file that ran.

### Recipe 5 - Safe untrusted execution

```powershell
$env:NOVA_SANDBOX="1"
$p = Start-Process -FilePath .\target\release\nova.exe -ArgumentList "run","untrusted.nova" -PassThru -NoNewWindow
if (-not $p.WaitForExit(5000)) { $p.Kill(); "killed after 5s" }
Remove-Item Env:\NOVA_SANDBOX
```

- `NOVA_SANDBOX=1` removes file and network access (section 4).
- `WaitForExit(ms)` + `Kill()` supplies the wall-clock bound that `--timeout` will provide `(v0.9)`.
- Capture and inspect stdout/stderr and the exit code before trusting anything the code produced.
- When `--sandbox`/`--allow-fs`/`--allow-net` and `--limit-ops`/`--timeout` land `(v0.9)`, prefer them for per-capability and instruction-budget control; today the environment variable plus the OS kill is the complete story.

---

## 9. Agent anti-patterns

| Don't | Do |
|---|---|
| Parse `run`/`check`/`disasm` output as JSON | Use `test`/`bench`/`doc` `--json` today; wait for `(v0.9)` envelopes for the others |
| Assume `--sandbox` or `--timeout` are enforced | They land in `args()` in 0.8.0; use `NOVA_SANDBOX=1` + OS timeout |
| Pass flags after the script path expecting the CLI to consume them | The CLI consumes only its own subcommand args; everything else is the script's `args()` |
| Trust `error:` on stdout | Trust the exit code, then read stderr |
| Feed BOM-prefixed JSON to `json_parse` | Write JSON without a BOM |
| Run untrusted code with fs/net available | `NOVA_SANDBOX=1` and an OS-level time limit |
