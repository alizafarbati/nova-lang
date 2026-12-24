# Nova v5 Benchmark Results (bench/v5)

- **Timestamp:** 2026-12-23T22:16:25+05:00
- **Runs per benchmark:** 3 (median reported; every run's output checked for equality)
- **Baseline:** `` (none)
- **Candidate:** `C:\Users\Precision\Desktop\nova-lang\target\release\nova.exe` (nova 0.7.0)
- **Feature set:** v0.6 - structs, maps, closures/HOFs, match, try/catch happy path, imports, fmtx/json/regex/crypto/mathx builtins

| Benchmark | Base ms | Cand ms | Speedup | Output |
|---|---:|---:|---:|---|
| closure_calls | n/a | 665.4 | n/a | ok |
| hof_chain | n/a | 327.1 | n/a | ok |
| json_roundtrip | n/a | 231.2 | n/a | ok |
| map_build | n/a | 109.2 | n/a | ok |
| map_iter | n/a | 395.9 | n/a | ok |
| regex_scan | n/a | 584.4 | n/a | ok |
| struct_fields | n/a | 657.6 | n/a | ok |
| try_depth | n/a | 131.1 | n/a | ok |

## Outputs (candidate, identical across 3 run(s))

- **closure_calls:** `closure_calls n=1000000 closures=8 checksum=12999972`
- **hof_chain:** `hof_chain n=100000 mapped=100000 kept=66700 total=67333078 even=25223636`
- **json_roundtrip:** `json_roundtrip rounds=2000 bytes=924 checksum=1867984`
- **map_build:** `map_build n=10000 len=10000 checksum=4995000`
- **map_iter:** `map_iter size=5000 rounds=40 checksum=2784840`
- **regex_scan:** `regex_scan bytes=43999 rounds=20 hits=192000`
- **struct_fields:** `struct_fields n=1000000 x=1000001 y=1000001 age=1030 checksum=6527497`
- **try_depth:** `try_depth n=100000 checksum=23999325`

