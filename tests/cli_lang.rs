//! Black-box CLI integration tests for the `nova` binary.
//!
//! Every test spawns the real executable (`env!("CARGO_BIN_EXE_nova")`) and
//! inspects stdout / stderr / exit code. Temporary files live in unique
//! directories under `std::env::temp_dir()` and are removed when the test ends.

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const EXE: &str = env!("CARGO_BIN_EXE_nova");
const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

// ---------------------------------------------------------------------------
// Helpers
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
            "nova_cli_lang_{}_{}_{}_{}",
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
    fn write(&self, name: &str, content: &str) -> String {
        let p = self.file(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&p, content).expect("write temp file");
        p.to_string_lossy().into_owned()
    }
    fn s(&self, name: &str) -> String {
        self.file(name).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn nova_in(cwd: Option<&Path>, args: &[&str], envs: &[(&str, &str)], stdin: Option<&str>) -> Out {
    let mut cmd = Command::new(EXE);
    cmd.args(args);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    if stdin.is_some() {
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
        .unwrap_or_else(|e| panic!("spawn nova {:?}: {}", args, e));
    if let Some(input) = stdin {
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(input.as_bytes());
        }
    }
    let out = child.wait_with_output().expect("wait for nova");
    Out {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn nova(args: &[&str]) -> Out {
    nova_in(None, args, &[], None)
}

fn run_src(dir: &TempDir, name: &str, src: &str) -> Out {
    let path = dir.write(name, src);
    nova(&["run", &path])
}

fn manifest_path(rel: &str) -> PathBuf {
    Path::new(MANIFEST).join(rel)
}

// ---------------------------------------------------------------------------
// version / help / no args
// ---------------------------------------------------------------------------

#[test]
fn version_matches_cargo_package_version() {
    let expected = format!("nova {}", env!("CARGO_PKG_VERSION"));
    for flag in ["version", "--version", "-V"] {
        let out = nova(&[flag]);
        assert_eq!(out.code, 0, "{}: stderr: {}", flag, out.stderr);
        assert_eq!(
            out.stdout.trim(),
            expected,
            "`nova {}` must print the crate version",
            flag
        );
        assert_eq!(out.stderr, "");
    }
}

#[test]
fn help_exits_zero_and_prints_usage() {
    for flag in ["help", "--help", "-h"] {
        let out = nova(&[flag]);
        assert_eq!(out.code, 0, "{} must exit 0", flag);
        assert!(out.stdout.contains("USAGE:"), "{} stdout:\n{}", flag, out.stdout);
        assert!(
            out.stdout.contains("nova run"),
            "{} stdout:\n{}",
            flag,
            out.stdout
        );
    }
}

#[test]
fn no_args_exits_one_with_usage() {
    let out = nova(&[]);
    assert_eq!(out.code, 1, "no arguments must exit 1");
    assert!(out.stdout.contains("USAGE:"), "stdout:\n{}", out.stdout);
}

// ---------------------------------------------------------------------------
// run / errors / shorthand
// ---------------------------------------------------------------------------

#[test]
fn missing_file_errors_cleanly() {
    let dir = TempDir::new("missing");
    let path = dir.s("does_not_exist.nova");
    let out = nova(&["run", &path]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("error:"), "stderr:\n{}", out.stderr);
    assert!(
        out.stderr.contains("cannot read"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("does_not_exist.nova"),
        "stderr:\n{}",
        out.stderr
    );
}

#[test]
fn run_subcommand_and_shorthand_agree() {
    let dir = TempDir::new("run");
    let path = dir.write("hello.nova", "print(\"hi\");\nprint(1 + 2);\n");
    let a = nova(&["run", &path]);
    let b = nova(&[&path]);
    assert_eq!(a.code, 0, "stderr: {}", a.stderr);
    assert_eq!(a.stdout, "hi\n3\n");
    assert_eq!(b.code, 0, "stderr: {}", b.stderr);
    assert_eq!(a.stdout, b.stdout, "shorthand must match `nova run`");
}

#[test]
fn run_missing_operand_prints_usage() {
    let out = nova(&["run"]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("usage: nova run"), "stderr:\n{}", out.stderr);
}

#[test]
fn parse_error_reports_line_and_exits_one() {
    let dir = TempDir::new("parse");
    let out = run_src(&dir, "bad.nova", "let x = 5;\nlet y = ;\n");
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("error: line 2"), "stderr:\n{}", out.stderr);
}

#[test]
fn runtime_division_by_zero_message() {
    let dir = TempDir::new("divzero");
    let out = run_src(&dir, "div.nova", "print(1 / 0);\n");
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("runtime error"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("division by zero"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(out.stderr.contains("at line 1"), "stderr:\n{}", out.stderr);
}

#[test]
fn undefined_variable_message() {
    let dir = TempDir::new("undef");
    let out = run_src(&dir, "undef.nova", "print(nope);\n");
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("undefined variable 'nope'"),
        "stderr:\n{}",
        out.stderr
    );
}

// ---------------------------------------------------------------------------
// check / disasm
// ---------------------------------------------------------------------------

#[test]
fn check_reports_chunk_function_instruction_counts() {
    let dir = TempDir::new("check");
    let main_only = dir.write("a.nova", "let a = 1;\nprint(a);\n");
    let out = nova(&["check", &main_only]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(
        out.stdout.starts_with("ok: 1 chunk(s), 0 function(s), "),
        "stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.trim().ends_with("instruction(s)"),
        "stdout:\n{}",
        out.stdout
    );

    let with_fn = dir.write("b.nova", "fn f(x) { return x * 2; }\nprint(f(21));\n");
    let out2 = nova(&["check", &with_fn]);
    assert_eq!(out2.code, 0, "stderr: {}", out2.stderr);
    assert!(
        out2.stdout.starts_with("ok: 2 chunk(s), 1 function(s), "),
        "stdout:\n{}",
        out2.stdout
    );
}

#[test]
fn check_missing_operand_prints_usage() {
    let out = nova(&["check"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("usage: nova check"),
        "stderr:\n{}",
        out.stderr
    );
}

#[test]
fn disasm_contains_getglobal_and_chunks() {
    let dir = TempDir::new("disasm");
    let path = dir.write("p.nova", "let a = 1;\nprint(a);\n");
    let out = nova(&["disasm", &path]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("chunk 0 '<main>'"),
        "stdout:\n{}",
        out.stdout
    );
    assert!(out.stdout.contains("GetGlobal("), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("Const("), "stdout:\n{}", out.stdout);
}

// ---------------------------------------------------------------------------
// build / .novac
// ---------------------------------------------------------------------------

#[test]
fn build_with_output_flag_then_run_and_disasm() {
    let dir = TempDir::new("build");
    let src = dir.write("prog.nova", "let a = 6 * 7;\nprint(\"answer\", a);\n");
    let custom = dir.s("custom_name.novac");

    let b = nova(&["build", &src, "-o", &custom]);
    assert_eq!(b.code, 0, "stderr: {}", b.stderr);
    assert!(b.stdout.contains("built "), "stdout:\n{}", b.stdout);
    assert!(b.stdout.contains("custom_name.novac"), "stdout:\n{}", b.stdout);

    let bytes = fs::read(&custom).expect("built novac must exist");
    assert!(bytes.len() > 8);
    assert_eq!(&bytes[..4], b"NOVB", "bytecode magic");

    let from_src = nova(&["run", &src]);
    let from_bc = nova(&["run", &custom]);
    assert_eq!(from_bc.code, 0, "stderr: {}", from_bc.stderr);
    assert_eq!(from_bc.stdout, from_src.stdout);
    assert_eq!(from_bc.stdout.trim(), "answer 42");

    let d = nova(&["disasm", &custom]);
    assert_eq!(d.code, 0, "stderr: {}", d.stderr);
    assert!(d.stdout.contains("GetGlobal("), "stdout:\n{}", d.stdout);
}

#[test]
fn build_default_output_path_next_to_source() {
    let dir = TempDir::new("builddef");
    let src = dir.write("hello.nova", "print(\"default out\");\n");
    let expected_out = dir.s("hello.novac");
    let _ = fs::remove_file(&expected_out);

    let b = nova(&["build", &src]);
    assert_eq!(b.code, 0, "stderr: {}", b.stderr);
    assert!(b.stdout.contains("built "), "stdout:\n{}", b.stdout);
    assert!(
        Path::new(&expected_out).is_file(),
        "default output {} must exist",
        expected_out
    );
    let r = nova(&["run", &expected_out]);
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    assert_eq!(r.stdout.trim(), "default out");
}

#[test]
fn build_parse_error_exits_one() {
    let dir = TempDir::new("builderr");
    let src = dir.write("bad.nova", "let x = ;\n");
    let b = nova(&["build", &src]);
    assert_eq!(b.code, 1);
    assert!(b.stderr.contains("error: line 1"), "stderr:\n{}", b.stderr);
}

// ---------------------------------------------------------------------------
// optimizer differential
// ---------------------------------------------------------------------------

#[test]
fn no_opt_parity_on_examples() {
    for rel in ["examples/fib.nova", "examples/quicksort.nova", "examples/primes.nova"] {
        let p = manifest_path(rel);
        let ps = p.to_string_lossy().into_owned();
        let opt = nova_in(None, &["run", &ps], &[("NOVA_NO_OPT", "0")], None);
        let no_opt = nova_in(None, &["run", &ps], &[("NOVA_NO_OPT", "1")], None);
        assert_eq!(opt.code, 0, "{} optimized run failed: {}", rel, opt.stderr);
        assert_eq!(no_opt.code, 0, "{} NO_OPT run failed: {}", rel, no_opt.stderr);
        assert_eq!(opt.stdout, no_opt.stdout, "{}: stdout differs", rel);
        assert_eq!(opt.stderr, no_opt.stderr, "{}: stderr differs", rel);
        assert_eq!(opt.code, no_opt.code, "{}: exit differs", rel);
    }
}

// ---------------------------------------------------------------------------
// fmt
// ---------------------------------------------------------------------------

const UNFORMATTED: &str = "let x=1+2;\nprint( x );\nfn f(a,b){return a+b;}\n";

#[test]
fn fmt_prints_canonical_source_and_is_idempotent() {
    let dir = TempDir::new("fmt");
    let path = dir.write("messy.nova", UNFORMATTED);
    let out = nova(&["fmt", &path]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(out.stdout.contains("let x = 1 + 2;"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("print(x);"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("fn f(a, b) {"), "stdout:\n{}", out.stdout);
    assert!(
        out.stdout.contains("    return a + b;"),
        "stdout:\n{}",
        out.stdout
    );
    assert_ne!(out.stdout, UNFORMATTED);

    // Running the formatter on its own output must be a fixed point.
    let formatted_path = dir.write("formatted.nova", &out.stdout);
    let again = nova(&["fmt", &formatted_path]);
    assert_eq!(again.code, 0, "stderr: {}", again.stderr);
    assert_eq!(again.stdout, out.stdout, "fmt must be idempotent");
}

#[test]
fn fmt_check_exit_codes() {
    let dir = TempDir::new("fmtcheck");
    let messy = dir.write("messy.nova", UNFORMATTED);
    let bad = nova(&["fmt", "--check", &messy]);
    assert_eq!(bad.code, 1, "unformatted file must make --check exit 1");
    assert!(
        bad.stderr.contains("not formatted"),
        "stderr:\n{}",
        bad.stderr
    );

    let formatted_src = "let x = 1 + 2;\nprint(x);\n";
    let good_file = dir.write("good.nova", formatted_src);
    let good = nova(&["fmt", "--check", &good_file]);
    assert_eq!(
        good.code,
        0,
        "formatted file must exit 0; stderr: {}",
        good.stderr
    );
    assert_eq!(good.stdout, "", "--check must not print the source");
}

#[test]
fn fmt_parse_error_exits_one() {
    let dir = TempDir::new("fmterr");
    let path = dir.write("bad.nova", "let x = ;\n");
    let out = nova(&["fmt", &path]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("error: line 1"), "stderr:\n{}", out.stderr);
}

// ---------------------------------------------------------------------------
// test runner
// ---------------------------------------------------------------------------

#[test]
fn test_runner_fixtures_summary() {
    let out = nova_in(
        Some(Path::new(MANIFEST)),
        &["test", "tests/testrunner_fixtures"],
        &[],
        None,
    );
    assert_eq!(out.code, 1, "fixtures contain 2 failing tests");
    assert!(
        out.stdout.contains("3 passed, 2 failed, 5 total"),
        "stdout:\n{}",
        out.stdout
    );
    assert!(out.stdout.contains("PASS pass_basic_test.nova"));
    assert!(out.stdout.contains("FAIL fail_parse_test.nova"));
    assert!(out.stdout.contains("PASS nested/extra_test.nova"));
}

#[test]
fn test_runner_single_file() {
    let out = nova_in(
        Some(Path::new(MANIFEST)),
        &["test", "tests/testrunner_fixtures/pass_fn_test.nova"],
        &[],
        None,
    );
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("1 passed, 0 failed"),
        "stdout:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("pass_basic_test"),
        "single-file run must not discover sibling tests"
    );
}

#[test]
fn test_runner_json_report() {
    let out = nova_in(
        Some(Path::new(MANIFEST)),
        &["test", "tests/testrunner_fixtures", "--json"],
        &[],
        None,
    );
    assert_eq!(out.code, 1);
    let compact: String = out.stdout.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.starts_with('{'), "stdout:\n{}", out.stdout);
    assert!(compact.ends_with('}'), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"passed\":3"), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"failed\":2"), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"total\":5"), "stdout:\n{}", out.stdout);
    assert!(
        compact.contains("\"file\":\"nested/extra_test.nova\""),
        "stdout:\n{}",
        out.stdout
    );
}

#[test]
fn test_runner_missing_target_errors() {
    let out = nova(&["test", "no_such_target_dir_zzz"]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("error:"), "stderr:\n{}", out.stderr);
    assert!(out.stderr.contains("does not exist"), "stderr:\n{}", out.stderr);
}

// ---------------------------------------------------------------------------
// doc / gen-guide
// ---------------------------------------------------------------------------

#[test]
fn doc_json_catalog_is_well_formed() {
    let out = nova(&["doc", "--json"]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stderr, "");
    let parsed = JsonReader::parse(&out.stdout);
    let entries = parsed.as_arr();
    assert!(
        entries.len() >= 135,
        "catalog shrank: {} entries (expected at least 135)",
        entries.len()
    );

    let mut names: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut categories: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (i, entry) in entries.iter().enumerate() {
        let obj = entry.as_obj();
        assert!(
            obj.len() >= 4,
            "entry {} must carry name/signature/description/category, got {:?}",
            i,
            obj
        );
        for key in ["name", "signature", "description", "category"] {
            let value = entry.get(key).unwrap_or_else(|| {
                panic!("entry {} is missing '{}': {:?}", i, key, obj)
            });
            let text = value.as_str();
            assert!(!text.is_empty(), "entry {} has an empty '{}'", i, key);
            assert!(
                !text.contains('\n'),
                "entry {} field '{}' is not single-line: {:?}",
                i,
                key,
                text
            );
        }
        let name = entry.get("name").unwrap().as_str();
        assert!(
            names.insert(name),
            "duplicate builtin name '{}' at entry {}",
            name,
            i
        );
        categories.insert(entry.get("category").unwrap().as_str());
    }
    for expected in [
        "split", "pow", "map", "json_parse", "sha256", "format", "path_join", "time_format",
    ] {
        assert!(names.contains(expected), "catalog missing '{}'", expected);
    }
    assert!(
        categories.contains("string"),
        "catalog missing the 'string' category"
    );
}

#[test]
fn doc_markdown_and_gen_guide() {
    let doc = nova(&["doc"]);
    assert_eq!(doc.code, 0, "stderr: {}", doc.stderr);
    assert!(doc.stdout.contains("len"), "doc markdown must mention len");
    assert!(doc.stdout.contains("split"), "doc markdown must mention split");
    assert!(
        doc.stdout.len() > 1000,
        "doc markdown unexpectedly short: {} bytes",
        doc.stdout.len()
    );

    let guide = nova(&["gen-guide"]);
    assert_eq!(guide.code, 0, "stderr: {}", guide.stderr);
    assert!(!guide.stdout.trim().is_empty(), "gen-guide output is empty");
    assert_eq!(guide.stdout, doc.stdout, "gen-guide and `doc` must agree");
}

// ---------------------------------------------------------------------------
// REPL (non-TTY pipe)
// ---------------------------------------------------------------------------

#[test]
fn repl_pipe_evaluates_and_omits_prompt() {
    let out = nova_in(None, &["repl"], &[], Some("1 + 2\n:quit\n"));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(
        out.stdout.lines().any(|l| l.trim() == "3"),
        "stdout:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("nova> "),
        "non-TTY REPL must not print the prompt; stdout:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("  ...> "),
        "non-TTY REPL must not print the continuation prompt"
    );
}

#[test]
fn repl_pipe_persists_globals_and_handles_meta_commands() {
    let script = "let a = 40;\na + 2\n:vars\n:type a\n:doc len\n:quit\n";
    let out = nova_in(None, &["repl"], &[], Some(script));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(out.stdout.lines().any(|l| l.trim() == "42"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("a = 40"), ":vars must list a; stdout:\n{}", out.stdout);
    assert!(out.stdout.lines().any(|l| l.trim() == "int"), ":type a -> int");
    assert!(out.stdout.contains("len("), ":doc len must show the signature");
    assert!(!out.stdout.contains("nova> "), "no prompt in piped output");
}

// ---------------------------------------------------------------------------
// REPL meta commands: :complete / :doc / :builtins
// ---------------------------------------------------------------------------

#[test]
fn repl_meta_complete_doc_builtins() {
    let script = ":complete\n:complete le\n:complete :\n:doc len\n:doc split\n:doc no_such_thing_zzz\n:builtins\n:builtins json\n:quit\n";
    let out = nova_in(None, &["repl"], &[], Some(script));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);

    // Piped output is never colored: no ANSI escape sequences anywhere.
    assert!(
        !out.stdout.contains('\u{1b}'),
        "stdout contains ANSI escapes:\n{:?}",
        out.stdout
    );
    assert!(
        !out.stderr.contains('\u{1b}'),
        "stderr contains ANSI escapes:\n{:?}",
        out.stderr
    );

    // :complete (no prefix) prints a count header.
    assert!(
        out.stdout.contains("completion candidates"),
        "stdout:\n{}",
        out.stdout
    );
    // :complete le -> `len` (builtin) and `let` (keyword), one per line with kind.
    assert!(
        out.stdout
            .lines()
            .any(|l| l.trim_start().starts_with("len") && l.contains("builtin")),
        "stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout
            .lines()
            .any(|l| l.trim_start().starts_with("let") && l.contains("keyword")),
        "stdout:\n{}",
        out.stdout
    );
    // :complete : -> meta commands only, tagged `command`.
    assert!(
        out.stdout
            .lines()
            .any(|l| l.contains(":doc") && l.contains("command")),
        "stdout:\n{}",
        out.stdout
    );

    // :doc for a native builtin, a stdlib builtin, and an unknown name.
    assert!(out.stdout.contains("len(x)"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("split("), "stdout:\n{}", out.stdout);
    assert!(
        out.stdout.contains("no docs for 'no_such_thing_zzz'"),
        "stdout:\n{}",
        out.stdout
    );

    // :builtins prints "<count> builtin(s)" then the names; the count grows
    // as builtins are added, so only a lower bound is asserted.
    let lines: Vec<&str> = out.stdout.lines().collect();
    let first_count = lines
        .iter()
        .find(|l| l.trim_end().ends_with("builtin(s)"))
        .expect("a builtin count line");
    let count: usize = first_count
        .split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("bad builtin count line: {:?}", first_count));
    assert!(count >= 135, "expected at least 135 builtins, got {}", count);

    // :builtins json filters by substring: every listed name contains "json".
    let last_count = lines
        .iter()
        .rposition(|l| l.trim_end().ends_with("builtin(s)"))
        .expect("the filtered builtin count line");
    let json_list = lines[last_count + 1..].join(" ");
    assert!(
        json_list.contains("json_parse"),
        "filtered list:\n{}",
        json_list
    );
    assert!(
        !json_list.contains("pad_center"),
        "json filter leaked non-json builtins:\n{}",
        json_list
    );
    assert!(
        json_list
            .split_whitespace()
            .all(|n| n.to_ascii_lowercase().contains("json")),
        "every filtered name must contain 'json':\n{}",
        json_list
    );
}

// ---------------------------------------------------------------------------
// language features end-to-end through `nova run`
// ---------------------------------------------------------------------------

#[test]
fn run_struct_program_end_to_end() {
    let dir = TempDir::new("struct");
    let src = "\
struct Point { x, y };
struct Config { host = \"localhost\", port = 8080, name };
struct Span { start = 0, end = start + 1 };

let p = Point(3, 4);
print(p.x, p.y);
p.x = 10;
p.y += 1;
print(p.x, p.y);
print(p[\"x\"] == p.x);

let c = Config(nil, nil, \"svc\");
print(c.host, c.port, c.name);
let d = Config(\"example.com\", 443, \"web\");
print(d.host, d.port, d.name);

let s = Span(5, nil);
print(s.start, s.end);

let pts = [Point(1, 2), Point(3, 4)];
pts[0].y = 9;
print(pts[0].y, pts[1].x);
";
    let out = run_src(&dir, "structs.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(
        out.stdout,
        "3 4\n10 5\ntrue\nlocalhost 8080 svc\nexample.com 443 web\n5 6\n9 3\n"
    );
}

#[test]
fn run_import_multi_file_project() {
    let dir = TempDir::new("import");
    dir.write(
        "lib/deep.nova",
        "let factor = 3;\nfn dbl(x) { return x * 2; }\nfn scaled() { return factor * 10; }\n",
    );
    dir.write(
        "lib/math.nova",
        "import \"deep.nova\";\nfn tri(x) { return dbl(x) + 1; }\n",
    );
    let main = dir.write(
        "main.nova",
        "import \"lib/math.nova\";\nimport \"lib/math.nova\";\nprint(tri(3));\nfactor = factor + 1;\nprint(scaled());\n",
    );
    let out = nova(&["run", &main]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(
        out.stdout, "7\n40\n",
        "double import must be a no-op and imported globals must be shared storage"
    );
}

#[test]
fn run_import_missing_file_errors() {
    let dir = TempDir::new("importerr");
    let main = dir.write("main.nova", "import \"nope.nova\";\nprint(1);\n");
    let out = nova(&["run", &main]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("error:"), "stderr:\n{}", out.stderr);
    assert!(
        out.stderr.contains("cannot import 'nope.nova'"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(out.stderr.contains("line 1"), "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.is_empty(),
        "must not run past a failed import; stdout:\n{}",
        out.stdout
    );
}

#[test]
fn run_match_expression_end_to_end() {
    let dir = TempDir::new("match");
    let src = "\
fn classify(n) {
    return match n {
        0 => \"zero\",
        1 | 2 | 3 => \"small\",
        _ if n < 0 => \"negative\",
        _ => \"big\",
    };
}
assert(classify(0) == \"zero\");
assert(classify(2) == \"small\");
assert(classify(-5) == \"negative\");
assert(classify(100) == \"big\");
assert(match [1, 2] { _ => \"array\" } == \"array\");
struct Pt { x, y };
let p = Pt(3, 4);
assert(match p.x { 3 => \"three\", _ => \"other\" } == \"three\");
assert(match 1 { 1 => match 10 { 10 => \"one-ten\", _ => \"x\" }, _ => \"y\" } == \"one-ten\");
assert(match true { true => \"yes\", false => \"no\" } == \"yes\");
print(\"match ok\");
";
    let out = run_src(&dir, "m.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "match ok\n");
}

#[test]
fn run_try_catch_end_to_end() {
    let dir = TempDir::new("trycatch");
    let src = "\
fn risky(n) {
    if n < 0 { throw \"negative input\"; }
    return n * 2;
}
let ok = 0;
try { ok = risky(4); } catch e { ok = -1; }
assert(ok == 8);
let msg = \"\";
try { risky(-1); } catch e { msg = e; }
assert(msg == \"negative input\");

fn parse_port(raw) {
    try {
        let p = int(raw);
        if p < 1 || p > 65535 { throw f\"port out of range: {p}\"; }
        return p;
    } catch e {
        throw f\"parse_port({str(raw)}): {e}\";
    }
}
let outer = \"\";
try { parse_port(\"99999\"); } catch e { outer = e; }
assert(outer == \"parse_port(99999): port out of range: 99999\");

let retried = 0;
for attempt in range(0, 3) {
    try {
        retried = retried + 1;
        if attempt < 2 { throw \"again\"; }
    } catch e {
    }
}
assert(retried == 3);
print(\"try ok\");
";
    let out = run_src(&dir, "t.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "try ok\n");
}

#[test]
fn run_closures_and_hofs_end_to_end() {
    let dir = TempDir::new("closures");
    let src = "\
fn make_counter() {
    let n = 0;
    return fn() { n += 1; return n; };
}
let c = make_counter();
let c2 = make_counter();
assert(c() == 1);
assert(c() == 1, \"closures are not stateful: each call starts from the captured snapshot\");
assert(c2() == 1);

// Two closures over the same cell do share it.
fn pair() {
    let a = [];
    let f = fn() { push(a, 1); };
    let g = fn() { push(a, 2); };
    f();
    g();
    return a;
}
assert(pair() == [1, 2], \"closures over the same cell share it\");

let nums = [3, 1, 4, 1, 5, 9, 2, 6];
assert(map(nums, fn(x) { x * x; }) == [9, 1, 16, 1, 25, 81, 4, 36]);
assert(filter(nums, fn(x) { x % 2 == 0; }) == [4, 2, 6]);
assert(reduce(nums, fn(a, b) { a + b; }) == 31);

fn compose(f, g) {
    return fn(x) { f(g(x)); };
}
let inc_then_double = compose(fn(x) { x * 2; }, fn(x) { x + 1; });
assert(inc_then_double(5) == 12);
print(\"closures ok\");
";
    let out = run_src(&dir, "c.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "closures ok\n");
}

// ---------------------------------------------------------------------------
// builtins end-to-end: fmtx / path / time
// ---------------------------------------------------------------------------

#[test]
fn run_fmtx_builtins() {
    let dir = TempDir::new("fmtx");
    let src = "\
assert(format(\"{} + {} = {}\", 1, 2, 3) == \"1 + 2 = 3\");
assert(format(\"{{}}\") == \"{}\");
assert(format(\"{}!\", \"hi\") == \"hi!\");
assert(pad_center(\"hi\", 6, \"-\") == \"--hi--\");
assert(pad_center(\"hi\", 2, \"-\") == \"hi\", \"no padding when already wide enough\");
assert(pad_center(\"日本\", 4, \".\") == \".日本.\");
assert(commafy(1234567) == \"1,234,567\");
assert(commafy(-1000) == \"-1,000\");
assert(commafy(1234.5) == \"1,234.5\");
print(\"fmtx ok\");
";
    let out = run_src(&dir, "f.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "fmtx ok\n");
}

#[test]
fn run_path_builtins_platform_independent() {
    let dir = TempDir::new("path");
    let src = "\
// Only assertions that hold on every platform (no separator is hardcoded).
assert(path_join(\"\", \"b\") == \"b\");
assert(path_join(\"a\", \"\") == \"a\");
assert(path_join(\"\", \"\") == \"\");
let j = path_join(\"a\", \"b\");
assert(len(j) == 3, \"a<sep>b\");
assert(basename(j) == \"b\");
assert(dirname(j) == \"a\");
assert(basename(\"a/b/c.txt\") == \"c.txt\", \"forward slashes are accepted everywhere\");
assert(basename(\"a/b/\") == \"b\", \"trailing separators are ignored\");
assert(basename(\"\") == \"\");
assert(dirname(\"a/b/c.txt\") == path_join(\"a\", \"b\") || dirname(\"a/b/c.txt\") == \"a/b\");
print(\"path ok\");
";
    let out = run_src(&dir, "p.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "path ok\n");
}

#[test]
fn run_time_calendar_builtins() {
    let dir = TempDir::new("timecal");
    let src = "\
assert(is_leap(2024));
assert(is_leap(2000));
assert(!is_leap(1900));
assert(!is_leap(2023));
assert(days_in_month(2024, 2) == 29);
assert(days_in_month(2023, 2) == 28);
assert(days_in_month(1900, 2) == 28);
assert(days_in_month(2024, 4) == 30);
assert(days_in_month(2024, 12) == 31);
print(\"time cal ok\");
";
    let out = run_src(&dir, "t.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "time cal ok\n");

    // Out-of-range month is a runtime error with a specific message.
    let bad = run_src(&dir, "bad.nova", "print(days_in_month(2024, 13));\n");
    assert_eq!(bad.code, 1);
    assert!(
        bad.stderr.contains("month must be 1..12, got 13"),
        "stderr:\n{}",
        bad.stderr
    );
}

#[test]
fn run_time_format_fixed_timestamps() {
    let dir = TempDir::new("timefmt");
    let src = "\
assert(time_format(0, \"%Y-%m-%d %H:%M:%S\") == \"1970-01-01 00:00:00\");
assert(time_format(1234567890, \"%Y-%m-%d %H:%M:%S\") == \"2009-02-13 23:31:30\");
assert(time_format(86400, \"%Y-%m-%d\") == \"1970-01-02\");
assert(time_format(0, \"%j %w %%\") == \"001 4 %\");
assert(time_format(-1, \"%Y-%m-%d %H:%M:%S\") == \"1969-12-31 23:59:59\");
print(\"time fmt ok\");
";
    let out = run_src(&dir, "t.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "time fmt ok\n");
}

#[test]
fn run_now_ms_is_sane_but_not_exact() {
    let dir = TempDir::new("nowms");
    // Never assert the exact clock value: only type and wide bounds.
    let src = "\
let t = now_ms();
assert(type(t) == \"int\");
assert(t > 1577836800000, \"now_ms must be after 2020-01-01\");
assert(t < 4102444800000, \"now_ms must be before 2100-01-01\");
print(\"now_ms ok\");
";
    let out = run_src(&dir, "n.nova", src);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "now_ms ok\n");
}

// ---------------------------------------------------------------------------
// bench
// ---------------------------------------------------------------------------

/// Temp project with one trivial bench file under `bench/`.
fn bench_project(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    dir.write(
        "bench/tiny.nova",
        "let total = 0;\nfor i in range(0, 50) { total += i; }\nassert(total == 1225);\n",
    );
    dir
}

#[test]
fn bench_smoke_text() {
    let dir = bench_project("benchtext");
    let out = nova_in(Some(&dir.path), &["bench", "--runs", "1"], &[], None);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(out.stdout.contains("tiny"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("median="), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("min="), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("runs=1"), "stdout:\n{}", out.stdout);
    assert!(
        out.stdout.contains("bench: 1 file, all ok"),
        "stdout:\n{}",
        out.stdout
    );
}

#[test]
fn bench_smoke_json() {
    let dir = bench_project("benchjson");
    let out = nova_in(
        Some(&dir.path),
        &["bench", "--runs", "1", "--json"],
        &[],
        None,
    );
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    let compact: String = out.stdout.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.starts_with('{'), "stdout:\n{}", out.stdout);
    assert!(compact.ends_with('}'), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"total\":1"), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"failed\":0"), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"name\":\"tiny\""), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"ok\":true"), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"median_ms\":"), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"runs\":["), "stdout:\n{}", out.stdout);
    assert!(compact.contains("\"error\":null"), "stdout:\n{}", out.stdout);
}

#[test]
fn bench_pattern_filter() {
    let dir = bench_project("benchpat");
    let hit = nova_in(Some(&dir.path), &["bench", "tiny", "--runs", "1"], &[], None);
    assert_eq!(hit.code, 0, "stderr: {}", hit.stderr);
    assert!(hit.stdout.contains("tiny"), "stdout:\n{}", hit.stdout);

    let miss = nova_in(Some(&dir.path), &["bench", "zzz", "--runs", "1"], &[], None);
    assert_eq!(miss.code, 1, "no matching bench must exit 1");
    assert!(
        miss.stderr.contains("no bench files matching 'zzz'"),
        "stderr:\n{}",
        miss.stderr
    );
}

// ---------------------------------------------------------------------------
// test runner: --list / --filter
// ---------------------------------------------------------------------------

/// Temp test project: alpha/beta at the root, gamma nested, plus a helper
/// that must never be discovered.
fn test_project(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    dir.write("alpha_test.nova", "assert(1 + 1 == 2);\n");
    dir.write("beta_test.nova", "assert(2 + 2 == 4);\n");
    dir.write("nested/gamma_test.nova", "assert(3 + 3 == 6);\n");
    dir.write("helper.nova", "fn unused() { return 1; }\n");
    dir
}

#[test]
fn test_list_discovers_recursively() {
    let dir = test_project("testlist");
    let arg = format!("{} --list", dir.path.to_string_lossy());
    let out = nova(&["test", &arg]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(out.stdout.contains("alpha_test.nova"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("beta_test.nova"), "stdout:\n{}", out.stdout);
    assert!(
        out.stdout.contains("nested/gamma_test.nova"),
        "--list must show nested tests with forward slashes; stdout:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("helper.nova"),
        "only *_test.nova files are discovered; stdout:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("PASS"),
        "--list must not run anything; stdout:\n{}",
        out.stdout
    );

    let json_arg = format!("{} --list --json", dir.path.to_string_lossy());
    let json = nova(&["test", &json_arg]);
    assert_eq!(json.code, 0, "stderr: {}", json.stderr);
    let compact: String = json.stdout.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.contains("\"total\":3"), "stdout:\n{}", json.stdout);
    assert!(
        compact.contains("\"nested/gamma_test.nova\""),
        "stdout:\n{}",
        json.stdout
    );
}

#[test]
fn test_filter_runs_only_matching() {
    let dir = test_project("testfilter");
    let arg = format!("{} --filter alpha", dir.path.to_string_lossy());
    let out = nova(&["test", &arg]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(out.stdout.contains("PASS alpha_test.nova"), "stdout:\n{}", out.stdout);
    assert!(!out.stdout.contains("beta_test"), "stdout:\n{}", out.stdout);
    assert!(!out.stdout.contains("gamma_test"), "stdout:\n{}", out.stdout);
    assert!(
        out.stdout.contains("1 passed, 0 failed, 1 total"),
        "stdout:\n{}",
        out.stdout
    );

    // The whole project runs green without a filter too.
    let all_arg = dir.path.to_string_lossy().into_owned();
    let all = nova(&["test", &all_arg]);
    assert_eq!(all.code, 0, "stderr: {}", all.stderr);
    assert!(
        all.stdout.contains("3 passed, 0 failed, 3 total"),
        "stdout:\n{}",
        all.stdout
    );
}

#[test]
fn test_filter_no_match_exits_zero() {
    let dir = test_project("testnomatch");
    let arg = format!("{} --filter zzz_nomatch", dir.path.to_string_lossy());
    let out = nova(&["test", &arg]);
    assert_eq!(out.code, 0, "an empty filter result is not an error");
    assert!(
        out.stdout.contains("no tests matching 'zzz_nomatch'"),
        "stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("3 discovered"),
        "stdout:\n{}",
        out.stdout
    );
}

// ---------------------------------------------------------------------------
// fmt --check flag positions
// ---------------------------------------------------------------------------

#[test]
fn fmt_check_flag_positions() {
    let dir = TempDir::new("fmtpos");
    let messy = dir.write("messy.nova", UNFORMATTED);
    let good = dir.write("good.nova", "let x = 1 + 2;\nprint(x);\n");

    // `--check` is honored before or after the file operand.
    for args in [
        vec!["fmt", "--check", messy.as_str()],
        vec!["fmt", messy.as_str(), "--check"],
    ] {
        let out = nova(&args);
        assert_eq!(out.code, 1, "{:?} on unformatted source must exit 1", args);
        assert!(out.stderr.contains("not formatted"), "stderr:\n{}", out.stderr);
    }
    for args in [
        vec!["fmt", "--check", good.as_str()],
        vec!["fmt", good.as_str(), "--check"],
    ] {
        let out = nova(&args);
        assert_eq!(out.code, 0, "{:?} on formatted source must exit 0; stderr: {}", args, out.stderr);
        assert_eq!(out.stdout, "", "--check never prints the source");
    }
}

#[test]
fn fmt_missing_operand_prints_usage() {
    for args in [vec!["fmt"], vec!["fmt", "--check"]] {
        let out = nova(&args);
        assert_eq!(out.code, 1, "{:?} must exit 1", args);
        assert!(
            out.stderr.contains("usage: nova fmt"),
            "{:?} stderr:\n{}",
            args,
            out.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// build -> run .novac roundtrip for a match + struct program
// ---------------------------------------------------------------------------

#[test]
fn build_novac_roundtrip_match_struct() {
    let dir = TempDir::new("novacrt");
    let src = dir.write(
        "prog.nova",
        "\
struct Item { name, qty };
fn describe(it) {
    return match it.qty {
        0 => it.name + \": out\",
        _ if it.qty > 10 => it.name + \": bulk\",
        _ => it.name + \": \" + str(it.qty),
    };
}
let items = [Item(\"apple\", 0), Item(\"pear\", 12), Item(\"fig\", 3)];
for it in items { print(describe(it)); }
",
    );
    let bc = dir.s("prog.novac");
    let b = nova(&["build", &src, "-o", &bc]);
    assert_eq!(b.code, 0, "stderr: {}", b.stderr);
    let bytes = fs::read(&bc).expect("novac output must exist");
    assert_eq!(&bytes[..4], b"NOVB");

    let from_src = nova(&["run", &src]);
    let from_bc = nova(&["run", &bc]);
    assert_eq!(from_src.code, 0, "stderr: {}", from_src.stderr);
    assert_eq!(from_bc.code, 0, "stderr: {}", from_bc.stderr);
    assert_eq!(from_src.stdout, "apple: out\npear: bulk\nfig: 3\n");
    assert_eq!(from_bc.stdout, from_src.stdout, "bytecode must match source output");

    let d = nova(&["disasm", &bc]);
    assert_eq!(d.code, 0, "stderr: {}", d.stderr);
    assert!(d.stdout.contains("chunk 0 '<main>'"), "stdout:\n{}", d.stdout);
}

// ---------------------------------------------------------------------------
// error message quality
// ---------------------------------------------------------------------------

#[test]
fn error_quality_unknown_command_and_missing_file() {
    // An unknown first argument is treated as a script path: clean `error:`.
    let out = nova(&["definitely-not-a-command"]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.starts_with("error:"), "stderr:\n{}", out.stderr);
    assert!(
        out.stderr.contains("cannot read 'definitely-not-a-command'"),
        "stderr:\n{}",
        out.stderr
    );

    // Missing file for a subcommand that reads source.
    let dir = TempDir::new("errq");
    let missing = dir.s("missing.nova");
    let out = nova(&["check", &missing]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.starts_with("error:"), "stderr:\n{}", out.stderr);
    assert!(out.stderr.contains("cannot read"), "stderr:\n{}", out.stderr);
    assert!(out.stderr.contains("missing.nova"), "stderr:\n{}", out.stderr);
}

#[test]
fn error_quality_bad_flags() {
    // Unknown bench option: error + usage line, exit 1.
    let out = nova(&["bench", "--bogus-flag"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("error: unknown option '--bogus-flag'"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("usage: nova bench"),
        "stderr:\n{}",
        out.stderr
    );

    // `--runs` without a value.
    let out = nova(&["bench", "--runs"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("error: --runs requires a value"),
        "stderr:\n{}",
        out.stderr
    );

    // Bad flags embedded after a `nova test` target.
    let dir = TempDir::new("errflags");
    let bogus = format!("{} --bogus", dir.path.to_string_lossy());
    let out = nova(&["test", &bogus]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("error: unknown flag '--bogus'"),
        "stderr:\n{}",
        out.stderr
    );

    let dangling = format!("{} --filter", dir.path.to_string_lossy());
    let out = nova(&["test", &dangling]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("error: --filter requires a value"),
        "stderr:\n{}",
        out.stderr
    );
}

// ---------------------------------------------------------------------------
// coverage: branch summaries on `run --coverage` and `test --coverage`
// ---------------------------------------------------------------------------

#[test]
fn run_coverage_reports_branch_summary_text() {
    let dir = TempDir::new("covbranches");
    let both = dir.write(
        "both.nova",
        "fn pick(x) {\n\
         \x20   if x > 0 {\n\
         \x20       return 1;\n\
         \x20   } else {\n\
         \x20       return 2;\n\
         \x20   }\n\
         }\n\
         print(pick(1));\n\
         print(pick(-1));\n",
    );
    let out = nova(&["run", "--coverage", &both]);
    assert_eq!(out.code, 0, "stderr:\n{}", out.stderr);
    assert!(out.stdout.starts_with("1\n2\n"), "stdout:\n{}", out.stdout);
    assert!(out.stdout.contains("line 8: "), "stdout:\n{}", out.stdout);
    assert!(
        out.stdout.contains("lines ("),
        "line summary must stay: stdout:\n{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("branches covered 2/2 (100.0%)"),
        "both arms exercised: stdout:\n{}",
        out.stdout
    );

    // Only the true arm runs: one of the two branch outcomes is covered.
    let one = dir.write(
        "one.nova",
        "fn f(x) {\n\
         \x20   if x > 0 {\n\
         \x20       return 1;\n\
         \x20   }\n\
         \x20   return 0;\n\
         }\n\
         print(f(1));\n",
    );
    let out = nova(&["run", "--coverage", &one]);
    assert_eq!(out.code, 0, "stderr:\n{}", out.stderr);
    assert!(
        out.stdout.contains("branches covered 1/2 (50.0%)"),
        "stdout:\n{}",
        out.stdout
    );
}

#[test]
fn run_coverage_json_includes_branches_and_details() {
    let dir = TempDir::new("covjson");
    // No print: stdout must stay a single JSON object.
    let path = dir.write(
        "prog.nova",
        "fn pick(x) {\n\
         \x20   if x > 0 {\n\
         \x20       return 1;\n\
         \x20   } else {\n\
         \x20       return 2;\n\
         \x20   }\n\
         }\n\
         let r = pick(1) + pick(-1);\n",
    );
    let out = nova(&["run", "--coverage", "--json", &path]);
    assert_eq!(out.code, 0, "stderr:\n{}", out.stderr);
    let doc = JsonReader::parse(out.stdout.trim());

    // Existing line-coverage members keep their shape.
    assert_eq!(doc.get("ok").unwrap(), &Json::Bool(true));
    assert!(doc.get("covered").is_some() && doc.get("total").is_some());
    assert!(doc.get("lines").is_some());

    let branches = doc.get("branches").expect("branches member");
    let num = |j: &Json| match j {
        Json::Num(n) => *n,
        other => panic!("expected number, got {:?}", other),
    };
    assert_eq!(num(branches.get("covered").unwrap()), 2.0);
    assert_eq!(num(branches.get("total").unwrap()), 2.0);
    assert_eq!(num(branches.get("percent").unwrap()), 100.0);

    let details = doc
        .get("branch_details")
        .expect("branch_details array")
        .as_arr();
    assert!(!details.is_empty(), "per-branch detail must be present");
    let site = details
        .iter()
        .map(|d| d.as_obj())
        .find(|o| {
            let get = |k: &str| o.iter().find(|(key, _)| key == k).map(|(_, v)| v);
            match (get("taken"), get("not_taken")) {
                (Some(Json::Num(t)), Some(Json::Num(n))) => *t > 0.0 && *n > 0.0,
                _ => false,
            }
        })
        .expect("a branch site with both outcomes");
    let keys: Vec<&str> = site.iter().map(|(k, _)| k.as_str()).collect();
    for k in ["chunk", "ip", "target", "line", "taken", "not_taken"] {
        assert!(keys.contains(&k), "missing {} in {:?}", k, keys);
    }
    let chunk = site
        .iter()
        .find(|(k, _)| k == "chunk")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert_eq!(chunk, "pick");
}

#[test]
fn test_coverage_includes_branch_numbers_text_and_json() {
    let dir = TempDir::new("testcovbranches");
    dir.write(
        "a_test.nova",
        "fn f(x) {\n\
         \x20   if x > 0 {\n\
         \x20       return 1;\n\
         \x20   }\n\
         \x20   return 0;\n\
         }\n\
         assert(f(1) == 1, \"positive\");\n\
         assert(f(-1) == 0, \"negative\");\n",
    );
    dir.write("b_test.nova", "let x = 1;\nassert(x == 1, \"plain\");\n");

    let text = nova(&["test", dir.path.to_str().unwrap(), "--coverage"]);
    assert_eq!(text.code, 0, "stderr:\n{}\nstdout:\n{}", text.stderr, text.stdout);
    assert!(
        text.stdout.contains("branches covered 2/2 (100.0%)"),
        "stdout:\n{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("branches covered 0/0 (0.0%)"),
        "stdout:\n{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("covered ") && text.stdout.contains(" lines ("),
        "line summary must stay: stdout:\n{}",
        text.stdout
    );

    let json = nova(&["test", dir.path.to_str().unwrap(), "--coverage", "--json"]);
    assert_eq!(json.code, 0, "stderr:\n{}", json.stderr);
    let doc = JsonReader::parse(json.stdout.trim());
    let num = |j: &Json| match j {
        Json::Num(n) => *n,
        other => panic!("expected number, got {:?}", other),
    };

    // Aggregate line coverage shape unchanged, branch summary alongside.
    let coverage = doc.get("coverage").expect("aggregate coverage");
    assert!(coverage.get("covered").is_some());
    assert!(coverage.get("total").is_some());
    assert!(coverage.get("percent").is_some());
    let branches = doc.get("branches").expect("aggregate branches");
    assert_eq!(num(branches.get("covered").unwrap()), 2.0);
    assert_eq!(num(branches.get("total").unwrap()), 2.0);
    assert_eq!(num(branches.get("percent").unwrap()), 100.0);

    let tests = doc.get("tests").expect("tests array").as_arr();
    let mut saw_with = false;
    let mut saw_without = false;
    for t in tests {
        assert!(t.get("coverage").is_some(), "per-test coverage kept");
        let b = t.get("branches").expect("per-test branches");
        let covered = num(b.get("covered").unwrap());
        let total = num(b.get("total").unwrap());
        match t.get("file").unwrap().as_str() {
            "a_test.nova" => {
                assert_eq!((covered, total), (2.0, 2.0));
                saw_with = true;
            }
            "b_test.nova" => {
                assert_eq!((covered, total), (0.0, 0.0));
                saw_without = true;
            }
            other => panic!("unexpected test file {}", other),
        }
    }
    assert!(saw_with && saw_without);
}

// ---------------------------------------------------------------------------
// Minimal JSON reader (no dev-dependencies)
//
// Just enough JSON to validate `nova doc --json`: objects, arrays, strings
// (with the standard escapes), numbers, booleans and null. Malformed input
// panics with the byte offset, which is exactly what a test wants.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn as_str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            other => panic!("expected JSON string, got {:?}", other),
        }
    }
    fn as_arr(&self) -> &[Json] {
        match self {
            Json::Arr(a) => a,
            other => panic!("expected JSON array, got {:?}", other),
        }
    }
    fn as_obj(&self) -> &[(String, Json)] {
        match self {
            Json::Obj(o) => o,
            other => panic!("expected JSON object, got {:?}", other),
        }
    }
    fn get(&self, key: &str) -> Option<&Json> {
        self.as_obj().iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

struct JsonReader<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> JsonReader<'a> {
    fn parse(text: &'a str) -> Json {
        let mut r = JsonReader {
            src: text.as_bytes(),
            pos: 0,
        };
        let value = r.value();
        r.ws();
        assert_eq!(r.pos, r.src.len(), "trailing bytes after the JSON value");
        value
    }

    fn ws(&mut self) {
        while matches!(
            self.src.get(self.pos),
            Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
        ) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) {
        assert_eq!(
            self.peek(),
            Some(byte),
            "expected {:?} at byte {}",
            byte as char,
            self.pos
        );
        self.pos += 1;
    }

    fn literal(&mut self, word: &str) {
        assert!(
            self.src[self.pos..].starts_with(word.as_bytes()),
            "expected literal '{}' at byte {}",
            word,
            self.pos
        );
        self.pos += word.len();
    }

    fn value(&mut self) -> Json {
        self.ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Json::Str(self.string()),
            Some(b't') => {
                self.literal("true");
                Json::Bool(true)
            }
            Some(b'f') => {
                self.literal("false");
                Json::Bool(false)
            }
            Some(b'n') => {
                self.literal("null");
                Json::Null
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            other => panic!("unexpected JSON byte {:?} at {}", other, self.pos),
        }
    }

    fn object(&mut self) -> Json {
        self.expect(b'{');
        let mut entries = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Json::Obj(entries);
        }
        loop {
            self.ws();
            let key = self.string();
            self.ws();
            self.expect(b':');
            let value = self.value();
            entries.push((key, value));
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                other => panic!("expected ',' or '}}' in object, got {:?}", other),
            }
        }
        Json::Obj(entries)
    }

    fn array(&mut self) -> Json {
        self.expect(b'[');
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Json::Arr(items);
        }
        loop {
            items.push(self.value());
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                other => panic!("expected ',' or ']' in array, got {:?}", other),
            }
        }
        Json::Arr(items)
    }

    fn string(&mut self) -> String {
        self.expect(b'"');
        let mut out = String::new();
        loop {
            match self.peek() {
                None => panic!("unterminated JSON string"),
                Some(b'"') => {
                    self.pos += 1;
                    return out;
                }
                Some(b'\\') => {
                    self.pos += 1;
                    match self.peek() {
                        Some(b'"') => out.push('"'),
                        Some(b'\\') => out.push('\\'),
                        Some(b'/') => out.push('/'),
                        Some(b'b') => out.push('\u{08}'),
                        Some(b'f') => out.push('\u{0c}'),
                        Some(b'n') => out.push('\n'),
                        Some(b'r') => out.push('\r'),
                        Some(b't') => out.push('\t'),
                        Some(b'u') => {
                            self.pos += 1;
                            let hex = std::str::from_utf8(&self.src[self.pos..self.pos + 4])
                                .expect("utf8 escape");
                            let code = u32::from_str_radix(hex, 16).expect("hex escape");
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                            self.pos += 4;
                            continue;
                        }
                        other => panic!("bad JSON escape {:?}", other),
                    }
                    self.pos += 1;
                }
                Some(b) if b < 0x20 => panic!("raw control byte in JSON string"),
                Some(b) => {
                    let len = if b < 0x80 {
                        1
                    } else if b >> 5 == 0b110 {
                        2
                    } else if b >> 4 == 0b1110 {
                        3
                    } else {
                        4
                    };
                    let chunk = std::str::from_utf8(&self.src[self.pos..self.pos + len])
                        .expect("utf8 in JSON string");
                    out.push_str(chunk);
                    self.pos += len;
                }
            }
        }
    }

    fn number(&mut self) -> Json {
        let start = self.pos;
        while matches!(
            self.peek(),
            Some(b'-') | Some(b'+') | Some(b'.') | Some(b'e') | Some(b'E') | Some(b'0'..=b'9')
        ) {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.src[start..self.pos]).expect("number utf8");
        Json::Num(text.parse().expect("valid JSON number"))
    }
}
