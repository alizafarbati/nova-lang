//! Process-wide capability gates (v0.8, wave 12).
//!
//! `builtins_io` and `builtins_net` consult these gates before touching the
//! filesystem or the network, so an embedder (or the CLI) can switch whole
//! classes of side effects off with one call instead of manipulating the
//! environment.
//!
//! Initial state
//! -------------
//! The first call to [`get`] (or any other accessor) reads `NOVA_SANDBOX`
//! exactly once: when it is `1`, both `fs` and `net` start disabled; otherwise
//! both start enabled. [`set`] replaces the state afterwards and the
//! environment is never consulted again.

use std::sync::Mutex;

/// Capability switches for side-effecting builtins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Filesystem access (read, write, append, remove, list, mkdir).
    pub fs: bool,
    /// Network access (TCP, HTTP, DNS, local IP).
    pub net: bool,
}

/// Current state; `None` until first use. The lock both serializes access and
/// guarantees the environment is read exactly once.
static STATE: Mutex<Option<Caps>> = Mutex::new(None);

/// Map the `NOVA_SANDBOX` value to the initial capabilities. Only the exact
/// string `1` disables the gates, matching the historical builtin check.
fn caps_from_env(sandbox: Option<&str>) -> Caps {
    let open = sandbox != Some("1");
    Caps { fs: open, net: open }
}

/// Lock the state, initializing it from the environment on first use.
fn state() -> std::sync::MutexGuard<'static, Option<Caps>> {
    let mut guard = STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.is_none() {
        *guard = Some(caps_from_env(
            std::env::var("NOVA_SANDBOX").ok().as_deref(),
        ));
    }
    guard
}

/// The current capabilities, initialized from `NOVA_SANDBOX` on first use.
pub fn get() -> Caps {
    match *state() {
        Some(caps) => caps,
        None => unreachable!("state() always initializes"),
    }
}

/// Override the capabilities for the rest of the process.
///
/// Takes effect immediately for every thread; the environment is not
/// consulted again after the first use.
pub fn set(caps: Caps) {
    *state() = Some(caps);
}

/// True when filesystem builtins may touch the disk.
pub fn fs_allowed() -> bool {
    get().fs
}

/// True when network builtins may open sockets or resolve names.
pub fn net_allowed() -> bool {
    get().net
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;
    use std::rc::Rc;

    /// Marks the child process of the state probe.
    const PROBE_ENV: &str = "NOVA_CAPABILITIES_PROBE";

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }

    /// 0-based index of `name` in a builtin module's `names()`.
    fn rel(names: &[&str], name: &str) -> u8 {
        names
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered", name)) as u8
    }

    #[test]
    fn caps_from_env_mapping() {
        assert_eq!(caps_from_env(None), Caps { fs: true, net: true });
        assert_eq!(caps_from_env(Some("0")), Caps { fs: true, net: true });
        assert_eq!(caps_from_env(Some("")), Caps { fs: true, net: true });
        assert_eq!(caps_from_env(Some("true")), Caps { fs: true, net: true });
        assert_eq!(caps_from_env(Some("1")), Caps { fs: false, net: false });
    }

    /// The capability state is process-global and initialized exactly once,
    /// while cargo runs tests as parallel threads of one process: mutating it
    /// from a unit test would race with every other test that performs I/O,
    /// and the environment default could never be observed after the first
    /// test touched a gate. The parent below therefore re-executes this test
    /// binary with `NOVA_SANDBOX=1` and the probe marker set; the child runs
    /// only this test and asserts the whole contract in sequence.
    #[test]
    fn env_default_gating_and_override() {
        if std::env::var_os(PROBE_ENV).is_some() {
            probe();
            return;
        }
        let exe = std::env::current_exe().expect("test binary path");
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "capabilities::tests::env_default_gating_and_override",
                "--nocapture",
            ])
            .env("NOVA_SANDBOX", "1")
            .env(PROBE_ENV, "1")
            .output()
            .expect("spawn probe process");
        assert!(
            out.status.success(),
            "probe failed\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Child half of the probe: a fresh process where no gate has been used
    /// yet, with `NOVA_SANDBOX=1` in the environment.
    fn probe() {
        // First use derives the initial state from the environment.
        assert_eq!(get(), Caps { fs: false, net: false });
        assert!(!fs_allowed());
        assert!(!net_allowed());

        // Gated builtins report the historical messages.
        let io = crate::builtins_io::names();
        let net = crate::builtins_net::names();
        assert_eq!(
            crate::builtins_io::call(rel(io, "write_file"), vec![s("x.txt"), s("x")]).unwrap_err(),
            "write_file: io: disabled by NOVA_SANDBOX"
        );
        assert_eq!(
            crate::builtins_net::call(rel(net, "dns_lookup"), vec![s("localhost")]).unwrap_err(),
            "dns_lookup: net: disabled by NOVA_SANDBOX"
        );

        // set() overrides the environment-derived default.
        set(Caps { fs: true, net: true });
        assert_eq!(get(), Caps { fs: true, net: true });
        assert!(fs_allowed());
        assert!(net_allowed());

        let path = std::env::temp_dir().join(format!("nova_caps_probe_{}.txt", std::process::id()));
        let path = path.to_string_lossy().into_owned();
        crate::builtins_io::call(rel(io, "write_file"), vec![s(&path), s("ok")]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ok");
        let _ = std::fs::remove_file(&path);

        // The two gates flip independently.
        set(Caps { fs: true, net: false });
        assert_eq!(get(), Caps { fs: true, net: false });
        assert_eq!(
            crate::builtins_net::call(rel(net, "dns_lookup"), vec![s("localhost")]).unwrap_err(),
            "dns_lookup: net: disabled by NOVA_SANDBOX"
        );

        set(Caps { fs: false, net: true });
        assert_eq!(
            crate::builtins_io::call(rel(io, "read_file"), vec![s(&path)]).unwrap_err(),
            "read_file: io: disabled by NOVA_SANDBOX"
        );
    }
}
