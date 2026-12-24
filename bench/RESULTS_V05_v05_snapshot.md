# Nova v0.5 Benchmark Snapshot

- **Date:** 2026-12-23 (local, UTC+5) — bench runs completed 02:45
- **Host:** Windows 11 Pro, Dell Precision (i5-10400H, Quadro T1000, 16 GB RAM) — timings are wall-clock and noisy on this box (see Noise caveat)
- **Candidate:** `target\release\nova.exe` — reports `nova 0.4.0`, built 2026-12-23 02:42:03
  - **Size:** 2,365,301 bytes
  - **SHA-256 (first 12):** `FCBE7DB5B187`
- **Baselines used:**
  - `D:\Temp\opencode\swarm2\baseline\nova-v0.2.exe` — `nova 0.2.0`, 1,738,591 bytes, SHA-256 `6D5576D5629B`
  - `D:\Temp\opencode\swarm\baseline\nova-baseline.exe` — `nova 0.1.0`, 1,433,515 bytes, SHA-256 `DD4EB747273F`
- **Commands run:**
  - `powershell -ExecutionPolicy Bypass -File scripts\bench_v3.ps1 -Runs 5` (bench/v3 set, median of 5, vs v0.2)
  - `powershell -ExecutionPolicy Bypass -File scripts\bench.ps1 -Runs 3` (legacy bench set, median of 3, vs v0.1)
  - `nova bench --runs 5` (in-process, candidate only, no process spawn)

> Note: the harnesses print fixed column labels (`v0.2 ms` / `v0.3 ms`). The candidate binary in
> both runs is the current release exe, which reports **nova 0.4.0**. All outputs matched the
> baseline (`ok`) in both runs; no benchmark failed.

## 1. bench/v3 set (median of 5 runs, vs nova 0.2.0)

Harness output (verbatim):

```
Name              v0.2 ms    v0.3 ms   Speedup  Output
--------------------------------------------------------
bst                 140.2      155.4     0.90x  ok
collatz_big         862.8      930.6     0.93x  ok
matmul               71.7       55.0     1.30x  ok
mergesort            83.8       87.6     0.96x  ok
quicksort            97.3       96.5     1.01x  ok
sieve_big           859.5     1114.5     0.77x  ok
str_ops             723.8      623.2     1.16x  ok
tak                 252.0      250.9     1.00x  ok

geomean: 0.99x
```

| Benchmark | v0.2 ms | v0.4 ms | Speedup |
|---|---:|---:|---:|
| bst | 140.2 | 155.4 | 0.90x |
| collatz_big | 862.8 | 930.6 | 0.93x |
| matmul | 71.7 | 55.0 | 1.30x |
| mergesort | 83.8 | 87.6 | 0.96x |
| quicksort | 97.3 | 96.5 | 1.01x |
| sieve_big | 859.5 | 1114.5 | 0.77x |
| str_ops | 723.8 | 623.2 | 1.16x |
| tak | 252.0 | 250.9 | 1.00x |

**Geomean speedup: 0.99x** (v0.4 is at parity with v0.2 overall on this set).

## 2. Legacy bench set (median of 3 runs, vs nova 0.1.0)

Harness output (verbatim):

```
Name          Baseline     Candidate   Speedup  Output
---------  -----------  ------------  --------  ------
arrays           348.2          53.5     6.51x  ok
collatz          500.2          92.2     5.42x  ok
fib              357.0          49.2     7.25x  ok
loop             371.6          72.4     5.13x  ok
nested           387.2          41.5     9.32x  ok
primes           474.2         116.7     4.06x  ok
strings          170.9         120.5     1.42x  ok
```

| Benchmark | v0.1 ms | v0.4 ms | Speedup |
|---|---:|---:|---:|
| arrays | 348.2 | 53.5 | 6.51x |
| collatz | 500.2 | 92.2 | 5.42x |
| fib | 357.0 | 49.2 | 7.25x |
| loop | 371.6 | 72.4 | 5.13x |
| nested | 387.2 | 41.5 | 9.32x |
| primes | 474.2 | 116.7 | 4.06x |
| strings | 170.9 | 120.5 | 1.42x |

**Geomean speedup: 4.93x** (computed from the medians above; the harness does not print it for
this set). This is against nova 0.1.0, so it is not comparable to the 0.99x figure above.

## 3. In-process timings (candidate only, `nova bench --runs 5`)

No process startup, fresh VM per run, median printed:

```
arrays       43.884 ms   collatz      67.412 ms   fib          34.629 ms
loop         58.316 ms   nested       21.157 ms   primes       41.556 ms
strings      26.461 ms   bst         184.316 ms   collatz_big 1008.906 ms
matmul       71.626 ms   mergesort    95.133 ms   quicksort    94.784 ms
sieve_big   988.969 ms   str_ops     571.244 ms   tak         232.948 ms
```

## Analysis

### Slowest benches (absolute time)

| Rank | Bench | Wall ms (v3, 5-run median) | In-process ms | Notes |
|---|---|---:|---:|---|
| 1 | sieve_big | 1114.5 | 989.0 | 0.77x vs v0.2 — the only clear regression |
| 2 | collatz_big | 930.6 | 1008.9 | 0.93x vs v0.2 |
| 3 | str_ops | 623.2 | 571.2 | 1.16x vs v0.2, but algorithmically quadratic |
| 4 | tak | 250.9 | 232.9 | 1.00x — call-bound |
| 5 | bst | 155.4 | 184.3 | 0.90x vs v0.2 |
| 6 | mergesort | 87.6 | 95.1 | 0.96x |
| 7 | quicksort | 96.5 | 94.8 | 1.01x |
| 8 | matmul | 55.0 | 71.6 | 1.30x vs v0.2 |

The legacy set's slowest candidate benches are `strings` (120.5 ms) and `primes` (116.7 ms).

### Hypotheses (measured where possible, otherwise inferred from source + disassembly)

1. **Global-variable access dominates the integer benches.** Every top-level `let` is a
   `HashMap<String, Value>` entry (`src\vm.rs:30`), and `GetGlobal`/`SetGlobal` hash the name
   string on every execution (`src\vm.rs:158-185`). Disassembly of the v3 benches shows
   `GetGlobal` is the most frequent opcode in every one of them (sieve 33, str_ops 58, bst 47,
   matmul 42, collatz_big 20 of 79 static instructions). In sieve's inner marking loop
   (instructions 65-84) each iteration runs 5 `GetGlobal` + 1 `SetGlobal`; in the 1M-iteration
   final scan it is ~8 `GetGlobal` per iteration.
   **Measured:** the same 2M-iteration `x += 1` loop runs **446 ms** with globals vs **129 ms**
   with function locals (5-run medians) — a **3.46x** penalty purely from global access.
2. **String `for` loops are O(n²).** The compiler re-emits `IterLen` inside the loop condition
   every iteration (`src\compiler.rs:505-510`), and `IterLen` on a string calls
   `s.is_ascii()` (full scan) or `chars().count()` (`src\vm.rs:539-545`).
   **Measured:** iterating a 100k-char string takes ~458 ms, 200k chars ~2343 ms (5.1x for 2x
   input). str_ops iterates a 108k-char string (`for ch in rep2`), which by this scaling is
   ~500 ms of its 571 ms in-process total.
3. **String concatenation is O(n²).** `add_values` allocates a new `String` and copies both
   operands on every `+` (`src\vm.rs:813-818`), so `s = s + unit` in a loop copies the whole
   accumulated string each time.
   **Measured:** 100k concats ~241 ms, 200k concats ~926 ms (3.8x for 2x) on an empty start.
4. **tak is call-bound.** Its body (chunk 1, instructions 0-29) performs 4 `GetGlobal(tak)`
   and 3-4 `Call`s per invocation; each `Call` goes through the closure-table branch, arity
   check and `locals.extend(stack.drain(..))` move (`src\vm.rs:362-421`, esp. 403-413).
5. **matmul pays for indexing overhead.** The inner `ci[j] = ci[j] + aik * bk[j]` goes through
   `GetIndex` (map check first, then int check, borrow, bounds check, `Value` clone;
   `src\vm.rs:487-494`, `910-931`) and `SetIndex` (borrow_mut, bounds check, clone + push;
   `src\vm.rs:495-531`) per element, plus the compiler's target/index temp spilling
   (`src\compiler.rs:665-707`). It is still 1.30x faster than v0.2, likely because nested
   arrays are cheaper in this build.
6. **Why sieve/bst/collatz regressed vs v0.2 is not established.** The baseline (v0.2) has an
   almost identical dispatch loop (`D:\Temp\opencode\swarm2\baseline\proj\src\vm.rs:102-167`)
   and the same value representation, and `nova check` reports the same 139 instructions for
   sieve on both binaries. A plausible factor is code-layout/branch-predictor drift from the
   larger `match` (new `MakeClosure`/`MakeArray`/map paths, exe 2.37 MB vs 1.74 MB). The
   machine is noisy: an interleaved 4x A/B rerun gave sieve candidate medians 1409-1620 ms vs
   baseline 1217-1579 ms (~0.94x), bst ~0.88x, collatz_big ~0.97x, tak ~0.96x — smaller than
   the harness's 0.77x but same direction for sieve/bst.

### Noise caveat

This box shows high run-to-run variance (individual sieve runs ranged 1216-2455 ms across
binaries and rounds). Treat differences under ~10% as noise; the geomean and the O(n²) scaling
probes are the robust signals.

### Raw harness logs

Kept at `D:\Temp\opencode\swarm5\bench_v3_runs5.log` and `D:\Temp\opencode\swarm5\bench_v1_runs3.log`
(UTF-16, as PowerShell 5.1 writes them). The harnesses overwrite `bench\RESULTS_V03.md` and
`bench\RESULTS.md`; those files were restored to their pre-run contents after this snapshot.
