//! v0.3 REPL meta-command tests (black-box, non-TTY pipe mode).

use std::io::Write;
use std::process::{Command, Stdio};

fn nova_in(input: &str) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nova repl");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait nova repl");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn version_and_builtins_commands() {
    let (code, out, _err) = nova_in(":version\n:builtins sha\n:quit\n");
    assert_eq!(code, 0);
    assert!(
        out.contains(concat!("nova ", env!("CARGO_PKG_VERSION"))),
        "stdout:\n{}",
        out
    );
    assert!(out.contains("builtin(s)"), "stdout:\n{}", out);
    assert!(out.contains("sha256"), "stdout:\n{}", out);
    assert!(out.contains("sha1"), "stdout:\n{}", out);
}

#[test]
fn bench_command_prints_timing() {
    let (code, out, err) = nova_in(":bench 1 + 1\n:quit\n");
    assert_eq!(code, 0, "stderr:\n{}", err);
    assert!(out.contains("bench: min"), "stdout:\n{}", out);
    assert!(out.contains("1000 runs"), "stdout:\n{}", out);
}

#[test]
fn save_and_history_and_help() {
    let tmp = std::env::temp_dir().join(format!("nova_repl_save_{}.nova", std::process::id()));
    let tmp_s = tmp.to_string_lossy().replace('\\', "/");
    let script = format!("let q = 7;\n:save {}\n:help\n:quit\n", tmp_s);
    let (code, out, err) = nova_in(&script);
    assert_eq!(code, 0, "stderr:\n{}", err);
    assert!(out.contains("saved 1 input(s)"), "stdout:\n{}", out);
    assert!(out.contains(":bench"), ":help must list new commands:\n{}", out);
    assert!(out.contains(":builtins"), "stdout:\n{}", out);
    let saved = std::fs::read_to_string(&tmp).expect("saved file");
    assert!(saved.contains("let q = 7;"), "saved:\n{}", saved);
    let _ = std::fs::remove_file(&tmp);
}
