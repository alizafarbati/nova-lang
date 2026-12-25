//! Nova stdlib extension (v0.3, wave 2) — extra math builtins.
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
//! Semantics
//! ---------
//! * Every argument accepts int or float (`as_num`); a non-number (or missing
//!   argument) is `"<name>: expected number"`, wrong arity is
//!   `"<name> expects N argument(s)"`.
//! * All results are Float except `sign`, which returns Int (-1 / 0 / 1).
//! * Domain errors follow IEEE-754 instead of raising: `ln(0)` / `log10(0)` /
//!   `log2(0)` are `-inf`, `ln(-1)` / `asin(2)` / `acos(2)` are NaN, and
//!   `exp(1000)` overflows to `inf`. (`sqrt` in the core stdlib is the one
//!   builtin that errors on negative input; these do not.) `clamp` is the
//!   only error besides type/arity problems: `clamp: lo must not exceed hi`.
//!
//! This module uses only the `Value` accessor/constructor API (accessors +
//! public constructors), never pattern-matches on `Value` variants.

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "ln", "log10", "log2", "exp", "trunc",
    "sign", "clamp", "lerp", "hypot", "deg", "rad",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "sin", signature: "sin(x) -> float", description: "Sine of x (x in radians); IEEE-754 result.", category: "math" },
    BuiltinDoc { name: "cos", signature: "cos(x) -> float", description: "Cosine of x (x in radians); IEEE-754 result.", category: "math" },
    BuiltinDoc { name: "tan", signature: "tan(x) -> float", description: "Tangent of x (x in radians); IEEE-754 result.", category: "math" },
    BuiltinDoc { name: "asin", signature: "asin(x) -> float", description: "Arc sine of x in radians; IEEE NaN when x is outside [-1, 1].", category: "math" },
    BuiltinDoc { name: "acos", signature: "acos(x) -> float", description: "Arc cosine of x in radians; IEEE NaN when x is outside [-1, 1].", category: "math" },
    BuiltinDoc { name: "atan", signature: "atan(x) -> float", description: "Arc tangent of x in radians, in (-pi/2, pi/2).", category: "math" },
    BuiltinDoc { name: "atan2", signature: "atan2(y, x) -> float", description: "Angle in radians of the point (x, y), i.e. atan2(y, x), in (-pi, pi].", category: "math" },
    BuiltinDoc { name: "ln", signature: "ln(x) -> float", description: "Natural logarithm (base e); IEEE: ln(0) is -inf and ln(negative) is NaN.", category: "math" },
    BuiltinDoc { name: "log10", signature: "log10(x) -> float", description: "Base-10 logarithm; IEEE: log10(0) is -inf and log10(negative) is NaN.", category: "math" },
    BuiltinDoc { name: "log2", signature: "log2(x) -> float", description: "Base-2 logarithm; IEEE: log2(0) is -inf and log2(negative) is NaN.", category: "math" },
    BuiltinDoc { name: "exp", signature: "exp(x) -> float", description: "e raised to the power x; IEEE: overflows to inf for large x.", category: "math" },
    BuiltinDoc { name: "trunc", signature: "trunc(x) -> float", description: "x with its fractional part removed (rounded toward zero), returned as a float.", category: "math" },
    BuiltinDoc { name: "sign", signature: "sign(x) -> int", description: "Sign of x as an int: -1 when x < 0, 1 when x > 0, 0 when x == 0, -0 or NaN.", category: "math" },
    BuiltinDoc { name: "clamp", signature: "clamp(x, lo, hi) -> float", description: "x clamped to the inclusive range [lo, hi] as a float; NaN propagates, error \"clamp: lo must not exceed hi\" when lo > hi.", category: "math" },
    BuiltinDoc { name: "lerp", signature: "lerp(a, b, t) -> float", description: "Linear interpolation a + (b - a) * t; t is not clamped (t outside [0, 1] extrapolates).", category: "math" },
    BuiltinDoc { name: "hypot", signature: "hypot(a, b) -> float", description: "Euclidean distance sqrt(a*a + b*b), computed without spurious overflow.", category: "math" },
    BuiltinDoc { name: "deg", signature: "deg(x) -> float", description: "Convert x from radians to degrees.", category: "math" },
    BuiltinDoc { name: "rad", signature: "rad(x) -> float", description: "Convert x from degrees to radians.", category: "math" },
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
        "sin" => unary("sin", &args, f64::sin),
        "cos" => unary("cos", &args, f64::cos),
        "tan" => unary("tan", &args, f64::tan),
        "asin" => unary("asin", &args, f64::asin),
        "acos" => unary("acos", &args, f64::acos),
        "atan" => unary("atan", &args, f64::atan),
        "atan2" => b_atan2(&args),
        "ln" => unary("ln", &args, f64::ln),
        "log10" => unary("log10", &args, f64::log10),
        "log2" => unary("log2", &args, f64::log2),
        "exp" => unary("exp", &args, f64::exp),
        "trunc" => unary("trunc", &args, f64::trunc),
        "sign" => b_sign(&args),
        "clamp" => b_clamp(&args),
        "lerp" => b_lerp(&args),
        "hypot" => b_hypot(&args),
        "deg" => unary("deg", &args, f64::to_degrees),
        "rad" => unary("rad", &args, f64::to_radians),
        _ => Err(format!("unknown builtin id {}", rel)),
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

/// Numeric argument: accepts int or float; anything else is
/// `"<name>: expected number"`.
fn need_num(name: &str, v: &Value) -> Result<f64, String> {
    v.as_num()
        .ok_or_else(|| format!("{}: expected number", name))
}

fn unary(name: &str, args: &[Value], op: fn(f64) -> f64) -> Result<Value, String> {
    arity(name, args, 1)?;
    let x = need_num(name, &args[0])?;
    Ok(Value::Float(op(x)))
}

// ---------------------------------------------------------------------------
// multi-argument builtins
// ---------------------------------------------------------------------------

fn b_atan2(args: &[Value]) -> Result<Value, String> {
    arity("atan2", args, 2)?;
    let y = need_num("atan2", &args[0])?;
    let x = need_num("atan2", &args[1])?;
    Ok(Value::Float(y.atan2(x)))
}

fn b_sign(args: &[Value]) -> Result<Value, String> {
    arity("sign", args, 1)?;
    let x = need_num("sign", &args[0])?;
    // NaN compares false against both bounds and lands on 0; -0.0 lands on 0.
    let s: i64 = if x > 0.0 {
        1
    } else if x < 0.0 {
        -1
    } else {
        0
    };
    Ok(Value::Int(s))
}

fn b_clamp(args: &[Value]) -> Result<Value, String> {
    arity("clamp", args, 3)?;
    let x = need_num("clamp", &args[0])?;
    let lo = need_num("clamp", &args[1])?;
    let hi = need_num("clamp", &args[2])?;
    if lo > hi {
        return Err("clamp: lo must not exceed hi".to_string());
    }
    // Comparison-based so NaN in x propagates instead of being replaced.
    let r = if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    };
    Ok(Value::Float(r))
}

fn b_lerp(args: &[Value]) -> Result<Value, String> {
    arity("lerp", args, 3)?;
    let a = need_num("lerp", &args[0])?;
    let b = need_num("lerp", &args[1])?;
    let t = need_num("lerp", &args[2])?;
    Ok(Value::Float(a + (b - a) * t))
}

fn b_hypot(args: &[Value]) -> Result<Value, String> {
    arity("hypot", args, 2)?;
    let a = need_num("hypot", &args[0])?;
    let b = need_num("hypot", &args[1])?;
    Ok(Value::Float(a.hypot(b)))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::rc::Rc;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn i(x: i64) -> Value {
        Value::Int(x)
    }
    fn f(x: f64) -> Value {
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
    fn flt(name: &str, args: Vec<Value>) -> f64 {
        ok(name, args).as_float().unwrap_or_else(|| panic!("{} did not return a float", name))
    }
    fn close(a: f64, b: f64) -> bool {
        let d = (a - b).abs();
        d <= 1e-12 * (1.0 + a.abs() + b.abs())
    }
    fn assert_close(name: &str, args: Vec<Value>, want: f64) {
        let got = flt(name, args.clone());
        assert!(
            close(got, want),
            "{} returned {} expected {}",
            name,
            got,
            want
        );
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 18, "expected 18 mathx builtins");

        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(!n.is_empty());
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "math", "category of {}", n);
        }
        assert_eq!(seen.len(), 18);

        // Exact set and dispatch order.
        let expected = [
            "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "ln", "log10", "log2", "exp",
            "trunc", "sign", "clamp", "lerp", "hypot", "deg", "rad",
        ];
        assert_eq!(ns, &expected);
        // None may duplicate a core v0.2 builtin.
        for core in [
            "abs", "min", "max", "floor", "ceil", "round", "sqrt", "pow",
        ] {
            assert!(!seen.contains(core), "mathx name duplicates core builtin {}", core);
        }
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(18, vec![]).unwrap_err(), "unknown builtin id 18");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
        for &n in names() {
            let e = err(n, vec![]);
            assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
            assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
            assert!(!e.contains("unknown builtin id"), "dispatch arm missing for '{}': {}", n, e);
            let e = err(n, vec![f(1.0), f(2.0), f(3.0), f(4.0)]);
            assert!(e.starts_with(n) && e.contains(" expects "), "excess-arg error for '{}': {}", n, e);
        }
        assert_eq!(err("sin", vec![]), "sin expects 1 argument(s)");
        assert_eq!(err("atan2", vec![f(1.0)]), "atan2 expects 2 argument(s)");
        assert_eq!(err("clamp", vec![f(1.0), f(0.0)]), "clamp expects 3 argument(s)");
        assert_eq!(err("lerp", vec![f(1.0), f(2.0)]), "lerp expects 3 argument(s)");
        assert_eq!(err("hypot", vec![f(1.0)]), "hypot expects 2 argument(s)");
    }

    #[test]
    fn type_errors_use_expected_number_message() {
        // Every builtin reports "<name>: expected number" for non-numbers.
        for &n in names() {
            let arity_n = match n {
                "atan2" | "hypot" => 2,
                "clamp" | "lerp" => 3,
                _ => 1,
            };
            // first argument as a string
            let mut args = vec![s("x")];
            for _ in 1..arity_n {
                args.push(f(0.5));
            }
            assert_eq!(err(n, args), format!("{}: expected number", n), "first arg of {}", n);
            // last argument as a bool
            let mut args = vec![f(0.5)];
            for _ in 1..arity_n {
                args.push(f(0.5));
            }
            args[arity_n - 1] = Value::Bool(true);
            assert_eq!(err(n, args), format!("{}: expected number", n), "last arg of {}", n);
        }
        assert_eq!(err("sin", vec![Value::Nil]), "sin: expected number");
        assert_eq!(err("ln", vec![s("1")]), "ln: expected number");
        assert_eq!(err("clamp", vec![f(5.0), s("0"), f(10.0)]), "clamp: expected number");
        assert_eq!(err("atan2", vec![f(1.0), Value::Bool(false)]), "atan2: expected number");
    }

    // ----- trig -------------------------------------------------------------

    #[test]
    fn trig_vectors() {
        use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
        assert_eq!(flt("sin", vec![i(0)]), 0.0);
        assert_close("sin", vec![f(FRAC_PI_2)], 1.0);
        assert_close("sin", vec![f(PI)], 0.0);
        assert_close("cos", vec![i(0)], 1.0);
        assert_close("cos", vec![f(PI)], -1.0);
        assert_close("cos", vec![f(FRAC_PI_2)], 0.0);
        assert_eq!(flt("tan", vec![i(0)]), 0.0);
        assert_close("tan", vec![f(FRAC_PI_4)], 1.0);
        // int args accepted, result is float
        assert_eq!(ok("cos", vec![i(0)]).type_name(), "float");
        assert_eq!(flt("cos", vec![i(0)]), 1.0);
    }

    #[test]
    fn inverse_trig_vectors() {
        use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
        assert_eq!(flt("asin", vec![i(0)]), 0.0);
        assert_close("asin", vec![f(1.0)], FRAC_PI_2);
        assert_close("asin", vec![f(-1.0)], -FRAC_PI_2);
        assert_eq!(flt("acos", vec![f(1.0)]), 0.0);
        assert_close("acos", vec![f(0.0)], FRAC_PI_2);
        assert_close("acos", vec![f(-1.0)], PI);
        assert_eq!(flt("atan", vec![i(0)]), 0.0);
        assert_close("atan", vec![f(1.0)], FRAC_PI_4);
        assert_close("atan", vec![f(-1.0)], -FRAC_PI_4);
        // atan2(y, x) argument order
        assert_close("atan2", vec![f(1.0), f(1.0)], FRAC_PI_4);
        assert_close("atan2", vec![f(1.0), f(0.0)], FRAC_PI_2);
        assert_close("atan2", vec![f(0.0), f(-1.0)], PI);
        assert_close("atan2", vec![f(-1.0), f(0.0)], -FRAC_PI_2);
        assert_eq!(flt("atan2", vec![i(0), i(0)]), 0.0);
        assert_close("atan2", vec![i(0), i(1)], 0.0);
        // IEEE domain: outside [-1, 1] -> NaN
        assert!(flt("asin", vec![f(2.0)]).is_nan());
        assert!(flt("asin", vec![f(-1.5)]).is_nan());
        assert!(flt("acos", vec![f(2.0)]).is_nan());
        assert!(flt("acos", vec![f(-2.0)]).is_nan());
    }

    // ----- exp / log --------------------------------------------------------

    #[test]
    fn log_and_exp_vectors() {
        use std::f64::consts::E;
        assert_eq!(flt("ln", vec![i(1)]), 0.0);
        assert_close("ln", vec![f(E)], 1.0);
        assert_close("ln", vec![f(E * E)], 2.0);
        assert_close("log10", vec![i(1000)], 3.0);
        assert_eq!(flt("log10", vec![i(1)]), 0.0);
        assert_close("log2", vec![i(8)], 3.0);
        assert_eq!(flt("log2", vec![i(1)]), 0.0);
        assert_close("log2", vec![f(0.5)], -1.0);
        assert_eq!(flt("exp", vec![i(0)]), 1.0);
        assert_close("exp", vec![f(1.0)], E);
        assert_close("exp", vec![f(2.0)], E * E);
        // IEEE domain behaviour: no errors, NaN / -inf / inf
        assert_eq!(flt("ln", vec![f(0.0)]), f64::NEG_INFINITY);
        assert!(flt("ln", vec![f(-1.0)]).is_nan());
        assert_eq!(flt("log10", vec![f(0.0)]), f64::NEG_INFINITY);
        assert!(flt("log10", vec![f(-5.0)]).is_nan());
        assert_eq!(flt("log2", vec![f(0.0)]), f64::NEG_INFINITY);
        assert!(flt("log2", vec![f(-1.0)]).is_nan());
        assert_eq!(flt("exp", vec![f(1000.0)]), f64::INFINITY);
        assert_eq!(flt("exp", vec![f(-1000.0)]), 0.0);
        // ln/exp round-trip
        for x in [0.5f64, 1.0, 2.0, 10.0, 123.456] {
            let back = flt("exp", vec![f(flt("ln", vec![f(x)]))]);
            assert!(close(back, x), "exp(ln({})) = {}", x, back);
        }
    }

    // ----- trunc / sign -----------------------------------------------------

    #[test]
    fn trunc_and_sign() {
        // trunc returns Float (like core floor/ceil/round)
        for (x, want) in [
            (2.7, 2.0),
            (-2.7, -2.0),
            (2.0, 2.0),
            (-0.5, 0.0),
            (0.999999, 0.0),
            (1e15 + 0.5, 1e15),
        ] {
            let v = ok("trunc", vec![f(x)]);
            assert_eq!(v.type_name(), "float", "trunc({}) type", x);
            assert_eq!(v.as_float(), Some(want), "trunc({})", x);
        }
        let v = ok("trunc", vec![i(7)]);
        assert_eq!(v.as_float(), Some(7.0));
        assert_eq!(v.type_name(), "float");

        // sign returns Int
        for (x, want) in [
            (5.0, 1i64),
            (0.0001, 1),
            (-5.0, -1),
            (-0.0001, -1),
            (0.0, 0),
            (-0.0, 0),
            (1e300, 1),
            (-1e300, -1),
        ] {
            let v = ok("sign", vec![f(x)]);
            assert_eq!(v.type_name(), "int", "sign({}) type", x);
            assert_eq!(v.as_int(), Some(want), "sign({})", x);
        }
        assert_eq!(ok("sign", vec![i(3)]).as_int(), Some(1));
        assert_eq!(ok("sign", vec![i(-3)]).as_int(), Some(-1));
        assert_eq!(ok("sign", vec![i(0)]).as_int(), Some(0));
        assert_eq!(ok("sign", vec![f(f64::NAN)]).as_int(), Some(0));
        assert_eq!(ok("sign", vec![f(f64::INFINITY)]).as_int(), Some(1));
        assert_eq!(ok("sign", vec![f(f64::NEG_INFINITY)]).as_int(), Some(-1));
    }

    // ----- clamp / lerp / hypot --------------------------------------------

    #[test]
    fn clamp_vectors() {
        assert_eq!(flt("clamp", vec![f(5.0), f(0.0), f(10.0)]), 5.0);
        assert_eq!(flt("clamp", vec![f(-1.0), f(0.0), f(10.0)]), 0.0);
        assert_eq!(flt("clamp", vec![f(99.0), f(0.0), f(10.0)]), 10.0);
        assert_eq!(flt("clamp", vec![f(0.0), f(0.0), f(10.0)]), 0.0);
        assert_eq!(flt("clamp", vec![f(10.0), f(0.0), f(10.0)]), 10.0);
        // int args accepted; result is still Float
        let v = ok("clamp", vec![i(5), i(0), i(10)]);
        assert_eq!(v.type_name(), "float");
        assert_eq!(v.as_float(), Some(5.0));
        assert_eq!(flt("clamp", vec![i(-3), i(-2), i(2)]), -2.0);
        // lo == hi pins the value
        assert_eq!(flt("clamp", vec![f(7.0), f(3.0), f(3.0)]), 3.0);
        // negative bounds
        assert_eq!(flt("clamp", vec![f(-5.0), f(-10.0), f(-1.0)]), -5.0);
        assert_eq!(flt("clamp", vec![f(-50.0), f(-10.0), f(-1.0)]), -10.0);
        // NaN x propagates
        assert!(flt("clamp", vec![f(f64::NAN), f(0.0), f(1.0)]).is_nan());
        // inverted bounds error
        assert_eq!(
            err("clamp", vec![f(2.5), f(3.0), f(1.0)]),
            "clamp: lo must not exceed hi"
        );
        // infinities
        assert_eq!(flt("clamp", vec![f(f64::INFINITY), f(0.0), f(1.0)]), 1.0);
        assert_eq!(flt("clamp", vec![f(f64::NEG_INFINITY), f(0.0), f(1.0)]), 0.0);
    }

    #[test]
    fn lerp_hypot_deg_rad() {
        assert_eq!(flt("lerp", vec![f(0.0), f(10.0), f(0.5)]), 5.0);
        assert_eq!(flt("lerp", vec![f(0.0), f(10.0), f(0.0)]), 0.0);
        assert_eq!(flt("lerp", vec![f(0.0), f(10.0), f(1.0)]), 10.0);
        assert_eq!(flt("lerp", vec![f(2.0), f(4.0), f(0.25)]), 2.5);
        assert_eq!(flt("lerp", vec![f(0.0), f(10.0), f(2.0)]), 20.0); // t not clamped
        assert_eq!(flt("lerp", vec![i(0), i(100), f(0.1)]), 10.0);
        // a == b yields a for any t
        assert_eq!(flt("lerp", vec![f(3.5), f(3.5), f(0.7)]), 3.5);
        // non-finite t propagates
        assert!(flt("lerp", vec![f(0.0), f(1.0), f(f64::NAN)]).is_nan());

        assert_eq!(flt("hypot", vec![f(3.0), f(4.0)]), 5.0);
        assert_eq!(flt("hypot", vec![f(5.0), f(12.0)]), 13.0);
        assert_eq!(flt("hypot", vec![f(0.0), f(0.0)]), 0.0);
        assert_eq!(flt("hypot", vec![f(-3.0), f(-4.0)]), 5.0);
        assert_eq!(flt("hypot", vec![i(3), i(4)]), 5.0);
        assert_eq!(flt("hypot", vec![f(1.0), f(0.0)]), 1.0);
        // no spurious overflow for large magnitudes
        let big = flt("hypot", vec![f(1e200), f(1e200)]);
        assert!(big.is_finite() && close(big, 1e200 * std::f64::consts::SQRT_2), "{}", big);

        use std::f64::consts::PI;
        assert_eq!(flt("deg", vec![i(0)]), 0.0);
        assert_close("deg", vec![f(PI)], 180.0);
        assert_close("deg", vec![f(PI / 2.0)], 90.0);
        assert_close("deg", vec![f(-PI / 4.0)], -45.0);
        assert_eq!(flt("rad", vec![i(0)]), 0.0);
        assert_close("rad", vec![f(180.0)], PI);
        assert_close("rad", vec![i(90)], PI / 2.0);
        assert_close("rad", vec![f(-45.0)], -PI / 4.0);
        // round-trip
        for deg in [0.0f64, 30.0, 45.0, 90.0, 180.0, 270.0, 360.0, -123.456] {
            let d2 = flt("deg", vec![f(flt("rad", vec![f(deg)]))]);
            assert!(close(d2, deg), "deg(rad({})) = {}", deg, d2);
        }
    }

    #[test]
    fn float_results_are_always_float_type() {
        // Every builtin except sign returns Float for int input.
        let cases: Vec<(&str, Vec<Value>)> = vec![
            ("sin", vec![i(0)]),
            ("cos", vec![i(0)]),
            ("tan", vec![i(0)]),
            ("asin", vec![i(0)]),
            ("acos", vec![i(1)]),
            ("atan", vec![i(1)]),
            ("atan2", vec![i(1), i(1)]),
            ("ln", vec![i(1)]),
            ("log10", vec![i(1)]),
            ("log2", vec![i(1)]),
            ("exp", vec![i(0)]),
            ("trunc", vec![i(1)]),
            ("clamp", vec![i(1), i(0), i(2)]),
            ("lerp", vec![i(0), i(10), i(0)]),
            ("hypot", vec![i(3), i(4)]),
            ("deg", vec![i(0)]),
            ("rad", vec![i(0)]),
        ];
        for (name, args) in cases {
            let v = ok(name, args);
            assert_eq!(v.type_name(), "float", "{} must return float", name);
        }
        assert_eq!(ok("sign", vec![i(1)]).type_name(), "int");
    }
}
