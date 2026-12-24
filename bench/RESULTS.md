# Nova Benchmark Results

- **Timestamp:** 2026-12-17T00:55:07+05:00
- **Runs per benchmark:** 3
- **Benchmark directory:** `C:\Users\Precision\Desktop\nova-lang\bench`

## Binaries

| Role | Version | Size (bytes) | SHA-256 (12) | Path |
|---|---|---|---|---|
| Baseline | nova 0.1.0 | 1433515 | `dd4eb747273f` | `D:\Temp\opencode\swarm\baseline\nova-baseline.exe` |
| Candidate | nova 0.2.0 | 1738591 | `6d5576d5629b` | `C:\Users\Precision\Desktop\nova-lang\target\release\nova.exe` |

## Results (median ms)

| Benchmark | Baseline ms | Candidate ms | Speedup | Output |
|---|---:|---:|---:|---|
| arrays | 490.4 | 68.0 | 7.22x | ok |
| collatz | 747.6 | 109.7 | 6.82x | ok |
| fib | 468.3 | 58.7 | 7.97x | ok |
| loop | 676.3 | 112.5 | 6.01x | ok |
| nested | 400.9 | 41.0 | 9.77x | ok |
| primes | 572.3 | 85.4 | 6.70x | ok |
| strings | 155.1 | 51.4 | 3.02x | ok |

## Raw per-run timings

<details>
<summary>Per-run milliseconds (in execution order)</summary>

| Benchmark | Baseline runs (ms) | Candidate runs (ms) |
|---|---|---|
| arrays | 523.1, 490.4, 475.8 | 76.3, 66.3, 68.0 |
| collatz | 684.6, 945.2, 747.6 | 106.6, 119.5, 109.7 |
| fib | 503.8, 464.9, 468.3 | 54.5, 61.7, 58.7 |
| loop | 738.9, 676.3, 647.6 | 101.5, 112.5, 116.5 |
| nested | 400.9, 380.6, 403.0 | 48.3, 41.0, 36.3 |
| primes | 857.5, 547.6, 572.3 | 85.4, 72.0, 90.8 |
| strings | 155.6, 148.2, 155.1 | 176.8, 49.1, 51.4 |

</details>

## Output verification

- **arrays** (ok): baseline = `120000 5759527`; candidate = `120000 5759527`
- **collatz** (ok): baseline = `3711 237`; candidate = `3711 237`
- **fib** (ok): baseline = `121393`; candidate = `121393`
- **loop** (ok): baseline = `44999850000`; candidate = `44999850000`
- **nested** (ok): baseline = `409374`; candidate = `409374`
- **primes** (ok): baseline = `6057`; candidate = `6057`
- **strings** (ok): baseline = `50000`; candidate = `50000`

