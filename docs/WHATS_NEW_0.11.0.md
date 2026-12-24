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

## Package manager

- **Git dependencies in `nova pkg`.** `nova pkg add` and `[dependencies]` accept git URLs
  (`https://`, `http://`, `ssh://`, `git://`, `file://`, scp-style `git@host:org/repo`, a bare
  repository path, or a `git+`-prefixed URL) with an optional `#<tag|branch|commit>`. The repo
  is cloned/fetched with the system `git` CLI into `~/.nova/git/<name>-<hash>` (override with
  `NOVA_GIT_CACHE`), the ref is resolved to a full commit and checked out; `nova.toml` must be
  at the repository root. `nova.toml` records `name = "git+<url>[#<ref>]"` and `nova.lock`
  entries gain `git = "<url>"` plus `commit = "<sha>"`. `nova pkg install` re-checks out the
  locked commit (failing with a `pkg:` error on commit/package/checksum mismatch), `nova pkg
  list` shows `(git <url>@<commit>)` vs `(registry)`, and `nova pkg remove` drops git deps too.
  A warm clone cache serves offline installs; `nova pkg` stays a CLI tool and is not gated by
  `NOVA_SANDBOX`. (Tests: `pkg_lang` 2 → 6, `pkg::tests` 11 → 13.)

## Runtime

- **Automatic cycle collection is on by default.** The value layer triggers a Bacon–Rajan trial
  deletion sweep whenever tracked array/map allocations cross a threshold (10 000 by default,
  growing geometrically after each sweep; aborts safely when a cell is borrowed).
- **`NOVA_GC_THRESHOLD=<n>`** overrides the base threshold (clamped to >= 100) — lower it in
  long-running MCP / embedding sessions that allocate lots of cyclic data.

## Branch coverage

- `nova run --coverage` now counts conditional branches as well as lines: each compiled
  `JumpIfFalse`/`JumpIfTrue` site (keyed by chunk name + bytecode IP) records `taken` and
  `not_taken`, so `if`/`elif`/`else` arms, short-circuit `&&`/`||` right-hand sides, match-arm
  tests, loops, ternary and range bounds are all measured. Output gains a
  `branches covered A/B (P%)` line; `--json` adds `"branches": {"covered","total","percent"}`
  and `"branch_details": [{"chunk","ip","target","line","taken","not_taken"}]`.
- `nova test --coverage` prints per-file branch summaries and adds an aggregate `branches`
  JSON member (the existing `coverage` member is unchanged).
- Cost: recording lives in the `COV=true` VM monomorphisation only - `COV=false` runs carry
  no branch-recording code and no bytecode change. Sites derive from the final
  post-optimizer chunks, so optimizer-folded branches remove their sites.

## Verification

- `cargo test --release --no-fail-fast` → **1,399 passed**, 0 failed, 5 ignored
  (lib 597, bin 663, agent_cli_lang 17, benchcmd_lang 7, cli_lang 53, fuzz_lang 25,
  io_lang 10, lang 13, optimizer_v2_lang 5, pkg_lang 6, repl_v3_lang 3; 2 ignored unit
  tests per target + 1 doctest ignored).
- `nova test tests_nova` → 68 passed; `examples\run_all.ps1` → 61 passed.
- New tests: `pkg::tests::add_rejects_traversal_versions_from_the_registry`,
  `mcp::tests::nova_check_confines_paths_to_the_workspace`,
  `tests/io_lang.rs::check_with_sandbox_env_blocks_imports` plus `env()` / `path_absolute()`
  entries in `sandbox_blocks_imports_and_host_metadata`; plus 5 branch-coverage unit tests in
  `coverage.rs`, 3 `cli_lang` branch-coverage tests and 2 `pkg::tests` + 4 `pkg_lang`
  git-dependency tests.

## Branding

- The **Nova logo** — a black-hole / accretion-disk artwork above a white `NOVA` wordmark —
  is `assets/logo.png` (1344x756 transparent PNG). Derived copies: the standalone mark
  (`assets/mark.png`), a multi-size `favicon.ico` (16/32/48/64/256) and the VS Code extension
  icon (`editors/vscode/icon.png`), all rendered from the same artwork.
- The README header shows `assets/logo.png` as-is, with no background.
- A solid-black variant is shipped as `assets/logo-black.png` (same artwork composited
  over #000000) for social posts and dark surfaces.

## Still open

- Publishing to crates.io and the VS Code Marketplace needs account credentials.
- Static (compile-time) type checking beyond literal initializers, DAP source maps / attach
  mode, and the WASM heap-type subset are the planned follow-ups.
