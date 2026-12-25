//! Nova stdlib extension (v0.9, wave 14) - concurrency builtins.
//!
//! Standalone module, index-aligned like `builtins.rs`:
//!
//!   rel = index into `names()` / `docs()` (0-based)
//!   `docs()[i].name == names()[i]` holds for every i.
//!
//! The integrator chains this module after the core builtins in
//! `builtins.rs`, so the absolute builtin id is assigned by the integrator's
//! relative-id range table.
//!
//! Design notes
//! ------------
//! * Nova `Value`s are `Rc`-based and therefore NOT `Send`, so a `VM` can
//!   never be moved across threads and no value is ever shared between two
//!   VMs. Values cross threads only as JSON text: `send` runs
//!   `json_stringify` on the sender side and `recv` / `try_recv` run
//!   `json_parse` on the receiver side. Maps (string keys), arrays, strings,
//!   numbers, bools and nil roundtrip; functions, closures, builtins,
//!   non-finite floats and maps with non-string keys are rejected with a
//!   clear error.
//! * Channels are process-global `std::sync::mpsc` pairs kept in a
//!   `Mutex<HashMap>` table. `channel()` returns a monotonically increasing
//!   id that is never reused; closed channels stay in the table as
//!   tombstones so later calls report "closed" instead of "unknown".
//!   Closing drops the sender, which wakes blocked `recv` calls with an
//!   error. The receiver lock is held while `recv` blocks, so concurrent
//!   receives on the SAME channel are serialized (other channels and all
//!   sends are unaffected).
//! * `thread_run(source, args)` spawns one OS thread that builds a FRESH
//!   `VM` (from a re-compilation of the source) - nothing is shared with the
//!   spawning VM. Because a compiled `Program` holds `Value`s and is not
//!   `Send`, the source text is compiled *inside* the child thread. The
//!   source runs as the body of an implicit function so a top-level
//!   `return v` becomes the thread result, and the argument array is
//!   injected as the global `THREAD_ARGS`. The result (or the error) is
//!   JSON-encoded in the child and delivered over an mpsc channel that
//!   `thread_join` reads, returning `{"ok": true, "value": v}` or
//!   `{"ok": false, "error": msg}`.
//! * Threads share the process: `print` output interleaves on stdout,
//!   `exit()` ends the whole process, and the child VM inherits the
//!   process-wide capability mode (e.g. `--sandbox`).
//! * The wrapper makes the source a function body, so `import` statements
//!   are rejected inside thread source (`modules::expand` only expands
//!   top-level imports) and top-level `let`s are locals of the implicit
//!   function rather than process globals. Both limits are documented in
//!   the `thread_run` docs.
//!
//! This module uses only the `Value` accessor/constructor API (never
//! pattern-matches on `Value` variants) plus the frozen Map helper functions.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::builtins::BuiltinDoc;
use crate::value::{map_set, Value};

const NAMES: &[&str] = &[
    "channel",
    "send",
    "recv",
    "try_recv",
    "close_channel",
    "thread_run",
    "thread_join",
    "thread_sleep",
    "thread_count",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "channel", signature: "channel() -> int", description: "Create a new unbounded channel pair and return its process-global id; values cross threads as JSON text (maps with string keys, arrays, strings, numbers, bools and nil roundtrip) and ids are never reused.", category: "concurrency" },
    BuiltinDoc { name: "send", signature: "send(ch, value) -> nil", description: "Send value on channel ch as JSON; errors when ch is unknown or closed, or when value is not transferable (functions, closures, builtins, non-finite floats, maps with non-string keys).", category: "concurrency" },
    BuiltinDoc { name: "recv", signature: "recv(ch) -> value", description: "Block until a value is available on channel ch, then return it parsed from JSON; errors when ch is closed and empty; concurrent recv calls on the same channel are serialized.", category: "concurrency" },
    BuiltinDoc { name: "try_recv", signature: "try_recv(ch) -> value|nil", description: "Non-blocking recv: return the next value queued on ch, nil when nothing is queued yet, or an error once ch is closed and empty.", category: "concurrency" },
    BuiltinDoc { name: "close_channel", signature: "close_channel(ch) -> nil", description: "Close channel ch by dropping its sender, which wakes blocked recv calls with an error; idempotent, and later send calls fail.", category: "concurrency" },
    BuiltinDoc { name: "thread_run", signature: "thread_run(source, args?) -> int", description: "Spawn one OS thread running Nova source on a fresh VM with THREAD_ARGS = args (array, default []); the source runs as the body of an implicit function (top-level lets are locals there, import is not allowed, and a top-level return v becomes the thread result); returns a handle for thread_join; the thread shares the process (stdout interleaves, exit() ends everything) and inherits the capability mode.", category: "concurrency" },
    BuiltinDoc { name: "thread_join", signature: "thread_join(handle) -> map", description: "Wait for a thread_run thread and return {\"ok\": true, \"value\": v} or {\"ok\": false, \"error\": msg}; the result must be JSON-serializable and joining the same handle twice is an error.", category: "concurrency" },
    BuiltinDoc { name: "thread_sleep", signature: "thread_sleep(ms) -> nil", description: "Block only the current thread for ms milliseconds (int >= 0); same behavior as sleep_ms, grouped here for concurrency code.", category: "concurrency" },
    BuiltinDoc { name: "thread_count", signature: "thread_count() -> int", description: "Number of thread_run threads that are still running and have not been joined yet.", category: "concurrency" },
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
    let name = match NAMES.get(rel as usize) {
        Some(n) => *n,
        None => return Err(format!("unknown builtin id {}", rel)),
    };
    match name {
        "channel" => b_channel(&args),
        "send" => b_send(&args),
        "recv" => b_recv(&args),
        "try_recv" => b_try_recv(&args),
        "close_channel" => b_close_channel(&args),
        "thread_run" => b_thread_run(&args),
        "thread_join" => b_thread_join(&args),
        "thread_sleep" => b_thread_sleep(&args),
        "thread_count" => b_thread_count(&args),
        _ => Err(format!("unknown builtin id {}", rel)),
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

fn need_str(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

/// Lock a mutex, recovering the guard if a previous holder panicked: the
/// tables in this module only ever hold consistent state.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Relative id of a builtin in a sibling extension module.
fn json_rel(name: &str) -> Option<u8> {
    crate::builtins_json::names()
        .iter()
        .position(|n| *n == name)
        .map(|i| i as u8)
}

/// Serialize through the JSON module's `json_stringify`.
fn json_stringify(v: Value) -> Result<String, String> {
    let rel = json_rel("json_stringify")
        .ok_or_else(|| "internal: json_stringify is not registered".to_string())?;
    let out = crate::builtins_json::call(rel, vec![v])?;
    match out.as_str_ref() {
        Some(s) => Ok(s.to_string()),
        None => Err("internal: json_stringify returned a non-string".to_string()),
    }
}

/// Parse through the JSON module's `json_parse`.
fn json_parse(text: &str) -> Result<Value, String> {
    let rel = json_rel("json_parse")
        .ok_or_else(|| "internal: json_parse is not registered".to_string())?;
    crate::builtins_json::call(rel, vec![str_val(text.to_string())])
}

/// Serialize a value for cross-thread transfer, rewording the JSON error
/// under the calling builtin's name (`<name>: <reason>`).
fn transfer_out(name: &str, v: &Value) -> Result<String, String> {
    json_stringify(v.clone()).map_err(|e| {
        let reason = e
            .strip_prefix("json_stringify: ")
            .unwrap_or(e.as_str())
            .to_string();
        format!("{}: {}", name, reason)
    })
}

/// Parse a value received from a channel.
fn transfer_in(name: &str, text: &str) -> Result<Value, String> {
    json_parse(text).map_err(|e| {
        let reason = e
            .strip_prefix("json_parse: ")
            .unwrap_or(e.as_str())
            .to_string();
        format!("{}: corrupted channel payload: {}", name, reason)
    })
}

/// Render a Nova literal for the `THREAD_ARGS` injection: the same value
/// set as the JSON transfer model (no functions, no ranges, no non-finite
/// floats), depth-limited so cyclic arguments fail instead of overflowing
/// the stack.
const MAX_LITERAL_DEPTH: usize = 64;

fn to_nova_literal(name: &str, v: &Value, depth: usize) -> Result<String, String> {
    if depth > MAX_LITERAL_DEPTH {
        return Err(format!(
            "{}: arguments nest too deeply or are cyclic (limit {})",
            name, MAX_LITERAL_DEPTH
        ));
    }
    if v.is_nil() {
        return Ok("nil".to_string());
    }
    if let Some(b) = v.as_bool() {
        return Ok(if b { "true" } else { "false" }.to_string());
    }
    if let Some(i) = v.as_int() {
        return Ok(int_literal(i));
    }
    if let Some(f) = v.as_float() {
        return float_literal(name, f);
    }
    if let Some(s) = v.as_str_ref() {
        return Ok(nova_string(s));
    }
    if let Some(a) = v.as_array() {
        let items = a.borrow();
        let mut parts: Vec<String> = Vec::with_capacity(items.len());
        for item in items.iter() {
            parts.push(to_nova_literal(name, item, depth + 1)?);
        }
        return Ok(format!("[{}]", parts.join(", ")));
    }
    if let Some(m) = v.as_map() {
        let pairs = m.borrow();
        let mut parts: Vec<String> = Vec::with_capacity(pairs.len());
        for (k, val) in pairs.iter() {
            parts.push(format!(
                "{}: {}",
                to_nova_literal(name, k, depth + 1)?,
                to_nova_literal(name, val, depth + 1)?
            ));
        }
        return Ok(format!("{{{}}}", parts.join(", ")));
    }
    Err(format!(
        "{}: cannot transfer {} (only nil, bool, int, float, string, array and map values are supported)",
        name,
        v.type_name()
    ))
}

fn int_literal(i: i64) -> String {
    // i64::MIN has no positive literal (the lexer parses `9223372036854775808`
    // as an overflow), so it is spelled as an arithmetic expression.
    if i == i64::MIN {
        "(-9223372036854775807 - 1)".to_string()
    } else {
        i.to_string()
    }
}

fn float_literal(name: &str, f: f64) -> Result<String, String> {
    if !f.is_finite() {
        return Err(format!("{}: cannot transfer non-finite float", name));
    }
    let mut s = format!("{:?}", f);
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        s.push_str(".0");
    }
    Ok(s)
}

/// Quote a string as a Nova string literal (the lexer understands
/// `\\ \" \n \t \r \0`, and other characters pass through verbatim).
fn nova_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// channels
// ---------------------------------------------------------------------------

/// One mpsc channel pair. Payloads are JSON text: the only representation
/// that can legally cross a thread boundary (Nova values are `Rc`-based).
struct ChannelPair {
    /// `None` once the channel is closed.
    tx: Mutex<Option<Sender<String>>>,
    /// Held while `recv` blocks: serializes receivers of this channel.
    rx: Mutex<Receiver<String>>,
}

fn channels() -> &'static Mutex<HashMap<i64, Arc<ChannelPair>>> {
    static CHANNELS: OnceLock<Mutex<HashMap<i64, Arc<ChannelPair>>>> = OnceLock::new();
    CHANNELS.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_CHANNEL: AtomicI64 = AtomicI64::new(1);

fn channel_pair(name: &str, id: i64) -> Result<Arc<ChannelPair>, String> {
    let table = lock(channels());
    match table.get(&id) {
        Some(pair) => Ok(Arc::clone(pair)),
        None => Err(format!("{}: unknown channel id {}", name, id)),
    }
}

/// Core send: shared by the builtin and by tests that run on another thread.
fn channel_send_text(id: i64, text: String) -> Result<(), String> {
    let pair = channel_pair("send", id)?;
    let guard = lock(&pair.tx);
    match guard.as_ref() {
        Some(tx) => tx
            .send(text)
            .map_err(|_| format!("send: channel {} is closed", id)),
        None => Err(format!("send: channel {} is closed", id)),
    }
}

/// Core blocking receive.
fn channel_recv_text(name: &str, id: i64) -> Result<String, String> {
    let pair = channel_pair(name, id)?;
    let rx = lock(&pair.rx);
    rx.recv()
        .map_err(|_| format!("{}: channel {} is closed and empty", name, id))
}

/// Core non-blocking receive: `None` means "nothing queued yet".
fn channel_try_recv_text(name: &str, id: i64) -> Result<Option<String>, String> {
    let pair = channel_pair(name, id)?;
    let rx = lock(&pair.rx);
    match rx.try_recv() {
        Ok(text) => Ok(Some(text)),
        Err(TryRecvError::Empty) => Ok(None),
        Err(TryRecvError::Disconnected) => Err(format!("{}: channel {} is closed", name, id)),
    }
}

/// Core close: idempotent; dropping the sender wakes blocked receivers.
fn channel_close(id: i64) -> Result<(), String> {
    let pair = channel_pair("close_channel", id)?;
    let mut guard = lock(&pair.tx);
    *guard = None;
    Ok(())
}

fn b_channel(args: &[Value]) -> Result<Value, String> {
    arity("channel", args, 0)?;
    let (tx, rx) = mpsc::channel::<String>();
    let id = NEXT_CHANNEL.fetch_add(1, Ordering::Relaxed);
    let pair = Arc::new(ChannelPair {
        tx: Mutex::new(Some(tx)),
        rx: Mutex::new(rx),
    });
    lock(channels()).insert(id, pair);
    Ok(Value::Int(id))
}

fn b_send(args: &[Value]) -> Result<Value, String> {
    arity("send", args, 2)?;
    let id = need_int("send", &args[0])?;
    let text = transfer_out("send", &args[1])?;
    channel_send_text(id, text)?;
    Ok(Value::Nil)
}

fn b_recv(args: &[Value]) -> Result<Value, String> {
    arity("recv", args, 1)?;
    let id = need_int("recv", &args[0])?;
    let text = channel_recv_text("recv", id)?;
    transfer_in("recv", &text)
}

fn b_try_recv(args: &[Value]) -> Result<Value, String> {
    arity("try_recv", args, 1)?;
    let id = need_int("try_recv", &args[0])?;
    match channel_try_recv_text("try_recv", id)? {
        Some(text) => transfer_in("try_recv", &text),
        None => Ok(Value::Nil),
    }
}

fn b_close_channel(args: &[Value]) -> Result<Value, String> {
    arity("close_channel", args, 1)?;
    let id = need_int("close_channel", &args[0])?;
    channel_close(id)?;
    Ok(Value::Nil)
}

// ---------------------------------------------------------------------------
// threads
// ---------------------------------------------------------------------------

/// One `thread_run` handle: the result receiver (taken by `thread_join`)
/// plus the OS thread handle (joined once the result has arrived).
struct ThreadSlot {
    result: Mutex<Option<Receiver<String>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

fn threads() -> &'static Mutex<HashMap<i64, Arc<ThreadSlot>>> {
    static THREADS: OnceLock<Mutex<HashMap<i64, Arc<ThreadSlot>>>> = OnceLock::new();
    THREADS.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_THREAD: AtomicI64 = AtomicI64::new(1);

fn thread_slot(name: &str, id: i64) -> Result<Arc<ThreadSlot>, String> {
    let table = lock(threads());
    match table.get(&id) {
        Some(slot) => Ok(Arc::clone(slot)),
        None => Err(format!("{}: unknown thread handle {}", name, id)),
    }
}

/// Wrap thread source so its argument array is a global and its top-level
/// `return` becomes the captured result:
///
/// ```text
/// let THREAD_ARGS = <literal>;
/// fn __nova_thread_main() {
/// <source>
/// }
/// let __nova_thread_result = __nova_thread_main();
/// ```
fn wrap_source(arg_lit: &str, source: &str) -> String {
    let mut src = String::with_capacity(source.len() + arg_lit.len() + 160);
    src.push_str("let THREAD_ARGS = ");
    src.push_str(arg_lit);
    src.push_str(";\nfn __nova_thread_main() {\n");
    src.push_str(source);
    src.push_str("\n}\nlet __nova_thread_result = __nova_thread_main();\n");
    src
}

/// Build the JSON envelope `{"ok": true, "value": v}` or
/// `{"ok": false, "error": msg}`.
fn encode_envelope(
    ok: bool,
    value: Option<Value>,
    error: Option<String>,
) -> Result<String, String> {
    let m = Value::map();
    let cell = m
        .as_map()
        .ok_or_else(|| "internal: Value::map() did not back a map".to_string())?;
    map_set(&cell, str_val("ok".to_string()), Value::Bool(ok));
    if let Some(v) = value {
        map_set(&cell, str_val("value".to_string()), v);
    }
    if let Some(e) = error {
        map_set(&cell, str_val("error".to_string()), str_val(e));
    }
    json_stringify(m)
}

/// Body of the spawned thread: compile and run the wrapped source on a
/// fresh VM, then encode the outcome as JSON text for `thread_join`.
///
/// The compilation happens *inside* the child thread: a compiled `Program`
/// holds `Value`s (`Rc`) and is not `Send`, so only the source text may cross
/// the thread boundary. The pipeline mirrors `nova::compile` but is spelled
/// with module-level APIs so it works from both crate roots (the library and
/// the `nova` binary, which declares the modules itself).
fn run_thread_source(src: &str) -> String {
    let outcome: Result<Value, String> = (|| {
        let tokens = crate::lexer::lex(src)?;
        let stmts = crate::parser::parse_program(tokens)?;
        let stmts = crate::modules::expand(stmts, std::path::Path::new("."))?;
        let mut program = crate::compiler::compile(&stmts)?;
        if std::env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
            crate::optimizer::optimize(&mut program);
        }
        let mut machine = crate::vm::VM::new();
        machine.run_program(&program)?;
        Ok(machine
            .globals()
            .get("__nova_thread_result")
            .cloned()
            .unwrap_or(Value::Nil))
    })();
    let encoded = match outcome {
        Ok(v) => encode_envelope(true, Some(v), None)
            .map_err(|e| format!("thread result is not transferable: {}", e)),
        Err(e) => encode_envelope(false, None, Some(e)),
    };
    match encoded {
        Ok(json) => json,
        Err(e) => encode_envelope(false, None, Some(e)).unwrap_or_else(|_| {
            "{\"ok\":false,\"error\":\"thread result could not be encoded\"}".to_string()
        }),
    }
}

fn b_thread_run(args: &[Value]) -> Result<Value, String> {
    crate::capabilities::check(crate::capabilities::Perm::ThreadsCreate, "thread_run")?;
    if args.is_empty() || args.len() > 2 {
        return Err("thread_run expects 1 or 2 argument(s)".to_string());
    }
    let source = need_str("thread_run", &args[0])?;
    let arg_lit = match args.get(1) {
        Some(v) => {
            if v.as_array().is_none() {
                return Err(format!(
                    "thread_run expects an array of arguments, got {}",
                    v.type_name()
                ));
            }
            to_nova_literal("thread_run", v, 0)?
        }
        None => "[]".to_string(),
    };
    let id = NEXT_THREAD.fetch_add(1, Ordering::Relaxed);
    let src = wrap_source(&arg_lit, source.as_str());
    let (tx, rx) = mpsc::channel::<String>();
    let handle = std::thread::Builder::new()
        .name(format!("nova-thread-{}", id))
        .spawn(move || {
            let _ = tx.send(run_thread_source(&src));
        })
        .map_err(|e| format!("thread_run: cannot spawn thread: {}", e))?;
    lock(threads()).insert(
        id,
        Arc::new(ThreadSlot {
            result: Mutex::new(Some(rx)),
            handle: Mutex::new(Some(handle)),
        }),
    );
    Ok(Value::Int(id))
}

fn b_thread_join(args: &[Value]) -> Result<Value, String> {
    arity("thread_join", args, 1)?;
    let id = need_int("thread_join", &args[0])?;
    let slot = thread_slot("thread_join", id)?;
    let rx = lock(&slot.result)
        .take()
        .ok_or_else(|| format!("thread_join: thread {} was already joined", id))?;
    let text = rx
        .recv()
        .map_err(|_| format!("thread_join: thread {} terminated without a result", id))?;
    if let Some(handle) = lock(&slot.handle).take() {
        let _ = handle.join();
    }
    json_parse(&text).map_err(|e| format!("thread_join: bad result from thread {}: {}", id, e))
}

fn b_thread_sleep(args: &[Value]) -> Result<Value, String> {
    arity("thread_sleep", args, 1)?;
    let ms = need_int("thread_sleep", &args[0])?;
    if ms < 0 {
        return Err(format!(
            "thread_sleep: milliseconds must be non-negative, got {}",
            ms
        ));
    }
    std::thread::sleep(Duration::from_millis(ms as u64));
    Ok(Value::Nil)
}

fn b_thread_count(args: &[Value]) -> Result<Value, String> {
    arity("thread_count", args, 0)?;
    let table = lock(threads());
    let live = table
        .values()
        .filter(|slot| match &*lock(&slot.handle) {
            Some(handle) => !handle.is_finished(),
            None => false,
        })
        .count();
    Ok(Value::Int(live as i64))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::map_get;

    /// Thread-table tests are serialized so `thread_count` assertions cannot
    /// race with threads spawned by sibling tests in this module.
    static THREAD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn thread_test_guard() -> MutexGuard<'static, ()> {
        THREAD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn i(x: i64) -> Value {
        Value::Int(x)
    }
    fn arr(xs: Vec<Value>) -> Value {
        Value::Array(Rc::new(std::cell::RefCell::new(xs)))
    }
    /// Build a map from pairs through the frozen Map API only.
    fn m(pairs: Vec<(Value, Value)>) -> Value {
        let v = Value::map();
        let cell = v.as_map().expect("Value::map() must back a map");
        for (k, val) in pairs {
            map_set(&cell, k, val);
        }
        v
    }
    /// Look a string key up through the frozen Map API only.
    fn mget(v: &Value, key: &str) -> Option<Value> {
        let cell = v.as_map().expect("expected a map");
        map_get(&cell, &s(key))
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
    fn int(v: Value) -> i64 {
        v.as_int().expect("expected int")
    }
    fn boolean(v: &Value) -> bool {
        v.as_bool().expect("expected bool")
    }
    fn text(v: &Value) -> String {
        v.as_str().expect("expected string").as_str().to_string()
    }
    fn join(h: i64) -> Value {
        ok("thread_join", vec![i(h)])
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 9, "expected 9 concurrency builtins");
        assert_eq!(
            ns,
            &[
                "channel",
                "send",
                "recv",
                "try_recv",
                "close_channel",
                "thread_run",
                "thread_join",
                "thread_sleep",
                "thread_count"
            ]
        );
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}'", n);
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "concurrency", "category of {}", n);
        }
        assert_eq!(seen.len(), 9);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(9, vec![]).unwrap_err(), "unknown builtin id 9");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
        assert_eq!(err("channel", vec![i(1)]), "channel expects 0 argument(s)");
        assert_eq!(err("thread_count", vec![i(1)]), "thread_count expects 0 argument(s)");
        for n in ["send", "recv", "try_recv", "close_channel", "thread_join"] {
            let e = err(n, vec![]);
            assert!(e.starts_with(n) && e.contains(" expects "), "zero-arg error for {}: {}", n, e);
            let e = err(n, vec![i(1), i(2), i(3)]);
            assert!(e.starts_with(n) && e.contains(" expects "), "excess-arg error for {}: {}", n, e);
        }
        assert_eq!(err("thread_run", vec![]), "thread_run expects 1 or 2 argument(s)");
        assert_eq!(
            err("thread_run", vec![s("return 1;"), i(1)]),
            "thread_run expects an array of arguments, got int"
        );
        assert_eq!(err("thread_sleep", vec![]), "thread_sleep expects 1 argument(s)");
        assert_eq!(err("send", vec![s("x"), i(1)]), "send expects an int, got string");
        assert_eq!(err("thread_run", vec![i(1)]), "thread_run expects a string, got int");
        assert_eq!(err("recv", vec![i(999_999)]), "recv: unknown channel id 999999");
        assert_eq!(err("thread_join", vec![i(999_999)]), "thread_join: unknown thread handle 999999");
    }

    // ----- channels ---------------------------------------------------------

    #[test]
    fn channel_send_recv_roundtrip() {
        let ch = int(ok("channel", vec![]));
        assert!(ch >= 1);
        assert!(ok("send", vec![i(ch), s("hello")]).is_nil());
        assert_eq!(text(&ok("recv", vec![i(ch)])), "hello");
        assert!(ok("send", vec![i(ch), i(42)]).is_nil());
        assert_eq!(int(ok("recv", vec![i(ch)])), 42);
        // ids are distinct
        let ch2 = int(ok("channel", vec![]));
        assert!(ch2 > ch);
    }

    #[test]
    fn json_transfer_roundtrip() {
        let ch = int(ok("channel", vec![]));
        let original = m(vec![
            (s("s"), s("text \"quoted\"\nline")),
            (s("n"), i(-7)),
            (s("f"), Value::Float(2.5)),
            (s("b"), Value::Bool(true)),
            (s("nil"), Value::Nil),
            (s("arr"), arr(vec![i(1), s("two"), Value::Float(0.25)])),
            (s("nested"), m(vec![(s("k"), arr(vec![Value::Bool(false)]))])),
        ]);
        ok("send", vec![i(ch), original.clone()]);
        let back = ok("recv", vec![i(ch)]);
        assert!(back.eq_value(&original), "roundtrip mismatch: {}", back.display());
        // try_recv is empty right now
        assert!(ok("try_recv", vec![i(ch)]).is_nil());
    }

    #[test]
    fn transfer_rejects_functions() {
        let ch = int(ok("channel", vec![]));
        let e = err("send", vec![i(ch), Value::Builtin(0)]);
        assert!(e.starts_with("send: "), "{}", e);
        assert!(e.contains("cannot serialize builtin"), "{}", e);
        let e = err("send", vec![i(ch), Value::Function(0)]);
        assert!(e.starts_with("send: ") && e.contains("cannot serialize function"), "{}", e);
        // Nothing was queued by the failed sends.
        assert!(ok("try_recv", vec![i(ch)]).is_nil());
    }

    #[test]
    fn closed_channel_errors() {
        let ch = int(ok("channel", vec![]));
        ok("send", vec![i(ch), s("last")]);
        assert!(ok("close_channel", vec![i(ch)]).is_nil());
        // idempotent
        assert!(ok("close_channel", vec![i(ch)]).is_nil());
        // buffered value is still delivered
        assert_eq!(text(&ok("recv", vec![i(ch)])), "last");
        // then everything reports the closure
        let e = err("recv", vec![i(ch)]);
        assert!(e.starts_with("recv: ") && e.contains("closed"), "{}", e);
        let e = err("try_recv", vec![i(ch)]);
        assert!(e.starts_with("try_recv: ") && e.contains("closed"), "{}", e);
        let e = err("send", vec![i(ch), s("x")]);
        assert!(e.starts_with("send: ") && e.contains("closed"), "{}", e);
    }

    #[test]
    fn cross_thread_send() {
        // The payload crosses a real thread boundary as JSON text: the child
        // thread (which cannot hold a Nova Value - values are !Send) sends
        // through the same core helpers the `send` builtin uses.
        let ch = int(ok("channel", vec![]));
        let worker = std::thread::spawn(move || {
            channel_send_text(ch, "{\"from\":\"child\",\"n\":7}".to_string())
                .expect("send from child thread");
        });
        let v = ok("recv", vec![i(ch)]);
        worker.join().expect("worker thread");
        assert_eq!(text(&mget(&v, "from").expect("from")), "child");
        assert_eq!(int(mget(&v, "n").expect("n")), 7);
    }

    #[test]
    fn recv_wakes_on_close() {
        let ch = int(ok("channel", vec![]));
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            channel_close(ch).expect("close from child thread");
        });
        let started = std::time::Instant::now();
        let e = err("recv", vec![i(ch)]);
        assert!(e.starts_with("recv: ") && e.contains("closed"), "{}", e);
        closer.join().expect("closer thread");
        assert!(started.elapsed() >= Duration::from_millis(20));
    }

    // ----- threads ----------------------------------------------------------

    #[test]
    fn thread_run_join_value() {
        let _g = thread_test_guard();
        let h = int(ok("thread_run", vec![s("return 1 + 2;")]));
        let out = join(h);
        assert!(boolean(&mget(&out, "ok").expect("ok")));
        assert_eq!(int(mget(&out, "value").expect("value")), 3);
    }

    #[test]
    fn thread_run_args_literal() {
        let _g = thread_test_guard();
        let h = int(ok(
            "thread_run",
            vec![s("return THREAD_ARGS[0] + THREAD_ARGS[1];"), arr(vec![i(20), i(22)])],
        ));
        let out = join(h);
        assert!(boolean(&mget(&out, "ok").expect("ok")));
        assert_eq!(int(mget(&out, "value").expect("value")), 42);
        // default args: []
        let h = int(ok("thread_run", vec![s("return len(THREAD_ARGS);")]));
        let out = join(h);
        assert_eq!(int(mget(&out, "value").expect("value")), 0);
    }

    #[test]
    fn thread_run_args_escaping_and_maps() {
        let _g = thread_test_guard();
        let tricky = "a\"b\\c\n\tz";
        let h = int(ok(
            "thread_run",
            vec![s("return THREAD_ARGS[0];"), arr(vec![s(tricky)])],
        ));
        let out = join(h);
        assert_eq!(text(&mget(&out, "value").expect("value")), tricky);
        let h = int(ok(
            "thread_run",
            vec![s("return THREAD_ARGS[0][\"k\"];"), arr(vec![m(vec![(s("k"), i(7))])])],
        ));
        let out = join(h);
        assert_eq!(int(mget(&out, "value").expect("value")), 7);
    }

    #[test]
    fn thread_run_source_with_functions() {
        let _g = thread_test_guard();
        let src = "fn double(n) { return n * 2; }\nfn main() { return double(21); }\nreturn main();";
        let h = int(ok("thread_run", vec![s(src)]));
        let out = join(h);
        assert!(boolean(&mget(&out, "ok").expect("ok")));
        assert_eq!(int(mget(&out, "value").expect("value")), 42);
    }

    #[test]
    fn thread_run_error_report() {
        let _g = thread_test_guard();
        let h = int(ok("thread_run", vec![s("throw \"boom\";")]));
        let out = join(h);
        assert!(!boolean(&mget(&out, "ok").expect("ok")));
        let msg = text(&mget(&out, "error").expect("error"));
        assert!(msg.contains("boom"), "{}", msg);
    }

    #[test]
    fn thread_run_compile_error_report() {
        let _g = thread_test_guard();
        let h = int(ok("thread_run", vec![s("let = ;")]));
        let out = join(h);
        assert!(!boolean(&mget(&out, "ok").expect("ok")));
        assert!(mget(&out, "error").is_some());
    }

    #[test]
    fn thread_run_result_not_transferable() {
        let _g = thread_test_guard();
        let h = int(ok("thread_run", vec![s("return print;")]));
        let out = join(h);
        assert!(!boolean(&mget(&out, "ok").expect("ok")));
        let msg = text(&mget(&out, "error").expect("error"));
        assert!(msg.contains("not transferable"), "{}", msg);
    }

    #[test]
    fn thread_join_twice() {
        let _g = thread_test_guard();
        let h = int(ok("thread_run", vec![s("return 5;")]));
        let _ = join(h);
        let e = err("thread_join", vec![i(h)]);
        assert!(e.contains("already joined"), "{}", e);
    }

    #[test]
    fn thread_count_tracks_live_threads() {
        let _g = thread_test_guard();
        let before = int(ok("thread_count", vec![]));
        let h = int(ok("thread_run", vec![s("sleep_ms(150); return 0;")]));
        let during = int(ok("thread_count", vec![]));
        assert!(during >= before + 1, "during {} before {}", during, before);
        let out = join(h);
        assert!(boolean(&mget(&out, "ok").expect("ok")));
        let after = int(ok("thread_count", vec![]));
        assert_eq!(after, before);
    }

    #[test]
    fn thread_sleep_blocks_and_validates() {
        let started = std::time::Instant::now();
        assert!(ok("thread_sleep", vec![i(20)]).is_nil());
        assert!(started.elapsed() >= Duration::from_millis(15));
        let e = err("thread_sleep", vec![i(-1)]);
        assert!(e.contains("non-negative"), "{}", e);
    }
}
