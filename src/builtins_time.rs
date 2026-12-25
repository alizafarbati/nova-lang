//! Nova time builtins (v0.7, wave 7) — extension module.
//!
//! Follows the frozen stdlib-module contract used by `builtins_json.rs` and
//! friends: `names()` / `docs()` / `call(rel, args)` with `rel` a 0-based index
//! into `names()`; `docs()[i].name == names()[i]` for every i.
//!
//! Everything is UTC (no local time zone, no DST). Calendar math is the
//! proleptic Gregorian calendar, implemented here from scratch with the
//! civil-from-days / days-from-civil algorithms (Howard Hinnant): no crates,
//! no platform calendar APIs, valid for every `i64` timestamp.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "now_ms",
    "date_parts",
    "time_format",
    "days_in_month",
    "is_leap",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "now_ms", signature: "now_ms() -> int", description: "Current UTC time as milliseconds since the Unix epoch (1970-01-01T00:00:00Z).", category: "time" },
    BuiltinDoc { name: "date_parts", signature: "date_parts(unix_secs) -> map", description: "UTC calendar fields of a Unix timestamp in seconds: map with year, month, day, hour, min, sec, weekday (0 = Sunday .. 6 = Saturday) and doy (day of year, 1-based).", category: "time" },
    BuiltinDoc { name: "time_format", signature: "time_format(unix_secs, fmt) -> string", description: "Format a Unix timestamp (UTC) with a strftime-lite pattern: %Y %m %d %H %M %S %j %w %% are expanded (4-digit year, zero-padded fields, 0 = Sunday) and any other %X stays literal.", category: "time" },
    BuiltinDoc { name: "days_in_month", signature: "days_in_month(year, month) -> int", description: "Number of days in month (1..12) of year, leap years included; errors when month is out of range.", category: "time" },
    BuiltinDoc { name: "is_leap", signature: "is_leap(year) -> bool", description: "True when year is a leap year in the proleptic Gregorian calendar (divisible by 4, except centuries not divisible by 400).", category: "time" },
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
    match rel {
        0 => b_now_ms(&args),
        1 => b_date_parts(&args),
        2 => b_time_format(&args),
        3 => b_days_in_month(&args),
        4 => b_is_leap(&args),
        _ => Err(format!("unknown time builtin {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn key_val(k: &str) -> Value {
    Value::Str(Rc::new(k.to_string()))
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn need_str(name: &str, v: &Value) -> Result<String, String> {
    v.as_str_ref()
        .map(|s| s.to_string())
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

fn need_int(name: &str, v: &Value) -> Result<i64, String> {
    v.as_int()
        .ok_or_else(|| format!("{} expects an int, got {}", name, v.type_name()))
}

// ---------------------------------------------------------------------------
// proleptic Gregorian calendar math (UTC, no crates)
// ---------------------------------------------------------------------------

/// Days since 1970-01-01 for the civil date (year, month, day).
///
/// Howard Hinnant's `days_from_civil`: exact for every i64 year and
/// consistent across the whole proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = if month > 2 { month - 3 } else { month + 9 }; // [0, 11]
    let doy = (153 * mp + 2) / 5 + day - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// Civil date (year, month, day) for a day count since 1970-01-01.
///
/// Howard Hinnant's `civil_from_days`, the exact inverse of
/// [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn is_leap(year: i64) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Broken-down UTC fields of a Unix timestamp in seconds.
struct Parts {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    min: i64,
    sec: i64,
    /// 0 = Sunday .. 6 = Saturday (same convention as strftime `%w`).
    weekday: i64,
    /// Day of year, 1-based.
    doy: i64,
}

fn parts_of(unix_secs: i64) -> Parts {
    let days = unix_secs.div_euclid(86_400);
    let sod = unix_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Parts {
        year,
        month,
        day,
        hour: sod / 3600,
        min: (sod % 3600) / 60,
        sec: sod % 60,
        // 1970-01-01 was a Thursday (4 with Sunday = 0).
        weekday: (days + 4).rem_euclid(7),
        doy: days - days_from_civil(year, 1, 1) + 1,
    }
}

// ---------------------------------------------------------------------------
// builtins
// ---------------------------------------------------------------------------

fn b_now_ms(args: &[Value]) -> Result<Value, String> {
    arity("now_ms", args, 0)?;
    let ms = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    };
    Ok(Value::Int(ms))
}

fn b_date_parts(args: &[Value]) -> Result<Value, String> {
    arity("date_parts", args, 1)?;
    let secs = need_int("date_parts", &args[0])?;
    let p = parts_of(secs);
    let fields = [
        ("year", p.year),
        ("month", p.month),
        ("day", p.day),
        ("hour", p.hour),
        ("min", p.min),
        ("sec", p.sec),
        ("weekday", p.weekday),
        ("doy", p.doy),
    ];
    let pairs: Vec<(Value, Value)> = fields
        .iter()
        .map(|(k, n)| (key_val(k), Value::Int(*n)))
        .collect();
    Ok(Value::Map(Rc::new(RefCell::new(pairs))))
}

/// strftime-lite: `%Y %m %d %H %M %S %j %w %%` expand, anything else after a
/// `%` (including a trailing lone `%`) is emitted literally.
fn format_time(unix_secs: i64, fmt: &str) -> String {
    use std::fmt::Write;
    let p = parts_of(unix_secs);
    let mut out = String::with_capacity(fmt.len() + 16);
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => { let _ = write!(out, "{:04}", p.year); }
            Some('m') => { let _ = write!(out, "{:02}", p.month); }
            Some('d') => { let _ = write!(out, "{:02}", p.day); }
            Some('H') => { let _ = write!(out, "{:02}", p.hour); }
            Some('M') => { let _ = write!(out, "{:02}", p.min); }
            Some('S') => { let _ = write!(out, "{:02}", p.sec); }
            Some('j') => { let _ = write!(out, "{:03}", p.doy); }
            Some('w') => out.push((b'0' + p.weekday as u8) as char),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

fn b_time_format(args: &[Value]) -> Result<Value, String> {
    arity("time_format", args, 2)?;
    let secs = need_int("time_format", &args[0])?;
    let fmt = need_str("time_format", &args[1])?;
    Ok(str_val(format_time(secs, &fmt)))
}

fn b_days_in_month(args: &[Value]) -> Result<Value, String> {
    arity("days_in_month", args, 2)?;
    let year = need_int("days_in_month", &args[0])?;
    let month = need_int("days_in_month", &args[1])?;
    if !(1..=12).contains(&month) {
        return Err(format!("days_in_month: month must be 1..12, got {}", month));
    }
    Ok(Value::Int(days_in_month(year, month)))
}

fn b_is_leap(args: &[Value]) -> Result<Value, String> {
    arity("is_leap", args, 1)?;
    let year = need_int("is_leap", &args[0])?;
    Ok(Value::Bool(is_leap(year)))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::map_get;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn i(x: i64) -> Value {
        Value::Int(x)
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
    fn parts(secs: i64) -> Value {
        ok("date_parts", vec![i(secs)])
    }
    fn field(v: &Value, k: &str) -> i64 {
        let cell = v.as_map().expect("expected map");
        map_get(&cell, &s(k))
            .and_then(|x| x.as_int())
            .unwrap_or_else(|| panic!("missing int field '{}'", k))
    }
    fn fmt(secs: i64, f: &str) -> String {
        text(&ok("time_format", vec![i(secs), s(f)]))
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 5, "expected 5 time builtins");
        assert_eq!(
            ns,
            &["now_ms", "date_parts", "time_format", "days_in_month", "is_leap"]
        );

        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "time", "category of {}", n);
        }
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(5, vec![]).unwrap_err(), "unknown time builtin 5");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown time builtin 255");
        for &n in names() {
            if n == "now_ms" {
                continue; // zero arguments is exactly its arity
            }
            let e = err(n, vec![]);
            assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
            assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
        }
        assert_eq!(err("now_ms", vec![i(1)]), "now_ms expects 0 argument(s)");
        assert_eq!(err("is_leap", vec![s("x")]), "is_leap expects an int, got string");
        assert_eq!(
            err("time_format", vec![i(0), i(1)]),
            "time_format expects a string, got int"
        );
        assert_eq!(
            err("date_parts", vec![Value::Nil]),
            "date_parts expects an int, got nil"
        );
    }

    // ----- now_ms -----------------------------------------------------------

    #[test]
    fn now_ms_is_current_epoch_millis() {
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after 1970")
                .as_millis() as i64
        };
        let before = now();
        let v = ok("now_ms", vec![]).as_int().expect("now_ms returns int");
        let after = now();
        assert!(
            v >= before - 5_000 && v <= after + 5_000,
            "{} not in [{}, {}] (+-5s)",
            v,
            before,
            after
        );
        assert!(v > 1_577_836_800_000, "after 2020-01-01, got {}", v);
    }

    // ----- is_leap / days_in_month -----------------------------------------

    #[test]
    fn leap_years() {
        let lp = |y: i64| ok("is_leap", vec![i(y)]).as_bool().expect("bool");
        assert!(lp(2000));
        assert!(lp(2024));
        assert!(lp(0));
        assert!(lp(-4));
        assert!(lp(-400));
        assert!(!lp(1900));
        assert!(!lp(2023));
        assert!(!lp(-100));
        assert!(!lp(-1));
    }

    #[test]
    fn month_lengths() {
        let dm = |y: i64, m: i64| ok("days_in_month", vec![i(y), i(m)]).as_int().expect("int");
        assert_eq!(dm(2024, 2), 29);
        assert_eq!(dm(2023, 2), 28);
        assert_eq!(dm(1900, 2), 28);
        assert_eq!(dm(2000, 2), 29);
        assert_eq!(dm(2024, 1), 31);
        assert_eq!(dm(2024, 4), 30);
        assert_eq!(dm(2024, 6), 30);
        assert_eq!(dm(2024, 9), 30);
        assert_eq!(dm(2024, 11), 30);
        assert_eq!(dm(2024, 12), 31);
        assert_eq!(
            err("days_in_month", vec![i(2024), i(0)]),
            "days_in_month: month must be 1..12, got 0"
        );
        assert_eq!(
            err("days_in_month", vec![i(2024), i(13)]),
            "days_in_month: month must be 1..12, got 13"
        );
    }

    // ----- date_parts -------------------------------------------------------

    #[test]
    fn date_parts_known_timestamps() {
        let epoch = parts(0);
        assert_eq!(field(&epoch, "year"), 1970);
        assert_eq!(field(&epoch, "month"), 1);
        assert_eq!(field(&epoch, "day"), 1);
        assert_eq!(field(&epoch, "hour"), 0);
        assert_eq!(field(&epoch, "min"), 0);
        assert_eq!(field(&epoch, "sec"), 0);
        assert_eq!(field(&epoch, "weekday"), 4); // Thursday
        assert_eq!(field(&epoch, "doy"), 1);

        // 1234567890 = 2009-02-13T23:31:30Z (a Friday).
        let v = parts(1234567890);
        assert_eq!(field(&v, "year"), 2009);
        assert_eq!(field(&v, "month"), 2);
        assert_eq!(field(&v, "day"), 13);
        assert_eq!(field(&v, "hour"), 23);
        assert_eq!(field(&v, "min"), 31);
        assert_eq!(field(&v, "sec"), 30);
        assert_eq!(field(&v, "weekday"), 5);
        assert_eq!(field(&v, "doy"), 44);

        // One second before the epoch rolls the whole calendar back.
        let pre = parts(-1);
        assert_eq!(field(&pre, "year"), 1969);
        assert_eq!(field(&pre, "month"), 12);
        assert_eq!(field(&pre, "day"), 31);
        assert_eq!(field(&pre, "hour"), 23);
        assert_eq!(field(&pre, "min"), 59);
        assert_eq!(field(&pre, "sec"), 59);
        assert_eq!(field(&pre, "weekday"), 3); // Wednesday
        assert_eq!(field(&pre, "doy"), 365);

        // 951782400 = 2000-02-29T00:00:00Z (leap day, a Tuesday).
        let leap = parts(951_782_400);
        assert_eq!(field(&leap, "year"), 2000);
        assert_eq!(field(&leap, "month"), 2);
        assert_eq!(field(&leap, "day"), 29);
        assert_eq!(field(&leap, "weekday"), 2);
        assert_eq!(field(&leap, "doy"), 60);
    }

    #[test]
    fn date_parts_map_shape() {
        let v = parts(0);
        let cell = v.as_map().expect("map");
        let keys: Vec<String> = cell
            .borrow()
            .iter()
            .map(|(k, _)| k.as_str_ref().expect("string key").to_string())
            .collect();
        assert_eq!(
            keys,
            ["year", "month", "day", "hour", "min", "sec", "weekday", "doy"]
        );
    }

    #[test]
    fn date_parts_roundtrips_with_days_from_civil() {
        for &ts in &[
            -3_155_760_000i64,
            -86_401,
            -86_400,
            -1,
            0,
            1,
            86_399,
            86_400,
            951_782_400,
            1_234_567_890,
            4_102_444_800,
        ] {
            let v = parts(ts);
            let days = days_from_civil(field(&v, "year"), field(&v, "month"), field(&v, "day"));
            assert_eq!(days, ts.div_euclid(86_400), "roundtrip for {}", ts);
            let sod = ts.rem_euclid(86_400);
            assert_eq!(field(&v, "hour"), sod / 3600);
            assert_eq!(field(&v, "min"), (sod % 3600) / 60);
            assert_eq!(field(&v, "sec"), sod % 60);
        }
    }

    // ----- time_format ------------------------------------------------------

    #[test]
    fn format_expands_known_directives() {
        assert_eq!(fmt(1_234_567_890, "%Y-%m-%d %H:%M:%S"), "2009-02-13 23:31:30");
        assert_eq!(fmt(0, "%Y-%m-%d %H:%M:%S"), "1970-01-01 00:00:00");
        assert_eq!(fmt(-1, "%Y-%m-%d %H:%M:%S"), "1969-12-31 23:59:59");
        assert_eq!(fmt(1_234_567_890, "%j"), "044");
        assert_eq!(fmt(1_234_567_890, "%w"), "5");
        assert_eq!(fmt(0, "%w"), "4");
        assert_eq!(fmt(0, "100%%"), "100%");
        assert_eq!(fmt(0, "day %d of %j"), "day 01 of 001");
    }

    #[test]
    fn format_keeps_unknown_directives_literal() {
        assert_eq!(fmt(0, "%q"), "%q");
        assert_eq!(fmt(0, "%"), "%");
        assert_eq!(fmt(0, "abc%"), "abc%");
        assert_eq!(fmt(0, "%Y%%%"), "1970%%");
        assert_eq!(fmt(0, "plain text"), "plain text");
        assert_eq!(fmt(0, ""), "");
    }
}
