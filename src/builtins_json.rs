//! Nova stdlib extension (v0.3, wave 2) — JSON builtins.
//!
//! Standalone module, index-aligned like `builtins.rs`:
//!
//!   rel = index into `names()` / `docs()` (0-based)
//!   `docs()[i].name == names()[i]` holds for every i.
//!
//! The integrator chains this module after the core builtins in
//! `builtins.rs`, so the absolute builtin id is assigned by the integrator's
//! relative-id range table.
//!
//! Design notes
//! ------------
//! * `json_parse` is a strict RFC 8259 parser over the UTF-8 bytes of the
//!   input string. Objects become Nova maps (`Value::map()` + `map_set` from
//!   `crate::value`, the frozen A1 Map API), arrays become arrays, strings
//!   decode every escape including `\uXXXX` surrogate pairs, and numbers are
//!   converted as: mathematically integral and representable as `i64` -> Int,
//!   otherwise Float. (So `1`, `-0`, `1.0`, `1e2` and `1.5e1` are Int; `1.5`,
//!   `1e-2` and `1e30` are Float.) A number whose f64 value overflows to
//!   infinity is an error (`number out of range`). Duplicate object keys keep
//!   the last value (map update semantics).
//! * Parse errors are `json_parse: <reason> at byte N` where N is the 0-based
//!   byte offset into the input (for end-of-input errors N == input length).
//! * Nesting is limited to `MAX_DEPTH` (500) containers in both directions:
//!   parsing deeper input fails with `maximum nesting depth exceeded`, and
//!   serializing deeper (or cyclic) structures fails the same way instead of
//!   overflowing the stack.
//! * `json_stringify` / `json_pretty` serialize nil -> null, bool, int,
//!   float (always with a decimal point and in shortest round-trip decimal
//!   form, e.g. `1.0` -> `"1.0"`; NaN/Infinity are errors), string (only
//!   `"` `\` and control characters below U+0020 are escaped), array, and
//!   map -> object (insertion order, string keys only). Functions, builtins
//!   and ranges are errors: `<name>: cannot serialize <type>`. Error prefixes
//!   match the builtin being called (`json_stringify:` or `json_pretty:`).
//!
//! This module uses only the `Value` accessor/constructor API (accessors +
//! public constructors) and the frozen Map helper functions; it never
//! pattern-matches on `Value` variants.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &["json_parse", "json_stringify", "json_pretty", "json_valid"];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "json_parse", signature: "json_parse(s) -> any", description: "Parse JSON text s (strict RFC 8259) into Nova values: objects become maps (duplicate keys keep the last value), arrays arrays, strings decode \\uXXXX incl. surrogate pairs, integral numbers fitting i64 become int and other numbers float; errors read \"json_parse: <reason> at byte N\"; nesting is limited to 500 levels.", category: "json" },
    BuiltinDoc { name: "json_stringify", signature: "json_stringify(v) -> string", description: "Serialize v as compact JSON: nil->null, bool, int, float (always with a decimal point, e.g. 1.0 -> \"1.0\"; non-finite is an error), string (quotes, backslashes and control chars escaped), array, map -> object in insertion order with string keys only; functions, builtins and ranges cannot be serialized.", category: "json" },
    BuiltinDoc { name: "json_pretty", signature: "json_pretty(v) -> string", description: "Serialize v as JSON pretty-printed with 2-space indentation and one element per line (empty arrays and objects stay as [] and {}); same value rules and errors as json_stringify but with a \"json_pretty:\" error prefix.", category: "json" },
    BuiltinDoc { name: "json_valid", signature: "json_valid(s) -> bool", description: "True if string s is valid JSON accepted by json_parse (strict RFC 8259, nesting up to 500 levels).", category: "json" },
];

/// Builtin names in dispatch order. Relative id = index into this slice.
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for this module. `rel` is the 0-based index into `names()`.
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    let name = match NAMES.get(rel as usize) {
        Some(n) => *n,
        None => return Err(format!("unknown builtin id {}", rel)),
    };
    match name {
        "json_parse" => b_json_parse(&args),
        "json_stringify" => b_json_stringify(&args),
        "json_pretty" => b_json_pretty(&args),
        "json_valid" => b_json_valid(&args),
        _ => Err(format!("unknown builtin id {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Maximum container nesting accepted by the parser and emitted by the
/// serializers (500 nested arrays/objects).
const MAX_DEPTH: usize = 500;

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn arr_val(v: Vec<Value>) -> Value {
    Value::Array(Rc::new(RefCell::new(v)))
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn need_str(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

// ---------------------------------------------------------------------------
// strict RFC 8259 parser
// ---------------------------------------------------------------------------

type PResult<T> = Result<T, String>;

fn perr<T>(reason: &str, at: usize) -> PResult<T> {
    Err(format!("json_parse: {} at byte {}", reason, at))
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Parser {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// RFC 8259 whitespace: space, tab, line feed, carriage return.
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn parse_document(&mut self) -> PResult<Value> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return perr("unexpected end of input", self.pos);
        }
        let v = self.parse_value(0)?;
        self.skip_ws();
        if self.pos < self.bytes.len() {
            return perr("trailing characters after value", self.pos);
        }
        Ok(v)
    }

    fn parse_value(&mut self, depth: usize) -> PResult<Value> {
        if self.pos >= self.bytes.len() {
            return perr("unexpected end of input", self.pos);
        }
        match self.bytes[self.pos] {
            b'{' => self.parse_object(depth),
            b'[' => self.parse_array(depth),
            b'"' => {
                let text = self.parse_string()?;
                Ok(str_val(text))
            }
            b't' => self.parse_literal("true", Value::Bool(true)),
            b'f' => self.parse_literal("false", Value::Bool(false)),
            b'n' => self.parse_literal("null", Value::Nil),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => {
                let ch = self.src[self.pos..].chars().next().unwrap_or('\u{FFFD}');
                perr(&format!("unexpected character {:?}", ch), self.pos)
            }
        }
    }

    fn parse_literal(&mut self, lit: &str, val: Value) -> PResult<Value> {
        let start = self.pos;
        let end = start + lit.len();
        if end <= self.bytes.len() && &self.bytes[start..end] == lit.as_bytes() {
            self.pos = end;
            Ok(val)
        } else {
            perr(&format!("invalid literal (expected {})", lit), start)
        }
    }

    fn parse_object(&mut self, depth: usize) -> PResult<Value> {
        if depth >= MAX_DEPTH {
            return perr("maximum nesting depth exceeded", self.pos);
        }
        self.pos += 1; // consume '{'
        let map = Value::map();
        let pairs = match map.as_map() {
            Some(p) => p,
            None => return Err("json_parse: internal error: map value has no map payload".to_string()),
        };
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(map);
        }
        loop {
            self.skip_ws();
            match self.peek() {
                None => return perr("unterminated object", self.pos),
                Some(b'"') => {}
                Some(_) => return perr("expected string key in object", self.pos),
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return perr("expected ':' after object key", self.pos);
            }
            self.pos += 1;
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return perr("unexpected end of input", self.pos);
            }
            let val = self.parse_value(depth + 1)?;
            // Duplicate keys update the existing entry in place (last wins),
            // preserving the key's original insertion position.
            crate::value::map_set(&pairs, str_val(key), val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                Some(_) => return perr("expected ',' or '}' in object", self.pos),
                None => return perr("unterminated object", self.pos),
            }
        }
        Ok(map)
    }

    fn parse_array(&mut self, depth: usize) -> PResult<Value> {
        if depth >= MAX_DEPTH {
            return perr("maximum nesting depth exceeded", self.pos);
        }
        self.pos += 1; // consume '['
        let mut items: Vec<Value> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(arr_val(items));
        }
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return perr("unexpected end of input", self.pos);
            }
            let v = self.parse_value(depth + 1)?;
            items.push(v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                Some(_) => return perr("expected ',' or ']' in array", self.pos),
                None => return perr("unterminated array", self.pos),
            }
        }
        Ok(arr_val(items))
    }

    /// Precondition: `self.bytes[self.pos] == b'"'`.
    fn parse_string(&mut self) -> PResult<String> {
        self.pos += 1; // consume opening quote
        let mut out = String::new();
        loop {
            if self.pos >= self.bytes.len() {
                return perr("unterminated string", self.pos);
            }
            let b = self.bytes[self.pos];
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let esc_pos = self.pos;
                    self.pos += 1;
                    if self.pos >= self.bytes.len() {
                        return perr("unterminated string", self.pos);
                    }
                    let e = self.bytes[self.pos];
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let cu = self.read_hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&cu) {
                                // High surrogate: must be followed by \uDC00..\uDFFF.
                                if self.pos + 6 > self.bytes.len()
                                    || self.bytes[self.pos] != b'\\'
                                    || self.bytes[self.pos + 1] != b'u'
                                {
                                    return perr("unpaired high surrogate in \\u escape", esc_pos);
                                }
                                self.pos += 2;
                                let lo = self.read_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&lo) {
                                    return perr("invalid low surrogate in \\u escape", esc_pos);
                                }
                                let cp = 0x10000 + ((cu - 0xD800) << 10) + (lo - 0xDC00);
                                match char::from_u32(cp) {
                                    Some(c) => c,
                                    None => return perr("invalid unicode escape", esc_pos),
                                }
                            } else if (0xDC00..=0xDFFF).contains(&cu) {
                                return perr("unpaired low surrogate in \\u escape", esc_pos);
                            } else {
                                match char::from_u32(cu) {
                                    Some(c) => c,
                                    None => return perr("invalid unicode escape", esc_pos),
                                }
                            };
                            out.push(ch);
                        }
                        _ => return perr("invalid escape sequence", esc_pos),
                    }
                }
                0x00..=0x1F => {
                    return perr("unescaped control character in string", self.pos);
                }
                _ => {
                    // Copy one UTF-8 scalar verbatim (the input is a &str, so
                    // every position reached here is a char boundary).
                    let ch = self.src[self.pos..].chars().next().unwrap_or('\u{FFFD}');
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    /// Read exactly four hex digits at `self.pos` (used after `\u`).
    fn read_hex4(&mut self) -> PResult<u32> {
        let start = self.pos;
        if start + 4 > self.bytes.len() {
            return perr("incomplete \\u escape", start);
        }
        let mut val: u32 = 0;
        for i in 0..4 {
            let b = self.bytes[start + i];
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'f' => (b - b'a') as u32 + 10,
                b'A'..=b'F' => (b - b'A') as u32 + 10,
                _ => return perr("invalid \\u escape", start),
            };
            val = (val << 4) | d;
        }
        self.pos = start + 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> PResult<Value> {
        let start = self.pos;
        let b = self.bytes;
        let n = b.len();
        let mut i = self.pos;
        if i < n && b[i] == b'-' {
            i += 1;
        }
        if i >= n || !b[i].is_ascii_digit() {
            return perr("invalid number", start);
        }
        if b[i] == b'0' {
            i += 1;
            if i < n && b[i].is_ascii_digit() {
                return perr("invalid number (leading zero)", start);
            }
        } else {
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        let mut is_plain_int = true;
        if i < n && b[i] == b'.' {
            is_plain_int = false;
            i += 1;
            if i >= n || !b[i].is_ascii_digit() {
                return perr("invalid number (missing digits after decimal point)", start);
            }
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i < n && (b[i] == b'e' || b[i] == b'E') {
            is_plain_int = false;
            i += 1;
            if i < n && (b[i] == b'+' || b[i] == b'-') {
                i += 1;
            }
            if i >= n || !b[i].is_ascii_digit() {
                return perr("invalid number (missing exponent digits)", start);
            }
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        let text = &self.src[start..i];
        self.pos = i;

        if is_plain_int {
            if let Ok(iv) = text.parse::<i64>() {
                return Ok(Value::Int(iv));
            }
            // Plain integer outside i64 range: stays a Float (never rounded
            // back into Int through the f64 boundary).
            let f: f64 = match text.parse::<f64>() {
                Ok(f) => f,
                Err(_) => return perr("invalid number", start),
            };
            if !f.is_finite() {
                return perr("number out of range", start);
            }
            return Ok(Value::Float(f));
        }
        let f: f64 = match text.parse::<f64>() {
            Ok(f) => f,
            Err(_) => return perr("invalid number", start),
        };
        if !f.is_finite() {
            return perr("number out of range", start);
        }
        // Mathematically integral and exactly in i64 range -> Int.
        // (2^63 itself is NOT in range; i64::MIN as f64 is exact.)
        if f == f.trunc() && f >= (i64::MIN as f64) && f < 9223372036854775808.0 {
            return Ok(Value::Int(f as i64));
        }
        Ok(Value::Float(f))
    }
}

fn json_parse_impl(src: &str) -> Result<Value, String> {
    let mut p = Parser::new(src);
    p.parse_document()
}

// ---------------------------------------------------------------------------
// serializer
// ---------------------------------------------------------------------------

fn format_json_float(f: f64) -> String {
    // Rust's Display for a finite f64 is the shortest decimal string that
    // round-trips, never using exponent notation. Integral floats lack a
    // decimal point ("1"), so append ".0" to keep them floats in JSON.
    let mut s = format!("{}", f);
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        s.push_str(".0");
    }
    s
}

fn push_json_string(s: &str, out: &mut String) {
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

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level * 2 {
        out.push(' ');
    }
}

fn write_json_value(
    name: &str,
    v: &Value,
    pretty: bool,
    depth: usize,
    out: &mut String,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!(
            "{}: maximum nesting depth exceeded or circular reference",
            name
        ));
    }
    if v.is_nil() {
        out.push_str("null");
        return Ok(());
    }
    if let Some(b) = v.as_bool() {
        out.push_str(if b { "true" } else { "false" });
        return Ok(());
    }
    if let Some(i) = v.as_int() {
        out.push_str(&i.to_string());
        return Ok(());
    }
    if let Some(f) = v.as_float() {
        if !f.is_finite() {
            return Err(format!("{}: non-finite number", name));
        }
        out.push_str(&format_json_float(f));
        return Ok(());
    }
    if let Some(s) = v.as_str() {
        push_json_string(s.as_str(), out);
        return Ok(());
    }
    if let Some(arr) = v.as_array() {
        // Snapshot the elements so the RefCell borrow is released before we
        // recurse (and so self-referential arrays are handled by the depth
        // guard instead of a double borrow).
        let items: Vec<Value> = arr.borrow().clone();
        if items.is_empty() {
            out.push_str("[]");
            return Ok(());
        }
        out.push('[');
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            if pretty {
                out.push('\n');
                push_indent(out, depth + 1);
            }
            write_json_value(name, item, pretty, depth + 1, out)?;
        }
        if pretty {
            out.push('\n');
            push_indent(out, depth);
        }
        out.push(']');
        return Ok(());
    }
    if let Some(pairs) = v.as_map() {
        let entries: Vec<(Value, Value)> = pairs.borrow().clone();
        // Validate every key before emitting anything.
        for (k, _) in &entries {
            if k.as_str().is_none() {
                return Err(format!(
                    "{}: object key must be a string, got {}",
                    name,
                    k.type_name()
                ));
            }
        }
        if entries.is_empty() {
            out.push_str("{}");
            return Ok(());
        }
        out.push('{');
        for (idx, (k, val)) in entries.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            if pretty {
                out.push('\n');
                push_indent(out, depth + 1);
            }
            let key_str = k.as_str().unwrap_or_else(|| Rc::new(String::new()));
            push_json_string(key_str.as_str(), out);
            out.push(':');
            if pretty {
                out.push(' ');
            }
            write_json_value(name, val, pretty, depth + 1, out)?;
        }
        if pretty {
            out.push('\n');
            push_indent(out, depth);
        }
        out.push('}');
        return Ok(());
    }
    Err(format!("{}: cannot serialize {}", name, v.type_name()))
}

fn stringify_impl(name: &str, v: &Value, pretty: bool) -> Result<String, String> {
    let mut out = String::new();
    write_json_value(name, v, pretty, 0, &mut out)?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// builtin wrappers
// ---------------------------------------------------------------------------

fn b_json_parse(args: &[Value]) -> Result<Value, String> {
    arity("json_parse", args, 1)?;
    let s = need_str("json_parse", &args[0])?;
    json_parse_impl(s.as_str())
}

fn b_json_stringify(args: &[Value]) -> Result<Value, String> {
    arity("json_stringify", args, 1)?;
    let out = stringify_impl("json_stringify", &args[0], false)?;
    Ok(str_val(out))
}

fn b_json_pretty(args: &[Value]) -> Result<Value, String> {
    arity("json_pretty", args, 1)?;
    let out = stringify_impl("json_pretty", &args[0], true)?;
    Ok(str_val(out))
}

fn b_json_valid(args: &[Value]) -> Result<Value, String> {
    arity("json_valid", args, 1)?;
    let s = need_str("json_valid", &args[0])?;
    Ok(Value::Bool(json_parse_impl(s.as_str()).is_ok()))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{map_get, map_set};
    use std::collections::HashSet;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn i(x: i64) -> Value {
        Value::Int(x)
    }
    fn f(x: f64) -> Value {
        Value::Float(x)
    }
    fn arr(xs: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(xs)))
    }
    /// Build a map from pairs through the frozen Map API only.
    fn m(pairs: Vec<(Value, Value)>) -> Value {
        let v = Value::map();
        let cell = v.as_map().expect("Value::map() must back a map");
        for (k, val) in pairs {
            map_set(&cell, k, val);
        }
        v
    }
    /// Look a key up through the frozen Map API only.
    fn mget(v: &Value, key: &Value) -> Option<Value> {
        let cell = v.as_map().expect("expected a map");
        map_get(&cell, key)
    }
    fn rel_of(name: &str) -> u8 {
        names()
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered in names()", name))
            as u8
    }
    fn c(name: &str, args: Vec<Value>) -> Result<Value, String> {
        call(rel_of(name), args)
    }
    fn ok(name: &str, args: Vec<Value>) -> Value {
        match c(name, args) {
            Ok(v) => v,
            Err(e) => panic!("{} unexpectedly failed: {}", name, e),
        }
    }
    fn err(name: &str, args: Vec<Value>) -> String {
        match c(name, args) {
            Ok(v) => panic!("{} unexpectedly succeeded with {}", name, v.display()),
            Err(e) => e,
        }
    }
    fn text(v: &Value) -> String {
        v.as_str().expect("expected string").as_str().to_string()
    }
    fn boolean(v: &Value) -> bool {
        v.as_bool().expect("expected bool")
    }
    fn parse(src: &str) -> Value {
        ok("json_parse", vec![s(src)])
    }
    fn parse_err(src: &str) -> String {
        err("json_parse", vec![s(src)])
    }
    fn stringify(v: Value) -> String {
        text(&ok("json_stringify", vec![v]))
    }
    fn stringify_err(v: Value) -> String {
        err("json_stringify", vec![v])
    }
    fn pretty(v: Value) -> String {
        text(&ok("json_pretty", vec![v]))
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 4, "expected 4 json builtins");
        assert_eq!(ns, &["json_parse", "json_stringify", "json_pretty", "json_valid"]);

        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "json", "category of {}", n);
        }
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(4, vec![]).unwrap_err(), "unknown builtin id 4");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
        for &n in names() {
            let e = err(n, vec![]);
            assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
            assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
            let e = err(n, vec![s("x"), s("y")]);
            assert!(e.starts_with(n) && e.contains(" expects "), "excess-arg error for '{}': {}", n, e);
        }
        assert_eq!(err("json_parse", vec![i(1)]), "json_parse expects a string, got int");
        assert_eq!(err("json_valid", vec![Value::Nil]), "json_valid expects a string, got nil");
        assert_eq!(
            err("json_stringify", vec![i(1), i(2)]),
            "json_stringify expects 1 argument(s)"
        );
        assert_eq!(
            err("json_pretty", vec![]),
            "json_pretty expects 1 argument(s)"
        );
    }

    // ----- json_parse: scalars ----------------------------------------------

    #[test]
    fn parse_scalars() {
        assert!(parse("null").is_nil());
        assert_eq!(parse("true").as_bool(), Some(true));
        assert_eq!(parse("false").as_bool(), Some(false));
        assert_eq!(parse("0").as_int(), Some(0));
        assert_eq!(parse("-0").as_int(), Some(0));
        assert_eq!(parse("42").as_int(), Some(42));
        assert_eq!(parse("-17").as_int(), Some(-17));
        assert_eq!(parse("  \t\r\n 42 \n").as_int(), Some(42));
        // integral numbers fitting i64 -> Int (including decimal/exponent forms)
        assert_eq!(parse("1.0").as_int(), Some(1));
        assert_eq!(parse("1e2").as_int(), Some(100));
        assert_eq!(parse("1E2").as_int(), Some(100));
        assert_eq!(parse("1.5e1").as_int(), Some(15));
        assert_eq!(parse("-2.5e1").as_int(), Some(-25));
        assert_eq!(parse("1e+2").as_int(), Some(100));
        assert_eq!(parse("-0.0").as_int(), Some(0));
        // non-integral or out-of-i64-range -> Float
        assert_eq!(parse("1.5").as_float(), Some(1.5));
        assert_eq!(parse("-1.5").as_float(), Some(-1.5));
        assert_eq!(parse("1e-2").as_float(), Some(0.01));
        assert_eq!(parse("1e30").as_float(), Some(1e30));
        assert_eq!(parse("1e-30").as_float(), Some(1e-30));
        // i64 boundaries
        assert_eq!(parse("9223372036854775807").as_int(), Some(i64::MAX));
        assert_eq!(parse("-9223372036854775808").as_int(), Some(i64::MIN));
        // 2^63 does not fit i64 -> Float
        let over = parse("9223372036854775808");
        assert_eq!(over.type_name(), "float");
        assert_eq!(over.as_float(), Some(9223372036854775808.0));
        let below = parse("-9223372036854775809");
        assert_eq!(below.type_name(), "float");
        // huge but finite float
        assert_eq!(parse("1.7976931348623157e308").as_float(), Some(f64::MAX));
    }

    #[test]
    fn parse_numbers_strict_errors() {
        for (src, want) in [
            ("01", "json_parse: invalid number (leading zero) at byte 0"),
            ("-01", "json_parse: invalid number (leading zero) at byte 0"),
            ("-", "json_parse: invalid number at byte 0"),
            ("1.", "json_parse: invalid number (missing digits after decimal point) at byte 0"),
            ("1.e3", "json_parse: invalid number (missing digits after decimal point) at byte 0"),
            ("1e", "json_parse: invalid number (missing exponent digits) at byte 0"),
            ("1e+", "json_parse: invalid number (missing exponent digits) at byte 0"),
            ("1e-", "json_parse: invalid number (missing exponent digits) at byte 0"),
            ("+1", "json_parse: unexpected character '+' at byte 0"),
            (".5", "json_parse: unexpected character '.' at byte 0"),
            ("0x10", "json_parse: trailing characters after value at byte 1"),
            ("Infinity", "json_parse: unexpected character 'I' at byte 0"),
            ("NaN", "json_parse: unexpected character 'N' at byte 0"),
            ("1e400", "json_parse: number out of range at byte 0"),
            ("-1e400", "json_parse: number out of range at byte 0"),
            ("123abc", "json_parse: trailing characters after value at byte 3"),
        ] {
            assert_eq!(parse_err(src), want, "input {:?}", src);
        }
    }

    // ----- json_parse: strings ----------------------------------------------

    #[test]
    fn parse_strings_and_escapes() {
        assert_eq!(text(&parse(r#""hello""#)), "hello");
        assert_eq!(text(&parse(r#""""#)), "");
        assert_eq!(text(&parse(r#""a\"b\\c\/d\be\ff\ng\rh\ti""#)), "a\"b\\c/d\u{8}e\u{c}f\ng\rh\ti");
        assert_eq!(text(&parse(r#""\u0041\u00e9\u4e2d\uFF21""#)), "Aé中Ａ");
        // surrogate pair -> astral scalar
        assert_eq!(text(&parse(r#""\ud83d\ude00""#)), "😀");
        assert_eq!(text(&parse(r#""\uD83D\uDE00""#)), "😀");
        // raw UTF-8 passes through
        assert_eq!(text(&parse("\"héllo 😀 日本\"")), "héllo 😀 日本");
        // mixed escapes and raw text
        assert_eq!(text(&parse(r#""a\u00e9b\nc""#)), "aéb\nc");
    }

    #[test]
    fn parse_string_errors() {
        for (src, want) in [
            ("\"abc", "json_parse: unterminated string at byte 4"),
            ("\"abc\\", "json_parse: unterminated string at byte 5"),
            ("\"a\\qb\"", "json_parse: invalid escape sequence at byte 2"),
            ("\"\\x41\"", "json_parse: invalid escape sequence at byte 1"),
            ("\"\\u12\"", "json_parse: incomplete \\u escape at byte 3"),
            ("\"\\u12G4\"", "json_parse: invalid \\u escape at byte 3"),
            ("\"\\ud800\"", "json_parse: unpaired high surrogate in \\u escape at byte 1"),
            ("\"\\udc00\"", "json_parse: unpaired low surrogate in \\u escape at byte 1"),
            ("\"\\ud800\\u0041\"", "json_parse: invalid low surrogate in \\u escape at byte 1"),
            ("\"\\ud800x\"", "json_parse: unpaired high surrogate in \\u escape at byte 1"),
            ("\"a\nb\"", "json_parse: unescaped control character in string at byte 2"),
            ("\"a\tb\"", "json_parse: unescaped control character in string at byte 2"),
            ("\"\u{0001}\"", "json_parse: unescaped control character in string at byte 1"),
        ] {
            assert_eq!(parse_err(src), want, "input {:?}", src);
        }
    }

    // ----- json_parse: arrays and objects -----------------------------------

    #[test]
    fn parse_arrays() {
        let empty = parse("[]");
        assert_eq!(empty.type_name(), "array");
        assert_eq!(empty.as_array().unwrap().borrow().len(), 0);
        let a = parse(r#"[1, "two", true, false, null, [], {}]"#);
        let items = a.as_array().unwrap().borrow().clone();
        assert_eq!(items.len(), 7);
        assert_eq!(items[0].as_int(), Some(1));
        assert_eq!(text(&items[1]), "two");
        assert_eq!(items[2].as_bool(), Some(true));
        assert_eq!(items[3].as_bool(), Some(false));
        assert!(items[4].is_nil());
        assert_eq!(items[5].as_array().unwrap().borrow().len(), 0);
        assert_eq!(items[6].type_name(), "map");
        // nested
        let n = parse("[[1,2],[3,[4,5]]]");
        assert_eq!(stringify(n), "[[1,2],[3,[4,5]]]");
        // whitespace-tolerant
        let w = parse(" [ 1 , [ 2 ] , { \"k\" : [ true ] } ] ");
        assert_eq!(stringify(w), r#"[1,[2],{"k":[true]}]"#);
    }

    #[test]
    fn parse_objects() {
        let o = parse(r#"{"a":1,"b":[true,null,"x"],"c":{"d":2.5}}"#);
        assert_eq!(o.type_name(), "map");
        assert_eq!(mget(&o, &s("a")).unwrap().as_int(), Some(1));
        assert_eq!(stringify(mget(&o, &s("b")).unwrap()), r#"[true,null,"x"]"#);
        let c = mget(&o, &s("c")).unwrap();
        assert_eq!(mget(&c, &s("d")).unwrap().as_float(), Some(2.5));
        assert!(mget(&o, &s("zzz")).is_none());
        // insertion order preserved by json_stringify
        assert_eq!(stringify(o), r#"{"a":1,"b":[true,null,"x"],"c":{"d":2.5}}"#);

        // empty object
        let e = parse("{ }");
        assert_eq!(e.type_name(), "map");
        assert_eq!(stringify(e), "{}");

        // duplicate keys: last value wins, original position kept
        let d = parse(r#"{"a":1,"b":2,"a":3}"#);
        assert_eq!(stringify(d), r#"{"a":3,"b":2}"#);

        // key with escapes decoded
        let k = parse(r#"{"a\nb":1,"\u00e9":2}"#);
        assert_eq!(mget(&k, &s("a\nb")).unwrap().as_int(), Some(1));
        assert_eq!(mget(&k, &s("é")).unwrap().as_int(), Some(2));
        assert_eq!(stringify(k), r#"{"a\nb":1,"é":2}"#);
    }

    #[test]
    fn parse_structural_errors() {
        for (src, want) in [
            ("", "json_parse: unexpected end of input at byte 0"),
            ("   ", "json_parse: unexpected end of input at byte 3"),
            ("\n\t", "json_parse: unexpected end of input at byte 2"),
            ("{", "json_parse: unterminated object at byte 1"),
            ("{\"a\"", "json_parse: expected ':' after object key at byte 4"),
            ("{\"a\":", "json_parse: unexpected end of input at byte 5"),
            ("{\"a\":1", "json_parse: unterminated object at byte 6"),
            ("{\"a\":1,}", "json_parse: expected string key in object at byte 7"),
            ("{\"a\":1 \"b\":2}", "json_parse: expected ',' or '}' in object at byte 7"),
            ("{a:1}", "json_parse: expected string key in object at byte 1"),
            ("[", "json_parse: unexpected end of input at byte 1"),
            ("[1", "json_parse: unterminated array at byte 2"),
            ("[1,]", "json_parse: unexpected character ']' at byte 3"),
            ("[1 2]", "json_parse: expected ',' or ']' in array at byte 3"),
            ("[,]", "json_parse: unexpected character ',' at byte 1"),
            ("tru", "json_parse: invalid literal (expected true) at byte 0"),
            ("nul", "json_parse: invalid literal (expected null) at byte 0"),
            ("fals", "json_parse: invalid literal (expected false) at byte 0"),
            ("True", "json_parse: unexpected character 'T' at byte 0"),
            ("1 2", "json_parse: trailing characters after value at byte 2"),
            ("{\"a\":1} x", "json_parse: trailing characters after value at byte 8"),
            ("null,", "json_parse: trailing characters after value at byte 4"),
        ] {
            assert_eq!(parse_err(src), want, "input {:?}", src);
        }
        // A leading UTF-8 BOM is rejected (strict RFC 8259: no BOM allowed).
        let bom = parse_err("\u{FEFF}1");
        assert!(
            bom.starts_with("json_parse: unexpected character ") && bom.ends_with(" at byte 0"),
            "{}",
            bom
        );
    }

    #[test]
    fn parse_depth_guard() {
        // 500 nested arrays parse fine; 501 is rejected.
        let ok_src = format!("{}{}", "[".repeat(500), "]".repeat(500));
        let v = parse(&ok_src);
        assert_eq!(v.type_name(), "array");
        let bad_src = format!("{}{}", "[".repeat(501), "]".repeat(501));
        let e = parse_err(&bad_src);
        assert!(e.starts_with("json_parse: maximum nesting depth exceeded"), "{}", e);
        assert!(e.ends_with(" at byte 500"), "{}", e);

        // Same limit for objects.
        let ok_obj = format!("{}1{}", "{\"a\":".repeat(500), "}".repeat(500));
        assert_eq!(parse(&ok_obj).type_name(), "map");
        let bad_obj = format!("{}1{}", "{\"a\":".repeat(501), "}".repeat(501));
        let e = parse_err(&bad_obj);
        assert!(e.starts_with("json_parse: maximum nesting depth exceeded"), "{}", e);

        // Mixed nesting counts containers of both kinds.
        let mixed = format!("{}1{}", "[{\"k\":".repeat(250), "}]".repeat(250));
        assert_eq!(parse(&mixed).type_name(), "array");
        let mixed_bad = format!("{}1{}", "[{\"k\":".repeat(251), "}]".repeat(251));
        assert!(parse_err(&mixed_bad).starts_with("json_parse: maximum nesting depth exceeded"));

        // json_valid agrees with the guard.
        assert_eq!(boolean(&ok("json_valid", vec![s(&ok_src)])), true);
        assert_eq!(boolean(&ok("json_valid", vec![s(&bad_src)])), false);
    }

    // ----- json_stringify ---------------------------------------------------

    #[test]
    fn stringify_scalars() {
        assert_eq!(stringify(Value::Nil), "null");
        assert_eq!(stringify(Value::Bool(true)), "true");
        assert_eq!(stringify(Value::Bool(false)), "false");
        assert_eq!(stringify(i(0)), "0");
        assert_eq!(stringify(i(42)), "42");
        assert_eq!(stringify(i(-17)), "-17");
        assert_eq!(stringify(i(i64::MAX)), "9223372036854775807");
        assert_eq!(stringify(i(i64::MIN)), "-9223372036854775808");
        // floats always keep a decimal point and round-trip
        assert_eq!(stringify(f(1.0)), "1.0");
        assert_eq!(stringify(f(2.5)), "2.5");
        assert_eq!(stringify(f(-1.0)), "-1.0");
        assert_eq!(stringify(f(0.0)), "0.0");
        assert_eq!(stringify(f(-0.0)), "-0.0");
        assert_eq!(stringify(f(1.25)), "1.25");
        // 1e30 prints in decimal form (no exponent) and reparses to the same float
        let big = stringify(f(1e30));
        assert!(!big.contains('e') && !big.contains('E'), "{}", big);
        assert_eq!(parse(&big).as_float(), Some(1e30));
        let tiny = stringify(f(5e-324));
        assert_eq!(parse(&tiny).as_float(), Some(5e-324));
        // round-trip a spread of floats
        for x in [0.1f64, 0.2, 0.3, 1.0 / 3.0, 3.141592653589793, 2.718281828459045, 1e100, 1e-100, -2.5, 123456789.125] {
            let t = stringify(f(x));
            assert!(t.contains('.'), "float {} lost its decimal point: {}", x, t);
            let back = parse(&t).as_float().expect("float back");
            assert_eq!(back, x, "roundtrip failed for {} -> {}", x, t);
        }
    }

    #[test]
    fn stringify_strings() {
        assert_eq!(stringify(s("hello")), r#""hello""#);
        assert_eq!(stringify(s("")), r#""""#);
        assert_eq!(stringify(s("a\"b")), r#""a\"b""#);
        assert_eq!(stringify(s("a\\b")), r#""a\\b""#);
        assert_eq!(stringify(s("a\nb")), r#""a\nb""#);
        assert_eq!(stringify(s("a\rb\tc")), r#""a\rb\tc""#);
        assert_eq!(stringify(s("\u{0008}\u{000C}")), r#""\b\f""#);
        assert_eq!(stringify(s("\u{0000}")), r#""\u0000""#);
        assert_eq!(stringify(s("\u{0001}\u{001f}")), r#""\u0001\u001f""#);
        // slash is not escaped; non-ASCII is emitted raw
        assert_eq!(stringify(s("a/b")), r#""a/b""#);
        assert_eq!(stringify(s("héllo 😀")), "\"héllo 😀\"");
        // DEL (0x7f) is not a JSON control char
        assert_eq!(stringify(s("\u{007f}")), "\"\u{007f}\"");
        // round-trip through parse
        for x in ["a\"b\\c\nd\te", "\u{0}\u{1}\u{1f}", "héllo 😀 日本", "plain"] {
            let t = stringify(s(x));
            assert_eq!(text(&parse(&t)), x, "string roundtrip failed for {:?}", x);
        }
    }

    #[test]
    fn stringify_arrays_and_maps() {
        assert_eq!(stringify(arr(vec![])), "[]");
        assert_eq!(stringify(arr(vec![i(1), i(2), i(3)])), "[1,2,3]");
        assert_eq!(
            stringify(arr(vec![i(1), s("a"), Value::Bool(true), Value::Nil, arr(vec![]), m(vec![])])),
            r#"[1,"a",true,null,[],{}]"#
        );
        assert_eq!(stringify(arr(vec![f(1.0), f(2.5)])), "[1.0,2.5]");
        // map: insertion order kept, compact form
        let obj = m(vec![
            (s("a"), i(1)),
            (s("b"), arr(vec![i(2), i(3)])),
            (s("c"), m(vec![(s("d"), Value::Bool(false))])),
        ]);
        assert_eq!(stringify(obj), r#"{"a":1,"b":[2,3],"c":{"d":false}}"#);
        // insertion order is NOT sorted
        let z = m(vec![(s("z"), i(1)), (s("a"), i(2)), (s("m"), i(3))]);
        assert_eq!(stringify(z), r#"{"z":1,"a":2,"m":3}"#);
        // key escaping
        let k = m(vec![(s("a\"b"), i(1)), (s("line\nbreak"), i(2))]);
        assert_eq!(stringify(k), r#"{"a\"b":1,"line\nbreak":2}"#);
        // map with non-string keys errors
        let bad = m(vec![(i(1), s("x"))]);
        assert_eq!(
            stringify_err(bad),
            "json_stringify: object key must be a string, got int"
        );
        let bad2 = m(vec![(Value::Bool(true), Value::Nil)]);
        assert_eq!(
            stringify_err(bad2),
            "json_stringify: object key must be a string, got bool"
        );
        // nested non-string key errors too
        let nested = arr(vec![m(vec![(Value::Nil, i(1))])]);
        assert_eq!(
            stringify_err(nested),
            "json_stringify: object key must be a string, got nil"
        );
    }

    #[test]
    fn stringify_unsupported_and_non_finite() {
        assert_eq!(stringify_err(f(f64::NAN)), "json_stringify: non-finite number");
        assert_eq!(stringify_err(f(f64::INFINITY)), "json_stringify: non-finite number");
        assert_eq!(stringify_err(f(f64::NEG_INFINITY)), "json_stringify: non-finite number");
        // non-finite nested inside containers is still an error
        assert_eq!(stringify_err(arr(vec![i(1), f(f64::NAN)])), "json_stringify: non-finite number");
        assert_eq!(
            stringify_err(m(vec![(s("x"), f(f64::INFINITY))])),
            "json_stringify: non-finite number"
        );
        assert_eq!(stringify_err(Value::Function(0)), "json_stringify: cannot serialize function");
        assert_eq!(stringify_err(Value::Builtin(10)), "json_stringify: cannot serialize builtin");
        assert_eq!(stringify_err(Value::Range(0, 3)), "json_stringify: cannot serialize range");
        assert_eq!(
            stringify_err(arr(vec![i(1), Value::Range(0, 2)])),
            "json_stringify: cannot serialize range"
        );
        // json_pretty uses its own name in errors
        assert_eq!(
            err("json_pretty", vec![f(f64::NAN)]),
            "json_pretty: non-finite number"
        );
        assert_eq!(
            err("json_pretty", vec![Value::Function(0)]),
            "json_pretty: cannot serialize function"
        );
    }

    #[test]
    fn stringify_cycle_guard() {
        // Self-referential array: must error, never overflow the stack or panic.
        let a = arr(vec![]);
        let cell = a.as_array().unwrap();
        cell.borrow_mut().push(a.clone());
        let e = stringify_err(a);
        assert!(
            e.starts_with("json_stringify: maximum nesting depth exceeded"),
            "{}",
            e
        );
        // Self-referential map value.
        let mp = Value::map();
        let cellm = mp.as_map().unwrap();
        map_set(&cellm, s("self"), mp.clone());
        let e = stringify_err(mp);
        assert!(
            e.starts_with("json_stringify: maximum nesting depth exceeded"),
            "{}",
            e
        );
    }

    // ----- json_pretty ------------------------------------------------------

    #[test]
    fn pretty_output() {
        assert_eq!(pretty(Value::Nil), "null");
        assert_eq!(pretty(i(7)), "7");
        assert_eq!(pretty(f(1.0)), "1.0");
        assert_eq!(pretty(arr(vec![])), "[]");
        assert_eq!(pretty(m(vec![])), "{}");
        assert_eq!(pretty(arr(vec![i(1), i(2)])), "[\n  1,\n  2\n]");
        let obj = m(vec![
            (s("a"), i(1)),
            (s("b"), arr(vec![i(2), i(3)])),
            (s("c"), m(vec![])),
            (s("d"), m(vec![(s("x"), s("y"))])),
        ]);
        let want = "{\n  \"a\": 1,\n  \"b\": [\n    2,\n    3\n  ],\n  \"c\": {},\n  \"d\": {\n    \"x\": \"y\"\n  }\n}";
        assert_eq!(pretty(obj.clone()), want);
        // array of objects indentation
        let a = arr(vec![m(vec![(s("k"), Value::Bool(true))]), arr(vec![arr(vec![i(9)])])]);
        let want_a = "[\n  {\n    \"k\": true\n  },\n  [\n    [\n      9\n    ]\n  ]\n]";
        assert_eq!(pretty(a), want_a);
        // pretty output re-parses to the same compact form
        assert_eq!(stringify(parse(&pretty(obj.clone()))), stringify(obj));
    }

    // ----- json_valid -------------------------------------------------------

    #[test]
    fn json_valid_builtin() {
        for good in [
            "null", "true", "false", "0", "-1", "1.5", "1e3", "\"\"", "\"a\\nb\"", "\"\\ud83d\\ude00\"",
            "[]", "[1,2,3]", "{}", r#"{"a":1}"#, " [ {\"a\": [true, null, 1.5] } ] ",
        ] {
            assert!(boolean(&ok("json_valid", vec![s(good)])), "expected valid: {:?}", good);
        }
        for bad in [
            "", " ", "{", "[", "[1,]", "{\"a\":}", "01", "1.", "nul", "tru", "\"abc",
            "\"\\q\"", "\"\\ud800\"", "1 2", "{\"a\":1,}", "NaN", "Infinity",
        ] {
            assert!(!boolean(&ok("json_valid", vec![s(bad)])), "expected invalid: {:?}", bad);
        }
        assert_eq!(err("json_valid", vec![i(1)]), "json_valid expects a string, got int");
        assert_eq!(err("json_valid", vec![]), "json_valid expects 1 argument(s)");
    }

    // ----- round-trips ------------------------------------------------------

    #[test]
    fn roundtrip_document() {
        let doc = r#"{"name":"nova","version":3,"tags":["lang","vm"],"pi":3.14159,"ok":true,"nothing":null,"nested":{"empty":{},"list":[[],{},0,-1,1.5]},"big":1234567890123456789}"#;
        let v = parse(doc);
        assert_eq!(stringify(v.clone()), doc);
        // pretty then reparse then stringify == same compact string
        let p = pretty(v.clone());
        assert!(p.contains("\n  \"name\": \"nova\",\n"), "{}", p);
        assert_eq!(stringify(parse(&p)), doc);
        // canonical doc with escaped strings
        let esc = r#"{"s":"line\nbreak\t\"q\" \\ \u0001 é 😀"}"#;
        let v2 = parse(esc);
        assert_eq!(text(&mget(&v2, &s("s")).unwrap()), "line\nbreak\t\"q\" \\ \u{1} é 😀");
        assert_eq!(stringify(v2), r#"{"s":"line\nbreak\t\"q\" \\ \u0001 é 😀"}"#);
    }

    #[test]
    fn parse_stringify_int_float_identity() {
        // Int stays Int, Float stays Float (with .0) through a round-trip.
        for (src, want_string) in [
            ("42", "42"),
            ("-7", "-7"),
            ("1.5", "1.5"),
            ("1.0", "1"),
            ("1e2", "100"),
            ("1e-2", "0.01"),
            ("3.14159", "3.14159"),
        ] {
            let v = parse(src);
            assert_eq!(stringify(v), want_string, "input {}", src);
        }
        // Explicit Float values serialize with a decimal point.
        assert_eq!(stringify(f(1.0)), "1.0");
        assert_eq!(stringify(f(100.0)), "100.0");
    }
}
