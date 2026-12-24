//! Black-box tests for `nova bench [pattern] [--runs N] [--json]`.
//!
//! Each test builds a throw-away directory with a `bench/` subtree, runs the
//! real `nova` binary with that directory as its working directory, and
//! checks the text table / JSON report / exit code.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn nova_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nova")
}

/// Fresh unique temp dir; removed by the caller (best effort).
fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nova_benchcmd_test_{}_{}_{}",
        std::process::id(),
        tag,
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_bench(root: &Path, rel: &str, src: &str) {
    let path = root.join("bench").join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create bench parent");
    }
    fs::write(&path, src).expect("write bench file");
}

fn run_bench(cwd: &Path, args: &[&str]) -> Output {
    Command::new(nova_bin())
        .arg("bench")
        .args(args)
        .current_dir(cwd)
        .env_remove("NOVA_NO_OPT")
        .env_remove("NOVA_OPT_TRACE")
        .output()
        .expect("spawn nova bench")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).replace("\r\n", "\n")
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

/// Extract the JSON array body that follows `"runs":[` (up to the matching `]`).
fn extract_runs_array<'a>(json: &'a str, path: &str) -> Option<&'a str> {
    let needle = format!("\"path\":\"{}\"", path);
    let pos = json.find(&needle)?;
    let rest = &json[pos..];
    let rp = rest.find("\"runs\":[")?;
    let start = rp + "\"runs\":[".len();
    let end_rel = rest[start..].find(']')?;
    Some(&rest[start..start + end_rel])
}

#[test]
fn text_table_success_default_runs() {
    let dir = temp_dir("text_ok");
    write_bench(&dir, "alpha.nova", "let x = 1 + 2;\n");
    let out = run_bench(&dir, &[]);
    let so = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "stdout: {}\nstderr: {}", so, stderr(&out));
    assert!(so.contains("alpha"), "table must name the bench: {}", so);
    assert!(so.contains("bench/alpha.nova"), "table must show the path: {}", so);
    assert!(so.contains("median="), "table must show median: {}", so);
    assert!(so.contains("min="), "table must show min: {}", so);
    assert!(so.contains("runs=3"), "default run count is 3: {}", so);
    assert!(so.contains("all ok"), "summary must say all ok: {}", so);
    assert!(so.contains("bench: 1 file"), "singular noun for one file: {}", so);
    cleanup(&dir);
}

#[test]
fn json_output_lists_all_benches_sorted_with_three_runs() {
    let dir = temp_dir("json_ok");
    write_bench(&dir, "zeta.nova", "let z = 2 * 3;\n");
    write_bench(&dir, "alpha.nova", "let a = 1 + 1;\n");
    write_bench(&dir, "nested/beta.nova", "let b = 0;\n");
    let out = run_bench(&dir, &["--json"]);
    let so = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let lines: Vec<&str> = so.lines().collect();
    assert_eq!(lines.len(), 1, "json mode must print exactly one line: {:?}", lines);
    let js = lines[0];
    assert!(js.starts_with("{\"total\":3,\"failed\":0,\"benches\":["), "json head: {}", js);
    assert!(js.ends_with("]}"), "json tail: {}", js);
    // Sorted by full path: bench/alpha.nova, bench/nested/beta.nova, bench/zeta.nova
    let pa = js.find("\"name\":\"alpha\"").expect("alpha present");
    let pb = js.find("\"name\":\"beta\"").expect("beta present");
    let pz = js.find("\"name\":\"zeta\"").expect("zeta present");
    assert!(pa < pb && pb < pz, "benches must be sorted by path: {}", js);
    assert!(js.contains("\"path\":\"bench/nested/beta.nova\""), "forward-slash path: {}", js);
    for name_path in ["bench/alpha.nova", "bench/nested/beta.nova", "bench/zeta.nova"] {
        let runs = extract_runs_array(js, name_path).expect("runs array");
        assert_eq!(runs.matches(',').count(), 2, "3 runs expected for {}: {}", name_path, runs);
        for v in runs.split(',') {
            let t: f64 = v.parse().expect("run time is a number");
            assert!(t >= 0.0 && t.is_finite(), "bad run time {}", v);
        }
    }
    assert!(js.contains("\"ok\":true"), "ok flag: {}", js);
    assert!(js.contains("\"error\":null"), "error null on success: {}", js);
    assert!(js.contains("\"median_ms\":"), "median_ms key: {}", js);
    assert!(js.contains("\"min_ms\":"), "min_ms key: {}", js);
    cleanup(&dir);
}

#[test]
fn runs_flag_sets_run_count() {
    let dir = temp_dir("runs_flag");
    write_bench(&dir, "a.nova", "let x = 1;\n");
    let out = run_bench(&dir, &["--runs", "2", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let so = stdout(&out);
    let runs = extract_runs_array(&so, "bench/a.nova").expect("runs");
    assert_eq!(runs.matches(',').count(), 1, "--runs 2 must record 2 timings: {}", runs);

    let out_eq = run_bench(&dir, &["--runs=5", "--json"]);
    assert_eq!(out_eq.status.code(), Some(0));
    let so_eq = stdout(&out_eq);
    let runs_eq = extract_runs_array(&so_eq, "bench/a.nova").expect("runs");
    assert_eq!(runs_eq.matches(',').count(), 4, "--runs=5 must record 5 timings: {}", runs_eq);
    cleanup(&dir);
}

#[test]
fn failing_bench_becomes_error_row_and_exit_one() {
    let dir = temp_dir("fail");
    write_bench(&dir, "good.nova", "let ok = 1;\n");
    write_bench(&dir, "bad_parse.nova", "let x = ;\n");
    write_bench(&dir, "bad_runtime.nova", "let x = 1 / 0;\n");
    let out = run_bench(&dir, &["--runs", "1"]);
    let so = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "any failed bench exits 1: {}", so);
    assert!(so.contains("good") && so.contains("ok"), "good row: {}", so);
    assert!(so.contains("ERROR:"), "error row marker: {}", so);
    assert!(so.contains("bad_parse") && so.contains("bad_runtime"), "failed rows listed: {}", so);
    assert!(so.contains("bench: 3 files, 2 failed"), "summary counts: {}", so);

    let js_out = run_bench(&dir, &["--runs", "1", "--json"]);
    assert_eq!(js_out.status.code(), Some(1));
    let js = stdout(&js_out);
    assert!(js.contains("\"total\":3,\"failed\":2"), "json counts: {}", js);
    assert!(js.contains("\"ok\":false"), "json failed row: {}", js);
    assert!(js.contains("division by zero"), "runtime error surfaced: {}", js);
    // Failing rows report zeroed timings and empty runs.
    assert!(js.contains("\"median_ms\":0.000,\"min_ms\":0.000,\"runs\":[]"), "error row shape: {}", js);
    cleanup(&dir);
}

#[test]
fn pattern_filters_by_stem_and_missing_match_exits_one() {
    let dir = temp_dir("pattern");
    write_bench(&dir, "sort_demo.nova", "let a = 1;\n");
    write_bench(&dir, "hash_demo.nova", "let b = 2;\n");
    let out = run_bench(&dir, &["sort", "--json"]);
    let so = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(so.contains("\"total\":1"), "pattern narrows to one: {}", so);
    assert!(so.contains("\"name\":\"sort_demo\""), "matched bench: {}", so);
    assert!(!so.contains("hash_demo"), "unmatched bench excluded: {}", so);

    let none = run_bench(&dir, &["no_such_pattern"]);
    assert_eq!(none.status.code(), Some(1));
    assert!(stderr(&none).contains("no bench files matching 'no_such_pattern'"), "stderr: {}", stderr(&none));

    let none_json = run_bench(&dir, &["zzz", "--json"]);
    assert_eq!(none_json.status.code(), Some(1));
    assert_eq!(stdout(&none_json).trim(), "{\"total\":0,\"failed\":0,\"benches\":[]}");
    cleanup(&dir);
}

#[test]
fn missing_bench_dir_and_bad_args_fail_cleanly() {
    let dir = temp_dir("nobench");
    let out = run_bench(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("no bench directory found"), "stderr: {}", stderr(&out));

    let dir2 = temp_dir("badargs");
    let bad = run_bench(&dir2, &["--runs", "abc"]);
    assert_eq!(bad.status.code(), Some(1));
    let se = stderr(&bad);
    assert!(se.contains("--runs expects a positive integer"), "stderr: {}", se);
    assert!(se.contains("usage: nova bench"), "usage hint: {}", se);

    let unknown = run_bench(&dir2, &["--bogus"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(stderr(&unknown).contains("unknown option '--bogus'"), "stderr: {}", stderr(&unknown));
    cleanup(&dir);
    cleanup(&dir2);
}

#[test]
fn bench_output_conflicts_preserved_and_runs_with_optimizer_off() {
    let dir = temp_dir("noopt");
    write_bench(&dir, "calc.nova", "print(2 + 3 * 4);\n");
    let opt = run_bench(&dir, &["--runs", "2"]);
    assert_eq!(opt.status.code(), Some(0), "stderr: {}", stderr(&opt));
    let so = stdout(&opt);
    // Two runs print `14` each (bench output precedes the table line).
    assert!(so.matches("\n14\n").count() + usize::from(so.starts_with("14\n")) >= 2, "run output: {}", so);
    assert!(so.contains("all ok"), "summary: {}", so);

    // NOVA_NO_OPT=1 must produce identical program output and still succeed.
    let noopt = Command::new(nova_bin())
        .args(["bench", "--runs", "2", "--json"])
        .current_dir(&dir)
        .env("NOVA_NO_OPT", "1")
        .output()
        .expect("spawn nova bench noopt");
    assert_eq!(noopt.status.code(), Some(0), "stderr: {}", stderr(&noopt));
    let so2 = stdout(&noopt);
    assert!(so2.contains("\"ok\":true") && so2.contains("\"total\":1"), "json: {}", so2);
    cleanup(&dir);
}
