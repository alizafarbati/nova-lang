//! Agent CLI surface: black-box integration tests.
//!
//! Every test spawns the real `nova` executable (`env!("CARGO_BIN_EXE_nova")`)
//! and inspects stdout / stderr / the exit code. Temporary files live in unique
//! directories under `std::env::temp_dir()` and are removed on drop; no test
//! depends on the working directory and nothing touches the network.
//!
//! These tests are written against the frozen agent-CLI contracts:
//!
//! * `nova run --json <file>`      one JSON line: `{"ok":true}` or the error envelope
//! * `nova check --json <file>`    `{"ok":true,"chunks":N,"functions":N,"instructions":N}`
//! * `nova ast <file>`            AST dump containing node names (`Let`, `Call`, ...)
//! * `nova disasm --json <file>`   `chunks[].code[]` entries `{ip, op, line}`
//! * `nova explain <code>`        explanation for a known code, exit 1 for an unknown one
//! * `nova run --limit-ops N`     stops a runaway program; `--timeout` likewise
//! * `nova run --sandbox`         blocks filesystem access unless `--allow-fs`
//! * `nova mcp`                   stdio MCP server (Content-Length framed JSON-RPC)
//!
//! The corresponding features land in parallel with this file, so a checkout
//! without them fails the affected test instead of silently skipping it
//! (deliberately no `#[ignore]`).

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EXE: &str = env!("CARGO_BIN_EXE_nova");

// ---------------------------------------------------------------------------
// Process helpers
// ---------------------------------------------------------------------------

/// Result of one `nova` invocation.
struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    /// stdout + stderr, for assertions that do not care which stream the
    /// diagnostic went to.
    fn combined_lower(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr).to_lowercase()
    }
}

/// Run the binary with `args` and capture (status, stdout, stderr).
fn run_cli(args: &[&str]) -> Out {
    let output = Command::new(EXE)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn nova {args:?}: {e}"));
    Out {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Like [`run_cli`], but kills the child if it outlives `patience`.
///
/// Used by the tests whose whole point is that a runaway program is stopped:
/// if the limit is not enforced, the test must fail instead of hanging the
/// suite forever.
fn run_cli_watched(args: &[&str], patience: Duration) -> Out {
    let mut child = Command::new(EXE)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn nova {args:?}: {e}"));
    let start = Instant::now();
    loop {
        match child.try_wait().expect("wait on nova") {
            Some(_) => break,
            None if start.elapsed() > patience => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "nova {args:?} still running after {:?}: the limit was not enforced",
                    patience
                );
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    }
    let output = child.wait_with_output().expect("collect nova output");
    Out {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

// ---------------------------------------------------------------------------
// Temp dir helper (unique per test, removed on drop)
// ---------------------------------------------------------------------------

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let seq = DIR_SEQ.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = env::temp_dir().join(format!(
            "nova_agent_cli_{}_{}_{}_{}",
            tag,
            std::process::id(),
            seq,
            nanos
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Write `content` to `name` inside the temp dir and return the full path
    /// as a string.
    fn write(&self, name: &str, content: &str) -> String {
        let p = self.file(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&p, content).expect("write temp file");
        p.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// A filesystem path as it can be embedded in a Nova string literal.
fn nova_path(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

// ---------------------------------------------------------------------------
// Minimal JSON parser (the project is dependency-free, so the tests are too)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn parse(text: &str) -> Result<Json, String> {
        let mut p = JsonParser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        p.skip_ws();
        let v = p.value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!(
                "trailing characters at byte {} of {:?}",
                p.pos, text
            ));
        }
        Ok(v)
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek();
        if b.is_some() {
            self.pos += 1;
        }
        b
    }

    fn expect(&mut self, want: u8) -> Result<(), String> {
        match self.bump() {
            Some(b) if b == want => Ok(()),
            other => Err(format!(
                "expected {:?}, got {:?} at byte {}",
                want as char, other, self.pos
            )),
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b'-') | Some(b'0'..=b'9') => self.number(),
            other => Err(format!("unexpected {:?} at byte {}", other, self.pos)),
        }
    }

    fn literal(&mut self, lit: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("expected {lit} at byte {}", self.pos))
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect(b'{')?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(fields));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let val = self.value()?;
            fields.push((key, val));
            self.skip_ws();
            match self.bump() {
                Some(b',') => continue,
                Some(b'}') => return Ok(Json::Obj(fields)),
                other => return Err(format!("expected ',' or '}}', got {:?}", other)),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.bump() {
                Some(b',') => continue,
                Some(b']') => return Ok(Json::Arr(items)),
                other => return Err(format!("expected ',' or ']', got {:?}", other)),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut s = String::new();
        loop {
            match self.bump() {
                None => return Err("unterminated string".into()),
                Some(b'"') => return Ok(s),
                Some(b'\\') => match self.bump() {
                    Some(b'"') => s.push('"'),
                    Some(b'\\') => s.push('\\'),
                    Some(b'/') => s.push('/'),
                    Some(b'b') => s.push('\u{0008}'),
                    Some(b'f') => s.push('\u{000C}'),
                    Some(b'n') => s.push('\n'),
                    Some(b'r') => s.push('\r'),
                    Some(b't') => s.push('\t'),
                    Some(b'u') => {
                        let mut cp: u32 = 0;
                        for _ in 0..4 {
                            let b = self.bump().ok_or("truncated \\u escape")?;
                            let d = (b as char).to_digit(16).ok_or("bad hex in \\u escape")?;
                            cp = cp * 16 + d;
                        }
                        s.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                    }
                    other => return Err(format!("bad escape {:?}", other)),
                },
                Some(b) if b < 0x80 => s.push(b as char),
                Some(b) => {
                    // Multi-byte UTF-8: re-decode the whole character.
                    let start = self.pos - 1;
                    let width = match b {
                        0xC0..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        _ => 4,
                    };
                    let end = (start + width).min(self.bytes.len());
                    let chunk = &self.bytes[start..end];
                    self.pos = end;
                    match std::str::from_utf8(chunk) {
                        Ok(st) => s.push_str(st),
                        Err(_) => s.push('\u{FFFD}'),
                    }
                }
            }
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|e| format!("invalid number bytes: {e}"))?;
        text.parse::<f64>()
            .map(Json::Num)
            .map_err(|e| format!("bad number {text:?}: {e}"))
    }
}

/// Parse stdout as exactly one line of JSON.
fn parse_single_json_line(out: &Out) -> Json {
    let lines: Vec<&str> = out.stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly one JSON line on stdout, got {:?} (stderr: {})",
        out.stdout,
        out.stderr
    );
    Json::parse(lines[0])
        .unwrap_or_else(|e| panic!("stdout is not valid JSON ({e}): {:?}", lines[0]))
}

/// The frozen failure envelope:
/// `{"ok":false,"error":{"code":"E....","message":"...","hint":"..."}}`.
fn assert_error_envelope(v: &Json) {
    assert_eq!(
        v.get("ok").and_then(Json::as_bool),
        Some(false),
        "expected ok:false, got {v:?}"
    );
    let err = v.get("error").expect("missing error object");
    let code = err
        .get("code")
        .and_then(Json::as_str)
        .unwrap_or_else(|| panic!("missing string error.code: {v:?}"));
    assert!(
        code.len() == 5 && code.starts_with('E') && code[1..].bytes().all(|b| b.is_ascii_digit()),
        "error.code must look like E0301, got {code:?}"
    );
    let message = err
        .get("message")
        .and_then(Json::as_str)
        .unwrap_or_else(|| panic!("missing string error.message: {v:?}"));
    assert!(!message.is_empty(), "error.message must not be empty");
    let hint = err
        .get("hint")
        .unwrap_or_else(|| panic!("missing error.hint: {v:?}"));
    assert!(
        hint.as_str().is_some(),
        "error.hint must be a string, got {hint:?}"
    );
}

// ---------------------------------------------------------------------------
// MCP stdio helpers: Content-Length framed JSON-RPC
// ---------------------------------------------------------------------------

/// Write one `Content-Length` framed message.
fn write_frame(w: &mut impl Write, body: &str) {
    write!(w, "Content-Length: {}\r\n\r\n{}", body.len(), body).expect("write MCP frame");
    w.flush().expect("flush MCP frame");
}

/// Read one `Content-Length` framed message; `None` on EOF or a broken frame.
fn read_frame(r: &mut impl BufRead) -> Option<String> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                len = value.trim().parse().ok();
            }
        }
    }
    let mut buf = vec![0u8; len?];
    r.read_exact(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Kills the child process even if an assertion panics.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> ChildGuard {
        ChildGuard { child: Some(child) }
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

// ===========================================================================
// `nova run --json <file>`
// ===========================================================================

/// Contract: `nova run --json` prints exactly one JSON line `{"ok":true}` and
/// exits 0 on success.
#[test]
fn run_json_success_envelope() {
    let dir = TempDir::new("runjson_ok");
    let file = dir.write("ok.nova", "let x = 1 + 1;\n");
    let out = run_cli(&["run", "--json", &file]);
    assert_eq!(
        out.code, 0,
        "nova run --json must exit 0 on success; stderr: {}",
        out.stderr
    );
    let v = parse_single_json_line(&out);
    assert_eq!(
        v.get("ok").and_then(Json::as_bool),
        Some(true),
        "expected {{\"ok\":true}}, got {v:?}"
    );
}

/// Contract: on failure stdout is the error envelope
/// `{"ok":false,"error":{"code":"E....","message":"...","hint":"..."}}`
/// and the exit code is preserved (a compile error exits 1).
#[test]
fn run_json_failure_envelope() {
    let dir = TempDir::new("runjson_err");
    let file = dir.write("bad.nova", "let x = ;\n");
    let out = run_cli(&["run", "--json", &file]);
    assert_eq!(
        out.code, 1,
        "a failing nova run --json must exit 1; stderr: {}",
        out.stderr
    );
    let v = parse_single_json_line(&out);
    assert_error_envelope(&v);
}

/// Contract: runtime failures also produce the error envelope with exit 1.
#[test]
fn run_json_runtime_error_envelope() {
    let dir = TempDir::new("runjson_rt");
    let missing = nova_path(&dir.file("does-not-exist.txt"));
    let file = dir.write(
        "boom.nova",
        &format!("let s = read_file(\"{}\");\nprint(s);\n", missing),
    );
    let out = run_cli(&["run", "--json", &file]);
    assert_eq!(
        out.code, 1,
        "a runtime failure must exit 1; stderr: {}",
        out.stderr
    );
    let v = parse_single_json_line(&out);
    assert_error_envelope(&v);
}

/// Baseline for "exit codes preserved": without any agent flag, `nova run`
/// keeps the program's own exit code. Works in every tree; `--json` must not
/// change it (see `run_json_preserves_program_exit_code`).
#[test]
fn plain_run_preserves_exit_code() {
    let dir = TempDir::new("plain_exit");
    let file = dir.write("exit3.nova", "exit(3);\n");
    let out = run_cli(&["run", &file]);
    assert_eq!(
        out.code, 3,
        "exit(3) must yield exit code 3; stderr: {}",
        out.stderr
    );
}

/// Contract: "exit codes preserved" - `--json` must not swallow the exit code
/// the program itself produces with `exit(n)`.
#[test]
fn run_json_preserves_program_exit_code() {
    let dir = TempDir::new("runjson_exit");
    let file = dir.write("exit3.nova", "exit(3);\n");
    let out = run_cli(&["run", "--json", &file]);
    assert_eq!(
        out.code, 3,
        "exit(3) must stay exit code 3 under --json; stderr: {}",
        out.stderr
    );
}

// ===========================================================================
// `nova check --json <file>`
// ===========================================================================

/// Contract: `nova check --json` prints
/// `{"ok":true,"chunks":N,"functions":N,"instructions":N}` and exits 0.
#[test]
fn check_json_success_envelope() {
    let dir = TempDir::new("checkjson_ok");
    let file = dir.write(
        "prog.nova",
        "fn add(a, b) { return a + b; }\nlet x = add(1, 2);\nprint(x);\n",
    );
    let out = run_cli(&["check", "--json", &file]);
    assert_eq!(
        out.code, 0,
        "nova check --json must exit 0 on success; stderr: {}",
        out.stderr
    );
    let v = parse_single_json_line(&out);
    assert_eq!(
        v.get("ok").and_then(Json::as_bool),
        Some(true),
        "expected ok:true, got {v:?}"
    );
    for key in ["chunks", "functions", "instructions"] {
        let n = v
            .get(key)
            .and_then(Json::as_f64)
            .unwrap_or_else(|| panic!("check --json is missing numeric {key}: {v:?}"));
        assert!(
            n >= 1.0 && n.fract() == 0.0,
            "{key} must be a positive integer, got {n}"
        );
    }
}

/// Contract: `nova check --json` on a broken file prints the error envelope
/// and exits 1.
#[test]
fn check_json_failure_envelope() {
    let dir = TempDir::new("checkjson_err");
    let file = dir.write("bad.nova", "fn broken( {\n");
    let out = run_cli(&["check", "--json", &file]);
    assert_eq!(
        out.code, 1,
        "a failing nova check --json must exit 1; stderr: {}",
        out.stderr
    );
    let v = parse_single_json_line(&out);
    assert_error_envelope(&v);
}

// ===========================================================================
// `nova ast <file>`
// ===========================================================================

/// Contract: `nova ast <file>` dumps the AST and the output contains the
/// expected node names (`Let`, `Call`).
#[test]
fn ast_prints_expected_node_names() {
    let dir = TempDir::new("ast");
    let file = dir.write(
        "prog.nova",
        "fn inc(n) { return n + 1; }\nlet x = inc(41);\nprint(x);\n",
    );
    let out = run_cli(&["ast", &file]);
    assert_eq!(out.code, 0, "nova ast failed; stderr: {}", out.stderr);
    for node in ["Let", "Call"] {
        assert!(
            out.stdout.contains(node),
            "ast output must contain node name {node}; got:\n{}",
            out.stdout
        );
    }
}

// ===========================================================================
// `nova disasm --json <file>`
// ===========================================================================

/// Contract: `nova disasm --json <file>` parses as JSON with
/// `chunks[].code[]` entries shaped `{ip, op, line}`.
#[test]
fn disasm_json_shape() {
    let dir = TempDir::new("disasm");
    let file = dir.write("prog.nova", "let x = 1 + 2;\nprint(x);\n");
    let out = run_cli(&["disasm", "--json", &file]);
    assert_eq!(
        out.code, 0,
        "nova disasm --json failed; stderr: {}",
        out.stderr
    );
    let v = parse_single_json_line(&out);
    let chunks = v
        .get("chunks")
        .and_then(Json::as_array)
        .unwrap_or_else(|| panic!("disasm --json must have a chunks array: {v:?}"));
    assert!(!chunks.is_empty(), "expected at least one chunk");
    let mut entries = 0usize;
    for chunk in chunks {
        let code = chunk
            .get("code")
            .and_then(Json::as_array)
            .unwrap_or_else(|| panic!("chunk must have a code array: {chunk:?}"));
        for ins in code {
            assert!(
                ins.get("ip").and_then(Json::as_f64).is_some(),
                "instruction needs a numeric ip: {ins:?}"
            );
            let op = ins
                .get("op")
                .and_then(Json::as_str)
                .unwrap_or_else(|| panic!("instruction needs a string op: {ins:?}"));
            assert!(!op.is_empty(), "instruction op must not be empty: {ins:?}");
            assert!(
                ins.get("line").and_then(Json::as_f64).is_some(),
                "instruction needs a numeric line: {ins:?}"
            );
            entries += 1;
        }
    }
    assert!(entries > 0, "expected at least one instruction entry");
}

// ===========================================================================
// `nova explain <code>`
// ===========================================================================

/// Contract: `nova explain E0301` prints an explanation and exits 0.
#[test]
fn explain_known_code_prints_explanation() {
    let out = run_cli(&["explain", "E0301"]);
    assert_eq!(
        out.code, 0,
        "nova explain E0301 must exit 0; stderr: {}",
        out.stderr
    );
    assert!(
        !out.stdout.trim().is_empty(),
        "nova explain E0301 must print an explanation"
    );
}

/// Contract: `nova explain E9999` exits 1 with `unknown error code`.
#[test]
fn explain_unknown_code_fails() {
    let out = run_cli(&["explain", "E9999"]);
    assert_eq!(
        out.code, 1,
        "nova explain E9999 must exit 1; stdout: {} stderr: {}",
        out.stdout, out.stderr
    );
    assert!(
        out.combined_lower().contains("unknown error code"),
        "expected 'unknown error code', got: {}",
        out.combined_lower()
    );
}

// ===========================================================================
// `nova run --limit-ops` / `--timeout`
// ===========================================================================

/// An intentionally non-terminating program.
const INFINITE_LOOP: &str = "let i = 0;\nloop {\n    i += 1;\n}\n";

/// Contract: `nova run --limit-ops 1000 <infinite-loop.nova>` exits 1 with
/// `operation limit exceeded`.
#[test]
fn limit_ops_stops_infinite_loop() {
    let dir = TempDir::new("limitops");
    let file = dir.write("spin.nova", INFINITE_LOOP);
    // Watched: a missing limit must fail the test, not spin forever.
    let out = run_cli_watched(&["run", "--limit-ops", "1000", &file], Duration::from_secs(30));
    assert_eq!(
        out.code, 1,
        "operation limit must exit 1; stderr: {}",
        out.stderr
    );
    assert!(
        out.combined_lower().contains("operation limit exceeded"),
        "expected 'operation limit exceeded', got: {}",
        out.combined_lower()
    );
}

/// A generous `--limit-ops` must not disturb a terminating program.
#[test]
fn limit_ops_allows_terminating_program() {
    let dir = TempDir::new("limitops_ok");
    let file = dir.write("fine.nova", "let x = 1 + 2;\nprint(x);\n");
    let out = run_cli(&["run", "--limit-ops", "1000000", &file]);
    assert_eq!(
        out.code, 0,
        "--limit-ops must not break a terminating program; stderr: {}",
        out.stderr
    );
    assert_eq!(out.stdout.trim(), "3");
}

/// Contract: `nova run --timeout <n> <slow.nova>` stops a slow program and
/// exits 1 with a timeout error.
#[test]
fn timeout_stops_slow_program() {
    let dir = TempDir::new("timeout");
    let file = dir.write("slow.nova", INFINITE_LOOP);
    // Watched: a missing timeout must fail the test, not spin forever.
    let out = run_cli_watched(&["run", "--timeout", "1", &file], Duration::from_secs(30));
    assert_eq!(out.code, 1, "timeout must exit 1; stderr: {}", out.stderr);
    let combined = out.combined_lower();
    // Guard against a false positive: if `--timeout` were treated as the
    // script path, the "cannot read '--timeout'" error would also contain the
    // word "timeout".
    assert!(
        !combined.contains("cannot read"),
        "--timeout was not recognized as a flag: {combined}"
    );
    assert!(
        combined.contains("time limit exceeded") || combined.contains("timeout"),
        "expected a timeout error, got: {combined}"
    );
}

// ===========================================================================
// `nova run --sandbox` / `--allow-fs`
// ===========================================================================

/// A Nova program that writes `content` to `path`.
fn write_script(dir: &TempDir, path: &std::path::Path, content: &str) -> String {
    dir.write(
        "write.nova",
        &format!(
            "write_file(\"{}\", \"{}\");\n",
            nova_path(path),
            content
        ),
    )
}

/// Contract: `nova run --sandbox <script writing a file>` fails with an io
/// disabled error and does not touch the disk.
#[test]
fn sandbox_blocks_file_writes() {
    let dir = TempDir::new("sandbox");
    let target = dir.file("sandboxed.txt");
    let script = write_script(&dir, &target, "sandbox-must-not-write");
    let out = run_cli(&["run", "--sandbox", &script]);
    assert_ne!(
        out.code, 0,
        "--sandbox must reject write_file; stdout: {} stderr: {}",
        out.stdout, out.stderr
    );
    assert!(
        out.combined_lower().contains("disabled"),
        "expected an io-disabled error, got: {}",
        out.combined_lower()
    );
    assert!(
        !target.exists(),
        "sandboxed run must not create {}",
        target.display()
    );
}

/// Contract: `nova run --allow-fs <script writing a file>` succeeds and the
/// file is written.
#[test]
fn allow_fs_permits_file_writes() {
    let dir = TempDir::new("allowfs");
    let target = dir.file("allowed.txt");
    let script = write_script(&dir, &target, "hello-from-nova");
    let out = run_cli(&["run", "--allow-fs", &script]);
    assert_eq!(
        out.code, 0,
        "--allow-fs run failed; stderr: {}",
        out.stderr
    );
    let written = fs::read_to_string(&target).unwrap_or_else(|e| {
        panic!("--allow-fs must write {}: {}", target.display(), e)
    });
    assert_eq!(written, "hello-from-nova");
}

// ===========================================================================
// `nova mcp`
// ===========================================================================

/// Contract: `nova mcp` speaks MCP over stdio (Content-Length framed
/// JSON-RPC). After `initialize` + `tools/list` the server reports
/// `serverInfo.name == "nova"` and exposes nova_run / nova_check / nova_test /
/// nova_doc. The process is killed at the end.
#[test]
fn mcp_initialize_and_tools_list() {
    let mut child = Command::new(EXE)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn `nova mcp`");
    let stdout = child.stdout.take().expect("child stdout");
    let mut stdin = child.stdin.take().expect("child stdin");
    let mut guard = ChildGuard::new(child);

    // Reader thread: decode frames and forward them to the test.
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        while let Some(frame) = read_frame(&mut reader) {
            if tx.send(frame).is_err() {
                break;
            }
        }
    });

    write_frame(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"nova-agent-cli-test","version":"0.0.0"}}}"#,
    );
    write_frame(
        &mut stdin,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    );
    write_frame(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
    );

    // Collect both responses, but never wait forever: a dead or silent server
    // trips the deadline and the guard kills the child.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut init: Option<Json> = None;
    let mut tools: Option<Json> = None;
    while init.is_none() || tools.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for MCP responses (initialize: {}, tools/list: {})",
            init.is_some(),
            tools.is_some()
        );
        let frame = match rx.recv_timeout(left) {
            Ok(frame) => frame,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("`nova mcp` sent no response within the deadline")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("`nova mcp` exited without answering (is the MCP stdio surface available?)")
            }
        };
        let msg = Json::parse(&frame)
            .unwrap_or_else(|e| panic!("MCP frame is not JSON ({e}): {frame}"));
        let id = msg.get("id").and_then(Json::as_f64);
        if id == Some(1.0) {
            init = Some(msg);
        } else if id == Some(2.0) {
            tools = Some(msg);
        } // other ids / notifications are ignored
    }

    drop(stdin);
    guard.kill();

    let init = init.expect("initialize response");
    let name = init
        .get("result")
        .and_then(|r| r.get("serverInfo"))
        .and_then(|s| s.get("name"))
        .and_then(Json::as_str);
    assert_eq!(
        name,
        Some("nova"),
        "initialize must report serverInfo.name \"nova\": {init:?}"
    );

    let tools = tools.expect("tools/list response");
    let list = tools
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Json::as_array)
        .unwrap_or_else(|| panic!("tools/list must return result.tools array: {tools:?}"));
    let names: Vec<&str> = list
        .iter()
        .filter_map(|t| t.get("name").and_then(Json::as_str))
        .collect();
    for expected in ["nova_run", "nova_check", "nova_test", "nova_doc"] {
        assert!(
            names.contains(&expected),
            "tools/list is missing {expected}; got {names:?}"
        );
    }
}
