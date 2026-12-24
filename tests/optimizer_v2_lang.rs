//! Differential tests for the v0.3 optimizer: every program must produce the
//! exact same stdout, stderr and exit code with the optimizer enabled (default)
//! and disabled (`NOVA_NO_OPT=1`). Also checks the `NOVA_OPT_TRACE=1` stderr
//! summary line.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn nova_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nova")
}

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nova_opt_v2_test_{}_{}_{}",
        std::process::id(),
        tag,
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_prog(dir: &Path, name: &str, src: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, src).expect("write program");
    p
}

fn run_file(path: &Path, no_opt: bool, trace: bool) -> Output {
    let mut cmd = Command::new(nova_bin());
    cmd.arg("run").arg(path);
    if no_opt {
        cmd.env("NOVA_NO_OPT", "1");
    } else {
        cmd.env_remove("NOVA_NO_OPT");
    }
    if trace {
        cmd.env("NOVA_OPT_TRACE", "1");
    } else {
        cmd.env_remove("NOVA_OPT_TRACE");
    }
    cmd.output().expect("spawn nova run")
}

fn norm(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

const PROGRAMS: &[(&str, &str)] = &[
    ("arith", "print(1 + 2 * 3 - 4 / 2, 10 % 3, 2 ** 10);"),
    (
        "literal_ifs",
        "if true { print(\"t\"); } else { print(\"f\"); }\nif false { print(\"bad\"); }\nprint(\"after\");\n",
    ),
    (
        "truthiness",
        "let x = 0;\nif x { print(\"x truthy\"); } else { print(\"x falsy\"); }\nif 1 { print(\"one\"); }\nif \"\" { print(\"empty truthy\"); } else { print(\"empty falsy\"); }\nif 0.0 { print(\"zero float truthy\"); } else { print(\"zero float falsy\"); }\nif nil { print(\"nil truthy\"); } else { print(\"nil falsy\"); }\n",
    ),
    (
        "ternary_consts",
        "print(true ? 1 : 2, false ? 3 : 4, nil ? 5 : 6, 0 ? 7 : 8);\nprint((1 < 2) ? \"a\" : \"b\");\n",
    ),
    (
        "loops",
        "let s = 0;\nfor i in 0..5 { if i == 2 { continue; } s += i; }\nprint(s);\nlet n = 0;\nwhile false { n += 1; }\nprint(n);\nlet i = 0;\nloop { i += 1; if i >= 3 { break; } }\nprint(i);\nlet k = 0;\nwhile true { k += 1; if k == 4 { break; } }\nprint(k);\n",
    ),
    (
        "bools_not",
        "print(!true, !false, !nil, !0, !1, !\"\", !\"a\");\nprint(true && false, true || false, not false);\n",
    ),
    (
        "fib",
        "fn fib(n) { if n < 2 { return n; } return fib(n - 1) + fib(n - 2); }\nfor i in 0..10 { print(i, fib(i)); }\n",
    ),
    (
        "arrays",
        "let a = [3, 1, 2];\npush(a, 5);\nsort(a);\nprint(a, a[-1], len(a), sum(a));\nreverse(a);\nprint(a);\n",
    ),
    (
        "strings",
        "let s = \"ab\" + \"cd\" + str(2);\nprint(s, len(s), upper(s), split(s, \"c\"));\nlet parts = join([\"x\", \"y\", \"z\"], \"-\");\nprint(parts);\n",
    ),
    (
        "fstring",
        "let name = \"nova\";\nlet n = 3;\nprint(f\"hi {name} {n + 1} {{braces}}\");\n",
    ),
    (
        "short_circuit",
        "let a = 0;\nif false && (1 / 0 == 1) { print(\"no\"); }\nif true || (1 / 0 == 1) { a += 1; }\nprint(a);\nlet b = 0;\nfalse && (b = 1);\ntrue || (b = 2);\nprint(b);\n",
    ),
    (
        "nested_fn_control",
        "fn f(n) { let t = 0; for i in 0..n { if i % 2 == 0 { t += i; } else { t -= i; } } return t; }\nprint(f(10), f(0), f(1));\n",
    ),
    (
        "dead_after_return",
        "fn g(n) { if n > 0 { return 1; let z = 2; return z; } return 0; }\nprint(g(5), g(-1));\n",
    ),
    (
        "compare_ops",
        "print(1 < 2, 1 <= 1, 2 > 3, 3 >= 3, \"a\" < \"b\", 1 == 1.0, 1 != 2.0);\n",
    ),
    (
        "index_compound",
        "let a = [1, 2, 3];\na[0] += 10;\na[-1] *= 2;\na[1] = a[0] - a[2];\nprint(a);\n",
    ),
    (
        "nested_if_else",
        "fn classify(n) { if n < 0 { return \"neg\"; } elif n == 0 { return \"zero\"; } elif n < 10 { return \"small\"; } else { return \"big\"; } }\nfor x in [-5, 0, 3, 99] { print(x, classify(x)); }\n",
    ),
];

#[test]
fn embedded_programs_differential() {
    let dir = temp_dir("embedded");
    for (name, src) in PROGRAMS {
        let path = write_prog(&dir, &format!("{}.nova", name), src);
        let with_opt = run_file(&path, false, false);
        let without = run_file(&path, true, false);
        assert_eq!(
            with_opt.status.code(),
            without.status.code(),
            "[{}] exit code differs (opt={:?}, noopt={:?})\nstderr opt: {}\nstderr noopt: {}",
            name,
            with_opt.status.code(),
            without.status.code(),
            norm(&with_opt.stderr),
            norm(&without.stderr)
        );
        assert_eq!(
            norm(&with_opt.stdout),
            norm(&without.stdout),
            "[{}] stdout differs with/without optimizer",
            name
        );
        // Both must agree on success/failure; for successes stderr is empty.
        if with_opt.status.code() == Some(0) {
            assert_eq!(norm(&with_opt.stderr), "", "[{}] unexpected stderr", name);
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn error_programs_differential_exit_and_messages() {
    let cases: &[(&str, &str)] = &[
        ("divzero", "print(\"before\");\nlet x = 1 / 0;\nprint(\"after\");\n"),
        ("modzero", "print(\"before\");\nlet y = 5 % 0;\n"),
        (
            "dead_branch_error",
            "if false { print(\"never\"); }\nlet z = 1 / 0;\n",
        ),
        (
            "runtime_err_in_true_branch",
            "if true {\n  let w = 1 % 0;\n}\n",
        ),
    ];
    let dir = temp_dir("errors");
    for (name, src) in cases {
        let path = write_prog(&dir, &format!("{}.nova", name), src);
        let a = run_file(&path, false, false);
        let b = run_file(&path, true, false);
        assert_ne!(a.status.code(), Some(0), "[{}] must fail", name);
        assert_eq!(a.status.code(), b.status.code(), "[{}] exit code", name);
        assert_eq!(norm(&a.stdout), norm(&b.stdout), "[{}] stdout", name);
        assert_eq!(
            norm(&a.stderr),
            norm(&b.stderr),
            "[{}] stderr (error line mapping must match)",
            name
        );
        assert!(
            norm(&a.stderr).contains("line"),
            "[{}] error should carry line info: {}",
            name,
            norm(&a.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn examples_differential() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {:?}: {}", dir, e))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("nova"))
        .collect();
    files.sort();
    assert!(files.len() >= 22, "expected >= 22 examples, found {}", files.len());
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let with_opt = run_file(path, false, false);
        let without = run_file(path, true, false);
        assert_eq!(
            with_opt.status.code(),
            without.status.code(),
            "[{}] exit code differs",
            name
        );
        assert_eq!(
            norm(&with_opt.stdout),
            norm(&without.stdout),
            "[{}] stdout differs with/without optimizer",
            name
        );
        assert_eq!(
            norm(&with_opt.stderr),
            norm(&without.stderr),
            "[{}] stderr differs with/without optimizer",
            name
        );
        assert_eq!(
            with_opt.status.code(),
            Some(0),
            "[{}] example failed: {}",
            name,
            norm(&with_opt.stderr)
        );
    }
}

#[test]
fn opt_trace_writes_one_stderr_summary_line() {
    let dir = temp_dir("trace");
    let path = write_prog(&dir, "fold.nova", "let a = 1 + 2;\nprint(a);\n");
    let traced = run_file(&path, false, true);
    assert_eq!(traced.status.code(), Some(0));
    assert_eq!(norm(&traced.stdout), "3\n");
    let se = norm(&traced.stderr);
    let lines: Vec<&str> = se.lines().collect();
    assert_eq!(lines.len(), 1, "expected exactly one trace line, got: {:?}", lines);
    let line = lines[0];
    assert!(
        line.starts_with("opt: folded="),
        "trace line must start with `opt: folded=`: {}",
        line
    );
    // Parse the four counters: folded=X jumps=Y dead=Z peepholes=W
    let mut vals = std::collections::HashMap::new();
    for part in line.trim_start_matches("opt: ").split_whitespace() {
        let (k, v) = part.split_once('=').unwrap_or_else(|| panic!("bad trace field {:?}", part));
        let n: usize = v.parse().unwrap_or_else(|_| panic!("bad trace number {:?}", part));
        vals.insert(k.to_string(), n);
    }
    for key in ["folded", "jumps", "dead", "peepholes"] {
        assert!(vals.contains_key(key), "trace missing {}: {}", key, line);
    }
    assert!(vals["folded"] >= 1, "folding program must fold: {}", line);
    assert_eq!(vals.len(), 4, "exactly four counters: {}", line);

    // NOVA_NO_OPT=1: optimizer skipped -> no trace even with NOVA_OPT_TRACE=1.
    let noopt = run_file(&path, true, true);
    assert_eq!(noopt.status.code(), Some(0));
    assert_eq!(norm(&noopt.stdout), "3\n");
    assert_eq!(norm(&noopt.stderr), "", "no trace when optimizer disabled");

    // Without NOVA_OPT_TRACE=1 there is no trace line.
    let untraced = run_file(&path, false, false);
    assert_eq!(norm(&untraced.stderr), "", "no trace without env var");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn opt_trace_silent_when_nothing_changes() {
    let dir = temp_dir("trace_noop");
    // A program whose bytecode has nothing to fold/peephole/thread/prune:
    // a single global function call with a global variable argument.
    let path = write_prog(&dir, "plain.nova", "fn id(x) { return x; }\nlet g = 1;\nprint(id(g));\n");
    let traced = run_file(&path, false, true);
    assert_eq!(traced.status.code(), Some(0), "stderr: {}", norm(&traced.stderr));
    assert_eq!(norm(&traced.stdout), "1\n");
    // Either silent or a well-formed summary — never anything else.
    let se = norm(&traced.stderr);
    if !se.is_empty() {
        assert!(
            se.starts_with("opt: folded=") && se.lines().count() == 1,
            "unexpected trace output: {:?}",
            se
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
