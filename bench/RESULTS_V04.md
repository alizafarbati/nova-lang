# Nova v0.5 Benchmark Results (bench/v4)

- **Timestamp:** 2026-12-23T11:38:49+05:00
- **Runs per benchmark:** 3 (median reported)
- **Baseline:** `D:\Temp\opencode\swarm3\baseline\nova-v0.3.exe` (nova 0.3.0)
- **Candidate:** `C:\Users\Precision\Desktop\nova-lang\target\release\nova.exe` (nova 0.5.0)
- **Geometric mean speedup:** 0.86x

| Benchmark | Base ms | Cand ms | Speedup | Output |
|---|---:|---:|---:|---|
| b_closure | n/a | 2365.7 | n/a | n/a |
| b_import | n/a | 822.3 | n/a | n/a |
| b_mapheavy | 1783.6 | 2067.6 | 0.86x | ok |
| b_match | n/a | 1724.8 | n/a | n/a |
| b_regex | n/a | 1409.4 | n/a | n/a |
| b_try_err | n/a | 776.3 | n/a | n/a |
| b_try_ok | n/a | 1033.0 | n/a | n/a |

n/a = baseline could not run this benchmark (6 row(s)); the baseline binary predates the v0.4/v0.5 feature it exercises. The candidate ran it successfully.

## Outputs (candidate)

- **b_closure:** `closure size=4000 rounds=120 checksum=249155520`
- **b_import:** `import n=30000 primes=3245 lib=1 checksum=47874107`
- **b_mapheavy:** `map n=50000 kept=1000 sum_keys=6890 sum_vals=299989 probe=148994`
- **b_match:** `match n=1000000 checksum=12300000`
- **b_regex:** `regex bytes=12446 rounds=60 hits=360000 replaced=630000`
- **b_try_err:** `try_err n=600000 caught=200000 checksum=1999995`
- **b_try_ok:** `try_ok n=1000000 checksum=96998110`

