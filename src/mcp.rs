//! `nova mcp` — a Model Context Protocol (MCP) server over stdio.
//!
//! Newline-delimited JSON-RPC over stdio. Legacy Content-Length requests
//! receive framed responses for compatibility.
//! Protocol surface:
//!
//! | method | behavior |
//! |---|---|
//! | `initialize` | protocol version negotiation, `serverInfo {name:"nova"}`, `capabilities {tools:{}}` |
//! | `notifications/initialized` | notification, never answered |
//! | `tools/list` | the tools below |
//! | `tools/call` | dispatch a tool by name |
//! | `ping` | empty result |
//! | `shutdown` | `null` result |
//! | `exit` | notification; the server exits |
//!
//! Requests for any other method get a `-32601` error; notifications never get
//! a response. Malformed messages are skipped, and a panic in a handler is
//! caught and answered with `-32603`.
//!
//! Tools:
//!
//! | tool | arguments | result |
//! |---|---|---|
//! | `nova_run` | `source?` / `path?` | program stdout plus any error |
//! | `nova_check` | `path` | compile-only chunk/function/instruction counts or the error |
//! | `nova_test` | `target?` | exit code of [`crate::testrunner::run`] |
//! | `nova_doc` | – | [`crate::docgen::builtins_json`] |
//!
//! `nova_test` caveat: the test runner prints its report to the process
//! stdout itself, so that report does not appear in the tool result (only
//! the exit code does).
//!
//! Limits: 16 MiB message body, 8 KiB header line, 100 header lines per
//! message, 128 levels of JSON nesting, 60 s per spawned Nova program.
//!
//! `nova_run` runs sandboxed by default (`--sandbox --limit-ops 50000000
//! --timeout 15000`) and only accepts `path` files inside the workspace root
//! (cwd or `NOVA_MCP_ROOT`). Set `NOVA_MCP_UNSAFE=1` in the server's
//! environment to drop the sandbox and limits.

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Protocol versions this server understands, newest first. The first entry
/// is returned when the client requests an unknown version.
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const LATEST_PROTOCOL_VERSION: &str = PROTOCOL_VERSIONS[0];

/// Largest message body accepted from the client.
const MAX_BODY: usize = 16 * 1024 * 1024;
/// Largest single header line accepted.
const MAX_HEADER_LINE: usize = 8 * 1024;
/// Largest number of header lines before a message is skipped.
const MAX_HEADERS: usize = 100;
/// Largest JSON nesting depth accepted (guards the recursive parser).
const MAX_JSON_DEPTH: usize = 128;
/// Largest inline source accepted by `nova_run`.
const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
/// Largest stdout/stderr captured from one child process.
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
/// Maximum concurrent `tools/call` executions allowed.
const MAX_CONCURRENT_CALLS: usize = 8;
/// Wall-clock budget for one spawned Nova program.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);

static IN_FLIGHT_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct InFlightGuard;
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT_CALLS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn acquire_call_slot() -> Option<InFlightGuard> {
    loop {
        let cur = IN_FLIGHT_CALLS.load(std::sync::atomic::Ordering::SeqCst);
        if cur >= MAX_CONCURRENT_CALLS {
            return None;
        }
        if IN_FLIGHT_CALLS
            .compare_exchange(
                cur,
                cur + 1,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
        {
            return Some(InFlightGuard);
        }
    }
}
/// Poll interval while waiting for a spawned program.
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// VM resource limits passed to every `nova_run` child by default. Set
/// `NOVA_MCP_UNSAFE=1` in the server's environment to drop `--sandbox` and
/// these limits (the pre-0.11 behavior: full host access).
const RUN_LIMIT_OPS: &str = "50000000";
const RUN_LIMIT_MEM: &str = "134217728";
const RUN_TIMEOUT_MS: &str = "15000";

/// True when the operator opted out of the default sandbox for `nova_run`.
fn unsafe_opt_out() -> bool {
    std::env::var("NOVA_MCP_UNSAFE").ok().as_deref() == Some("1")
}

// ---------------------------------------------------------------------------
// Minimal JSON (zero-dependency; the language server keeps its own private
// copy, so this module carries a self-contained one as well)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
}

pub(crate) fn jstr(value: &str) -> Json {
    Json::Str(value.to_string())
}

pub(crate) fn jobj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn json_type_name(value: &Json) -> &'static str {
    match value {
        Json::Null => "null",
        Json::Bool(_) => "bool",
        Json::Num(_) => "number",
        Json::Str(_) => "string",
        Json::Arr(_) => "array",
        Json::Obj(_) => "object",
    }
}

pub(crate) fn parse_json(text: &str) -> Result<Json, String> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
        depth: 0,
    };
    parser.skip_ws();
    let value = parser.value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing characters at byte {}", parser.pos));
    }
    Ok(value)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')) {
            self.pos += 1;
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.depth > MAX_JSON_DEPTH {
            return Err("JSON nests too deeply".to_string());
        }
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::Str),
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
            Some(b'-') | Some(b'0'..=b'9') => self.number().map(Json::Num),
            Some(c) => Err(format!("unexpected byte '{}' at {}", c as char, self.pos)),
            None => Err("unexpected end of input".to_string()),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        let end = self.pos + word.len();
        if end <= self.bytes.len() && &self.bytes[self.pos..end] == word.as_bytes() {
            self.pos = end;
            Ok(())
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.pos += 1; // '{'
        self.depth += 1;
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Obj(pairs));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected object key at byte {}", self.pos));
            }
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at byte {}", self.pos));
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.value()?;
            pairs.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Obj(pairs));
                }
                _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.pos += 1; // '['
        self.depth += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        // Caller guarantees bytes[pos] == '"'.
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let byte = match self.peek() {
                Some(b) => b,
                None => return Err("unterminated string".to_string()),
            };
            self.pos += 1;
            match byte {
                b'"' => {
                    return String::from_utf8(out)
                        .map_err(|_| "invalid UTF-8 in string".to_string())
                }
                b'\\' => {
                    let escape = match self.peek() {
                        Some(e) => e,
                        None => return Err("unterminated escape".to_string()),
                    };
                    self.pos += 1;
                    match escape {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let cp = self.unicode_escape()?;
                            let mut buf = [0u8; 4];
                            if let Some(ch) = char::from_u32(cp) {
                                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                            }
                        }
                        other => {
                            return Err(format!("invalid escape '\\{}'", other as char))
                        }
                    }
                }
                other => out.push(other),
            }
        }
    }

    /// Decode the part of a `\uXXXX` escape after `\u`, joining surrogate pairs.
    fn unicode_escape(&mut self) -> Result<u32, String> {
        let hi = self.hex4()?;
        if (0xD800..0xDC00).contains(&hi) {
            if self.peek() == Some(b'\\') && self.bytes.get(self.pos + 1) == Some(&b'u') {
                self.pos += 2;
                let lo = self.hex4()?;
                if (0xDC00..0xE000).contains(&lo) {
                    return Ok(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00));
                }
            }
            return Ok(0xFFFD);
        }
        if (0xDC00..0xE000).contains(&hi) {
            return Ok(0xFFFD);
        }
        Ok(hi)
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = match self.peek() {
                Some(b) => b,
                None => return Err("truncated \\u escape".to_string()),
            };
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u32,
                b'a'..=b'f' => (byte - b'a' + 10) as u32,
                b'A'..=b'F' => (byte - b'A' + 10) as u32,
                _ => return Err("invalid \\u escape".to_string()),
            };
            value = value * 16 + digit;
            self.pos += 1;
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<f64, String> {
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
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number".to_string())?;
        text.parse::<f64>()
            .map_err(|_| format!("invalid number '{}'", text))
    }
}

pub(crate) fn json_to_string(value: &Json) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

fn write_json(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Num(n) => {
            if !n.is_finite() {
                out.push_str("null");
            } else if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
                out.push_str(&(*n as i64).to_string());
            } else {
                out.push_str(&n.to_string());
            }
        }
        Json::Str(text) => escape_into(out, text),
        Json::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Json::Obj(pairs) => {
            out.push('{');
            for (i, (key, value)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                escape_into(out, key);
                out.push(':');
                write_json(value, out);
            }
            out.push('}');
        }
    }
}

fn escape_into(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---------------------------------------------------------------------------
// Framing (Content-Length over stdin/stdout)
// ---------------------------------------------------------------------------

enum Frame {
    Body(String, bool),
    Skip,
    Eof,
}

/// Read one line, at most `cap` bytes plus the line terminator.
///
/// Returns `None` at end of input. A line longer than `cap` is returned
/// truncated (the caller treats over-long header lines as garbage).
fn read_line_capped<R: BufRead>(
    reader: &mut R,
    cap: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok(if line.is_empty() { None } else { Some(line) });
        }
        let newline = available.iter().position(|&b| b == b'\n');
        if let Some(i) = newline {
            line.extend_from_slice(&available[..=i]);
            reader.consume(i + 1);
            return Ok(Some(line));
        }
        line.extend_from_slice(available);
        let n = available.len();
        reader.consume(n);
        if line.len() > cap {
            return Ok(Some(line));
        }
    }
}

/// Read one framed message.
///
/// Header lines are `Name: value` pairs terminated by a blank line, followed
/// by `Content-Length` raw bytes. A line that starts with `{` before any
/// `Content-Length` header is treated as a newline-delimited JSON message.
/// Junk lines (e.g. a program's stray output) are skipped, and the reader
/// stays in sync afterwards.
fn read_frame<R: BufRead>(reader: &mut R) -> Frame {
    let mut content_length: Option<usize> = None;
    let mut saw_content_length = false;
    let mut header_count = 0usize;

    loop {
        let mut line = match read_line_capped(reader, MAX_BODY) {
            Ok(Some(line)) => line,
            Ok(None) => return Frame::Eof,
            Err(_) => return Frame::Eof,
        };
        if line.len() > MAX_BODY + 2 { return Frame::Eof; }
        while matches!(line.last(), Some(b'\n') | Some(b'\r')) {
            line.pop();
        }
        if line.is_empty() {
            if content_length.is_some() {
                break;
            }
            if saw_content_length {
                // Header block announced a body we cannot size: skip it.
                return Frame::Skip;
            }
            // Stray blank line between messages: keep reading.
            continue;
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Frame::Skip;
        }
        if content_length.is_none() && line.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'{') {
            // Newline-delimited JSON (non-framed client): the line is the body.
            return match String::from_utf8(line) {
                Ok(body) => Frame::Body(body, false),
                Err(_) => Frame::Skip,
            };
        }
        if line.len() > MAX_HEADER_LINE { return Frame::Skip; }
        let text = String::from_utf8_lossy(&line);
        if let Some((name, value)) = text.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                saw_content_length = true;
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }

    let n = match content_length {
        Some(n) => n,
        None => return Frame::Skip,
    };
    if n > MAX_BODY {
        // Discard the oversized body so the stream stays in sync.
        let mut remaining = n;
        let mut scratch = [0u8; 8192];
        while remaining > 0 {
            let want = remaining.min(scratch.len());
            match reader.read(&mut scratch[..want]) {
                Ok(0) => return Frame::Eof,
                Ok(k) => remaining -= k,
                Err(_) => return Frame::Eof,
            }
        }
        return Frame::Skip;
    }
    let mut buf = vec![0u8; n];
    if reader.read_exact(&mut buf).is_err() {
        return Frame::Eof;
    }
    match String::from_utf8(buf) {
        Ok(body) => Frame::Body(body, true),
        Err(_) => Frame::Skip,
    }
}

fn write_message<W: Write>(out: &mut W, body: &str) -> std::io::Result<()> {
    write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    out.flush()
}

// ---------------------------------------------------------------------------
// JSON-RPC responses
// ---------------------------------------------------------------------------

fn ok_response(id: &Json, result: Json) -> String {
    json_to_string(&jobj(vec![
        ("jsonrpc", jstr("2.0")),
        ("id", id.clone()),
        ("result", result),
    ]))
}

fn error_response(id: &Json, code: i64, message: &str) -> String {
    json_to_string(&jobj(vec![
        ("jsonrpc", jstr("2.0")),
        ("id", id.clone()),
        (
            "error",
            jobj(vec![
                ("code", Json::Num(code as f64)),
                ("message", jstr(message)),
            ]),
        ),
    ]))
}

// ---------------------------------------------------------------------------
// Router (pure: request JSON string -> response JSON string)
// ---------------------------------------------------------------------------

/// Route one JSON-RPC message.
///
/// Returns the serialized response, or `None` for notifications (no id) and
/// unparseable messages. The response always carries the request's id.
#[allow(dead_code)]
pub fn route(request: &str) -> Option<String> {
    let shutting_down = std::sync::atomic::AtomicBool::new(false);
    route_with_state(request, &shutting_down)
}

/// Route one JSON-RPC message using per-connection shutdown state.
fn route_with_state(request: &str, shutting_down: &std::sync::atomic::AtomicBool) -> Option<String> {
    let message = parse_json(request).ok()?;
    let fields = match &message {
        Json::Obj(pairs) => pairs,
        _ => return None,
    };
    let id = fields.iter().find(|(k, _)| k == "id").map(|(_, v)| v);
    if let Some((_, ver)) = fields.iter().find(|(k, _)| k == "jsonrpc") {
        if ver.as_str() != Some("2.0") {
            return id.map(|id| error_response(id, -32600, "Invalid request: 'jsonrpc' must be '2.0'"));
        }
    }
    let params = fields.iter().find(|(k, _)| k == "params").map(|(_, v)| v);
    let method = match fields.iter().find(|(k, _)| k == "method").and_then(|(_, v)| v.as_str()) {
        Some(method) => method,
        None => return id.map(|id| error_response(id, -32600, "Invalid request: missing 'method'")),
    };

    if shutting_down.load(std::sync::atomic::Ordering::SeqCst) && method != "exit" {
        return id.map(|id| error_response(id, -32600, "Server is shutting down"));
    }

    match method {
        "initialize" => {
            if let Some(p) = params {
                if !matches!(p, Json::Obj(_) | Json::Null) {
                    return id.map(|id| error_response(id, -32602, "Invalid params: expected object"));
                }
            }
            id.map(|id| ok_response(id, initialize_result(params)))
        }
        "notifications/initialized" | "initialized" => {
            id.map(|id| ok_response(id, Json::Obj(Vec::new())))
        }
        "ping" => id.map(|id| ok_response(id, Json::Obj(Vec::new()))),
        "tools/list" => id.map(|id| ok_response(id, tools_list_result())),
        "tools/call" => {
            let id = id?;
            Some(match call_tool(params) {
                Ok(result) => ok_response(id, result),
                Err(err) => error_response(id, err.code, &err.message),
            })
        }
        "shutdown" => {
            shutting_down.store(true, std::sync::atomic::Ordering::SeqCst);
            id.map(|id| ok_response(id, Json::Null))
        }
        "exit" => {
            shutting_down.store(true, std::sync::atomic::Ordering::SeqCst);
            id.map(|id| ok_response(id, Json::Obj(Vec::new())))
        }
        other => id.map(|id| error_response(id, -32601, &format!("Method not found: {}", other))),
    }
}

/// Whether a message is the `exit` notification/request (the server stops).
fn wants_exit(request: &str) -> bool {
    match parse_json(request) {
        Ok(Json::Obj(pairs)) => pairs
            .iter()
            .any(|(k, v)| k == "method" && v.as_str() == Some("exit")),
        _ => false,
    }
}

/// Best-effort id extraction for the panic path (the message may be the
/// reason routing panicked in the first place).
fn extract_id(request: &str) -> Option<Json> {
    match parse_json(request) {
        Ok(Json::Obj(pairs)) => pairs
            .into_iter()
            .find(|(k, _)| k == "id")
            .map(|(_, v)| v),
        _ => None,
    }
}

fn initialize_result(params: Option<&Json>) -> Json {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Json::as_str);
    let version = match requested {
        Some(v) if PROTOCOL_VERSIONS.contains(&v) => v,
        _ => LATEST_PROTOCOL_VERSION,
    };
    jobj(vec![
        ("protocolVersion", jstr(version)),
        (
            "serverInfo",
            jobj(vec![
                ("name", jstr("nova")),
                ("version", jstr(env!("CARGO_PKG_VERSION"))),
            ]),
        ),
        ("capabilities", jobj(vec![("tools", Json::Obj(Vec::new()))])),
    ])
}

fn tools_list_result() -> Json {
    let schema = |properties: Vec<(&str, Json)>, required: Option<&str>| {
        let mut pairs = vec![
            ("type", jstr("object")),
            ("properties", Json::Obj(properties.into_iter().map(|(k, v)| (k.to_string(), v)).collect())),
            ("additionalProperties", Json::Bool(false)),
        ];
        if let Some(name) = required {
            pairs.push(("required", Json::Arr(vec![jstr(name)])));
        }
        jobj(pairs)
    };
    let string_prop = |description: &str| {
        jobj(vec![
            ("type", jstr("string")),
            ("description", jstr(description)),
        ])
    };
    jobj(vec![(
        "tools",
        Json::Arr(vec![
            jobj(vec![
                ("name", jstr("nova_run")),
                (
                    "description",
                    jstr(
                        "Run a Nova program and return its output. Pass either 'source' \
                         (inline code) or 'path' (a .nova file), not both. Imports resolve \
                         relative to the program file's directory, or the server's working \
                         directory for inline source.",
                    ),
                ),
                (
                    "inputSchema",
                    schema(
                        vec![
                            ("source", string_prop("Nova source code to execute.")),
                            ("path", string_prop("Path to a .nova program file.")),
                            (
                                "dry_run",
                                jobj(vec![
                                    ("type", jstr("boolean")),
                                    (
                                        "description",
                                        jstr("Intercept filesystem and network operations in a virtual sandbox and return the diff."),
                                    ),
                                ]),
                            ),
                            (
                                "limit_mem",
                                jobj(vec![
                                    ("type", jstr("integer")),
                                    (
                                        "description",
                                        jstr("Optional heap memory limit in bytes (default 134217728 when sandboxed)."),
                                    ),
                                ]),
                            ),
                        ],
                        None,
                    ),
                ),
            ]),
            jobj(vec![
                ("name", jstr("nova_check")),
                (
                    "description",
                    jstr(
                        "Compile a .nova file without running it. Returns chunk/function/\
                         instruction counts on success, or the compile error. 'path' must be \
                         inside the workspace root; the check runs sandboxed (imports cannot \
                         be read) unless NOVA_MCP_UNSAFE=1.",
                    ),
                ),
                (
                    "inputSchema",
                    schema(vec![("path", string_prop("Path to the .nova file to check."))], Some("path")),
                ),
            ]),
            jobj(vec![
                ("name", jstr("nova_test")),
                (
                    "description",
                    jstr(
                        "Run the Nova test runner and return its output and exit code. \
                         'target' is a directory or file inside the workspace root (defaults \
                         to tests_nova when present, else the working directory); extra \
                         testrunner flags may follow it. Tests run sandboxed (NOVA_SANDBOX=1) \
                         unless NOVA_MCP_UNSAFE=1.",
                    ),
                ),
                (
                    "inputSchema",
                    schema(
                        vec![("target", string_prop("Directory or file to test, with optional flags."))],
                        None,
                    ),
                ),
            ]),
            jobj(vec![
                ("name", jstr("nova_catalog")),
                ("description", jstr("Compact signatures, optionally filtered by name or category.")),
                ("inputSchema", schema(vec![("filter", string_prop("Builtin name or category"))], None)),
            ]),
            jobj(vec![
                ("name", jstr("nova_doc")),
                (
                    "description",
                    jstr("Return the Nova builtin documentation as JSON (same data as `nova doc --json`)."),
                ),
                ("inputSchema", schema(vec![], None)),
            ]),
        ]),
    )])
}

struct RpcError {
    code: i64,
    message: String,
}

fn call_tool(params: Option<&Json>) -> Result<Json, RpcError> {
    let params = params.ok_or_else(|| RpcError {
        code: -32602,
        message: "Invalid params: missing 'params'".to_string(),
    })?;
    let name = params
        .get("name")
        .and_then(Json::as_str)
        .ok_or_else(|| RpcError {
            code: -32602,
            message: "Invalid params: missing tool 'name'".to_string(),
        })?;
    let empty = Json::Obj(Vec::new());
    let arguments = match params.get("arguments") {
        None | Some(Json::Null) => &empty,
        Some(args @ Json::Obj(_)) => args,
        Some(other) => {
            return Err(RpcError {
                code: -32602,
                message: format!(
                    "Invalid params: 'arguments' must be an object, got {}",
                    json_type_name(other)
                ),
            })
        }
    };
    let _guard = acquire_call_slot().ok_or_else(|| RpcError {
        code: -32000,
        message: format!("Server busy: max concurrent tool calls ({}) exceeded", MAX_CONCURRENT_CALLS),
    })?;
    let started = Instant::now();
    let (text, is_error) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch_tool(name, arguments)))
            .unwrap_or_else(|_| ("internal error: tool panicked".to_string(), true));
    let elapsed_ms = started.elapsed().as_millis() as f64;
    Ok(tool_content(&text, is_error, elapsed_ms))
}

fn tool_content(text: &str, is_error: bool, duration_ms: f64) -> Json {
    let (status, error_json) = if is_error {
        let rich = crate::diagnostics::error_json_rich(text, None);
        let parsed = parse_json(&rich).unwrap_or(Json::Null);
        let kind = parsed
            .get("kind")
            .and_then(Json::as_str)
            .unwrap_or("runtime_error")
            .to_string();
        (kind, parsed)
    } else {
        ("success".to_string(), Json::Null)
    };
    jobj(vec![
        (
            "content",
            Json::Arr(vec![jobj(vec![
                ("type", jstr("text")),
                ("text", jstr(text)),
            ])]),
        ),
        (
            "structuredContent",
            jobj(vec![
                ("ok", Json::Bool(!is_error)),
                ("status", jstr(&status)),
                ("output", jstr(text)),
                ("error", error_json),
                ("duration_ms", Json::Num(duration_ms)),
            ]),
        ),
        ("isError", Json::Bool(is_error)),
    ])
}

fn reject_unknown_args(tool: &str, args: &Json, allowed: &[&str]) -> Result<(), String> {
    if let Json::Obj(pairs) = args {
        for (k, _) in pairs {
            if !allowed.contains(&k.as_str()) {
                return Err(format!("{}: unexpected argument '{}'", tool, k));
            }
        }
    }
    Ok(())
}

fn dispatch_tool(name: &str, args: &Json) -> (String, bool) {
    match name {
        "nova_run" => {
            if let Err(e) = reject_unknown_args("nova_run", args, &["source", "path", "dry_run", "limit_mem"]) {
                return (e, true);
            }
            tool_nova_run(args)
        }
        "nova_check" => {
            if let Err(e) = reject_unknown_args("nova_check", args, &["path"]) {
                return (e, true);
            }
            tool_nova_check(args)
        }
        "nova_test" => {
            if let Err(e) = reject_unknown_args("nova_test", args, &["target"]) {
                return (e, true);
            }
            tool_nova_test(args)
        }
        "nova_catalog" => {
            if let Err(e) = reject_unknown_args("nova_catalog", args, &["filter"]) {
                return (e, true);
            }
            let filter = args.get("filter").and_then(Json::as_str);
            (json_to_string(&crate::host::compact(filter.as_slice())), false)
        }
        "nova_doc" => {
            if let Err(e) = reject_unknown_args("nova_doc", args, &[]) {
                return (e, true);
            }
            (crate::docgen::builtins_json(), false)
        }
        other => (
            format!(
                "unknown tool '{}': expected one of nova_run, nova_check, nova_test, nova_doc, nova_catalog",
                other
            ),
            true,
        ),
    }
}

fn opt_str_arg<'a>(args: &'a Json, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(value)) => Ok(Some(value)),
        Some(other) => Err(format!(
            "argument '{}' must be a string, got {}",
            key,
            json_type_name(other)
        )),
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

fn tool_nova_run(args: &Json) -> (String, bool) {
    let source = match opt_str_arg(args, "source") {
        Ok(v) => v,
        Err(e) => return (e, true),
    };
    let path = match opt_str_arg(args, "path") {
        Ok(v) => v,
        Err(e) => return (e, true),
    };
    let dry_run = match args.get("dry_run") {
        None | Some(Json::Null) => false,
        Some(Json::Bool(b)) => *b,
        Some(other) => {
            return (
                format!(
                    "argument 'dry_run' must be a boolean, got {}",
                    json_type_name(other)
                ),
                true,
            )
        }
    };
    let limit_mem = match args.get("limit_mem") {
        None | Some(Json::Null) => None,
        Some(Json::Num(n)) if *n >= 0.0 && n.fract() == 0.0 => Some(*n as u64),
        Some(other) => {
            return (
                format!(
                    "argument 'limit_mem' must be a non-negative integer, got {}",
                    json_type_name(other)
                ),
                true,
            )
        }
    };
    match (source, path) {
        (Some(_), Some(_)) => ("nova_run: pass only one of 'source' or 'path'".to_string(), true),
        (None, None) => (
            "nova_run: pass 'source' (inline code) or 'path' (a .nova file)".to_string(),
            true,
        ),
        (Some(src), None) => {
            if src.len() > MAX_SOURCE_BYTES {
                return (
                    format!(
                        "nova_run: source exceeds maximum size ({} bytes)",
                        MAX_SOURCE_BYTES
                    ),
                    true,
                );
            }
            match TempNovaFile::create(src) {
                Ok(tmp) => run_file_captured_opts(&tmp.path, dry_run, limit_mem),
                Err(e) => (e, true),
            }
        }
        (None, Some(p)) => match confine_to_workspace("nova_run", p) {
            Ok(path) => run_file_captured_opts(&path, dry_run, limit_mem),
            Err(e) => (e, true),
        },
    }
}

/// Workspace root for MCP path confinement: `NOVA_MCP_ROOT`, else the cwd.
fn workspace_root() -> PathBuf {
    let root = match std::env::var_os("NOVA_MCP_ROOT") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// Resolve `raw` against the workspace root and refuse anything outside it.
/// `tool` prefixes every error message.
fn confine_to_workspace(tool: &str, raw: &str) -> Result<PathBuf, String> {
    if raw.contains('\0') {
        return Err(format!("{}: invalid path containing NUL byte", tool));
    }
    let root = workspace_root();
    let candidate = {
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        }
    };
    let canon = std::fs::canonicalize(&candidate)
        .map_err(|e| format!("{}: cannot open '{}': {}", tool, raw, e))?;
    if !canon.starts_with(&root) {
        return Err(format!(
            "{}: '{}' is outside the workspace root ({})",
            tool,
            raw,
            root.display()
        ));
    }
    Ok(canon)
}

/// The Nova CLI executable, when this process is the shipped `nova` binary.
fn cli_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if is_nova_cli(&exe) {
        Some(exe)
    } else {
        None
    }
}

/// Combine captured child stdout/stderr into one tool-result string.
fn join_child_output(stdout: String, stderr: String) -> String {
    let mut text = stdout;
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if text.is_empty() {
        text.push_str("(no output)");
    }
    text
}

fn tool_nova_check(args: &Json) -> (String, bool) {
    let path = match opt_str_arg(args, "path") {
        Ok(Some(p)) => p,
        Ok(None) => return ("nova_check: missing required 'path'".to_string(), true),
        Err(e) => return (e, true),
    };
    let confined = match confine_to_workspace("nova_check", path) {
        Ok(p) => p,
        Err(e) => return (format!("error: {}", e), true),
    };
    if let Some(exe) = cli_exe() {
        return run_check_via_cli(&exe, &confined);
    }
    match check_path(&confined) {
        Ok(text) => (text, false),
        Err(e) => (format!("error: {}", e), true),
    }
}

/// `nova check` in a sandboxed child process (`NOVA_SANDBOX=1` so compile-time
/// `import` reads stay gated), matching the CLI's output and exit status.
fn run_check_via_cli(exe: &Path, path: &Path) -> (String, bool) {
    let path_str = path.to_string_lossy().into_owned();
    let args = ["check", path_str.as_str()];
    let envs: Vec<(&str, &str)> = if unsafe_opt_out() {
        Vec::new()
    } else {
        vec![("NOVA_SANDBOX", "1")]
    };
    let (stdout, stderr, code) =
        match run_child_captured_env(exe, &args, RUN_TIMEOUT, &envs, None) {
            Ok(v) => v,
            Err(e) => return (format!("error: nova_check: {}", e), true),
        };
    let text = join_child_output(stdout, stderr).trim_end().to_string();
    let text = if text.is_empty() {
        "(no output)".to_string()
    } else {
        text
    };
    (text, code != Some(0))
}

fn check_path(path: &Path) -> Result<String, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
    let src = src.trim_start_matches('\u{feff}');
    let base = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let program = compile_in_proc(src, base)?;
    let instructions: usize = program.chunks.iter().map(|c| c.code.len()).sum();
    Ok(format!(
        "ok: {} chunk(s), {} function(s), {} instruction(s)",
        program.chunks.len(),
        program.functions.len(),
        instructions
    ))
}

fn tool_nova_test(args: &Json) -> (String, bool) {
    let target = match opt_str_arg(args, "target") {
        Ok(v) => v,
        Err(e) => return (e, true),
    };
    if let Some(exe) = cli_exe() {
        return run_test_via_cli(&exe, target);
    }
    // Fallback for unit tests / embedders (not the shipped CLI): in-process.
    let code = std::panic::catch_unwind(|| crate::testrunner::run(target, false)).unwrap_or(-1);
    (
        format!(
            "exit code: {}\n(note: the test runner writes its detailed report to the server's stdout, not into this result)",
            code
        ),
        code != 0,
    )
}

/// `nova test` in a sandboxed child process (`NOVA_SANDBOX=1`, RUN_TIMEOUT).
/// The optional target's path token is confined to the workspace root;
/// trailing testrunner flags after the path are preserved.
fn run_test_via_cli(exe: &Path, target: Option<&str>) -> (String, bool) {
    let root = workspace_root();
    let mut arg: Option<String> = None;
    if let Some(t) = target {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            let mut parts = trimmed.split_whitespace();
            let first = parts.next().unwrap_or("");
            let rest: Vec<&str> = parts.collect();
            let confined = match confine_to_workspace("nova_test", first) {
                Ok(p) => p,
                Err(e) => return (e, true),
            };
            let mut joined = confined.to_string_lossy().into_owned();
            for r in rest {
                joined.push(' ');
                joined.push_str(r);
            }
            arg = Some(joined);
        }
    }
    let mut args: Vec<&str> = vec!["test"];
    if let Some(a) = arg.as_deref() {
        args.push(a);
    }
    let envs: Vec<(&str, &str)> = if unsafe_opt_out() {
        Vec::new()
    } else {
        vec![("NOVA_SANDBOX", "1")]
    };
    let (stdout, stderr, code) =
        match run_child_captured_env(exe, &args, RUN_TIMEOUT, &envs, Some(&root)) {
            Ok(v) => v,
            Err(e) => return (format!("nova_test: {}", e), true),
        };
    let mut text = join_child_output(stdout, stderr);
    let ok = code == Some(0);
    if !ok {
        match code {
            Some(c) => text.push_str(&format!("\n[exit code: {}]", c)),
            None => text.push_str("\n[process did not exit normally]"),
        }
    }
    (text, !ok)
}

// ---------------------------------------------------------------------------
// Nova execution
// ---------------------------------------------------------------------------

/// The full front end shared with the CLI: lex, parse, expand imports,
/// compile, optimize.
fn compile_in_proc(src: &str, base: &Path) -> Result<crate::bytecode::Program, String> {
    let tokens = crate::lexer::lex(src)?;
    let stmts = crate::parser::parse_program(tokens)?;
    let stmts = crate::modules::expand(stmts, base)?;
    let mut program = crate::compiler::compile(&stmts)?;
    if std::env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
        crate::optimizer::optimize(&mut program);
    }
    Ok(program)
}

#[allow(dead_code)]
fn run_file_captured(path: &Path) -> (String, bool) {
    run_file_captured_opts(path, false, None)
}

fn run_file_captured_opts(path: &Path, dry_run: bool, limit_mem: Option<u64>) -> (String, bool) {
    match run_via_cli_opts(path, dry_run, limit_mem) {
        Some(result) => result,
        #[cfg(test)]
        None => run_in_process_file(path),
        #[cfg(not(test))]
        None => ("nova_run: failed to start or capture the Nova worker".to_string(), true),
    }
}

/// Run `path` through this same binary's `run` subcommand and capture its
/// output. Returns `None` when the current executable is not the Nova CLI
/// (e.g. under `cargo test`), so the caller falls back to in-process execution.
#[allow(dead_code)]
fn run_via_cli(path: &Path) -> Option<(String, bool)> {
    run_via_cli_opts(path, false, None)
}

fn run_via_cli_opts(path: &Path, dry_run: bool, limit_mem: Option<u64>) -> Option<(String, bool)> {
    let exe = std::env::current_exe().ok()?;
    if !is_nova_cli(&exe) {
        return None;
    }
    let path_str = path.to_string_lossy();
    let mem_str = limit_mem.map(|n| n.to_string());
    let mut args = run_cli_args(&path_str);
    let pos = args.len() - 1; // keep file path last
    if dry_run {
        args.insert(pos, "--dry-run");
    }
    if let Some(ms) = mem_str.as_deref() {
        let idx = args.len() - 1;
        args.insert(idx, "--limit-mem");
        args.insert(idx + 1, ms);
    } else if !unsafe_opt_out() {
        let idx = args.len() - 1;
        args.insert(idx, "--limit-mem");
        args.insert(idx + 1, RUN_LIMIT_MEM);
    }
    let (stdout, stderr, code) = run_child_captured(&exe, &args, RUN_TIMEOUT).ok()?;
    let mut text = stdout;
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if text.is_empty() {
        text.push_str("(no output)");
    }
    let ok = code == Some(0);
    if !ok {
        match code {
            Some(code) => text.push_str(&format!("\n[exit code: {}]", code)),
            None => text.push_str("\n[process did not exit normally]"),
        }
    }
    Some((text, !ok))
}

/// Build the `nova run` argument vector for `nova_run`: sandboxed by default
/// (no filesystem/network/import reads, bounded ops and time), unless
/// `NOVA_MCP_UNSAFE=1` asks for the old unrestricted behavior.
fn run_cli_args(path: &str) -> Vec<&str> {
    let mut args: Vec<&str> = vec!["run"];
    if !unsafe_opt_out() {
        args.extend_from_slice(&[
            "--sandbox",
            "--limit-ops",
            RUN_LIMIT_OPS,
            "--timeout",
            RUN_TIMEOUT_MS,
        ]);
    }
    args.push(path);
    args
}

fn is_nova_cli(exe: &Path) -> bool {
    // This module is compiled only by the CLI. Renaming it does not change its role.
    if !cfg!(test) { return true; }
    exe.file_stem()
        .map(|stem| stem.to_string_lossy().eq_ignore_ascii_case("nova"))
        .unwrap_or(false)
}

/// Fallback when `nova_run` cannot spawn the CLI (embedders, unit tests):
/// execute in-process. Program output goes to this process's stdout and
/// cannot be captured, so only errors are surfaced in the result.
///
/// Note: this path does not apply the default sandbox (capabilities are
/// process-global and cannot be toggled around a single in-process call
/// safely); the shipped `nova` binary always takes the sandboxed CLI path.
#[cfg(test)]
fn run_in_process_file(path: &Path) -> (String, bool) {
    let src = match std::fs::read_to_string(path) {
        Ok(src) => src,
        Err(e) => return (format!("cannot read '{}': {}", path.display(), e), true),
    };
    let src = src.trim_start_matches('\u{feff}');
    let base = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    match compile_in_proc(src, base) {
        Ok(program) => {
            let mut machine = crate::vm::VM::new();
            match machine.run_program(&program) {
                Ok(()) => (
                    "(ran in-process: program output is written to this process's stdout and is not captured here)"
                        .to_string(),
                    false,
                ),
                Err(e) => (format!("error: {}", e), true),
            }
        }
        Err(e) => (format!("error: {}", e), true),
    }
}

/// Spawn `exe args...`, capture stdout/stderr, and kill it after `timeout`.
pub(crate) fn run_child_captured(
    exe: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(String, String, Option<i32>), String> {
    run_child_captured_env(exe, args, timeout, &[], None)
}

/// Like [`run_child_captured`], with extra environment variables and an
/// optional working directory for the child.
fn run_child_captured_env(
    exe: &Path,
    args: &[&str],
    timeout: Duration,
    envs: &[(&str, &str)],
    cwd: Option<&Path>,
) -> Result<(String, String, Option<i32>), String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot launch '{}': {}", exe.display(), e))?;
    let out_reader = child
        .stdout
        .take()
        .map(|pipe| std::thread::spawn(move || read_all(pipe)));
    let err_reader = child
        .stderr
        .take()
        .map(|pipe| std::thread::spawn(move || read_all(pipe)));

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(_) => break None,
        }
    };

    let stdout = out_reader.and_then(|h| h.join().ok()).unwrap_or_default();
    let mut stderr = err_reader.and_then(|h| h.join().ok()).unwrap_or_default();
    if timed_out {
        stderr.push_str(&format!(
            "[timed out after {}s; process killed]\n",
            timeout.as_secs()
        ));
    }
    Ok((stdout, stderr, status.and_then(|s| s.code())))
}

fn read_all(mut reader: impl Read) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n <= MAX_OUTPUT_BYTES {
                    buf.extend_from_slice(&chunk[..n]);
                } else {
                    let take = MAX_OUTPUT_BYTES.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                    truncated = true;
                    // Drain remaining bytes so the child does not block on a full pipe.
                }
            }
            Err(_) => break,
        }
    }
    let mut s = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        s.push_str("\n[output truncated at 1048576 bytes]");
    }
    s
}

/// Inline source written next to the server's working directory so imports
/// resolve against the cwd (the file is removed on drop).
struct TempNovaFile {
    path: PathBuf,
}

impl TempNovaFile {
    fn create(source: &str) -> Result<TempNovaFile, String> {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dirs: [PathBuf; 2] = [
            std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir()),
            std::env::temp_dir(),
        ];
        for dir in dirs.iter() {
            for _ in 0..64 {
                let n = SEQ.fetch_add(1, Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos() as u64)
                    .unwrap_or(0);
                let mix = nanos ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((std::process::id() as u64) << 32);
                let name = format!(".nova_mcp_{}_{:x}.nova", std::process::id(), mix);
                let path = dir.join(&name);
                // `create_new` (O_EXCL) so a pre-created file is never
                // overwritten and the name guess is not a TOCTOU window.
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(mut f) => {
                        f.write_all(source.as_bytes())
                            .map_err(|e| format!("cannot write temporary source file: {}", e))?;
                        return Ok(TempNovaFile { path });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(_) => break,
                }
            }
        }
        Err("cannot create temporary source file".to_string())
    }
}

impl Drop for TempNovaFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Server loop
// ---------------------------------------------------------------------------

/// Serve MCP over stdin/stdout until EOF or an `exit` notification.
pub fn run() -> i32 {
    std::panic::set_hook(Box::new(|info| {
        eprintln!("nova mcp: internal error: {}", info);
    }));
    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let shutting_down = std::sync::atomic::AtomicBool::new(false);

    loop {
        match read_frame(&mut reader) {
            Frame::Eof => break,
            Frame::Skip => continue,
            Frame::Body(body, legacy) => {
                let response = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    route_with_state(&body, &shutting_down)
                })) {
                    Ok(response) => response,
                    Err(_) => {
                        extract_id(&body).map(|id| error_response(&id, -32603, "Internal error"))
                    }
                };
                if let Some(response) = response {
                    let sent = if legacy { write_message(&mut out, &response) }
                        else { writeln!(out, "{}", response).and_then(|_| out.flush()) };
                    if sent.is_err() {
                        break;
                    }
                }
                if wants_exit(&body) {
                    break;
                }
            }
        }
    }
    0
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(request: &str) -> Json {
        let text = route(request).expect("expected a response");
        parse_json(&text).expect("response must be valid JSON")
    }

    fn err_code(value: &Json) -> i64 {
        match value.get("error").and_then(|e| e.get("code")) {
            Some(Json::Num(n)) => *n as i64,
            other => panic!("missing error code: {:?}", other),
        }
    }

    fn content_text(value: &Json) -> String {
        let content = value
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(|c| match c {
                Json::Arr(items) => items.first(),
                _ => None,
            })
            .and_then(|item| item.get("text"))
            .and_then(Json::as_str);
        match content {
            Some(text) => text.to_string(),
            None => panic!("no text content in {:?}", value),
        }
    }

    fn is_error(value: &Json) -> bool {
        matches!(
            value.get("result").and_then(|r| r.get("isError")),
            Some(Json::Bool(true))
        )
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nova_mcp_{}_{}_{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tool_request(id: i64, name: &str, arguments: Json) -> String {
        json_to_string(&jobj(vec![
            ("jsonrpc", jstr("2.0")),
            ("id", Json::Num(id as f64)),
            ("method", jstr("tools/call")),
            (
                "params",
                jobj(vec![("name", jstr(name)), ("arguments", arguments)]),
            ),
        ]))
    }

    // ---------------- JSON ----------------

    #[test]
    fn json_parses_and_roundtrips() {
        let text = r#"{"s":"a\"b\\c\u00e9\n\u2603","n":-12.5e2,"i":42,"t":true,"f":false,"z":null,"a":[1,2,{"k":"v"}]}"#;
        let value = parse_json(text).unwrap();
        assert_eq!(
            value.get("s").and_then(Json::as_str),
            Some("a\"b\\cé\n☃")
        );
        assert_eq!(parse_json(&json_to_string(&value)).unwrap(), value);
    }

    #[test]
    fn json_rejects_garbage_without_panicking() {
        for bad in ["", "{", "[1,", "\"\\q\"", "{\"a\" 1}", "tru", "1 2", "{\"a\":1}x"] {
            assert!(parse_json(bad).is_err(), "should reject {:?}", bad);
        }
        let deep = "[".repeat(1000) + &"]".repeat(1000);
        assert!(parse_json(&deep).is_err());
    }

    // ---------------- protocol ----------------

    #[test]
    fn initialize_reports_server_info_and_negotiates_version() {
        let r = resp(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","clientInfo":{"name":"t","version":"1"}}}"#,
        );
        assert_eq!(r.get("id").cloned(), Some(Json::Num(1.0)));
        let result = r.get("result").unwrap();
        assert_eq!(
            result.get("protocolVersion").and_then(Json::as_str),
            Some("2025-03-26")
        );
        let info = result.get("serverInfo").unwrap();
        assert_eq!(info.get("name").and_then(Json::as_str), Some("nova"));
        assert_eq!(
            info.get("version").and_then(Json::as_str),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert!(result
            .get("capabilities")
            .and_then(|c| c.get("tools"))
            .is_some());
    }

    #[test]
    fn initialize_falls_back_to_latest_version() {
        let r = resp(
            r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
        );
        assert_eq!(
            r.get("result")
                .and_then(|x| x.get("protocolVersion"))
                .and_then(Json::as_str),
            Some(LATEST_PROTOCOL_VERSION)
        );
    }

    #[test]
    fn notifications_get_no_response() {
        assert!(route(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(route(r#"{"jsonrpc":"2.0","method":"exit"}"#).is_none());
        assert!(route(r#"{"jsonrpc":"2.0","method":"unknown/notification"}"#).is_none());
        assert!(wants_exit(r#"{"jsonrpc":"2.0","method":"exit"}"#));
        assert!(!wants_exit(r#"{"jsonrpc":"2.0","method":"ping"}"#));
        assert!(!wants_exit("not json"));
    }

    #[test]
    fn ping_and_shutdown_respond() {
        let r = resp(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
        assert_eq!(r.get("result").cloned(), Some(Json::Obj(vec![])));
        let r = resp(r#"{"jsonrpc":"2.0","id":8,"method":"shutdown"}"#);
        assert_eq!(r.get("result").cloned(), Some(Json::Null));
    }

    #[test]
    fn null_id_is_echoed() {
        let r = resp(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#);
        assert_eq!(r.get("id").cloned(), Some(Json::Null));
    }

    #[test]
    fn unknown_method_is_32601_with_matching_id() {
        let r = resp(r#"{"jsonrpc":"2.0","id":42,"method":"nope"}"#);
        assert_eq!(err_code(&r), -32601);
        assert_eq!(r.get("id").cloned(), Some(Json::Num(42.0)));
        let r = resp(r#"{"jsonrpc":"2.0","id":"xyz","method":"nope"}"#);
        assert_eq!(err_code(&r), -32601);
        assert_eq!(r.get("id").and_then(Json::as_str), Some("xyz"));
    }

    #[test]
    fn malformed_messages_are_skipped() {
        assert!(route("").is_none());
        assert!(route("not json").is_none());
        assert!(route("[1,2,3]").is_none());
        assert!(route("null").is_none());
        // A request object without a method is invalid, but has an id to answer.
        let r = resp(r#"{"jsonrpc":"2.0","id":1}"#);
        assert_eq!(err_code(&r), -32600);
    }

    // ---------------- tools ----------------

    #[test]
    fn tools_list_exposes_five_tools() {
        let r = resp(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        let tools = match r.get("result").and_then(|x| x.get("tools")) {
            Some(Json::Arr(tools)) => tools,
            _ => panic!("no tools array"),
        };
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Json::as_str))
            .collect();
        assert_eq!(names, vec!["nova_run", "nova_check", "nova_test", "nova_catalog", "nova_doc"]);
        for tool in tools {
            assert!(tool
                .get("description")
                .and_then(Json::as_str)
                .map(|d| !d.is_empty())
                .unwrap_or(false));
            assert_eq!(
                tool.get("inputSchema")
                    .and_then(|s| s.get("type"))
                    .and_then(Json::as_str),
                Some("object")
            );
        }
        let check = tools
            .iter()
            .find(|t| t.get("name").and_then(Json::as_str) == Some("nova_check"))
            .unwrap();
        let required = match check.get("inputSchema").and_then(|s| s.get("required")) {
            Some(Json::Arr(req)) => req.clone(),
            _ => panic!("nova_check must require 'path'"),
        };
        assert_eq!(required, vec![jstr("path")]);
    }

    /// Workspace-local scratch dir (inside `target/`) so `nova_check`'s
    /// confinement accepts the test files.
    fn ws_tmp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!(
                "nova_mcp_ws_{}_{}_{}",
                std::process::id(),
                tag,
                N.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn nova_check_reports_counts_and_errors() {
        let dir = ws_tmp_dir("check");
        let file = dir.join("ok.nova");
        std::fs::write(&file, "fn add(a, b) { return a + b; }\nlet x = add(1, 2);\n").unwrap();
        let path = file.to_string_lossy().into_owned();

        let r = resp(&tool_request(
            3,
            "nova_check",
            jobj(vec![("path", jstr(&path))]),
        ));
        assert!(!is_error(&r));
        let text = content_text(&r);
        assert!(text.starts_with("ok:"), "{}", text);
        assert!(text.contains("chunk(s)") && text.contains("instruction(s)"), "{}", text);

        let bad = dir.join("bad.nova");
        std::fs::write(&bad, "let x = ;").unwrap();
        let r = resp(&tool_request(
            4,
            "nova_check",
            jobj(vec![("path", jstr(&bad.to_string_lossy()))]),
        ));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("error:"));

        let r = resp(&tool_request(
            5,
            "nova_check",
            jobj(vec![("path", jstr(&dir.join("missing.nova").to_string_lossy()))]),
        ));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("cannot open"), "{}", content_text(&r));

        let r = resp(&tool_request(6, "nova_check", jobj(vec![])));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("missing required 'path'"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nova_run_validates_arguments() {
        let r = resp(&tool_request(7, "nova_run", jobj(vec![])));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("pass 'source'"));

        let r = resp(&tool_request(
            8,
            "nova_run",
            jobj(vec![("source", jstr("let x = 1;")), ("path", jstr("x.nova"))]),
        ));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("only one"));

        let r = resp(&tool_request(9, "nova_run", jobj(vec![("source", Json::Num(5.0))])));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("must be a string"));
    }

    #[test]
    fn nova_run_reports_compile_errors() {
        // Unit tests run under the test harness, so `nova_run` takes the
        // in-process path and never spawns a child process.
        let r = resp(&tool_request(
            10,
            "nova_run",
            jobj(vec![("source", jstr("let x = ;"))]),
        ));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("error:"));
    }

    #[test]
    fn nova_run_executes_inline_source() {
        let r = resp(&tool_request(
            11,
            "nova_run",
            jobj(vec![("source", jstr("let a = 40 + 2;"))]),
        ));
        assert!(!is_error(&r), "{}", content_text(&r));
    }

    #[test]
    fn unknown_tool_is_a_tool_error() {
        let r = resp(&tool_request(12, "nope", jobj(vec![])));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("unknown tool 'nope'"));
    }

    #[test]
    fn tools_call_requires_a_tool_name() {
        let r = resp(r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{}}"#);
        assert_eq!(err_code(&r), -32602);
        let r = resp(r#"{"jsonrpc":"2.0","id":14,"method":"tools/call"}"#);
        assert_eq!(err_code(&r), -32602);
    }

    #[test]
    fn nova_doc_returns_builtin_json() {
        let r = resp(&tool_request(15, "nova_doc", jobj(vec![])));
        assert!(!is_error(&r));
        let text = content_text(&r);
        let docs = parse_json(&text).expect("nova_doc must return JSON");
        assert!(matches!(docs, Json::Arr(ref items) if !items.is_empty()));
    }

    // ---------------- framing ----------------

    #[test]
    fn framing_roundtrip() {
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let mut bytes = Vec::new();
        write_message(&mut bytes, body).unwrap();
        let expected = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        assert_eq!(String::from_utf8(bytes.clone()).unwrap(), expected);

        let mut reader = std::io::BufReader::new(std::io::Cursor::new(bytes));
        match read_frame(&mut reader) {
            Frame::Body(decoded, _) => assert_eq!(decoded, body),
            _ => panic!("expected a body"),
        }
        assert!(matches!(read_frame(&mut reader), Frame::Eof));
    }

    #[test]
    fn framing_reads_consecutive_messages() {
        let first = r#"{"a":1}"#;
        let second = r#"{"b":2}"#;
        let input = format!(
            "Content-Length: {}\r\n\r\n{}Content-Length: {}\r\n\r\n{}",
            first.len(),
            first,
            second.len(),
            second
        );
        let mut reader = std::io::BufReader::new(std::io::Cursor::new(input.into_bytes()));
        match read_frame(&mut reader) {
            Frame::Body(body, _) => assert_eq!(body, first),
            _ => panic!("expected the first body"),
        }
        match read_frame(&mut reader) {
            Frame::Body(body, _) => assert_eq!(body, second),
            _ => panic!("expected the second body"),
        }
        assert!(matches!(read_frame(&mut reader), Frame::Eof));
    }

    #[test]
    fn framing_skips_junk_lines_and_keeps_sync() {
        let body = r#"{"ok":true}"#;
        let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let input = format!("PASS some_test (1 ms)\r\n\r\n{}", framed);
        let mut reader = std::io::BufReader::new(std::io::Cursor::new(input.into_bytes()));
        match read_frame(&mut reader) {
            Frame::Body(decoded, _) => assert_eq!(decoded, body),
            _ => panic!("expected the framed body after junk"),
        }
    }

    #[test]
    fn framing_accepts_newline_delimited_json() {
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let mut reader = std::io::BufReader::new(std::io::Cursor::new(
            format!("{}\n", body).into_bytes(),
        ));
        match read_frame(&mut reader) {
            Frame::Body(decoded, _) => assert_eq!(decoded, body),
            _ => panic!("expected a newline-delimited body"),
        }
    }

    #[test]
    fn framing_handles_bad_content_length() {
        let input = "Content-Length: nope\r\n\r\n";
        let mut reader = std::io::BufReader::new(input.as_bytes());
        assert!(matches!(read_frame(&mut reader), Frame::Skip));
    }

    #[test]
    fn nova_run_cli_args_are_sandboxed_by_default() {
        if std::env::var("NOVA_MCP_UNSAFE").ok().as_deref() == Some("1") {
            return;
        }
        let args = run_cli_args("x.nova");
        assert_eq!(
            args,
            vec![
                "run",
                "--sandbox",
                "--limit-ops",
                RUN_LIMIT_OPS,
                "--timeout",
                RUN_TIMEOUT_MS,
                "x.nova"
            ]
        );
    }

    #[test]
    fn confine_to_workspace_blocks_paths_outside_the_root() {
        // cwd is the crate root under `cargo test`: an existing repo file is
        // inside the workspace, a file in the system temp dir is not.
        let ok = confine_to_workspace("nova_run", "Cargo.toml").unwrap();
        assert!(ok.ends_with("Cargo.toml"));
        let dir = tmp_dir("confine");
        let outside = dir.join("x.nova");
        std::fs::write(&outside, "print(1);\n").unwrap();
        let err = confine_to_workspace("nova_run", &outside.to_string_lossy()).unwrap_err();
        assert!(err.contains("outside the workspace root"), "{}", err);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nova_check_confines_paths_to_the_workspace() {
        let dir = tmp_dir("checkout");
        let outside = dir.join("x.nova");
        std::fs::write(&outside, "print(1);\n").unwrap();
        let r = resp(&tool_request(
            61,
            "nova_check",
            jobj(vec![("path", jstr(&outside.to_string_lossy()))]),
        ));
        assert!(is_error(&r));
        assert!(
            content_text(&r).contains("outside the workspace root"),
            "{}",
            content_text(&r)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn jsonrpc_version_is_validated() {
        let r = resp(r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#);
        assert_eq!(err_code(&r), -32600);
    }

    #[test]
    fn shutdown_rejects_subsequent_requests_until_exit() {
        let sd = std::sync::atomic::AtomicBool::new(false);
        let r1 = parse_json(&route_with_state(r#"{"jsonrpc":"2.0","id":1,"method":"shutdown"}"#, &sd).unwrap()).unwrap();
        assert_eq!(r1.get("result").cloned(), Some(Json::Null));
        let r2 = parse_json(&route_with_state(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, &sd).unwrap()).unwrap();
        assert_eq!(err_code(&r2), -32600);
        let r3 = parse_json(&route_with_state(r#"{"jsonrpc":"2.0","id":3,"method":"exit"}"#, &sd).unwrap()).unwrap();
        assert!(r3.get("result").is_some());
    }

    #[test]
    fn tools_reject_unknown_arguments_and_expose_strict_schema() {
        let r = resp(&tool_request(70, "nova_doc", jobj(vec![("extra", jstr("x"))])));
        assert!(is_error(&r));
        assert!(content_text(&r).contains("unexpected argument 'extra'"));
        let sc = r.get("result").and_then(|x| x.get("structuredContent")).expect("structuredContent");
        assert_eq!(sc.get("ok").cloned(), Some(Json::Bool(false)));
        let list = resp(r#"{"jsonrpc":"2.0","id":71,"method":"tools/list"}"#);
        if let Some(Json::Arr(tools)) = list.get("result").and_then(|x| x.get("tools")) {
            for tool in tools {
                let ap = tool.get("inputSchema").and_then(|s| s.get("additionalProperties"));
                assert_eq!(ap.cloned(), Some(Json::Bool(false)));
            }
        } else {
            panic!("tools array missing");
        }
    }

    #[test]
    fn nova_run_rejects_oversized_source_as_limit_error() {
        let big = "a".repeat(MAX_SOURCE_BYTES + 1);
        let r = resp(&tool_request(72, "nova_run", jobj(vec![("source", jstr(&big))])));
        assert!(is_error(&r));
        let sc = r.get("result").and_then(|x| x.get("structuredContent")).expect("structuredContent");
        assert_eq!(sc.get("status").and_then(Json::as_str), Some("limit_error"));
    }

    #[test]
    fn confine_to_workspace_rejects_nul_byte() {
        let err = confine_to_workspace("nova_run", "a\0b.nova").unwrap_err();
        assert!(err.contains("NUL byte"), "{}", err);
    }

    #[test]
    fn read_all_caps_output_size() {
        let data = vec![b'x'; MAX_OUTPUT_BYTES + 4096];
        let out = read_all(std::io::Cursor::new(data));
        assert!(out.contains("output truncated"), "missing truncation marker");
        assert!(out.len() < MAX_OUTPUT_BYTES + 128);
    }
}
