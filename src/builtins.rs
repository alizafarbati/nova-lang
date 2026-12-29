//! Nova extended builtins (v0.2) — frozen contract.
//!
//! Builtin ids 0..=9 are VM-native (print, len, push, pop, str, int, float,
//! type, assert, range) and live in vm.rs. Everything from `FIRST_ID` upward
//! is defined HERE:
//!
//!   id = FIRST_ID + index into `names()` / `docs()`
//!
//! `names()` and `docs()` MUST stay index-aligned: `docs()[i].name == names()[i]`.
//!
//! This module may only use the `Value` accessor API (constructors + methods),
//! never pattern-match on `Value` variants, because the runtime representation
//! is upgraded in parallel (NaN-boxing).

use std::cell::RefCell;
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::rc::Rc;

use crate::value::{ArrayKind, Value};

/// First builtin id owned by this module.
pub const FIRST_ID: u8 = 10;

/// First builtin id owned by `builtins_bits` (11 functions).
pub fn bits_first_id() -> u8 {
    static BASE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *BASE.get_or_init(|| {
        let offset = NAMES.len()
            + crate::builtins_map::names().len()
            + crate::builtins_encode::names().len()
            + crate::builtins_json::names().len()
            + crate::builtins_crypto::names().len()
            + crate::builtins_mathx::names().len()
            + crate::builtins_io::names().len()
            + crate::builtins_re::names().len()
            + crate::builtins_fmtx::names().len()
            + crate::builtins_path::names().len()
            + crate::builtins_time::names().len()
            + crate::builtins_system::names().len();
        FIRST_ID + offset as u8
    })
}

/// Documentation record for one builtin.
#[derive(Clone, Copy, Debug)]
pub struct BuiltinDoc {
    pub name: &'static str,
    pub signature: &'static str,
    pub description: &'static str,
    pub category: &'static str,
}

const NAMES: &[&str] = &[
    // string
    "split",
    "join",
    "upper",
    "lower",
    "trim",
    "replace",
    "contains",
    "starts_with",
    "ends_with",
    "index_of",
    "substr",
    "chars",
    "ord",
    "chr",
    "repeat",
    "lines",
    // array
    "slice",
    "sort",
    "reverse",
    "sum",
    "find",
    // math
    "abs",
    "min",
    "max",
    "floor",
    "ceil",
    "round",
    "sqrt",
    "pow",
    // misc
    "time_ms",
    "eprint",
    "env",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "split", signature: "split(s, sep) -> array", description: "Split string s on the non-empty separator sep into an array of substrings.", category: "string" },
    BuiltinDoc { name: "join", signature: "join(arr, sep) -> string", description: "Join array elements (converted with display()) using sep between them into a string.", category: "string" },
    BuiltinDoc { name: "upper", signature: "upper(s) -> string", description: "Return s with all characters converted to uppercase.", category: "string" },
    BuiltinDoc { name: "lower", signature: "lower(s) -> string", description: "Return s with all characters converted to lowercase.", category: "string" },
    BuiltinDoc { name: "trim", signature: "trim(s) -> string", description: "Return s with leading and trailing whitespace removed.", category: "string" },
    BuiltinDoc { name: "replace", signature: "replace(s, from, to) -> string", description: "Return s with every occurrence of from replaced by to.", category: "string" },
    BuiltinDoc { name: "contains", signature: "contains(hay, needle) -> bool", description: "True if string hay contains substring needle, or if array hay has an element equal to needle.", category: "string" },
    BuiltinDoc { name: "starts_with", signature: "starts_with(s, prefix) -> bool", description: "True if string s starts with prefix.", category: "string" },
    BuiltinDoc { name: "ends_with", signature: "ends_with(s, suffix) -> bool", description: "True if string s ends with suffix.", category: "string" },
    BuiltinDoc { name: "index_of", signature: "index_of(hay, needle) -> int", description: "Char index of the first occurrence of needle in string hay, or first equal-element index in array hay; -1 if missing.", category: "string" },
    BuiltinDoc { name: "substr", signature: "substr(s, start, len?) -> string", description: "Substring of s by character indices; negative start counts from the end, len is clamped and defaults to the end of s.", category: "string" },
    BuiltinDoc { name: "chars", signature: "chars(s) -> array", description: "Array of one-character strings making up s.", category: "string" },
    BuiltinDoc { name: "ord", signature: "ord(s) -> int", description: "Unicode codepoint of the first character of non-empty string s.", category: "string" },
    BuiltinDoc { name: "chr", signature: "chr(n) -> string", description: "One-character string for the Unicode codepoint n.", category: "string" },
    BuiltinDoc { name: "repeat", signature: "repeat(s, n) -> string", description: "String s repeated n times (n must be an int >= 0).", category: "string" },
    BuiltinDoc { name: "lines", signature: "lines(s) -> array", description: "Split s into lines on newlines, dropping a trailing newline and stripping trailing carriage returns.", category: "string" },
    BuiltinDoc { name: "slice", signature: "slice(x, start, end?) -> string|array", description: "Slice a string by characters or an array by elements; negative indices count from the end, end is exclusive.", category: "array" },
    BuiltinDoc { name: "sort", signature: "sort(arr) -> array", description: "Sort arr in place ascending (all numbers or all strings) and return the same array.", category: "array" },
    BuiltinDoc { name: "reverse", signature: "reverse(x) -> array|string", description: "Return a new reversed array, or the reversed string by characters.", category: "array" },
    BuiltinDoc { name: "sum", signature: "sum(arr) -> number", description: "Sum of a numeric array: int when all elements are ints (wrapping), float if any element is a float.", category: "array" },
    BuiltinDoc { name: "find", signature: "find(arr, value) -> int", description: "Index of the first element equal to value, or -1 if not found.", category: "array" },
    BuiltinDoc { name: "abs", signature: "abs(x) -> number", description: "Absolute value of x; int stays int (wrapping), float stays float.", category: "math" },
    BuiltinDoc { name: "min", signature: "min(x, y) | min(arr) -> number", description: "Smallest of two numbers or of a non-empty numeric array.", category: "math" },
    BuiltinDoc { name: "max", signature: "max(x, y) | max(arr) -> number", description: "Largest of two numbers or of a non-empty numeric array.", category: "math" },
    BuiltinDoc { name: "floor", signature: "floor(x) -> float", description: "Largest integer less than or equal to x, returned as a float.", category: "math" },
    BuiltinDoc { name: "ceil", signature: "ceil(x) -> float", description: "Smallest integer greater than or equal to x, returned as a float.", category: "math" },
    BuiltinDoc { name: "round", signature: "round(x) -> float", description: "x rounded to the nearest integer (halves away from zero), returned as a float.", category: "math" },
    BuiltinDoc { name: "sqrt", signature: "sqrt(x) -> float", description: "Square root of x; errors on negative input.", category: "math" },
    BuiltinDoc { name: "pow", signature: "pow(a, b) -> number", description: "a raised to power b; int when both are ints and b >= 0 (wrapping), otherwise float.", category: "math" },
    BuiltinDoc { name: "time_ms", signature: "time_ms() -> int", description: "Milliseconds since the Unix epoch.", category: "misc" },
    BuiltinDoc { name: "eprint", signature: "eprint(x) -> nil", description: "Print the display() form of x to stderr with a newline; returns nil.", category: "misc" },
    BuiltinDoc { name: "env", signature: "env(name) -> string|nil", description: "Value of the environment variable name, or nil if it is unset.", category: "misc" },
];

/// Builtin names in dispatch order. Builtin id = FIRST_ID + index.
///
/// Order: core 32 stdlib (this file), then the extension modules appended in
/// the order map, encode, json, crypto, mathx.
pub fn names() -> &'static [&'static str] {
    static ALL: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut v: Vec<&'static str> = NAMES.to_vec();
        v.extend_from_slice(crate::builtins_map::names());
        v.extend_from_slice(crate::builtins_encode::names());
        v.extend_from_slice(crate::builtins_json::names());
        v.extend_from_slice(crate::builtins_crypto::names());
        v.extend_from_slice(crate::builtins_mathx::names());
        v.extend_from_slice(crate::builtins_io::names());
        v.extend_from_slice(crate::builtins_re::names());
        v.extend_from_slice(crate::builtins_fmtx::names());
        v.extend_from_slice(crate::builtins_path::names());
        v.extend_from_slice(crate::builtins_time::names());
        v.extend_from_slice(crate::builtins_system::names());
        v.extend_from_slice(crate::builtins_bits::names());
        v.extend_from_slice(crate::builtins_net::names());
        v.extend_from_slice(crate::builtins_misc::names());
        v.extend_from_slice(crate::builtins_http::names());
        v.extend_from_slice(crate::builtins_threads::names());
        v.extend_from_slice(crate::builtins_zip::names());
        v
    })
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    static ALL: std::sync::OnceLock<Vec<BuiltinDoc>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut v: Vec<BuiltinDoc> = DOCS.to_vec();
        v.extend_from_slice(crate::builtins_map::docs());
        v.extend_from_slice(crate::builtins_encode::docs());
        v.extend_from_slice(crate::builtins_json::docs());
        v.extend_from_slice(crate::builtins_crypto::docs());
        v.extend_from_slice(crate::builtins_mathx::docs());
        v.extend_from_slice(crate::builtins_io::docs());
        v.extend_from_slice(crate::builtins_re::docs());
        v.extend_from_slice(crate::builtins_fmtx::docs());
        v.extend_from_slice(crate::builtins_path::docs());
        v.extend_from_slice(crate::builtins_time::docs());
        v.extend_from_slice(crate::builtins_system::docs());
        v.extend_from_slice(crate::builtins_bits::docs());
        v.extend_from_slice(crate::builtins_net::docs());
        v.extend_from_slice(crate::builtins_misc::docs());
        v.extend_from_slice(crate::builtins_http::docs());
        v.extend_from_slice(crate::builtins_threads::docs());
        v.extend_from_slice(crate::builtins_zip::docs());
        v
    })
}

/// Dispatch for builtin ids >= FIRST_ID.
///
/// Dispatch is keyed off `NAMES` so id/name mapping can never drift out of
/// order with the published name table.
pub fn call(id: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(id, &args)
}

#[derive(Clone, Copy)]
enum ExtMod {
    Map, Encode, Json, Crypto, Mathx, Io, Re, Fmtx, Path, Time, System, Bits, Net, Misc, Http, Threads, Zip,
}

fn dispatch_table() -> &'static [(ExtMod, u8)] {
    static TABLE: std::sync::OnceLock<Vec<(ExtMod, u8)>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let groups: &[(ExtMod, usize)] = &[
            (ExtMod::Map, crate::builtins_map::names().len()),
            (ExtMod::Encode, crate::builtins_encode::names().len()),
            (ExtMod::Json, crate::builtins_json::names().len()),
            (ExtMod::Crypto, crate::builtins_crypto::names().len()),
            (ExtMod::Mathx, crate::builtins_mathx::names().len()),
            (ExtMod::Io, crate::builtins_io::names().len()),
            (ExtMod::Re, crate::builtins_re::names().len()),
            (ExtMod::Fmtx, crate::builtins_fmtx::names().len()),
            (ExtMod::Path, crate::builtins_path::names().len()),
            (ExtMod::Time, crate::builtins_time::names().len()),
            (ExtMod::System, crate::builtins_system::names().len()),
            (ExtMod::Bits, crate::builtins_bits::names().len()),
            (ExtMod::Net, crate::builtins_net::names().len()),
            (ExtMod::Misc, crate::builtins_misc::names().len()),
            (ExtMod::Http, crate::builtins_http::names().len()),
            (ExtMod::Threads, crate::builtins_threads::names().len()),
            (ExtMod::Zip, crate::builtins_zip::names().len()),
        ];
        let total: usize = groups.iter().map(|(_, n)| *n).sum();
        let mut out = Vec::with_capacity(total);
        for &(m, n) in groups {
            for r in 0..n {
                out.push((m, r as u8));
            }
        }
        out
    })
}

/// Zero-allocation O(1) dispatch for builtin ids >= FIRST_ID.
pub fn call_slice(id: u8, args: &[Value]) -> Result<Value, String> {
    let idx = match id.checked_sub(FIRST_ID) {
        Some(i) => i as usize,
        None => return Err(format!("unknown builtin id {}", id)),
    };
    if idx < NAMES.len() {
        return match idx {
            0 => b_split(args),
            1 => b_join(args),
            2 => b_upper(args),
            3 => b_lower(args),
            4 => b_trim(args),
            5 => b_replace(args),
            6 => b_contains(args),
            7 => b_starts_with(args),
            8 => b_ends_with(args),
            9 => b_index_of(args),
            10 => b_substr(args),
            11 => b_chars(args),
            12 => b_ord(args),
            13 => b_chr(args),
            14 => b_repeat(args),
            15 => b_lines(args),
            16 => b_slice(args),
            17 => b_sort(args),
            18 => b_reverse(args),
            19 => b_sum(args),
            20 => b_find(args),
            21 => b_abs(args),
            22 => min_max("min", args, true),
            23 => min_max("max", args, false),
            24 => float_unary("floor", args, f64::floor),
            25 => float_unary("ceil", args, f64::ceil),
            26 => float_unary("round", args, f64::round),
            27 => b_sqrt(args),
            28 => b_pow(args),
            29 => b_time_ms(args),
            30 => b_eprint(args),
            31 => b_env(args),
            _ => Err(format!("unknown builtin id {}", id)),
        };
    }
    let Some(&(m, rel)) = dispatch_table().get(idx - NAMES.len()) else {
        return Err(format!("unknown builtin id {}", id));
    };
    match m {
        ExtMod::Map => crate::builtins_map::call_slice(rel, args),
        ExtMod::Encode => crate::builtins_encode::call_slice(rel, args),
        ExtMod::Json => crate::builtins_json::call_slice(rel, args),
        ExtMod::Crypto => crate::builtins_crypto::call_slice(rel, args),
        ExtMod::Mathx => crate::builtins_mathx::call_slice(rel, args),
        ExtMod::Io => crate::builtins_io::call_slice(rel, args),
        ExtMod::Re => crate::builtins_re::call_slice(rel, args),
        ExtMod::Fmtx => crate::builtins_fmtx::call_slice(rel, args),
        ExtMod::Path => crate::builtins_path::call_slice(rel, args),
        ExtMod::Time => crate::builtins_time::call_slice(rel, args),
        ExtMod::System => crate::builtins_system::call_slice(rel, args),
        ExtMod::Bits => crate::builtins_bits::call_slice(rel, args),
        ExtMod::Net => crate::builtins_net::call_slice(rel, args),
        ExtMod::Misc => crate::builtins_misc::call_slice(rel, args),
        ExtMod::Http => crate::builtins_http::call_slice(rel, args),
        ExtMod::Threads => crate::builtins_threads::call_slice(rel, args),
        ExtMod::Zip => crate::builtins_zip::call_slice(rel, args),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn arr_val(v: Vec<Value>) -> Value {
    Value::fast_array_from_vec(v)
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

fn need_str_ref<'a>(name: &str, v: &'a Value) -> Result<&'a str, String> {
    v.as_str_ref()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

fn need_fast_array<'a>(name: &str, v: &'a Value) -> Result<&'a RefCell<ArrayKind>, String> {
    v.as_fast_array()
        .ok_or_else(|| format!("{} expects an array, got {}", name, v.type_name()))
}

fn array_find_index(arr: &RefCell<ArrayKind>, needle: &Value) -> i64 {
    match &*arr.borrow() {
        ArrayKind::Empty => -1,
        ArrayKind::Ints(xs) => {
            if let Some(i) = needle.as_int() {
                xs.iter().position(|&x| x == i).map(|p| p as i64).unwrap_or(-1)
            } else if let Some(f) = needle.as_float() {
                xs.iter()
                    .position(|&x| (x as f64) == f)
                    .map(|p| p as i64)
                    .unwrap_or(-1)
            } else {
                -1
            }
        }
        ArrayKind::Floats(xs) => {
            if let Some(f) = needle.as_float() {
                xs.iter().position(|&x| x == f).map(|p| p as i64).unwrap_or(-1)
            } else if let Some(i) = needle.as_int() {
                let f = i as f64;
                xs.iter().position(|&x| x == f).map(|p| p as i64).unwrap_or(-1)
            } else {
                -1
            }
        }
        ArrayKind::Boxed(rc) => rc
            .borrow()
            .iter()
            .position(|x| x.eq_value(needle))
            .map(|p| p as i64)
            .unwrap_or(-1),
    }
}

// ---------------------------------------------------------------------------
// string builtins
// ---------------------------------------------------------------------------

fn b_split(args: &[Value]) -> Result<Value, String> {
    arity("split", args, 2)?;
    let s = need_str("split", &args[0])?;
    let sep = need_str("split", &args[1])?;
    if sep.is_empty() {
        return Err("split expects a non-empty separator".to_string());
    }
    let parts: Vec<Value> = s
        .as_str()
        .split(sep.as_str())
        .map(|p| str_val(p.to_string()))
        .collect();
    Ok(arr_val(parts))
}

fn b_join(args: &[Value]) -> Result<Value, String> {
    arity("join", args, 2)?;
    let arr = need_fast_array("join", &args[0])?;
    let sep = need_str_ref("join", &args[1])?;
    let out = match &*arr.borrow() {
        ArrayKind::Empty => String::new(),
        ArrayKind::Ints(xs) => {
            let mut s = String::with_capacity(xs.len() * (2 + sep.len()));
            for (idx, &x) in xs.iter().enumerate() {
                if idx > 0 {
                    s.push_str(sep);
                }
                let _ = write!(&mut s, "{}", x);
            }
            s
        }
        ArrayKind::Floats(xs) => {
            let mut s = String::with_capacity(xs.len() * (4 + sep.len()));
            for (idx, &f) in xs.iter().enumerate() {
                if idx > 0 {
                    s.push_str(sep);
                }
                if f.is_finite() && f == f.trunc() && f.abs() < 1e15 {
                    let _ = write!(&mut s, "{:.0}", f);
                } else {
                    let _ = write!(&mut s, "{}", f);
                }
            }
            s
        }
        ArrayKind::Boxed(rc) => {
            let v = rc.borrow();
            let parts: Vec<String> = v.iter().map(|x| x.display()).collect();
            parts.join(sep)
        }
    };
    Ok(str_val(out))
}

fn b_upper(args: &[Value]) -> Result<Value, String> {
    arity("upper", args, 1)?;
    let s = need_str("upper", &args[0])?;
    Ok(str_val(s.as_str().to_uppercase()))
}

fn b_lower(args: &[Value]) -> Result<Value, String> {
    arity("lower", args, 1)?;
    let s = need_str("lower", &args[0])?;
    Ok(str_val(s.as_str().to_lowercase()))
}

fn b_trim(args: &[Value]) -> Result<Value, String> {
    arity("trim", args, 1)?;
    let s = need_str("trim", &args[0])?;
    Ok(str_val(s.as_str().trim().to_string()))
}

fn b_replace(args: &[Value]) -> Result<Value, String> {
    arity("replace", args, 3)?;
    let s = need_str("replace", &args[0])?;
    let from = need_str("replace", &args[1])?;
    let to = need_str("replace", &args[2])?;
    Ok(str_val(s.as_str().replace(from.as_str(), to.as_str())))
}

fn b_contains(args: &[Value]) -> Result<Value, String> {
    arity("contains", args, 2)?;
    if let Some(hay) = args[0].as_str_ref() {
        let needle = need_str_ref("contains", &args[1])?;
        Ok(Value::Bool(hay.contains(needle)))
    } else if let Some(arr) = args[0].as_fast_array() {
        Ok(Value::Bool(array_find_index(arr, &args[1]) >= 0))
    } else {
        Err(format!(
            "contains expects a string or array, got {}",
            args[0].type_name()
        ))
    }
}

fn b_starts_with(args: &[Value]) -> Result<Value, String> {
    arity("starts_with", args, 2)?;
    let s = need_str("starts_with", &args[0])?;
    let prefix = need_str("starts_with", &args[1])?;
    Ok(Value::Bool(s.as_str().starts_with(prefix.as_str())))
}

fn b_ends_with(args: &[Value]) -> Result<Value, String> {
    arity("ends_with", args, 2)?;
    let s = need_str("ends_with", &args[0])?;
    let suffix = need_str("ends_with", &args[1])?;
    Ok(Value::Bool(s.as_str().ends_with(suffix.as_str())))
}

fn b_index_of(args: &[Value]) -> Result<Value, String> {
    arity("index_of", args, 2)?;
    if let Some(hay) = args[0].as_str_ref() {
        let needle = need_str_ref("index_of", &args[1])?;
        let idx = match hay.find(needle) {
            // Convert the byte offset reported by str::find into a char index.
            Some(byte_idx) => hay[..byte_idx].chars().count() as i64,
            None => -1,
        };
        Ok(Value::Int(idx))
    } else if let Some(arr) = args[0].as_fast_array() {
        Ok(Value::Int(array_find_index(arr, &args[1])))
    } else {
        Err(format!(
            "index_of expects a string or array, got {}",
            args[0].type_name()
        ))
    }
}

fn b_substr(args: &[Value]) -> Result<Value, String> {
    if args.len() != 2 && args.len() != 3 {
        return Err("substr expects 2 or 3 argument(s)".to_string());
    }
    let s = need_str("substr", &args[0])?;
    let start = need_int("substr", &args[1])?;
    let len: Option<i64> = if args.len() == 3 {
        Some(need_int("substr", &args[2])?)
    } else {
        None
    };

    let chars: Vec<char> = s.as_str().chars().collect();
    let n = chars.len() as i64;
    let raw_start = if start < 0 {
        n.saturating_add(start)
    } else {
        start
    };
    let si = raw_start.clamp(0, n);
    let ei = match len {
        None => n,
        Some(l) => {
            if l < 0 {
                return Ok(str_val(String::new()));
            }
            si.saturating_add(l).min(n)
        }
    };
    let out: String = chars[si as usize..ei as usize].iter().copied().collect();
    Ok(str_val(out))
}

fn b_chars(args: &[Value]) -> Result<Value, String> {
    arity("chars", args, 1)?;
    let s = need_str("chars", &args[0])?;
    let out: Vec<Value> = s.as_str().chars().map(|c| str_val(c.to_string())).collect();
    Ok(arr_val(out))
}

fn b_ord(args: &[Value]) -> Result<Value, String> {
    arity("ord", args, 1)?;
    let s = need_str("ord", &args[0])?;
    match s.as_str().chars().next() {
        Some(c) => Ok(Value::Int(c as u32 as i64)),
        None => Err("ord expects a non-empty string".to_string()),
    }
}

fn b_chr(args: &[Value]) -> Result<Value, String> {
    arity("chr", args, 1)?;
    let n = need_int("chr", &args[0])?;
    match u32::try_from(n).ok().and_then(char::from_u32) {
        Some(c) => Ok(str_val(c.to_string())),
        None => Err(format!("chr expects a valid Unicode codepoint, got {}", n)),
    }
}

fn b_repeat(args: &[Value]) -> Result<Value, String> {
    arity("repeat", args, 2)?;
    let s = need_str("repeat", &args[0])?;
    let n = need_int("repeat", &args[1])?;
    if n < 0 {
        return Err(format!("repeat expects a non-negative count, got {}", n));
    }
    Ok(str_val(s.as_str().repeat(n as usize)))
}

fn b_lines(args: &[Value]) -> Result<Value, String> {
    arity("lines", args, 1)?;
    let s = need_str("lines", &args[0])?;
    let text = s.as_str();
    if text.is_empty() {
        return Ok(arr_val(Vec::new()));
    }
    let mut parts: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        parts.pop();
    }
    let out: Vec<Value> = parts
        .iter()
        .map(|p| {
            let line = p.strip_suffix('\r').unwrap_or(p);
            str_val(line.to_string())
        })
        .collect();
    Ok(arr_val(out))
}

// ---------------------------------------------------------------------------
// array builtins
// ---------------------------------------------------------------------------

fn slice_bounds(len: usize, start: i64, end: Option<i64>) -> (usize, usize) {
    let n = len as i64;
    let raw_start = if start < 0 {
        n.saturating_add(start)
    } else {
        start
    };
    let a = raw_start.clamp(0, n);
    let raw_end = match end {
        None => n,
        Some(e) => {
            if e < 0 {
                n.saturating_add(e)
            } else {
                e
            }
        }
    };
    let b = raw_end.clamp(0, n);
    if b < a {
        (a as usize, a as usize)
    } else {
        (a as usize, b as usize)
    }
}

fn b_slice(args: &[Value]) -> Result<Value, String> {
    if args.len() != 2 && args.len() != 3 {
        return Err("slice expects 2 or 3 argument(s)".to_string());
    }
    let is_str = args[0].as_str_ref().is_some();
    let is_arr = args[0].as_fast_array().is_some();
    if !is_str && !is_arr {
        return Err(format!(
            "slice expects a string or array, got {}",
            args[0].type_name()
        ));
    }
    let start = need_int("slice", &args[1])?;
    let end: Option<i64> = if args.len() == 3 {
        Some(need_int("slice", &args[2])?)
    } else {
        None
    };

    if let Some(s) = args[0].as_str_ref() {
        let chars: Vec<char> = s.chars().collect();
        let (a, b) = slice_bounds(chars.len(), start, end);
        let out: String = chars[a..b].iter().copied().collect();
        Ok(str_val(out))
    } else {
        let arr = args[0].as_fast_array().expect("checked above");
        Ok(match &*arr.borrow() {
            ArrayKind::Empty => Value::fast_array_empty(),
            ArrayKind::Ints(v) => {
                let (a, b) = slice_bounds(v.len(), start, end);
                Value::fast_array_ints(v[a..b].to_vec())
            }
            ArrayKind::Floats(v) => {
                let (a, b) = slice_bounds(v.len(), start, end);
                Value::fast_array_floats(v[a..b].to_vec())
            }
            ArrayKind::Boxed(rc) => {
                let v = rc.borrow();
                let (a, b) = slice_bounds(v.len(), start, end);
                Value::fast_array_from_vec(v[a..b].to_vec())
            }
        })
    }
}

fn b_sort(args: &[Value]) -> Result<Value, String> {
    arity("sort", args, 1)?;
    let arr = need_fast_array("sort", &args[0])?;
    {
        match &mut *arr.borrow_mut() {
            ArrayKind::Empty => {}
            ArrayKind::Ints(v) => v.sort_unstable(),
            ArrayKind::Floats(v) => v.sort_unstable_by(|a, b| a.total_cmp(b)),
            ArrayKind::Boxed(rc) => {
                let mut v = rc.borrow_mut();
                let all_num = v.iter().all(|x| x.as_num().is_some());
                let all_str = !all_num && v.iter().all(|x| x.as_str_ref().is_some());
                if all_num {
                    v.sort_by(|a, b| {
                        let x = a.as_num().unwrap_or(0.0);
                        let y = b.as_num().unwrap_or(0.0);
                        x.total_cmp(&y)
                    });
                } else if all_str {
                    v.sort_by(|a, b| match (a.as_str_ref(), b.as_str_ref()) {
                        (Some(x), Some(y)) => x.cmp(y),
                        _ => Ordering::Equal,
                    });
                } else {
                    return Err("sort expects all numbers or all strings".to_string());
                }
            }
        }
    }
    Ok(args[0].clone())
}

fn b_reverse(args: &[Value]) -> Result<Value, String> {
    arity("reverse", args, 1)?;
    if let Some(s) = args[0].as_str_ref() {
        let out: String = s.chars().rev().collect();
        Ok(str_val(out))
    } else if let Some(arr) = args[0].as_fast_array() {
        Ok(match &*arr.borrow() {
            ArrayKind::Empty => Value::fast_array_empty(),
            ArrayKind::Ints(v) => Value::fast_array_ints(v.iter().rev().copied().collect()),
            ArrayKind::Floats(v) => Value::fast_array_floats(v.iter().rev().copied().collect()),
            ArrayKind::Boxed(rc) => {
                Value::fast_array_from_vec(rc.borrow().iter().rev().cloned().collect())
            }
        })
    } else {
        Err(format!(
            "reverse expects a string or array, got {}",
            args[0].type_name()
        ))
    }
}

fn b_sum(args: &[Value]) -> Result<Value, String> {
    arity("sum", args, 1)?;
    let arr = need_fast_array("sum", &args[0])?;
    match &*arr.borrow() {
        ArrayKind::Empty => Ok(Value::Int(0)),
        ArrayKind::Ints(v) => {
            let mut sum: i64 = 0;
            for &i in v {
                sum = sum.wrapping_add(i);
            }
            Ok(Value::Int(sum))
        }
        ArrayKind::Floats(v) => {
            let mut sum: f64 = 0.0;
            for &f in v {
                sum += f;
            }
            Ok(Value::Float(sum))
        }
        ArrayKind::Boxed(rc) => {
            let v = rc.borrow();
            let mut any_float = false;
            let mut int_sum: i64 = 0;
            let mut float_sum: f64 = 0.0;
            for item in v.iter() {
                if let Some(i) = item.as_int() {
                    int_sum = int_sum.wrapping_add(i);
                    float_sum += i as f64;
                } else if let Some(f) = item.as_float() {
                    any_float = true;
                    float_sum += f;
                } else {
                    return Err(format!(
                        "sum expects an array of numbers, got {}",
                        item.type_name()
                    ));
                }
            }
            if any_float {
                Ok(Value::Float(float_sum))
            } else {
                Ok(Value::Int(int_sum))
            }
        }
    }
}

fn b_find(args: &[Value]) -> Result<Value, String> {
    arity("find", args, 2)?;
    let arr = need_fast_array("find", &args[0])?;
    Ok(Value::Int(array_find_index(arr, &args[1])))
}

// ---------------------------------------------------------------------------
// math builtins
// ---------------------------------------------------------------------------

fn b_abs(args: &[Value]) -> Result<Value, String> {
    arity("abs", args, 1)?;
    if let Some(i) = args[0].as_int() {
        Ok(Value::Int(i.wrapping_abs()))
    } else if let Some(f) = args[0].as_float() {
        Ok(Value::Float(f.abs()))
    } else {
        Err(format!(
            "abs expects a number, got {}",
            args[0].type_name()
        ))
    }
}

fn min_max(name: &str, args: &[Value], want_min: bool) -> Result<Value, String> {
    if args.len() != 1 && args.len() != 2 {
        return Err(format!("{} expects 1 or 2 argument(s)", name));
    }
    if args.len() == 2 {
        let a = &args[0];
        let b = &args[1];
        let fa = need_num(name, a)?;
        let fb = need_num(name, b)?;
        if let (Some(ia), Some(ib)) = (a.as_int(), b.as_int()) {
            let r = if want_min { ia.min(ib) } else { ia.max(ib) };
            return Ok(Value::Int(r));
        }
        let ord = fa.total_cmp(&fb);
        let pick_a = if want_min {
            ord != Ordering::Greater
        } else {
            ord != Ordering::Less
        };
        return Ok(Value::Float(if pick_a { fa } else { fb }));
    }

    let arr = need_fast_array(name, &args[0])?;
    match &*arr.borrow() {
        ArrayKind::Empty => Err(format!("{} expects a non-empty array", name)),
        ArrayKind::Ints(v) => {
            if v.is_empty() {
                return Err(format!("{} expects a non-empty array", name));
            }
            let mut best = v[0];
            for &x in &v[1..] {
                if want_min {
                    if x < best {
                        best = x;
                    }
                } else if x > best {
                    best = x;
                }
            }
            Ok(Value::Int(best))
        }
        ArrayKind::Floats(v) => {
            if v.is_empty() {
                return Err(format!("{} expects a non-empty array", name));
            }
            let mut best = v[0];
            for &x in &v[1..] {
                let ord = x.total_cmp(&best);
                if (want_min && ord == Ordering::Less)
                    || (!want_min && ord == Ordering::Greater)
                {
                    best = x;
                }
            }
            Ok(Value::Float(best))
        }
        ArrayKind::Boxed(rc) => {
            let v = rc.borrow();
            if v.is_empty() {
                return Err(format!("{} expects a non-empty array", name));
            }
            let mut all_int = true;
            for item in v.iter() {
                if item.as_num().is_none() {
                    return Err(format!(
                        "{} expects a number, got {}",
                        name,
                        item.type_name()
                    ));
                }
                if item.as_int().is_none() {
                    all_int = false;
                }
            }
            let mut best = v[0].as_num().expect("validated numeric");
            let mut best_val = v[0].clone();
            for item in v.iter().skip(1) {
                let x = item.as_num().expect("validated numeric");
                let ord = x.total_cmp(&best);
                let better = if want_min {
                    ord == Ordering::Less
                } else {
                    ord == Ordering::Greater
                };
                if better {
                    best = x;
                    best_val = item.clone();
                }
            }
            if all_int {
                Ok(Value::Int(best_val.as_int().expect("all ints validated")))
            } else {
                Ok(Value::Float(best))
            }
        }
    }
}

fn float_unary(name: &str, args: &[Value], op: fn(f64) -> f64) -> Result<Value, String> {
    arity(name, args, 1)?;
    let x = need_num(name, &args[0])?;
    Ok(Value::Float(op(x)))
}

fn b_sqrt(args: &[Value]) -> Result<Value, String> {
    arity("sqrt", args, 1)?;
    let x = need_num("sqrt", &args[0])?;
    if x < 0.0 {
        return Err("sqrt of negative number".to_string());
    }
    Ok(Value::Float(x.sqrt()))
}

fn b_pow(args: &[Value]) -> Result<Value, String> {
    arity("pow", args, 2)?;
    let a = &args[0];
    let b = &args[1];
    let fa = need_num("pow", a)?;
    let fb = need_num("pow", b)?;
    if let (Some(ia), Some(ib)) = (a.as_int(), b.as_int()) {
        if ib >= 0 {
            return Ok(Value::Int(ia.wrapping_pow(ib as u32)));
        }
    }
    Ok(Value::Float(fa.powf(fb)))
}

// ---------------------------------------------------------------------------
// misc builtins
// ---------------------------------------------------------------------------

fn b_time_ms(args: &[Value]) -> Result<Value, String> {
    arity("time_ms", args, 0)?;
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => Ok(Value::Int(d.as_millis() as i64)),
        Err(e) => Err(format!("time_ms failed: {}", e)),
    }
}

fn b_eprint(args: &[Value]) -> Result<Value, String> {
    arity("eprint", args, 1)?;
    eprintln!("{}", args[0].display());
    Ok(Value::Nil)
}

fn b_env(args: &[Value]) -> Result<Value, String> {
    arity("env", args, 1)?;
    crate::capabilities::check(crate::capabilities::Perm::EnvRead, "env")?;
    let name = need_str("env", &args[0])?;
    match std::env::var(name.as_str()) {
        Ok(value) => Ok(str_val(value)),
        Err(_) => Ok(Value::Nil),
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
    fn f(x: f64) -> Value {
        Value::Float(x)
    }
    fn arr(xs: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(xs)))
    }
    fn id_of(name: &str) -> u8 {
        let idx = names()
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered in names()", name));
        FIRST_ID + idx as u8
    }
    fn c(name: &str, args: Vec<Value>) -> Result<Value, String> {
        call(id_of(name), args)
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
    fn flt(v: &Value) -> f64 {
        v.as_float().expect("expected float")
    }
    fn boolean(v: &Value) -> bool {
        v.as_bool().expect("expected bool")
    }
    fn list(v: &Value) -> Vec<Value> {
        v.as_array().expect("expected array").borrow().clone()
    }
    fn strs(v: &Value) -> Vec<String> {
        list(v).iter().map(text).collect()
    }
    fn ints(v: &Value) -> Vec<i64> {
        list(v).iter().map(int).collect()
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned_unique_complete() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        let expected_len = 32
            + crate::builtins_map::names().len()
            + crate::builtins_encode::names().len()
            + crate::builtins_json::names().len()
            + crate::builtins_crypto::names().len()
            + crate::builtins_mathx::names().len()
            + crate::builtins_io::names().len()
            + crate::builtins_re::names().len()
            + crate::builtins_fmtx::names().len()
            + crate::builtins_path::names().len()
            + crate::builtins_time::names().len()
            + crate::builtins_system::names().len()
            + crate::builtins_bits::names().len()
            + crate::builtins_net::names().len()
            + crate::builtins_misc::names().len()
            + crate::builtins_http::names().len()
            + crate::builtins_threads::names().len()
            + crate::builtins_zip::names().len();
        assert_eq!(
            ns.len(),
            expected_len,
            "expected 32 core + extension module builtins"
        );
        assert_eq!(expected_len, 192, "expected 192 extended builtins total");
        assert!(FIRST_ID as usize + ns.len() <= 256, "builtin ids overflow u8");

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
                matches!(
                    d.category,
                    "string" | "array" | "math" | "misc" | "map" | "encoding" | "json" | "crypto" | "random" | "io" | "regex" | "format" | "path" | "time" | "system" | "bits" | "net" | "text" | "http" | "concurrency" | "archive"
                ),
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
            "split",
            "join",
            "upper",
            "lower",
            "trim",
            "replace",
            "contains",
            "starts_with",
            "ends_with",
            "index_of",
            "substr",
            "chars",
            "ord",
            "chr",
            "repeat",
            "lines",
            "slice",
            "sort",
            "reverse",
            "sum",
            "find",
            "abs",
            "min",
            "max",
            "floor",
            "ceil",
            "round",
            "sqrt",
            "pow",
            "time_ms",
            "eprint",
            "env",
        ]
        .into_iter()
        .collect();
        let mut expected = expected;
        for m in [
            crate::builtins_map::names(),
            crate::builtins_encode::names(),
            crate::builtins_json::names(),
            crate::builtins_crypto::names(),
            crate::builtins_mathx::names(),
            crate::builtins_io::names(),
            crate::builtins_re::names(),
            crate::builtins_fmtx::names(),
            crate::builtins_path::names(),
            crate::builtins_time::names(),
            crate::builtins_system::names(),
            crate::builtins_bits::names(),
            crate::builtins_net::names(),
            crate::builtins_misc::names(),
            crate::builtins_http::names(),
            crate::builtins_threads::names(),
            crate::builtins_zip::names(),
        ] {
            for &n in m {
                expected.insert(n);
            }
        }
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
            "split", "join", "upper", "lower", "trim", "replace", "contains", "starts_with",
            "ends_with", "index_of", "substr", "chars", "ord", "chr", "repeat", "lines",
        ] {
            assert_eq!(cat(n), "string", "category of {}", n);
        }
        for n in ["slice", "sort", "reverse", "sum", "find"] {
            assert_eq!(cat(n), "array", "category of {}", n);
        }
        for n in [
            "abs", "min", "max", "floor", "ceil", "round", "sqrt", "pow",
        ] {
            assert_eq!(cat(n), "math", "category of {}", n);
        }
        for n in ["time_ms", "eprint", "env"] {
            assert_eq!(cat(n), "misc", "category of {}", n);
        }
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(
            call(FIRST_ID - 1, vec![]).unwrap_err(),
            "unknown builtin id 9"
        );
        assert_eq!(call(0, vec![]).unwrap_err(), "unknown builtin id 0");
        let past = FIRST_ID + names().len() as u8;
        assert_eq!(
            call(past, vec![]).unwrap_err(),
            format!("unknown builtin id {}", past)
        );
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");

        // Every core builtin reports its own name on wrong arity (zero args).
        // time_ms takes 0 args, so it is probed with one arg instead.
        // Extension modules (map/encode/json/crypto/mathx) carry their own
        // arity tests in-module; they are not probed here.
        for &n in NAMES {
            if n == "time_ms" {
                let e = err(n, vec![Value::Nil]);
                assert!(
                    e.contains("time_ms") && e.contains("expects 0 argument(s)"),
                    "{}",
                    e
                );
                continue;
            }
            let e = err(n, vec![]);
            assert!(
                e.starts_with(n),
                "zero-arg error for '{}' should start with its name, got: {}",
                n,
                e
            );
            assert!(e.contains(" expects "), "error for '{}' lacks 'expects': {}", n, e);
        }
    }

    // ----- string -----------------------------------------------------------

    #[test]
    fn split_builtin() {
        assert_eq!(strs(&ok("split", vec![s("a,b,c"), s(",")])), vec!["a", "b", "c"]);
        assert_eq!(strs(&ok("split", vec![s("a,,b"), s(",")])), vec!["a", "", "b"]);
        assert_eq!(strs(&ok("split", vec![s("abc"), s(",")])), vec!["abc"]);
        assert_eq!(strs(&ok("split", vec![s(""), s(",")])), vec![""]);
        assert_eq!(strs(&ok("split", vec![s(","), s(",")])), vec!["", ""]);
        assert_eq!(strs(&ok("split", vec![s("a::b"), s("::")])), vec!["a", "b"]);
        assert_eq!(strs(&ok("split", vec![s("héllo"), s("é")])), vec!["h", "llo"]);
        assert_eq!(
            err("split", vec![s("abc"), s("")]),
            "split expects a non-empty separator"
        );
        assert_eq!(
            err("split", vec![i(1), s(",")]),
            "split expects a string, got int"
        );
        assert_eq!(
            err("split", vec![s("abc"), i(2)]),
            "split expects a string, got int"
        );
        assert_eq!(err("split", vec![s("abc")]), "split expects 2 argument(s)");
    }

    #[test]
    fn join_builtin() {
        assert_eq!(
            text(&ok("join", vec![arr(vec![s("a"), s("b"), s("c")]), s("-")])),
            "a-b-c"
        );
        assert_eq!(text(&ok("join", vec![arr(vec![]), s(",")])), "");
        assert_eq!(
            text(&ok(
                "join",
                vec![
                    arr(vec![i(1), f(2.5), Value::Bool(true), Value::Nil]),
                    s(",")
                ]
            )),
            "1,2.5,true,nil"
        );
        // display() conversion for nested arrays and integral floats
        assert_eq!(
            text(&ok("join", vec![arr(vec![arr(vec![i(1), i(2)]), f(2.0)]), s("|")])),
            "[1, 2]|2"
        );
        assert_eq!(
            err("join", vec![s("nope"), s(",")]),
            "join expects an array, got string"
        );
        assert_eq!(
            err("join", vec![arr(vec![]), i(0)]),
            "join expects a string, got int"
        );
        assert_eq!(err("join", vec![arr(vec![])]), "join expects 2 argument(s)");
    }

    #[test]
    fn case_and_trim_builtins() {
        assert_eq!(text(&ok("upper", vec![s("héllo wörld")])), "HÉLLO WÖRLD");
        assert_eq!(text(&ok("upper", vec![s("")])), "");
        assert_eq!(err("upper", vec![i(1)]), "upper expects a string, got int");
        assert_eq!(err("upper", vec![s("a"), s("b")]), "upper expects 1 argument(s)");

        assert_eq!(text(&ok("lower", vec![s("AbC")])), "abc");
        assert_eq!(text(&ok("lower", vec![s("É")])), "é");
        assert_eq!(
            err("lower", vec![Value::Nil]),
            "lower expects a string, got nil"
        );

        assert_eq!(text(&ok("trim", vec![s("  hi \t\r\n")])), "hi");
        assert_eq!(text(&ok("trim", vec![s("nospace")])), "nospace");
        assert_eq!(text(&ok("trim", vec![s("   ")])), "");
        assert_eq!(
            err("trim", vec![Value::Bool(true)]),
            "trim expects a string, got bool"
        );
        assert_eq!(err("trim", vec![]), "trim expects 1 argument(s)");
    }

    #[test]
    fn replace_builtin() {
        assert_eq!(
            text(&ok("replace", vec![s("a-b-a"), s("a"), s("X")])),
            "X-b-X"
        );
        assert_eq!(text(&ok("replace", vec![s("aaa"), s("aa"), s("b")])), "ba");
        assert_eq!(
            text(&ok("replace", vec![s("abc"), s("z"), s("y")])),
            "abc"
        );
        assert_eq!(text(&ok("replace", vec![s("abc"), s("b"), s("")])), "ac");
        assert_eq!(
            err("replace", vec![s("a"), s("a")]),
            "replace expects 3 argument(s)"
        );
        assert_eq!(
            err("replace", vec![s("a"), i(1), s("b")]),
            "replace expects a string, got int"
        );
        assert_eq!(
            err("replace", vec![s("a"), s("b"), Value::Nil]),
            "replace expects a string, got nil"
        );
    }

    #[test]
    fn search_predicates() {
        // contains: string haystack
        assert!(boolean(&ok("contains", vec![s("hello"), s("ell")])));
        assert!(!boolean(&ok("contains", vec![s("hello"), s("xyz")])));
        assert!(boolean(&ok("contains", vec![s("hello"), s("")])));
        assert!(!boolean(&ok("contains", vec![s(""), s("a")])));
        assert!(boolean(&ok("contains", vec![s("héllo"), s("él")])));
        // contains: array haystack
        assert!(boolean(&ok(
            "contains",
            vec![arr(vec![i(1), i(2), s("x")]), s("x")]
        )));
        assert!(boolean(&ok("contains", vec![arr(vec![i(1), i(2)]), f(2.0)])));
        assert!(!boolean(&ok("contains", vec![arr(vec![i(1), i(2)]), i(3)])));
        assert!(!boolean(&ok("contains", vec![arr(vec![]), Value::Nil])));
        assert_eq!(
            err("contains", vec![s("abc"), i(1)]),
            "contains expects a string, got int"
        );
        assert_eq!(
            err("contains", vec![i(5), i(1)]),
            "contains expects a string or array, got int"
        );
        assert_eq!(
            err("contains", vec![s("abc")]),
            "contains expects 2 argument(s)"
        );

        // starts_with / ends_with
        assert!(boolean(&ok("starts_with", vec![s("hello"), s("he")])));
        assert!(!boolean(&ok("starts_with", vec![s("hello"), s("lo")])));
        assert!(boolean(&ok("starts_with", vec![s("hi"), s("")])));
        assert!(boolean(&ok("starts_with", vec![s(""), s("")])));
        assert!(!boolean(&ok("starts_with", vec![s(""), s("a")])));
        assert!(boolean(&ok("ends_with", vec![s("hello"), s("lo")])));
        assert!(!boolean(&ok("ends_with", vec![s("hello"), s("he")])));
        assert!(boolean(&ok("ends_with", vec![s("hello"), s("")])));
        assert_eq!(
            err("starts_with", vec![s("hello"), i(1)]),
            "starts_with expects a string, got int"
        );
        assert_eq!(
            err("ends_with", vec![i(1), s("x")]),
            "ends_with expects a string, got int"
        );
        assert_eq!(
            err("starts_with", vec![s("x")]),
            "starts_with expects 2 argument(s)"
        );
    }

    #[test]
    fn index_of_builtin() {
        assert_eq!(int(&ok("index_of", vec![s("hello"), s("l")])), 2);
        assert_eq!(int(&ok("index_of", vec![s("hello"), s("z")])), -1);
        assert_eq!(int(&ok("index_of", vec![s("hello"), s("")])), 0);
        assert_eq!(int(&ok("index_of", vec![s(""), s("")])), 0);
        assert_eq!(int(&ok("index_of", vec![s(""), s("a")])), -1);
        // char indices, not byte indices: "héllo" has 'l' at char 2 (byte 3)
        assert_eq!(int(&ok("index_of", vec![s("héllo"), s("l")])), 2);
        assert_eq!(int(&ok("index_of", vec![s("héllo"), s("é")])), 1);
        assert_eq!(int(&ok("index_of", vec![s("héllo"), s("lo")])), 3);
        assert_eq!(int(&ok("index_of", vec![s("😀x😀"), s("x")])), 1);
        assert_eq!(int(&ok("index_of", vec![s("😀x😀"), s("😀")])), 0);
        // array form
        assert_eq!(
            int(&ok(
                "index_of",
                vec![arr(vec![i(10), i(20), i(30)]), i(20)]
            )),
            1
        );
        assert_eq!(
            int(&ok("index_of", vec![arr(vec![i(10), i(20)]), i(99)])),
            -1
        );
        assert_eq!(
            int(&ok("index_of", vec![arr(vec![s("a"), s("b")]), s("b")])),
            1
        );
        assert_eq!(int(&ok("index_of", vec![arr(vec![]), Value::Nil])), -1);
        assert_eq!(
            err("index_of", vec![s("abc"), i(1)]),
            "index_of expects a string, got int"
        );
        assert_eq!(
            err("index_of", vec![Value::Bool(true), i(1)]),
            "index_of expects a string or array, got bool"
        );
        assert_eq!(
            err("index_of", vec![s("abc")]),
            "index_of expects 2 argument(s)"
        );
    }

    #[test]
    fn substr_builtin() {
        assert_eq!(text(&ok("substr", vec![s("hello"), i(1), i(3)])), "ell");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(1)])), "ello");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(-1)])), "o");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(-2)])), "lo");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(-2), i(1)])), "l");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(-100)])), "hello");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(10)])), "");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(10), i(3)])), "");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(1), i(-1)])), "");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(0), i(0)])), "");
        assert_eq!(text(&ok("substr", vec![s("hello"), i(1), i(100)])), "ello");
        assert_eq!(text(&ok("substr", vec![s("héllo"), i(1), i(2)])), "él");
        assert_eq!(
            text(&ok("substr", vec![s("hello"), i(-1), i(i64::MAX)])),
            "o"
        );
        assert_eq!(text(&ok("substr", vec![s(""), i(0)])), "");
        assert_eq!(
            err("substr", vec![s("hello")]),
            "substr expects 2 or 3 argument(s)"
        );
        assert_eq!(
            err("substr", vec![s("hello"), i(0), i(1), i(2)]),
            "substr expects 2 or 3 argument(s)"
        );
        assert_eq!(
            err("substr", vec![i(5), i(0)]),
            "substr expects a string, got int"
        );
        assert_eq!(
            err("substr", vec![s("hello"), s("1")]),
            "substr expects an int, got string"
        );
        assert_eq!(
            err("substr", vec![s("hello"), i(0), s("1")]),
            "substr expects an int, got string"
        );
    }

    #[test]
    fn chars_ord_chr_builtins() {
        assert_eq!(
            strs(&ok("chars", vec![s("héllo")])),
            vec!["h", "é", "l", "l", "o"]
        );
        assert_eq!(strs(&ok("chars", vec![s("😀a")])), vec!["😀", "a"]);
        assert_eq!(strs(&ok("chars", vec![s("")])), Vec::<String>::new());
        assert_eq!(err("chars", vec![i(1)]), "chars expects a string, got int");
        assert_eq!(err("chars", vec![]), "chars expects 1 argument(s)");

        assert_eq!(int(&ok("ord", vec![s("A")])), 65);
        assert_eq!(int(&ok("ord", vec![s("é")])), 233);
        assert_eq!(int(&ok("ord", vec![s("😀")])), 128512);
        assert_eq!(int(&ok("ord", vec![s("abc")])), 97);
        assert_eq!(err("ord", vec![s("")]), "ord expects a non-empty string");
        assert_eq!(err("ord", vec![i(65)]), "ord expects a string, got int");
        assert_eq!(err("ord", vec![]), "ord expects 1 argument(s)");

        assert_eq!(text(&ok("chr", vec![i(65)])), "A");
        assert_eq!(text(&ok("chr", vec![i(233)])), "é");
        assert_eq!(text(&ok("chr", vec![i(128512)])), "😀");
        assert_eq!(text(&ok("chr", vec![i(0)])), "\0");
        assert_eq!(
            err("chr", vec![i(-1)]),
            "chr expects a valid Unicode codepoint, got -1"
        );
        assert_eq!(
            err("chr", vec![i(0x11_0000)]),
            "chr expects a valid Unicode codepoint, got 1114112"
        );
        assert_eq!(
            err("chr", vec![i(0xD800)]),
            "chr expects a valid Unicode codepoint, got 55296"
        );
        assert_eq!(err("chr", vec![s("A")]), "chr expects an int, got string");
        assert_eq!(err("chr", vec![]), "chr expects 1 argument(s)");

        // ord/chr roundtrip across the BMP, astral plane, and boundaries
        for cp in [0i64, 9, 32, 65, 97, 233, 0x20AC, 0x1F600, 0x10FFFF] {
            let ch = ok("chr", vec![i(cp)]);
            assert_eq!(int(&ok("ord", vec![ch])), cp, "roundtrip for {}", cp);
        }
    }

    #[test]
    fn repeat_builtin() {
        assert_eq!(text(&ok("repeat", vec![s("ab"), i(3)])), "ababab");
        assert_eq!(text(&ok("repeat", vec![s("x"), i(0)])), "");
        assert_eq!(text(&ok("repeat", vec![s(""), i(100)])), "");
        assert_eq!(text(&ok("repeat", vec![s("é"), i(2)])), "éé");
        assert_eq!(
            err("repeat", vec![s("x"), i(-1)]),
            "repeat expects a non-negative count, got -1"
        );
        assert_eq!(
            err("repeat", vec![s("x"), s("2")]),
            "repeat expects an int, got string"
        );
        assert_eq!(
            err("repeat", vec![i(1), i(2)]),
            "repeat expects a string, got int"
        );
        assert_eq!(err("repeat", vec![s("x")]), "repeat expects 2 argument(s)");
    }

    #[test]
    fn lines_builtin() {
        assert_eq!(strs(&ok("lines", vec![s("")])), Vec::<String>::new());
        assert_eq!(strs(&ok("lines", vec![s("a")])), vec!["a"]);
        assert_eq!(strs(&ok("lines", vec![s("a\n")])), vec!["a"]);
        assert_eq!(strs(&ok("lines", vec![s("a\nb")])), vec!["a", "b"]);
        assert_eq!(strs(&ok("lines", vec![s("a\n\nb")])), vec!["a", "", "b"]);
        assert_eq!(strs(&ok("lines", vec![s("a\n\n")])), vec!["a", ""]);
        assert_eq!(strs(&ok("lines", vec![s("\n")])), vec![""]);
        assert_eq!(strs(&ok("lines", vec![s("a\r\nb\r\n")])), vec!["a", "b"]);
        assert_eq!(
            strs(&ok("lines", vec![s("a\r\n\r\nb")])),
            vec!["a", "", "b"]
        );
        assert_eq!(
            strs(&ok("lines", vec![s("héllo\nwörld")])),
            vec!["héllo", "wörld"]
        );
        assert_eq!(err("lines", vec![i(1)]), "lines expects a string, got int");
        assert_eq!(err("lines", vec![]), "lines expects 1 argument(s)");
    }

    // ----- array ------------------------------------------------------------

    #[test]
    fn slice_builtin() {
        assert_eq!(text(&ok("slice", vec![s("hello"), i(1)])), "ello");
        assert_eq!(text(&ok("slice", vec![s("hello"), i(1), i(3)])), "el");
        assert_eq!(text(&ok("slice", vec![s("hello"), i(-2)])), "lo");
        assert_eq!(text(&ok("slice", vec![s("hello"), i(1), i(-1)])), "ell");
        assert_eq!(
            text(&ok("slice", vec![s("hello"), i(-100), i(100)])),
            "hello"
        );
        assert_eq!(text(&ok("slice", vec![s("hello"), i(4), i(2)])), "");
        assert_eq!(text(&ok("slice", vec![s("hello"), i(99)])), "");
        assert_eq!(text(&ok("slice", vec![s("héllo"), i(1), i(3)])), "él");
        assert_eq!(text(&ok("slice", vec![s("hello"), i(-1), i(-5)])), "");
        assert_eq!(text(&ok("slice", vec![s(""), i(0)])), "");

        let src = arr(vec![i(1), i(2), i(3), i(4)]);
        let cut = ok("slice", vec![src.clone(), i(1), i(3)]);
        assert_eq!(ints(&cut), vec![2, 3]);
        assert_eq!(ints(&src), vec![1, 2, 3, 4]);
        assert_eq!(ints(&ok("slice", vec![src.clone(), i(-1)])), vec![4]);
        assert_eq!(
            ints(&ok("slice", vec![src.clone(), i(-100), i(100)])),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            ints(&ok("slice", vec![arr(vec![]), i(0)])),
            Vec::<i64>::new()
        );
        // result is a new array allocation, original is untouched
        assert!(!Rc::ptr_eq(
            &src.as_array().unwrap(),
            &cut.as_array().unwrap()
        ));

        assert_eq!(
            err("slice", vec![i(5), i(0)]),
            "slice expects a string or array, got int"
        );
        assert_eq!(
            err("slice", vec![s("hello"), s("1")]),
            "slice expects an int, got string"
        );
        assert_eq!(
            err("slice", vec![s("hello")]),
            "slice expects 2 or 3 argument(s)"
        );
        assert_eq!(
            err("slice", vec![s("hello"), i(0), i(1), i(2)]),
            "slice expects 2 or 3 argument(s)"
        );
    }

    #[test]
    fn sort_builtin() {
        // in place and returns the same array
        let a = arr(vec![i(3), i(1), i(2)]);
        let out = ok("sort", vec![a.clone()]);
        assert_eq!(ints(&a), vec![1, 2, 3]);
        assert_eq!(ints(&out), vec![1, 2, 3]);
        assert!(Rc::ptr_eq(
            &a.as_array().unwrap(),
            &out.as_array().unwrap()
        ));

        // mixed int/float sorts numerically and preserves element types
        let mix = arr(vec![f(2.5), i(3), i(1), f(-0.5)]);
        ok("sort", vec![mix.clone()]);
        let got = list(&mix);
        let nums: Vec<f64> = got.iter().map(|v| v.as_num().unwrap()).collect();
        assert_eq!(nums, vec![-0.5, 1.0, 2.5, 3.0]);
        assert_eq!(int(&got[1]), 1);
        assert_eq!(int(&got[3]), 3);

        // strings
        let words = arr(vec![s("banana"), s("apple"), s("cherry")]);
        ok("sort", vec![words.clone()]);
        assert_eq!(strs(&words), vec!["apple", "banana", "cherry"]);

        // empty is a no-op
        let empty = arr(vec![]);
        ok("sort", vec![empty.clone()]);
        assert_eq!(list(&empty).len(), 0);

        // errors, and a failed sort leaves the array untouched
        let bad = arr(vec![i(1), s("a")]);
        assert_eq!(
            err("sort", vec![bad.clone()]),
            "sort expects all numbers or all strings"
        );
        assert_eq!(list(&bad).len(), 2);
        assert_eq!(int(&list(&bad)[0]), 1);

        assert_eq!(
            err("sort", vec![arr(vec![Value::Bool(true)])]),
            "sort expects all numbers or all strings"
        );
        assert_eq!(
            err("sort", vec![arr(vec![i(1), Value::Nil])]),
            "sort expects all numbers or all strings"
        );
        assert_eq!(err("sort", vec![i(1)]), "sort expects an array, got int");
        assert_eq!(err("sort", vec![]), "sort expects 1 argument(s)");
    }

    #[test]
    fn reverse_builtin() {
        assert_eq!(text(&ok("reverse", vec![s("héllo")])), "olléh");
        assert_eq!(text(&ok("reverse", vec![s("")])), "");
        assert_eq!(text(&ok("reverse", vec![s("ab")])), "ba");

        let src = arr(vec![i(1), i(2), i(3)]);
        let rev = ok("reverse", vec![src.clone()]);
        assert_eq!(ints(&rev), vec![3, 2, 1]);
        assert_eq!(ints(&src), vec![1, 2, 3]); // non-mutating
        assert!(!Rc::ptr_eq(
            &src.as_array().unwrap(),
            &rev.as_array().unwrap()
        ));
        assert_eq!(
            ints(&ok("reverse", vec![arr(vec![])])),
            Vec::<i64>::new()
        );
        assert_eq!(
            err("reverse", vec![i(1)]),
            "reverse expects a string or array, got int"
        );
        assert_eq!(err("reverse", vec![]), "reverse expects 1 argument(s)");
    }

    #[test]
    fn sum_builtin() {
        assert_eq!(int(&ok("sum", vec![arr(vec![i(1), i(2), i(3)])])), 6);
        assert_eq!(int(&ok("sum", vec![arr(vec![])])), 0);
        assert_eq!(
            flt(&ok("sum", vec![arr(vec![i(1), f(2.5), i(3)])])),
            6.5
        );
        assert_eq!(flt(&ok("sum", vec![arr(vec![f(2.0), f(3.0)])])), 5.0);
        // int overflow wraps
        let wrapped = ok("sum", vec![arr(vec![i(i64::MAX), i(1)])]);
        assert_eq!(int(&wrapped), i64::MIN);
        assert_eq!(
            err("sum", vec![arr(vec![i(1), s("x")])]),
            "sum expects an array of numbers, got string"
        );
        assert_eq!(
            err("sum", vec![arr(vec![Value::Nil])]),
            "sum expects an array of numbers, got nil"
        );
        assert_eq!(err("sum", vec![s("x")]), "sum expects an array, got string");
        assert_eq!(err("sum", vec![]), "sum expects 1 argument(s)");
    }

    #[test]
    fn find_builtin() {
        assert_eq!(int(&ok("find", vec![arr(vec![i(1), i(2), i(3)]), i(2)])), 1);
        assert_eq!(
            int(&ok("find", vec![arr(vec![i(1), i(2), i(3)]), i(9)])),
            -1
        );
        // eq_value: int 1 equals float 1.0
        assert_eq!(int(&ok("find", vec![arr(vec![i(1)]), f(1.0)])), 0);
        assert_eq!(
            int(&ok("find", vec![arr(vec![s("a"), s("b")]), s("b")])),
            1
        );
        assert_eq!(int(&ok("find", vec![arr(vec![]), Value::Nil])), -1);
        // deep array equality through eq_value
        let nested = arr(vec![i(1), i(2)]);
        assert_eq!(
            int(&ok(
                "find",
                vec![arr(vec![nested.clone(), arr(vec![i(9)])]), nested]
            )),
            0
        );
        assert_eq!(
            err("find", vec![s("abc"), s("a")]),
            "find expects an array, got string"
        );
        assert_eq!(err("find", vec![arr(vec![])]), "find expects 2 argument(s)");
    }

    // ----- math -------------------------------------------------------------

    #[test]
    fn abs_builtin() {
        assert_eq!(int(&ok("abs", vec![i(-5)])), 5);
        assert_eq!(int(&ok("abs", vec![i(7)])), 7);
        assert_eq!(int(&ok("abs", vec![i(i64::MIN)])), i64::MIN); // wrapping_abs
        assert_eq!(flt(&ok("abs", vec![f(-2.5)])), 2.5);
        assert_eq!(flt(&ok("abs", vec![f(1.5)])), 1.5);
        assert_eq!(err("abs", vec![s("x")]), "abs expects a number, got string");
        assert_eq!(
            err("abs", vec![Value::Bool(false)]),
            "abs expects a number, got bool"
        );
        assert_eq!(err("abs", vec![]), "abs expects 1 argument(s)");
    }

    #[test]
    fn min_max_builtins() {
        // two-arg int form -> int
        assert_eq!(int(&ok("min", vec![i(3), i(5)])), 3);
        assert_eq!(int(&ok("max", vec![i(3), i(5)])), 5);
        assert_eq!(int(&ok("min", vec![i(-1), i(-2)])), -2);
        assert_eq!(int(&ok("max", vec![i(-1), i(-2)])), -1);
        // int/float mix -> float result
        assert_eq!(flt(&ok("min", vec![i(3), f(2.5)])), 2.5);
        assert_eq!(flt(&ok("max", vec![i(3), f(2.5)])), 3.0);
        assert_eq!(flt(&ok("min", vec![f(1.5), f(2.5)])), 1.5);
        assert_eq!(flt(&ok("max", vec![f(1.5), f(2.5)])), 2.5);
        // array forms
        assert_eq!(int(&ok("min", vec![arr(vec![i(4), i(2), i(8)])])), 2);
        assert_eq!(int(&ok("max", vec![arr(vec![i(4), i(2), i(8)])])), 8);
        assert_eq!(flt(&ok("min", vec![arr(vec![f(4.5), i(2), i(8)])])), 2.0);
        assert_eq!(flt(&ok("max", vec![arr(vec![f(4.5), i(2), i(8)])])), 8.0);
        assert_eq!(int(&ok("min", vec![arr(vec![i(7)])])), 7);
        assert_eq!(int(&ok("max", vec![arr(vec![i(7)])])), 7);
        // errors
        assert_eq!(err("min", vec![arr(vec![])]), "min expects a non-empty array");
        assert_eq!(err("max", vec![arr(vec![])]), "max expects a non-empty array");
        assert_eq!(
            err("min", vec![arr(vec![s("a")])]),
            "min expects a number, got string"
        );
        assert_eq!(
            err("max", vec![i(1), s("a")]),
            "max expects a number, got string"
        );
        assert_eq!(
            err("min", vec![s("a"), i(1)]),
            "min expects a number, got string"
        );
        assert_eq!(err("min", vec![]), "min expects 1 or 2 argument(s)");
        assert_eq!(
            err("max", vec![i(1), i(2), i(3)]),
            "max expects 1 or 2 argument(s)"
        );
        assert_eq!(err("min", vec![i(1)]), "min expects an array, got int");
    }

    #[test]
    fn rounding_builtins() {
        assert_eq!(flt(&ok("floor", vec![f(2.7)])), 2.0);
        assert_eq!(flt(&ok("floor", vec![f(-2.1)])), -3.0);
        assert_eq!(flt(&ok("floor", vec![i(3)])), 3.0);
        assert_eq!(flt(&ok("floor", vec![i(-4)])), -4.0);
        assert_eq!(flt(&ok("ceil", vec![f(2.1)])), 3.0);
        assert_eq!(flt(&ok("ceil", vec![f(-2.7)])), -2.0);
        assert_eq!(flt(&ok("ceil", vec![i(3)])), 3.0);
        assert_eq!(flt(&ok("round", vec![f(2.5)])), 3.0);
        assert_eq!(flt(&ok("round", vec![f(-2.5)])), -3.0);
        assert_eq!(flt(&ok("round", vec![f(2.4)])), 2.0);
        assert_eq!(flt(&ok("round", vec![f(2.6)])), 3.0);
        assert_eq!(flt(&ok("round", vec![i(7)])), 7.0);
        for name in ["floor", "ceil", "round"] {
            assert_eq!(
                err(name, vec![s("x")]),
                format!("{} expects a number, got string", name)
            );
            assert_eq!(
                err(name, vec![]),
                format!("{} expects 1 argument(s)", name)
            );
        }
    }

    #[test]
    fn sqrt_pow_builtins() {
        assert_eq!(flt(&ok("sqrt", vec![i(9)])), 3.0);
        assert_eq!(flt(&ok("sqrt", vec![f(2.25)])), 1.5);
        assert_eq!(flt(&ok("sqrt", vec![i(0)])), 0.0);
        assert_eq!(flt(&ok("sqrt", vec![f(0.0)])), 0.0);
        assert_eq!(err("sqrt", vec![i(-4)]), "sqrt of negative number");
        assert_eq!(err("sqrt", vec![f(-0.5)]), "sqrt of negative number");
        assert_eq!(
            err("sqrt", vec![s("9")]),
            "sqrt expects a number, got string"
        );
        assert_eq!(err("sqrt", vec![]), "sqrt expects 1 argument(s)");

        // int path
        assert_eq!(int(&ok("pow", vec![i(2), i(10)])), 1024);
        assert_eq!(int(&ok("pow", vec![i(2), i(0)])), 1);
        assert_eq!(int(&ok("pow", vec![i(0), i(0)])), 1);
        assert_eq!(int(&ok("pow", vec![i(-2), i(3)])), -8);
        assert_eq!(int(&ok("pow", vec![i(2), i(62)])), 4611686018427387904);
        assert_eq!(int(&ok("pow", vec![i(2), i(63)])), i64::MIN); // wrapping_pow
        // float paths
        assert_eq!(flt(&ok("pow", vec![i(2), i(-1)])), 0.5);
        assert_eq!(flt(&ok("pow", vec![f(2.0), i(3)])), 8.0);
        assert_eq!(flt(&ok("pow", vec![i(2), f(3.5)])), 2f64.powf(3.5));
        assert_eq!(flt(&ok("pow", vec![f(9.0), f(0.5)])), 3.0);
        // errors
        assert_eq!(
            err("pow", vec![s("2"), i(2)]),
            "pow expects a number, got string"
        );
        assert_eq!(
            err("pow", vec![i(2), Value::Bool(true)]),
            "pow expects a number, got bool"
        );
        assert_eq!(err("pow", vec![i(2)]), "pow expects 2 argument(s)");
    }

    // ----- misc -------------------------------------------------------------

    #[test]
    fn misc_builtins() {
        // time_ms
        let t = ok("time_ms", vec![]);
        let ms = int(&t);
        assert!(ms > 1_577_836_800_000, "time_ms too small: {}", ms); // after 2020-01-01
        assert!(ms < 10_000_000_000_000, "time_ms too large: {}", ms);
        assert_eq!(err("time_ms", vec![i(0)]), "time_ms expects 0 argument(s)");

        // eprint: accepts any value, returns nil
        assert!(ok("eprint", vec![s("nova builtin eprint test line")]).is_nil());
        assert!(ok("eprint", vec![arr(vec![i(1), f(2.0)])]).is_nil());
        assert!(ok("eprint", vec![Value::Nil]).is_nil());
        assert_eq!(err("eprint", vec![]), "eprint expects 1 argument(s)");

        // env
        let var = "NOVA_S3_BUILTIN_TEST_ENV_VAR";
        std::env::set_var(var, "nova_env_value");
        let got = ok("env", vec![s(var)]);
        assert_eq!(text(&got), "nova_env_value");
        std::env::remove_var(var);
        let gone = ok("env", vec![s(var)]);
        assert!(
            gone.is_nil(),
            "expected nil for unset env var, got {}",
            gone.display()
        );
        assert!(ok("env", vec![s("NOVA_S3_DEFINITELY_UNSET_VAR_98765")]).is_nil());
        assert_eq!(err("env", vec![i(1)]), "env expects a string, got int");
        assert_eq!(err("env", vec![]), "env expects 1 argument(s)");
    }
}
