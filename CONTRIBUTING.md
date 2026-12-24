# Contributing to Nova

Nova is a zero-dependency Rust project: `Cargo.toml` has no `[dependencies]`
section and adding one is a design decision, not a detail. This guide covers
building, testing, formatting expectations and the two data-driven test
systems (`tests_nova` and examples/goldens).

## 1. Prerequisites

| Need | Why |
|---|---|
| Rust stable (edition 2021) | `Cargo.toml:4` |
| GNU toolchain on the reference Windows box only | On Windows the MSVC linker is broken on the reference machine (no Windows SDK `kernel32.lib`, and MSYS2's `link.exe` shadows the real one); that machine uses a local rustup override (`rustup override set stable-x86_64-pc-windows-gnu`). The repo itself ships no `rust-toolchain.toml`, so any stable toolchain builds it |
| `gcc` on `PATH` | Only for `nova cc` (the C backend shells out to `gcc -O2 -std=c99 … -lm`, `src/main.rs:347-354`). Everything else works without it |
| PowerShell 5.1 (Windows) | The helper scripts are PowerShell; see §8 for the quirks |

No other tooling is required. The lexer, parser, VM, JSON handling in the LSP,
regex engine, crypto hashes and serializer are all implemented in-tree.

## 2. Build

```powershell
cargo build --release      # binary: target\release\nova.exe
```

or, on Windows, the wrapper that documents the toolchain choice:

```powershell
.\build.bat                # = cargo build --release, see build.bat:1-3
```

A debug build (`cargo build`) works too, but the suites are tuned for release
builds (the fuzz suite enforces a per-process timeout, `tests/fuzz_lang.rs:5`),
so use `--release` when in doubt.

Verify:

```text
> .\target\release\nova.exe version
nova 0.6.0
```

## 3. Test commands

All suites, from the repository root:

```powershell
cargo test --release                        # unit + integration tests
.\target\release\nova.exe test tests_nova    # 63 language test files
powershell examples\run_all.ps1 -Exe .\target\release\nova.exe   # 43 golden examples
```

`examples\run_all.ps1` defaults `-Exe` to the reference machine's build path
(`examples/run_all.ps1:24-27`), so pass `-Exe` when your binary lives
elsewhere.

Additional suites and variants:

```powershell
.\target\release\nova.exe test "tests_nova --filter struct"    # name filter
.\target\release\nova.exe test "tests_nova --list"              # discover only
.\target\release\nova.exe test "tests_nova --fail-fast"
.\target\release\nova.exe test tests_nova --json                # machine-readable
.\target\release\nova.exe bench --runs 3                        # benchmark bench/**
$env:NOVA_FUZZ_N = "5"; cargo test --release --test fuzz_lang    # fuzz harder
```

`--filter`, `--list` and `--fail-fast` are parsed by the test runner out of the
*target string* (`src/testrunner.rs:19-24`, `:170-217`), and the CLI only
forwards `args[2]` plus `--json` (`src/main.rs:268-275`) — so they must be
quoted together with the directory as above. `nova test tests_nova --filter
struct` silently ignores the filter and runs everything.

`nova bench` on v0.6.0 reports `bench: 32 files, 2 failed` (exit 1): the bench
runner compiles files without expanding imports (`src/benchcmd.rs:186-196`), so
`bench/v4/b_import.nova` and `bench/v5/regex_scan.nova` fail with `import must
be expanded before compilation`. That is a known limitation, not a broken
checkout.

Expected state of a healthy tree (verified on v0.6.0):

- `cargo test --release`: every suite `ok` (two unit-test targets plus seven
  integration suites).
- `nova test tests_nova`: `63 passed, 0 failed, 63 total`.
- `examples\run_all.ps1`: `43 passed, 0 failed`.

## 4. Formatting and lint expectations

- **rustc warnings: zero.** `cargo build --release` must stay warning-free.
  Do not add `#[allow(...)]` to silence a warning you introduced; fix it.
- **rustfmt is advisory, not enforced.** The v0.6.0 tree is *not*
  rustfmt-clean: `cargo fmt -- --check` reports diffs in many files. Do not run
  `cargo fmt` across the tree (it would reformat thousands of untouched
  lines); match the style of the file you are editing.
- **clippy is advisory.** `cargo clippy --release` finishes with no errors but
  reports style lints (33 warnings in the lib target, 41 in the bin target on
  v0.6.0). Don't add new ones; don't fix unrelated ones in the same change.
- **`nova fmt` is the Nova formatter**, not the Rust one. If you edit `.nova`
  files (examples, `tests_nova`), run `.\target\release\nova.exe fmt <file>`
  and keep the output.

## 5. Writing `tests_nova` files

`tests_nova/*.nova` are plain Nova programs, not a special format:

- **Naming / discovery.** Files ending in `_test.nova` are discovered
  recursively (`src/testrunner.rs:272-297`). Subdirectories work
  (`tests_nova/imports/` holds helper modules, not tests).
- **Pass/fail.** A file passes when it runs to completion without a runtime
  error (`run_file`, `src/testrunner.rs:342-353`). Use `assert(cond, msg?)`:
  a failing assert raises a runtime error and fails the file.
- **Self-contained.** A test file gets a fresh VM; no state leaks between
  files. `print()` output is allowed but not compared (except in `--json`
  mode where it appears before the JSON line).
- **Imports** are resolved relative to the test file, so a helper module
  next to it is `import "imports/mathx.nova";`-style.
- **Style.** Prefer many small asserts with a message naming the property:
  ```nova
  // Array basics: literals, reference semantics, indexing, push/pop.
  let a = [1, 2, 3];
  assert(len(a) == 3);
  assert(a[-1] == 3, "negative index from the end");
  assert([] == []);
  ```
  (that is the shape of `tests_nova/array_basic_test.nova:1-9`).
- **Add one file per feature area**, named after what it tests
  (`exceptions_cleanup_test.nova`, not `more_tests2.nova`).
- Run just your file: `nova test tests_nova\my_feature_test.nova` (a file
  argument is run whatever its name, `src/testrunner.rs:5-6`).

## 6. Adding examples with goldens

`examples/run_all.ps1` runs every example that has a recorded expected output:

1. Add `examples/<name>.nova`.
2. Add `examples/expected/<name>.out` with the exact stdout the example
   should print (no trailing whitespace matters after the script's `TrimEnd`,
   but keep it clean anyway).
3. Generate the golden from the real binary once you are confident the output
   is correct:
   ```powershell
   .\target\release\nova.exe run examples\<name>.nova | Set-Content -Encoding utf8 examples\expected\<name>.out
   ```
   Note: PowerShell 5.1 `Set-Content -Encoding utf8` writes a UTF-8 *BOM*.
   The comparison normalizes CRLF and trims trailing whitespace on both sides
   (`examples/run_all.ps1:53-58`), but the BOM would be part of the first
   line's text. Prefer writing the file with an editor, or strip the BOM, or
   check the golden with `Get-Content` after generating it.
4. **Output must be deterministic**: no `time_ms()`, `rand_*`, `env()`,
   `args()` or absolute paths, or the golden will not match on other machines.
5. Run `powershell examples\run_all.ps1 -Exe .\target\release\nova.exe -Verbose`
   and confirm your example passes.

Examples are also the differential input corpus for the optimizer and
serializer test suites, so every new example automatically gets optimized,
serialized, decoded, disassembled and compared.

## 7. Extending the compiler, VM or stdlib

Read `docs/COMPILER_INTERNALS.md` first. It has step-by-step checklists for:

- adding a builtin (§11) including the `names()`/`docs()` glue and the
  contract test that pins the catalog size;
- adding an opcode (§12) including the serializer tag and optimizer fallout;
- adding an optimizer pass (§10.3).

The three invariants that break most often:

1. `Chunk::lines` must stay parallel to `Chunk::code`.
2. Every jump target must be remapped when instructions move.
3. `names()` and `docs()` must stay index-aligned in every builtins module,
   and the aggregate count test in `src/builtins.rs` must be updated when you
   add a builtin.

## 8. Windows / PowerShell gotchas

- PowerShell 5.1 has no `&&` / `||`. Chain with
  `cmd1; if ($?) { cmd2 }`.
- `nova.exe : error: ...` output followed by a `NativeCommandError` is
  PowerShell treating a native program's stderr as an error record when you
  pipe with `2>&1`. The program's exit code is still in `$LASTEXITCODE`;
  check that instead of trusting `$?`.
- Redirection `>` writes UTF-16 in PowerShell 5.1. For text files the Nova
  toolchain re-reads (e.g. fmt round-trips), write UTF-8 without BOM:
  `[IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding($false)))`.
  The Nova lexer does skip a UTF-8 BOM (`src/lexer.rs:109-112`), but
  `nova fmt --check` compares exact text and will report a BOM-prefixed file
  as "not formatted".
- Call an executable stored in a variable with the call operator:
  `& $nova run file.nova`, not `$nova run file.nova`.

## 9. Code style

Match the surrounding code; the codebase is consistent and easy to imitate.

- **Module docs**: every module starts with `//!` explaining its role and
  contracts (e.g. `src/value.rs:1-14`, `src/serialize.rs:1-91`).
- **Errors**: `Result<T, String>` everywhere, messages start with the source
  location when available (`"line 3: ..."`) or the failing operation
  (`"split expects a string, got int"`). No panics on user input.
- **No `unsafe` without a reason**: the only `unsafe` is the `Rc` refcount
  plumbing in `src/value.rs` plus the raw-pointer accessors next to it.
- **Value representation independence**: code outside `value.rs` must use the
  accessor API only, never pattern-match on internals
  (`src/builtins.rs:11-13`).
- **Exhaustive matches**: prefer matching all variants (no `_` arm) in the
  compiler/VM/optimizer/serializer so a new `Op` becomes a compile error
  everywhere it must be handled.
- **No new dependencies.**
- Keep allocation off hot paths: the VM passes slices to native builtins and
  drains the operand stack for calls (`src/vm.rs:483-521`); extension builtins
  take `&[Value]`.

## 10. Pull request checklist

- [ ] `cargo build --release` is warning-free.
- [ ] `cargo test --release` is green (all suites).
- [ ] `.\target\release\nova.exe test tests_nova` is green; new behavior has a
      new `*_test.nova` file.
- [ ] `examples\run_all.ps1 -Exe .\target\release\nova.exe` is green; new
      user-visible behavior has an example + golden.
- [ ] Optimizer changes: differential parity with `NOVA_NO_OPT=1` holds.
- [ ] New builtin: `nova doc --json` shows it; aggregate count test updated.
- [ ] New opcode: serializer tag added; `cargo test` roundtrips still pass.
- [ ] No unrelated reformatting, no new dependencies, no new rustc warnings.
- [ ] Docs updated when behavior or the CLI changed (`README.md`, `docs/`,
      `ARCHITECTURE.md`, `docs/COMPILER_INTERNALS.md`).
