//! Process-wide capability gates (v0.8 -> v0.12 fine-grained 6-capability model).
//!
//! Six independent capabilities guard side-effecting operations:
//!
//! * `fs.read`        - reading files, listing dirs, stat/exists, imports, zip extraction, cwd/temp_dir
//! * `fs.write`       - writing/appending/removing files, mkdir, zip archive creation
//! * `net.connect`    - TCP, HTTP, DNS, local IP introspection
//! * `env.read`       - environment variables and host/process identity metadata
//! * `process.spawn`  - spawning external subprocesses (e.g. `openssl` TLS client fallback)
//! * `threads.create` - spawning OS threads (`thread_run`)
//!
//! Security boundary note
//! ----------------------
//! These checks are **application-level policy gates**, NOT operating-system
//! isolation. They stop accidental or cooperative capability use inside Nova
//! builtins and module loading, and provide an observable audit trail. They do
//! not protect against native vulnerabilities in the Rust runtime or host OS;
//! see `docs/SECURITY_ARCHITECTURE.md` for OS-level isolation options.
//!
//! Initial state
//! -------------
//! The first call to [`get`] (or any other accessor) reads `NOVA_SANDBOX`
//! exactly once: when it is `"1"`, all six capabilities start disabled (least
//! privilege); otherwise they start enabled for CLI backwards compatibility.
//! Untrusted execution paths (`--sandbox`, `nova mcp`) explicitly call [`set`]
//! with [`Caps::none()`] and re-enable only explicitly granted capabilities.
//!
//! Observability
//! -------------
//! Set `NOVA_AUDIT_CAPS=1` (or pass `--audit-caps`) to record every capability
//! check (allow and deny) in a bounded in-memory ring buffer (`MAX_AUDIT_EVENTS`),
//! or `NOVA_AUDIT_CAPS=stderr` to also emit each check line to stderr.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Maximum number of audit events retained in memory (prevents unbounded growth).
pub const MAX_AUDIT_EVENTS: usize = 1024;

/// The six orthogonal runtime capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Perm {
    FsRead,
    FsWrite,
    NetConnect,
    EnvRead,
    ProcessSpawn,
    ThreadsCreate,
}

impl Perm {
    /// Canonical dotted capability name used in logs, JSON envelopes and docs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Perm::FsRead => "fs.read",
            Perm::FsWrite => "fs.write",
            Perm::NetConnect => "net.connect",
            Perm::EnvRead => "env.read",
            Perm::ProcessSpawn => "process.spawn",
            Perm::ThreadsCreate => "threads.create",
        }
    }
}

/// Capability switches for side-effecting builtins and module loading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Reading files, directory listings, imports, zip extraction, cwd/temp_dir.
    pub fs_read: bool,
    /// Writing, appending, removing files, creating directories, zip creation.
    pub fs_write: bool,
    /// Network access (TCP, HTTP, DNS, local IP).
    pub net_connect: bool,
    /// Environment variable reads and host/process identity metadata.
    pub env_read: bool,
    /// Spawning child processes (e.g. `openssl` CLI TLS fallback).
    pub process_spawn: bool,
    /// Spawning OS threads (`thread_run`).
    pub threads_create: bool,
}

impl Caps {
    /// Least-privilege profile: every capability denied.
    pub const fn none() -> Caps {
        Caps {
            fs_read: false,
            fs_write: false,
            net_connect: false,
            env_read: false,
            process_spawn: false,
            threads_create: false,
        }
    }

    /// Unrestricted profile: every capability enabled.
    pub const fn all() -> Caps {
        Caps {
            fs_read: true,
            fs_write: true,
            net_connect: true,
            env_read: true,
            process_spawn: true,
            threads_create: true,
        }
    }

    /// True when this capability set grants `perm`.
    pub const fn allows(self, perm: Perm) -> bool {
        match perm {
            Perm::FsRead => self.fs_read,
            Perm::FsWrite => self.fs_write,
            Perm::NetConnect => self.net_connect,
            Perm::EnvRead => self.env_read,
            Perm::ProcessSpawn => self.process_spawn,
            Perm::ThreadsCreate => self.threads_create,
        }
    }
}

/// One recorded permission decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEvent {
    pub capability: &'static str,
    pub operation: String,
    pub allowed: bool,
}

static STATE: Mutex<Option<Caps>> = Mutex::new(None);
static AUDIT_INIT: Mutex<Option<(bool, bool)>> = Mutex::new(None);
static AUDIT_ENABLED: AtomicBool = AtomicBool::new(false);
static AUDIT_STDERR: AtomicBool = AtomicBool::new(false);
static AUDIT_LOG: Mutex<Vec<AuditEvent>> = Mutex::new(Vec::new());
static ALLOWED_COUNT: AtomicU64 = AtomicU64::new(0);
static DENIED_COUNT: AtomicU64 = AtomicU64::new(0);
static DROPPED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Map the `NOVA_SANDBOX` value to the initial capabilities. Only the exact
/// string `"1"` disables all capabilities (least privilege).
fn caps_from_env(sandbox: Option<&str>) -> Caps {
    if sandbox == Some("1") {
        Caps::none()
    } else {
        Caps::all()
    }
}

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

fn ensure_audit_init() {
    let mut guard = AUDIT_INIT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.is_none() {
        let val = std::env::var("NOVA_AUDIT_CAPS").ok();
        let (enabled, to_stderr) = match val.as_deref() {
            Some("1") => (true, false),
            Some("stderr") => (true, true),
            _ => (false, false),
        };
        AUDIT_ENABLED.store(enabled, Ordering::Relaxed);
        AUDIT_STDERR.store(to_stderr, Ordering::Relaxed);
        *guard = Some((enabled, to_stderr));
    }
}

/// Enable or disable recording of capability check events into the audit log.
pub fn set_audit_enabled(enabled: bool) {
    ensure_audit_init();
    AUDIT_ENABLED.store(enabled, Ordering::Relaxed);
}

/// True when event recording is enabled.
#[allow(dead_code)]
pub fn is_audit_enabled() -> bool {
    ensure_audit_init();
    AUDIT_ENABLED.load(Ordering::Relaxed)
}

/// Clear recorded audit events and reset counters.
#[allow(dead_code)]
pub fn reset_audit() {
    let mut log = AUDIT_LOG.lock().unwrap_or_else(|p| p.into_inner());
    log.clear();
    ALLOWED_COUNT.store(0, Ordering::Relaxed);
    DENIED_COUNT.store(0, Ordering::Relaxed);
    DROPPED_COUNT.store(0, Ordering::Relaxed);
}

/// Snapshot the recorded capability check events (up to `MAX_AUDIT_EVENTS`).
#[allow(dead_code)]
pub fn audit_snapshot() -> Vec<AuditEvent> {
    AUDIT_LOG.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Return `(allowed_count, denied_count, dropped_event_count)`.
#[allow(dead_code)]
pub fn audit_counts() -> (u64, u64, u64) {
    (
        ALLOWED_COUNT.load(Ordering::Relaxed),
        DENIED_COUNT.load(Ordering::Relaxed),
        DROPPED_COUNT.load(Ordering::Relaxed),
    )
}

/// JSON-escape helper local to this module so it remains self-contained.
fn json_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Render the current capability state, counters and recorded events as JSON.
#[allow(dead_code)]
pub fn audit_json() -> String {
    let caps = get();
    let (allowed, denied, dropped) = audit_counts();
    let events = audit_snapshot();
    let mut items: Vec<String> = Vec::with_capacity(events.len());
    for ev in &events {
        items.push(format!(
            "{{\"capability\":\"{}\",\"operation\":\"{}\",\"allowed\":{}}}",
            ev.capability,
            json_esc(&ev.operation),
            ev.allowed
        ));
    }
    format!(
        "{{\"enforcement\":\"application_level\",\"granted\":{{\"fs.read\":{},\"fs.write\":{},\"net.connect\":{},\"env.read\":{},\"process.spawn\":{},\"threads.create\":{}}},\"allowed\":{},\"denied\":{},\"dropped\":{},\"events\":[{}]}}",
        caps.fs_read,
        caps.fs_write,
        caps.net_connect,
        caps.env_read,
        caps.process_spawn,
        caps.threads_create,
        allowed,
        denied,
        dropped,
        items.join(",")
    )
}

fn record(perm: Perm, operation: &str, allowed: bool) {
    if allowed {
        ALLOWED_COUNT.fetch_add(1, Ordering::Relaxed);
    } else {
        DENIED_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    ensure_audit_init();
    if !AUDIT_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if AUDIT_STDERR.load(Ordering::Relaxed) {
        eprintln!(
            "[cap-audit] {} {} {}",
            if allowed { "allow" } else { "deny" },
            perm.as_str(),
            operation
        );
    }
    let mut log = AUDIT_LOG.lock().unwrap_or_else(|p| p.into_inner());
    if log.len() >= MAX_AUDIT_EVENTS {
        DROPPED_COUNT.fetch_add(1, Ordering::Relaxed);
        return;
    }
    log.push(AuditEvent {
        capability: perm.as_str(),
        operation: operation.to_string(),
        allowed,
    });
}

/// The current capabilities, initialized from `NOVA_SANDBOX` on first use.
pub fn get() -> Caps {
    match *state() {
        Some(caps) => caps,
        None => unreachable!("state() always initializes"),
    }
}

/// Override the capabilities for the rest of the process.
pub fn set(caps: Caps) {
    *state() = Some(caps);
}

/// Check `perm` for `operation`, recording an observable audit event.
///
/// Denial messages preserve historical substrings (`io: disabled by NOVA_SANDBOX`
/// / `net: disabled by NOVA_SANDBOX`) for existing callers while naming the new
/// capabilities (`process.spawn`, `threads.create`) explicitly.
pub fn check(perm: Perm, operation: &str) -> Result<(), String> {
    let allowed = get().allows(perm);
    record(perm, operation, allowed);
    if allowed {
        return Ok(());
    }
    Err(match perm {
        Perm::FsRead | Perm::FsWrite | Perm::EnvRead => {
            format!("{}: io: disabled by NOVA_SANDBOX", operation)
        }
        Perm::NetConnect => format!("{}: net: disabled by NOVA_SANDBOX", operation),
        Perm::ProcessSpawn => {
            format!("{}: process: disabled by NOVA_SANDBOX (process.spawn)", operation)
        }
        Perm::ThreadsCreate => {
            format!("{}: threads: disabled by NOVA_SANDBOX (threads.create)", operation)
        }
    })
}

/// True when both filesystem read and write are granted.
#[allow(dead_code)]
pub fn fs_allowed() -> bool {
    let c = get();
    c.fs_read && c.fs_write
}

/// True when filesystem reads are granted.
#[allow(dead_code)]
pub fn fs_read_allowed() -> bool {
    get().fs_read
}

/// True when filesystem writes are granted.
#[allow(dead_code)]
pub fn fs_write_allowed() -> bool {
    get().fs_write
}

/// True when network access is granted.
#[allow(dead_code)]
pub fn net_allowed() -> bool {
    get().net_connect
}

/// True when environment / host identity reads are granted.
#[allow(dead_code)]
pub fn env_read_allowed() -> bool {
    get().env_read
}

/// True when spawning external subprocesses is granted.
#[allow(dead_code)]
pub fn process_spawn_allowed() -> bool {
    get().process_spawn
}

/// True when spawning OS threads is granted.
#[allow(dead_code)]
pub fn threads_create_allowed() -> bool {
    get().threads_create
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;
    use std::rc::Rc;

    const PROBE_ENV: &str = "NOVA_CAPABILITIES_PROBE";

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }

    fn rel(names: &[&str], name: &str) -> u8 {
        names
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered", name)) as u8
    }

    #[test]
    fn caps_from_env_mapping() {
        assert_eq!(caps_from_env(None), Caps::all());
        assert_eq!(caps_from_env(Some("0")), Caps::all());
        assert_eq!(caps_from_env(Some("")), Caps::all());
        assert_eq!(caps_from_env(Some("true")), Caps::all());
        assert_eq!(caps_from_env(Some("1")), Caps::none());
    }

    #[test]
    fn perm_names_are_canonical() {
        assert_eq!(Perm::FsRead.as_str(), "fs.read");
        assert_eq!(Perm::FsWrite.as_str(), "fs.write");
        assert_eq!(Perm::NetConnect.as_str(), "net.connect");
        assert_eq!(Perm::EnvRead.as_str(), "env.read");
        assert_eq!(Perm::ProcessSpawn.as_str(), "process.spawn");
        assert_eq!(Perm::ThreadsCreate.as_str(), "threads.create");
    }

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

    fn probe() {
        // First use derives least-privilege deny-all state from NOVA_SANDBOX=1.
        assert_eq!(get(), Caps::none());
        assert!(!fs_allowed());
        assert!(!fs_read_allowed());
        assert!(!fs_write_allowed());
        assert!(!net_allowed());
        assert!(!env_read_allowed());
        assert!(!process_spawn_allowed());
        assert!(!threads_create_allowed());

        // Enable audit trail and verify both denials and allows are observable.
        set_audit_enabled(true);
        reset_audit();

        let io = crate::builtins_io::names();
        let net = crate::builtins_net::names();
        let sys = crate::builtins_system::names();
        let thr = crate::builtins_threads::names();

        assert_eq!(
            crate::builtins_io::call(rel(io, "write_file"), vec![s("x.txt"), s("x")]).unwrap_err(),
            "write_file: io: disabled by NOVA_SANDBOX"
        );
        assert_eq!(
            crate::builtins_net::call(rel(net, "dns_lookup"), vec![s("localhost")]).unwrap_err(),
            "dns_lookup: net: disabled by NOVA_SANDBOX"
        );
        assert_eq!(
            crate::builtins_system::call(rel(sys, "env_all"), vec![]).unwrap_err(),
            "env_all: io: disabled by NOVA_SANDBOX"
        );
        assert!(
            crate::builtins_threads::call(rel(thr, "thread_run"), vec![s("return 1;")])
                .unwrap_err()
                .contains("threads.create")
        );
        assert!(check(Perm::ProcessSpawn, "tls_cli").unwrap_err().contains("process.spawn"));

        // Grant only fs.read: reads work, writes still fail!
        set(Caps {
            fs_read: true,
            ..Caps::none()
        });
        assert!(fs_read_allowed());
        assert!(!fs_write_allowed());
        assert!(!fs_allowed());
        assert!(crate::builtins_io::call(rel(io, "cwd"), vec![]).is_ok());
        assert_eq!(
            crate::builtins_io::call(rel(io, "write_file"), vec![s("x.txt"), s("x")]).unwrap_err(),
            "write_file: io: disabled by NOVA_SANDBOX"
        );
        assert_eq!(
            crate::builtins_system::call(rel(sys, "env_all"), vec![]).unwrap_err(),
            "env_all: io: disabled by NOVA_SANDBOX"
        );

        // Grant only fs.write: writes work, reads still fail!
        let path = std::env::temp_dir().join(format!("nova_caps_probe_{}.txt", std::process::id()));
        let path_s = path.to_string_lossy().into_owned();
        set(Caps {
            fs_write: true,
            ..Caps::none()
        });
        crate::builtins_io::call(rel(io, "write_file"), vec![s(&path_s), s("ok")]).unwrap();
        assert_eq!(
            crate::builtins_io::call(rel(io, "read_file"), vec![s(&path_s)]).unwrap_err(),
            "read_file: io: disabled by NOVA_SANDBOX"
        );
        let _ = std::fs::remove_file(&path);

        // Grant only env.read: env_all succeeds, fs and net stay denied.
        set(Caps {
            env_read: true,
            ..Caps::none()
        });
        assert!(crate::builtins_system::call(rel(sys, "env_all"), vec![]).is_ok());
        assert_eq!(
            crate::builtins_net::call(rel(net, "dns_lookup"), vec![s("localhost")]).unwrap_err(),
            "dns_lookup: net: disabled by NOVA_SANDBOX"
        );

        // Grant only threads.create: thread_run succeeds.
        set(Caps {
            threads_create: true,
            ..Caps::none()
        });
        let h = crate::builtins_threads::call(rel(thr, "thread_run"), vec![s("return 42;")])
            .expect("thread_run permitted when threads.create granted");
        let res = crate::builtins_threads::call(rel(thr, "thread_join"), vec![h]).unwrap();
        assert!(res.display().contains("42"), "{}", res.display());

        // Check audit observability and JSON shape.
        let (allowed, denied, dropped) = audit_counts();
        assert!(allowed >= 3, "allowed={}", allowed);
        assert!(denied >= 8, "denied={}", denied);
        assert_eq!(dropped, 0);
        let j = audit_json();
        assert!(j.contains("\"enforcement\":\"application_level\""), "{}", j);
        assert!(j.contains("\"capability\":\"fs.read\""), "{}", j);
        assert!(j.contains("\"capability\":\"fs.write\""), "{}", j);
        assert!(j.contains("\"capability\":\"net.connect\""), "{}", j);
        assert!(j.contains("\"capability\":\"env.read\""), "{}", j);
        assert!(j.contains("\"capability\":\"process.spawn\""), "{}", j);
        assert!(j.contains("\"capability\":\"threads.create\""), "{}", j);

        // Restore all capabilities and confirm net gate stays independent.
        set(Caps::all());
        assert!(fs_allowed());
        assert!(net_allowed());
        set(Caps {
            net_connect: false,
            ..Caps::all()
        });
        assert_eq!(
            crate::builtins_net::call(rel(net, "dns_lookup"), vec![s("localhost")]).unwrap_err(),
            "dns_lookup: net: disabled by NOVA_SANDBOX"
        );
        set(Caps::all());
    }
}
