# Nova v0.3.0 — What's New (shipped 2026-12-17)

v0.3 is a superset of v0.2.0. Everything in `docs/WHATS_NEW_0.2.md` still works.

## 1. Language

- **Maps**: first-class insertion-ordered maps `{"a": 1, "b": [2, 3]}`.
  - Literal syntax in expression position (`{}` empty, trailing comma OK): compiles to the `map`
    builtin over a flat key/value array.
  - Indexing `m["k"]` (get → `key not found: ...` on miss), `m["k"] = v` (insert/update),
    compound assigns `m["k"] += 1`, `len(m)`, iteration `for k in m` yields keys in insertion order.
  - Equality `==` is deep and order-insensitive. Display `{"a": 1, "b": 2}`.
- **`for i, x in iter`**: optional 0-based index variable; works on ranges, arrays, strings, maps.
- **Inclusive range `a..=b`** (desugars to `a..(b + 1)`).
- **`%=` and `**=`** compound assignments for variables and index targets.
- **Map literal limitation**: statement-position `{` is still a block — write `let m = { ... };`.

## 2. Stdlib: 103 builtins (10 native + 93 documented)

New modules (all use `nova doc --json` catalog entries):

| Module | Count | Builtins |
|---|---:|---|
| map | 6 | `map keys values has del get` |
| encode | 22 | `split_whitespace split_once trim_start trim_end pad_left pad_right count find_last is_digit is_alpha is_alnum is_space is_upper is_lower capitalize truncate base64_encode base64_decode hex_encode hex_decode url_encode url_decode` |
| json | 4 | `json_parse json_stringify json_pretty json_valid` |
| crypto | 11 | `sha256 sha1 md5 crc32 adler32 hmac_sha256 rand_seed rand_int rand_float rand_hex rand_below` |
| mathx | 18 | `sin cos tan asin acos atan atan2 ln log10 log2 exp trunc sign clamp lerp hypot deg rad` |

Builtin ids: native 0–9 (VM), core stdlib 10–41, map 42–47, encode 48–69, json 70–73,
crypto 74–84, mathx 85–102.

## 3. Toolchain

| New | What it does |
|---|---|
| `nova bench [pattern] [--runs N] [--json]` | in-process benchmark runner for `bench/**/*.nova` (median + min ms) |
| `nova cc <file.nova> [-o out.exe] [--emit-c]` | AST → C99 transpiler + `gcc -O2 -std=c99 -lm` native exe (22/22 examples validated byte-identical; **map literals rejected**) |
| `nova lsp` | stdio LSP server: live diagnostics (line-mapped compile errors), hover docs for builtins + keywords, completion (builtins/keywords/literals), document formatting; JSON-RPC 2.0, hand-rolled, zero deps |
| `lib.rs` | embedding API: `nova::compile`, `nova::run`, `nova::Engine` (`new`, `eval`, `get`, `vm`) — see `docs/EMBEDDING.md` |
| `nova serialize` v2 | `.novac` format: header `NOVB | ver=2 | CRC32 | payload`, LEB128 varints, −52.7% smaller files, checksum + bounds validation, v1 rejected with clear message |
| `nova repl` v3 | `:bench <expr>` (1000 runs, min/avg ms), `:save <file>`, `:history`, `:builtins [filter]`, `:version`, `:clear`, `:doc` keyword fallback |
| `nova fmt` v2 | comment preservation + f-string re-sugaring (round-trip safe), full v0.3 AST (maps, `for i, x`, `%=`/`**=`) |
| optimizer v2 | constant branch folding, `Const;Bop`/`Const+Jump` folding, `Dup;Pop` removal, `NOVA_OPT_TRACE=1` stats, 16-round fixpoint |

## 4. Testing & docs

- `tests_nova/`: 45 `*_test.nova` files (~1060 asserts) → `nova test tests_nova` = 45 passed.
- `tests/fuzz_lang.rs`: token-soup fuzz, optimizer differential (NOVA_NO_OPT parity), corrupt
  `.novac` truncation/bit-flip fuzz, deep-nesting limits, REPL junk pipe.
- `tests/cli_lang.rs`: 27 black-box CLI tests (all commands, exit codes, JSON outputs).
- `tests/optimizer_v2_lang.rs` (5), `tests/benchcmd_lang.rs` (7), `tests/repl_v3_lang.rs` (3),
  `tests/lang.rs` (10), `tests/testrunner_fixtures` (3 pass + 2 expected fail), `serialize` fuzzing (24 unit tests).
- Examples: +10 new (calculator, json_pretty, roman, base_convert, ciphers, rle, tokenizer,
  graph_bfs, dijkstra, luhn) → 25 golden-checked examples via `examples/run_all.ps1`.
- Benchmarks v3: 8 new benches in `bench/v3/` + `scripts/bench_v3.ps1` → `bench/RESULTS_V03.md`.
- Docs: `docs/CHEATSHEET.md`, `docs/LLM_TASKS.md` (+20 verified tasks in `docs/llm_tasks/`),
  `docs/EMBEDDING.md`.

## 5. Performance

v0.3 vs v0.2 baseline (`scripts/bench_v3.ps1`, median of 3, identical outputs): geomean **0.99x**
(per-bench 0.83x–1.28x — parity within noise plus map/JSON/encoding feature growth, zero-dependency).

## 6. Known limitations

- No closures, no user-defined error handling (`try/catch`), no file/network I/O builtins (sandboxed by design).
- `nova cc` does not support map literals, maps, JSON/crypto builtins, and lacks did-you-mean suggestions.
- `a..=b` formats as `a..b + 1` (same semantics).
- `nova bench` runs bench files in-process: their `print` output appears before the timing table.
