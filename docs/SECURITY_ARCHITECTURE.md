# Nova Security Architecture & Threat Model (v0.12.0)

> **Critical Scope Statement — Application-Level Policy vs OS Isolation**
>
> Nova's built-in capability system (`src/capabilities.rs`, `--sandbox`,
> `NOVA_SANDBOX=1`, `--allow-*`, `nova mcp`) consists of **application-level
> policy checks inside the Rust runtime**. It is **not** operating-system
> isolation and must never be described or relied upon as a hard security
> boundary against hostile native code, kernel exploits, CPU/memory side
> channels, or memory-safety bugs in the host binary or third-party tools.
>
> For untrusted workloads requiring hard isolation, run `nova` (or a compiled
> `nova wasm` WASI module) inside an established OS-level or VM-level sandbox
> (see Section 6 below).

---

## 1. Assets

| Asset | Description |
|---|---|
| Host filesystem | Source trees, user documents, credentials, SSH/cloud keys outside the workspace |
| Process environment | API keys, tokens, passwords exposed via environment variables |
| Network access | Internal services, cloud metadata endpoints (`169.254.169.254`), external hosts |
| Host compute & memory | CPU time, RAM, disk space, open file descriptors, process/thread tables |
| Subprocess execution | External commands (`openssl`, `gcc` in `nova cc`, `git` in `nova pkg`) |
| Tool/MCP transport | JSON-RPC stdio stream integrity and host orchestrator trust |
| Build & bytecode integrity | `.novac` serialized bytecode and package directories |

---

## 2. Trust Boundaries

1. **External Caller → `nova` CLI / `nova mcp`:** Untrusted MCP requests, tool arguments, paths, inline source code, and environment flags cross into the server process.
2. **Nova Source / `.novac` → Compiler / Type Checker / VM:** Untrusted scripts may attempt parser/recursion exhaustion, infinite loops, memory blowup, malicious imports, or crafted `.novac` headers.
3. **Nova Script → Side-Effecting Builtins (`src/builtins_*.rs`, `src/modules.rs`):** Every capability-gated operation (`fs.read`, `fs.write`, `net.connect`, `env.read`, `process.spawn`, `threads.create`) crosses from VM interpretation into host syscalls.
4. **Parent Process → Child Process (`nova mcp` → `nova run/check/test`, `tls_cli` → `openssl`):** Child processes inherit OS privileges unless restricted externally by the OS.
5. **Host Process → Operating System Kernel:** Real enforcement of syscalls, address spaces, UIDs, namespaces, and resource quotas lives exclusively here.

---

## 3. Attacker Capabilities

- Submit arbitrary Nova source code (or `.novac` files) to `nova run` or `nova mcp`.
- Pass crafted paths (`..`, absolute paths, symlinks, NUL bytes) to MCP tools or file builtins.
- Send oversized, deeply nested, malformed, or concurrent JSON-RPC frames over MCP stdio.
- Attempt CPU exhaustion (infinite loops, catastrophic regex backtracking), memory exhaustion (huge strings/arrays, runaway stdout), or stack exhaustion (deep recursion, deeply nested containers).
- Attempt to invoke side-effecting builtins (`read_file`, `write_file`, `import`, `env`, `env_all`, `http_get`, `tcp_connect`, `thread_run`) when sandboxed.
- Supply malicious archives to `zip_extract` (compression bombs, oversized headers, CRC tampering).

---

## 4. Attack Surfaces & Abuse Cases

| Surface | Abuse Case | Severity | Mitigation Status |
|---|---|---|---|
| `src/capabilities.rs` + builtins | Script reads `~/.ssh/id_rsa`, writes arbitrary files, exfiltrates env secrets via HTTP, spawns threads/subprocesses | High | Mitigated (app-level): 6 orthogonal capabilities (`fs.read`, `fs.write`, `net.connect`, `env.read`, `process.spawn`, `threads.create`); `--sandbox` / `NOVA_SANDBOX=1` / `nova mcp` deny all 6 by default |
| `src/modules.rs` | Compile-time `import` used as file-existence or content oracle under `--sandbox` | High | Mitigated (app-level): `read_import` enforces `Perm::FsRead` |
| `src/builtins_http.rs` (`tls_cli`) | HTTPS fallback spawns `openssl` subprocess | Medium | Mitigated (app-level): `tls_cli::connect` checks `Perm::ProcessSpawn` in addition to `Perm::NetConnect` |
| `src/builtins_threads.rs` | Unbounded OS thread spawning via `thread_run` | Medium | Mitigated (app-level): `b_thread_run` checks `Perm::ThreadsCreate` |
| `src/mcp.rs` workspace confinement | Path traversal (`../`), symlink escape, NUL bytes in `path` / `target` | High | Mitigated: `confine_to_workspace` rejects NUL bytes, canonicalizes paths, enforces `starts_with(root)` |
| `src/mcp.rs` protocol & DoS | Oversized JSON body/headers, deep JSON nesting, oversized inline source, runaway stdout OOM, concurrent tool floods, post-shutdown requests | Medium | Mitigated: 16 MiB body cap, 8 KiB header line, 100 headers, 128 JSON depth, 2 MiB source cap, 1 MiB stdout/stderr cap, max 8 concurrent tool calls, 60 s wall-clock timeout, `jsonrpc == "2.0"` check, shutdown gate |
| `src/vm.rs` execution | Infinite loops, runaway wall-clock execution, deep recursion | Medium | Mitigated: `--limit-ops`, `--timeout`, frame/stack caps |
| `src/codegen_wasm.rs` | Untrusted WASM module execution | Low–Medium | Mitigated: self-contained linear memory (fixed arena, trap on overflow), single `fd_write` import only; no fs/net/env/process/thread imports |
| `src/builtins_zip.rs` | Zip bomb (small compressed payload or huge declared `usize_field`, single or multi-entry) | Medium | Mitigated: `MAX_INFLATE = 64 MiB` per entry + `MAX_TOTAL_INFLATE = 256 MiB` aggregate pre-scan and actual-byte cap |
| `src/builtins_io.rs` | `read_all` / `read_file` on multi-GB files; `exit()` terminates host process when called inside `thread_run` | Medium | **Residual risk**: `exit()` terminates the whole process; no file-size cap on `read_file` |
| `src/builtins_io.rs` | No per-path allowlist/scoping inside `fs.read` / `fs.write` | Medium | **Residual risk**: granting `fs.read` or `fs.write` grants access to any OS-readable/writable path |
| `src/capabilities.rs` | Process-global mutex state | Low | **Residual risk**: embedders running multiple untrusted VMs in one process cannot assign distinct per-VM `Caps` concurrently without spawning separate processes |
| `src/pkg.rs` | `nova pkg` invokes `git` for remote operations (intentional CLI behavior) | Low | Documented: `nova pkg` is a developer CLI command, not a sandboxed script API |

---

## 5. Capability Model & Observability

Six orthogonal capabilities are enforced via `capabilities::check(perm, op)`:

| Capability | Guarded Operations | CLI Grant Flag (with `--sandbox`) |
|---|---|---|
| `fs.read` | `read_file`, `file_exists`, `list_dir`, `cwd`, `temp_dir`, `path_absolute`, `zip_extract`, `import` | `--allow-fs-read` (or `--allow-fs`) |
| `fs.write` | `write_file`, `append_file`, `remove_file`, `mkdir`, `zip_create` | `--allow-fs-write` (or `--allow-fs`) |
| `net.connect` | `tcp_*`, `dns_lookup`, `local_ip`, `http_*` | `--allow-net` |
| `env.read` | `env`, `env_all`, `hostname`, `username`, `home_dir`, `exe_path`, `pid` | `--allow-env` |
| `process.spawn` | `tls_cli::connect` (`openssl` subprocess on non-SChannel platforms) | `--allow-process` |
| `threads.create` | `thread_run` | `--allow-threads` |

### Default Profiles
- **Default CLI (`nova run <file>`):** All 6 capabilities enabled for backwards compatibility with existing scripts and tests.
- **Sandboxed CLI (`nova run --sandbox <file>` or `NOVA_SANDBOX=1`):** Least privilege — **all 6 capabilities denied** (`Caps::none()`). Grant only what the script needs using individual `--allow-*` flags.
- **MCP server (`nova mcp`):** Least privilege by default — spawns `nova run --sandbox --limit-ops 50000000 --timeout 15000` and sets `NOVA_SANDBOX=1` on `nova check` / `nova test` unless the operator explicitly sets `NOVA_MCP_UNSAFE=1`.

### Observability
- Pass `--audit-caps` (or set `NOVA_AUDIT_CAPS=1`) to record every allow/deny decision in a bounded in-memory ring buffer (`MAX_AUDIT_EVENTS = 1024`, overflow counted in `dropped`).
- Set `NOVA_AUDIT_CAPS=stderr` to stream `[cap-audit] allow|deny <capability> <operation>` lines to stderr as checks happen.
- With `nova run --json --audit-caps`, the single-line JSON envelope includes `"permissions":{"enforcement":"application_level","granted":{...},"allowed":N,"denied":M,"dropped":D,"events":[...]}`.

---

## 6. OS-Level Isolation Mechanisms (Required for Hard Multi-Tenant Isolation)

Because Nova's built-in checks run inside the same process and address space as the VM, untrusted code that must be isolated with kernel-enforced guarantees should be executed under established OS/runtime sandboxes:

| Platform / Layer | Established Mechanism | What It Actually Enforces |
|---|---|---|
| **Windows** | Job Objects + Restricted Tokens / Low Integrity Level / AppContainer | CPU/memory/process-count limits, token privilege stripping, ACL-enforced filesystem/network isolation |
| **Linux** | `seccomp-bpf` + User/Mount/PID/Net Namespaces + Landlock LSM + cgroups v2 | Syscall allowlisting, filesystem path scoping, network namespace removal, hard memory/CPU/PID limits |
| **macOS** | App Sandbox / Seatbelt profiles (`sandbox-exec` where available, or XPC hardened helpers) | Kernel-enforced file/network/mach-port access policies |
| **WebAssembly / WASI** | `nova wasm` executed in `wasmtime` / `wasmer` / WASI preview1 host | Linear-memory isolation, explicit import-only capability model (`nova wasm` currently imports only `fd_write`), deterministic instruction/fuel metering |
| **MicroVMs / Containers** | Firecracker, gVisor, Kata Containers, or hardened rootless containers | Separate guest kernel or syscall interception layer with strict resource quotas |

---

## 7. Residual Risks

1. **No path-scoped filesystem grants:** `fs.read` and `fs.write` are binary toggles, not directory-scoped capabilities.
2. **No per-VM capability context:** Capabilities are process-global (one `Mutex<Option<Caps>>`). Use separate OS processes (as `nova mcp` does) for concurrent runs with different policies.
3. **No memory-allocation cap inside the VM:** `--limit-ops` and `--timeout` bound CPU steps and wall-clock time, not peak RSS (e.g. repeated string doubling or zip-bomb inflation). Use OS cgroups / Job Objects for hard memory ceilings.
4. **Bounded (not unlimited) zip caps in `builtins_zip.rs`:** Each entry is capped at `MAX_INFLATE` (64 MiB) and each `zip_extract` call is capped at `MAX_TOTAL_INFLATE` (256 MiB) across both central-directory pre-scan and actual inflated bytes; use OS memory limits for multi-call or tighter per-process budgets.
5. **`confine_to_workspace` TOCTOU window:** `canonicalize` followed by opening in a child process has a theoretical race if another local actor swaps a directory entry for a symlink between check and open.
6. **`NOVA_MCP_UNSAFE=1` and default `nova run`:** Operators opting out of `--sandbox` grant full host process privileges.
7. **SChannel/OpenSSL external trust:** HTTPS verification delegates to the host OS TLS store or `openssl` binary.

---

## 8. Reproducible Security Tests

Run the full suite (or targeted commands below):

```powershell
# Unit test spawning a fresh NOVA_SANDBOX=1 child process verifying all 6 capabilities + audit log
cargo test --lib capabilities::tests::env_default_gating_and_override

# CLI end-to-end integration tests: least-privilege --sandbox, individual --allow-* flags,
# --audit-caps JSON observability, and structured JSON error kinds (compile/type/runtime/permission/limit/timeout)
cargo test --test security_caps_lang

# MCP hardening unit tests (jsonrpc version, shutdown gate, strict schema, unknown args,
# 2 MiB source cap, NUL byte path rejection, 1 MiB output truncation, workspace confinement)
cargo test --bin nova mcp::tests

# Diagnostics 8-kind classification & rich JSON tests
cargo test --lib diagnostics::tests

# Existing agent CLI black-box tests (limit-ops, timeout, sandbox, MCP stdio framing)
cargo test --test agent_cli_lang
```
