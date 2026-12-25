//! Nova stdlib extension (v0.5) — text formatting builtins.
//!
//! Standalone module, index-aligned like `builtins.rs`:
//!
//!   rel = index into `names()` / `docs()` (0-based)
//!   `docs()[i].name == names()[i]` holds for every i.
//!
//! The integrator chains this module after the other extension modules in
//! `builtins.rs`, so the absolute builtin id is the integrator's relative-id
//! range offset plus the index into `names()`.
//!
//! Design notes
//! ------------
//! * Every width and length counts Unicode scalar values (chars), never
//!   bytes, so padding and wrapping line up for non-ASCII text.
//! * `format` fills `{}` placeholders from the remaining arguments in order;
//!   `{{` and `}}` are literal braces. The placeholder count must equal the
//!   value count (a mismatch is an error, never silent truncation).
//! * Errors are prefixed with the builtin name, e.g. `wrap: width must be >= 1`.
//! * `snake_case`, `camel_case` and `kebab_case` share one tokenizer: words
//!   split on non-alphanumerics and on camelCase / acronym boundaries
//!   (`HTTPServer` -> `http`, `server`).
//!
//! This module uses only the public `Value` constructor/accessor API.

use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "format",
    "pad_center",
    "commafy",
    "bytes",
    "plural",
    "title_case",
    "snake_case",
    "camel_case",
    "kebab_case",
    "wrap",
    "indent",
    "center_block",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "format", signature: "format(template, ...args) -> string", description: "Fill {} placeholders in template with the display() form of each remaining argument in order; {{ and }} produce literal braces and the placeholder count must equal the value count.", category: "format" },
    BuiltinDoc { name: "pad_center", signature: "pad_center(s, width, fill) -> string", description: "Center s in a field of width characters, padding both sides with the non-empty string fill (repeated and truncated as needed); returns s unchanged when it is already at least width characters.", category: "format" },
    BuiltinDoc { name: "commafy", signature: "commafy(n) -> string", description: "Group the integer part of a number in threes with commas (1234567 -> \"1,234,567\"); a float keeps its fractional part.", category: "format" },
    BuiltinDoc { name: "bytes", signature: "bytes(n) -> string", description: "Human-readable size with 1024-based units (1024 -> \"1.0 KB\", 1536 -> \"1.5 KB\"); values below 1 KB print as \"N B\" and the largest unit is EB.", category: "format" },
    BuiltinDoc { name: "plural", signature: "plural(n, word) -> string", description: "Count followed by an English-pluralized word: \"1 item\" / \"2 items\"; exactly 1 and -1 are singular, otherwise regular rules apply (-s, -es, consonant+y -> -ies).", category: "format" },
    BuiltinDoc { name: "title_case", signature: "title_case(s) -> string", description: "Uppercase the first letter of each whitespace-separated word and lowercase the rest (\"hello world\" -> \"Hello World\").", category: "format" },
    BuiltinDoc { name: "snake_case", signature: "snake_case(s) -> string", description: "Lowercase words joined with underscores, splitting on separators and camelCase/acronym boundaries (\"Hello World\" -> \"hello_world\", \"HTTPServer\" -> \"http_server\").", category: "format" },
    BuiltinDoc { name: "camel_case", signature: "camel_case(s) -> string", description: "Lower camel case: first word lowercase, later words capitalized, splitting like snake_case (\"hello world\" -> \"helloWorld\").", category: "format" },
    BuiltinDoc { name: "kebab_case", signature: "kebab_case(s) -> string", description: "Lowercase words joined with hyphens, splitting like snake_case (\"Hello World\" -> \"hello-world\").", category: "format" },
    BuiltinDoc { name: "wrap", signature: "wrap(s, width) -> string", description: "Word-wrap s to width characters per line joined with newlines; existing newlines are kept, whitespace runs collapse to one space and words longer than width are never broken.", category: "format" },
    BuiltinDoc { name: "indent", signature: "indent(s, n) -> string", description: "Prefix every non-empty line of s with n spaces; empty lines are left untouched.", category: "format" },
    BuiltinDoc { name: "center_block", signature: "center_block(s, width) -> string", description: "Left-pad each non-empty line of s with spaces so it is centered inside width characters; each line is centered independently and longer lines are unchanged.", category: "format" },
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
pub fn call(id: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(id, &args)
}

pub fn call_slice(id: u8, args: &[Value]) -> Result<Value, String> {
    let name = match NAMES.get(id as usize) {
        Some(n) => *n,
        None => return Err(format!("unknown builtin id {}", id)),
    };
    match name {
        "format" => b_format(&args),
        "pad_center" => b_pad_center(&args),
        "commafy" => b_commafy(&args),
        "bytes" => b_bytes(&args),
        "plural" => b_plural(&args),
        "title_case" => b_title_case(&args),
        "snake_case" => b_snake_case(&args),
        "camel_case" => b_camel_case(&args),
        "kebab_case" => b_kebab_case(&args),
        "wrap" => b_wrap(&args),
        "indent" => b_indent(&args),
        "center_block" => b_center_block(&args),
        _ => Err(format!("unknown builtin id {}", id)),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn arity_at_least(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() < n {
        Err(format!("{} expects at least {} argument(s)", name, n))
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

/// Non-negative int argument (a width), as usize.
fn need_width(name: &str, v: &Value) -> Result<usize, String> {
    let n = need_int(name, v)?;
    if n < 0 {
        return Err(format!("{}: width must be >= 0", name));
    }
    Ok(n as usize)
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Append exactly `count` chars taken cyclically from `fill`.
fn push_fill(out: &mut String, fill: &str, count: usize) {
    let chars: Vec<char> = fill.chars().collect();
    if chars.is_empty() {
        return;
    }
    for k in 0..count {
        out.push(chars[k % chars.len()]);
    }
}

// ---------------------------------------------------------------------------
// format
// ---------------------------------------------------------------------------

/// Single-pass zero-intermediate-allocation formatter. `{` (0x7B) and `}` (0x7D)
/// are ASCII bytes that never occur inside multi-byte UTF-8 sequences, so byte
/// scanning and slicing `&template[run..i]` are exact for all UTF-8.
fn format_impl(template: &str, vals: &[Value]) -> Result<String, String> {
    use std::fmt::Write;
    let bytes = template.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + vals.len() * 8);
    let mut run = 0usize;
    let mut i = 0usize;
    let mut next = 0usize;
    while i < len {
        match bytes[i] {
            b'{' => {
                if i + 1 >= len {
                    return Err("format: unterminated placeholder at end of template".to_string());
                }
                match bytes[i + 1] {
                    b'{' => {
                        out.push_str(&template[run..i]);
                        out.push('{');
                        i += 2;
                        run = i;
                    }
                    b'}' => {
                        out.push_str(&template[run..i]);
                        if next < vals.len() {
                            let v = &vals[next];
                            if let Some(n) = v.as_int() {
                                let _ = write!(out, "{}", n);
                            } else if let Some(s) = v.as_str() {
                                out.push_str(s.as_str());
                            } else if let Some(b) = v.as_bool() {
                                out.push_str(if b { "true" } else { "false" });
                            } else {
                                out.push_str(&v.display());
                            }
                        }
                        next += 1;
                        i += 2;
                        run = i;
                    }
                    _ => {
                        let char_idx = template[..i].chars().count();
                        return Err(format!(
                            "format: invalid placeholder at char {} (use {{}} or {{{{ }}}})",
                            char_idx
                        ));
                    }
                }
            }
            b'}' => {
                if i + 1 < len && bytes[i + 1] == b'}' {
                    out.push_str(&template[run..i]);
                    out.push('}');
                    i += 2;
                    run = i;
                } else {
                    let char_idx = template[..i].chars().count();
                    return Err(format!(
                        "format: unmatched '}}' at char {} (use }}}} for a literal brace)",
                        char_idx
                    ));
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    if next != vals.len() {
        return Err(format!(
            "format: {} placeholder(s) but {} value(s)",
            next,
            vals.len()
        ));
    }
    if run < len {
        out.push_str(&template[run..]);
    }
    Ok(out)
}

fn b_format(args: &[Value]) -> Result<Value, String> {
    arity_at_least("format", args, 1)?;
    let template = need_str("format", &args[0])?;
    Ok(str_val(format_impl(template.as_str(), &args[1..])?))
}

// ---------------------------------------------------------------------------
// pad_center
// ---------------------------------------------------------------------------

fn b_pad_center(args: &[Value]) -> Result<Value, String> {
    arity("pad_center", args, 3)?;
    let s = need_str("pad_center", &args[0])?;
    let width = need_width("pad_center", &args[1])?;
    let fill = need_str("pad_center", &args[2])?;
    if fill.is_empty() {
        return Err("pad_center: fill must be a non-empty string".to_string());
    }
    let len = char_len(s.as_str());
    if len >= width {
        return Ok(str_val(s.as_str().to_string()));
    }
    let total = width - len;
    let left = total / 2;
    let right = total - left;
    let mut out = String::new();
    push_fill(&mut out, fill.as_str(), left);
    out.push_str(s.as_str());
    push_fill(&mut out, fill.as_str(), right);
    Ok(str_val(out))
}

// ---------------------------------------------------------------------------
// commafy
// ---------------------------------------------------------------------------

fn group_digits(digits: &str) -> String {
    let n = digits.chars().count();
    let mut out = String::with_capacity(n + n / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (n - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn commafy_str(s: &str) -> String {
    let (sign, rest) = match s.strip_prefix('-') {
        Some(r) => ("-", r),
        None => ("", s),
    };
    let split = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    let (int_part, tail) = rest.split_at(split);
    let mut out = String::new();
    out.push_str(sign);
    out.push_str(&group_digits(int_part));
    out.push_str(tail);
    out
}

fn b_commafy(args: &[Value]) -> Result<Value, String> {
    arity("commafy", args, 1)?;
    need_num("commafy", &args[0])?;
    Ok(str_val(commafy_str(&args[0].display())))
}

// ---------------------------------------------------------------------------
// bytes
// ---------------------------------------------------------------------------

const BYTE_UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB", "EB"];

fn b_bytes(args: &[Value]) -> Result<Value, String> {
    arity("bytes", args, 1)?;
    let n = need_num("bytes", &args[0])?;
    if !n.is_finite() {
        return Err("bytes: expects a finite number".to_string());
    }
    if n < 0.0 {
        return Err("bytes: expects a non-negative number".to_string());
    }
    let mut v = n;
    let mut unit = 0usize;
    // The 1023.95 threshold promotes values that would otherwise round to
    // "1024.0 <unit>" at one decimal place.
    while v >= 1023.95 && unit + 1 < BYTE_UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    let out = if unit == 0 {
        format!("{} B", args[0].display())
    } else {
        format!("{:.1} {}", v, BYTE_UNITS[unit])
    };
    Ok(str_val(out))
}

// ---------------------------------------------------------------------------
// plural
// ---------------------------------------------------------------------------

fn plural_word(w: &str) -> String {
    let lower = w.to_lowercase();
    if lower.ends_with('s')
        || lower.ends_with('x')
        || lower.ends_with('z')
        || lower.ends_with("ch")
        || lower.ends_with("sh")
    {
        return format!("{}es", w);
    }
    if lower.ends_with('y') && w.chars().count() >= 2 {
        let prev = lower.chars().rev().nth(1).unwrap_or(' ');
        if "aeiou".contains(prev) {
            return format!("{}s", w);
        }
        // The final 'y'/'Y' is ASCII, so dropping it is a char boundary.
        return format!("{}ies", &w[..w.len() - 1]);
    }
    format!("{}s", w)
}

fn b_plural(args: &[Value]) -> Result<Value, String> {
    arity("plural", args, 2)?;
    let n = need_int("plural", &args[0])?;
    let word = need_str("plural", &args[1])?;
    if word.is_empty() {
        return Err("plural: word must be a non-empty string".to_string());
    }
    let w = if n == 1 || n == -1 {
        word.as_str().to_string()
    } else {
        plural_word(word.as_str())
    };
    Ok(str_val(format!("{} {}", n, w)))
}

// ---------------------------------------------------------------------------
// title_case
// ---------------------------------------------------------------------------

fn title_case_impl(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if c.is_whitespace() {
            out.push(c);
            start = true;
        } else if c.is_alphanumeric() {
            if start {
                out.extend(c.to_uppercase());
                start = false;
            } else {
                out.extend(c.to_lowercase());
            }
        } else {
            // Punctuation neither starts nor ends a word: "don't" -> "Don't".
            out.push(c);
        }
    }
    out
}

fn b_title_case(args: &[Value]) -> Result<Value, String> {
    arity("title_case", args, 1)?;
    let s = need_str("title_case", &args[0])?;
    Ok(str_val(title_case_impl(s.as_str())))
}

// ---------------------------------------------------------------------------
// word tokenizer shared by snake_case / camel_case / kebab_case
// ---------------------------------------------------------------------------

fn split_words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev = None;
            continue;
        }
        if let Some(p) = prev {
            let next_lower = chars.get(i + 1).map_or(false, |n| n.is_lowercase());
            // "fooBar" splits before B (prev lowercase); "HTTPServer" splits
            // before S (prev uppercase but next lowercase).
            if c.is_uppercase() && (!p.is_uppercase() || next_lower) && !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
        }
        for lc in c.to_lowercase() {
            cur.push(lc);
        }
        prev = Some(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn snake_case_impl(s: &str) -> String {
    split_words(s).join("_")
}

fn kebab_case_impl(s: &str) -> String {
    split_words(s).join("-")
}

fn camel_case_impl(s: &str) -> String {
    let words = split_words(s);
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if i == 0 {
            out.push_str(w);
        } else {
            let mut it = w.chars();
            if let Some(first) = it.next() {
                out.extend(first.to_uppercase());
                out.push_str(it.as_str());
            }
        }
    }
    out
}

fn b_snake_case(args: &[Value]) -> Result<Value, String> {
    arity("snake_case", args, 1)?;
    let s = need_str("snake_case", &args[0])?;
    Ok(str_val(snake_case_impl(s.as_str())))
}

fn b_camel_case(args: &[Value]) -> Result<Value, String> {
    arity("camel_case", args, 1)?;
    let s = need_str("camel_case", &args[0])?;
    Ok(str_val(camel_case_impl(s.as_str())))
}

fn b_kebab_case(args: &[Value]) -> Result<Value, String> {
    arity("kebab_case", args, 1)?;
    let s = need_str("kebab_case", &args[0])?;
    Ok(str_val(kebab_case_impl(s.as_str())))
}

// ---------------------------------------------------------------------------
// wrap
// ---------------------------------------------------------------------------

fn wrap_impl(s: &str, width: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in s.split('\n') {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_len = 0usize;
        for w in words {
            let wlen = char_len(w);
            if cur.is_empty() {
                cur.push_str(w);
                cur_len = wlen;
            } else if cur_len + 1 + wlen <= width {
                cur.push(' ');
                cur.push_str(w);
                cur_len += 1 + wlen;
            } else {
                lines.push(std::mem::take(&mut cur));
                cur.push_str(w);
                cur_len = wlen;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    lines.join("\n")
}

fn b_wrap(args: &[Value]) -> Result<Value, String> {
    arity("wrap", args, 2)?;
    let s = need_str("wrap", &args[0])?;
    let w = need_int("wrap", &args[1])?;
    if w < 1 {
        return Err("wrap: width must be >= 1".to_string());
    }
    Ok(str_val(wrap_impl(s.as_str(), w as usize)))
}

// ---------------------------------------------------------------------------
// indent
// ---------------------------------------------------------------------------

fn indent_impl(s: &str, n: usize) -> String {
    if n == 0 {
        return s.to_string();
    }
    let pad = " ".repeat(n);
    let mut out = String::new();
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if !line.is_empty() {
            out.push_str(&pad);
        }
        out.push_str(line);
    }
    out
}

fn b_indent(args: &[Value]) -> Result<Value, String> {
    arity("indent", args, 2)?;
    let s = need_str("indent", &args[0])?;
    let n = need_int("indent", &args[1])?;
    if n < 0 {
        return Err("indent: count must be >= 0".to_string());
    }
    Ok(str_val(indent_impl(s.as_str(), n as usize)))
}

// ---------------------------------------------------------------------------
// center_block
// ---------------------------------------------------------------------------

fn center_block_impl(s: &str, width: usize) -> String {
    let mut out = String::new();
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.is_empty() {
            continue;
        }
        let len = char_len(line);
        if len < width {
            for _ in 0..(width - len) / 2 {
                out.push(' ');
            }
        }
        out.push_str(line);
    }
    out
}

fn b_center_block(args: &[Value]) -> Result<Value, String> {
    arity("center_block", args, 2)?;
    let s = need_str("center_block", &args[0])?;
    let width = need_width("center_block", &args[1])?;
    Ok(str_val(center_block_impl(s.as_str(), width)))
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
    fn fl(x: f64) -> Value {
        Value::Float(x)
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
    fn ok(name: &str, args: Vec<Value>) -> String {
        match c(name, args) {
            Ok(v) => {
                let rc = v.as_str().expect("expected a string result");
                rc.as_str().to_string()
            }
            Err(e) => panic!("{} unexpectedly failed: {}", name, e),
        }
    }
    fn err(name: &str, args: Vec<Value>) -> String {
        match c(name, args) {
            Ok(v) => panic!("{} unexpectedly succeeded with {}", name, v.display()),
            Err(e) => e,
        }
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 12, "expected 12 format builtins");
        assert_eq!(
            ns,
            &[
                "format",
                "pad_center",
                "commafy",
                "bytes",
                "plural",
                "title_case",
                "snake_case",
                "camel_case",
                "kebab_case",
                "wrap",
                "indent",
                "center_block"
            ]
        );
        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at {}", n, idx);
            assert!(
                d.signature.starts_with(n),
                "signature of {} must start with its name",
                n
            );
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(
                !d.description.contains('\n'),
                "multi-line description for {}",
                n
            );
            assert_eq!(d.category, "format", "category of {}", n);
        }
        assert_eq!(seen.len(), 12);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(12, vec![]).unwrap_err(), "unknown builtin id 12");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
        for &n in names() {
            let e = err(n, vec![]);
            assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
            assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
            let e = err(n, vec![s("x"), s("y"), s("z"), s("w")]);
            assert!(e.starts_with(n), "excess-arg error for '{}': {}", n, e);
        }
        assert_eq!(
            err("format", vec![]),
            "format expects at least 1 argument(s)"
        );
        assert_eq!(err("wrap", vec![s("x")]), "wrap expects 2 argument(s)");
        assert_eq!(
            err("center_block", vec![s("x")]),
            "center_block expects 2 argument(s)"
        );
        // Dispatch through raw relative ids works.
        assert_eq!(text_of(call(0, vec![s("hi")]).unwrap()), "hi");
        assert_eq!(text_of(call(1, vec![s("x"), i(3), s("-")]).unwrap()), "-x-");
    }

    fn text_of(v: Value) -> String {
        let rc = v.as_str().expect("expected a string result");
        rc.as_str().to_string()
    }

    // ----- format -----------------------------------------------------------

    #[test]
    fn format_substitution_and_escapes() {
        assert_eq!(ok("format", vec![s("hello")]), "hello");
        assert_eq!(ok("format", vec![s("")]), "");
        assert_eq!(ok("format", vec![s("{}"), i(42)]), "42");
        assert_eq!(
            ok("format", vec![s("{} + {} = {}"), i(1), i(2), i(3)]),
            "1 + 2 = 3"
        );
        assert_eq!(ok("format", vec![s("{{}}")]), "{}");
        assert_eq!(ok("format", vec![s("{{")]), "{");
        assert_eq!(ok("format", vec![s("}}")]), "}");
        assert_eq!(ok("format", vec![s("{{{}}}"), i(7)]), "{7}");
        assert_eq!(ok("format", vec![s("a{{b}}c")]), "a{b}c");
        // values render through display()
        assert_eq!(ok("format", vec![s("{}"), Value::Bool(true)]), "true");
        assert_eq!(ok("format", vec![s("{}"), Value::Nil]), "nil");
        assert_eq!(ok("format", vec![s("{}"), fl(1.5)]), "1.5");
        assert_eq!(ok("format", vec![s("{}"), s("str")]), "str");
        assert_eq!(ok("format", vec![s("{}"), i(-7)]), "-7");
        // unicode template and values
        assert_eq!(ok("format", vec![s("héllo {}"), s("wörld")]), "héllo wörld");
    }

    #[test]
    fn format_errors() {
        assert_eq!(
            err("format", vec![s("{} {}"), i(1)]),
            "format: 2 placeholder(s) but 1 value(s)"
        );
        assert_eq!(
            err("format", vec![s("{}"), i(1), i(2)]),
            "format: 1 placeholder(s) but 2 value(s)"
        );
        assert_eq!(
            err("format", vec![s("no placeholders"), i(1)]),
            "format: 0 placeholder(s) but 1 value(s)"
        );
        assert_eq!(
            err("format", vec![s("{")]),
            "format: unterminated placeholder at end of template"
        );
        assert_eq!(
            err("format", vec![s("{x}")]),
            "format: invalid placeholder at char 0 (use {} or {{ }})"
        );
        assert_eq!(
            err("format", vec![s("ab{0}")]),
            "format: invalid placeholder at char 2 (use {} or {{ }})"
        );
        assert_eq!(
            err("format", vec![s("a}b")]),
            "format: unmatched '}' at char 1 (use }} for a literal brace)"
        );
        assert_eq!(err("format", vec![i(1)]), "format expects a string, got int");
        assert_eq!(
            err("format", vec![Value::Nil]),
            "format expects a string, got nil"
        );
    }

    // ----- pad_center -------------------------------------------------------

    #[test]
    fn pad_center_basic() {
        assert_eq!(ok("pad_center", vec![s("hi"), i(6), s("-")]), "--hi--");
        assert_eq!(ok("pad_center", vec![s("hi"), i(7), s("-")]), "--hi---");
        assert_eq!(ok("pad_center", vec![s("x"), i(4), s("-")]), "-x--");
        assert_eq!(ok("pad_center", vec![s("hi"), i(2), s("-")]), "hi");
        assert_eq!(ok("pad_center", vec![s("hi"), i(1), s("-")]), "hi");
        assert_eq!(ok("pad_center", vec![s(""), i(4), s("-")]), "----");
        assert_eq!(ok("pad_center", vec![s("hi"), i(6), s("ab")]), "abhiab");
        assert_eq!(ok("pad_center", vec![s("hi"), i(7), s("ab")]), "abhiaba");
        // widths count chars, not bytes
        assert_eq!(ok("pad_center", vec![s("é"), i(3), s("-")]), "-é-");
        assert_eq!(ok("pad_center", vec![s("日本"), i(4), s(".")]), ".日本.");
    }

    #[test]
    fn pad_center_errors() {
        assert_eq!(
            err("pad_center", vec![s("x"), i(-1), s("-")]),
            "pad_center: width must be >= 0"
        );
        assert_eq!(
            err("pad_center", vec![s("x"), i(3), s("")]),
            "pad_center: fill must be a non-empty string"
        );
        assert_eq!(
            err("pad_center", vec![s("x"), fl(1.5), s("-")]),
            "pad_center expects an int, got float"
        );
        assert_eq!(
            err("pad_center", vec![i(1), i(3), s("-")]),
            "pad_center expects a string, got int"
        );
        assert_eq!(
            err("pad_center", vec![s("x"), i(3), i(1)]),
            "pad_center expects a string, got int"
        );
    }

    // ----- commafy ----------------------------------------------------------

    #[test]
    fn commafy_basic() {
        assert_eq!(ok("commafy", vec![i(0)]), "0");
        assert_eq!(ok("commafy", vec![i(12)]), "12");
        assert_eq!(ok("commafy", vec![i(999)]), "999");
        assert_eq!(ok("commafy", vec![i(1000)]), "1,000");
        assert_eq!(ok("commafy", vec![i(1234567)]), "1,234,567");
        assert_eq!(ok("commafy", vec![i(-1234567)]), "-1,234,567");
        assert_eq!(ok("commafy", vec![i(100)]), "100");
        assert_eq!(ok("commafy", vec![i(-100)]), "-100");
        assert_eq!(ok("commafy", vec![i(i64::MAX)]), "9,223,372,036,854,775,807");
        assert_eq!(
            ok("commafy", vec![i(i64::MIN)]),
            "-9,223,372,036,854,775,808"
        );
        // floats keep their fractional part
        assert_eq!(ok("commafy", vec![fl(1234.5)]), "1,234.5");
        assert_eq!(ok("commafy", vec![fl(1234567.0)]), "1,234,567");
        assert_eq!(ok("commafy", vec![fl(-0.5)]), "-0.5");
        assert_eq!(
            err("commafy", vec![s("x")]),
            "commafy expects a number, got string"
        );
    }

    // ----- bytes ------------------------------------------------------------

    #[test]
    fn bytes_basic() {
        assert_eq!(ok("bytes", vec![i(0)]), "0 B");
        assert_eq!(ok("bytes", vec![i(1)]), "1 B");
        assert_eq!(ok("bytes", vec![i(512)]), "512 B");
        assert_eq!(ok("bytes", vec![i(1023)]), "1023 B");
        assert_eq!(ok("bytes", vec![i(1024)]), "1.0 KB");
        assert_eq!(ok("bytes", vec![i(1536)]), "1.5 KB");
        assert_eq!(ok("bytes", vec![i(2048)]), "2.0 KB");
        assert_eq!(ok("bytes", vec![i(1024 * 1024)]), "1.0 MB");
        assert_eq!(ok("bytes", vec![i(1024 * 1024 + 512 * 1024)]), "1.5 MB");
        assert_eq!(ok("bytes", vec![i(1024 * 1024 * 1024)]), "1.0 GB");
        // values that would round to "1024.0" promote to the next unit
        assert_eq!(ok("bytes", vec![i(1024 * 1024 - 1)]), "1.0 MB");
        assert_eq!(ok("bytes", vec![i(i64::MAX)]), "8.0 EB");
        assert_eq!(ok("bytes", vec![fl(1536.0)]), "1.5 KB");
        assert_eq!(ok("bytes", vec![fl(1536.5)]), "1.5 KB");
        assert_eq!(
            err("bytes", vec![i(-1)]),
            "bytes: expects a non-negative number"
        );
        assert_eq!(
            err("bytes", vec![fl(f64::NAN)]),
            "bytes: expects a finite number"
        );
        assert_eq!(
            err("bytes", vec![fl(f64::INFINITY)]),
            "bytes: expects a finite number"
        );
        assert_eq!(
            err("bytes", vec![s("x")]),
            "bytes expects a number, got string"
        );
    }

    // ----- plural -----------------------------------------------------------

    #[test]
    fn plural_basic() {
        assert_eq!(ok("plural", vec![i(1), s("item")]), "1 item");
        assert_eq!(ok("plural", vec![i(2), s("item")]), "2 items");
        assert_eq!(ok("plural", vec![i(0), s("item")]), "0 items");
        assert_eq!(ok("plural", vec![i(-1), s("item")]), "-1 item");
        assert_eq!(ok("plural", vec![i(-2), s("item")]), "-2 items");
        assert_eq!(ok("plural", vec![i(3), s("box")]), "3 boxes");
        assert_eq!(ok("plural", vec![i(2), s("class")]), "2 classes");
        assert_eq!(ok("plural", vec![i(2), s("buzz")]), "2 buzzes");
        assert_eq!(ok("plural", vec![i(2), s("brush")]), "2 brushes");
        assert_eq!(ok("plural", vec![i(2), s("bench")]), "2 benches");
        assert_eq!(ok("plural", vec![i(2), s("city")]), "2 cities");
        assert_eq!(ok("plural", vec![i(2), s("day")]), "2 days");
        assert_eq!(ok("plural", vec![i(2), s("Item")]), "2 Items");
        assert_eq!(ok("plural", vec![i(2), s("City")]), "2 Cities");
        assert_eq!(
            err("plural", vec![fl(1.5), s("item")]),
            "plural expects an int, got float"
        );
        assert_eq!(
            err("plural", vec![i(1), s("")]),
            "plural: word must be a non-empty string"
        );
        assert_eq!(
            err("plural", vec![i(1), i(5)]),
            "plural expects a string, got int"
        );
    }

    // ----- title_case -------------------------------------------------------

    #[test]
    fn title_case_basic() {
        assert_eq!(ok("title_case", vec![s("hello world")]), "Hello World");
        assert_eq!(ok("title_case", vec![s("hELLo wORLD")]), "Hello World");
        assert_eq!(
            ok("title_case", vec![s("the quick brown fox")]),
            "The Quick Brown Fox"
        );
        assert_eq!(ok("title_case", vec![s("")]), "");
        assert_eq!(ok("title_case", vec![s("don't stop")]), "Don't Stop");
        assert_eq!(ok("title_case", vec![s("hello   world")]), "Hello   World");
        assert_eq!(ok("title_case", vec![s("3rd place")]), "3rd Place");
        assert_eq!(ok("title_case", vec![s("-foo")]), "-Foo");
        assert_eq!(ok("title_case", vec![s("foo-bar")]), "Foo-bar");
        assert_eq!(ok("title_case", vec![s("éCLAIR café")]), "Éclair Café");
        assert_eq!(
            err("title_case", vec![Value::Nil]),
            "title_case expects a string, got nil"
        );
    }

    // ----- snake_case / camel_case / kebab_case -----------------------------

    #[test]
    fn snake_case_basic() {
        assert_eq!(ok("snake_case", vec![s("Hello World")]), "hello_world");
        assert_eq!(ok("snake_case", vec![s("helloWorld")]), "hello_world");
        assert_eq!(ok("snake_case", vec![s("HTTPServer")]), "http_server");
        assert_eq!(ok("snake_case", vec![s("foo-bar baz")]), "foo_bar_baz");
        assert_eq!(ok("snake_case", vec![s("  Foo   Bar  ")]), "foo_bar");
        assert_eq!(ok("snake_case", vec![s("already_snake")]), "already_snake");
        assert_eq!(ok("snake_case", vec![s("ABC")]), "abc");
        assert_eq!(ok("snake_case", vec![s("Foo2Bar")]), "foo2_bar");
        assert_eq!(ok("snake_case", vec![s("café au lait")]), "café_au_lait");
        assert_eq!(ok("snake_case", vec![s("")]), "");
        assert_eq!(ok("snake_case", vec![s("---")]), "");
        assert_eq!(
            err("snake_case", vec![Value::Nil]),
            "snake_case expects a string, got nil"
        );
    }

    #[test]
    fn camel_case_basic() {
        assert_eq!(ok("camel_case", vec![s("hello world")]), "helloWorld");
        assert_eq!(ok("camel_case", vec![s("Hello World")]), "helloWorld");
        assert_eq!(ok("camel_case", vec![s("HTTPServer")]), "httpServer");
        assert_eq!(ok("camel_case", vec![s("foo_bar")]), "fooBar");
        assert_eq!(ok("camel_case", vec![s("one")]), "one");
        assert_eq!(ok("camel_case", vec![s("foo 2 bar")]), "foo2Bar");
        assert_eq!(ok("camel_case", vec![s("")]), "");
        assert_eq!(
            err("camel_case", vec![i(1)]),
            "camel_case expects a string, got int"
        );
    }

    #[test]
    fn kebab_case_basic() {
        assert_eq!(ok("kebab_case", vec![s("Hello World")]), "hello-world");
        assert_eq!(ok("kebab_case", vec![s("helloWorld")]), "hello-world");
        assert_eq!(ok("kebab_case", vec![s("HTTPServer")]), "http-server");
        assert_eq!(ok("kebab_case", vec![s("")]), "");
        assert_eq!(
            err("kebab_case", vec![fl(1.0)]),
            "kebab_case expects a string, got float"
        );
    }

    // ----- wrap -------------------------------------------------------------

    #[test]
    fn wrap_basic() {
        assert_eq!(
            ok("wrap", vec![s("the quick brown fox"), i(10)]),
            "the quick\nbrown fox"
        );
        assert_eq!(
            ok("wrap", vec![s("the quick brown fox"), i(100)]),
            "the quick brown fox"
        );
        assert_eq!(ok("wrap", vec![s("one two three"), i(1)]), "one\ntwo\nthree");
        // words longer than width are never broken
        assert_eq!(ok("wrap", vec![s("abcdefgh"), i(3)]), "abcdefgh");
        assert_eq!(ok("wrap", vec![s("the quick brown fox"), i(4)]), "the\nquick\nbrown\nfox");
        // existing newlines are kept, whitespace runs collapse
        assert_eq!(ok("wrap", vec![s("a\nb"), i(5)]), "a\nb");
        assert_eq!(ok("wrap", vec![s("a\n\nb"), i(5)]), "a\n\nb");
        assert_eq!(
            ok("wrap", vec![s("  lots   of\tspace "), i(20)]),
            "lots of space"
        );
        assert_eq!(ok("wrap", vec![s(""), i(5)]), "");
        // width counts chars, not bytes
        assert_eq!(ok("wrap", vec![s("éé éé"), i(2)]), "éé\néé");
        assert_eq!(err("wrap", vec![s("x"), i(0)]), "wrap: width must be >= 1");
        assert_eq!(err("wrap", vec![s("x"), i(-3)]), "wrap: width must be >= 1");
        assert_eq!(
            err("wrap", vec![i(1), i(5)]),
            "wrap expects a string, got int"
        );
        assert_eq!(
            err("wrap", vec![s("x"), fl(2.0)]),
            "wrap expects an int, got float"
        );
    }

    // ----- indent -----------------------------------------------------------

    #[test]
    fn indent_basic() {
        assert_eq!(ok("indent", vec![s("a\nb"), i(2)]), "  a\n  b");
        assert_eq!(ok("indent", vec![s("a\n\nb"), i(2)]), "  a\n\n  b");
        assert_eq!(ok("indent", vec![s("a"), i(0)]), "a");
        assert_eq!(ok("indent", vec![s(""), i(2)]), "");
        assert_eq!(ok("indent", vec![s("a\n"), i(2)]), "  a\n");
        assert_eq!(ok("indent", vec![s("a\r\nb"), i(1)]), " a\r\n b");
        assert_eq!(
            err("indent", vec![s("x"), i(-1)]),
            "indent: count must be >= 0"
        );
        assert_eq!(
            err("indent", vec![s("x"), s("2")]),
            "indent expects an int, got string"
        );
    }

    // ----- center_block -----------------------------------------------------

    #[test]
    fn center_block_basic() {
        assert_eq!(ok("center_block", vec![s("a\nbb\nccc"), i(6)]), "  a\n  bb\n ccc");
        assert_eq!(ok("center_block", vec![s("a\n\nb"), i(5)]), "  a\n\n  b");
        assert_eq!(ok("center_block", vec![s("hello"), i(3)]), "hello");
        assert_eq!(ok("center_block", vec![s(""), i(4)]), "");
        // odd padding goes to the right: floor((4-1)/2) = 1 leading space
        assert_eq!(ok("center_block", vec![s("x"), i(4)]), " x");
        // width counts chars, not bytes
        assert_eq!(ok("center_block", vec![s("é"), i(4)]), " é");
        assert_eq!(
            err("center_block", vec![s("x"), i(-1)]),
            "center_block: width must be >= 0"
        );
    }
}
