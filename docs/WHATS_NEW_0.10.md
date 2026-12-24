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

- **HTTP client:** `http_request`, `url_parse`, `url_encode_component`, `url_decode_component` - HTTP/1.1 with Content-Length and chunked bodies, redirects, response map `{status, headers, body}`. HTTPS requires a TLS backend and is not enabled on this build.
- **Concurrency:** 9 thread/channel builtins - threads run Nova source on their own VM, channels carry JSON text, `thread_join` returns the thread's result map.
- **188 builtins total** across strings, arrays, maps, JSON, regex, crypto, math, encoding, IO, path, time, system, bits, net, misc, format, HTTP and concurrency.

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

## Limits

- The WASM backend supports a documented subset (no arrays/maps/closures/try-catch yet); unsupported programs are rejected at compile time with `wasm: <feature> is not supported by the WASM backend yet`.
- HTTPS needs a TLS backend (SChannel feasibility writeup is in the wave handoffs).
- The C backend inherits known float-formatting and Unicode-table limits beyond Latin-1.
- `nova pkg` is a local/registry-file package manager, not a hosted ecosystem.
