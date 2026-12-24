//! Integration tests — run the compiled `nova` binary on source snippets.

use std::fs;
use std::process::Command;

fn run_src(name: &str, src: &str) -> (bool, String, String) {
    let dir = std::env::temp_dir().join("nova_lang_tests");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}.nova", name));
    fs::write(&path, src).unwrap();
    let exe = env!("CARGO_BIN_EXE_nova");
    let out = Command::new(exe)
        .arg("run")
        .arg(&path)
        .output()
        .expect("failed to run nova");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn arithmetic_and_precedence() {
    let (ok, out, err) = run_src("arith", "print(1 + 2 * 3); print((1 + 2) * 3);");
    assert!(ok, "stderr: {}", err);
    assert_eq!(out.trim(), "7\n9");
}

#[test]
fn recursive_fibonacci() {
    let src = r#"
fn fib(n) {
    if n < 2 { return n; }
    return fib(n - 1) + fib(n - 2);
}
print(fib(10));
"#;
    let (ok, out, err) = run_src("fib", src);
    assert!(ok, "stderr: {}", err);
    assert_eq!(out.trim(), "55");
}

#[test]
fn loops_break_continue() {
    let src = r#"
let total = 0;
for i in 0..10 {
    if i == 2 { continue; }
    if i == 5 { break; }
    total += i;
}
print(total);
"#;
    let (ok, out, err) = run_src("loops", src);
    assert!(ok, "stderr: {}", err);
    // 0 + 1 + 3 + 4 = 8
    assert_eq!(out.trim(), "8");
}

#[test]
fn arrays_and_strings() {
    let src = r#"
let a = [1, 2, 3];
push(a, 4);
a[0] = 10;
a[1] += 5;
print(a, len(a), a[-1]);
let s = "abc";
print(s[1], s + "!");
"#;
    let (ok, out, err) = run_src("arrays", src);
    assert!(ok, "stderr: {}", err);
    assert_eq!(out.trim(), "[10, 7, 3, 4] 4 4\nb abc!");
}

#[test]
fn division_by_zero_is_runtime_error() {
    let (ok, _out, err) = run_src("divzero", "print(1 / 0);");
    assert!(!ok, "expected failure");
    assert!(err.contains("division by zero"), "stderr: {}", err);
}

#[test]
fn parse_error_reports_line() {
    let (ok, _out, err) = run_src("parseerr", "let x = 5;\nlet y = ;\n");
    assert!(!ok, "expected failure");
    assert!(err.contains("line 2"), "stderr: {}", err);
}

#[test]
fn function_arity_error() {
    let src = "fn f(a, b) { return a + b; }\nprint(f(1));";
    let (ok, _out, err) = run_src("arity", src);
    assert!(!ok, "expected failure");
    assert!(err.contains("expects 2 argument"), "stderr: {}", err);
}

#[test]
fn assert_builtin_failure() {
    let (ok, _out, err) = run_src("assertfail", "assert(1 == 2, \"math is broken\");");
    assert!(!ok, "expected failure");
    assert!(err.contains("math is broken"), "stderr: {}", err);
}

#[test]
fn uncaught_throw_is_runtime_error() {
    let (ok, _out, err) = run_src("throw_uncaught", "throw \"boom\";");
    assert!(!ok, "expected failure");
    assert!(err.contains("boom"), "stderr: {}", err);
}

#[test]
fn caught_throw_across_frames_prints_message() {
    let src = r#"
fn f() { throw "from f"; }
try { f(); } catch e { print(e); }
"#;
    let (ok, out, err) = run_src("catch_cross_frame", src);
    assert!(ok, "stderr: {}", err);
    assert_eq!(out.trim(), "from f");
}

#[test]
fn return_inside_try_pops_handler() {
    // A try left by `return` must not leave its handler behind: the later
    // throw is uncaught.
    let src = r#"
fn f() { try { return 1; } catch e { return 2; } }
let x = f();
throw "after-return";
"#;
    let (ok, _out, err) = run_src("throw_after_return", src);
    assert!(!ok, "expected uncaught error, got success");
    assert!(err.contains("after-return"), "stderr: {}", err);
}

#[test]
fn self_test_suite_example_passes() {
    let exe = env!("CARGO_BIN_EXE_nova");
    let manifest = env!("CARGO_MANIFEST_DIR");
    let example = format!("{}\\examples\\tests.nova", manifest);
    let out = Command::new(exe).arg("run").arg(&example).output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "all tests passed");
}

#[test]
fn disassembler_outputs_chunks() {
    let exe = env!("CARGO_BIN_EXE_nova");
    let manifest = env!("CARGO_MANIFEST_DIR");
    let example = format!("{}\\examples\\fib.nova", manifest);
    let out = Command::new(exe).arg("disasm").arg(&example).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("chunk 0 '<main>'"), "output: {}", text);
    assert!(text.contains("'fib'"), "output: {}", text);
}
