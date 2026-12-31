//! Nova Language Server Protocol (LSP) server over stdio (`nova lsp`).
//!
//! Speaks JSON-RPC 2.0 with `Content-Length` framing on stdin/stdout. All
//! diagnostics for the user go to stderr only; stdout carries protocol frames
//! and nothing else.
//!
//! Supported surface:
//!
//! - Lifecycle: `initialize`, `initialized`, `shutdown`, `exit`
//! - Documents: `textDocument/didOpen`, `didChange` (full sync), `didClose`
//!   → `textDocument/publishDiagnostics` (lex → parse → compile, plus
//!   conservative undefined-name hints)
//! - `textDocument/hover` — VM-native builtins, `builtins::docs()` entries,
//!   Nova keywords, and user-defined functions found by a light source scan
//! - `textDocument/completion` — builtins, higher-order forms, keywords
//!   (verified against `lexer::lex`), and symbols defined in the document
//! - `textDocument/signatureHelp` — parameter hints for `name(...)` calls
//! - `textDocument/documentSymbol` — `fn` declarations and top-level `let`s
//! - `textDocument/formatting` — whole-document edit via `fmt::format_source`
//! - `textDocument/references` / `prepareRename` / `rename` — identifier
//!   occurrences within the open document (declaration included)
//! - `textDocument/codeAction` — quick fixes derived from diagnostics
//! - `textDocument/semanticTokens/full` — keyword/function/variable/number/
//!   string/comment/operator/type legend, delta-encoded and capped
//! - `workspace/symbol` — symbols from every document opened so far
//!
//! Zero external crates: a minimal JSON parser/serializer lives in this file.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};

use crate::ast::{AssignTarget, Expr, Stmt};
use crate::builtins;
use crate::compiler;
use crate::fmt;
use crate::lexer;
use crate::parser;
use crate::typecheck;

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
                                // High surrogate: pair with a following \uXXXX low surrogate.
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

fn jpos(line: usize, character: usize) -> Json {
    jobj(vec![("line", jint(line)), ("character", jint(character))])
}

fn jrange(l1: usize, c1: usize, l2: usize, c2: usize) -> Json {
    jobj(vec![("start", jpos(l1, c1)), ("end", jpos(l2, c2))])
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
            // Stray blank line before any header: ignore and keep reading.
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

fn send_message<W: Write>(out: &mut W, msg: &Json) {
    let body = json_to_string(msg);
    let _ = write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
    let _ = out.flush();
}

fn respond<W: Write>(out: &mut W, id: &Json, result: Json) {
    let msg = jobj(vec![
        ("jsonrpc", jstr("2.0")),
        ("id", id.clone()),
        ("result", result),
    ]);
    send_message(out, &msg);
}

fn respond_error<W: Write>(out: &mut W, id: &Json, code: i64, message: &str) {
    let msg = jobj(vec![
        ("jsonrpc", jstr("2.0")),
        ("id", id.clone()),
        (
            "error",
            jobj(vec![
                ("code", Json::Num(code as f64)),
                ("message", jstr(message)),
            ]),
        ),
    ]);
    send_message(out, &msg);
}

fn notify<W: Write>(out: &mut W, method: &str, params: Json) {
    let msg = jobj(vec![
        ("jsonrpc", jstr("2.0")),
        ("method", jstr(method)),
        ("params", params),
    ]);
    send_message(out, &msg);
}

// ---------------------------------------------------------------------------
// Builtin / keyword knowledge
// ---------------------------------------------------------------------------

/// VM-native builtins (ids 0..=9 in vm.rs; they are not in `builtins::docs()`).
/// Signatures and descriptions mirror the REPL's `:doc` table.
const NATIVE_BUILTINS: &[(&str, &str, &str)] = &[
    ("print", "print(...values)", "Print values separated by spaces to stdout."),
    ("len", "len(x)", "Length of a string, array, or range."),
    ("push", "push(array, value)", "Append a value to an array and return the array."),
    ("pop", "pop(array)", "Remove and return the last element of an array."),
    ("str", "str(x)", "Convert a value to a string."),
    ("int", "int(x)", "Convert a value to an int."),
    ("float", "float(x)", "Convert a value to a float."),
    ("type", "type(x)", "Return the type name of a value."),
    ("assert", "assert(cond, msg?)", "Error if cond is falsy."),
    ("range", "range(a, b)", "Create an integer range a..b."),
];

const NATIVE_CATEGORY: &str = "core";

/// Language keywords: (name, syntax, short description).
const KEYWORD_DOCS: &[(&str, &str, &str)] = &[
    ("let", "let name = expr;", "Declare a variable."),
    ("fn", "fn name(params) { ... }", "Define a function."),
    ("if", "if cond { ... }", "Conditional branch."),
    ("elif", "elif cond { ... }", "Else-if branch."),
    ("else", "else { ... }", "Alternative branch for `if`."),
    ("while", "while cond { ... }", "Loop while a condition is truthy."),
    ("loop", "loop { ... }", "Loop forever until `break` or `return`."),
    ("for", "for x in iterable { ... }", "Iterate over a range, array, or string."),
    ("in", "for x in iterable", "Iteration clause of a `for` loop."),
    ("match", "match x { pat => expr, ... }", "Match expression: literal or-patterns (`1 | 2`), guards (`_ if cond`), `_` wildcard."),
    ("import", "import \"path.nova\";", "Inline another source file (relative to the importing file, once only)."),
    ("struct", "struct Name { field, other = default };", "Declare a constructor `Name(...)` returning a map; `v.field` is sugar for `v[\"field\"]`. A field default applies when the argument is nil."),
    ("return", "return expr;", "Return a value from a function."),
    ("break", "break;", "Exit the innermost loop."),
    ("continue", "continue;", "Skip to the next loop iteration."),
    ("throw", "throw expr;", "Raise a runtime error carrying a message value."),
    ("try", "try { ... } catch e { ... }", "Run a block, catching runtime errors thrown inside it."),
    ("catch", "catch e { ... }", "Error handler of a `try` block; `e` binds the error message."),
    ("true", "true", "Boolean true literal."),
    ("false", "false", "Boolean false literal."),
    ("nil", "nil", "nil / null value literal."),
    ("and", "a and b", "Logical and operator (also `&&`)."),
    ("or", "a or b", "Logical or operator (also `||`)."),
    ("not", "not x", "Logical not operator (also `!`)."),
];

/// Candidate keyword spellings. [`is_lexer_keyword`] confirms each one against
/// `lexer::lex` itself, so completion can never drift from the real lexer.
const KEYWORD_CANDIDATES: &[&str] = &[
    "let", "fn", "if", "else", "elif", "while", "loop", "for", "in", "return", "break",
    "continue", "true", "false", "nil", "match", "import", "throw", "try", "catch", "struct",
    "and", "or", "not",
];

/// Higher-order call forms inlined by the compiler: valid call names that are
/// neither builtin values nor globals. Kept in sync with `compiler.rs` by
/// `special_forms_still_compile`.
const SPECIAL_FORMS: &[(&str, &str)] = &[
    ("map", "map(iter, fn)"),
    ("filter", "filter(iter, fn)"),
    ("for_each", "for_each(iter, fn)"),
    ("reduce", "reduce(iter, [init,] fn)"),
];

fn is_special_form(name: &str) -> bool {
    SPECIAL_FORMS.iter().any(|(n, _)| *n == name)
}

/// True when the lexer tokenizes `word` as a keyword (or keyword operator)
/// rather than a plain identifier.
fn is_lexer_keyword(word: &str) -> bool {
    match lexer::lex(word) {
        Ok(tokens) => matches!(
            tokens.first(),
            Some(t) if !matches!(t.kind, lexer::Tok::Ident(_) | lexer::Tok::Eof)
        ),
        Err(_) => false,
    }
}

/// Keywords the lexer currently understands, in declaration order.
fn lexer_keywords() -> Vec<&'static str> {
    KEYWORD_CANDIDATES
        .iter()
        .copied()
        .filter(|w| is_lexer_keyword(w))
        .collect()
}

fn keyword_doc(word: &str) -> Option<(&'static str, &'static str)> {
    KEYWORD_DOCS
        .iter()
        .find(|(k, _, _)| *k == word)
        .map(|(_, sig, desc)| (*sig, *desc))
}

/// Find a builtin by name across VM-native builtins and `builtins::docs()`.
/// Returns (signature, description, category).
fn find_builtin(word: &str) -> Option<(&'static str, &'static str, &'static str)> {
    for (name, sig, desc) in NATIVE_BUILTINS {
        if *name == word {
            return Some((sig, desc, NATIVE_CATEGORY));
        }
    }
    for d in builtins::docs() {
        if d.name == word {
            return Some((d.signature, d.description, d.category));
        }
    }
    None
}

fn hover_markdown(word: &str) -> Option<String> {
    if let Some((sig, desc, cat)) = find_builtin(word) {
        return Some(format!("```\n{}\n```\n{} (builtin, {})", sig, desc, cat));
    }
    for (kw, sig, desc) in KEYWORD_DOCS {
        if *kw == word {
            return Some(format!("```\n{}\n```\n{} (keyword)", sig, desc));
        }
    }
    None
}

fn completion_item(label: &str, kind: usize, detail: &str, documentation: &str) -> Json {
    jobj(vec![
        ("label", jstr(label)),
        ("kind", jint(kind)),
        ("detail", jstr(detail)),
        ("documentation", jstr(documentation)),
    ])
}

/// Completion items: native + stdlib builtins (kind 3), higher-order forms,
/// lexer-verified keywords (kind 14), then symbols defined in the document
/// (functions kind 3, top-level lets kind 6). Names never repeat.
fn completion_items(text: Option<&str>) -> Vec<Json> {
    let mut items = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (name, sig, desc) in NATIVE_BUILTINS {
        seen.insert((*name).to_string());
        items.push(completion_item(name, 3, sig, desc));
    }
    for d in builtins::docs() {
        if !seen.insert(d.name.to_string()) {
            continue;
        }
        items.push(completion_item(d.name, 3, d.signature, d.description));
    }
    for (name, sig) in SPECIAL_FORMS {
        if !seen.insert((*name).to_string()) {
            continue;
        }
        items.push(completion_item(
            name,
            3,
            sig,
            "compiler-inlined higher-order form",
        ));
    }
    for kw in lexer_keywords() {
        if !seen.insert(kw.to_string()) {
            continue;
        }
        let (sig, desc) = keyword_doc(kw).unwrap_or(("", ""));
        items.push(completion_item(kw, 14, sig, desc));
    }
    if let Some(text) = text {
        let index = scan_document(text);
        for f in &index.fns {
            if !seen.insert(f.name.clone()) {
                continue;
            }
            items.push(completion_item(
                &f.name,
                3,
                &format!("fn {}({})", f.name, f.params.join(", ")),
                &format!("function defined at line {}", f.line + 1),
            ));
        }
        for l in &index.lets {
            if !seen.insert(l.name.clone()) {
                continue;
            }
            items.push(completion_item(
                &l.name,
                6,
                &format!("let {}", l.name),
                &format!("top-level binding at line {}", l.line + 1),
            ));
        }
    }
    items
}

// ---------------------------------------------------------------------------
// Document analysis: diagnostics, hover, formatting
// ---------------------------------------------------------------------------

/// lex → parse → compile on a fresh copy of the source (no optimizer needed).
fn check_source(src: &str) -> Result<(), String> {
    let tokens = lexer::lex(src)?;
    let stmts = parser::parse_program(tokens)?;
    let _program = compiler::compile(&stmts)?;
    Ok(())
}

/// First `line N` in an error message → 0-based LSP line (0 when absent).
fn first_error_line(msg: &str) -> usize {
    let mut from = 0usize;
    while from < msg.len() {
        let Some(rel) = msg[from..].find("line ") else {
            break;
        };
        let idx = from + rel;
        let rest = &msg[idx + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            if let Ok(n) = digits.parse::<usize>() {
                return n.saturating_sub(1);
            }
        }
        from = idx + 5;
    }
    0
}

fn warning_diagnostics(src: &str) -> Vec<Json> {
    let Ok(tokens) = lexer::lex(src) else {
        return Vec::new();
    };
    let Ok(stmts) = parser::parse_program(tokens) else {
        return Vec::new();
    };
    let raw_lines: Vec<&str> = src.split('\n').collect();
    let mut warnings = typecheck::warnings(&stmts);
    typecheck::resolve_columns(src, &mut warnings);
    warnings
        .into_iter()
        .map(|w| {
            let line0 = w.line.saturating_sub(1);
            let start_col = w.col.saturating_sub(1);
            let end_col = raw_lines
                .get(line0)
                .map(|l| l.strip_suffix('\r').unwrap_or(l).chars().count())
                .unwrap_or(start_col + 1)
                .max(start_col + 1);
            jobj(vec![
                ("range", jrange(line0, start_col, line0, end_col)),
                ("severity", jint(2)),
                ("source", jstr("nova")),
                ("code", jstr(w.code)),
                ("message", jstr(&w.message)),
            ])
        })
        .collect()
}

fn diagnostics_for(src: &str) -> Vec<Json> {
    let mut diags = match check_source(src) {
        Ok(()) => Vec::new(),
        Err(err) => {
            let line = first_error_line(&err);
            vec![jobj(vec![
                ("range", jrange(line, 0, line, 1)),
                ("severity", jint(1)),
                ("source", jstr("nova")),
                ("message", jstr(&err)),
            ])]
        }
    };
    diags.extend(undefined_name_diagnostics(src));
    let mode = typecheck::effective_mode();
    if mode != typecheck::Mode::Dynamic {
        if let Ok(tokens) = lexer::lex(src) {
            if let Ok(stmts) = parser::parse_program(tokens) {
                let mut tdiags = typecheck::check_with_file(&stmts, mode, None);
                typecheck::resolve_columns(src, &mut tdiags);
                for td in tdiags {
                    let line0 = td.line.saturating_sub(1);
                    let col0 = td.col.saturating_sub(1);
                    diags.push(jobj(vec![
                        ("range", jrange(line0, col0, line0, col0 + 1)),
                        ("severity", jint(1)),
                        ("source", jstr("nova")),
                        ("code", jstr(td.code)),
                        ("message", jstr(&td.message)),
                    ]));
                }
            }
        }
    }
    diags.extend(warning_diagnostics(src));
    diags
}

// ---------------------------------------------------------------------------
// Undefined-name hints (AST-based, deliberately conservative)
// ---------------------------------------------------------------------------

fn stmt_has_import(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Import { .. } => true,
        Stmt::If { then, els, .. } => {
            then.iter().any(stmt_has_import)
                || els.as_ref().is_some_and(|e| e.iter().any(stmt_has_import))
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::For { body, .. } => body.iter().any(stmt_has_import),
        Stmt::Fn { body, .. } | Stmt::Block(body) => body.iter().any(stmt_has_import),
        Stmt::Try { body, catch_body, finally_body, .. } => {
            body.iter().any(stmt_has_import)
                || catch_body.iter().any(stmt_has_import)
                || finally_body.as_ref().is_some_and(|f| f.iter().any(stmt_has_import))
        }
        _ => false,
    }
}

/// Collect every name the document declares (functions, lets, params, loop
/// vars, catch binders, match-pattern binders). Scope is ignored on purpose:
/// the wider the set, the fewer false positives.
fn declare_stmt(stmt: &Stmt, out: &mut HashSet<String>) {
    match stmt {
        Stmt::Let { name, init, .. } => {
            out.insert(name.clone());
            declare_expr(init, out);
        }
        Stmt::Fn { name, params, body, .. } => {
            out.insert(name.clone());
            for p in params {
                out.insert(p.clone());
            }
            for s in body {
                declare_stmt(s, out);
            }
        }
        Stmt::If { cond, then, els, .. } => {
            declare_expr(cond, out);
            for s in then {
                declare_stmt(s, out);
            }
            if let Some(e) = els {
                for s in e {
                    declare_stmt(s, out);
                }
            }
        }
        Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
            declare_expr(cond, out);
            for s in body {
                declare_stmt(s, out);
            }
        }
        Stmt::For { index, var, iter, body, .. } => {
            if let Some(i) = index {
                out.insert(i.clone());
            }
            out.insert(var.clone());
            declare_expr(iter, out);
            for s in body {
                declare_stmt(s, out);
            }
        }
        Stmt::Return { value, .. } => {
            if let Some(v) = value {
                declare_expr(v, out);
            }
        }
        Stmt::Break { .. } | Stmt::Continue { .. } | Stmt::Import { .. } => {}
        Stmt::Assign { target, value, .. } => {
            if let AssignTarget::Index { target, index } = target {
                declare_expr(target, out);
                declare_expr(index, out);
            }
            declare_expr(value, out);
        }
        Stmt::ExprStmt { expr, .. } => declare_expr(expr, out),
        Stmt::Throw { value, .. } => declare_expr(value, out),
        Stmt::Try { body, catch_name, catch_body, finally_body, .. } => {
            out.insert(catch_name.clone());
            for s in body {
                declare_stmt(s, out);
            }
            for s in catch_body {
                declare_stmt(s, out);
            }
            if let Some(f) = finally_body {
                for s in f {
                    declare_stmt(s, out);
                }
            }
        }
        Stmt::Block(stmts) => {
            for s in stmts {
                declare_stmt(s, out);
            }
        }
    }
}

fn declare_expr(expr: &Expr, out: &mut HashSet<String>) {
    match expr {
        Expr::FnLit { params, body, .. } => {
            for p in params {
                out.insert(p.clone());
            }
            for s in body {
                declare_stmt(s, out);
            }
        }
        Expr::Match { scrutinee, arms, .. } => {
            declare_expr(scrutinee, out);
            for arm in arms {
                for p in &arm.patterns {
                    match p {
                        // A bare identifier in a pattern binds a new name.
                        Expr::Var(name) => {
                            out.insert(name.clone());
                        }
                        other => declare_expr(other, out),
                    }
                }
                if let Some(g) = &arm.guard {
                    declare_expr(g, out);
                }
                declare_expr(&arm.body, out);
            }
        }
        Expr::Unary { expr, .. } => declare_expr(expr, out),
        Expr::Binary { left, right, .. } => {
            declare_expr(left, out);
            declare_expr(right, out);
        }
        Expr::Call { callee, args, .. } => {
            declare_expr(callee, out);
            for a in args {
                declare_expr(a, out);
            }
        }
        Expr::Index { target, index, .. } | Expr::OptIndex { target, index, .. } => {
            declare_expr(target, out);
            declare_expr(index, out);
        }
        Expr::MethodCall { target, args, .. } => {
            declare_expr(target, out);
            for a in args {
                declare_expr(a, out);
            }
        }
        Expr::Array(items) => {
            for i in items {
                declare_expr(i, out);
            }
        }
        Expr::MapLit(pairs, _) => {
            for (k, v) in pairs {
                declare_expr(k, out);
                declare_expr(v, out);
            }
        }
        Expr::Range(a, b) => {
            declare_expr(a, out);
            declare_expr(b, out);
        }
        Expr::Ternary { cond, then_expr, else_expr, .. } => {
            declare_expr(cond, out);
            declare_expr(then_expr, out);
            declare_expr(else_expr, out);
        }
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil | Expr::Var(_) => {}
    }
}

/// Collect `name(...)` calls whose callee is a plain variable, with the
/// 1-based source line the AST recorded.
fn calls_stmt(stmt: &Stmt, out: &mut Vec<(String, usize)>) {
    match stmt {
        Stmt::Let { init, .. } => calls_expr(init, out),
        Stmt::Fn { body, .. } | Stmt::Block(body) => {
            for s in body {
                calls_stmt(s, out);
            }
        }
        Stmt::If { cond, then, els, .. } => {
            calls_expr(cond, out);
            for s in then {
                calls_stmt(s, out);
            }
            if let Some(e) = els {
                for s in e {
                    calls_stmt(s, out);
                }
            }
        }
        Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
            calls_expr(cond, out);
            for s in body {
                calls_stmt(s, out);
            }
        }
        Stmt::For { iter, body, .. } => {
            calls_expr(iter, out);
            for s in body {
                calls_stmt(s, out);
            }
        }
        Stmt::Return { value, .. } => {
            if let Some(v) = value {
                calls_expr(v, out);
            }
        }
        Stmt::Assign { target, value, .. } => {
            if let AssignTarget::Index { target, index } = target {
                calls_expr(target, out);
                calls_expr(index, out);
            }
            calls_expr(value, out);
        }
        Stmt::ExprStmt { expr, .. } => calls_expr(expr, out),
        Stmt::Throw { value, .. } => calls_expr(value, out),
        Stmt::Try { body, catch_body, finally_body, .. } => {
            for s in body {
                calls_stmt(s, out);
            }
            for s in catch_body {
                calls_stmt(s, out);
            }
            if let Some(f) = finally_body {
                for s in f {
                    calls_stmt(s, out);
                }
            }
        }
        Stmt::Break { .. } | Stmt::Continue { .. } | Stmt::Import { .. } => {}
    }
}

fn calls_expr(expr: &Expr, out: &mut Vec<(String, usize)>) {
    match expr {
        Expr::Call { callee, args, line } => {
            if let Expr::Var(name) = callee.as_ref() {
                out.push((name.clone(), *line));
            } else {
                calls_expr(callee, out);
            }
            for a in args {
                calls_expr(a, out);
            }
        }
        Expr::Unary { expr, .. } => calls_expr(expr, out),
        Expr::Binary { left, right, .. } => {
            calls_expr(left, out);
            calls_expr(right, out);
        }
        Expr::Index { target, index, .. } | Expr::OptIndex { target, index, .. } => {
            calls_expr(target, out);
            calls_expr(index, out);
        }
        Expr::MethodCall { target, args, .. } => {
            calls_expr(target, out);
            for a in args {
                calls_expr(a, out);
            }
        }
        Expr::Array(items) => {
            for i in items {
                calls_expr(i, out);
            }
        }
        Expr::MapLit(pairs, _) => {
            for (k, v) in pairs {
                calls_expr(k, out);
                calls_expr(v, out);
            }
        }
        Expr::Range(a, b) => {
            calls_expr(a, out);
            calls_expr(b, out);
        }
        Expr::Ternary { cond, then_expr, else_expr, .. } => {
            calls_expr(cond, out);
            calls_expr(then_expr, out);
            calls_expr(else_expr, out);
        }
        Expr::FnLit { body, .. } => {
            for s in body {
                calls_stmt(s, out);
            }
        }
        Expr::Match { scrutinee, arms, .. } => {
            calls_expr(scrutinee, out);
            for arm in arms {
                for p in &arm.patterns {
                    calls_expr(p, out);
                }
                if let Some(g) = &arm.guard {
                    calls_expr(g, out);
                }
                calls_expr(&arm.body, out);
            }
        }
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Nil | Expr::Var(_) => {}
    }
}

/// Char column of the n-th (0-based) whole-word occurrence of `word`.
fn nth_word_col(line: &str, word: &str, nth: usize) -> Option<usize> {
    let chars: Vec<char> = line.chars().collect();
    let target: Vec<char> = word.chars().collect();
    let mut found = 0usize;
    let mut i = 0usize;
    while i + target.len() <= chars.len() {
        if chars[i..i + target.len()] == target[..]
            && (i == 0 || !is_ident_char(chars[i - 1]))
            && (i + target.len() == chars.len() || !is_ident_char(chars[i + target.len()]))
        {
            if found == nth {
                return Some(i);
            }
            found += 1;
            i += target.len();
        } else {
            i += 1;
        }
    }
    None
}

/// Flag calls to names that are neither declared anywhere in the document nor
/// builtins nor higher-order forms. Skipped entirely when the document imports
/// another file (imported names are invisible here) or does not parse.
fn undefined_name_diagnostics(src: &str) -> Vec<Json> {
    let Ok(tokens) = lexer::lex(src) else {
        return Vec::new();
    };
    let Ok(stmts) = parser::parse_program(tokens) else {
        return Vec::new();
    };
    if stmts.iter().any(stmt_has_import) {
        return Vec::new();
    }
    let mut declared: HashSet<String> = HashSet::new();
    for s in &stmts {
        declare_stmt(s, &mut declared);
    }
    let mut calls: Vec<(String, usize)> = Vec::new();
    for s in &stmts {
        calls_stmt(s, &mut calls);
    }
    let raw_lines: Vec<&str> = src.split('\n').collect();
    let mut used: HashMap<(usize, String), usize> = HashMap::new();
    let mut out = Vec::new();
    for (name, line1) in calls {
        if declared.contains(&name)
            || find_builtin(&name).is_some()
            || is_special_form(&name)
            || is_lexer_keyword(&name)
        {
            continue;
        }
        let line0 = line1.saturating_sub(1);
        let raw = raw_lines.get(line0).copied().unwrap_or("");
        let line_str = raw.strip_suffix('\r').unwrap_or(raw);
        let mut state = ScanState::default();
        let clean: String = sanitize_line(line_str, &mut state).into_iter().collect();
        let nth = used.entry((line0, name.clone())).or_insert(0);
        let col = nth_word_col(&clean, &name, *nth).unwrap_or(0);
        *nth += 1;
        out.push(jobj(vec![
            (
                "range",
                jrange(line0, col, line0, col + name.chars().count()),
            ),
            ("severity", jint(2)),
            ("source", jstr("nova")),
            ("code", jstr("undefined-name")),
            (
                "message",
                jstr(&format!(
                    "undefined name '{}' (not a builtin, function, or binding)",
                    name
                )),
            ),
        ]));
    }
    out
}

fn publish_diagnostics<W: Write>(out: &mut W, uri: &str, src: &str) {
    let diags = diagnostics_for(src);
    notify(
        out,
        "textDocument/publishDiagnostics",
        jobj(vec![("uri", jstr(uri)), ("diagnostics", jarr(diags))]),
    );
}

fn doc_uri(params: &Json) -> Option<String> {
    params
        .get("textDocument")?
        .get("uri")?
        .as_str()
        .map(|s| s.to_string())
}

fn doc_text(params: &Json) -> Option<String> {
    params
        .get("textDocument")?
        .get("text")?
        .as_str()
        .map(|s| s.to_string())
}

fn changed_text(params: &Json) -> Option<String> {
    let changes = params.get("contentChanges")?.as_slice()?;
    // Full sync: the last change carries the complete document text.
    changes.last()?.get("text")?.as_str().map(|s| s.to_string())
}

fn position_param(params: &Json) -> Option<(usize, usize)> {
    let pos = params.get("position")?;
    let line = pos.get("line")?.as_f64()?;
    let ch = pos.get("character")?.as_f64()?;
    if !line.is_finite() || !ch.is_finite() || line < 0.0 || ch < 0.0 {
        return None;
    }
    Some((line as usize, ch as usize))
}

/// Extract the identifier under (or immediately before) the 0-based position.
/// Returns (word, start_char, end_char) where start/end are char indices on the line.
fn word_at(text: &str, line: usize, character: usize) -> Option<(String, usize, usize)> {
    let raw_line = text.split('\n').nth(line)?;
    let line_str = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    let chars: Vec<char> = line_str.chars().collect();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';

    let idx = if character < chars.len() && is_word(chars[character]) {
        character
    } else if character > 0 && character - 1 < chars.len() && is_word(chars[character - 1]) {
        character - 1
    } else {
        return None;
    };

    let mut start = idx;
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    let mut end = idx;
    while end < chars.len() && is_word(chars[end]) {
        end += 1;
    }
    let word: String = chars[start..end].iter().collect();
    Some((word, start, end))
}

// ---------------------------------------------------------------------------
// Light source scanning (line/column aware; strings and comments ignored)
// ---------------------------------------------------------------------------

/// Cross-line state for [`sanitize_line`] (block comments span lines).
#[derive(Clone, Copy, Default)]
struct ScanState {
    in_block_comment: bool,
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Blank out string bodies and comments, keeping every column in place so
/// indices into the result stay valid for the original line.
fn sanitize_line(line: &str, state: &mut ScanState) -> Vec<char> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = vec![' '; chars.len()];
    let mut i = 0usize;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        if state.in_block_comment {
            if c == '*' && chars.get(i + 1) == Some(&'/') {
                state.in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => in_string = true,
            '/' if chars.get(i + 1) == Some(&'/') => break,
            '/' if chars.get(i + 1) == Some(&'*') => {
                state.in_block_comment = true;
                i += 2;
                continue;
            }
            _ => out[i] = c,
        }
        i += 1;
    }
    out
}

fn sanitized_lines(text: &str) -> Vec<Vec<char>> {
    let mut state = ScanState::default();
    text.split('\n')
        .map(|raw| sanitize_line(raw.strip_suffix('\r').unwrap_or(raw), &mut state))
        .collect()
}

/// A `fn name(params)` declaration found by the light scan.
#[derive(Debug, Clone, PartialEq)]
struct FnSymbol {
    name: String,
    params: Vec<String>,
    /// 0-based line and char column of the `fn` keyword.
    line: usize,
    col: usize,
    name_col: usize,
    end_line: usize,
    end_col: usize,
}

/// A top-level `let name = ...;` found by the light scan.
#[derive(Debug, Clone, PartialEq)]
struct LetSymbol {
    name: String,
    line: usize,
    col: usize,
    name_col: usize,
    end_line: usize,
    end_col: usize,
}

#[derive(Debug, Default)]
struct DocIndex {
    fns: Vec<FnSymbol>,
    lets: Vec<LetSymbol>,
}

fn next_word_in_line(line: &[char], from: usize) -> Option<(String, usize, usize)> {
    let mut i = from;
    while i < line.len() && line[i].is_whitespace() {
        i += 1;
    }
    if i >= line.len() || !is_ident_char(line[i]) {
        return None;
    }
    let start = i;
    while i < line.len() && is_ident_char(line[i]) {
        i += 1;
    }
    Some((line[start..i].iter().collect(), start, i))
}

/// First occurrence of `target` at or after (line, col), scanning forward.
fn next_char(lines: &[Vec<char>], line: usize, col: usize, target: char) -> Option<(usize, usize)> {
    for li in line..lines.len() {
        let from = if li == line { col } else { 0 };
        for ci in from..lines[li].len() {
            if lines[li][ci] == target {
                return Some((li, ci));
            }
        }
    }
    None
}

/// Position of the `}` matching the `{` at (line, col).
fn matching_brace(lines: &[Vec<char>], line: usize, col: usize) -> Option<(usize, usize)> {
    let mut depth = 0isize;
    for li in line..lines.len() {
        let from = if li == line { col } else { 0 };
        for ci in from..lines[li].len() {
            match lines[li][ci] {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((li, ci));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn push_param(params: &mut Vec<String>, cur: &mut String) {
    let p = cur.trim();
    if !p.is_empty() {
        params.push(p.to_string());
    }
    cur.clear();
}

/// Parse a `(a, b, ...)` parameter list starting at the `(` at (line, col).
/// Returns (params, position of the closing `)`).
fn parse_param_list(
    lines: &[Vec<char>],
    line: usize,
    col: usize,
) -> Option<(Vec<String>, usize, usize)> {
    let mut params = Vec::new();
    let mut cur = String::new();
    let mut depth = 0isize;
    for li in line..lines.len() {
        let from = if li == line { col } else { 0 };
        for ci in from..lines[li].len() {
            let c = lines[li][ci];
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth == 0 {
                        push_param(&mut params, &mut cur);
                        return Some((params, li, ci));
                    }
                }
                ',' if depth == 1 => push_param(&mut params, &mut cur),
                _ if depth == 1 => cur.push(c),
                _ => {}
            }
        }
    }
    None
}

/// End of the statement starting at (line, col): just past the `;` at the
/// starting nesting depth, or the delimiter that closes the enclosing block.
fn find_stmt_end(lines: &[Vec<char>], line: usize, col: usize) -> Option<(usize, usize)> {
    let mut depth = 0isize;
    for li in line..lines.len() {
        let from = if li == line { col } else { 0 };
        for ci in from..lines[li].len() {
            match lines[li][ci] {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth < 0 {
                        return Some((li, ci));
                    }
                }
                ';' if depth == 0 => return Some((li, ci + 1)),
                _ => {}
            }
        }
    }
    None
}

fn scan_fn(lines: &[Vec<char>], line: usize, fn_start: usize, fn_end: usize) -> Option<FnSymbol> {
    let (name, name_start, after_name) = next_word_in_line(&lines[line], fn_end)?;
    let (open_line, open_col) = next_char(lines, line, after_name, '(')?;
    let (params, close_line, close_col) = parse_param_list(lines, open_line, open_col)?;
    let (brace_line, brace_col) = next_char(lines, close_line, close_col + 1, '{')?;
    let (end_line, end_col) = matching_brace(lines, brace_line, brace_col)?;
    Some(FnSymbol {
        name,
        params,
        line,
        col: fn_start,
        name_col: name_start,
        end_line,
        end_col: end_col + 1,
    })
}

fn scan_let(lines: &[Vec<char>], line: usize, let_start: usize, let_end: usize) -> Option<LetSymbol> {
    let (name, name_start, after_name) = next_word_in_line(&lines[line], let_end)?;
    let (end_line, end_col) =
        find_stmt_end(lines, line, after_name).unwrap_or((line, lines[line].len()));
    Some(LetSymbol {
        name,
        line,
        col: let_start,
        name_col: name_start,
        end_line,
        end_col,
    })
}

/// One pass over the document: every `fn name(...)` declaration and every
/// top-level `let`. Tolerant of broken source (it never parses).
fn scan_document(text: &str) -> DocIndex {
    let lines = sanitized_lines(text);
    let mut index = DocIndex::default();
    let mut depth = 0isize;
    for li in 0..lines.len() {
        let line = &lines[li];
        let mut word = String::new();
        let mut word_start = 0usize;
        let mut ci = 0usize;
        while ci <= line.len() {
            let c = line.get(ci).copied().unwrap_or(' ');
            if is_ident_char(c) {
                if word.is_empty() {
                    word_start = ci;
                }
                word.push(c);
                ci += 1;
                continue;
            }
            if !word.is_empty() {
                let word_end = ci;
                let w = std::mem::take(&mut word);
                if w == "fn" {
                    if let Some(sym) = scan_fn(&lines, li, word_start, word_end) {
                        index.fns.push(sym);
                    }
                } else if w == "let" && depth == 0 {
                    if let Some(sym) = scan_let(&lines, li, word_start, word_end) {
                        index.lets.push(sym);
                    }
                }
            }
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            ci += 1;
        }
        if depth < 0 {
            depth = 0; // unbalanced text while typing: resync per line
        }
    }
    index
}

fn user_fn_hover_markdown(text: &str, word: &str) -> Option<String> {
    let index = scan_document(text);
    let f = index.fns.iter().find(|f| f.name == word)?;
    Some(format!(
        "```\nfn {}({})\n```\nuser-defined function · arity {} · line {}",
        f.name,
        f.params.join(", "),
        f.params.len(),
        f.line + 1
    ))
}

fn hover_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let Some(uri) = doc_uri(params) else {
        return Json::Null;
    };
    let Some(text) = docs.get(&uri) else {
        return Json::Null;
    };
    let Some((line, character)) = position_param(params) else {
        return Json::Null;
    };
    let Some((word, start, end)) = word_at(text, line, character) else {
        return Json::Null;
    };
    let md = match hover_markdown(&word) {
        Some(md) => md,
        None => match user_fn_hover_markdown(text, &word) {
            Some(md) => md,
            None => return Json::Null,
        },
    };
    jobj(vec![
        (
            "contents",
            jobj(vec![("kind", jstr("markdown")), ("value", jstr(&md))]),
        ),
        ("range", jrange(line, start, line, end)),
    ])
}

/// End position of the whole document: (line = count of '\n', char = last line length).
fn doc_end_position(text: &str) -> (usize, usize) {
    let mut line = 0usize;
    let mut start_of_last = 0usize;
    for (i, ch) in text.char_indices() {
        if ch == '\n' {
            line += 1;
            start_of_last = i + 1;
        }
    }
    let last_raw = &text[start_of_last..];
    let last = last_raw.strip_suffix('\r').unwrap_or(last_raw);
    (line, last.chars().count())
}

fn formatting_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let Some(uri) = doc_uri(params) else {
        return Json::Null;
    };
    let Some(text) = docs.get(&uri) else {
        return Json::Null;
    };
    let Ok(formatted) = fmt::format_source(text) else {
        return Json::Null;
    };
    let (end_line, end_char) = doc_end_position(text);
    let edit = jobj(vec![
        ("range", jrange(0, 0, end_line, end_char)),
        ("newText", jstr(&formatted)),
    ]);
    jarr(vec![edit])
}

// ---------------------------------------------------------------------------
// Signature help
// ---------------------------------------------------------------------------

/// The call the cursor sits inside: callee name and 0-based parameter index.
#[derive(Debug, Clone, PartialEq)]
struct CallCtx {
    name: String,
    param_index: usize,
}

#[derive(Debug, Clone, PartialEq)]
struct SignatureInfo {
    label: String,
    documentation: String,
    parameters: Vec<String>,
}

struct ParenEntry {
    kind: char,
    name: Option<String>,
    commas: usize,
}

/// Enclosing call at (line, character): scan up to the cursor keeping a stack
/// of open delimiters; commas count for the innermost `(` only.
fn call_context_at(text: &str, line: usize, character: usize) -> Option<CallCtx> {
    let mut stack: Vec<ParenEntry> = Vec::new();
    let mut word = String::new();
    let mut state = ScanState::default();
    let mut in_string = false;

    'outer: for (li, raw) in text.split('\n').enumerate() {
        let chars: Vec<char> = raw.strip_suffix('\r').unwrap_or(raw).chars().collect();
        let mut ci = 0usize;
        while ci < chars.len() {
            if li == line && ci >= character {
                break 'outer;
            }
            let c = chars[ci];
            if state.in_block_comment {
                if c == '*' && chars.get(ci + 1) == Some(&'/') {
                    state.in_block_comment = false;
                    ci += 2;
                } else {
                    ci += 1;
                }
                continue;
            }
            if in_string {
                if c == '\\' {
                    ci += 2;
                    continue;
                }
                if c == '"' {
                    in_string = false;
                }
                ci += 1;
                continue;
            }
            match c {
                '"' => {
                    in_string = true;
                    word.clear();
                }
                '/' if chars.get(ci + 1) == Some(&'/') => break,
                '/' if chars.get(ci + 1) == Some(&'*') => {
                    state.in_block_comment = true;
                    ci += 1;
                }
                _ if is_ident_char(c) => word.push(c),
                '(' => {
                    let name = if word.is_empty() {
                        None
                    } else {
                        Some(std::mem::take(&mut word))
                    };
                    stack.push(ParenEntry {
                        kind: '(',
                        name,
                        commas: 0,
                    });
                }
                '[' | '{' => {
                    stack.push(ParenEntry {
                        kind: c,
                        name: None,
                        commas: 0,
                    });
                    word.clear();
                }
                ')' | ']' | '}' => {
                    stack.pop();
                    word.clear();
                }
                ',' => {
                    if let Some(top) = stack.last_mut() {
                        if top.kind == '(' {
                            top.commas += 1;
                        }
                    }
                    word.clear();
                }
                c if c.is_whitespace() => {}
                _ => word.clear(),
            }
            ci += 1;
        }
    }

    if in_string {
        return None;
    }
    let top = stack.last()?;
    if top.kind != '(' {
        return None;
    }
    Some(CallCtx {
        name: top.name.clone()?,
        param_index: top.commas,
    })
}

/// Parameter labels of the first `(...)` group in a signature string.
fn signature_params(sig: &str) -> Vec<String> {
    let Some(open) = sig.find('(') else {
        return Vec::new();
    };
    let mut depth = 0isize;
    let mut close = None;
    for (i, c) in sig[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return Vec::new();
    };
    sig[open + 1..close]
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Signature for a builtin first, then for a function defined in the document.
fn signature_info_for(name: &str, text: Option<&str>) -> Option<SignatureInfo> {
    if let Some((sig, desc, cat)) = find_builtin(name) {
        return Some(SignatureInfo {
            label: sig.to_string(),
            documentation: format!("{} (builtin, {})", desc, cat),
            parameters: signature_params(sig),
        });
    }
    let text = text?;
    let index = scan_document(text);
    let f = index.fns.iter().find(|f| f.name == name)?;
    Some(SignatureInfo {
        label: format!("fn {}({})", f.name, f.params.join(", ")),
        documentation: format!("user-defined function (arity {})", f.params.len()),
        parameters: f.params.clone(),
    })
}

fn signature_help_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let Some(uri) = doc_uri(params) else {
        return Json::Null;
    };
    let Some(text) = docs.get(&uri) else {
        return Json::Null;
    };
    let Some((line, character)) = position_param(params) else {
        return Json::Null;
    };
    let Some(ctx) = call_context_at(text, line, character) else {
        return Json::Null;
    };
    let Some(info) = signature_info_for(&ctx.name, Some(text)) else {
        return Json::Null;
    };
    let active = if info.parameters.is_empty() {
        0
    } else {
        ctx.param_index.min(info.parameters.len() - 1)
    };
    let parameters: Vec<Json> = info
        .parameters
        .iter()
        .map(|p| jobj(vec![("label", jstr(p))]))
        .collect();
    jobj(vec![
        (
            "signatures",
            jarr(vec![jobj(vec![
                ("label", jstr(&info.label)),
                ("documentation", jstr(&info.documentation)),
                ("parameters", jarr(parameters)),
            ])]),
        ),
        ("activeSignature", jint(0)),
        ("activeParameter", jint(active)),
    ])
}

// ---------------------------------------------------------------------------
// Document symbols
// ---------------------------------------------------------------------------

fn document_symbol_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let Some(uri) = doc_uri(params) else {
        return Json::Null;
    };
    let Some(text) = docs.get(&uri) else {
        return Json::Null;
    };
    let index = scan_document(text);
    let mut entries: Vec<(usize, usize, Json)> = Vec::new();
    for f in &index.fns {
        let sel_end = f.name_col + f.name.chars().count();
        entries.push((
            f.line,
            f.col,
            jobj(vec![
                ("name", jstr(&f.name)),
                (
                    "detail",
                    jstr(&format!("fn {}({})", f.name, f.params.join(", "))),
                ),
                ("kind", jint(12)),
                ("range", jrange(f.line, f.col, f.end_line, f.end_col)),
                ("selectionRange", jrange(f.line, f.name_col, f.line, sel_end)),
            ]),
        ));
    }
    for l in &index.lets {
        let sel_end = l.name_col + l.name.chars().count();
        entries.push((
            l.line,
            l.col,
            jobj(vec![
                ("name", jstr(&l.name)),
                ("detail", jstr(&format!("let {}", l.name))),
                ("kind", jint(13)),
                ("range", jrange(l.line, l.col, l.end_line, l.end_col)),
                ("selectionRange", jrange(l.line, l.name_col, l.line, sel_end)),
            ]),
        ));
    }
    entries.sort_by_key(|(line, col, _)| (*line, *col));
    jarr(entries.into_iter().map(|(_, _, j)| j).collect())
}

// ---------------------------------------------------------------------------
// References, prepareRename, rename
// ---------------------------------------------------------------------------

/// The identifier at the cursor, with its 0-based line and char column span.
#[derive(Debug, Clone, PartialEq)]
struct SymbolAt {
    word: String,
    line: usize,
    start: usize,
    end: usize,
}

/// Whole-word occurrences of `word` in code (strings and comments excluded),
/// as (line, start_col, end_col). A declaration is an occurrence like any
/// other, so it is always included.
fn identifier_occurrences(text: &str, word: &str) -> Vec<(usize, usize, usize)> {
    let target: Vec<char> = word.chars().collect();
    if target.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (li, line) in sanitized_lines(text).iter().enumerate() {
        let mut i = 0usize;
        while i + target.len() <= line.len() {
            if line[i..i + target.len()] == target[..]
                && (i == 0 || !is_ident_char(line[i - 1]))
                && (i + target.len() == line.len() || !is_ident_char(line[i + target.len()]))
            {
                out.push((li, i, i + target.len()));
                i += target.len();
            } else {
                i += 1;
            }
        }
    }
    out
}

fn symbol_at(docs: &HashMap<String, String>, params: &Json) -> Result<(String, SymbolAt), String> {
    let uri = doc_uri(params).ok_or_else(|| "missing textDocument.uri".to_string())?;
    let text = docs
        .get(&uri)
        .ok_or_else(|| format!("document not open: {}", uri))?;
    let (line, character) = position_param(params).ok_or_else(|| "missing position".to_string())?;
    let (word, start, end) =
        word_at(text, line, character).ok_or_else(|| "no symbol at position".to_string())?;
    Ok((
        uri,
        SymbolAt {
            word,
            line,
            start,
            end,
        },
    ))
}

/// Why `word` cannot be renamed, if it cannot: keywords (including
/// `true`/`false`/`nil`), builtins and non-identifier words are fixed
/// language vocabulary, not user symbols.
fn rename_blocker(word: &str) -> Option<&'static str> {
    if matches!(word, "true" | "false" | "nil") {
        return Some("literal");
    }
    if is_lexer_keyword(word) {
        return Some("keyword");
    }
    if find_builtin(word).is_some() || is_special_form(word) {
        return Some("builtin");
    }
    if !is_valid_identifier(word) {
        return Some("literal");
    }
    None
}

fn references_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let Some(uri) = doc_uri(params) else {
        return Json::Null;
    };
    let Some(text) = docs.get(&uri) else {
        return Json::Null;
    };
    let Some((line, character)) = position_param(params) else {
        return Json::Null;
    };
    let Some((word, _, _)) = word_at(text, line, character) else {
        return Json::Null;
    };
    if is_lexer_keyword(&word) {
        return jarr(Vec::new());
    }
    let locations: Vec<Json> = identifier_occurrences(text, &word)
        .into_iter()
        .map(|(l, s, e)| jobj(vec![("uri", jstr(&uri)), ("range", jrange(l, s, l, e))]))
        .collect();
    jarr(locations)
}

fn prepare_rename_response(docs: &HashMap<String, String>, params: &Json) -> Result<Json, String> {
    let (_, sym) = symbol_at(docs, params)?;
    if let Some(kind) = rename_blocker(&sym.word) {
        return Err(format!(
            "cannot rename '{}': {} is not a user symbol",
            sym.word, kind
        ));
    }
    Ok(jobj(vec![
        ("range", jrange(sym.line, sym.start, sym.line, sym.end)),
        ("placeholder", jstr(&sym.word)),
    ]))
}

/// True when `name` lexes as exactly one identifier token.
fn is_valid_identifier(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let Ok(tokens) = lexer::lex(name) else {
        return false;
    };
    match tokens.as_slice() {
        [t, e] if matches!(e.kind, lexer::Tok::Eof) => {
            matches!(&t.kind, lexer::Tok::Ident(w) if w == name)
        }
        _ => false,
    }
}

fn rename_response(docs: &HashMap<String, String>, params: &Json) -> Result<Json, String> {
    let (uri, sym) = symbol_at(docs, params)?;
    if let Some(kind) = rename_blocker(&sym.word) {
        return Err(format!(
            "cannot rename '{}': {} is not a user symbol",
            sym.word, kind
        ));
    }
    let new_name = params
        .get("newName")
        .and_then(|n| n.as_str())
        .ok_or_else(|| "missing newName".to_string())?;
    if !is_valid_identifier(new_name) {
        return Err(format!("invalid identifier '{}'", new_name));
    }
    let edits: Vec<Json> = identifier_occurrences(&docs[&uri], &sym.word)
        .into_iter()
        .map(|(l, s, e)| {
            jobj(vec![
                ("range", jrange(l, s, l, e)),
                ("newText", jstr(new_name)),
            ])
        })
        .collect();
    Ok(jobj(vec![(
        "changes",
        jobj(vec![(uri.as_str(), jarr(edits))]),
    )]))
}

// ---------------------------------------------------------------------------
// Code actions (quick fixes derived from diagnostics)
// ---------------------------------------------------------------------------

const MAX_CODE_ACTIONS: usize = 32;

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Every callable name completion would offer: VM-native builtins, stdlib
/// builtins, and compiler-inlined higher-order forms.
fn builtin_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = NATIVE_BUILTINS.iter().map(|(n, _, _)| *n).collect();
    for d in builtins::docs() {
        names.push(d.name);
    }
    for (n, _) in SPECIAL_FORMS {
        names.push(n);
    }
    names
}

/// Closest builtin to a misspelled name, or None when nothing is close.
fn suggest_builtin(name: &str) -> Option<&'static str> {
    let max_dist = if name.chars().count() <= 4 { 1 } else { 2 };
    let mut best: Option<(&'static str, usize)> = None;
    let mut seen: HashSet<&'static str> = HashSet::new();
    for cand in builtin_names() {
        if !seen.insert(cand) {
            continue;
        }
        let dist = if cand.eq_ignore_ascii_case(name) {
            0
        } else {
            levenshtein(&name.to_ascii_lowercase(), &cand.to_ascii_lowercase())
        };
        if dist > max_dist {
            continue;
        }
        if best.map_or(true, |(_, bd)| dist < bd) {
            best = Some((cand, dist));
        }
    }
    best.map(|(cand, _)| cand)
}

/// The name carried by an `undefined-name` diagnostic, if it is one.
fn undefined_name_from_diag(diag: &Json) -> Option<&str> {
    if diag.get("code")?.as_str()? != "undefined-name" {
        return None;
    }
    let rest = diag
        .get("message")?
        .as_str()?
        .strip_prefix("undefined name '")?;
    rest.split('\'').next()
}

/// Quick fixes for the diagnostics the client sent: a near-miss of a builtin
/// is offered as a replacement. Parse errors (no `code`) yield nothing.
pub(crate) fn repair_json(src: &str) -> String {
    let edits = undefined_name_diagnostics(src).into_iter().filter_map(|d| {
        let name = undefined_name_from_diag(&d)?;
        let replacement = suggest_builtin(name)?;
        Some(jobj(vec![("range", d.get("range")?.clone()), ("expected", jstr(name)),
            ("replacement", jstr(replacement)), ("code", jstr("undefined-name"))]))
    }).collect();
    let mut text = String::new();
    json_write_into(&jarr(edits), &mut text);
    text
}

fn code_action_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let Some(uri) = doc_uri(params) else {
        return jarr(Vec::new());
    };
    if !docs.contains_key(&uri) {
        return jarr(Vec::new());
    }
    let Some(diags) = params
        .get("context")
        .and_then(|c| c.get("diagnostics"))
        .and_then(|d| d.as_slice())
    else {
        return jarr(Vec::new());
    };
    let mut actions = Vec::new();
    for diag in diags {
        if actions.len() >= MAX_CODE_ACTIONS {
            break;
        }
        let Some(name) = undefined_name_from_diag(diag) else {
            continue;
        };
        let Some(builtin) = suggest_builtin(name) else {
            continue;
        };
        let Some(range) = diag.get("range") else {
            continue;
        };
        let edit = jobj(vec![
            ("range", range.clone()),
            ("newText", jstr(builtin)),
        ]);
        actions.push(jobj(vec![
            ("title", jstr(&format!("replace with {}", builtin))),
            ("kind", jstr("quickfix")),
            ("diagnostics", jarr(vec![diag.clone()])),
            (
                "edit",
                jobj(vec![(
                    "changes",
                    jobj(vec![(uri.as_str(), jarr(vec![edit]))]),
                )]),
            ),
        ]));
    }
    jarr(actions)
}

// ---------------------------------------------------------------------------
// Semantic tokens
// ---------------------------------------------------------------------------

const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "keyword", "function", "variable", "number", "string", "comment", "operator", "type",
];
const TOKEN_KEYWORD: usize = 0;
const TOKEN_FUNCTION: usize = 1;
const TOKEN_VARIABLE: usize = 2;
const TOKEN_NUMBER: usize = 3;
const TOKEN_STRING: usize = 4;
const TOKEN_COMMENT: usize = 5;
const TOKEN_OPERATOR: usize = 6;
const TOKEN_TYPE: usize = 7;

/// Hard cap on emitted tokens (5 integers each in the wire format).
const MAX_SEMANTIC_TOKENS: usize = 4096;

const OPERATOR_CHARS: &str = "+-*/%=!<>&|^~?";

fn push_token(
    tokens: &mut Vec<(usize, usize, usize, usize)>,
    line: usize,
    start: usize,
    end: usize,
    kind: usize,
) {
    if end > start {
        tokens.push((line, start, end - start, kind));
    }
}

/// Light tokenizer producing (line, start, length, kind) spans. Never overlaps,
/// always ordered, never spans a line: strings and block comments that cross
/// lines are emitted as one token per line segment.
fn semantic_tokenize(text: &str) -> Vec<(usize, usize, usize, usize)> {
    let mut tokens = Vec::new();
    let mut in_block_comment = false;
    let mut in_string = false;
    let fn_names: HashSet<String> = scan_document(text)
        .fns
        .iter()
        .map(|f| f.name.clone())
        .collect();
    let mut after_struct = false;

    for (li, raw) in text.split('\n').enumerate() {
        let line: Vec<char> = raw.strip_suffix('\r').unwrap_or(raw).chars().collect();
        let mut i = 0usize;
        while i < line.len() {
            if in_block_comment {
                let start = i;
                while i < line.len() && !(line[i] == '*' && line.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                if i < line.len() {
                    i += 2;
                    in_block_comment = false;
                }
                push_token(&mut tokens, li, start, i, TOKEN_COMMENT);
                continue;
            }
            if in_string {
                let start = i;
                while i < line.len() {
                    if line[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if line[i] == '"' {
                        i += 1;
                        in_string = false;
                        break;
                    }
                    i += 1;
                }
                let end = i.min(line.len());
                push_token(&mut tokens, li, start, end, TOKEN_STRING);
                i = end;
                continue;
            }
            let c = line[i];
            if c.is_whitespace() {
                i += 1;
                continue;
            }
            if c == '/' && matches!(line.get(i + 1), Some(&'/')) {
                push_token(&mut tokens, li, i, line.len(), TOKEN_COMMENT);
                break;
            }
            if c == '/' && matches!(line.get(i + 1), Some(&'*')) {
                in_block_comment = true;
                continue;
            }
            if c == '"' {
                let start = i;
                in_string = true;
                i += 1;
                while i < line.len() {
                    if line[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if line[i] == '"' {
                        i += 1;
                        in_string = false;
                        break;
                    }
                    i += 1;
                }
                let end = i.min(line.len());
                push_token(&mut tokens, li, start, end, TOKEN_STRING);
                i = end;
                continue;
            }
            if c.is_ascii_digit() {
                let start = i;
                while i < line.len() && line[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < line.len() && line[i] == '.' && line[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < line.len() && line[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < line.len() && (line[i] == 'e' || line[i] == 'E') {
                    let save = i;
                    i += 1;
                    if i < line.len() && (line[i] == '+' || line[i] == '-') {
                        i += 1;
                    }
                    if i < line.len() && line[i].is_ascii_digit() {
                        while i < line.len() && line[i].is_ascii_digit() {
                            i += 1;
                        }
                    } else {
                        i = save;
                    }
                }
                push_token(&mut tokens, li, start, i, TOKEN_NUMBER);
                continue;
            }
            if c.is_ascii_alphabetic() || c == '_' {
                let start = i;
                while i < line.len() && (line[i].is_ascii_alphanumeric() || line[i] == '_') {
                    i += 1;
                }
                let word: String = line[start..i].iter().collect();
                let kind = if is_lexer_keyword(&word) {
                    after_struct = word == "struct";
                    TOKEN_KEYWORD
                } else {
                    let was_struct = after_struct;
                    after_struct = false;
                    let mut j = i;
                    while j < line.len() && line[j].is_whitespace() {
                        j += 1;
                    }
                    let call_like = line.get(j) == Some(&'(');
                    if was_struct
                        || word
                            .chars()
                            .next()
                            .map_or(false, |w| w.is_ascii_uppercase())
                    {
                        TOKEN_TYPE
                    } else if call_like || fn_names.contains(&word) {
                        TOKEN_FUNCTION
                    } else {
                        TOKEN_VARIABLE
                    }
                };
                push_token(&mut tokens, li, start, i, kind);
                continue;
            }
            if OPERATOR_CHARS.contains(c) {
                let start = i;
                while i < line.len()
                    && OPERATOR_CHARS.contains(line[i])
                    && !(line[i] == '/' && matches!(line.get(i + 1), Some(&'/') | Some(&'*')))
                {
                    i += 1;
                }
                push_token(&mut tokens, li, start, i, TOKEN_OPERATOR);
                if i == start {
                    i += 1; // defensive: never stall
                }
                continue;
            }
            i += 1;
        }
    }
    tokens
}

fn semantic_tokens_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let empty = || jobj(vec![("data", jarr(Vec::new()))]);
    let Some(uri) = doc_uri(params) else {
        return empty();
    };
    let Some(text) = docs.get(&uri) else {
        return empty();
    };
    let mut data = Vec::new();
    let mut prev_line = 0usize;
    let mut prev_start = 0usize;
    for (line, start, len, kind) in semantic_tokenize(text)
        .into_iter()
        .take(MAX_SEMANTIC_TOKENS)
    {
        let delta_line = line - prev_line;
        let delta_start = if delta_line == 0 {
            start - prev_start
        } else {
            start
        };
        data.push(jint(delta_line));
        data.push(jint(delta_start));
        data.push(jint(len));
        data.push(jint(kind));
        data.push(jint(0));
        prev_line = line;
        prev_start = start;
    }
    jobj(vec![("data", jarr(data))])
}

// ---------------------------------------------------------------------------
// Workspace symbols
// ---------------------------------------------------------------------------

const MAX_WORKSPACE_SYMBOLS: usize = 256;

/// Symbols from every document opened so far, filtered by case-insensitive
/// substring of `query` (an empty query returns everything).
fn workspace_symbol_response(docs: &HashMap<String, String>, params: &Json) -> Json {
    let query = params
        .get("query")
        .and_then(|q| q.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut uris: Vec<&String> = docs.keys().collect();
    uris.sort();
    let mut out = Vec::new();
    'outer: for uri in uris {
        let index = scan_document(&docs[uri]);
        let mut syms: Vec<(usize, usize, Json)> = Vec::new();
        for f in &index.fns {
            if !query.is_empty() && !f.name.to_ascii_lowercase().contains(&query) {
                continue;
            }
            let sel_end = f.name_col + f.name.chars().count();
            syms.push((
                f.line,
                f.name_col,
                jobj(vec![
                    ("name", jstr(&f.name)),
                    ("kind", jint(12)),
                    (
                        "location",
                        jobj(vec![
                            ("uri", jstr(uri)),
                            ("range", jrange(f.line, f.name_col, f.line, sel_end)),
                        ]),
                    ),
                ]),
            ));
        }
        for l in &index.lets {
            if !query.is_empty() && !l.name.to_ascii_lowercase().contains(&query) {
                continue;
            }
            let sel_end = l.name_col + l.name.chars().count();
            syms.push((
                l.line,
                l.name_col,
                jobj(vec![
                    ("name", jstr(&l.name)),
                    ("kind", jint(13)),
                    (
                        "location",
                        jobj(vec![
                            ("uri", jstr(uri)),
                            ("range", jrange(l.line, l.name_col, l.line, sel_end)),
                        ]),
                    ),
                ]),
            ));
        }
        syms.sort_by_key(|(line, col, _)| (*line, *col));
        for (_, _, sym) in syms {
            if out.len() >= MAX_WORKSPACE_SYMBOLS {
                break 'outer;
            }
            out.push(sym);
        }
    }
    jarr(out)
}

// ---------------------------------------------------------------------------
// Message dispatch
// ---------------------------------------------------------------------------

/// The `initialize` result: capabilities and server info.
fn initialize_result() -> Json {
    jobj(vec![
        (
            "capabilities",
            jobj(vec![
                ("textDocumentSync", jint(1)),
                ("hoverProvider", Json::Bool(true)),
                (
                    "completionProvider",
                    jobj(vec![(
                        "triggerCharacters",
                        jarr(vec![jstr("."), jstr(":")]),
                    )]),
                ),
                ("documentFormattingProvider", Json::Bool(true)),
                ("documentSymbolProvider", Json::Bool(true)),
                ("referencesProvider", Json::Bool(true)),
                (
                    "renameProvider",
                    jobj(vec![("prepareProvider", Json::Bool(true))]),
                ),
                (
                    "codeActionProvider",
                    jobj(vec![("codeActionKinds", jarr(vec![jstr("quickfix")]))]),
                ),
                (
                    "semanticTokensProvider",
                    jobj(vec![
                        (
                            "legend",
                            jobj(vec![
                                (
                                    "tokenTypes",
                                    jarr(SEMANTIC_TOKEN_TYPES.iter().map(|t| jstr(t)).collect()),
                                ),
                                ("tokenModifiers", jarr(Vec::new())),
                            ]),
                        ),
                        ("full", Json::Bool(true)),
                    ]),
                ),
                ("workspaceSymbolProvider", Json::Bool(true)),
                (
                    "signatureHelpProvider",
                    jobj(vec![(
                        "triggerCharacters",
                        jarr(vec![jstr("("), jstr(",")]),
                    )]),
                ),
            ]),
        ),
        (
            "serverInfo",
            jobj(vec![
                ("name", jstr("nova-lsp")),
                ("version", jstr(env!("CARGO_PKG_VERSION"))),
            ]),
        ),
    ])
}

fn handle_message<W: Write>(
    msg: &Json,
    docs: &mut HashMap<String, String>,
    out: &mut W,
    shutdown_seen: &mut bool,
) -> Option<i32> {
    let method = match msg.get("method").and_then(|m| m.as_str()) {
        Some(m) => m,
        None => {
            if let Some(id) = msg.get("id") {
                respond_error(out, id, -32600, "Invalid Request");
            }
            return None;
        }
    };
    let id = msg.get("id");
    let params = msg.get("params").cloned().unwrap_or(Json::Null);

    match method {
        "initialize" => {
            if let Some(id) = id {
                respond(out, id, initialize_result());
            }
        }
        "initialized" => {}
        "shutdown" => {
            *shutdown_seen = true;
            if let Some(id) = id {
                respond(out, id, Json::Null);
            }
        }
        "exit" => {
            // LSP spec: exit code 0 if shutdown was requested first, else 1.
            return Some(if *shutdown_seen { 0 } else { 1 });
        }
        "textDocument/didOpen" => {
            if let (Some(uri), Some(text)) = (doc_uri(&params), doc_text(&params)) {
                docs.insert(uri.clone(), text.clone());
                publish_diagnostics(out, &uri, &text);
            }
        }
        "textDocument/didChange" => {
            if let Some(uri) = doc_uri(&params) {
                if let Some(new_text) = changed_text(&params) {
                    docs.insert(uri.clone(), new_text.clone());
                    publish_diagnostics(out, &uri, &new_text);
                }
            }
        }
        "textDocument/didClose" => {
            if let Some(uri) = doc_uri(&params) {
                docs.remove(&uri);
                notify(
                    out,
                    "textDocument/publishDiagnostics",
                    jobj(vec![("uri", jstr(&uri)), ("diagnostics", jarr(Vec::new()))]),
                );
            }
        }
        "textDocument/hover" => {
            if let Some(id) = id {
                let result = hover_response(docs, &params);
                respond(out, id, result);
            }
        }
        "textDocument/completion" => {
            if let Some(id) = id {
                let text = doc_uri(&params).and_then(|uri| docs.get(&uri).cloned());
                let result = jobj(vec![
                    ("isIncomplete", Json::Bool(false)),
                    ("items", jarr(completion_items(text.as_deref()))),
                ]);
                respond(out, id, result);
            }
        }
        "textDocument/signatureHelp" => {
            if let Some(id) = id {
                let result = signature_help_response(docs, &params);
                respond(out, id, result);
            }
        }
        "textDocument/documentSymbol" => {
            if let Some(id) = id {
                let result = document_symbol_response(docs, &params);
                respond(out, id, result);
            }
        }
        "textDocument/formatting" => {
            if let Some(id) = id {
                let result = formatting_response(docs, &params);
                respond(out, id, result);
            }
        }
        "textDocument/references" => {
            if let Some(id) = id {
                respond(out, id, references_response(docs, &params));
            }
        }
        "textDocument/prepareRename" => {
            if let Some(id) = id {
                match prepare_rename_response(docs, &params) {
                    Ok(result) => respond(out, id, result),
                    Err(err) => respond_error(out, id, -32602, &err),
                }
            }
        }
        "textDocument/rename" => {
            if let Some(id) = id {
                match rename_response(docs, &params) {
                    Ok(result) => respond(out, id, result),
                    Err(err) => respond_error(out, id, -32602, &err),
                }
            }
        }
        "textDocument/codeAction" => {
            if let Some(id) = id {
                respond(out, id, code_action_response(docs, &params));
            }
        }
        "textDocument/semanticTokens/full" => {
            if let Some(id) = id {
                respond(out, id, semantic_tokens_response(docs, &params));
            }
        }
        "workspace/symbol" => {
            if let Some(id) = id {
                respond(out, id, workspace_symbol_response(docs, &params));
            }
        }
        _ => {
            if let Some(id) = id {
                respond_error(out, id, -32601, "Method not found");
            }
        }
    }
    None
}

/// Run the stdio LSP server until `exit` or EOF. Returns the process exit code.
pub fn run() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut out = stdout.lock();
    let mut docs: HashMap<String, String> = HashMap::new();
    let mut shutdown_seen = false;

    loop {
        match read_frame(&mut reader) {
            Frame::Eof => return 0,
            Frame::Skip => continue,
            Frame::Body(body) => {
                let msg = match JsonParser::new(&body).parse_root() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if let Some(code) = handle_message(&msg, &mut docs, &mut out, &mut shutdown_seen) {
                    return code;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests (pure JSON / diagnostics / hover / formatting helpers)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Json {
        JsonParser::new(s).parse_root().expect("valid JSON")
    }

    #[test]
    fn json_roundtrip_basic() {
        let src = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{},"flag":true,"none":null,"n":-3.5,"arr":[1,"two",false]}}"#;
        let v = parse(src);
        assert_eq!(json_to_string(&v), src);
    }

    #[test]
    fn json_string_escapes() {
        let v = parse(r#""a\nb\t\"c\"\\d\u0041\u00e9\ud83d\ude00""#);
        assert_eq!(v.as_str().unwrap(), "a\nb\t\"c\"\\dAé😀");
        let out = json_to_string(&v);
        assert!(out.contains("\\n"));
        assert!(out.contains("\\\""));
        assert!(out.contains("é"));
    }

    #[test]
    fn json_rejects_malformed() {
        for bad in [
            "",
            "{",
            "{\"a\":}",
            "[1,]",
            "{\"a\":1} trailing",
            "\"unterminated",
            "nul",
            "01x",
            "\"bad \\q escape\"",
        ] {
            assert!(
                JsonParser::new(bad).parse_root().is_err(),
                "should reject {:?}",
                bad
            );
        }
    }

    #[test]
    fn json_integer_serialization() {
        let v = parse("{\"id\":42,\"line\":0,\"f\":1.5}");
        assert_eq!(json_to_string(&v), "{\"id\":42,\"line\":0,\"f\":1.5}");
    }

    #[test]
    fn error_line_subtracts_one() {
        assert_eq!(first_error_line("line 1: unexpected token"), 0);
        assert_eq!(first_error_line("line 7: expected '}', found Eof"), 6);
        assert_eq!(first_error_line("line 3: in interpolation: line 9: bad"), 2);
        assert_eq!(first_error_line("no line info here"), 0);
        assert_eq!(first_error_line("line x: weird"), 0);
    }

    #[test]
    fn diagnostics_for_valid_and_invalid() {
        assert!(diagnostics_for("let x = 1;\nprint(x);\n").is_empty());
        let d = diagnostics_for("let x = ;\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].get("severity").unwrap().as_f64(), Some(1.0));
        assert_eq!(d[0].get("source").unwrap().as_str(), Some("nova"));
        assert_eq!(
            d[0].get("range")
                .unwrap()
                .get("start")
                .unwrap()
                .get("line")
                .unwrap()
                .as_f64(),
            Some(0.0)
        );
        let msg = d[0].get("message").unwrap().as_str().unwrap();
        assert!(msg.contains("line 1"), "message was: {}", msg);

        let d2 = diagnostics_for("let a = 1;\nlet x = ;\n");
        assert_eq!(
            d2[0].get("range")
                .unwrap()
                .get("start")
                .unwrap()
                .get("line")
                .unwrap()
                .as_f64(),
            Some(1.0)
        );

        let w = diagnostics_for("fn f() {\n    let calls = 0;\n    return fn() { calls += 1; return calls; };\n}\n");
        assert_eq!(w.len(), 1, "expected W0801 warning, got {:?}", w);
        assert_eq!(w[0].get("severity").unwrap().as_f64(), Some(2.0));
        assert_eq!(w[0].get("code").unwrap().as_str(), Some("W0801"));
        assert!(w[0]
            .get("message")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("by-value copy"));
    }

    #[test]
    fn word_at_extracts_identifiers() {
        let text = "print(len(\"abc\"));\n";
        assert_eq!(
            word_at(text, 0, 7),
            Some(("len".to_string(), 6, 9))
        );
        assert_eq!(
            word_at(text, 0, 8),
            Some(("len".to_string(), 6, 9))
        );
        assert_eq!(
            word_at(text, 0, 9),
            Some(("len".to_string(), 6, 9))
        );
        // A cursor just past an identifier resolves to that identifier too
        // (here '(' directly after `print`).
        assert_eq!(word_at(text, 0, 5), Some(("print".to_string(), 0, 5)));
        // No word anywhere near: nothing to hover.
        assert_eq!(word_at(text, 5, 0), None);
        assert_eq!(word_at("   (  ", 0, 3), None);
    }

    #[test]
    fn hover_markdown_covers_len_and_keywords() {
        let md = hover_markdown("len").expect("len is a native builtin");
        assert!(md.contains("len("), "md was: {}", md);
        assert!(md.contains("(builtin, core)"));
        if let Some(d) = builtins::docs().first() {
            let md = hover_markdown(d.name).expect("docs entry hover");
            assert!(md.contains(d.signature));
            assert!(md.contains(d.category));
        }
        let kw = hover_markdown("while").expect("keyword hover");
        assert!(kw.contains("(keyword)"));
        assert!(hover_markdown("definitely_not_a_symbol").is_none());
    }

    #[test]
    fn completion_contains_print_len_and_keywords() {
        let items = completion_items(None);
        let labels: Vec<String> = items
            .iter()
            .filter_map(|i| i.get("label").and_then(|l| l.as_str()).map(String::from))
            .collect();
        assert!(labels.contains(&"print".to_string()));
        assert!(labels.contains(&"len".to_string()));
        assert!(labels.contains(&"while".to_string()));
        assert!(labels.contains(&"nil".to_string()));
        let len_item = items
            .iter()
            .find(|i| i.get("label").and_then(|l| l.as_str()) == Some("len"))
            .unwrap();
        assert_eq!(len_item.get("kind").unwrap().as_f64(), Some(3.0));
        let while_item = items
            .iter()
            .find(|i| i.get("label").and_then(|l| l.as_str()) == Some("while"))
            .unwrap();
        assert_eq!(while_item.get("kind").unwrap().as_f64(), Some(14.0));
    }

    #[test]
    fn doc_end_position_counts_lines_and_chars() {
        assert_eq!(doc_end_position(""), (0, 0));
        assert_eq!(doc_end_position("abc"), (0, 3));
        assert_eq!(doc_end_position("abc\n"), (1, 0));
        assert_eq!(doc_end_position("a\nbc\n"), (2, 0));
        assert_eq!(doc_end_position("a\r\nbc"), (1, 2));
        assert_eq!(doc_end_position("é\nxyz"), (1, 3));
    }

    #[test]
    fn formatting_edit_replaces_whole_doc() {
        let mut docs = HashMap::new();
        docs.insert("file:///t.nova".to_string(), "let x=1+2;\n".to_string());
        let params = parse(r#"{"textDocument":{"uri":"file:///t.nova"}}"#);
        let res = formatting_response(&docs, &params);
        let edits = res.as_slice().expect("array of edits");
        assert_eq!(edits.len(), 1);
        assert_eq!(
            edits[0].get("newText").unwrap().as_str(),
            Some("let x = 1 + 2;\n")
        );
        let range = edits[0].get("range").unwrap();
        assert_eq!(range.get("end").unwrap().get("line").unwrap().as_f64(), Some(1.0));
        assert_eq!(range.get("end").unwrap().get("character").unwrap().as_f64(), Some(0.0));

        // Invalid source → null result.
        docs.insert("file:///bad.nova".to_string(), "let x = ;".to_string());
        let params = parse(r#"{"textDocument":{"uri":"file:///bad.nova"}}"#);
        assert_eq!(formatting_response(&docs, &params), Json::Null);
        // Unknown document → null result.
        let params = parse(r#"{"textDocument":{"uri":"file:///missing.nova"}}"#);
        assert_eq!(formatting_response(&docs, &params), Json::Null);
    }

    #[test]
    fn sanitize_line_blanks_strings_and_comments() {
        let mut state = ScanState::default();
        let src = "let a = \"x{\" ; // {";
        let out: String = sanitize_line(src, &mut state).into_iter().collect();
        assert_eq!(out.chars().count(), src.chars().count());
        assert!(out.starts_with("let a ="));
        assert!(!out.contains('x'));
        assert!(!out.contains('{'));
        assert!(!state.in_block_comment);

        // Block comments carry across lines.
        let mut state = ScanState::default();
        let l1: String = sanitize_line("a /* x", &mut state).into_iter().collect();
        assert!(state.in_block_comment);
        assert_eq!(l1.trim_end(), "a");
        let l2: String = sanitize_line("y */ b", &mut state).into_iter().collect();
        assert!(!state.in_block_comment);
        assert_eq!(l2.trim(), "b");

        // Escaped quotes do not end a string.
        let mut state = ScanState::default();
        let l3: String = sanitize_line("\"a\\\"b\" c", &mut state).into_iter().collect();
        assert_eq!(l3.trim_start(), "c");
    }

    #[test]
    fn scan_document_finds_functions_and_top_level_lets() {
        let src = "let g = 1;\nfn add(a, b) {\n  let inner = a + b;\n  return inner;\n}\nlet h = fn(x) { return x; };\nif true {\n  let nested = 2;\n}\n";
        let index = scan_document(src);
        assert_eq!(index.fns.len(), 1);
        let f = &index.fns[0];
        assert_eq!(f.name, "add");
        assert_eq!(f.params, vec!["a".to_string(), "b".to_string()]);
        assert_eq!((f.line, f.col), (1, 0));
        assert_eq!(f.name_col, 3);
        assert_eq!((f.end_line, f.end_col), (4, 1));
        let names: Vec<&str> = index.lets.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, vec!["g", "h"]);
        assert_eq!(index.lets[0].line, 0);
        assert_eq!(index.lets[1].line, 5);
    }

    #[test]
    fn scan_document_skips_comments_and_strings() {
        let src = "// fn fake() {}\nlet s = \"fn also_fake() {}\";\n/* fn blocked() {}\n*/\nfn real(a) { return a; }\n";
        let index = scan_document(src);
        let names: Vec<&str> = index.fns.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["real"]);
        assert_eq!(index.lets.len(), 1);
        assert_eq!(index.lets[0].name, "s");

        // Multi-line parameter lists still parse.
        let src = "fn wide(\n  a,\n  b,\n) {\n  return a;\n}\n";
        let index = scan_document(src);
        assert_eq!(index.fns[0].params, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn document_symbol_response_shapes() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///sym.nova".to_string(),
            "let x = 1;\nfn f(a) { return a; }\n".to_string(),
        );
        let params = parse(r#"{"textDocument":{"uri":"file:///sym.nova"}}"#);
        let res = document_symbol_response(&docs, &params);
        let items = res.as_slice().expect("array of symbols");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].get("name").unwrap().as_str(), Some("x"));
        assert_eq!(items[0].get("kind").unwrap().as_f64(), Some(13.0));
        assert_eq!(items[1].get("name").unwrap().as_str(), Some("f"));
        assert_eq!(items[1].get("kind").unwrap().as_f64(), Some(12.0));
        assert_eq!(items[1].get("detail").unwrap().as_str(), Some("fn f(a)"));
        let sel = items[1].get("selectionRange").unwrap();
        assert_eq!(
            sel.get("start").unwrap().get("line").unwrap().as_f64(),
            Some(1.0)
        );
        assert_eq!(
            sel.get("start").unwrap().get("character").unwrap().as_f64(),
            Some(3.0)
        );
        assert_eq!(
            sel.get("end").unwrap().get("character").unwrap().as_f64(),
            Some(4.0)
        );
        let range = items[1].get("range").unwrap();
        assert_eq!(
            range.get("start").unwrap().get("character").unwrap().as_f64(),
            Some(0.0)
        );
        assert_eq!(
            range.get("end").unwrap().get("line").unwrap().as_f64(),
            Some(1.0)
        );

        // Unknown document → null.
        let params = parse(r#"{"textDocument":{"uri":"file:///missing.nova"}}"#);
        assert_eq!(document_symbol_response(&docs, &params), Json::Null);
    }

    #[test]
    fn call_context_tracks_nested_calls() {
        let text = "print(split(\"a,b\", \",\"));\n";
        // Inside `split` after the first argument separator.
        let ctx = call_context_at(text, 0, 18).expect("inside split");
        assert_eq!(
            ctx,
            CallCtx {
                name: "split".to_string(),
                param_index: 1
            }
        );
        // Inside the string argument: no signature help.
        assert_eq!(call_context_at(text, 0, 14), None);
        // Inside `print`'s argument while typing `split`.
        let ctx = call_context_at(text, 0, 8).expect("inside print");
        assert_eq!(
            ctx,
            CallCtx {
                name: "print".to_string(),
                param_index: 0
            }
        );
        // Commas inside a map literal do not leak to the enclosing call.
        let text = "f({\"k\": 1, \"n\": 2}, b)\n";
        let ctx = call_context_at(text, 0, 20).expect("inside f");
        assert_eq!(
            ctx,
            CallCtx {
                name: "f".to_string(),
                param_index: 1
            }
        );
        // Outside any call.
        assert_eq!(call_context_at("let x = 1;\n", 0, 9), None);
    }

    #[test]
    fn signature_params_parses_groups() {
        assert_eq!(signature_params("split(s, sep) -> array"), vec!["s", "sep"]);
        assert_eq!(
            signature_params("substr(s, start, len?) -> string"),
            vec!["s", "start", "len?"]
        );
        assert_eq!(signature_params("min(x, y) | min(arr) -> number"), vec!["x", "y"]);
        assert_eq!(signature_params("time_ms() -> int"), Vec::<String>::new());
        assert_eq!(signature_params("print(...values)"), vec!["...values"]);
        assert_eq!(signature_params("no parens"), Vec::<String>::new());
    }

    #[test]
    fn signature_help_response_shapes() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///sig.nova".to_string(),
            "let r = split(\"a,b\", \",\");\n".to_string(),
        );
        let params = parse(
            r#"{"textDocument":{"uri":"file:///sig.nova"},"position":{"line":0,"character":20}}"#,
        );
        let res = signature_help_response(&docs, &params);
        let sigs = res.get("signatures").unwrap().as_slice().unwrap();
        assert_eq!(sigs.len(), 1);
        let label = sigs[0].get("label").unwrap().as_str().unwrap();
        assert!(label.starts_with("split(s, sep)"), "label: {}", label);
        assert_eq!(res.get("activeSignature").unwrap().as_f64(), Some(0.0));
        assert_eq!(res.get("activeParameter").unwrap().as_f64(), Some(1.0));
        let parameters = sigs[0].get("parameters").unwrap().as_slice().unwrap();
        assert_eq!(parameters.len(), 2);
        assert_eq!(parameters[0].get("label").unwrap().as_str(), Some("s"));
        assert_eq!(parameters[1].get("label").unwrap().as_str(), Some("sep"));

        // Outside a call → null.
        let params = parse(
            r#"{"textDocument":{"uri":"file:///sig.nova"},"position":{"line":0,"character":4}}"#,
        );
        assert_eq!(signature_help_response(&docs, &params), Json::Null);
    }

    #[test]
    fn signature_help_for_user_function() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///u.nova".to_string(),
            "fn add(a, b) {\n  return a + b;\n}\nlet s = add(1, 2);\n".to_string(),
        );
        let params = parse(
            r#"{"textDocument":{"uri":"file:///u.nova"},"position":{"line":3,"character":14}}"#,
        );
        let res = signature_help_response(&docs, &params);
        let sigs = res.get("signatures").unwrap().as_slice().unwrap();
        assert_eq!(sigs[0].get("label").unwrap().as_str(), Some("fn add(a, b)"));
        assert_eq!(res.get("activeParameter").unwrap().as_f64(), Some(1.0));
    }

    #[test]
    fn hover_falls_back_to_user_function() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///h.nova".to_string(),
            "fn helper(a, b) {\n  return a;\n}\nlet x = helper(1, 2);\n".to_string(),
        );
        let params = parse(
            r#"{"textDocument":{"uri":"file:///h.nova"},"position":{"line":3,"character":10}}"#,
        );
        let res = hover_response(&docs, &params);
        let md = res
            .get("contents")
            .unwrap()
            .get("value")
            .unwrap()
            .as_str()
            .unwrap();
        assert!(md.contains("fn helper(a, b)"), "md: {}", md);
        assert!(md.contains("user-defined"));

        // Builtins still win for builtin names.
        docs.insert("file:///h2.nova".to_string(), "len(1);\n".to_string());
        let params = parse(
            r#"{"textDocument":{"uri":"file:///h2.nova"},"position":{"line":0,"character":1}}"#,
        );
        let res = hover_response(&docs, &params);
        let md = res
            .get("contents")
            .unwrap()
            .get("value")
            .unwrap()
            .as_str()
            .unwrap();
        assert!(md.contains("(builtin, core)"), "md: {}", md);
    }

    #[test]
    fn completion_includes_lexer_keywords_and_doc_symbols() {
        let items = completion_items(Some("fn local(x) { return x; }\nlet top = 1;\n"));
        let labels: Vec<String> = items
            .iter()
            .filter_map(|i| i.get("label").and_then(|l| l.as_str()).map(String::from))
            .collect();
        for kw in ["match", "import", "try", "catch", "throw"] {
            assert!(labels.contains(&kw.to_string()), "missing keyword {}", kw);
        }
        assert!(labels.contains(&"local".to_string()));
        assert!(labels.contains(&"top".to_string()));
        assert!(labels.contains(&"map".to_string()));
        // No duplicate labels.
        let unique: HashSet<&String> = labels.iter().collect();
        assert_eq!(unique.len(), labels.len());
        let kind_of = |label: &str| {
            items
                .iter()
                .find(|i| i.get("label").and_then(|l| l.as_str()) == Some(label))
                .and_then(|i| i.get("kind"))
                .and_then(|k| k.as_f64())
        };
        assert_eq!(kind_of("match"), Some(14.0));
        assert_eq!(kind_of("local"), Some(3.0));
        assert_eq!(kind_of("top"), Some(6.0));
    }

    #[test]
    fn undefined_names_flagged_conservatively() {
        for src in [
            "fn f() { return 1; }\nf();\n",
            "let g = fn(x) { return x; };\ng(1);\n",
            "print(len(\"x\"));\n",
            "map([1], fn(x) { return x; });\n",
            "fn apply(f, x) { return f(x); }\n",
            "match 1 { n if n > 0 => n, _ => 0 };\n",
            "for i, v in [1] { print(i); print(v); }\n",
            "try { throw \"x\"; } catch e { print(e); }\n",
        ] {
            assert!(
                undefined_name_diagnostics(src).is_empty(),
                "unexpected diagnostics for {:?}",
                src
            );
        }
        // Imports hide names: the check backs off entirely.
        assert!(undefined_name_diagnostics("import \"m.nova\";\nmystery();\n").is_empty());
        // Undefined call: one warning at the exact word.
        let d = undefined_name_diagnostics("mystery(1);\n");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].get("severity").unwrap().as_f64(), Some(2.0));
        assert_eq!(d[0].get("code").unwrap().as_str(), Some("undefined-name"));
        let range = d[0].get("range").unwrap();
        assert_eq!(
            range.get("start").unwrap().get("character").unwrap().as_f64(),
            Some(0.0)
        );
        assert_eq!(
            range.get("end").unwrap().get("character").unwrap().as_f64(),
            Some(7.0)
        );
        assert!(d[0]
            .get("message")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("mystery"));
        // Two calls on one line point at different columns.
        let d = undefined_name_diagnostics("nope(1) + nope(2);\n");
        assert_eq!(d.len(), 2);
        let cols: Vec<f64> = d
            .iter()
            .map(|x| {
                x.get("range")
                    .unwrap()
                    .get("start")
                    .unwrap()
                    .get("character")
                    .unwrap()
                    .as_f64()
                    .unwrap()
            })
            .collect();
        assert_eq!(cols, vec![0.0, 10.0]);
        // Through the full path: valid code with one bad call → one hint.
        assert_eq!(diagnostics_for("nope(1);\n").len(), 1);
    }

    #[test]
    fn nth_word_col_skips_partial_words() {
        assert_eq!(nth_word_col("foo foobar foo", "foo", 0), Some(0));
        assert_eq!(nth_word_col("foo foobar foo", "foo", 1), Some(11));
        assert_eq!(nth_word_col("foo foobar foo", "foo", 2), None);
        assert_eq!(nth_word_col("nope(1) + nope(2)", "nope", 1), Some(10));
    }

    #[test]
    fn special_forms_still_compile() {
        for src in [
            "map([1], fn(x) { return x; });",
            "filter([1], fn(x) { return true; });",
            "for_each([1], fn(x) { print(x); });",
            "reduce([1], fn(a, b) { return a + b; });",
        ] {
            assert!(check_source(src).is_ok(), "special form broke: {}", src);
        }
    }

    #[test]
    fn keyword_completion_matches_the_lexer() {
        let kws = lexer_keywords();
        for (name, _, _) in KEYWORD_DOCS {
            assert!(
                kws.contains(name),
                "KEYWORD_DOCS entry is not a lexer keyword: {}",
                name
            );
        }
        assert_eq!(kws.len(), KEYWORD_DOCS.len());
        assert!(is_lexer_keyword("match"));
        assert!(is_lexer_keyword("not"));
        assert!(!is_lexer_keyword("print"));
        assert!(!is_lexer_keyword("_tmp"));
    }

    // -----------------------------------------------------------------------
    // v3: references / rename / code actions / semantic tokens / workspace
    // -----------------------------------------------------------------------

    fn pos_params(uri: &str, line: usize, ch: usize) -> Json {
        parse(&format!(
            r#"{{"textDocument":{{"uri":"{}"}},"position":{{"line":{},"character":{}}}}}"#,
            uri, line, ch
        ))
    }

    fn range_of(j: &Json) -> (usize, usize, usize, usize) {
        let r = j.get("range").expect("range");
        let n = |p: &Json, k: &str| p.get(k).unwrap().as_f64().unwrap() as usize;
        (
            n(r.get("start").unwrap(), "line"),
            n(r.get("start").unwrap(), "character"),
            n(r.get("end").unwrap(), "line"),
            n(r.get("end").unwrap(), "character"),
        )
    }

    #[test]
    fn references_find_all_occurrences_and_skip_strings() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///r.nova".to_string(),
            "fn add(a, b) {\n  return a + b;\n}\nlet x = add(1, 2);\nlet s = \"add\";\n// add\n"
                .to_string(),
        );
        let res = references_response(&docs, &pos_params("file:///r.nova", 3, 9));
        let locs = res.as_slice().expect("locations");
        // Declaration + call site; the string and the comment do not count.
        assert_eq!(locs.len(), 2);
        assert_eq!(locs[0].get("uri").unwrap().as_str(), Some("file:///r.nova"));
        assert_eq!(range_of(&locs[0]), (0, 3, 0, 6));
        assert_eq!(range_of(&locs[1]), (3, 8, 3, 11));

        // A keyword under the cursor has no reference list.
        let res = references_response(&docs, &pos_params("file:///r.nova", 0, 1));
        assert_eq!(res.as_slice().unwrap().len(), 0);
        // Unknown document → null.
        assert_eq!(
            references_response(&docs, &pos_params("file:///nope.nova", 0, 0)),
            Json::Null
        );
        // No word under the cursor → null.
        let mut blank = HashMap::new();
        blank.insert("file:///b.nova".to_string(), "   (  \n".to_string());
        assert_eq!(
            references_response(&blank, &pos_params("file:///b.nova", 0, 3)),
            Json::Null
        );
    }

    #[test]
    fn prepare_rename_accepts_user_symbols_and_rejects_reserved() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///p.nova".to_string(),
            "let total = 1;\nprint(total);\nlet flag = true;\nlen(1);\n   (  \n".to_string(),
        );
        let res = prepare_rename_response(&docs, &pos_params("file:///p.nova", 1, 8))
            .expect("renameable");
        assert_eq!(res.get("placeholder").unwrap().as_str(), Some("total"));
        assert_eq!(range_of(&res), (1, 6, 1, 11));

        let err = prepare_rename_response(&docs, &pos_params("file:///p.nova", 0, 1)).unwrap_err();
        assert!(err.contains("keyword"), "err: {}", err);
        let err = prepare_rename_response(&docs, &pos_params("file:///p.nova", 3, 1)).unwrap_err();
        assert!(err.contains("builtin"), "err: {}", err);
        let err = prepare_rename_response(&docs, &pos_params("file:///p.nova", 2, 12)).unwrap_err();
        assert!(err.contains("literal"), "err: {}", err);
        let err = prepare_rename_response(&docs, &pos_params("file:///p.nova", 4, 4)).unwrap_err();
        assert!(err.contains("no symbol"), "err: {}", err);
        let err = prepare_rename_response(&docs, &pos_params("file:///gone.nova", 0, 0)).unwrap_err();
        assert!(err.contains("not open"), "err: {}", err);
    }

    #[test]
    fn rename_replaces_all_occurrences_and_validates() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///rn.nova".to_string(),
            "let n = 1;\nn = n + 1;\nprint(n);\n".to_string(),
        );
        let req = |new_name: &str, line: usize, ch: usize| {
            parse(&format!(
                r#"{{"textDocument":{{"uri":"file:///rn.nova"}},"position":{{"line":{},"character":{}}},"newName":"{}"}}"#,
                line, ch, new_name
            ))
        };
        // Missing newName is rejected.
        let no_name = pos_params("file:///rn.nova", 0, 4);
        assert!(rename_response(&docs, &no_name)
            .unwrap_err()
            .contains("missing newName"));

        let res = rename_response(&docs, &req("count", 0, 4)).expect("rename works");
        let edits = res
            .get("changes")
            .unwrap()
            .get("file:///rn.nova")
            .unwrap()
            .as_slice()
            .unwrap();
        assert_eq!(edits.len(), 4);
        for e in edits {
            assert_eq!(e.get("newText").unwrap().as_str(), Some("count"));
        }
        let lines: Vec<usize> = edits.iter().map(|e| range_of(e).0).collect();
        assert_eq!(lines, vec![0, 1, 1, 2]);
        let starts: Vec<usize> = edits.iter().map(|e| range_of(e).1).collect();
        assert_eq!(starts, vec![4, 0, 4, 6]);

        for bad in ["if", "1abc", "a-b", ""] {
            let err = rename_response(&docs, &req(bad, 0, 4)).unwrap_err();
            assert!(err.contains("invalid identifier"), "{} → {}", bad, err);
        }

        // Reserved symbols cannot be renamed.
        docs.insert("file:///rn.nova".to_string(), "len(1);\n".to_string());
        let err = rename_response(&docs, &req("size", 0, 1)).unwrap_err();
        assert!(err.contains("builtin"), "err: {}", err);
        docs.insert("file:///rn.nova".to_string(), "let t = true;\n".to_string());
        let err = rename_response(&docs, &req("flag", 0, 9)).unwrap_err();
        assert!(err.contains("literal"), "err: {}", err);
    }

    #[test]
    fn code_actions_offer_builtin_quickfix_only_for_undefined_names() {
        let text = "prnt(\"hi\");\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 1);
        let mut docs = HashMap::new();
        docs.insert("file:///ca.nova".to_string(), text.to_string());
        let params = parse(&format!(
            r#"{{"textDocument":{{"uri":"file:///ca.nova"}},"context":{{"diagnostics":{}}}}}"#,
            json_to_string(&jarr(diags))
        ));
        let actions = code_action_response(&docs, &params);
        let actions = actions.as_slice().expect("actions");
        assert_eq!(actions.len(), 1);
        assert_eq!(
            actions[0].get("title").unwrap().as_str(),
            Some("replace with print")
        );
        assert_eq!(actions[0].get("kind").unwrap().as_str(), Some("quickfix"));
        assert_eq!(
            actions[0]
                .get("diagnostics")
                .unwrap()
                .as_slice()
                .unwrap()
                .len(),
            1
        );
        let edits = actions[0]
            .get("edit")
            .unwrap()
            .get("changes")
            .unwrap()
            .get("file:///ca.nova")
            .unwrap()
            .as_slice()
            .unwrap();
        assert_eq!(edits[0].get("newText").unwrap().as_str(), Some("print"));
        assert_eq!(range_of(&edits[0]), (0, 0, 0, 4));

        // Parse errors offer nothing.
        let text = "let x = ;\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 1);
        docs.insert("file:///ca.nova".to_string(), text.to_string());
        let params = parse(&format!(
            r#"{{"textDocument":{{"uri":"file:///ca.nova"}},"context":{{"diagnostics":{}}}}}"#,
            json_to_string(&jarr(diags))
        ));
        assert_eq!(code_action_response(&docs, &params).as_slice().unwrap().len(), 0);

        // A name that resembles nothing offers nothing.
        let text = "zzzqqq(1);\n";
        docs.insert("file:///ca.nova".to_string(), text.to_string());
        let params = parse(&format!(
            r#"{{"textDocument":{{"uri":"file:///ca.nova"}},"context":{{"diagnostics":{}}}}}"#,
            json_to_string(&jarr(diagnostics_for(text)))
        ));
        assert_eq!(code_action_response(&docs, &params).as_slice().unwrap().len(), 0);

        // No diagnostics at all → empty list, never null.
        let params = parse(r#"{"textDocument":{"uri":"file:///ca.nova"},"context":{"diagnostics":[]}}"#);
        assert_eq!(code_action_response(&docs, &params).as_slice().unwrap().len(), 0);
    }

    fn decode_semantic(data: &[Json]) -> Vec<(usize, usize, usize, usize)> {
        let mut out = Vec::new();
        let mut line = 0usize;
        let mut start = 0usize;
        for chunk in data.chunks(5) {
            let dl = chunk[0].as_f64().unwrap() as usize;
            let ds = chunk[1].as_f64().unwrap() as usize;
            let len = chunk[2].as_f64().unwrap() as usize;
            let kind = chunk[3].as_f64().unwrap() as usize;
            assert_eq!(chunk[4].as_f64(), Some(0.0), "modifiers are always 0");
            line += dl;
            start = if dl == 0 { start + ds } else { ds };
            out.push((line, start, len, kind));
        }
        out
    }

    #[test]
    fn semantic_tokens_cover_code_and_skip_contents_of_strings() {
        let text = "let total = 42; // note\nfn add(a) { return a + 1; }\nlet s = \"print x\";\n";
        let tokens = semantic_tokenize(text);
        // Every token stays within its line.
        for (li, start, len, _) in &tokens {
            let l = text.split('\n').nth(*li).unwrap();
            let lchars = l.strip_suffix('\r').unwrap_or(l).chars().count();
            assert!(
                start + len <= lchars,
                "token spans past line {}: {:?}",
                li,
                (start, len, lchars)
            );
        }
        let word = |li: usize, start: usize, len: usize| -> String {
            text.split('\n')
                .nth(li)
                .unwrap()
                .chars()
                .skip(start)
                .take(len)
                .collect()
        };
        assert!(tokens.contains(&(0, 0, 3, TOKEN_KEYWORD)));
        assert!(tokens.contains(&(0, 4, 5, TOKEN_VARIABLE)));
        assert!(tokens.contains(&(0, 12, 2, TOKEN_NUMBER)));
        assert!(tokens.contains(&(0, 16, 7, TOKEN_COMMENT)));
        assert!(tokens.contains(&(1, 3, 3, TOKEN_FUNCTION)));
        assert!(tokens.contains(&(1, 7, 1, TOKEN_VARIABLE)));
        assert!(tokens.contains(&(1, 12, 6, TOKEN_KEYWORD)));
        // The string is one token and its contents are never reclassified.
        let line2: Vec<&(usize, usize, usize, usize)> = tokens.iter().filter(|t| t.0 == 2).collect();
        let string_tok = line2
            .iter()
            .find(|t| t.3 == TOKEN_STRING)
            .expect("string token");
        assert_eq!(
            word(string_tok.0, string_tok.1, string_tok.2),
            "\"print x\""
        );
        assert!(!line2.iter().any(|t| t.3 == TOKEN_FUNCTION));
    }

    #[test]
    fn semantic_tokens_classify_types_and_encode_with_deltas() {
        let text = "struct Point { x, y };\nlet p = Point(1, 2);\nlet n = len(p);\n";
        let tokens = semantic_tokenize(text);
        assert!(tokens.contains(&(0, 7, 5, TOKEN_TYPE)), "tokens: {:?}", tokens);
        // The constructor call keeps the type color (uppercase wins over call).
        assert!(tokens.contains(&(1, 8, 5, TOKEN_TYPE)), "tokens: {:?}", tokens);
        // A lowercase call is a function.
        assert!(tokens.contains(&(2, 8, 3, TOKEN_FUNCTION)), "tokens: {:?}", tokens);

        let mut docs = HashMap::new();
        docs.insert("file:///st.nova".to_string(), "let x = 1;\nlet y = 2;\n".to_string());
        let res = semantic_tokens_response(&docs, &parse(r#"{"textDocument":{"uri":"file:///st.nova"}}"#));
        let data = res.get("data").unwrap().as_slice().unwrap();
        assert_eq!(
            decode_semantic(data),
            semantic_tokenize("let x = 1;\nlet y = 2;\n")
        );
        // Fourth token starts line 1: deltaLine 1, deltaStart is absolute (0).
        assert_eq!(data[20].as_f64(), Some(1.0));
        assert_eq!(data[21].as_f64(), Some(0.0));

        // Unknown document → empty data, not null.
        let res = semantic_tokens_response(&docs, &parse(r#"{"textDocument":{"uri":"file:///no.nova"}}"#));
        assert_eq!(res.get("data").unwrap().as_slice().unwrap().len(), 0);
    }

    #[test]
    fn semantic_tokens_are_capped() {
        let mut src = String::new();
        for _ in 0..(MAX_SEMANTIC_TOKENS + 500) {
            src.push_str("x;\n");
        }
        assert!(semantic_tokenize(&src).len() > MAX_SEMANTIC_TOKENS);
        let mut docs = HashMap::new();
        docs.insert("file:///cap.nova".to_string(), src);
        let res = semantic_tokens_response(&docs, &parse(r#"{"textDocument":{"uri":"file:///cap.nova"}}"#));
        assert_eq!(
            res.get("data").unwrap().as_slice().unwrap().len(),
            MAX_SEMANTIC_TOKENS * 5
        );
    }

    #[test]
    fn workspace_symbols_span_all_open_documents() {
        let mut docs = HashMap::new();
        docs.insert(
            "file:///a.nova".to_string(),
            "fn alpha(a) { return a; }\n".to_string(),
        );
        docs.insert(
            "file:///b.nova".to_string(),
            "let beta = 1;\nfn alphabet() { return 2; }\n".to_string(),
        );
        let all = workspace_symbol_response(&docs, &parse(r#"{"query":""}"#));
        let all = all.as_slice().unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].get("name").unwrap().as_str(), Some("alpha"));
        assert_eq!(all[0].get("kind").unwrap().as_f64(), Some(12.0));
        assert_eq!(
            all[0].get("location").unwrap().get("uri").unwrap().as_str(),
            Some("file:///a.nova")
        );
        assert_eq!(all[1].get("name").unwrap().as_str(), Some("beta"));
        assert_eq!(all[1].get("kind").unwrap().as_f64(), Some(13.0));
        assert_eq!(all[2].get("name").unwrap().as_str(), Some("alphabet"));

        let filtered = workspace_symbol_response(&docs, &parse(r#"{"query":"ALPHA"}"#));
        let names: Vec<&str> = filtered
            .as_slice()
            .unwrap()
            .iter()
            .map(|s| s.get("name").unwrap().as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["alpha", "alphabet"]);
        assert_eq!(
            workspace_symbol_response(&docs, &parse(r#"{"query":"zzz"}"#))
                .as_slice()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn initialize_declares_new_capabilities() {
        let root = initialize_result();
        let caps = root.get("capabilities").unwrap();
        assert_eq!(caps.get("referencesProvider").unwrap(), &Json::Bool(true));
        assert_eq!(
            caps.get("renameProvider").unwrap().get("prepareProvider").unwrap(),
            &Json::Bool(true)
        );
        assert_eq!(
            caps.get("codeActionProvider")
                .unwrap()
                .get("codeActionKinds")
                .unwrap()
                .as_slice()
                .unwrap()[0]
                .as_str(),
            Some("quickfix")
        );
        let st = caps.get("semanticTokensProvider").unwrap();
        assert_eq!(st.get("full").unwrap(), &Json::Bool(true));
        let types = st.get("legend").unwrap().get("tokenTypes").unwrap().as_slice().unwrap();
        let names: Vec<&str> = types.iter().map(|t| t.as_str().unwrap()).collect();
        assert_eq!(names, SEMANTIC_TOKEN_TYPES);
        assert_eq!(st.get("legend").unwrap().get("tokenModifiers").unwrap().as_slice().unwrap().len(), 0);
        assert_eq!(caps.get("workspaceSymbolProvider").unwrap(), &Json::Bool(true));
        // Existing providers stay declared.
        assert_eq!(caps.get("hoverProvider").unwrap(), &Json::Bool(true));
        assert_eq!(caps.get("documentSymbolProvider").unwrap(), &Json::Bool(true));
        assert_eq!(caps.get("documentFormattingProvider").unwrap(), &Json::Bool(true));
        assert!(caps.get("signatureHelpProvider").is_some());
        assert!(caps.get("completionProvider").is_some());
        assert_eq!(
            root.get("serverInfo").unwrap().get("name").unwrap().as_str(),
            Some("nova-lsp")
        );
    }
}
