//! Black-box fuzz / robustness tests for the `nova` binary.
//!
//! Zero external crates: inline seeded PRNG (xorshift64*), temp workdirs under
//! `std::env::temp_dir()` with unique names, cleaned up on drop, and a manual
//! per-process timeout (3 s) so a hang is reported instead of stalling the suite.
//!
//! Sections:
//!   (a) token-soup programs          — exit 0/1, never 101, no "panicked"
//!   (b) generated valid programs     — stdout + exit identical with/without NOVA_NO_OPT=1
//!   (c) corrupt `.novac` bytecode    — truncations + random flips rejected cleanly
//!   (d) pathological sources         — deep nesting, huge identifier, empty, BOM
//!   (e) REPL garbage pipe            — no panic, no prompt text in non-TTY output
//!   (f) new-syntax programs          — match / import / f-strings / closures in loops
//!   (g) mutation fuzz                — token edits of 10 examples; no panic, exit 0/1
//!   (h) deep nesting                 — match / ternary / f-strings 200 levels deep
//!   (i) match+import `.novac` fuzz    — header/payload bit flips + random truncations
//!   (j) malformed try/catch          — fixed bad shapes + try/catch token soup
//!   (k) import edge cases            — chain / diamond / unicode / dir / traversal
//!   (l) match arm mutation           — valid match programs with corrupted arms
//!   (m) exception `.novac` fuzz       — flips + truncations of an exception build
//!   (n) struct fuzz                  — duplicate fields, forward defaults, non-map access, aliases
//!   (o) builtin argument fuzz        — random arities/types over fmtx/json/crypto/regex/mathx
//!   (p) exception control flow       — nested try, throws in closures, break/continue/return
//!   (q) struct+exception `.novac`    — flips + truncations of a struct/exception/closure build
//!   (r) REPL junk round 3            — structs/imports/try with :doc/:type/:ast/:disasm
//!   (s) namespaced imports           — `as ns` / `{a, b as c} from`, cycles, collisions
//!   (t) nested destructuring         — `[a, [b, c]]` / `{x, y: {z}}`, 50 deep, bad shapes
//!   (u) range patterns in match      — `a..b`, `a..=b`, reversed, float/string bounds
//!   (v) net builtins in sandbox      — NOVA_SANDBOX=1: clean errors, no socket attempts
//!   (w) misc builtin argument fuzz   — csv/format_float/parse_float/hex_dump/levenshtein…
//!   (x) REPL junk round 4            — namespaced imports, destructuring, range patterns
//!   (y) new-syntax `.novac` fuzz     — flips + truncations of an import/destr/range build
//!
//! Every count scales with `NOVA_FUZZ_N` (default 1, clamped to 1..=20).
//! Cases are distributed over a small worker pool inside each section so the
//! whole file finishes in a couple of minutes in a release build even on
//! machines with slow process creation.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EXE: &str = env!("CARGO_BIN_EXE_nova");
const RUN_TIMEOUT_MS: u64 = 3000;

fn fuzz_mult() -> usize {
    match env::var("NOVA_FUZZ_N") {
        Ok(v) => v.trim().parse::<usize>().unwrap_or(1).clamp(1, 20),
        Err(_) => 1,
    }
}

fn worker_count() -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4)
}

// ---------------------------------------------------------------------------
// Deterministic PRNG (xorshift64*)
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03 | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        debug_assert!(hi >= lo);
        lo + (self.next() % ((hi - lo + 1) as u64)) as i64
    }
}

fn seeded(base: u64, index: usize) -> Rng {
    Rng::new(base ^ (index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17))
}

// ---------------------------------------------------------------------------
// Temp dir (unique per test run, removed on drop)
// ---------------------------------------------------------------------------

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let seq = DIR_SEQ.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = env::temp_dir().join(format!(
            "nova_fuzz_lang_{}_{}_{}_{}",
            tag,
            std::process::id(),
            seq,
            nanos
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
    fn path_str(&self, name: &str) -> String {
        self.file(name).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Worker pool: runs `f(index, worker)` for 0..count across `workers` threads,
// collects assertion failures, and re-panics once after all workers finish.
// ---------------------------------------------------------------------------

fn run_cases<F>(count: usize, workers: usize, f: F)
where
    F: Fn(usize, usize) + Sync,
{
    let next = AtomicUsize::new(0);
    let failures: Mutex<Vec<String>> = Mutex::new(Vec::new());
    thread::scope(|s| {
        for w in 0..workers {
            let next = &next;
            let failures = &failures;
            let f = &f;
            s.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= count {
                    break;
                }
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(i, w)));
                if let Err(payload) = outcome {
                    let text = payload
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_else(|| "<non-string panic>".to_string());
                    failures.lock().unwrap().push(format!("case {}: {}", i, text));
                }
            });
        }
    });
    let mut fails = match failures.into_inner() {
        Ok(v) => v,
        Err(p) => p.into_inner(),
    };
    if !fails.is_empty() {
        fails.sort();
        let shown: Vec<String> = fails.iter().take(3).cloned().collect();
        panic!(
            "{} failing case(s); first {}:\n{}",
            fails.len(),
            shown.len(),
            shown.join("\n---\n")
        );
    }
}

// ---------------------------------------------------------------------------
// Subprocess runner with timeout + drained pipes
// ---------------------------------------------------------------------------

struct RunOut {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

impl RunOut {
    fn assert_no_panic(&self, ctx: &str) {
        assert!(
            !self.timed_out,
            "{}: process did not finish within {} ms",
            ctx, RUN_TIMEOUT_MS
        );
        assert!(
            !self.stderr.contains("panicked"),
            "{}: panic text on stderr:\n{}",
            ctx,
            self.stderr
        );
        assert!(
            !self.stdout.contains("panicked"),
            "{}: panic text on stdout:\n{}",
            ctx,
            self.stdout
        );
        assert_ne!(
            self.code,
            Some(101),
            "{}: Rust panic exit code 101\nstderr:\n{}",
            ctx,
            self.stderr
        );
    }
}

fn run_nova(args: &[&str], stdin_data: Option<&[u8]>, envs: &[(&str, &str)]) -> RunOut {
    let mut cmd = Command::new(EXE);
    cmd.args(args);
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }

    let mut child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {:?}: {}", args, e));

    if let Some(data) = stdin_data {
        if let Some(mut si) = child.stdin.take() {
            let owned = data.to_vec();
            thread::spawn(move || {
                let _ = si.write_all(&owned);
            });
        }
    }

    let mut so = child.stdout.take().expect("stdout pipe");
    let mut se = child.stderr.take().expect("stderr pipe");
    let t_out = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = so.read_to_end(&mut buf);
        buf
    });
    let t_err = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = se.read_to_end(&mut buf);
        buf
    });

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= Duration::from_millis(RUN_TIMEOUT_MS) {
                    let _ = child.kill();
                    let st = child.wait().ok();
                    timed_out = true;
                    break st;
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break None,
        }
    };

    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();

    RunOut {
        code: status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        timed_out,
    }
}

// ---------------------------------------------------------------------------
// (a) Token-soup programs
// ---------------------------------------------------------------------------

const SOUP_TOKENS: &[&str] = &[
    "let", "fn", "if", "else", "elif", "while", "for", "in", "return", "break", "continue",
    "true", "false", "nil", "and", "or", "not", "print", "len", "str", "f", "x", "a", "tmp",
    "foo", "_z", "0", "1", "2", "42", "3.14", "\"hi\"", "\"a b\"", "f\"x{a}\"", "f\"{1 + 2}\"",
    "+", "-", "*", "/", "%", "**", "==", "!=", "<", "<=", ">", ">=", "&&", "||", "!", "=", "+=",
    "-=", "*=", "/=", "?", ":", "..", "(", ")", "[", "]", "{", "}", ",", ";", "\\", "@", "#",
    "$", "`", "~", "&", "|", "...",
];

const LINE_NOISE: &[&str] = &["", "   ", "\t", "// note", "/* c */", "//", "/*", "*/", "@@", "##"];

fn gen_soup(rng: &mut Rng) -> String {
    let ntok = 1 + rng.below(28);
    let mut out = String::new();
    for i in 0..ntok {
        if i > 0 {
            let sep = match rng.below(6) {
                0 | 1 | 2 => " ",
                3 => "\n",
                4 => "  ",
                _ => "\t",
            };
            out.push_str(sep);
        }
        if rng.below(5) == 0 {
            out.push_str(LINE_NOISE[rng.below(LINE_NOISE.len())]);
        } else {
            out.push_str(SOUP_TOKENS[rng.below(SOUP_TOKENS.len())]);
        }
    }
    out.push('\n');
    out
}

#[test]
fn token_soup_never_panics() {
    let count = 300 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("soup{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0xC0FF_EE12_3456_789A, i);
        let src = gen_soup(&mut rng);
        let path = dirs[w].file("soup.nova");
        let path_s = dirs[w].path_str("soup.nova");
        fs::write(&path, &src).expect("write soup program");

        let out = run_nova(&["run", &path_s], None, &[]);
        let ctx = format!("soup #{} source:\n{}", i, src);
        out.assert_no_panic(&ctx);
        assert!(
            matches!(out.code, Some(0) | Some(1)),
            "{}: unexpected exit code {:?}\nstderr:\n{}",
            ctx,
            out.code,
            out.stderr
        );
        if out.code == Some(1) {
            assert!(
                out.stderr.contains("error:"),
                "{}: exit 1 without an 'error:' diagnostic\nstderr:\n{}",
                ctx,
                out.stderr
            );
        }
    });
}

// ---------------------------------------------------------------------------
// (b) Generated valid programs: optimizer differential (NOVA_NO_OPT=1)
// ---------------------------------------------------------------------------

fn gen_valid_program(rng: &mut Rng) -> String {
    let a = rng.range(-100, 100);
    let b = rng.range(1, 20);
    let c = rng.range(0, 50);
    let d = rng.range(1, 10);
    let m = rng.range(97, 1009);
    let k = rng.range(3, 9);
    let n = rng.range(1, 12);
    let lim = rng.range(0, 8);
    let mul = rng.range(1, 5);
    let s = rng.range(0, 20);
    format!(
        "let a = {a};\n\
         let b = {b};\n\
         let acc = a * b + {c};\n\
         if acc % 3 == 0 {{\n    acc += b;\n\
         }} elif acc % 3 == 1 {{\n    acc -= {d};\n\
         }} else {{\n    acc *= 2;\n}}\n\
         let fl = acc * 0.5 + b;\n\
         acc += 2 ** (b % 5);\n\
         let i = 0;\n\
         while i < {n} {{\n    acc = (acc * {k} + i) % {m};\n    i += 1;\n}}\n\
         for j in 0..{lim} {{\n    if j % 2 == 0 {{\n        acc += j * {mul};\n    }}\n}}\n\
         let t = acc > 200 ? acc - 100 : acc + 100;\n\
         let s = {s};\n\
         let arr = [acc, s];\n\
         if acc > 100 {{\n    print(\"big\", acc, t, s + a, arr[0] + arr[1], fl);\n\
         }} else {{\n    print(\"small\", acc - s, a * b, t, arr, fl);\n}}\n"
    )
}

#[test]
fn generated_valid_programs_opt_parity() {
    let count = 150 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("diff{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x0BAD_5EED_2026_1217, i);
        let src = gen_valid_program(&mut rng);
        let path = dirs[w].file("gen.nova");
        let path_s = dirs[w].path_str("gen.nova");
        fs::write(&path, &src).expect("write generated program");

        let with_opt = run_nova(&["run", &path_s], None, &[("NOVA_NO_OPT", "0")]);
        let no_opt = run_nova(&["run", &path_s], None, &[("NOVA_NO_OPT", "1")]);

        let ctx = format!("generated #{} source:\n{}", i, src);
        with_opt.assert_no_panic(&ctx);
        no_opt.assert_no_panic(&ctx);
        assert_eq!(
            with_opt.code,
            Some(0),
            "{}: optimized run failed\nstderr:\n{}",
            ctx,
            with_opt.stderr
        );
        assert_eq!(
            no_opt.code,
            Some(0),
            "{}: NOVA_NO_OPT=1 run failed\nstderr:\n{}",
            ctx,
            no_opt.stderr
        );
        assert_eq!(
            with_opt.stdout, no_opt.stdout,
            "{}: stdout differs with/without NOVA_NO_OPT=1",
            ctx
        );
        assert_eq!(with_opt.code, no_opt.code, "{}: exit differs", ctx);
        assert_eq!(with_opt.stderr, "", "{}: unexpected stderr", ctx);
    });
}

// ---------------------------------------------------------------------------
// (c) Corrupt bytecode files
// ---------------------------------------------------------------------------

const NOVAC_SRC: &str = "print(1 + 2);\n";

/// `nova run` and `nova disasm` both load a `.novac` through `serialize::decode_file`,
/// so exercising either command on a corrupt file covers the same validation path.
/// Cases alternate between the two commands; both are exercised many times.
fn assert_novac_rejected(bytes: &[u8], bad_path: &str, cmd: &str, ctx: &str) {
    fs::write(bad_path, bytes).expect("write corrupt novac");
    let out = run_nova(&[cmd, bad_path], None, &[]);
    out.assert_no_panic(&format!("{} [{}]", ctx, cmd));
    assert_eq!(
        out.code,
        Some(1),
        "{} [{}]: corrupt bytecode must exit 1, got {:?}\nstdout:\n{}\nstderr:\n{}",
        ctx,
        cmd,
        out.code,
        out.stdout,
        out.stderr
    );
    assert!(
        out.stderr.contains("error:"),
        "{} [{}]: missing 'error:' on stderr:\n{}",
        ctx,
        cmd,
        out.stderr
    );
}

#[test]
fn corrupt_bytecode_rejected_cleanly() {
    let dir = TempDir::new("novac");
    let src_path = dir.file("prog.nova");
    let good_path = dir.file("prog.novac");
    let src_s = src_path.to_string_lossy().into_owned();
    let good_s = good_path.to_string_lossy().into_owned();

    fs::write(&src_path, NOVAC_SRC).expect("write source");
    let b = run_nova(&["build", &src_s, "-o", &good_s], None, &[]);
    b.assert_no_panic("build");
    assert_eq!(b.code, Some(0), "build failed:\n{}", b.stderr);
    assert!(
        b.stdout.contains("built "),
        "unexpected build output: {}",
        b.stdout
    );

    let good = fs::read(&good_path).expect("read good novac");
    assert!(good.len() > 40, "novac unexpectedly small: {}", good.len());
    assert_eq!(&good[..4], b"NOVB");

    // Sanity: the uncorrupted file runs cleanly.
    let ok = run_nova(&["run", &good_s], None, &[]);
    ok.assert_no_panic("good run");
    assert_eq!(ok.code, Some(0), "good novac failed:\n{}", ok.stderr);

    // 1) Truncations at every 5th offset (0, 5, 10, ...). The first two cuts
    //    exercise both commands explicitly, then the rest alternate run/disasm.
    let bad_path = dir.file("bad.novac");
    let bad_s = bad_path.to_string_lossy().into_owned();
    let mut cut_index = 0usize;
    for cut in (0..good.len()).step_by(5) {
        let cmd = match cut_index {
            0 => "run",
            1 => "disasm",
            n => {
                if n % 2 == 0 {
                    "run"
                } else {
                    "disasm"
                }
            }
        };
        assert_novac_rejected(
            &good[..cut],
            &bad_s,
            cmd,
            &format!("truncate at {} [{}]", cut, cmd),
        );
        cut_index += 1;
    }

    // 2) 60 * N random flips in the structural header (magic, version, chunk
    //    count). Every such flip is structurally invalid in every format
    //    version, so both v0.2 (no checksum) and v0.3 (CRC) must reject it with
    //    `error:` + exit 1. Commands alternate run/disasm per flip.
    let flips = 60 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("flip{}", w)))
        .collect();
    let good_ref = &good;
    run_cases(flips, workers, |i, w| {
        let mut rng = seeded(0xF11F_F11F_0000_0001, i);
        let mut bytes = good_ref.clone();
        let off = rng.below(10.min(bytes.len()));
        let bit = 1u8 << rng.below(8);
        bytes[off] ^= bit;
        let cmd = if i % 2 == 0 { "run" } else { "disasm" };
        let path_s = dirs[w].path_str("bad.novac");
        assert_novac_rejected(
            &bytes,
            &path_s,
            cmd,
            &format!("header flip #{} at {} bit {} [{}]", i, off, bit, cmd),
        );
    });
}

// ---------------------------------------------------------------------------
// (d) Pathological sources
// ---------------------------------------------------------------------------

#[test]
fn pathological_sources_are_graceful() {
    let dir = TempDir::new("patho");

    let cases: Vec<(&str, Vec<u8>, Option<&str>)> = vec![
        (
            "nested_parens.nova",
            format!("print({}1{});\n", "(".repeat(300), ")".repeat(300)).into_bytes(),
            None,
        ),
        (
            "nested_arrays.nova",
            format!("let x = {}1{};\nprint(len(x));\n", "[".repeat(300), "]".repeat(300))
                .into_bytes(),
            None,
        ),
        (
            "long_ident.nova",
            {
                let id = "a".repeat(10_000);
                format!("let {} = 1;\nprint({});\n", id, id).into_bytes()
            },
            None,
        ),
        ("empty.nova", Vec::new(), Some("empty")),
        (
            "bom.nova",
            {
                let mut v = vec![0xEF, 0xBB, 0xBF];
                v.extend_from_slice(b"print(42);\n");
                v
            },
            Some("bom"),
        ),
    ];

    for (name, bytes, special) in cases {
        let path = dir.file(name);
        fs::write(&path, &bytes).expect("write pathological source");
        let path_s = path.to_string_lossy().into_owned();
        let out = run_nova(&["run", &path_s], None, &[]);
        out.assert_no_panic(name);
        assert!(
            matches!(out.code, Some(0) | Some(1)),
            "{}: unexpected exit code {:?}\nstderr:\n{}",
            name,
            out.code,
            out.stderr
        );
        if out.code == Some(1) {
            assert!(
                out.stderr.contains("error:"),
                "{}: clean parse/runtime error expected, stderr:\n{}",
                name,
                out.stderr
            );
        }
        match special {
            Some("empty") => {
                assert_eq!(out.code, Some(0), "empty file must run cleanly");
                assert_eq!(out.stdout, "", "empty file must print nothing");
            }
            Some("bom") => {
                assert_eq!(out.code, Some(0), "BOM file must run cleanly");
                assert_eq!(out.stdout.trim(), "42", "BOM file must print 42");
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// (e) REPL garbage pipe
// ---------------------------------------------------------------------------

const REPL_JUNK: &[&str] = &[
    "let", "fn", "if", "else", "while", "for", "in", "return", "true", "false", "nil", "and",
    "or", "not", "print", "len", "x", "a", "0", "1", "42", "\"s\"", "+", "-", "*", "/", "%",
    "**", "==", "=", "+=", "(", ")", "[", "]", "{", "}", ",", ";", "@", "#", "$", "\\", "`",
];

#[test]
fn repl_garbage_pipe_is_clean() {
    let mut rng = Rng::new(0x5EED_C0DE_7777_1234);
    let mut input = String::new();
    for _ in 0..60 {
        let n = rng.below(9);
        let mut line = String::new();
        for j in 0..n {
            if j > 0 {
                line.push(' ');
            }
            line.push_str(REPL_JUNK[rng.below(REPL_JUNK.len())]);
        }
        input.push_str(&line);
        input.push('\n');
    }
    input.push_str(":quit\n");

    let out = run_nova(&["repl"], Some(input.as_bytes()), &[]);
    out.assert_no_panic("repl garbage");
    assert!(
        matches!(out.code, Some(0) | Some(1)),
        "repl garbage: unexpected exit code {:?}\nstderr:\n{}",
        out.code,
        out.stderr
    );
    assert!(
        !out.stdout.contains("nova> "),
        "non-TTY REPL must not print the primary prompt; stdout:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("  ...> "),
        "non-TTY REPL must not print the continuation prompt; stdout:\n{}",
        out.stdout
    );
}

// ---------------------------------------------------------------------------
// (f) New syntax: generated match / import / f-string / closure-in-loop programs
// ---------------------------------------------------------------------------

/// Shared check for generated programs: the process must finish, must not
/// panic or abort, must exit 0 or 1, and an exit 1 must carry an `error:`
/// diagnostic on stderr. A hung program is a failure here by design.
fn assert_graceful(out: &RunOut, ctx: &str) {
    out.assert_no_panic(ctx);
    let low = out.stderr.to_lowercase();
    assert!(
        !low.contains("overflowed its stack") && !low.contains("stack overflow"),
        "{}: stack overflow on stderr:\n{}",
        ctx,
        out.stderr
    );
    assert!(
        matches!(out.code, Some(0) | Some(1)),
        "{}: unexpected exit code {:?}\nstdout:\n{}\nstderr:\n{}",
        ctx,
        out.code,
        out.stdout,
        out.stderr
    );
    if out.code == Some(1) {
        assert!(
            out.stderr.contains("error:"),
            "{}: exit 1 without an 'error:' diagnostic\nstderr:\n{}",
            ctx,
            out.stderr
        );
    }
}

const MATCH_VALUES: &[&str] = &[
    "0", "1", "2", "-3", "\"a\"", "\"b\"", "true", "false", "nil", "[1, 2]", "1 + 1", "x",
];

const MATCH_PATTERNS: &[&str] = &[
    "0", "1", "2", "-3", "\"a\"", "\"b\"", "true", "false", "nil", "[1, 2]",
];

const FSTR_TEXT: &[&str] = &[
    "txt ", "a b", "\\{esc\\} ", "\\n", "\\t", "\\\\", "q\\\"q", "",
];

/// Malformed f-string expressions (plus one valid escaped-brace form) that must
/// degrade to a clean lex/parse error.
const FSTR_BAD: &[&str] = &[
    "f\"unclosed {x\"",
    "f\"bad \\q escape\"",
    "f\"{}\"",
    "f\"{ }\"",
    "f\"{{x}}\"",
    "f\"{x\"",
    "f\"{x + }\"",
    "f\"{x}} tail\"",
    "f\"\\{x}\"",
    "f\"{x ! y}\"",
    "f\"{x ? 1}\"",
];

fn gen_interp(rng: &mut Rng, depth: usize) -> String {
    match rng.below(9) {
        0 => String::from("x"),
        1 => String::from("x + 1"),
        2 => String::from("[x, 2]"),
        3 => String::from("len(\"ab\")"),
        4 => String::from("x > 1 ? \"t\" : \"f\""),
        5 => String::from("match x { 1 => \"one\", _ => \"other\" }"),
        6 => {
            if depth > 0 {
                gen_fstring(rng, depth - 1)
            } else {
                String::from("\"s\"")
            }
        }
        7 => String::from("{1: 2}"),
        _ => String::from("\"}\""),
    }
}

fn gen_fstring(rng: &mut Rng, depth: usize) -> String {
    let segs = 1 + rng.below(3);
    let mut out = String::from("f\"");
    for _ in 0..segs {
        if rng.below(3) == 0 {
            out.push_str(FSTR_TEXT[rng.below(FSTR_TEXT.len())]);
        } else {
            out.push('{');
            out.push_str(&gen_interp(rng, depth));
            out.push('}');
        }
    }
    out.push('"');
    out
}

fn gen_value_expr(rng: &mut Rng) -> String {
    match rng.below(6) {
        0 => format!("{}", rng.range(-5, 5)),
        1 => String::from("\"lit\""),
        2 => gen_fstring(rng, 1),
        3 => String::from("x"),
        4 => String::from("x * 2 + 1"),
        _ => String::from("len([x, 1])"),
    }
}

fn gen_match_expr(rng: &mut Rng, depth: usize) -> String {
    let scrut = MATCH_VALUES[rng.below(MATCH_VALUES.len())];
    let n_arms = 1 + rng.below(3);
    let mut arms: Vec<String> = Vec::new();
    for a in 0..n_arms {
        let pattern = if a + 1 == n_arms && rng.below(2) == 0 {
            String::from("_")
        } else {
            match rng.below(5) {
                0 => String::from("_"),
                1 => format!(
                    "{} | {}",
                    MATCH_PATTERNS[rng.below(MATCH_PATTERNS.len())],
                    MATCH_PATTERNS[rng.below(MATCH_PATTERNS.len())]
                ),
                2 => format!("0..{}", rng.range(2, 5)),
                _ => MATCH_PATTERNS[rng.below(MATCH_PATTERNS.len())].to_string(),
            }
        };
        let guard = match rng.below(5) {
            0 => String::from(" if true"),
            1 => String::from(" if x > 1"),
            2 => String::from(" if false"),
            _ => String::new(),
        };
        let body = if depth > 0 && rng.below(3) == 0 {
            gen_match_expr(rng, depth - 1)
        } else {
            gen_value_expr(rng)
        };
        arms.push(format!("{} {} => {}", pattern, guard, body));
    }
    format!("match {} {{ {} }}", scrut, arms.join(", "))
}

/// Corrupt a match expression the way a human typo would: drop `=>`, drop a
/// comma, replace `=>` with `=`, leave an arm body empty, add a stray pattern
/// separator, or unbalance the braces.
fn corrupt_match(rng: &mut Rng, m: &str) -> String {
    match rng.below(8) {
        0 => m.replacen("=>", "", 1),
        1 => m.replacen(", ", " ", 1),
        2 => m.replacen("=>", "=", 1),
        3 => m.replacen("{ ", "{ => 1, ", 1),
        4 => m.replacen("=>", "=> |", 1),
        5 => format!("{} }}", m),
        6 => match m.rfind('}') {
            Some(pos) => {
                let mut s = m.to_string();
                s.remove(pos);
                s
            }
            None => m.to_string(),
        },
        _ => m.replacen("=>", "=> ,", 1),
    }
}

fn gen_match_program(rng: &mut Rng) -> String {
    let m = gen_match_expr(rng, 2);
    let m = if rng.below(3) == 0 {
        corrupt_match(rng, &m)
    } else {
        m
    };
    format!("let x = 2;\nprint({});\n", m)
}

fn gen_fstring_program(rng: &mut Rng) -> String {
    let expr = if rng.below(2) == 0 {
        gen_fstring(rng, 2)
    } else {
        FSTR_BAD[rng.below(FSTR_BAD.len())].to_string()
    };
    format!("let x = 1;\nprint({});\n", expr)
}

/// Static import fixtures written into each worker dir: a valid shared file,
/// an empty file, a BOM file, a cyclic pair, a self-import, and a parse error.
fn write_import_fixtures(dir: &TempDir) {
    let w = |name: &str, bytes: &[u8]| {
        fs::write(dir.file(name), bytes).expect("write import fixture");
    };
    w("shared.nova", b"print(\"shared\");\n");
    w("empty.nova", b"");
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(b"print(\"bom\");\n");
    w("bom.nova", &bom);
    w("cyc_a.nova", b"import \"cyc_b.nova\";\nprint(\"a\");\n");
    w("cyc_b.nova", b"import \"cyc_a.nova\";\nprint(\"b\");\n");
    w("self_imp.nova", b"import \"self_imp.nova\";\nprint(\"self\");\n");
    w("broken.nova", b"let = ;\n");
}

/// One import scenario: which file to write the program to (relative to the
/// worker dir) plus its source.
fn gen_import_program(rng: &mut Rng) -> (&'static str, String) {
    let tail = format!(
        "let x = {};\nprint(match x {{ 1 | 2 => \"low\", _ if x > 5 => f\"high {{x}}\", _ => f\"mid {{x + 1}}\" }});\n",
        rng.range(0, 9)
    );
    match rng.below(12) {
        0 => (
            "main.nova",
            format!("import \"missing_xyz.nova\";\n{}", tail),
        ),
        1 => ("main.nova", format!("import \"cyc_a.nova\";\n{}", tail)),
        2 => ("main.nova", format!("import \"self_imp.nova\";\n{}", tail)),
        3 => ("sub/main.nova", format!("import \"../shared.nova\";\n{}", tail)),
        4 => (
            "sub/main.nova",
            format!("import \"../missing_xyz.nova\";\n{}", tail),
        ),
        5 => ("main.nova", format!("import \"empty.nova\";\n{}", tail)),
        6 => ("main.nova", format!("import \"bom.nova\";\n{}", tail)),
        7 => ("main.nova", format!("import \"broken.nova\";\n{}", tail)),
        8 => ("main.nova", String::from("import;\n")),
        9 => ("main.nova", String::from("import 42;\n")),
        10 => (
            "main.nova",
            String::from("import \"shared.nova\"\nprint(1);\n"),
        ),
        _ => (
            "main.nova",
            format!("fn f() {{ import \"shared.nova\"; }}\nf();\n{}", tail),
        ),
    }
}

fn gen_closure_loop(rng: &mut Rng) -> String {
    let n = rng.range(1, 4);
    let k = rng.range(0, 5);
    let c = rng.range(-3, 3);
    match rng.below(4) {
        0 => format!(
            "let fs = [];\n\
             for i in 0..{n} {{ push(fs, fn() {{ return i * {k} + {c}; }}); }}\n\
             let out = [];\n\
             for j in 0..len(fs) {{ push(out, fs[j]()); }}\n\
             print(out);\n"
        ),
        1 => format!(
            "let gs = [];\n\
             let j = 0;\n\
             while j < {n} {{ let k2 = j * {k}; push(gs, fn() {{ return k2 + {c}; }}); j += 1; }}\n\
             print(gs[0](), gs[len(gs) - 1]());\n"
        ),
        2 => format!(
            "let acc = {c};\n\
             let hs = [];\n\
             for i in 0..{n} {{ acc += i * {k}; push(hs, fn() {{ return acc; }}); }}\n\
             print(hs[len(hs) - 1](), f\"acc={{acc}}\");\n"
        ),
        _ => format!(
            "let xs = [];\n\
             for i in 0..{n} {{ for j in 0..2 {{ push(xs, fn() {{ return i * 10 + j + {c}; }}); }} }}\n\
             print(xs[0](), xs[len(xs) - 1](), f\"n={{len(xs)}}\");\n"
        ),
    }
}

#[test]
fn new_syntax_generated_programs_are_graceful() {
    let count = 120 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("newsyn{}", w)))
        .collect();
    for d in &dirs {
        write_import_fixtures(d);
        fs::create_dir_all(d.file("sub")).expect("create import subdir");
    }

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4E45_5753_4641_4B45, i); // "NEWSFAKE"
        let (name, src) = match i % 4 {
            0 => ("main.nova".to_string(), gen_match_program(&mut rng)),
            1 => ("main.nova".to_string(), gen_fstring_program(&mut rng)),
            2 => {
                let (rel, s) = gen_import_program(&mut rng);
                (rel.to_string(), s)
            }
            _ => ("main.nova".to_string(), gen_closure_loop(&mut rng)),
        };
        let path = dirs[w].file(&name);
        fs::write(&path, &src).expect("write generated new-syntax program");
        let path_s = path.to_string_lossy().into_owned();

        let out = run_nova(&["run", &path_s], None, &[]);
        assert_graceful(&out, &format!("new-syntax #{} ({}):\n{}", i, name, src));
    });
}

// ---------------------------------------------------------------------------
// (g) Mutation fuzz over examples/*.nova (token-level edits)
// ---------------------------------------------------------------------------

const MUT_TOKENS: &[&str] = &[
    "(", ")", "{", "}", "[", "]", "\"", "f\"", "\\", "+", "-", "*", "/", "%", "=", "==", "=>",
    "<", ">", "!", "&&", "||", "?", ":", ",", ";", ".", "match", "import", "_", "if", "else",
    "for", "while", "fn", "let", "return", "0", "1", "9", "x", "a", "\n", " ",
];

/// Apply 1..=5 token-level edits (insert / delete / replace one char with a
/// token from `MUT_TOKENS`) to `src`.
fn mutate_source(src: &str, rng: &mut Rng) -> String {
    let mut chars: Vec<char> = src.chars().collect();
    let edits = 1 + rng.below(5);
    for _ in 0..edits {
        let tok = MUT_TOKENS[rng.below(MUT_TOKENS.len())];
        match rng.below(3) {
            0 => {
                // insert a token
                let pos = rng.below(chars.len() + 1);
                for (k, c) in tok.chars().enumerate() {
                    chars.insert(pos + k, c);
                }
            }
            1 => {
                // delete one char
                if !chars.is_empty() {
                    let pos = rng.below(chars.len());
                    chars.remove(pos);
                }
            }
            _ => {
                // replace one char with a token
                if !chars.is_empty() {
                    let pos = rng.below(chars.len());
                    chars.remove(pos);
                    for (k, c) in tok.chars().enumerate() {
                        chars.insert(pos + k, c);
                    }
                }
            }
        }
    }
    chars.into_iter().collect()
}

/// Deterministically shuffle `examples/*.nova` and keep the first `limit`
/// programs that run cleanly (exit 0, no timeout) on the unmutated source.
fn pick_example_programs(limit: usize) -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut paths: Vec<PathBuf> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "nova").unwrap_or(false))
            .collect(),
        Err(_) => Vec::new(),
    };
    paths.sort();
    let mut rng = Rng::new(0xE7A3_9F00_D15A_5EED);
    for i in (1..paths.len()).rev() {
        let j = rng.below(i + 1);
        paths.swap(i, j);
    }
    let mut picked = Vec::new();
    for p in paths {
        if picked.len() >= limit {
            break;
        }
        let Ok(src) = fs::read_to_string(&p) else {
            continue;
        };
        let p_s = p.to_string_lossy().into_owned();
        let out = run_nova(&["run", &p_s], None, &[]);
        if out.timed_out || out.code != Some(0) {
            continue;
        }
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        picked.push((name, src));
    }
    picked
}

#[test]
fn mutated_examples_never_panic() {
    let bases = pick_example_programs(10);
    assert!(
        bases.len() >= 10,
        "expected at least 10 runnable examples, found {}",
        bases.len()
    );
    let count = 200 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("mut{}", w)))
        .collect();
    let hangs = AtomicUsize::new(0);

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x3F0D_CAFE_2026_1223, i);
        let (name, src) = &bases[rng.below(bases.len())];
        let mutated = mutate_source(src, &mut rng);
        let path = dirs[w].file("mut.nova");
        let path_s = dirs[w].path_str("mut.nova");
        fs::write(&path, &mutated).expect("write mutant");

        let out = run_nova(&["run", &path_s], None, &[]);
        let ctx = format!("mutant #{} of {}:\n{}", i, name, mutated);
        // A mutant may turn a terminating program into an infinite loop; the
        // runner kills it after the timeout and that is not a panic. Crashes,
        // panics and Rust abort text are failures.
        if out.timed_out {
            hangs.fetch_add(1, Ordering::SeqCst);
        }
        assert!(
            matches!(out.code, Some(0) | Some(1)),
            "{}: exit {:?} (timed_out={})\nstderr:\n{}",
            ctx,
            out.code,
            out.timed_out,
            out.stderr
        );
        assert!(
            !out.stderr.contains("panicked"),
            "{}: panic text on stderr:\n{}",
            ctx,
            out.stderr
        );
        assert!(
            !out.stderr.contains("thread"),
            "{}: 'thread' on stderr:\n{}",
            ctx,
            out.stderr
        );
    });

    println!(
        "mutation fuzz: {} mutants of {} example(s) [{}], {} timed out (infinite loop, killed), 0 panics",
        count,
        bases.len(),
        bases
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        hangs.load(Ordering::SeqCst)
    );
}

// ---------------------------------------------------------------------------
// (h) Deep nesting of match / ternary / f-strings
// ---------------------------------------------------------------------------
//
// `try` is not a keyword in this language build, so the recursive expression
// forms are match, ternary and f-strings. Depth 200 runs in ~100 ms here, so no
// shorter-depth fallback is needed; the 3 s timeout still guards a hang and a
// failed depth-200 run is retried at depth 50 only to enrich the panic message.

fn wrap_deep(kind: &str, level: usize, inner: &str) -> String {
    match (kind, level % 3) {
        ("match", _) => format!("match 0 {{ _ => {} }}", inner),
        ("ternary", _) => format!("true ? {} : 8", inner),
        ("fstring", _) => format!("f\"{{{}}}\"", inner),
        (_, 0) => format!("match 0 {{ _ => {} }}", inner),
        (_, 1) => format!("true ? {} : 8", inner),
        _ => format!("f\"{{{}}}\"", inner),
    }
}

fn deep_expr(kind: &str, depth: usize) -> String {
    let mut e = String::from("7");
    for level in 0..depth {
        e = wrap_deep(kind, level, &e);
    }
    e
}

fn deep_truncated(kind: &str, depth: usize) -> String {
    let mut s = String::from("let v = ");
    for level in 0..depth {
        s.push_str(match (kind, level % 3) {
            ("match", _) => "match 0 { _ => ",
            ("ternary", _) => "true ? ",
            ("fstring", _) => "f\"{",
            (_, 0) => "match 0 { _ => ",
            (_, 1) => "true ? ",
            _ => "f\"{",
        });
    }
    s.push_str("7;\n");
    s
}

fn run_deep(dir: &TempDir, kind: &str, depth: usize, truncated: bool) -> RunOut {
    let src = if truncated {
        deep_truncated(kind, depth)
    } else {
        format!("let x = 1;\nprint({});\n", deep_expr(kind, depth))
    };
    let tag = if truncated { "bad" } else { "ok" };
    let path = dir.file(&format!("deep_{}_{}.nova", kind, tag));
    fs::write(&path, &src).expect("write deep source");
    let path_s = path.to_string_lossy().into_owned();
    run_nova(&["run", &path_s], None, &[])
}

#[test]
fn deep_new_syntax_nesting_does_not_overflow() {
    let dir = TempDir::new("deep");
    let depth = 200usize;
    for kind in ["match", "ternary", "fstring", "combo"] {
        // Valid deep expression: must run to completion with exit 0.
        let out = run_deep(&dir, kind, depth, false);
        if out.timed_out {
            let short = run_deep(&dir, kind, 50, false);
            panic!(
                "deep {} at depth {} timed out; depth 50 finished with {:?}",
                kind, depth, short.code
            );
        }
        assert!(
            !out.stderr.to_lowercase().contains("overflowed its stack"),
            "deep {} depth {}: stack overflow:\n{}",
            kind,
            depth,
            out.stderr
        );
        assert_eq!(
            out.code,
            Some(0),
            "deep {} depth {}: expected clean run\nstdout:\n{}\nstderr:\n{}",
            kind,
            depth,
            out.stdout,
            out.stderr
        );

        // Truncated deep expression: must be a clean parse/lex error.
        let bad = run_deep(&dir, kind, depth, true);
        assert_graceful(&bad, &format!("deep {} truncated at depth {}", kind, depth));
        assert_eq!(
            bad.code,
            Some(1),
            "deep {} truncated at depth {}: expected exit 1\nstderr:\n{}",
            kind,
            depth,
            bad.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// (i) `.novac` fuzz of a match+import program: header/payload flips, truncations
// ---------------------------------------------------------------------------

const NOVAC_MATCH_SRC: &str = r#"import "helper.nova";
let x = 3;
let label = match x {
    1 | 2 => "low",
    _ if x > 2 => f"high {x}",
    _ => "other",
};
print(label);
print(match [x, x + 1] { [3, 4] => "pair", _ => "nope" });
"#;

const NOVAC_HELPER_SRC: &str = r#"fn classify(n) { return match n { 0 => "zero", _ => "nonzero" }; }
print(classify(3));
"#;

#[test]
fn corrupt_match_import_bytecode_rejected_cleanly() {
    let dir = TempDir::new("novac_new");
    let src_path = dir.file("prog.nova");
    let good_path = dir.file("prog.novac");
    let src_s = src_path.to_string_lossy().into_owned();
    let good_s = good_path.to_string_lossy().into_owned();

    fs::write(dir.file("helper.nova"), NOVAC_HELPER_SRC).expect("write helper");
    fs::write(&src_path, NOVAC_MATCH_SRC).expect("write match+import source");

    let b = run_nova(&["build", &src_s, "-o", &good_s], None, &[]);
    b.assert_no_panic("build match+import");
    assert_eq!(b.code, Some(0), "build failed:\n{}", b.stderr);
    assert!(
        b.stdout.contains("built "),
        "unexpected build output: {}",
        b.stdout
    );

    let good = fs::read(&good_path).expect("read good novac");
    assert!(good.len() > 40, "novac unexpectedly small: {}", good.len());
    assert_eq!(&good[..4], b"NOVB");

    let ok = run_nova(&["run", &good_s], None, &[]);
    ok.assert_no_panic("good match+import run");
    assert_eq!(ok.code, Some(0), "good novac failed:\n{}", ok.stderr);
    assert!(
        ok.stdout.contains("high 3") && ok.stdout.contains("pair"),
        "unexpected output from match+import program:\n{}",
        ok.stdout
    );

    let count = 120 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("novacflip{}", w)))
        .collect();
    let header_len = 10.min(good.len());
    let good_ref = &good;

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4E4F_5643_4D41_5443, i); // "NOVCMATC"
        let mut bytes = good_ref.clone();
        let desc = match rng.below(3) {
            0 => {
                // header bit: magic / version / CRC-32 field
                let off = rng.below(header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("header flip at {} bit {}", off, bit)
            }
            1 => {
                // payload bit: covered by the CRC-32, so always a mismatch
                let off = header_len + rng.below(bytes.len() - header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("payload flip at {} bit {}", off, bit)
            }
            _ => {
                let cut = rng.below(bytes.len());
                bytes.truncate(cut);
                format!("truncate at {}", cut)
            }
        };
        let cmd = if i % 2 == 0 { "run" } else { "disasm" };
        let path_s = dirs[w].path_str("bad.novac");
        assert_novac_rejected(&bytes, &path_s, cmd, &format!("#{} {}", i, desc));
    });
}

// ---------------------------------------------------------------------------
// (j) Malformed try/catch: fixed shapes + try/catch token soup
// ---------------------------------------------------------------------------
//
// `try`/`catch`/`throw` are keywords in this build. The fixed shapes pin the
// exact behaviour (clean parse error, catchable/uncaught runtime error, or a
// clean run); the token soup then explores the neighbourhood. F-strings
// interpolate expressions, so a statement keyword inside `{...}` must be a
// clean parse error as well.

/// Shared invariant for the newer sections: the process finishes (no hang),
/// exits 0 or 1, and never leaks Rust panic/thread text. An exit 1 must carry
/// an `error:` diagnostic.
fn assert_fuzz_invariant(out: &RunOut, ctx: &str) {
    assert!(
        !out.timed_out,
        "{}: process did not finish within {} ms",
        ctx, RUN_TIMEOUT_MS
    );
    assert!(
        !out.stderr.contains("panicked"),
        "{}: panic text on stderr:\n{}",
        ctx,
        out.stderr
    );
    assert!(
        !out.stderr.contains("thread"),
        "{}: 'thread' on stderr:\n{}",
        ctx,
        out.stderr
    );
    assert!(
        !out.stdout.contains("panicked"),
        "{}: panic text on stdout:\n{}",
        ctx,
        out.stdout
    );
    assert!(
        matches!(out.code, Some(0) | Some(1)),
        "{}: unexpected exit code {:?}\nstdout:\n{}\nstderr:\n{}",
        ctx,
        out.code,
        out.stdout,
        out.stderr
    );
    if out.code == Some(1) {
        assert!(
            out.stderr.contains("error:"),
            "{}: exit 1 without an 'error:' diagnostic\nstderr:\n{}",
            ctx,
            out.stderr
        );
    }
}

enum TryExpect {
    /// Runs cleanly; stdout must contain the given text.
    Runs(&'static str),
    /// Rejected at parse time, or raises at runtime: exit 1 + `error:`.
    Fails,
}

fn try_cases() -> Vec<(&'static str, &'static str, TryExpect)> {
    vec![
        ("no_catch", "try { throw \"x\"; }\n", TryExpect::Fails),
        ("no_braces", "try throw \"x\"; catch e { }\n", TryExpect::Fails),
        ("catch_no_name", "try { } catch { }\n", TryExpect::Fails),
        ("catch_no_try", "catch e { }\n", TryExpect::Fails),
        ("throw_no_expr", "throw;\n", TryExpect::Fails),
        ("unterminated_try", "try {\n", TryExpect::Fails),
        ("unterminated_catch", "try { } catch e {\n", TryExpect::Fails),
        ("double_catch", "try { } catch e { } catch e2 { }\n", TryExpect::Fails),
        (
            "nested_missing_outer_catch",
            "try { try { } catch e { }\n",
            TryExpect::Fails,
        ),
        ("catch_name_expr", "try { } catch 1 { }\n", TryExpect::Fails),
        ("throw_no_semi", "throw \"x\"\n", TryExpect::Fails),
        ("catch_in_fn", "fn f() { catch e { } }\nf();\n", TryExpect::Fails),
        (
            "valid_handler",
            "try { throw \"boom\"; } catch e { print(e); }\n",
            TryExpect::Runs("boom"),
        ),
        (
            "valid_no_throw",
            "try { print(\"body\"); } catch e { print(\"no\"); }\n",
            TryExpect::Runs("body"),
        ),
        ("uncaught_throw", "throw \"lonely\";\n", TryExpect::Fails),
        (
            "rethrow_uncaught",
            "try { throw \"a\"; } catch e { throw e; }\n",
            TryExpect::Fails,
        ),
        (
            "fstring_try",
            "print(f\"{try { 1 } catch e { 2 }}\");\n",
            TryExpect::Fails,
        ),
        ("fstring_throw", "print(f\"{throw 1}\");\n", TryExpect::Fails),
        ("fstring_catch", "print(f\"{catch e { 1 }}\");\n", TryExpect::Fails),
        ("fstring_unterminated", "print(f\"{try {\");\n", TryExpect::Fails),
    ]
}

const TRY_SOUP_TOKENS: &[&str] = &[
    "try", "catch", "throw", "{", "}", "{", "}", "e", "x", "\"m\"", ";", "(", ")", "f\"{", "}\"",
    "if", "true", "else", "1", "+", "try {", "} catch e {", "throw \"m\";", "catch e {",
    "} catch {",
];

#[test]
fn malformed_try_catch_is_graceful() {
    let dir = TempDir::new("trycatch");
    for (name, src, expect) in try_cases() {
        let path = dir.file(&format!("{}.nova", name));
        fs::write(&path, src).expect("write try/catch case");
        let path_s = path.to_string_lossy().into_owned();
        let out = run_nova(&["run", &path_s], None, &[]);
        let ctx = format!("try/catch '{}':\n{}", name, src);
        assert_fuzz_invariant(&out, &ctx);
        match expect {
            TryExpect::Runs(needle) => {
                assert_eq!(
                    out.code,
                    Some(0),
                    "{}: expected a clean run\nstderr:\n{}",
                    ctx,
                    out.stderr
                );
                assert!(
                    out.stdout.contains(needle),
                    "{}: stdout missing {:?}:\n{}",
                    ctx,
                    needle,
                    out.stdout
                );
            }
            TryExpect::Fails => {
                assert_eq!(
                    out.code,
                    Some(1),
                    "{}: expected rejection, got {:?}\nstdout:\n{}",
                    ctx,
                    out.code,
                    out.stdout
                );
            }
        }
    }

    let count = 80 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("trysoup{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x5452_5943_4154_4348, i); // "TRYCATCH"
        let ntok = 1 + rng.below(20);
        let mut src = String::new();
        for t in 0..ntok {
            if t > 0 {
                src.push(if rng.below(4) == 0 { '\n' } else { ' ' });
            }
            src.push_str(TRY_SOUP_TOKENS[rng.below(TRY_SOUP_TOKENS.len())]);
        }
        src.push('\n');
        let path = dirs[w].file("trysoup.nova");
        fs::write(&path, &src).expect("write try/catch soup");
        let out = run_nova(&["run", &dirs[w].path_str("trysoup.nova")], None, &[]);
        assert_fuzz_invariant(&out, &format!("try soup #{}:\n{}", i, src));
    });
}

// ---------------------------------------------------------------------------
// (k) Import edge cases: chains, diamond, unicode paths, dirs, traversal
// ---------------------------------------------------------------------------

enum ImportExpect {
    /// Runs cleanly; each substring must appear exactly the given times.
    Clean(Vec<(&'static str, usize)>),
    /// Runs cleanly, nothing asserted about stdout.
    Runs,
    /// Rejected with exit 1 and an `error:` diagnostic.
    Error,
}

struct ImportCase {
    name: &'static str,
    /// Relative path -> contents; parent directories are created as needed.
    files: Vec<(String, Vec<u8>)>,
    main: &'static str,
    expect: ImportExpect,
}

fn import_cases() -> Vec<ImportCase> {
    let f = |p: &str, s: &str| (p.to_string(), s.as_bytes().to_vec());
    vec![
        ImportCase {
            name: "deep_chain_a_b_c",
            files: vec![
                f("a.nova", "import \"b.nova\";\nprint(\"A\");\n"),
                f("b.nova", "import \"c.nova\";\nprint(\"B\");\n"),
                f("c.nova", "print(\"C\");\n"),
            ],
            main: "a.nova",
            expect: ImportExpect::Clean(vec![("A", 1), ("B", 1), ("C", 1)]),
        },
        ImportCase {
            name: "diamond_inlined_once",
            files: vec![
                f("shared_e.nova", "print(\"E\");\n"),
                f("left.nova", "import \"shared_e.nova\";\nprint(\"L\");\n"),
                f("right.nova", "import \"shared_e.nova\";\nprint(\"R\");\n"),
                f(
                    "main.nova",
                    "import \"left.nova\";\nimport \"right.nova\";\nprint(\"M\");\n",
                ),
            ],
            main: "main.nova",
            expect: ImportExpect::Clean(vec![("E", 1), ("L", 1), ("R", 1), ("M", 1)]),
        },
        ImportCase {
            name: "spaces_and_unicode_path",
            files: vec![
                f("sub dir/ünïcode módüle.nova", "print(\"uni\");\n"),
                f(
                    "main.nova",
                    "import \"sub dir/ünïcode módüle.nova\";\nprint(\"main\");\n",
                ),
            ],
            main: "main.nova",
            expect: ImportExpect::Clean(vec![("uni", 1), ("main", 1)]),
        },
        ImportCase {
            name: "directory_not_file",
            files: vec![
                f("adir/keep.nova", "print(1);\n"),
                f("main.nova", "import \"adir\";\n"),
            ],
            main: "main.nova",
            expect: ImportExpect::Error,
        },
        ImportCase {
            name: "empty_imported_file",
            files: vec![
                f("empty.nova", ""),
                f("main.nova", "import \"empty.nova\";\nprint(\"after\");\n"),
            ],
            main: "main.nova",
            expect: ImportExpect::Clean(vec![("after", 1)]),
        },
        ImportCase {
            name: "self_import_terminates",
            files: vec![f("self.nova", "import \"self.nova\";\nprint(\"self\");\n")],
            main: "self.nova",
            expect: ImportExpect::Runs,
        },
        ImportCase {
            name: "traversal_relative_up",
            files: vec![
                f("up.nova", "print(\"up\");\n"),
                f("sub/deep/main.nova", "import \"../../up.nova\";\n"),
            ],
            main: "sub/deep/main.nova",
            expect: ImportExpect::Clean(vec![("up", 1)]),
        },
        ImportCase {
            name: "traversal_missing_file",
            files: vec![f("sub/main.nova", "import \"../../missing_xyz.nova\";\n")],
            main: "sub/main.nova",
            expect: ImportExpect::Error,
        },
        ImportCase {
            name: "traversal_lands_on_directory",
            files: vec![f("sub/deep/main.nova", "import \"../..\";\n")],
            main: "sub/deep/main.nova",
            expect: ImportExpect::Error,
        },
        ImportCase {
            name: "import_non_utf8_file",
            files: vec![
                ("bad_utf8.nova".to_string(), vec![0xFF, 0xFE, 0x00, 0x80]),
                f("main.nova", "import \"bad_utf8.nova\";\n"),
            ],
            main: "main.nova",
            expect: ImportExpect::Error,
        },
        ImportCase {
            name: "import_without_semicolon",
            files: vec![
                f("x.nova", "print(1);\n"),
                f("main.nova", "import \"x.nova\"\nprint(2);\n"),
            ],
            main: "main.nova",
            expect: ImportExpect::Error,
        },
        ImportCase {
            name: "import_non_string",
            files: vec![f("main.nova", "import 42;\n")],
            main: "main.nova",
            expect: ImportExpect::Error,
        },
        ImportCase {
            name: "import_missing_file",
            files: vec![f("main.nova", "import \"nope.nova\";\n")],
            main: "main.nova",
            expect: ImportExpect::Error,
        },
        ImportCase {
            name: "chain_with_parse_error",
            files: vec![
                f("a.nova", "import \"b.nova\";\n"),
                f("b.nova", "let = ;\n"),
                f("main.nova", "import \"a.nova\";\n"),
            ],
            main: "main.nova",
            expect: ImportExpect::Error,
        },
    ]
}

#[test]
fn import_edge_cases_are_graceful() {
    let cases = import_cases();
    let count = cases.len() * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("impedge{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let case = &cases[i % cases.len()];
        let root = dirs[w].path.join(format!("case{}", i));
        fs::create_dir_all(&root).expect("create import case root");
        for (rel, bytes) in &case.files {
            let path = root.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create import fixture dir");
            }
            fs::write(&path, bytes).expect("write import fixture");
        }
        let main = root.join(case.main);
        let main_s = main.to_string_lossy().into_owned();
        let out = run_nova(&["run", &main_s], None, &[]);
        let ctx = format!("import case '{}' (main {})", case.name, case.main);
        assert_fuzz_invariant(&out, &ctx);
        match &case.expect {
            ImportExpect::Clean(needles) => {
                assert_eq!(
                    out.code,
                    Some(0),
                    "{}: expected a clean run\nstderr:\n{}",
                    ctx,
                    out.stderr
                );
                for &(needle, n) in needles {
                    let got = out.stdout.matches(needle).count();
                    assert_eq!(
                        got, n,
                        "{}: {:?} appears {} time(s), want {}\nstdout:\n{}",
                        ctx, needle, got, n, out.stdout
                    );
                }
            }
            ImportExpect::Runs => {
                assert_eq!(
                    out.code,
                    Some(0),
                    "{}: expected a clean run\nstderr:\n{}",
                    ctx,
                    out.stderr
                );
            }
            ImportExpect::Error => {
                assert_eq!(
                    out.code,
                    Some(1),
                    "{}: expected rejection, got {:?}\nstdout:\n{}",
                    ctx,
                    out.code,
                    out.stdout
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// (l) Match arm mutation: valid match programs with corrupted arms
// ---------------------------------------------------------------------------

/// Corrupt a match expression at the arm level: drop `=>`, duplicate the `_`
/// arm (front or back), strip a guard's condition, leave an or-pattern with a
/// trailing pipe, or insert an empty arm.
fn mutate_match_arms(rng: &mut Rng, m: &str) -> String {
    let mut s = m.to_string();
    let edits = 1 + rng.below(3);
    for _ in 0..edits {
        s = match rng.below(7) {
            0 => s.replacen("=>", "", 1),
            1 => s.replacen("{ ", "{ _ => 0, ", 1),
            2 => match s.rfind('}') {
                Some(pos) => {
                    let mut t = s.clone();
                    t.insert_str(pos, ", _ => 1 ");
                    t
                }
                None => s,
            },
            3 => match s.find(" if ") {
                Some(pos) => match s[pos..].find("=>") {
                    Some(rel) => {
                        let mut t = s[..pos + 4].to_string(); // keep " if "
                        t.push_str(&s[pos + rel..]); // resume at "=>"
                        t
                    }
                    None => s,
                },
                None => s,
            },
            4 => s.replacen("=>", "| =>", 1),
            5 => s.replacen(", ", ", , ", 1),
            _ => s.replacen("{ ", "{ , ", 1),
        };
    }
    s
}

#[test]
fn mutated_match_arms_are_graceful() {
    let count = 150 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("matchmut{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4D41_5443_484D_5554, i); // "MATCHMUT"
        let base = gen_match_expr(&mut rng, 2);
        let mutated = mutate_match_arms(&mut rng, &base);
        let src = format!("let x = 2;\nprint({});\n", mutated);
        let path = dirs[w].file("matchmut.nova");
        fs::write(&path, &src).expect("write match mutant");
        let out = run_nova(&["run", &dirs[w].path_str("matchmut.nova")], None, &[]);
        assert_fuzz_invariant(
            &out,
            &format!("match mutant #{} from:\n{}\nmutated:\n{}", i, base, mutated),
        );
    });
}

// ---------------------------------------------------------------------------
// (m) `.novac` fuzz of an exception-heavy program: flips + truncations
// ---------------------------------------------------------------------------

const NOVAC_EXC_SRC: &str = r#"fn risky(n) {
    try {
        if n % 3 == 0 { throw f"boom {n}"; }
        if n % 3 == 1 { let z = 1 / 0; }
        return n * 2;
    } catch e {
        return f"caught({e})";
    }
}
let out = [];
for i in 0..6 { push(out, risky(i)); }
try {
    try { throw "inner"; } catch e { throw f"wrap({e})"; }
} catch top {
    push(out, top);
}
print(join(out, "|"));
"#;

/// Like `assert_novac_rejected`, but with the panic/thread/hang invariant of
/// the newer sections layered on top.
fn assert_novac_rejected_invariant(bytes: &[u8], bad_path: &str, cmd: &str, ctx: &str) {
    fs::write(bad_path, bytes).expect("write corrupt novac");
    let out = run_nova(&[cmd, bad_path], None, &[]);
    assert_fuzz_invariant(&out, &format!("{} [{}]", ctx, cmd));
    assert_eq!(
        out.code,
        Some(1),
        "{} [{}]: corrupt bytecode must exit 1\nstdout:\n{}\nstderr:\n{}",
        ctx,
        cmd,
        out.stdout,
        out.stderr
    );
}

#[test]
fn corrupt_exception_bytecode_rejected_cleanly() {
    let dir = TempDir::new("novac_exc");
    let src_path = dir.file("exc.nova");
    let good_path = dir.file("exc.novac");
    let src_s = src_path.to_string_lossy().into_owned();
    let good_s = good_path.to_string_lossy().into_owned();

    fs::write(&src_path, NOVAC_EXC_SRC).expect("write exception source");
    let b = run_nova(&["build", &src_s, "-o", &good_s], None, &[]);
    b.assert_no_panic("build exception program");
    assert_eq!(b.code, Some(0), "build failed:\n{}", b.stderr);
    assert!(
        b.stdout.contains("built "),
        "unexpected build output: {}",
        b.stdout
    );

    let good = fs::read(&good_path).expect("read good novac");
    assert!(good.len() > 40, "novac unexpectedly small: {}", good.len());
    assert_eq!(&good[..4], b"NOVB");

    let ok = run_nova(&["run", &good_s], None, &[]);
    ok.assert_no_panic("good exception run");
    assert_eq!(ok.code, Some(0), "good novac failed:\n{}", ok.stderr);
    assert!(
        ok.stdout.contains("caught(") && ok.stdout.contains("wrap(inner)"),
        "unexpected output from exception program:\n{}",
        ok.stdout
    );

    let count = 120 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("novacexc{}", w)))
        .collect();
    let header_len = 10.min(good.len());
    let good_ref = &good;

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4558_434E_4F56_4143, i); // "EXCNOVAC"
        let mut bytes = good_ref.clone();
        let desc = match rng.below(3) {
            0 => {
                // header bit: magic / version / CRC-32 field
                let off = rng.below(header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("header flip at {} bit {}", off, bit)
            }
            1 => {
                // payload bit: covered by the CRC-32, so always a mismatch
                let off = header_len + rng.below(bytes.len() - header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("payload flip at {} bit {}", off, bit)
            }
            _ => {
                let cut = rng.below(bytes.len());
                bytes.truncate(cut);
                format!("truncate at {}", cut)
            }
        };
        let cmd = if i % 2 == 0 { "run" } else { "disasm" };
        let path_s = dirs[w].path_str("bad.novac");
        assert_novac_rejected_invariant(&bytes, &path_s, cmd, &format!("#{} {}", i, desc));
    });
}

// ---------------------------------------------------------------------------
// Round 3 helpers (sections n-r)
// ---------------------------------------------------------------------------

/// Stricter invariant shared by sections (n)-(r): `assert_fuzz_invariant` plus
/// a ban on every shape of Rust abort text on both streams, including the
/// backtrace hint and the stack-overflow message.
fn assert_no_rust_crash_text(out: &RunOut, ctx: &str) {
    const NEEDLES: &[&str] = &[
        "panicked",
        "RUST_BACKTRACE",
        "thread '",
        "stack overflow",
        "overflowed its stack",
    ];
    for (stream, text) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
        let low = text.to_lowercase();
        for needle in NEEDLES {
            assert!(
                !low.contains(&needle.to_lowercase()),
                "{}: {:?} found on {}:\n{}",
                ctx,
                needle,
                stream,
                text
            );
        }
    }
}

// ---------------------------------------------------------------------------
// (n) Struct fuzzing: duplicate fields, forward defaults, non-map access, aliases
// ---------------------------------------------------------------------------

enum StructExpect {
    /// Runs cleanly; every needle must appear on stdout.
    Clean(&'static [&'static str]),
    /// Rejected at parse time or raises at runtime: exit 1 + `error:`.
    Fails,
}

struct StructCase {
    name: &'static str,
    src: &'static str,
    expect: StructExpect,
}

fn struct_cases() -> Vec<StructCase> {
    use StructExpect::{Clean, Fails};
    vec![
        StructCase {
            name: "duplicate_field",
            src: "struct P { x, x };\nprint(P(1, 2));\n",
            expect: Fails,
        },
        StructCase {
            name: "duplicate_field_with_default",
            src: "struct P { a = 1, a = 2 };\nprint(P(nil, nil));\n",
            expect: Fails,
        },
        StructCase {
            name: "default_refs_later_field_ok",
            src: "struct S { a = b + 1, b = 2 };\nlet v = S(5, nil);\nprint(v.a, v.b);\n",
            expect: Clean(&["5 2"]),
        },
        StructCase {
            name: "default_refs_later_field_given",
            src: "struct S { a = b + 1, b = 2 };\nprint(S(nil, 10).a);\n",
            expect: Clean(&["11"]),
        },
        StructCase {
            name: "default_refs_later_field_nil",
            src: "struct S { a = b + 1, b = 2 };\nprint(S(nil, nil));\n",
            expect: Fails,
        },
        StructCase {
            name: "self_referential_default",
            src: "struct S { a = a + 1 };\nprint(S(nil));\n",
            expect: Fails,
        },
        StructCase {
            name: "field_on_int",
            src: "let n = 5;\nprint(n.x);\n",
            expect: Fails,
        },
        StructCase {
            name: "field_on_string",
            src: "let s = \"abc\";\nprint(s.len);\n",
            expect: Fails,
        },
        StructCase {
            name: "field_on_nil",
            src: "let z = nil;\nprint(z.x);\n",
            expect: Fails,
        },
        StructCase {
            name: "field_on_array",
            src: "let a = [1, 2];\nprint(a.x);\n",
            expect: Fails,
        },
        StructCase {
            name: "field_on_range",
            src: "let r = 0..3;\nprint(r.x);\n",
            expect: Fails,
        },
        StructCase {
            name: "field_on_int_caught",
            src: "let n = 5;\ntry { print(n.x); } catch e { print(\"caught\"); }\nprint(\"after\");\n",
            expect: Clean(&["caught", "after"]),
        },
        StructCase {
            name: "missing_map_field",
            src: "let m = {\"a\": 1};\nprint(m.b);\n",
            expect: Fails,
        },
        StructCase {
            name: "missing_map_field_caught",
            src: "let m = {\"a\": 1};\ntry { print(m.b); } catch e { print(\"miss\"); }\nprint(\"after\");\n",
            expect: Clean(&["miss", "after"]),
        },
        StructCase {
            name: "mutate_non_map",
            src: "let n = 5;\nn.x = 1;\n",
            expect: Fails,
        },
        StructCase {
            name: "mutate_non_map_caught",
            src: "let n = 5;\ntry { n.x = 1; } catch e { print(\"mut\"); }\nprint(n);\n",
            expect: Clean(&["mut", "5"]),
        },
        StructCase {
            name: "ctor_too_few_args",
            src: "struct P { x, y };\nprint(P(1));\n",
            expect: Fails,
        },
        StructCase {
            name: "ctor_too_many_args",
            src: "struct P { x };\nprint(P(1, 2));\n",
            expect: Fails,
        },
        StructCase {
            name: "struct_declared_twice",
            src: "struct P { x };\nstruct P { y };\n",
            expect: Fails,
        },
        StructCase {
            name: "alias_mutation",
            src: "struct P { x, y };\nlet p = P(1, 2);\nlet q = p;\nq.x = 9;\nprint(p.x, q.x);\n",
            expect: Clean(&["9 9"]),
        },
        StructCase {
            name: "alias_in_array",
            src: "struct P { x };\nlet xs = [P(1)];\nlet al = xs[0];\nal.x = 42;\nprint(xs[0].x);\n",
            expect: Clean(&["42"]),
        },
        StructCase {
            name: "default_calls_fn",
            src: "fn dbl(n) { return n * 2; }\nstruct Q { v = dbl(21) };\nprint(Q(nil).v);\n",
            expect: Clean(&["42"]),
        },
        StructCase {
            name: "empty_struct",
            src: "struct E {};\nlet e = E();\nprint(len(e));\n",
            expect: Clean(&["0"]),
        },
        StructCase {
            name: "field_insert",
            src: "struct P { x };\nlet p = P(1);\np.y = 2;\nprint(p.y);\n",
            expect: Clean(&["2"]),
        },
    ]
}

/// One valid struct program plus the exact stdout fragment it must print.
fn gen_struct_program(rng: &mut Rng) -> (String, String) {
    let name = format!("Rec{}", rng.below(100));
    let v0 = rng.range(-9, 9);
    let v1 = rng.range(-9, 9);
    let v2 = rng.range(-9, 9);
    let v3 = rng.range(-9, 9);
    match rng.below(4) {
        // alias mutation: q and p are the same map
        0 => (
            format!(
                "struct {name} {{ a, b }};\n\
                 let p = {name}({v0}, {v1});\n\
                 p.a = {v2};\n\
                 let q = p;\n\
                 q.b = {v3};\n\
                 print(p.a + p.b);\n"
            ),
            format!("{}", v2 + v3),
        ),
        // defaults that reference earlier fields
        1 => (
            format!(
                "struct {name} {{ start = {v0}, end = start + {v1} }};\n\
                 let s = {name}(nil, nil);\n\
                 print(s.start, s.end);\n"
            ),
            format!("{} {}", v0, v0 + v1),
        ),
        // nested structs and chained field access
        2 => (
            format!(
                "struct {name}A {{ x, y }};\n\
                 struct {name}B {{ p, q }};\n\
                 let r = {name}B({name}A({v0}, {v1}), {name}A({v2}, {v3}));\n\
                 r.p.x = {v0} + 1;\n\
                 print(r.p.x, r.q.y);\n"
            ),
            format!("{} {}", v0 + 1, v3),
        ),
        // structs in arrays, mutation through an element, higher-order map
        _ => (
            format!(
                "struct {name} {{ v }};\n\
                 let xs = [{name}({v0}), {name}({v1})];\n\
                 xs[0].v += {v2};\n\
                 let ys = map(xs, fn(it) {{ it.v * 2 }});\n\
                 print(ys[0], ys[1]);\n"
            ),
            format!("{} {}", (v0 + v2) * 2, v1 * 2),
        ),
    }
}

#[test]
fn struct_fuzz_is_graceful() {
    let dir = TempDir::new("structfix");
    for case in struct_cases() {
        let path = dir.file(&format!("{}.nova", case.name));
        fs::write(&path, case.src).expect("write struct case");
        let path_s = path.to_string_lossy().into_owned();
        let out = run_nova(&["run", &path_s], None, &[]);
        let ctx = format!("struct case '{}':\n{}", case.name, case.src);
        assert_fuzz_invariant(&out, &ctx);
        assert_no_rust_crash_text(&out, &ctx);
        match case.expect {
            StructExpect::Clean(needles) => {
                assert_eq!(
                    out.code,
                    Some(0),
                    "{}: expected a clean run\nstderr:\n{}",
                    ctx,
                    out.stderr
                );
                for needle in needles {
                    assert!(
                        out.stdout.contains(needle),
                        "{}: stdout missing {:?}:\n{}",
                        ctx,
                        needle,
                        out.stdout
                    );
                }
            }
            StructExpect::Fails => assert_eq!(
                out.code,
                Some(1),
                "{}: expected rejection, got {:?}\nstdout:\n{}",
                ctx,
                out.code,
                out.stdout
            ),
        }
    }

    let count = 150 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("structfz{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x5354_5255_4354_465A, i); // "STRUCTFZ"
        if i % 5 == 4 {
            // Corrupted variant: token-level edits of a struct program.
            let (src, _) = gen_struct_program(&mut rng);
            let mutated = mutate_source(&src, &mut rng);
            let path = dirs[w].file("structmut.nova");
            fs::write(&path, &mutated).expect("write struct mutant");
            let out = run_nova(&["run", &dirs[w].path_str("structmut.nova")], None, &[]);
            let ctx = format!("struct mutant #{} from:\n{}\nmutated:\n{}", i, src, mutated);
            assert_fuzz_invariant(&out, &ctx);
            assert_no_rust_crash_text(&out, &ctx);
        } else {
            let (src, expect_out) = gen_struct_program(&mut rng);
            let path = dirs[w].file("structgen.nova");
            fs::write(&path, &src).expect("write generated struct program");
            let out = run_nova(&["run", &dirs[w].path_str("structgen.nova")], None, &[]);
            let ctx = format!("struct program #{}:\n{}", i, src);
            assert_fuzz_invariant(&out, &ctx);
            assert_no_rust_crash_text(&out, &ctx);
            assert_eq!(
                out.code,
                Some(0),
                "{}: expected a clean run\nstderr:\n{}",
                ctx,
                out.stderr
            );
            assert!(
                out.stdout.contains(&expect_out),
                "{}: stdout missing {:?}:\n{}",
                ctx,
                expect_out,
                out.stdout
            );
        }
    });
}

// ---------------------------------------------------------------------------
// (o) Builtin argument fuzz: random arities and value types
// ---------------------------------------------------------------------------
//
// Every call site is a builtin from the fmtx / json / crypto / regex / mathx
// modules invoked with a random number of arguments (0..=4) drawn from random
// value types (int / float / string / array / map / nil), sometimes nested.
// The invariant is only: finishes (no hang), exits 0 or 1, and no Rust abort
// text on either stream. Any output is fair game - these are hostile calls.

const FMTX_NAMES: &[&str] = &[
    "format",
    "pad_center",
    "commafy",
    "bytes",
    "plural",
    "title_case",
    "snake_case",
    "camel_case",
    "kebab_case",
    "wrap",
    "indent",
    "center_block",
];

const JSON_NAMES: &[&str] = &["json_parse", "json_stringify", "json_pretty", "json_valid"];

const CRYPTO_NAMES: &[&str] = &["sha256", "sha1", "md5", "crc32", "adler32", "hmac_sha256"];

const REGEX_NAMES: &[&str] = &[
    "re_match",
    "re_find",
    "re_find_all",
    "re_replace",
    "re_split",
    "re_groups",
];

const MATHX_NAMES: &[&str] = &[
    "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "ln", "log10", "log2", "exp", "trunc",
    "sign", "clamp", "lerp", "hypot", "deg", "rad",
];

fn builtin_groups() -> Vec<&'static [&'static str]> {
    vec![
        FMTX_NAMES,
        JSON_NAMES,
        CRYPTO_NAMES,
        REGEX_NAMES,
        MATHX_NAMES,
    ]
}

/// Nova string literals covering empty, plain, template-ish, regex-ish,
/// escaped and non-ASCII text.
const FUZZ_STRINGS: &[&str] = &[
    "\"\"",
    "\"abc\"",
    "\"a+b\"",
    "\"[a-\"",
    "\"{}\"",
    "\"{} {}\"",
    "\"\\\\d+\"",
    "\"héllo\"",
    "\"(a|b)*\"",
    "\"123\"",
    "\"-12.5\"",
    "\"a\\\\nb\"",
    "\"$1\"",
    "\"  pad  \"",
    "\"x\\ty\"",
    "\"{{{}}}\"",
];

const FUZZ_ARRAYS: &[&str] = &[
    "[]",
    "[1, 2]",
    "[\"a\", 1]",
    "[[1], {\"k\": 2}]",
    "[nil]",
    "[1.5, nil]",
];

const FUZZ_MAPS: &[&str] = &[
    "{}",
    "{\"k\": 1}",
    "{\"a\": [1, 2], \"b\": nil}",
    "{\"x\": {\"y\": 1}}",
];

/// One random Nova literal of a random type. Ints stay small so a width-style
/// argument can never ask a builtin to allocate a giant string.
fn gen_builtin_value(rng: &mut Rng) -> String {
    match rng.below(6) {
        0 => format!("{}", rng.range(-20, 40)),
        1 => format!("{}.{}", rng.range(-5, 5), rng.range(0, 99)),
        2 => FUZZ_STRINGS[rng.below(FUZZ_STRINGS.len())].to_string(),
        3 => FUZZ_ARRAYS[rng.below(FUZZ_ARRAYS.len())].to_string(),
        4 => FUZZ_MAPS[rng.below(FUZZ_MAPS.len())].to_string(),
        _ => String::from("nil"),
    }
}

fn gen_builtin_arg(rng: &mut Rng, depth: usize) -> String {
    if depth > 0 && rng.below(8) == 0 {
        gen_builtin_call(rng, depth - 1)
    } else {
        gen_builtin_value(rng)
    }
}

fn gen_builtin_call(rng: &mut Rng, depth: usize) -> String {
    let groups = builtin_groups();
    let group = groups[rng.below(groups.len())];
    let name = group[rng.below(group.len())];
    let argc = rng.below(5);
    let args: Vec<String> = (0..argc).map(|_| gen_builtin_arg(rng, depth)).collect();
    format!("{}({})", name, args.join(", "))
}

fn gen_builtin_program(rng: &mut Rng) -> String {
    let mut src = String::new();
    let calls = 2 + rng.below(3);
    for _ in 0..calls {
        let call = gen_builtin_call(rng, 1);
        if rng.below(2) == 0 {
            src.push_str(&format!("print({});\n", call));
        } else {
            src.push_str(&format!(
                "try {{ print({}); }} catch e {{ print(\"caught:\", e); }}\n",
                call
            ));
        }
    }
    src.push_str("print(\"END\");\n");
    src
}

/// Hand-picked compositions that feed one builtin's output into another's
/// argument (including non-finite numbers and functions as values).
const BUILTIN_COMPOSED: &[&str] = &[
    "json_stringify({\"nan\": asin(2), \"inf\": exp(1000)})",
    "json_parse(json_stringify({\"a\": [1, nil, 2.5]}))",
    "format(\"{}\", [1, {\"k\": nil}])",
    "re_replace(\"(a)(b)\", \"abab\", \"$2$1\")",
    "commafy(1000000000000)",
    "bytes(1099511627776)",
    "snake_case(title_case(camel_case(\"Foo Bar-baz\")))",
    "hmac_sha256(sha256(\"k\"), md5(\"m\"))",
    "clamp(5, 10, 1)",
    "lerp(1, 2, 0.5)",
    "hypot(3, 4)",
    "re_groups(\"(a+)(b*)?\", \"xaab\")",
    "json_pretty([1, {\"k\": [nil, true]}, \"s\"])",
    "pad_center(\"é\", 5, \"ü\")",
    "wrap(indent(\"a b c d\", 2), 4)",
    "format(\"{}\", format(\"{}\", 1))",
    "json_stringify(fn() { 1 })",
    "json_stringify({\"f\": re_match})",
];

#[test]
fn builtin_argument_fuzz_is_graceful() {
    let dir = TempDir::new("binfzfix");
    for (k, expr) in BUILTIN_COMPOSED.iter().enumerate() {
        let src = format!(
            "try {{\n  let r = {};\n  print(\"OK\", r);\n}} catch err {{\n  print(\"ERR\", err);\n}}\n",
            expr
        );
        let path = dir.file(&format!("composed{}.nova", k));
        fs::write(&path, &src).expect("write composed builtin case");
        let path_s = path.to_string_lossy().into_owned();
        let out = run_nova(&["run", &path_s], None, &[]);
        let ctx = format!("composed builtin #{}: {}\n{}", k, expr, src);
        assert_fuzz_invariant(&out, &ctx);
        assert_no_rust_crash_text(&out, &ctx);
    }

    let count = 200 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("binfz{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4249_4E46_5A5A_0003, i); // "BINFZ" + 3
        let src = gen_builtin_program(&mut rng);
        let path = dirs[w].file("binfz.nova");
        fs::write(&path, &src).expect("write builtin fuzz program");
        let out = run_nova(&["run", &dirs[w].path_str("binfz.nova")], None, &[]);
        let ctx = format!("builtin fuzz #{}:\n{}", i, src);
        assert_fuzz_invariant(&out, &ctx);
        assert_no_rust_crash_text(&out, &ctx);
    });
}

// ---------------------------------------------------------------------------
// (p) Exceptions / control-flow fuzz: nested try, throws in closures, jumps
// ---------------------------------------------------------------------------
//
// Fixed cases pin the semantics (what runs, what is caught, what escapes) and
// the generated programs mix every construct with a sentinel at the end: if a
// handler were left on the unwind stack after break/continue/return, the next
// plain statement would misfire or the sentinel would not print.

enum FlowExpect {
    /// Runs cleanly; every needle must appear on stdout.
    Runs(&'static [&'static str]),
    /// Uncaught parse or runtime error: exit 1 + `error:`.
    Fails,
}

/// `try { try { ... throw ... } catch ... } catch ...` nested `depth` times;
/// only the innermost catch may run, the outer ones would overwrite `trace`
/// with "leak".
fn nested_try_source(depth: usize) -> String {
    let mut s = String::from("let trace = \"\";\n");
    for _ in 0..depth {
        s.push_str("try {\n");
    }
    s.push_str("throw \"deep\";\n");
    s.push_str("} catch e { trace = e; }\n");
    for _ in 1..depth {
        s.push_str("} catch e { trace = \"leak\"; }\n");
    }
    s.push_str("print(trace);\nprint(\"SENT\");\n");
    s
}

fn exception_flow_cases() -> Vec<(&'static str, String, FlowExpect)> {
    let mut v: Vec<(&'static str, String, FlowExpect)> = Vec::new();
    v.push((
        "nested_try_depth200",
        nested_try_source(200),
        FlowExpect::Runs(&["deep", "SENT"]),
    ));
    v.push((
        "throw_in_closure_called_in_try",
        String::from(
            "let f = fn(n) { if n > 0 { throw \"cl\" + str(n); } return n; };\n\
             try { f(3); } catch e { print(\"caught:\", e); }\n\
             try { print(f(0)); } catch e { print(\"no\"); }\n\
             print(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["caught: cl3", "SENT"]),
    ));
    v.push((
        "throw_in_closure_defined_in_try",
        String::from(
            "try {\n  let g = fn() { throw \"from-g\"; };\n  g();\n} catch e { print(e); }\n\
             print(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["from-g", "SENT"]),
    ));
    v.push((
        "break_continue_return_across_try",
        String::from(
            "let log = [];\n\
             for i in 0..5 {\n\
                 try { if i == 1 { continue; } if i == 3 { break; } push(log, i); } catch e { push(log, \"c\"); }\n\
             }\n\
             print(join(log, \",\"));\n\
             fn early(x) { try { if x > 0 { return \"pos\"; } } catch e { return \"caught\"; } return \"neg\"; }\n\
             print(early(1), early(-1));\n\
             try { throw \"post\"; } catch e { print(e); }\n\
             print(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["0,2", "pos neg", "post", "SENT"]),
    ));
    v.push((
        "catch_binding_shadowing",
        String::from(
            "let e = \"outer\";\n\
             try { throw \"inner\"; } catch e { print(\"in:\", e); }\n\
             print(\"out:\", e);\n\
             try { throw \"a\"; } catch e {\n\
                 try { throw \"b\"; } catch e { print(\"ii:\", e); }\n\
                 print(\"io:\", e);\n\
             }\n\
             print(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["in: inner", "out: outer", "ii: b", "io: a", "SENT"]),
    ));
    v.push((
        "throw_in_catch_lands_outer",
        String::from(
            "try { try { throw \"a\"; } catch e { throw \"b:\" + e; } } catch e2 { print(e2); }\n\
             print(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["b:a", "SENT"]),
    ));
    v.push((
        "return_from_catch",
        String::from(
            "fn f(n) { try { if n == 0 { throw \"zero\"; } return \"ok\"; } catch e { return \"c:\" + e; } }\n\
             print(f(0), f(1));\nprint(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["c:zero ok", "SENT"]),
    ));
    v.push((
        "continue_in_catch",
        String::from(
            "let hits = [];\n\
             for i in 0..4 { try { throw \"e\" + str(i); } catch e { if i % 2 == 0 { continue; } push(hits, e); } }\n\
             print(join(hits, \",\"));\nprint(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["e1,e3", "SENT"]),
    ));
    v.push((
        "error_in_catch_body_uncaught",
        String::from("try { throw \"x\"; } catch e { let z = 1 / 0; }\nprint(\"SENT\");\n"),
        FlowExpect::Fails,
    ));
    v.push((
        "struct_default_throws_in_try",
        String::from(
            "struct S { a = 1 / 0 };\n\
             try { let s = S(nil); print(\"no\"); } catch e { print(\"caught\"); }\n\
             print(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["caught", "SENT"]),
    ));
    v.push((
        "sequential_try_blocks",
        String::from(
            "try { let a = 1; } catch e { print(\"wrong1\"); }\n\
             try { throw \"second\"; } catch e { print(e); }\n\
             try { let b = 2; } catch e { print(\"wrong2\"); }\n\
             print(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["second", "SENT"]),
    ));
    v.push((
        "throw_struct_value",
        String::from(
            "try { throw {\"k\": 1}; } catch e { print(type(e), e); }\nprint(\"SENT\");\n",
        ),
        FlowExpect::Runs(&["string", "SENT"]),
    ));
    v
}

const EXC_STMT_FRAGMENTS: &[&str] = &[
    "try { throw \"t1\"; } catch e { push(trace, \"c1:\" + e); }",
    "try { push(trace, \"ok\"); } catch e { push(trace, \"no\"); }",
    "for i in 0..3 { try { if i == 1 { break; } push(trace, \"i\" + str(i)); } catch e { push(trace, \"b\"); } }",
    "for i in 0..4 { try { if i % 2 == 0 { continue; } push(trace, \"o\" + str(i)); } catch e { push(trace, \"k\"); } }",
    "let cl = fn() { throw \"cl\"; }; try { cl(); } catch e { push(trace, \"cc:\" + e); }",
    "try { try { throw \"a\"; } catch e { throw \"b:\" + e; } } catch e2 { push(trace, \"rr:\" + e2); }",
    "let e = \"outer\"; try { throw \"inner\"; } catch e { push(trace, e); } push(trace, e);",
    "try { let z = [1][9]; } catch e { push(trace, \"ix\"); }",
    "try { let y = nil; y.x = 1; } catch e { push(trace, \"nm\"); }",
    "try { try { try { throw \"deep\"; } catch e { push(trace, \"d3\"); throw e; } } catch e { push(trace, \"d2\"); } } catch e { push(trace, \"d1\"); }",
    "let w = 0; while w < 3 { w += 1; try { if w == 2 { continue; } push(trace, \"w\" + str(w)); } catch e { push(trace, \"wc\"); } }",
];

fn gen_exception_program(rng: &mut Rng) -> String {
    let mut src = String::from("let trace = [];\n");
    let n = 3 + rng.below(4);
    for j in 0..n {
        if rng.below(6) == 0 {
            let arg = rng.range(0, 3);
            src.push_str(&format!(
                "fn rf{j}(n) {{ try {{ if n > 0 {{ return \"r\" + str(n); }} }} catch e {{ return \"ce\"; }} return \"z\"; }}\n\
                 push(trace, rf{j}({arg}));\n",
                j = j,
                arg = arg
            ));
        } else {
            src.push_str(EXC_STMT_FRAGMENTS[rng.below(EXC_STMT_FRAGMENTS.len())]);
            src.push('\n');
        }
    }
    src.push_str("print(join(trace, \",\"));\nprint(\"SENT\");\nprint(6 * 7);\n");
    src
}

#[test]
fn exception_control_flow_fuzz_is_graceful() {
    let dir = TempDir::new("excflowfix");
    for (name, src, expect) in exception_flow_cases() {
        let path = dir.file(&format!("{}.nova", name));
        fs::write(&path, &src).expect("write exception flow case");
        let path_s = path.to_string_lossy().into_owned();
        let out = run_nova(&["run", &path_s], None, &[]);
        let ctx = format!("exception flow '{}':\n{}", name, src);
        assert_fuzz_invariant(&out, &ctx);
        assert_no_rust_crash_text(&out, &ctx);
        match expect {
            FlowExpect::Runs(needles) => {
                assert_eq!(
                    out.code,
                    Some(0),
                    "{}: expected a clean run\nstderr:\n{}",
                    ctx,
                    out.stderr
                );
                for needle in needles {
                    assert!(
                        out.stdout.contains(needle),
                        "{}: stdout missing {:?}:\n{}",
                        ctx,
                        needle,
                        out.stdout
                    );
                }
            }
            FlowExpect::Fails => assert_eq!(
                out.code,
                Some(1),
                "{}: expected rejection, got {:?}\nstdout:\n{}",
                ctx,
                out.code,
                out.stdout
            ),
        }
    }

    let count = 120 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("excflow{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4558_4346_4C4F_5703, i); // "EXCFLOW" + 3
        let src = gen_exception_program(&mut rng);
        let path = dirs[w].file("excflow.nova");
        fs::write(&path, &src).expect("write exception flow program");
        let out = run_nova(&["run", &dirs[w].path_str("excflow.nova")], None, &[]);
        let ctx = format!("exception flow #{}:\n{}", i, src);
        assert_fuzz_invariant(&out, &ctx);
        assert_no_rust_crash_text(&out, &ctx);
        // Every fragment catches its own errors, so the program must finish;
        // the sentinel proves handler cleanup left the VM usable, and 42
        // proves ordinary arithmetic still evaluates.
        assert_eq!(
            out.code,
            Some(0),
            "{}: expected a clean run\nstderr:\n{}",
            ctx,
            out.stderr
        );
        assert!(
            out.stdout.contains("SENT"),
            "{}: sentinel missing after handler cleanup:\n{}",
            ctx,
            out.stdout
        );
        assert!(
            out.stdout.lines().any(|l| l == "42"),
            "{}: arithmetic after handlers is wrong:\n{}",
            ctx,
            out.stdout
        );
    });
}

// ---------------------------------------------------------------------------
// (q) `.novac` fuzz of a struct+exception+closure-heavy program
// ---------------------------------------------------------------------------

const NOVAC_STRUCT_EXC_SRC: &str = r#"struct Box { v, tag = "box" };
struct Pair { a, b = a + 1 };
fn classify(n) {
    let p = Pair(n, nil);
    let bump = fn(k) { return p.a + k; };
    try {
        if n % 3 == 0 { throw f"tri {n}"; }
        if n % 3 == 1 { let z = 1 / 0; }
        return f"ok {bump(n)}";
    } catch e {
        return f"caught({e})";
    }
}
let out = [];
for i in 0..5 { push(out, classify(i)); }
let b = Box(7, nil);
let alias = b;
alias.v = 9;
push(out, str(b.v) + b.tag);
print(join(out, "|"));
"#;

#[test]
fn corrupt_struct_exception_bytecode_rejected_cleanly() {
    let dir = TempDir::new("novac_stexc");
    let src_path = dir.file("sx.nova");
    let good_path = dir.file("sx.novac");
    let src_s = src_path.to_string_lossy().into_owned();
    let good_s = good_path.to_string_lossy().into_owned();

    fs::write(&src_path, NOVAC_STRUCT_EXC_SRC).expect("write struct+exception source");
    let b = run_nova(&["build", &src_s, "-o", &good_s], None, &[]);
    b.assert_no_panic("build struct+exception program");
    assert_eq!(b.code, Some(0), "build failed:\n{}", b.stderr);
    assert!(
        b.stdout.contains("built "),
        "unexpected build output: {}",
        b.stdout
    );

    let good = fs::read(&good_path).expect("read good novac");
    assert!(good.len() > 40, "novac unexpectedly small: {}", good.len());
    assert_eq!(&good[..4], b"NOVB");

    let ok = run_nova(&["run", &good_s], None, &[]);
    ok.assert_no_panic("good struct+exception run");
    assert_eq!(ok.code, Some(0), "good novac failed:\n{}", ok.stderr);
    assert!(
        ok.stdout.contains("ok 4") && ok.stdout.contains("9box") && ok.stdout.contains("caught("),
        "unexpected output from struct+exception program:\n{}",
        ok.stdout
    );

    let count = 120 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("novacsx{}", w)))
        .collect();
    let header_len = 10.min(good.len());
    let good_ref = &good;

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x5354_4558_434E_4F56, i); // "STEXCNOV"
        let mut bytes = good_ref.clone();
        let desc = match rng.below(3) {
            0 => {
                // header bit: magic / version / CRC-32 field
                let off = rng.below(header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("header flip at {} bit {}", off, bit)
            }
            1 => {
                // payload bit: covered by the CRC-32, so always a mismatch
                let off = header_len + rng.below(bytes.len() - header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("payload flip at {} bit {}", off, bit)
            }
            _ => {
                let cut = rng.below(bytes.len());
                bytes.truncate(cut);
                format!("truncate at {}", cut)
            }
        };
        let cmd = if i % 2 == 0 { "run" } else { "disasm" };
        let path_s = dirs[w].path_str("bad.novac");
        assert_novac_rejected_invariant(&bytes, &path_s, cmd, &format!("#{} {}", i, desc));
    });
}

// ---------------------------------------------------------------------------
// (r) REPL junk round 3: structs, imports, try/catch and meta commands
// ---------------------------------------------------------------------------

/// Shared REPL invariant: like the other round-3 sections, plus the non-TTY
/// REPL must never echo its prompts.
fn assert_repl_clean(out: &RunOut, ctx: &str) {
    assert_fuzz_invariant(out, ctx);
    assert_no_rust_crash_text(out, ctx);
    assert!(
        !out.stdout.contains("nova> ") && !out.stdout.contains("  ...> "),
        "{}: non-TTY REPL must not print prompts; stdout:\n{}",
        ctx,
        out.stdout
    );
}

fn repl_round3_fixed_input(extra_file: &str) -> String {
    format!(
        "struct Point {{ x, y }};\n\
         let p = Point(1, 2);\n\
         p.x;\n\
         :doc Point\n\
         :doc sha256\n\
         :doc nonsense\n\
         :type p.x\n\
         :type 1 +\n\
         :ast p.x + 1\n\
         :ast struct P {{ x }};\n\
         :disasm\n\
         try {{ throw \"boom\"; }} catch e {{ print(e); }}\n\
         :type try {{ 1 }} catch e {{ 2 }}\n\
         import \"tests_nova/imports/mathx.nova\";\n\
         :doc clamp\n\
         fn risky() {{ try {{ return 1; }} catch e {{ return 2; }} }}\n\
         :type risky()\n\
         :ast fn(x) {{ x * 2 }}\n\
         :disasm\n\
         :load \"{}\"\n\
         :type add(2, 3)\n\
         :quit\n",
        extra_file
    )
}

fn gen_repl_session(rng: &mut Rng, extra_file: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let sname = format!("R{}", rng.below(50));
    let f0 = format!("f{}", rng.below(5));
    let f1 = format!("f{}", rng.below(5));
    let var = format!("v{}", rng.below(5));
    lines.push(format!("struct {} {{ {}, {} }};", sname, f0, f1));
    lines.push(format!(
        "let {} = {}({}, {});",
        var,
        sname,
        rng.range(-9, 9),
        rng.range(-9, 9)
    ));
    lines.push(format!("{}.{};", var, f0));
    lines.push(format!("{}.{} = {};", var, f0, rng.range(0, 9)));
    match rng.below(3) {
        0 => lines.push(String::from("import \"tests_nova/imports/mathx.nova\";")),
        1 => lines.push(format!("import \"missing_xyz_{}.nova\";", rng.below(10))),
        _ => lines.push(format!(":load \"{}\"", extra_file)),
    }
    lines.push(format!(
        "try {{ throw \"s{}\"; }} catch e {{ print(e); }}",
        rng.below(5)
    ));
    lines.push(format!(
        "try {{ {}.{} + nil; }} catch e {{ print(\"c:\", e); }}",
        var, f0
    ));
    let nmeta = 4 + rng.below(6);
    for _ in 0..nmeta {
        let line = match rng.below(11) {
            0 => format!(
                ":doc {}",
                [
                    "sha256",
                    "clamp",
                    "format",
                    "Point",
                    "nonsense",
                    "struct",
                    "try",
                    sname.as_str()
                ][rng.below(8)]
            ),
            1 => format!(
                ":type {}",
                ["1 + 1", "struct", "1 +", "fn(x) { x }", "try { 1 } catch e { 2 }"][rng.below(5)]
            ),
            2 => format!(":type {}.{}", var, f0),
            3 => format!(
                ":ast {}",
                [
                    "1 + 2",
                    "match 1 { _ => 2 }",
                    "fn(x) { x * 2 }",
                    "struct P { x }",
                    "try",
                    "catch e { }",
                    "f\"{1 + }\""
                ][rng.below(7)]
            ),
            4 => format!(":ast {}.{} + 1", var, f0),
            5 => String::from(":disasm"),
            6 => String::from(":builtins math"),
            7 => String::from(":vars"),
            8 => String::from(":funcs"),
            9 => {
                // Junk line; `while` is dropped so a stray `while true { }`
                // can never turn the session into an infinite loop.
                let n = 1 + rng.below(6);
                let toks: Vec<&str> = (0..n)
                    .map(|_| REPL_JUNK[rng.below(REPL_JUNK.len())])
                    .filter(|t| *t != "while")
                    .collect();
                toks.join(" ")
            }
            _ => String::from(":doc"),
        };
        lines.push(line);
    }
    if rng.below(4) != 0 {
        lines.push(String::from(":quit"));
    }
    lines.join("\n") + "\n"
}

#[test]
fn repl_junk_round3_is_clean() {
    let dir = TempDir::new("repl3");
    let mod_path = dir.file("mod.nova");
    fs::write(
        &mod_path,
        "fn add(a, b) { return a + b; }\nlet mod_loaded = true;\n",
    )
    .expect("write repl load fixture");
    let mod_s = mod_path.to_string_lossy().into_owned();

    // Fixed structured session: structs, imports, try/catch, every meta cmd.
    let input = repl_round3_fixed_input(&mod_s);
    let out = run_nova(&["repl"], Some(input.as_bytes()), &[]);
    assert_repl_clean(&out, &format!("fixed REPL session:\n{}", input));

    // Random sessions.
    let count = 30 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("repl3{}", w)))
        .collect();
    let fixtures: Vec<String> = dirs
        .iter()
        .map(|d| {
            let p = d.file("mod.nova");
            fs::write(&p, "fn add(a, b) { return a + b; }\n").expect("write repl load fixture");
            p.to_string_lossy().into_owned()
        })
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x5245_504C_4A55_4E4B, i); // "REPLJUNK"
        let input = gen_repl_session(&mut rng, &fixtures[w]);
        let out = run_nova(&["repl"], Some(input.as_bytes()), &[]);
        assert_repl_clean(&out, &format!("REPL session #{}:\n{}", i, input));
    });
}

// ---------------------------------------------------------------------------
// Round 4 (sections s-y)
// ---------------------------------------------------------------------------

/// Shared round-4 expectation: a clean run with required stdout needles, or a
/// rejection (exit 1 + `error:`, checked by [`assert_fuzz_invariant`]).
enum R4Expect {
    Runs(&'static [&'static str]),
    Fails,
}

// ---------------------------------------------------------------------------
// (s) Namespaced imports: `import "m.nova" as ns;` and selected names
// ---------------------------------------------------------------------------

/// Extra fixtures for the namespaced-import section, on top of
/// [`write_import_fixtures`]: a library module, a file with a duplicate
/// top-level name, a nested namespace, a namespaced cycle pair, a self-import
/// and a BOM-prefixed module.
fn r4_write_ns_fixtures(dir: &TempDir) {
    let w = |name: &str, bytes: &[u8]| {
        fs::write(dir.file(name), bytes).expect("write ns fixture");
    };
    w(
        "lib.nova",
        b"fn double(n) { return n * 2; }\nfn greet(s) { return \"hi \" + s; }\nlet lib_tag = \"L\";\n",
    );
    w("dupdecl.nova", b"fn same() { return 1; }\nlet same = 2;\n");
    w(
        "nested.nova",
        b"import \"lib.nova\" as inner;\nfn viaInner() { return inner.double(3); }\n",
    );
    w(
        "nscyc_a.nova",
        b"import \"nscyc_b.nova\" as cb;\nfn ca() { return 1; }\n",
    );
    w(
        "nscyc_b.nova",
        b"import \"nscyc_a.nova\" as ca;\nfn cb() { return 2; }\n",
    );
    w(
        "selfns.nova",
        b"import \"selfns.nova\" as me;\nfn sn() { return 3; }\n",
    );
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(b"fn id(x) { return x; }\n");
    w("bomfn.nova", &bom);
}

/// Fixed namespaced-import scenarios: (tag, source, expectation).
fn ns_cases() -> Vec<(&'static str, &'static str, R4Expect)> {
    use R4Expect::{Fails, Runs};
    vec![
        (
            "basic",
            "import \"lib.nova\" as ns;\nprint(ns.double(2), ns.lib_tag);\n",
            Runs(&["4 L"]),
        ),
        (
            "selective_alias",
            "import { double, greet as g } from \"lib.nova\";\nprint(double(3), g(\"z\"));\n",
            Runs(&["6 hi z"]),
        ),
        (
            "missing_file_ns",
            "import \"missing_xyz.nova\" as ns;\nprint(1);\n",
            Fails,
        ),
        (
            "missing_file_sel",
            "import { a } from \"missing_xyz.nova\";\n",
            Fails,
        ),
        ("ns_cycle", "import \"nscyc_a.nova\" as ca;\n", Fails),
        ("self_ns", "import \"selfns.nova\" as me;\n", Fails),
        ("plain_cycle_ok", "import \"cyc_a.nova\";\n", Runs(&["a", "b"])),
        (
            "empty_ns",
            "import \"empty.nova\" as e;\nprint(e);\n",
            Runs(&["{}"]),
        ),
        (
            "bom_ns",
            "import \"bomfn.nova\" as b;\nprint(b.id(5));\n",
            Runs(&["5"]),
        ),
        (
            "dup_selected",
            "import { double, double } from \"lib.nova\";\nprint(double(2));\n",
            Runs(&["4"]),
        ),
        (
            "alias_collision",
            "import \"lib.nova\" as ns;\nimport \"empty.nova\" as ns;\nprint(ns);\n",
            Runs(&["{}"]),
        ),
        (
            "alias_shadows_builtin",
            "import \"lib.nova\" as print;\nprint(1);\n",
            Fails,
        ),
        ("missing_selected_name", "import { nope } from \"lib.nova\";\n", Fails),
        ("broken_ns", "import \"broken.nova\" as br;\n", Fails),
        (
            "ns_missing_field",
            "import \"lib.nova\" as ns;\nprint(ns.nope);\n",
            Fails,
        ),
        (
            "nested_ns",
            "import \"nested.nova\" as n;\nprint(n.viaInner());\n",
            Runs(&["6"]),
        ),
        ("from_missing", "import { double } \"lib.nova\";\n", Fails),
        ("as_missing", "import \"lib.nova\" as;\n", Fails),
        (
            "empty_braces",
            "import { } from \"lib.nova\";\nprint(1);\n",
            Runs(&["1"]),
        ),
        (
            "trailing_comma",
            "import { double, } from \"lib.nova\";\nprint(double(1));\n",
            Runs(&["2"]),
        ),
        (
            "dup_toplevel",
            "import \"dupdecl.nova\" as d;\nprint(d);\n",
            Runs(&["same"]),
        ),
        (
            "selective_twice",
            "import { double as d1 } from \"lib.nova\";\n\
             import { double as d2 } from \"lib.nova\";\nprint(d1(1), d2(2));\n",
            Runs(&["2 4"]),
        ),
        (
            "use_before_import",
            "print(ns);\nimport \"lib.nova\" as ns;\n",
            Fails,
        ),
        (
            "import_in_fn",
            "fn f() { import \"lib.nova\" as ns; return ns.double(2); }\nprint(f());\n",
            Fails,
        ),
        (
            "map_shorthand",
            "import \"lib.nova\" as ns;\nprint(ns[\"double\"](5));\n",
            Runs(&["10"]),
        ),
        (
            "selective_then_shadow",
            "import { double } from \"lib.nova\";\nlet double = 9;\nprint(double);\n",
            Runs(&["9"]),
        ),
    ]
}

fn r4_gen_ns_program(rng: &mut Rng) -> String {
    let mut out = String::new();
    let n_imports = 1 + rng.below(3);
    for _ in 0..n_imports {
        out.push_str(match rng.below(12) {
            0 => "import \"lib.nova\" as ns;\n",
            1 => "import { double } from \"lib.nova\";\n",
            2 => "import { double as d, greet as g } from \"lib.nova\";\n",
            3 => "import \"missing_xyz.nova\" as mm;\n",
            4 => "import \"empty.nova\" as em;\n",
            5 => "import \"bomfn.nova\" as bm;\n",
            6 => "import \"nscyc_a.nova\" as ca;\n",
            7 => "import \"selfns.nova\" as sn;\n",
            8 => "import \"broken.nova\" as br;\n",
            9 => "import { nope } from \"lib.nova\";\n",
            10 => "import \"lib.nova\" as print;\n",
            _ => "import { } from \"lib.nova\";\n",
        });
    }
    let n_tail = rng.below(3);
    for _ in 0..n_tail {
        out.push_str(match rng.below(8) {
            0 => "print(ns.double(2));\n",
            1 => "print(d(3));\n",
            2 => "print(ns.lib_tag);\n",
            3 => "print(em);\n",
            4 => "print(ns.nope);\n",
            5 => "print(bm.id(7));\n",
            6 => "let ns = 1;\nprint(ns);\n",
            _ => "print(g(\"q\"));\n",
        });
    }
    out
}

#[test]
fn namespaced_imports_are_graceful() {
    let dir = TempDir::new("nsimp");
    write_import_fixtures(&dir);
    r4_write_ns_fixtures(&dir);

    for (tag, src, expect) in ns_cases() {
        let name = format!("case_{}.nova", tag);
        fs::write(dir.file(&name), src).expect("write ns case");
        let out = run_nova(&["run", &dir.path_str(&name)], None, &[]);
        let ctx = format!("namespaced import '{}':\n{}", tag, src);
        assert_fuzz_invariant(&out, &ctx);
        match expect {
            R4Expect::Runs(needles) => {
                assert_eq!(
                    out.code,
                    Some(0),
                    "{}: expected a clean run\nstderr:\n{}",
                    ctx,
                    out.stderr
                );
                for needle in needles {
                    assert!(
                        out.stdout.contains(needle),
                        "{}: stdout missing {:?}:\n{}",
                        ctx,
                        needle,
                        out.stdout
                    );
                }
            }
            R4Expect::Fails => {
                assert_eq!(
                    out.code,
                    Some(1),
                    "{}: expected rejection, got {:?}\nstdout:\n{}",
                    ctx,
                    out.code,
                    out.stdout
                );
            }
        }
    }

    let count = 80 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("nsimp{}", w)))
        .collect();
    for d in &dirs {
        write_import_fixtures(d);
        r4_write_ns_fixtures(d);
    }

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4E53_494D_5034_0001, i); // "NSIMP4"
        let src = r4_gen_ns_program(&mut rng);
        let path = dirs[w].file("prog.nova");
        fs::write(&path, &src).expect("write ns program");
        let out = run_nova(&["run", &dirs[w].path_str("prog.nova")], None, &[]);
        assert_fuzz_invariant(&out, &format!("ns program #{}:\n{}", i, src));
    });
}

// ---------------------------------------------------------------------------
// (t) Nested destructuring fuzz: `let [a, [b, c]] = ...`, `let {x, y: {z}} = ...`
// ---------------------------------------------------------------------------

/// Random destructuring pattern plus an initializer that matches it exactly.
fn r4_destr_pair(rng: &mut Rng, depth: usize, ids: &mut usize) -> (String, String) {
    if depth == 0 || rng.below(3) == 0 {
        let name = format!("dv{}", *ids);
        *ids += 1;
        return (name, rng.range(-9, 9).to_string());
    }
    let k = 1 + rng.below(2);
    if rng.below(2) == 0 {
        let mut pats = Vec::new();
        let mut vals = Vec::new();
        for _ in 0..k {
            let (p, v) = r4_destr_pair(rng, depth - 1, ids);
            pats.push(p);
            vals.push(v);
        }
        (
            format!("[{}]", pats.join(", ")),
            format!("[{}]", vals.join(", ")),
        )
    } else {
        let mut pats = Vec::new();
        let mut vals = Vec::new();
        for _ in 0..k {
            let key = format!("dk{}", rng.below(3));
            let (p, v) = r4_destr_pair(rng, depth - 1, ids);
            pats.push(format!("{}: {}", key, p));
            vals.push(format!("\"{}\": {}", key, v));
        }
        (
            format!("{{ {} }}", pats.join(", ")),
            format!("{{ {} }}", vals.join(", ")),
        )
    }
}

fn r4_gen_destr_program(rng: &mut Rng) -> String {
    const WRONG: &[&str] = &[
        "5",
        "\"s\"",
        "nil",
        "true",
        "[]",
        "{}",
        "[1]",
        "{ \"x\": 1 }",
        "1..3",
        "fn(x) { return x; }",
        "[[1], 2]",
    ];
    let mut ids = 0usize;
    let depth = 1 + rng.below(3);
    let (pat, good) = r4_destr_pair(rng, depth, &mut ids);
    let init = if rng.below(4) == 0 {
        WRONG[rng.below(WRONG.len())].to_string()
    } else {
        good
    };
    let mut src = format!("let {} = {};\n", pat, init);
    if rng.below(2) == 0 {
        src.push_str(&format!("print(dv{});\n", rng.below(ids.max(1))));
    }
    if rng.below(4) == 0 {
        src = src.replacen(']', "", 1);
    }
    src
}

/// A `depth`-level nested array pattern plus its matching initializer:
/// `[d0, [d1, ... [d48, d49] ...]]` against `[0, [1, ... [48, 49] ...]]`.
fn r4_deep_array(depth: usize) -> (String, String) {
    let mut pat = format!("d{}", depth - 1);
    let mut init = (depth - 1).to_string();
    for i in (0..depth - 1).rev() {
        pat = format!("[d{}, {}]", i, pat);
        init = format!("[{}, {}]", i, init);
    }
    (pat, init)
}

/// A `depth`-level nested map pattern plus its matching initializer:
/// `{ k0: { k1: ... { k49 } ... } }` against `{ "k0": { ... { "k49": 7 } ... } }`.
fn r4_deep_map(depth: usize) -> (String, String) {
    let mut pat = format!("k{}", depth - 1);
    let mut init = format!("{{ \"k{}\": 7 }}", depth - 1);
    for i in (0..depth - 1).rev() {
        pat = format!("k{}: {{ {} }}", i, pat);
        init = format!("{{ \"k{}\": {} }}", i, init);
    }
    (format!("{{ {} }}", pat), init)
}

#[test]
fn nested_destructuring_is_graceful() {
    let dir = TempDir::new("destr");
    let (deep_pat, deep_init) = r4_deep_array(50);
    let (deep_mpat, deep_minit) = r4_deep_map(50);
    let huge_pat = format!("{}a{}", "[".repeat(400), "]".repeat(400));
    let huge_init = format!("{}1{}", "[".repeat(400), "]".repeat(400));

    let cases: Vec<(&str, String, R4Expect)> = vec![
        (
            "nested_array",
            String::from("let [a, [b, c]] = [1, [2, 3]];\nprint(a, b, c);\n"),
            R4Expect::Runs(&["1 2 3"]),
        ),
        (
            "nested_map",
            String::from("let {x, y: {z}} = { \"x\": 4, \"y\": { \"z\": 5 } };\nprint(x, z);\n"),
            R4Expect::Runs(&["4 5"]),
        ),
        (
            "mixed",
            String::from("let [a, {b: [c, d]}] = [1, { \"b\": [2, 3] }];\nprint(a + c + d);\n"),
            R4Expect::Runs(&["6"]),
        ),
        (
            "wrong_int",
            String::from("let [a, [b, c]] = 5;\n"),
            R4Expect::Fails,
        ),
        (
            "short_array",
            String::from("let [a, [b, c]] = [1, [2]];\n"),
            R4Expect::Fails,
        ),
        (
            "wrong_map_value",
            String::from("let {x, y: {z}} = { \"x\": 1, \"y\": 2 };\n"),
            R4Expect::Fails,
        ),
        (
            "array_as_map",
            String::from("let {x, y: {z}} = [1, 2];\n"),
            R4Expect::Fails,
        ),
        (
            "range_as_array",
            String::from("let [a, b] = 1..3;\n"),
            R4Expect::Fails,
        ),
        (
            "empty_array",
            String::from("let [] = [];\nprint(1);\n"),
            R4Expect::Runs(&["1"]),
        ),
        (
            "empty_map",
            String::from("let {} = {};\nprint(2);\n"),
            R4Expect::Runs(&["2"]),
        ),
        (
            "duplicate_name",
            String::from("let [a, a] = [1, 2];\nprint(a);\n"),
            R4Expect::Runs(&["2"]),
        ),
        (
            "missing_bracket",
            String::from("let [a, [b, c] = [1, 2];\n"),
            R4Expect::Fails,
        ),
        (
            "missing_key",
            String::from("let {x, y: {z}} = { \"y\": { \"z\": 9 } };\n"),
            R4Expect::Fails,
        ),
        (
            "nil_init",
            String::from("let [a, b] = nil;\n"),
            R4Expect::Fails,
        ),
        (
            "string_init",
            String::from("let [a] = \"str\";\n"),
            R4Expect::Fails,
        ),
        (
            "deep50_array",
            format!("let {} = {};\nprint(d0, d49);\n", deep_pat, deep_init),
            R4Expect::Runs(&["0 49"]),
        ),
        (
            "deep50_map",
            format!("let {} = {};\nprint(k49);\n", deep_mpat, deep_minit),
            R4Expect::Runs(&["7"]),
        ),
        (
            "deep400_over_limit",
            format!("let {} = {};\n", huge_pat, huge_init),
            R4Expect::Fails,
        ),
    ];

    for (tag, src, expect) in cases {
        let name = format!("case_{}.nova", tag);
        fs::write(dir.file(&name), &src).expect("write destr case");
        let out = run_nova(&["run", &dir.path_str(&name)], None, &[]);
        let ctx = format!("destructuring '{}':\n{}", tag, src);
        assert_fuzz_invariant(&out, &ctx);
        match expect {
            R4Expect::Runs(needles) => {
                assert_eq!(
                    out.code,
                    Some(0),
                    "{}: expected a clean run\nstderr:\n{}",
                    ctx,
                    out.stderr
                );
                for needle in needles {
                    assert!(
                        out.stdout.contains(needle),
                        "{}: stdout missing {:?}:\n{}",
                        ctx,
                        needle,
                        out.stdout
                    );
                }
            }
            R4Expect::Fails => {
                assert_eq!(
                    out.code,
                    Some(1),
                    "{}: expected rejection, got {:?}\nstdout:\n{}",
                    ctx,
                    out.code,
                    out.stdout
                );
            }
        }
    }

    let count = 120 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("destr{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x44_4553_5452_3400, i); // "DESTR4"
        let src = r4_gen_destr_program(&mut rng);
        let path = dirs[w].file("prog.nova");
        fs::write(&path, &src).expect("write destr program");
        let out = run_nova(&["run", &dirs[w].path_str("prog.nova")], None, &[]);
        assert_fuzz_invariant(&out, &format!("destructuring #{}:\n{}", i, src));
    });
}

// ---------------------------------------------------------------------------
// (u) Range patterns in match: `..`, `..=`, reversed ranges, float bounds
// ---------------------------------------------------------------------------

/// Patterns (and pattern fragments) for range-arm fuzzing. Both bounds are
/// required by the grammar, so `1..`/`..3`/`..` are deliberately here as
/// malformed arms that must fail cleanly.
const R4_RANGE_PATTERNS: &[&str] = &[
    "0", "1", "2", "-3", "\"a\"", "\"b\"", "true", "false", "nil", "[1, 2]", "0..3", "3..=7",
    "-5..0", "5..1", "0..0", "1.5..2.5", "0.0..=1.0", "\"a\"..\"z\"", "\"a\"..=\"b\"", "1..1.0",
    "0..true", "nil..1", "[1]..[2]", "(1)..(3)", "1..", "..3", "..", "1..=", "1...3", "1..2..3",
];

const R4_MATCH_SCRUTINEES: &[&str] = &[
    "0",
    "3",
    "7",
    "-2",
    "1.5",
    "2.75",
    "\"b\"",
    "\"m\"",
    "true",
    "false",
    "nil",
    "[1, 2]",
    "{ \"a\": 1 }",
    "1..3",
    "x",
];

fn r4_gen_range_program(rng: &mut Rng) -> String {
    let xval = match rng.below(4) {
        0 => "\"s\"",
        1 => "2.5",
        _ => "4",
    };
    let mut src = format!("let x = {};\n", xval);
    let scrut = R4_MATCH_SCRUTINEES[rng.below(R4_MATCH_SCRUTINEES.len())];
    let n_arms = 1 + rng.below(4);
    let mut arms: Vec<String> = Vec::new();
    for _ in 0..n_arms {
        let pat = R4_RANGE_PATTERNS[rng.below(R4_RANGE_PATTERNS.len())];
        let pat = if rng.below(5) == 0 {
            format!(
                "{} | {}",
                pat,
                R4_RANGE_PATTERNS[rng.below(R4_RANGE_PATTERNS.len())]
            )
        } else {
            pat.to_string()
        };
        let guard = match rng.below(6) {
            0 => " if true",
            1 => " if x > 1",
            2 => " if",
            _ => "",
        };
        let body = ["1", "\"two\"", "x", "match 1 { _ => 2 }"][rng.below(4)];
        arms.push(format!("{} {} => {}", pat, guard, body));
    }
    if rng.below(3) != 0 {
        arms.push(String::from("_ => 99"));
    }
    src.push_str(&format!(
        "print(match {} {{ {} }});\n",
        scrut,
        arms.join(", ")
    ));
    src
}

#[test]
fn match_range_patterns_never_panic() {
    let dir = TempDir::new("rngpat");
    // Pin the documented semantics: `a..b` is `x >= a && x < b`, `a..=b` is
    // `x >= a && x <= b`, reversed ranges never match and numeric bounds
    // compare against int and float scrutinees alike.
    let fixed: Vec<(&str, &str, &str)> = vec![
        ("half_open", "match 5 { 0..5 => \"a\", 5..=10 => \"b\", _ => \"c\" }", "b"),
        ("inclusive", "match 5 { 0..=5 => 1, _ => 2 }", "1"),
        ("reversed", "match 5 { 5..1 => 1, _ => 2 }", "2"),
        ("float_bounds", "match 1.5 { 1.0..2.0 => 1, _ => 2 }", "1"),
        ("string_bounds", "match \"b\" { \"a\"..\"z\" => 1, _ => 2 }", "1"),
        ("wildcard_first", "match 5 { _ => 0, 1..3 => 1 }", "0"),
        ("alternation", "match 5 { 1 | 2..4 | 5..=6 => \"x\", _ => \"y\" }", "x"),
        ("empty_range", "match 0 { 0..0 => 1, _ => 2 }", "2"),
    ];
    for (tag, expr, want) in fixed {
        let src = format!("print({});\n", expr);
        let name = format!("case_{}.nova", tag);
        fs::write(dir.file(&name), &src).expect("write range case");
        let out = run_nova(&["run", &dir.path_str(&name)], None, &[]);
        let ctx = format!("range pattern '{}':\n{}", tag, src);
        assert_fuzz_invariant(&out, &ctx);
        assert_eq!(out.code, Some(0), "{}: expected a clean run\nstderr:\n{}", ctx, out.stderr);
        assert_eq!(
            out.stdout.trim(),
            want,
            "{}: unexpected output {:?}",
            ctx,
            out.stdout
        );
    }
    // No wildcard and no matching arm: runtime assertion, still a clean exit 1.
    fs::write(dir.file("no_match.nova"), "print(match 9 { 1..3 => 1 });\n").expect("write no_match");
    let out = run_nova(&["run", &dir.path_str("no_match.nova")], None, &[]);
    assert_fuzz_invariant(&out, "range pattern with no matching arm");
    assert_eq!(out.code, Some(1), "expected a runtime error");

    let count = 120 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("rngpat{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x52_4E47_5041_5434, i); // "RNGPAT4"
        let src = r4_gen_range_program(&mut rng);
        let path = dirs[w].file("prog.nova");
        fs::write(&path, &src).expect("write range program");
        let out = run_nova(&["run", &dirs[w].path_str("prog.nova")], None, &[]);
        assert_fuzz_invariant(&out, &format!("range program #{}:\n{}", i, src));
    });
}

// ---------------------------------------------------------------------------
// (v) Net builtins under NOVA_SANDBOX=1: no sockets, clean errors only
// ---------------------------------------------------------------------------

const R4_NET_FNS: &[(&str, usize)] = &[
    ("tcp_connect", 2),
    ("http_get", 1),
    ("dns_lookup", 1),
    ("tcp_send", 2),
    ("tcp_recv", 1),
    ("tcp_close", 1),
    ("local_ip", 0),
];

/// Substrings that only appear if a sandboxed program actually reached the
/// network (name resolution, connect, or an OS socket error).
const R4_NET_LEAK_MARKERS: &[&str] = &[
    "cannot resolve",
    "cannot connect",
    "connection refused",
    "actively refused",
    "timed out",
    "no addresses",
    "network is unreachable",
    "os error",
    "lookup address",
];

fn r4_net_arg(rng: &mut Rng) -> String {
    const ARGS: &[&str] = &[
        "0",
        "1",
        "80",
        "65535",
        "65536",
        "-1",
        "9223372036854775807",
        "0.0",
        "-1.5",
        "1e10",
        "\"\"",
        "\"localhost\"",
        "\"example.com\"",
        "\"invalid.invalid\"",
        "\"http://127.0.0.1:1/\"",
        "\"http://example.com/\"",
        "\"not a url\"",
        "\"\\\\\"",
        "true",
        "false",
        "nil",
        "[]",
        "[1, 2]",
        "{}",
        "{ \"a\": 1 }",
        "1 + 2",
        "-3 * 4",
    ];
    ARGS[rng.below(ARGS.len())].to_string()
}

/// Returns the program and whether it catches the error (caught programs must
/// exit 0 and print the message; uncaught ones must exit 1).
fn r4_gen_net_program(rng: &mut Rng) -> (String, bool) {
    let (name, required) = R4_NET_FNS[rng.below(R4_NET_FNS.len())];
    let argc = if rng.below(10) < 7 {
        required
    } else {
        rng.below(5)
    };
    let args: Vec<String> = (0..argc).map(|_| r4_net_arg(rng)).collect();
    let call = format!("{}({})", name, args.join(", "));
    let caught = rng.below(5) == 0;
    if caught {
        (
            format!(
                "try {{ let r = {}; print(\"ok:\", r); }} catch e {{ print(e); }}\n",
                call
            ),
            true,
        )
    } else {
        (format!("let r = {};\nprint(r);\n", call), false)
    }
}

#[test]
fn net_builtins_blocked_in_sandbox() {
    let dir = TempDir::new("netsbx");

    // Fixed: the documented message for each primary function, and ordinary
    // code keeps running under the same environment.
    let fixed = "try { tcp_connect(\"h\", 1); } catch e { print(e); }\n\
                 try { http_get(\"http://example.com/\"); } catch e { print(e); }\n\
                 try { dns_lookup(\"example.com\"); } catch e { print(e); }\n";
    fs::write(dir.file("fixed.nova"), fixed).expect("write net fixed");
    let out = run_nova(
        &["run", &dir.path_str("fixed.nova")],
        None,
        &[("NOVA_SANDBOX", "1")],
    );
    assert_fuzz_invariant(&out, "fixed net sandbox session");
    assert_eq!(out.code, Some(0), "caught net errors must run cleanly:\n{}", out.stderr);
    for name in ["tcp_connect", "http_get", "dns_lookup"] {
        let needle = format!("{}: net: disabled by NOVA_SANDBOX", name);
        assert!(
            out.stdout.contains(&needle),
            "stdout missing {:?}:\n{}",
            needle,
            out.stdout
        );
    }

    fs::write(dir.file("arith.nova"), "print(1 + 2);\n").expect("write arith");
    let out = run_nova(
        &["run", &dir.path_str("arith.nova")],
        None,
        &[("NOVA_SANDBOX", "1")],
    );
    assert_fuzz_invariant(&out, "arithmetic under NOVA_SANDBOX");
    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    assert_eq!(out.stdout.trim(), "3");

    let count = 60 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("netsbx{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4E45_5453_4244_3404, i); // "NETSBD4"
        let (src, caught) = r4_gen_net_program(&mut rng);
        let path = dirs[w].file("net.nova");
        fs::write(&path, &src).expect("write net program");
        let out = run_nova(
            &["run", &dirs[w].path_str("net.nova")],
            None,
            &[("NOVA_SANDBOX", "1")],
        );
        let ctx = format!("sandboxed net #{}:\n{}", i, src);
        assert_fuzz_invariant(&out, &ctx);
        let all = format!("{}\n{}", out.stdout, out.stderr);
        let low = all.to_lowercase();
        for marker in R4_NET_LEAK_MARKERS {
            assert!(
                !low.contains(&marker.to_lowercase()),
                "{}: network activity marker {:?}:\n{}",
                ctx,
                marker,
                all
            );
        }
        assert!(
            all.contains("NOVA_SANDBOX") || all.contains("expects"),
            "{}: expected a sandbox or arity/type error:\n{}",
            ctx,
            all
        );
        if caught {
            assert_eq!(
                out.code,
                Some(0),
                "{}: caught form must run cleanly\nstderr:\n{}",
                ctx,
                out.stderr
            );
        } else {
            assert_eq!(
                out.code,
                Some(1),
                "{}: uncaught form must exit 1, got {:?}\nstdout:\n{}",
                ctx,
                out.code,
                out.stdout
            );
        }
    });
}

// ---------------------------------------------------------------------------
// (w) Misc builtin argument fuzz: csv/format_float/parse_float/hex_dump/...
// ---------------------------------------------------------------------------

const R4_MISC_FNS: &[(&str, usize)] = &[
    ("csv_parse", 1),
    ("csv_format", 1),
    ("format_float", 2),
    ("parse_float", 1),
    ("hex_dump", 1),
    ("levenshtein", 2),
    ("slugify", 1),
    ("percent", 2),
];

fn r4_misc_arg(rng: &mut Rng) -> String {
    const VALS: &[&str] = &[
        "0",
        "1",
        "-7",
        "42",
        "9223372036854775807",
        "-9223372036854775807",
        "0.0",
        "-0.0",
        "1.5",
        "1e300",
        "-1e-300",
        "3.141592653589793",
        "\"\"",
        "\"a\"",
        "\"a,b\"",
        "\"a,b\\nc,\\\"d\\\"\"",
        "\"x,y\\r\\n1,2\\r\\n\"",
        "\"\\\"q\\\"\"",
        "\"héllo wörld\"",
        "\"  spaced  \"",
        "\"1e999\"",
        "\"nan\"",
        "\"0x10\"",
        "\"\\t\\r\\n\"",
        "\"a\\\\b\"",
        "\"{{}\"",
        "true",
        "false",
        "nil",
        "[]",
        "[1, 2]",
        "[\"a\", \"b\"]",
        "[[1, 2], [3]]",
        "[255, 0, 128]",
        "[256, -1]",
        "{}",
        "{ \"a\": 1 }",
        "{ \"a\": [1, 2] }",
        "fn(x) { return x; }",
        "1 + 2",
        "\"a\" + \"b\"",
    ];
    VALS[rng.below(VALS.len())].to_string()
}

fn r4_gen_misc_program(rng: &mut Rng) -> String {
    let n_calls = 1 + rng.below(5);
    let uncaught = rng.below(4) == 0;
    let mut src = String::new();
    for _ in 0..n_calls {
        let (name, required) = R4_MISC_FNS[rng.below(R4_MISC_FNS.len())];
        let argc = if rng.below(10) < 5 {
            required
        } else {
            rng.below(4)
        };
        let args: Vec<String> = (0..argc).map(|_| r4_misc_arg(rng)).collect();
        let call = format!("{}({})", name, args.join(", "));
        if uncaught {
            src.push_str(&format!("print({});\n", call));
            break; // the first failing call ends the run anyway
        }
        src.push_str(&format!(
            "try {{ print({}); }} catch e {{ print(\"E:\", e); }}\n",
            call
        ));
    }
    src
}

#[test]
fn misc_builtin_argument_fuzz_is_graceful() {
    let dir = TempDir::new("miscb");

    // Pin a few values so a silent semantic regression is caught too.
    let pinned = "print(format_float(1.5, 2));\n\
                  print(parse_float(\" 2.5 \"));\n\
                  print(levenshtein(\"kitten\", \"sitting\"));\n\
                  print(percent(1, 3));\n\
                  print(slugify(\"Héllo, World!\"));\n\
                  print(hex_dump(\"AB\"));\n";
    fs::write(dir.file("pinned.nova"), pinned).expect("write pinned builtins");
    let out = run_nova(&["run", &dir.path_str("pinned.nova")], None, &[]);
    assert_fuzz_invariant(&out, "pinned misc builtins");
    assert_eq!(out.code, Some(0), "stderr:\n{}", out.stderr);
    for needle in ["1.50", "2.5", "3", "33.33%", "héllo-world", "41 42"] {
        assert!(
            out.stdout.contains(needle),
            "stdout missing {:?}:\n{}",
            needle,
            out.stdout
        );
    }

    let count = 80 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("miscb{}", w)))
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4D49_5343_4234_0004, i); // "MISCB404"
        let src = r4_gen_misc_program(&mut rng);
        let path = dirs[w].file("misc.nova");
        fs::write(&path, &src).expect("write misc program");
        let out = run_nova(&["run", &dirs[w].path_str("misc.nova")], None, &[]);
        let ctx = format!("misc builtins #{}:\n{}", i, src);
        assert_fuzz_invariant(&out, &ctx);
        assert_no_rust_crash_text(&out, &ctx);
    });
}

// ---------------------------------------------------------------------------
// (x) REPL junk round 4: namespaced imports, nested destructuring, range patterns
// ---------------------------------------------------------------------------

fn r4_repl_fixed_input(ns_file: &str) -> String {
    format!(
        "import \"tests_nova/imports/mathx.nova\" as m;\n\
         m.add(1, 2);\n\
         import {{ add, sub as minus }} from \"tests_nova/imports/mathx.nova\";\n\
         minus(5, 2);\n\
         let [a, [b, c]] = [1, [2, 3]];\n\
         a + b + c;\n\
         let {{x, y: {{z}}}} = {{ \"x\": 4, \"y\": {{ \"z\": 5 }} }};\n\
         z;\n\
         match 5 {{ 1..3 => \"lo\", 3..=5 => \"mid\", _ => \"hi\" }};\n\
         match 5 {{ 5..1 => \"rev\", _ => \"fallback\" }};\n\
         match 1.5 {{ 1.0..2.0 => \"f\", _ => \"none\" }};\n\
         match \"b\" {{ \"a\"..\"z\" => 1, _ => 0 }};\n\
         match 5 {{ 1.. => 1, _ => 2 }};\n\
         :type match 5 {{ 0..3 => 1, _ => 2 }}\n\
         :ast match 1 {{ 0..=2 => true, _ => false }}\n\
         :doc csv_parse\n\
         :import \"{}\"\n\
         :vars\n\
         :history\n\
         :reset\n\
         :version\n\
         :quit\n",
        ns_file
    )
}

fn r4_gen_repl_session(rng: &mut Rng, ns_file: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let n_lines = 8 + rng.below(13);
    for _ in 0..n_lines {
        let k = rng.below(3);
        let line = match rng.below(19) {
            0 => format!("import \"{}\" as m{};", ns_file, k),
            1 => format!(
                "import {{ add, sub as minus{} }} from \"{}\";",
                k, ns_file
            ),
            2 => String::from("import \"tests_nova/imports/mathx.nova\" as mm;"),
            3 => format!("import \"missing_r4_{}.nova\" as miss;", rng.below(5)),
            4 => format!("let [a{}, [b{}, c{}]] = [1, [2, 3]];", k, k, k),
            5 => String::from("let {x, y: {z}} = { \"x\": 4, \"y\": { \"z\": 5 } };"),
            6 => format!("let [d{}] = 5;", k),
            7 => String::from("match 5 { 1..3 => \"lo\", 3..=5 => \"mid\", _ => \"hi\" };"),
            8 => String::from("match 5 { 5..1 => \"rev\", _ => \"fb\" };"),
            9 => String::from("match 1.5 { 1.0..2.0 => 1, _ => 2 };"),
            10 => String::from("match \"b\" { \"a\"..\"z\" => 1, _ => 0 };"),
            11 => {
                // Junk line; `while` is dropped so a stray `while true { }`
                // can never turn the session into an infinite loop.
                let ntok = 1 + rng.below(5);
                let toks: Vec<&str> = (0..ntok)
                    .map(|_| REPL_JUNK[rng.below(REPL_JUNK.len())])
                    .filter(|t| *t != "while")
                    .collect();
                toks.join(" ")
            }
            12 => format!(
                ":doc {}",
                ["csv_parse", "slugify", "match", "nonsense", "percent", "import"][rng.below(6)]
            ),
            13 => format!(
                ":type {}",
                [
                    "match 1 { 0..2 => 1, _ => 0 }",
                    "let [q, [r]] = [1, [2]]",
                    "1..",
                    "1..2",
                    "[1, [2]]",
                    "{ \"a\": 1 }"
                ][rng.below(6)]
            ),
            14 => String::from(":disasm"),
            15 => format!(":import \"{}\"", ns_file),
            16 => String::from(":vars"),
            17 => String::from(":funcs"),
            _ => String::from(
                [":history", ":version", ":reset", ":builtins text"][rng.below(4)],
            ),
        };
        lines.push(line);
    }
    if rng.below(4) != 0 {
        lines.push(String::from(":quit"));
    }
    lines.join("\n") + "\n"
}

#[test]
fn repl_junk_round4_is_clean() {
    let dir = TempDir::new("repl4");
    let mod_path = dir.file("mod.nova");
    fs::write(
        &mod_path,
        "fn add(a, b) { return a + b; }\nfn sub(a, b) { return a - b; }\nlet tag = \"R4\";\n",
    )
    .expect("write repl4 fixture");
    let mod_s = mod_path.to_string_lossy().replace('\\', "/");

    // Fixed structured session: every new syntax form plus meta commands.
    let input = r4_repl_fixed_input(&mod_s);
    let out = run_nova(&["repl"], Some(input.as_bytes()), &[]);
    assert_repl_clean(&out, &format!("fixed REPL round-4 session:\n{}", input));

    // Random sessions.
    let count = 24 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("repl4{}", w)))
        .collect();
    let fixtures: Vec<String> = dirs
        .iter()
        .map(|d| {
            let p = d.file("mod.nova");
            fs::write(
                &p,
                "fn add(a, b) { return a + b; }\nfn sub(a, b) { return a - b; }\n",
            )
            .expect("write repl4 load fixture");
            p.to_string_lossy().replace('\\', "/")
        })
        .collect();

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x52_4550_4C34_3030, i); // "REPL400"
        let input = r4_gen_repl_session(&mut rng, &fixtures[w]);
        let out = run_nova(&["repl"], Some(input.as_bytes()), &[]);
        assert_repl_clean(&out, &format!("REPL round-4 session #{}:\n{}", i, input));
    });
}

// ---------------------------------------------------------------------------
// (y) `.novac` fuzz of a namespaced-import + destructuring + range-pattern build
// ---------------------------------------------------------------------------

const NOVAC_R4_HELPER_SRC: &str =
    "fn twice(n) { return n * 2; }\nfn shout(s) { return s + \"!\"; }\n";

const NOVAC_R4_SRC: &str = r#"import "r4lib.nova" as yl;
import { shout } from "r4lib.nova";
let [p, [q, r]] = [1, [2, 3]];
let {alpha, beta: {gamma}} = { "alpha": 4, "beta": { "gamma": 5 } };
let n = 6;
let label = match n {
    0..3 => "low",
    3..=7 => "mid",
    9..1 => "rev",
    1.5..8.5 => "float",
    _ => "other",
};
print(yl.twice(p + q), shout(label), r + alpha + gamma);
"#;

#[test]
fn corrupt_new_syntax_bytecode_rejected_cleanly() {
    let dir = TempDir::new("novac_r4");
    fs::write(dir.file("r4lib.nova"), NOVAC_R4_HELPER_SRC).expect("write r4 helper");
    let src_path = dir.file("r4.nova");
    let good_path = dir.file("r4.novac");
    let src_s = src_path.to_string_lossy().into_owned();
    let good_s = good_path.to_string_lossy().into_owned();

    fs::write(&src_path, NOVAC_R4_SRC).expect("write r4 source");
    let b = run_nova(&["build", &src_s, "-o", &good_s], None, &[]);
    b.assert_no_panic("build r4 program");
    assert_eq!(b.code, Some(0), "build failed:\n{}", b.stderr);
    assert!(
        b.stdout.contains("built "),
        "unexpected build output: {}",
        b.stdout
    );

    let good = fs::read(&good_path).expect("read good novac");
    assert!(good.len() > 40, "novac unexpectedly small: {}", good.len());
    assert_eq!(&good[..4], b"NOVB");

    let ok = run_nova(&["run", &good_s], None, &[]);
    ok.assert_no_panic("good r4 run");
    assert_eq!(ok.code, Some(0), "good novac failed:\n{}", ok.stderr);
    assert!(
        ok.stdout.contains("6 mid! 12"),
        "unexpected output from r4 program:\n{}",
        ok.stdout
    );

    let count = 100 * fuzz_mult();
    let workers = worker_count();
    let dirs: Vec<TempDir> = (0..workers)
        .map(|w| TempDir::new(&format!("novacr4{}", w)))
        .collect();
    let header_len = 10.min(good.len());
    let good_ref = &good;

    run_cases(count, workers, |i, w| {
        let mut rng = seeded(0x4E4F_5641_4352_3404, i); // "NOVACR44"
        let mut bytes = good_ref.clone();
        let desc = match rng.below(3) {
            0 => {
                // header bit: magic / version / CRC-32 field
                let off = rng.below(header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("header flip at {} bit {}", off, bit)
            }
            1 => {
                // payload bit: covered by the CRC-32, so always a mismatch
                let off = header_len + rng.below(bytes.len() - header_len);
                let bit = rng.below(8);
                bytes[off] ^= 1u8 << bit;
                format!("payload flip at {} bit {}", off, bit)
            }
            _ => {
                let cut = rng.below(bytes.len());
                bytes.truncate(cut);
                format!("truncate at {}", cut)
            }
        };
        let cmd = if i % 2 == 0 { "run" } else { "disasm" };
        let path_s = dirs[w].path_str("bad.novac");
        assert_novac_rejected_invariant(&bytes, &path_s, cmd, &format!("#{} {}", i, desc));
    });
}
