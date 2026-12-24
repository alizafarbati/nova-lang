# What's new in Nova 0.9

Nova 0.9 turns the CLI into an **agent runtime**: a machine-first CLI surface
(JSON envelopes on `run` / `check` / `disasm`), a stable error-code registry
with `nova explain`, a capability model with per-run flags, VM resource limits
(`--limit-ops` / `--timeout`), and an MCP server (`nova mcp`) so an agent can
drive Nova over stdio JSON-RPC.

Binary self-report: `nova version` -> `nova 0.9.0`.

Every command and output below was executed against `target\release\nova.exe`
built from this tree.

## Agent CLI

`nova help` lists the surface:

```
  nova run [flags] <file>    compile and run a .nova program (or a .novac bytecode file)
      flags: --json  --limit-ops N  --timeout MS  --sandbox  --allow-fs  --allow-net
  nova check [--json] <file.nova>  parse + compile + optimize only
  nova ast <file.nova>       print the parsed AST
  nova disasm [--json] <file>      dump bytecode (.nova or .novac)
  nova explain <CODE>        describe a diagnostic error code
  ...
  nova mcp                   MCP server over stdio
```

### `nova run` flags

```
nova run [--json] [--limit-ops N] [--timeout MS] [--sandbox|--allow-fs|--allow-net] <file|.novac> [args...]
```

- Flags must come **before** the file. Everything after the file is passed to
  the program: `nova run argv.nova --json` leaves `args()` == `[--json]`.
- `--limit-ops N` and `--timeout MS` also accept the `--flag=value` form.
- `.nova` source and `.novac` bytecode both run.

### `nova check`

Parse + compile + optimize only - no execution:

```
$ nova check hello.nova
ok: 1 chunk(s), 0 function(s), 4 instruction(s)

$ nova check --json hello.nova
{"ok":true,"chunks":1,"functions":0,"instructions":4}
```

### `nova ast`

Prints the parsed program as a pretty-printed Rust debug tree (not JSON):

```
$ nova ast hello.nova
[
    ExprStmt {
        expr: Call {
            callee: Var(
                "print",
            ),
            args: [
                Str(
                    "Hello from Nova!",
                ),
            ],
            line: 1,
        },
        line: 1,
    },
]
```

### `nova disasm`

Text dump (unchanged) plus a JSON form, for `.nova` and `.novac`:

```
$ nova disasm hello.nova
--- chunk 0 '<main>' (arity 0, locals 0) ---
0000 GetGlobal(0) ; print
0001 Const(1) ; Hello from Nova!
0002 Call(1)
0003 Pop

$ nova disasm --json hello.nova
{"chunks":[{"name":"<main>","arity":0,"nlocals":0,"code":[{"ip":0,"op":"GetGlobal","line":1},{"ip":1,"op":"Const","line":1},{"ip":2,"op":"Call","line":1},{"ip":3,"op":"Pop","line":1}]}]}
```

Each function is its own chunk with its real name, arity and local count
(`{"name":"add","arity":2,"nlocals":2,"code":[...]}`).

### `nova explain`

```
$ nova explain E0301
Integer division or modulo by zero.

Cause: `n / 0` or `n % 0`.

Fix: guard the divisor: `if d != 0 { q = n / d; }`.
```

- Codes are case-insensitive (`e0301` works).
- No argument prints the whole code table (and exits 1).
- An unknown code prints `unknown error code: E9999` and exits 1.

## JSON contracts

One envelope shape, three commands:

| Command | Success | Failure |
|---|---|---|
| `run --json` | `{"ok":true}` | `{"ok":false,"error":{"code","message","hint"}}` |
| `check --json` | `{"ok":true,"chunks":N,"functions":N,"instructions":N}` | `{"ok":false,"error":{"code","message","hint"}}` |
| `disasm --json` | `{"chunks":[{"name","arity","nlocals","code":[{"ip","op","line"}]}]}` | `{"ok":false,"error":{"code","message","hint"}}` |

`run --json` does **not** suppress program stdout - the envelope is the final
stdout line:

```
$ nova run --json hello.nova
Hello from Nova!
{"ok":true}
```

A runtime failure:

```
$ nova run --json fail.nova
{"ok":false,"error":{"code":"E0301","message":"runtime error in <main> at line 2: division by zero","hint":"Guard the divisor before dividing."}}
```

Exit codes are unchanged: 0 on success, 1 on any error.

## Error-code registry

Every diagnostic carries a stable code (`E0001`..`E0700`) so an agent can
branch on the code instead of matching prose. 40 codes are registered; the
full table lives in the binary (`nova explain`). Representative entries:

| Code | Title |
|---|---|
| E0001 | lexical error |
| E0002 | unexpected end of input |
| E0100 | parse error |
| E0101 | unexpected token |
| E0102 | expected token |
| E0110 | nesting too deep |
| E0201 | undefined variable |
| E0202 | cannot assign to constant |
| E0206 | duplicate declaration |
| E0207 | limit exceeded |
| E0300 | runtime error |
| E0301 | division by zero |
| E0302 | assertion failed |
| E0304 | key not found |
| E0306 | arity mismatch |
| E0307 | type error |
| E0310 | no matching arm in match |
| E0313 | destructuring error |
| E0400 | io error |
| E0401 | net error |
| E0403 | json error |
| E0500 | corrupt bytecode or internal error |
| E0600 | test failure |
| E0700 | command line error |

## Capability model

`src/capabilities.rs` holds process-wide `fs` and `net` gates that
`builtins_io` and `builtins_net` consult before touching the disk or the
network.

- **Default:** both allowed.
- **`NOVA_SANDBOX=1`:** both start disabled (the env var is read exactly once,
  on first use).
- **`--sandbox`:** forces both off for that run.
- **`--allow-fs` / `--allow-net`:** re-enable the named capability - they win
  over `--sandbox` and over `NOVA_SANDBOX=1` for that run.

Gated I/O builtins: `read_file write_file append_file remove_file list_dir mkdir`.
All `net` builtins are gated. `file_exists`, `args`, `cwd` and `temp_dir` are
not gated.

```
$ nova run --sandbox read.nova          # read.nova: print(read_file("Cargo.toml")[0]);
error: runtime error in <main> at line 1: read_file: io: disabled by NOVA_SANDBOX

$ nova run --sandbox --allow-fs read.nova    # runs

$ nova run --sandbox --json read.nova
{"ok":false,"error":{"code":"E0400","message":"runtime error in <main> at line 1: read_file: io: disabled by NOVA_SANDBOX","hint":"Check the path, permissions and sandbox setting."}}
```

Net builtins report `dns_lookup: net: disabled by NOVA_SANDBOX` (envelope code
`E0401`).

## Resource limits

`--limit-ops N` and `--timeout MS` are enforced by the VM
(`set_op_limit` / `set_deadline`):

```
$ nova run --limit-ops 100 spin.nova        # spin.nova = while true { i += 1; }
error: operation limit exceeded (100 ops)

$ nova run --timeout 100 spin.nova
error: time limit exceeded (100 ms)
```

- The op limit triggers at `ops >= N`.
- The deadline is checked every 1024 instructions and reports the **elapsed**
  milliseconds, so the number can differ from the requested timeout by a few ms
  (a JSON run of `--timeout 100` reported `time limit exceeded (99 ms)`).
- Both surface as envelope code `E0300` under `--json`.
- **Uncatchable:** the VM returns them directly, never through the runtime
  error path, so `try { ... } catch e { ... }` cannot swallow them.

## MCP server

`nova mcp` speaks MCP over stdio: JSON-RPC 2.0, `Content-Length` framed on
output (newline-delimited JSON is also accepted on input).

```
> {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"probe","version":"0"}}}
< Content-Length: 141

{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","serverInfo":{"name":"nova","version":"0.9.0"},"capabilities":{"tools":{}}}}
```

Four tools:

| Tool | Arguments | Returns |
|---|---|---|
| `nova_run` | `source` (inline code) or `path` (a .nova file), not both | program stdout plus any error |
| `nova_check` | `path` (required) | chunk/function/instruction counts or the compile error |
| `nova_test` | `target` (dir/file, optional flags) | exit code only - the test report goes to the server's stdout |
| `nova_doc` | - | the builtin catalog JSON (same as `nova doc --json`) |

Example tool result:

```
> {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nova_run","arguments":{"source":"print(6 * 7);"}}}
< {"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"42\n"}],"isError":false}}
```

## Also in this tree (shipped in 0.8)

The 0.8 language work is part of this release too: namespaced and selective
imports, nested destructuring, `..=` source fidelity plus real range patterns,
the C backend's match/closures/try support, the net (9) and text/misc builtins
(175 catalog builtins total), and the REPL line editor. See
`docs/WHATS_NEW_0.8.md`.

## Tests

- `cargo test --release` - **1,135 tests: 1,132 passed + 3 ignored, 0 failed**.
- `nova test tests_nova` - 68 files, **68 passed, 0 failed**.
- `powershell examples\run_all.ps1` - **61 examples, 61 passed, 0 failed**.

## Docs for agents

`docs/AGENTS.md` is the agent-facing guide to this surface (CLI table, JSON
envelopes, exit codes, MCP, sandboxing, limits). It was written against a
0.8.0 baseline and marks 0.9 features with `(v0.9)`; this release makes those
real. Also useful: `docs/CHEATSHEET.md`, `docs/ERRORS.md`, `docs/LLM_GUIDE.md`,
`docs/COOKBOOK.md`.
