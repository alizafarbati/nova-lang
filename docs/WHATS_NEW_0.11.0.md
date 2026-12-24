# Nova 0.11.0 — cross-platform hardening & distribution

v0.11.0 closes the Windows-only bottlenecks and turns the repo into a portable, CI-tested,
crates.io-ready project. No language syntax changed.

## Distribution & platforms

- **`rust-toolchain.toml` removed from the repository.** `cargo build --release` now works with
  whatever stable Rust a contributor or CI runner has (Linux, macOS, Windows). The reference
  Windows machine keeps its GNU toolchain via a local rustup override
  (`rustup override set stable-x86_64-pc-windows-gnu`, stored outside the repo in
  `~/.rustup/settings.toml`).
- **GitHub Actions CI** — `.github/workflows/ci.yml`: build matrix on
  `windows-latest` / `ubuntu-latest` / `macos-latest`, full `cargo test --release` (Windows is the
  reference platform; non-Windows test status is advisory until Windows-specific fixtures are
  split out), plus `nova test tests_nova` and the golden `examples/run_all.ps1` on Windows.
- **GitHub Releases** — `.github/workflows/release.yml`: on a `v*` tag it builds release binaries
  for all three OSes and attaches `nova-windows-x64.exe`, `nova-linux-x64`, `nova-macos-arm64`
  to the release.
- **crates.io-ready package** — package renamed to `nova-lang` (the binary and library crate
  names stay `nova`: `[lib] name = "nova"`, `[[bin]] name = "nova"`), LICENSE MIT, description,
  keywords, categories, repository and README metadata all present.
- **Cross-platform HTTPS** — `http_request` keeps SChannel on Windows (zero dependencies) and
  adds an automatic fallback on other platforms that drives the system `openssl` CLI
  (`openssl s_client -verify_return_error -verify_hostname …`). OpenSSL validates the chain and
  the hostname; if `openssl` is missing the error names the requirement.

## Deep-test fixes (sandbox / MCP / pkg)

- `env(name)` (core builtin) is now gated under `--sandbox` / `NOVA_SANDBOX=1`
  (`env: io: disabled by NOVA_SANDBOX`), matching the gated `env_all`.
- `path_absolute(p)` is now gated the same way (it read the process cwd); `path_normalize`,
  `path_join`, `basename`, `dirname`, `extension` remain pure.
- MCP `nova_check`: `path` is confined to the workspace root (`NOVA_MCP_ROOT` or the cwd) and
  the check runs in a sandboxed child (`NOVA_SANDBOX=1`), so compile-time `import` reads are
  blocked unless `NOVA_MCP_UNSAFE=1`.
- MCP `nova_test`: now runs `nova test` in a sandboxed child (`NOVA_SANDBOX=1`, bounded by the
  MCP timeout) with the target path confined to the workspace root; the tool result carries the
  captured report and exit status (previously only an exit code, reported to server stdout).
- `nova pkg add <name>@<version>`: the version from the CLI spec is validated with `valid_name`
  before any registry path join (previously `nova pkg add pkg@../../dir` could resolve outside
  the registry); `version_dirs` ignores entries that are not valid names; bare local package
  directories must also have valid names.

## Runtime

- **Automatic cycle collection is on by default.** The value layer triggers a Bacon–Rajan trial
  deletion sweep whenever tracked array/map allocations cross a threshold (10 000 by default,
  growing geometrically after each sweep; aborts safely when a cell is borrowed).
- **`NOVA_GC_THRESHOLD=<n>`** overrides the base threshold (clamped to >= 100) — lower it in
  long-running MCP / embedding sessions that allocate lots of cyclic data.

## Verification

- `cargo test --release --no-fail-fast` → **1,380 passed**, 0 failed, 5 ignored
  (lib 592, bin 656, agent_cli_lang 17, benchcmd_lang 7, cli_lang 50, fuzz_lang 25,
  io_lang 10, lang 13, optimizer_v2_lang 5, pkg_lang 2, repl_v3_lang 3; 1 doctest ignored).
- `nova test tests_nova` → 68 passed; `examples\run_all.ps1` → 61 passed.
- New tests: `pkg::tests::add_rejects_traversal_versions_from_the_registry`,
  `mcp::tests::nova_check_confines_paths_to_the_workspace`,
  `tests/io_lang.rs::check_with_sandbox_env_blocks_imports` plus `env()` / `path_absolute()`
  entries in `sandbox_blocks_imports_and_host_metadata`.

## Branding

- The **Nova logo** — an 8-point compass star drawn as two overlapping outlined 4-point stars
  above a heavy `NOVA` wordmark — lives in `assets/` as hand-written SVG (`logo-white.svg`,
  `logo-dark.svg`, `logo-badge.svg`, `logo-mark-white.svg`, `logo-mark-dark.svg`,
  `logo-mark-badge.svg`) with rasterized PNGs (`logo-*.png`, `mark-*.png`), a 32 px
  `favicon.ico`, and the VS Code extension icon (`editors/vscode/icon.png`).
- The README header shows `assets/logo-badge.svg` (dark tile, white lockup).

## Still open

- Publishing to crates.io and the VS Code Marketplace needs account credentials.
- Static (compile-time) type checking beyond literal initializers, branch coverage, DAP source
  maps / attach mode, git registries in `nova pkg`, and the WASM heap-type subset are the
  planned follow-ups.
