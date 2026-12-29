//! Nova stdlib extension (v0.6, wave 8) — bit-manipulation builtins.
//!
//! Standalone module, index-aligned like `builtins.rs`:
//!
//!   rel = index into `names()` / `docs()` (0-based)
//!   `docs()[i].name == names()[i]` holds for every i.
//!
//! The integrator chains this module after the other extension modules in
//! `builtins.rs`, so the absolute builtin id is assigned by the integrator's
//! relative-id range table.
//!
//! Design notes
//! ------------
//! * Every function operates on `int` values as 64-bit two's-complement
//!   words (`i64` semantics): the bit pattern is reinterpreted as `u64`,
//!   manipulated there, and converted back with `as i64` (wrapping).
//! * `popcount`, `clz`, `ctz`, `swap_bytes` and `reverse_bits` consider the
//!   full 64-bit word; `clz(0)` and `ctz(0)` are 64.
//! * `bit_length(x)` is the number of significant bits of the magnitude
//!   `|x|` (Python-style): `bit_length(0)` is 0, `bit_length(-5)` is 3 and
//!   `bit_length(i64::MIN)` is 64.
//! * Rotations take the shift modulo 64 (`n.rem_euclid(64)`), so negative
//!   and oversized shifts are well defined: `rotl(x, -1)` == `rotr(x, 1)`.
//! * Bit indices for `bit_get`, `bit_set` and `bit_clear` must be 0..=63;
//!   anything else is `<name>: bit index out of range (expected 0..63, got N)`.
//! * This module uses only the public `Value` accessor/constructor API
//!   (`as_int`, `as_bool`, `type_name`, `Value::Int`, `Value::Bool`); it never
//!   pattern-matches on `Value` variants.

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "popcount",
    "clz",
    "ctz",
    "bit_length",
    "rotl",
    "rotr",
    "bit_get",
    "bit_set",
    "bit_clear",
    "swap_bytes",
    "reverse_bits",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "popcount", signature: "popcount(x) -> int", description: "Number of 1 bits in the 64-bit two's-complement representation of x.", category: "bits" },
    BuiltinDoc { name: "clz", signature: "clz(x) -> int", description: "Count of leading zero bits in the 64-bit word x (clz(0) is 64).", category: "bits" },
    BuiltinDoc { name: "ctz", signature: "ctz(x) -> int", description: "Count of trailing zero bits in the 64-bit word x (ctz(0) is 64).", category: "bits" },
    BuiltinDoc { name: "bit_length", signature: "bit_length(x) -> int", description: "Number of significant bits in the magnitude |x|: bit_length(0) is 0, bit_length(-5) is 3, bit_length(i64::MIN) is 64.", category: "bits" },
    BuiltinDoc { name: "rotl", signature: "rotl(x, n) -> int", description: "Rotate the 64-bit word x left by n bits; n is taken modulo 64 and may be negative (rotl(x, -1) == rotr(x, 1)).", category: "bits" },
    BuiltinDoc { name: "rotr", signature: "rotr(x, n) -> int", description: "Rotate the 64-bit word x right by n bits; n is taken modulo 64 and may be negative (rotr(x, -1) == rotl(x, 1)).", category: "bits" },
    BuiltinDoc { name: "bit_get", signature: "bit_get(x, n) -> bool", description: "Bit n of x as a bool; n must be 0..63 or the call errors.", category: "bits" },
    BuiltinDoc { name: "bit_set", signature: "bit_set(x, n, on) -> int", description: "Copy of x with bit n set to on (true) or cleared (false); n must be 0..63 or the call errors.", category: "bits" },
    BuiltinDoc { name: "bit_clear", signature: "bit_clear(x, n) -> int", description: "Copy of x with bit n cleared; n must be 0..63 or the call errors.", category: "bits" },
    BuiltinDoc { name: "swap_bytes", signature: "swap_bytes(x) -> int", description: "x with its 8 bytes in reversed order (endianness swap).", category: "bits" },
    BuiltinDoc { name: "reverse_bits", signature: "reverse_bits(x) -> int", description: "x with the order of all 64 bits reversed.", category: "bits" },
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
        0 => b_popcount(args),
        1 => b_clz(args),
        2 => b_ctz(args),
        3 => b_bit_length(args),
        4 => b_rotl(args),
        5 => b_rotr(args),
        6 => b_bit_get(args),
        7 => b_bit_set(args),
        8 => b_bit_clear(args),
        9 => b_swap_bytes(args),
        10 => b_reverse_bits(args),
        _ => Err(format!("unknown builtin id {}", rel)),
    }
}

/// Zero-overhead happy-path helper for VM inline dispatch: handles valid
/// integer/bool arguments without constructing error strings, returning `None`
/// on any arity/type/range mismatch so the caller falls back to `call_slice`.
#[inline(always)]
pub fn fast_inline(rel: u8, args: &[Value]) -> Option<Value> {
    match (rel, args) {
        (0, [x]) => x.as_int().map(|v| Value::Int((v as u64).count_ones() as i64)),
        (1, [x]) => x.as_int().map(|v| Value::Int((v as u64).leading_zeros() as i64)),
        (2, [x]) => x.as_int().map(|v| Value::Int((v as u64).trailing_zeros() as i64)),
        (3, [x]) => x
            .as_int()
            .map(|v| Value::Int((64 - v.unsigned_abs().leading_zeros()) as i64)),
        (4, [x, n]) => match (x.as_int(), n.as_int()) {
            (Some(v), Some(s)) => {
                Some(Value::Int((v as u64).rotate_left(s.rem_euclid(64) as u32) as i64))
            }
            _ => None,
        },
        (5, [x, n]) => match (x.as_int(), n.as_int()) {
            (Some(v), Some(s)) => {
                Some(Value::Int((v as u64).rotate_right(s.rem_euclid(64) as u32) as i64))
            }
            _ => None,
        },
        (6, [x, n]) => match (x.as_int(), n.as_int()) {
            (Some(v), Some(s)) if (0..64).contains(&s) => {
                Some(Value::Bool((v as u64 >> (s as u32)) & 1 != 0))
            }
            _ => None,
        },
        (7, [x, n, on]) => match (x.as_int(), n.as_int(), on.as_bool()) {
            (Some(v), Some(s), Some(b)) if (0..64).contains(&s) => {
                let mask = 1u64 << (s as u32);
                let out = if b { (v as u64) | mask } else { (v as u64) & !mask };
                Some(Value::Int(out as i64))
            }
            _ => None,
        },
        (8, [x, n]) => match (x.as_int(), n.as_int()) {
            (Some(v), Some(s)) if (0..64).contains(&s) => {
                Some(Value::Int(((v as u64) & !(1u64 << (s as u32))) as i64))
            }
            _ => None,
        },
        (9, [x]) => x.as_int().map(|v| Value::Int((v as u64).swap_bytes() as i64)),
        (10, [x]) => x.as_int().map(|v| Value::Int((v as u64).reverse_bits() as i64)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn need_int(name: &str, v: &Value) -> Result<i64, String> {
    v.as_int()
        .ok_or_else(|| format!("{} expects an int, got {}", name, v.type_name()))
}

fn need_bool(name: &str, v: &Value) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("{} expects a bool, got {}", name, v.type_name()))
}

/// Validate a bit index: 0..=63, error otherwise.
fn bit_index(name: &str, n: i64) -> Result<u32, String> {
    if (0..64).contains(&n) {
        Ok(n as u32)
    } else {
        Err(format!(
            "{}: bit index out of range (expected 0..63, got {})",
            name, n
        ))
    }
}

// ---------------------------------------------------------------------------
// builtin wrappers
// ---------------------------------------------------------------------------

fn b_popcount(args: &[Value]) -> Result<Value, String> {
    arity("popcount", args, 1)?;
    let x = need_int("popcount", &args[0])?;
    Ok(Value::Int((x as u64).count_ones() as i64))
}

fn b_clz(args: &[Value]) -> Result<Value, String> {
    arity("clz", args, 1)?;
    let x = need_int("clz", &args[0])?;
    Ok(Value::Int((x as u64).leading_zeros() as i64))
}

fn b_ctz(args: &[Value]) -> Result<Value, String> {
    arity("ctz", args, 1)?;
    let x = need_int("ctz", &args[0])?;
    Ok(Value::Int((x as u64).trailing_zeros() as i64))
}

fn b_bit_length(args: &[Value]) -> Result<Value, String> {
    arity("bit_length", args, 1)?;
    let x = need_int("bit_length", &args[0])?;
    Ok(Value::Int((64 - x.unsigned_abs().leading_zeros()) as i64))
}

fn b_rotl(args: &[Value]) -> Result<Value, String> {
    arity("rotl", args, 2)?;
    let x = need_int("rotl", &args[0])?;
    let n = need_int("rotl", &args[1])?;
    Ok(Value::Int((x as u64).rotate_left(n.rem_euclid(64) as u32) as i64))
}

fn b_rotr(args: &[Value]) -> Result<Value, String> {
    arity("rotr", args, 2)?;
    let x = need_int("rotr", &args[0])?;
    let n = need_int("rotr", &args[1])?;
    Ok(Value::Int((x as u64).rotate_right(n.rem_euclid(64) as u32) as i64))
}

fn b_bit_get(args: &[Value]) -> Result<Value, String> {
    arity("bit_get", args, 2)?;
    let x = need_int("bit_get", &args[0])?;
    let n = bit_index("bit_get", need_int("bit_get", &args[1])?)?;
    Ok(Value::Bool((x as u64 >> n) & 1 != 0))
}

fn b_bit_set(args: &[Value]) -> Result<Value, String> {
    arity("bit_set", args, 3)?;
    let x = need_int("bit_set", &args[0])?;
    let n = bit_index("bit_set", need_int("bit_set", &args[1])?)?;
    let on = need_bool("bit_set", &args[2])?;
    let mask = 1u64 << n;
    let out = if on {
        (x as u64) | mask
    } else {
        (x as u64) & !mask
    };
    Ok(Value::Int(out as i64))
}

fn b_bit_clear(args: &[Value]) -> Result<Value, String> {
    arity("bit_clear", args, 2)?;
    let x = need_int("bit_clear", &args[0])?;
    let n = bit_index("bit_clear", need_int("bit_clear", &args[1])?)?;
    Ok(Value::Int(((x as u64) & !(1u64 << n)) as i64))
}

fn b_swap_bytes(args: &[Value]) -> Result<Value, String> {
    arity("swap_bytes", args, 1)?;
    let x = need_int("swap_bytes", &args[0])?;
    Ok(Value::Int((x as u64).swap_bytes() as i64))
}

fn b_reverse_bits(args: &[Value]) -> Result<Value, String> {
    arity("reverse_bits", args, 1)?;
    let x = need_int("reverse_bits", &args[0])?;
    Ok(Value::Int((x as u64).reverse_bits() as i64))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn i(x: i64) -> Value {
        Value::Int(x)
    }
    fn boolean(x: bool) -> Value {
        Value::Bool(x)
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
    fn num(name: &str, args: Vec<Value>) -> i64 {
        ok(name, args).as_int().expect("expected int")
    }
    fn flag(name: &str, args: Vec<Value>) -> bool {
        ok(name, args).as_bool().expect("expected bool")
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 11, "expected 11 bits builtins");
        assert_eq!(
            ns,
            &[
                "popcount",
                "clz",
                "ctz",
                "bit_length",
                "rotl",
                "rotr",
                "bit_get",
                "bit_set",
                "bit_clear",
                "swap_bytes",
                "reverse_bits",
            ]
        );

        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "bits", "category of {}", n);
        }
        assert_eq!(seen.len(), 11);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(11, vec![]).unwrap_err(), "unknown builtin id 11");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
        for &n in names() {
            let e = err(n, vec![]);
            assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
            assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
            let e = err(n, vec![i(1), i(2), i(3), i(4)]);
            assert!(
                e.starts_with(n) && e.contains(" expects "),
                "excess-arg error for '{}': {}",
                n,
                e
            );
        }
        assert_eq!(err("popcount", vec![boolean(true)]), "popcount expects an int, got bool");
        assert_eq!(err("rotl", vec![i(1), Value::Nil]), "rotl expects an int, got nil");
        assert_eq!(
            err("bit_set", vec![i(1), i(2), i(3)]),
            "bit_set expects a bool, got int"
        );
    }

    // ----- popcount / clz / ctz ---------------------------------------------

    #[test]
    fn popcount_counts_set_bits() {
        assert_eq!(num("popcount", vec![i(0)]), 0);
        assert_eq!(num("popcount", vec![i(1)]), 1);
        assert_eq!(num("popcount", vec![i(-1)]), 64);
        assert_eq!(num("popcount", vec![i(0x0F0F)]), 8);
        assert_eq!(num("popcount", vec![i(i64::MIN)]), 1);
        assert_eq!(num("popcount", vec![i(i64::MAX)]), 63);
    }

    #[test]
    fn clz_counts_leading_zeros() {
        assert_eq!(num("clz", vec![i(0)]), 64);
        assert_eq!(num("clz", vec![i(1)]), 63);
        assert_eq!(num("clz", vec![i(-1)]), 0);
        assert_eq!(num("clz", vec![i(i64::MIN)]), 0);
        assert_eq!(num("clz", vec![i(0x00F0)]), 56);
    }

    #[test]
    fn ctz_counts_trailing_zeros() {
        assert_eq!(num("ctz", vec![i(0)]), 64);
        assert_eq!(num("ctz", vec![i(1)]), 0);
        assert_eq!(num("ctz", vec![i(8)]), 3);
        assert_eq!(num("ctz", vec![i(-1)]), 0);
        assert_eq!(num("ctz", vec![i(i64::MIN)]), 63);
    }

    #[test]
    fn bit_length_is_magnitude_bits() {
        assert_eq!(num("bit_length", vec![i(0)]), 0);
        assert_eq!(num("bit_length", vec![i(1)]), 1);
        assert_eq!(num("bit_length", vec![i(-1)]), 1);
        assert_eq!(num("bit_length", vec![i(255)]), 8);
        assert_eq!(num("bit_length", vec![i(256)]), 9);
        assert_eq!(num("bit_length", vec![i(-5)]), 3);
        assert_eq!(num("bit_length", vec![i(i64::MAX)]), 63);
        assert_eq!(num("bit_length", vec![i(i64::MIN)]), 64);
    }

    // ----- rotations --------------------------------------------------------

    #[test]
    fn rotl_rotates_mod_64() {
        assert_eq!(num("rotl", vec![i(1), i(1)]), 2);
        assert_eq!(num("rotl", vec![i(i64::MIN), i(1)]), 1);
        assert_eq!(num("rotl", vec![i(1), i(63)]), i64::MIN);
        assert_eq!(num("rotl", vec![i(1), i(64)]), 1);
        assert_eq!(num("rotl", vec![i(1), i(65)]), 2);
        assert_eq!(num("rotl", vec![i(1), i(-1)]), i64::MIN);
        assert_eq!(num("rotl", vec![i(1), i(-65)]), i64::MIN);
    }

    #[test]
    fn rotr_rotates_mod_64() {
        assert_eq!(num("rotr", vec![i(2), i(1)]), 1);
        assert_eq!(num("rotr", vec![i(1), i(1)]), i64::MIN);
        assert_eq!(num("rotr", vec![i(1), i(64)]), 1);
        assert_eq!(num("rotr", vec![i(1), i(65)]), i64::MIN);
        assert_eq!(num("rotr", vec![i(1), i(-1)]), 2);
        assert_eq!(num("rotr", vec![i(i64::MIN), i(63)]), 1);
    }

    // ----- bit access -------------------------------------------------------

    #[test]
    fn bit_get_reads_bits() {
        assert!(flag("bit_get", vec![i(5), i(0)]));
        assert!(!flag("bit_get", vec![i(5), i(1)]));
        assert!(flag("bit_get", vec![i(5), i(2)]));
        assert!(flag("bit_get", vec![i(-1), i(63)]));
        assert!(flag("bit_get", vec![i(i64::MIN), i(63)]));
        assert!(!flag("bit_get", vec![i(0), i(63)]));
        assert_eq!(
            err("bit_get", vec![i(0), i(64)]),
            "bit_get: bit index out of range (expected 0..63, got 64)"
        );
        assert_eq!(
            err("bit_get", vec![i(0), i(-1)]),
            "bit_get: bit index out of range (expected 0..63, got -1)"
        );
    }

    #[test]
    fn bit_set_sets_or_clears() {
        assert_eq!(num("bit_set", vec![i(0), i(3), boolean(true)]), 8);
        assert_eq!(num("bit_set", vec![i(15), i(3), boolean(false)]), 7);
        assert_eq!(num("bit_set", vec![i(-1), i(0), boolean(false)]), -2);
        assert_eq!(num("bit_set", vec![i(0), i(63), boolean(true)]), i64::MIN);
        assert_eq!(num("bit_set", vec![i(1), i(0), boolean(true)]), 1);
        assert_eq!(
            err("bit_set", vec![i(0), i(64), boolean(true)]),
            "bit_set: bit index out of range (expected 0..63, got 64)"
        );
        assert_eq!(
            err("bit_set", vec![i(0), i(-2), boolean(true)]),
            "bit_set: bit index out of range (expected 0..63, got -2)"
        );
    }

    #[test]
    fn bit_clear_clears_bits() {
        assert_eq!(num("bit_clear", vec![i(15), i(3)]), 7);
        assert_eq!(num("bit_clear", vec![i(-1), i(63)]), i64::MAX);
        assert_eq!(num("bit_clear", vec![i(0), i(0)]), 0);
        assert_eq!(num("bit_clear", vec![i(1), i(0)]), 0);
        assert_eq!(
            err("bit_clear", vec![i(0), i(64)]),
            "bit_clear: bit index out of range (expected 0..63, got 64)"
        );
        assert_eq!(
            err("bit_clear", vec![i(0), i(-1)]),
            "bit_clear: bit index out of range (expected 0..63, got -1)"
        );
    }

    // ----- byte / bit order -------------------------------------------------

    #[test]
    fn swap_bytes_reverses_byte_order() {
        assert_eq!(
            num("swap_bytes", vec![i(0x0102030405060708)]),
            0x0807060504030201
        );
        assert_eq!(num("swap_bytes", vec![i(0)]), 0);
        assert_eq!(num("swap_bytes", vec![i(1)]), 0x0100000000000000);
        assert_eq!(num("swap_bytes", vec![i(-1)]), -1);
        assert_eq!(
            num("swap_bytes", vec![i(i64::MIN)]),
            0x0000_0000_0000_0080
        );
    }

    #[test]
    fn reverse_bits_reverses_bit_order() {
        assert_eq!(num("reverse_bits", vec![i(0)]), 0);
        assert_eq!(num("reverse_bits", vec![i(1)]), i64::MIN);
        assert_eq!(num("reverse_bits", vec![i(2)]), 0x4000_0000_0000_0000);
        assert_eq!(num("reverse_bits", vec![i(-1)]), -1);
        assert_eq!(num("reverse_bits", vec![i(i64::MIN)]), 1);
        // Involution: reverse_bits(reverse_bits(x)) == x.
        for x in [0i64, 1, 5, -7, 123456789, i64::MIN, i64::MAX] {
            let once = num("reverse_bits", vec![i(x)]);
            assert_eq!(num("reverse_bits", vec![i(once)]), x);
        }
    }
}
