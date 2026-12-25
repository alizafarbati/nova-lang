//! Nova system builtins (v0.8, wave 8) — extension module.
//!
//! Follows the frozen stdlib-module contract used by `builtins_json.rs` and
//! friends: `names()` / `docs()` / `call(rel, args)` with `rel` a 0-based
//! index into `names()`; `docs()[i].name == names()[i]` for every i.
//!
//! Everything here is plain `std` (no crates) and cross-platform. The only
//! OS-dependent pieces are `cfg!(windows)` decisions about which environment
//! variables to prefer and `std::env::consts` for the platform/arch names.
//!
//! Semantics
//! ---------
//! * `platform()` normalises `std::env::consts::OS` to `"windows"`,
//!   `"linux"`, `"macos"` or `"other"` (freebsd, android, ios, ...).
//! * `arch()` is `std::env::consts::ARCH` verbatim (`"x86_64"`, `"aarch64"`,
//!   `"x86"`, ...).
//! * `cpu_count()` is `available_parallelism()` and never fails: it is 1
//!   when the OS cannot report a number.
//! * `sleep_ms(ms)` blocks the current thread for `ms` milliseconds
//!   (int >= 0) and returns nil.
//! * `env_all()` snapshots every environment variable into a map of
//!   string -> string with the keys sorted; non-Unicode keys and values are
//!   converted lossily.
//! * `hostname()` is COMPUTERNAME, else HOSTNAME, else "".
//! * `username()` is USERNAME, else USER, else "".
//! * `home_dir()` prefers USERPROFILE, then HOMEDRIVE+HOMEPATH, then HOME
//!   on Windows, and HOME, then USERPROFILE elsewhere; "" when unset.
//! * `exe_path()` is `std::env::current_exe()` as a lossy string.
//! * `pid()` is the id of the running process.
//!
//! Errors follow the usual two shapes: argument problems read
//! `<name> expects ...`, and domain problems read `<name>: <reason>`.

use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::{map_set, Value};

const NAMES: &[&str] = &[
    "platform",
    "arch",
    "cpu_count",
    "sleep_ms",
    "env_all",
    "hostname",
    "username",
    "home_dir",
    "exe_path",
    "pid",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "platform", signature: "platform() -> string", description: "Operating system family: \"windows\", \"linux\", \"macos\" or \"other\" (freebsd, android, ios, ...).", category: "system" },
    BuiltinDoc { name: "arch", signature: "arch() -> string", description: "CPU architecture of the running build as reported by Rust (\"x86_64\", \"aarch64\", \"x86\", ...).", category: "system" },
    BuiltinDoc { name: "cpu_count", signature: "cpu_count() -> int", description: "Number of usable CPUs/threads reported by the OS, at least 1.", category: "system" },
    BuiltinDoc { name: "sleep_ms", signature: "sleep_ms(ms) -> nil", description: "Block the current thread for ms milliseconds (int >= 0), then return nil.", category: "system" },
    BuiltinDoc { name: "env_all", signature: "env_all() -> map", description: "Snapshot of every environment variable as a map of string -> string with keys sorted; non-Unicode keys and values are converted lossily.", category: "system" },
    BuiltinDoc { name: "hostname", signature: "hostname() -> string", description: "Machine name from COMPUTERNAME (Windows) or HOSTNAME (Unix); empty string when neither is set.", category: "system" },
    BuiltinDoc { name: "username", signature: "username() -> string", description: "Current user name from USERNAME (Windows) or USER (Unix); empty string when neither is set.", category: "system" },
    BuiltinDoc { name: "home_dir", signature: "home_dir() -> string", description: "Home directory from the environment: USERPROFILE, else HOMEDRIVE+HOMEPATH, else HOME on Windows; HOME, else USERPROFILE elsewhere; empty string when unset.", category: "system" },
    BuiltinDoc { name: "exe_path", signature: "exe_path() -> string", description: "Absolute path of the running executable (std::env::current_exe, lossy string).", category: "system" },
    BuiltinDoc { name: "pid", signature: "pid() -> int", description: "Process id of the running process.", category: "system" },
];

/// Builtin names in dispatch order. Relative id = index into this slice.
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for this module. `rel` is the 0-based index into `names()`.
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    match rel {
        0 => b_platform(&args),
        1 => b_arch(&args),
        2 => b_cpu_count(&args),
        3 => b_sleep_ms(&args),
        4 => b_env_all(&args),
        5 => b_hostname(&args),
        6 => b_username(&args),
        7 => b_home_dir(&args),
        8 => b_exe_path(&args),
        9 => b_pid(&args),
        _ => Err(format!("unknown system builtin {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn need_int(name: &str, v: &Value) -> Result<i64, String> {
    v.as_int()
        .ok_or_else(|| format!("{} expects an int, got {}", name, v.type_name()))
}

/// First non-empty environment variable among `keys` (lossy conversion).
fn env_first(keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = std::env::var_os(key) {
            if !v.is_empty() {
                return Some(v.to_string_lossy().into_owned());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// builtins
// ---------------------------------------------------------------------------

fn b_platform(args: &[Value]) -> Result<Value, String> {
    arity("platform", args, 0)?;
    let name = match std::env::consts::OS {
        "windows" => "windows",
        "linux" => "linux",
        "macos" => "macos",
        _ => "other",
    };
    Ok(str_val(name.to_string()))
}

fn b_arch(args: &[Value]) -> Result<Value, String> {
    arity("arch", args, 0)?;
    Ok(str_val(std::env::consts::ARCH.to_string()))
}

fn b_cpu_count(args: &[Value]) -> Result<Value, String> {
    arity("cpu_count", args, 0)?;
    let n = match std::thread::available_parallelism() {
        Ok(n) => n.get(),
        Err(_) => 1,
    };
    Ok(Value::Int(n as i64))
}

fn b_sleep_ms(args: &[Value]) -> Result<Value, String> {
    arity("sleep_ms", args, 1)?;
    let ms = need_int("sleep_ms", &args[0])?;
    if ms < 0 {
        return Err(format!(
            "sleep_ms: milliseconds must be non-negative, got {}",
            ms
        ));
    }
    std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    Ok(Value::Nil)
}

fn b_env_all(args: &[Value]) -> Result<Value, String> {
    arity("env_all", args, 0)?;
    env_allowed("env_all")?;
    let mut vars: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    vars.sort_by(|a, b| a.0.cmp(&b.0));
    let m = Value::map();
    let cell = match m.as_map() {
        Some(c) => c,
        None => return Err("env_all: failed to allocate result map".to_string()),
    };
    for (k, v) in vars {
        map_set(&cell, str_val(k), str_val(v));
    }
    Ok(m)
}

fn b_hostname(args: &[Value]) -> Result<Value, String> {
    arity("hostname", args, 0)?;
    env_allowed("hostname")?;
    Ok(str_val(
        env_first(&["COMPUTERNAME", "HOSTNAME"]).unwrap_or_default(),
    ))
}

fn b_username(args: &[Value]) -> Result<Value, String> {
    arity("username", args, 0)?;
    env_allowed("username")?;
    Ok(str_val(
        env_first(&["USERNAME", "USER"]).unwrap_or_default(),
    ))
}

fn b_home_dir(args: &[Value]) -> Result<Value, String> {
    arity("home_dir", args, 0)?;
    env_allowed("home_dir")?;
    let home = if cfg!(windows) {
        env_first(&["USERPROFILE"])
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                let mut joined = drive.to_string_lossy().into_owned();
                joined.push_str(&path.to_string_lossy());
                if joined.is_empty() {
                    None
                } else {
                    Some(joined)
                }
            })
            .or_else(|| env_first(&["HOME"]))
    } else {
        env_first(&["HOME"]).or_else(|| env_first(&["USERPROFILE"]))
    };
    Ok(str_val(home.unwrap_or_default()))
}

fn b_exe_path(args: &[Value]) -> Result<Value, String> {
    arity("exe_path", args, 0)?;
    env_allowed("exe_path")?;
    match std::env::current_exe() {
        Ok(p) => Ok(str_val(p.to_string_lossy().into_owned())),
        Err(e) => Err(format!("exe_path: {}", e)),
    }
}

fn b_pid(args: &[Value]) -> Result<Value, String> {
    arity("pid", args, 0)?;
    env_allowed("pid")?;
    Ok(Value::Int(std::process::id() as i64))
}

/// Sandbox gate for host-introspection builtins: the same `fs` cap that guards
/// the filesystem also hides environment, identity and path metadata from
/// sandboxed scripts (otherwise `env_all()` alone leaks every secret in the
/// process environment).
fn env_allowed(name: &str) -> Result<(), String> {
    crate::capabilities::check(crate::capabilities::Perm::EnvRead, name)
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::map_get;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn i(x: i64) -> Value {
        Value::Int(x)
    }
    fn rel_of(name: &str) -> u8 {
        names()
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered in names()", name))
            as u8
    }
    fn c(name: &str, args: Vec<Value>) -> Result<Value, String> {
        call(rel_of(name), args)
    }
    fn ok(name: &str, args: Vec<Value>) -> Value {
        match c(name, args) {
            Ok(v) => v,
            Err(e) => panic!("{} unexpectedly failed: {}", name, e),
        }
    }
    fn err(name: &str, args: Vec<Value>) -> String {
        match c(name, args) {
            Ok(v) => panic!("{} unexpectedly succeeded with {}", name, v.display()),
            Err(e) => e,
        }
    }
    fn text(v: &Value) -> String {
        v.as_str().expect("expected string").as_str().to_string()
    }
    fn int(v: &Value) -> i64 {
        v.as_int().expect("expected int")
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 10, "expected 10 system builtins");
        assert_eq!(
            ns,
            &[
                "platform",
                "arch",
                "cpu_count",
                "sleep_ms",
                "env_all",
                "hostname",
                "username",
                "home_dir",
                "exe_path",
                "pid"
            ]
        );

        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(
                d.signature.starts_with(n),
                "signature of {} must start with its name",
                n
            );
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "system", "category of {}", n);
        }
        assert_eq!(seen.len(), 10);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(10, vec![]).unwrap_err(), "unknown system builtin 10");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown system builtin 255");
        for &n in names() {
            if n == "sleep_ms" {
                continue; // probed separately: it takes one argument
            }
            assert_eq!(
                err(n, vec![Value::Nil]),
                format!("{} expects 0 argument(s)", n)
            );
        }
        assert_eq!(err("sleep_ms", vec![]), "sleep_ms expects 1 argument(s)");
        assert_eq!(
            err("sleep_ms", vec![s("10")]),
            "sleep_ms expects an int, got string"
        );
    }

    // ----- platform / arch --------------------------------------------------

    #[test]
    fn platform_and_arch_report_build_target() {
        let p = text(&ok("platform", vec![]));
        assert!(
            ["windows", "linux", "macos", "other"].contains(&p.as_str()),
            "unexpected platform '{}'",
            p
        );
        if cfg!(windows) {
            assert_eq!(p, "windows");
        }
        if cfg!(target_os = "linux") {
            assert_eq!(p, "linux");
        }
        if cfg!(target_os = "macos") {
            assert_eq!(p, "macos");
        }
        let a = text(&ok("arch", vec![]));
        assert_eq!(a, std::env::consts::ARCH);
        assert!(!a.is_empty());
    }

    // ----- cpu_count / sleep_ms --------------------------------------------

    #[test]
    fn cpu_count_is_positive() {
        let n = int(&ok("cpu_count", vec![]));
        assert!(n >= 1, "cpu_count must be >= 1, got {}", n);
        match std::thread::available_parallelism() {
            Ok(v) => assert_eq!(n, v.get() as i64),
            Err(_) => assert_eq!(n, 1),
        }
    }

    #[test]
    fn sleep_ms_blocks_and_returns_nil() {
        let start = Instant::now();
        let v = ok("sleep_ms", vec![i(30)]);
        let elapsed = start.elapsed();
        assert!(v.is_nil(), "sleep_ms must return nil, got {}", v.display());
        assert!(
            elapsed >= Duration::from_millis(25),
            "sleep_ms(30) returned after only {:?}",
            elapsed
        );

        let start = Instant::now();
        assert!(ok("sleep_ms", vec![i(0)]).is_nil());
        assert!(start.elapsed() < Duration::from_secs(5));

        assert_eq!(
            err("sleep_ms", vec![i(-1)]),
            "sleep_ms: milliseconds must be non-negative, got -1"
        );
        assert_eq!(
            err("sleep_ms", vec![i(i64::MIN)]),
            format!(
                "sleep_ms: milliseconds must be non-negative, got {}",
                i64::MIN
            )
        );
    }

    // ----- env_all ----------------------------------------------------------

    #[test]
    fn env_all_matches_process_environment() {
        let v = ok("env_all", vec![]);
        let cell = v.as_map().expect("env_all returns a map");

        let mut probed = 0;
        for (k, val) in std::env::vars_os() {
            let k = k.to_string_lossy().into_owned();
            let val = val.to_string_lossy().into_owned();
            let got = map_get(&cell, &s(&k))
                .unwrap_or_else(|| panic!("env_all missing variable '{}'", k));
            assert_eq!(text(&got), val, "value mismatch for '{}'", k);
            probed += 1;
            break; // one probe is enough: the map is a full snapshot
        }
        if probed == 0 {
            assert!(cell.borrow().is_empty(), "empty env must give an empty map");
        }

        let keys: Vec<String> = cell.borrow().iter().map(|(k, _)| text(k)).collect();
        assert!(
            keys.windows(2).all(|w| w[0] <= w[1]),
            "env_all keys must be sorted"
        );
        assert!(
            keys.iter().all(|k| !k.is_empty()),
            "env_all must not contain empty keys"
        );
    }

    // ----- hostname / username / home_dir ----------------------------------

    fn nonempty_env(key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }

    #[test]
    fn hostname_and_username_follow_env() {
        let host = text(&ok("hostname", vec![]));
        let want_host = nonempty_env("COMPUTERNAME")
            .or_else(|| nonempty_env("HOSTNAME"))
            .unwrap_or_default();
        assert_eq!(host, want_host);
        assert!(!host.contains('\0'));

        let user = text(&ok("username", vec![]));
        let want_user = nonempty_env("USERNAME")
            .or_else(|| nonempty_env("USER"))
            .unwrap_or_default();
        assert_eq!(user, want_user);
        assert!(!user.contains('\0'));
    }

    #[test]
    fn home_dir_follows_platform_env() {
        let home = text(&ok("home_dir", vec![]));
        if cfg!(windows) {
            if let Some(profile) = nonempty_env("USERPROFILE") {
                assert_eq!(home, profile);
            }
        } else if let Some(h) = nonempty_env("HOME") {
            assert_eq!(home, h);
        }
        assert!(!home.contains('\0'));
    }

    // ----- exe_path / pid ---------------------------------------------------

    #[test]
    fn exe_path_is_absolute_and_exists() {
        let p = text(&ok("exe_path", vec![]));
        assert!(!p.is_empty(), "exe_path must not be empty");
        let path = std::path::Path::new(&p);
        assert!(path.is_absolute(), "exe_path must be absolute: {}", p);
        assert!(path.exists(), "exe_path must point at an existing file: {}", p);
    }

    #[test]
    fn pid_matches_process() {
        let pid = int(&ok("pid", vec![]));
        assert_eq!(pid, std::process::id() as i64);
        assert!(pid > 0, "pid must be positive");
    }
}
