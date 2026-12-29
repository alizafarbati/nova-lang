//! Nova stack-based bytecode VM.

use crate::bytecode::{Chunk, Op, Program};
use crate::capabilities::{CapContext, Caps};
use crate::value::{
    array_get_index, array_pop_cell, array_push_cell, array_set_index, ArrayKind, Value,
};

// Line coverage / profiling counters (see `coverage.rs`). Declared here rather
// than in lib.rs/main.rs so the module exists in both targets unchanged; its
// public API is reachable as `vm::coverage`.
#[path = "coverage.rs"]
pub mod coverage;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Copy)]
struct MemTracker {
    allocated_since_recount: usize,
    base_live: usize,
    limit: usize,
    exceeded: bool,
}

thread_local! {
    static MEM_CAP: Cell<Option<MemTracker>> = const { Cell::new(None) };
}

struct MemCapGuard(Option<MemTracker>);

impl Drop for MemCapGuard {
    fn drop(&mut self) {
        MEM_CAP.with(|c| c.set(self.0.take()));
    }
}

/// Account `added_bytes` against the active VM's memory limit (if any).
///
/// Zero overhead when no memory limit is configured (`MEM_CAP` is `None`).
#[inline]
pub fn mem_account(added_bytes: usize) -> Result<(), String> {
    MEM_CAP.with(|cell| {
        let Some(mut t) = cell.get() else {
            return Ok(());
        };
        if t.exceeded || added_bytes > t.limit {
            t.exceeded = true;
            cell.set(Some(t));
            return Err(format!("memory limit exceeded ({} bytes)", t.limit));
        }
        t.allocated_since_recount = t.allocated_since_recount.saturating_add(added_bytes);
        if t.base_live.saturating_add(t.allocated_since_recount) > t.limit.saturating_mul(2) {
            t.exceeded = true;
            cell.set(Some(t));
            return Err(format!("memory limit exceeded ({} bytes)", t.limit));
        }
        cell.set(Some(t));
        Ok(())
    })
}

#[inline(always)]
fn mem_cap_exceeded() -> bool {
    MEM_CAP.with(|c| c.get().map_or(false, |t| t.exceeded))
}

#[inline(always)]
fn mem_cap_needs_recount() -> bool {
    MEM_CAP.with(|c| {
        c.get()
            .map_or(false, |t| t.exceeded || t.base_live.saturating_add(t.allocated_since_recount) > t.limit)
    })
}

#[cold]
#[inline(never)]
fn mem_recount_slow(added_bytes: usize, roots: &[&[Value]]) -> Result<(), String> {
    MEM_CAP.with(|cell| {
        let Some(mut t) = cell.get() else {
            return Ok(());
        };
        if t.exceeded || added_bytes > t.limit {
            t.exceeded = true;
            cell.set(Some(t));
            return Err(format!("memory limit exceeded ({} bytes)", t.limit));
        }
        crate::value::collect_cycles(&[]);
        let live = crate::value::live_bytes(roots);
        t.base_live = live;
        t.allocated_since_recount = 0;
        if live.saturating_add(added_bytes) > t.limit {
            t.exceeded = true;
            cell.set(Some(t));
            return Err(format!("memory limit exceeded ({} bytes)", t.limit));
        }
        cell.set(Some(t));
        Ok(())
    })
}

#[inline]
fn mem_check_with_roots<'a>(added_bytes: usize, roots_fn: impl FnOnce() -> Vec<&'a [Value]>) -> Result<(), String> {
    let needs = MEM_CAP.with(|cell| {
        let Some(mut t) = cell.get() else {
            return Ok(false);
        };
        if t.exceeded || added_bytes > t.limit {
            t.exceeded = true;
            cell.set(Some(t));
            return Err(format!("memory limit exceeded ({} bytes)", t.limit));
        }
        t.allocated_since_recount = t.allocated_since_recount.saturating_add(added_bytes);
        let over = t.base_live.saturating_add(t.allocated_since_recount) > t.limit;
        cell.set(Some(t));
        Ok(over)
    })?;
    if needs {
        let roots = roots_fn();
        mem_recount_slow(added_bytes, &roots)?;
    }
    Ok(())
}

#[inline]
fn add_alloc_estimate(a: &Value, b: &Value) -> usize {
    match (a.as_str_ref(), b.as_str_ref()) {
        (Some(sa), Some(sb)) => {
            if a.str_strong_count() == Some(1) {
                sb.len()
            } else {
                sa.len().saturating_add(sb.len())
            }
        }
        (Some(sa), None) => {
            if a.str_strong_count() == Some(1) {
                32
            } else {
                sa.len().saturating_add(32)
            }
        }
        (None, Some(sb)) => sb.len().saturating_add(32),
        (None, None) => 0,
    }
}

/// Caller-frame record. The *active* frame's state lives in the local
/// variables `cid` / `ip` / `base` inside `execute`, so a call push/pop is
/// just a 3-word struct move — no heap allocation per call.
///
/// Public so a debug hook (see [`DebugState`]) can walk the call stack:
/// `chunk` indexes [`DebugState::chunks`], `ip` is the return address in that
/// chunk, and `base` is the first local slot of the frame.
pub struct Frame {
    pub chunk: usize,
    pub ip: usize,
    pub base: usize,
}

/// Function handles at or above this value index the VM closure table.
const CLOSURE_BASE: usize = 1 << 40;

/// Capacity of the per-run global read cache in `execute` (direct-mapped on
/// the name string's address; collisions just fall back to the map).
const GCACHE_CAP: usize = 64;

/// One per-site inline-cache entry for a global name constant: the last
/// resolved value (invalidated or refreshed on every write to that name) and
/// whether the slot is listed in its name's `gcache` entry (set once, cleared
/// only when that entry is evicted).
#[derive(Clone)]
struct GlobalIc {
    value: Option<Value>,
    registered: bool,
}

/// Direct-chunk call cache for one call site: the callee handle and argc it
/// was resolved for, plus the target chunk. A hit skips the closure table,
/// chunk bounds check and arity check (all validated when the entry was made;
/// chunks and closures never change identity within a run).
#[derive(Clone, Copy)]
struct CallIc {
    callee: usize,
    chunk: u32,
    arity: u8,
}

/// One direct-mapped global read-cache entry. It doubles as the registry of
/// inline-cache slots for its name: a write finds every cached copy of the
/// name through `slots`, so no separate name index is needed. Evicting the
/// entry resets the slots it lists.
struct GEntry {
    h: u64,
    name: String,
    value: Value,
    slots: Vec<u32>,
}

/// A closure: lambda chunk plus captured values (snapshot at creation).
struct Closure {
    chunk: usize,
    captures: Vec<Value>,
}

/// Caller-frame record for the fast execution engine (12 bytes vs 24 bytes
/// for `Frame`).
#[derive(Clone, Copy)]
struct FastFrame {
    chunk: u32,
    ip: u32,
    base: u32,
}

/// Active exception handler for `execute_fast` (24 bytes vs 48 bytes for
/// `Handler`).
struct FastHandler {
    frames_len: u32,
    cid: u32,
    ip: u32,
    base: u32,
    stack_len: u32,
    locals_len: u32,
}

const _: () = assert!(std::mem::size_of::<FastFrame>() == 12);
const _: () = assert!(std::mem::size_of::<FastHandler>() == 24);

/// One active exception handler pushed by `Op::Try`: the full machine state
/// to restore when an error unwinds to its catch block.
struct Handler {
    frames_len: usize,
    cid: usize,
    ip: usize,
    base: usize,
    stack_len: usize,
    locals_len: usize,
}

/// Buffer behind [`VM::set_output_capture`]: while `active`, the `print`
/// builtin appends its output here instead of writing to stdout (or to the
/// debugger's thread-local capture). `Mutex` gives interior mutability so
/// the capture can be drained through `&self` while the interpreter loop
/// holds the buffer immutably.
struct OutputCapture {
    active: bool,
    buf: String,
}

// ---------------------------------------------------------------------------
// Debug hook API
// ---------------------------------------------------------------------------

/// Why the VM handed control to the debug hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugReason {
    /// `set_stop_on_entry(true)` and this is the first line of the run.
    Entry,
    /// The line is in the set installed with [`VM::set_breakpoints`].
    Breakpoint,
    /// A step mode was active ([`VM::set_step_mode`] or a hook returning
    /// [`DebugAction::Step`] / [`DebugAction::Pause`]).
    Step,
    /// The flag installed with [`VM::set_pause_flag`] was raised.
    Pause,
}

/// What the VM should do after the hook returns.
// Variants are matched by the VM and produced by callers (the DAP frontend and
// tests); not every frontend constructs every one.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugAction {
    /// Resume freely: disarm any step mode.
    Continue,
    /// Keep stepping: the armed [`StepMode`] stays in force (a bare `Step`
    /// with no mode armed behaves like [`StepMode::In`]).
    Step,
    /// Like [`DebugAction::Step`] but forces line stepping
    /// ([`StepMode::In`]), for a hook that wants to stay paused.
    Pause,
}

/// Line-granular single-step modes (see [`VM::set_step_mode`]).
#[allow(dead_code)] // the DAP frontend only arms `In`; the rest is public API
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StepMode {
    /// No stepping (only breakpoints, pause, or entry stop the VM).
    #[default]
    Off,
    /// Stop at the next source line, in any frame.
    In,
    /// Stop at the next source line in the current frame or a shallower one.
    Over,
    /// Stop at the next source line in a shallower frame.
    Out,
}

/// Read-only machine state handed to the debug hook when the VM stops.
///
/// Everything borrows the live machine: no values are copied, so building a
/// `DebugState` per line is cheap. Frame `0` of [`DebugState::frames`] is the
/// immediate caller; the *current* frame is described by the top-level
/// fields (`chunk_name`, `line`, `base`, and `locals[base..]`).
#[allow(dead_code)] // a hook reads what it needs; the DAP frontend uses a subset
pub struct DebugState<'a> {
    /// Name of the chunk (function) currently executing.
    pub chunk_name: &'a str,
    /// Index of the current chunk in [`DebugState::chunks`].
    pub chunk: usize,
    /// 1-based source line of the instruction about to be discussed.
    pub line: u32,
    /// Instruction pointer (index of the *next* instruction in the chunk).
    pub ip: usize,
    /// Why the hook was called.
    pub reason: DebugReason,
    /// Number of active caller frames (0 in the entry chunk).
    pub frame_depth: usize,
    /// First local slot of the current frame.
    pub base: usize,
    /// The whole locals stack: `locals[base..]` belongs to the current frame,
    /// earlier ranges to the caller frames.
    pub locals: &'a [Value],
    /// Operand stack at the stop.
    pub stack: &'a [Value],
    /// Global bindings at the stop.
    pub globals: &'a HashMap<String, Value>,
    /// Caller frames, outermost first (the active frame is not listed).
    pub frames: &'a [Frame],
    /// Every loaded chunk, indexed by `Frame::chunk`.
    pub chunks: &'a [Chunk],
}

/// Debug hook signature: called by the VM when it stops, returns what to do
/// next. Installed with [`VM::set_debug_hook`].
pub type DebugHook = Box<dyn for<'a> FnMut(&DebugState<'a>) -> DebugAction>;

pub struct VM {
    chunks: Vec<Chunk>,
    globals: HashMap<String, Value>,
    closures: Vec<Closure>,
    /// Hard cap on total executed instructions (`None` = unlimited).
    op_limit: Option<u64>,
    /// Wall-clock instant after which execution aborts (`None` = unlimited).
    deadline: Option<Instant>,
    /// Instructions executed by this VM, cumulative across runs.
    ops: u64,
    /// Debug hook, consulted once per source line when installed. `None`
    /// keeps debugging at a single branch per instruction.
    debug_hook: Option<DebugHook>,
    /// Source lines (1-based) that stop the VM.
    debug_breakpoints: HashSet<u32>,
    /// Step mode for the current run.
    debug_step: StepMode,
    /// Stop before the first instruction of the run.
    debug_stop_on_entry: bool,
    /// Shared flag: when raised, the VM stops with [`DebugReason::Pause`].
    debug_pause: Option<Arc<AtomicBool>>,
    /// Shared flag: when raised, the run aborts with an error.
    debug_terminate: Option<Arc<AtomicBool>>,
    /// `print` output buffer for embedders (see [`VM::set_output_capture`]).
    output_capture: Mutex<OutputCapture>,
    /// Shared flag: when raised, the run aborts with an `interrupted` error.
    interrupt: Option<Arc<AtomicBool>>,
    /// Per-VM capability context (enforced via TLS guard during execution).
    cap_ctx: Arc<CapContext>,
    /// Hard cap on live VM heap allocations (`None` = unlimited, zero overhead).
    mem_limit: Option<usize>,
}

impl VM {
    pub fn new() -> Self {
        let mut vm = VM {
            chunks: Vec::new(),
            globals: HashMap::new(),
            closures: Vec::new(),
            op_limit: None,
            deadline: None,
            ops: 0,
            debug_hook: None,
            debug_breakpoints: HashSet::new(),
            debug_step: StepMode::Off,
            debug_stop_on_entry: false,
            debug_pause: None,
            debug_terminate: None,
            output_capture: Mutex::new(OutputCapture {
                active: false,
                buf: String::new(),
            }),
            interrupt: None,
            cap_ctx: Arc::new(CapContext::from_env()),
            mem_limit: None,
        };
        // native builtin ids 0..=9
        vm.globals.insert("print".into(), Value::Builtin(0));
        vm.globals.insert("len".into(), Value::Builtin(1));
        vm.globals.insert("push".into(), Value::Builtin(2));
        vm.globals.insert("pop".into(), Value::Builtin(3));
        vm.globals.insert("str".into(), Value::Builtin(4));
        vm.globals.insert("int".into(), Value::Builtin(5));
        vm.globals.insert("float".into(), Value::Builtin(6));
        vm.globals.insert("type".into(), Value::Builtin(7));
        vm.globals.insert("assert".into(), Value::Builtin(8));
        vm.globals.insert("range".into(), Value::Builtin(9));
        // extended builtins (v0.2): id = FIRST_ID + index into names()
        for (i, name) in crate::builtins::names().iter().enumerate() {
            vm.globals
                .insert(name.to_string(), Value::Builtin(crate::builtins::FIRST_ID + i as u8));
        }
        vm
    }

    /// Read-only view of the VM globals (REPL/test introspection).
    pub fn globals(&self) -> &HashMap<String, Value> {
        &self.globals
    }

    /// Read-only view of loaded chunks (REPL/disasm introspection).
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// Load a program (appending its chunks) and execute its entry chunk.
    /// Globals and loaded chunks persist across calls, which powers the REPL.
    pub fn run_program(&mut self, program: &Program) -> Result<(), String> {
        let offset = self.chunks.len();
        for (name, rel) in &program.functions {
            self.globals
                .insert(name.clone(), Value::Function(offset + rel));
        }
        self.chunks.reserve(program.chunks.len());
        for ch in &program.chunks {
            self.chunks.push(ch.clone());
        }
        // Resolve program-relative closure targets to absolute chunk indices.
        for ch in self.chunks[offset..].iter_mut() {
            for op in ch.code.iter_mut() {
                if let Op::MakeClosure(rel, n) = *op {
                    *op = Op::MakeClosure(rel + offset as u32, n);
                }
            }
        }
        self.execute(offset)
    }

    /// Drop chunks appended after `len` (used by the REPL `:bench` command to
    /// re-run the same expression without growing the chunk list).
    pub fn truncate_chunks(&mut self, len: usize) {
        self.chunks.truncate(len);
    }

    /// Set (or clear) the instruction budget. When `Some(limit)`, a run
    /// returns an error as soon as `ops_executed()` reaches `limit`.
    ///
    /// Limits and the op counter are per-VM and persist across
    /// [`VM::run_program`] calls until changed: they are *not* reset per run,
    /// so `ops` is cumulative (the REPL queries it after each run) and a
    /// limit set once keeps guarding every later run. Call with `None` to
    /// restore unlimited execution.
    #[allow(dead_code)] // public limit API: wired up by the CLI/REPL frontends
    pub fn set_op_limit(&mut self, limit: Option<u64>) {
        self.op_limit = limit;
    }

    /// Set (or clear) the wall-clock deadline. When `Some(deadline)`, a run
    /// returns an error once the deadline has passed (checked every 1024
    /// instructions, so the clock read stays off the hot path). Persists
    /// across [`VM::run_program`] calls until changed - see
    /// [`VM::set_op_limit`].
    #[allow(dead_code)] // public limit API: wired up by the CLI/REPL frontends
    pub fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }

    /// Instructions executed by this VM so far, cumulative across runs.
    #[allow(dead_code)] // public limit API: wired up by the CLI/REPL frontends
    pub fn ops_executed(&self) -> u64 {
        self.ops
    }

    // -- embedding API: output capture and interrupts ----------------------

    /// Redirect `print` output into a per-VM buffer (`on == true`) or back to
    /// stdout (`on == false`).
    ///
    /// While capture is active the `print` builtin appends each line to this
    /// VM's buffer instead of writing to stdout; drain it with
    /// [`VM::take_output`]. Enabling capture never clears the buffer, so
    /// output accumulates across runs until taken. Capture is off by default;
    /// when off, printing is byte-identical to a VM without capture.
    #[allow(dead_code)] // public embedding API: wired up by lib.rs (Engine)
    pub fn set_output_capture(&mut self, on: bool) {
        let mut cap = self.output_capture.lock().unwrap_or_else(|e| e.into_inner());
        cap.active = on;
    }

    /// Drain and return everything `print` has captured since the last call
    /// (one trailing newline per printed line). Empty when capture is off or
    /// nothing was printed; does not disable capture.
    #[allow(dead_code)] // public embedding API: wired up by lib.rs (Engine)
    pub fn take_output(&self) -> String {
        let mut cap = self.output_capture.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut cap.buf)
    }

    /// Attach a shared flag that aborts the run with an `interrupted` error
    /// once raised (checked every 1024 instructions, like the deadline).
    ///
    /// The VM never clears the flag: lower it from the owning side to let
    /// later runs proceed. The error is returned directly, not through the
    /// exception machinery, so a Nova `try`/`catch` cannot swallow it.
    #[allow(dead_code)] // public embedding API: wired up by lib.rs (Engine)
    pub fn set_interrupt(&mut self, flag: Arc<AtomicBool>) {
        self.interrupt = Some(flag);
    }

    // -- per-VM capability context & memory limit ---------------------------

    #[allow(dead_code)]
    pub fn set_cap_context(&mut self, ctx: Arc<CapContext>) {
        self.cap_ctx = ctx;
    }

    #[allow(dead_code)]
    pub fn cap_context(&self) -> &Arc<CapContext> {
        &self.cap_ctx
    }

    #[allow(dead_code)]
    pub fn set_capabilities(&mut self, caps: Caps) {
        self.cap_ctx.set_caps(caps);
    }

    #[allow(dead_code)]
    pub fn capabilities(&self) -> Caps {
        self.cap_ctx.get_caps()
    }

    #[allow(dead_code)]
    pub fn set_fs_read_roots(&mut self, roots: Vec<PathBuf>) {
        self.cap_ctx.set_fs_read_roots(roots);
    }

    #[allow(dead_code)]
    pub fn set_fs_write_roots(&mut self, roots: Vec<PathBuf>) {
        self.cap_ctx.set_fs_write_roots(roots);
    }

    #[allow(dead_code)]
    pub fn set_audit_caps(&mut self, on: bool) {
        self.cap_ctx.set_audit_enabled(on);
    }

    #[allow(dead_code)]
    pub fn audit_caps_json(&self) -> String {
        self.cap_ctx.audit_json()
    }

    #[allow(dead_code)]
    pub fn set_mem_limit(&mut self, bytes: Option<usize>) {
        self.mem_limit = bytes;
    }

    #[allow(dead_code)]
    pub fn mem_limit(&self) -> Option<usize> {
        self.mem_limit
    }

    pub fn set_dry_run(&mut self, on: bool) {
        self.cap_ctx.set_dry_run(on);
    }

    pub fn dry_run_json(&self) -> String {
        self.cap_ctx.dry_run_json()
    }

    pub fn dry_run_summary_text(&self) -> String {
        self.cap_ctx.dry_run_summary_text()
    }

    // -- debug hook API (see `DebugState`) --------------------------------

    /// Install (or clear) the debug hook. While a hook is installed the VM
    /// checks, once per source line, whether to stop (breakpoint, step mode,
    /// pause flag, entry) and calls the hook on every stop; the returned
    /// [`DebugAction`] decides what happens next. Without a hook the check
    /// is a single `Option` test per instruction.
    #[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
    pub fn set_debug_hook(&mut self, hook: Option<DebugHook>) {
        self.debug_hook = hook;
    }

    /// Replace the breakpoint set with these 1-based source lines.
    #[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
    pub fn set_breakpoints(&mut self, lines: impl IntoIterator<Item = u32>) {
        self.debug_breakpoints = lines.into_iter().collect();
    }

    /// Arm a step mode for the run. [`StepMode::Over`] / [`StepMode::Out`]
    /// capture the current frame depth on their first evaluation.
    #[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
    pub fn set_step_mode(&mut self, mode: StepMode) {
        self.debug_step = mode;
    }

    /// Stop before the first instruction of the next run with
    /// [`DebugReason::Entry`].
    #[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
    pub fn set_stop_on_entry(&mut self, on: bool) {
        self.debug_stop_on_entry = on;
    }

    /// Attach a shared flag that requests a pause (e.g. from another thread:
    /// the DAP client's `pause` request). Raised once per stop.
    #[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
    pub fn set_pause_flag(&mut self, flag: Arc<AtomicBool>) {
        self.debug_pause = Some(flag);
    }

    /// Attach a shared flag that aborts the run with an error (checked with
    /// the other debug state, so it is inert when no hook is installed).
    #[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
    pub fn set_terminate_flag(&mut self, flag: Arc<AtomicBool>) {
        self.debug_terminate = Some(flag);
    }

    fn execute(&mut self, entry: usize) -> Result<(), String> {
        // The instruction counter lives in a local during the run (the hot
        // loop must not chase a field pointer) and is written back here on
        // every exit path, errors included.
        let mut ops = self.ops;
        let _mem_guard = if let Some(limit) = self.mem_limit {
            let mut g_roots: Vec<Value> = Vec::new();
            for v in self.globals.values() {
                if !v.is_nil() && v.as_builtin().is_none() && v.as_function().is_none() {
                    g_roots.push(v.clone());
                }
            }
            let mut roots: Vec<&[Value]> = Vec::with_capacity(1 + self.closures.len());
            roots.push(&g_roots);
            for c in &self.closures {
                roots.push(&c.captures);
            }
            let initial_live = crate::value::live_bytes(&roots);
            if initial_live > limit {
                return Err(format!("memory limit exceeded ({} bytes)", limit));
            }
            let prev = MEM_CAP.with(|c| {
                c.replace(Some(MemTracker {
                    allocated_since_recount: 0,
                    base_live: initial_live,
                    limit,
                    exceeded: false,
                }))
            });
            Some(MemCapGuard(prev))
        } else {
            None
        };
        let cap_ctx = Arc::clone(&self.cap_ctx);
        let result = crate::capabilities::with_context(&cap_ctx, || {
            self.execute_counted(entry, &mut ops)
        });
        self.ops = ops;
        result
    }

    fn execute_counted(&mut self, entry: usize, ops: &mut u64) -> Result<(), String> {
        // Two monomorphisations of the dispatch loop: the coverage check is a
        // const generic, so the ordinary path compiles without it entirely
        // (zero overhead when off) while the covered path counts per
        // instruction. The flag is read once per run.
        if coverage::is_enabled() {
            self.execute_loop::<true>(entry, ops)
        } else if self.debug_hook.is_none() {
            let limited = self.op_limit.is_some()
                || self.deadline.is_some()
                || self.interrupt.is_some()
                || self.mem_limit.is_some();
            if limited {
                self.execute_fast::<true>(entry, ops)
            } else {
                self.execute_fast::<false>(entry, ops)
            }
        } else {
            self.execute_loop::<false>(entry, ops)
        }
    }

    fn execute_loop<const COV: bool>(&mut self, entry: usize, ops: &mut u64) -> Result<(), String> {
        // Resource limits are fixed for the duration of a run: copy them out
        // before borrowing the machine state below.
        let op_limit = self.op_limit;
        let deadline = self.deadline;
        let mem_limit = self.mem_limit;
        let started = Instant::now();
        // One flag guards all per-instruction resource checks.
        let limited = op_limit.is_some()
            || deadline.is_some()
            || self.interrupt.is_some()
            || mem_limit.is_some();

        // Debug state for this run. The shared flags are Arc clones; the
        // rest are plain copies or disjoint field borrows. The step mode is
        // per-run state (a hook may change it) and is not written back.
        let pause_flag = self.debug_pause.clone();
        let terminate_flag = self.debug_terminate.clone();
        let interrupt_flag = self.interrupt.clone();
        let breakpoints = &self.debug_breakpoints;
        let debug_hook = &mut self.debug_hook;
        let mut step_mode = self.debug_step;
        let mut step_depth: Option<usize> = None;
        let mut entry_pending = self.debug_stop_on_entry;
        let mut last_line: Option<(usize, u32)> = None;

        // Disjoint field borrows: `chunks` is immutable for the whole run,
        // `globals` is only mutated by SetGlobal / initial frame setup.
        let chunks = &self.chunks;
        let globals = &mut self.globals;
        let closures = &mut self.closures;
        // Disjoint from the borrows above; the Mutex gives interior
        // mutability so `print` can append while this borrow is held.
        let output_capture = &self.output_capture;

        let mut frames: Vec<Frame> = Vec::with_capacity(64);
        let mut stack: Vec<Value> = Vec::with_capacity(256);
        let mut locals: Vec<Value> = Vec::with_capacity(256);
        let mut handlers: Vec<Handler> = Vec::new();

        let mut cid = entry;
        let mut ip: usize = 0;
        let mut base: usize = 0;

        // The active chunk is hoisted out of the dispatch loop: `cid` only
        // changes on call/return/unwind, so the per-instruction bounds check
        // on `chunks[cid]` disappears from every dispatch.
        let mut chunk = &chunks[cid];

        // Coverage counters for this run: allocated only while armed and
        // merged into the global store when the guard drops (every exit path).
        // In the COV=false monomorphisation the guard is inert and the
        // per-instruction check below does not exist.
        let mut cov = if COV {
            coverage::RunCounters::new(chunks)
        } else {
            coverage::RunCounters::inactive(chunks)
        };

        // Small read cache for global lookups, keyed by the name's content
        // hash: every name string for the same global maps to one entry, so
        // writes can never leave a stale alias behind. The HashMap stays
        // authoritative - misses fall back to it and refill the entry. Each
        // entry also lists the per-site inline-cache slots for its name.
        let mut gcache: Vec<Option<GEntry>> = Vec::new();
        gcache.resize_with(GCACHE_CAP, || None);

        // Per-site inline caches: one entry per (chunk, constant index), so a
        // cached global read is a flat index away.
        let gic_base: Vec<usize> = {
            let mut base = Vec::with_capacity(chunks.len());
            let mut acc = 0usize;
            for c in chunks.iter() {
                base.push(acc);
                acc += c.consts.len();
            }
            base
        };
        let mut gic: Vec<GlobalIc> = vec![
            GlobalIc {
                value: None,
                registered: false,
            };
            gic_base
                .last()
                .copied()
                .unwrap_or(0)
                + chunks.last().map_or(0, |c| c.consts.len())
        ];
        let mut gbase: usize = gic_base[cid];

        // Per-instruction-site caches for `GetIndex`/`SetIndex` on maps: the
        // last key position found at that site. A hit is validated against the
        // live pair list, so insertions, deletions and map reuse can only turn
        // it into a miss, never a wrong answer.
        let code_base: Vec<usize> = {
            let mut base = Vec::with_capacity(chunks.len());
            let mut acc = 0usize;
            for c in chunks.iter() {
                base.push(acc);
                acc += c.code.len();
            }
            base
        };
        let ncode: usize = code_base.last().copied().unwrap_or(0)
            + chunks.last().map_or(0, |c| c.code.len());
        let mut map_ic: Vec<Option<(usize, u32)>> = vec![None; ncode];
        let mut call_ic: Vec<Option<CallIc>> = vec![None; ncode];

        locals.resize(chunks[entry].nlocals as usize, Value::Nil);

        // Raise an error: unwind to the innermost handler (restoring the
        // recorded machine state and jumping to its catch block with the
        // message pushed), or return the error when no handler is active.
        // Every call site sits directly in the interpreter loop, so a plain
        // `continue` re-enters it after an unwind.
        macro_rules! rterr {
            ($chunks:expr, $cid:expr, $chunk:expr, $ip:expr, $msg:expr) => {{
                let msg: String = $msg;
                if mem_cap_exceeded() {
                    return Err(msg);
                }
                if let Some(h) = handlers.pop() {
                    stack.truncate(h.stack_len);
                    locals.truncate(h.locals_len);
                    frames.truncate(h.frames_len);
                    cid = h.cid;
                    ip = h.ip;
                    base = h.base;
                    chunk = &$chunks[cid];
                    gbase = gic_base[cid];
                    stack.push(Value::Str(Rc::new(msg)));
                    continue;
                }
                let line = $chunk.lines[$ip - 1];
                return cold_runtime_error(&$chunks[$cid].name, line, msg);
            }};
        }

        loop {
            if ip >= chunk.code.len() {
                // Implicit `return nil` at the end of a chunk.
                locals.truncate(base);
                match frames.pop() {
                    Some(f) => {
                        cid = f.chunk;
                        ip = f.ip;
                        base = f.base;
                        chunk = &chunks[cid];
                        gbase = gic_base[cid];
                        // Handlers registered by the frame we just left are dead.
                        while handlers
                            .last()
                            .map_or(false, |h| h.frames_len > frames.len())
                        {
                            handlers.pop();
                        }
                        stack.push(Value::Nil);
                        continue;
                    }
                    None => return Ok(()),
                }
            }
            // Coverage: compiled out entirely unless this run is the COV
            // monomorphisation; then it is one counter-row write.
            if COV {
                cov.hit(cid, ip);
            }
            let op = chunk.code[ip];
            ip += 1;

            // Debug hook: one `Option` check per instruction when a hook is
            // installed (nothing when not). The hook is consulted once per
            // source line entered, not per instruction.
            if let Some(hook) = debug_hook.as_mut() {
                let line = chunk.lines[ip - 1];
                if last_line != Some((cid, line)) {
                    last_line = Some((cid, line));
                    if let Some(flag) = &terminate_flag {
                        if flag.load(AtomicOrdering::SeqCst) {
                            return Err("terminated by debugger".to_string());
                        }
                    }
                    let mut reason: Option<DebugReason> = None;
                    if entry_pending {
                        entry_pending = false;
                        reason = Some(DebugReason::Entry);
                    }
                    if reason.is_none() {
                        if let Some(flag) = &pause_flag {
                            if flag.swap(false, AtomicOrdering::SeqCst) {
                                reason = Some(DebugReason::Pause);
                            }
                        }
                    }
                    if reason.is_none() && breakpoints.contains(&line) {
                        reason = Some(DebugReason::Breakpoint);
                    }
                    if reason.is_none() {
                        match step_mode {
                            StepMode::Off => {}
                            StepMode::In => reason = Some(DebugReason::Step),
                            StepMode::Over => {
                                let d = *step_depth.get_or_insert(frames.len());
                                if frames.len() <= d {
                                    reason = Some(DebugReason::Step);
                                }
                            }
                            StepMode::Out => {
                                let d = *step_depth.get_or_insert(frames.len());
                                if frames.len() < d {
                                    reason = Some(DebugReason::Step);
                                }
                            }
                        }
                    }
                    if let Some(reason) = reason {
                        let state = DebugState {
                            chunk_name: chunk.name.as_str(),
                            chunk: cid,
                            line,
                            ip,
                            reason,
                            frame_depth: frames.len(),
                            base,
                            locals: &locals[..],
                            stack: &stack[..],
                            globals: &*globals,
                            frames: &frames[..],
                            chunks: chunks.as_slice(),
                        };
                        match hook(&state) {
                            DebugAction::Continue => {
                                step_mode = StepMode::Off;
                                step_depth = None;
                            }
                            DebugAction::Step => {
                                // Keep the armed mode (Over/Out keep their
                                // captured depth); a bare Step arms line
                                // stepping.
                                if step_mode == StepMode::Off {
                                    step_mode = StepMode::In;
                                    step_depth = None;
                                }
                            }
                            DebugAction::Pause => {
                                step_mode = StepMode::In;
                                step_depth = None;
                            }
                        }
                    }
                }
            }

            // Resource accounting: one increment plus one predictable branch
            // per instruction when no limits are set (all three checks are
            // skipped behind a single flag). Limit errors return directly
            // (they never enter `rterr!`), so an untrusted program cannot
            // catch and swallow them with try/catch.
            *ops += 1;
            if limited {
                if let Some(limit) = op_limit {
                    if *ops >= limit {
                        return Err(format!("operation limit exceeded ({} ops)", limit));
                    }
                }
                if let Some(dl) = deadline {
                    // Reading the clock is comparatively expensive: check it
                    // only every 1024 instructions.
                    if (*ops & 1023) == 0 && Instant::now() >= dl {
                        return Err(format!(
                            "time limit exceeded ({} ms)",
                            started.elapsed().as_millis()
                        ));
                    }
                }
                if let Some(flag) = &interrupt_flag {
                    // Same cadence as the deadline: a flag load is cheap but
                    // has no business on every single instruction.
                    if (*ops & 1023) == 0 && flag.load(AtomicOrdering::SeqCst) {
                        return Err("interrupted".to_string());
                    }
                }
            }

            match op {
                Op::Const(i) => {
                    let v = chunk.consts[i as usize].clone();
                    stack.push(v);
                }
                Op::Pop => {
                    stack.pop();
                }
                Op::True => stack.push(Value::Bool(true)),
                Op::False => stack.push(Value::Bool(false)),
                Op::Nil => stack.push(Value::Nil),
                Op::GetGlobal(i) => {
                    // Per-site inline cache: a hit skips the name hash, the
                    // string compare, and the globals map lookup entirely.
                    let slot = gbase + i as usize;
                    if let Some(v) = &gic[slot].value {
                        let v = v.clone();
                        stack.push(v);
                        continue;
                    }
                    let name = match chunk.consts[i as usize].as_str_ref() {
                        Some(s) => s,
                        None => return Err("internal: global name is not a string".into()),
                    };
                    let h = name_hash(name);
                    let ci = (h as usize) & (GCACHE_CAP - 1);
                    if let Some(e) = &gcache[ci] {
                        if e.h == h && e.name == name {
                            let v = e.value.clone();
                            stack.push(v.clone());
                            if !gic[slot].registered {
                                gic[slot].registered = true;
                                gcache[ci].as_mut().unwrap().slots.push(slot as u32);
                            }
                            gic[slot].value = Some(v);
                            continue;
                        }
                    }
                    match globals.get(name) {
                        Some(v) => {
                            let v = v.clone();
                            stack.push(v.clone());
                            // Install the entry, resetting the inline caches of
                            // whatever name it evicts (they can no longer be
                            // kept coherent, so they must refill from scratch).
                            if let Some(old) = &gcache[ci] {
                                for &s in &old.slots {
                                    gic[s as usize] = GlobalIc {
                                        value: None,
                                        registered: false,
                                    };
                                }
                            }
                            gic[slot] = GlobalIc {
                                value: Some(v.clone()),
                                registered: true,
                            };
                            gcache[ci] = Some(GEntry {
                                h,
                                name: name.to_string(),
                                value: v,
                                slots: vec![slot as u32],
                            });
                        }
                        None => {
                            let msg = undefined_var_msg(name, globals);
                            rterr!(chunks, cid, chunk, ip, msg);
                        }
                    }
                }
                Op::SetGlobal(i) => {
                    let name = match chunk.consts[i as usize].as_str_ref() {
                        Some(s) => s,
                        None => return Err("internal: global name is not a string".into()),
                    };
                    let v = stack.pop().unwrap_or(Value::Nil);
                    // Keep the read cache coherent with the write below:
                    // refresh the entry and every inline-cached copy of the
                    // name, so a cached read can never observe a stale value.
                    // (A name with no cache entry has no registered slots -
                    // eviction resets them - so there is nothing else to do.)
                    let h = name_hash(name);
                    let ci = (h as usize) & (GCACHE_CAP - 1);
                    if let Some(e) = &mut gcache[ci] {
                        if e.h == h && e.name == name {
                            e.value = v.clone();
                            for &s in &e.slots {
                                gic[s as usize].value = Some(v.clone());
                            }
                        }
                    }
                    if let Some(slot) = globals.get_mut(name) {
                        *slot = v;
                    } else {
                        globals.insert(name.to_string(), v);
                    }
                }
                Op::GetLocal(s) => {
                    let v = locals[base + s as usize].clone();
                    stack.push(v);
                }
                Op::SetLocal(s) => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    locals[base + s as usize] = v;
                }
                Op::Add => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Int(x.wrapping_add(y)));
                    } else {
                        // If `a` is a string whose only other owner is the slot
                        // the next instruction overwrites, release that slot now
                        // so the concatenation can append in place.
                        let a = release_concat_slot(
                            a,
                            chunk,
                            ip,
                            base,
                            &mut locals,
                            globals,
                            &mut gcache,
                            &mut gic,
                        );
                        if mem_limit.is_some() {
                            let est = add_alloc_estimate(&a, &b);
                            if est > 0 {
                                let g_vals: Vec<Value> = globals
                                    .values()
                                    .filter(|v| !v.is_nil() && v.as_builtin().is_none() && v.as_function().is_none())
                                    .cloned()
                                    .collect();
                                mem_check_with_roots(est, || {
                                    let mut r: Vec<&[Value]> = Vec::with_capacity(3 + closures.len());
                                    r.push(&stack);
                                    r.push(&locals);
                                    r.push(&g_vals);
                                    for c in closures.iter() {
                                        r.push(&c.captures);
                                    }
                                    r
                                })?;
                            }
                        }
                        match add_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Sub => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Int(x.wrapping_sub(y)));
                    } else {
                        match sub_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Mul => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Int(x.wrapping_mul(y)));
                    } else {
                        match mul_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Div => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        if y == 0 {
                            rterr!(chunks, cid, chunk, ip, "division by zero".to_string());
                        }
                        match x.checked_div(y) {
                            Some(r) => stack.push(Value::Int(r)),
                            None => rterr!(chunks, cid, chunk, ip, "division overflow".to_string()),
                        }
                    } else {
                        match div_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Mod => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        if y == 0 {
                            rterr!(chunks, cid, chunk, ip, "modulo by zero".to_string());
                        }
                        stack.push(Value::Int(x.wrapping_rem(y)));
                    } else {
                        match modulo_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Neg => {
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let Some(i) = a.as_int() {
                        stack.push(Value::Int(i.wrapping_neg()));
                    } else if let Some(f) = a.as_float() {
                        stack.push(Value::Float(-f));
                    } else {
                        rterr!(chunks, cid, chunk, ip, format!("cannot negate {}", a.type_name()));
                    }
                }
                Op::Not => {
                    let a = stack.pop().unwrap_or(Value::Nil);
                    stack.push(Value::Bool(!a.truthy()));
                }
                Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => stack.push(Value::Int(match op {
                            Op::BitAnd => x & y,
                            Op::BitOr => x | y,
                            Op::BitXor => x ^ y,
                            Op::Shl => x.wrapping_shl(y as u32),
                            _ => x.wrapping_shr(y as u32),
                        })),
                        _ => {
                            let sym = match op {
                                Op::BitAnd => "&",
                                Op::BitOr => "|",
                                Op::BitXor => "^",
                                Op::Shl => "<<",
                                _ => ">>",
                            };
                            rterr!(
                                chunks,
                                cid,
                                chunk,
                                ip,
                                format!(
                                    "cannot apply '{}' to {} and {}",
                                    sym,
                                    a.type_name(),
                                    b.type_name()
                                )
                            )
                        }
                    }
                }
                Op::BitNot => {
                    let a = stack.pop().unwrap_or(Value::Nil);
                    match a.as_int() {
                        Some(x) => stack.push(Value::Int(!x)),
                        None => rterr!(
                            chunks,
                            cid,
                            chunk,
                            ip,
                            format!("cannot apply '~' to {}", a.type_name())
                        ),
                    }
                }
                Op::Eq => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    let eq = match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => x == y,
                        _ => a.eq_value(&b),
                    };
                    stack.push(Value::Bool(eq));
                }
                Op::Ne => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    let eq = match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => x == y,
                        _ => a.eq_value(&b),
                    };
                    stack.push(Value::Bool(!eq));
                }
                Op::Lt => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x < y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(o == Ordering::Less)),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Le => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x <= y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(
                                o == Ordering::Less || o == Ordering::Equal,
                            )),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Gt => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x > y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(o == Ordering::Greater)),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Ge => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x >= y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(
                                o == Ordering::Greater || o == Ordering::Equal,
                            )),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::Jump(t) => {
                    ip = t as usize;
                }
                Op::JumpIfFalse(t) => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    if !v.truthy() {
                        if COV {
                            cov.branch(cid, ip - 1, true);
                        }
                        ip = t as usize;
                    } else if COV {
                        cov.branch(cid, ip - 1, false);
                    }
                }
                Op::JumpIfTrue(t) => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    if v.truthy() {
                        if COV {
                            cov.branch(cid, ip - 1, true);
                        }
                        ip = t as usize;
                    } else if COV {
                        cov.branch(cid, ip - 1, false);
                    }
                }
                Op::Call(argc) => {
                    let argc = argc as usize;
                    if stack.len() < argc + 1 {
                        rterr!(chunks, cid, chunk, ip, "nil is not callable".to_string());
                    }
                    let callee_pos = stack.len() - argc - 1;
                    if let Some(idx) = stack[callee_pos].as_function() {
                        // Direct-chunk call cache: once a site has called the
                        // same callee with the same argc, the chunk index is
                        // known and the closure/bounds/arity checks are skipped.
                        let site = code_base[cid] + ip - 1;
                        let mut fn_chunk: usize = 0;
                        let mut captures: Option<&[Value]> = None;
                        let mut resolved = false;
                        if let Some(c) = call_ic[site] {
                            if c.callee == idx && c.arity as usize == argc {
                                fn_chunk = c.chunk as usize;
                                if idx >= CLOSURE_BASE {
                                    match closures.get(idx - CLOSURE_BASE) {
                                        Some(cl) => captures = Some(&cl.captures),
                                        None => rterr!(
                                            chunks,
                                            cid,
                                            chunk,
                                            ip,
                                            "invalid closure handle".to_string()
                                        ),
                                    }
                                }
                                resolved = true;
                            }
                        }
                        if !resolved {
                            let (fc, caps): (usize, Option<&[Value]>) =
                                if idx >= CLOSURE_BASE {
                                    match closures.get(idx - CLOSURE_BASE) {
                                        Some(c) => (c.chunk, Some(&c.captures)),
                                        None => rterr!(
                                            chunks,
                                            cid,
                                            chunk,
                                            ip,
                                            "invalid closure handle".to_string()
                                        ),
                                    }
                                } else {
                                    (idx, None)
                                };
                            // One bounds check serves arity, locals and the name.
                            let fchunk = match chunks.get(fc) {
                                Some(c) => c,
                                None => rterr!(
                                    chunks,
                                    cid,
                                    chunk,
                                    ip,
                                    "closure refers to unloaded code".to_string()
                                ),
                            };
                            let arity = fchunk.arity as usize;
                            if argc != arity {
                                rterr!(chunks, cid, chunk, ip, format!(
                                    "function '{}' expects {} argument(s), got {}",
                                    fchunk.name, arity, argc
                                ));
                            }
                            call_ic[site] = Some(CallIc {
                                callee: idx,
                                chunk: fc as u32,
                                arity: argc as u8,
                            });
                            fn_chunk = fc;
                            captures = caps;
                        }
                        let nlocals = chunks[fn_chunk].nlocals as usize;
                        // Move the arguments from the operand stack straight
                        // into the shared locals stack (no Vec allocation).
                        locals.extend(stack.drain(callee_pos + 1..));
                        stack.pop(); // discard the callee
                        let mut bound = argc;
                        if let Some(caps) = captures {
                            bound += caps.len();
                            locals.extend(caps.iter().cloned());
                        }
                        let new_base = locals.len() - bound;
                        let slots = if nlocals > bound { nlocals } else { bound };
                        locals.resize(new_base + slots, Value::Nil);
                        frames.push(Frame {
                            chunk: cid,
                            ip,
                            base,
                        });
                        cid = fn_chunk;
                        ip = 0;
                        base = new_base;
                        chunk = &chunks[cid];
                        gbase = gic_base[cid];
                    } else if let Some(id) = stack[callee_pos].as_builtin() {
                        if id >= crate::builtins::FIRST_ID {
                            let args: Vec<Value> = stack.drain(callee_pos + 1..).collect();
                            stack.pop(); // discard the callee
                            match crate::builtins::call(id, args) {
                                Ok(r) => stack.push(r),
                                Err(m) => rterr!(chunks, cid, chunk, ip, m),
                            }
                        } else {
                            // Native builtins take a slice over the operand
                            // stack: zero allocation per call.
                            if mem_limit.is_some() && id == 2 {
                                let g_vals: Vec<Value> = globals
                                    .values()
                                    .filter(|v| !v.is_nil() && v.as_builtin().is_none() && v.as_function().is_none())
                                    .cloned()
                                    .collect();
                                mem_check_with_roots(std::mem::size_of::<Value>(), || {
                                    let mut r: Vec<&[Value]> = Vec::with_capacity(3 + closures.len());
                                    r.push(&stack);
                                    r.push(&locals);
                                    r.push(&g_vals);
                                    for c in closures.iter() {
                                        r.push(&c.captures);
                                    }
                                    r
                                })?;
                            }
                            let r = native_builtin(id, &stack[callee_pos + 1..], output_capture);
                            match r {
                                Ok(v) => {
                                    stack.truncate(callee_pos);
                                    stack.push(v);
                                }
                                Err(m) => rterr!(chunks, cid, chunk, ip, m),
                            }
                        }
                        if mem_limit.is_some() && mem_cap_needs_recount() {
                            let g_vals: Vec<Value> = globals
                                .values()
                                .filter(|v| !v.is_nil() && v.as_builtin().is_none() && v.as_function().is_none())
                                .cloned()
                                .collect();
                            mem_check_with_roots(0, || {
                                let mut r: Vec<&[Value]> = Vec::with_capacity(3 + closures.len());
                                r.push(&stack);
                                r.push(&locals);
                                r.push(&g_vals);
                                for c in closures.iter() {
                                    r.push(&c.captures);
                                }
                                r
                            })?;
                        }
                    } else {
                        rterr!(chunks, cid, chunk, ip, format!("{} is not callable", stack[callee_pos].type_name()));
                    }
                }
                Op::Return => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    locals.truncate(base);
                    match frames.pop() {
                        Some(f) => {
                            cid = f.chunk;
                            ip = f.ip;
                            base = f.base;
                            chunk = &chunks[cid];
                            gbase = gic_base[cid];
                            // Handlers registered by the frame we just left are dead.
                            while handlers
                                .last()
                                .map_or(false, |h| h.frames_len > frames.len())
                            {
                                handlers.pop();
                            }
                            stack.push(v);
                        }
                        None => return Ok(()),
                    }
                }
                Op::MakeArray(n) => {
                    if mem_limit.is_some() {
                        let est = std::mem::size_of::<RefCell<ArrayKind>>()
                            + (n as usize) * std::mem::size_of::<Value>();
                        let g_vals: Vec<Value> = globals
                            .values()
                            .filter(|v| !v.is_nil() && v.as_builtin().is_none() && v.as_function().is_none())
                            .cloned()
                            .collect();
                        mem_check_with_roots(est, || {
                            let mut r: Vec<&[Value]> = Vec::with_capacity(3 + closures.len());
                            r.push(&stack);
                            r.push(&locals);
                            r.push(&g_vals);
                            for c in closures.iter() {
                                r.push(&c.captures);
                            }
                            r
                        })?;
                    }
                    let arr = make_array_from_stack(&mut stack, n as usize);
                    stack.push(arr);
                }
                Op::MakeClosure(rel, ncap) => {
                    if mem_limit.is_some() {
                        let est = std::mem::size_of::<Closure>()
                            + (ncap as usize) * std::mem::size_of::<Value>();
                        let g_vals: Vec<Value> = globals
                            .values()
                            .filter(|v| !v.is_nil() && v.as_builtin().is_none() && v.as_function().is_none())
                            .cloned()
                            .collect();
                        mem_check_with_roots(est, || {
                            let mut r: Vec<&[Value]> = Vec::with_capacity(3 + closures.len());
                            r.push(&stack);
                            r.push(&locals);
                            r.push(&g_vals);
                            for c in closures.iter() {
                                r.push(&c.captures);
                            }
                            r
                        })?;
                    }
                    let ncap = ncap as usize;
                    let start = stack.len().saturating_sub(ncap);
                    let caps: Vec<Value> = stack.split_off(start);
                    closures.push(Closure {
                        chunk: rel as usize,
                        captures: caps,
                    });
                    stack.push(Value::Function(CLOSURE_BASE + closures.len() - 1));
                }
                Op::MakeRange => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => stack.push(Value::Range(x, y)),
                        _ => rterr!(chunks, cid, chunk, ip, format!(
                            "range bounds must be ints, got {} and {}",
                            a.type_name(),
                            b.type_name()
                        )),
                    }
                }
                Op::GetIndex => {
                    let idx = stack.pop().unwrap_or(Value::Nil);
                    let target = stack.pop().unwrap_or(Value::Nil);
                    if let Some(m) = target.as_map_cell() {
                        let site = code_base[cid] + ip - 1;
                        let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                        let hit = {
                            let pairs = m.borrow();
                            match map_ic[site] {
                                Some((a, p))
                                    if a == addr
                                        && (p as usize) < pairs.len()
                                        && pairs[p as usize].0.eq_value(&idx) =>
                                {
                                    Some(pairs[p as usize].1.clone())
                                }
                                _ => None,
                            }
                        };
                        match hit {
                            Some(v) => stack.push(v),
                            None => match map_index_get(m, &idx) {
                                Ok(v) => {
                                    // Record the position only when it is cheap
                                    // to find: large maps are already O(1) via
                                    // their internal hash index, and an
                                    // unbounded scan here would regress them.
                                    let pos = m
                                        .borrow()
                                        .iter()
                                        .take(64)
                                        .position(|(k, _)| k.eq_value(&idx));
                                    map_ic[site] = pos.map(|p| (addr, p as u32));
                                    stack.push(v);
                                }
                                Err(m) => rterr!(chunks, cid, chunk, ip, m),
                            },
                        }
                    } else {
                        match get_index(&target, &idx) {
                            Ok(r) => stack.push(r),
                            Err(m) => rterr!(chunks, cid, chunk, ip, m),
                        }
                    }
                }
                Op::SetIndex => {
                    let val = stack.pop().unwrap_or(Value::Nil);
                    let idx = stack.pop().unwrap_or(Value::Nil);
                    let target = stack.pop().unwrap_or(Value::Nil);
                    if let Some(arr) = target.as_fast_array() {
                        if let Some(i) = idx.as_int() {
                            if let Err(m) = array_set_index(arr, i, val.clone()) {
                                rterr!(chunks, cid, chunk, ip, m);
                            }
                            stack.push(val);
                        } else {
                            rterr!(chunks, cid, chunk, ip, format!(
                                "array index must be an int, got {}",
                                idx.type_name()
                            ));
                        }
                    } else if let Some(m) = target.as_map_cell() {
                        let site = code_base[cid] + ip - 1;
                        let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                        let hit = {
                            let mut pairs = m.borrow_mut();
                            match map_ic[site] {
                                Some((a, p))
                                    if a == addr
                                        && (p as usize) < pairs.len()
                                        && pairs[p as usize].0.eq_value(&idx) =>
                                {
                                    pairs[p as usize].1 = val.clone();
                                    true
                                }
                                _ => false,
                            }
                        };
                        if !hit {
                            if mem_limit.is_some() {
                                let est = std::mem::size_of::<(Value, Value)>();
                                let g_vals: Vec<Value> = globals
                                    .values()
                                    .filter(|v| !v.is_nil() && v.as_builtin().is_none() && v.as_function().is_none())
                                    .cloned()
                                    .collect();
                                mem_check_with_roots(est, || {
                                    let mut r: Vec<&[Value]> = Vec::with_capacity(3 + closures.len());
                                    r.push(&stack);
                                    r.push(&locals);
                                    r.push(&g_vals);
                                    for c in closures.iter() {
                                        r.push(&c.captures);
                                    }
                                    r
                                })?;
                            }
                            map_index_set(m, idx.clone(), val.clone());
                            let pos = m
                                .borrow()
                                .iter()
                                .take(64)
                                .position(|(k, _)| k.eq_value(&idx));
                            map_ic[site] = pos.map(|p| (addr, p as u32));
                        }
                        stack.push(val);
                    } else {
                        rterr!(chunks, cid, chunk, ip, format!(
                            "cannot assign into {} value",
                            target.type_name()
                        ));
                    }
                }
                Op::IterLen => {
                    let it = stack.pop().unwrap_or(Value::Nil);
                    if let Some(arr) = it.as_fast_array() {
                        let n = arr.borrow().len() as i64;
                        stack.push(Value::Int(n));
                    } else if let Some((a, b)) = it.as_range() {
                        stack.push(Value::Int((b - a).max(0)));
                    } else if let Some(s) = it.as_str_ref() {
                        let n = if s.is_ascii() {
                            s.len() as i64
                        } else {
                            s.chars().count() as i64
                        };
                        stack.push(Value::Int(n));
                    } else if let Some(m) = it.as_map_cell() {
                        stack.push(Value::Int(map_iter_len(m)));
                    } else {
                        rterr!(chunks, cid, chunk, ip, format!("{} is not iterable", it.type_name()));
                    }
                }
                Op::IterGet => {
                    let idx = stack.pop().unwrap_or(Value::Nil);
                    let it = stack.pop().unwrap_or(Value::Nil);
                    let i = match idx.as_int() {
                        Some(i) => i,
                        None => return Err("internal: iteration index not int".into()),
                    };
                    if let Some(arr) = it.as_fast_array() {
                        let v = arr.borrow().get_opt(i as usize);
                        match v {
                            Some(v) => stack.push(v),
                            None => rterr!(chunks, cid, chunk, ip, "iteration index out of range".to_string()),
                        }
                    } else if let Some((a, _)) = it.as_range() {
                        stack.push(Value::Int(a + i));
                    } else if let Some(s) = it.as_str_ref() {
                        stack.push(char_at_value(s, i));
                    } else if let Some(m) = it.as_map_cell() {
                        // Iterating a map yields its keys in insertion order.
                        // Inlined (borrow + get + clone) because this runs once
                        // per element; only the miss path stays cold.
                        let pairs = m.borrow();
                        match pairs.get(i as usize) {
                            Some((k, _)) => stack.push(k.clone()),
                            None => {
                                drop(pairs);
                                rterr!(chunks, cid, chunk, ip, "iteration index out of range".to_string())
                            }
                        }
                    } else {
                        rterr!(chunks, cid, chunk, ip, format!("{} is not iterable", it.type_name()));
                    }
                }
                Op::Dup => {
                    let v = stack.last().cloned().unwrap_or(Value::Nil);
                    stack.push(v);
                }
                Op::Try(t) => {
                    handlers.push(Handler {
                        frames_len: frames.len(),
                        cid,
                        ip: t as usize,
                        base,
                        stack_len: stack.len(),
                        locals_len: locals.len(),
                    });
                }
                Op::EndTry => {
                    if handlers.pop().is_none() {
                        return Err("internal: EndTry without an active handler".into());
                    }
                }
                Op::Throw => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    let msg = match v.as_str_ref() {
                        Some(s) => s.to_string(),
                        None => v.display(),
                    };
                    rterr!(chunks, cid, chunk, ip, msg);
                }
                Op::UnpackArray(n) => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    let n = n as usize;
                    match unpack_fast_array(&v, n) {
                        Ok(elems) => {
                            for e in elems {
                                stack.push(e);
                            }
                        }
                        Err(m) => rterr!(chunks, cid, chunk, ip, m),
                    }
                }
                Op::UnpackMap(k) => {
                    let keyv = chunk.consts[k as usize].clone();
                    let keys_cell = match keyv.as_array() {
                        Some(c) => c,
                        None => return Err("internal: UnpackMap keys are not an array".into()),
                    };
                    let v = stack.pop().unwrap_or(Value::Nil);
                    let mut vals: Option<Vec<Value>> = None;
                    let mut err: Option<String> = None;
                    match v.as_map_cell() {
                        Some(m) => {
                            let keys = keys_cell.borrow().clone();
                            let mut got: Vec<Value> = Vec::with_capacity(keys.len());
                            let mut missing: Option<Value> = None;
                            for key in &keys {
                                match crate::value::map_get_cell(m, key) {
                                    Some(x) => got.push(x),
                                    None => {
                                        missing = Some(key.clone());
                                        break;
                                    }
                                }
                            }
                            match missing {
                                Some(key) => {
                                    err = Some(format!("key not found: {}", key.display()))
                                }
                                None => vals = Some(got),
                            }
                        }
                        None => {
                            err = Some(format!("cannot destructure {} as map", v.type_name()))
                        }
                    }
                    match err {
                        Some(m) => rterr!(chunks, cid, chunk, ip, m),
                        None => {
                            for x in vals.unwrap_or_default().into_iter().rev() {
                                stack.push(x);
                            }
                        }
                    }
                }
            }
        }
    }
}


// ---------------------------------------------------------------------------
// Fast internal dispatch engine (flat global slots + superinstructions + TCO)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum CmpKind {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Clone, Copy)]
enum BinKind {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy)]
struct FastExtra {
    a: u32,
    b: u32,
    c: u32,
    imm1: i64,
    imm2: i64,
    target: u32,
    cmp: CmpKind,
    bin: BinKind,
}

impl Default for FastExtra {
    fn default() -> Self {
        FastExtra {
            a: 0,
            b: 0,
            c: 0,
            imm1: 0,
            imm2: 0,
            target: 0,
            cmp: CmpKind::Eq,
            bin: BinKind::Add,
        }
    }
}

/// Compact 12-byte internal opcode (down from 32 bytes; 2.7x better I/D-cache density).
/// Rare multi-word superinstructions keep their descriptors in `FastChunk::extra`.
#[derive(Clone, Copy)]
enum FastOp {
    Const(u32),
    ConstI32(i32),
    Pop,
    True,
    False,
    Nil,
    GetGlobal(u32),
    SetGlobal(u32),
    GetLocal(u16),
    SetLocal(u16),
    IncGlobalInt(u32, i32),
    DecGlobalInt(u32, i32),
    IncLocalInt(u16, i32),
    DecLocalInt(u16, i32),
    AddGlobalToGlobal(u32, u32),
    AddLocalToLocal(u16, u16),
    GetGlobalConstBin(u32),
    GetLocalConstBin(u32),
    GetGlobalGetGlobalBin(u16, u16, BinKind),
    GetLocalGetLocalBin(u16, u16, BinKind),
    GetGlobalConstCmpJif(u32),
    GetGlobalConstCmpJit(u32),
    GetGlobalGetGlobalCmpJif(u32),
    GetLocalConstCmpJif(u32),
    GetLocalConstCmpJit(u32),
    GetLocalGetLocalCmpJif(u32),
    GetGlobalField(u32),
    GetLocalField(u32),
    AddLocalFieldInt(u32),
    GetGlobalIdxGet(u32, u32),
    GetLocalIdxGet(u16, u16),
    GetGlobalIdxConstEqJif(u32),
    GlobalModConstEqJif(u32),
    GlobalBitAndConstEqJif(u32),
    LocalBitAndConstEqJif(u32),
    GlobalMulAddConstSet(u32),
    GlobalBinConstSet(u32),
    LocalBinConstSet(u32),
    SetGlobalIdxConst(u32),
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Not,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    BitNot,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    Call(u8, u32),
    TailCall(u8, u32),
    Return,
    MakeArray(u16),
    MakeRange,
    GetIndex(u32),
    SetIndex(u32),
    IterLen,
    IterGet,
    Dup,
    MakeClosure(u32, u8),
    Try(u32),
    EndTry,
    Throw,
    UnpackArray(u16),
    UnpackMap(u32),
}

const _: () = assert!(std::mem::size_of::<FastOp>() <= 12);

struct FastChunk {
    code: Vec<FastOp>,
    lines: Vec<u32>,
    weights: Vec<u16>,
    extra: Vec<FastExtra>,
}

#[inline(always)]
fn eval_cmp_int(x: i64, y: i64, k: CmpKind) -> bool {
    match k {
        CmpKind::Lt => x < y,
        CmpKind::Le => x <= y,
        CmpKind::Gt => x > y,
        CmpKind::Ge => x >= y,
        CmpKind::Eq => x == y,
        CmpKind::Ne => x != y,
    }
}

#[inline(always)]
fn eval_cmp_vals(a: &Value, b: &Value, k: CmpKind) -> Result<bool, String> {
    match k {
        CmpKind::Eq => Ok(a.eq_value(b)),
        CmpKind::Ne => Ok(!a.eq_value(b)),
        CmpKind::Lt => compare_values(a, b).map(|o| o == Ordering::Less),
        CmpKind::Le => compare_values(a, b).map(|o| o != Ordering::Greater),
        CmpKind::Gt => compare_values(a, b).map(|o| o == Ordering::Greater),
        CmpKind::Ge => compare_values(a, b).map(|o| o != Ordering::Less),
    }
}

#[inline(always)]
fn eval_bin_int(x: i64, y: i64, k: BinKind) -> Result<i64, String> {
    match k {
        BinKind::Add => Ok(x.wrapping_add(y)),
        BinKind::Sub => Ok(x.wrapping_sub(y)),
        BinKind::Mul => Ok(x.wrapping_mul(y)),
        BinKind::Div => {
            if y == 0 {
                return Err("division by zero".to_string());
            }
            x.checked_div(y).ok_or_else(|| "division overflow".to_string())
        }
        BinKind::Mod => {
            if y == 0 {
                return Err("modulo by zero".to_string());
            }
            Ok(x.wrapping_rem(y))
        }
        BinKind::BitAnd => Ok(x & y),
        BinKind::BitOr => Ok(x | y),
        BinKind::BitXor => Ok(x ^ y),
        BinKind::Shl => Ok(x.wrapping_shl(y as u32)),
        BinKind::Shr => Ok(x.wrapping_shr(y as u32)),
    }
}

#[cold]
#[inline(never)]
fn eval_bin_vals(a: Value, b: Value, k: BinKind) -> Result<Value, String> {
    match k {
        BinKind::Add => add_values(a, b),
        BinKind::Sub => sub_values(a, b),
        BinKind::Mul => mul_values(a, b),
        BinKind::Div => div_values(a, b),
        BinKind::Mod => modulo_values(a, b),
        BinKind::BitAnd | BinKind::BitOr | BinKind::BitXor | BinKind::Shl | BinKind::Shr => {
            if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                return Ok(Value::Int(match k {
                    BinKind::BitAnd => x & y,
                    BinKind::BitOr => x | y,
                    BinKind::BitXor => x ^ y,
                    BinKind::Shl => x.wrapping_shl(y as u32),
                    _ => x.wrapping_shr(y as u32),
                }));
            }
            let sym = match k {
                BinKind::BitAnd => "&",
                BinKind::BitOr => "|",
                BinKind::BitXor => "^",
                BinKind::Shl => "<<",
                _ => ">>",
            };
            Err(format!(
                "cannot apply '{}' to {} and {}",
                sym,
                a.type_name(),
                b.type_name()
            ))
        }
    }
}

fn cmp_kind_of(op: Op) -> Option<CmpKind> {
    match op {
        Op::Lt => Some(CmpKind::Lt),
        Op::Le => Some(CmpKind::Le),
        Op::Gt => Some(CmpKind::Gt),
        Op::Ge => Some(CmpKind::Ge),
        Op::Eq => Some(CmpKind::Eq),
        Op::Ne => Some(CmpKind::Ne),
        _ => None,
    }
}

fn bin_kind_of(op: Op) -> Option<BinKind> {
    match op {
        Op::Add => Some(BinKind::Add),
        Op::Sub => Some(BinKind::Sub),
        Op::Mul => Some(BinKind::Mul),
        Op::Div => Some(BinKind::Div),
        Op::Mod => Some(BinKind::Mod),
        Op::BitAnd => Some(BinKind::BitAnd),
        Op::BitOr => Some(BinKind::BitOr),
        Op::BitXor => Some(BinKind::BitXor),
        Op::Shl => Some(BinKind::Shl),
        Op::Shr => Some(BinKind::Shr),
        _ => None,
    }
}

fn is_infallible_try_body_op(op: Op) -> bool {
    matches!(
        op,
        Op::Const(_)
            | Op::True
            | Op::False
            | Op::Nil
            | Op::Pop
            | Op::Dup
            | Op::GetLocal(_)
            | Op::SetLocal(_)
            | Op::Jump(_)
            | Op::JumpIfFalse(_)
            | Op::JumpIfTrue(_)
            | Op::Not
            | Op::Eq
            | Op::Ne
    )
}

/// Identify strictly non-throwing, single-entry/single-exit `Try`..`EndTry`
/// regions that can be elided safely in `compile_fast_chunks`.
fn compute_elided_tries(code: &[Op]) -> Vec<bool> {
    let n = code.len();
    let mut elided = vec![false; n];
    for try_ip in 0..n {
        let Op::Try(catch_ip) = code[try_ip] else {
            continue;
        };
        let catch_idx = catch_ip as usize;
        if catch_idx < try_ip + 3 || catch_idx > n {
            continue;
        }
        let end_ip = catch_idx - 2;
        if !matches!(code[end_ip], Op::EndTry) {
            continue;
        }
        if !matches!(code[end_ip + 1], Op::Jump(t) if t as usize >= catch_idx) {
            continue;
        }
        if !code[(try_ip + 1)..end_ip]
            .iter()
            .copied()
            .all(is_infallible_try_body_op)
        {
            continue;
        }
        let mut single_exit = true;
        for k in (try_ip + 1)..end_ip {
            match code[k] {
                Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                    let ti = t as usize;
                    if ti < try_ip + 1 || ti > end_ip {
                        single_exit = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !single_exit {
            continue;
        }
        let mut single_entry = true;
        for j in 0..n {
            if j > try_ip && j < end_ip {
                continue;
            }
            match code[j] {
                Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::Try(t) => {
                    let ti = t as usize;
                    if ti >= try_ip + 1 && ti <= end_ip {
                        single_entry = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if single_entry {
            elided[try_ip] = true;
            elided[end_ip] = true;
        }
    }
    elided
}

fn compile_fast_chunks(
    chunks: &[Chunk],
    existing_globals: &HashMap<String, Value>,
) -> (Vec<FastChunk>, Vec<String>, Vec<Value>, Vec<bool>, usize) {
    let mut gmap: HashMap<String, u32> = HashMap::new();
    let mut gnames: Vec<String> = Vec::new();
    let mut gvals: Vec<Value> = Vec::new();
    let mut gset: Vec<bool> = Vec::new();

    // First pass: collect every global name referenced by any chunk.
    for ch in chunks {
        for &op in &ch.code {
            let idx = match op {
                Op::GetGlobal(i) | Op::SetGlobal(i) => i,
                _ => continue,
            };
            if let Some(name) = ch.consts.get(idx as usize).and_then(|v| v.as_str_ref()) {
                if !gmap.contains_key(name) {
                    let slot = gnames.len() as u32;
                    gmap.insert(name.to_string(), slot);
                    gnames.push(name.to_string());
                    match existing_globals.get(name) {
                        Some(v) => {
                            gvals.push(v.clone());
                            gset.push(true);
                        }
                        None => {
                            gvals.push(Value::Nil);
                            gset.push(false);
                        }
                    }
                }
            }
        }
    }

    let mut ic_count: u32 = 0;
    let mut fast_chunks = Vec::with_capacity(chunks.len());

    for ch in chunks {
        let n = ch.code.len();
        let elided = compute_elided_tries(&ch.code);
        let mut targeted = vec![false; n + 1];
        for &op in &ch.code {
            match op {
                Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::Try(t) => {
                    let ti = t as usize;
                    if ti <= n {
                        targeted[ti] = true;
                    }
                }
                _ => {}
            }
        }
        let gslot_of = |ci: u32| -> Option<u32> {
            let name = ch.consts.get(ci as usize)?.as_str_ref()?;
            gmap.get(name).copied()
        };
        let int_of = |ci: u32| -> Option<i64> { ch.consts.get(ci as usize)?.as_int() };
        let is_str_const = |ci: u32| -> bool {
            ch.consts
                .get(ci as usize)
                .and_then(|v| v.as_str_ref())
                .is_some()
        };
        let no_targets = |from: usize, to: usize| -> bool {
            for k in from..=to {
                if targeted[k] {
                    return false;
                }
            }
            true
        };

        let mut code: Vec<FastOp> = Vec::with_capacity(n);
        let mut lines: Vec<u32> = Vec::with_capacity(n);
        let mut weights: Vec<u16> = Vec::with_capacity(n);
        let mut extra: Vec<FastExtra> = Vec::new();
        let mut ip_map: Vec<u32> = vec![0; n + 1];
        let mut fixups: Vec<(usize, u32)> = Vec::new();
        let mut i = 0usize;

        while i < n {
            ip_map[i] = code.len() as u32;
            if elided[i] {
                i += 1;
                continue;
            }
            let line = ch.lines.get(i).copied().unwrap_or(0);
            let op = ch.code[i];

            // 9-op pattern: GetLocal(ts); GetLocal(is); GetLocal(ts); GetLocal(is); GetIndex; Const(int); Add; SetIndex; Pop
            if i + 8 < n && no_targets(i + 1, i + 8) {
                if let (
                    Op::GetLocal(ts),
                    Op::GetLocal(is),
                    Op::GetLocal(ts2),
                    Op::GetLocal(is2),
                    Op::GetIndex,
                    Op::Const(kc),
                    Op::Add,
                    Op::SetIndex,
                    Op::Pop,
                ) = (
                    ch.code[i],
                    ch.code[i + 1],
                    ch.code[i + 2],
                    ch.code[i + 3],
                    ch.code[i + 4],
                    ch.code[i + 5],
                    ch.code[i + 6],
                    ch.code[i + 7],
                    ch.code[i + 8],
                ) {
                    if ts == ts2 && is == is2 {
                        if let Some(imm) = int_of(kc) {
                            let site = ic_count;
                            ic_count += 1;
                            let ex = extra.len() as u32; extra.push(FastExtra { a: ts as u32, b: is as u32, c: site, imm1: imm, ..Default::default() }); code.push(FastOp::AddLocalFieldInt(ex));
                            lines.push(ch.lines.get(i + 7).copied().unwrap_or(line));
                            weights.push(9);
                            for k in 1..9 {
                                ip_map[i + k] = code.len() as u32;
                            }
                            i += 9;
                            continue;
                        }
                    }
                }
            }

            // 6-op pattern: GetGlobal(ga); GetGlobal(gi); GetIndex; Const(int); Eq; JumpIfFalse(t)
            if i + 5 < n && no_targets(i + 1, i + 5) {
                match (
                    ch.code[i],
                    ch.code[i + 1],
                    ch.code[i + 2],
                    ch.code[i + 3],
                    ch.code[i + 4],
                    ch.code[i + 5],
                ) {
                    (
                        Op::GetGlobal(ga),
                        Op::GetGlobal(gi),
                        Op::GetIndex,
                        Op::Const(kc),
                        Op::Eq,
                        Op::JumpIfFalse(t),
                    ) => {
                        if let (Some(a), Some(idx), Some(imm)) =
                            (gslot_of(ga), gslot_of(gi), int_of(kc))
                        {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a, b: idx, imm1: imm, target: t, ..Default::default() }); code.push(FastOp::GetGlobalIdxConstEqJif(ex));
                            lines.push(line);
                            weights.push(6);
                            i += 6;
                            continue;
                        }
                    }
                    (
                        Op::GetGlobal(gs),
                        Op::Const(km),
                        Op::Mod,
                        Op::Const(ke),
                        Op::Eq,
                        Op::JumpIfFalse(t),
                    ) => {
                        if let (Some(a), Some(modv), Some(eqv)) =
                            (gslot_of(gs), int_of(km), int_of(ke))
                        {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a, imm1: modv, imm2: eqv, target: t, ..Default::default() }); code.push(FastOp::GlobalModConstEqJif(ex));
                            lines.push(line);
                            weights.push(6);
                            i += 6;
                            continue;
                        }
                    }
                    (
                        Op::GetGlobal(gs),
                        Op::Const(km),
                        Op::BitAnd,
                        Op::Const(ke),
                        Op::Eq,
                        Op::JumpIfFalse(t),
                    ) => {
                        if let (Some(a), Some(mask), Some(eqv)) =
                            (gslot_of(gs), int_of(km), int_of(ke))
                        {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a, imm1: mask, imm2: eqv, target: t, ..Default::default() }); code.push(FastOp::GlobalBitAndConstEqJif(ex));
                            lines.push(line);
                            weights.push(6);
                            i += 6;
                            continue;
                        }
                    }
                    (
                        Op::GetLocal(ls),
                        Op::Const(km),
                        Op::BitAnd,
                        Op::Const(ke),
                        Op::Eq,
                        Op::JumpIfFalse(t),
                    ) => {
                        if let (Some(mask), Some(eqv)) = (int_of(km), int_of(ke)) {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a: ls as u32, imm1: mask, imm2: eqv, target: t, ..Default::default() }); code.push(FastOp::LocalBitAndConstEqJif(ex));
                            lines.push(line);
                            weights.push(6);
                            i += 6;
                            continue;
                        }
                    }
                    (
                        Op::GetGlobal(src),
                        Op::Const(km),
                        Op::Mul,
                        Op::Const(ka),
                        Op::Add,
                        Op::SetGlobal(dst),
                    ) => {
                        if let (Some(d), Some(s), Some(mv), Some(av)) =
                            (gslot_of(dst), gslot_of(src), int_of(km), int_of(ka))
                        {
                            let ex = extra.len() as u32; extra.push(FastExtra { a: d, b: s, imm1: mv, imm2: av, ..Default::default() }); code.push(FastOp::GlobalMulAddConstSet(ex));
                            lines.push(line);
                            weights.push(6);
                            i += 6;
                            continue;
                        }
                    }
                    _ => {}
                }
            }

            // 5-op pattern: GetGlobal(ga); GetGlobal(gi); Const(int); SetIndex; Pop
            if i + 4 < n && no_targets(i + 1, i + 4) {
                if let (
                    Op::GetGlobal(ga),
                    Op::GetGlobal(gi),
                    Op::Const(kc),
                    Op::SetIndex,
                    Op::Pop,
                ) = (
                    ch.code[i],
                    ch.code[i + 1],
                    ch.code[i + 2],
                    ch.code[i + 3],
                    ch.code[i + 4],
                ) {
                    if let (Some(a), Some(idx), Some(imm)) =
                        (gslot_of(ga), gslot_of(gi), int_of(kc))
                    {
                        let ex = extra.len() as u32; extra.push(FastExtra { a, b: idx, imm1: imm, ..Default::default() }); code.push(FastOp::SetGlobalIdxConst(ex));
                        lines.push(ch.lines.get(i + 3).copied().unwrap_or(line));
                        weights.push(5);
                        i += 5;
                        continue;
                    }
                }
            }

            // 4-op patterns
            if i + 3 < n && no_targets(i + 1, i + 3) {
                match (ch.code[i], ch.code[i + 1], ch.code[i + 2], ch.code[i + 3]) {
                    (Op::GetGlobal(g1), Op::Const(kc), Op::Add, Op::SetGlobal(g2))
                        if gslot_of(g1) == gslot_of(g2) =>
                    {
                        if let (Some(gs), Some(imm)) = (gslot_of(g1), int_of(kc).and_then(|v| i32::try_from(v).ok())) {
                            code.push(FastOp::IncGlobalInt(gs, imm));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetGlobal(g1), Op::Const(kc), Op::Sub, Op::SetGlobal(g2))
                        if gslot_of(g1) == gslot_of(g2) =>
                    {
                        if let (Some(gs), Some(imm)) = (gslot_of(g1), int_of(kc).and_then(|v| i32::try_from(v).ok())) {
                            code.push(FastOp::DecGlobalInt(gs, imm));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetGlobal(g1), Op::GetGlobal(g2), Op::Add, Op::SetGlobal(g3))
                        if gslot_of(g1) == gslot_of(g3) =>
                    {
                        if let (Some(dst), Some(src)) = (gslot_of(g1), gslot_of(g2)) {
                            code.push(FastOp::AddGlobalToGlobal(dst, src));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::Const(kc), Op::Add, Op::SetLocal(l2)) if l1 == l2 => {
                        if let Some(imm) = int_of(kc).and_then(|v| i32::try_from(v).ok()) {
                            code.push(FastOp::IncLocalInt(l1, imm));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::Const(kc), Op::Sub, Op::SetLocal(l2)) if l1 == l2 => {
                        if let Some(imm) = int_of(kc).and_then(|v| i32::try_from(v).ok()) {
                            code.push(FastOp::DecLocalInt(l1, imm));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::GetLocal(l2), Op::Add, Op::SetLocal(l3)) if l1 == l3 => {
                        code.push(FastOp::AddLocalToLocal(l1, l2));
                        lines.push(line);
                        weights.push(4);
                        i += 4;
                        continue;
                    }
                    (Op::GetGlobal(g1), Op::Const(kc), cop, Op::JumpIfFalse(t)) => {
                        if let (Some(gs), Some(imm), Some(ck)) =
                            (gslot_of(g1), int_of(kc), cmp_kind_of(cop))
                        {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a: gs, imm1: imm, cmp: ck, target: t, ..Default::default() }); code.push(FastOp::GetGlobalConstCmpJif(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetGlobal(g1), Op::Const(kc), cop, Op::JumpIfTrue(t)) => {
                        if let (Some(gs), Some(imm), Some(ck)) =
                            (gslot_of(g1), int_of(kc), cmp_kind_of(cop))
                        {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a: gs, imm1: imm, cmp: ck, target: t, ..Default::default() }); code.push(FastOp::GetGlobalConstCmpJit(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetGlobal(g1), Op::GetGlobal(g2), cop, Op::JumpIfFalse(t)) => {
                        if let (Some(a), Some(b), Some(ck)) =
                            (gslot_of(g1), gslot_of(g2), cmp_kind_of(cop))
                        {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a, b, cmp: ck, target: t, ..Default::default() }); code.push(FastOp::GetGlobalGetGlobalCmpJif(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::Const(kc), cop, Op::JumpIfFalse(t)) => {
                        if let (Some(imm), Some(ck)) = (int_of(kc), cmp_kind_of(cop)) {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a: l1 as u32, imm1: imm, cmp: ck, target: t, ..Default::default() }); code.push(FastOp::GetLocalConstCmpJif(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::Const(kc), cop, Op::JumpIfTrue(t)) => {
                        if let (Some(imm), Some(ck)) = (int_of(kc), cmp_kind_of(cop)) {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a: l1 as u32, imm1: imm, cmp: ck, target: t, ..Default::default() }); code.push(FastOp::GetLocalConstCmpJit(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::GetLocal(l2), cop, Op::JumpIfFalse(t)) => {
                        if let Some(ck) = cmp_kind_of(cop) {
                            fixups.push((code.len(), t));
                            let ex = extra.len() as u32; extra.push(FastExtra { a: l1 as u32, b: l2 as u32, cmp: ck, target: t, ..Default::default() }); code.push(FastOp::GetLocalGetLocalCmpJif(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetGlobal(src), Op::Const(kc), bop, Op::SetGlobal(dst)) => {
                        if let (Some(d), Some(s), Some(imm), Some(bk)) =
                            (gslot_of(dst), gslot_of(src), int_of(kc), bin_kind_of(bop))
                        {
                            let ex = extra.len() as u32; extra.push(FastExtra { a: d, b: s, imm1: imm, bin: bk, ..Default::default() }); code.push(FastOp::GlobalBinConstSet(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    (Op::GetLocal(src), Op::Const(kc), bop, Op::SetLocal(dst)) => {
                        if let (Some(imm), Some(bk)) = (int_of(kc), bin_kind_of(bop)) {
                            let ex = extra.len() as u32; extra.push(FastExtra { a: dst as u32, b: src as u32, imm1: imm, bin: bk, ..Default::default() }); code.push(FastOp::LocalBinConstSet(ex));
                            lines.push(line);
                            weights.push(4);
                            i += 4;
                            continue;
                        }
                    }
                    _ => {}
                }
            }

            // 3-op patterns
            if i + 2 < n && no_targets(i + 1, i + 2) {
                match (ch.code[i], ch.code[i + 1], ch.code[i + 2]) {
                    (Op::GetGlobal(g1), Op::Const(kc), Op::GetIndex) if is_str_const(kc) => {
                        if let Some(gs) = gslot_of(g1) {
                            let site = ic_count;
                            ic_count += 1;
                            let ex = extra.len() as u32; extra.push(FastExtra { a: gs, b: kc, c: site, ..Default::default() }); code.push(FastOp::GetGlobalField(ex));
                            lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                            weights.push(3);
                            i += 3;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::Const(kc), Op::GetIndex) if is_str_const(kc) => {
                        let site = ic_count;
                        ic_count += 1;
                        let ex = extra.len() as u32; extra.push(FastExtra { a: l1 as u32, b: kc, c: site, ..Default::default() }); code.push(FastOp::GetLocalField(ex));
                        lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                        weights.push(3);
                        i += 3;
                        continue;
                    }
                    (Op::GetGlobal(ga), Op::GetGlobal(gi), Op::GetIndex) => {
                        if let (Some(a), Some(idx)) = (gslot_of(ga), gslot_of(gi)) {
                            code.push(FastOp::GetGlobalIdxGet(a, idx));
                            lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                            weights.push(3);
                            i += 3;
                            continue;
                        }
                    }
                    (Op::GetLocal(la), Op::GetLocal(li), Op::GetIndex) => {
                        code.push(FastOp::GetLocalIdxGet(la, li));
                        lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                        weights.push(3);
                        i += 3;
                        continue;
                    }
                    (Op::GetGlobal(g1), Op::Const(kc), bop) => {
                        if let (Some(gs), Some(imm), Some(bk)) =
                            (gslot_of(g1), int_of(kc), bin_kind_of(bop))
                        {
                            let ex = extra.len() as u32; extra.push(FastExtra { a: gs, imm1: imm, bin: bk, ..Default::default() }); code.push(FastOp::GetGlobalConstBin(ex));
                            lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                            weights.push(3);
                            i += 3;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::Const(kc), bop) => {
                        if let (Some(imm), Some(bk)) = (int_of(kc), bin_kind_of(bop)) {
                            let ex = extra.len() as u32; extra.push(FastExtra { a: l1 as u32, imm1: imm, bin: bk, ..Default::default() }); code.push(FastOp::GetLocalConstBin(ex));
                            lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                            weights.push(3);
                            i += 3;
                            continue;
                        }
                    }
                    (Op::GetGlobal(g1), Op::GetGlobal(g2), bop) => {
                        if let (Some(a), Some(b), Some(bk)) =
                            (gslot_of(g1).and_then(|v| u16::try_from(v).ok()), gslot_of(g2).and_then(|v| u16::try_from(v).ok()), bin_kind_of(bop))
                        {
                            code.push(FastOp::GetGlobalGetGlobalBin(a, b, bk));
                            lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                            weights.push(3);
                            i += 3;
                            continue;
                        }
                    }
                    (Op::GetLocal(l1), Op::GetLocal(l2), bop) => {
                        if let Some(bk) = bin_kind_of(bop) {
                            code.push(FastOp::GetLocalGetLocalBin(l1, l2, bk));
                            lines.push(ch.lines.get(i + 2).copied().unwrap_or(line));
                            weights.push(3);
                            i += 3;
                            continue;
                        }
                    }
                    _ => {}
                }
            }

            // 2-op pattern: TailCall (Call followed immediately by Return)
            if i + 1 < n && !targeted[i + 1] {
                if let (Op::Call(argc), Op::Return) = (op, ch.code[i + 1]) {
                    let site = ic_count;
                    ic_count += 1;
                    code.push(FastOp::TailCall(argc, site));
                    lines.push(line);
                    weights.push(1);
                    // Fallback Return immediately after TailCall (used when callee
                    // is a builtin or when an exception handler belongs to this frame).
                    code.push(FastOp::Return);
                    lines.push(ch.lines.get(i + 1).copied().unwrap_or(line));
                    weights.push(1);
                    ip_map[i + 1] = code.len() as u32 - 1;
                    i += 2;
                    continue;
                }
            }

            // Single instruction translation
            let fop = match op {
                Op::Const(k) => match ch.consts.get(k as usize).and_then(|v| v.as_int()).and_then(|v| i32::try_from(v).ok()) {
                    Some(imm) => FastOp::ConstI32(imm),
                    None => FastOp::Const(k),
                },
                Op::Pop => FastOp::Pop,
                Op::True => FastOp::True,
                Op::False => FastOp::False,
                Op::Nil => FastOp::Nil,
                Op::GetGlobal(k) => FastOp::GetGlobal(gslot_of(k).unwrap_or(0)),
                Op::SetGlobal(k) => FastOp::SetGlobal(gslot_of(k).unwrap_or(0)),
                Op::GetLocal(s) => FastOp::GetLocal(s),
                Op::SetLocal(s) => FastOp::SetLocal(s),
                Op::Add => FastOp::Add,
                Op::Sub => FastOp::Sub,
                Op::Mul => FastOp::Mul,
                Op::Div => FastOp::Div,
                Op::Mod => FastOp::Mod,
                Op::Neg => FastOp::Neg,
                Op::Not => FastOp::Not,
                Op::BitAnd => FastOp::BitAnd,
                Op::BitOr => FastOp::BitOr,
                Op::BitXor => FastOp::BitXor,
                Op::Shl => FastOp::Shl,
                Op::Shr => FastOp::Shr,
                Op::BitNot => FastOp::BitNot,
                Op::Eq => FastOp::Eq,
                Op::Ne => FastOp::Ne,
                Op::Lt => FastOp::Lt,
                Op::Le => FastOp::Le,
                Op::Gt => FastOp::Gt,
                Op::Ge => FastOp::Ge,
                Op::Jump(t) => {
                    fixups.push((code.len(), t));
                    FastOp::Jump(t)
                }
                Op::JumpIfFalse(t) => {
                    fixups.push((code.len(), t));
                    FastOp::JumpIfFalse(t)
                }
                Op::JumpIfTrue(t) => {
                    fixups.push((code.len(), t));
                    FastOp::JumpIfTrue(t)
                }
                Op::Call(argc) => {
                    let site = ic_count;
                    ic_count += 1;
                    FastOp::Call(argc, site)
                }
                Op::Return => FastOp::Return,
                Op::MakeArray(m) => FastOp::MakeArray(m),
                Op::MakeRange => FastOp::MakeRange,
                Op::GetIndex => {
                    let site = ic_count;
                    ic_count += 1;
                    FastOp::GetIndex(site)
                }
                Op::SetIndex => {
                    let site = ic_count;
                    ic_count += 1;
                    FastOp::SetIndex(site)
                }
                Op::IterLen => FastOp::IterLen,
                Op::IterGet => FastOp::IterGet,
                Op::Dup => FastOp::Dup,
                Op::MakeClosure(rel, ncap) => FastOp::MakeClosure(rel, ncap),
                Op::Try(t) => {
                    fixups.push((code.len(), t));
                    FastOp::Try(t)
                }
                Op::EndTry => FastOp::EndTry,
                Op::Throw => FastOp::Throw,
                Op::UnpackArray(m) => FastOp::UnpackArray(m),
                Op::UnpackMap(k) => FastOp::UnpackMap(k),
            };
            code.push(fop);
            lines.push(line);
            weights.push(1);
            i += 1;
        }
        ip_map[n] = code.len() as u32;

        // Patch all jump / try targets to the fused instruction indices.
        for (fi, old_t) in fixups {
            let nt = ip_map.get(old_t as usize).copied().unwrap_or(code.len() as u32);
            match &mut code[fi] {
                FastOp::Jump(t)
                | FastOp::JumpIfFalse(t)
                | FastOp::JumpIfTrue(t)
                | FastOp::Try(t) => *t = nt,
                FastOp::GetGlobalConstCmpJif(ex)
                | FastOp::GetGlobalConstCmpJit(ex)
                | FastOp::GetGlobalGetGlobalCmpJif(ex)
                | FastOp::GetLocalConstCmpJif(ex)
                | FastOp::GetLocalConstCmpJit(ex)
                | FastOp::GetLocalGetLocalCmpJif(ex)
                | FastOp::GetGlobalIdxConstEqJif(ex)
                | FastOp::GlobalModConstEqJif(ex)
                | FastOp::GlobalBitAndConstEqJif(ex)
                | FastOp::LocalBitAndConstEqJif(ex) => extra[*ex as usize].target = nt,
                _ => {}
            }
        }

        fast_chunks.push(FastChunk {
            code,
            lines,
            weights,
            extra,
        });
    }

    (fast_chunks, gnames, gvals, gset, ic_count as usize)
}

fn sync_globals_back(
    globals: &mut HashMap<String, Value>,
    gnames: &[String],
    gvals: Vec<Value>,
    gset: &[bool],
) {
    for (i, v) in gvals.into_iter().enumerate() {
        if gset[i] {
            if let Some(slot) = globals.get_mut(&gnames[i]) {
                *slot = v;
            } else {
                globals.insert(gnames[i].clone(), v);
            }
        }
    }
}

impl VM {
    fn execute_fast<const LIM: bool>(
        &mut self,
        entry: usize,
        ops: &mut u64,
    ) -> Result<(), String> {
        let op_limit = self.op_limit;
        let deadline = self.deadline;
        let mem_limit = self.mem_limit;
        let interrupt_flag = self.interrupt.clone();
        let started = Instant::now();

        let (fast_chunks, gnames, mut gvals, mut gset, ic_count) =
            compile_fast_chunks(&self.chunks, &self.globals);

        let chunks = &self.chunks;
        let globals = &mut self.globals;
        let closures = &mut self.closures;
        let output_capture = &self.output_capture;
        let bits_base = crate::builtins::bits_first_id();

        let mut frames: Vec<FastFrame> = Vec::with_capacity(64);
        let mut stack: Vec<Value> = Vec::with_capacity(256);
        let mut locals: Vec<Value> = Vec::with_capacity(256);
        let mut handlers: Vec<FastHandler> = Vec::new();
        let mut map_ic: Vec<Option<(usize, u32)>> = vec![None; ic_count];
        let mut call_ic: Vec<Option<CallIc>> = vec![None; ic_count];

        let mut cid = entry;
        let mut ip: usize = 0;
        let mut base: usize = 0;
        let mut chunk = &chunks[cid];
        let mut fchunk = &fast_chunks[cid];

        locals.resize(chunk.nlocals as usize, Value::Nil);

        macro_rules! frterr {
            ($line:expr, $msg:expr) => {{
                let msg: String = $msg;
                if mem_cap_exceeded() {
                    sync_globals_back(globals, &gnames, gvals, &gset);
                    return Err(msg);
                }
                if let Some(h) = handlers.pop() {
                    stack.truncate(h.stack_len as usize);
                    locals.truncate(h.locals_len as usize);
                    frames.truncate(h.frames_len as usize);
                    cid = h.cid as usize;
                    ip = h.ip as usize;
                    base = h.base as usize;
                    chunk = &chunks[cid];
                    fchunk = &fast_chunks[cid];
                    stack.push(Value::Str(Rc::new(msg)));
                    continue;
                }
                let name = chunks[cid].name.clone();
                sync_globals_back(globals, &gnames, gvals, &gset);
                return cold_runtime_error(&name, $line, msg);
            }};
        }

        macro_rules! fast_mem_check {
            ($bytes:expr) => {{
                if LIM && mem_limit.is_some() {
                    let est = $bytes;
                    if let Err(e) = mem_check_with_roots(est, || {
                        let mut r: Vec<&[Value]> = Vec::with_capacity(3 + closures.len());
                        r.push(&stack);
                        r.push(&locals);
                        r.push(&gvals);
                        for c in closures.iter() {
                            r.push(&c.captures);
                        }
                        r
                    }) {
                        break Err(e);
                    }
                }
            }};
        }

        let res: Result<(), String> = loop {
            if ip >= fchunk.code.len() {
                locals.truncate(base);
                match frames.pop() {
                    Some(f) => {
                        cid = f.chunk as usize;
                        ip = f.ip as usize;
                        base = f.base as usize;
                        chunk = &chunks[cid];
                        fchunk = &fast_chunks[cid];
                        if !handlers.is_empty() {
                            while handlers
                                .last()
                                .map_or(false, |h| h.frames_len as usize > frames.len())
                            {
                                handlers.pop();
                            }
                        }
                        stack.push(Value::Nil);
                        continue;
                    }
                    None => break Ok(()),
                }
            }
            let op = fchunk.code[ip];
            let line = fchunk.lines[ip];
            if LIM {
                let prev = *ops;
                let w = fchunk.weights[ip] as u64;
                let next = prev + w;
                *ops = next;
                if let Some(limit) = op_limit {
                    if next >= limit {
                        sync_globals_back(globals, &gnames, gvals, &gset);
                        return Err(format!("operation limit exceeded ({} ops)", limit));
                    }
                }
                if (prev >> 10) != (next >> 10) {
                    if let Some(dl) = deadline {
                        if Instant::now() >= dl {
                            sync_globals_back(globals, &gnames, gvals, &gset);
                            return Err(format!(
                                "time limit exceeded ({} ms)",
                                started.elapsed().as_millis()
                            ));
                        }
                    }
                    if let Some(flag) = &interrupt_flag {
                        if flag.load(AtomicOrdering::SeqCst) {
                            sync_globals_back(globals, &gnames, gvals, &gset);
                            return Err("interrupted".to_string());
                        }
                    }
                }
            } else {
                *ops += fchunk.weights[ip] as u64;
            }
            ip += 1;

            match op {
                FastOp::Const(i) => stack.push(chunk.consts[i as usize].clone()),
                FastOp::ConstI32(imm) => stack.push(Value::Int(imm as i64)),
                FastOp::Pop => {
                    stack.pop();
                }
                FastOp::True => stack.push(Value::Bool(true)),
                FastOp::False => stack.push(Value::Bool(false)),
                FastOp::Nil => stack.push(Value::Nil),
                FastOp::GetGlobal(gs) => {
                    let s = gs as usize;
                    if gset[s] {
                        stack.push(gvals[s].clone());
                    } else {
                        let name = &gnames[s];
                        let msg = undefined_var_msg(name, globals);
                        frterr!(line, msg);
                    }
                }
                FastOp::SetGlobal(gs) => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    let s = gs as usize;
                    gvals[s] = v;
                    gset[s] = true;
                }
                FastOp::GetLocal(s) => stack.push(locals[base + s as usize].clone()),
                FastOp::SetLocal(s) => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    locals[base + s as usize] = v;
                }
                FastOp::IncGlobalInt(gs, imm) => {
                    let imm = imm as i64;
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    if let Some(x) = gvals[s].as_int() {
                        gvals[s] = Value::Int(x.wrapping_add(imm));
                    } else {
                        let a = std::mem::replace(&mut gvals[s], Value::Nil);
                        match add_values(a, Value::Int(imm)) {
                            Ok(r) => gvals[s] = r,
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::DecGlobalInt(gs, imm) => {
                    let imm = imm as i64;
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    if let Some(x) = gvals[s].as_int() {
                        gvals[s] = Value::Int(x.wrapping_sub(imm));
                    } else {
                        let a = std::mem::replace(&mut gvals[s], Value::Nil);
                        match sub_values(a, Value::Int(imm)) {
                            Ok(r) => gvals[s] = r,
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::IncLocalInt(ls, imm) => {
                    let imm = imm as i64;
                    let idx = base + ls as usize;
                    if let Some(x) = locals[idx].as_int() {
                        locals[idx] = Value::Int(x.wrapping_add(imm));
                    } else {
                        let a = std::mem::replace(&mut locals[idx], Value::Nil);
                        match add_values(a, Value::Int(imm)) {
                            Ok(r) => locals[idx] = r,
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::DecLocalInt(ls, imm) => {
                    let imm = imm as i64;
                    let idx = base + ls as usize;
                    if let Some(x) = locals[idx].as_int() {
                        locals[idx] = Value::Int(x.wrapping_sub(imm));
                    } else {
                        let a = std::mem::replace(&mut locals[idx], Value::Nil);
                        match sub_values(a, Value::Int(imm)) {
                            Ok(r) => locals[idx] = r,
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::AddGlobalToGlobal(gd, gs) => {
                    let (d, s) = (gd as usize, gs as usize);
                    if !gset[d] {
                        let msg = undefined_var_msg(&gnames[d], globals);
                        frterr!(line, msg);
                    }
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    if let (Some(x), Some(y)) = (gvals[d].as_int(), gvals[s].as_int()) {
                        gvals[d] = Value::Int(x.wrapping_add(y));
                    } else {
                        let est = add_alloc_estimate(&gvals[d], &gvals[s]);
                        if est > 0 {
                            fast_mem_check!(est);
                        }
                        let b = gvals[s].clone();
                        let a = std::mem::replace(&mut gvals[d], Value::Nil);
                        match add_values(a, b) {
                            Ok(r) => gvals[d] = r,
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::AddLocalToLocal(ld, ls) => {
                    let (d, s) = (base + ld as usize, base + ls as usize);
                    if let (Some(x), Some(y)) = (locals[d].as_int(), locals[s].as_int()) {
                        locals[d] = Value::Int(x.wrapping_add(y));
                    } else {
                        let est = add_alloc_estimate(&locals[d], &locals[s]);
                        if est > 0 {
                            fast_mem_check!(est);
                        }
                        let b = locals[s].clone();
                        let a = std::mem::replace(&mut locals[d], Value::Nil);
                        match add_values(a, b) {
                            Ok(r) => locals[d] = r,
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetGlobalConstBin(ex) => {
                    let FastExtra { a: gs, imm1: imm, bin: bk, .. } = fchunk.extra[ex as usize];
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    if let Some(x) = gvals[s].as_int() {
                        match eval_bin_int(x, imm, bk) {
                            Ok(r) => stack.push(Value::Int(r)),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match eval_bin_vals(gvals[s].clone(), Value::Int(imm), bk) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetLocalConstBin(ex) => {
                    let FastExtra { a: ls, imm1: imm, bin: bk, .. } = fchunk.extra[ex as usize];
                    let v = &locals[base + ls as usize];
                    if let Some(x) = v.as_int() {
                        match eval_bin_int(x, imm, bk) {
                            Ok(r) => stack.push(Value::Int(r)),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match eval_bin_vals(v.clone(), Value::Int(imm), bk) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetGlobalGetGlobalBin(g1, g2, bk) => {
                    let (a, b) = (g1 as usize, g2 as usize);
                    if !gset[a] {
                        let msg = undefined_var_msg(&gnames[a], globals);
                        frterr!(line, msg);
                    }
                    if !gset[b] {
                        let msg = undefined_var_msg(&gnames[b], globals);
                        frterr!(line, msg);
                    }
                    if let (Some(x), Some(y)) = (gvals[a].as_int(), gvals[b].as_int()) {
                        match eval_bin_int(x, y, bk) {
                            Ok(r) => stack.push(Value::Int(r)),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match eval_bin_vals(gvals[a].clone(), gvals[b].clone(), bk) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetLocalGetLocalBin(l1, l2, bk) => {
                    let a = &locals[base + l1 as usize];
                    let b = &locals[base + l2 as usize];
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        match eval_bin_int(x, y, bk) {
                            Ok(r) => stack.push(Value::Int(r)),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match eval_bin_vals(a.clone(), b.clone(), bk) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetGlobalConstCmpJif(ex) => {
                    let FastExtra { a: gs, imm1: imm, cmp: ck, target, .. } = fchunk.extra[ex as usize];
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    let cond = if let Some(x) = gvals[s].as_int() {
                        eval_cmp_int(x, imm, ck)
                    } else {
                        match eval_cmp_vals(&gvals[s], &Value::Int(imm), ck) {
                            Ok(b) => b,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if !cond {
                        ip = target as usize;
                    }
                }
                FastOp::GetGlobalConstCmpJit(ex) => {
                    let FastExtra { a: gs, imm1: imm, cmp: ck, target, .. } = fchunk.extra[ex as usize];
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    let cond = if let Some(x) = gvals[s].as_int() {
                        eval_cmp_int(x, imm, ck)
                    } else {
                        match eval_cmp_vals(&gvals[s], &Value::Int(imm), ck) {
                            Ok(b) => b,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if cond {
                        ip = target as usize;
                    }
                }
                FastOp::GetGlobalGetGlobalCmpJif(ex) => {
                    let FastExtra { a: g1, b: g2, cmp: ck, target, .. } = fchunk.extra[ex as usize];
                    let (a, b) = (g1 as usize, g2 as usize);
                    if !gset[a] {
                        let msg = undefined_var_msg(&gnames[a], globals);
                        frterr!(line, msg);
                    }
                    if !gset[b] {
                        let msg = undefined_var_msg(&gnames[b], globals);
                        frterr!(line, msg);
                    }
                    let cond = if let (Some(x), Some(y)) = (gvals[a].as_int(), gvals[b].as_int()) {
                        eval_cmp_int(x, y, ck)
                    } else {
                        match eval_cmp_vals(&gvals[a], &gvals[b], ck) {
                            Ok(b) => b,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if !cond {
                        ip = target as usize;
                    }
                }
                FastOp::GetLocalConstCmpJif(ex) => {
                    let FastExtra { a: ls, imm1: imm, cmp: ck, target, .. } = fchunk.extra[ex as usize];
                    let v = &locals[base + ls as usize];
                    let cond = if let Some(x) = v.as_int() {
                        eval_cmp_int(x, imm, ck)
                    } else {
                        match eval_cmp_vals(v, &Value::Int(imm), ck) {
                            Ok(b) => b,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if !cond {
                        ip = target as usize;
                    }
                }
                FastOp::GetLocalConstCmpJit(ex) => {
                    let FastExtra { a: ls, imm1: imm, cmp: ck, target, .. } = fchunk.extra[ex as usize];
                    let v = &locals[base + ls as usize];
                    let cond = if let Some(x) = v.as_int() {
                        eval_cmp_int(x, imm, ck)
                    } else {
                        match eval_cmp_vals(v, &Value::Int(imm), ck) {
                            Ok(b) => b,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if cond {
                        ip = target as usize;
                    }
                }
                FastOp::GetLocalGetLocalCmpJif(ex) => {
                    let FastExtra { a: l1, b: l2, cmp: ck, target, .. } = fchunk.extra[ex as usize];
                    let a = &locals[base + l1 as usize];
                    let b = &locals[base + l2 as usize];
                    let cond = if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        eval_cmp_int(x, y, ck)
                    } else {
                        match eval_cmp_vals(a, b, ck) {
                            Ok(b) => b,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if !cond {
                        ip = target as usize;
                    }
                }
                FastOp::GetGlobalField(ex) => {
                    let FastExtra { a: gs, b: kc, c: site, .. } = fchunk.extra[ex as usize];
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    let target = &gvals[s];
                    let key = &chunk.consts[kc as usize];
                    if let Some(m) = target.as_map_cell() {
                        let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                        let hit = {
                            let pairs = m.borrow();
                            match map_ic[site as usize] {
                                Some((a, p))
                                    if a == addr
                                        && (p as usize) < pairs.len()
                                        && pairs[p as usize].0.eq_value(key) =>
                                {
                                    Some(pairs[p as usize].1.clone())
                                }
                                _ => None,
                            }
                        };
                        match hit {
                            Some(v) => stack.push(v),
                            None => match map_index_get(m, key) {
                                Ok(v) => {
                                    let pos = m
                                        .borrow()
                                        .iter()
                                        .take(64)
                                        .position(|(k, _)| k.eq_value(key));
                                    map_ic[site as usize] = pos.map(|p| (addr, p as u32));
                                    stack.push(v);
                                }
                                Err(m) => frterr!(line, m),
                            },
                        }
                    } else {
                        match get_index(target, key) {
                            Ok(v) => stack.push(v),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetLocalField(ex) => {
                    let FastExtra { a: ls, b: kc, c: site, .. } = fchunk.extra[ex as usize];
                    let target = &locals[base + ls as usize];
                    let key = &chunk.consts[kc as usize];
                    if let Some(m) = target.as_map_cell() {
                        let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                        let hit = {
                            let pairs = m.borrow();
                            match map_ic[site as usize] {
                                Some((a, p))
                                    if a == addr
                                        && (p as usize) < pairs.len()
                                        && pairs[p as usize].0.eq_value(key) =>
                                {
                                    Some(pairs[p as usize].1.clone())
                                }
                                _ => None,
                            }
                        };
                        match hit {
                            Some(v) => stack.push(v),
                            None => match map_index_get(m, key) {
                                Ok(v) => {
                                    let pos = m
                                        .borrow()
                                        .iter()
                                        .take(64)
                                        .position(|(k, _)| k.eq_value(key));
                                    map_ic[site as usize] = pos.map(|p| (addr, p as u32));
                                    stack.push(v);
                                }
                                Err(m) => frterr!(line, m),
                            },
                        }
                    } else {
                        match get_index(target, key) {
                            Ok(v) => stack.push(v),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::AddLocalFieldInt(ex) => {
                    let FastExtra { a: ts, b: is, c: site, imm1: imm, .. } = fchunk.extra[ex as usize];
                    let target = locals[base + ts as usize].clone();
                    let key = locals[base + is as usize].clone();
                    if let Some(m) = target.as_map_cell() {
                        let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                        let mut updated = false;
                        let mut err_opt: Option<String> = None;
                        {
                            let mut pairs = m.borrow_mut();
                            if let Some((a, p)) = map_ic[site as usize] {
                                if a == addr
                                    && (p as usize) < pairs.len()
                                    && pairs[p as usize].0.eq_value(&key)
                                {
                                    if let Some(x) = pairs[p as usize].1.as_int() {
                                        pairs[p as usize].1 = Value::Int(x.wrapping_add(imm));
                                        updated = true;
                                    } else {
                                        let old = std::mem::replace(
                                            &mut pairs[p as usize].1,
                                            Value::Nil,
                                        );
                                        match add_values(old, Value::Int(imm)) {
                                            Ok(r) => {
                                                pairs[p as usize].1 = r;
                                                updated = true;
                                            }
                                            Err(e) => err_opt = Some(e),
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(e) = err_opt {
                            frterr!(line, e);
                        }
                        if !updated {
                            let old = match map_index_get(m, &key) {
                                Ok(v) => v,
                                Err(e) => frterr!(line, e),
                            };
                            let nv = match add_values(old, Value::Int(imm)) {
                                Ok(v) => v,
                                Err(e) => frterr!(line, e),
                            };
                            map_index_set(m, key.clone(), nv);
                            let pos = m
                                .borrow()
                                .iter()
                                .take(64)
                                .position(|(k, _)| k.eq_value(&key));
                            map_ic[site as usize] = pos.map(|p| (addr, p as u32));
                        }
                    } else if let Some(arr) = target.as_fast_array() {
                        if let Some(i) = key.as_int() {
                            let err_opt = {
                                let mut kind = arr.borrow_mut();
                                let len = kind.len() as i64;
                                let ii = if i < 0 { i + len } else { i };
                                if ii < 0 || ii >= len {
                                    Some(format!("index {} out of range (length {})", i, len))
                                } else {
                                    let idx = ii as usize;
                                    match &mut *kind {
                                        ArrayKind::Empty => unreachable!(),
                                        ArrayKind::Ints(v) => {
                                            v[idx] = v[idx].wrapping_add(imm);
                                            None
                                        }
                                        ArrayKind::Floats(v) => {
                                            v[idx] += imm as f64;
                                            None
                                        }
                                        ArrayKind::Boxed(rc) => {
                                            let mut a = rc.borrow_mut();
                                            let old = std::mem::replace(&mut a[idx], Value::Nil);
                                            match add_values(old, Value::Int(imm)) {
                                                Ok(r) => {
                                                    a[idx] = r;
                                                    None
                                                }
                                                Err(e) => Some(e),
                                            }
                                        }
                                    }
                                }
                            };
                            if let Some(e) = err_opt {
                                frterr!(line, e);
                            }
                        } else {
                            frterr!(line, format!("array index must be an int, got {}", key.type_name()));
                        }
                    } else {
                        frterr!(line, format!("{} is not indexable", target.type_name()));
                    }
                }
                FastOp::GetGlobalIdxGet(ga, gi) => {
                    let (a, idx) = (ga as usize, gi as usize);
                    if !gset[a] {
                        let msg = undefined_var_msg(&gnames[a], globals);
                        frterr!(line, msg);
                    }
                    if !gset[idx] {
                        let msg = undefined_var_msg(&gnames[idx], globals);
                        frterr!(line, msg);
                    }
                    let target = &gvals[a];
                    let key = &gvals[idx];
                    if let (Some(arr), Some(i)) = (target.as_fast_array(), key.as_int()) {
                        match array_get_index(arr, i) {
                            Ok(v) => stack.push(v),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match get_index(target, key) {
                            Ok(v) => stack.push(v),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetLocalIdxGet(la, li) => {
                    let target = &locals[base + la as usize];
                    let key = &locals[base + li as usize];
                    if let (Some(arr), Some(i)) = (target.as_fast_array(), key.as_int()) {
                        match array_get_index(arr, i) {
                            Ok(v) => stack.push(v),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match get_index(target, key) {
                            Ok(v) => stack.push(v),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::GetGlobalIdxConstEqJif(ex) => {
                    let FastExtra { a: ga, b: gi, imm1: imm, target: target_ip, .. } = fchunk.extra[ex as usize];
                    let (a, idx) = (ga as usize, gi as usize);
                    if !gset[a] {
                        let msg = undefined_var_msg(&gnames[a], globals);
                        frterr!(line, msg);
                    }
                    if !gset[idx] {
                        let msg = undefined_var_msg(&gnames[idx], globals);
                        frterr!(line, msg);
                    }
                    let target = &gvals[a];
                    let key = &gvals[idx];
                    let eq = if let (Some(arr), Some(i)) = (target.as_fast_array(), key.as_int()) {
                        let res = {
                            let kind = arr.borrow();
                            let len = kind.len() as i64;
                            let ii = if i < 0 { i + len } else { i };
                            if ii < 0 || ii >= len {
                                Err(format!("index {} out of range (length {})", i, len))
                            } else {
                                let u = ii as usize;
                                Ok(match &*kind {
                                    ArrayKind::Empty => unreachable!(),
                                    ArrayKind::Ints(v) => v[u] == imm,
                                    ArrayKind::Floats(v) => v[u] == (imm as f64),
                                    ArrayKind::Boxed(rc) => {
                                        let a_ref = rc.borrow();
                                        let elem = &a_ref[u];
                                        if let Some(ev) = elem.as_int() {
                                            ev == imm
                                        } else {
                                            elem.eq_value(&Value::Int(imm))
                                        }
                                    }
                                })
                            }
                        };
                        match res {
                            Ok(b) => b,
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match get_index(target, key) {
                            Ok(v) => v.eq_value(&Value::Int(imm)),
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if !eq {
                        ip = target_ip as usize;
                    }
                }
                FastOp::GlobalModConstEqJif(ex) => {
                    let FastExtra { a: gs, imm1: modv, imm2: eqv, target: target_ip, .. } = fchunk.extra[ex as usize];
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    let eq = if let (Some(x), true) = (gvals[s].as_int(), modv != 0) {
                        x.wrapping_rem(modv) == eqv
                    } else {
                        match modulo_values(gvals[s].clone(), Value::Int(modv)) {
                            Ok(v) => v.eq_value(&Value::Int(eqv)),
                            Err(m) => frterr!(line, m),
                        }
                    };
                    if !eq {
                        ip = target_ip as usize;
                    }
                }
                FastOp::GlobalBitAndConstEqJif(ex) => {
                    let FastExtra { a: gs, imm1: mask, imm2: eqv, target: target_ip, .. } = fchunk.extra[ex as usize];
                    let s = gs as usize;
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    let eq = if let Some(x) = gvals[s].as_int() {
                        (x & mask) == eqv
                    } else {
                        let tname = gvals[s].type_name();
                        frterr!(line, format!("cannot apply '&' to {} and int", tname));
                    };
                    if !eq {
                        ip = target_ip as usize;
                    }
                }
                FastOp::LocalBitAndConstEqJif(ex) => {
                    let FastExtra { a: ls, imm1: mask, imm2: eqv, target: target_ip, .. } = fchunk.extra[ex as usize];
                    let v = &locals[base + ls as usize];
                    let eq = if let Some(x) = v.as_int() {
                        (x & mask) == eqv
                    } else {
                        let tname = v.type_name();
                        frterr!(line, format!("cannot apply '&' to {} and int", tname));
                    };
                    if !eq {
                        ip = target_ip as usize;
                    }
                }
                FastOp::GlobalMulAddConstSet(ex) => {
                    let FastExtra { a: gd, b: gs, imm1: mulv, imm2: addv, .. } = fchunk.extra[ex as usize];
                    let (d, s) = (gd as usize, gs as usize);
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    let res = if let Some(x) = gvals[s].as_int() {
                        Value::Int(x.wrapping_mul(mulv).wrapping_add(addv))
                    } else {
                        let p = match mul_values(gvals[s].clone(), Value::Int(mulv)) {
                            Ok(v) => v,
                            Err(m) => frterr!(line, m),
                        };
                        match add_values(p, Value::Int(addv)) {
                            Ok(v) => v,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    gvals[d] = res;
                    gset[d] = true;
                }
                FastOp::GlobalBinConstSet(ex) => {
                    let FastExtra { a: gd, b: gs, imm1: imm, bin: bk, .. } = fchunk.extra[ex as usize];
                    let (d, s) = (gd as usize, gs as usize);
                    if !gset[s] {
                        let msg = undefined_var_msg(&gnames[s], globals);
                        frterr!(line, msg);
                    }
                    let res = if let Some(x) = gvals[s].as_int() {
                        match eval_bin_int(x, imm, bk) {
                            Ok(r) => Value::Int(r),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match eval_bin_vals(gvals[s].clone(), Value::Int(imm), bk) {
                            Ok(v) => v,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    gvals[d] = res;
                    gset[d] = true;
                }
                FastOp::LocalBinConstSet(ex) => {
                    let FastExtra { a: ld, b: ls, imm1: imm, bin: bk, .. } = fchunk.extra[ex as usize];
                    let v = &locals[base + ls as usize];
                    let res = if let Some(x) = v.as_int() {
                        match eval_bin_int(x, imm, bk) {
                            Ok(r) => Value::Int(r),
                            Err(m) => frterr!(line, m),
                        }
                    } else {
                        match eval_bin_vals(v.clone(), Value::Int(imm), bk) {
                            Ok(r) => r,
                            Err(m) => frterr!(line, m),
                        }
                    };
                    locals[base + ld as usize] = res;
                }
                FastOp::SetGlobalIdxConst(ex) => {
                    let FastExtra { a: ga, b: gi, imm1: imm, .. } = fchunk.extra[ex as usize];
                    let (a, idx) = (ga as usize, gi as usize);
                    if !gset[a] {
                        let msg = undefined_var_msg(&gnames[a], globals);
                        frterr!(line, msg);
                    }
                    if !gset[idx] {
                        let msg = undefined_var_msg(&gnames[idx], globals);
                        frterr!(line, msg);
                    }
                    let target = &gvals[a];
                    let key = &gvals[idx];
                    if let Some(arr) = target.as_fast_array() {
                        if let Some(i) = key.as_int() {
                            if let Err(m) = array_set_index(arr, i, Value::Int(imm)) {
                                frterr!(line, m);
                            }
                        } else {
                            frterr!(line, format!("array index must be an int, got {}", key.type_name()));
                        }
                    } else if let Some(m) = target.as_map_cell() {
                        map_index_set(m, key.clone(), Value::Int(imm));
                    } else {
                        frterr!(line, format!("cannot assign into {} value", target.type_name()));
                    }
                }
                FastOp::Add => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let mut a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Int(x.wrapping_add(y)));
                    } else {
                        if let Some(ptr) = a.str_ptr() {
                            if a.str_strong_count() == Some(2) {
                                match fchunk.code.get(ip) {
                                    Some(&FastOp::SetLocal(ls)) => {
                                        let slot = &mut locals[base + ls as usize];
                                        if slot.str_ptr() == Some(ptr) {
                                            *slot = Value::Nil;
                                        }
                                    }
                                    Some(&FastOp::SetGlobal(gs)) => {
                                        let slot = &mut gvals[gs as usize];
                                        if slot.str_ptr() == Some(ptr) {
                                            *slot = Value::Nil;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        a = {
                            if LIM && mem_limit.is_some() {
                                let est = add_alloc_estimate(&a, &b);
                                if est > 0 {
                                    fast_mem_check!(est);
                                }
                            }
                            match add_values(a, b) {
                                Ok(r) => r,
                                Err(m) => frterr!(line, m),
                            }
                        };
                        stack.push(a);
                    }
                }
                FastOp::Sub => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Int(x.wrapping_sub(y)));
                    } else {
                        match sub_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Mul => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Int(x.wrapping_mul(y)));
                    } else {
                        match mul_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Div => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        if y == 0 {
                            frterr!(line, "division by zero".to_string());
                        }
                        match x.checked_div(y) {
                            Some(r) => stack.push(Value::Int(r)),
                            None => frterr!(line, "division overflow".to_string()),
                        }
                    } else {
                        match div_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Mod => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        if y == 0 {
                            frterr!(line, "modulo by zero".to_string());
                        }
                        stack.push(Value::Int(x.wrapping_rem(y)));
                    } else {
                        match modulo_values(a, b) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Neg => {
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let Some(i) = a.as_int() {
                        stack.push(Value::Int(i.wrapping_neg()));
                    } else if let Some(f) = a.as_float() {
                        stack.push(Value::Float(-f));
                    } else {
                        frterr!(line, format!("cannot negate {}", a.type_name()));
                    }
                }
                FastOp::Not => {
                    let a = stack.pop().unwrap_or(Value::Nil);
                    stack.push(Value::Bool(!a.truthy()));
                }
                FastOp::BitAnd | FastOp::BitOr | FastOp::BitXor | FastOp::Shl | FastOp::Shr => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => stack.push(Value::Int(match op {
                            FastOp::BitAnd => x & y,
                            FastOp::BitOr => x | y,
                            FastOp::BitXor => x ^ y,
                            FastOp::Shl => x.wrapping_shl(y as u32),
                            _ => x.wrapping_shr(y as u32),
                        })),
                        _ => {
                            let sym = match op {
                                FastOp::BitAnd => "&",
                                FastOp::BitOr => "|",
                                FastOp::BitXor => "^",
                                FastOp::Shl => "<<",
                                _ => ">>",
                            };
                            frterr!(line, format!("cannot apply '{}' to {} and {}", sym, a.type_name(), b.type_name()))
                        }
                    }
                }
                FastOp::BitNot => {
                    let a = stack.pop().unwrap_or(Value::Nil);
                    match a.as_int() {
                        Some(x) => stack.push(Value::Int(!x)),
                        None => frterr!(line, format!("cannot apply '~' to {}", a.type_name())),
                    }
                }
                FastOp::Eq => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    let eq = match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => x == y,
                        _ => a.eq_value(&b),
                    };
                    stack.push(Value::Bool(eq));
                }
                FastOp::Ne => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    let eq = match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => x == y,
                        _ => a.eq_value(&b),
                    };
                    stack.push(Value::Bool(!eq));
                }
                FastOp::Lt => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x < y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(o == Ordering::Less)),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Le => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x <= y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(o != Ordering::Greater)),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Gt => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x > y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(o == Ordering::Greater)),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Ge => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
                        stack.push(Value::Bool(x >= y));
                    } else {
                        match compare_values(&a, &b) {
                            Ok(o) => stack.push(Value::Bool(o != Ordering::Less)),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::Jump(t) => ip = t as usize,
                FastOp::JumpIfFalse(t) => {
                    if !stack.pop().unwrap_or(Value::Nil).truthy() {
                        ip = t as usize;
                    }
                }
                FastOp::JumpIfTrue(t) => {
                    if stack.pop().unwrap_or(Value::Nil).truthy() {
                        ip = t as usize;
                    }
                }
                FastOp::Call(argc, site) | FastOp::TailCall(argc, site) => {
                    let is_tail = matches!(op, FastOp::TailCall(_, _))
                        && (handlers.is_empty()
                            || (handlers.last().unwrap().frames_len as usize) < frames.len());
                    let argc = argc as usize;
                    if stack.len() < argc + 1 {
                        frterr!(line, "nil is not callable".to_string());
                    }
                    let callee_pos = stack.len() - argc - 1;
                    if let Some(idx) = stack[callee_pos].as_function() {
                        let mut fn_chunk: usize = 0;
                        let mut captures: Option<&[Value]> = None;
                        let mut resolved = false;
                        if let Some(c) = call_ic[site as usize] {
                            if c.callee == idx && c.arity as usize == argc {
                                fn_chunk = c.chunk as usize;
                                if idx >= CLOSURE_BASE {
                                    match closures.get(idx - CLOSURE_BASE) {
                                        Some(cl) => captures = Some(&cl.captures),
                                        None => frterr!(line, "invalid closure handle".to_string()),
                                    }
                                }
                                resolved = true;
                            }
                        }
                        if !resolved {
                            let (fc, caps) = if idx >= CLOSURE_BASE {
                                match closures.get(idx - CLOSURE_BASE) {
                                    Some(c) => (c.chunk, Some(&c.captures[..])),
                                    None => frterr!(line, "invalid closure handle".to_string()),
                                }
                            } else {
                                (idx, None)
                            };
                            let target_ch = match chunks.get(fc) {
                                Some(c) => c,
                                None => frterr!(line, "closure refers to unloaded code".to_string()),
                            };
                            let arity = target_ch.arity as usize;
                            if argc != arity {
                                frterr!(line, format!("function '{}' expects {} argument(s), got {}", target_ch.name, arity, argc));
                            }
                            call_ic[site as usize] = Some(CallIc {
                                callee: idx,
                                chunk: fc as u32,
                                arity: argc as u8,
                            });
                            fn_chunk = fc;
                            captures = caps;
                        }
                        let nlocals = chunks[fn_chunk].nlocals as usize;
                        if is_tail {
                            // Reuse the current frame in place (O(1) stack tail recursion).
                            locals.truncate(base);
                            locals.extend(stack.drain(callee_pos + 1..));
                            stack.pop();
                            let mut bound = argc;
                            if let Some(caps) = captures {
                                bound += caps.len();
                                locals.extend(caps.iter().cloned());
                            }
                            let slots = nlocals.max(bound);
                            locals.resize(base + slots, Value::Nil);
                            cid = fn_chunk;
                            ip = 0;
                            chunk = &chunks[cid];
                            fchunk = &fast_chunks[cid];
                        } else {
                            locals.extend(stack.drain(callee_pos + 1..));
                            stack.pop();
                            let mut bound = argc;
                            if let Some(caps) = captures {
                                bound += caps.len();
                                locals.extend(caps.iter().cloned());
                            }
                            let new_base = locals.len() - bound;
                            let slots = nlocals.max(bound);
                            locals.resize(new_base + slots, Value::Nil);
                            frames.push(FastFrame {
                                chunk: cid as u32,
                                ip: ip as u32,
                                base: base as u32,
                            });
                            cid = fn_chunk;
                            ip = 0;
                            base = new_base;
                            chunk = &chunks[cid];
                            fchunk = &fast_chunks[cid];
                        }
                    } else if let Some(id) = stack[callee_pos].as_builtin() {
                        if id >= crate::builtins::FIRST_ID {
                            if id >= bits_base && id < bits_base + 11 {
                                let rel = id - bits_base;
                                if let Some(r) =
                                    crate::builtins_bits::fast_inline(rel, &stack[callee_pos + 1..])
                                {
                                    stack.truncate(callee_pos);
                                    stack.push(r);
                                } else {
                                    match crate::builtins_bits::call_slice(
                                        rel,
                                        &stack[callee_pos + 1..],
                                    ) {
                                        Ok(r) => {
                                            stack.truncate(callee_pos);
                                            stack.push(r);
                                        }
                                        Err(m) => frterr!(line, m),
                                    }
                                }
                            } else {
                                match crate::builtins::call_slice(id, &stack[callee_pos + 1..]) {
                                    Ok(r) => {
                                        stack.truncate(callee_pos);
                                        stack.push(r);
                                    }
                                    Err(m) => frterr!(line, m),
                                }
                            }
                        } else if id == 2 && argc == 2 {
                            // Fast inline path for push(arr, val) -> arr (hot in sieve_big / builders).
                            fast_mem_check!(std::mem::size_of::<Value>());
                            let val = stack.pop().unwrap_or(Value::Nil);
                            let arr_val = stack.pop().unwrap_or(Value::Nil);
                            if let Some(arr) = arr_val.as_fast_array() {
                                array_push_cell(arr, val);
                                stack.pop();
                                stack.push(arr_val);
                            } else {
                                stack.push(arr_val);
                                stack.push(val);
                                match native_builtin(id, &stack[callee_pos + 1..], output_capture) {
                                    Ok(v) => {
                                        stack.truncate(callee_pos);
                                        stack.push(v);
                                    }
                                    Err(m) => frterr!(line, m),
                                }
                            }
                        } else if id == 1 && argc == 1 {
                            // Fast inline path for len(x).
                            let arg = &stack[callee_pos + 1];
                            if let Some(arr) = arg.as_fast_array() {
                                let n = arr.borrow().len() as i64;
                                stack.truncate(callee_pos);
                                stack.push(Value::Int(n));
                            } else {
                                match native_builtin(1, &stack[callee_pos + 1..], output_capture) {
                                    Ok(v) => {
                                        stack.truncate(callee_pos);
                                        stack.push(v);
                                    }
                                    Err(m) => frterr!(line, m),
                                }
                            }
                        } else {
                            match native_builtin(id, &stack[callee_pos + 1..], output_capture) {
                                Ok(v) => {
                                    stack.truncate(callee_pos);
                                    stack.push(v);
                                }
                                Err(m) => frterr!(line, m),
                            }
                        }
                        if LIM && mem_limit.is_some() && mem_cap_needs_recount() {
                            fast_mem_check!(0);
                        }
                    } else {
                        frterr!(line, format!("{} is not callable", stack[callee_pos].type_name()));
                    }
                }
                FastOp::Return => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    locals.truncate(base);
                    match frames.pop() {
                        Some(f) => {
                            cid = f.chunk as usize;
                            ip = f.ip as usize;
                            base = f.base as usize;
                            chunk = &chunks[cid];
                            fchunk = &fast_chunks[cid];
                            if !handlers.is_empty() {
                                while handlers
                                    .last()
                                    .map_or(false, |h| h.frames_len as usize > frames.len())
                                {
                                    handlers.pop();
                                }
                            }
                            stack.push(v);
                        }
                        None => break Ok(()),
                    }
                }
                FastOp::MakeArray(m) => {
                    fast_mem_check!(
                        std::mem::size_of::<RefCell<ArrayKind>>()
                            + (m as usize) * std::mem::size_of::<Value>()
                    );
                    let arr = make_array_from_stack(&mut stack, m as usize);
                    stack.push(arr);
                }
                FastOp::MakeClosure(rel, ncap) => {
                    fast_mem_check!(
                        std::mem::size_of::<Closure>()
                            + (ncap as usize) * std::mem::size_of::<Value>()
                    );
                    let n = ncap as usize;
                    let start = stack.len().saturating_sub(n);
                    let caps: Vec<Value> = stack.split_off(start);
                    closures.push(Closure {
                        chunk: rel as usize,
                        captures: caps,
                    });
                    stack.push(Value::Function(CLOSURE_BASE + closures.len() - 1));
                }
                FastOp::MakeRange => {
                    let b = stack.pop().unwrap_or(Value::Nil);
                    let a = stack.pop().unwrap_or(Value::Nil);
                    match (a.as_int(), b.as_int()) {
                        (Some(x), Some(y)) => stack.push(Value::Range(x, y)),
                        _ => frterr!(line, format!("range bounds must be ints, got {} and {}", a.type_name(), b.type_name())),
                    }
                }
                FastOp::GetIndex(site) => {
                    let idx = stack.pop().unwrap_or(Value::Nil);
                    let target = stack.pop().unwrap_or(Value::Nil);
                    if let Some(m) = target.as_map_cell() {
                        let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                        let hit = {
                            let pairs = m.borrow();
                            match map_ic[site as usize] {
                                Some((a, p))
                                    if a == addr
                                        && (p as usize) < pairs.len()
                                        && pairs[p as usize].0.eq_value(&idx) =>
                                {
                                    Some(pairs[p as usize].1.clone())
                                }
                                _ => None,
                            }
                        };
                        match hit {
                            Some(v) => stack.push(v),
                            None => match map_index_get(m, &idx) {
                                Ok(v) => {
                                    let pos = m
                                        .borrow()
                                        .iter()
                                        .take(64)
                                        .position(|(k, _)| k.eq_value(&idx));
                                    map_ic[site as usize] = pos.map(|p| (addr, p as u32));
                                    stack.push(v);
                                }
                                Err(m) => frterr!(line, m),
                            },
                        }
                    } else {
                        match get_index(&target, &idx) {
                            Ok(r) => stack.push(r),
                            Err(m) => frterr!(line, m),
                        }
                    }
                }
                FastOp::SetIndex(site) => {
                    let val = stack.pop().unwrap_or(Value::Nil);
                    let idx = stack.pop().unwrap_or(Value::Nil);
                    let target = stack.pop().unwrap_or(Value::Nil);
                    if let Some(arr) = target.as_fast_array() {
                        if let Some(i) = idx.as_int() {
                            if let Err(m) = array_set_index(arr, i, val.clone()) {
                                frterr!(line, m);
                            }
                            stack.push(val);
                        } else {
                            frterr!(line, format!("array index must be an int, got {}", idx.type_name()));
                        }
                    } else if let Some(m) = target.as_map_cell() {
                        let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                        let hit = {
                            let mut pairs = m.borrow_mut();
                            match map_ic[site as usize] {
                                Some((a, p))
                                    if a == addr
                                        && (p as usize) < pairs.len()
                                        && pairs[p as usize].0.eq_value(&idx) =>
                                {
                                    pairs[p as usize].1 = val.clone();
                                    true
                                }
                                _ => false,
                            }
                        };
                        if !hit {
                            fast_mem_check!(std::mem::size_of::<(Value, Value)>());
                            map_index_set(m, idx.clone(), val.clone());
                            let pos = m
                                .borrow()
                                .iter()
                                .take(64)
                                .position(|(k, _)| k.eq_value(&idx));
                            map_ic[site as usize] = pos.map(|p| (addr, p as u32));
                        }
                        stack.push(val);
                    } else {
                        frterr!(line, format!("cannot assign into {} value", target.type_name()));
                    }
                }
                FastOp::IterLen => {
                    let it = stack.pop().unwrap_or(Value::Nil);
                    if let Some(arr) = it.as_fast_array() {
                        stack.push(Value::Int(arr.borrow().len() as i64));
                    } else if let Some((a, b)) = it.as_range() {
                        stack.push(Value::Int((b - a).max(0)));
                    } else if let Some(s) = it.as_str_ref() {
                        let n = if s.is_ascii() { s.len() } else { s.chars().count() };
                        stack.push(Value::Int(n as i64));
                    } else if let Some(m) = it.as_map_cell() {
                        stack.push(Value::Int(map_iter_len(m)));
                    } else {
                        frterr!(line, format!("{} is not iterable", it.type_name()));
                    }
                }
                FastOp::IterGet => {
                    let idx = stack.pop().unwrap_or(Value::Nil);
                    let it = stack.pop().unwrap_or(Value::Nil);
                    let i = match idx.as_int() {
                        Some(i) => i,
                        None => {
                            sync_globals_back(globals, &gnames, gvals, &gset);
                            return Err("internal: iteration index not int".into());
                        }
                    };
                    if let Some(arr) = it.as_fast_array() {
                        let v = arr.borrow().get_opt(i as usize);
                        match v {
                            Some(v) => stack.push(v),
                            None => frterr!(line, "iteration index out of range".to_string()),
                        }
                    } else if let Some((a, _)) = it.as_range() {
                        stack.push(Value::Int(a + i));
                    } else if let Some(s) = it.as_str_ref() {
                        stack.push(char_at_value(s, i));
                    } else if let Some(m) = it.as_map_cell() {
                        let pairs = m.borrow();
                        match pairs.get(i as usize) {
                            Some((k, _)) => stack.push(k.clone()),
                            None => {
                                drop(pairs);
                                frterr!(line, "iteration index out of range".to_string());
                            }
                        }
                    } else {
                        frterr!(line, format!("{} is not iterable", it.type_name()));
                    }
                }
                FastOp::Dup => {
                    let v = stack.last().cloned().unwrap_or(Value::Nil);
                    stack.push(v);
                }
                FastOp::Try(t) => {
                    if handlers.is_empty() {
                        handlers.reserve(16);
                    }
                    handlers.push(FastHandler {
                        frames_len: frames.len() as u32,
                        cid: cid as u32,
                        ip: t,
                        base: base as u32,
                        stack_len: stack.len() as u32,
                        locals_len: locals.len() as u32,
                    });
                }
                FastOp::EndTry => {
                    if handlers.pop().is_none() {
                        sync_globals_back(globals, &gnames, gvals, &gset);
                        return Err("internal: EndTry without an active handler".into());
                    }
                }
                FastOp::Throw => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    let msg = match v.as_str_ref() {
                        Some(s) => s.to_string(),
                        None => v.display(),
                    };
                    frterr!(line, msg);
                }
                FastOp::UnpackArray(m) => {
                    let v = stack.pop().unwrap_or(Value::Nil);
                    let n = m as usize;
                    match unpack_fast_array(&v, n) {
                        Ok(elems) => {
                            for e in elems {
                                stack.push(e);
                            }
                        }
                        Err(m) => frterr!(line, m),
                    }
                }
                FastOp::UnpackMap(k) => {
                    let keyv = chunk.consts[k as usize].clone();
                    let keys_cell = match keyv.as_array() {
                        Some(c) => c,
                        None => {
                            sync_globals_back(globals, &gnames, gvals, &gset);
                            return Err("internal: UnpackMap keys are not an array".into());
                        }
                    };
                    let v = stack.pop().unwrap_or(Value::Nil);
                    let mut vals: Option<Vec<Value>> = None;
                    let mut err: Option<String> = None;
                    match v.as_map_cell() {
                        Some(m) => {
                            let keys = keys_cell.borrow().clone();
                            let mut got: Vec<Value> = Vec::with_capacity(keys.len());
                            let mut missing: Option<Value> = None;
                            for key in &keys {
                                match crate::value::map_get_cell(m, key) {
                                    Some(x) => got.push(x),
                                    None => {
                                        missing = Some(key.clone());
                                        break;
                                    }
                                }
                            }
                            match missing {
                                Some(key) => err = Some(format!("key not found: {}", key.display())),
                                None => vals = Some(got),
                            }
                        }
                        None => err = Some(format!("cannot destructure {} as map", v.type_name())),
                    }
                    match err {
                        Some(m) => frterr!(line, m),
                        None => {
                            for x in vals.unwrap_or_default().into_iter().rev() {
                                stack.push(x);
                            }
                        }
                    }
                }
            }
        };

        sync_globals_back(globals, &gnames, gvals, &gset);
        res
    }
}

// Cold map helpers: kept out of line so the hot instruction loop keeps the
// same compact code shape as v0.2 (performance pass 2).
#[cold]
#[inline(never)]
fn cold_runtime_error(chunk_name: &str, line: u32, msg: String) -> Result<(), String> {
    Err(format!(
        "runtime error in {} at line {}: {}",
        chunk_name, line, msg
    ))
}
#[cold]
#[inline(never)]
fn map_index_get(
    m: &RefCell<Vec<(Value, Value)>>,
    idx: &Value,
) -> Result<Value, String> {
    match crate::value::map_get_cell(m, idx) {
        Some(v) => Ok(v),
        None => Err(format!("key not found: {}", idx.display())),
    }
}

#[cold]
#[inline(never)]
fn map_index_set(m: &RefCell<Vec<(Value, Value)>>, idx: Value, val: Value) {
    crate::value::map_set_cell(m, idx, val)
}

#[cold]
#[inline(never)]
fn map_iter_len(m: &RefCell<Vec<(Value, Value)>>) -> i64 {
    m.borrow().len() as i64
}

/// FNV-1a over a global name's bytes: content identity for the read cache
/// (the HashMap remains authoritative whenever the entry does not match).
#[inline(always)]
fn name_hash(name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in name.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

thread_local! {
    /// Interned one-character strings for ASCII iteration: the VM hands the
    /// same `Rc<String>` out instead of allocating a fresh string per char.
    /// Strings are immutable by language semantics, so sharing is safe (the
    /// in-place concatenation trick already guards on `Rc::get_mut`).
    static ASCII_CHARS: RefCell<[Option<Rc<String>>; 128]> =
        RefCell::new(std::array::from_fn(|_| None));

    /// Captured `print` output when a frontend redirects it (see
    /// [`begin_output_capture`]); `None` means print goes to stdout.
    static OUTPUT_CAPTURE: RefCell<Option<String>> = RefCell::new(None);
}

/// Redirect `print` output on this thread into a buffer instead of stdout
/// (used by the DAP frontend: raw program output would corrupt its protocol
/// stream). The capture stays active until [`end_output_capture`].
#[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
pub fn begin_output_capture() {
    OUTPUT_CAPTURE.with(|c| *c.borrow_mut() = Some(String::new()));
}

/// Return and clear the text `print` captured since the last call (the
/// capture stays active). Empty when no capture is running.
#[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
pub fn take_captured_output() -> String {
    OUTPUT_CAPTURE.with(|c| match &mut *c.borrow_mut() {
        Some(buf) => std::mem::take(buf),
        None => String::new(),
    })
}

/// Stop capturing and return any pending text: `print` writes to stdout
/// again.
#[allow(dead_code)] // consumed by the DAP frontend (src/dap.rs)
pub fn end_output_capture() -> String {
    OUTPUT_CAPTURE.with(|c| c.borrow_mut().take().unwrap_or_default())
}

#[inline]
fn ascii_char_value(b: u8) -> Value {
    ASCII_CHARS.with(|t| {
        let mut t = t.borrow_mut();
        let slot = &mut t[b as usize];
        let rc = slot.get_or_insert_with(|| Rc::new((b as char).to_string()));
        Value::Str(rc.clone())
    })
}

/// One-character string for string iteration (empty string out of range,
/// matching the baseline `chars().nth(i).map(...).unwrap_or_default()`).
#[inline]
fn char_at_value(s: &str, i: i64) -> Value {
    let idx = i as usize;
    let bytes = s.as_bytes();
    // Fast path: when every byte before `idx` is ASCII, byte and char
    // indices agree up to `idx`, and an ASCII byte there is a whole char.
    // This avoids the full-string `is_ascii()` scan per element.
    if idx < bytes.len() && bytes[..idx].is_ascii() && bytes[idx] < 128 {
        return ascii_char_value(bytes[idx]);
    }
    Value::Str(Rc::new(
        s.chars()
            .nth(idx)
            .map(|c| c.to_string())
            .unwrap_or_default(),
    ))
}

/// Native builtins 0..=9, byte-identical semantics to v0.1. Takes a slice so
/// the VM never allocates an argument Vec for them. `output_capture` is the
/// calling VM's capture buffer (see [`VM::set_output_capture`]); `print`
/// writes there while capture is active.
fn native_builtin(
    id: u8,
    args: &[Value],
    output_capture: &Mutex<OutputCapture>,
) -> Result<Value, String> {
    match id {
        // print(...) -> nil
        0 => {
            let mut out = String::new();
            for (i, v) in args.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(&v.display());
            }
            // Embedder capture (per VM) takes priority over the debugger's
            // thread-local capture; with both off this is plain stdout.
            let vm_captured = {
                let mut cap = output_capture.lock().unwrap_or_else(|e| e.into_inner());
                if cap.active {
                    cap.buf.push_str(&out);
                    cap.buf.push('\n');
                    true
                } else {
                    false
                }
            };
            if !vm_captured {
                // A debugger frontend may capture program output to forward
                // it out of band; otherwise it goes straight to stdout.
                let captured = OUTPUT_CAPTURE.with(|c| match &mut *c.borrow_mut() {
                    Some(buf) => {
                        buf.push_str(&out);
                        buf.push('\n');
                        true
                    }
                    None => false,
                });
                if !captured {
                    println!("{}", out);
                }
            }
            Ok(Value::Nil)
        }
        // len(x)
        1 => {
            let a = args
                .first()
                .ok_or_else(|| "len expects 1 argument".to_string())?;
            if let Some(s) = a.as_str_ref() {
                let n = if s.is_ascii() {
                    s.len() as i64
                } else {
                    s.chars().count() as i64
                };
                Ok(Value::Int(n))
            } else if let Some(arr) = a.as_fast_array() {
                Ok(Value::Int(arr.borrow().len() as i64))
            } else if let Some((x, y)) = a.as_range() {
                Ok(Value::Int((y - x).max(0)))
            } else if let Some(m) = a.as_map_cell() {
                Ok(Value::Int(map_iter_len(m)))
            } else {
                Err(format!("len expects string or array, got {}", a.type_name()))
            }
        }
        // push(array, value) -> array
        2 => {
            let arr = args
                .first()
                .ok_or_else(|| "push expects 2 arguments".to_string())?;
            let v = args
                .get(1)
                .ok_or_else(|| "push expects 2 arguments".to_string())?;
            if let Some(a) = arr.as_fast_array() {
                array_push_cell(a, v.clone());
                Ok(arr.clone())
            } else {
                Err(format!("push expects an array, got {}", arr.type_name()))
            }
        }
        // pop(array) -> last value
        3 => {
            let arr = args
                .first()
                .ok_or_else(|| "pop expects 1 argument".to_string())?;
            if let Some(a) = arr.as_fast_array() {
                array_pop_cell(a)
            } else {
                Err(format!("pop expects an array, got {}", arr.type_name()))
            }
        }
        // str(x) -> string
        4 => {
            let a = args
                .first()
                .ok_or_else(|| "str expects 1 argument".to_string())?;
            Ok(Value::Str(Rc::new(a.display())))
        }
        // int(x) -> int
        5 => {
            let a = args
                .first()
                .ok_or_else(|| "int expects 1 argument".to_string())?;
            if let Some(i) = a.as_int() {
                return Ok(Value::Int(i));
            }
            if let Some(f) = a.as_float() {
                return Ok(Value::Int(f as i64));
            }
            if let Some(b) = a.as_bool() {
                return Ok(Value::Int(if b { 1 } else { 0 }));
            }
            if let Some(s) = a.as_str_ref() {
                return s
                    .trim()
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|_| format!("cannot convert '{}' to int", s));
            }
            if a.is_nil() {
                return Ok(Value::Int(0));
            }
            Err(format!("cannot convert {} to int", a.type_name()))
        }
        // float(x) -> float
        6 => {
            let a = args
                .first()
                .ok_or_else(|| "float expects 1 argument".to_string())?;
            if let Some(f) = a.as_float() {
                return Ok(Value::Float(f));
            }
            if let Some(i) = a.as_int() {
                return Ok(Value::Float(i as f64));
            }
            if let Some(b) = a.as_bool() {
                return Ok(Value::Float(if b { 1.0 } else { 0.0 }));
            }
            if let Some(s) = a.as_str_ref() {
                return s
                    .trim()
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|_| format!("cannot convert '{}' to float", s));
            }
            Err(format!("cannot convert {} to float", a.type_name()))
        }
        // type(x) -> type name string
        7 => {
            let a = args
                .first()
                .ok_or_else(|| "type expects 1 argument".to_string())?;
            Ok(Value::Str(Rc::new(a.type_name().to_string())))
        }
        // assert(cond, msg?) -> nil, errors if condition is falsy
        8 => {
            let cond = args
                .first()
                .ok_or_else(|| "assert expects at least 1 argument".to_string())?;
            if cond.truthy() {
                Ok(Value::Nil)
            } else {
                let msg = match args.get(1) {
                    Some(m) => format!("assertion failed: {}", m.display()),
                    None => "assertion failed".to_string(),
                };
                Err(msg)
            }
        }
        // range(a, b) -> a..b
        9 => {
            let a = args
                .first()
                .ok_or_else(|| "range expects 2 arguments".to_string())?;
            let b = args
                .get(1)
                .ok_or_else(|| "range expects 2 arguments".to_string())?;
            match (a.as_int(), b.as_int()) {
                (Some(x), Some(y)) => Ok(Value::Range(x, y)),
                _ => Err("range expects two ints".to_string()),
            }
        }
        _ => Err(format!("unknown builtin {}", id)),
    }
}

/// If `a` is a string buffer with exactly one other owner, and the next
/// instruction overwrites that very owner (a `SetLocal`/`SetGlobal` of the
/// slot holding the same handle), release the slot so `a` becomes uniquely
/// owned before concatenation. Nothing runs between here and the overwrite,
/// and since `a` is a string the concatenation cannot fail, so the slot is
/// always replaced by the result: the early release is unobservable.
fn release_concat_slot(
    a: Value,
    chunk: &Chunk,
    ip: usize,
    base: usize,
    locals: &mut [Value],
    globals: &mut HashMap<String, Value>,
    gcache: &mut Vec<Option<GEntry>>,
    gic: &mut [GlobalIc],
) -> Value {
    let ptr = match a.str_ptr() {
        Some(p) => p,
        None => return a,
    };
    // The global read caches may hold an extra handle to this very buffer;
    // release them first so uniqueness can be observed (they refill on the
    // next read). Only the entry for the slot about to be overwritten matters.
    if let Some(&Op::SetGlobal(i)) = chunk.code.get(ip) {
        if let Some(name) = chunk.consts.get(i as usize).and_then(|n| n.as_str_ref()) {
            let h = name_hash(name);
            let ci = (h as usize) & (GCACHE_CAP - 1);
            let hit = matches!(&gcache[ci], Some(e) if e.h == h && e.name == name);
            if hit {
                if let Some(e) = &gcache[ci] {
                    for &s in &e.slots {
                        gic[s as usize] = GlobalIc {
                            value: None,
                            registered: false,
                        };
                    }
                }
                gcache[ci] = None;
            }
        }
    }
    if a.str_strong_count() != Some(2) {
        return a;
    }
    let slot = match chunk.code.get(ip) {
        Some(&Op::SetLocal(s)) => locals.get_mut(base + s as usize),
        Some(&Op::SetGlobal(i)) => match chunk.consts.get(i as usize).and_then(|n| n.as_str_ref()) {
            Some(name) => globals.get_mut(name),
            None => None,
        },
        _ => None,
    };
    if let Some(slot) = slot {
        if slot.str_ptr() == Some(ptr) {
            *slot = Value::Nil;
        }
    }
    a
}

fn add_values(a: Value, b: Value) -> Result<Value, String> {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        return Ok(Value::Int(x.wrapping_add(y)));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_float()) {
        return Ok(Value::Float(x + y));
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_float()) {
        return Ok(Value::Float(x as f64 + y));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_int()) {
        return Ok(Value::Float(x + y as f64));
    }
    match a.into_str() {
        Ok(mut buf) => {
            // Avoid `b.display()`'s allocation when the right operand is
            // already a string: its display form is exactly its contents.
            let tail_owned;
            let tail: &str = match b.as_str_ref() {
                Some(t) => t,
                None => {
                    tail_owned = b.display();
                    &tail_owned
                }
            };
            // Append in place when this value owns the buffer uniquely. The
            // language treats strings as immutable and the stack owns the
            // left operand temporarily, so the mutation is unobservable.
            match Rc::get_mut(&mut buf) {
                Some(s) => s.push_str(tail),
                None => {
                    let mut s = String::with_capacity(buf.len() + tail.len());
                    s.push_str(&buf);
                    s.push_str(tail);
                    buf = Rc::new(s);
                }
            }
            return Ok(Value::Str(buf));
        }
        Err(a) => {
            if let Some(y) = b.as_str_ref() {
                let mut s = a.display();
                s.reserve(y.len());
                s.push_str(y);
                return Ok(Value::Str(Rc::new(s)));
            }
            return Err(format!("cannot add {} and {}", a.type_name(), b.type_name()));
        }
    }
}

fn sub_values(a: Value, b: Value) -> Result<Value, String> {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        return Ok(Value::Int(x.wrapping_sub(y)));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_float()) {
        return Ok(Value::Float(x - y));
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_float()) {
        return Ok(Value::Float(x as f64 - y));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_int()) {
        return Ok(Value::Float(x - y as f64));
    }
    Err(format!("cannot subtract {} and {}", a.type_name(), b.type_name()))
}

fn mul_values(a: Value, b: Value) -> Result<Value, String> {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        return Ok(Value::Int(x.wrapping_mul(y)));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_float()) {
        return Ok(Value::Float(x * y));
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_float()) {
        return Ok(Value::Float(x as f64 * y));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_int()) {
        return Ok(Value::Float(x * y as f64));
    }
    Err(format!("cannot multiply {} and {}", a.type_name(), b.type_name()))
}

fn div_values(a: Value, b: Value) -> Result<Value, String> {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        if y == 0 {
            return Err("division by zero".into());
        }
        return x
            .checked_div(y)
            .map(Value::Int)
            .ok_or_else(|| "division overflow".to_string());
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_float()) {
        return Ok(Value::Float(x / y));
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_float()) {
        return Ok(Value::Float(x as f64 / y));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_int()) {
        return Ok(Value::Float(x / y as f64));
    }
    Err(format!("cannot divide {} and {}", a.type_name(), b.type_name()))
}

fn modulo_values(a: Value, b: Value) -> Result<Value, String> {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        if y == 0 {
            return Err("modulo by zero".into());
        }
        return Ok(Value::Int(x.wrapping_rem(y)));
    }
    // Floats use the f64 remainder (Rust `%`), which keeps the sign of the
    // dividend and yields NaN for a zero divisor.
    if let (Some(x), Some(y)) = (a.as_float(), b.as_float()) {
        return Ok(Value::Float(x % y));
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_float()) {
        return Ok(Value::Float(x as f64 % y));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_int()) {
        return Ok(Value::Float(x % y as f64));
    }
    Err(format!("cannot mod {} and {}", a.type_name(), b.type_name()))
}

fn compare_values(a: &Value, b: &Value) -> Result<Ordering, String> {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        return Ok(x.cmp(&y));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_float()) {
        return Ok(x.partial_cmp(&y).unwrap_or(Ordering::Equal));
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_float()) {
        return Ok((x as f64).partial_cmp(&y).unwrap_or(Ordering::Equal));
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_int()) {
        return Ok(x.partial_cmp(&(y as f64)).unwrap_or(Ordering::Equal));
    }
    if let (Some(x), Some(y)) = (a.as_str_ref(), b.as_str_ref()) {
        return Ok(x.cmp(y));
    }
    Err(format!("cannot compare {} and {}", a.type_name(), b.type_name()))
}

fn get_index(target: &Value, idx: &Value) -> Result<Value, String> {
    // Maps accept any key type (deep equality); checked before the int
    // requirement that applies to arrays/strings/ranges.
    if let Some(m) = target.as_map_cell() {
        return map_index_get(m, idx);
    }
    let i = match idx.as_int() {
        Some(i) => i,
        None => return Err(format!("index must be an int, got {}", idx.type_name())),
    };
    if let Some(a) = target.as_fast_array() {
        return array_get_index(a, i);
    }
    if let Some(s) = target.as_str_ref() {
        if s.is_ascii() {
            let count = s.len() as i64;
            let mut ii = i;
            if ii < 0 {
                ii += count;
            }
            if ii < 0 || ii >= count {
                return Err(format!("index {} out of range (length {})", i, count));
            }
            let b = s.as_bytes()[ii as usize];
            return Ok(Value::Str(Rc::new((b as char).to_string())));
        }
        let count = s.chars().count() as i64;
        let mut ii = i;
        if ii < 0 {
            ii += count;
        }
        if ii < 0 || ii >= count {
            return Err(format!("index {} out of range (length {})", i, count));
        }
        return Ok(Value::Str(Rc::new(
            s.chars().nth(ii as usize).unwrap().to_string(),
        )));
    }
    if let Some((a, b)) = target.as_range() {
        let len = (b - a).max(0);
        let mut ii = i;
        if ii < 0 {
            ii += len;
        }
        if ii < 0 || ii >= len {
            return Err(format!("index {} out of range (length {})", i, len));
        }
        return Ok(Value::Int(a + ii));
    }
    Err(format!("{} is not indexable", target.type_name()))
}

#[inline]
fn make_array_from_stack(stack: &mut Vec<Value>, n: usize) -> Value {
    let start = stack.len().saturating_sub(n);
    let slice = &stack[start..];
    if slice.is_empty() {
        return Value::fast_array_empty();
    }
    if slice.iter().all(|v| v.as_int().is_some()) {
        let ints: Vec<i64> = slice.iter().map(|v| v.as_int().unwrap()).collect();
        stack.truncate(start);
        return Value::fast_array_ints(ints);
    }
    if slice.iter().all(|v| v.as_float().is_some()) {
        let floats: Vec<f64> = slice.iter().map(|v| v.as_float().unwrap()).collect();
        stack.truncate(start);
        return Value::fast_array_floats(floats);
    }
    let elems: Vec<Value> = stack.split_off(start);
    Value::Array(Rc::new(RefCell::new(elems)))
}

#[inline]
fn unpack_fast_array(v: &Value, n: usize) -> Result<Vec<Value>, String> {
    let arr = v
        .as_fast_array()
        .ok_or_else(|| format!("cannot destructure {} as array", v.type_name()))?;
    let kind = arr.borrow();
    let len = kind.len();
    if len < n {
        return Err(format!(
            "cannot destructure array of length {} into {} element(s)",
            len, n
        ));
    }
    Ok(match &*kind {
        ArrayKind::Empty => Vec::new(),
        ArrayKind::Ints(xs) => (0..n).rev().map(|i| Value::Int(xs[i])).collect(),
        ArrayKind::Floats(xs) => (0..n).rev().map(|i| Value::Float(xs[i])).collect(),
        ArrayKind::Boxed(rc) => {
            let a = rc.borrow();
            (0..n).rev().map(|i| a[i].clone()).collect()
        }
    })
}

// ---------------------------------------------------------------------------
// "did you mean ...?" suggestions for undefined variables (Levenshtein <= 2
// or <= max(1, len/3); we use limit = max(2, len/3)).
// ---------------------------------------------------------------------------

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let n = a.len();
    let m = b.len();
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut cur: Vec<usize> = vec![0; m + 1];
    for i in 1..=n {
        cur[0] = i;
        for j in 1..=m {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            let del = prev[j] + 1;
            let ins = cur[j - 1] + 1;
            let sub = prev[j - 1] + cost;
            cur[j] = del.min(ins).min(sub);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[m]
}

fn undefined_var_msg(name: &str, globals: &HashMap<String, Value>) -> String {
    let limit = (name.chars().count() / 3).max(2);
    let mut best: Option<(usize, &str)> = None;
    for key in globals.keys() {
        let d = levenshtein(name, key);
        if d > limit {
            continue;
        }
        let better = match best {
            None => true,
            Some((bd, bk)) => d < bd || (d == bd && key.as_str() < bk),
        };
        if better {
            best = Some((d, key.as_str()));
        }
    }
    match best {
        Some((_, cand)) => format!(
            "undefined variable '{}' (did you mean '{}'?)",
            name, cand
        ),
        None => format!("undefined variable '{}'", name),
    }
}

#[cfg(test)]
mod resource_limit_tests {
    use super::*;
    use crate::compiler::compile;
    use crate::lexer::lex;
    use crate::parser::parse_program;
    use std::time::Duration;

    fn program(src: &str) -> Program {
        let tokens = lex(src).expect("lex");
        let stmts = parse_program(tokens).expect("parse");
        compile(&stmts).expect("compile")
    }

    #[test]
    fn op_limit_stops_an_infinite_loop() {
        let p = program("let i = 0; while true { i = i + 1 }");
        let mut vm = VM::new();
        vm.set_op_limit(Some(10_000));
        // Hang guard: if the op limit ever stopped working, the wall clock
        // ends the run instead of spinning forever.
        vm.set_deadline(Some(Instant::now() + Duration::from_secs(10)));
        let err = vm.run_program(&p).expect_err("must stop");
        assert!(err.contains("operation limit exceeded"), "got: {err}");
        assert!(err.contains("(10000 ops)"), "got: {err}");
        assert!(vm.ops_executed() >= 10_000, "ops: {}", vm.ops_executed());
    }

    #[test]
    fn deadline_stops_a_slow_program() {
        let p = program("let x = 0; while x < 20000000 { x = x + 1 }");
        let mut vm = VM::new();
        // Backstop: if the deadline check ever stopped working, the op limit
        // still ends the run (with a different error) instead of hanging.
        vm.set_op_limit(Some(200_000_000));
        vm.set_deadline(Some(Instant::now() + Duration::from_millis(50)));
        let err = vm.run_program(&p).expect_err("must stop");
        assert!(err.contains("time limit exceeded"), "got: {err}");
        assert!(err.contains(" ms)"), "got: {err}");
    }

    #[test]
    fn normal_program_is_unaffected_and_ops_monotonic() {
        let p = program("let s = 0; let i = 0; while i < 100 { s = s + i; i = i + 1 }");
        let mut vm = VM::new();
        // Generous limits must not disturb a normal run.
        vm.set_op_limit(Some(1_000_000));
        vm.set_deadline(Some(Instant::now() + Duration::from_secs(30)));
        vm.run_program(&p).expect("first run");
        let first = vm.ops_executed();
        assert!(first > 0, "ops must be counted");
        vm.run_program(&p).expect("second run");
        let second = vm.ops_executed();
        assert!(second > first, "ops must be cumulative: {first} then {second}");
        assert_eq!(
            vm.globals().get("s").map(|v| v.display()).unwrap_or_default(),
            "4950",
            "program semantics must be preserved"
        );
        // Clearing the limits restores unlimited execution.
        vm.set_op_limit(None);
        vm.set_deadline(None);
        vm.run_program(&p).expect("third run");
        assert!(vm.ops_executed() > second);
    }

    #[test]
    fn limit_errors_are_not_catchable() {
        let p = program("let i = 0; while true { try { i = i + 1 } catch e { i = 0 } }");
        let mut vm = VM::new();
        vm.set_op_limit(Some(10_000));
        let err = vm.run_program(&p).expect_err("must stop");
        assert!(err.contains("operation limit exceeded"), "got: {err}");
    }
}

#[cfg(test)]
mod debug_hook_tests {
    use super::*;
    use crate::compiler::compile;
    use crate::lexer::lex;
    use crate::parser::parse_program;

    fn program(src: &str) -> Program {
        let tokens = lex(src).expect("lex");
        let stmts = parse_program(tokens).expect("parse");
        compile(&stmts).expect("compile")
    }

    /// One recorded stop: (line, reason, chunk name, frame depth).
    type Stop = (u32, DebugReason, String, usize);

    fn recorder(log: &Rc<RefCell<Vec<Stop>>>, action: DebugAction) -> DebugHook {
        let log = log.clone();
        Box::new(move |st: &DebugState| {
            log.borrow_mut().push((
                st.line,
                st.reason,
                st.chunk_name.to_string(),
                st.frame_depth,
            ));
            action
        })
    }

    #[test]
    fn breakpoint_stops_on_the_requested_line() {
        let p = program("let a = 1;\nlet b = 2;\nlet c = a + b;\nprint(c);\n");
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut vm = VM::new();
        vm.set_breakpoints([2u32]);
        vm.set_debug_hook(Some(recorder(&log, DebugAction::Continue)));
        vm.run_program(&p).expect("run");
        let stops = log.borrow();
        assert!(!stops.is_empty(), "breakpoint must stop the VM");
        assert_eq!(stops[0].0, 2, "stopped on the breakpoint line");
        assert_eq!(stops[0].1, DebugReason::Breakpoint);
        assert_eq!(stops[0].2, "<main>");
        assert_eq!(stops[0].3, 0, "entry chunk has no caller frames");
        // Continue disarms: only the one stop happened.
        assert_eq!(stops.len(), 1);
        // The program still ran to completion.
        assert_eq!(
            vm.globals().get("c").map(|v| v.display()).unwrap_or_default(),
            "3"
        );
    }

    #[test]
    fn hook_sees_globals_and_frame_locals() {
        let p = program(
            "fn add(x, y) {\n  let s = x + y;\n  return s;\n}\nlet r = add(2, 3);\n",
        );
        let log = Rc::new(RefCell::new(Vec::new()));
        let x_seen = Rc::new(RefCell::new(String::new()));
        let mut vm = VM::new();
        vm.set_breakpoints([2u32]);
        {
            let log = log.clone();
            let x_seen = x_seen.clone();
            vm.set_debug_hook(Some(Box::new(move |st: &DebugState| {
                log.borrow_mut().push((
                    st.line,
                    st.reason,
                    st.chunk_name.to_string(),
                    st.frame_depth,
                ));
                // Param `x` is local slot 0 of the callee frame.
                *x_seen.borrow_mut() = st.locals[st.base].display();
                // `add` is a global function by the time the call runs.
                assert!(st.globals.contains_key("add"));
                DebugAction::Continue
            })));
        }
        vm.run_program(&p).expect("run");
        let stops = log.borrow();
        assert_eq!(stops[0].2, "add");
        assert_eq!(stops[0].3, 1, "called from <main>");
        assert_eq!(*x_seen.borrow(), "2");
    }

    #[test]
    fn step_in_stops_per_line_and_continue_disarms() {
        let p = program("let a = 1;\nlet b = 2;\nlet c = 3;\n");
        let mut vm = VM::new();
        vm.set_step_mode(StepMode::In);
        let count = Rc::new(RefCell::new(0usize));
        {
            let count = count.clone();
            vm.set_debug_hook(Some(Box::new(move |st: &DebugState| {
                *count.borrow_mut() += 1;
                assert_eq!(st.reason, DebugReason::Step);
                DebugAction::Continue
            })));
        }
        vm.run_program(&p).expect("run");
        assert_eq!(*count.borrow(), 1, "Continue disarms the step mode");
    }

    #[test]
    fn step_action_keeps_stepping() {
        let p = program("let a = 1;\nlet b = 2;\nlet c = 3;\n");
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut vm = VM::new();
        // The hook only runs on a stop, so start from a breakpoint; its
        // `Step` return then arms line stepping for the rest of the run.
        vm.set_breakpoints([1u32]);
        vm.set_debug_hook(Some(recorder(&log, DebugAction::Step)));
        vm.run_program(&p).expect("run");
        let stops = log.borrow();
        assert!(stops.len() >= 3, "every line stops: {:?}", *stops);
        // Lines are strictly increasing through straight-line code.
        assert!(stops.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn step_over_skips_callee_lines() {
        let p = program(
            "fn f(x) {\n  let y = x + 1;\n  return y;\n}\nlet a = f(1);\nlet b = 2;\n",
        );
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut vm = VM::new();
        vm.set_step_mode(StepMode::Over);
        vm.set_debug_hook(Some(recorder(&log, DebugAction::Step)));
        vm.run_program(&p).expect("run");
        let stops = log.borrow();
        assert!(!stops.is_empty());
        assert!(
            stops.iter().all(|s| s.2 != "f"),
            "Over must not stop inside the callee: {:?}",
            *stops
        );
        assert!(stops.iter().any(|s| s.2 == "<main>"));
    }

    #[test]
    fn pause_flag_stops_once_and_is_cleared() {
        let p = program("let a = 1;\nlet b = 2;\n");
        let flag = Arc::new(AtomicBool::new(true));
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut vm = VM::new();
        vm.set_pause_flag(flag.clone());
        vm.set_debug_hook(Some(recorder(&log, DebugAction::Continue)));
        vm.run_program(&p).expect("run");
        let stops = log.borrow();
        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].1, DebugReason::Pause);
        assert!(!flag.load(AtomicOrdering::SeqCst), "flag is consumed");
    }

    #[test]
    fn terminate_flag_aborts_the_run() {
        let p = program("let a = 1;\nlet b = 2;\n");
        let flag = Arc::new(AtomicBool::new(true));
        let mut vm = VM::new();
        vm.set_terminate_flag(flag);
        vm.set_debug_hook(Some(Box::new(|_: &DebugState| DebugAction::Continue)));
        let err = vm.run_program(&p).expect_err("must abort");
        assert!(err.contains("terminated by debugger"), "got: {err}");
    }

    #[test]
    fn entry_stop_reports_entry_reason() {
        let p = program("let a = 1;\nlet b = 2;\n");
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut vm = VM::new();
        vm.set_stop_on_entry(true);
        vm.set_debug_hook(Some(recorder(&log, DebugAction::Continue)));
        vm.run_program(&p).expect("run");
        let stops = log.borrow();
        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].1, DebugReason::Entry);
        assert_eq!(stops[0].0, 1);
    }

    #[test]
    fn clearing_the_hook_restores_plain_execution() {
        let p = program("let a = 1;\nlet b = 2;\n");
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut vm = VM::new();
        vm.set_step_mode(StepMode::In);
        vm.set_debug_hook(Some(recorder(&log, DebugAction::Continue)));
        vm.run_program(&p).expect("first run");
        assert!(!log.borrow().is_empty());
        vm.set_debug_hook(None);
        vm.set_step_mode(StepMode::Off);
        log.borrow_mut().clear();
        vm.run_program(&p).expect("second run");
        assert!(log.borrow().is_empty(), "no hook, no stops");
    }
}

#[cfg(test)]
mod embed_tests {
    use super::*;
    use crate::compiler::compile;
    use crate::lexer::lex;
    use crate::parser::parse_program;

    fn program(src: &str) -> Program {
        let tokens = lex(src).expect("lex");
        let stmts = parse_program(tokens).expect("parse");
        compile(&stmts).expect("compile")
    }

    #[test]
    fn output_capture_redirects_print_and_is_drainable() {
        let p = program("print(\"a\"); print(1 + 1); print([1, 2]);");
        let mut vm = VM::new();
        assert_eq!(vm.take_output(), "", "nothing captured by default");
        vm.set_output_capture(true);
        vm.run_program(&p).expect("run");
        assert_eq!(vm.take_output(), "a\n2\n[1, 2]\n");
        assert_eq!(vm.take_output(), "", "drained");
        // Capture stays active and accumulates across runs.
        vm.run_program(&p).expect("run");
        vm.run_program(&p).expect("run");
        assert_eq!(vm.take_output(), "a\n2\n[1, 2]\na\n2\n[1, 2]\n");
        // Turning capture off routes print back to stdout.
        vm.set_output_capture(false);
        vm.run_program(&p).expect("run");
        assert_eq!(vm.take_output(), "", "capture off writes to stdout");
    }

    #[test]
    fn interrupt_flag_aborts_the_run_and_is_not_consumed() {
        let p = program("let i = 0; while i < 200000 { i = i + 1 }");
        let flag = Arc::new(AtomicBool::new(true));
        let mut vm = VM::new();
        vm.set_interrupt(flag.clone());
        let err = vm.run_program(&p).expect_err("must stop");
        assert_eq!(err, "interrupted");
        let reached = vm.globals().get("i").and_then(|v| v.as_int()).unwrap_or(0);
        assert!(reached > 0 && reached < 200_000, "stopped mid-loop at {reached}");
        // The flag is still raised: a retry stops again.
        let err = vm.run_program(&p).expect_err("must stop again");
        assert_eq!(err, "interrupted");
        // Lowering it lets the same VM finish.
        flag.store(false, AtomicOrdering::SeqCst);
        vm.run_program(&p).expect("run after clearing");
        assert_eq!(
            vm.globals().get("i").and_then(|v| v.as_int()),
            Some(200_000)
        );
    }

    #[test]
    fn interrupt_is_not_catchable_by_nova_try() {
        let p = program("let i = 0; while true { try { i = i + 1 } catch e { i = 0 } }");
        let mut vm = VM::new();
        // Hang guard: if the interrupt ever stopped working, the deadline
        // ends the run instead of spinning forever (with a different error,
        // caught by the assertion below).
        vm.set_deadline(Some(Instant::now() + std::time::Duration::from_secs(10)));
        vm.set_interrupt(Arc::new(AtomicBool::new(true)));
        let err = vm.run_program(&p).expect_err("must stop");
        assert_eq!(err, "interrupted");
    }

    #[test]
    fn interrupt_without_flag_does_not_disturb_execution() {
        let p = program("let s = 0; for x in 1..20 { s = s + x }");
        let mut vm = VM::new();
        // A never-raised flag must be inert (checked every 1024 ops).
        vm.set_interrupt(Arc::new(AtomicBool::new(false)));
        vm.run_program(&p).expect("run");
        assert_eq!(vm.globals().get("s").and_then(|v| v.as_int()), Some(190));
    }
}

#[cfg(test)]
mod m2b_regression_tests {
    use super::*;
    use crate::compiler::compile;
    use crate::lexer::lex;
    use crate::parser::parse_program;

    fn program(src: &str) -> Program {
        let tokens = lex(src).expect("lex");
        let stmts = parse_program(tokens).expect("parse");
        compile(&stmts).expect("compile")
    }

    fn run_ok(src: &str) -> VM {
        let p = program(src);
        let mut vm = VM::new();
        vm.set_output_capture(true);
        vm.run_program(&p).expect("vm run should succeed");
        vm
    }

    fn run_err(src: &str) -> String {
        let p = program(src);
        let mut vm = VM::new();
        vm.set_output_capture(true);
        vm.run_program(&p).expect_err("vm run should fail")
    }

    #[test]
    fn try_with_break_continue_return_never_corrupts_handlers() {
        let vm = run_ok(
            r#"
            fn f(flag) {
                let x = 0;
                try {
                    let y = 10;
                    if flag {
                        return y;
                    }
                    x = y;
                } catch e {
                    return -1;
                }
                return x;
            }
            let r1 = f(true);
            let r2 = f(false);

            let bsum = 0;
            for i in 0..10 {
                try {
                    let k = i;
                    if k == 4 {
                        break;
                    }
                    bsum = bsum + 1;
                } catch e {
                    bsum = -999;
                }
            }

            let csum = 0;
            for i in 0..6 {
                try {
                    let k = i;
                    if k == 2 || k == 4 {
                        continue;
                    }
                    csum = csum + 1;
                } catch e {
                    csum = -999;
                }
            }

            // Unconditional break/continue inside try with only infallible ops before it.
            let ubreak = 0;
            while true {
                try {
                    let a = 1;
                    let b = a == 1;
                    if b { ubreak = 7; }
                    break;
                } catch e {
                    ubreak = -1;
                }
            }

            let caught = "";
            try {
                let _x = 1 / 0;
            } catch e {
                caught = e;
            }
            "#,
        );
        assert_eq!(vm.globals().get("r1").and_then(|v| v.as_int()), Some(10));
        assert_eq!(vm.globals().get("r2").and_then(|v| v.as_int()), Some(10));
        assert_eq!(vm.globals().get("bsum").and_then(|v| v.as_int()), Some(4));
        assert_eq!(vm.globals().get("csum").and_then(|v| v.as_int()), Some(4));
        assert_eq!(vm.globals().get("ubreak").and_then(|v| v.as_int()), Some(7));
        assert_eq!(
            vm.globals().get("caught").and_then(|v| v.as_str_ref()),
            Some("division by zero")
        );
    }

    #[test]
    fn infallible_single_entry_exit_try_is_elided_while_branching_try_is_kept() {
        let p_elidable = program(
            r#"
            fn f(a) {
                let out = 0;
                try {
                    let b = a == 1;
                    if !b {
                        let c = true;
                        b = c;
                    }
                    out = b;
                } catch e {
                    out = nil;
                }
                return out;
            }
            let r = f(2);
            "#,
        );
        let (fchunks, _, _, _, _) = compile_fast_chunks(&p_elidable.chunks, VM::new().globals());
        assert!(
            !fchunks[1].code.iter().any(|op| matches!(op, FastOp::Try(_) | FastOp::EndTry)),
            "infallible single-entry/exit try should be elided"
        );
        let mut vm = VM::new();
        vm.run_program(&p_elidable).expect("elided try run");
        assert_eq!(vm.globals().get("r").and_then(|v| v.as_bool()), Some(true));

        let p_break = program(
            r#"
            let done = false;
            for i in 0..3 {
                try {
                    let ok = true;
                    if ok { break; }
                } catch e {
                    done = false;
                }
                done = true;
            }
            "#,
        );
        let (bchunks, _, _, _, _) = compile_fast_chunks(&p_break.chunks, VM::new().globals());
        assert!(
            bchunks[0].code.iter().any(|op| matches!(op, FastOp::Try(_))),
            "try with break must NOT be elided"
        );
        let mut vm2 = VM::new();
        vm2.run_program(&p_break).expect("try with break run");
        assert_eq!(vm2.globals().get("done").and_then(|v| v.as_bool()), Some(false));
    }

    #[test]
    fn bitwise_superinstructions_and_error_messages() {
        let vm = run_ok(
            r#"
            fn calc(a) {
                let b = a & 255;
                let c = b | 256;
                let d = c ^ 15;
                let e = d << 3;
                let f = e >> 2;
                let hit = 0;
                if (a & 7) == 5 {
                    hit = 1;
                }
                // Oversized & negative shifts match wrapping_shl/shr(y as u32)
                let sh1 = a << 65;
                let sh2 = (-16) >> 2;
                return [b, c, d, e, f, hit, sh1, sh2];
            }
            let out = calc(13);
            "#,
        );
        let arr = vm.globals().get("out").unwrap().as_array().unwrap();
        let vals: Vec<i64> = arr.borrow().iter().map(|v| v.as_int().unwrap()).collect();
        assert_eq!(
            vals,
            vec![
                13,
                269,
                258,
                2064,
                516,
                1,
                13i64.wrapping_shl(65),
                (-16i64).wrapping_shr(2)
            ]
        );

        for (sym, expr) in [
            ("&", "x & 3"),
            ("|", "x | 3"),
            ("^", "x ^ 3"),
            ("<<", "x << 3"),
            (">>", "x >> 3"),
        ] {
            let src = format!("fn f(x) {{ let y = {}; return y; }} let _ = f(\"hi\");", expr);
            let err = run_err(&src);
            assert!(
                err.contains(&format!("cannot apply '{}' to string and int", sym)),
                "unexpected error for {}: {}",
                sym,
                err
            );
        }

        let jif_err = run_err(
            r#"
            fn f(x) {
                if (x & 7) == 0 { return 1; }
                return 0;
            }
            let _ = f("bad");
            "#,
        );
        assert!(
            jif_err.contains("cannot apply '&' to string and int"),
            "unexpected LocalBitAndConstEqJif error: {}",
            jif_err
        );
    }

    #[test]
    fn inline_bits_ops_and_exact_errors_in_fast_vm() {
        let vm = run_ok(
            r#"
            let a = popcount(0xF0F);
            let b = clz(1);
            let c = ctz(8);
            let d = bit_length(-5);
            let e = rotl(1, -1);
            let f = rotr(2, 1);
            let g = bit_get(5, 2);
            let h = bit_set(0, 3, true);
            let i = bit_clear(15, 3);
            let j = swap_bytes(0x0102030405060708);
            let k = reverse_bits(1);
            "#,
        );
        assert_eq!(vm.globals().get("a").and_then(|v| v.as_int()), Some(8));
        assert_eq!(vm.globals().get("b").and_then(|v| v.as_int()), Some(63));
        assert_eq!(vm.globals().get("c").and_then(|v| v.as_int()), Some(3));
        assert_eq!(vm.globals().get("d").and_then(|v| v.as_int()), Some(3));
        assert_eq!(vm.globals().get("e").and_then(|v| v.as_int()), Some(i64::MIN));
        assert_eq!(vm.globals().get("f").and_then(|v| v.as_int()), Some(1));
        assert_eq!(vm.globals().get("g").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(vm.globals().get("h").and_then(|v| v.as_int()), Some(8));
        assert_eq!(vm.globals().get("i").and_then(|v| v.as_int()), Some(7));
        assert_eq!(
            vm.globals().get("j").and_then(|v| v.as_int()),
            Some(0x0807060504030201)
        );
        assert_eq!(vm.globals().get("k").and_then(|v| v.as_int()), Some(i64::MIN));

        let err_cases = [
            ("popcount()", "popcount expects 1 argument(s)"),
            ("popcount(\"x\")", "popcount expects an int, got string"),
            ("rotl(1)", "rotl expects 2 argument(s)"),
            ("rotr(1, nil)", "rotr expects an int, got nil"),
            (
                "bit_get(5, -1)",
                "bit_get: bit index out of range (expected 0..63, got -1)",
            ),
            (
                "bit_get(5, 64)",
                "bit_get: bit index out of range (expected 0..63, got 64)",
            ),
            (
                "bit_set(0, 64, true)",
                "bit_set: bit index out of range (expected 0..63, got 64)",
            ),
            ("bit_set(0, 1, 99)", "bit_set expects a bool, got int"),
            (
                "bit_clear(15, -2)",
                "bit_clear: bit index out of range (expected 0..63, got -2)",
            ),
        ];
        for (call_expr, expected) in err_cases {
            let src = format!(
                "let msg = \"\"; try {{ let _ = {}; }} catch e {{ msg = e; }}",
                call_expr
            );
            let vm = run_ok(&src);
            assert_eq!(
                vm.globals().get("msg").and_then(|v| v.as_str_ref()),
                Some(expected),
                "for call {}",
                call_expr
            );
        }
    }

    #[test]
    fn match_jump_if_true_superinstructions() {
        let vm = run_ok(
            r#"
            let gx = 2;
            let gr = false;
            if gx == 1 || gx == 2 || gx == 3 {
                gr = true;
            }
            fn m(n) {
                return match n {
                    1 | 2 | 3 => 10,
                    4 | 5 => 20,
                    _ => 30
                };
            }
            let r1 = m(2);
            let r2 = m(5);
            let r3 = m(9);
            "#,
        );
        assert_eq!(vm.globals().get("gr").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(vm.globals().get("r1").and_then(|v| v.as_int()), Some(10));
        assert_eq!(vm.globals().get("r2").and_then(|v| v.as_int()), Some(20));
        assert_eq!(vm.globals().get("r3").and_then(|v| v.as_int()), Some(30));
    }
}
