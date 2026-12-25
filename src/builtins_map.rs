//! Nova map builtins (v0.3) — extension module.
//!
//! Follows the frozen stdlib-module contract used by the other extension
//! modules:
//!
//!   * `names()` — function names in dispatch order (rel id = index).
//!   * `docs()`  — `BuiltinDoc` entries, index-aligned with `names()`.
//!   * `call(rel, args)` — dispatch for a 0-based `rel` index into `names()`.
//!
//! The integrator appends `names()`/`docs()` after the core 32 stdlib
//! builtins in `builtins.rs` and forwards the relative id to `call`.
//! Only the `Value` accessor API and the frozen map API are used.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::{map_del, map_get, map_set, Value};

const NAMES: &[&str] = &["map", "keys", "values", "has", "del", "get"];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc {
        name: "map",
        signature: "map() | map(arr) -> map",
        description: "Build an insertion-ordered map. With no arguments returns an empty map; with one array argument treats it as flat [k1, v1, k2, v2, ...] pairs (must have even length).",
        category: "map",
    },
    BuiltinDoc {
        name: "keys",
        signature: "keys(m) -> array",
        description: "Array of the keys of map m in insertion order.",
        category: "map",
    },
    BuiltinDoc {
        name: "values",
        signature: "values(m) -> array",
        description: "Array of the values of map m in insertion order.",
        category: "map",
    },
    BuiltinDoc {
        name: "has",
        signature: "has(m, key) -> bool",
        description: "True if map m contains key (compared with deep equality).",
        category: "map",
    },
    BuiltinDoc {
        name: "del",
        signature: "del(m, key) -> bool",
        description: "Remove key from map m in place; returns true if the key was present.",
        category: "map",
    },
    BuiltinDoc {
        name: "get",
        signature: "get(m, key, default?) -> any",
        description: "Value stored under key in map m, or default (defaults to nil) when the key is missing.",
        category: "map",
    },
];

/// Map builtin names in dispatch order (rel id = index).
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for map builtins by 0-based index into `names()`.
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    match rel {
        0 => b_map(&args),
        1 => b_keys(&args),
        2 => b_values(&args),
        3 => b_has(&args),
        4 => b_del(&args),
        5 => b_get(&args),
        _ => Err(format!("unknown map builtin {}", rel)),
    }
}

fn need_map(
    name: &str,
    v: &Value,
) -> Result<Rc<RefCell<Vec<(Value, Value)>>>, String> {
    v.as_map()
        .ok_or_else(|| format!("{} expects a map, got {}", name, v.type_name()))
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn arr_val(v: Vec<Value>) -> Value {
    Value::Array(Rc::new(RefCell::new(v)))
}

/// `map()` -> empty map; `map(arr)` -> map from flat [k1, v1, k2, v2, ...].
fn b_map(args: &[Value]) -> Result<Value, String> {
    if args.is_empty() {
        return Ok(Value::map());
    }
    if args.len() != 1 {
        return Err("map expects 0 or 1 argument(s)".to_string());
    }
    let arr = args[0]
        .as_array()
        .ok_or_else(|| format!("map expects an array, got {}", args[0].type_name()))?;
    let items: Vec<Value> = arr.borrow().clone();
    if items.len() % 2 != 0 {
        return Err(format!(
            "map: expected an even number of elements (key/value pairs), got {}",
            items.len()
        ));
    }
    let m_val = Value::map();
    let m = match m_val.as_map() {
        Some(m) => m,
        None => unreachable!("Value::map() must produce a map"),
    };
    let mut it = items.into_iter();
    while let (Some(k), Some(v)) = (it.next(), it.next()) {
        map_set(&m, k, v);
    }
    drop(m);
    Ok(m_val)
}

fn b_keys(args: &[Value]) -> Result<Value, String> {
    arity("keys", args, 1)?;
    let m = need_map("keys", &args[0])?;
    let keys: Vec<Value> = m.borrow().iter().map(|(k, _)| k.clone()).collect();
    Ok(arr_val(keys))
}

fn b_values(args: &[Value]) -> Result<Value, String> {
    arity("values", args, 1)?;
    let m = need_map("values", &args[0])?;
    let vals: Vec<Value> = m.borrow().iter().map(|(_, v)| v.clone()).collect();
    Ok(arr_val(vals))
}

fn b_has(args: &[Value]) -> Result<Value, String> {
    arity("has", args, 2)?;
    let m = need_map("has", &args[0])?;
    Ok(Value::Bool(map_get(&m, &args[1]).is_some()))
}

fn b_del(args: &[Value]) -> Result<Value, String> {
    arity("del", args, 2)?;
    let m = need_map("del", &args[0])?;
    Ok(Value::Bool(map_del(&m, &args[1]).is_some()))
}

fn b_get(args: &[Value]) -> Result<Value, String> {
    if args.len() != 2 && args.len() != 3 {
        return Err("get expects 2 or 3 argument(s)".to_string());
    }
    let m = need_map("get", &args[0])?;
    if let Some(v) = map_get(&m, &args[1]) {
        return Ok(v);
    }
    Ok(args.get(2).cloned().unwrap_or(Value::Nil))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }

    #[test]
    fn names_and_docs_are_aligned() {
        let names = names();
        let docs = docs();
        assert_eq!(names.len(), docs.len());
        assert!(!names.is_empty());
        for (i, n) in names.iter().enumerate() {
            assert_eq!(docs[i].name, *n, "doc name mismatch at index {}", i);
            assert!(!docs[i].signature.is_empty());
            assert!(!docs[i].description.is_empty());
            assert_eq!(docs[i].category, "map");
        }
        // names are unique
        let mut sorted: Vec<&str> = names.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len());
    }

    #[test]
    fn map_builtin_builds_ordered_map() {
        let flat = arr_val(vec![
            s("a"),
            Value::Int(1),
            s("b"),
            Value::Int(2),
        ]);
        let m = call(0, vec![flat]).unwrap();
        assert_eq!(m.type_name(), "map");
        assert_eq!(m.display(), "{\"a\": 1, \"b\": 2}");
        // map() -> empty
        let e = call(0, vec![]).unwrap();
        assert_eq!(e.display(), "{}");
    }

    #[test]
    fn map_builtin_errors() {
        assert!(call(0, vec![arr_val(vec![Value::Int(1)])])
            .unwrap_err()
            .contains("even number of elements"));
        assert!(call(0, vec![Value::Int(1)])
            .unwrap_err()
            .contains("expects an array"));
        assert!(call(0, vec![arr_val(vec![]), arr_val(vec![])])
            .unwrap_err()
            .contains("0 or 1 argument"));
    }

    #[test]
    fn map_builtin_pairs_update_existing_key() {
        let flat = arr_val(vec![
            s("a"),
            Value::Int(1),
            s("b"),
            Value::Int(2),
            s("a"),
            Value::Int(3),
        ]);
        let m = call(0, vec![flat]).unwrap();
        assert_eq!(m.display(), "{\"a\": 3, \"b\": 2}");
    }

    #[test]
    fn keys_values_has_del_get() {
        let flat = arr_val(vec![
            s("x"),
            Value::Int(10),
            s("y"),
            Value::Int(20),
        ]);
        let m = call(0, vec![flat]).unwrap();
        let keys = call(1, vec![m.clone()]).unwrap();
        assert_eq!(keys.display(), "[x, y]");
        let vals = call(2, vec![m.clone()]).unwrap();
        assert_eq!(vals.display(), "[10, 20]");
        assert_eq!(call(3, vec![m.clone(), s("x")]).unwrap().as_bool(), Some(true));
        assert_eq!(call(3, vec![m.clone(), s("z")]).unwrap().as_bool(), Some(false));
        assert_eq!(
            call(5, vec![m.clone(), s("x")]).unwrap().as_int(),
            Some(10)
        );
        assert!(call(5, vec![m.clone(), s("z")]).unwrap().is_nil());
        assert_eq!(
            call(5, vec![m.clone(), s("z"), Value::Int(-1)])
                .unwrap()
                .as_int(),
            Some(-1)
        );
        assert_eq!(call(4, vec![m.clone(), s("x")]).unwrap().as_bool(), Some(true));
        assert_eq!(call(4, vec![m.clone(), s("x")]).unwrap().as_bool(), Some(false));
        assert_eq!(m.display(), "{\"y\": 20}");
        assert_eq!(call(1, vec![Value::Int(1)]).unwrap_err(), "keys expects a map, got int");
        assert_eq!(
            call(5, vec![m.clone()]).unwrap_err(),
            "get expects 2 or 3 argument(s)"
        );
    }

    #[test]
    fn unknown_rel_errors() {
        assert!(call(6, vec![]).is_err());
        assert!(call(255, vec![]).is_err());
    }
}
