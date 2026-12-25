//! `nova test` — discover `*_test.nova` files and run each through the full
//! lex -> parse -> compile -> VM pipeline.
//!
//! Discovery:
//!   * `target` is a file  -> run that file only (whatever its name).
//!   * `target` is a dir   -> recursively collect `*_test.nova` below it.
//!   * `target` is None    -> `tests_nova` in the cwd if it exists, else `.`.
//!   * A missing target path is an error (message on stderr, exit code 1).
//!
//! Options (v2):
//!   * `--filter <substr>` only run/list files whose display name contains
//!                         `<substr>` (case-sensitive substring match).
//!   * `--list`            print the discovered test files and exit 0 without
//!                         running anything.
//!   * `--fail-fast`       stop after the first failing file. Later files are
//!                         neither run nor counted in the summary.
//!   * `--coverage`        record line coverage per file (see `vm::coverage`)
//!                         and print `file.nova covered X/Y lines (Z%)`.
//!   * `--json`            machine-readable report.
//!
//! Entry points:
//!   * [`run`] keeps the original `run(target, json)` signature used by
//!     main.rs. Extra flags may be embedded in `target` (`"tests_nova --list"`,
//!     `"tests_nova --filter struct"`) and are parsed there.
//!   * [`run_with_options`] is the explicit API for a CLI that parses flags
//!     itself (`run(target, json, filter, list_only, fail_fast)`).
//!
//! Output formats:
//!   text (default): one `PASS|FAIL <name> (<ms> ms)` line per test, indented
//!                   error text (4 spaces) after failures, a blank line, then
//!                   `<passed> passed, <failed> failed, <total> total in <ms> ms`.
//!   json (`--json`): a single line
//!                   `{"passed":N,"failed":N,"total":N,"elapsed_ms":F,"tests":[{"file":"...","ok":true,"error":null,"ms":F},...]}`.
//!                   Note: tests that call `print()` write to the process stdout
//!                   directly, so in JSON mode such program output appears
//!                   before the JSON line on stdout.
//!   list (`--list`): text -> one display name per line; json -> a single line
//!                   `{"total":N,"tests":["name",...]}`.
//!
//! Exit code: 0 when every discovered test passed (or none were found),
//! 1 when any test failed or the target path does not exist.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

struct TestResult {
    file: String,
    ok: bool,
    error: Option<String>,
    ms: f64,
    /// `(covered, total)` lines when `--coverage` was on, else `None`.
    coverage: Option<(usize, usize)>,
    /// `(covered, total)` branch outcomes when `--coverage` was on, else
    /// `None`. `total` is twice the conditional-jump site count.
    branch_coverage: Option<(usize, usize)>,
}

/// Flags parsed out of a target string passed to [`run`].
///
/// Kept for the original `run(target, json)` entry point even after a CLI
/// adopts [`run_with_options`] directly.
#[allow(dead_code)]
struct SplitTarget<'a> {
    path: &'a str,
    filter: Option<&'a str>,
    list_only: bool,
    fail_fast: bool,
    json: bool,
    coverage: bool,
}

/// Entry point for `nova test [target] [--json]`. Returns the process exit code.
///
/// `target` may carry extra options after the path, e.g.
/// `"tests_nova --list"` or `"tests_nova --filter struct --fail-fast"`.
#[allow(dead_code)]
pub fn run(target: Option<&str>, json: bool) -> i32 {
    run_cli(target, json, false)
}

/// [`run`] plus the `--coverage` flag hoisted into a parameter, for a CLI that
/// receives the flag separately from the target string.
pub fn run_cli(target: Option<&str>, json: bool, coverage: bool) -> i32 {
    match target {
        Some(t) => match split_target(t) {
            Ok(p) => run_full(
                if p.path.is_empty() { None } else { Some(p.path) },
                json || p.json,
                p.filter,
                p.list_only,
                p.fail_fast,
                coverage || p.coverage,
            ),
            Err(msg) => {
                eprintln!("error: {}", msg);
                1
            }
        },
        None => run_full(None, json, None, false, false, coverage),
    }
}

/// Full-option entry point: `--filter`, `--list` and `--fail-fast` are passed
/// explicitly. Returns the process exit code.
#[allow(dead_code)] // compat API: kept for callers that predate `run_full`
pub fn run_with_options(
    target: Option<&str>,
    json: bool,
    filter: Option<&str>,
    list_only: bool,
    fail_fast: bool,
) -> i32 {
    run_full(target, json, filter, list_only, fail_fast, false)
}

/// Every option of [`run_with_options`] plus `--coverage`.
pub fn run_full(
    target: Option<&str>,
    json: bool,
    filter: Option<&str>,
    list_only: bool,
    fail_fast: bool,
    coverage: bool,
) -> i32 {
    let started = Instant::now();

    let (root, mut files) = match resolve_target(target) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("error: {}", msg);
            return 1;
        }
    };
    files.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
    let discovered = files.len();
    apply_filter(&root, &mut files, filter);

    if list_only {
        let names: Vec<String> = files.iter().map(|p| test_name(&root, p)).collect();
        if json {
            println!("{}", list_json(&names));
        } else if names.is_empty() {
            println!("no tests found ({})", root.display());
        } else {
            for name in &names {
                println!("{}", name);
            }
        }
        return 0;
    }

    if files.is_empty() {
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        if json {
            println!(
                "{{\"passed\":0,\"failed\":0,\"total\":0,\"elapsed_ms\":{:.3},\"tests\":[]}}",
                elapsed_ms
            );
        } else if let Some(f) = filter {
            println!(
                "no tests matching '{}' ({} discovered in {})",
                f,
                discovered,
                root.display()
            );
        } else {
            println!("no tests found ({})", root.display());
        }
        return 0;
    }

    let results = execute_files(&root, &files, fail_fast, coverage);

    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let passed = results.iter().filter(|r| r.ok).count();
    let failed = results.len() - passed;
    let coverage_total = if coverage {
        let mut c = 0usize;
        let mut t = 0usize;
        for r in &results {
            if let Some((rc, rt)) = r.coverage {
                c += rc;
                t += rt;
            }
        }
        Some((c, t))
    } else {
        None
    };
    let branch_total = if coverage {
        let mut c = 0usize;
        let mut t = 0usize;
        for r in &results {
            if let Some((bc, bt)) = r.branch_coverage {
                c += bc;
                t += bt;
            }
        }
        Some((c, t))
    } else {
        None
    };

    if json {
        print_json(
            &results,
            passed,
            failed,
            elapsed_ms,
            coverage_total,
            branch_total,
        );
    } else {
        print_text(&results, passed, failed, elapsed_ms);
    }

    if failed > 0 {
        1
    } else {
        0
    }
}

/// Split an optional-flag suffix off the target path.
///
/// Everything from the first `--` token on is treated as flags; everything
/// before it (trimmed) is the path. With no `--` token the whole string stays
/// the path, so paths containing spaces keep working.
#[allow(dead_code)]
fn split_target(target: &str) -> Result<SplitTarget<'_>, String> {
    let (path, flags) = match first_flag_offset(target) {
        Some(i) => (target[..i].trim_end(), &target[i..]),
        None => (target, ""),
    };

    let mut filter = None;
    let mut list_only = false;
    let mut fail_fast = false;
    let mut json = false;
    let mut coverage = false;
    let toks: Vec<&str> = flags.split_whitespace().collect();
    let mut i = 0;
    while i < toks.len() {
        let tok = toks[i];
        if tok == "--json" {
            json = true;
        } else if tok == "--list" {
            list_only = true;
        } else if tok == "--fail-fast" {
            fail_fast = true;
        } else if tok == "--coverage" {
            coverage = true;
        } else if tok == "--filter" {
            i += 1;
            match toks.get(i) {
                Some(v) => filter = Some(*v),
                None => return Err("--filter requires a value".to_string()),
            }
        } else if let Some(v) = tok.strip_prefix("--filter=") {
            if v.is_empty() {
                return Err("--filter requires a value".to_string());
            }
            filter = Some(v);
        } else {
            return Err(format!("unknown flag '{}'", tok));
        }
        i += 1;
    }

    Ok(SplitTarget {
        path,
        filter,
        list_only,
        fail_fast,
        json,
        coverage,
    })
}

/// Byte offset of the first whitespace-delimited token starting with `--`.
#[allow(dead_code)]
fn first_flag_offset(s: &str) -> Option<usize> {
    let mut offset = 0;
    for tok in s.split_whitespace() {
        let start = match s[offset..].find(tok) {
            Some(p) => offset + p,
            None => return None,
        };
        if tok.starts_with("--") {
            return Some(start);
        }
        offset = start + tok.len();
    }
    None
}

/// Keep only files whose display name contains `filter` (when given).
fn apply_filter(root: &Path, files: &mut Vec<PathBuf>, filter: Option<&str>) {
    if let Some(f) = filter {
        files.retain(|p| test_name(root, p).contains(f));
    }
}

/// Resolve the target into (scanned root used for display names, test files).
fn resolve_target(target: Option<&str>) -> Result<(PathBuf, Vec<PathBuf>), String> {
    match target {
        Some(t) => {
            let p = PathBuf::from(t);
            if p.is_file() {
                let root = match p.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                    _ => PathBuf::new(),
                };
                Ok((root, vec![p]))
            } else if p.is_dir() {
                let mut files = Vec::new();
                collect_tests(&p, &mut files);
                Ok((p, files))
            } else {
                Err(format!("target '{}' does not exist", t))
            }
        }
        None => {
            let dir = if Path::new("tests_nova").is_dir() {
                PathBuf::from("tests_nova")
            } else {
                PathBuf::from(".")
            };
            let mut files = Vec::new();
            collect_tests(&dir, &mut files);
            Ok((dir, files))
        }
    }
}

/// Recursively collect files whose name ends with `_test.nova`.
fn collect_tests(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_tests(&path, out);
        } else if file_type.is_file() && is_test_file(&path) {
            out.push(path);
        }
    }
}

fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.ends_with("_test.nova"))
        .unwrap_or(false)
}

/// Test name: path relative to the scanned root, forward slashes.
fn test_name(root: &Path, path: &Path) -> String {
    let rel = if root.as_os_str().is_empty() {
        Some(path)
    } else {
        path.strip_prefix(root).ok()
    };
    match rel {
        Some(r) if !r.as_os_str().is_empty() => r.to_string_lossy().replace('\\', "/"),
        _ => match path.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => path.to_string_lossy().replace('\\', "/"),
        },
    }
}

/// Run each file on a fresh VM. With `fail_fast` the loop stops right after
/// the first failing file. With `coverage`, each file runs with the VM
/// counters armed and its `(covered, total)` line summary is recorded on the
/// result (the global store is reset between files).
fn execute_files(
    root: &Path,
    files: &[PathBuf],
    fail_fast: bool,
    coverage: bool,
) -> Vec<TestResult> {
    let mut results: Vec<TestResult> = Vec::with_capacity(files.len());
    for path in files {
        let name = test_name(root, path);
        let t0 = Instant::now();
        let (outcome, cov, bcov) = if coverage {
            crate::vm::coverage::reset();
            crate::vm::coverage::enable();
            let outcome = run_file(path);
            crate::vm::coverage::disable();
            let cov = crate::vm::coverage::summary();
            let bcov = crate::vm::coverage::branch_summary();
            crate::vm::coverage::reset();
            (outcome, Some(cov), Some(bcov))
        } else {
            (run_file(path), None, None)
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (ok, error) = match outcome {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e)),
        };
        results.push(TestResult {
            file: name,
            ok,
            error,
            ms,
            coverage: cov,
            branch_coverage: bcov,
        });
        if fail_fast && !ok {
            break;
        }
    }
    results
}

/// Run one file through the whole pipeline. `Ok(())` = test passed.
fn run_file(path: &Path) -> Result<(), String> {
    let src = fs::read_to_string(path).map_err(|e| format!("cannot read file: {}", e))?;
    let tokens = crate::lexer::lex(&src)?;
    let stmts = crate::parser::parse_program(tokens)?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let stmts = crate::modules::expand(stmts, base)?;
    crate::typecheck::check_or_error(&stmts)?;
    let program = crate::compiler::compile(&stmts)?;
    let mut machine = crate::vm::VM::new();
    machine.run_program(&program)
}

/// The one summary line shared by text output and tests.
fn summary_line(passed: usize, failed: usize, total: usize, elapsed_ms: f64) -> String {
    format!(
        "{} passed, {} failed, {} total in {:.3} ms",
        passed, failed, total, elapsed_ms
    )
}

fn print_text(results: &[TestResult], passed: usize, failed: usize, elapsed_ms: f64) {
    for r in results {
        if r.ok {
            println!("PASS {} ({:.3} ms)", r.file, r.ms);
        } else {
            println!("FAIL {} ({:.3} ms)", r.file, r.ms);
            let msg = r.error.as_deref().unwrap_or("");
            if msg.is_empty() {
                println!("    (no error message)");
            } else {
                for line in msg.lines() {
                    println!("    {}", line);
                }
            }
        }
        if let Some((c, t)) = r.coverage {
            if let Some((bc, bt)) = r.branch_coverage {
                println!(
                    "    {} covered {}/{} lines ({:.1}%), branches covered {}/{} ({:.1}%)",
                    r.file,
                    c,
                    t,
                    crate::vm::coverage::pct(c, t),
                    bc,
                    bt,
                    crate::vm::coverage::pct(bc, bt)
                );
            } else {
                println!(
                    "    {} covered {}/{} lines ({:.1}%)",
                    r.file,
                    c,
                    t,
                    crate::vm::coverage::pct(c, t)
                );
            }
        }
    }
    println!();
    println!("{}", summary_line(passed, failed, results.len(), elapsed_ms));
}

/// JSON report for a run. Keeps the v1 top-level keys and per-test detail
/// fields (`file`, `ok`, `error`, `ms`). When coverage was requested, each
/// test gains a `coverage` object and the report an aggregate one.
fn json_report(
    results: &[TestResult],
    passed: usize,
    failed: usize,
    elapsed_ms: f64,
    coverage: Option<(usize, usize)>,
    branch_coverage: Option<(usize, usize)>,
) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "{{\"passed\":{},\"failed\":{},\"total\":{},\"elapsed_ms\":{:.3},\"tests\":[",
        passed,
        failed,
        results.len(),
        elapsed_ms
    ));
    for (i, r) in results.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"file\":\"");
        s.push_str(&json_escape(&r.file));
        s.push_str("\",\"ok\":");
        s.push_str(if r.ok { "true" } else { "false" });
        s.push_str(",\"error\":");
        match &r.error {
            Some(e) => {
                s.push('"');
                s.push_str(&json_escape(e));
                s.push('"');
            }
            None => s.push_str("null"),
        }
        s.push_str(&format!(",\"ms\":{:.3}", r.ms));
        if let Some((c, t)) = r.coverage {
            s.push_str(&format!(
                ",\"coverage\":{{\"covered\":{},\"total\":{},\"percent\":{:.3}}}",
                c,
                t,
                crate::vm::coverage::pct(c, t)
            ));
        }
        if let Some((bc, bt)) = r.branch_coverage {
            s.push_str(&format!(
                ",\"branches\":{{\"covered\":{},\"total\":{},\"percent\":{:.3}}}",
                bc,
                bt,
                crate::vm::coverage::pct(bc, bt)
            ));
        }
        s.push('}');
    }
    s.push(']');
    if let Some((c, t)) = coverage {
        s.push_str(&format!(
            ",\"coverage\":{{\"covered\":{},\"total\":{},\"percent\":{:.3}}}",
            c,
            t,
            crate::vm::coverage::pct(c, t)
        ));
    }
    if let Some((bc, bt)) = branch_coverage {
        s.push_str(&format!(
            ",\"branches\":{{\"covered\":{},\"total\":{},\"percent\":{:.3}}}",
            bc,
            bt,
            crate::vm::coverage::pct(bc, bt)
        ));
    }
    s.push('}');
    s
}

fn print_json(
    results: &[TestResult],
    passed: usize,
    failed: usize,
    elapsed_ms: f64,
    coverage: Option<(usize, usize)>,
    branch_coverage: Option<(usize, usize)>,
) {
    println!(
        "{}",
        json_report(
            results,
            passed,
            failed,
            elapsed_ms,
            coverage,
            branch_coverage
        )
    );
}

/// JSON report for `--list`: `{"total":N,"tests":["name",...]}`.
fn list_json(names: &[String]) -> String {
    let mut s = String::from("{\"total\":");
    s.push_str(&names.len().to_string());
    s.push_str(",\"tests\":[");
    for (i, n) in names.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('"');
        s.push_str(&json_escape(n));
        s.push('"');
    }
    s.push_str("]}");
    s
}

/// Hand-rolled JSON string escaping (no external crates).
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SCRATCH: AtomicUsize = AtomicUsize::new(0);

    fn scratch_dir(tag: &str) -> PathBuf {
        let n = SCRATCH.fetch_add(1, Ordering::SeqCst);
        let mut p = std::env::temp_dir();
        p.push(format!("nova_testrunner_{}_{}_{}", tag, std::process::id(), n));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn split_target_without_flags_keeps_path() {
        let p = split_target("tests_nova").unwrap();
        assert_eq!(p.path, "tests_nova");
        assert!(p.filter.is_none() && !p.list_only && !p.fail_fast && !p.json);

        // A path with spaces but no flags stays intact.
        let p = split_target("my tests dir").unwrap();
        assert_eq!(p.path, "my tests dir");
    }

    #[test]
    fn split_target_extracts_flags() {
        let p = split_target("tests_nova --filter struct --list --fail-fast --json").unwrap();
        assert_eq!(p.path, "tests_nova");
        assert_eq!(p.filter, Some("struct"));
        assert!(p.list_only && p.fail_fast && p.json);

        let p = split_target("tests_nova --filter=strings_ext").unwrap();
        assert_eq!(p.path, "tests_nova");
        assert_eq!(p.filter, Some("strings_ext"));
    }

    #[test]
    fn split_target_rejects_bad_flags() {
        assert!(split_target("tests_nova --filter").is_err());
        assert!(split_target("tests_nova --filter=").is_err());
        assert!(split_target("tests_nova --bogus").is_err());
    }

    #[test]
    fn filter_keeps_only_matching_names() {
        let root = Path::new("tests");
        let mut files = vec![
            PathBuf::from("tests/struct_test.nova"),
            PathBuf::from("tests/array_test.nova"),
            PathBuf::from("tests/nested/struct_extra_test.nova"),
        ];
        apply_filter(root, &mut files, Some("struct"));
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|p| p.to_string_lossy().contains("struct")));

        // None keeps everything.
        let mut all = vec![PathBuf::from("tests/a_test.nova")];
        apply_filter(root, &mut all, None);
        assert_eq!(all.len(), 1);
    }

    #[test]
    fn discovery_is_recursive_and_test_files_only() {
        let dir = scratch_dir("discover");
        fs::write(dir.join("a_test.nova"), "let a = 1;").unwrap();
        fs::write(dir.join("helper.nova"), "let b = 2;").unwrap();
        fs::create_dir_all(dir.join("nested/deeper")).unwrap();
        fs::write(dir.join("nested/b_test.nova"), "let c = 3;").unwrap();
        fs::write(dir.join("nested/deeper/c_test.nova"), "let d = 4;").unwrap();

        let mut files = Vec::new();
        collect_tests(&dir, &mut files);
        files.sort();
        assert_eq!(files.len(), 3);
        assert!(files.iter().all(|p| is_test_file(p)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fail_fast_stops_after_first_failing_file() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testrunner_fixtures");
        let mut files = Vec::new();
        collect_tests(&root, &mut files);
        files.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));

        let all = execute_files(&root, &files, false, false);
        assert_eq!(all.len(), 5);
        assert_eq!(all.iter().filter(|r| !r.ok).count(), 2);

        let stopped = execute_files(&root, &files, true, false);
        assert_eq!(stopped.len(), 1, "must stop after the first failing file");
        assert!(!stopped[0].ok);
    }

    #[test]
    fn coverage_flag_records_per_file_summaries() {
        let _g = crate::vm::coverage::test_lock();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testrunner_fixtures");
        let mut files = Vec::new();
        collect_tests(&root, &mut files);
        files.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));

        let results = execute_files(&root, &files, false, true);
        assert_eq!(results.len(), 5);
        for r in &results {
            let (c, t) = r.coverage.expect("coverage recorded per file");
            assert!(c <= t, "{} covered {} of {}", r.file, c, t);
            let (bc, bt) = r
                .branch_coverage
                .expect("branch coverage recorded per file");
            assert!(bc <= bt, "{} branch outcomes {} of {}", r.file, bc, bt);
            assert_eq!(bt % 2, 0, "two outcomes per branch site");
            if r.ok {
                // A passing file always executes instructions.
                assert!(t > 0 && c > 0, "{} covered nothing", r.file);
            }
        }
        // A file that fails before executing any bytecode (parse error) still
        // gets a summary - the empty one.
        let parse_fail = results
            .iter()
            .find(|r| r.file.ends_with("fail_parse_test.nova"))
            .expect("fixture present");
        assert_eq!(parse_fail.coverage, Some((0, 0)));
        assert_eq!(parse_fail.branch_coverage, Some((0, 0)));
        // A runtime failure keeps the partial coverage of what did run.
        let runtime_fail = results
            .iter()
            .find(|r| r.file.ends_with("fail_runtime_test.nova"))
            .expect("fixture present");
        let (c, t) = runtime_fail.coverage.unwrap();
        assert!(t > 0 && c > 0, "partial coverage expected, got {}/{}", c, t);
        // A file with real control flow reports exercised branch outcomes.
        let fn_pass = results
            .iter()
            .find(|r| r.file.ends_with("pass_fn_test.nova"))
            .expect("fixture present");
        let (bc, bt) = fn_pass.branch_coverage.unwrap();
        assert!(bt > 0 && bc > 0, "branch coverage expected, got {}/{}", bc, bt);
    }

    #[test]
    fn coverage_without_flag_stays_none() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testrunner_fixtures");
        let mut files = Vec::new();
        collect_tests(&root, &mut files);
        files.truncate(1);
        let results = execute_files(&root, &files, false, false);
        assert!(results
            .iter()
            .all(|r| r.coverage.is_none() && r.branch_coverage.is_none()));
    }

    #[test]
    fn summary_line_format_is_stable() {
        assert_eq!(
            summary_line(3, 2, 5, 12.3456),
            "3 passed, 2 failed, 5 total in 12.346 ms"
        );
    }

    #[test]
    fn json_report_keeps_top_level_keys_and_details() {
        let results = vec![
            TestResult {
                file: "a_test.nova".to_string(),
                ok: true,
                error: None,
                ms: 1.5,
                coverage: None,
                branch_coverage: None,
            },
            TestResult {
                file: "b_test.nova".to_string(),
                ok: false,
                error: Some("boom\nline".to_string()),
                ms: 2.25,
                coverage: None,
                branch_coverage: None,
            },
        ];
        let s = json_report(&results, 1, 1, 10.0, None, None);
        assert!(
            s.starts_with(
                "{\"passed\":1,\"failed\":1,\"total\":2,\"elapsed_ms\":10.000,\"tests\":["
            ),
            "{}",
            s
        );
        assert!(
            s.contains("\"file\":\"a_test.nova\",\"ok\":true,\"error\":null,\"ms\":1.500"),
            "{}",
            s
        );
        assert!(s.contains("\"error\":\"boom\\nline\""), "{}", s);
        assert!(s.ends_with("]}"), "{}", s);
    }

    #[test]
    fn json_report_includes_coverage_when_requested() {
        let results = vec![TestResult {
            file: "a_test.nova".to_string(),
            ok: true,
            error: None,
            ms: 1.0,
            coverage: Some((2, 4)),
            branch_coverage: Some((1, 2)),
        }];
        let s = json_report(&results, 1, 0, 1.0, Some((2, 4)), Some((1, 2)));
        assert!(
            s.contains("\"coverage\":{\"covered\":2,\"total\":4,\"percent\":50.000}"),
            "{}",
            s
        );
        assert!(
            s.contains("\"branches\":{\"covered\":1,\"total\":2,\"percent\":50.000}"),
            "{}",
            s
        );
        // Per-test object then the aggregate: both carry the same numbers here.
        assert_eq!(s.matches("\"coverage\"").count(), 2, "{}", s);
        assert_eq!(s.matches("\"branches\"").count(), 2, "{}", s);
        assert!(s.ends_with("}"), "{}", s);
    }

    #[test]
    fn list_json_schema() {
        let names = vec!["a_test.nova".to_string(), "nested/b\"q_test.nova".to_string()];
        assert_eq!(
            list_json(&names),
            "{\"total\":2,\"tests\":[\"a_test.nova\",\"nested/b\\\"q_test.nova\"]}"
        );
        assert_eq!(list_json(&[]), "{\"total\":0,\"tests\":[]}");
    }

    #[test]
    fn json_escape_covers_controls() {
        assert_eq!(json_escape("a\"b\\c\nd\te"), "a\\\"b\\\\c\\nd\\te");
        assert_eq!(json_escape("\u{01}"), "\\u0001");
    }
}
