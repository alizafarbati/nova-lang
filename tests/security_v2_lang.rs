//! End-to-end black-box tests for Item 3 security & agent differentiators:
//! - Directory-scoped `--allow-fs-read=<dir>` and `--allow-fs-write=<dir>`
//! - Hard heap memory cap `--limit-mem` / `NOVA_LIMIT_MEM` (E0317 / `limit_error`)
//! - `--dry-run` virtual FS & network diff overlay (no real disk/network writes)
//! - `nova mcp` `nova_run` `dry_run` and `limit_mem` arguments

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_nova");
static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "nova_sec_v2_{}_{}_{}",
            std::process::id(),
            tag,
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir { path: p }
    }

    fn write(&self, rel: &str, content: &str) -> String {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn path_str(&self, rel: &str) -> String {
        self.path.join(rel).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn nova_esc(s: &str) -> String {
    s.replace('\\', "\\\\")
}

fn run_nova(args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(EXE);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn nova");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn fs_read_root_allows_inside_and_denies_outside_and_traversal() {
    let dir = TempDir::new("fs_read");
    let allow = dir.path.join("allow");
    let other = dir.path.join("allow2");
    fs::create_dir_all(&allow).unwrap();
    fs::create_dir_all(&other).unwrap();
    let ok_file = dir.write("allow/ok.txt", "hello-root");
    let secret = dir.write("allow2/secret.txt", "TOP_SECRET");
    let traversal = format!("{}/../allow2/secret.txt", allow.to_string_lossy());

    let allow_flag = format!("--allow-fs-read={}", allow.to_string_lossy());
    let script_ok = dir.write(
        "read_ok.nova",
        &format!("print(read_file(\"{}\"));\n", nova_esc(&ok_file)),
    );
    let (code, stdout, stderr) = run_nova(&["run", "--sandbox", &allow_flag, &script_ok], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "hello-root");

    for (name, bad) in [("outside", &secret), ("traversal", &traversal)] {
        let script = dir.write(
            &format!("read_bad_{name}.nova"),
            &format!("print(read_file(\"{}\"));\n", nova_esc(bad)),
        );
        let (code, stdout, stderr) =
            run_nova(&["run", "--sandbox", "--json", &allow_flag, &script], &[]);
        assert_eq!(code, 1, "{name} should fail, stdout={stdout} stderr={stderr}");
        assert!(stdout.contains("\"status\":\"permission_error\""), "{name}: {stdout}");
        assert!(!stdout.contains("TOP_SECRET"), "{name} leaked secret");
    }
}

#[test]
fn fs_write_root_allows_inside_and_denies_outside_and_traversal() {
    let dir = TempDir::new("fs_write");
    let allow = dir.path.join("w");
    let other = dir.path.join("w2");
    fs::create_dir_all(&allow).unwrap();
    fs::create_dir_all(&other).unwrap();
    let ok_out = dir.path_str("w/out.txt");
    let bad_out = dir.path_str("w2/escape.txt");
    let trav_out = format!("{}/../w2/escape.txt", allow.to_string_lossy());

    let w_flag = format!("--allow-fs-write={}", allow.to_string_lossy());
    let script_ok = dir.write(
        "write_ok.nova",
        &format!("write_file(\"{}\", \"ok\");\n", nova_esc(&ok_out)),
    );
    let (code, _, stderr) = run_nova(&["run", "--sandbox", &w_flag, &script_ok], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(fs::read_to_string(&ok_out).unwrap(), "ok");

    for (name, bad) in [("outside", &bad_out), ("traversal", &trav_out)] {
        let script = dir.write(
            &format!("write_bad_{name}.nova"),
            &format!("write_file(\"{}\", \"pwn\");\n", nova_esc(bad)),
        );
        let (code, stdout, stderr) =
            run_nova(&["run", "--sandbox", "--json", &w_flag, &script], &[]);
        assert_eq!(code, 1, "{name} should fail, stdout={stdout} stderr={stderr}");
        assert!(stdout.contains("\"status\":\"permission_error\""), "{name}: {stdout}");
        assert!(!PathBuf::from(&bad_out).exists(), "{name} wrote outside root");
    }
}

#[test]
fn limit_mem_stops_runaway_string_and_array_growth_and_respects_env() {
    let dir = TempDir::new("limit_mem");
    let str_bomb = dir.write(
        "str_bomb.nova",
        "let s = \"abcdefgh\";\nlet i = 0;\nwhile i < 40 { s = s + s; i += 1; }\nprint(len(s));\n",
    );
    let arr_bomb = dir.write(
        "arr_bomb.nova",
        "let a = [];\nlet i = 0;\nwhile i < 200000 { push(a, i); i += 1; }\nprint(len(a));\n",
    );
    let uncaught_bomb = dir.write(
        "try_bomb.nova",
        "try { let s = \"01234567\"; while true { s = s + s; } } catch e { print(\"CAUGHT\"); }\n",
    );

    let (code, stdout, stderr) =
        run_nova(&["run", "--json", "--limit-mem", "262144", &str_bomb], &[]);
    assert_eq!(code, 1, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("\"status\":\"limit_error\""), "{stdout}");
    assert!(stdout.contains("\"code\":\"E0317\""), "{stdout}");

    let (code, stdout, stderr) =
        run_nova(&["run", "--json", "--limit-mem=262144", &arr_bomb], &[]);
    assert_eq!(code, 1, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("\"status\":\"limit_error\""), "{stdout}");
    assert!(stdout.contains("\"code\":\"E0317\""), "{stdout}");

    // Hard cap cannot be swallowed by try/catch.
    let (code, stdout, stderr) =
        run_nova(&["run", "--json", "--limit-mem", "262144", &uncaught_bomb], &[]);
    assert_eq!(code, 1, "stdout={stdout} stderr={stderr}");
    assert!(!stdout.contains("CAUGHT"), "limit_mem must not be catchable: {stdout}");
    assert!(stdout.contains("\"code\":\"E0317\""), "{stdout}");

    // Env var NOVA_LIMIT_MEM works too.
    let (code, stdout, stderr) =
        run_nova(&["run", "--json", &str_bomb], &[("NOVA_LIMIT_MEM", "262144")]);
    assert_eq!(code, 1, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("\"code\":\"E0317\""), "{stdout}");

    // Global `--typecheck=gradual` works alongside `--limit-mem 262144`.
    let small = dir.write("small.nova", "let x: int = 42;\nprint(x);\n");
    let (code, stdout, stderr) =
        run_nova(&["run", "--typecheck=gradual", "--limit-mem", "4194304", &small], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "42");
}

#[test]
fn dry_run_virtualizes_fs_and_net_without_side_effects() {
    let dir = TempDir::new("dry_run");
    let target = dir.path_str("would_create.txt");
    let existing = dir.write("existing.txt", "old-line\nkeep-line\n");
    let script = dir.write(
        "dry.nova",
        &format!(
            concat!(
                "mkdir(\"{vdir}\");\n",
                "write_file(\"{t}\", \"alpha\\n\");\n",
                "append_file(\"{t}\", \"beta\\n\");\n",
                "let got = read_file(\"{t}\");\n",
                "if got != \"alpha\\nbeta\\n\" {{ throw \"bad virtual read\"; }}\n",
                "write_file(\"{ex}\", \"new-line\\nkeep-line\\n\");\n",
                "let r = http_get(\"http://127.0.0.1:9/test\");\n",
                "let r2 = http_request(\"POST\", \"http://127.0.0.1:9/api\", {{}}, \"body\");\n",
                "let sock = tcp_connect(\"127.0.0.1\", 9);\n",
                "tcp_close(sock);\n",
            ),
            vdir = nova_esc(&dir.path_str("virt_sub")),
            t = nova_esc(&target),
            ex = nova_esc(&existing),
        ),
    );

    let (code, stdout, stderr) =
        run_nova(&["run", "--sandbox", "--dry-run", "--json", &script], &[]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("\"ok\":true"), "{stdout}");
    assert!(stdout.contains("\"dry_run\":{"), "{stdout}");
    assert!(stdout.contains("\"op\":\"mkdir\""), "{stdout}");
    assert!(stdout.contains("\"op\":\"create\""), "{stdout}");
    assert!(stdout.contains("\"op\":\"append\""), "{stdout}");
    assert!(stdout.contains("\"op\":\"http_get\""), "{stdout}");
    assert!(stdout.contains("\"op\":\"http_request\""), "{stdout}");
    assert!(stdout.contains("\"op\":\"tcp_connect\""), "{stdout}");
    // Because `--sandbox` denied fs.read, real `existing.txt` contents must not leak into diff.
    assert!(!stdout.contains("old-line"), "sandbox dry-run leaked real file content: {stdout}");
    // Nothing touched real disk.
    assert!(!PathBuf::from(&target).exists());
    assert!(!dir.path.join("virt_sub").exists());
    assert_eq!(fs::read_to_string(&existing).unwrap(), "old-line\nkeep-line\n");

    // With scoped read root, modifying existing file shows real -/+ diff while still leaving disk untouched.
    let read_flag = format!("--allow-fs-read={}", dir.path.to_string_lossy());
    let (code, stdout, stderr) =
        run_nova(&["run", "--sandbox", &read_flag, "--dry-run", "--json", &script], &[]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("-old-line"), "expected -old-line diff: {stdout}");
    assert!(stdout.contains("+new-line"), "expected +new-line diff: {stdout}");
    assert_eq!(fs::read_to_string(&existing).unwrap(), "old-line\nkeep-line\n");
}

struct McpClient {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
}

impl McpClient {
    fn start() -> Self {
        let mut child = Command::new(EXE)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn nova mcp");
        let stdout = child.stdout.take().unwrap();
        McpClient {
            child,
            reader: BufReader::new(stdout),
        }
    }

    fn send_and_recv(&mut self, body: &str) -> String {
        let stdin = self.child.stdin.as_mut().unwrap();
        let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        stdin.write_all(frame.as_bytes()).unwrap();
        stdin.flush().unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut len: Option<usize> = None;
        loop {
            assert!(Instant::now() < deadline, "MCP header timeout");
            let mut line = String::new();
            let n = self.reader.read_line(&mut line).unwrap();
            assert!(n > 0, "MCP EOF");
            let t = line.trim_end_matches(&['\r', '\n'][..]);
            if t.is_empty() {
                break;
            }
            if let Some(rest) = t.strip_prefix("Content-Length:") {
                len = Some(rest.trim().parse().unwrap());
            }
        }
        let n = len.expect("Content-Length");
        let mut buf = vec![0u8; n];
        self.reader.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_run_supports_dry_run_and_limit_mem() {
    let dir = TempDir::new("mcp");
    let target = dir.path_str("mcp_dry.txt");
    let mut c = McpClient::start();

    let init = c.send_and_recv(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
    );
    assert!(init.contains("protocolVersion"), "{init}");

    let tools = c.send_and_recv(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#);
    assert!(tools.contains("\"dry_run\""), "{tools}");
    assert!(tools.contains("\"limit_mem\""), "{tools}");

    let src = format!("write_file(\"{}\", \"hi\");\nprint(\"ok\");\n", nova_esc(&target));
    let src_esc = src.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    let dry_resp = c.send_and_recv(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"nova_run","arguments":{{"source":"{}","dry_run":true}}}}}}"#,
        src_esc
    ));
    assert!(dry_resp.contains("dry-run") || dry_resp.contains("dry_run") || dry_resp.contains("create"), "{dry_resp}");
    assert!(!PathBuf::from(&target).exists(), "MCP dry_run must not write to disk");

    let mem_resp = c.send_and_recv(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"nova_run","arguments":{"source":"let s = \"abcdefgh\"; while true { s = s + s; }","limit_mem":262144}}}"#,
    );
    assert!(mem_resp.contains("memory limit exceeded") || mem_resp.contains("E0317"), "{mem_resp}");
}
