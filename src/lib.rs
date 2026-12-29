//! Nova — embeddable scripting language + bytecode compiler and VM.
//!
//! The `nova` binary (src/main.rs) is a thin CLI over the same modules exposed
//! here. Add this crate as a path dependency to embed Nova in a Rust program:
//!
//! ```rust,ignore
//! let mut engine = nova::Engine::new();
//! engine.eval("let x = 6 * 7;")?;
//! assert_eq!(engine.get("x").unwrap().display(), "42");
//! ```

pub mod ast;
pub mod builtin_types;
pub mod builtins;
pub mod builtins_crypto;
pub mod builtins_encode;
pub mod builtins_io;
pub mod builtins_json;
pub mod builtins_map;
pub mod builtins_mathx;
pub mod builtins_re;
pub mod builtins_fmtx;
pub mod builtins_path;
pub mod builtins_time;
pub mod builtins_system;
pub mod builtins_bits;
pub mod builtins_net;
pub mod builtins_misc;
pub mod builtins_http;
pub mod builtins_threads;
pub mod builtins_zip;
pub mod capabilities;
pub mod diagnostics;
pub mod bytecode;
pub mod codegen_c;
pub mod codegen_wasm;
pub mod compiler;
pub mod docgen;
pub mod fmt;
pub mod lexer;
pub mod modules;
pub mod optimizer;
pub mod parser;
pub mod repl;
pub mod serialize;
pub mod testrunner;
pub mod typecheck;
pub mod value;
pub mod vm;

use value::Value;
use vm::VM;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Lex, parse, compile and (unless `NOVA_NO_OPT=1`) optimize a Nova source
/// string into a runnable [`bytecode::Program`]. Imports resolve relative to
/// the current directory.
pub fn compile(src: &str) -> Result<bytecode::Program, String> {
    compile_with_base(src, std::path::Path::new("."))
}

/// [`compile`] with an explicit base directory for `import` resolution.
fn compile_with_base(src: &str, base: &std::path::Path) -> Result<bytecode::Program, String> {
    let tokens = lexer::lex(src)?;
    let stmts = parser::parse_program(tokens)?;
    let stmts = modules::expand(stmts, base)?;
    typecheck::check_or_error(&stmts)?;
    let mut program = compiler::compile(&stmts)?;
    if std::env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
        optimizer::optimize(&mut program);
    }
    Ok(program)
}

fn compile_with_base_and_caps(
    src: &str,
    base: &std::path::Path,
    cap_ctx: &Arc<capabilities::CapContext>,
) -> Result<bytecode::Program, String> {
    let tokens = lexer::lex(src)?;
    let stmts = parser::parse_program(tokens)?;
    let stmts = modules::expand_with_caps(stmts, base, cap_ctx)?;
    typecheck::check_or_error(&stmts)?;
    let mut program = compiler::compile(&stmts)?;
    if std::env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
        optimizer::optimize(&mut program);
    }
    Ok(program)
}

/// Compile and execute `src` on a fresh VM. Returns the VM so the caller can
/// inspect globals that survived the run.
pub fn run(src: &str) -> Result<VM, String> {
    let program = compile(src)?;
    let mut machine = VM::new();
    machine.run_program(&program)?;
    Ok(machine)
}

/// A persistent Nova interpreter session: globals and functions survive
/// across [`Engine::eval`] calls (the same engine the REPL is built on).
pub struct Engine {
    vm: VM,
}

impl Engine {
    /// Create an empty session with all builtins registered.
    pub fn new() -> Engine {
        Engine { vm: VM::new() }
    }

    /// Compile and run `src` in this session.
    pub fn eval(&mut self, src: &str) -> Result<(), String> {
        let program =
            compile_with_base_and_caps(src, std::path::Path::new("."), self.vm.cap_context())?;
        self.vm.run_program(&program)
    }

    /// Read a global variable by name.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.vm.globals().get(name)
    }

    /// Read-only access to the underlying VM (globals, loaded chunks).
    pub fn vm(&self) -> &VM {
        &self.vm
    }

    // ------------------------------------------------------------------
    // v2 embedding API
    // ------------------------------------------------------------------

    /// Invoke the global callable `name` with `args` and return its result.
    ///
    /// Arguments are serialized back to Nova literals, so only `nil`, `bool`,
    /// `int`, `float`, `string`, `range` and (nested) `array` / `map` values
    /// are accepted; function/closure/builtin arguments return an error.
    /// Aggregate arguments are copied by value: mutations inside the callee
    /// are not visible to the caller's originals. The result is a shared
    /// handle (`Rc`) for aggregate values, not a deep copy.
    ///
    /// The invocation goes through the compiler: the engine evaluates
    /// `let __nova_r = name(__nova_a0, ...);` and reads `__nova_r` back from
    /// the globals. Those temporary globals remain in the session afterwards
    /// (they are overwritten by the next call).
    pub fn call(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        if !is_identifier(name) {
            return Err(format!("call: '{}' is not a valid Nova identifier", name));
        }
        let callee = self
            .vm
            .globals()
            .get(name)
            .cloned()
            .ok_or_else(|| format!("call: no global named '{}'", name))?;
        if let Some(idx) = callee.as_function() {
            // Named functions live in the chunk table; closure handles index
            // a private VM table we cannot inspect, so their arity is left to
            // the VM's own call checks.
            if let Some(chunk) = self.vm.chunks().get(idx) {
                let arity = chunk.arity as usize;
                if arity != args.len() {
                    return Err(format!(
                        "call: '{}' expects {} argument(s), got {}",
                        name,
                        arity,
                        args.len()
                    ));
                }
            }
        } else if callee.as_builtin().is_none() {
            return Err(format!(
                "call: '{}' is not callable (has type {})",
                name,
                callee.type_name()
            ));
        }
        let mut src = String::new();
        let mut binds: Vec<String> = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let lit = value_literal(arg)
                .map_err(|e| format!("call '{}': argument {}: {}", name, i, e))?;
            let var = format!("__nova_a{}", i);
            src.push_str(&format!("let {} = {};\n", var, lit));
            binds.push(var);
        }
        src.push_str(&format!("let __nova_r = {}({});\n", name, binds.join(", ")));
        self.eval(&src)?;
        self.vm
            .globals()
            .get("__nova_r")
            .cloned()
            .ok_or_else(|| "call: internal error: result was not bound".to_string())
    }

    /// Read a global variable by name, returning an owned snapshot.
    pub fn get_global(&self, name: &str) -> Option<Value> {
        self.vm.globals().get(name).cloned()
    }

    /// Snapshot of every global (user definitions and builtins), sorted by
    /// name.
    pub fn globals(&self) -> Vec<(String, Value)> {
        let mut out: Vec<(String, Value)> = self
            .vm
            .globals()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Every compiled function chunk as `(name, arity)`, in definition order.
    ///
    /// The program entry chunk (`<main>`) is excluded. Lambdas appear as
    /// `<closure@LINE>`; a redefined function appears once per compiled
    /// definition.
    pub fn functions(&self) -> Vec<(String, usize)> {
        self.vm
            .chunks()
            .iter()
            .filter(|c| c.name != "<main>")
            .map(|c| (c.name.clone(), c.arity as usize))
            .collect()
    }

    /// Read, import-expand and run a Nova source file in this session.
    ///
    /// `import` statements resolve relative to the file's directory (like the
    /// CLI), and the file's definitions persist for later `eval` / `call`.
    pub fn eval_file(&mut self, path: &str) -> Result<(), String> {
        let src = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read '{}': {}", path, e))?;
        let src = src.trim_start_matches('\u{feff}');
        let base = std::path::Path::new(path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let program = compile_with_base_and_caps(src, base, self.vm.cap_context())?;
        self.vm.run_program(&program)
    }

    /// Drop all session state: a fresh VM with the builtins registered and
    /// nothing else (no user globals, no loaded chunks).
    pub fn reset(&mut self) {
        self.vm = VM::new();
    }

    // ------------------------------------------------------------------
    // v3 embedding API: limits, interrupts, output capture
    // ------------------------------------------------------------------

    /// Set (or clear, with `None`) the instruction budget for later runs.
    ///
    /// The counter is cumulative per session (see [`vm::VM::set_op_limit`]),
    /// so the limit guards the session's total instruction count, not each
    /// run separately. A run that hits it returns an `operation limit
    /// exceeded` error that Nova code cannot catch.
    pub fn set_op_limit(&mut self, limit: Option<u64>) {
        self.vm.set_op_limit(limit);
    }

    /// Set (or clear, with `None`) a wall-clock deadline in milliseconds
    /// from now; it persists across runs like [`Engine::set_op_limit`]. A run
    /// that passes it returns a `time limit exceeded` error (checked every
    /// 1024 instructions) that Nova code cannot catch.
    pub fn set_deadline_ms(&mut self, ms: Option<u64>) {
        match ms {
            Some(ms) => self
                .vm
                .set_deadline(Some(Instant::now() + Duration::from_millis(ms))),
            None => self.vm.set_deadline(None),
        }
    }

    /// Attach a shared flag that aborts the next run with an `interrupted`
    /// error once raised. The flag is polled every 1024 instructions and
    /// never cleared by the engine: lower it from the owning thread to let
    /// later runs proceed.
    pub fn set_interrupt(&mut self, flag: Arc<AtomicBool>) {
        self.vm.set_interrupt(flag);
    }

    /// Redirect `print` output into a buffer (`on == true`) or back to
    /// stdout; drain it with [`Engine::take_output`].
    pub fn set_output_capture(&mut self, on: bool) {
        self.vm.set_output_capture(on);
    }

    /// Drain and return what `print` emitted while capture was on (each
    /// printed line followed by `\n`). Empty when nothing is pending.
    pub fn take_output(&self) -> String {
        self.vm.take_output()
    }

    /// Evaluate `src` with output capture enabled and return what it printed.
    ///
    /// The buffer is emptied first, so the result holds only this eval's
    /// output; capture is turned off afterwards even when `src` fails (the
    /// error is returned as-is and any partial output is dropped).
    pub fn eval_capture(&mut self, src: &str) -> Result<String, String> {
        let _ = self.vm.take_output();
        self.vm.set_output_capture(true);
        let result = self.eval(src);
        self.vm.set_output_capture(false);
        let out = self.vm.take_output();
        result.map(|_| out)
    }

    // ------------------------------------------------------------------
    // v4 embedding API: per-VM capabilities, directory roots & mem cap
    // ------------------------------------------------------------------

    /// Configure the six runtime capabilities for this session only.
    pub fn set_capabilities(&mut self, caps: capabilities::Caps) {
        self.vm.set_capabilities(caps);
    }

    /// Return the active capability profile for this session.
    pub fn capabilities(&self) -> capabilities::Caps {
        self.vm.capabilities()
    }

    /// Restrict `fs.read` (including `import` and `path_absolute`) to paths
    /// inside `roots`. An empty `Vec` leaves reads unrestricted when
    /// `fs_read` is enabled.
    pub fn set_fs_read_roots(&mut self, roots: Vec<std::path::PathBuf>) {
        self.vm.set_fs_read_roots(roots);
    }

    /// Restrict `fs.write` to paths inside `roots`. An empty `Vec` leaves
    /// writes unrestricted when `fs_write` is enabled.
    pub fn set_fs_write_roots(&mut self, roots: Vec<std::path::PathBuf>) {
        self.vm.set_fs_write_roots(roots);
    }

    /// Enable or disable per-VM capability audit recording.
    pub fn set_audit_caps(&mut self, on: bool) {
        self.vm.set_audit_caps(on);
    }

    /// Return this session's capability audit report as JSON.
    pub fn audit_caps_json(&self) -> String {
        self.vm.audit_caps_json()
    }

    /// Set (or clear, with `None`) a hard VM live-heap memory cap in bytes.
    /// Exceeding it aborts execution with an uncatchable `memory limit exceeded`
    /// error.
    pub fn set_mem_limit(&mut self, bytes: Option<usize>) {
        self.vm.set_mem_limit(bytes);
    }
}

impl Default for Engine {
    fn default() -> Self {
        Engine::new()
    }
}

/// Nova identifier shape (`[A-Za-z_][A-Za-z0-9_]*`), i.e. a name the compiler
/// accepts as a call target.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Guards against unbounded recursion on cyclic arrays/maps.
const MAX_LITERAL_DEPTH: usize = 64;

/// Serialize a runtime value back to a Nova source literal.
fn value_literal(v: &Value) -> Result<String, String> {
    value_literal_depth(v, 0)
}

fn value_literal_depth(v: &Value, depth: usize) -> Result<String, String> {
    if depth > MAX_LITERAL_DEPTH {
        return Err("value nests too deeply (possible cycle)".to_string());
    }
    if v.is_nil() {
        return Ok("nil".to_string());
    }
    if let Some(b) = v.as_bool() {
        return Ok(if b { "true" } else { "false" }.to_string());
    }
    if let Some(i) = v.as_int() {
        // i64::MIN cannot be written as a literal (its magnitude overflows
        // i64 at lex time), so express it arithmetically.
        return Ok(if i == i64::MIN {
            "(-9223372036854775807 - 1)".to_string()
        } else {
            i.to_string()
        });
    }
    if let Some(f) = v.as_float() {
        if !f.is_finite() {
            return Err(format!("cannot serialize non-finite float ({})", f));
        }
        let mut s = format!("{:?}", f);
        // `{:?}` may print an integral float without a decimal point or
        // exponent on some values; force the lexer to see a float.
        if !s.contains('.') && !s.contains('e') && !s.contains('E') {
            s.push_str(".0");
        }
        return Ok(s);
    }
    if let Some(s) = v.as_str() {
        return Ok(quote_str(s.as_str()));
    }
    if let Some((a, b)) = v.as_range() {
        return Ok(format!("({}..{})", a, b));
    }
    if let Some(arr) = v.as_array() {
        let items: Vec<Value> = arr.borrow().clone();
        let mut parts = Vec::with_capacity(items.len());
        for item in &items {
            parts.push(value_literal_depth(item, depth + 1)?);
        }
        return Ok(format!("[{}]", parts.join(", ")));
    }
    if let Some(map) = v.as_map() {
        let pairs: Vec<(Value, Value)> = map.borrow().clone();
        let mut parts = Vec::with_capacity(pairs.len());
        for (k, val) in &pairs {
            parts.push(format!(
                "{}: {}",
                value_literal_depth(k, depth + 1)?,
                value_literal_depth(val, depth + 1)?
            ));
        }
        return Ok(format!("{{{}}}", parts.join(", ")));
    }
    Err(format!(
        "cannot serialize a {} value (supported: nil, bool, int, float, string, range, array, map)",
        v.type_name()
    ))
}

/// Quote `s` as a Nova string literal (plain double-quoted, so `{` / `}`
/// need no escaping). Only `\\`, `"` and the whitespace escapes are escaped;
/// every other character is emitted verbatim, which the lexer accepts.
fn quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn compile_ok_and_err() {
        let p = match compile("let a = 1 + 2;") {
            Ok(p) => p,
            Err(e) => panic!("expected ok, got: {}", e),
        };
        assert!(!p.chunks.is_empty());
        let e = match compile("let a = ;") {
            Ok(_) => panic!("expected a parse error"),
            Err(e) => e,
        };
        assert!(e.contains("line 1"), "{}", e);
    }

    #[test]
    fn run_returns_vm_with_globals() {
        let vm = run("let answer = 40 + 2;").unwrap();
        let v = vm.globals().get("answer").expect("answer global");
        assert_eq!(v.as_int(), Some(42));
    }

    #[test]
    fn engine_keeps_state_across_evals() {
        let mut e = Engine::new();
        e.eval("let a = 5;").unwrap();
        e.eval("a += 10;").unwrap();
        assert_eq!(e.get("a").unwrap().as_int(), Some(15));
        e.eval("fn sq(x) { return x * x; }").unwrap();
        e.eval("let b = sq(a);").unwrap();
        assert_eq!(e.get("b").unwrap().as_int(), Some(225));
    }

    #[test]
    fn engine_propagates_errors_and_survives() {
        let mut e = Engine::new();
        let err = e.eval("let z = 1 / 0;").unwrap_err();
        assert!(err.contains("division by zero"), "{}", err);
        e.eval("let ok = 1;").unwrap();
        assert_eq!(e.get("ok").unwrap().as_int(), Some(1));
    }

    #[test]
    fn maps_and_json_roundtrip_through_engine() {
        let mut e = Engine::new();
        e.eval("let m = {\"k\": [1, 2], \"n\": 3};").unwrap();
        e.eval("let s = json_stringify(m);").unwrap();
        assert_eq!(e.get("s").unwrap().display(), "{\"k\":[1,2],\"n\":3}");
        e.eval("let back = json_parse(s);").unwrap();
        e.eval("let ok = back[\"n\"] == 3;").unwrap();
        assert_eq!(e.get("ok").unwrap().as_bool(), Some(true));
    }

    // ---------------- v2 embedding API ----------------

    fn arr(items: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(items)))
    }

    fn map_of(pairs: Vec<(Value, Value)>) -> Value {
        Value::Map(Rc::new(RefCell::new(pairs)))
    }

    fn s(text: &str) -> Value {
        Value::Str(Rc::new(text.to_string()))
    }

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "nova_embed_{}_{}_{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn call_roundtrips_every_serializable_arg_type() {
        let mut e = Engine::new();
        e.eval("fn echo(x) { return x; }").unwrap();
        let cases = vec![
            Value::Nil,
            Value::Bool(true),
            Value::Bool(false),
            Value::Int(0),
            Value::Int(-7),
            Value::Int(i64::MAX),
            Value::Int(i64::MIN),
            Value::Float(0.1),
            Value::Float(-2.5),
            Value::Float(1.0),
            s("hi \"nova\"\\ \n\t end"),
            Value::Range(2, 9),
            arr(vec![Value::Int(1), s("two"), Value::Float(3.5)]),
            map_of(vec![
                (s("k"), Value::Int(1)),
                (s("n"), arr(vec![Value::Bool(true), Value::Nil])),
            ]),
            arr(vec![]),
            map_of(vec![]),
        ];
        for arg in cases {
            let got = match e.call("echo", vec![arg.clone()]) {
                Ok(v) => v,
                Err(err) => panic!("call failed for {}: {}", arg.display(), err),
            };
            assert!(
                got.eq_value(&arg),
                "expected {} got {}",
                arg.display(),
                got.display()
            );
        }
    }

    #[test]
    fn call_invokes_builtins_closures_and_nil_returns() {
        let mut e = Engine::new();
        e.eval("let nums = [1, 2, 3];").unwrap();
        let nums = e.get_global("nums").unwrap();
        assert_eq!(e.call("len", vec![nums]).unwrap().as_int(), Some(3));
        e.eval("let inc = fn(x) { return x + 1; };").unwrap();
        assert_eq!(
            e.call("inc", vec![Value::Int(41)]).unwrap().as_int(),
            Some(42)
        );
        e.eval("fn nop() { }").unwrap();
        assert!(e.call("nop", vec![]).unwrap().is_nil());
    }

    #[test]
    fn call_reports_clear_errors() {
        let mut e = Engine::new();
        let err = e.call("missing", vec![]).unwrap_err();
        assert!(err.contains("no global named 'missing'"), "{}", err);
        let err = e.call("not an ident", vec![]).unwrap_err();
        assert!(err.contains("not a valid Nova identifier"), "{}", err);

        e.eval("let x = 5;").unwrap();
        let err = e.call("x", vec![]).unwrap_err();
        assert!(
            err.contains("not callable") && err.contains("int"),
            "{}",
            err
        );

        e.eval("fn add(a, b) { return a + b; }").unwrap();
        let err = e.call("add", vec![Value::Int(1)]).unwrap_err();
        assert!(err.contains("expects 2 argument(s), got 1"), "{}", err);

        e.eval("fn id(x) { return x; }").unwrap();
        let f = e.get_global("add").unwrap();
        let err = e.call("id", vec![f]).unwrap_err();
        assert!(err.contains("cannot serialize a function value"), "{}", err);
        let b = e.get_global("len").unwrap();
        let err = e.call("id", vec![b]).unwrap_err();
        assert!(err.contains("cannot serialize a builtin value"), "{}", err);
        let err = e.call("id", vec![Value::Float(f64::NAN)]).unwrap_err();
        assert!(err.contains("non-finite"), "{}", err);

        e.eval("fn boom() { return 1 / 0; }").unwrap();
        let err = e.call("boom", vec![]).unwrap_err();
        assert!(err.contains("division by zero"), "{}", err);

        // The session survives failed calls.
        assert_eq!(
            e.call("add", vec![Value::Int(2), Value::Int(3)])
                .unwrap()
                .as_int(),
            Some(5)
        );
    }

    #[test]
    fn globals_are_sorted_snapshots() {
        let mut e = Engine::new();
        e.eval("let zz = 1; let aa = 2;").unwrap();
        let g = e.globals();
        assert!(g.windows(2).all(|w| w[0].0 <= w[1].0), "not sorted");
        assert_eq!(e.get_global("aa").unwrap().as_int(), Some(2));
        assert!(e.get_global("nope").is_none());
        assert!(g
            .iter()
            .any(|(n, v)| n == "print" && v.as_builtin().is_some()));
        assert!(g.iter().any(|(n, _)| n == "zz"));
    }

    #[test]
    fn functions_lists_chunks_with_arity() {
        let mut e = Engine::new();
        assert!(e.functions().is_empty());
        e.eval("fn add(a, b) { return a + b; }").unwrap();
        e.eval("let inc = fn(x) { return x + 1; };").unwrap();
        let fns = e.functions();
        assert!(fns.iter().any(|(n, a)| n == "add" && *a == 2), "{:?}", fns);
        assert!(
            fns.iter().any(|(n, a)| n.starts_with("<closure@") && *a == 1),
            "{:?}",
            fns
        );
        assert!(fns.iter().all(|(n, _)| n != "<main>"));
    }

    #[test]
    fn eval_file_reads_expands_imports_and_runs() {
        let dir = tmp_dir("evalfile");
        std::fs::write(
            dir.join("util.nova"),
            "fn from_mod(x) { return x * 10; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("main.nova"),
            "import \"util.nova\";\nlet y = from_mod(4);\nfn local(a) { return a + 1; }\n",
        )
        .unwrap();
        let mut e = Engine::new();
        e.eval_file(dir.join("main.nova").to_str().unwrap())
            .unwrap();
        assert_eq!(e.get_global("y").unwrap().as_int(), Some(40));
        assert!(e.functions().iter().any(|(n, a)| n == "local" && *a == 1));
        assert_eq!(
            e.call("from_mod", vec![Value::Int(3)]).unwrap().as_int(),
            Some(30)
        );
        let err = e
            .eval_file(dir.join("missing.nova").to_str().unwrap())
            .unwrap_err();
        assert!(err.contains("cannot read"), "{}", err);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reset_drops_state_but_keeps_builtins() {
        let mut e = Engine::new();
        e.eval("let a = 1; fn f() { return a; }").unwrap();
        assert!(e.get_global("a").is_some());
        e.reset();
        assert!(e.get_global("a").is_none());
        assert!(e.functions().is_empty());
        e.eval("let b = len([1, 2, 3]);").unwrap();
        assert_eq!(e.get_global("b").unwrap().as_int(), Some(3));
        assert_eq!(
            e.call("str", vec![Value::Int(7)]).unwrap().display(),
            "7"
        );
    }

    // ---------------- v3 embedding API: limits, interrupts, capture ----------------

    #[test]
    fn engine_op_limit_stops_run_and_can_be_cleared() {
        let mut e = Engine::new();
        e.set_op_limit(Some(10_000));
        let err = e
            .eval("let i = 0; while true { i = i + 1 }")
            .unwrap_err();
        assert!(err.contains("operation limit exceeded"), "{}", err);
        // The session survives the abort and runs again once cleared.
        e.set_op_limit(None);
        e.eval("let ok = 1 + 1;").unwrap();
        assert_eq!(e.get("ok").unwrap().as_int(), Some(2));
    }

    #[test]
    fn engine_deadline_ms_stops_run_and_can_be_cleared() {
        let mut e = Engine::new();
        e.set_deadline_ms(Some(50));
        let err = e
            .eval("let x = 0; while x < 20000000 { x = x + 1 }")
            .unwrap_err();
        assert!(err.contains("time limit exceeded"), "{}", err);
        e.set_deadline_ms(None);
        e.eval("let done = true;").unwrap();
        assert_eq!(e.get("done").unwrap().as_bool(), Some(true));
    }

    #[test]
    fn engine_interrupt_stops_a_long_run() {
        let mut e = Engine::new();
        let flag = Arc::new(AtomicBool::new(false));
        e.set_interrupt(flag.clone());
        // Raised before the run: the loop aborts at the first poll.
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        let err = e
            .eval("let i = 0; while i < 200000 { i = i + 1 }")
            .unwrap_err();
        assert!(err.contains("interrupted"), "{}", err);
        // Lowered again: the same session runs to completion.
        flag.store(false, std::sync::atomic::Ordering::SeqCst);
        e.eval("while i < 200000 { i = i + 1 }").unwrap();
        assert_eq!(e.get("i").unwrap().as_int(), Some(200_000));
    }

    #[test]
    fn engine_captures_print_output() {
        let mut e = Engine::new();
        assert_eq!(e.take_output(), "", "nothing captured by default");
        e.set_output_capture(true);
        e.eval("print(\"one\");").unwrap();
        e.eval("print(\"two\", 2);").unwrap();
        assert_eq!(e.take_output(), "one\ntwo 2\n");
        assert_eq!(e.take_output(), "", "buffer drained");
        // Off again: print goes to stdout, nothing is captured.
        e.set_output_capture(false);
        e.eval("print(\"stdout\");").unwrap();
        assert_eq!(e.take_output(), "");
    }

    #[test]
    fn engine_eval_capture_returns_printed_text() {
        let mut e = Engine::new();
        let out = e
            .eval_capture("print(\"hi\"); print(40 + 2);")
            .unwrap();
        assert_eq!(out, "hi\n42\n");
        assert_eq!(e.take_output(), "", "eval_capture drains its buffer");
        // Globals set during the captured eval persist as usual.
        let out = e.eval_capture("let cap_x = 5; print(cap_x);").unwrap();
        assert_eq!(out, "5\n");
        assert_eq!(e.get("cap_x").unwrap().as_int(), Some(5));
        // A failing eval returns the error and drops partial output...
        let err = e
            .eval_capture("print(\"partial\"); let z = 1 / 0;")
            .unwrap_err();
        assert!(err.contains("division by zero"), "{}", err);
        assert_eq!(e.take_output(), "", "partial output is dropped");
        // ...and leaves capture off, so later prints hit stdout.
        e.eval("print(\"stdout\");").unwrap();
        assert_eq!(e.take_output(), "");
    }
}
