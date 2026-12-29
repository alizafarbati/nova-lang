//! One-command developer experience helpers: `nova new`, `nova doctor`, `nova completions`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const COMMANDS: &[&str] = &[
    "run", "eval", "new", "doctor", "completions", "profile", "check", "ast", "disasm",
    "explain", "build", "fmt", "test", "bench", "cc", "wasm", "lsp", "dap", "mcp", "pkg",
    "repl", "doc", "gen-guide", "version", "help",
];

const FLAGS: &[&str] = &[
    "--typecheck=dynamic",
    "--typecheck=gradual",
    "--typecheck=strict",
    "--json",
    "--coverage",
    "--limit-ops",
    "--limit-mem",
    "--timeout",
    "--dry-run",
    "--sandbox",
    "--allow-fs",
    "--allow-fs-read",
    "--allow-fs-write",
    "--allow-net",
    "--allow-env",
    "--allow-process",
    "--allow-threads",
    "--audit-caps",
    "--stats",
    "--check",
    "--filter",
    "--list",
    "--fail-fast",
    "--runs",
    "--compare",
    "--emit-c",
    "--html",
    "-o",
    "-e",
];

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

fn sanitize_pkg_name(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if (c == '-' || c == '_') && !out.ends_with('_') && !out.ends_with('-') {
            out.push(c);
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        "app".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `nova new <dir>` — scaffold a runnable Nova project with config, starter code, and a test.
pub fn run_new(args: &[String]) -> i32 {
    let Some(raw_dir) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("usage: nova new <project-dir>");
        return 1;
    };
    let root = Path::new(raw_dir);
    if root.exists() {
        match fs::read_dir(root) {
            Ok(mut it) => {
                if it.next().is_some() {
                    eprintln!("error: directory '{}' already exists and is not empty", raw_dir);
                    return 1;
                }
            }
            Err(e) => {
                eprintln!("error: cannot inspect '{}': {}", raw_dir, e);
                return 1;
            }
        }
    }

    let pkg_name = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .map(|s| sanitize_pkg_name(&s))
        .unwrap_or_else(|| "app".to_string());

    let src_dir = root.join("src");
    let tests_dir = root.join("tests");
    if let Err(e) = fs::create_dir_all(&src_dir).and_then(|_| fs::create_dir_all(&tests_dir)) {
        eprintln!("error: cannot create project directories in '{}': {}", raw_dir, e);
        return 1;
    }

    let manifest = format!(
        "[package]\nname = \"{}\"\nversion = \"0.1.0\"\n\n[types]\nmode = \"gradual\"\n\n[dependencies]\n",
        pkg_name
    );
    let main_src = concat!(
        "fn greet(name: string) -> string {\n",
        "    return f\"Hello, {name.trim().upper()}!\";\n",
        "}\n\n",
        "print(greet(\"  nova  \"));\n",
    );
    let test_src = concat!(
        "fn add<T>(a: T, b: T) -> T {\n",
        "    return a + b;\n",
        "}\n\n",
        "assert(add(2, 3) == 5, \"2 + 3 should equal 5\");\n",
        "assert(\"  hi  \".trim().upper() == \"HI\", \"UFCS chain failed\");\n",
    );
    let gitignore = "*.novac\n*.wasm\n*.exe\n*.c\nnova_modules/\n";

    let files = [
        (root.join("nova.toml"), manifest.as_str()),
        (src_dir.join("main.nova"), main_src),
        (tests_dir.join("main_test.nova"), test_src),
        (root.join(".gitignore"), gitignore),
    ];
    for (path, content) in files {
        if let Err(e) = fs::write(&path, content) {
            eprintln!("error: cannot write '{}': {}", path.display(), e);
            return 1;
        }
    }

    println!("created Nova project '{}' in {}", pkg_name, raw_dir);
    println!("next:");
    if cfg!(windows) {
        println!("  cd {}; nova run src\\main.nova", raw_dir);
    } else {
        println!("  cd {} && nova run src/main.nova", raw_dir);
    }
    println!("  nova test");
    0
}

struct ToolCheck {
    name: &'static str,
    purpose: &'static str,
    found: bool,
    detail: String,
    hint: &'static str,
}

fn probe_tool(
    name: &'static str,
    candidates: &[&str],
    version_arg: &str,
    purpose: &'static str,
    hint: &'static str,
) -> ToolCheck {
    for &bin in candidates {
        if let Ok(out) = Command::new(bin).arg(version_arg).output() {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout);
                let alt = String::from_utf8_lossy(&out.stderr);
                let first = raw
                    .lines()
                    .chain(alt.lines())
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("available")
                    .trim()
                    .to_string();
                return ToolCheck {
                    name,
                    purpose,
                    found: true,
                    detail: first,
                    hint,
                };
            }
        }
    }
    ToolCheck {
        name,
        purpose,
        found: false,
        detail: "not found".to_string(),
        hint,
    }
}

fn norm_dir(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    if cfg!(windows) {
        s.trim_end_matches('\\').to_ascii_lowercase()
    } else {
        p.to_string_lossy().trim_end_matches('/').to_string()
    }
}

fn exe_on_path(exe_path: &Path) -> bool {
    let Some(dir) = exe_path.parent() else {
        return false;
    };
    let target = norm_dir(dir);
    env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).any(|p| norm_dir(&p) == target))
        .unwrap_or(false)
}

/// `nova doctor [--json]` — inspect Nova environment and optional companion tools.
pub fn run_doctor(args: &[String], version: &str) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let exe_path: PathBuf = env::current_exe().unwrap_or_else(|_| PathBuf::from("nova"));
    let on_path = exe_on_path(&exe_path);

    let checks = vec![
        probe_tool(
            "gcc",
            &["gcc"],
            "--version",
            "native C99 builds (`nova cc`)",
            if cfg!(windows) {
                "winget install BrechtSanders.WinLibs.POSIX.UCRT"
            } else {
                "install gcc via your OS package manager"
            },
        ),
        probe_tool(
            "node",
            &["node"],
            "--version",
            "running `.wasm` modules locally",
            if cfg!(windows) {
                "winget install OpenJS.NodeJS.LTS"
            } else {
                "install Node.js 20+ via your OS package manager"
            },
        ),
        probe_tool(
            "wasmtime",
            &["wasmtime"],
            "--version",
            "optional OS-grade WASI host for `.wasm`",
            "https://wasmtime.dev",
        ),
        probe_tool(
            "git",
            &["git"],
            "--version",
            "git dependencies (`nova pkg add <url>`)",
            if cfg!(windows) {
                "winget install Git.Git"
            } else {
                "install git via your OS package manager"
            },
        ),
        probe_tool(
            "python",
            &["python3", "python"],
            "--version",
            "local HTTP server for `playground/`",
            "https://www.python.org/downloads/",
        ),
        probe_tool(
            "openssl",
            &["openssl"],
            "version",
            "TLS fallback on non-Windows platforms",
            "install openssl via your OS package manager",
        ),
    ];

    if json {
        let items: Vec<String> = checks
            .iter()
            .map(|c| {
                format!(
                    "{{\"tool\":\"{}\",\"found\":{},\"detail\":\"{}\",\"purpose\":\"{}\",\"hint\":\"{}\"}}",
                    json_escape(c.name),
                    c.found,
                    json_escape(&c.detail),
                    json_escape(c.purpose),
                    json_escape(c.hint)
                )
            })
            .collect();
        println!(
            "{{\"ok\":true,\"version\":\"{}\",\"os\":\"{}\",\"arch\":\"{}\",\"exe\":\"{}\",\"on_path\":{},\"tools\":[{}]}}",
            json_escape(version),
            env::consts::OS,
            env::consts::ARCH,
            json_escape(&exe_path.to_string_lossy()),
            on_path,
            items.join(",")
        );
        return 0;
    }

    println!("nova doctor — nova {} ({}/{})", version, env::consts::OS, env::consts::ARCH);
    println!("  exe:     {}", exe_path.display());
    println!(
        "  on PATH: {}",
        if on_path {
            "yes"
        } else {
            "no (run scripts/install.ps1 or scripts/install.sh, or add exe dir to PATH)"
        }
    );
    println!();
    println!("Optional companion tools:");
    for c in &checks {
        if c.found {
            println!("  [ok]      {:<9} {} — {}", c.name, c.detail, c.purpose);
        } else {
            println!("  [missing] {:<9} {} (install: {})", c.name, c.purpose, c.hint);
        }
    }
    println!();
    println!("Note: core `nova run`, `eval`, `check`, `fmt`, `test`, `wasm`, `lsp`, `dap`, `mcp` work with zero companion tools.");
    0
}

/// `nova completions <powershell|bash|zsh|fish>` — emit shell completion script.
pub fn run_completions(args: &[String]) -> i32 {
    let Some(shell) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("usage: nova completions <powershell|bash|zsh|fish>");
        return 1;
    };
    let cmds = COMMANDS.join(" ");
    let flags = FLAGS.join(" ");
    match shell.to_ascii_lowercase().as_str() {
        "powershell" | "pwsh" => {
            let cmd_list = COMMANDS
                .iter()
                .map(|c| format!("'{}'", c))
                .collect::<Vec<_>>()
                .join(", ");
            let flag_list = FLAGS
                .iter()
                .map(|f| format!("'{}'", f))
                .collect::<Vec<_>>()
                .join(", ");
            print!(
                "Register-ArgumentCompleter -Native -CommandName nova,nova.exe -ScriptBlock {{\n\
                 \x20   param($wordToComplete, $commandAst, $cursorPosition)\n\
                 \x20   $commands = @({})\n\
                 \x20   $flags = @({})\n\
                 \x20   $pool = if ($wordToComplete.StartsWith('-')) {{ $flags }} else {{ $commands + $flags }}\n\
                 \x20   $pool | Where-Object {{ $_ -like \"$wordToComplete*\" }} | ForEach-Object {{\n\
                 \x20       [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n\
                 \x20   }}\n\
                 }}\n",
                cmd_list, flag_list
            );
            0
        }
        "bash" => {
            print!(
                "_nova_completions() {{\n\
                 \x20   local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
                 \x20   if [[ \"$COMP_CWORD\" -eq 1 ]]; then\n\
                 \x20       COMPREPLY=( $(compgen -W \"{cmds} {flags}\" -- \"$cur\") )\n\
                 \x20   elif [[ \"$cur\" == -* ]]; then\n\
                 \x20       COMPREPLY=( $(compgen -W \"{flags}\" -- \"$cur\") )\n\
                 \x20   else\n\
                 \x20       COMPREPLY=( $(compgen -f -- \"$cur\") )\n\
                 \x20   fi\n\
                 }}\n\
                 complete -F _nova_completions nova\n"
            );
            0
        }
        "zsh" => {
            print!(
                "#compdef nova\n\
                 _nova() {{\n\
                 \x20   local -a commands flags\n\
                 \x20   commands=({cmds})\n\
                 \x20   flags=({flags})\n\
                 \x20   if (( CURRENT == 2 )); then\n\
                 \x20       compadd -- $commands $flags\n\
                 \x20   elif [[ $words[CURRENT] == -* ]]; then\n\
                 \x20       compadd -- $flags\n\
                 \x20   else\n\
                 \x20       _files\n\
                 \x20   fi\n\
                 }}\n\
                 compdef _nova nova\n"
            );
            0
        }
        "fish" => {
            for c in COMMANDS {
                println!(
                    "complete -c nova -f -n '__fish_use_subcommand' -a '{}'",
                    c
                );
            }
            let mut emitted_typecheck = false;
            for f in FLAGS {
                if f.starts_with("--typecheck=") {
                    if !emitted_typecheck {
                        println!("complete -c nova -l 'typecheck' -xa 'dynamic gradual strict'");
                        emitted_typecheck = true;
                    }
                } else if let Some(long) = f.strip_prefix("--") {
                    println!("complete -c nova -l '{}'", long);
                } else if let Some(short) = f.strip_prefix('-') {
                    println!("complete -c nova -s '{}'", short);
                }
            }
            0
        }
        other => {
            eprintln!(
                "error: unknown shell '{}' (expected powershell, bash, zsh, or fish)",
                other
            );
            1
        }
    }
}
