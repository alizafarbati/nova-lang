# Nova Performance Notes

Performance analysis of the Nova bytecode VM (nova 0.4.0, 2026-12-23). Every number below
was measured on this machine; anything not measured is labelled a hypothesis. Re-measure with
`nova bench --runs 5` (in-process) and `scripts\bench_v3.ps1 -Runs 5` (wall clock). This box is
noisy: treat sub-10% deltas as noise.

## Evidence base

- **Global access penalty.** The same 2M-iteration `x += 1` loop, 5-run medians:
  globals **446 ms** vs function locals **129 ms** → **3.46x** slower with globals.
- **String `for` loop is O(n²).** Iterating a 100k-char string: ~458 ms; 200k chars: ~2343 ms
  (5.1x for 2x input). str_ops iterates a 108k-char string, ~500 ms of its 571 ms total.
- **String concat is O(n²).** 100k `s = s + "a"`: ~241 ms; 200k: ~926 ms (3.8x for 2x).
- **Opcode mix.** `GetGlobal` is the most frequent static opcode in every v3 bench
  (sieve_big 33, str_ops 58, bst 47, matmul 42, collatz_big 20 of 79 instructions).
  sieve's inner marking loop (disasm 0065-0082) runs 5 `GetGlobal` + 1 `SetGlobal` per iteration.
- **v3 harness geomean vs v0.2: 0.99x**; in-process slowest: collatz_big 1008.9 ms,
  sieve_big 989.0 ms, str_ops 571.2 ms, tak 232.9 ms, bst 184.3 ms.

## Top 10 optimization ideas (ranked by expected win / effort)

### 1. Hoist `IterLen` out of the `for` loop condition for immutable iterables
- **Where:** `src\compiler.rs:505-510` (loop condition emits `IterLen` every iteration),
  `src\vm.rs:532-551` (`IterLen`), `539-545` (string path calls `is_ascii()` / `chars().count()`).
- **Why:** every `for` iteration re-computes the length. For strings that is a full O(len) scan
  per element → O(n²) (measured 5.1x scaling for 2x input). Ranges and strings are immutable,
  so hoisting into a hidden local is semantics-preserving for them; arrays/maps can keep the
  per-iteration read (their length can change through the shared `Rc<RefCell<...>>`).
- **Win:** very high on string loops (str_ops ~500 ms → a few ms of length scanning).
- **Effort:** low. One extra temp local + a `SetLocal` before the loop in the desugar.

### 2. Global slot table with per-site inline cache
- **Where:** `src\vm.rs:30` (`globals: HashMap<String, Value>`), `158-185`
  (`GetGlobal`/`SetGlobal` hash the name on every execution).
- **Why:** top-level `let`s stay in a string-keyed HashMap forever. Resolve each
  `GetGlobal(i)`/`SetGlobal(i)` const index to a `Vec<Value>` slot once at load time; keep the
  HashMap only as the late-binding fallback for REPL-defined names. A per-instruction cache
  (`(const_idx, slot)`) makes the hit path a compare + vector index.
- **Win:** high — measured 3.46x between globals and locals; hits sieve_big, collatz_big,
  bst, str_ops, matmul, i.e. 5 of 8 v3 benches.
- **Effort:** medium (touches `run_program`, `GetGlobal`/`SetGlobal`, REPL interaction).

### 3. Superinstructions for the patterns the compiler actually emits
- **Where:** dispatch `src\vm.rs:128-147`; peephole phase `src\optimizer.rs:98`, `140`;
  emitters `src\compiler.rs:536-540` (loop `i += 1`), `786-791` (binary ops).
- **Candidates from disassembly:**
  `GetLocal(k); Const(1); Add; SetLocal(k)` → `IncLocal(k)`;
  `GetGlobal(g); Const(k); Add; SetGlobal(g)` → `AddGlobalConst(g, k)`;
  `GetGlobal(g); GetGlobal(h); Lt; JumpIfFalse(t)` → `LtGlobalJump(g, h, t)`;
  `GetLocal(a); GetLocal(b); Lt; JumpIfFalse(t)` → `LtLocalJump(a, b, t)`.
- **Why:** one dispatch + operand decode instead of 3-4, and no intermediate stack traffic.
- **Win:** high (typically 10-30% on interpreter loops); the patterns are everywhere in the
  benches (sieve inner loop, collatz inner loop, every `for`).
- **Effort:** medium. Best done as an optimizer pass so the compiler stays simple.

### 4. Cache the current chunk and drop the per-instruction implicit-return check
- **Where:** `src\vm.rs:129` (`let chunk = &chunks[cid]` re-borrowed every instruction),
  `130-143` (`if ip >= chunk.code.len()` runs before every instruction), `144` (`chunk.code[ip]`).
- **Why:** three dependent loads + a bounds compare per executed opcode before any work happens.
  Append an explicit `Op::Return` to each chunk at load time (semantics are identical), keep
  `&Chunk` in a local updated only on Call/Return, and keep `code` as a slice local.
- **Win:** medium (every instruction pays it).
- **Effort:** low.

### 5. Call fast path
- **Where:** `src\vm.rs:362-421`, especially `403` (`locals.extend(stack.drain(..))`),
  `404` (`stack.pop()`), `405-409` (closure branch), `393-399` (arity check), `384-392`
  (`fn_chunk >= chunks.len()` re-check on every call).
- **Why:** tak is call-bound (4 `GetGlobal(tak)` + 3-4 `Call`s per invocation, disasm chunk 1
  ips 0-29). Each call moves args twice, re-checks invariants that can be validated at load,
  and branches into the closure path even when no closures exist.
- **Win:** medium-high on tak/bst/mergesort/quicksort.
- **Effort:** medium.

### 6. Fast hasher for global names (or a precomputed hash in the const pool)
- **Where:** `src\vm.rs:30`, `158-185`.
- **Why:** the default SipHash is expensive for 1-6 byte keys hashed millions of times.
  The project is zero-dependency (`Cargo.lock` is 148 bytes), so implement a tiny FNV-1a
  `BuildHasher` locally, or store the name hash next to the constant and use it directly.
- **Win:** medium (a slice of idea 2's win, but independent).
- **Effort:** very low.

### 7. In-place string append when the buffer is uniquely owned
- **Where:** `src\vm.rs:813-818` (`add_values` allocates + copies both operands),
  `src\value.rs:113-119` / `179-226` (`Rc<String>` clone/drop).
- **Why:** `s = s + unit` copies the whole accumulated string each iteration (measured O(n²),
  3.8x for 2x). `Rc::get_mut` + `push_str` when `strong_count == 1` turns it into amortized O(1).
  Caveat: `GetGlobal`/`GetLocal` clone the `Rc`, so the count is 2 exactly where it matters;
  this needs a last-use move peephole (or a dedicated append opcode with documented value
  semantics) to actually fire. Without that, only temporaries benefit.
- **Win:** high on concat-heavy scripts (str_ops build loop, mandelbrot-style output).
- **Effort:** medium.

### 8. Character iteration without per-char allocation
- **Where:** `src\vm.rs:623-637` (`char_at_value` builds a new `String` + `Rc` per char),
  `552-568` (`IterGet`).
- **Why:** `for ch in s` allocates one heap string per character. For ASCII, return one of 128
  static one-char `Rc<String>`s (lazy-initialized table), or add an inline small-string value.
  Non-ASCII can keep the allocating path.
- **Win:** medium on string benches (str_ops iterates 108k chars).
- **Effort:** low.

### 9. Array-first index fast path and unchecked stack/locals access
- **Where:** `src\vm.rs:910-931` (`get_index` tests map before the common array case),
  `913`/`920`, `495-531` (`SetIndex`), `186-193` (`locals[base + s]` bounds check per access),
  `194-229` (arithmetic uses `stack.pop().unwrap_or(Nil)`).
- **Why:** every array read pays a tag test for maps it will never be, then an int check,
  borrow, bounds check and `Value` clone. The `Rc` clone in `GetIndex` is inherent to the
  stack machine (the element must stay in the array), but the ordering, the double tag test
  and the bounds checks are not. Frame setup can validate `base + max_slot`, then hot accesses
  can use `get_unchecked` behind `debug_assert`s.
- **Win:** low-medium (matmul, bst, sorts).
- **Effort:** low.

### 10. Compact op encoding + operand stream
- **Where:** `src\bytecode.rs:6-62` (`Op` carries payloads inline), `src\vm.rs:144-147`
  (`chunk.code[ip]` loads a multi-word enum, then `match op` decodes payload per arm).
- **Why:** every instruction moves a 2-word enum through the stack and the match decodes
  operands each time; code size (and icache pressure) grows with every new opcode. A `u8`
  opcode stream with a parallel `u32` operand stream (or `#[repr(u8)]` opcode + operand
  array) makes dispatch a byte load + jump table, and composes with idea 3.
- **Win:** high long-term (20-40% typical for this kind of rewrite), zero immediate.
- **Effort:** high (touches compiler, optimizer, serialize, disassembler, VM).

## Lower-priority observations

- **Map is a linear-scan `Vec`** (`src\value.rs:530-538`, `541-550`): O(n) per lookup. No bench
  exercises maps heavily today, but this is the ceiling for map-heavy programs.
- **`add_const` is a linear scan** (`src\compiler.rs:216-224`) — compile-time only; irrelevant
  for runtime, but a `HashMap` would help very large sources.
- **`MakeArray` allocates `Vec` + `Rc` + `RefCell` per array literal** (`src\vm.rs:459-464`) —
  unavoidable in the current value model.
- **Extended builtins allocate an args `Vec` per call** (`src\vm.rs:424`); native builtins
  (ids < `FIRST_ID`) already avoid it (`433`).
- **The optimizer already covers** constant folding, jump threading, DCE and simple peepholes
  (`src\optimizer.rs:98`, `140`, `344-356`), so ideas above focus on what it does not do.

## Suggested order of attack

1 (low effort, huge string win) → 6 (very low effort) → 4 (low effort, every instruction) →
3 (medium effort, broad win) → 2 (medium effort, biggest measured win) → 5 → 7 → 8 → 9 → 10.

After each change, re-run `nova bench --runs 5` and `scripts\bench_v3.ps1 -Runs 5` and compare
medians; keep changes only when the geomean moves beyond noise.
