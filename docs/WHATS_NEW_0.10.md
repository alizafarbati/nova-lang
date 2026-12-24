# What's new in Nova 0.10.0

The "everything" release: a package manager, real concurrency, an IDE debugger,
a WebAssembly target, an HTTP client, and a C backend that finally matches the VM.

## New toolchain commands

| Command | What it does |
|---|---|
| `nova pkg init/add/remove/list/install/publish/search` | Zero-dependency package manager. Registry- or path-based deps, checksum-verified installs, `nova_modules/<name>/` resolution for plain `import "name";` |
| `nova dap` | Debug Adapter Protocol server over stdio: breakpoints (set/clear live), stop-on-entry, next/step, pause, threads, stackTrace, scopes, variables, evaluate |
| `nova wasm <file.nova> [-o out.wasm]` | Compiles to a WASI preview1 WebAssembly command module (hand-rolled binary emitter + interpreter backend, zero crates) |

## New stdlib

- **HTTP client:** `http_request`, `url_parse`, `url_encode_component`, `url_decode_component` - HTTP/1.1 with Content-Length and chunked bodies, redirects, response map `{status, headers, body}`. On Windows builds HTTPS goes through SChannel (TLS 1.2/1.3, system trust store); other platforms get a clear `https not supported (no TLS backend on this build)` error.
- **Concurrency:** 9 thread/channel builtins - threads run Nova source on their own VM, channels carry JSON text, `thread_join` returns the thread's result map.
- **Archive:** 4 zip/gzip builtins (`zip_create`, `zip_extract`, `gzip_compress`, `gzip_decompress`) with a from-scratch DEFLATE/inflate implementation.
- **192 builtins total** across strings, arrays, maps, JSON, regex, crypto, math, encoding, IO, path, time, system, bits, net, misc, format, HTTP, concurrency and archive.

## C backend parity

The C99 backend now implements the full builtin set in its prelude and matches the
bytecode VM byte-for-byte on the whole example corpus - including match
expressions, closures and try/catch/throw - and supports inclusive ranges,
labeled break/continue, destructuring lets and map-literal globals.

## Debugging

The VM gained a debug-hook API (breakpoints, pause, single-step, frame/local
inspection) that the DAP adapter drives; `nova dap` plugs into any DAP-capable editor.

## Testing

The project's cargo suites, tests_nova files, golden examples, fuzz rounds,
package-manager tests, DAP harness session and WASI execution tests all pass on
this release.

## In-tree follow-ups (same 0.10.0 development line)

Features added after the original 0.10.0 cut, present in this tree:

- **Engine v3** (`src/lib.rs`): `set_output_capture` / `take_output` / `eval_capture`,
  `set_interrupt(Arc<AtomicBool>)`, op and deadline limits on the embedding API.
- **Match v2** (`compiler.rs`): binding patterns (arm-scoped locals), guards over bindings,
  block arms with a trailing expression, non-exhaustiveness warning at compile time, and a
  C-backend fix so block-arm `let` bindings are scoped like the VM's.
- **HTTPS + zip/gzip builtins** (SChannel on Windows; from-scratch DEFLATE) - now 192 builtins.
- **Cycle collector** (`value::collect_cycles`) for reference-counted cycles.
- **Bytecode inline caches** (global reads, map key access, direct calls) - ~1.10x geomean.
- **Coverage & profiling CLI**: `nova run --coverage [--json]`, `nova profile <file>`,
  `nova test --coverage`.
- **Optional type hints**: `let x: int = 5;`, `const c: string = "s";`,
  `fn f(a: int, b: float) -> bool` - compile-time literal checks, erased before codegen.
- **C backend**: maps, match, closures, try/catch, labeled loops and destructuring are all
  supported (verified byte-identical to the VM across the example corpus).

## Limits

- The WASM backend supports a documented subset (no arrays/maps/closures/try-catch yet); unsupported programs are rejected at compile time with `wasm: <feature> is not supported by the WASM backend yet`.
- HTTPS works on Windows builds (SChannel); other platforms have no TLS backend yet.
- The C backend inherits known float-formatting and Unicode-table limits beyond Latin-1, and its HTTP runtime is plaintext-only.
- `nova pkg` is a local/registry-file package manager, not a hosted ecosystem.
- The cycle collector is an explicit API (`value::collect_cycles(roots)`), not scheduled automatically by the VM.
