//! End-to-end tests for Phase 4 (structured agent-runtime JSON envelopes and
//! error kinds) and Phase 5 (6-capability least-privilege sandbox + audit log).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const EXE: &str = env!("CARGO_BIN_EXE_nova");

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = env::temp_dir().join(format!(
            "nova_sec_caps_{}_{}_{}_{}",
            tag,
            std::process::id(),
            seq,
            nanos
        ));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn write(&self, name: &str, content: &str) -> String {
        let p = self.0.join(name);
        fs::write(&p, content).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_nova(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(EXE)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn nova");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn esc_path(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[test]
fn json_envelope_reports_success_summary_and_resources() {
    let dir = TempDir::new("ok");
    let f = dir.write("ok.nova", "let x = 1 + 2;\n");
    let (code, stdout, stderr) = run_nova(&["run", "--json", &f]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let line = stdout.trim();
    assert_eq!(line.lines().count(), 1, "must be single line: {line}");
    assert!(line.contains("\"ok\":true"), "{line}");
    assert!(line.contains("\"status\":\"success\""), "{line}");
    assert!(line.contains("\"summary\":"), "{line}");
    assert!(line.contains("\"resources\":{\"ops\":"), "{line}");
    assert!(line.contains("\"duration_ms\":"), "{line}");
}

#[test]
fn json_envelope_distinguishes_error_kinds_and_fields() {
    let dir = TempDir::new("kinds");

    // compile_error
    let f_comp = dir.write("comp.nova", "let x = ;\n");
    let (c, out, _) = run_nova(&["run", "--json", &f_comp]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"compile_error\""), "{out}");
    assert!(out.contains("\"kind\":\"compile_error\""), "{out}");
    assert!(out.contains("\"line\":1"), "{out}");
    assert!(out.contains("\"suggestion\":"), "{out}");
    assert!(out.contains("\"file\":"), "{out}");

    // type_error (under --typecheck=strict)
    let f_type = dir.write("type.nova", "let x: int = \"bad\";\n");
    let (c, out, _) = run_nova(&["run", "--typecheck=strict", "--json", &f_type]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"type_error\""), "{out}");
    assert!(out.contains("\"code\":\"E0800\""), "{out}");

    // runtime_error
    let f_rt = dir.write("rt.nova", "let x = 1 / 0;\n");
    let (c, out, _) = run_nova(&["run", "--json", &f_rt]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"runtime_error\""), "{out}");
    assert!(out.contains("\"code\":\"E0301\""), "{out}");

    // permission_error
    let f_perm = dir.write("perm.nova", "print(env_all());\n");
    let (c, out, _) = run_nova(&["run", "--sandbox", "--json", &f_perm]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"permission_error\""), "{out}");

    // limit_error
    let f_lim = dir.write("lim.nova", "while true { let x = 1; }\n");
    let (c, out, _) = run_nova(&["run", "--limit-ops", "500", "--json", &f_lim]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"limit_error\""), "{out}");

    // timeout_error
    let f_to = dir.write("to.nova", "while true { let x = 1; }\n");
    let (c, out, _) = run_nova(&["run", "--timeout", "100", "--json", &f_to]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"timeout_error\""), "{out}");
}

#[test]
fn sandbox_separates_fs_read_fs_write_env_and_threads_with_audit() {
    let dir = TempDir::new("caps");
    let data = dir.file("data.txt");
    fs::write(&data, "hello").unwrap();
    let out_file = dir.file("out.txt");

    // 1. --allow-fs-read allows read_file but blocks write_file
    let rd = dir.write(
        "rd.nova",
        &format!("print(read_file(\"{}\"));\n", esc_path(&data)),
    );
    let (c, stdout, stderr) = run_nova(&["run", "--sandbox", "--allow-fs-read", "--audit-caps", &rd]);
    assert_eq!(c, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "hello");
    assert!(stderr.contains("\"capability\":\"fs.read\",\"operation\":\"read_file\",\"allowed\":true"), "{stderr}");

    let wr = dir.write(
        "wr.nova",
        &format!("write_file(\"{}\", \"no\");\n", esc_path(&out_file)),
    );
    let (c, out, _) = run_nova(&["run", "--sandbox", "--allow-fs-read", "--json", "--audit-caps", &wr]);
    assert_eq!(c, 1);
    assert!(!out_file.exists(), "fs.read must NOT permit fs.write");
    assert!(out.contains("\"status\":\"permission_error\""), "{out}");
    assert!(out.contains("\"enforcement\":\"application_level\""), "{out}");
    assert!(out.contains("\"capability\":\"fs.write\",\"operation\":\"write_file\",\"allowed\":false"), "{out}");

    // 2. --allow-fs-write allows write_file but blocks read_file
    let wr_ok = dir.write(
        "wr_ok.nova",
        &format!("write_file(\"{}\", \"yes\");\n", esc_path(&out_file)),
    );
    let (c, _, stderr) = run_nova(&["run", "--sandbox", "--allow-fs-write", &wr_ok]);
    assert_eq!(c, 0, "stderr: {stderr}");
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "yes");

    let (c, out, _) = run_nova(&["run", "--sandbox", "--allow-fs-write", "--json", &rd]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"permission_error\""), "{out}");

    // 3. --sandbox blocks env.read; --allow-env enables it independently
    let env_s = dir.write("env.nova", "let e = env(\"PATH\");\n");
    let (c, out, _) = run_nova(&["run", "--sandbox", "--json", &env_s]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"permission_error\""), "{out}");
    let (c, _, stderr) = run_nova(&["run", "--sandbox", "--allow-env", &env_s]);
    assert_eq!(c, 0, "stderr: {stderr}");

    // 4. --sandbox blocks threads.create; --allow-threads enables it independently
    let thr_s = dir.write("thr.nova", "let h = thread_run(\"return 7;\"); let r = thread_join(h);\n");
    let (c, out, _) = run_nova(&["run", "--sandbox", "--json", &thr_s]);
    assert_eq!(c, 1);
    assert!(out.contains("\"status\":\"permission_error\""), "{out}");
    assert!(out.contains("threads.create"), "{out}");
    let (c, _, stderr) = run_nova(&["run", "--sandbox", "--allow-threads", &thr_s]);
    assert_eq!(c, 0, "stderr: {stderr}");
}
