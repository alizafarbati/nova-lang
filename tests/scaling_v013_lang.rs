//! Integration tests for v0.13 Item 4c:
//! - UFCS (`x.f(a, b)` -> `f(x, a, b)` + map-method preservation) across VM, WASM, C99
//! - Generics (`fn id<T>(x: T) -> T`, `fn first<T>(a: T, b: T) -> T`, `fn wrap<T>(x: T) -> T[]`)
//! - Flow-sensitive type narrowing (`x != nil`, `type(x) == "int"`, early-return narrowing)
//! - Column-accurate multi-error diagnostics (`nova check --json`, `nova fmt` roundtrip)

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const EXE: &str = env!("CARGO_BIN_EXE_nova");
static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "nova_scale_v013_{}_{}_{}",
            std::process::id(),
            tag,
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir { path: p }
    }

    fn write(&self, name: &str, content: &str) -> String {
        let p = self.path.join(name);
        fs::write(&p, content).unwrap();
        p.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn tool_ok(bin: &str, args: &[&str]) -> bool {
    Command::new(bin)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn ufcs_matches_across_vm_wasm_and_c99_and_preserves_map_methods() {
    let dir = TempDir::new("ufcs");
    let src = r#"
fn double(x: int) -> int {
    return x * 2;
}

fn add(x: int, y: int) -> int {
    return x + y;
}

print("hello".upper());
print("  hi  ".trim().upper());
let nums = [3, 1, 2];
print(nums.sort());
print((-7).abs());
print(5.double().add(3));
let obj = {"v": 10, "double": fn(k) { k + 100 }};
print(obj.double(5));
let m = {"a": 1, "b": 2};
print(m.keys(), m.has("a"));
"#;
    let file = dir.write("ufcs.nova", src);

    // VM
    let vm = Command::new(EXE).args(["run", &file]).output().unwrap();
    assert!(vm.status.success(), "vm err: {}", String::from_utf8_lossy(&vm.stderr));
    let vm_out = String::from_utf8_lossy(&vm.stdout).replace("\r\n", "\n");
    assert_eq!(vm_out, "HELLO\nHI\n[1, 2, 3]\n7\n13\n105\n[a, b] true\n");

    // Formatter roundtrip preserves UFCS syntax idempotently.
    let fmt = Command::new(EXE).args(["fmt", &file]).output().unwrap();
    assert!(fmt.status.success(), "fmt err: {}", String::from_utf8_lossy(&fmt.stderr));
    let fmt_out = String::from_utf8_lossy(&fmt.stdout).into_owned();
    assert!(fmt_out.contains("5.double().add(3)"), "{fmt_out}");
    let f2 = dir.write("ufcs_fmt.nova", &fmt_out);
    let chk = Command::new(EXE).args(["fmt", "--check", &f2]).output().unwrap();
    assert!(chk.status.success(), "fmt not idempotent: {fmt_out}");

    // WASM parity (when node is available)
    if tool_ok("node", &["--version"]) {
        let wasm = dir.path.join("ufcs.wasm").to_string_lossy().into_owned();
        let bw = Command::new(EXE).args(["wasm", &file, "-o", &wasm]).output().unwrap();
        assert!(bw.status.success(), "wasm compile err: {}", String::from_utf8_lossy(&bw.stderr));
        let runner = dir.write(
            "run.js",
            "const {WASI}=require('node:wasi');const fs=require('node:fs');const w=new WASI({version:'preview1'});const m=new WebAssembly.Module(fs.readFileSync(process.argv[2]));w.start(new WebAssembly.Instance(m,w.getImportObject()));",
        );
        let run = Command::new("node").args(["--no-warnings", &runner, &wasm]).output().unwrap();
        assert!(run.status.success(), "wasm run err: {}", String::from_utf8_lossy(&run.stderr));
        let wasm_out = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
        assert_eq!(wasm_out, vm_out, "WASM mismatch");
    }

    // C99 parity (when gcc is available)
    if tool_ok("gcc", &["--version"]) {
        let exe_c = dir.path.join("ufcs_c.exe").to_string_lossy().into_owned();
        let bc = Command::new(EXE).args(["cc", &file, "-o", &exe_c]).output().unwrap();
        assert!(bc.status.success(), "cc err: {}", String::from_utf8_lossy(&bc.stderr));
        let run = Command::new(&exe_c).output().unwrap();
        assert!(run.status.success(), "c99 run err: {}", String::from_utf8_lossy(&run.stderr));
        let c_out = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
        assert_eq!(c_out, vm_out, "C99 mismatch");
    }
}

#[test]
fn generics_typecheck_format_and_run() {
    let dir = TempDir::new("generics");
    let ok_src = r#"
fn id<T>(x: T) -> T {
    return x;
}

fn first<T>(a: T, b: T) -> T {
    return a;
}

fn wrap<T>(x: T) -> T[] {
    return [x];
}

let n: int = id(42);
let s: string = id("ok");
let f: int = first(1, 2);
let arr: int[] = wrap(7);
print(n, s, f, arr);
"#;
    let ok_file = dir.write("gen_ok.nova", ok_src);
    let chk = Command::new(EXE)
        .args(["--typecheck=strict", "check", &ok_file])
        .output()
        .unwrap();
    assert!(chk.status.success(), "strict check failed: {}", String::from_utf8_lossy(&chk.stderr));
    let run = Command::new(EXE).args(["run", &ok_file]).output().unwrap();
    assert!(run.status.success(), "run failed: {}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42 ok 1 [7]");
    let fmt = Command::new(EXE).args(["fmt", &ok_file]).output().unwrap();
    assert!(fmt.status.success());
    assert!(String::from_utf8_lossy(&fmt.stdout).contains("fn id<T>(x: T) -> T"));

    // Negative: conflicting generic parameter instantiation `first(1, "x")`.
    let bad_src = r#"
fn first<T>(a: T, b: T) -> T {
    return a;
}
let r: int = first(1, "x");
"#;
    let bad_file = dir.write("gen_bad.nova", bad_src);
    let bad = Command::new(EXE)
        .args(["--typecheck=strict", "check", "--json", &bad_file])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    let j = String::from_utf8_lossy(&bad.stdout);
    assert!(j.contains("\"code\":\"E0801\""), "{j}");

    // Negative: returning `T` where `int` is required.
    let bad_ret = dir.write(
        "gen_bad_ret.nova",
        "fn nope<T>(x: T) -> int {\n    return x;\n}\n",
    );
    let br = Command::new(EXE)
        .args(["--typecheck=strict", "check", "--json", &bad_ret])
        .output()
        .unwrap();
    assert!(!br.status.success());
    assert!(String::from_utf8_lossy(&br.stdout).contains("\"code\":\"E0802\""));
}

#[test]
fn flow_sensitive_narrowing_handles_nil_typeof_and_early_return() {
    let dir = TempDir::new("narrow");
    let ok_src = r#"
fn f(flag: bool) -> int {
    let v = flag ? nil : 1;
    if v == nil {
        return 0;
    }
    let out: int = v + 5;
    return out;
}

fn g(flag: bool) -> string {
    let x = flag ? "hi" : 1;
    if type(x) == "string" {
        return upper(x);
    } else {
        return str(x + 1);
    }
}

print(f(true), f(false), g(true), g(false));
"#;
    let f = dir.write("narrow.nova", ok_src);
    let chk = Command::new(EXE)
        .args(["--typecheck=strict", "check", &f])
        .output()
        .unwrap();
    assert!(chk.status.success(), "strict check failed: {}", String::from_utf8_lossy(&chk.stderr));
    let run = Command::new(EXE).args(["run", &f]).output().unwrap();
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "0 6 HI 2");

    // Without narrowing, `v` is `nil | int`, so `v + 5` fails strict check.
    let bad = dir.write(
        "narrow_bad.nova",
        "fn f(flag: bool) -> int {\n    let v = flag ? nil : 1;\n    return v + 5;\n}\n",
    );
    let br = Command::new(EXE)
        .args(["--typecheck=strict", "check", &bad])
        .output()
        .unwrap();
    assert!(!br.status.success());
}

#[test]
fn multi_error_check_reports_all_errors_with_accurate_columns() {
    let dir = TempDir::new("multi");
    let bad = concat!(
        "fn gs() -> string { return \"bad\"; }\n",
        "fn gn() -> int { return 123; }\n",
        "let alpha: int = gs();\n",
        "    let beta: string = gn();\n",
        "print(missing_name);\n",
    );
    let f = dir.write("multi.nova", bad);
    let out = Command::new(EXE)
        .args(["--typecheck=strict", "check", "--json", &f])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"diagnostics\":["), "{stdout}");
    assert!(stdout.contains("\"code\":\"E0800\""), "{stdout}");
    assert!(stdout.contains("\"code\":\"E0812\""), "{stdout}");
    assert!(stdout.contains("\"column\":"), "{stdout}");
    // `missing_name` starts at column 7 on line 5 (`print(` is 6 chars).
    assert!(stdout.contains("\"line\":5,\"column\":7"), "{stdout}");
    // Text mode emits all errors, not just the first.
    let txt = Command::new(EXE)
        .args(["--typecheck=strict", "check", &f])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&txt.stderr);
    assert!(stderr.contains("line 3:"), "{stderr}");
    assert!(stderr.contains("line 4:"), "{stderr}");
    assert!(stderr.contains("line 5:"), "{stderr}");
}
