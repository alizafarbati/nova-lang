//! Nova stdlib extension (v0.3, wave 2) — string + encoding builtins.
//!
//! Standalone module, index-aligned like `builtins.rs`:
//!
//!   rel = index into `names()` / `docs()` (0-based)
//!   `docs()[i].name == names()[i]` holds for every i.
//!
//! The integrator chains this module into the `builtins.rs` extension range
//! (dispatch order: map, encode, json, crypto, mathx), so the absolute
//! builtin id is assigned by the integrator's relative-id range table
//! (`FIRST_ID + 32 + map_count + rel` when chained directly after map).
//!
//! This module uses only the `Value` accessor API (accessors + public
//! constructors), never pattern-matches on `Value` variants.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    // string
    "split_whitespace",
    "split_once",
    "trim_start",
    "trim_end",
    "pad_left",
    "pad_right",
    "count",
    "find_last",
    "is_digit",
    "is_alpha",
    "is_alnum",
    "is_space",
    "is_upper",
    "is_lower",
    "capitalize",
    "truncate",
    // encoding
    "base64_encode",
    "base64_decode",
    "hex_encode",
    "hex_decode",
    "url_encode",
    "url_decode",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "split_whitespace", signature: "split_whitespace(s) -> array", description: "Split s on runs of Unicode whitespace into an array of words, dropping leading and trailing whitespace.", category: "string" },
    BuiltinDoc { name: "split_once", signature: "split_once(s, sep) -> array|nil", description: "Split s at the first occurrence of the non-empty separator sep into [before, after], or nil if sep does not occur.", category: "string" },
    BuiltinDoc { name: "trim_start", signature: "trim_start(s) -> string", description: "Return s with leading Unicode whitespace removed.", category: "string" },
    BuiltinDoc { name: "trim_end", signature: "trim_end(s) -> string", description: "Return s with trailing Unicode whitespace removed.", category: "string" },
    BuiltinDoc { name: "pad_left", signature: "pad_left(s, width, pad?) -> string", description: "Left-pad s with pad (default \" \") repeated and truncated to fill width characters; unchanged if width <= char length; pad must be non-empty.", category: "string" },
    BuiltinDoc { name: "pad_right", signature: "pad_right(s, width, pad?) -> string", description: "Right-pad s with pad (default \" \") repeated and truncated to fill width characters; unchanged if width <= char length; pad must be non-empty.", category: "string" },
    BuiltinDoc { name: "count", signature: "count(hay, needle) -> int", description: "Number of non-overlapping occurrences of the non-empty needle in hay (like Rust str::matches; \"aaa\" with \"aa\" is 1).", category: "string" },
    BuiltinDoc { name: "find_last", signature: "find_last(hay, needle) -> int", description: "Char index of the last occurrence of needle in hay, or -1 if missing; an empty needle yields the char length of hay.", category: "string" },
    BuiltinDoc { name: "is_digit", signature: "is_digit(s) -> bool", description: "True if s is non-empty and every character is numeric (Unicode char::is_numeric: ASCII 0-9 and other Unicode numerals).", category: "string" },
    BuiltinDoc { name: "is_alpha", signature: "is_alpha(s) -> bool", description: "True if s is non-empty and every character is alphabetic (Unicode char::is_alphabetic).", category: "string" },
    BuiltinDoc { name: "is_alnum", signature: "is_alnum(s) -> bool", description: "True if s is non-empty and every character is alphanumeric (Unicode alphabetic or numeric).", category: "string" },
    BuiltinDoc { name: "is_space", signature: "is_space(s) -> bool", description: "True if s is non-empty and every character is Unicode whitespace.", category: "string" },
    BuiltinDoc { name: "is_upper", signature: "is_upper(s) -> bool", description: "True if s is non-empty and every character is an alphabetic uppercase letter (digits, spaces and punctuation make it false).", category: "string" },
    BuiltinDoc { name: "is_lower", signature: "is_lower(s) -> bool", description: "True if s is non-empty and every character is an alphabetic lowercase letter (digits, spaces and punctuation make it false).", category: "string" },
    BuiltinDoc { name: "capitalize", signature: "capitalize(s) -> string", description: "Return s with its first character uppercased (full Unicode uppercase mapping) and the rest unchanged.", category: "string" },
    BuiltinDoc { name: "truncate", signature: "truncate(s, max_chars) -> string", description: "If s has more than max_chars characters, return the first max_chars characters followed by \"...\"; otherwise return s unchanged.", category: "string" },
    BuiltinDoc { name: "base64_encode", signature: "base64_encode(s) -> string", description: "Encode the UTF-8 bytes of s as standard base64 (RFC 4648 alphabet A-Z a-z 0-9 + / with = padding, no line breaks).", category: "encoding" },
    BuiltinDoc { name: "base64_decode", signature: "base64_decode(s) -> string", description: "Decode standard base64 (RFC 4648) into a UTF-8 string; errors on wrong length, invalid characters, invalid padding, or non-UTF-8 output.", category: "encoding" },
    BuiltinDoc { name: "hex_encode", signature: "hex_encode(s) -> string", description: "Encode the UTF-8 bytes of s as lowercase hexadecimal (two hex digits per byte).", category: "encoding" },
    BuiltinDoc { name: "hex_decode", signature: "hex_decode(s) -> string", description: "Decode an even-length hexadecimal string (upper or lower case) into a UTF-8 string; errors on odd length, invalid digits, or non-UTF-8 output.", category: "encoding" },
    BuiltinDoc { name: "url_encode", signature: "url_encode(s) -> string", description: "Percent-encode the UTF-8 bytes of s, keeping only RFC 3986 unreserved characters A-Z a-z 0-9 - _ . ~ and encoding all others (including space as %20, never +) as uppercase %XX.", category: "encoding" },
    BuiltinDoc { name: "url_decode", signature: "url_decode(s) -> string", description: "Decode %XX escapes in s into a UTF-8 string; '+' stays a literal plus (never space), and invalid escapes or non-UTF-8 output are errors.", category: "encoding" },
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
///
/// Dispatch is keyed off `NAMES` so index/name mapping can never drift out
/// of order with the published name table.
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
        "split_whitespace" => b_split_whitespace(&args),
        "split_once" => b_split_once(&args),
        "trim_start" => b_trim_start(&args),
        "trim_end" => b_trim_end(&args),
        "pad_left" => pad_common("pad_left", &args, true),
        "pad_right" => pad_common("pad_right", &args, false),
        "count" => b_count(&args),
        "find_last" => b_find_last(&args),
        "is_digit" => b_is_digit(&args),
        "is_alpha" => b_is_alpha(&args),
        "is_alnum" => b_is_alnum(&args),
        "is_space" => b_is_space(&args),
        "is_upper" => b_is_upper(&args),
        "is_lower" => b_is_lower(&args),
        "capitalize" => b_capitalize(&args),
        "truncate" => b_truncate(&args),
        "base64_encode" => b_base64_encode(&args),
        "base64_decode" => b_base64_decode(&args),
        "hex_encode" => b_hex_encode(&args),
        "hex_decode" => b_hex_decode(&args),
        "url_encode" => b_url_encode(&args),
        "url_decode" => b_url_decode(&args),
        _ => Err(format!("unknown builtin id {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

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

fn arity_range(name: &str, args: &[Value], lo: usize, hi: usize) -> Result<(), String> {
    if args.len() < lo || args.len() > hi {
        Err(format!("{} expects {} or {} argument(s)", name, lo, hi))
    } else {
        Ok(())
    }
}

fn need_str(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

fn need_int(name: &str, v: &Value) -> Result<i64, String> {
    v.as_int()
        .ok_or_else(|| format!("{} expects an int, got {}", name, v.type_name()))
}

// ---------------------------------------------------------------------------
// string builtins
// ---------------------------------------------------------------------------

fn b_split_whitespace(args: &[Value]) -> Result<Value, String> {
    arity("split_whitespace", args, 1)?;
    let s = need_str("split_whitespace", &args[0])?;
    let words: Vec<Value> = s
        .as_str()
        .split_whitespace()
        .map(|w| str_val(w.to_string()))
        .collect();
    Ok(arr_val(words))
}

fn b_split_once(args: &[Value]) -> Result<Value, String> {
    arity("split_once", args, 2)?;
    let s = need_str("split_once", &args[0])?;
    let sep = need_str("split_once", &args[1])?;
    if sep.is_empty() {
        return Err("split_once expects a non-empty separator".to_string());
    }
    match s.as_str().split_once(sep.as_str()) {
        Some((before, after)) => Ok(arr_val(vec![
            str_val(before.to_string()),
            str_val(after.to_string()),
        ])),
        None => Ok(Value::Nil),
    }
}

fn b_trim_start(args: &[Value]) -> Result<Value, String> {
    arity("trim_start", args, 1)?;
    let s = need_str("trim_start", &args[0])?;
    Ok(str_val(s.as_str().trim_start().to_string()))
}

fn b_trim_end(args: &[Value]) -> Result<Value, String> {
    arity("trim_end", args, 1)?;
    let s = need_str("trim_end", &args[0])?;
    Ok(str_val(s.as_str().trim_end().to_string()))
}

fn pad_common(name: &str, args: &[Value], left: bool) -> Result<Value, String> {
    arity_range(name, args, 2, 3)?;
    let s = need_str(name, &args[0])?;
    let width = need_int(name, &args[1])?;
    let pad: Rc<String> = if args.len() == 3 {
        need_str(name, &args[2])?
    } else {
        Rc::new(" ".to_string())
    };
    if pad.is_empty() {
        return Err(format!("{} expects a non-empty pad string", name));
    }
    let len = s.as_str().chars().count() as i64;
    if width <= len {
        return Ok(str_val(s.as_str().to_string()));
    }
    let deficit = (width - len) as usize;
    let padding: String = pad.as_str().chars().cycle().take(deficit).collect();
    let text = s.as_str();
    let out = if left {
        format!("{}{}", padding, text)
    } else {
        format!("{}{}", text, padding)
    };
    Ok(str_val(out))
}

fn b_count(args: &[Value]) -> Result<Value, String> {
    arity("count", args, 2)?;
    let hay = need_str("count", &args[0])?;
    let needle = need_str("count", &args[1])?;
    if needle.is_empty() {
        return Err("count expects a non-empty needle".to_string());
    }
    let n = hay.as_str().matches(needle.as_str()).count() as i64;
    Ok(Value::Int(n))
}

fn b_find_last(args: &[Value]) -> Result<Value, String> {
    arity("find_last", args, 2)?;
    let hay = need_str("find_last", &args[0])?;
    let needle = need_str("find_last", &args[1])?;
    let text = hay.as_str();
    let idx = match text.rfind(needle.as_str()) {
        // Convert the byte offset reported by str::rfind into a char index.
        Some(byte_idx) => text[..byte_idx].chars().count() as i64,
        None => -1,
    };
    Ok(Value::Int(idx))
}

fn char_predicate<F: Fn(char) -> bool>(
    name: &str,
    args: &[Value],
    f: F,
) -> Result<Value, String> {
    arity(name, args, 1)?;
    let s = need_str(name, &args[0])?;
    let text = s.as_str();
    let all = !text.is_empty() && text.chars().all(f);
    Ok(Value::Bool(all))
}

fn b_is_digit(args: &[Value]) -> Result<Value, String> {
    char_predicate("is_digit", args, |c| c.is_numeric())
}

fn b_is_alpha(args: &[Value]) -> Result<Value, String> {
    char_predicate("is_alpha", args, |c| c.is_alphabetic())
}

fn b_is_alnum(args: &[Value]) -> Result<Value, String> {
    char_predicate("is_alnum", args, |c| c.is_alphanumeric())
}

fn b_is_space(args: &[Value]) -> Result<Value, String> {
    char_predicate("is_space", args, |c| c.is_whitespace())
}

fn b_is_upper(args: &[Value]) -> Result<Value, String> {
    char_predicate("is_upper", args, |c| c.is_alphabetic() && c.is_uppercase())
}

fn b_is_lower(args: &[Value]) -> Result<Value, String> {
    char_predicate("is_lower", args, |c| c.is_alphabetic() && c.is_lowercase())
}

fn b_capitalize(args: &[Value]) -> Result<Value, String> {
    arity("capitalize", args, 1)?;
    let s = need_str("capitalize", &args[0])?;
    let mut it = s.as_str().chars();
    match it.next() {
        None => Ok(str_val(String::new())),
        Some(first) => {
            let mut out: String = first.to_uppercase().collect();
            out.push_str(it.as_str());
            Ok(str_val(out))
        }
    }
}

fn b_truncate(args: &[Value]) -> Result<Value, String> {
    arity("truncate", args, 2)?;
    let s = need_str("truncate", &args[0])?;
    let max_raw = need_int("truncate", &args[1])?;
    if max_raw < 0 {
        return Err(format!(
            "truncate expects a non-negative max length, got {}",
            max_raw
        ));
    }
    let max = usize::try_from(max_raw).unwrap_or(usize::MAX);
    let text = s.as_str();
    if text.chars().count() <= max {
        return Ok(str_val(text.to_string()));
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("...");
    Ok(str_val(out))
}

// ---------------------------------------------------------------------------
// encoding builtins
// ---------------------------------------------------------------------------

const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn base64_encode_bytes(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_value(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some((b - b'A') as u32),
        b'a'..=b'z' => Some((b - b'a') as u32 + 26),
        b'0'..=b'9' => Some((b - b'0') as u32 + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_digit(b: u8) -> Result<u32, String> {
    base64_value(b).ok_or_else(|| "base64_decode: invalid base64 (invalid character)".to_string())
}

fn base64_decode_bytes(s: &str) -> Result<Vec<u8>, String> {
    let bytes = s.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(
            "base64_decode: invalid base64 (length must be a multiple of 4)".to_string(),
        );
    }
    let total_chunks = bytes.len() / 4;
    let mut out = Vec::with_capacity(total_chunks * 3);
    for (ci, chunk) in bytes.chunks(4).enumerate() {
        let last = ci + 1 == total_chunks;
        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err("base64_decode: invalid base64 (invalid padding)".to_string());
        }
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if pad2 && !pad3 {
            return Err("base64_decode: invalid base64 (invalid padding)".to_string());
        }
        if (pad2 || pad3) && !last {
            return Err("base64_decode: invalid base64 (invalid padding)".to_string());
        }
        let v0 = base64_digit(chunk[0])?;
        let v1 = base64_digit(chunk[1])?;
        let v2 = if pad2 { 0 } else { base64_digit(chunk[2])? };
        let v3 = if pad3 { 0 } else { base64_digit(chunk[3])? };
        let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push((n >> 16) as u8);
        if !pad2 {
            out.push((n >> 8) as u8);
        }
        if !pad3 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_encode_bytes(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for &b in data {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode_bytes(s: &str) -> Result<Vec<u8>, String> {
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err("hex_decode: invalid hex (odd length)".to_string());
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = hex_value(pair[0]).ok_or_else(|| "hex_decode: invalid hex (invalid digit)".to_string())?;
        let lo = hex_value(pair[1]).ok_or_else(|| "hex_decode: invalid hex (invalid digit)".to_string())?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn url_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

fn url_encode_bytes(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len());
    for &b in data {
        if url_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX_UPPER[(b >> 4) as usize] as char);
            out.push(HEX_UPPER[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn url_decode_bytes(s: &str) -> Result<Vec<u8>, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("url_decode: invalid percent-encoding".to_string());
            }
            let hi = hex_value(bytes[i + 1])
                .ok_or_else(|| "url_decode: invalid percent-encoding".to_string())?;
            let lo = hex_value(bytes[i + 2])
                .ok_or_else(|| "url_decode: invalid percent-encoding".to_string())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn b_base64_encode(args: &[Value]) -> Result<Value, String> {
    arity("base64_encode", args, 1)?;
    let s = need_str("base64_encode", &args[0])?;
    Ok(str_val(base64_encode_bytes(s.as_str().as_bytes())))
}

fn b_base64_decode(args: &[Value]) -> Result<Value, String> {
    arity("base64_decode", args, 1)?;
    let s = need_str("base64_decode", &args[0])?;
    let bytes = base64_decode_bytes(s.as_str())?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok(str_val(text)),
        Err(_) => Err("base64_decode: decoded bytes are not valid UTF-8".to_string()),
    }
}

fn b_hex_encode(args: &[Value]) -> Result<Value, String> {
    arity("hex_encode", args, 1)?;
    let s = need_str("hex_encode", &args[0])?;
    Ok(str_val(hex_encode_bytes(s.as_str().as_bytes())))
}

fn b_hex_decode(args: &[Value]) -> Result<Value, String> {
    arity("hex_decode", args, 1)?;
    let s = need_str("hex_decode", &args[0])?;
    let bytes = hex_decode_bytes(s.as_str())?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok(str_val(text)),
        Err(_) => Err("hex_decode: decoded bytes are not valid UTF-8".to_string()),
    }
}

fn b_url_encode(args: &[Value]) -> Result<Value, String> {
    arity("url_encode", args, 1)?;
    let s = need_str("url_encode", &args[0])?;
    Ok(str_val(url_encode_bytes(s.as_str().as_bytes())))
}

fn b_url_decode(args: &[Value]) -> Result<Value, String> {
    arity("url_decode", args, 1)?;
    let s = need_str("url_decode", &args[0])?;
    let bytes = url_decode_bytes(s.as_str())?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok(str_val(text)),
        Err(_) => Err("url_decode: decoded bytes are not valid UTF-8".to_string()),
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn i(x: i64) -> Value {
        Value::Int(x)
    }
    fn rel_of(name: &str) -> u8 {
        let idx = names()
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered in names()", name));
        idx as u8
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
    fn int(v: &Value) -> i64 {
        v.as_int().expect("expected int")
    }
    fn boolean(v: &Value) -> bool {
        v.as_bool().expect("expected bool")
    }
    fn strs(v: &Value) -> Vec<String> {
        v.as_array()
            .expect("expected array")
            .borrow()
            .iter()
            .map(text)
            .collect()
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned_unique_complete() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 22, "expected 22 encode builtins");

        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(
                seen.insert(n),
                "duplicate builtin name '{}' at index {}",
                n,
                idx
            );
            assert!(!n.is_empty(), "empty name at index {}", idx);
            assert!(
                d.signature.starts_with(n),
                "signature '{}' for '{}' must start with the builtin name",
                d.signature,
                n
            );
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(
                !d.description.contains('\n'),
                "description for {} must be one line",
                n
            );
            assert!(
                matches!(d.category, "string" | "encoding"),
                "bad category '{}' for {}",
                d.category,
                n
            );
        }
        assert_eq!(seen.len(), ns.len(), "duplicate names detected via HashSet");

        // Serial duplicate check, independent of the HashSet above.
        for a in 0..ns.len() {
            for b in (a + 1)..ns.len() {
                assert_ne!(ns[a], ns[b], "duplicate names at indices {} and {}", a, b);
            }
        }

        // Exact expected set: nothing missing, nothing extra.
        let expected: HashSet<&str> = [
            "split_whitespace",
            "split_once",
            "trim_start",
            "trim_end",
            "pad_left",
            "pad_right",
            "count",
            "find_last",
            "is_digit",
            "is_alpha",
            "is_alnum",
            "is_space",
            "is_upper",
            "is_lower",
            "capitalize",
            "truncate",
            "base64_encode",
            "base64_decode",
            "hex_encode",
            "hex_decode",
            "url_encode",
            "url_decode",
        ]
        .into_iter()
        .collect();
        let actual: HashSet<&str> = ns.iter().copied().collect();
        assert_eq!(actual, expected, "builtin name set mismatch");
    }

    #[test]
    fn contract_category_per_name() {
        let cat = |n: &str| {
            docs()
                .iter()
                .find(|d| d.name == n)
                .map(|d| d.category)
                .unwrap_or("")
        };
        for n in [
            "split_whitespace",
            "split_once",
            "trim_start",
            "trim_end",
            "pad_left",
            "pad_right",
            "count",
            "find_last",
            "is_digit",
            "is_alpha",
            "is_alnum",
            "is_space",
            "is_upper",
            "is_lower",
            "capitalize",
            "truncate",
        ] {
            assert_eq!(cat(n), "string", "category of {}", n);
        }
        for n in [
            "base64_encode",
            "base64_decode",
            "hex_encode",
            "hex_decode",
            "url_encode",
            "url_decode",
        ] {
            assert_eq!(cat(n), "encoding", "category of {}", n);
        }
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(22, vec![]).unwrap_err(), "unknown builtin id 22");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");

        // Every builtin reports its own name on wrong arity (zero args).
        for &n in names() {
            let e = err(n, vec![]);
            assert!(
                e.starts_with(n),
                "zero-arg error for '{}' should start with its name, got: {}",
                n,
                e
            );
            assert!(
                e.contains(" expects "),
                "error for '{}' lacks 'expects': {}",
                n,
                e
            );
            assert!(
                !e.contains("unknown builtin id"),
                "dispatch arm missing for '{}': {}",
                n,
                e
            );
        }

        // Every builtin also rejects too many arguments.
        for &n in names() {
            let e = err(n, vec![s("x"), s("y"), s("z"), s("w")]);
            assert!(
                e.starts_with(n) && e.contains(" expects "),
                "excess-arg error for '{}': {}",
                n,
                e
            );
        }
    }

    // ----- string -----------------------------------------------------------

    #[test]
    fn split_whitespace_builtin() {
        assert_eq!(
            strs(&ok("split_whitespace", vec![s("  hello   world\t! ")])),
            vec!["hello", "world", "!"]
        );
        assert_eq!(strs(&ok("split_whitespace", vec![s("")])), Vec::<String>::new());
        assert_eq!(
            strs(&ok("split_whitespace", vec![s("   \t\r\n")])),
            Vec::<String>::new()
        );
        assert_eq!(strs(&ok("split_whitespace", vec![s("one")])), vec!["one"]);
        assert_eq!(
            strs(&ok("split_whitespace", vec![s("héllo\u{00A0}wörld 😀")])),
            vec!["héllo", "wörld", "😀"]
        );
        assert_eq!(
            strs(&ok("split_whitespace", vec![s("a\nb\rc")])),
            vec!["a", "b", "c"]
        );
        assert_eq!(
            err("split_whitespace", vec![i(1)]),
            "split_whitespace expects a string, got int"
        );
        assert_eq!(
            err("split_whitespace", vec![]),
            "split_whitespace expects 1 argument(s)"
        );
        assert_eq!(
            err("split_whitespace", vec![s("a"), s("b")]),
            "split_whitespace expects 1 argument(s)"
        );
    }

    #[test]
    fn split_once_builtin() {
        assert_eq!(
            strs(&ok("split_once", vec![s("a,b,c"), s(",")])),
            vec!["a", "b,c"]
        );
        assert_eq!(
            strs(&ok("split_once", vec![s("key=value=more"), s("=")])),
            vec!["key", "value=more"]
        );
        assert_eq!(
            strs(&ok("split_once", vec![s("abc"), s("abc")])),
            vec!["", ""]
        );
        assert_eq!(
            strs(&ok("split_once", vec![s("a::b"), s("::")])),
            vec!["a", "b"]
        );
        assert_eq!(
            strs(&ok("split_once", vec![s("héllo-wörld"), s("-")])),
            vec!["héllo", "wörld"]
        );
        assert!(ok("split_once", vec![s("abc"), s(",")]).is_nil());
        assert!(ok("split_once", vec![s(""), s(",")]).is_nil());
        assert_eq!(
            err("split_once", vec![s("abc"), s("")]),
            "split_once expects a non-empty separator"
        );
        assert_eq!(
            err("split_once", vec![s("abc"), i(1)]),
            "split_once expects a string, got int"
        );
        assert_eq!(
            err("split_once", vec![i(1), s(",")]),
            "split_once expects a string, got int"
        );
        assert_eq!(
            err("split_once", vec![s("abc")]),
            "split_once expects 2 argument(s)"
        );
    }

    #[test]
    fn trim_start_end_builtins() {
        assert_eq!(text(&ok("trim_start", vec![s("  hi  ")])), "hi  ");
        assert_eq!(text(&ok("trim_end", vec![s("  hi  ")])), "  hi");
        assert_eq!(text(&ok("trim_start", vec![s("\t\r\n hi \t")])), "hi \t");
        assert_eq!(text(&ok("trim_end", vec![s("\t hi \r\n")])), "\t hi");
        assert_eq!(text(&ok("trim_start", vec![s("   ")])), "");
        assert_eq!(text(&ok("trim_end", vec![s("   ")])), "");
        assert_eq!(text(&ok("trim_start", vec![s("")])), "");
        assert_eq!(text(&ok("trim_end", vec![s("")])), "");
        assert_eq!(text(&ok("trim_start", vec![s("nospace")])), "nospace");
        assert_eq!(text(&ok("trim_end", vec![s("nospace")])), "nospace");
        // Unicode whitespace: NBSP U+00A0 at the start, ideographic space U+3000 at the end.
        assert_eq!(
            text(&ok("trim_start", vec![s("\u{00A0}hi\u{00A0}")])),
            "hi\u{00A0}"
        );
        assert_eq!(
            text(&ok("trim_end", vec![s("\u{3000}hi\u{3000}")])),
            "\u{3000}hi"
        );
        assert_eq!(
            err("trim_start", vec![Value::Nil]),
            "trim_start expects a string, got nil"
        );
        assert_eq!(
            err("trim_end", vec![i(1)]),
            "trim_end expects a string, got int"
        );
        assert_eq!(err("trim_start", vec![]), "trim_start expects 1 argument(s)");
        assert_eq!(
            err("trim_end", vec![s("a"), s("b")]),
            "trim_end expects 1 argument(s)"
        );
    }

    #[test]
    fn pad_left_builtin() {
        assert_eq!(text(&ok("pad_left", vec![s("hi"), i(5)])), "   hi");
        assert_eq!(text(&ok("pad_left", vec![s("hi"), i(5), s("ab")])), "abahi");
        assert_eq!(
            text(&ok("pad_left", vec![s("hi"), i(7), s("ab")])),
            "ababahi"
        );
        assert_eq!(
            text(&ok("pad_left", vec![s("hi"), i(5), s("😀")])),
            "😀😀😀hi"
        );
        assert_eq!(text(&ok("pad_left", vec![s("hello"), i(5)])), "hello");
        assert_eq!(text(&ok("pad_left", vec![s("hello"), i(3)])), "hello");
        assert_eq!(text(&ok("pad_left", vec![s("hello"), i(-2)])), "hello");
        assert_eq!(text(&ok("pad_left", vec![s(""), i(3)])), "   ");
        assert_eq!(text(&ok("pad_left", vec![s(""), i(0)])), "");
        assert_eq!(
            text(&ok("pad_left", vec![s("é"), i(3), s("é")])),
            "ééé"
        );
        assert_eq!(
            text(&ok("pad_left", vec![s("héllo"), i(6), s("x")])),
            "xhéllo"
        );
        assert_eq!(
            err("pad_left", vec![s("hi"), i(5), s("")]),
            "pad_left expects a non-empty pad string"
        );
        assert_eq!(
            err("pad_left", vec![s("hi"), s("5")]),
            "pad_left expects an int, got string"
        );
        assert_eq!(
            err("pad_left", vec![i(1), i(5)]),
            "pad_left expects a string, got int"
        );
        assert_eq!(
            err("pad_left", vec![s("hi")]),
            "pad_left expects 2 or 3 argument(s)"
        );
        assert_eq!(
            err("pad_left", vec![s("hi"), i(5), s("x"), s("y")]),
            "pad_left expects 2 or 3 argument(s)"
        );
    }

    #[test]
    fn pad_right_builtin() {
        assert_eq!(text(&ok("pad_right", vec![s("hi"), i(5)])), "hi   ");
        assert_eq!(text(&ok("pad_right", vec![s("hi"), i(5), s("ab")])), "hiaba");
        assert_eq!(
            text(&ok("pad_right", vec![s("hi"), i(7), s("ab")])),
            "hiababa"
        );
        assert_eq!(
            text(&ok("pad_right", vec![s("hi"), i(5), s("😀")])),
            "hi😀😀😀"
        );
        assert_eq!(text(&ok("pad_right", vec![s("hello"), i(5)])), "hello");
        assert_eq!(text(&ok("pad_right", vec![s("hello"), i(2)])), "hello");
        assert_eq!(text(&ok("pad_right", vec![s("hello"), i(-1)])), "hello");
        assert_eq!(text(&ok("pad_right", vec![s(""), i(3)])), "   ");
        assert_eq!(text(&ok("pad_right", vec![s(""), i(0)])), "");
        assert_eq!(
            text(&ok("pad_right", vec![s("héllo"), i(6), s("x")])),
            "héllox"
        );
        assert_eq!(
            text(&ok("pad_right", vec![s("ab"), i(7), s("xyz")])),
            "abxyzxy"
        );
        assert_eq!(
            err("pad_right", vec![s("hi"), i(5), s("")]),
            "pad_right expects a non-empty pad string"
        );
        assert_eq!(
            err("pad_right", vec![s("hi"), Value::Float(5.0)]),
            "pad_right expects an int, got float"
        );
        assert_eq!(
            err("pad_right", vec![Value::Bool(true), i(5)]),
            "pad_right expects a string, got bool"
        );
        assert_eq!(
            err("pad_right", vec![s("hi")]),
            "pad_right expects 2 or 3 argument(s)"
        );
        assert_eq!(
            err("pad_right", vec![s("hi"), i(5), i(1)]),
            "pad_right expects a string, got int"
        );
    }

    #[test]
    fn count_builtin() {
        assert_eq!(int(&ok("count", vec![s("banana"), s("na")])), 2);
        // non-overlapping: overlapping "ana" occurrences would be 2
        assert_eq!(int(&ok("count", vec![s("banana"), s("ana")])), 1);
        assert_eq!(int(&ok("count", vec![s("aaaa"), s("aa")])), 2);
        assert_eq!(int(&ok("count", vec![s("aaa"), s("aa")])), 1);
        assert_eq!(int(&ok("count", vec![s("abababa"), s("aba")])), 2);
        assert_eq!(int(&ok("count", vec![s("hello"), s("z")])), 0);
        assert_eq!(int(&ok("count", vec![s(""), s("a")])), 0);
        assert_eq!(int(&ok("count", vec![s("héllohéllo"), s("é")])), 2);
        assert_eq!(int(&ok("count", vec![s("😀a😀a"), s("😀a")])), 2);
        assert_eq!(
            err("count", vec![s("abc"), s("")]),
            "count expects a non-empty needle"
        );
        assert_eq!(
            err("count", vec![s("abc"), i(1)]),
            "count expects a string, got int"
        );
        assert_eq!(
            err("count", vec![i(1), s("a")]),
            "count expects a string, got int"
        );
        assert_eq!(err("count", vec![s("abc")]), "count expects 2 argument(s)");
    }

    #[test]
    fn find_last_builtin() {
        assert_eq!(int(&ok("find_last", vec![s("hello"), s("l")])), 3);
        assert_eq!(int(&ok("find_last", vec![s("hello"), s("lo")])), 3);
        assert_eq!(int(&ok("find_last", vec![s("hello"), s("z")])), -1);
        assert_eq!(int(&ok("find_last", vec![s("banana"), s("an")])), 3);
        assert_eq!(int(&ok("find_last", vec![s("héllo"), s("l")])), 3);
        assert_eq!(int(&ok("find_last", vec![s("😀x😀"), s("😀")])), 2);
        assert_eq!(int(&ok("find_last", vec![s("😀x😀y"), s("x")])), 1);
        assert_eq!(int(&ok("find_last", vec![s("abc"), s("")])), 3);
        assert_eq!(int(&ok("find_last", vec![s(""), s("")])), 0);
        assert_eq!(int(&ok("find_last", vec![s(""), s("a")])), -1);
        assert_eq!(
            err("find_last", vec![s("abc"), i(1)]),
            "find_last expects a string, got int"
        );
        assert_eq!(
            err("find_last", vec![i(1), s("a")]),
            "find_last expects a string, got int"
        );
        assert_eq!(
            err("find_last", vec![s("abc")]),
            "find_last expects 2 argument(s)"
        );
    }

    #[test]
    fn char_class_predicates() {
        let check = |name: &str, cases: &[(&str, bool)]| {
            for (input, want) in cases {
                let got = boolean(&ok(name, vec![s(input)]));
                assert_eq!(got, *want, "{} on {:?}", name, input);
            }
            assert_eq!(
                err(name, vec![i(1)]),
                format!("{} expects a string, got int", name)
            );
            assert_eq!(
                err(name, vec![]),
                format!("{} expects 1 argument(s)", name)
            );
        };

        check(
            "is_digit",
            &[
                ("123", true),
                ("0", true),
                ("١٢٣", true),
                ("²", true),
                ("", false),
                ("12a", false),
                ("1.5", false),
                ("-1", false),
                (" 1", false),
                ("😀", false),
            ],
        );
        check(
            "is_alpha",
            &[
                ("abc", true),
                ("ABC", true),
                ("é", true),
                ("你好", true),
                ("abc1", false),
                ("", false),
                ("a b", false),
                ("a_b", false),
                ("😀", false),
            ],
        );
        check(
            "is_alnum",
            &[
                ("abc123", true),
                ("é١", true),
                ("", false),
                ("a_b", false),
                ("a b", false),
                ("😀", false),
            ],
        );
        check(
            "is_space",
            &[
                (" \t\r\n", true),
                ("\u{00A0}", true),
                ("\u{3000}", true),
                ("", false),
                (" a ", false),
                ("a", false),
                ("\u{200B}", false),
            ],
        );
        check(
            "is_upper",
            &[
                ("HELLO", true),
                ("HÉLLO", true),
                ("É", true),
                ("ẞ", true),
                ("Hello", false),
                ("hello", false),
                ("HELLO1", false),
                ("HELLO ", false),
                ("", false),
                ("123", false),
            ],
        );
        check(
            "is_lower",
            &[
                ("hello", true),
                ("héllo", true),
                ("ß", true),
                ("Hello", false),
                ("HELLO", false),
                ("hello1", false),
                ("", false),
                ("123", false),
            ],
        );
    }

    #[test]
    fn capitalize_builtin() {
        assert_eq!(text(&ok("capitalize", vec![s("hello")])), "Hello");
        // the rest of the string is left unchanged
        assert_eq!(
            text(&ok("capitalize", vec![s("hELLO wORLD")])),
            "HELLO wORLD"
        );
        assert_eq!(text(&ok("capitalize", vec![s("")])), "");
        assert_eq!(text(&ok("capitalize", vec![s("éclair")])), "Éclair");
        assert_eq!(text(&ok("capitalize", vec![s("ÉCLAIR")])), "ÉCLAIR");
        assert_eq!(text(&ok("capitalize", vec![s("1abc")])), "1abc");
        // full Unicode uppercase mapping
        assert_eq!(text(&ok("capitalize", vec![s("ßeta")])), "SSeta");
        assert_eq!(text(&ok("capitalize", vec![s("😀 hi")])), "😀 hi");
        assert_eq!(
            err("capitalize", vec![i(1)]),
            "capitalize expects a string, got int"
        );
        assert_eq!(
            err("capitalize", vec![]),
            "capitalize expects 1 argument(s)"
        );
    }

    #[test]
    fn truncate_builtin() {
        assert_eq!(
            text(&ok("truncate", vec![s("hello world"), i(5)])),
            "hello..."
        );
        assert_eq!(text(&ok("truncate", vec![s("hello"), i(5)])), "hello");
        assert_eq!(text(&ok("truncate", vec![s("hello"), i(10)])), "hello");
        assert_eq!(text(&ok("truncate", vec![s("hello"), i(0)])), "...");
        assert_eq!(text(&ok("truncate", vec![s(""), i(0)])), "");
        assert_eq!(
            text(&ok("truncate", vec![s("héllo😀world"), i(6)])),
            "héllo😀..."
        );
        assert_eq!(
            text(&ok("truncate", vec![s("héllo😀world"), i(11)])),
            "héllo😀world"
        );
        assert_eq!(
            text(&ok("truncate", vec![s("abc"), i(i64::MAX)])),
            "abc"
        );
        assert_eq!(
            err("truncate", vec![s("abc"), i(-1)]),
            "truncate expects a non-negative max length, got -1"
        );
        assert_eq!(
            err("truncate", vec![s("abc"), s("2")]),
            "truncate expects an int, got string"
        );
        assert_eq!(
            err("truncate", vec![i(1), i(2)]),
            "truncate expects a string, got int"
        );
        assert_eq!(
            err("truncate", vec![s("abc")]),
            "truncate expects 2 argument(s)"
        );
    }

    // ----- encoding ---------------------------------------------------------

    #[test]
    fn base64_encode_builtin() {
        assert_eq!(text(&ok("base64_encode", vec![s("abc")])), "YWJj");
        assert_eq!(text(&ok("base64_encode", vec![s("")])), "");
        assert_eq!(text(&ok("base64_encode", vec![s("a")])), "YQ==");
        assert_eq!(text(&ok("base64_encode", vec![s("ab")])), "YWI=");
        assert_eq!(text(&ok("base64_encode", vec![s("Man")])), "TWFu");
        assert_eq!(text(&ok("base64_encode", vec![s("Ma")])), "TWE=");
        assert_eq!(text(&ok("base64_encode", vec![s("M")])), "TQ==");
        assert_eq!(
            text(&ok("base64_encode", vec![s("hello world")])),
            "aGVsbG8gd29ybGQ="
        );
        assert_eq!(
            text(&ok("base64_encode", vec![s("The quick brown fox jumps over the lazy dog.")])),
            "VGhlIHF1aWNrIGJyb3duIGZveCBqdW1wcyBvdmVyIHRoZSBsYXp5IGRvZy4="
        );
        assert_eq!(
            text(&ok("base64_encode", vec![s("héllo")])),
            "aMOpbGxv"
        );
        assert_eq!(
            text(&ok("base64_encode", vec![s("😀")])),
            "8J+YgA=="
        );
        assert_eq!(
            err("base64_encode", vec![i(1)]),
            "base64_encode expects a string, got int"
        );
        assert_eq!(
            err("base64_encode", vec![]),
            "base64_encode expects 1 argument(s)"
        );
    }

    #[test]
    fn base64_decode_builtin() {
        assert_eq!(text(&ok("base64_decode", vec![s("YWJj")])), "abc");
        assert_eq!(text(&ok("base64_decode", vec![s("")])), "");
        assert_eq!(text(&ok("base64_decode", vec![s("YQ==")])), "a");
        assert_eq!(text(&ok("base64_decode", vec![s("YWI=")])), "ab");
        assert_eq!(text(&ok("base64_decode", vec![s("TWFu")])), "Man");
        assert_eq!(
            text(&ok("base64_decode", vec![s("aGVsbG8gd29ybGQ=")])),
            "hello world"
        );
        assert_eq!(
            text(&ok(
                "base64_decode",
                vec![s("VGhlIHF1aWNrIGJyb3duIGZveCBqdW1wcyBvdmVyIHRoZSBsYXp5IGRvZy4=")]
            )),
            "The quick brown fox jumps over the lazy dog."
        );
        assert_eq!(text(&ok("base64_decode", vec![s("aMOpbGxv")])), "héllo");
        assert_eq!(text(&ok("base64_decode", vec![s("8J+YgA==")])), "😀");
        assert_eq!(text(&ok("base64_decode", vec![s("AA==")])), "\0");

        // errors
        assert_eq!(
            err("base64_decode", vec![s("abc")]),
            "base64_decode: invalid base64 (length must be a multiple of 4)"
        );
        assert_eq!(
            err("base64_decode", vec![s("YWJj\n")]),
            "base64_decode: invalid base64 (length must be a multiple of 4)"
        );
        assert_eq!(
            err("base64_decode", vec![s("!!!!")]),
            "base64_decode: invalid base64 (invalid character)"
        );
        assert_eq!(
            err("base64_decode", vec![s("YWJ!")]),
            "base64_decode: invalid base64 (invalid character)"
        );
        assert_eq!(
            err("base64_decode", vec![s("====")]),
            "base64_decode: invalid base64 (invalid padding)"
        );
        assert_eq!(
            err("base64_decode", vec![s("A===")]),
            "base64_decode: invalid base64 (invalid padding)"
        );
        assert_eq!(
            err("base64_decode", vec![s("AA=A")]),
            "base64_decode: invalid base64 (invalid padding)"
        );
        assert_eq!(
            err("base64_decode", vec![s("AA==AAAA")]),
            "base64_decode: invalid base64 (invalid padding)"
        );
        assert_eq!(
            err("base64_decode", vec![s("/w==")]),
            "base64_decode: decoded bytes are not valid UTF-8"
        );
        assert_eq!(
            err("base64_decode", vec![i(1)]),
            "base64_decode expects a string, got int"
        );
        assert_eq!(
            err("base64_decode", vec![]),
            "base64_decode expects 1 argument(s)"
        );
    }

    #[test]
    fn hex_encode_builtin() {
        assert_eq!(text(&ok("hex_encode", vec![s("AB")])), "4142");
        assert_eq!(text(&ok("hex_encode", vec![s("")])), "");
        assert_eq!(text(&ok("hex_encode", vec![s("abc")])), "616263");
        assert_eq!(
            text(&ok("hex_encode", vec![s("héllo")])),
            "68c3a96c6c6f"
        );
        assert_eq!(text(&ok("hex_encode", vec![s("😀")])), "f09f9880");
        assert_eq!(text(&ok("hex_encode", vec![s("\0")])), "00");
        assert_eq!(
            err("hex_encode", vec![i(1)]),
            "hex_encode expects a string, got int"
        );
        assert_eq!(
            err("hex_encode", vec![]),
            "hex_encode expects 1 argument(s)"
        );
    }

    #[test]
    fn hex_decode_builtin() {
        assert_eq!(text(&ok("hex_decode", vec![s("4142")])), "AB");
        assert_eq!(text(&ok("hex_decode", vec![s("")])), "");
        assert_eq!(text(&ok("hex_decode", vec![s("616263")])), "abc");
        assert_eq!(
            text(&ok("hex_decode", vec![s("68c3a96c6c6f")])),
            "héllo"
        );
        assert_eq!(
            text(&ok("hex_decode", vec![s("68C3A96C6C6F")])),
            "héllo"
        );
        assert_eq!(text(&ok("hex_decode", vec![s("f09f9880")])), "😀");
        assert_eq!(text(&ok("hex_decode", vec![s("00")])), "\0");

        // errors
        assert_eq!(
            err("hex_decode", vec![s("4")]),
            "hex_decode: invalid hex (odd length)"
        );
        assert_eq!(
            err("hex_decode", vec![s("414")]),
            "hex_decode: invalid hex (odd length)"
        );
        assert_eq!(
            err("hex_decode", vec![s("0g")]),
            "hex_decode: invalid hex (invalid digit)"
        );
        assert_eq!(
            err("hex_decode", vec![s("zz")]),
            "hex_decode: invalid hex (invalid digit)"
        );
        assert_eq!(
            err("hex_decode", vec![s("4g")]),
            "hex_decode: invalid hex (invalid digit)"
        );
        assert_eq!(
            err("hex_decode", vec![s("ff")]),
            "hex_decode: decoded bytes are not valid UTF-8"
        );
        assert_eq!(
            err("hex_decode", vec![s("c3")]),
            "hex_decode: decoded bytes are not valid UTF-8"
        );
        assert_eq!(
            err("hex_decode", vec![i(1)]),
            "hex_decode expects a string, got int"
        );
        assert_eq!(
            err("hex_decode", vec![]),
            "hex_decode expects 1 argument(s)"
        );
    }

    #[test]
    fn url_encode_builtin() {
        assert_eq!(text(&ok("url_encode", vec![s("hello")])), "hello");
        assert_eq!(
            text(&ok("url_encode", vec![s("AZaz09-_.~")])),
            "AZaz09-_.~"
        );
        assert_eq!(text(&ok("url_encode", vec![s("a b")])), "a%20b");
        assert_eq!(text(&ok("url_encode", vec![s("a+b")])), "a%2Bb");
        assert_eq!(text(&ok("url_encode", vec![s("é")])), "%C3%A9");
        assert_eq!(
            text(&ok("url_encode", vec![s("😀")])),
            "%F0%9F%98%80"
        );
        assert_eq!(
            text(&ok("url_encode", vec![s("/?&=#%")])),
            "%2F%3F%26%3D%23%25"
        );
        assert_eq!(text(&ok("url_encode", vec![s("")])), "");
        assert_eq!(
            text(&ok("url_encode", vec![s("a/b?c=d&e")])),
            "a%2Fb%3Fc%3Dd%26e"
        );
        assert_eq!(
            err("url_encode", vec![i(1)]),
            "url_encode expects a string, got int"
        );
        assert_eq!(
            err("url_encode", vec![]),
            "url_encode expects 1 argument(s)"
        );
    }

    #[test]
    fn url_decode_builtin() {
        assert_eq!(text(&ok("url_decode", vec![s("hello")])), "hello");
        assert_eq!(text(&ok("url_decode", vec![s("a%20b")])), "a b");
        // '+' is a literal plus, not a space
        assert_eq!(text(&ok("url_decode", vec![s("a+b")])), "a+b");
        assert_eq!(text(&ok("url_decode", vec![s("%C3%A9")])), "é");
        // lowercase hex digits are accepted
        assert_eq!(text(&ok("url_decode", vec![s("%c3%a9")])), "é");
        assert_eq!(
            text(&ok("url_decode", vec![s("%F0%9F%98%80")])),
            "😀"
        );
        assert_eq!(
            text(&ok("url_decode", vec![s("a%2Fb%3Fc%3Dd%26e")])),
            "a/b?c=d&e"
        );
        assert_eq!(
            text(&ok("url_decode", vec![s("%41%42%43")])),
            "ABC"
        );
        assert_eq!(text(&ok("url_decode", vec![s("%00")])), "\0");
        assert_eq!(text(&ok("url_decode", vec![s("")])), "");
        // raw UTF-8 passes through untouched
        assert_eq!(text(&ok("url_decode", vec![s("é")])), "é");

        // errors
        assert_eq!(
            err("url_decode", vec![s("%")]),
            "url_decode: invalid percent-encoding"
        );
        assert_eq!(
            err("url_decode", vec![s("%2")]),
            "url_decode: invalid percent-encoding"
        );
        assert_eq!(
            err("url_decode", vec![s("%ZZ")]),
            "url_decode: invalid percent-encoding"
        );
        assert_eq!(
            err("url_decode", vec![s("abc%4")]),
            "url_decode: invalid percent-encoding"
        );
        assert_eq!(
            err("url_decode", vec![s("%FF")]),
            "url_decode: decoded bytes are not valid UTF-8"
        );
        assert_eq!(
            err("url_decode", vec![s("%C3")]),
            "url_decode: decoded bytes are not valid UTF-8"
        );
        assert_eq!(
            err("url_decode", vec![i(1)]),
            "url_decode expects a string, got int"
        );
        assert_eq!(
            err("url_decode", vec![]),
            "url_decode expects 1 argument(s)"
        );
    }

    #[test]
    fn encoding_roundtrips() {
        let samples = [
            "",
            "abc",
            "hello world",
            "héllo wörld",
            "😀🚀✨",
            "a b+c/d?e=f&g%h#i",
            "ños 日本語 Ελληνικά",
            "line1\nline2\t!",
            "~-_.AZaz09",
            "{\"json\": [1, true, null]}",
            "\0binary-ish",
        ];
        for x in samples {
            let enc_b64 = text(&ok("base64_encode", vec![s(x)]));
            assert_eq!(
                text(&ok("base64_decode", vec![s(&enc_b64)])),
                x,
                "base64 roundtrip failed for {:?} (encoded {:?})",
                x,
                enc_b64
            );
            let enc_hex = text(&ok("hex_encode", vec![s(x)]));
            assert_eq!(
                text(&ok("hex_decode", vec![s(&enc_hex)])),
                x,
                "hex roundtrip failed for {:?} (encoded {:?})",
                x,
                enc_hex
            );
            let enc_url = text(&ok("url_encode", vec![s(x)]));
            assert_eq!(
                text(&ok("url_decode", vec![s(&enc_url)])),
                x,
                "url roundtrip failed for {:?} (encoded {:?})",
                x,
                enc_url
            );
        }
    }
}
