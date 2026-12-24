//! Build script: give the Windows main thread a larger stack.
//!
//! The parser's recursion is capped at `MAX_DEPTH` (320, see `src/parser.rs`),
//! which fits comfortably in the default 1 MiB Windows main-thread stack when
//! built with the GNU toolchain but can overflow before the guard trips when
//! built with MSVC (larger stack frames in the recursive-descent chain).
//! Reserving 8 MiB for the binary's main thread makes the cap safe on every
//! Windows toolchain. Non-Windows targets keep the platform default.

fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "windows" {
        let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        if env == "msvc" {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608,8388608");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
}
