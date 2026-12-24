//! Language-level tests for the v0.4 I/O and regex builtins (black-box CLI).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn nova_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nova")
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nova_io_lang_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_script(dir: &Path, name: &str, src: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, src).unwrap();
    p
}

fn run_file(path: &Path, extra: &[&str]) -> Output {
    Command::new(nova_bin())
        .arg("run")
        .arg(path)
        .args(extra)
        .output()
        .unwrap()
}

fn stdout_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n")
}

fn stderr_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn file_io_roundtrip() {
    let dir = tmpdir("roundtrip");
    let data = dir.join("data.txt");
    let data_nova = data.to_string_lossy().replace('\\', "\\\\");
    let dir_nova = dir.to_string_lossy().replace('\\', "\\\\");
    let script = write_script(
        &dir,
        "io.nova",
        &format!(
            r#"let p = "{}";
let d = "{}";
write_file(p, "alpha\n");
append_file(p, "beta\n");
print(read_file(p));
print(file_exists(p));
print(list_dir(d));
print(remove_file(p));
print(file_exists(p));
"#,
            data_nova, dir_nova
        ),
    );
    let out = run_file(&script, &[]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert_eq!(
        stdout_of(&out),
        "alpha\nbeta\n\ntrue\n[data.txt, io.nova]\ntrue\nfalse\n"
    );
}

#[test]
fn mkdir_cwd_temp_dir() {
    let dir = tmpdir("dirs");
    let nested = dir.join("a").join("b");
    let nested_nova = nested.to_string_lossy().replace('\\', "\\\\");
    let script = write_script(
        &dir,
        "dirs.nova",
        &format!(
            r#"mkdir("{}");
print(file_exists("{}"));
print(temp_dir() != "");
print(cwd() != "");
"#,
            nested_nova, nested_nova
        ),
    );
    let out = run_file(&script, &[]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert_eq!(stdout_of(&out), "true\ntrue\ntrue\n");
    assert!(nested.exists());
}

#[test]
fn args_builtin_returns_script_arguments() {
    let dir = tmpdir("args");
    let script = write_script(&dir, "args.nova", "print(args());\nprint(len(args()));\n");
    let out = run_file(&script, &["one", "two", "three"]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert_eq!(stdout_of(&out), "[one, two, three]\n3\n");
}

#[test]
fn exit_builtin_sets_status_code() {
    let dir = tmpdir("exit");
    let script = write_script(&dir, "exit.nova", "print(\"before\");\nexit(3);\nprint(\"after\");\n");
    let out = run_file(&script, &[]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(stdout_of(&out), "before\n");
}

#[test]
fn read_line_reads_stdin() {
    let dir = tmpdir("stdin");
    let script = write_script(
        &dir,
        "stdin.nova",
        "let a = read_line();\nlet b = read_line();\nlet c = read_line();\nprint(a);\nprint(b);\nprint(c);\n",
    );
    let mut child = Command::new(nova_bin())
        .arg("run")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"first line\nsecond line\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert_eq!(stdout_of(&out), "first line\nsecond line\nnil\n");
}

#[test]
fn regex_builtins() {
    let dir = tmpdir("regex");
    let script = write_script(
        &dir,
        "re.nova",
        r#"print(re_match("^\\d{3}-\\d{4}$", "555-1234"));
print(re_match("^\\d{3}-\\d{4}$", "55-1234"));
print(re_find("[a-f]+", "zzcafe"));
print(re_find("zzz", "abc"));
print(re_find_all("\\d+", "a1b22c333"));
print(re_replace("(\\w+)\\s+(\\w+)", "hello world", "$2 $1"));
print(re_split("[,;\\s]+", "a, b;c  d"));
print(re_groups("(\\d+)-(\\w+)", "id 42-abc ok"));
print(re_groups("zzz", "abc"));
"#,
    );
    let out = run_file(&script, &[]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert_eq!(
        stdout_of(&out),
        "true\nfalse\ncafe\nnil\n[1, 22, 333]\nworld hello\n[a, b, c, d]\n[42-abc, 42, abc]\nnil\n"
    );
}

#[test]
fn sandbox_env_blocks_file_writes() {
    let dir = tmpdir("sandbox");
    let target = dir.join("blocked.txt");
    let target_nova = target.to_string_lossy().replace('\\', "\\\\");
    let script = write_script(
        &dir,
        "sandbox.nova",
        &format!("write_file(\"{}\", \"x\");\nprint(\"unreachable\");\n", target_nova),
    );
    let out = Command::new(nova_bin())
        .arg("run")
        .arg(&script)
        .env("NOVA_SANDBOX", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_of(&out).contains("disabled by NOVA_SANDBOX"));
    assert!(!target.exists());
}

#[test]
fn sandbox_blocks_imports_and_host_metadata() {
    let dir = tmpdir("sandbox2");
    let script = write_script(
        &dir,
        "imp.nova",
        "import \"lib.nova\";\nprint(\"unreachable\");\n",
    );
    write_script(&dir, "lib.nova", "let x = 1;\n");
    let out = Command::new(nova_bin())
        .arg("run")
        .arg("--sandbox")
        .arg(&script)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = stderr_of(&out);
    assert!(err.contains("disabled by NOVA_SANDBOX"), "stderr: {}", err);

    for src in [
        "print(env_all());\n",
        "print(env(\"PATH\"));\n",
        "print(path_absolute(\".\"));\n",
        "print(file_exists(\"x\"));\n",
        "print(temp_dir());\n",
        "print(cwd());\n",
    ] {
        let s = write_script(&dir, "meta.nova", src);
        let out = Command::new(nova_bin())
            .arg("run")
            .arg("--sandbox")
            .arg(&s)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "src={} out={}", src, stdout_of(&out));
        assert!(
            stderr_of(&out).contains("disabled by NOVA_SANDBOX"),
            "src={} stderr={}",
            src,
            stderr_of(&out)
        );
    }
}

#[test]
fn check_with_sandbox_env_blocks_imports() {
    let dir = tmpdir("check_sandbox");
    write_script(&dir, "lib.nova", "let x = 1;\n");
    let script = write_script(&dir, "imp.nova", "import \"lib.nova\";\nprint(1);\n");
    let out = Command::new(nova_bin())
        .arg("check")
        .arg(&script)
        .env("NOVA_SANDBOX", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = stderr_of(&out);
    assert!(err.contains("disabled by NOVA_SANDBOX"), "stderr: {}", err);
}

#[test]
fn missing_file_error_is_clean() {
    let dir = tmpdir("missing");
    let script = write_script(
        &dir,
        "missing.nova",
        "print(read_file(\"Z:\\\\nope\\\\nope.txt\"));\n",
    );
    let out = run_file(&script, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_of(&out).contains("read_file: cannot read"));
    assert!(!stderr_of(&out).contains("panicked"));
}
