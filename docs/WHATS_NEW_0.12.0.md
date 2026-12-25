# Nova 0.12.0 — type checker, WASM parity, agent runtime, capability security & performance mega-wave

Nova 0.12.0 is the largest release since the 0.10 platform line. It closes
Phases 2–5 of the AI-native platform mission and ships a full VM/optimizer
performance wave:

| Phase | Deliverable | Status |
|---|---|---|
| 2 | Opt-in gradual/strict static type checker (`--typecheck=gradual\|strict`), codes E0800–E0812 | shipped |
| 3 | WASM/WASI backend parity: full bytecode opcode set + 62 pure builtins | shipped |
| 4 | Agent runtime: result kinds, rich JSON diagnostics, stats/coverage, hardened MCP server and tool contracts | shipped |
| 5 | Capability security: six least-privilege capabilities, audit log, threat model, security report | shipped (application-level policy — see Scope) |
| — | Performance mega-wave: 1.88× overall over 38 shared benchmarks | shipped plus new syntax/optimizer work |

**One-line summary:** still dynamically typed by default, now optionally checked;
still zero-dependency; a more complete WASM target, a hardened machine-facing
runtime, an explicit capability model, and a substantially faster VM.

---

## 1. Phase 2 — opt-in static type checker (E0800–E0812)

The parse-time type hints become a real, **gradual, opt-in** static type system.
Dynamic programs are untouched; annotated programs can opt into checking. No
hints reach bytecode, the VM, the C backend or WASM — accepted programs compile
to exactly the same code with or without the checker.

### Typing modes

| Mode | What it checks |
|---|---|
| `dynamic` (default) | Nothing new — exactly the historic behaviour (parser literal check only, zero cost). |
| `gradual` | Annotations are **hard** errors: `let x: T = ...` initializers, reassignment of hard bindings, arguments against hinted parameters, `return` against `-> T`, and missing returns on fallthrough paths (E0800, E0801, E0802). |
| `strict` | Everything in gradual **plus** inference-based checks: operators (E0803), indexing (E0804/E0808), call arity (E0805), callability (E0806), iteration (E0807), map keys (E0809), required function annotations (E0810), inferred type conflicts (E0811) and undefined names (E0812). |

Mode selection: `--typecheck[=MODE]` (global CLI flag) > `NOVA_TYPECHECK` env >
`nova.toml` `[types] mode = "..."` > `dynamic`. `--typecheck` alone means
`gradual`. Invalid mode names are a usage error (exit 1).

### What was added

- **`src/typecheck.rs`** — type representation (`Any, Never, Nil, Bool, Int,
  Float, Str, Range, Array(T), Map(K,V), Fn(FnSig), Union`), union
  normalization (cap 4 → `any`), `assignable`/`join`, configuration, scope and
  symbol resolution, expression/statement rules, HOF typing (`map`, `filter`,
  `for_each`, `reduce` incl. 3-arg `reduce(iter, init, f)`), match bindings,
  try/catch (`catch e` binds `string`), lambdas with inferred returns, strict
  E0810-E0812 checks, structured `Diagnostic { code, line, message, hint, file }`,
  `MAX_DIAGS = 50`.
- **`src/builtin_types.rs`** — conservative static signatures for the safe
  subset of builtins (arity + fixed parameter types + return shapes). Builtins
  without a safe description stay `any` and are never guessed; every listed
  name is checked to exist by a parity test.
- **`src/diagnostics.rs`** — codes **E0800–E0812** registered (`nova explain
  E0800`, title/hint/explain) with matching rules at the top of the classifier,
  so JSON envelopes report the right E08xx code.
- **Hints on the AST** — `Stmt::Let { hint: Option<TypeHint> }` and
  `Stmt::Fn { hints: FnHints }`. The parser fills them; `modules::expand`
  renames in place so hints survive plain, namespaced and selective imports;
  compiler, VM, serializer, formatter and C/WASM back-ends ignore them.
- **Wiring** — `nova run`/`check`/`build`/`test`/`repl` (program mode)/`lib.rs`
  compile all call the checker when the mode is not `dynamic`.
- **Design refinement found in testing** — `gradual` enforces only
  annotation-driven diagnostics (E0800-E0802); inference/builtin-dependent
  checks (E0803-E0809) are strict-only. This keeps the entire `tests_nova`
  corpus (which deliberately triggers runtime errors inside `try`) clean under
  `--typecheck=gradual`.

Design and implementation status: [`docs/TYPE_SYSTEM_DESIGN.md`](TYPE_SYSTEM_DESIGN.md).

---

## 2. Phase 3 — WASM backend parity

`nova wasm <file.nova>` now emits a self-contained WASI preview1 module with:

- **Full bytecode opcode parity** — arrays, maps, indexing, closures (`MakeClosure`
  + captures), `try`/`catch`/`throw`, destructuring, ranges, control flow and the
  existing numeric/string instruction set.
- **62 pure builtins** (up from 16), including 28 UTF-8/string/array/math
  helpers, all 11 bit operations implemented with native `i64.clz`/`ctz`/`popcnt`/
  `rotl`/`rotr`, and 7 pure mathx helpers. Builtins include the map API
  (`map`, `keys`, `values`, `has`, `del`, `get`), string/array operations, and
  type/range helpers.
- **Single host import: `fd_write`.** No filesystem, network, environment,
  process or thread imports exist in the emitted module; the module uses a
  self-contained linear-memory arena with trap-on-overflow.
- **Explicit compile-time rejection** for host-dependent features that are not
  pure: IO, network, regex, JSON, crypto, time, environment, threads and the
  `pow` builtin are rejected with `wasm: <feature> is not supported by the WASM
  backend yet` rather than emitting a broken module.
- **ASCII-scoped behaviour for `upper`/`lower`/`trim`** — documented; full
  Unicode case mapping is not claimed.

---

## 3. Phase 4 — agent runtime and MCP hardening

### Structured results and diagnostics

- **Eight result kinds** classify every outcome: `success`, `compile_error`,
  `type_error`, `runtime_error`, `permission_error`, `limit_error`,
  `timeout_error`, `internal_error`. They are reported in the `status`/`kind`
  fields of `nova run --json` and in error envelopes.
- **Rich diagnostics JSON** — `code`, `kind`, `message`, `file`, `line`,
  `column`, `hint`, `suggestion` (fields are populated when the message carries
  them). `nova explain <CODE>` covers the registry.
- **Run summaries and resource usage** — `nova run --json` reports
  `ok`/`status`, `summary` (`file`, `chunks`, `functions`, `instructions`,
  `exit_code`), `resources` (`ops`, `duration_ms`), and optional
  `permissions` when audit is on. `--stats` prints a one-line stats summary;
  `--coverage` and `nova profile` report execution coverage/hot lines.
- **Structured compile/type errors** — E0800–E0812 flow through the same
  envelopes as `{"ok":false,"status":"type_error","error":{...}}`.

### MCP server (`nova mcp`)

- Least privilege by default: `nova_run` spawns
  `nova run --sandbox --limit-ops 50000000 --timeout 15000`; `nova_check` and
  `nova_test` set `NOVA_SANDBOX=1`. `NOVA_MCP_UNSAFE=1` restores unrestricted
  execution for operators who explicitly opt out.
- Workspace confinement for `path` inputs — rejects NUL bytes, canonicalizes,
  requires paths to stay under the workspace root.
- Protocol hardening: JSON-RPC `jsonrpc == "2.0"` check, 16 MiB body cap,
  8 KiB header-line cap, 100 header cap, 128 JSON nesting depth, 2 MiB inline
  source cap, 1 MiB stdout/stderr cap (truncated output flagged), max 8
  concurrent tool calls, 60 s per-call wall-clock timeout, strict tool schemas
  with unknown-argument rejection, and a post-`shutdown` request gate.
- Tool contracts and MCP unit tests cover all of the above.

### ZIP safety

`zip_extract` now enforces `MAX_INFLATE = 64 MiB` per entry and
`MAX_TOTAL_INFLATE = 256 MiB` aggregate across both the central-directory
pre-scan and actual inflated bytes, closing single- and multi-entry zip bombs.

---

## 4. Phase 5 — capability security and threat model

> **Scope — application-level policy, not OS isolation.** Nova's capability
> checks run inside the Rust runtime, in the same process and address space as
> the VM. They are a policy layer for cooperative/agent workloads, **not** a
> hard security boundary against hostile native code, kernel exploits or
> side channels. For multi-tenant untrusted code, run Nova inside an OS-level
> or VM-level sandbox (Windows Job Objects/AppContainer, Linux
> seccomp-bpf/namespaces/Landlock/cgroups, macOS Seatbelt, WASI runtimes, or
> microVMs). Full analysis: [`docs/SECURITY_ARCHITECTURE.md`](SECURITY_ARCHITECTURE.md).

### Six capabilities

| Capability | Guarded operations | Grant flag (with `--sandbox`) |
|---|---|---|
| `fs.read` | `read_file`, `file_exists`, `list_dir`, `cwd`, `temp_dir`, `path_absolute`, `zip_extract`, compile-time `import` reads | `--allow-fs-read` (or `--allow-fs`) |
| `fs.write` | `write_file`, `append_file`, `remove_file`, `mkdir`, `zip_create` | `--allow-fs-write` (or `--allow-fs`) |
| `net.connect` | `tcp_*`, `dns_lookup`, `local_ip`, `http_*` | `--allow-net` |
| `env.read` | `env`, `env_all`, `hostname`, `username`, `home_dir`, `exe_path`, `pid` | `--allow-env` |
| `process.spawn` | `tls_cli` (`openssl` subprocess fallback on platforms without SChannel) | `--allow-process` |
| `threads.create` | `thread_run` | `--allow-threads` |

### Profiles and observability

- **Default CLI:** all six capabilities enabled (backwards compatible).
- **`--sandbox` / `NOVA_SANDBOX=1`:** least privilege — all six denied; the
  explicit `--allow-*` flags grant only what a run needs.
- **`nova mcp`:** least privilege by default as described in Phase 4.
- **`--audit-caps` / `NOVA_AUDIT_CAPS=1`** records allow/deny decisions in a
  bounded ring buffer (`MAX_AUDIT_EVENTS = 1024`, dropped events counted).
  `NOVA_AUDIT_CAPS=stderr` streams `[cap-audit] allow|deny <capability> <op>`
  to stderr. `nova run --json --audit-caps` adds
  `"permissions":{"enforcement":"application_level","granted":{...},"allowed":N,"denied":M,"dropped":D,"events":[...]}`.

### Threat model and residuals

`docs/SECURITY_ARCHITECTURE.md` documents assets, trust boundaries, attacker
capabilities, attack surfaces with mitigations and seven residual risks
(process-global capability state, binary rather than path-scoped filesystem
grants, no VM memory cap, MCP canonicalize/open TOCTOU window, npm-style
`NOVA_MCP_UNSAFE=1` opt-out, external TLS trust, etc.), plus the OS-level
isolation mechanisms required for hard isolation.

---

## 5. Performance mega-wave

Measured on the repository benchmark suite (v3–v6, 40 files):

| Run | Median total / outcome |
|---|---|
| Baseline (`bench_before.txt`) | 7,181.780 ms over 38 common benchmarks (40 files, 2 failed: `regex_scan` pre-fix) |
| v0.12.0 final (`bench_mega_final.txt`) | 3,825.997 ms over the 38 common benchmarks, **1.88× overall**; 40/40 files ok |

Outputs were compared against recorded checksums; 36/36 shared output checksums
matched exactly.

What produced the gain:

- **VM (`src/vm.rs`)** — compact **FastOp** dispatch path (≤12-byte instruction),
  flat global slots, const-generic LIM loop, O(1) `TailCall`, inline `push`,
  superinstructions for hot sequences.
- **Builtins (`src/builtins.rs`)** — zero-allocation `call_slice` dispatch and
  O(1) builtin lookup; pure implementations for string/array/math helpers.
- **Regex (`src/builtins_re.rs`)** — compiled-pattern cache and literal
  prefilter.
- **Formatting (`src/builtins_fmtx.rs`, `src/builtins_time.rs`)** — single-pass
  formatx, zero-allocation time formatting.
- **Optimizer (`src/optimizer.rs`)** — additional algebraic identities,
  `Mul` by 2^k → `Shl k`, and a Phase 3 write-back fix; `nova bench --compare
  <baseline>` prints per-benchmark speedups (e.g. `format_heavy` 2.83×,
  `bits_builtins` 2.50×, `map_iter` 2.12×, `destructure_loop` 2.01×).

---

## 6. Language and toolchain additions

- **Lexer** — `0x`/`0b`/`0o` integer prefixes, `_` digit separators, raw strings
  `r"..."`, `\xHH` and `\u{...}` escapes.
- **Expressions/operators** — pipeline `|>`, null-coalescing `??`, optional
  chaining `?.`, compound assignments `&=`, `|=`, `^=`, `<<=`, `>>=`.
- **Statements** — `do` blocks and `finally` clauses. The C backend now unwinds
  `finally` on `return`/`break`/`continue`; parity tests cover GCC C99 output.
- **Tooling** — AST hints flow through modules/imports, formatter, LSP and
  DAP diagnostics; `nova bench --compare`; `--coverage`, `--profile`,
  `--stats`, `--audit-caps`, `--allow-*` CLI flags.

New tests: `tests/features_lang.rs` (11 cases, including GCC C99 parity where
gcc is available), `tests/stress_limits_lang.rs` (11 cases, including a
Node-WASI differential run, zip-bomb rejection, 100,000-deep tail recursion and
FastOp-vs-coverage loop equivalence).

---

## 7. Verification

- `cargo build --release` — no warnings.
- `cargo test --release` — **1,517 passed, 0 failed, 5 ignored**:
  lib 621 passed / 2 ignored, bin 693 passed / 2 ignored;
  integration suites: agent_cli_lang 17, benchcmd_lang 7, cli_lang 53,
  features_lang 11, fuzz_lang 25, io_lang 10, lang 13, optimizer_v2_lang 5,
  pkg_lang 6, repl_v3_lang 3, security_caps_lang 3, stress_limits_lang 11,
  typecheck_cli_lang 9, typecheck_lang 30; 1 doctest ignored.
- `nova test tests_nova` — **68/68 default**, **68/68 under
  `--typecheck=gradual`** (false-positive gate).
- `examples\run_all.ps1` — **61/61 default**, **61/61 with
  `NOVA_TYPECHECK=gradual`**.
- Benchmarks — 40/40 files ok; 38 shared median total 7,181.780 ms →
  3,825.997 ms (1.88×).
- `nova explain E0800` works; `nova run --json --typecheck=gradual` reports
  `{"ok":false,"status":"type_error","error":{"code":"E0800",...}}`.

Reproduce security tests individually:

```powershell
cargo test --lib capabilities::tests::env_default_gating_and_override
cargo test --test security_caps_lang
cargo test --bin nova mcp::tests
cargo test --lib diagnostics::tests
cargo test --test agent_cli_lang
```

---

## 8. Compatibility and upgrade notes

- **Default behaviour is unchanged.** `dynamic` remains the default; type hints
  are still erased before codegen, so unmodified dynamic programs produce the
  same bytecode semantics and performance or better.
- **WASM modules** now accept previously-rejected array/map/closure/try/destructuring
  features and more builtins; host-dependent builtins still fail at compile
  time with an explicit message. No host imports other than `fd_write` are
  emitted.
- **Sandboxing is stricter:** `--sandbox` and `NOVA_SANDBOX=1` now deny all six
  capability groups (previously focused on fs/network). Use `--allow-fs`,
  `--allow-fs-read`, `--allow-fs-write`, `--allow-net`, `--allow-env`,
  `--allow-process`, `--allow-threads` to grant exactly what a script needs.
- **MCP** defaults to sandboxed `nova_run` with workspace confinement; set
  `NOVA_MCP_UNSAFE=1` only if you accept unrestricted host execution.
- **New syntax** is additive; existing programs are unaffected.
- Faster execution is expected; the 1.88× figure is an aggregate across the 38
  shared benchmark files on the release machine, not a guarantee for every
  workload.

---

## 9. Limits and non-claims

- **Capability checks are application-level policy, not OS isolation.** See the
  scope warning above and `docs/SECURITY_ARCHITECTURE.md` §6.
- **Type checker** is line-only (no columns/spans), has no nominal structs, no
  generics, no flow-sensitive narrowing, no lambda param/return annotations;
  `int` and `float` are distinct; strict reports the first error through the CLI
  text path (library API returns all, capped at 50).
- **WASM** is a pure language subset: no IO, network, regex, JSON, crypto,
  time, environment, threads or `pow` builtin; `upper`/`lower`/`trim` are
  ASCII-scoped.
- **Capabilities** are process-global and binary (no per-path scoping), and the
  VM has no memory-allocation ceiling (`--limit-ops`/`--timeout` bound CPU
  steps and wall time, not RSS).
- **MCP** workspace confinement has a canonicalize/open TOCTOU window; see
  residual risks.

---

## 10. Documentation

- New: [`docs/TYPE_SYSTEM_DESIGN.md`](TYPE_SYSTEM_DESIGN.md),
  [`docs/SECURITY_ARCHITECTURE.md`](SECURITY_ARCHITECTURE.md), this file.
- Updated: `README.md` (version 0.12.0, 1,517 tests, WASM parity, capability
  flags, benchmark summary, docs index).
