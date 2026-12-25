//! End-to-end tests for the 5 Stage B language features:
//!   - Null coalescing (`??`)
//!   - Optional chaining (`?.field`, `?.[index]`)
//!   - Compound bitwise/shift assignments (`&=`, `|=`, `^=`, `<<=`, `>>=`)
//!   - `do { ... } while cond;` loops (with `break`, `continue`, labels)
//!   - `try { ... } catch e { ... } finally { ... }` and `try { ... } finally { ... }`
//! Plus `nova fmt` round-trip, `--typecheck=strict`, `NOVA_NO_OPT=1` parity,
//! and optional C99 backend parity when `gcc` is installed.

use std::env;
use std::fs;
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
            "nova_feat_{}_{}_{}_{}",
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

fn run_nova(args: &[&str], no_opt: bool) -> (i32, String, String) {
    let mut cmd = Command::new(EXE);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if no_opt {
        cmd.env("NOVA_NO_OPT", "1");
    }
    let out = cmd.output().expect("spawn nova");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn assert_vm_eq(tag: &str, src: &str, expected: &str) {
    let dir = TempDir::new(tag);
    let f = dir.write("t.nova", src);
    let (c1, out1, err1) = run_nova(&["run", &f], false);
    assert_eq!(c1, 0, "opt failed ({tag}): stderr={err1}\nstdout={out1}");
    assert_eq!(out1.replace("\r\n", "\n"), expected, "opt output ({tag})");

    let (c2, out2, err2) = run_nova(&["run", &f], true);
    assert_eq!(c2, 0, "noopt failed ({tag}): stderr={err2}\nstdout={out2}");
    assert_eq!(out2.replace("\r\n", "\n"), expected, "noopt output ({tag})");
}

#[test]
fn null_coalesce_short_circuit_and_falsy_preservation() {
    assert_vm_eq(
        "coalesce",
        r#"
let calls = 0;
fn side(v) {
    calls += 1;
    return v;
}
print(nil ?? 42);
print(0 ?? 99);
print("" ?? "fallback");
print(false ?? true);
print([] ?? [1]);
print(map() ?? map(["a", 1]));
print(nil ?? nil ?? "third");
print(10 ?? side(20));
print(calls);
print(nil ?? side(30));
print(calls);
"#,
        "42\n0\n\nfalse\n[]\n{}\nthird\n10\n0\n30\n1\n",
    );
}

#[test]
fn optional_chaining_short_circuits_and_propagates_real_errors() {
    assert_vm_eq(
        "optchain",
        r#"
let calls = 0;
fn idx() {
    calls += 1;
    return "x";
}
let n = nil;
print(n?.foo);
print(n?.["bar"]);
print(n?.[idx()]);
print(calls);
let obj = map(["a", map(["b", [10, 20, 30]])]);
print(obj?.a?.b?.[1]);
print(obj?.a?.b?.[-1]);
let caught = "";
try {
    print(obj?.missing);
} catch e {
    caught = e;
}
print(contains(caught, "key not found"));
"#,
        "nil\nnil\nnil\n0\n20\n30\ntrue\n",
    );
}

#[test]
fn optional_chaining_assignment_rejected() {
    let dir = TempDir::new("optassign");
    let f = dir.write("bad.nova", "let a = map();\na?.b = 1;\n");
    let (code, _out, err) = run_nova(&["run", &f], false);
    assert_ne!(code, 0, "optional chain must not be assignable");
    assert!(!err.is_empty(), "expected error message");
}

#[test]
fn compound_bitwise_assignments_all_targets_and_errors() {
    assert_vm_eq(
        "bitassign",
        r#"
let g = 15;
g &= 10;
print(g);
g |= 5;
print(g);
g ^= 3;
print(g);
g <<= 2;
print(g);
g >>= 1;
print(g);

fn local_test() {
    let x = 255;
    x &= 15;
    x |= 48;
    x ^= 16;
    x <<= 3;
    x >>= 2;
    return x;
}
print(local_test());

let arr = [6, 12];
arr[0] &= 10;
arr[1] <<= 2;
print(arr);

let m = map(["bits", 5]);
m.bits |= 8;
m.bits ^= 1;
print(m.bits);

let err_hit = false;
try {
    let s = "abc";
    s &= 1;
} catch e {
    err_hit = true;
}
print(err_hit);
"#,
        "10\n15\n12\n48\n24\n94\n[2, 48]\n12\ntrue\n",
    );
}

#[test]
fn do_while_semantics_continue_break_and_labels() {
    assert_vm_eq(
        "dowhile",
        r#"
let n = 0;
do {
    n += 1;
} while false;
print(n);

let log = [];
let i = 0;
do {
    i += 1;
    if i == 2 {
        continue;
    }
    push(log, i);
    if i == 4 {
        break;
    }
} while i < 10;
print(log);

// continue must re-evaluate condition (terminate when cond becomes false)
let c = 0;
do {
    c += 1;
    continue;
} while c < 3;
print(c);

let hits = 0;
'outer: do {
    let j = 0;
    do {
        j += 1;
        hits += 1;
        if j == 2 {
            break 'outer;
        }
    } while j < 5;
} while true;
print(hits);
"#,
        "1\n[1, 3, 4]\n3\n2\n",
    );
}

#[test]
fn try_catch_finally_normal_error_rethrow_return_break_continue_nested() {
    assert_vm_eq(
        "finally",
        r#"
let trace = [];

// 1. normal exit
try {
    push(trace, "t1");
} catch e {
    push(trace, "c1");
} finally {
    push(trace, "f1");
}

// 2. caught error
try {
    push(trace, "t2");
    throw "boom";
} catch e {
    push(trace, "c2:" + e);
} finally {
    push(trace, "f2");
}

// 3. try/finally without catch (rethrows)
try {
    try {
        push(trace, "t3");
        throw "up";
    } finally {
        push(trace, "f3");
    }
} catch e {
    push(trace, "outer:" + e);
}

// 4. error thrown inside catch still runs finally
try {
    try {
        throw "e1";
    } catch e {
        push(trace, "c4:" + e);
        throw "e2";
    } finally {
        push(trace, "f4");
    }
} catch e {
    push(trace, "outer4:" + e);
}

// 5. return inside try preserves value and runs finally
fn ret_try() {
    try {
        return 77;
    } finally {
        push(trace, "f5");
    }
}
print(ret_try());

// 6. return inside catch preserves value and runs finally
fn ret_catch() {
    try {
        throw "x";
    } catch e {
        return 88;
    } finally {
        push(trace, "f6");
    }
}
print(ret_catch());

// 7. break & continue inside try/finally
let loop_sum = 0;
for i in 0..5 {
    try {
        if i == 1 {
            continue;
        }
        if i == 3 {
            break;
        }
        loop_sum += i;
    } finally {
        push(trace, "fl:" + str(i));
    }
}
print(loop_sum);

// 8. nested try/finally LIFO order
try {
    try {
        push(trace, "in");
    } finally {
        push(trace, "f_inner");
    }
} finally {
    push(trace, "f_outer");
}

print(join(trace, ","));
"#,
        "77\n88\n2\nt1,f1,t2,c2:boom,f2,t3,f3,outer:up,c4:e1,f4,outer4:e2,f5,f6,fl:0,fl:1,fl:2,fl:3,in,f_inner,f_outer\n",
    );
}

#[test]
fn fmt_and_strict_typecheck_accept_new_features() {
    let dir = TempDir::new("fmt_tc");
    let src = r#"fn demo(x: int) -> int {
    let v: int = nil ?? x;
    v &= 255;
    v |= 16;
    v ^= 1;
    v <<= 1;
    v >>= 1;
    let c: int = 0;
    do {
        c += 1;
    } while c < 2;
    try {
        return v + c;
    } catch e {
        return 0;
    } finally {
        let _ = 1;
    }
}
print(demo(42));
"#;
    let f = dir.write("demo.nova", src);
    let (tc, _out, terr) = run_nova(&["check", "--typecheck=strict", &f], false);
    assert_eq!(tc, 0, "strict typecheck failed: {terr}");

    let (fc, fout, ferr) = run_nova(&["fmt", &f], false);
    assert_eq!(fc, 0, "fmt failed: {ferr}");
    let f2 = dir.write("demo2.nova", &fout);
    let (rc, rout, rerr) = run_nova(&["run", &f2], false);
    assert_eq!(rc, 0, "formatted run failed: {rerr}");
    assert_eq!(rout.replace("\r\n", "\n"), "61\n");
}

#[test]
fn c_backend_parity_for_new_features() {
    // Auto-skip cleanly if gcc is not installed.
    if Command::new("gcc").arg("--version").output().is_err() {
        return;
    }
    let dir = TempDir::new("cparity");
    let src = r#"
let trace = [];
fn f_ret(x) {
    try {
        if x == 1 {
            return 11;
        }
        throw "err";
    } catch e {
        return 22;
    } finally {
        push(trace, "fr:" + str(x));
    }
}
print(f_ret(1));
print(f_ret(2));
let i = 0;
do {
    try {
        i += 1;
        if i == 2 {
            continue;
        }
        if i == 4 {
            break;
        }
        push(trace, "b:" + str(i));
    } finally {
        push(trace, "fl:" + str(i));
    }
} while i < 10;
let g = 7;
g &= 6;
g |= 8;
g ^= 1;
g <<= 2;
g >>= 1;
print(g);
print(nil ?? 55);
print(0 ?? 55);
let m = map(["k", 9]);
print(m?.k);
print(nil?.k);
print(join(trace, ","));
"#;
    let f = dir.write("c.nova", src);
    let (vc, vout, verr) = run_nova(&["run", &f], false);
    assert_eq!(vc, 0, "vm failed: {verr}");

    let exe_out = dir.0.join(if cfg!(windows) { "c.exe" } else { "c.out" });
    let (cc, _cout, cerr) = run_nova(&["cc", &f, "-o", &exe_out.to_string_lossy()], false);
    assert_eq!(cc, 0, "nova cc failed: {cerr}");
    let run = Command::new(&exe_out).output().expect("run compiled exe");
    assert!(
        run.status.success(),
        "compiled exe failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let gout = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
    assert_eq!(gout, vout.replace("\r\n", "\n"), "C99 vs VM mismatch");
}

#[test]
fn hex_binary_octal_underscores_raw_strings_and_escapes() {
    assert_vm_eq(
        "literals",
        r#"
print(0xFF);
print(0xDEAD_BEEF);
print(0b1010_0101);
print(0o755);
print(1_000_000);
print(3.5_0 + 0.5_0);
print(0x8000_0000_0000_0000 == (1 << 63));
print(r"a\nb\tc\d");
print("\x41\x42\x43");
print("\u{41}\u{e9}");
print(f"ok={0x10}_{0b11}");
"#,
        "255\n3735928559\n165\n493\n1000000\n4\ntrue\na\\nb\\tc\\d\nABC\nAé\nok=16_3\n",
    );

    let dir = TempDir::new("bad_lits");
    for (name, bad) in [
        ("hx.nova", "print(0x);\n"),
        ("bn.nova", "print(0b2);\n"),
        ("tr.nova", "print(1_);\n"),
        ("su.nova", "print(\"\\u{D800}\");\n"),
        ("bx.nova", "print(\"\\xZZ\");\n"),
    ] {
        let f = dir.write(name, bad);
        let (code, _out, err) = run_nova(&["run", &f], false);
        assert_ne!(code, 0, "{name} should fail");
        assert!(!err.is_empty(), "{name} should print error");
    }
}

#[test]
fn pipe_operator_chaining_and_partial_args() {
    assert_vm_eq(
        "pipe",
        r#"
fn dbl(x) { return x * 2; }
fn add(a, b) { return a + b; }
print(10 |> dbl |> add(5));
print([0, 1, 2, 3, 4] |> reverse |> join("-"));
print("  nova  " |> trim |> upper);
print(nil ?? 7 |> dbl);
"#,
        "25\n4-3-2-1-0\nNOVA\n14\n",
    );
}

#[test]
fn run_stats_and_bench_compare_flags() {
    let dir = TempDir::new("cli_flags");
    let f = dir.write("s.nova", "let x = 1_000;\nprint(x * 2);\n");
    let (code, out, err) = run_nova(&["run", "--stats", &f], false);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(out.trim(), "2000");
    assert!(err.contains("stats: ops=") && err.contains("duration_ms="), "stderr={err}");

    let base = dir.write(
        "base.txt",
        "fib               bench/fib.nova                  median=   50.000 ms  min=   45.000 ms  runs=1  ok\n",
    );
    let (bc, bout, berr) = run_nova(&["bench", "fib", "--runs", "1", "--compare", &base], false);
    assert_eq!(bc, 0, "bench stderr={berr}\nstdout={bout}");
    assert!(bout.contains("vs ") && bout.contains("compare:"), "stdout={bout}");
}
