//! Capability gates (v0.8 -> v0.13 per-VM `CapContext`, directory-scoped FS, dry-run overlay).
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
//! Per-VM Contexts & Backwards Compatibility
//! -----------------------------------------
//! Each [`VM`] owns an `Arc<CapContext>` installed on the current thread via
//! [`with_context`] for the duration of execution (and inherited by spawned
//! `thread_run` worker threads). When no thread-local context is active (such
//! as direct Rust unit tests calling builtins), checks fall back to a shared
//! process-default [`CapContext`] initialized from `NOVA_SANDBOX` /
//! `NOVA_AUDIT_CAPS`.
//!
//! Observability
//! -------------
//! Set `NOVA_AUDIT_CAPS=1` (or pass `--audit-caps`) to record every capability
//! check (allow and deny) in a bounded in-memory ring buffer (`MAX_AUDIT_EVENTS`),
//! or `NOVA_AUDIT_CAPS=stderr` to also emit each check line to stderr.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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

/// One filesystem operation recorded in dry-run virtual mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DryRunFsOp {
    pub op: String,
    pub path: String,
    pub before_bytes: Option<usize>,
    pub after_bytes: Option<usize>,
    pub diff: String,
}

/// One network operation recorded in dry-run virtual mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DryRunNetOp {
    pub op: String,
    pub target: String,
    pub method: Option<String>,
    pub bytes: Option<usize>,
}

/// Virtual FS/network overlay state active when `--dry-run` is enabled.
#[derive(Default, Clone, Debug)]
pub struct DryRunState {
    pub reads: BTreeSet<String>,
    pub vfs_files: BTreeMap<String, Option<String>>,
    pub vfs_bins: BTreeMap<String, Vec<u8>>,
    pub vfs_dirs: BTreeSet<String>,
    pub vfs_names: BTreeMap<String, String>,
    pub fs_ops: Vec<DryRunFsOp>,
    pub net_ops: Vec<DryRunNetOp>,
    pub next_tcp_handle: i64,
}

struct CapState {
    caps: Caps,
    fs_read_roots: Vec<PathBuf>,
    fs_write_roots: Vec<PathBuf>,
    audit_enabled: bool,
    audit_stderr: bool,
    allowed: u64,
    denied: u64,
    dropped: u64,
    events: Vec<AuditEvent>,
    dry_run: Option<DryRunState>,
}

/// Per-VM capability policy, directory roots, audit log, and optional dry-run overlay.
///
/// These are application-level policy gates, not OS-level isolation.
pub struct CapContext {
    inner: Mutex<CapState>,
}

impl CapContext {
    /// Construct a fresh capability context with the given switches and empty
    /// directory roots (unrestricted when `fs_read`/`fs_write` is `true`).
    #[allow(dead_code)]
    pub fn new(caps: Caps) -> Self {
        CapContext {
            inner: Mutex::new(CapState {
                caps,
                fs_read_roots: Vec::new(),
                fs_write_roots: Vec::new(),
                audit_enabled: false,
                audit_stderr: false,
                allowed: 0,
                denied: 0,
                dropped: 0,
                events: Vec::new(),
                dry_run: None,
            }),
        }
    }

    /// Construct a capability context initialized from `NOVA_SANDBOX` and
    /// `NOVA_AUDIT_CAPS`.
    pub fn from_env() -> Self {
        let caps = caps_from_env(std::env::var("NOVA_SANDBOX").ok().as_deref());
        let (audit_enabled, audit_stderr) = match std::env::var("NOVA_AUDIT_CAPS").ok().as_deref()
        {
            Some("1") => (true, false),
            Some("stderr") => (true, true),
            _ => (false, false),
        };
        CapContext {
            inner: Mutex::new(CapState {
                caps,
                fs_read_roots: Vec::new(),
                fs_write_roots: Vec::new(),
                audit_enabled,
                audit_stderr,
                allowed: 0,
                denied: 0,
                dropped: 0,
                events: Vec::new(),
                dry_run: None,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CapState> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get_caps(&self) -> Caps {
        self.lock().caps
    }

    pub fn set_caps(&self, caps: Caps) {
        self.lock().caps = caps;
    }

    pub fn set_fs_read_roots(&self, roots: Vec<PathBuf>) {
        self.lock().fs_read_roots = roots;
    }

    pub fn set_fs_write_roots(&self, roots: Vec<PathBuf>) {
        self.lock().fs_write_roots = roots;
    }

    #[allow(dead_code)]
    pub fn fs_read_roots(&self) -> Vec<PathBuf> {
        self.lock().fs_read_roots.clone()
    }

    #[allow(dead_code)]
    pub fn fs_write_roots(&self) -> Vec<PathBuf> {
        self.lock().fs_write_roots.clone()
    }

    pub fn set_audit_enabled(&self, enabled: bool) {
        self.lock().audit_enabled = enabled;
    }

    pub fn is_audit_enabled(&self) -> bool {
        self.lock().audit_enabled
    }

    pub fn reset_audit(&self) {
        let mut s = self.lock();
        s.events.clear();
        s.allowed = 0;
        s.denied = 0;
        s.dropped = 0;
    }

    pub fn audit_snapshot(&self) -> Vec<AuditEvent> {
        self.lock().events.clone()
    }

    pub fn audit_counts(&self) -> (u64, u64, u64) {
        let s = self.lock();
        (s.allowed, s.denied, s.dropped)
    }

    pub fn set_dry_run(&self, on: bool) {
        let mut s = self.lock();
        if on {
            if s.dry_run.is_none() {
                s.dry_run = Some(DryRunState {
                    next_tcp_handle: 1,
                    ..DryRunState::default()
                });
            }
        } else {
            s.dry_run = None;
        }
    }

    pub fn overlay_snapshot(&self) -> Option<DryRunState> {
        self.lock().dry_run.clone()
    }

    pub fn is_dry_run(&self) -> bool {
        self.lock().dry_run.is_some()
    }

    /// Render recorded dry-run FS/net operations as `{"fs":[...],"net":[...]}`.
    pub fn dry_run_json(&self) -> String {
        let s = self.lock();
        let Some(dr) = &s.dry_run else {
            return "{\"fs\":[],\"net\":[]}".to_string();
        };
        let mut fs_items = Vec::with_capacity(dr.fs_ops.len());
        for op in &dr.fs_ops {
            let before = match op.before_bytes {
                Some(n) => n.to_string(),
                None => "null".to_string(),
            };
            let after = match op.after_bytes {
                Some(n) => n.to_string(),
                None => "null".to_string(),
            };
            fs_items.push(format!(
                "{{\"op\":\"{}\",\"path\":\"{}\",\"before_bytes\":{},\"after_bytes\":{},\"diff\":\"{}\"}}",
                json_esc(&op.op),
                json_esc(&op.path),
                before,
                after,
                json_esc(&op.diff),
            ));
        }
        let mut net_items = Vec::with_capacity(dr.net_ops.len());
        for op in &dr.net_ops {
            let method = match &op.method {
                Some(m) => format!("\"{}\"", json_esc(m)),
                None => "null".to_string(),
            };
            let bytes = match op.bytes {
                Some(n) => n.to_string(),
                None => "null".to_string(),
            };
            net_items.push(format!(
                "{{\"op\":\"{}\",\"target\":\"{}\",\"method\":{},\"bytes\":{}}}",
                json_esc(&op.op),
                json_esc(&op.target),
                method,
                bytes,
            ));
        }
        format!(
            "{{\"fs\":[{}],\"net\":[{}]}}",
            fs_items.join(","),
            net_items.join(",")
        )
    }

    /// Render a human-readable summary of dry-run FS and network operations.
    pub fn dry_run_summary_text(&self) -> String {
        let s = self.lock();
        let Some(dr) = &s.dry_run else {
            return String::new();
        };
        let mut out = String::from("--- dry-run summary ---\n");
        if dr.fs_ops.is_empty() && dr.net_ops.is_empty() {
            out.push_str("(no filesystem or network operations recorded)\n");
            return out;
        }
        if !dr.fs_ops.is_empty() {
            out.push_str(&format!("FS operations ({}):\n", dr.fs_ops.len()));
            for op in &dr.fs_ops {
                out.push_str(&format!("  [{}] {}\n", op.op, op.path));
                if !op.diff.is_empty() {
                    for line in op.diff.lines() {
                        out.push_str(&format!("    {}\n", line));
                    }
                }
            }
        }
        if !dr.net_ops.is_empty() {
            out.push_str(&format!("Network operations ({}):\n", dr.net_ops.len()));
            for op in &dr.net_ops {
                let m = op.method.as_deref().unwrap_or("-");
                match op.bytes {
                    Some(b) => out.push_str(&format!("  [{}] {} ({} bytes)\n", op.op, op.target, b)),
                    None if op.method.is_some() => {
                        out.push_str(&format!("  [{}] {} {}\n", op.op, m, op.target))
                    }
                    None => out.push_str(&format!("  [{}] {}\n", op.op, op.target)),
                }
            }
        }
        out
    }

    fn record(&self, perm: Perm, operation: &str, allowed: bool) {
        let mut s = self.lock();
        if allowed {
            s.allowed += 1;
        } else {
            s.denied += 1;
        }
        if !s.audit_enabled {
            return;
        }
        if s.audit_stderr {
            eprintln!(
                "[cap-audit] {} {} {}",
                if allowed { "allow" } else { "deny" },
                perm.as_str(),
                operation
            );
        }
        if s.events.len() >= MAX_AUDIT_EVENTS {
            s.dropped += 1;
            return;
        }
        s.events.push(AuditEvent {
            capability: perm.as_str(),
            operation: operation.to_string(),
            allowed,
        });
    }

    /// Render the capability state, counters and recorded events as JSON.
    pub fn audit_json(&self) -> String {
        let s = self.lock();
        let caps = s.caps;
        let mut items: Vec<String> = Vec::with_capacity(s.events.len());
        for ev in &s.events {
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
            s.allowed,
            s.denied,
            s.dropped,
            items.join(",")
        )
    }
}

thread_local! {
    static ACTIVE_CTX: RefCell<Option<Arc<CapContext>>> = const { RefCell::new(None) };
}

static DEFAULT_CTX: OnceLock<Arc<CapContext>> = OnceLock::new();

fn default_ctx() -> &'static Arc<CapContext> {
    DEFAULT_CTX.get_or_init(|| Arc::new(CapContext::from_env()))
}

/// Active per-VM capability context on the current thread, if any.
pub fn current_context() -> Option<Arc<CapContext>> {
    ACTIVE_CTX.with(|c| c.borrow().clone())
}

fn effective_ctx() -> Arc<CapContext> {
    current_context().unwrap_or_else(|| Arc::clone(default_ctx()))
}

struct CtxGuard(Option<Arc<CapContext>>);

impl Drop for CtxGuard {
    fn drop(&mut self) {
        ACTIVE_CTX.with(|c| {
            *c.borrow_mut() = self.0.take();
        });
    }
}

/// Install `ctx` as the active capability context for the duration of `f`,
/// restoring any prior context on return or unwind.
pub fn with_context<F, R>(ctx: &Arc<CapContext>, f: F) -> R
where
    F: FnOnce() -> R,
{
    let prev = ACTIVE_CTX.with(|c| c.borrow_mut().replace(Arc::clone(ctx)));
    let _guard = CtxGuard(prev);
    f()
}

/// Map the `NOVA_SANDBOX` value to the initial capabilities. Only the exact
/// string `"1"` disables all capabilities (least privilege).
fn caps_from_env(sandbox: Option<&str>) -> Caps {
    if sandbox == Some("1") {
        Caps::none()
    } else {
        Caps::all()
    }
}

/// Enable or disable recording of capability check events into the audit log.
pub fn set_audit_enabled(enabled: bool) {
    effective_ctx().set_audit_enabled(enabled);
}

/// True when event recording is enabled.
#[allow(dead_code)]
pub fn is_audit_enabled() -> bool {
    effective_ctx().is_audit_enabled()
}

/// Clear recorded audit events and reset counters.
#[allow(dead_code)]
pub fn reset_audit() {
    effective_ctx().reset_audit();
}

/// Snapshot the recorded capability check events (up to `MAX_AUDIT_EVENTS`).
#[allow(dead_code)]
pub fn audit_snapshot() -> Vec<AuditEvent> {
    effective_ctx().audit_snapshot()
}

/// Return `(allowed_count, denied_count, dropped_event_count)`.
#[allow(dead_code)]
pub fn audit_counts() -> (u64, u64, u64) {
    effective_ctx().audit_counts()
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
    effective_ctx().audit_json()
}

/// The current capabilities, initialized from `NOVA_SANDBOX` on first use.
pub fn get() -> Caps {
    effective_ctx().get_caps()
}

/// Override the capabilities on the active context (or process default).
pub fn set(caps: Caps) {
    effective_ctx().set_caps(caps);
}

fn denial_msg(perm: Perm, operation: &str) -> String {
    match perm {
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
    }
}

/// Check `perm` for `operation`, recording an observable audit event.
///
/// Denial messages preserve historical substrings (`io: disabled by NOVA_SANDBOX`
/// / `net: disabled by NOVA_SANDBOX`) for existing callers while naming the new
/// capabilities (`process.spawn`, `threads.create`) explicitly.
pub fn check(perm: Perm, operation: &str) -> Result<(), String> {
    let ctx = effective_ctx();
    let allowed = ctx.get_caps().allows(perm);
    ctx.record(perm, operation, allowed);
    if allowed {
        return Ok(());
    }
    Err(denial_msg(perm, operation))
}

// ---------------------------------------------------------------------------
// Directory-scoped FS path checking
// ---------------------------------------------------------------------------

fn strip_win_verbatim(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", rest));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    p
}

fn normalize_lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Prefix(pre) => out.push(pre.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn resolve_path_with_depth(joined: &Path, depth: usize) -> Result<PathBuf, String> {
    if depth > 32 {
        return Err("symlink loop exceeded 32 hops".to_string());
    }
    if let Ok(canon) = std::fs::canonicalize(joined) {
        return Ok(strip_win_verbatim(canon));
    }
    // Check if `joined` itself is a dangling symlink (exists as symlink_metadata
    // even though canonicalize failed because its target does not exist).
    if std::fs::symlink_metadata(joined).is_ok() {
        if let Ok(link_target) = std::fs::read_link(joined) {
            let next = if link_target.is_absolute() {
                link_target
            } else {
                joined
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(link_target)
            };
            return resolve_path_with_depth(&next, depth + 1);
        }
    }
    // Walk up to the deepest existing ancestor, canonicalize it, and replay the
    // remaining relative components lexically.
    let mut cur = joined.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if std::fs::symlink_metadata(&cur).is_ok() {
            let base = if let Ok(canon) = std::fs::canonicalize(&cur) {
                strip_win_verbatim(canon)
            } else if let Ok(link_target) = std::fs::read_link(&cur) {
                let next = if link_target.is_absolute() {
                    link_target
                } else {
                    cur.parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link_target)
                };
                resolve_path_with_depth(&next, depth + 1)?
            } else {
                strip_win_verbatim(normalize_lexical(&cur))
            };
            let mut full = base;
            for seg in tail.into_iter().rev() {
                full.push(seg);
            }
            return Ok(strip_win_verbatim(normalize_lexical(&full)));
        }
        let Some(name) = cur.file_name().map(|s| s.to_os_string()) else {
            break;
        };
        tail.push(name);
        if !cur.pop() {
            break;
        }
    }
    Ok(strip_win_verbatim(normalize_lexical(joined)))
}

fn resolve_path_for_prefix(raw_path: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw_path);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot read cwd: {}", e))?
            .join(p)
    };
    resolve_path_with_depth(&joined, 0)
}

fn resolve_root_for_prefix(root: &Path) -> PathBuf {
    let joined = if root.is_absolute() {
        root.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(root)
    } else {
        root.to_path_buf()
    };
    if let Ok(canon) = std::fs::canonicalize(&joined) {
        strip_win_verbatim(canon)
    } else {
        strip_win_verbatim(normalize_lexical(&joined))
    }
}

fn starts_with_norm(target: &Path, root: &Path) -> bool {
    let mut tc = target.components();
    for rc in root.components() {
        let Some(t) = tc.next() else {
            return false;
        };
        if cfg!(windows) {
            let ts = t.as_os_str().to_string_lossy();
            let rs = rc.as_os_str().to_string_lossy();
            if !ts.eq_ignore_ascii_case(&rs) {
                return false;
            }
        } else if t != rc {
            return false;
        }
    }
    true
}

/// Check filesystem permission `perm` (`FsRead` or `FsWrite`) for `operation`
/// against `raw_path`, enforcing configured directory roots (`fs_read_roots` /
/// `fs_write_roots`) and blocking NUL-byte, `..`, and symlink escapes.
pub fn check_fs_path(perm: Perm, operation: &str, raw_path: &str) -> Result<(), String> {
    let ctx = effective_ctx();
    let (allowed_flag, roots) = {
        let s = ctx.lock();
        let roots = match perm {
            Perm::FsRead => s.fs_read_roots.clone(),
            Perm::FsWrite => s.fs_write_roots.clone(),
            _ => Vec::new(),
        };
        (s.caps.allows(perm), roots)
    };
    if !allowed_flag {
        ctx.record(perm, operation, false);
        return Err(denial_msg(perm, operation));
    }
    if raw_path.contains('\0') {
        ctx.record(perm, operation, false);
        return Err(format!(
            "{}: io: permission denied: invalid NUL byte in path",
            operation
        ));
    }
    if roots.is_empty() {
        ctx.record(perm, operation, true);
        return Ok(());
    }
    let op_detail = format!("{}:{}", operation, raw_path);
    let target = match resolve_path_for_prefix(raw_path) {
        Ok(t) => t,
        Err(reason) => {
            ctx.record(perm, &op_detail, false);
            return Err(format!(
                "{}: io: permission denied: {} ({})",
                operation, raw_path, reason
            ));
        }
    };
    let in_root = roots.iter().any(|r| {
        let canon_root = resolve_root_for_prefix(r);
        starts_with_norm(&target, &canon_root)
    });
    if in_root {
        if perm == Perm::FsRead {
            if let Some(dr) = ctx.lock().dry_run.as_mut() {
                dr.reads.insert(raw_path.to_owned());
            }
        }
        ctx.record(perm, &op_detail, true);
        Ok(())
    } else {
        ctx.record(perm, &op_detail, false);
        Err(format!(
            "{}: io: permission denied: '{}' is outside allowed {} directories",
            operation,
            raw_path,
            perm.as_str()
        ))
    }
}

/// Quiet check used by dry-run diffing to know whether real disk content may
/// be read without failing or polluting error paths.
fn can_read_real_path_quiet(ctx: &Arc<CapContext>, raw_path: &str) -> bool {
    if raw_path.contains('\0') {
        return false;
    }
    let (allowed, roots) = {
        let s = ctx.lock();
        (s.caps.fs_read, s.fs_read_roots.clone())
    };
    if !allowed {
        return false;
    }
    if roots.is_empty() {
        return true;
    }
    let Ok(target) = resolve_path_for_prefix(raw_path) else {
        return false;
    };
    roots
        .iter()
        .any(|r| starts_with_norm(&target, &resolve_root_for_prefix(r)))
}

// ---------------------------------------------------------------------------
// Dry-run virtual FS / net overlay hooks
// ---------------------------------------------------------------------------

pub fn is_dry_run() -> bool {
    effective_ctx().is_dry_run()
}

pub(crate) fn vfs_key(raw_path: &str) -> Result<String, String> {
    if raw_path.contains('\0') {
        return Err("invalid NUL byte in path".to_string());
    }
    let p = Path::new(raw_path);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot read cwd: {}", e))?
            .join(p)
    };
    let norm = strip_win_verbatim(normalize_lexical(&joined));
    let s = norm.to_string_lossy();
    if cfg!(windows) {
        Ok(s.replace('/', "\\").to_ascii_lowercase())
    } else {
        Ok(s.into_owned())
    }
}

fn make_line_diff(before: Option<&str>, after: Option<&str>) -> String {
    const MAX_DIFF_LINES: usize = 200;
    let mut lines: Vec<String> = Vec::new();
    match (before, after) {
        (None, Some(a)) => {
            for l in a.lines() {
                lines.push(format!("+{}", l));
            }
            if a.is_empty() {
                lines.push("+".to_string());
            }
        }
        (Some(b), None) => {
            for l in b.lines() {
                lines.push(format!("-{}", l));
            }
        }
        (Some(b), Some(a)) => {
            if b == a {
                return String::new();
            }
            let bl: Vec<&str> = b.lines().collect();
            let al: Vec<&str> = a.lines().collect();
            let mut prefix = 0usize;
            while prefix < bl.len() && prefix < al.len() && bl[prefix] == al[prefix] {
                prefix += 1;
            }
            let mut suffix = 0usize;
            while suffix + prefix < bl.len()
                && suffix + prefix < al.len()
                && bl[bl.len() - 1 - suffix] == al[al.len() - 1 - suffix]
            {
                suffix += 1;
            }
            for l in &bl[prefix..bl.len() - suffix] {
                lines.push(format!("-{}", l));
            }
            for l in &al[prefix..al.len() - suffix] {
                lines.push(format!("+{}", l));
            }
        }
        (None, None) => {}
    }
    if lines.len() > MAX_DIFF_LINES {
        let extra = lines.len() - MAX_DIFF_LINES;
        lines.truncate(MAX_DIFF_LINES);
        lines.push(format!("... (+{} more lines)", extra));
    }
    lines.join("\n")
}

pub fn dry_run_write_file(raw_path: &str, content: &str) -> Result<(), String> {
    let ctx = effective_ctx();
    let key = vfs_key(raw_path).map_err(|e| format!("write_file: {}", e))?;
    let readable = can_read_real_path_quiet(&ctx, raw_path);
    let mut s = ctx.lock();
    let dr = s
        .dry_run
        .as_mut()
        .ok_or_else(|| "internal: dry_run not active".to_string())?;
    let (existed, before_text) = match dr.vfs_files.get(&key) {
        Some(Some(prev)) => (true, Some(prev.clone())),
        Some(None) => (false, None),
        None => {
            if readable && Path::new(raw_path).exists() {
                (true, std::fs::read_to_string(raw_path).ok())
            } else {
                (false, None)
            }
        }
    };
    let op_name = if existed { "modify" } else { "create" };
    let before_bytes = before_text.as_ref().map(|t| t.len());
    let diff = make_line_diff(before_text.as_deref(), Some(content));
    dr.vfs_files.insert(key.clone(), Some(content.to_string()));
    dr.vfs_bins.remove(&key);
    if let Some(name) = Path::new(raw_path).file_name() {
        dr.vfs_names
            .insert(key.clone(), name.to_string_lossy().into_owned());
    }
    dr.fs_ops.push(DryRunFsOp {
        op: op_name.to_string(),
        path: raw_path.to_string(),
        before_bytes,
        after_bytes: Some(content.len()),
        diff,
    });
    drop(s);
    ctx.record(Perm::FsWrite, &format!("write_file:{}", raw_path), true);
    Ok(())
}

pub fn dry_run_append_file(raw_path: &str, content: &str) -> Result<(), String> {
    let ctx = effective_ctx();
    let key = vfs_key(raw_path).map_err(|e| format!("append_file: {}", e))?;
    let readable = can_read_real_path_quiet(&ctx, raw_path);
    let mut s = ctx.lock();
    let dr = s
        .dry_run
        .as_mut()
        .ok_or_else(|| "internal: dry_run not active".to_string())?;
    let before_text = match dr.vfs_files.get(&key) {
        Some(Some(prev)) => Some(prev.clone()),
        Some(None) => None,
        None => {
            if readable {
                std::fs::read_to_string(raw_path).ok()
            } else {
                None
            }
        }
    };
    let before_bytes = before_text.as_ref().map(|t| t.len());
    let mut after = before_text.clone().unwrap_or_default();
    after.push_str(content);
    let diff = make_line_diff(before_text.as_deref(), Some(&after));
    let after_bytes = after.len();
    dr.vfs_files.insert(key.clone(), Some(after));
    dr.vfs_bins.remove(&key);
    if let Some(name) = Path::new(raw_path).file_name() {
        dr.vfs_names
            .insert(key.clone(), name.to_string_lossy().into_owned());
    }
    dr.fs_ops.push(DryRunFsOp {
        op: "append".to_string(),
        path: raw_path.to_string(),
        before_bytes,
        after_bytes: Some(after_bytes),
        diff,
    });
    drop(s);
    ctx.record(Perm::FsWrite, &format!("append_file:{}", raw_path), true);
    Ok(())
}

pub fn dry_run_remove_file(raw_path: &str) -> Result<bool, String> {
    let ctx = effective_ctx();
    let key = vfs_key(raw_path).map_err(|e| format!("remove_file: {}", e))?;
    let readable = can_read_real_path_quiet(&ctx, raw_path);
    let mut s = ctx.lock();
    let dr = s
        .dry_run
        .as_mut()
        .ok_or_else(|| "internal: dry_run not active".to_string())?;
    let (existed, before_text) = match dr.vfs_files.get(&key) {
        Some(Some(prev)) => (true, Some(prev.clone())),
        Some(None) => (false, None),
        None => {
            if readable && Path::new(raw_path).exists() {
                (true, std::fs::read_to_string(raw_path).ok())
            } else if dr.vfs_bins.contains_key(&key) {
                (true, None)
            } else {
                (false, None)
            }
        }
    };
    let before_bytes = before_text.as_ref().map(|t| t.len());
    let diff = make_line_diff(before_text.as_deref(), None);
    dr.vfs_files.insert(key.clone(), None);
    dr.vfs_bins.remove(&key);
    dr.fs_ops.push(DryRunFsOp {
        op: "delete".to_string(),
        path: raw_path.to_string(),
        before_bytes,
        after_bytes: None,
        diff,
    });
    drop(s);
    ctx.record(Perm::FsWrite, &format!("remove_file:{}", raw_path), true);
    Ok(existed)
}

pub fn dry_run_mkdir(raw_path: &str) -> Result<(), String> {
    let ctx = effective_ctx();
    let key = vfs_key(raw_path).map_err(|e| format!("mkdir: {}", e))?;
    let mut s = ctx.lock();
    let dr = s
        .dry_run
        .as_mut()
        .ok_or_else(|| "internal: dry_run not active".to_string())?;
    dr.vfs_dirs.insert(key.clone());
    if let Some(name) = Path::new(raw_path).file_name() {
        dr.vfs_names.insert(key, name.to_string_lossy().into_owned());
    }
    dr.fs_ops.push(DryRunFsOp {
        op: "mkdir".to_string(),
        path: raw_path.to_string(),
        before_bytes: None,
        after_bytes: None,
        diff: String::new(),
    });
    drop(s);
    ctx.record(Perm::FsWrite, &format!("mkdir:{}", raw_path), true);
    Ok(())
}

pub fn dry_run_read_file(raw_path: &str) -> Option<Result<String, String>> {
    let ctx = effective_ctx();
    let s = ctx.lock();
    let dr = s.dry_run.as_ref()?;
    let key = match vfs_key(raw_path) {
        Ok(k) => k,
        Err(e) => return Some(Err(format!("read_file: {}", e))),
    };
    match dr.vfs_files.get(&key) {
        Some(Some(content)) => Some(Ok(content.clone())),
        Some(None) => Some(Err(format!(
            "read_file: cannot read '{}': deleted in dry-run overlay",
            raw_path
        ))),
        None => None,
    }
}

pub fn dry_run_file_exists(raw_path: &str) -> Option<Result<bool, String>> {
    let ctx = effective_ctx();
    let s = ctx.lock();
    let dr = s.dry_run.as_ref()?;
    let key = match vfs_key(raw_path) {
        Ok(k) => k,
        Err(e) => return Some(Err(format!("file_exists: {}", e))),
    };
    if let Some(entry) = dr.vfs_files.get(&key) {
        return Some(Ok(entry.is_some()));
    }
    if dr.vfs_dirs.contains(&key) {
        return Some(Ok(true));
    }
    None
}

pub fn dry_run_list_dir(raw_path: &str) -> Result<Option<Vec<String>>, String> {
    let ctx = effective_ctx();
    let (is_dr, dir_key) = {
        let s = ctx.lock();
        if s.dry_run.is_none() {
            return Ok(None);
        }
        let k = vfs_key(raw_path).map_err(|e| format!("list_dir: {}", e))?;
        (true, k)
    };
    if !is_dr {
        return Ok(None);
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let prefix = if dir_key.ends_with(sep) {
        dir_key.clone()
    } else {
        format!("{}{}", dir_key, sep)
    };

    let (virt_dir_exists, virt_adds, virt_dels) = {
        let s = ctx.lock();
        let dr = s.dry_run.as_ref().unwrap();
        let dir_exists = dr.vfs_dirs.contains(&dir_key);
        let mut adds: BTreeSet<String> = BTreeSet::new();
        let mut dels: BTreeSet<String> = BTreeSet::new();
        for (k, v) in &dr.vfs_files {
            if let Some(rest) = k.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains(sep) {
                    if v.is_some() {
                        let name = dr
                            .vfs_names
                            .get(k)
                            .cloned()
                            .unwrap_or_else(|| rest.to_string());
                        adds.insert(name);
                    } else {
                        dels.insert(rest.to_string());
                    }
                }
            }
        }
        for d in &dr.vfs_dirs {
            if let Some(rest) = d.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains(sep) {
                    let name = dr
                        .vfs_names
                        .get(d)
                        .cloned()
                        .unwrap_or_else(|| rest.to_string());
                    adds.insert(name);
                }
            }
        }
        (dir_exists, adds, dels)
    };

    let mut entries: BTreeSet<String> = BTreeSet::new();
    let can_read = check_fs_path(Perm::FsRead, "list_dir", raw_path);
    match can_read {
        Ok(()) => {
            if let Ok(rd) = std::fs::read_dir(raw_path) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let cmp_name = if cfg!(windows) {
                        name.to_ascii_lowercase()
                    } else {
                        name.clone()
                    };
                    if !virt_dels.contains(&cmp_name) {
                        entries.insert(name);
                    }
                }
            } else if !virt_dir_exists && virt_adds.is_empty() {
                return Err(format!("list_dir: cannot read '{}': not found", raw_path));
            }
        }
        Err(e) => {
            if !virt_dir_exists && virt_adds.is_empty() {
                return Err(e);
            }
        }
    }
    for a in virt_adds {
        entries.insert(a);
    }
    Ok(Some(entries.into_iter().collect()))
}

pub fn dry_run_zip_create(raw_path: &str, bytes: Vec<u8>, entry_count: usize) -> Result<(), String> {
    let ctx = effective_ctx();
    let key = vfs_key(raw_path).map_err(|e| format!("zip_create: {}", e))?;
    let readable = can_read_real_path_quiet(&ctx, raw_path);
    let mut s = ctx.lock();
    let dr = s
        .dry_run
        .as_mut()
        .ok_or_else(|| "internal: dry_run not active".to_string())?;
    let existed = dr.vfs_bins.contains_key(&key)
        || matches!(dr.vfs_files.get(&key), Some(Some(_)))
        || (readable && Path::new(raw_path).exists());
    let before_bytes = if existed && readable {
        std::fs::metadata(raw_path).ok().map(|m| m.len() as usize)
    } else {
        None
    };
    let len = bytes.len();
    dr.vfs_bins.insert(key.clone(), bytes);
    dr.vfs_files.insert(key, Some(format!("<zip archive: {} bytes>", len)));
    dr.fs_ops.push(DryRunFsOp {
        op: if existed { "modify" } else { "create" }.to_string(),
        path: raw_path.to_string(),
        before_bytes,
        after_bytes: Some(len),
        diff: format!("+<zip archive: {} entry/entries, {} bytes>", entry_count, len),
    });
    drop(s);
    ctx.record(Perm::FsWrite, &format!("zip_create:{}", raw_path), true);
    Ok(())
}

pub fn dry_run_zip_extract_vfs(raw_path: &str) -> Option<Vec<u8>> {
    let ctx = effective_ctx();
    let key = vfs_key(raw_path).ok()?;
    let s = ctx.lock();
    let dr = s.dry_run.as_ref()?;
    dr.vfs_bins.get(&key).cloned()
}

pub fn dry_run_record_net(
    op: &str,
    target: &str,
    method: Option<&str>,
    bytes: Option<usize>,
) {
    let ctx = effective_ctx();
    {
        let mut s = ctx.lock();
        if let Some(dr) = s.dry_run.as_mut() {
            dr.net_ops.push(DryRunNetOp {
                op: op.to_string(),
                target: target.to_string(),
                method: method.map(|m| m.to_string()),
                bytes,
            });
        }
    }
    ctx.record(Perm::NetConnect, &format!("{}:{}", op, target), true);
}

pub fn dry_run_next_tcp_handle() -> i64 {
    let ctx = effective_ctx();
    let mut s = ctx.lock();
    if let Some(dr) = s.dry_run.as_mut() {
        let h = dr.next_tcp_handle.max(1);
        dr.next_tcp_handle = h + 1;
        h
    } else {
        1
    }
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

    #[test]
    fn cap_context_isolates_concurrent_threads() {
        let dir_a = std::env::temp_dir().join(format!("nova_ctx_a_{}", std::process::id()));
        let dir_b = std::env::temp_dir().join(format!("nova_ctx_b_{}", std::process::id()));
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let ctx_a = Arc::new(CapContext::new(Caps {
            fs_read: true,
            ..Caps::none()
        }));
        ctx_a.set_fs_read_roots(vec![dir_a.clone()]);

        let ctx_b = Arc::new(CapContext::new(Caps {
            fs_write: true,
            ..Caps::none()
        }));
        ctx_b.set_fs_write_roots(vec![dir_b.clone()]);

        let da = dir_a.clone();
        let db = dir_b.clone();
        let t1 = std::thread::spawn(move || {
            with_context(&ctx_a, || {
                for _ in 0..50 {
                    assert!(check_fs_path(Perm::FsRead, "read_file", &da.join("ok.txt").to_string_lossy()).is_ok());
                    assert!(check_fs_path(Perm::FsRead, "read_file", &db.join("no.txt").to_string_lossy()).is_err());
                    assert!(check_fs_path(Perm::FsWrite, "write_file", &da.join("w.txt").to_string_lossy()).is_err());
                }
            });
        });
        let da2 = dir_a.clone();
        let db2 = dir_b.clone();
        let t2 = std::thread::spawn(move || {
            with_context(&ctx_b, || {
                for _ in 0..50 {
                    assert!(check_fs_path(Perm::FsWrite, "write_file", &db2.join("ok.txt").to_string_lossy()).is_ok());
                    assert!(check_fs_path(Perm::FsWrite, "write_file", &da2.join("no.txt").to_string_lossy()).is_err());
                    assert!(check_fs_path(Perm::FsRead, "read_file", &db2.join("r.txt").to_string_lossy()).is_err());
                }
            });
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn check_fs_path_blocks_traversal_nul_and_boundary_prefix() {
        let base = std::env::temp_dir().join(format!("nova_fs_scope_{}", std::process::id()));
        let allow = base.join("allow");
        let allow_sibling = base.join("allow2");
        std::fs::create_dir_all(&allow).unwrap();
        std::fs::create_dir_all(&allow_sibling).unwrap();

        let ctx = Arc::new(CapContext::new(Caps {
            fs_read: true,
            fs_write: true,
            ..Caps::none()
        }));
        ctx.set_fs_read_roots(vec![allow.clone()]);
        ctx.set_fs_write_roots(vec![allow.clone()]);

        with_context(&ctx, || {
            // Inside allowed dir
            assert!(check_fs_path(Perm::FsWrite, "write_file", &allow.join("sub/new.txt").to_string_lossy()).is_ok());
            // NUL byte
            let nul_err = check_fs_path(Perm::FsRead, "read_file", "a\0b.txt").unwrap_err();
            assert!(nul_err.contains("permission denied"), "{}", nul_err);
            // Sibling prefix boundary (`allow2` must not match `allow`)
            let sib_err = check_fs_path(Perm::FsRead, "read_file", &allow_sibling.join("x.txt").to_string_lossy()).unwrap_err();
            assert!(sib_err.contains("permission denied"), "{}", sib_err);
            // `..` traversal escape
            let trav = format!("{}/sub/../../allow2/x.txt", allow.to_string_lossy());
            let trav_err = check_fs_path(Perm::FsWrite, "write_file", &trav).unwrap_err();
            assert!(trav_err.contains("permission denied"), "{}", trav_err);
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dry_run_virtual_overlay_isolates_disk_and_records_diffs() {
        let ctx = Arc::new(CapContext::new(Caps::none()));
        ctx.set_dry_run(true);
        with_context(&ctx, || {
            dry_run_mkdir("virt_dir").unwrap();
            dry_run_write_file("virt_dir/Hello.txt", "line1\nline2\n").unwrap();
            dry_run_append_file("virt_dir/Hello.txt", "line3\n").unwrap();
            let got = dry_run_read_file("virt_dir/Hello.txt").unwrap().unwrap();
            assert_eq!(got, "line1\nline2\nline3\n");
            let listed = dry_run_list_dir("virt_dir").unwrap().unwrap();
            assert_eq!(listed, vec!["Hello.txt"]);
            assert!(dry_run_remove_file("virt_dir/Hello.txt").unwrap());
            assert!(dry_run_read_file("virt_dir/Hello.txt").unwrap().is_err());
            dry_run_record_net("http_get", "http://example.com", Some("GET"), None);
        });
        assert!(!Path::new("virt_dir").exists(), "dry_run must not touch disk");
        let j = ctx.dry_run_json();
        assert!(j.contains("\"op\":\"create\""), "{}", j);
        assert!(j.contains("\"op\":\"append\""), "{}", j);
        assert!(j.contains("\"op\":\"delete\""), "{}", j);
        assert!(j.contains("\"op\":\"http_get\""), "{}", j);
    }
}
