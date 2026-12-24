@echo off
rem Uses rust-toolchain.toml (stable-x86_64-pc-windows-gnu) — MSVC linker is broken on this box
cargo build --release %*
