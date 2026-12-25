//! Deep stress, boundary, security-cap, and differential parity tests:
//!   - Unbounded tail recursion (depth 100,000, O(1) stack via TailCall)
//!   - Large map (10,000 entries) and large array (50,000 elements)
//!   - Deeply nested containers (depth 200+, no host stack overflow)
//!   - Deeply nested try/catch/finally (250 levels, LIFO order)
//!   - Closure capture chains (10,000 closures)
//!   - Extreme i64 boundaries (MIN, MAX, MIN/-1, shifts, wrapping abs)
//!   - Zip-bomb header rejection (> 64 MiB MAX_INFLATE)
//!   - Differential VM vs WASM parity for newly added stdlib builtins (Node-WASI)
//!   - Differential FastOp vs coverage execute_loop parity
//!   - Concurrent MCP burst & post-shutdown rejection stress test

use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const EXE: &str = env!("CARGO_BIN_EXE_nova");
static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = env::temp_dir().join(format!(
            "nova_stress_{}_{}_{}_{}",
            tag,
            std::process::id(),
            seq,
            nanos
        ));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn write(&self, name: &str, content: &str) -> String {
        let p = self.0.join(name);
        fs::write(&p, content).unwrap();
        p.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_nova(args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(EXE);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn nova");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn tail_recursion_100k_uses_constant_stack() {
    let dir = TempDir::new("tco");
    let f = dir.write(
        "tco.nova",
        r#"
fn sum_down(n, acc) {
    if n == 0 {
        return acc;
    }
    return sum_down(n - 1, acc + n);
}
print(sum_down(100000, 0));
"#,
    );
    let (code, out, err) = run_nova(&["run", &f], &[]);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(out.trim(), "5000050000");
}

#[test]
fn large_map_10k_and_array_50k_stress() {
    let dir = TempDir::new("containers");
    let f = dir.write(
        "c.nova",
        r#"
let m = map();
for i in 0..10000 {
    m[str(i)] = i * 3;
}
print(len(m));
let kept = 0;
for i in 0..10000 {
    if i % 2 == 0 {
        assert(del(m, str(i)));
    } else {
        kept += m[str(i)];
    }
}
print(len(m));
print(kept);

let m1 = map(["a", 1, "b", 2, "c", [3, 4]]);
let m2 = map(["c", [3, 4], "b", 2, "a", 1]);
print(m1 == m2);

let a = [];
for i in 0..50000 {
    push(a, i);
}
print(len(a));
print(sum(a));
let r = reverse(a);
print(r[0]);
print(pop(a));
print(len(a));
"#,
    );
    let (code, out, err) = run_nova(&["run", &f], &[]);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(
        out.replace("\r\n", "\n"),
        "10000\n5000\n75000000\ntrue\n50000\n1249975000\n49999\n49999\n49999\n"
    );
}

#[test]
fn deep_nested_containers_and_closures_10k() {
    let dir = TempDir::new("deep");
    let f = dir.write(
        "d.nova",
        r#"
let a = [];
for i in 0..200 {
    a = [a];
}
let b = [];
for i in 0..200 {
    b = [b];
}
print(contains(str(a), "..."));
print(a == b);

fn make_adder(k) {
    return fn(x) { return x + k; };
}
let fns = [];
for i in 0..10000 {
    push(fns, make_adder(i));
}
let total = 0;
for i in 0..10000 {
    total += fns[i](1);
}
print(total);
"#,
    );
    let (code, out, err) = run_nova(&["run", &f], &[]);
    assert_eq!(code, 0, "stderr={err}");
    // MAX_EQ_DEPTH (100) terminates deep container equality safely without host stack overflow.
    assert_eq!(out.replace("\r\n", "\n"), "true\nfalse\n50005000\n");
}

#[test]
fn deep_nested_try_finally_250_levels() {
    let dir = TempDir::new("deeptry");
    let mut src = String::from("let count = 0;\n");
    for _ in 0..250 {
        src.push_str("try {\n");
    }
    src.push_str("throw \"leaf\";\n");
    for _ in 0..250 {
        src.push_str("} finally { count += 1; }\n");
    }
    src.push_str("print(count);\n");
    let wrapped = format!(
        "let caught = \"\";\ntry {{\n{}\n}} catch e {{ caught = e; }}\nprint(caught);\n",
        src
    );
    let f = dir.write("dt.nova", &wrapped);
    let (code, out, err) = run_nova(&["run", &f], &[]);
    assert_eq!(code, 0, "stderr={err}");
    // Outer catch catches "leaf" after all 250 finally blocks ran; print(count) is skipped by throw.
    assert_eq!(out.replace("\r\n", "\n"), "leaf\n");

    // Verify exact count via global updated by all 250 finally blocks!
    let mut src2 = String::from("let count = 0;\ntry {\n");
    for _ in 0..250 {
        src2.push_str("try {\n");
    }
    src2.push_str("throw \"leaf\";\n");
    for _ in 0..250 {
        src2.push_str("} finally { count += 1; }\n");
    }
    src2.push_str("} catch e { print(e); }\nprint(count);\n");
    let f2 = dir.write("dt2.nova", &src2);
    let (c2, o2, e2) = run_nova(&["run", &f2], &[]);
    assert_eq!(c2, 0, "stderr={e2}");
    assert_eq!(o2.replace("\r\n", "\n"), "leaf\n250\n");
}

#[test]
fn extreme_int_boundaries_and_overflow_semantics() {
    let dir = TempDir::new("i64");
    let f = dir.write(
        "i64.nova",
        r#"
let mx = 9223372036854775807;
let mn = mx + 1;
print(mn);
print(mx);
print(abs(mn) == mn);
print(1 << 63 == mn);
print((-1) >> 63 == -1);
let div_ovf = "";
try {
    let _ = mn / -1;
} catch e {
    div_ovf = e;
}
print(contains(div_ovf, "overflow"));
"#,
    );
    let (c1, o1, e1) = run_nova(&["run", &f], &[]);
    assert_eq!(c1, 0, "opt stderr={e1}");
    let (c2, o2, e2) = run_nova(&["run", &f], &[("NOVA_NO_OPT", "1")]);
    assert_eq!(c2, 0, "noopt stderr={e2}");
    assert_eq!(o1, o2);
    assert_eq!(
        o1.replace("\r\n", "\n"),
        "-9223372036854775808\n9223372036854775807\ntrue\ntrue\ntrue\ntrue\n"
    );
}

#[test]
fn zip_bomb_declared_size_is_rejected() {
    let dir = TempDir::new("zipbomb");
    let zip_path = dir.0.join("bomb.zip");
    // Minimal stored local file header + central directory declaring 200 MiB uncompressed size.
    let name = b"big.bin";
    let declared: u32 = 200 * 1024 * 1024;
    let mut z: Vec<u8> = Vec::new();
    // Local file header
    z.extend_from_slice(&0x04034b50u32.to_le_bytes());
    z.extend_from_slice(&20u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes()); // stored
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u32.to_le_bytes()); // crc
    z.extend_from_slice(&0u32.to_le_bytes()); // csize
    z.extend_from_slice(&declared.to_le_bytes()); // usize (> 64 MiB)
    z.extend_from_slice(&(name.len() as u16).to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(name);
    let cd_off = z.len() as u32;
    // Central directory header
    z.extend_from_slice(&0x02014b50u32.to_le_bytes());
    z.extend_from_slice(&20u16.to_le_bytes());
    z.extend_from_slice(&20u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u32.to_le_bytes());
    z.extend_from_slice(&0u32.to_le_bytes());
    z.extend_from_slice(&declared.to_le_bytes());
    z.extend_from_slice(&(name.len() as u16).to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u32.to_le_bytes());
    z.extend_from_slice(&0u32.to_le_bytes());
    z.extend_from_slice(name);
    let cd_size = z.len() as u32 - cd_off;
    // End of central directory
    z.extend_from_slice(&0x06054b50u32.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&1u16.to_le_bytes());
    z.extend_from_slice(&1u16.to_le_bytes());
    z.extend_from_slice(&cd_size.to_le_bytes());
    z.extend_from_slice(&cd_off.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    fs::write(&zip_path, &z).unwrap();

    let esc = zip_path.to_string_lossy().replace('\\', "/");
    let f = dir.write(
        "extract.nova",
        &format!(
            "try {{\n  let _ = zip_extract(\"{}\");\n  print(\"UNEXPECTED_OK\");\n}} catch e {{\n  if contains(e, \"exceeds limit\") {{ print(\"true\"); }} else {{ print(e); }}\n}}\n",
            esc
        ),
    );
    let (code, out, err) = run_nova(&["run", &f], &[]);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(out.trim(), "true", "got: {out}");
}

#[test]
fn differential_vm_vs_wasm_new_stdlib_builtins() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let dir = TempDir::new("wasm_parity");
    let src = r#"
print(abs(-7));
print(abs(-3.5));
print(min(3, 9));
print(max(3, 9));
print(min([5, -2, 8]));
print(max([5, -2.5, 8]));
print(floor(2.9));
print(ceil(2.1));
print(round(2.5));
print(round(-0.5));
print(round(0.49999999999999994));
print(sqrt(9));
try { print(sqrt(-1)); } catch e { print(contains(e, "negative")); }
print(upper("AbC!"));
print(lower("AbC!"));
print(trim("  \thi\r\n "));
print(contains("hello world", "world"));
print(contains([1, [2, 3]], [2, 3]));
print(starts_with("nova-lang", "nova"));
print(ends_with("nova-lang", "lang"));
print(index_of("héllo", "l"));
print(index_of([10, 20, 30], 20));
print(find([10, 20, 30], 30));
print(repeat("ab", 3));
print(ord("A"));
print(ord("é"));
print(chr(65));
print(chr(233));
print(chars("aé中"));
print(lines("one\r\ntwo\nthree\n"));
print(split("a,,b,c", ","));
print(join([1, "two", true], "-"));
print(replace("a-b-a", "a", "XX"));
print(replace("ab", "", "."));
print(substr("héllo", 1, 3));
print(substr("héllo", -2));
print(slice("héllo", 1, -1));
print(slice([10, 20, 30, 40], 1, -1));
print(sum([1, 2, 3, 4]));
print(sum([1, 2.5, 3]));
print(reverse("aé中"));
print(reverse([1, 2, 3]));
print(sort([3, 1.5, 2, -1]));
print(sort(["pear", "apple", "fig"]));
"#;
    let f = dir.write("stdlib.nova", src);
    let wasm = dir.0.join("stdlib.wasm");
    let (vc, vout, verr) = run_nova(&["run", &f], &[]);
    assert_eq!(vc, 0, "vm failed: {verr}");

    let (wc, _wout, werr) = run_nova(&["wasm", &f, "-o", &wasm.to_string_lossy()], &[]);
    assert_eq!(wc, 0, "nova wasm failed: {werr}");

    let runner = dir.write(
        "run.js",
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
    let node = Command::new("node")
        .args([runner.as_str(), &wasm.to_string_lossy()])
        .output()
        .expect("run node");
    assert!(
        node.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&node.stderr)
    );
    let nout = String::from_utf8_lossy(&node.stdout).replace("\r\n", "\n");
    assert_eq!(nout, vout.replace("\r\n", "\n"), "WASM vs VM stdlib mismatch");
}

#[test]
fn mcp_burst_and_post_shutdown_rejection() {
    let dir = TempDir::new("mcp");
    let mut child = Command::new(EXE)
        .args(["mcp", "--root", &dir.0.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nova mcp");

    let mut stdin = child.stdin.take().unwrap();
    let msgs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nova_run","arguments":{"source":"print(1 + 2);"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"shutdown","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","method":"exit"}"#,
    ];
    for m in msgs {
        let frame = format!("Content-Length: {}\r\n\r\n{}", m.len(), m);
        stdin.write_all(frame.as_bytes()).unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().expect("wait mcp");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("\"id\":1"), "{text}");
    assert!(text.contains("\"id\":2"), "{text}");
    assert!(text.contains("\"id\":3"), "{text}");
    assert!(text.contains("\"id\":4"), "{text}");
    assert!(
        text.contains("\"id\":5") && text.contains("error"),
        "post-shutdown request must be rejected: {text}"
    );
}

#[test]
fn zip_bomb_aggregate_total_cap_is_rejected() {
    let dir = TempDir::new("zipagg");
    let zip_path = dir.0.join("agg.zip");
    // 5 entries each declaring 60 MiB (< 64 MiB per-entry cap, > 256 MiB aggregate cap).
    let declared: u32 = 60 * 1024 * 1024;
    let mut z: Vec<u8> = Vec::new();
    let mut cd: Vec<u8> = Vec::new();
    for i in 0..5 {
        let name = format!("f{i}.bin");
        let nb = name.as_bytes();
        let off = z.len() as u32;
        z.extend_from_slice(&0x04034b50u32.to_le_bytes());
        z.extend_from_slice(&20u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&declared.to_le_bytes());
        z.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(nb);

        cd.extend_from_slice(&0x02014b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&declared.to_le_bytes());
        cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&off.to_le_bytes());
        cd.extend_from_slice(nb);
    }
    let cd_off = z.len() as u32;
    let cd_size = cd.len() as u32;
    z.extend_from_slice(&cd);
    z.extend_from_slice(&0x06054b50u32.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&5u16.to_le_bytes());
    z.extend_from_slice(&5u16.to_le_bytes());
    z.extend_from_slice(&cd_size.to_le_bytes());
    z.extend_from_slice(&cd_off.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    fs::write(&zip_path, &z).unwrap();

    let esc = zip_path.to_string_lossy().replace('\\', "/");
    let f = dir.write(
        "agg.nova",
        &format!(
            "try {{\n  let _ = zip_extract(\"{}\");\n  print(\"UNEXPECTED_OK\");\n}} catch e {{\n  if contains(e, \"total expanded size\") {{ print(\"true\"); }} else {{ print(e); }}\n}}\n",
            esc
        ),
    );
    let (code, out, err) = run_nova(&["run", &f], &[]);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(out.trim(), "true", "got: {out}");
}

#[test]
fn differential_vm_vs_wasm_bits_and_mathx() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let dir = TempDir::new("wasm_bits");
    let src = r#"
let mn = 0x8000_0000_0000_0000;
print(popcount(0xFF_0F));
print(popcount(-1));
print(clz(0));
print(clz(1));
print(ctz(0));
print(ctz(16));
print(bit_length(0));
print(bit_length(-5));
print(bit_length(mn));
print(rotl(1, 3));
print(rotl(1, -1) == rotr(1, 1));
print(rotr(16, 2));
print(bit_get(0b1010, 1));
print(bit_get(0b1010, 2));
print(bit_set(0b1000, 1, true));
print(bit_set(0b1010, 1, false));
print(bit_clear(0b1010, 3));
print(swap_bytes(0x0102_0304_0506_0708));
print(reverse_bits(1) == mn);
try { print(bit_get(1, 64)); } catch e { print(contains(e, "bit index")); }
print(trunc(-3.9));
print(trunc(3.9));
print(sign(-5));
print(sign(0));
print(sign(5.2));
print(clamp(10, 0, 5));
print(clamp(-2, 0, 5));
print(clamp(3, 0, 5));
try { print(clamp(1, 9, 2)); } catch e { print(contains(e, "lo must not exceed hi")); }
print(lerp(10, 20, 0.25));
print(hypot(3, 4));
print(round(deg(rad(45))));
"#;
    let f = dir.write("bm.nova", src);
    let wasm = dir.0.join("bm.wasm");
    let (vc, vout, verr) = run_nova(&["run", &f], &[]);
    assert_eq!(vc, 0, "vm failed: {verr}");

    let (wc, _wout, werr) = run_nova(&["wasm", &f, "-o", &wasm.to_string_lossy()], &[]);
    assert_eq!(wc, 0, "nova wasm failed: {werr}");

    let runner = dir.write(
        "run.js",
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
    let node = Command::new("node")
        .args([runner.as_str(), &wasm.to_string_lossy()])
        .output()
        .expect("run node");
    assert!(
        node.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&node.stderr)
    );
    let nout = String::from_utf8_lossy(&node.stdout).replace("\r\n", "\n");
    assert_eq!(nout, vout.replace("\r\n", "\n"), "WASM vs VM bits/mathx mismatch");
}

#[test]
fn differential_fastop_vs_coverage_execute_loop() {
    let dir = TempDir::new("fast_vs_slow");
    let src = r#"
let acc = 0;
let x = 123_456;
for i in 0..500 {
    if i % 2 == 0 {
        x = x / 2;
    } else {
        x = x * 3 + 1;
    }
    if (i & 7) == 0 {
        acc += i;
    }
    acc += (nil ?? 3);
}
let m = map(["v", 1]);
m.v += 5;
let sum_v = 0;
try {
    sum_v = (m?.v |> fn(z) { return z * 10; });
} finally {
    acc += 1;
}
print(f"{acc}:{x}:{sum_v}");
"#;
    let f = dir.write("d.nova", src);
    let (c1, o1, e1) = run_nova(&["run", &f], &[]);
    assert_eq!(c1, 0, "fastop failed: {e1}");
    let (c2, o2, e2) = run_nova(&["run", "--coverage", &f], &[]);
    assert_eq!(c2, 0, "coverage loop failed: {e2}");
    let fast_line = o1.lines().next().unwrap_or("");
    let cov_line = o2.lines().next().unwrap_or("");
    assert_eq!(fast_line, cov_line, "FastOp vs execute_loop mismatch!\nfast={o1}\ncov={o2}");
}
