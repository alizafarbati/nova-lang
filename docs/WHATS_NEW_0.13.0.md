# Nova 0.13.0 — UFCS, generics & narrowing, 77 pure-WASM builtins, security v2, playground, faster VM

Nova 0.13.0 is the scaling release on top of the 0.12.0 platform line: still a
zero-dependency Rust binary, still dynamically typed by default, now with a
larger language surface, a much larger pure-WebAssembly standard library, a
stronger (still application-level) capability model, and a faster VM.

| Area | What shipped |
|---|---|
| Language | UFCS method calls (`Expr::MethodCall`), generics (`fn f<T>(x: T) -> T`), flow-sensitive type narrowing, column-accurate multi-error diagnostics, `W0801` closure-capture warning |
| WASM backend | 62 → **77** pure builtins: `pow`, `sha256`, `hmac_sha256`, `crc32`, `adler32`, JSON (`json_parse`/`json_stringify`/`json_pretty`/`json_valid`), regex (`re_*`), full Unicode `upper`/`lower`/`trim` — still importing only `wasi_snapshot_preview1.fd_write` |
| Security | Per-VM `CapContext`, directory-scoped `--allow-fs-read=<dir>` / `--allow-fs-write=<dir>`, uncatchable `--limit-mem` heap cap (`E0317`), `--dry-run` virtual FS/network diff overlay, MCP `dry_run` + `limit_mem` |
| Performance | Unboxed `i64`/`f64` array backing, fused bitwise superinstructions, zero-alloc lexical `path_normalize` (1.11×–1.18× overall on the 40-file suite; up to 1.57× on `bits_builtins`) |
| DX | Lossless `nova fmt` (hex/binary/octal/underscores/raw strings/`\x`/`\u{...}`), offline static WASM playground in `playground/` |
| Tests | **1,571 passed, 0 failed, 5 ignored** (+54 vs 0.12.0) |

---

## 1. Language scaling

- **UFCS (`Expr::MethodCall`)** — `x.f(a, b)` dispatches to `x["f"](a, b)` when
  `x` is a map containing key `"f"`, otherwise to `f(x, a, b)`. Works across the
  bytecode VM, `.novac` artifacts, WASM (zero new opcodes), the C99 backend,
  `nova fmt` and `typecheck.rs`. Enables `"hi".trim().upper()`,
  `5.double().add(3)`, etc.
- **Generics** — `fn f<T, U>(x: T) -> T` (`FnHints::type_params`, `Type::Param`)
  parses, formats, and type-checks with per-call parameter unification and
  return substitution; erased cleanly before code generation.
- **Flow-sensitive type narrowing** — `x == nil` / `x != nil`,
  `type(x) == "T"`, boolean combinations (`&&`, `||`, `!`), and early
  return/throw narrowing (`if x == nil { return 0; }`).
- **Column-accurate multi-error diagnostics** — 1-based `Token.col` in
  `src/lexer.rs`, `Diagnostic.col` + `resolve_columns()` in `src/typecheck.rs`,
  multi-error `nova check` and `nova check --json`
  (`"diagnostics":[{code,severity,line,column,message,hint}, ...]`), and
  column-accurate ranges in `src/lsp.rs`.
- **`W0801` warning** — emitted by the CLI and LSP when a closure mutates a
  by-value captured local.

## 2. Pure-WASM backend: 62 → 77 builtins

`nova wasm <file.nova>` now emits modules with **77 pure builtins** and still
only one host import (`wasi_snapshot_preview1.fd_write`):

- **Numeric** — `pow(a, b)` (exact `wrapping_pow` for non-negative ints, exact
  integer-exponent `f64` loop, Cody-Waite range-reduced `exp`/`ln` for general
  floats).
- **Crypto** — `sha256`, `hmac_sha256`, `crc32`, `adler32` (zero-heap temp
  scratch buffers).
- **Full Unicode** `upper`, `lower`, `trim` across `0..=0x10FFFF` using compact
  tables generated at compile time directly from Rust `std`
  (`char::to_uppercase`, `char::to_lowercase`, `char::is_whitespace`).
- **RFC 8259 JSON** — `json_parse`, `json_stringify`, `json_pretty`,
  `json_valid` (depth limit 500, `\uXXXX` + surrogate pairs, integral-to-int
  conversion).
- **Backtracking regex** — `re_match`, `re_find`, `re_find_all`, `re_replace`,
  `re_split`, `re_groups` (literals, `.`, classes/negated classes,
  `\d \w \s \D \W \S`, `^ $`, groups `(...)`/`(?:...)`, alternation, `* + ?`
  and `{n}` `{n,}` `{n,m}` with lazy `?`, `$0`-`$9`/`$$` replacement,
  `STEP_LIMIT = 1_000_000`, 128 KiB scratch above `heap_end` costing 0 bytes
  in the emitted `.wasm`).

Host-dependent builtins (`read_file`, `http_get`, `tcp_connect`, `time_ms`,
etc.) are still rejected at WASM compile time.

## 3. Security & agent ergonomics (v2)

> **Scope — application-level policy, not OS isolation.** These checks run
> inside the Rust runtime, in the same process and address space as the VM.
> For hostile or multi-tenant code, use an OS-level or VM-level sandbox
> (Windows Job Objects/AppContainer, Linux `seccomp-bpf` + Landlock +
> namespaces + cgroups v2, macOS Seatbelt, `wasmtime`, or microVMs). See
> [`docs/SECURITY_ARCHITECTURE.md`](SECURITY_ARCHITECTURE.md).

- **Per-VM `CapContext`** (`src/capabilities.rs`, `src/vm.rs`) — isolates
  concurrent VMs in one process via `with_context`.
- **Directory-scoped filesystem capabilities** — `--allow-fs-read=<dir>` and
  `--allow-fs-write=<dir>` normalize paths, enforce segment boundaries, reject
  NUL bytes, and block `..` traversal.
- **Hard, uncatchable heap memory cap** — `--limit-mem` / `NOVA_LIMIT_MEM`
  (`E0317` / `limit_error`, cannot be caught by `try`/`catch`). Caps
  VM-accounted heap allocations, not full OS RSS.
- **Dry-run virtual FS & network overlay** — `--dry-run` / `NOVA_DRY_RUN=1`
  intercepts `write_file`, `append_file`, `remove_file`, `mkdir`, `read_file`,
  `list_dir`, `zip_*`, `http_get`, `http_request`, `tcp_*`, `dns_lookup` and
  emits JSON/text diffs without touching disk or sockets; respects `fs.read`
  roots so diffs cannot leak unreadable files.
- **MCP hardening** — `nova_run` accepts `dry_run` (bool) and `limit_mem`
  (int); 128 MiB memory cap by default when sandboxed.
- **Fixed during testing** — `vm_for()` in `src/main.rs` previously left the
  VM on its env-initialized `CapContext` instead of syncing `--sandbox`,
  `--allow-*` and `--audit-caps`; this could leak real file contents during
  `--sandbox --dry-run`. Fixed and covered by regression tests.

## 4. Performance wave (zero new crates)

- **Unboxed arrays** — `ArrayKind::{Empty, Ints(Vec<i64>), Floats(Vec<f64>),
  Boxed(..)}` fast backing (`src/value.rs`, `src/vm.rs`).
- **Fused bitwise superinstructions** + inline `bits` ops (`src/vm.rs`,
  `src/builtins_bits.rs`).
- **Zero-alloc lexical `path_normalize`** (`src/builtins_path.rs`).
- **Slimmer call/try paths** (`src/vm.rs`).

Measured on the 40-file benchmark suite (all 40 ok; 190/190 checksum lines
byte-identical vs the 0.12.0 baseline):

| Run | Total | Overall |
|---|---|---|
| Baseline (`bench_mega_final.txt`) | 4,030.630 ms | — |
| Wave 2 (`bench_v013_wave2.txt`) | 3,421.431 ms | **1.18×** |
| Final solo (`bench_v013_final.txt`) | 3,642.377 ms | **1.11×** |

Standout ratios from the final solo run: `bits_builtins` 1.57×, `path_ops`
1.49×, `bitwise_ops` 1.41×, `const_loop` 1.24×, `labeled_search` 1.23×,
`b_match` 1.22×, `sieve_big` 1.18×. The aggregate ratios cover all 40 shared
benchmarks and are not a guarantee for any single workload.

A register-based `FastOp` rewrite was intentionally deferred to a future
release.

## 5. Developer experience

- **Lossless `nova fmt`** (`src/fmt.rs`) — preserves `0xFF`,
  `0xDE_AD_BE_EF`, `0b1010_0101`, `0o755`, `1_000_000`, `3.14_15`, raw strings
  `r"..."` (including `r"C:\"` ending in a backslash), `\xHH` and `\u{...}`
  escapes. FIFO plain-vs-special disambiguation prevents an earlier plain
  literal from stealing a later special one. Idempotent.
- **UX fixes** — escaped quotes inside `f"...{...}..."` interpolations
  (`src/lexer.rs`, `src/fmt.rs`); WASM builtin shadowing and compile-time
  rejection messages (`src/codegen_wasm.rs`); WASM `h_add` `string + any`
  coercion for f-strings/concatenation (`src/codegen_wasm.rs`).
- **Offline static WASM playground** (`playground/`) — zero-CDN browser runner
  (`index.html`, `styles.css`, `app.js`, `demos.js`, `README.md`) with a
  minimal `wasi_snapshot_preview1.fd_write` shim. Ships 5 prebuilt `.wasm`
  demos (`hello_ufcs`, `fibonacci`, `json_crypto`, `regex_unicode`,
  `closures_try`, 56–58 KiB each) plus drag-and-drop / file picker for any
  local `.wasm`. It does **not** ship a `.nova` compiler in the browser; serve
  over HTTP (`python -m http.server 8080` in `playground/`).

## 6. Verification

- `cargo build --release` — 0 errors, 0 warnings.
- `cargo test --release` — **1,571 passed, 0 failed, 5 ignored** (+54 over
  0.12.0): lib 641, bin 713, integration suites `agent_cli_lang` 17,
  `benchcmd_lang` 7, `cli_lang` 53, `features_lang` 11, `fuzz_lang` 25,
  `io_lang` 10, `lang` 13, `optimizer_v2_lang` 5, `pkg_lang` 6,
  `r1_ux_fixes_lang` 5, `repl_v3_lang` 3, `scaling_v013_lang` 4,
  `security_caps_lang` 3, `security_v2_lang` 5, `stress_limits_lang` 11,
  `typecheck_cli_lang` 9, `typecheck_lang` 30.
- `nova test tests_nova` — 68/68 default and 68/68 under
  `NOVA_TYPECHECK=gradual`.
- `examples\run_all.ps1` — 61/61 default and 61/61 under
  `NOVA_TYPECHECK=gradual`.
- 6 showcase scripts produce identical output on VM, WASM (Node v24.18.0
  WASI) and the C99 backend (gcc `-O2 -std=c99`).
- 5/5 playground `.wasm` demos match VM stdout byte-for-byte under Node WASI;
  `node --check` passes on `app.js` and `demos.js`.

## 7. Honest limits

- **Capability checks are application-level policy, not OS isolation.**
- `--limit-mem` caps VM-accounted heap allocations only — not Rust metadata,
  native stacks/buffers or total RSS. Use cgroups/Job Objects for a true limit.
- WASM emits `"key not found"` without the key name (the VM includes the key);
  host-only builtins are rejected at WASM compile time.
- `playground/` runs prebuilt/module `.wasm` files only — no in-browser
  compiler; it must be served over HTTP for `fetch()`.
- `src/dap.rs` watch eval returns an explicit unsupported error for UFCS/map
  methods.
- `exit()` inside `thread_run` terminates the host process.
- The per-benchmark speedups are measured on this machine's shipped benchmark
  suite; measure your own workload.
- Never combine the 38-benchmark 0.12.0 ratio with the 40-benchmark 0.13.0
  ratio into a single multiplier.

## 8. Compatibility and upgrade notes

- Default behaviour is unchanged; new syntax is additive.
- `--sandbox`/`NOVA_SANDBOX=1` semantics are unchanged from 0.12.0 (all six
  capabilities denied) with the new directory-scoped grants and `--dry-run`
  available.
- `nova check` continues to exit 1 on errors; `--json` now includes a
  `diagnostics` array with columns.
- Existing `.novac` bytecode format is unchanged (`Expr::MethodCall` is lowered
  without new opcodes).

## 9. Post-release main update — one-command DX

Merged after the `v0.13.0` tag (version string unchanged; the next `v*` tag
picks up the release-workflow change):

- **One-command installers** — `scripts/install.ps1` (Windows PowerShell:
  `irm https://raw.githubusercontent.com/alizafarbati/nova-lang/main/scripts/install.ps1 | iex`)
  and `scripts/install.sh` (`curl -fsSL https://raw.githubusercontent.com/alizafarbati/nova-lang/main/scripts/install.sh | sh`;
  Linux x86_64 and macOS arm64). Both verify `SHA256SUMS.txt` when the release
  asset is present, plus a TLS 1.2 guard and PE `MZ` check on Windows, and
  update `PATH` duplicate-safely.
- **`SHA256SUMS.txt` in releases** — the Release workflow's `publish` job now
  generates `SHA256SUMS.txt` (`cd dist && sha256sum nova-* > SHA256SUMS.txt`)
  before `softprops/action-gh-release@v2`. This takes effect on the next `v*`
  tag; the existing v0.13.0 release assets do not include it.
- **CLI** — `nova eval`/`-e` (inline code with the full run flag set:
  `--typecheck`, `--json`, `--sandbox`, `--dry-run`, `--limit-ops`,
  `--limit-mem`, `--timeout`, `--allow-*`), `nova new <dir>` (scaffolds
  `nova.toml` with gradual typing, `src/main.nova`, `tests/main_test.nova`,
  `.gitignore`; refuses non-empty directories), `nova doctor [--json]`
  (checks PATH + optional companion tools `gcc`, `node`, `wasmtime`, `git`,
  `python`/`python3`, `openssl`), `nova completions <powershell|bash|zsh|fish>`.
  Implemented in `src/cli_dx.rs` and wired in `src/main.rs`.
- **Tests** — `cargo test --release`: **1,576 passed, 0 failed, 5 ignored**
  (18 integration suites, including the new `tests/dx_one_command_lang.rs`
  with 5 tests). `cargo build --release` is clean with 0 warnings.
- **Verified scope (honest gaps)** — `scripts/install.ps1` was validated with
  `Parser::ParseFile` and `-DryRun`/`-LocalPath`; `scripts/install.sh` was
  checked with `sh -n` and `--dry-run` under MSYS2 `sh` only — not yet run
  end-to-end on a live Linux/macOS host, and neither installer has downloaded
  from a live GitHub Release yet.
- Known wart: in `nova check --typecheck=strict --json`, the top-level
  `error.column` is `null` while `diagnostics[i].column` is populated.
