# Nova v0.17.0 — Agent Runtime and Language Tooling

0.17.0 adds a host-side **agent runtime** to the CLI: reviewable plans with transactional
apply/undo, project memory, resumable workflow graphs, local MCP tool adapters, schema-validated
extraction with a credit ledger, and scheduled jobs. Everything the runtime stores lives in a
plaintext `.nova-agent/` directory inside the project (ignored by git via `.gitignore`), and every
command returns the same JSON envelope:

```json
{"schema_version":1,"ok":true,"result":{...}}
```

Errors return `"ok":false` with an error string and exit code 1. The language, VM, C and WASM
backends are unchanged, and the existing CLI surface keeps its 0.13.0 behaviour.

**State directory.** `.nova-agent/` is private by convention: plaintext snapshots, memory,
workflow outputs, credit counters, schedules and events. Do not commit it, do not put secrets in
memory or plan files, and run untrusted projects under process isolation. The runtime commands
enforce application-level policy; they are not an OS sandbox.

## 1. Review a local change (0.14)

```powershell
nova plan report.nova | ConvertFrom-Json        # $_.result.files / .effects / .stdout / .expires
nova apply <id> --approve
nova undo  <id> --approve
```

- `nova plan` runs the program inside the VM dry-run overlay with project read/write roots,
  5 s timeout, 5,000,000 ops and a 32 MiB accounted heap, then records the observed local file
  changes in `.nova-agent/<id>.plan` (JSON object keyed by the SHA-256 of its manifest).
- Plans cover **local UTF-8 text files up to 4 MiB** in existing directories (hidden paths and
  links excluded). Network effects, directory creation and binary output are rejected with
  `only local text file operations can be approved`.
- Plans expire after 15 minutes. `apply` re-checks the source hash, input hashes and plan
  integrity before each atomic file replacement; a changed file aborts with `conflicting edit`.
  `undo` replays the recorded `before` contents; if a write is interrupted mid-way,
  `nova recover <id> --approve` restores the recorded state.
- Plans can be applied and undone once each; later transitions fail with
  `cannot <op> from <status>`.

### 1.1 `nova fix`

`nova fix <file.nova>` prints JSON edits from the editor diagnostic engine for undefined
identifiers (nearest builtin suggestion and byte range). `--apply` recompiles the candidate
program first, verifies the file is unchanged, and writes it atomically — directly, with no undo
journal.

## 2. Project memory and resumable workflows (0.15)

```powershell
nova memory put amount 42 --if-rev 0 --ttl 3600
nova memory get amount
nova memory list
nova memory delete amount
```

Values are JSON; every key keeps a revision. `--if-rev 0` inserts only if the key is absent,
any other `--if-rev N` requires the stored revision to equal `N`. `--ttl` expires an entry after
the given number of seconds; expired entries are omitted and cleaned on the next mutation. The
memory store is capped at 4 MiB per project.

Workflows are JSON manifests of sandboxed `.nova` steps:

```json
{"name":"demo","steps":[
  {"id":"left","file":"a.nova"},
  {"id":"right","file":"b.nova","retries":1},
  {"id":"sum","file":"sum.nova","needs":["left","right"]}
]}
```

```powershell
nova flow run flow.json
nova flow status flow.json
nova flow cancel flow.json
nova flow resume flow.json
```

- Up to 64 steps; independent steps run in parallel, at most 4 per wave, each as a sandboxed
  subprocess (`--sandbox --limit-ops 5000000 --timeout 5000 --limit-mem 33554432`).
- A step receives its dependencies' stdout (trailing whitespace trimmed) as string arguments,
  followed by any `memory` keys it lists (JSON values). Step output is capped at 16 KiB;
  `retries` is 0–3 with exponential backoff.
- One checkpoint per workflow name (`.nova-agent/flow-<name>.json`). `resume` reuses completed
  steps only when the manifest, the direct step scripts and the memory inputs are unchanged and
  fails with `workflow or inputs changed` otherwise. Imported files are outside the fingerprint.
- `cancel` drops a flag the workers check between steps and retries; a per-worker host timeout of
  7 s bounds each invocation.

## 3. Local MCP tool adapters and extraction (0.16)

A trusted local stdio MCP server is configured with an explicit approval object:

```json
{"command":"C:/absolute/provider.exe","args":[],"allow":["extract"],
 "account":"demo","budget":50,"cost":2,"model_tool":"extract"}
```

```powershell
nova tools list  provider.json --approve
nova tools call  provider.json extract args.json --approve
nova tools openapi api.json
nova ai extract  provider.json invoice.txt schema.json --approve
```

- `--approve` launches the configured command with the inherited environment — inspect the
  command and arguments first; it may transmit data. `allow` limits which tool names the adapter
  will dispatch.
- The client sends an MCP `initialize` (protocol `2025-03-26`; it accepts replies from
  `2024-11-05`, `2025-06-18` and `2025-11-25`), reads the first `tools/list` page, enforces a
  1 MiB line limit and a 20 s deadline, and validates arguments against the tool's input schema
  for a small subset (required keys and primitive property types). Unknown fields are rejected.
- `nova tools openapi api.json` reads a JSON OpenAPI operation catalog and lists each operation
  as `{name, method, path, parameters, body}`.
- `nova ai extract <config> <text-file> <schema.json> --approve` sends `text` (≤64 KiB) and
  `schema_json` strings to the configured `model_tool` and requires the reply's
  `structuredContent` to match the schema. `budget` and `cost` (cost ≥ 1) define a credit
  ledger in `.nova-agent/credits-<account>`: the cost is reserved before each attempt
  (including failures) and is not a measurement of the provider's bill. There is no embedded
  model and no authentication manager.

## 4. Operate jobs and the unified `agent` command (0.17)

```powershell
nova agent catalog [category ...]   # compact builtin catalog: signatures only
nova agent run report.nova          # plan a .nova file, or run a flow.json
nova agent status flow.json
nova agent logs                     # latest 100 events from .nova-agent/events.jsonl
nova jobs add hourly flow.json 3600 --approve
nova jobs run-due
nova jobs list
nova jobs disable hourly
nova jobs enable hourly --approve
```

- `nova agent catalog` returns the signatures of the core primitives and every builtin,
  optionally filtered by name or category: 202 signatures in about 5.2 KB, versus 45 KB for
  `nova doc --json`. The MCP tool `nova_catalog` exposes the same data.
- `nova agent run <file.nova>` produces a plan; `nova agent run flow.json` executes a workflow.
  Every run is recorded as `started` and `finished`/`failed` events with a run id.
- Jobs store `{name, file, seconds, next, enabled}` plus the fingerprint of the manifest and its
  direct step scripts. `jobs run-due` runs enabled jobs whose time has come and advances the next
  tick before dispatch, coalescing missed ticks. If an input changed, the job fails with
  `inputs changed; re-enable to approve`; inspect, then `jobs enable <name> --approve`.
  There is no background daemon: call `run-due` from your scheduler.

## 5. MCP server: newline-delimited JSON-RPC and `nova_catalog`

`nova mcp` now writes newline-delimited JSON-RPC replies for newline-delimited requests; legacy
`Content-Length` framed requests are still answered with framed responses. The server exposes
five tools: `nova_run`, `nova_check`, `nova_test`, `nova_catalog` (optional `filter`) and
`nova_doc`. The `nova_run` defaults from 0.13.0 are unchanged (`--sandbox`,
`--limit-ops 50000000`, `--timeout 15000`, `NOVA_MCP_ROOT` confinement, `dry_run` and
`limit_mem` arguments, `NOVA_MCP_UNSAFE=1` opt-out).

## 6. Implementation

- New modules: `src/agent.rs` (command dispatch, atomic writes, locks, `fix`), `src/host.rs`
  (compact catalog, `agent`, `jobs`), `src/adapter.rs` (MCP client, OpenAPI catalog, extraction
  ledger), `src/workflow.rs` (memory, flows), `src/journal.rs` (plans, apply/undo/recover).
- `src/capabilities.rs` exposes `DryRunState.reads` and `CapContext::overlay_snapshot()` so plans
  can list the tracked input reads; `src/lsp.rs` adds `repair_json`; `src/builtins_crypto.rs`
  shares `sha256_bytes`; `src/mcp.rs` adds the line-oriented transport and `nova_catalog`.
- `.gitignore` adds `.nova-agent/`. CI runs three new steps: `scripts/agent_smoke.py`,
  `scripts/agent_baseline.py` and `scripts/check_playground.cjs`.

## 7. Verification

| Check | Result |
|---|---|
| `cargo build --release` | 0 warnings, 0 external crates |
| `cargo test --release --no-fail-fast` | **1,576 passed**, 0 failed, 5 ignored (2 unit targets: 641 + 713; 18 integration suites; doctest) |
| `nova test tests_nova` | **68 / 68** passed |
| `examples\run_all.ps1` | **61 / 61** golden outputs |
| `python scripts\agent_smoke.py` | **16 / 16** acceptance tests |
| `python scripts\agent_baseline.py` | **60 / 60** reference programs; `nova doc --json` 45,126 bytes; `nova agent catalog` 5,197 bytes, 202 signatures |
| `node scripts\check_playground.cjs` | **5 / 5** playground demos match VM output |
| `nova --version` | `nova 0.17.0` |

## 8. Compatibility and limits

- Existing commands, language semantics and bytecode are unchanged; the agent runtime is new
  CLI surface only.
- The runtime writes plaintext state in `.nova-agent/`: snapshots, memory, workflow outputs,
  credits and events stay until the operator deletes them. Undo cannot revert metadata, and
  neither cancel nor undo retracts a call already made to an external provider.
- Plans only cover local UTF-8 text files in existing directories (≤4 MiB each); network
  effects, directory creation and binary output cannot be approved. Plans expire after 15 min.
- MCP adapters are local stdio only, with an allow-list; there is no hosted registry, no
  authentication manager, no embedded model and no full JSON Schema validation.
- Jobs need an external scheduler to call `nova jobs run-due`. Resume of a workflow trusts only
  the manifest, direct step scripts and memory inputs.
