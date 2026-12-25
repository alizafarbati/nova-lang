//! Nova stdlib extension (v0.7, wave 11) — text + miscellaneous builtins.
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
//! * `csv_parse` is an RFC 4180 parser: records end at CRLF, LF or a lone CR,
//!   the terminator of the final record does not create an extra row, quoted
//!   fields may contain commas, newlines and doubled quotes (`""` is a literal
//!   `"`), and a quote is only legal as the first character of a field or as
//!   part of a quoted field. Empty input parses to `[]`; a blank line parses
//!   to a row with one empty field. Errors are `csv_parse: <reason>`, with a
//!   0-based byte offset where one is meaningful.
//! * `csv_format` is the inverse for well-formed rows: fields are joined with
//!   `,` and rows with `\n` (no trailing newline). String fields are used
//!   verbatim, int/float/bool use their `display()` form, nil becomes an empty
//!   field, and anything else is an error. A field is quoted (embedded quotes
//!   doubled) when it contains a comma, a quote, CR or LF. Note that a row
//!   with zero fields formats as an empty line, which re-parses as one empty
//!   field.
//! * `uuid4` is a version-4 UUID built from wall-clock nanoseconds, the
//!   process id, a per-process counter and `std` RandomState hashing expanded
//!   through splitmix64. It is unique in practice but NOT a cryptographic
//!   generator.
//! * `format_float` accepts 0..=100 decimal places; ints are formatted
//!   exactly (no f64 rounding) and non-finite floats are errors.
//! * `parse_float` is strict: surrounding whitespace is ignored, then the
//!   whole remainder must be a decimal number (optional sign, digits with at
//!   most one `.`, optional `e`/`E` exponent). `inf`, `nan`, hex, underscores
//!   and trailing junk are rejected; overflow to infinity is an error. The
//!   result is always a float, even for `"2"`.
//! * `hex_dump` renders the classic 16-byte rows:
//!   `00000000  48 65 6c 6c 6f 20 77 6f  72 6c 64 21 0a           |Hello world!.|`
//!   (8-digit lowercase offset, two spaces, lowercase hex bytes with a double
//!   gap after the eighth, padding for short rows so the `|ASCII|` column
//!   always starts at column 59, printable ASCII kept and everything else
//!   rendered as `.`). Rows are joined with `\n`; empty input gives `""`.
//!   Input may be a string (its UTF-8 bytes) or an array of ints 0..=255.
//! * `levenshtein` counts Unicode scalar values, not bytes, and uses
//!   O(min(len)) memory.
//! * `slugify` keeps Unicode letters/digits (lowercased), turns every run of
//!   other characters into a single `-` and trims leading/trailing `-`. There
//!   is no transliteration: `café` stays `café`.
//! * `truncate_words` splits on Unicode whitespace and rejoins with single
//!   spaces; when words are dropped an ASCII `...` is appended.
//! * `percent` prints `(part / whole) * 100` with up to 2 decimals, trailing
//!   zeros trimmed and a `%` suffix; a zero whole is an error.
//!
//! This module uses only the `Value` accessor/constructor API (accessors +
//! public constructors); it never pattern-matches on `Value` variants.

use std::cell::RefCell;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "csv_parse",
    "csv_format",
    "uuid4",
    "format_float",
    "parse_float",
    "hex_dump",
    "levenshtein",
    "slugify",
    "truncate_words",
    "percent",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "csv_parse", signature: "csv_parse(s) -> array", description: "Parse RFC 4180 CSV text s into an array of rows (arrays of string fields): quoted fields may contain commas, newlines and doubled quotes (\"\"); records end at CRLF, LF or CR; the final record terminator does not create an extra row; blank lines become rows with one empty field; errors read \"csv_parse: <reason>\" (with a byte offset when available).", category: "text" },
    BuiltinDoc { name: "csv_format", signature: "csv_format(rows) -> string", description: "Format an array of rows (arrays of fields) as CSV text joined with \\n (no trailing newline): string fields are verbatim, int/float/bool use their display form and nil becomes an empty field; a field is quoted (embedded quotes doubled) when it contains a comma, quote, CR or LF.", category: "text" },
    BuiltinDoc { name: "uuid4", signature: "uuid4() -> string", description: "Random RFC 4122 version-4 UUID in lowercase 8-4-4-4-12 form, built from wall-clock nanoseconds, the process id, a per-process counter and std RandomState hashing expanded with splitmix64; unique in practice but not a cryptographic generator.", category: "misc" },
    BuiltinDoc { name: "format_float", signature: "format_float(x, digits) -> string", description: "Format number x with exactly digits decimal places (0-100): ints are exact (zeros appended), finite floats use fixed-point rounding; non-finite floats and digits outside 0-100 are errors.", category: "text" },
    BuiltinDoc { name: "parse_float", signature: "parse_float(s) -> float", description: "Strictly parse a decimal number from s (surrounding whitespace ignored): optional sign, digits with at most one '.', optional e/E exponent; rejects inf/nan/hex/underscores/trailing junk; overflow to infinity is an error; always returns a float even for \"2\".", category: "text" },
    BuiltinDoc { name: "hex_dump", signature: "hex_dump(data) -> string", description: "Classic 16-byte-per-row hex dump of a string's UTF-8 bytes or of an array of byte ints (0-255): 8-digit lowercase offset, two spaces, lowercase hex bytes with a double gap after the eighth, padding for short rows, then the |ASCII| column (printable ASCII kept, everything else '.'); rows joined with \\n, empty input gives \"\".", category: "text" },
    BuiltinDoc { name: "levenshtein", signature: "levenshtein(a, b) -> int", description: "Edit distance (insert/delete/substitute, each cost 1) between strings a and b, counted over Unicode scalar values with O(min(len)) memory.", category: "text" },
    BuiltinDoc { name: "slugify", signature: "slugify(s) -> string", description: "URL-style slug: Unicode letters and digits are kept lowercased, every run of other characters becomes a single '-' and leading/trailing '-' are dropped; there is no transliteration, so non-ASCII letters are preserved (café -> café).", category: "text" },
    BuiltinDoc { name: "truncate_words", signature: "truncate_words(s, n) -> string", description: "First n words of s (n >= 0), split on whitespace and rejoined with single spaces; when words are dropped an ASCII '...' is appended, so n = 0 on non-empty input gives \"...\".", category: "text" },
    BuiltinDoc { name: "percent", signature: "percent(part, whole) -> string", description: "part as a percentage of whole: (part / whole) * 100 with up to 2 decimals and trailing zeros trimmed, suffixed with '%' (e.g. \"12.5%\"); whole must be non-zero and the result finite.", category: "text" },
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
        "csv_parse" => b_csv_parse(&args),
        "csv_format" => b_csv_format(&args),
        "uuid4" => b_uuid4(&args),
        "format_float" => b_format_float(&args),
        "parse_float" => b_parse_float(&args),
        "hex_dump" => b_hex_dump(&args),
        "levenshtein" => b_levenshtein(&args),
        "slugify" => b_slugify(&args),
        "truncate_words" => b_truncate_words(&args),
        "percent" => b_percent(&args),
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

fn need_str(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

fn need_int(name: &str, v: &Value) -> Result<i64, String> {
    v.as_int()
        .ok_or_else(|| format!("{} expects an int, got {}", name, v.type_name()))
}

fn need_num(name: &str, v: &Value) -> Result<f64, String> {
    v.as_num()
        .ok_or_else(|| format!("{} expects a number, got {}", name, v.type_name()))
}

// ---------------------------------------------------------------------------
// csv_parse / csv_format
// ---------------------------------------------------------------------------

/// RFC 4180 parser over Unicode scalar values (the delimiters are ASCII, so
/// byte offsets reported in errors are exact UTF-8 offsets).
fn csv_parse_text(s: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    if s.is_empty() {
        return Ok(rows);
    }
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut field_started = false;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if in_quotes {
            if c == '"' {
                if let Some(&(_, '"')) = chars.peek() {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                    match chars.peek() {
                        Some(&(j, c2)) if c2 != ',' && c2 != '\n' && c2 != '\r' => {
                            return Err(format!(
                                "csv_parse: unexpected character '{}' after closing quote at byte {}",
                                c2, j
                            ));
                        }
                        _ => {}
                    }
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                ',' => {
                    row.push(std::mem::take(&mut field));
                    field_started = false;
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    field_started = false;
                }
                '\r' => {
                    if let Some(&(_, '\n')) = chars.peek() {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    field_started = false;
                }
                '"' => {
                    if field_started {
                        return Err(format!("csv_parse: quote in unquoted field at byte {}", i));
                    }
                    in_quotes = true;
                    field_started = true;
                }
                _ => {
                    field.push(c);
                    field_started = true;
                }
            }
        }
    }
    if in_quotes {
        return Err("csv_parse: unterminated quoted field".to_string());
    }
    if field_started || !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

fn b_csv_parse(args: &[Value]) -> Result<Value, String> {
    arity("csv_parse", args, 1)?;
    let s = need_str("csv_parse", &args[0])?;
    let rows = csv_parse_text(&s)?;
    Ok(arr_val(
        rows.into_iter()
            .map(|r| arr_val(r.into_iter().map(str_val).collect()))
            .collect(),
    ))
}

/// Field -> raw cell text. Scalars are accepted, containers are not.
fn csv_cell(v: &Value) -> Result<String, String> {
    if v.is_nil() {
        return Ok(String::new());
    }
    if v.as_str().is_some() || v.as_int().is_some() || v.as_float().is_some() || v.as_bool().is_some() {
        return Ok(v.display());
    }
    Err(format!("cannot be formatted as a CSV field ({})", v.type_name()))
}

/// Quote a CSV field when it contains a delimiter, quote or line break.
fn csv_quote(field: &str) -> String {
    let needs = field
        .chars()
        .any(|c| c == ',' || c == '"' || c == '\r' || c == '\n');
    if needs {
        let mut out = String::with_capacity(field.len() + 2);
        out.push('"');
        for c in field.chars() {
            if c == '"' {
                out.push('"');
            }
            out.push(c);
        }
        out.push('"');
        out
    } else {
        field.to_string()
    }
}

fn b_csv_format(args: &[Value]) -> Result<Value, String> {
    arity("csv_format", args, 1)?;
    let rows = match args[0].as_array() {
        Some(a) => a.borrow().clone(),
        None => {
            return Err(format!(
                "csv_format: expects an array of arrays, got {}",
                args[0].type_name()
            ))
        }
    };
    let mut lines: Vec<String> = Vec::with_capacity(rows.len());
    for (ri, row) in rows.iter().enumerate() {
        let cells = match row.as_array() {
            Some(a) => a.borrow().clone(),
            None => {
                return Err(format!(
                    "csv_format: row {} expects an array, got {}",
                    ri,
                    row.type_name()
                ))
            }
        };
        let mut fields: Vec<String> = Vec::with_capacity(cells.len());
        for (ci, cell) in cells.iter().enumerate() {
            let raw = csv_cell(cell)
                .map_err(|why| format!("csv_format: row {} field {} {}", ri, ci, why))?;
            fields.push(csv_quote(&raw));
        }
        lines.push(fields.join(","));
    }
    Ok(str_val(lines.join("\n")))
}

// ---------------------------------------------------------------------------
// uuid4
// ---------------------------------------------------------------------------

static UUID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 16 random-ish bytes from time + pid + counter + std hash randomness,
/// expanded with splitmix64.
fn uuid4_bytes() -> [u8; 16] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x5eed_1234_5678_9abc);
    let pid = u64::from(std::process::id());
    let seq = UUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    nanos.hash(&mut hasher);
    pid.hash(&mut hasher);
    seq.hash(&mut hasher);
    let mut word = hasher.finish()
        ^ nanos.rotate_left(17)
        ^ (pid << 32)
        ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_mut(8) {
        word = word.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = word;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
    }
    bytes
}

fn uuid4_string() -> String {
    let mut bytes = uuid4_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 4122 variant
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if i == 4 || i == 6 || i == 8 || i == 10 {
            out.push('-');
        }
        out.push_str(&format!("{:02x}", b));
    }
    out
}

fn b_uuid4(args: &[Value]) -> Result<Value, String> {
    arity("uuid4", args, 0)?;
    Ok(str_val(uuid4_string()))
}

// ---------------------------------------------------------------------------
// format_float / parse_float
// ---------------------------------------------------------------------------

fn b_format_float(args: &[Value]) -> Result<Value, String> {
    arity("format_float", args, 2)?;
    let digits = need_int("format_float", &args[1])?;
    if !(0..=100).contains(&digits) {
        return Err("format_float: digits must be between 0 and 100".to_string());
    }
    let digits = digits as usize;
    if let Some(n) = args[0].as_int() {
        // Exact integer path: no f64 rounding for large i64 values.
        if digits == 0 {
            return Ok(str_val(n.to_string()));
        }
        return Ok(str_val(format!("{}.{}", n, "0".repeat(digits))));
    }
    let x = need_num("format_float", &args[0])?;
    if !x.is_finite() {
        return Err("format_float: x must be finite".to_string());
    }
    Ok(str_val(format!("{:.*}", digits, x)))
}

/// Strict decimal grammar: [+-]? ( digits ('.' digits?)? | '.' digits ) ( [eE] [+-]? digits )?
fn is_strict_decimal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut int_digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            frac_digits += 1;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let mut exp_digits = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            exp_digits += 1;
        }
        if exp_digits == 0 {
            return false;
        }
    }
    i == b.len()
}

fn b_parse_float(args: &[Value]) -> Result<Value, String> {
    arity("parse_float", args, 1)?;
    let s = need_str("parse_float", &args[0])?;
    let t = s.trim();
    if t.is_empty() {
        return Err("parse_float: empty string".to_string());
    }
    if !is_strict_decimal(t) {
        return Err(format!("parse_float: invalid number '{}'", t));
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(Value::Float(v)),
        Ok(_) => Err(format!("parse_float: number out of range: '{}'", t)),
        Err(_) => Err(format!("parse_float: invalid number '{}'", t)),
    }
}

// ---------------------------------------------------------------------------
// hex_dump
// ---------------------------------------------------------------------------

fn hex_dump_bytes(data: &[u8]) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(data.len() / 16 + 1);
    for (row, chunk) in data.chunks(16).enumerate() {
        let mut line = format!("{:08x}  ", row * 16);
        for i in 0..16 {
            match chunk.get(i) {
                Some(b) => line.push_str(&format!("{:02x} ", b)),
                None => line.push_str("   "),
            }
            if i == 7 {
                line.push(' ');
            }
        }
        line.push('|');
        for &b in chunk {
            line.push(if (0x20..=0x7e).contains(&b) {
                b as char
            } else {
                '.'
            });
        }
        line.push('|');
        lines.push(line);
    }
    lines.join("\n")
}

fn b_hex_dump(args: &[Value]) -> Result<Value, String> {
    arity("hex_dump", args, 1)?;
    let data: Vec<u8> = if let Some(s) = args[0].as_str() {
        s.as_bytes().to_vec()
    } else if let Some(arr) = args[0].as_array() {
        let items = arr.borrow().clone();
        let mut out = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            match item.as_int() {
                Some(n) if (0..=255).contains(&n) => out.push(n as u8),
                Some(n) => {
                    return Err(format!("hex_dump: byte at index {} is out of range: {}", i, n))
                }
                None => {
                    return Err(format!(
                        "hex_dump: byte at index {} expects an int, got {}",
                        i,
                        item.type_name()
                    ))
                }
            }
        }
        out
    } else {
        return Err(format!(
            "hex_dump: expects a string or an array of byte ints, got {}",
            args[0].type_name()
        ));
    };
    Ok(str_val(hex_dump_bytes(&data)))
}

// ---------------------------------------------------------------------------
// levenshtein
// ---------------------------------------------------------------------------

fn levenshtein_chars(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    // Symmetric distance: keep the row over the shorter side.
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut prev: Vec<usize> = (0..=short.len()).collect();
    let mut cur = vec![0usize; short.len() + 1];
    for (i, &lc) in long.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &sc) in short.iter().enumerate() {
            let cost = if lc == sc { 0 } else { 1 };
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[short.len()]
}

fn b_levenshtein(args: &[Value]) -> Result<Value, String> {
    arity("levenshtein", args, 2)?;
    let a = need_str("levenshtein", &args[0])?;
    let b = need_str("levenshtein", &args[1])?;
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    Ok(Value::Int(levenshtein_chars(&ac, &bc) as i64))
}

// ---------------------------------------------------------------------------
// slugify / truncate_words / percent
// ---------------------------------------------------------------------------

fn slugify_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_dash = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.extend(c.to_lowercase());
        } else {
            pending_dash = true;
        }
    }
    out
}

fn b_slugify(args: &[Value]) -> Result<Value, String> {
    arity("slugify", args, 1)?;
    let s = need_str("slugify", &args[0])?;
    Ok(str_val(slugify_text(&s)))
}

fn b_truncate_words(args: &[Value]) -> Result<Value, String> {
    arity("truncate_words", args, 2)?;
    let s = need_str("truncate_words", &args[0])?;
    let n = need_int("truncate_words", &args[1])?;
    if n < 0 {
        return Err("truncate_words: n must be a non-negative int".to_string());
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let n = n as usize;
    if n >= words.len() {
        Ok(str_val(words.join(" ")))
    } else {
        Ok(str_val(format!("{}...", words[..n].join(" "))))
    }
}

fn percent_text(part: f64, whole: f64) -> Result<String, String> {
    if whole == 0.0 {
        return Err("percent: whole must not be zero".to_string());
    }
    let v = part / whole * 100.0;
    if !v.is_finite() {
        return Err("percent: result is not a finite number".to_string());
    }
    let mut t = format!("{:.2}", v);
    if t.contains('.') {
        t = t.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if t == "-0" {
        t = "0".to_string();
    }
    Ok(format!("{}%", t))
}

fn b_percent(args: &[Value]) -> Result<Value, String> {
    arity("percent", args, 2)?;
    let part = need_num("percent", &args[0])?;
    let whole = need_num("percent", &args[1])?;
    Ok(str_val(percent_text(part, whole)?))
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
    fn f(x: f64) -> Value {
        Value::Float(x)
    }
    fn arr(xs: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(xs)))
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
    fn int_of(v: &Value) -> i64 {
        v.as_int().expect("expected int")
    }
    fn float_of(v: &Value) -> f64 {
        v.as_float().expect("expected float")
    }
    /// Rows of a csv_parse result as plain strings.
    fn table(v: &Value) -> Vec<Vec<String>> {
        let rows = v.as_array().expect("expected array").borrow().clone();
        rows.iter()
            .map(|row| {
                let cells = row.as_array().expect("expected row array").borrow().clone();
                cells.iter().map(text).collect()
            })
            .collect()
    }
    fn parse_rows(src: &str) -> Vec<Vec<String>> {
        table(&ok("csv_parse", vec![s(src)]))
    }
    fn format_rows(rows: Vec<Vec<Value>>) -> String {
        let v = arr(rows.into_iter().map(arr).collect());
        text(&ok("csv_format", vec![v]))
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned_unique_routed() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), 10, "this module registers exactly 10 builtins");
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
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
                matches!(d.category, "text" | "misc"),
                "bad category '{}' for {}",
                d.category,
                n
            );
        }
        // Every rel id is routed: an empty-arg call must fail on arity (or
        // succeed only for the zero-arg builtin), never on an unknown id.
        for idx in 0..ns.len() {
            match call(idx as u8, Vec::new()) {
                Ok(_) => assert_eq!(ns[idx], "uuid4", "only uuid4 takes zero arguments"),
                Err(e) => assert!(
                    !e.starts_with("unknown builtin id"),
                    "{} at rel {} is not routed: {}",
                    ns[idx],
                    idx,
                    e
                ),
            }
        }
        assert!(call(10, Vec::new()).unwrap_err().starts_with("unknown builtin id"));
        assert!(call(255, Vec::new()).unwrap_err().starts_with("unknown builtin id"));
    }

    // ----- csv_parse --------------------------------------------------------

    #[test]
    fn csv_parse_basic_rows() {
        assert_eq!(parse_rows("a,b,c"), vec![vec!["a", "b", "c"]]);
        assert_eq!(
            parse_rows("a,b\nc,d"),
            vec![vec!["a", "b"], vec!["c", "d"]]
        );
    }

    #[test]
    fn csv_parse_crlf_and_trailing_terminator() {
        assert_eq!(
            parse_rows("a,b\r\nc,d\r\n"),
            vec![vec!["a", "b"], vec!["c", "d"]]
        );
        // The terminator of the final record does not create an extra row.
        assert_eq!(parse_rows("a,b\n"), vec![vec!["a", "b"]]);
        assert_eq!(parse_rows("a\rb"), vec![vec!["a"], vec!["b"]]);
    }

    #[test]
    fn csv_parse_empty_and_empty_fields() {
        assert_eq!(parse_rows(""), Vec::<Vec<String>>::new());
        assert_eq!(parse_rows("a,,b"), vec![vec!["a", "", "b"]]);
        assert_eq!(parse_rows(","), vec![vec!["", ""]]);
        assert_eq!(parse_rows("a,"), vec![vec!["a", ""]]);
        // A blank line is a record with one empty field.
        assert_eq!(
            parse_rows("a\n\nb"),
            vec![vec!["a"], vec![""], vec!["b"]]
        );
    }

    #[test]
    fn csv_parse_quoted_fields() {
        assert_eq!(parse_rows("\"a,b\",c"), vec![vec!["a,b", "c"]]);
        assert_eq!(
            parse_rows("\"line1\nline2\",x"),
            vec![vec!["line1\nline2", "x"]]
        );
        assert_eq!(
            parse_rows("\"He said \"\"hi\"\"\",ok"),
            vec![vec!["He said \"hi\"", "ok"]]
        );
        assert_eq!(parse_rows("\"\""), vec![vec![""]]);
        assert_eq!(parse_rows("\"a\",\"b\""), vec![vec!["a", "b"]]);
        // CR inside quotes is kept literally.
        assert_eq!(parse_rows("\"a\r\nb\""), vec![vec!["a\r\nb"]]);
    }

    #[test]
    fn csv_parse_unicode_passthrough() {
        assert_eq!(parse_rows("héllo,世界"), vec![vec!["héllo", "世界"]]);
        assert_eq!(parse_rows("\"café, au lait\",x"), vec![vec!["café, au lait", "x"]]);
    }

    #[test]
    fn csv_parse_errors() {
        let e = err("csv_parse", vec![s("\"abc")]);
        assert!(e.starts_with("csv_parse: "), "{}", e);
        assert!(e.contains("unterminated"), "{}", e);
        let e = err("csv_parse", vec![s("\"a\"x")]);
        assert!(e.starts_with("csv_parse: "), "{}", e);
        assert!(e.contains("after closing quote"), "{}", e);
        let e = err("csv_parse", vec![s("a\"b")]);
        assert!(e.starts_with("csv_parse: "), "{}", e);
        assert!(e.contains("quote in unquoted field"), "{}", e);
        // Byte offset is exact even with multi-byte characters before the quote.
        let e = err("csv_parse", vec![s("é\"b")]);
        assert!(e.contains("at byte 2"), "{}", e);
        // Arity / type errors.
        assert!(err("csv_parse", vec![]).contains("expects 1 argument(s)"));
        assert!(err("csv_parse", vec![i(1)]).contains("expects a string, got int"));
    }

    // ----- csv_format -------------------------------------------------------

    #[test]
    fn csv_format_basic() {
        assert_eq!(
            format_rows(vec![
                vec![s("a"), s("b")],
                vec![s("c"), s("d")]
            ]),
            "a,b\nc,d"
        );
        assert_eq!(format_rows(vec![]), "");
        assert_eq!(format_rows(vec![vec![]]), "");
    }

    #[test]
    fn csv_format_quoting() {
        assert_eq!(format_rows(vec![vec![s("a,b")]]), "\"a,b\"");
        assert_eq!(format_rows(vec![vec![s("a\"b")]]), "\"a\"\"b\"");
        assert_eq!(format_rows(vec![vec![s("a\nb")]]), "\"a\nb\"");
        assert_eq!(format_rows(vec![vec![s("a\rb")]]), "\"a\rb\"");
        assert_eq!(format_rows(vec![vec![s("plain")]]), "plain");
    }

    #[test]
    fn csv_format_scalars() {
        assert_eq!(
            format_rows(vec![vec![i(1), f(2.5), Value::Bool(true), Value::Nil]]),
            "1,2.5,true,"
        );
    }

    #[test]
    fn csv_format_roundtrip() {
        let src = "a,\"b,c\",\"d\"\"e\"\n\"multi\nline\",,z";
        let rows = parse_rows(src);
        let back = arr(
            rows.iter()
                .map(|r| arr(r.iter().map(|c| s(c)).collect()))
                .collect(),
        );
        let out = text(&ok("csv_format", vec![back]));
        assert_eq!(parse_rows(&out), rows);
    }

    #[test]
    fn csv_format_errors() {
        assert!(err("csv_format", vec![i(1)]).starts_with("csv_format: "));
        assert!(err("csv_format", vec![arr(vec![i(1)])])
            .contains("row 0 expects an array, got int"));
        assert!(err("csv_format", vec![arr(vec![arr(vec![arr(vec![])])])])
            .contains("cannot be formatted as a CSV field (array)"));
    }

    // ----- uuid4 ------------------------------------------------------------

    #[test]
    fn uuid4_shape_and_version() {
        let u = text(&ok("uuid4", vec![]));
        assert_eq!(u.len(), 36, "{}", u);
        let b = u.as_bytes();
        assert_eq!(b[8], b'-');
        assert_eq!(b[13], b'-');
        assert_eq!(b[18], b'-');
        assert_eq!(b[23], b'-');
        assert_eq!(b[14], b'4', "version nibble: {}", u);
        assert!(
            matches!(b[19], b'8' | b'9' | b'a' | b'b'),
            "variant nibble: {}",
            u
        );
        for (idx, &ch) in b.iter().enumerate() {
            if matches!(idx, 8 | 13 | 18 | 23) {
                continue;
            }
            assert!(
                ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch),
                "non lowercase hex at {} in {}",
                idx,
                u
            );
        }
    }

    #[test]
    fn uuid4_unique_per_call() {
        let a = text(&ok("uuid4", vec![]));
        let b = text(&ok("uuid4", vec![]));
        assert_ne!(a, b);
    }

    #[test]
    fn uuid4_arity() {
        assert!(err("uuid4", vec![i(1)]).contains("expects 0 argument(s)"));
    }

    // ----- format_float -----------------------------------------------------

    #[test]
    fn format_float_basics() {
        assert_eq!(text(&ok("format_float", vec![f(3.14159), i(2)])), "3.14");
        assert_eq!(text(&ok("format_float", vec![f(1.234), i(2)])), "1.23");
        assert_eq!(text(&ok("format_float", vec![f(0.6), i(0)])), "1");
        assert_eq!(text(&ok("format_float", vec![i(2), i(3)])), "2.000");
        assert_eq!(text(&ok("format_float", vec![i(2), i(0)])), "2");
        assert_eq!(text(&ok("format_float", vec![i(-7), i(1)])), "-7.0");
        assert_eq!(text(&ok("format_float", vec![f(-1.24), i(1)])), "-1.2");
        assert_eq!(
            text(&ok("format_float", vec![f(1e20), i(2)])),
            "100000000000000000000.00"
        );
    }

    #[test]
    fn format_float_big_int_is_exact() {
        assert_eq!(
            text(&ok("format_float", vec![i(i64::MAX), i(2)])),
            "9223372036854775807.00"
        );
        assert_eq!(
            text(&ok("format_float", vec![i(i64::MIN), i(0)])),
            "-9223372036854775808"
        );
    }

    #[test]
    fn format_float_errors() {
        assert!(err("format_float", vec![f(1.0), i(-1)]).contains("between 0 and 100"));
        assert!(err("format_float", vec![f(1.0), i(101)]).contains("between 0 and 100"));
        assert!(err("format_float", vec![f(f64::NAN), i(2)]).contains("must be finite"));
        assert!(err("format_float", vec![f(f64::INFINITY), i(2)]).contains("must be finite"));
        assert!(err("format_float", vec![s("x"), i(2)]).contains("expects a number, got string"));
        assert!(err("format_float", vec![f(1.0), f(1.5)]).contains("expects an int, got float"));
    }

    // ----- parse_float ------------------------------------------------------

    #[test]
    fn parse_float_valid() {
        assert_eq!(float_of(&ok("parse_float", vec![s("3.5")])), 3.5);
        assert_eq!(float_of(&ok("parse_float", vec![s("-2e3")])), -2000.0);
        assert_eq!(float_of(&ok("parse_float", vec![s(".5")])), 0.5);
        assert_eq!(float_of(&ok("parse_float", vec![s("5.")])), 5.0);
        assert_eq!(float_of(&ok("parse_float", vec![s("+1")])), 1.0);
        assert_eq!(float_of(&ok("parse_float", vec![s("  1.5  ")])), 1.5);
        assert_eq!(float_of(&ok("parse_float", vec![s("1E-2")])), 0.01);
        // Always a float, even for an integer-looking input.
        let v = ok("parse_float", vec![s("2")]);
        assert_eq!(float_of(&v), 2.0);
        assert!(v.as_int().is_none());
    }

    #[test]
    fn parse_float_rejects_junk() {
        for bad in [
            "", "   ", "abc", "1,5", "1.2.3", "0x10", "inf", "NaN", "infinity", "1e", "e5",
            "--1", "1_000", "1.5x", "nan", "1e999",
        ] {
            let e = err("parse_float", vec![s(bad)]);
            assert!(e.starts_with("parse_float: "), "{:?} -> {}", bad, e);
        }
        assert!(err("parse_float", vec![s("")]).contains("empty"));
        assert!(err("parse_float", vec![s("1e999")]).contains("out of range"));
        assert!(err("parse_float", vec![i(1)]).contains("expects a string, got int"));
    }

    // ----- hex_dump ---------------------------------------------------------

    #[test]
    fn hex_dump_full_row() {
        let v = ok("hex_dump", vec![s("0123456789abcdef")]);
        assert_eq!(
            text(&v),
            "00000000  30 31 32 33 34 35 36 37  38 39 61 62 63 64 65 66 |0123456789abcdef|"
        );
    }

    #[test]
    fn hex_dump_short_row() {
        let v = ok("hex_dump", vec![s("Hello world!\n")]);
        assert_eq!(
            text(&v),
            "00000000  48 65 6c 6c 6f 20 77 6f  72 6c 64 21 0a          |Hello world!.|"
        );
    }

    #[test]
    fn hex_dump_multiple_rows_aligned() {
        let v = ok("hex_dump", vec![s("0123456789abcdefXYZ")]);
        let dump = text(&v);
        let lines: Vec<&str> = dump.split('\n').collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("00000000  "));
        assert!(lines[1].starts_with("00000010  "));
        assert!(lines[1].ends_with("|XYZ|"));
        for line in &lines {
            assert_eq!(line.find('|'), Some(59), "ASCII column misaligned: {}", line);
        }
    }

    #[test]
    fn hex_dump_byte_array_and_empty() {
        let v = ok("hex_dump", vec![arr(vec![i(0), i(255), i(65)])]);
        let dump = text(&v);
        assert!(dump.starts_with("00000000  00 ff 41 "), "{}", dump);
        assert!(dump.ends_with("|..A|"), "{}", dump);
        assert_eq!(dump.find('|'), Some(59));
        // Non-printable and non-ASCII bytes render as '.'.
        let v = ok("hex_dump", vec![arr(vec![i(9), i(200)])]);
        assert!(text(&v).ends_with("|..|"));
        // Empty inputs.
        assert_eq!(text(&ok("hex_dump", vec![s("")])), "");
        assert_eq!(text(&ok("hex_dump", vec![arr(vec![])])), "");
    }

    #[test]
    fn hex_dump_unicode_bytes() {
        // "é" is 0xC3 0xA9 in UTF-8: two bytes, both non-ASCII -> "..".
        let dump = text(&ok("hex_dump", vec![s("é")]));
        assert!(dump.starts_with("00000000  c3 a9 "), "{}", dump);
        assert!(dump.ends_with("|..|"), "{}", dump);
    }

    #[test]
    fn hex_dump_errors() {
        assert!(err("hex_dump", vec![i(1)]).contains("expects a string or an array"));
        assert!(err("hex_dump", vec![arr(vec![i(256)])]).contains("out of range"));
        assert!(err("hex_dump", vec![arr(vec![i(-1)])]).contains("out of range"));
        assert!(err("hex_dump", vec![arr(vec![s("x")])]).contains("expects an int, got string"));
    }

    // ----- levenshtein ------------------------------------------------------

    #[test]
    fn levenshtein_basics() {
        let lev = |a: &str, b: &str| int_of(&ok("levenshtein", vec![s(a), s(b)]));
        assert_eq!(lev("kitten", "sitting"), 3);
        assert_eq!(lev("", "abc"), 3);
        assert_eq!(lev("abc", ""), 3);
        assert_eq!(lev("", ""), 0);
        assert_eq!(lev("same", "same"), 0);
        assert_eq!(lev("a", "b"), 1);
        assert_eq!(lev("abc", "abc "), 1);
        // Symmetry, including when the shorter string is passed second.
        assert_eq!(lev("kitten", "sitting"), lev("sitting", "kitten"));
        assert_eq!(lev("flaw", "lawn"), 2);
    }

    #[test]
    fn levenshtein_unicode_and_errors() {
        // Counted over chars: é is one scalar value, not two bytes.
        assert_eq!(int_of(&ok("levenshtein", vec![s("héllo"), s("hello")])), 1);
        assert_eq!(int_of(&ok("levenshtein", vec![s("世界"), s("世")])), 1);
        assert!(err("levenshtein", vec![s("a"), i(1)]).contains("expects a string, got int"));
        assert!(err("levenshtein", vec![s("a")]).contains("expects 2 argument(s)"));
    }

    // ----- slugify ----------------------------------------------------------

    #[test]
    fn slugify_basics() {
        let slug = |x: &str| text(&ok("slugify", vec![s(x)]));
        assert_eq!(slug("Hello, World!"), "hello-world");
        assert_eq!(slug("  --A  B--  "), "a-b");
        assert_eq!(slug("a_b.c"), "a-b-c");
        assert_eq!(slug("42 foo"), "42-foo");
        assert_eq!(slug(""), "");
        assert_eq!(slug("!!!"), "");
        assert_eq!(slug("already-slugged"), "already-slugged");
    }

    #[test]
    fn slugify_unicode_kept() {
        assert_eq!(text(&ok("slugify", vec![s("Café Über")])), "café-über");
        assert_eq!(text(&ok("slugify", vec![s("世界 42")])), "世界-42");
        assert!(err("slugify", vec![i(1)]).contains("expects a string, got int"));
    }

    // ----- truncate_words ---------------------------------------------------

    #[test]
    fn truncate_words_basics() {
        let tw = |x: &str, n: i64| text(&ok("truncate_words", vec![s(x), i(n)]));
        assert_eq!(tw("the quick brown fox", 2), "the quick...");
        assert_eq!(tw("the quick", 2), "the quick");
        assert_eq!(tw("the quick", 3), "the quick");
        assert_eq!(tw("the quick", 1), "the...");
        assert_eq!(tw("a b", 0), "...");
        assert_eq!(tw("", 0), "");
        assert_eq!(tw("", 5), "");
        // Whitespace runs are normalized to single spaces.
        assert_eq!(tw("  a   b  ", 1), "a...");
        assert_eq!(tw("  a   b  ", 9), "a b");
    }

    #[test]
    fn truncate_words_errors() {
        assert!(err("truncate_words", vec![s("a"), i(-1)]).contains("non-negative"));
        assert!(err("truncate_words", vec![s("a"), f(1.5)]).contains("expects an int, got float"));
        assert!(err("truncate_words", vec![i(1), i(1)]).contains("expects a string, got int"));
    }

    // ----- percent ----------------------------------------------------------

    #[test]
    fn percent_basics() {
        let pct = |a: f64, b: f64| text(&ok("percent", vec![f(a), f(b)]));
        assert_eq!(pct(1.0, 8.0), "12.5%");
        assert_eq!(pct(1.0, 2.0), "50%");
        assert_eq!(pct(3.0, 4.0), "75%");
        assert_eq!(pct(1.0, 3.0), "33.33%");
        assert_eq!(pct(2.0, 3.0), "66.67%");
        assert_eq!(pct(0.0, 5.0), "0%");
        assert_eq!(pct(5.0, 5.0), "100%");
        assert_eq!(pct(-1.0, 4.0), "-25%");
        assert_eq!(pct(2.0, -4.0), "-50%");
        // Ints are accepted too.
        assert_eq!(text(&ok("percent", vec![i(1), i(4)])), "25%");
        assert_eq!(text(&ok("percent", vec![f(1.5), i(2)])), "75%");
        // Tiny values collapse to 0%.
        assert_eq!(text(&ok("percent", vec![f(1e-9), i(1)])), "0%");
    }

    #[test]
    fn percent_errors() {
        assert!(err("percent", vec![i(1), i(0)]).contains("must not be zero"));
        assert!(err("percent", vec![f(f64::NAN), i(1)]).contains("not a finite number"));
        assert!(err("percent", vec![s("a"), i(1)]).contains("expects a number, got string"));
        assert!(err("percent", vec![i(1)]).contains("expects 2 argument(s)"));
    }
}
