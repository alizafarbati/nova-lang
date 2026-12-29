//! Nova I/O builtins (v0.4) — extension module.
//!
//! Follows the frozen stdlib-module contract: `names()` / `docs()` / `call(rel, args)`.
//!
//! File operations are gated by [`crate::capabilities`]: when filesystem
//! access is disabled every filesystem builtin returns
//! `io: disabled by NOVA_SANDBOX` instead of touching the disk. The gate
//! starts disabled when `NOVA_SANDBOX=1` is set at first use (see the
//! `capabilities` module for the exact semantics). `args`, `cwd`, `temp_dir`,
//! stdin readers and `exit` stay available.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "read_file",
    "write_file",
    "append_file",
    "file_exists",
    "remove_file",
    "list_dir",
    "read_line",
    "read_all",
    "args",
    "exit",
    "cwd",
    "mkdir",
    "temp_dir",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "read_file", signature: "read_file(path) -> string", description: "Read the whole file at path as UTF-8 text. Errors when the file is missing or unreadable.", category: "io" },
    BuiltinDoc { name: "write_file", signature: "write_file(path, content) -> nil", description: "Create or overwrite path with content. Parent directories are not created (use mkdir).", category: "io" },
    BuiltinDoc { name: "append_file", signature: "append_file(path, content) -> nil", description: "Append content to path, creating the file when missing.", category: "io" },
    BuiltinDoc { name: "file_exists", signature: "file_exists(path) -> bool", description: "True if path exists (file or directory).", category: "io" },
    BuiltinDoc { name: "remove_file", signature: "remove_file(path) -> bool", description: "Delete the file at path; returns true when it existed and was removed.", category: "io" },
    BuiltinDoc { name: "list_dir", signature: "list_dir(path) -> array", description: "Sorted array of entry names inside directory path.", category: "io" },
    BuiltinDoc { name: "read_line", signature: "read_line() -> string|nil", description: "Read one line from stdin without its newline; nil at end of input.", category: "io" },
    BuiltinDoc { name: "read_all", signature: "read_all() -> string", description: "Read all remaining stdin to a string.", category: "io" },
    BuiltinDoc { name: "args", signature: "args() -> array", description: "Command-line arguments after the script/command name.", category: "io" },
    BuiltinDoc { name: "exit", signature: "exit(code) -> never", description: "Flush output and terminate the process with the given exit code.", category: "io" },
    BuiltinDoc { name: "cwd", signature: "cwd() -> string", description: "Current working directory.", category: "io" },
    BuiltinDoc { name: "mkdir", signature: "mkdir(path) -> nil", description: "Create directory path and any missing parents.", category: "io" },
    BuiltinDoc { name: "temp_dir", signature: "temp_dir() -> string", description: "The system temporary directory path.", category: "io" },
];

/// I/O builtin names in dispatch order (rel id = index).
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for I/O builtins by 0-based index into `names()`.
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    match rel {
        0 => b_read_file(&args),
        1 => b_write_file(&args),
        2 => b_append_file(&args),
        3 => b_file_exists(&args),
        4 => b_remove_file(&args),
        5 => b_list_dir(&args),
        6 => b_read_line(&args),
        7 => b_read_all(&args),
        8 => b_args(&args),
        9 => b_exit(&args),
        10 => b_cwd(&args),
        11 => b_mkdir(&args),
        12 => b_temp_dir(&args),
        _ => Err(format!("unknown io builtin {}", rel)),
    }
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn str_arg(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

fn fs_read_allowed(name: &str) -> Result<(), String> {
    crate::capabilities::check(crate::capabilities::Perm::FsRead, name)
}

fn fs_read_path(name: &str, path: &str) -> Result<(), String> {
    crate::capabilities::check_fs_path(crate::capabilities::Perm::FsRead, name, path)
}

fn fs_write_path(name: &str, path: &str) -> Result<(), String> {
    crate::capabilities::check_fs_path(crate::capabilities::Perm::FsWrite, name, path)
}

fn b_read_file(args: &[Value]) -> Result<Value, String> {
    arity("read_file", args, 1)?;
    let path = str_arg("read_file", &args[0])?;
    if let Some(res) = crate::capabilities::dry_run_read_file(path.as_str()) {
        let s = res?;
        crate::vm::mem_account(s.len())?;
        return Ok(Value::Str(Rc::new(s)));
    }
    fs_read_path("read_file", path.as_str())?;
    if let Ok(meta) = fs::metadata(path.as_str()) {
        crate::vm::mem_account(meta.len() as usize)?;
    }
    let s = fs::read_to_string(path.as_str())
        .map_err(|e| format!("read_file: cannot read '{}': {}", path, e))?;
    crate::vm::mem_account(s.len())?;
    Ok(Value::Str(Rc::new(s)))
}

fn b_write_file(args: &[Value]) -> Result<Value, String> {
    arity("write_file", args, 2)?;
    let path = str_arg("write_file", &args[0])?;
    let content = str_arg("write_file", &args[1])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_write_file(path.as_str(), content.as_str())?;
        return Ok(Value::Nil);
    }
    fs_write_path("write_file", path.as_str())?;
    fs::write(path.as_str(), content.as_bytes())
        .map_err(|e| format!("write_file: cannot write '{}': {}", path, e))?;
    Ok(Value::Nil)
}

fn b_append_file(args: &[Value]) -> Result<Value, String> {
    arity("append_file", args, 2)?;
    let path = str_arg("append_file", &args[0])?;
    let content = str_arg("append_file", &args[1])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_append_file(path.as_str(), content.as_str())?;
        return Ok(Value::Nil);
    }
    fs_write_path("append_file", path.as_str())?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path.as_str())
        .map_err(|e| format!("append_file: cannot open '{}': {}", path, e))?;
    f.write_all(content.as_bytes())
        .map_err(|e| format!("append_file: cannot write '{}': {}", path, e))?;
    Ok(Value::Nil)
}

fn b_file_exists(args: &[Value]) -> Result<Value, String> {
    arity("file_exists", args, 1)?;
    let path = str_arg("file_exists", &args[0])?;
    if let Some(res) = crate::capabilities::dry_run_file_exists(path.as_str()) {
        return Ok(Value::Bool(res?));
    }
    fs_read_path("file_exists", path.as_str())?;
    Ok(Value::Bool(Path::new(path.as_str()).exists()))
}

fn b_remove_file(args: &[Value]) -> Result<Value, String> {
    arity("remove_file", args, 1)?;
    let path = str_arg("remove_file", &args[0])?;
    if crate::capabilities::is_dry_run() {
        let existed = crate::capabilities::dry_run_remove_file(path.as_str())?;
        return Ok(Value::Bool(existed));
    }
    fs_write_path("remove_file", path.as_str())?;
    if !Path::new(path.as_str()).exists() {
        return Ok(Value::Bool(false));
    }
    fs::remove_file(path.as_str())
        .map(|_| Value::Bool(true))
        .map_err(|e| format!("remove_file: cannot remove '{}': {}", path, e))
}

fn b_list_dir(args: &[Value]) -> Result<Value, String> {
    arity("list_dir", args, 1)?;
    let path = str_arg("list_dir", &args[0])?;
    if let Some(mut out) = crate::capabilities::dry_run_list_dir(path.as_str())? {
        out.sort();
        crate::vm::mem_account(out.len().saturating_mul(std::mem::size_of::<Value>() + 32))?;
        return Ok(Value::Array(Rc::new(std::cell::RefCell::new(
            out.into_iter().map(|s| Value::Str(Rc::new(s))).collect(),
        ))));
    }
    fs_read_path("list_dir", path.as_str())?;
    let rd = fs::read_dir(path.as_str())
        .map_err(|e| format!("list_dir: cannot read '{}': {}", path, e))?;
    let mut out: Vec<String> = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| format!("list_dir: {}", e))?;
        out.push(entry.file_name().to_string_lossy().into_owned());
    }
    out.sort();
    crate::vm::mem_account(out.len().saturating_mul(std::mem::size_of::<Value>() + 32))?;
    Ok(Value::Array(Rc::new(std::cell::RefCell::new(
        out.into_iter().map(|s| Value::Str(Rc::new(s))).collect(),
    ))))
}

fn b_read_line(args: &[Value]) -> Result<Value, String> {
    arity("read_line", args, 0)?;
    let mut line = String::new();
    let n = std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("read_line: {}", e))?;
    if n == 0 {
        return Ok(Value::Nil);
    }
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    crate::vm::mem_account(line.len())?;
    Ok(Value::Str(Rc::new(line)))
}

fn b_read_all(args: &[Value]) -> Result<Value, String> {
    arity("read_all", args, 0)?;
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| format!("read_all: {}", e))?;
    crate::vm::mem_account(buf.len())?;
    Ok(Value::Str(Rc::new(buf)))
}

static ARGV: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Record the user arguments for `args()` (called once by the CLI at startup).
/// Embedders that never call this get the process arguments minus the first two.
pub fn set_argv(argv: Vec<String>) {
    let _ = ARGV.set(argv);
}

fn b_args(args: &[Value]) -> Result<Value, String> {
    arity("args", args, 0)?;
    let argv = ARGV.get_or_init(|| std::env::args().skip(2).collect());
    let items: Vec<Value> = argv.iter().map(|a| Value::Str(Rc::new(a.clone()))).collect();
    Ok(Value::Array(Rc::new(std::cell::RefCell::new(items))))
}

fn b_exit(args: &[Value]) -> Result<Value, String> {
    if args.len() > 1 {
        return Err("exit expects 0 or 1 argument(s)".to_string());
    }
    let code = match args.first() {
        None => 0,
        Some(v) => v
            .as_int()
            .ok_or_else(|| format!("exit expects an int code, got {}", v.type_name()))?,
    };
    let _ = std::io::stdout().flush();
    std::process::exit(code as i32)
}

fn b_cwd(args: &[Value]) -> Result<Value, String> {
    arity("cwd", args, 0)?;
    fs_read_allowed("cwd")?;
    let dir = std::env::current_dir().map_err(|e| format!("cwd: {}", e))?;
    Ok(Value::Str(Rc::new(dir.to_string_lossy().into_owned())))
}

fn b_mkdir(args: &[Value]) -> Result<Value, String> {
    arity("mkdir", args, 1)?;
    let path = str_arg("mkdir", &args[0])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_mkdir(path.as_str())?;
        return Ok(Value::Nil);
    }
    fs_write_path("mkdir", path.as_str())?;
    fs::create_dir_all(path.as_str())
        .map_err(|e| format!("mkdir: cannot create '{}': {}", path, e))?;
    Ok(Value::Nil)
}

fn b_temp_dir(args: &[Value]) -> Result<Value, String> {
    arity("temp_dir", args, 0)?;
    fs_read_allowed("temp_dir")?;
    Ok(Value::Str(Rc::new(
        std::env::temp_dir().to_string_lossy().into_owned(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }

    fn tmp(name: &str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join("nova_io_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let id = N.fetch_add(1, Ordering::Relaxed);
        dir.join(format!("{}_{}_{}", std::process::id(), id, name))
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn names_and_docs_are_aligned() {
        let names = names();
        let docs = docs();
        assert_eq!(names.len(), docs.len());
        assert_eq!(names.len(), 13);
        for (i, n) in names.iter().enumerate() {
            assert_eq!(docs[i].name, *n, "doc name mismatch at index {}", i);
            assert!(!docs[i].signature.is_empty());
            assert!(!docs[i].description.is_empty());
            assert_eq!(docs[i].category, "io");
        }
        let mut sorted: Vec<&str> = names.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len());
    }

    #[test]
    fn write_read_append_remove_roundtrip() {
        let p = tmp("roundtrip.txt");
        let _ = std::fs::remove_file(&p);
        assert!(call(1, vec![s(&p), s("line1\n")]).unwrap().is_nil());
        assert!(call(2, vec![s(&p), s("line2\n")]).unwrap().is_nil());
        let content = call(0, vec![s(&p)]).unwrap();
        assert_eq!(content.as_str().unwrap().as_str(), "line1\nline2\n");
        assert_eq!(call(3, vec![s(&p)]).unwrap().as_bool(), Some(true));
        assert_eq!(call(4, vec![s(&p)]).unwrap().as_bool(), Some(true));
        assert_eq!(call(4, vec![s(&p)]).unwrap().as_bool(), Some(false));
        assert_eq!(call(3, vec![s(&p)]).unwrap().as_bool(), Some(false));
    }

    #[test]
    fn list_dir_is_sorted() {
        let dir = tmp("listing");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(Path::new(&dir).join("b.txt"), "b").unwrap();
        std::fs::write(Path::new(&dir).join("a.txt"), "a").unwrap();
        std::fs::create_dir(Path::new(&dir).join("c_dir")).unwrap();
        let out = call(5, vec![s(&dir)]).unwrap();
        let names: Vec<String> = out
            .as_array()
            .unwrap()
            .borrow()
            .iter()
            .map(|v| v.as_str().unwrap().as_str().to_string())
            .collect();
        assert_eq!(names, vec!["a.txt", "b.txt", "c_dir"]);
    }

    #[test]
    fn mkdir_cwd_temp_args() {
        let dir = tmp("made/nested/deep");
        let _ = std::fs::remove_dir_all(tmp("made"));
        assert!(call(11, vec![s(&dir)]).unwrap().is_nil());
        assert!(Path::new(&dir).exists());
        let cwd = call(10, vec![]).unwrap();
        assert!(!cwd.as_str().unwrap().is_empty());
        let t = call(12, vec![]).unwrap();
        assert!(!t.as_str().unwrap().is_empty());
        assert_eq!(call(8, vec![]).unwrap().type_name(), "array");
    }

    #[test]
    fn errors_are_prefixed() {
        assert_eq!(
            call(0, vec![]).unwrap_err(),
            "read_file expects 1 argument(s)"
        );
        assert_eq!(
            call(0, vec![Value::Int(1)]).unwrap_err(),
            "read_file expects a string, got int"
        );
        assert!(call(0, vec![s("Z:\\definitely\\not\\here.txt")])
            .unwrap_err()
            .starts_with("read_file: cannot read"));
        assert_eq!(
            call(1, vec![s("x")]).unwrap_err(),
            "write_file expects 2 argument(s)"
        );
        assert!(call(13, vec![]).is_err());
        assert!(call(255, vec![]).is_err());
    }

    #[test]
    #[ignore = "mutates process-wide capabilities; run with --test-threads=1 (covered deterministically by capabilities::tests::env_default_gating_and_override and tests/io_lang.rs::sandbox_env_blocks_file_writes)"]
    fn capabilities_disable_file_ops() {
        struct Restore(crate::capabilities::Caps);
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::capabilities::set(self.0);
            }
        }
        let _restore = Restore(crate::capabilities::get());
        crate::capabilities::set(crate::capabilities::Caps { fs_read: false, fs_write: false, ..crate::capabilities::Caps::all() });
        assert_eq!(
            call(1, vec![s(&tmp("sandbox.txt")), s("x")]).unwrap_err(),
            "write_file: io: disabled by NOVA_SANDBOX"
        );
    }
}
