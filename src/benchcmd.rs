//! `nova bench` — in-process benchmark runner.
//!
//! Discovers `*.nova` files recursively under `bench/` in the current
//! directory, compiles each one (lex -> parse -> compile -> optimize unless
//! `NOVA_NO_OPT=1`) and times N runs against a fresh `vm::VM` per run.
//!
//! Usage:
//!   nova bench [pattern] [--runs N] [--json]
//!
//!   pattern      optional substring filter on the bench file stem
//!   --runs N     timed runs per bench (default 3, clamped to >= 1)
//!   --json       emit a single-line JSON report instead of the table
//!
//! Timing is in-process (no subprocess spawn), so numbers exclude process
//! startup and are lower than `nova run` wall-clock timings. Benches that
//! call `print()` write to stdout directly; that output is interleaved
//! before the table / JSON line (same behaviour as `nova test`).
//!
//! Exit code: 0 when every discovered bench compiled and ran, 1 when any
//! bench failed or when `bench/` is missing / has no matching files.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

struct BenchResult {
    name: String,
    path: String,
    ok: bool,
    error: Option<String>,
    median_ms: f64,
    min_ms: f64,
    runs: Vec<f64>,
}

struct Options {
    pattern: Option<String>,
    runs: usize,
    json: bool,
    compare: Option<String>,
}

/// Entry point for `nova bench [pattern] [--runs N] [--json] [--compare <baseline>]`.
/// Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("error: {}", msg);
            eprintln!("usage: nova bench [pattern] [--runs N] [--json] [--compare <baseline>]");
            return 1;
        }
    };

    let baseline = match &opts.compare {
        Some(path) => match load_baseline(path) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("error: cannot read baseline '{}': {}", path, e);
                return 1;
            }
        },
        None => None,
    };

    let root = PathBuf::from("bench");
    if !root.is_dir() {
        eprintln!("error: no bench directory found");
        return 1;
    }

    let mut files = Vec::new();
    collect_benches(&root, &mut files);
    files.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));

    if let Some(pat) = &opts.pattern {
        files.retain(|p| file_stem(p).contains(pat.as_str()));
    }

    if files.is_empty() {
        match &opts.pattern {
            Some(pat) => eprintln!("error: no bench files matching '{}' in bench/", pat),
            None => eprintln!("error: no *.nova bench files found in bench/"),
        }
        if opts.json {
            println!("{{\"total\":0,\"failed\":0,\"benches\":[]}}");
        }
        return 1;
    }

    let mut results = Vec::with_capacity(files.len());
    for path in &files {
        results.push(bench_file(path, opts.runs));
    }

    let failed = results.iter().filter(|r| !r.ok).count();
    if opts.json {
        print_json(&results, failed);
    } else {
        print_text(&results, failed, baseline.as_ref());
    }

    if failed > 0 {
        1
    } else {
        0
    }
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut pattern: Option<String> = None;
    let mut runs: usize = 3;
    let mut json = false;
    let mut compare: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--json" {
            json = true;
        } else if a == "--compare" {
            let v = args
                .get(i + 1)
                .ok_or_else(|| "--compare requires a file path".to_string())?;
            compare = Some(v.clone());
            i += 1;
        } else if let Some(v) = a.strip_prefix("--compare=") {
            compare = Some(v.to_string());
        } else if a == "--runs" {
            let v = args
                .get(i + 1)
                .ok_or_else(|| "--runs requires a value".to_string())?;
            runs = parse_runs(v)?;
            i += 1;
        } else if let Some(v) = a.strip_prefix("--runs=") {
            runs = parse_runs(v)?;
        } else if a.starts_with("--") {
            return Err(format!("unknown option '{}'", a));
        } else if pattern.is_none() {
            pattern = Some(a.to_string());
        } else {
            return Err(format!("unexpected argument '{}'", a));
        }
        i += 1;
    }
    Ok(Options {
        pattern,
        runs,
        json,
        compare,
    })
}

/// Parse a baseline `nova bench` text file (UTF-8 or UTF-16LE from PowerShell Tee-Object)
/// into a map of benchmark name -> median_ms.
fn load_baseline(path: &str) -> Result<std::collections::HashMap<String, f64>, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let text = if bytes.starts_with(&[0xff, 0xfe]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let mut map = std::collections::HashMap::new();
    for line in text.lines() {
        let Some(pos) = line.find("median=") else {
            continue;
        };
        let name = line.split_whitespace().next().unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }
        let rest = line[pos + "median=".len()..].trim_start();
        let num_tok = rest.split_whitespace().next().unwrap_or("");
        if let Ok(ms) = num_tok.parse::<f64>() {
            map.insert(name, ms);
        }
    }
    Ok(map)
}

fn parse_runs(v: &str) -> Result<usize, String> {
    let n: usize = v
        .parse()
        .map_err(|_| format!("--runs expects a positive integer, got '{}'", v))?;
    Ok(n.max(1))
}

/// Recursively collect `*.nova` files below `dir`.
fn collect_benches(dir: &Path, out: &mut Vec<PathBuf>) {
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
            collect_benches(&path, out);
        } else if file_type.is_file() && is_nova_file(&path) {
            out.push(path);
        }
    }
}

fn is_nova_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase().ends_with(".nova"))
        .unwrap_or(false)
}

fn file_stem(path: &Path) -> String {
    match path.file_stem().and_then(|s| s.to_str()) {
        Some(s) => s.to_string(),
        None => path.to_string_lossy().to_string(),
    }
}

/// Path shown in output: relative, forward slashes.
fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn error_row(name: &str, path: &str, error: String, runs: Vec<f64>) -> BenchResult {
    BenchResult {
        name: name.to_string(),
        path: path.to_string(),
        ok: false,
        error: Some(error),
        median_ms: 0.0,
        min_ms: 0.0,
        runs,
    }
}

/// lex -> parse -> expand imports -> compile -> optimize (unless NOVA_NO_OPT=1).
fn compile_source(src: &str, base: &Path) -> Result<crate::bytecode::Program, String> {
    let tokens = crate::lexer::lex(src)?;
    let stmts = crate::parser::parse_program(tokens)?;
    let stmts = crate::modules::expand(stmts, base)?;
    let mut program = crate::compiler::compile(&stmts)?;
    if env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
        crate::optimizer::optimize(&mut program);
    }
    Ok(program)
}

/// Compile and time one bench file. Never panics: every failure becomes an
/// error row (`ok = false`, message in `error`).
fn bench_file(path: &Path, runs: usize) -> BenchResult {
    let name = file_stem(path);
    let display = display_path(path);

    let src = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            return error_row(&name, &display, format!("cannot read file: {}", e), Vec::new())
        }
    };
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let program = match compile_source(&src, base) {
        Ok(p) => p,
        Err(e) => return error_row(&name, &display, e, Vec::new()),
    };

    let mut times: Vec<f64> = Vec::with_capacity(runs);
    for _ in 0..runs {
        let mut machine = crate::vm::VM::new();
        let t0 = Instant::now();
        let outcome = machine.run_program(&program);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            Ok(()) => times.push(ms),
            Err(e) => return error_row(&name, &display, e, times),
        }
    }

    let mut sorted = times.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Lower-middle element for both odd and even counts.
    let median = sorted[(sorted.len() - 1) / 2];
    let min = sorted[0];

    BenchResult {
        name,
        path: display,
        ok: true,
        error: None,
        median_ms: median,
        min_ms: min,
        runs: times,
    }
}

fn print_text(
    results: &[BenchResult],
    failed: usize,
    baseline: Option<&std::collections::HashMap<String, f64>>,
) {
    let name_w = results
        .iter()
        .map(|r| r.name.chars().count())
        .max()
        .unwrap_or(0);
    let path_w = results
        .iter()
        .map(|r| r.path.chars().count())
        .max()
        .unwrap_or(0);
    let runs_w = results
        .iter()
        .map(|r| r.runs.len().to_string().len())
        .max()
        .unwrap_or(1);

    let mut total_base = 0.0f64;
    let mut total_now = 0.0f64;
    let mut compared = 0usize;

    for r in results {
        let (med, min) = if r.ok {
            (format!("{:.3}", r.median_ms), format!("{:.3}", r.min_ms))
        } else {
            ("n/a".to_string(), "n/a".to_string())
        };
        let cmp = if let (Some(base), true) = (baseline, r.ok) {
            if let Some(&bms) = base.get(&r.name) {
                if bms > 0.0 && r.median_ms > 0.0 {
                    total_base += bms;
                    total_now += r.median_ms;
                    compared += 1;
                    format!("  vs {:>8.3} ms ({:.2}x)", bms, bms / r.median_ms)
                } else {
                    String::new()
                }
            } else {
                "  (new)".to_string()
            }
        } else {
            String::new()
        };
        let status = if r.ok {
            "ok".to_string()
        } else {
            match &r.error {
                Some(e) => format!("ERROR: {}", one_line(e)),
                None => "ERROR".to_string(),
            }
        };
        println!(
            "{:<nw$}  {:<pw$}  median={:>9} ms  min={:>9} ms  runs={:<rw$}  {}{}",
            r.name,
            r.path,
            med,
            min,
            r.runs.len(),
            status,
            cmp,
            nw = name_w,
            pw = path_w,
            rw = runs_w
        );
    }

    let total = results.len();
    let noun = if total == 1 { "file" } else { "files" };
    if failed == 0 {
        println!("bench: {} {}, all ok", total, noun);
    } else {
        println!("bench: {} {}, {} failed", total, noun, failed);
    }
    if compared > 0 && total_now > 0.0 {
        println!(
            "compare: {} common, {:.3} ms -> {:.3} ms ({:.2}x overall)",
            compared,
            total_base,
            total_now,
            total_base / total_now
        );
    }
}

fn print_json(results: &[BenchResult], failed: usize) {
    let mut s = String::new();
    s.push_str("{\"total\":");
    s.push_str(&results.len().to_string());
    s.push_str(",\"failed\":");
    s.push_str(&failed.to_string());
    s.push_str(",\"benches\":[");
    for (i, r) in results.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"name\":\"");
        s.push_str(&json_escape(&r.name));
        s.push_str("\",\"path\":\"");
        s.push_str(&json_escape(&r.path));
        s.push_str("\",\"ok\":");
        s.push_str(if r.ok { "true" } else { "false" });
        s.push_str(&format!(
            ",\"median_ms\":{:.3},\"min_ms\":{:.3},\"runs\":[",
            r.median_ms, r.min_ms
        ));
        for (j, t) in r.runs.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            s.push_str(&format!("{:.3}", t));
        }
        s.push_str("],\"error\":");
        match &r.error {
            Some(e) => {
                s.push('"');
                s.push_str(&json_escape(e));
                s.push('"');
            }
            None => s.push_str("null"),
        }
        s.push('}');
    }
    s.push_str("]}");
    println!("{}", s);
}

/// Collapse newlines/tabs so an error message fits one table cell.
fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' | '\r' | '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out.trim().to_string()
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

    #[test]
    fn parse_args_defaults() {
        let o = parse_args(&[]).unwrap();
        assert_eq!(o.runs, 3);
        assert!(o.pattern.is_none());
        assert!(!o.json);
    }

    #[test]
    fn parse_args_pattern_runs_json() {
        let args: Vec<String> = ["fib", "--runs", "5", "--json"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let o = parse_args(&args).unwrap();
        assert_eq!(o.pattern.as_deref(), Some("fib"));
        assert_eq!(o.runs, 5);
        assert!(o.json);
    }

    #[test]
    fn parse_args_runs_clamped_and_equals_form() {
        let args: Vec<String> = ["--runs=0"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse_args(&args).unwrap().runs, 1);
        let args: Vec<String> = ["--runs", "abc"].iter().map(|s| s.to_string()).collect();
        assert!(parse_args(&args).is_err());
        let args: Vec<String> = ["--runs"].iter().map(|s| s.to_string()).collect();
        assert!(parse_args(&args).is_err());
    }

    #[test]
    fn parse_args_rejects_unknown_option() {
        let args: Vec<String> = ["--nope"].iter().map(|s| s.to_string()).collect();
        assert!(parse_args(&args).is_err());
    }

    #[test]
    fn median_lower_middle() {
        let mut v = vec![12.0, 10.0, 11.0];
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(v[(v.len() - 1) / 2], 11.0);
        let mut v = vec![4.0, 1.0, 3.0, 2.0];
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(v[(v.len() - 1) / 2], 2.0);
    }

    #[test]
    fn json_escape_quotes_and_controls() {
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
