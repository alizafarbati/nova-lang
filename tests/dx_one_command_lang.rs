//! Tests for one-command DX features: `nova eval`/`-e`, `nova new`, `nova doctor`,
//! `nova completions`, and `scripts/install.ps1` (dry-run + isolated local install).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const EXE: &str = env!("CARGO_BIN_EXE_nova");
static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "nova_dx_{}_{}_{}",
            std::process::id(),
            tag,
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir { path: p }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn eval_and_short_flag_run_inline_code_with_flags() {
    let out = Command::new(EXE)
        .args(["-e", "print(\"  hi  \".trim().upper());"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "HI");

    let out = Command::new(EXE)
        .args([
            "eval",
            "--typecheck=strict",
            "--json",
            "let x: int = 2 + 3; print(x);",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stdout={} stderr={}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("5") && s.contains("\"ok\":true"), "{s}");

    // Dry-run works inline without touching disk.
    let dir = TempDir::new("eval_dry");
    let target = dir.path.join("nope.txt");
    let esc = target.to_string_lossy().replace('\\', "\\\\");
    let out = Command::new(EXE)
        .args([
            "eval",
            "--sandbox",
            "--dry-run",
            "--json",
            &format!("write_file(\"{}\", \"x\");", esc),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"op\":\"create\""));
    assert!(!target.exists());

    // Missing code fails cleanly.
    let bad = Command::new(EXE).arg("eval").output().unwrap();
    assert!(!bad.status.success());
}

#[test]
fn new_scaffolds_runnable_and_testable_project() {
    let dir = TempDir::new("new");
    let proj = dir.path.join("my_app");
    let out = Command::new(EXE)
        .args(["new", &proj.to_string_lossy()])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(proj.join("nova.toml").exists());
    assert!(proj.join("src/main.nova").exists());
    assert!(proj.join("tests/main_test.nova").exists());
    assert!(proj.join(".gitignore").exists());

    // Run scaffolded app.
    let run = Command::new(EXE)
        .current_dir(&proj)
        .args(["run", "src/main.nova"])
        .output()
        .unwrap();
    assert!(run.status.success(), "stderr: {}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "Hello, NOVA!");

    // Run scaffolded tests.
    let tst = Command::new(EXE)
        .current_dir(&proj)
        .arg("test")
        .output()
        .unwrap();
    assert!(tst.status.success(), "stdout={} stderr={}", String::from_utf8_lossy(&tst.stdout), String::from_utf8_lossy(&tst.stderr));

    // Refuses to overwrite non-empty directory.
    let dup = Command::new(EXE)
        .args(["new", &proj.to_string_lossy()])
        .output()
        .unwrap();
    assert!(!dup.status.success());
}

#[test]
fn doctor_reports_environment_and_json() {
    let txt = Command::new(EXE).arg("doctor").output().unwrap();
    assert!(txt.status.success(), "stderr: {}", String::from_utf8_lossy(&txt.stderr));
    let s = String::from_utf8_lossy(&txt.stdout);
    assert!(s.contains("nova doctor"), "{s}");
    assert!(s.contains("on PATH:"), "{s}");

    let js = Command::new(EXE).args(["doctor", "--json"]).output().unwrap();
    assert!(js.status.success());
    let j = String::from_utf8_lossy(&js.stdout);
    assert!(j.contains("\"ok\":true"), "{j}");
    assert!(j.contains("\"on_path\":"), "{j}");
    assert!(j.contains("\"tools\":["), "{j}");
}

#[test]
fn completions_emit_valid_scripts_for_all_shells() {
    for (sh, needle) in [
        ("powershell", "Register-ArgumentCompleter"),
        ("bash", "complete -F _nova_completions nova"),
        ("zsh", "#compdef nova"),
        ("fish", "complete -c nova"),
    ] {
        let out = Command::new(EXE).args(["completions", sh]).output().unwrap();
        assert!(out.status.success(), "{sh}: {}", String::from_utf8_lossy(&out.stderr));
        let body = String::from_utf8_lossy(&out.stdout);
        assert!(body.contains(needle), "{sh}: missing {needle}");
        assert!(body.contains("doctor") && body.contains("completions"), "{sh}");
    }

    let fish = Command::new(EXE).args(["completions", "fish"]).output().unwrap();
    assert!(fish.status.success());
    let fish_body = String::from_utf8_lossy(&fish.stdout);
    assert!(fish_body.contains("-l 'typecheck' -xa 'dynamic gradual strict'"), "{fish_body}");
    assert!(!fish_body.contains("-l 'typecheck="), "{fish_body}");

    let bad = Command::new(EXE).args(["completions", "tcsh"]).output().unwrap();
    assert!(!bad.status.success());

    #[cfg(windows)]
    {
        let ps = Command::new(EXE).args(["completions", "powershell"]).output().unwrap();
        let script = String::from_utf8_lossy(&ps.stdout).into_owned();
        let check = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "$src = ($input | Out-String); $errs = $null; $null = [System.Management.Automation.Language.Parser]::ParseInput($src, [ref]$null, [ref]$errs); if ($errs.Count -gt 0) { Write-Error ($errs | Out-String); exit 1 }",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        let mut child = check;
        child.stdin.as_mut().unwrap().write_all(script.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "PowerShell completion parse failed: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[cfg(windows)]
#[test]
fn install_ps1_dry_run_and_isolated_local_install() {
    let dir = TempDir::new("install_ps1");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/install.ps1");
    let dry = Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script.to_string_lossy(),
            "-DryRun",
            "-InstallDir",
            &dir.path.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(dry.status.success(), "stderr: {}", String::from_utf8_lossy(&dry.stderr));
    assert!(String::from_utf8_lossy(&dry.stdout).contains("[dry-run]"));

    let dest_dir = dir.path.join("bin");
    let inst = Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script.to_string_lossy(),
            "-LocalPath",
            EXE,
            "-InstallDir",
            &dest_dir.to_string_lossy(),
            "-NoPath",
        ])
        .output()
        .unwrap();
    assert!(inst.status.success(), "stdout={} stderr={}", String::from_utf8_lossy(&inst.stdout), String::from_utf8_lossy(&inst.stderr));
    let installed_exe = dest_dir.join("nova.exe");
    assert!(installed_exe.exists());
    let ver = Command::new(&installed_exe).arg("--version").output().unwrap();
    assert!(ver.status.success());
    assert!(String::from_utf8_lossy(&ver.stdout).starts_with("nova "));
}
