# Nova 0.10.1 — Security hardening release

A hardening pass over the edges of the sandbox and the tooling, from an external
review of 0.10.0. No language changes.

## Package manager (`nova pkg`)

- **Lockfile validation.** `nova pkg install` now validates every
  `[[package]] name` and `version` in `nova.lock` as a single path component
  (ASCII alphanumerics, `-`, `_`, `.`; never `.`/`..` or separators) before
  anything is joined to a path. A crafted lockfile can no longer delete or
  overwrite directories outside `nova_modules/`.
- **Checksum before replace.** The registry copy's SHA-256 digest is checked
  before the destination is removed/replaced (a mismatch used to be reported
  only after the copy).
- **Manifest validation.** `nova pkg publish` and local `nova pkg add` validate
  the manifest's `[package] name`/`version` before joining them onto the
  registry or `nova_modules` path.
- **Links refused.** `copy_dir` refuses symlinks and Windows junctions/reparse
  points instead of following them, so a package cannot pull in files from
  outside its own tree.
- **UTF-8 BOM.** `nova.toml` / `nova.lock` written with a BOM (PowerShell 5.1
  `Set-Content -Encoding utf8`) now parse correctly.

## Sandbox (`--sandbox` / `NOVA_SANDBOX=1`)

- **Imports gated.** Compile-time `import` reads now require the `fs`
  capability. A sandboxed script can no longer use `import` as a file-existence
  or content oracle (`line N: cannot import '<path>': io: disabled by
  NOVA_SANDBOX`).
- **Host metadata gated.** `env_all`, `hostname`, `username`, `home_dir`,
  `exe_path`, `pid`, `cwd`, `temp_dir` and `file_exists` require the `fs`
  capability, closing the `env_all()` secret leak and the path existence oracle
  under the sandbox.

## MCP server (`nova mcp`)

- `nova_run` now executes **sandboxed by default**:
  `--sandbox --limit-ops 50000000 --timeout 15000`. Set `NOVA_MCP_UNSAFE=1` in
  the server's environment to restore the previous unrestricted behavior.
- `nova_run`'s `path` argument must resolve inside the workspace root
  (`NOVA_MCP_ROOT`, default the server's working directory).
- Inline source is written with `create_new` to a randomized file name (a
  pre-created file is never overwritten), in cwd first, then the temp dir.

## Runtime

- **Coverage counting is thread-local.** `coverage::enable()` only arms the
  calling thread, so parallel test threads and `thread_run` children cannot
  pollute another run's counters. Fixes the one flaky test
  (`testrunner::tests::coverage_flag_records_per_file_summaries`).

## Docs and metadata

- `nova doc` now reports the real crate version and a current CLI table.
- `nova help` lists `nova pkg` and `nova dap`.
- `ARCHITECTURE.md` builtin numbers and C-backend coverage refreshed.
- `docs/AGENTS.md` carries a v0.10 update block with the MCP trust model and
  the current sandbox scope.
- **Added `LICENSE` (MIT)** and `license = "MIT"` in `Cargo.toml`.

## Verification

- `cargo test --release` — 1,377 passed, 0 failed, 5 ignored.
- `nova test tests_nova` — 68 passed. `examples\run_all.ps1` — 61 passed.
- New regression tests: 3 in `pkg` (lockfile names, manifest names, BOM),
  2 in `mcp` (sandboxed `nova_run` args, workspace confinement),
  1 in `tests/io_lang.rs` (sandbox blocks imports and host metadata).

## Compatibility

- Behavior changes only around the sandbox, package manager and MCP defaults;
  programs that never import, read files or use host-metadata builtins under
  `--sandbox` are unaffected.
- `.novac` bytecode format unchanged.
