//! Nova Debug Adapter Protocol (DAP) server over stdio (`nova dap`).
//!
//! Speaks DAP (JSON messages framed with `Content-Length`, the same framing
//! as LSP) on stdin/stdout. Hand-rolled like `src/lsp.rs`: stdout carries
//! protocol messages and nothing else; all diagnostics go to stderr.
//!
//! Supported requests:
//!
//! - Lifecycle: `initialize`, `launch` (a Nova file path, `stopOnEntry`),
//!   `configurationDone`, `disconnect`, `terminate`
//! - Breakpoints: `setBreakpoints` (line numbers per source file),
//!   `setExceptionBreakpoints` (accepted, no filters)
//! - Inspection while stopped: `threads`, `stackTrace`, `scopes`,
//!   `variables` (locals of any frame, globals, and one level of container
//!   expansion), `evaluate` (an expression in the paused frame context)
//! - Execution: `continue`, `next` (step over), `stepIn`, `stepOut`, `pause`
//!
//! Events: `initialized`, `stopped` (reasons `entry`, `breakpoint`, `step`,
//! `pause`), `output`, `exited`, `terminated`.
//!
//! Architecture: the debuggee runs on the protocol thread, synchronously,
//! exactly like a classic debug adapter: the VM debug hook
//! ([`crate::vm::DebugState`]) blocks inside `VM::run_program` while the
//! client inspects the stopped program. A reader thread pumps stdin into a
//! channel so `pause` / `disconnect` are seen while the program runs.
//!
//! Limits (documented in the handoff): source line numbers are those of the
//! file after `import` expansion, so breakpoints are exact for programs
//! without imports; locals are named `local_N` (parameters keep their source
//! names); `evaluate` supports literals, names, indexing, arithmetic,
//! comparison and logical operators but not function calls.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

use crate::ast::{BinOp, Expr, Stmt, UnOp};
use crate::compiler;
use crate::lexer;
use crate::modules;
use crate::parser;
use crate::value::Value;
use crate::vm::{DebugAction, DebugState, StepMode, VM};

// ---------------------------------------------------------------------------
// Minimal JSON value, parser, and serializer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        if let Json::Obj(pairs) = self {
            for (k, v) in pairs {
                if k == key {
                    return Some(v);
                }
            }
        }
        None
    }

    fn as_str(&self) -> Option<&str> {
        if let Json::Str(s) = self {
            Some(s)
        } else {
            None
        }
    }

    fn as_f64(&self) -> Option<f64> {
        if let Json::Num(n) = self {
            Some(*n)
        } else {
            None
        }
    }

    fn as_bool(&self) -> Option<bool> {
        if let Json::Bool(b) = self {
            Some(*b)
        } else {
            None
        }
    }

    fn as_slice(&self) -> Option<&[Json]> {
        if let Json::Arr(v) = self {
            Some(v)
        } else {
            None
        }
    }
}

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        JsonParser {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn parse_root(mut self) -> Result<Json, String> {
        self.skip_ws();
        let v = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err("trailing characters after JSON value".to_string());
        }
        Ok(v)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 128 {
            return Err("JSON nesting too deep".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth),
            Some(b'[') => self.parse_array(depth),
            Some(b'"') => self.parse_string().map(Json::Str),
            Some(b't') => {
                self.expect_lit("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.expect_lit("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.expect_lit("null")?;
                Ok(Json::Null)
            }
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            _ => Err("unexpected character in JSON".to_string()),
        }
    }

    fn expect_lit(&mut self, lit: &str) -> Result<(), String> {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err("invalid JSON literal".to_string())
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1; // '{'
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(pairs));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err("expected object key".to_string());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("expected ':'".to_string());
            }
            self.pos += 1;
            let val = self.parse_value(depth + 1)?;
            pairs.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(pairs));
                }
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            let v = self.parse_value(depth + 1)?;
            items.push(v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err("expected ',' or ']'".to_string()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected string".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let b = match self.peek() {
                Some(b) => b,
                None => return Err("unterminated string".to_string()),
            };
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = match self.peek() {
                        Some(e) => e,
                        None => return Err("unterminated escape".to_string()),
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.parse_hex4()?;
                            let cp: u32 = if (0xD800..=0xDBFF).contains(&hi) {
                                if self.src[self.pos..].starts_with("\\u") {
                                    let save = self.pos;
                                    self.pos += 2;
                                    match self.parse_hex4() {
                                        Ok(lo) if (0xDC00..=0xDFFF).contains(&lo) => {
                                            0x10000
                                                + (((hi as u32) - 0xD800) << 10)
                                                + ((lo as u32) - 0xDC00)
                                        }
                                        _ => {
                                            self.pos = save;
                                            0xFFFD
                                        }
                                    }
                                } else {
                                    0xFFFD
                                }
                            } else if (0xDC00..=0xDFFF).contains(&hi) {
                                0xFFFD
                            } else {
                                hi as u32
                            };
                            out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err("invalid escape sequence".to_string()),
                    }
                }
                0x00..=0x1F => return Err("control character in string".to_string()),
                _ if b < 0x80 => {
                    out.push(b as char);
                    self.pos += 1;
                }
                _ => {
                    let ch = self.src[self.pos..]
                        .chars()
                        .next()
                        .ok_or_else(|| "invalid UTF-8".to_string())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("short \\u escape".to_string());
        }
        let mut v: u16 = 0;
        for k in 0..4 {
            let d = match self.bytes[self.pos + k] {
                b'0'..=b'9' => (self.bytes[self.pos + k] - b'0') as u16,
                b'a'..=b'f' => (self.bytes[self.pos + k] - b'a' + 10) as u16,
                b'A'..=b'F' => (self.bytes[self.pos + k] - b'A' + 10) as u16,
                _ => return Err("bad \\u escape".to_string()),
            };
            v = (v << 4) | d;
        }
        self.pos += 4;
        Ok(v)
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err("invalid number".to_string());
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err("invalid number".to_string());
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err("invalid number".to_string());
            }
        }
        let text = &self.src[start..self.pos];
        let v: f64 = text.parse().map_err(|_| "invalid number".to_string())?;
        if !v.is_finite() {
            return Err("non-finite number".to_string());
        }
        Ok(Json::Num(v))
    }
}

fn json_escape_into(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_write_into(j: &Json, out: &mut String) {
    match j {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(n) => {
            if !n.is_finite() {
                out.push_str("null");
            } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
                out.push_str(&format!("{}", *n as i64));
            } else {
                out.push_str(&format!("{}", n));
            }
        }
        Json::Str(s) => json_escape_into(s, out),
        Json::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_write_into(item, out);
            }
            out.push(']');
        }
        Json::Obj(pairs) => {
            out.push('{');
            for (i, (k, v)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_escape_into(k, out);
                out.push(':');
                json_write_into(v, out);
            }
            out.push('}');
        }
    }
}

fn json_to_string(j: &Json) -> String {
    let mut s = String::new();
    json_write_into(j, &mut s);
    s
}

fn jstr(s: &str) -> Json {
    Json::Str(s.to_string())
}

fn jint(n: usize) -> Json {
    Json::Num(n as f64)
}

fn jobj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn jarr(items: Vec<Json>) -> Json {
    Json::Arr(items)
}

// ---------------------------------------------------------------------------
// Framing (Content-Length over stdin/stdout)
// ---------------------------------------------------------------------------

enum Frame {
    Body(String),
    Skip,
    Eof,
}

fn read_frame<R: BufRead>(reader: &mut R) -> Frame {
    let mut content_length: Option<usize> = None;
    let mut saw_header = false;
    let mut header_count = 0usize;

    loop {
        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return Frame::Eof,
            Ok(_) => {}
            Err(_) => return Frame::Eof,
        }
        while matches!(line.last(), Some(b'\n') | Some(b'\r')) {
            line.pop();
        }
        if line.is_empty() {
            if saw_header {
                break;
            }
            continue;
        }
        saw_header = true;
        header_count += 1;
        if header_count > 100 {
            return Frame::Skip;
        }
        let text = String::from_utf8_lossy(&line).into_owned();
        if let Some((name, value)) = text.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }

    let n = match content_length {
        Some(n) => n,
        None => return Frame::Skip,
    };
    if n > 64 * 1024 * 1024 {
        return Frame::Skip;
    }
    let mut buf = vec![0u8; n];
    if reader.read_exact(&mut buf).is_err() {
        return Frame::Eof;
    }
    match String::from_utf8(buf) {
        Ok(s) => Frame::Body(s),
        Err(_) => Frame::Skip,
    }
}

// ---------------------------------------------------------------------------
// DAP protocol writer (every message carries an increasing `seq`)
// ---------------------------------------------------------------------------

struct DapOut<W: Write> {
    out: W,
    seq: usize,
}

impl<W: Write> DapOut<W> {
    fn new(out: W) -> Self {
        DapOut { out, seq: 0 }
    }

    fn next_seq(&mut self) -> Json {
        self.seq += 1;
        jint(self.seq)
    }

    fn send(&mut self, msg: Json) {
        let body = json_to_string(&msg);
        let _ = write!(self.out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = self.out.flush();
    }

    /// Success response echoing the request's `seq` as `request_seq`.
    fn respond(&mut self, request: &Json, command: &str, body: Json) {
        let seq = self.next_seq();
        let request_seq = request.get("seq").cloned().unwrap_or(Json::Null);
        self.send(jobj(vec![
            ("seq", seq),
            ("type", jstr("response")),
            ("request_seq", request_seq),
            ("success", Json::Bool(true)),
            ("command", jstr(command)),
            ("body", body),
        ]));
    }

    /// Error response with a DAP `ErrorResponse` body.
    fn respond_error(&mut self, request: &Json, command: &str, message: &str) {
        let seq = self.next_seq();
        let request_seq = request.get("seq").cloned().unwrap_or(Json::Null);
        self.send(jobj(vec![
            ("seq", seq),
            ("type", jstr("response")),
            ("request_seq", request_seq),
            ("success", Json::Bool(false)),
            ("command", jstr(command)),
            (
                "body",
                jobj(vec![(
                    "error",
                    jobj(vec![
                        ("id", jint(1)),
                        ("format", jstr(message)),
                        ("showUser", Json::Bool(true)),
                    ]),
                )]),
            ),
        ]));
    }

    fn event(&mut self, event: &str, body: Json) {
        let seq = self.next_seq();
        self.send(jobj(vec![
            ("seq", seq),
            ("type", jstr("event")),
            ("event", jstr(event)),
            ("body", body),
        ]));
    }
}

fn output_event(category: &str, text: &str) -> Json {
    jobj(vec![("category", jstr(category)), ("output", jstr(text))])
}

// ---------------------------------------------------------------------------
// Session state shared between the protocol loop and the VM debug hook
// ---------------------------------------------------------------------------

/// One frame of the last stop, snapshotted for inspection requests.
#[derive(Clone)]
struct StopFrame {
    /// Chunk (function) name.
    name: String,
    /// 1-based source line.
    line: u32,
    /// Local slot values of the frame.
    locals: Vec<Value>,
    /// Number of parameter slots at the start of `locals`.
    arity: usize,
}

/// Snapshot of the machine at the last stop.
struct StopSnapshot {
    /// Innermost frame first.
    frames: Vec<StopFrame>,
    globals: Vec<(String, Value)>,
}

struct Shared<W: Write> {
    out: DapOut<W>,
    rx: mpsc::Receiver<Json>,
    /// Breakpoints per normalized source path (1-based lines).
    breakpoints: HashMap<String, HashSet<u32>>,
    /// Launched program path (as sent by the client).
    program_path: Option<String>,
    /// Normalized key of `program_path` for breakpoint lookup.
    program_key: String,
    stop_on_entry: bool,
    /// DAP client line numbering (`linesStartAt1`, default true).
    lines_start_at_1: bool,
    /// Parameter names per function chunk, from the launched source.
    fn_params: HashMap<String, Vec<String>>,
    /// Snapshot of the last stop, `None` while running.
    stop: Option<StopSnapshot>,
    /// Expansible values of the last stop (`variablesReference` >= 1000).
    children: Vec<Value>,
    /// Frame depth to stop at while filtering (`None` = no step pending).
    step_target: Option<usize>,
    /// Requests received while the program runs that only make sense at a
    /// stop: served by the next `enter_stop` (or answered as errors when the
    /// program ends first).
    pending: VecDeque<Json>,
    /// The first line of the run has not been seen yet.
    entry_pending: bool,
    /// Set by terminate/disconnect.
    quit: bool,
    terminate_flag: Arc<AtomicBool>,
}

// ---------------------------------------------------------------------------
// Paths and lines
// ---------------------------------------------------------------------------

/// Normalize a source path for breakpoint matching: `file://` prefix and
/// separators dropped, case folded (Windows), trailing separators trimmed.
fn norm_path(p: &str) -> String {
    let p = p.strip_prefix("file://").unwrap_or(p);
    let mut out = p.replace('/', "\\").to_ascii_lowercase();
    while out.len() > 3 && out.ends_with('\\') {
        out.pop();
    }
    out
}

// ---------------------------------------------------------------------------
// Request dispatch
// ---------------------------------------------------------------------------

/// What the protocol loop should do after a message.
enum Flow {
    /// Keep serving.
    None,
    /// `configurationDone`: start the debuggee (blocks until it ends).
    StartRun,
    /// End the session.
    Quit,
}

fn handle_request<W: Write>(msg: &Json, sh: &mut Shared<W>) -> Flow {
    let command = msg.get("command").and_then(|m| m.as_str()).unwrap_or("");
    let args = msg.get("arguments").cloned().unwrap_or(Json::Null);
    match command {
        "initialize" => {
            sh.lines_start_at_1 = args
                .get("linesStartAt1")
                .and_then(|b| b.as_bool())
                .unwrap_or(true);
            let caps = jobj(vec![
                ("supportsConfigurationDoneRequest", Json::Bool(true)),
                ("supportsEvaluateForHovers", Json::Bool(true)),
                ("supportsTerminateRequest", Json::Bool(true)),
                ("supportsSetVariable", Json::Bool(false)),
                ("supportsConditionalBreakpoints", Json::Bool(false)),
                ("supportsFunctionBreakpoints", Json::Bool(false)),
                ("supportsStepBack", Json::Bool(false)),
                ("supportsRestartRequest", Json::Bool(false)),
                ("exceptionBreakpointFilters", jarr(Vec::new())),
            ]);
            sh.out.respond(msg, command, caps);
            sh.out.event("initialized", Json::Null);
            Flow::None
        }
        "launch" => {
            match args.get("program").and_then(|p| p.as_str()) {
                Some(path) => {
                    sh.program_path = Some(path.to_string());
                    sh.program_key = norm_path(path);
                    sh.stop_on_entry = args
                        .get("stopOnEntry")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false);
                    sh.out.respond(msg, command, Json::Null);
                }
                None => sh
                    .out
                    .respond_error(msg, command, "launch requires a 'program' path"),
            }
            Flow::None
        }
        "attach" => {
            sh.out
                .respond_error(msg, command, "attach is not supported; use launch");
            Flow::None
        }
        "setBreakpoints" => {
            let path = args
                .get("source")
                .and_then(|s| s.get("path"))
                .and_then(|p| p.as_str())
                .map(|s| s.to_string());
            let start_at_1 = sh.lines_start_at_1;
            let lines: HashSet<u32> = args
                .get("breakpoints")
                .and_then(|b| b.as_slice())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|b| b.get("line").and_then(|l| l.as_f64()))
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .map(|n| {
                            let line = n as u32;
                            if start_at_1 {
                                line.max(1)
                            } else {
                                line + 1
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            if let Some(path) = &path {
                sh.breakpoints.insert(norm_path(path), lines.clone());
            }
            let line_count = path
                .as_deref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|s| s.lines().count());
            let mut sorted: Vec<u32> = lines.iter().copied().collect();
            sorted.sort_unstable();
            let bps: Vec<Json> = sorted
                .iter()
                .map(|l| {
                    let verified = match line_count {
                        Some(count) => *l >= 1 && (*l as usize) <= count,
                        None => true,
                    };
                    jobj(vec![
                        ("verified", Json::Bool(verified)),
                        (
                            "line",
                            jint(sh.dap_line(*l) as usize),
                        ),
                        (
                            "source",
                            jobj(vec![(
                                "path",
                                jstr(path.as_deref().unwrap_or("")),
                            )]),
                        ),
                    ])
                })
                .collect();
            sh.out.respond(
                msg,
                command,
                jobj(vec![("breakpoints", jarr(bps))]),
            );
            Flow::None
        }
        "setExceptionBreakpoints" | "setFunctionBreakpoints" => {
            sh.out.respond(
                msg,
                command,
                jobj(vec![("breakpoints", jarr(Vec::new()))]),
            );
            Flow::None
        }
        "configurationDone" => {
            sh.out.respond(msg, command, Json::Null);
            Flow::StartRun
        }
        "threads" => {
            sh.out.respond(
                msg,
                command,
                jobj(vec![(
                    "threads",
                    jarr(vec![jobj(vec![
                        ("id", jint(1)),
                        ("name", jstr("main")),
                    ])]),
                )]),
            );
            Flow::None
        }
        "stackTrace" => {
            let body = match &sh.stop {
                Some(stop) => {
                    let start = args
                        .get("startFrame")
                        .and_then(|n| n.as_f64())
                        .unwrap_or(0.0) as usize;
                    let levels = args
                        .get("levels")
                        .and_then(|n| n.as_f64())
                        .map(|n| n as usize)
                        .unwrap_or(stop.frames.len());
                    let path = sh.program_path.clone().unwrap_or_default();
                    let file = Path::new(&path)
                        .file_name()
                        .and_then(|f| f.to_str())
                        .unwrap_or("")
                        .to_string();
                    let mut frames = Vec::new();
                    for (i, f) in stop.frames.iter().enumerate().skip(start).take(levels) {
                        frames.push(jobj(vec![
                            ("id", jint(i)),
                            ("name", jstr(&f.name)),
                            (
                                "source",
                                jobj(vec![
                                    ("name", jstr(&file)),
                                    ("path", jstr(&path)),
                                ]),
                            ),
                            ("line", jint(sh.dap_line(f.line) as usize)),
                            ("column", jint(1)),
                        ]));
                    }
                    Some(jobj(vec![
                        ("stackFrames", jarr(frames)),
                        ("totalFrames", jint(stop.frames.len())),
                    ]))
                }
                None => None,
            };
            match body {
                Some(b) => sh.out.respond(msg, command, b),
                None => sh.out.respond_error(msg, command, "not stopped"),
            }
            Flow::None
        }
        "scopes" => {
            let frame_id = args
                .get("frameId")
                .and_then(|n| n.as_f64())
                .unwrap_or(0.0) as usize;
            let valid = sh
                .stop
                .as_ref()
                .map_or(false, |s| frame_id < s.frames.len());
            if valid {
                let scopes = jarr(vec![
                    jobj(vec![
                        ("name", jstr("Locals")),
                        ("variablesReference", jint(100 + frame_id)),
                        ("expensive", Json::Bool(false)),
                    ]),
                    jobj(vec![
                        ("name", jstr("Globals")),
                        ("variablesReference", jint(1)),
                        ("expensive", Json::Bool(false)),
                    ]),
                ]);
                sh.out
                    .respond(msg, command, jobj(vec![("scopes", scopes)]));
            } else {
                sh.out.respond_error(msg, command, "no such frame");
            }
            Flow::None
        }
        "variables" => {
            let reference = args
                .get("variablesReference")
                .and_then(|n| n.as_f64())
                .unwrap_or(0.0) as usize;
            match sh.variables(reference) {
                Ok(vars) => sh.out.respond(
                    msg,
                    command,
                    jobj(vec![("variables", jarr(vars))]),
                ),
                Err(e) => sh.out.respond_error(msg, command, &e),
            }
            Flow::None
        }
        "evaluate" => {
            let text = args
                .get("expression")
                .and_then(|e| e.as_str())
                .unwrap_or("")
                .to_string();
            match sh.evaluate(&text) {
                Ok(v) => {
                    let reference = sh.value_reference(&v);
                    sh.out.respond(
                        msg,
                        command,
                        jobj(vec![
                            ("result", jstr(&v.display())),
                            ("type", jstr(v.type_name())),
                            ("variablesReference", jint(reference)),
                        ]),
                    );
                }
                Err(e) => sh.out.respond_error(msg, command, &e),
            }
            Flow::None
        }
        // Execution control outside a stop is a no-op (already running, or
        // nothing to resume): acknowledge so the client stays happy.
        "continue" | "next" | "stepIn" | "stepOut" | "pause" => {
            sh.out.respond(msg, command, Json::Null);
            Flow::None
        }
        "disconnect" => {
            sh.out.respond(msg, command, Json::Null);
            sh.quit = true;
            Flow::Quit
        }
        "terminate" => {
            sh.out.respond(msg, command, Json::Null);
            sh.terminate_flag.store(true, Ordering::SeqCst);
            sh.quit = true;
            sh.out.event("terminated", Json::Null);
            Flow::Quit
        }
        _ => {
            sh.out
                .respond_error(msg, command, &format!("unsupported request '{}'", command));
            Flow::None
        }
    }
}

// ---------------------------------------------------------------------------
// Stopped-state inspection: variables, children, evaluate
// ---------------------------------------------------------------------------

impl<W: Write> Shared<W> {
    /// Convert a 1-based source line to the client's numbering.
    fn dap_line(&self, line: u32) -> u32 {
        if self.lines_start_at_1 {
            line
        } else {
            line.saturating_sub(1)
        }
    }

    /// The `variablesReference` for a value: aggregates are stored in the
    /// children table so the client can expand them.
    fn value_reference(&mut self, v: &Value) -> usize {
        match v.type_name() {
            "array" | "map" | "range" => {
                self.children.push(v.clone());
                1000 + self.children.len() - 1
            }
            _ => 0,
        }
    }

    fn var_entry(&mut self, name: &str, v: &Value) -> Json {
        let reference = self.value_reference(v);
        jobj(vec![
            ("name", jstr(name)),
            ("value", jstr(&v.display())),
            ("type", jstr(v.type_name())),
            ("variablesReference", jint(reference)),
        ])
    }

    /// Variables for a `variablesReference`: 1 = globals, 100+i = locals of
    /// frame i, >= 1000 = a child value handed out earlier in this stop.
    fn variables(&mut self, reference: usize) -> Result<Vec<Json>, String> {
        if reference == 1 {
            let globals = self
                .stop
                .as_ref()
                .map(|s| s.globals.clone())
                .unwrap_or_default();
            let mut out = Vec::with_capacity(globals.len());
            for (name, v) in &globals {
                out.push(self.var_entry(name, v));
            }
            return Ok(out);
        }
        if (100..1000).contains(&reference) {
            let idx = reference - 100;
            let frame = self
                .stop
                .as_ref()
                .and_then(|s| s.frames.get(idx))
                .cloned()
                .ok_or_else(|| "no such frame".to_string())?;
            let params = self.fn_params.get(&frame.name).cloned().unwrap_or_default();
            let mut out = Vec::with_capacity(frame.locals.len());
            for (slot, v) in frame.locals.iter().enumerate() {
                let name = if slot < frame.arity {
                    params
                        .get(slot)
                        .cloned()
                        .unwrap_or_else(|| format!("local_{}", slot))
                } else {
                    format!("local_{}", slot)
                };
                out.push(self.var_entry(&name, v));
            }
            return Ok(out);
        }
        if reference >= 1000 {
            let v = self
                .children
                .get(reference - 1000)
                .cloned()
                .ok_or_else(|| "stale variables reference".to_string())?;
            let mut out = Vec::new();
            if let Some(arr) = v.as_array() {
                let items: Vec<Value> = arr.borrow().clone();
                for (i, item) in items.iter().enumerate() {
                    out.push(self.var_entry(&format!("[{}]", i), item));
                }
            } else if let Some(m) = v.as_map_cell() {
                let pairs: Vec<(Value, Value)> = m.borrow().clone();
                for (k, val) in &pairs {
                    out.push(self.var_entry(&k.display(), val));
                }
            } else if let Some((a, b)) = v.as_range() {
                out.push(self.var_entry("start", &Value::Int(a)));
                out.push(self.var_entry("end", &Value::Int(b)));
            }
            return Ok(out);
        }
        if reference == 0 {
            return Ok(Vec::new());
        }
        Err(format!("unknown variablesReference {}", reference))
    }

    /// Evaluate an expression against the top frame of the last stop (or the
    /// globals when not stopped).
    fn evaluate(&mut self, text: &str) -> Result<Value, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("empty expression".to_string());
        }
        let tokens = lexer::lex(text)?;
        let stmts = match parser::parse_program(tokens) {
            Ok(stmts) => stmts,
            // A bare expression needs its statement terminator.
            Err(_) => parser::parse_program(lexer::lex(&format!("{};", text))?)?,
        };
        let expr = match stmts.as_slice() {
            [Stmt::ExprStmt { expr, .. }] => expr,
            _ => return Err("only a single expression can be evaluated".to_string()),
        };
        let (locals, _arity, frame_name) = match self.stop.as_ref().and_then(|s| s.frames.first()) {
            Some(f) => (f.locals.clone(), f.arity, f.name.clone()),
            None => (Vec::new(), 0, String::new()),
        };
        let params = self.fn_params.get(&frame_name).cloned().unwrap_or_default();
        let globals = self
            .stop
            .as_ref()
            .map(|s| s.globals.clone())
            .unwrap_or_default();
        let ctx = EvalCtx {
            locals: &locals,
            params: &params,
            globals: &globals,
        };
        eval_expr(expr, &ctx)
    }
}

// ---------------------------------------------------------------------------
// Expression evaluation in the paused frame
// ---------------------------------------------------------------------------

/// Names visible to `evaluate`: `local_N` for every slot, parameter names,
/// then globals.
struct EvalCtx<'a> {
    locals: &'a [Value],
    params: &'a [String],
    globals: &'a [(String, Value)],
}

impl<'a> EvalCtx<'a> {
    fn lookup(&self, name: &str) -> Option<Value> {
        if let Some(rest) = name.strip_prefix("local_") {
            if let Ok(slot) = rest.parse::<usize>() {
                return self.locals.get(slot).cloned();
            }
        }
        if let Some(slot) = self.params.iter().position(|p| p == name) {
            if let Some(v) = self.locals.get(slot) {
                return Some(v.clone());
            }
        }
        self.globals
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }
}

fn eval_expr(e: &Expr, ctx: &EvalCtx) -> Result<Value, String> {
    match e {
        Expr::Int(i) => Ok(Value::Int(*i)),
        Expr::Float(f) => Ok(Value::Float(*f)),
        Expr::Str(s) => Ok(Value::Str(Rc::new(s.clone()))),
        Expr::Bool(b) => Ok(Value::Bool(*b)),
        Expr::Nil => Ok(Value::Nil),
        Expr::Var(name) => ctx
            .lookup(name)
            .ok_or_else(|| format!("unknown name '{}'", name)),
        Expr::Unary { op, expr, .. } => {
            let v = eval_expr(expr, ctx)?;
            match op {
                UnOp::Neg => match (v.as_int(), v.as_float()) {
                    (Some(i), _) => Ok(Value::Int(i.wrapping_neg())),
                    (_, Some(f)) => Ok(Value::Float(-f)),
                    _ => Err(format!("cannot negate {}", v.type_name())),
                },
                UnOp::Not => Ok(Value::Bool(!v.truthy())),
                UnOp::BitNot => v
                    .as_int()
                    .map(|i| Value::Int(!i))
                    .ok_or_else(|| format!("cannot apply '~' to {}", v.type_name())),
            }
        }
        Expr::Binary {
            op, left, right, ..
        } => {
            if *op == BinOp::And {
                let l = eval_expr(left, ctx)?;
                return if l.truthy() { eval_expr(right, ctx) } else { Ok(l) };
            }
            if *op == BinOp::Coalesce {
                let l = eval_expr(left, ctx)?;
                return if !l.is_nil() { Ok(l) } else { eval_expr(right, ctx) };
            }
            if *op == BinOp::Or {
                let l = eval_expr(left, ctx)?;
                return if l.truthy() { Ok(l) } else { eval_expr(right, ctx) };
            }
            let a = eval_expr(left, ctx)?;
            let b = eval_expr(right, ctx)?;
            eval_binary(*op, a, b)
        }
        Expr::OptIndex { target, index, .. } => {
            let t = eval_expr(target, ctx)?;
            if t.is_nil() {
                return Ok(Value::Nil);
            }
            let i = eval_expr(index, ctx)?;
            eval_index(&t, &i)
        }
        Expr::MethodCall { target, method, args, .. } => {
            let t = eval_expr(target, ctx)?;
            let mut av = Vec::with_capacity(args.len());
            for a in args {
                av.push(eval_expr(a, ctx)?);
            }
            if let Some(m) = t.as_map() {
                if let Some((_, v)) = m
                    .borrow()
                    .iter()
                    .find(|(k, _)| k.as_str_ref() == Some(method.as_str()))
                {
                    return Err(format!("dap: calling map method '{}' ({}) is not supported in watch eval", method, v.type_name()));
                }
            }
            let _ = av;
            Err(format!("dap: calling UFCS method '{}' is not supported in watch eval", method))
        }
        Expr::Index { target, index, .. } => {
            let t = eval_expr(target, ctx)?;
            let i = eval_expr(index, ctx)?;
            eval_index(&t, &i)
        }
        Expr::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(eval_expr(it, ctx)?);
            }
            Ok(Value::Array(Rc::new(RefCell::new(out))))
        }
        Expr::MapLit(pairs, _) => {
            let mut out = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                out.push((eval_expr(k, ctx)?, eval_expr(v, ctx)?));
            }
            Ok(Value::Map(Rc::new(RefCell::new(out))))
        }
        Expr::Range(a, b) => {
            let start = eval_expr(a, ctx)?;
            let end = eval_expr(&b.expr, ctx)?;
            match (start.as_int(), end.as_int()) {
                (Some(x), Some(y)) => Ok(Value::Range(x, if b.inclusive { y + 1 } else { y })),
                _ => Err("range bounds must be ints".to_string()),
            }
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            let c = eval_expr(cond, ctx)?;
            if c.truthy() {
                eval_expr(then_expr, ctx)
            } else {
                eval_expr(else_expr, ctx)
            }
        }
        Expr::Call { .. } => Err("function calls are not supported in evaluate".to_string()),
        Expr::FnLit { .. } => Err("lambda values are not supported in evaluate".to_string()),
        Expr::Match { .. } => Err("match expressions are not supported in evaluate".to_string()),
    }
}

fn eval_binary(op: BinOp, a: Value, b: Value) -> Result<Value, String> {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        let r = match op {
            BinOp::Add => Value::Int(x.wrapping_add(y)),
            BinOp::Sub => Value::Int(x.wrapping_sub(y)),
            BinOp::Mul => Value::Int(x.wrapping_mul(y)),
            BinOp::Div => {
                if y == 0 {
                    return Err("division by zero".to_string());
                }
                Value::Int(
                    x.checked_div(y)
                        .ok_or_else(|| "division overflow".to_string())?,
                )
            }
            BinOp::Mod => {
                if y == 0 {
                    return Err("modulo by zero".to_string());
                }
                Value::Int(x.wrapping_rem(y))
            }
            BinOp::Pow => Value::Int(x.wrapping_pow(u32::try_from(y).unwrap_or(0))),
            BinOp::BitAnd => Value::Int(x & y),
            BinOp::BitOr => Value::Int(x | y),
            BinOp::BitXor => Value::Int(x ^ y),
            BinOp::Shl => Value::Int(x.wrapping_shl(y as u32)),
            BinOp::Shr => Value::Int(x.wrapping_shr(y as u32)),
            BinOp::Eq => Value::Bool(x == y),
            BinOp::Ne => Value::Bool(x != y),
            BinOp::Lt => Value::Bool(x < y),
            BinOp::Le => Value::Bool(x <= y),
            BinOp::Gt => Value::Bool(x > y),
            BinOp::Ge => Value::Bool(x >= y),
            BinOp::And | BinOp::Or | BinOp::Coalesce => {
                return Err("internal: short-circuit handled by the caller".to_string())
            }
        };
        return Ok(r);
    }
    if let (Some(x), Some(y)) = (a.as_num(), b.as_num()) {
        let r = match op {
            BinOp::Add => Value::Float(x + y),
            BinOp::Sub => Value::Float(x - y),
            BinOp::Mul => Value::Float(x * y),
            BinOp::Div => Value::Float(x / y),
            BinOp::Mod => Value::Float(x % y),
            BinOp::Pow => Value::Float(x.powf(y)),
            BinOp::Eq => Value::Bool(x == y),
            BinOp::Ne => Value::Bool(x != y),
            BinOp::Lt => Value::Bool(x < y),
            BinOp::Le => Value::Bool(x <= y),
            BinOp::Gt => Value::Bool(x > y),
            BinOp::Ge => Value::Bool(x >= y),
            _ => {
                return Err(format!(
                    "cannot apply {:?} to {} and {}",
                    op,
                    a.type_name(),
                    b.type_name()
                ))
            }
        };
        return Ok(r);
    }
    match op {
        BinOp::Eq => Ok(Value::Bool(a.eq_value(&b))),
        BinOp::Ne => Ok(Value::Bool(!a.eq_value(&b))),
        BinOp::Add => Ok(Value::Str(Rc::new(format!(
            "{}{}",
            a.display(),
            b.display()
        )))),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let o = a.display().cmp(&b.display());
            Ok(Value::Bool(match op {
                BinOp::Lt => o.is_lt(),
                BinOp::Le => o.is_le(),
                BinOp::Gt => o.is_gt(),
                _ => o.is_ge(),
            }))
        }
        _ => Err(format!(
            "cannot apply {:?} to {} and {}",
            op,
            a.type_name(),
            b.type_name()
        )),
    }
}

fn eval_index(t: &Value, i: &Value) -> Result<Value, String> {
    if let Some(m) = t.as_map_cell() {
        let pairs = m.borrow();
        for (k, v) in pairs.iter() {
            if k.eq_value(i) {
                return Ok(v.clone());
            }
        }
        return Err(format!("key not found: {}", i.display()));
    }
    if let Some(arr) = t.as_fast_array() {
        let n = i
            .as_int()
            .ok_or_else(|| format!("index must be an int, got {}", i.type_name()))?;
        return crate::value::array_get_index(arr, n);
    }
    if let Some(s) = t.as_str_ref() {
        let n = i
            .as_int()
            .ok_or_else(|| format!("index must be an int, got {}", i.type_name()))?;
        let chars: Vec<char> = s.chars().collect();
        let len = chars.len() as i64;
        let mut idx = n;
        if idx < 0 {
            idx += len;
        }
        if idx < 0 || idx >= len {
            return Err(format!("index {} out of range (length {})", n, len));
        }
        return Ok(Value::Str(Rc::new(chars[idx as usize].to_string())));
    }
    Err(format!("{} is not indexable", t.type_name()))
}

// ---------------------------------------------------------------------------
// The debuggee: compile, run under the VM debug hook
// ---------------------------------------------------------------------------

fn compile_source(src: &str, base: &Path) -> Result<crate::bytecode::Program, String> {
    let tokens = lexer::lex(src)?;
    let stmts = parser::parse_program(tokens)?;
    let stmts = modules::expand(stmts, base)?;
    // Deliberately unoptimized: line-accurate breakpoints need the 1:1
    // instruction/line mapping the optimizer is free to rewrite.
    compiler::compile(&stmts)
}

fn collect_fn_params(src: &str) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    if let Ok(tokens) = lexer::lex(src) {
        if let Ok(stmts) = parser::parse_program(tokens) {
            collect_fn_params_stmts(&stmts, &mut out);
        }
    }
    out
}

fn collect_fn_params_stmts(stmts: &[Stmt], out: &mut HashMap<String, Vec<String>>) {
    for s in stmts {
        match s {
            Stmt::Fn {
                name, params, body, ..
            } => {
                out.insert(name.clone(), params.clone());
                collect_fn_params_stmts(body, out);
            }
            Stmt::If { then, els, .. } => {
                collect_fn_params_stmts(then, out);
                if let Some(e) = els {
                    collect_fn_params_stmts(e, out);
                }
            }
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::For { body, .. } => {
                collect_fn_params_stmts(body, out)
            }
            Stmt::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_fn_params_stmts(body, out);
                collect_fn_params_stmts(catch_body, out);
                if let Some(f) = finally_body {
                    collect_fn_params_stmts(f, out);
                }
            }
            Stmt::Block(b) => collect_fn_params_stmts(b, out),
            _ => {}
        }
    }
}

/// Snapshot the stopped machine for later inspection requests.
fn snapshot(st: &DebugState) -> StopSnapshot {
    let mut frames = Vec::new();
    // The current (top) frame first.
    let top_arity = st.chunks.get(st.chunk).map(|c| c.arity as usize).unwrap_or(0);
    frames.push(StopFrame {
        name: st.chunk_name.to_string(),
        line: st.line,
        arity: top_arity,
        locals: st.locals.get(st.base..).unwrap_or(&[]).to_vec(),
    });
    // Then the callers, innermost first.
    for i in (0..st.frames.len()).rev() {
        let f = &st.frames[i];
        let end = if i + 1 < st.frames.len() {
            st.frames[i + 1].base
        } else {
            st.base
        };
        let locals = st
            .locals
            .get(f.base..end)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let (name, line, arity) = match st.chunks.get(f.chunk) {
            Some(c) => (
                c.name.clone(),
                c.lines.get(f.ip.saturating_sub(1)).copied().unwrap_or(0),
                c.arity as usize,
            ),
            None => ("<unknown>".to_string(), 0, 0),
        };
        frames.push(StopFrame {
            name,
            line,
            arity,
            locals,
        });
    }
    let mut globals: Vec<(String, Value)> = st
        .globals
        .iter()
        .filter(|(_, v)| v.type_name() != "builtin")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    globals.sort_by(|a, b| a.0.cmp(&b.0));
    StopSnapshot { frames, globals }
}

fn run_program<W: Write + 'static>(shared: &Rc<RefCell<Shared<W>>>) {
    let (path, breakpoints) = {
        let sh = shared.borrow();
        let path = match &sh.program_path {
            Some(p) => p.clone(),
            None => {
                drop(sh);
                let mut sh = shared.borrow_mut();
                sh.out
                    .event("output", output_event("stderr", "error: no program launched\n"));
                sh.out.event("exited", jobj(vec![("exitCode", jint(1))]));
                sh.out.event("terminated", Json::Null);
                return;
            }
        };
        let bps = sh
            .breakpoints
            .get(&sh.program_key)
            .cloned()
            .unwrap_or_default();
        (path, bps)
    };
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            let mut sh = shared.borrow_mut();
            sh.out.event(
                "output",
                output_event("stderr", &format!("error: cannot read '{}': {}\n", path, e)),
            );
            sh.out.event("exited", jobj(vec![("exitCode", jint(1))]));
            sh.out.event("terminated", Json::Null);
            return;
        }
    };
    let base = Path::new(&path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let program = match compile_source(&src, base) {
        Ok(p) => p,
        Err(e) => {
            let mut sh = shared.borrow_mut();
            sh.out.event(
                "output",
                output_event("stderr", &format!("error: {}\n", e)),
            );
            sh.out.event("exited", jobj(vec![("exitCode", jint(1))]));
            sh.out.event("terminated", Json::Null);
            return;
        }
    };
    let mut machine = VM::new();
    {
        let mut sh = shared.borrow_mut();
        sh.fn_params = collect_fn_params(&src);
        sh.entry_pending = true;
        sh.stop = None;
        sh.children.clear();
        sh.step_target = None;
        machine.set_breakpoints(breakpoints.iter().copied());
        // Always line-step: the adapter filters stops itself, which keeps
        // breakpoints and `pause` live while the program runs.
        machine.set_step_mode(StepMode::In);
        machine.set_terminate_flag(sh.terminate_flag.clone());
    }
    let hook_shared = Rc::clone(shared);
    machine.set_debug_hook(Some(Box::new(move |st: &DebugState| {
        hook_shared.borrow_mut().on_line(st)
    })));
    // Program output must not corrupt the protocol stream: capture it and
    // forward it as `output` events at the next stop / at the end.
    crate::vm::begin_output_capture();
    let result = machine.run_program(&program);
    machine.set_debug_hook(None);
    shared.borrow_mut().on_program_end(result);
}

// ---------------------------------------------------------------------------
// VM hook: stop filtering and the stopped-state request loop
// ---------------------------------------------------------------------------

impl<W: Write + 'static> Shared<W> {
    /// Called by the VM once per source line. Decides whether this line is a
    /// real stop (breakpoint, step target, pause, entry) and, when it is,
    /// blocks servicing inspection requests until the client resumes.
    fn on_line(&mut self, st: &DebugState) -> DebugAction {
        if self.quit {
            return DebugAction::Step;
        }
        let mut reason: Option<String> = None;
        if self.entry_pending {
            self.entry_pending = false;
            if self.stop_on_entry {
                reason = Some("entry".to_string());
            }
        }
        if reason.is_none()
            && self
                .breakpoints
                .get(&self.program_key)
                .map_or(false, |s| s.contains(&st.line))
        {
            reason = Some("breakpoint".to_string());
        }
        if reason.is_none() {
            if let Some(target) = self.step_target {
                if st.frame_depth <= target {
                    self.step_target = None;
                    reason = Some("step".to_string());
                }
            }
        }
        if reason.is_none() {
            // No stop on this line: handle requests that arrived while the
            // program runs. Control requests act immediately; everything
            // else is deferred to the next stop (a real client never sends
            // inspection requests mid-run, a piped script does).
            loop {
                match self.rx.try_recv() {
                    Ok(msg) => {
                        let command = msg
                            .get("command")
                            .and_then(|m| m.as_str())
                            .unwrap_or("")
                            .to_string();
                        match command.as_str() {
                            "pause" => {
                                handle_request(&msg, self);
                                reason = Some("pause".to_string());
                                break;
                            }
                            "disconnect" | "terminate" | "setBreakpoints"
                            | "setExceptionBreakpoints" | "setFunctionBreakpoints" => {
                                handle_request(&msg, self);
                                if self.quit {
                                    return DebugAction::Step;
                                }
                            }
                            _ => self.pending.push_back(msg),
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        // Client went away while running: let the program
                        // finish (the session loop exits on the closed
                        // channel right after).
                        return DebugAction::Step;
                    }
                }
            }
        }
        match reason {
            Some(reason) => self.enter_stop(st, &reason),
            None => DebugAction::Step,
        }
    }

    /// Report a stop to the client and serve requests until it resumes.
    fn enter_stop(&mut self, st: &DebugState, reason: &str) -> DebugAction {
        self.flush_program_output();
        self.stop = Some(snapshot(st));
        self.children.clear();
        self.out.event(
            "stopped",
            jobj(vec![
                ("reason", jstr(reason)),
                ("threadId", jint(1)),
                ("allThreadsStopped", Json::Bool(true)),
            ]),
        );
        let depth = st.frame_depth;
        loop {
            // Requests queued before this stop are served first, in order.
            let msg = match self.pending.pop_front() {
                Some(m) => m,
                None => match self.rx.recv() {
                    Ok(m) => m,
                    Err(_) => {
                        // Client went away while stopped: resume and let the
                        // program finish; the session loop exits on the closed
                        // channel right after.
                        return DebugAction::Step;
                    }
                },
            };
            let command = msg
                .get("command")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            match command.as_str() {
                "continue" => {
                    self.out.respond(&msg, &command, Json::Null);
                    self.step_target = None;
                    self.stop = None;
                    self.children.clear();
                    return DebugAction::Step;
                }
                "next" => {
                    self.out.respond(&msg, &command, Json::Null);
                    self.step_target = Some(depth);
                    self.stop = None;
                    self.children.clear();
                    return DebugAction::Step;
                }
                "stepIn" => {
                    self.out.respond(&msg, &command, Json::Null);
                    self.step_target = Some(usize::MAX);
                    self.stop = None;
                    self.children.clear();
                    return DebugAction::Step;
                }
                "stepOut" => {
                    self.out.respond(&msg, &command, Json::Null);
                    self.step_target = Some(depth.saturating_sub(1));
                    self.stop = None;
                    self.children.clear();
                    return DebugAction::Step;
                }
                "pause" => {
                    // Already stopped: nothing to interrupt.
                    self.out.respond(&msg, &command, Json::Null);
                }
                "disconnect" => {
                    self.out.respond(&msg, &command, Json::Null);
                    self.quit = true;
                    self.terminate_flag.store(true, Ordering::SeqCst);
                    return DebugAction::Step;
                }
                "terminate" => {
                    self.out.respond(&msg, &command, Json::Null);
                    self.out.event("terminated", Json::Null);
                    self.quit = true;
                    self.terminate_flag.store(true, Ordering::SeqCst);
                    return DebugAction::Step;
                }
                _ => {
                    handle_request(&msg, self);
                }
            }
        }
    }

    /// Forward captured debuggee output as a DAP `output` event.
    fn flush_program_output(&mut self) {
        let text = crate::vm::take_captured_output();
        if !text.is_empty() {
            self.out.event("output", output_event("stdout", &text));
        }
    }

    /// Final events after the debuggee returns.
    fn on_program_end(&mut self, result: Result<(), String>) {
        let tail = crate::vm::end_output_capture();
        if !tail.is_empty() {
            self.out.event("output", output_event("stdout", &tail));
        }
        self.stop = None;
        self.children.clear();
        self.step_target = None;
        self.entry_pending = true;
        // Requests that waited for a stop that never came get their answer
        // now (typically "not stopped" errors).
        while let Some(msg) = self.pending.pop_front() {
            handle_request(&msg, self);
        }
        if self.quit {
            return;
        }
        match result {
            Ok(()) => {
                self.out
                    .event("exited", jobj(vec![("exitCode", jint(0))]));
                self.out.event("terminated", Json::Null);
            }
            Err(e) => {
                self.out
                    .event("output", output_event("stderr", &format!("{}\n", e)));
                self.out
                    .event("exited", jobj(vec![("exitCode", jint(1))]));
                self.out.event("terminated", Json::Null);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Run the stdio DAP server until `disconnect` / `terminate` or EOF.
/// Returns the process exit code.
pub fn run() -> i32 {
    serve_with(io::stdin(), io::stdout())
}

/// Testable core of [`run`]: `input` is pumped by a reader thread, `out`
/// receives the protocol messages.
fn serve_with<R, W>(input: R, out: W) -> i32
where
    R: Read + Send + 'static,
    W: Write + 'static,
{
    let (tx, rx) = mpsc::channel::<Json>();
    let _reader = thread::spawn(move || {
        let mut input = io::BufReader::new(input);
        loop {
            match read_frame(&mut input) {
                Frame::Eof => break,
                Frame::Skip => continue,
                Frame::Body(body) => match JsonParser::new(&body).parse_root() {
                    Ok(msg) => {
                        if tx.send(msg).is_err() {
                            break;
                        }
                    }
                    Err(_) => continue,
                },
            }
        }
    });
    let shared = Rc::new(RefCell::new(Shared {
        out: DapOut::new(out),
        rx,
        breakpoints: HashMap::new(),
        program_path: None,
        program_key: String::new(),
        stop_on_entry: false,
        lines_start_at_1: true,
        fn_params: HashMap::new(),
        stop: None,
        children: Vec::new(),
        step_target: None,
        pending: VecDeque::new(),
        entry_pending: false,
        quit: false,
        terminate_flag: Arc::new(AtomicBool::new(false)),
    }));
    loop {
        let msg = {
            let sh = shared.borrow();
            match sh.rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            }
        };
        let flow = {
            let mut sh = shared.borrow_mut();
            handle_request(&msg, &mut sh)
        };
        match flow {
            Flow::None => {}
            Flow::StartRun => {
                run_program(&shared);
                if shared.borrow().quit {
                    break;
                }
            }
            Flow::Quit => break,
        }
    }
    0
}

// ---------------------------------------------------------------------------
// Unit tests: a scripted DAP session through the real serving loop
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Write` sink that is itself `'static`, so the VM hook closure can
    /// hold it while the test reads the transcript afterwards.
    #[derive(Clone, Default)]
    struct Capture(Rc<RefCell<Vec<u8>>>);

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.borrow()).into_owned()
        }
    }

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn frame(v: Json) -> String {
        let body = json_to_string(&v);
        format!("Content-Length: {}\r\n\r\n{}", body.len(), body)
    }

    fn req(seq: usize, command: &str, args: Json) -> String {
        frame(jobj(vec![
            ("seq", jint(seq)),
            ("type", jstr("request")),
            ("command", jstr(command)),
            ("arguments", args),
        ]))
    }

    fn write_program(name: &str, src: &str) -> String {
        let dir = std::env::temp_dir().join(format!(
            "nova_dap_{}_{}",
            std::process::id(),
            name
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("prog.nova");
        std::fs::write(&file, src).unwrap();
        file.to_str().unwrap().to_string()
    }

    fn session(input: String) -> String {
        let out = Capture::default();
        let code = serve_with(io::Cursor::new(input.into_bytes()), out.clone());
        assert_eq!(code, 0);
        out.text()
    }

    #[test]
    fn scripted_session_breakpoint_variables_evaluate_continue() {
        let path = write_program(
            "bp",
            "fn add(a, b) {\n    let s = a + b;\n    return s;\n}\nlet x = add(2, 3);\nlet y = x * 2;\nprint(y);\n",
        );
        let input = [
            req(
                1,
                "initialize",
                jobj(vec![
                    ("adapterID", jstr("nova")),
                    ("linesStartAt1", Json::Bool(true)),
                ]),
            ),
            req(
                2,
                "launch",
                jobj(vec![
                    ("program", jstr(&path)),
                    ("stopOnEntry", Json::Bool(false)),
                ]),
            ),
            req(
                3,
                "setBreakpoints",
                jobj(vec![
                    ("source", jobj(vec![("path", jstr(&path))])),
                    ("breakpoints", jarr(vec![jobj(vec![("line", jint(2))])])),
                ]),
            ),
            req(4, "configurationDone", Json::Null),
            req(5, "stackTrace", jobj(vec![("threadId", jint(1))])),
            req(6, "scopes", jobj(vec![("frameId", jint(0))])),
            req(7, "variables", jobj(vec![("variablesReference", jint(100))])),
            req(
                8,
                "evaluate",
                jobj(vec![
                    ("expression", jstr("a + b")),
                    ("frameId", jint(0)),
                ]),
            ),
            req(9, "continue", jobj(vec![("threadId", jint(1))])),
        ]
        .concat();
        let text = session(input);
        println!("{}", text);
        assert!(text.contains("\"event\":\"initialized\""), "{}", text);
        assert!(text.contains("\"event\":\"stopped\""), "{}", text);
        assert!(text.contains("\"reason\":\"breakpoint\""), "{}", text);
        assert!(text.contains("\"name\":\"add\""), "{}", text);
        assert!(text.contains("\"name\":\"local_0\"") || text.contains("\"name\":\"a\""));
        assert!(text.contains("\"result\":\"5\""), "{}", text);
        // Program output is forwarded as an `output` event, never written
        // raw into the protocol stream.
        assert!(text.contains("\"category\":\"stdout\""), "{}", text);
        assert!(text.contains("\"output\":\"10\\n\""), "{}", text);
        assert!(text.contains("\"event\":\"exited\""), "{}", text);
        assert!(text.contains("\"event\":\"terminated\""), "{}", text);
        // Responses echo the request seq and command.
        assert!(text.contains("\"request_seq\":3,\"success\":true,\"command\":\"setBreakpoints\""));
    }

    #[test]
    fn stop_on_entry_then_next_steps_one_line() {
        let path = write_program("entry", "let a = 1;\nlet b = 2;\nlet c = a + b;\n");
        let input = [
            req(1, "initialize", jobj(vec![("adapterID", jstr("nova"))])),
            req(
                2,
                "launch",
                jobj(vec![
                    ("program", jstr(&path)),
                    ("stopOnEntry", Json::Bool(true)),
                ]),
            ),
            req(3, "configurationDone", Json::Null),
            req(4, "stackTrace", jobj(vec![("threadId", jint(1))])),
            req(5, "next", jobj(vec![("threadId", jint(1))])),
            req(6, "stackTrace", jobj(vec![("threadId", jint(1))])),
            req(7, "continue", jobj(vec![("threadId", jint(1))])),
            req(8, "disconnect", Json::Null),
        ]
        .concat();
        let text = session(input);
        println!("{}", text);
        assert!(text.contains("\"reason\":\"entry\""), "{}", text);
        assert!(text.contains("\"reason\":\"step\""), "{}", text);
        // First stop at line 1, second at line 2 (client numbering, 1-based).
        let first = text.find("\"line\":1,\"column\":1").expect("line 1 frame");
        let second = text.find("\"line\":2,\"column\":1").expect("line 2 frame");
        assert!(first < second);
    }

    #[test]
    fn pause_while_running_stops_and_resumes() {
        let path = write_program("pause", "let i = 0;\nwhile i < 3 {\n    i = i + 1;\n}\n");
        let input = [
            req(1, "initialize", jobj(vec![("adapterID", jstr("nova"))])),
            req(2, "launch", jobj(vec![("program", jstr(&path))])),
            req(3, "configurationDone", Json::Null),
            req(4, "pause", jobj(vec![("threadId", jint(1))])),
            req(5, "stackTrace", jobj(vec![("threadId", jint(1))])),
            req(6, "continue", jobj(vec![("threadId", jint(1))])),
        ]
        .concat();
        let text = session(input);
        println!("{}", text);
        assert!(text.contains("\"reason\":\"pause\""), "{}", text);
        assert!(text.contains("\"event\":\"terminated\""), "{}", text);
    }

    #[test]
    fn live_breakpoint_set_while_running_takes_effect() {
        let path = write_program(
            "live",
            "let i = 0;\nwhile i < 3 {\n    i = i + 1;\n}\nlet done = i;\n",
        );
        let input = [
            req(1, "initialize", jobj(vec![("adapterID", jstr("nova"))])),
            req(2, "launch", jobj(vec![("program", jstr(&path))])),
            req(3, "configurationDone", Json::Null),
            // Arrives while the program runs (line 1): applied immediately,
            // so the very first loop iteration stops at line 3.
            req(
                4,
                "setBreakpoints",
                jobj(vec![
                    ("source", jobj(vec![("path", jstr(&path))])),
                    ("breakpoints", jarr(vec![jobj(vec![("line", jint(3))])])),
                ]),
            ),
            req(5, "continue", jobj(vec![("threadId", jint(1))])),
        ]
        .concat();
        let text = session(input);
        println!("{}", text);
        let set_resp = text
            .find("\"command\":\"setBreakpoints\"")
            .expect("setBreakpoints response");
        let stopped = text.find("\"event\":\"stopped\"").expect("stopped event");
        assert!(set_resp < stopped, "breakpoint applied before the stop");
        assert!(text.contains("\"reason\":\"breakpoint\""), "{}", text);
    }

    #[test]
    fn unsupported_request_gets_an_error_response() {
        let input = [
            req(1, "initialize", jobj(vec![("adapterID", jstr("nova"))])),
            req(2, "restart", Json::Null),
            req(3, "disconnect", Json::Null),
        ]
        .concat();
        let text = session(input);
        assert!(text.contains("\"success\":false"), "{}", text);
        assert!(text.contains("unsupported request 'restart'"), "{}", text);
    }
}
