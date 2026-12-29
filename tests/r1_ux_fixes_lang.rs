//! Automated integration tests for Milestone M1 (R1.1 - R1.4).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_nova")
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "nova_r1_{}_{}_{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir { path: p }
    }

    fn write(&self, name: &str, contents: &str) -> String {
        let f = self.path.join(name);
        fs::write(&f, contents).unwrap();
        f.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_wasm_with_node(dir: &TempDir, wasm_path: &str) -> String {
    let runner = dir.write(
        "wasi_run.js",
        r#"
const { WASI } = require('node:wasi');
const fs = require('node:fs');
const bytes = fs.readFileSync(process.argv[2]);
const wasi = new WASI({ version: 'preview1', args: [], env: {} });
const mod = new WebAssembly.Module(bytes);
const inst = new WebAssembly.Instance(mod, wasi.getImportObject());
wasi.start(inst);
"#,
    );
    let out = Command::new("node")
        .arg(&runner)
        .arg(wasm_path)
        .output()
        .expect("node runs");
    assert!(
        out.status.success(),
        "node WASI run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

// ---------------------------------------------------------------------------
// R1.1: Escaped quotes inside f"...{...}..."
// ---------------------------------------------------------------------------

#[test]
fn r1_1_fstring_escaped_quotes_run_and_format() {
    let dir = TempDir::new("fstring_quotes");
    let src = r#"
let x = nil;
print(f"{x ?? \"no\"}");
let y = "ok";
print(f"{y ?? \"no\"}");
print(f"{x ?? \"a}b\"}");
print(f"{x ?? \"a\\"b\"}");
"#;
    let file = dir.write("fstr.nova", src);
    let out = Command::new(exe()).arg("run").arg(&file).output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "no\nok\na}b\na\"b\n"
    );

    // Format round-trip preserves behavior and idempotency.
    let fmt1 = Command::new(exe()).arg("fmt").arg(&file).output().unwrap();
    assert!(
        fmt1.status.success(),
        "fmt failed: {}",
        String::from_utf8_lossy(&fmt1.stderr)
    );
    let formatted = String::from_utf8_lossy(&fmt1.stdout).into_owned();
    let f2 = dir.write("fstr_fmt.nova", &formatted);
    let fmt2 = Command::new(exe())
        .arg("fmt")
        .arg("--check")
        .arg(&f2)
        .output()
        .unwrap();
    assert!(
        fmt2.status.success(),
        "fmt --check failed on formatted output:\n{}",
        formatted
    );
    let out2 = Command::new(exe()).arg("run").arg(&f2).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out2.stdout),
        "no\nok\na}b\na\"b\n"
    );
}

// ---------------------------------------------------------------------------
// R1.2: WASM builtin shadowing + unshadowed rejection
// ---------------------------------------------------------------------------

#[test]
fn r1_2_wasm_builtin_shadowing_and_rejection() {
    let dir = TempDir::new("wasm_shadow");
    let ok_src = r#"
let env = map();
env["k"] = 7;
print(env["k"]);
let time_ms = 123;
fn sum_both() {
    return env["k"] + time_ms;
}
print(sum_both());
"#;
    let ok_file = dir.write("shadow.nova", ok_src);
    let wasm_path = dir.path.join("shadow.wasm").to_string_lossy().into_owned();
    let wasm_cmd = Command::new(exe())
        .arg("wasm")
        .arg(&ok_file)
        .arg("-o")
        .arg(&wasm_path)
        .output()
        .unwrap();
    assert!(
        wasm_cmd.status.success(),
        "nova wasm failed: {}",
        String::from_utf8_lossy(&wasm_cmd.stderr)
    );
    if node_available() {
        let vm_out = Command::new(exe()).arg("run").arg(&ok_file).output().unwrap();
        assert!(vm_out.status.success());
        let wasi_out = run_wasm_with_node(&dir, &wasm_path);
        assert_eq!(wasi_out, String::from_utf8_lossy(&vm_out.stdout));
    }

    // Unshadowed unsupported builtin must still fail at compile time.
    let bad_file = dir.write("bad.nova", "print(env(\"PATH\"));\n");
    let bad_out = Command::new(exe())
        .arg("wasm")
        .arg(&bad_file)
        .arg("-o")
        .arg(dir.path.join("bad.wasm"))
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
    let stderr = String::from_utf8_lossy(&bad_out.stderr);
    assert!(
        stderr.contains("builtin 'env' is not supported by the WASM backend yet"),
        "stderr: {}",
        stderr
    );
}

// ---------------------------------------------------------------------------
// R1.3: W0801 closure capture mutation warning
// ---------------------------------------------------------------------------

#[test]
fn r1_3_closure_capture_warning_and_by_value_semantics() {
    let dir = TempDir::new("w0801");
    let warn_src = r#"
fn make_counter() {
    let calls = 0;
    return fn() {
        calls += 1;
        return calls;
    };
}
let c = make_counter();
print(c(), c());
"#;
    let warn_file = dir.write("warn.nova", warn_src);

    // By-value runtime semantics remain intact.
    let run_out = Command::new(exe()).arg("run").arg(&warn_file).output().unwrap();
    assert!(run_out.status.success());
    assert_eq!(String::from_utf8_lossy(&run_out.stdout), "1 1\n");

    // `nova check` prints warning to stderr and exits 0.
    let chk = Command::new(exe()).arg("check").arg(&warn_file).output().unwrap();
    assert!(chk.status.success(), "check must exit 0 on warning");
    let chk_err = String::from_utf8_lossy(&chk.stderr);
    assert!(
        chk_err.contains("warning: line 5: assignment to captured local 'calls' mutates a by-value copy"),
        "stderr: {}",
        chk_err
    );

    // `nova check --json` and `nova run --json` keep ok:true and surface warnings.
    let chk_json = Command::new(exe())
        .arg("check")
        .arg("--json")
        .arg(&warn_file)
        .output()
        .unwrap();
    assert!(chk_json.status.success());
    let chk_json_str = String::from_utf8_lossy(&chk_json.stdout);
    assert!(chk_json_str.contains("\"ok\":true"), "{}", chk_json_str);
    assert!(chk_json_str.contains("\"code\":\"W0801\""), "{}", chk_json_str);

    let run_json = Command::new(exe())
        .arg("run")
        .arg("--json")
        .arg(&warn_file)
        .output()
        .unwrap();
    assert!(run_json.status.success());
    let run_json_str = String::from_utf8_lossy(&run_json.stdout);
    assert!(run_json_str.contains("\"ok\":true"), "{}", run_json_str);
    assert!(run_json_str.contains("\"code\":\"W0801\""), "{}", run_json_str);

    // `--typecheck=gradual` does not turn W0801 into an error.
    let gradual_chk = Command::new(exe())
        .arg("--typecheck=gradual")
        .arg("check")
        .arg(&warn_file)
        .output()
        .unwrap();
    assert!(
        gradual_chk.status.success(),
        "gradual check failed: {}",
        String::from_utf8_lossy(&gradual_chk.stderr)
    );

    // `nova explain W0801` explains the warning.
    let exp = Command::new(exe())
        .arg("explain")
        .arg("W0801")
        .output()
        .unwrap();
    assert!(exp.status.success());
    let exp_out = String::from_utf8_lossy(&exp.stdout);
    assert!(exp_out.contains("by value"), "{}", exp_out);

    // Mutable-box pattern (`03_retry_circuit_breaker.nova`) emits zero warnings.
    let box_src = r#"
fn make_flaky(fail_times) {
    let st = [0];
    return fn() {
        st[0] += 1;
        return st[0] > fail_times;
    };
}
let f = make_flaky(1);
print(f(), f());
"#;
    let box_file = dir.write("box.nova", box_src);
    let box_chk = Command::new(exe()).arg("check").arg(&box_file).output().unwrap();
    assert!(box_chk.status.success());
    assert!(
        String::from_utf8_lossy(&box_chk.stderr).trim().is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&box_chk.stderr)
    );
    let box_json = Command::new(exe())
        .arg("check")
        .arg("--json")
        .arg(&box_file)
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&box_json.stdout).contains("W0801"));
}

#[test]
fn r1_3_lsp_publishes_w0801_with_warning_severity() {
    let mut child = Command::new(exe())
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn nova lsp");

    fn send_msg(stdin: &mut impl Write, body: &str) {
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        stdin.write_all(header.as_bytes()).unwrap();
        stdin.write_all(body.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn read_msg(reader: &mut BufReader<impl Read>) -> String {
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF from lsp");
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                len = rest.trim().parse().unwrap();
            }
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    send_msg(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
    );
    let init_resp = read_msg(&mut stdout);
    assert!(init_resp.contains("\"id\":1"), "{}", init_resp);

    send_msg(
        &mut stdin,
        r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":"file:///w.nova","languageId":"nova","version":1,"text":"fn f() {\n    let calls = 0;\n    return fn() { calls += 1; return calls; };\n}\n"}}}"#,
    );
    let diag_msg = read_msg(&mut stdout);
    assert!(diag_msg.contains("publishDiagnostics"), "{}", diag_msg);
    assert!(diag_msg.contains("\"code\":\"W0801\""), "{}", diag_msg);
    assert!(diag_msg.contains("\"severity\":2"), "{}", diag_msg);

    send_msg(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}"#,
    );
    let _ = read_msg(&mut stdout);
    send_msg(&mut stdin, r#"{"jsonrpc":"2.0","method":"exit"}"#);
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

// ---------------------------------------------------------------------------
// R1.4: WASM h_add f-string coercion regression
// ---------------------------------------------------------------------------

#[test]
fn r1_4_wasm_h_add_fstring_coercion_cli() {
    let dir = TempDir::new("h_add_fstring");
    let src = r#"
let x = nil;
print(1 + "a", "a" + 1);
print(true + "b", false + "c", nil + "d");
print(1.5 + "e", [1, 2] + "f", {"k": 1} + "g");
print(f"val={x ?? \"no\"} num={42} arr={[1, 2]}");
"#;
    let file = dir.write("h_add.nova", src);
    let wasm_path = dir.path.join("h_add.wasm").to_string_lossy().into_owned();
    let wasm_cmd = Command::new(exe())
        .arg("wasm")
        .arg(&file)
        .arg("-o")
        .arg(&wasm_path)
        .output()
        .unwrap();
    assert!(
        wasm_cmd.status.success(),
        "nova wasm failed: {}",
        String::from_utf8_lossy(&wasm_cmd.stderr)
    );
    if node_available() {
        let vm_out = Command::new(exe()).arg("run").arg(&file).output().unwrap();
        assert!(vm_out.status.success());
        let wasi_out = run_wasm_with_node(&dir, &wasm_path);
        assert_eq!(wasi_out, String::from_utf8_lossy(&vm_out.stdout));
    }
}
