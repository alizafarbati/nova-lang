# What's new in Nova 0.6

Nova 0.6 builds on 0.5's match/import/exceptions with records, a bigger
stdlib, a smarter optimizer, a richer LSP, and a C backend that finally
understands maps.

## Language

- **Structs / records**:
  ```nova
  struct Point { x, y };
  let p = Point(1, 2);   // returns the map {"x": 1, "y": 2}
  p.x += 10;            // .field read, write and compound assign
  print(p);             // {"x": 11, "y": 2}

  struct Named { name = "anon", age };
  print(Named(nil, 3).name);  // anon  (default applies when passed nil)
  ```
  A struct declaration is a constructor; field access is sugar over map keys.

## Stdlib

- **12 formatting builtins** (`src/builtins_fmtx.rs`): `format pad_center
  commafy bytes plural title_case snake_case camel_case kebab_case wrap
  indent center_block` → **124 documented builtins** total (`nova doc --json`).

## Performance

- **Optimizer v3** (`src/optimizer.rs`): constant-index folding for immutable
  string/range targets, int-proven algebraic identities (`x + 0`, `x - 0`,
  `x * 1`), bool-proven double-`Not` removal, dead-store elimination for
  `Const; SetLocal` via CFG liveness (try/catch edges included), branch
  inversion, and jump-to-next removal through compaction holes. All passes are
  differential-tested against the unoptimized VM over every example.

## Toolchain

- **LSP v2** (`src/lsp.rs`): `textDocument/documentSymbol`,
  `textDocument/signatureHelp` (builtins, natives, user functions),
  user-function hover, lexer-derived keyword completion, and conservative
  undefined-name hints.
- **REPL**: imports now expand in every pipeline (expression fallback, program
  mode, `:time`, `:load`, `:bench`, EOF flush), plus a `:import <path>` meta
  command with session-persistent definitions.
- **C backend**: map literals and the map builtins (`map keys values has del
  get`) are now emitted to C (`NV_MAP` assoc-list runtime in the prelude),
  byte-identical to the VM on all map examples. Still rejected by `cc`: match,
  closures, try/catch, and builtins outside ids 0–47.
- **Bench suite v4**: `bench/v4/` + `scripts/bench_v4.ps1` +
  `bench/RESULTS_V04.md` (smoke-level: the v0.2 baseline cannot parse newer
  syntax).

## Testing & docs

- `tests_nova` grew to 57 files (struct, exceptions deep/cleanup suites).
- Fuzz round 2: new sections for malformed try/catch, import edge cases,
  match-arm mutation, and corrupted `.novac` of exception-heavy programs
  (13 fuzz tests, no panics/hangs).
- Examples batch 4: exceptions, match_router, modules_demo, closure_pipeline,
  state_machine → 37 examples with goldens.
- LLM task suite extended to 40 graded tasks.
- `docs/COOKBOOK.md` and `docs/ERRORS.md` refreshed; `docs/CHEATSHEET.md`
  gained the struct syntax; `spec/nova.ebnf` documents `struct_decl`.

## Limits (still true)

- C backend rejects match, closures, try/catch, and builtins beyond id 47.
- No package manager, no classes/inheritance (structs are map constructors).
- `%` is int-only; `.novac` v1 files are rejected (rebuild with `nova build`).
