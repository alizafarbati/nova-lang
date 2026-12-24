# Nova v0.3 Benchmark Results (bench/v3)

- **Timestamp:** 2026-12-17T20:21:01+05:00
- **Runs per benchmark:** 3 (median reported)
- **Baseline:** `D:\Temp\opencode\swarm2\baseline\nova-v0.2.exe` (nova 0.2.0)
- **Candidate:** `C:\Users\Precision\Desktop\nova-lang\target\release\nova.exe` (nova 0.3.0)
- **Geometric mean speedup:** 1.07x

| Benchmark | v0.2 ms | v0.3 ms | Speedup | Output |
|---|---:|---:|---:|---|
| bst | 219.2 | 213.1 | 1.03x | ok |
| collatz_big | 1250.3 | 1327.6 | 0.94x | ok |
| matmul | 105.6 | 73.4 | 1.44x | ok |
| mergesort | 129.6 | 126.7 | 1.02x | ok |
| quicksort | 141.4 | 138.6 | 1.02x | ok |
| sieve_big | 1317.0 | 1229.8 | 1.07x | ok |
| str_ops | 857.5 | 830.3 | 1.03x | ok |
| tak | 394.3 | 367.1 | 1.07x | ok |

## Outputs (candidate)

- **bst:** `bst n=12000 nodes=11328 hits=12000 misses=20000 keysum=564664602`
- **collatz_big:** `collatz limit=40000 best_n=35655 best_len=323 total_steps=3932562`
- **matmul:** `matmul n=55 trace=0.04 sum=3.45`
- **mergesort:** `mergesort n=16000 sorted=true checksum=199779429 first=0 last=99991`
- **quicksort:** `quicksort n=20000 sorted=true checksum=867040263 first=31950 last=2147465837`
- **sieve_big:** `sieve n=1000000 primes=78498 sum=37550402023 last=999983`
- **str_ops:** `str_ops chars=92000 tokens=16001 nonempty=16000 joined=92000 replaced=108000 checksum=406131778 idx=-1 alphas=4000 betas=4000 sorted=alpha/gamma ok=true`
- **tak:** `tak x=24 y=16 z=8 result=9`

