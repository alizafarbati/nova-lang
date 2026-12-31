//! Nova CLI — run, check, ast, disasm, explain, repl, fmt, test, build, doc, gen-guide, bench, cc, lsp, mcp.

mod agent;
mod host;
mod adapter;
mod workflow;
mod journal;
mod ast;
mod benchcmd;
mod builtin_types;
mod builtins;
mod builtins_crypto;
mod builtins_encode;
mod builtins_io;
mod builtins_json;
mod builtins_map;
mod builtins_mathx;
mod builtins_re;
mod builtins_fmtx;
mod builtins_path;
mod builtins_time;
mod builtins_system;
mod builtins_bits;
mod builtins_net;
mod builtins_misc;
mod builtins_http;
mod builtins_threads;
mod builtins_zip;
mod bytecode;
mod capabilities;
mod cli_dx;
mod codegen_c;
mod codegen_wasm;
mod compiler;
mod dap;
mod diagnostics;
mod docgen;
mod fmt;
mod lexer;
mod lsp;
mod mcp;
mod modules;
mod optimizer;
mod parser;
mod pkg;
mod repl;
mod serialize;
mod testrunner;
mod typecheck;
mod value;
mod vm;

use std::env;
use std::fs;
use std::process::exit;
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_usage() {
    println!("nova {} — small scripting language + bytecode VM", VERSION);
    println!();
    println!("USAGE:");
    println!("  nova agent run|status|cancel|resume|logs|catalog ... | jobs add|enable|disable|list|run-due ...");
    println!("  nova tools list|call|openapi ... | ai extract <config> <text> <schema> --approve");
    println!("  nova memory get|put|delete|list ... | flow run|resume|status|cancel <file.json>");
    println!("  nova plan <file> | apply <id> --approve | undo <id> --approve | recover <id> --approve");
    println!("  nova fix <file> [--apply]  preview builtin spelling edits or apply and recheck");
    println!("  nova run [flags] <file>    compile and run a .nova program (or a .novac bytecode file)");
    println!("  nova eval [flags] <code>   run inline Nova code directly (alias: nova -e <code>)");
    println!("  nova new <project-dir>     scaffold a ready-to-run Nova project");
    println!("  nova doctor [--json]       check PATH and optional companion tools");
    println!("  nova completions <shell>   emit completions (powershell, bash, zsh, fish)");
    println!("  --typecheck[=MODE]         opt-in static type check (gradual or strict); also NOVA_TYPECHECK / nova.toml [types] mode");
    println!("      flags: --json  --coverage  --limit-ops N  --limit-mem B  --timeout MS  --dry-run  --sandbox  --allow-fs  --allow-fs-read[=DIR]  --allow-fs-write[=DIR]  --allow-net  --allow-env  --allow-process  --allow-threads  --audit-caps");
    println!("  nova profile <file>        run once and print the hottest source lines (top 20) + total ops");
    println!("  nova check [--json] <file.nova>  parse + compile + optimize only");
    println!("  nova ast <file.nova>       print the parsed AST");
    println!("  nova disasm [--json] <file>      dump bytecode (.nova or .novac)");
    println!("  nova explain <CODE>        describe a diagnostic error code");
    println!("  nova build <file.nova> [-o out.novac]  compile to bytecode file");
    println!("  nova fmt [--check] <file.nova>         format source");
    println!("  nova test [dir|file] [--json]          run *_test.nova files");
    println!("      flags: --json  --coverage  --filter S  --list  --fail-fast");
    println!("  nova bench [pattern] [--runs N] [--json] [--compare <base>]  time bench/**/*.nova");
    println!("  nova cc <file.nova> [-o out.exe] [--emit-c]  transpile to C99 and build a native exe (gcc)");
    println!("  nova wasm <file.nova> [-o out.wasm]  compile to a WASI WebAssembly module");
    println!("  nova lsp                   language server over stdio (LSP 3.17 subset)");
    println!("  nova dap                   debug adapter over stdio (DAP)");
    println!("  nova mcp                   MCP server over stdio");
    println!("  nova pkg <init|add|remove|list|install|publish|search>  local package manager");
    println!("  nova repl                  interactive session");
    println!("  nova doc [--json|--html] [-o file]   builtin documentation");
    println!("  nova gen-guide [--html] [-o file]    regenerate the guide");
    println!("  nova version               print version");
    println!("  nova <file>                shorthand for `nova run <file>`");
}

fn read_file(path: &str) -> String {
    match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read '{}': {}", path, e);
            exit(1);
        }
    }
}

fn read_file_res(path: &str) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("cannot read '{}': {}", path, e))
}

fn base_of(path: &str) -> &std::path::Path {
    std::path::Path::new(path)
        .parent()
        .unwrap_or(std::path::Path::new("."))
}

fn compile_source_with_caps(
    src: &str,
    base: &std::path::Path,
    file: Option<&str>,
    cap_ctx: Option<&std::sync::Arc<capabilities::CapContext>>,
) -> Result<(bytecode::Program, Vec<typecheck::Diagnostic>), String> {
    let tokens = lexer::lex(src)?;
    let stmts = parser::parse_program(tokens)?;
    let stmts = match cap_ctx {
        Some(ctx) => modules::expand_with_caps(stmts, base, ctx)?,
        None => modules::expand(stmts, base)?,
    };
    let mode = typecheck::effective_mode();
    if mode != typecheck::Mode::Dynamic {
        let diags = typecheck::check_with_file(&stmts, mode, file);
        if let Some(d) = diags.first() {
            return Err(d.text());
        }
    }
    let warnings = typecheck::warnings_with_file(&stmts, file);
    let mut program = compiler::compile(&stmts)?;
    if env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
        optimizer::optimize(&mut program);
    }
    Ok((program, warnings))
}

fn compile_source_with_warnings(
    src: &str,
    base: &std::path::Path,
    file: Option<&str>,
) -> Result<(bytecode::Program, Vec<typecheck::Diagnostic>), String> {
    compile_source_with_caps(src, base, file, None)
}

fn compile_source(src: &str, base: &std::path::Path) -> Result<bytecode::Program, String> {
    compile_source_with_warnings(src, base, None).map(|(p, _)| p)
}

fn warnings_json_array(warnings: &[typecheck::Diagnostic]) -> String {
    let items: Vec<String> = warnings
        .iter()
        .map(|w| {
            format!(
                "{{\"code\":\"{}\",\"severity\":\"warning\",\"line\":{},\"column\":{},\"message\":\"{}\",\"hint\":\"{}\"}}",
                json_escape(w.code),
                w.line,
                w.col.max(1),
                json_escape(&w.message),
                json_escape(w.hint)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn diags_json_array(diags: &[typecheck::Diagnostic]) -> String {
    let items: Vec<String> = diags
        .iter()
        .map(|d| {
            let sev = match d.severity {
                typecheck::Severity::Error => "error",
                typecheck::Severity::Warning => "warning",
            };
            format!(
                "{{\"code\":\"{}\",\"severity\":\"{}\",\"line\":{},\"column\":{},\"message\":\"{}\",\"hint\":\"{}\"}}",
                json_escape(d.code),
                sev,
                d.line,
                d.col.max(1),
                json_escape(&d.message),
                json_escape(d.hint)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn is_bytecode_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".novac")
}

// ---------------------------------------------------------------------------
// run: flags, capabilities, VM limits, optional JSON envelope
// ---------------------------------------------------------------------------

/// Options parsed from the arguments after `run`.
#[derive(Default)]
struct RunOpts {
    json: bool,
    /// Record line coverage and print the per-line table.
    coverage: bool,
    /// Record line coverage and print the hottest lines.
    profile: bool,
    limit_ops: Option<u64>,
    timeout_ms: Option<u64>,
    sandbox: bool,
    allow_fs: bool,
    allow_fs_read: bool,
    allow_fs_write: bool,
    allow_net: bool,
    allow_env: bool,
    allow_process: bool,
    allow_threads: bool,
    audit_caps: bool,
    stats: bool,
    limit_mem: Option<usize>,
    dry_run: bool,
    fs_read_roots: Vec<std::path::PathBuf>,
    fs_write_roots: Vec<std::path::PathBuf>,
    file: String,
    /// Everything after the file, handed to the `args()` builtin.
    script_args: Vec<String>,
}

fn parse_u64(flag: &str, v: &str) -> Result<u64, String> {
    v.parse::<u64>()
        .map_err(|_| format!("invalid value for {}: '{}'", flag, v))
}

/// Parse `[--json] [--limit-ops N] [--timeout MS] [--sandbox|--allow-fs|--allow-net] <file> [args...]`.
/// Flags must precede the file; everything after the file is a script argument.
fn parse_run_args(rest: &[String]) -> Result<RunOpts, String> {
    let mut opts = RunOpts::default();
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if !opts.file.is_empty() {
            opts.script_args.push(a.clone());
            i += 1;
            continue;
        }
        match a.as_str() {
            "--json" => opts.json = true,
            "--coverage" => opts.coverage = true,
            "--sandbox" => opts.sandbox = true,
            "--allow-fs" => opts.allow_fs = true,
            "--allow-fs-read" => opts.allow_fs_read = true,
            "--allow-fs-write" => opts.allow_fs_write = true,
            "--allow-net" => opts.allow_net = true,
            "--allow-env" => opts.allow_env = true,
            "--allow-process" => opts.allow_process = true,
            "--allow-threads" => opts.allow_threads = true,
            "--audit-caps" => opts.audit_caps = true,
            "--stats" => opts.stats = true,
            "--dry-run" => opts.dry_run = true,
            "--limit-mem" => {
                i += 1;
                let v = rest.get(i).ok_or("--limit-mem requires a value")?;
                opts.limit_mem = Some(parse_u64("--limit-mem", v)? as usize);
            }
            _ if a.starts_with("--limit-mem=") => {
                opts.limit_mem =
                    Some(parse_u64("--limit-mem", &a["--limit-mem=".len()..])? as usize);
            }
            _ if a.starts_with("--allow-fs-read=") => {
                let d = &a["--allow-fs-read=".len()..];
                if d.is_empty() {
                    return Err("--allow-fs-read= requires a directory path".to_string());
                }
                opts.allow_fs_read = true;
                opts.fs_read_roots.push(std::path::PathBuf::from(d));
            }
            _ if a.starts_with("--allow-fs-write=") => {
                let d = &a["--allow-fs-write=".len()..];
                if d.is_empty() {
                    return Err("--allow-fs-write= requires a directory path".to_string());
                }
                opts.allow_fs_write = true;
                opts.fs_write_roots.push(std::path::PathBuf::from(d));
            }
            "--limit-ops" => {
                i += 1;
                let v = rest.get(i).ok_or("--limit-ops requires a value")?;
                opts.limit_ops = Some(parse_u64("--limit-ops", v)?);
            }
            "--timeout" => {
                i += 1;
                let v = rest.get(i).ok_or("--timeout requires a value")?;
                opts.timeout_ms = Some(parse_u64("--timeout", v)?);
            }
            "--" => {
                // End of flags: the next token is the file, the rest script args.
                i += 1;
                if let Some(f) = rest.get(i) {
                    opts.file = f.clone();
                }
            }
            _ if a.starts_with("--limit-ops=") => {
                opts.limit_ops =
                    Some(parse_u64("--limit-ops", &a["--limit-ops=".len()..])?);
            }
            _ if a.starts_with("--timeout=") => {
                opts.timeout_ms = Some(parse_u64("--timeout", &a["--timeout=".len()..])?);
            }
            _ if a.starts_with("--") || (a.starts_with('-') && a.len() > 1) => {
                return Err(format!("unknown flag '{}'", a));
            }
            _ => opts.file = a.clone(),
        }
        i += 1;
    }
    if opts.file.is_empty() {
        return Err(
            "usage: nova run [--json] [--coverage] [--limit-ops N] [--limit-mem B] [--timeout MS] [--dry-run] [--sandbox|--allow-fs|--allow-fs-read[=DIR]|--allow-fs-write[=DIR]|--allow-net] <file>"
                .to_string(),
        );
    }
    Ok(opts)
}

/// Apply the capability flags for this run. `--sandbox` drops to least
/// privilege (all 6 capabilities denied); explicit `--allow-*` flags grant
/// individual capabilities. `--audit-caps` enables observable event recording.
fn apply_caps(opts: &RunOpts) {
    if opts.audit_caps {
        capabilities::set_audit_enabled(true);
    }
    let any_cap = opts.sandbox
        || opts.allow_fs
        || opts.allow_fs_read
        || opts.allow_fs_write
        || opts.allow_net
        || opts.allow_env
        || opts.allow_process
        || opts.allow_threads;
    if !any_cap {
        return;
    }
    let mut caps = capabilities::get();
    if opts.sandbox {
        caps = capabilities::Caps::none();
    }
    if opts.allow_fs {
        caps.fs_read = true;
        caps.fs_write = true;
    }
    if opts.allow_fs_read {
        caps.fs_read = true;
    }
    if opts.allow_fs_write {
        caps.fs_write = true;
    }
    if opts.allow_net {
        caps.net_connect = true;
    }
    if opts.allow_env {
        caps.env_read = true;
    }
    if opts.allow_process {
        caps.process_spawn = true;
    }
    if opts.allow_threads {
        caps.threads_create = true;
    }
    capabilities::set(caps);
}

/// A VM configured from the run flags (op/mem budget, deadline, scoped caps, dry-run).
fn vm_for(opts: &RunOpts) -> vm::VM {
    let mut machine = vm::VM::new();
    // Propagate CLI capability flags (`--sandbox`, `--allow-*`, `--audit-caps`)
    // into this VM's per-VM CapContext (VM::new starts from env vars).
    machine.set_capabilities(capabilities::get());
    if opts.audit_caps {
        machine.set_audit_caps(true);
    }
    if let Some(n) = opts.limit_ops {
        machine.set_op_limit(Some(n));
    }
    if let Some(b) = opts.limit_mem.or_else(|| {
        env::var("NOVA_LIMIT_MEM")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
    }) {
        machine.set_mem_limit(Some(b));
    }
    if let Some(ms) = opts.timeout_ms {
        if let Some(deadline) = Instant::now().checked_add(Duration::from_millis(ms)) {
            machine.set_deadline(Some(deadline));
        }
    }
    if !opts.fs_read_roots.is_empty() {
        machine.set_fs_read_roots(opts.fs_read_roots.clone());
    }
    if !opts.fs_write_roots.is_empty() {
        machine.set_fs_write_roots(opts.fs_write_roots.clone());
    }
    let dry = opts.dry_run || env::var("NOVA_DRY_RUN").ok().as_deref() == Some("1");
    if dry {
        machine.set_dry_run(true);
    }
    machine
}

/// Print the `nova run --coverage` text report: the per-line table for the
/// entry chunk plus the file-wide line and branch summaries.
fn print_coverage_text(program: &bytecode::Program) {
    let main = &program.chunks[0];
    print!("{}", vm::coverage::render_line_table(&main.name, &main.lines));
    println!("{}", vm::coverage::summary_text());
    println!("{}", vm::coverage::branch_summary_text());
}

/// Per-branch detail rows for the JSON coverage object: one object per
/// conditional-jump site (`taken` vs `not_taken` outcomes).
fn branch_details_json() -> String {
    let rows: Vec<String> = vm::coverage::branch_report()
        .iter()
        .map(|b| {
            format!(
                "{{\"chunk\":\"{}\",\"ip\":{},\"target\":{},\"line\":{},\"taken\":{},\"not_taken\":{}}}",
                json_escape(&b.chunk),
                b.ip,
                b.target,
                b.line,
                b.taken,
                b.not_taken
            )
        })
        .collect();
    format!("[{}]", rows.join(","))
}

/// JSON variant of the coverage report: one object with the summary and the
/// entry chunk's per-line counts (`count: null` = never executed), the
/// branch summary and the per-branch detail array.
fn print_coverage_json(program: &bytecode::Program) {
    let main = &program.chunks[0];
    let mut rows: Vec<String> = Vec::new();
    for (line, count) in vm::coverage::line_counts(&main.name, &main.lines) {
        if count > 0 {
            rows.push(format!("{{\"line\":{},\"count\":{}}}", line, count));
        } else {
            rows.push(format!("{{\"line\":{},\"count\":null}}", line));
        }
    }
    let (c, t) = vm::coverage::summary();
    let (bc, bt) = vm::coverage::branch_summary();
    println!(
        "{{\"ok\":true,\"covered\":{},\"total\":{},\"percent\":{:.3},\"lines\":[{}],\"branches\":{{\"covered\":{},\"total\":{},\"percent\":{:.3}}},\"branch_details\":{}}}",
        c,
        t,
        vm::coverage::pct(c, t),
        rows.join(","),
        bc,
        bt,
        vm::coverage::pct(bc, bt),
        branch_details_json()
    );
}

#[derive(Default)]
struct RunStats {
    ops: u64,
    duration_ms: u64,
    chunks: usize,
    functions: usize,
    instructions: usize,
    warnings: Vec<typecheck::Diagnostic>,
    audit_json: Option<String>,
    dry_run_json: Option<String>,
    dry_run_text: Option<String>,
}

fn run_source_opts(src: &str, opts: &RunOpts) -> (Result<(), String>, RunStats) {
    let started = Instant::now();
    let mut stats = RunStats::default();
    let mut machine = vm_for(opts);
    let use_cap_ctx = opts.dry_run
        || !opts.fs_read_roots.is_empty()
        || !opts.fs_write_roots.is_empty()
        || env::var("NOVA_DRY_RUN").ok().as_deref() == Some("1");
    let (program, warnings) = match compile_source_with_caps(
        src,
        std::path::Path::new("."),
        Some("<eval>"),
        if use_cap_ctx { Some(machine.cap_context()) } else { None },
    ) {
        Ok(v) => v,
        Err(e) => {
            stats.duration_ms = started.elapsed().as_millis() as u64;
            return (Err(e), stats);
        }
    };
    stats.chunks = program.chunks.len();
    stats.functions = program.functions.len();
    stats.instructions = program.chunks.iter().map(|c| c.code.len()).sum();
    stats.warnings = warnings;
    let result = machine.run_program(&program);
    stats.ops = machine.ops_executed();
    stats.duration_ms = started.elapsed().as_millis() as u64;
    if opts.audit_caps {
        stats.audit_json = Some(machine.audit_caps_json());
    }
    if use_cap_ctx && (opts.dry_run || env::var("NOVA_DRY_RUN").ok().as_deref() == Some("1")) {
        stats.dry_run_json = Some(machine.dry_run_json());
        stats.dry_run_text = Some(machine.dry_run_summary_text());
    }
    (result, stats)
}

fn run_path_opts(path: &str, opts: &RunOpts) -> (Result<(), String>, RunStats) {
    let started = Instant::now();
    let mut stats = RunStats::default();
    let mut machine = vm_for(opts);
    let use_cap_ctx = opts.dry_run
        || !opts.fs_read_roots.is_empty()
        || !opts.fs_write_roots.is_empty()
        || env::var("NOVA_DRY_RUN").ok().as_deref() == Some("1");
    let (program, source, warnings) = match if is_bytecode_path(path) {
        serialize::decode_file(path).map(|p| (p, None, Vec::new()))
    } else {
        read_file_res(path).and_then(|src| {
            compile_source_with_caps(
                &src,
                base_of(path),
                Some(path),
                if use_cap_ctx { Some(machine.cap_context()) } else { None },
            )
            .map(|(p, w)| (p, Some(src), w))
        })
    } {
        Ok(v) => v,
        Err(e) => {
            stats.duration_ms = started.elapsed().as_millis() as u64;
            return (Err(e), stats);
        }
    };
    stats.chunks = program.chunks.len();
    stats.functions = program.functions.len();
    stats.instructions = program.chunks.iter().map(|c| c.code.len()).sum();
    stats.warnings = warnings;
    let instrumented = opts.coverage || opts.profile;
    if instrumented {
        vm::coverage::reset();
        vm::coverage::enable();
    }
    let result = machine.run_program(&program);
    stats.ops = machine.ops_executed();
    stats.duration_ms = started.elapsed().as_millis() as u64;
    if opts.audit_caps {
        stats.audit_json = Some(machine.audit_caps_json());
    }
    if use_cap_ctx && (opts.dry_run || env::var("NOVA_DRY_RUN").ok().as_deref() == Some("1")) {
        stats.dry_run_json = Some(machine.dry_run_json());
        stats.dry_run_text = Some(machine.dry_run_summary_text());
    }
    if instrumented {
        vm::coverage::disable();
        if opts.profile {
            print!(
                "{}",
                vm::coverage::render_profile(20, source.as_deref(), machine.ops_executed())
            );
        } else if opts.json {
            if result.is_ok() {
                print_coverage_json(&program);
            }
        } else {
            print_coverage_text(&program);
        }
        vm::coverage::reset();
    }
    (result, stats)
}

/// Report a `run` outcome. In JSON mode stdout gets one envelope line; exit
/// codes are unchanged.
fn report_run(result: Result<(), String>, json: bool) -> i32 {
    report_run_stats(result, json, None, &RunStats::default(), false)
}

fn report_run_stats(
    result: Result<(), String>,
    json: bool,
    file: Option<&str>,
    stats: &RunStats,
    audit_caps: bool,
) -> i32 {
    let perms_fragment = if audit_caps {
        let j = stats
            .audit_json
            .clone()
            .unwrap_or_else(capabilities::audit_json);
        format!(",\"permissions\":{}", j)
    } else {
        String::new()
    };
    let warnings_fragment = if stats.warnings.is_empty() {
        String::new()
    } else {
        format!(",\"warnings\":{}", warnings_json_array(&stats.warnings))
    };
    let dry_run_fragment = match &stats.dry_run_json {
        Some(dj) => format!(",\"dry_run\":{}", dj),
        None => String::new(),
    };
    match result {
        Ok(()) => {
            if json {
                let f = match file {
                    Some(p) => format!("\"{}\"", json_escape(p)),
                    None => "null".to_string(),
                };
                println!(
                    "{{\"ok\":true,\"status\":\"success\",\"summary\":{{\"file\":{},\"chunks\":{},\"functions\":{},\"instructions\":{},\"exit_code\":0}},\"resources\":{{\"ops\":{},\"duration_ms\":{}}}{}{}{}}}",
                    f, stats.chunks, stats.functions, stats.instructions, stats.ops, stats.duration_ms, perms_fragment, warnings_fragment, dry_run_fragment
                );
            } else {
                if audit_caps {
                    let j = stats
                        .audit_json
                        .clone()
                        .unwrap_or_else(capabilities::audit_json);
                    eprintln!("permissions: {}", j);
                }
                if let Some(txt) = &stats.dry_run_text {
                    eprintln!("{}", txt);
                }
            }
            0
        }
        Err(e) => {
            if json {
                let code = diagnostics::code_for(&e);
                let kind = diagnostics::kind_for(code, &e);
                println!(
                    "{{\"ok\":false,\"status\":\"{}\",\"error\":{},\"resources\":{{\"ops\":{},\"duration_ms\":{}}}{}{}}}",
                    kind,
                    diagnostics::error_json_rich(&e, file),
                    stats.ops,
                    stats.duration_ms,
                    perms_fragment,
                    dry_run_fragment
                );
            } else {
                eprintln!("error: {}", e);
                if audit_caps {
                    let j = stats
                        .audit_json
                        .clone()
                        .unwrap_or_else(capabilities::audit_json);
                    eprintln!("permissions: {}", j);
                }
                if let Some(txt) = &stats.dry_run_text {
                    eprintln!("{}", txt);
                }
            }
            1
        }
    }
}

/// [`report_run_stats`] for a parsed `run`: with `--coverage --json` the
/// coverage object already carries `"ok":true`, so success prints nothing extra
/// and stdout stays a single JSON object.
fn report_run_opts(result: Result<(), String>, stats: &RunStats, opts: &RunOpts) -> i32 {
    if opts.coverage && opts.json && result.is_ok() {
        return 0;
    }
    let code = report_run_stats(result, opts.json, Some(&opts.file), stats, opts.audit_caps);
    if opts.stats && !opts.json {
        eprintln!(
            "stats: ops={} duration_ms={} chunks={} functions={} instructions={}",
            stats.ops, stats.duration_ms, stats.chunks, stats.functions, stats.instructions
        );
    }
    code
}

fn run_path(path: &str) -> i32 {
    let (res, stats) = run_path_opts(path, &RunOpts::default());
    report_run_stats(res, false, Some(path), &stats, false)
}

fn load_for_inspection(path: &str) -> Result<bytecode::Program, String> {
    if is_bytecode_path(path) {
        serialize::decode_file(path)
    } else {
        let src = read_file_res(path)?;
        compile_source(&src, base_of(path))
    }
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Failure envelope shared by the JSON modes: the `error` member is the
/// diagnostics module's own single-line JSON object.
fn error_envelope(message: &str) -> String {
    let code = diagnostics::code_for(message);
    let kind = diagnostics::kind_for(code, message);
    format!(
        "{{\"ok\":false,\"status\":\"{}\",\"error\":{}}}",
        kind,
        diagnostics::error_json_rich(message, None)
    )
}

/// Mnemonic of an opcode: the Debug form with its operands stripped
/// (`Const(3)` -> `Const`, `MakeClosure(1, 2)` -> `MakeClosure`).
fn op_mnemonic(op: &bytecode::Op) -> String {
    let debug = format!("{:?}", op);
    debug.split('(').next().unwrap_or("?").to_string()
}

fn disasm_json(program: &bytecode::Program) -> String {
    let mut chunks: Vec<String> = Vec::with_capacity(program.chunks.len());
    for ch in &program.chunks {
        let mut code: Vec<String> = Vec::with_capacity(ch.code.len());
        for (ip, op) in ch.code.iter().enumerate() {
            let line = ch.lines.get(ip).copied().unwrap_or(0);
            code.push(format!(
                "{{\"ip\":{},\"op\":\"{}\",\"line\":{}}}",
                ip,
                json_escape(&op_mnemonic(op)),
                line
            ));
        }
        chunks.push(format!(
            "{{\"name\":\"{}\",\"arity\":{},\"nlocals\":{},\"code\":[{}]}}",
            json_escape(&ch.name),
            ch.arity,
            ch.nlocals,
            code.join(",")
        ));
    }
    format!("{{\"chunks\":[{}]}}", chunks.join(","))
}

// ---------------------------------------------------------------------------

fn main() {
    let mut args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        print_usage();
        exit(1);
    }

    // Global `--typecheck[=MODE]` flag (CLI > NOVA_TYPECHECK > nova.toml > dynamic).
    let mut cli_mode: Option<typecheck::Mode> = None;
    {
        let mut i = if args[1].starts_with('-') { 1 } else { 2 };
        while i < args.len() {
            let a = args[i].clone();
            if a == "--" {
                break;
            }
            if a == "--typecheck" {
                cli_mode = Some(typecheck::Mode::Gradual);
                args.remove(i);
                continue;
            }
            if let Some(rest) = a.strip_prefix("--typecheck=") {
                match typecheck::Mode::parse(rest) {
                    Some(m) => cli_mode = Some(m),
                    None => {
                        eprintln!(
                            "error: unknown typecheck mode '{}' (expected dynamic, gradual or strict)",
                            rest
                        );
                        exit(1);
                    }
                }
                args.remove(i);
                continue;
            }
            if a.starts_with("--") {
                if matches!(
                    a.as_str(),
                    "--limit-ops" | "--limit-mem" | "--timeout" | "--runs" | "--filter" | "-o"
                ) {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if a == "-e" {
                i += 2;
                continue;
            }
            if a.starts_with('-') && a.len() > 1 {
                i += 1;
                continue;
            }
            break;
        }
    }
    if let Some(m) = cli_mode {
        typecheck::set_cli_mode(m);
    }

    // User arguments for the `args()` builtin: everything after the script.
    // `run` sets this itself once the file position is known (flags may come
    // first); every other command passes its own trailing arguments.
    if args.len() < 2 {
        print_usage();
        exit(1);
    }
    if args[1] != "run" && args[1] != "eval" && args[1] != "-e" {
        builtins_io::set_argv(args.iter().skip(2).cloned().collect());
    }

    let code = match args[1].as_str() {
        "agent" | "jobs" | "memory" | "flow" | "tools" | "ai" | "plan" | "apply" | "undo" | "recover" | "fix" => agent::cli(&args[1..]),
        "eval" | "-e" => {
            let mut opts_args = args[2..].to_vec();
            if opts_args.is_empty() {
                report_run(
                    Err("usage: nova eval [flags] <code>".to_string()),
                    false,
                )
            } else {
                match parse_run_args(&opts_args) {
                    Ok(mut opts) => {
                        let code_src = std::mem::take(&mut opts.file);
                        opts.file = "<eval>".to_string();
                        builtins_io::set_argv(opts.script_args.clone());
                        apply_caps(&opts);
                        let (result, stats) = run_source_opts(&code_src, &opts);
                        report_run_opts(result, &stats, &opts)
                    }
                    Err(e) => {
                        let want_json = opts_args.iter().any(|a| a == "--json");
                        opts_args.clear();
                        report_run(Err(e), want_json)
                    }
                }
            }
        }
        "new" => cli_dx::run_new(&args[2..]),
        "doctor" => cli_dx::run_doctor(&args[2..], VERSION),
        "completions" => cli_dx::run_completions(&args[2..]),
        "run" => match parse_run_args(&args[2..]) {
            Ok(opts) => {
                builtins_io::set_argv(opts.script_args.clone());
                apply_caps(&opts);
                let (result, stats) = run_path_opts(&opts.file, &opts);
                report_run_opts(result, &stats, &opts)
            }
            Err(e) => report_run(Err(e), args[2..].iter().any(|a| a == "--json")),
        },
        "profile" => {
            let Some(path) = args.get(2) else {
                eprintln!("usage: nova profile <file>");
                exit(1);
            };
            let opts = RunOpts {
                profile: true,
                file: path.clone(),
                ..RunOpts::default()
            };
            let (res, stats) = run_path_opts(path, &opts);
            report_run_stats(res, false, Some(path), &stats, false)
        }
        "check" => {
            let json = args.iter().any(|a| a == "--json");
            let Some(path) = args[2..].iter().find(|a| !a.starts_with("--")) else {
                eprintln!("usage: nova check [--json] <file.nova>");
                exit(1);
            };
            let check_res = read_file_res(path)
                .map_err(|e| {
                    vec![typecheck::Diagnostic {
                        code: diagnostics::code_for(&e),
                        severity: typecheck::Severity::Error,
                        line: 1,
                        col: 1,
                        message: e,
                        hint: "",
                        file: Some(path.clone()),
                    }]
                })
                .and_then(|src| {
                let tokens = lexer::lex(&src).map_err(|e| {
                    let msg = e.strip_prefix("line ").and_then(|r| r.split_once(": ").map(|(_, m)| m.to_string())).unwrap_or_else(|| e.clone());
                    let ln = e.strip_prefix("line ").and_then(|r| r.split(':').next()).and_then(|n| n.parse().ok()).unwrap_or(1);
                    vec![typecheck::Diagnostic {
                        code: diagnostics::code_for(&e),
                        severity: typecheck::Severity::Error,
                        line: ln,
                        col: 1,
                        message: msg,
                        hint: "",
                        file: Some(path.clone()),
                    }]
                })?;
                let stmts = parser::parse_program(tokens).map_err(|e| {
                    let msg = e.strip_prefix("line ").and_then(|r| r.split_once(": ").map(|(_, m)| m.to_string())).unwrap_or_else(|| e.clone());
                    let ln = e.strip_prefix("line ").and_then(|r| r.split(':').next()).and_then(|n| n.parse().ok()).unwrap_or(1);
                    vec![typecheck::Diagnostic {
                        code: diagnostics::code_for(&e),
                        severity: typecheck::Severity::Error,
                        line: ln,
                        col: 1,
                        message: msg,
                        hint: "",
                        file: Some(path.clone()),
                    }]
                })?;
                let stmts = modules::expand(stmts, base_of(path)).map_err(|e| vec![typecheck::Diagnostic {
                    code: diagnostics::code_for(&e),
                    severity: typecheck::Severity::Error,
                    line: 1,
                    col: 1,
                    message: e,
                    hint: "",
                    file: Some(path.clone()),
                }])?;
                let mode = typecheck::effective_mode();
                if mode != typecheck::Mode::Dynamic {
                    let mut diags = typecheck::check_with_file(&stmts, mode, Some(path));
                    if !diags.is_empty() {
                        typecheck::resolve_columns(&src, &mut diags);
                        return Err(diags);
                    }
                }
                let mut warnings = typecheck::warnings_with_file(&stmts, Some(path));
                typecheck::resolve_columns(&src, &mut warnings);
                let mut program = compiler::compile(&stmts).map_err(|e| vec![typecheck::Diagnostic {
                    code: diagnostics::code_for(&e),
                    severity: typecheck::Severity::Error,
                    line: 1,
                    col: 1,
                    message: e,
                    hint: "",
                    file: Some(path.clone()),
                }])?;
                if env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
                    optimizer::optimize(&mut program);
                }
                Ok((program, warnings))
            });
            match check_res {
                Ok((program, warnings)) => {
                    let ins: usize = program.chunks.iter().map(|c| c.code.len()).sum();
                    if json {
                        if warnings.is_empty() {
                            println!(
                                "{{\"ok\":true,\"chunks\":{},\"functions\":{},\"instructions\":{}}}",
                                program.chunks.len(),
                                program.functions.len(),
                                ins
                            );
                        } else {
                            println!(
                                "{{\"ok\":true,\"chunks\":{},\"functions\":{},\"instructions\":{},\"warnings\":{}}}",
                                program.chunks.len(),
                                program.functions.len(),
                                ins,
                                warnings_json_array(&warnings)
                            );
                        }
                    } else {
                        for w in &warnings {
                            eprintln!("warning: {}", w.text());
                        }
                        println!(
                            "ok: {} chunk(s), {} function(s), {} instruction(s)",
                            program.chunks.len(),
                            program.functions.len(),
                            ins
                        );
                    }
                    0
                }
                Err(diags) => {
                    if json {
                        let first_msg = if diags[0].code.starts_with("E08") {
                            diags[0].text()
                        } else {
                            diags[0].message.clone()
                        };
                        let code = diagnostics::code_for(&first_msg);
                        let kind = diagnostics::kind_for(code, &first_msg);
                        println!(
                            "{{\"ok\":false,\"status\":\"{}\",\"error\":{},\"diagnostics\":{}}}",
                            kind,
                            diagnostics::error_json_rich(&first_msg, Some(path)),
                            diags_json_array(&diags)
                        );
                    } else {
                        for d in &diags {
                            if d.code.starts_with("E08") || d.message.starts_with("line ") {
                                eprintln!("error: {}", if d.code.starts_with("E08") { d.text() } else { d.message.clone() });
                            } else {
                                eprintln!("error: line {}: {}", d.line, d.message);
                            }
                        }
                    }
                    1
                }
            }
        }
        "ast" => {
            let Some(path) = args.get(2) else {
                eprintln!("usage: nova ast <file.nova>");
                exit(1);
            };
            let src = read_file(path);
            match lexer::lex(&src).and_then(parser::parse_program) {
                Ok(stmts) => {
                    println!("{:#?}", stmts);
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        "disasm" => {
            let json = args.iter().any(|a| a == "--json");
            let Some(path) = args[2..].iter().find(|a| !a.starts_with("--")) else {
                eprintln!("usage: nova disasm [--json] <file>");
                exit(1);
            };
            match load_for_inspection(path) {
                Ok(program) => {
                    if json {
                        println!("{}", disasm_json(&program));
                    } else {
                        print!("{}", bytecode::disassemble(&program));
                    }
                    0
                }
                Err(e) => {
                    if json {
                        println!("{}", error_envelope(&e));
                    } else {
                        eprintln!("error: {}", e);
                    }
                    1
                }
            }
        }
        "explain" => {
            let Some(code_arg) = args.get(2) else {
                println!("known error codes ({}):", diagnostics::codes().len());
                for (code, title) in diagnostics::codes() {
                    println!("  {}  {}", code, title);
                }
                exit(1);
            };
            match diagnostics::explain(code_arg) {
                Some(text) => {
                    println!("{}", text);
                    0
                }
                None => {
                    eprintln!("unknown error code: {}", code_arg);
                    1
                }
            }
        }
        "mcp" => mcp::run(),
        "dap" => dap::run(),
        "pkg" => pkg::run(&args[2..]),
        "build" => {
            if args.len() < 3 {
                eprintln!("usage: nova build <file.nova> [-o out.novac]");
                exit(1);
            }
            let src = read_file(&args[2]);
            let program = match compile_source(&src, base_of(&args[2])) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("error: {}", e);
                    exit(1);
                }
            };
            let mut out = if args[2].to_ascii_lowercase().ends_with(".nova") {
                format!("{}.novac", &args[2][..args[2].len() - 5])
            } else {
                format!("{}.novac", args[2])
            };
            let mut i = 3;
            while i < args.len() {
                if args[i] == "-o" && i + 1 < args.len() {
                    out = args[i + 1].clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            match serialize::encode_file(&program, &out) {
                Ok(()) => {
                    let sz = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                    println!("built {} ({} bytes)", out, sz);
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        "fmt" => {
            let mut check = false;
            let mut file: Option<String> = None;
            for a in &args[2..] {
                if a == "--check" {
                    check = true;
                } else if file.is_none() {
                    file = Some(a.clone());
                }
            }
            let Some(path) = file else {
                eprintln!("usage: nova fmt [--check] <file.nova>");
                exit(1);
            };
            let src = read_file(&path);
            match fmt::format_source(&src) {
                Ok(formatted) => {
                    if check {
                        if formatted == src {
                            0
                        } else {
                            eprintln!("{}: not formatted", path);
                            1
                        }
                    } else {
                        print!("{}", formatted);
                        0
                    }
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        "test" => {
            let json = args.iter().any(|a| a == "--json");
            let coverage = args.iter().any(|a| a == "--coverage");
            let target = args
                .get(2)
                .map(|s| s.as_str())
                .filter(|s| !s.starts_with("--"));
            testrunner::run_cli(target, json, coverage)
        }
        "doc" => {
            let html = args.iter().any(|a| a == "--html");
            let json = args.iter().any(|a| a == "--json");
            let out = args
                .iter()
                .position(|a| a == "-o")
                .and_then(|i| args.get(i + 1))
                .cloned();
            if html {
                let page = docgen::builtins_html();
                match out {
                    Some(path) => match fs::write(&path, page) {
                        Ok(()) => {
                            println!("wrote {}", path);
                            0
                        }
                        Err(e) => {
                            eprintln!("error: {}", e);
                            1
                        }
                    },
                    None => {
                        print!("{}", page);
                        0
                    }
                }
            } else if json {
                println!("{}", docgen::builtins_json());
                0
            } else {
                print!("{}", docgen::guide_markdown());
                0
            }
        }
        "gen-guide" => {
            let html = args.iter().any(|a| a == "--html");
            let out = args
                .iter()
                .position(|a| a == "-o")
                .and_then(|i| args.get(i + 1))
                .cloned();
            let page = if html {
                docgen::guide_html()
            } else {
                docgen::guide_markdown()
            };
            match out {
                Some(path) => match fs::write(&path, page) {
                    Ok(()) => {
                        println!("wrote {}", path);
                        0
                    }
                    Err(e) => {
                        eprintln!("error: {}", e);
                        1
                    }
                },
                None => {
                    print!("{}", page);
                    0
                }
            }
        }
        "wasm" => {
            let Some(path) = args.get(2) else {
                eprintln!("usage: nova wasm <file.nova> [-o out.wasm]");
                exit(1);
            };
            let program = match load_for_inspection(path) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("error: {}", e);
                    exit(1);
                }
            };
            match codegen_wasm::compile_to_wasm(&program, path) {
                Ok(bytes) => {
                    let out = args
                        .iter()
                        .position(|a| a == "-o")
                        .and_then(|i| args.get(i + 1))
                        .cloned()
                        .unwrap_or_else(|| format!("{}.wasm", path.trim_end_matches(".nova")));
                    match fs::write(&out, &bytes) {
                        Ok(()) => {
                            println!("wasm: wrote {} ({} bytes)", out, bytes.len());
                            0
                        }
                        Err(e) => {
                            eprintln!("error: cannot write '{}': {}", out, e);
                            1
                        }
                    }
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        "bench" => benchcmd::run(&args[2..]),
        "lsp" => lsp::run(),
        "cc" => {
            if args.len() < 3 {
                eprintln!("usage: nova cc <file.nova> [-o out.exe] [--emit-c]");
                exit(1);
            }
            let src = read_file(&args[2]);
            let stmts = match lexer::lex(&src).and_then(parser::parse_program) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: {}", e);
                    exit(1);
                }
            };
            let stmts = match modules::expand(stmts, base_of(&args[2])) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: {}", e);
                    exit(1);
                }
            };
            let c_src = match codegen_c::compile_to_c(&stmts, &args[2]) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("error: {}", e);
                    exit(1);
                }
            };
            let mut out: Option<String> = None;
            let mut emit_c = false;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "-o" && i + 1 < args.len() {
                    out = Some(args[i + 1].clone());
                    i += 2;
                } else if args[i] == "--emit-c" {
                    emit_c = true;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            let src_path = &args[2];
            let stem = if src_path.to_ascii_lowercase().ends_with(".nova") {
                &src_path[..src_path.len() - 5]
            } else {
                src_path.as_str()
            };
            let c_path = format!("{}.c", stem);
            if let Err(e) = fs::write(&c_path, &c_src) {
                eprintln!("error: cannot write '{}': {}", c_path, e);
                exit(1);
            }
            if emit_c {
                println!("cc: wrote {}", c_path);
                0
            } else {
                let exe = out.unwrap_or_else(|| format!("{}.exe", stem));
                let gcc = std::process::Command::new("gcc")
                    .arg("-O2")
                    .arg("-std=c99")
                    .arg("-o")
                    .arg(&exe)
                    .arg(&c_path)
                    .arg("-lm")
                    .output();
                match gcc {
                    Ok(o) if o.status.success() => {
                        println!("cc: built {}", exe);
                        0
                    }
                    Ok(o) => {
                        eprintln!("{}", String::from_utf8_lossy(&o.stderr));
                        eprintln!("error: gcc failed (exit {:?})", o.status.code());
                        1
                    }
                    Err(e) => {
                        eprintln!("error: failed to run gcc: {}", e);
                        1
                    }
                }
            }
        }
        "repl" => repl::run(),
        "version" | "--version" | "-V" => {
            println!("nova {}", VERSION);
            0
        }
        "help" | "--help" | "-h" => {
            print_usage();
            0
        }
        path => run_path(path),
    };

    if code != 0 {
        exit(code);
    }
}
