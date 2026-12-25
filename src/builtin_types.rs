//! Builtin type metadata for the static type checker (`crate::typecheck`).
//!
//! The interpreter remains the source of truth for behaviour. This table only
//! describes the *static* shape of the builtin functions that are safe to
//! describe without implementation knowledge:
//!
//! - `PS::Fixed(T)` - the argument must be assignable to `T` (hard check).
//! - `PS::Num` - the argument must be `int` / `float` (or a numeric union).
//! - `PS::Arr` / `PS::Map` / `PS::Fn` - the argument must be an array / map /
//!   callable (or `any`).
//! - `PS::ElemOf(i)` - the element type of argument `i` (itself an array).
//! - `PS::SameAs(i)` - same as argument `i` (soft, skips `any`).
//!
//! Builtins missing from [`signature`] simply return `None`: the checker then
//! treats the call as `any` and performs **no** arity or argument checks.
//! That keeps gradual mode free of guesswork for less-certain builtins.
//! New builtins should be added here with a matching entry in
//! `typecheck::tests` (the parity test only requires that every *listed* name
//! exists in the builtin catalog, not the reverse).

use crate::typecheck::Type;

/// One parameter's static expectation.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PS {
    Any,
    Fixed(Type),
    Num,
    Arr,
    Map,
    Fn,
    ElemOf(usize),
    SameAs(usize),
}

/// Result type computation.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RS {
    Any,
    Fixed(Type),
    SameAs(usize),
    ElemOf(usize),
    ArrayOf(usize),
    ValueOf(usize),
    NumSame(usize),
    MapAny,
}

/// A builtin's static signature.
#[derive(Clone, Debug)]
pub struct BuiltinSig {
    pub params: Vec<PS>,
    pub ret: RS,
    /// Minimum number of arguments (inclusive).
    pub min: usize,
    /// Maximum number of arguments (inclusive); `None` = unbounded.
    pub max: Option<usize>,
}

fn sig(params: Vec<PS>, ret: RS, min: usize, max: Option<usize>) -> BuiltinSig {
    BuiltinSig {
        params,
        ret,
        min,
        max,
    }
}

fn fixed(name: &str) -> PS {
    PS::Fixed(Type::from_base_name(name))
}

fn fsig(params: Vec<PS>, ret: Type, exact: usize) -> BuiltinSig {
    sig(params, RS::Fixed(ret), exact, Some(exact))
}

fn aret(params: Vec<PS>, ret: Type, min: usize, max: Option<usize>) -> BuiltinSig {
    sig(params, RS::Fixed(ret), min, max)
}

/// Static signature for a builtin function, or `None` when this table has no
/// safe description of it (the checker then stays permissive).
pub fn signature(name: &str) -> Option<BuiltinSig> {
    use PS::*;
    let s = Type::Str;
    let i = Type::Int;
    let n = Type::Nil;
    let b = Type::Bool;
    let f = Type::Float;
    let arr_str = Type::Array(Box::new(Type::Str));
    let map_any = Type::Map(Box::new(Type::Any), Box::new(Type::Any));
    let sig = match name {
        // ---- native primitives -------------------------------------------
        "print" => aret(vec![Any], n, 0, None),
        "len" => fsig(vec![Any], i, 1),
        "push" => sig(vec![Arr, Any], RS::SameAs(0), 2, Some(2)),
        "pop" => sig(vec![Arr], RS::ElemOf(0), 1, Some(1)),
        "str" => fsig(vec![Any], s, 1),
        "int" => fsig(vec![Any], i, 1),
        "float" => fsig(vec![Any], Type::Float, 1),
        "type" => fsig(vec![Any], s, 1),
        "assert" => aret(vec![Any, Any], n, 1, Some(2)),
        "range" => fsig(vec![fixed("int"), fixed("int")], Type::Range, 2),
        // ---- math ----------------------------------------------------------
        "abs" => sig(vec![Num], RS::NumSame(0), 1, Some(1)),
        "min" => sig(vec![Any, Any], RS::Any, 1, Some(2)),
        "max" => sig(vec![Any, Any], RS::Any, 1, Some(2)),
        "floor" => fsig(vec![Num], f, 1),
        "ceil" => fsig(vec![Num], f, 1),
        "round" => fsig(vec![Num], f, 1),
        "sqrt" => fsig(vec![Num], f, 1),
        "pow" => sig(vec![Num, Num], RS::Any, 2, Some(2)),
        "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "ln" | "log10" | "log2" | "exp"
        | "deg" | "rad" => fsig(vec![Num], f, 1),
        "atan2" | "hypot" => fsig(vec![Num, Num], f, 2),
        "trunc" => fsig(vec![Num], f, 1),
        "sign" => sig(vec![Num], RS::NumSame(0), 1, Some(1)),
        "clamp" => sig(vec![Num, Num, Num], RS::NumSame(0), 3, Some(3)),
        "lerp" => fsig(vec![Num, Num, Num], f, 3),
        // ---- strings -------------------------------------------------------
        "split" => fsig(vec![fixed("string"), fixed("string")], arr_str, 2),
        "join" => fsig(vec![Arr, fixed("string")], s, 2),
        "upper" | "lower" | "trim" | "trim_start" | "trim_end" | "capitalize" | "slugify" => {
            fsig(vec![fixed("string")], s, 1)
        }
        "replace" => fsig(
            vec![fixed("string"), fixed("string"), fixed("string")],
            s,
            3,
        ),
        "contains" | "starts_with" | "ends_with" => {
            aret(vec![Any, Any], b, 2, Some(2))
        }
        "index_of" => fsig(vec![Any, Any], i, 2),
        "substr" => aret(vec![fixed("string"), fixed("int"), fixed("int")], s, 2, Some(3)),
        "chars" => fsig(vec![fixed("string")], arr_str, 1),
        "ord" => fsig(vec![fixed("string")], i, 1),
        "chr" => fsig(vec![fixed("int")], s, 1),
        "repeat" => fsig(vec![fixed("string"), fixed("int")], s, 2),
        "lines" => fsig(vec![fixed("string")], arr_str, 1),
        "split_whitespace" => fsig(vec![fixed("string")], arr_str, 1),
        "count" => fsig(vec![fixed("string"), fixed("string")], i, 2),
        "is_digit" | "is_alpha" | "is_alnum" | "is_space" | "is_upper" | "is_lower" => {
            fsig(vec![fixed("string")], b, 1)
        }
        "pad_left" | "pad_right" => {
            aret(vec![fixed("string"), fixed("int"), fixed("string")], s, 2, Some(3))
        }
        "levenstein" | "levenshtein" => fsig(vec![fixed("string"), fixed("string")], i, 2),
        // ---- arrays --------------------------------------------------------
        "slice" => sig(vec![Any, fixed("int"), fixed("int")], RS::Any, 2, Some(3)),
        "sort" => sig(vec![Arr], RS::SameAs(0), 1, Some(1)),
        "reverse" => sig(vec![Any], RS::Any, 1, Some(1)),
        "sum" => sig(vec![Arr], RS::Any, 1, Some(1)),
        "find" => fsig(vec![Arr, Any], i, 2),
        // ---- maps ----------------------------------------------------------
        "map" => sig(vec![Arr], RS::MapAny, 0, Some(1)),
        "keys" => fsig(vec![Map], Type::Array(Box::new(Type::Any)), 1),
        "values" => fsig(vec![Map], Type::Array(Box::new(Type::Any)), 1),
        "has" => fsig(vec![Map, Any], b, 2),
        "del" => sig(vec![Map, Any], RS::SameAs(0), 2, Some(2)),
        "get" => sig(vec![Map, Any, Any], RS::Any, 2, Some(3)),
        // ---- json ----------------------------------------------------------
        "json_parse" => sig(vec![fixed("string")], RS::Any, 1, Some(1)),
        "json_stringify" | "json_pretty" => fsig(vec![Any], s, 1),
        "json_valid" => fsig(vec![fixed("string")], b, 1),
        // ---- encoding ------------------------------------------------------
        "base64_encode" | "base64_decode" | "hex_encode" | "hex_decode" | "url_encode"
        | "url_decode" | "url_encode_component" | "url_decode_component" => {
            fsig(vec![fixed("string")], s, 1)
        }
        // ---- crypto --------------------------------------------------------
        "sha256" | "sha1" | "md5" | "hmac_sha256" => {
            aret(vec![fixed("string"), fixed("string")], s, 1, Some(2))
        }
        "crc32" | "adler32" => fsig(vec![fixed("string")], i, 1),
        // ---- io ------------------------------------------------------------
        "read_file" => fsig(vec![fixed("string")], s, 1),
        "write_file" | "append_file" => aret(vec![fixed("string"), fixed("string")], n, 2, Some(2)),
        "file_exists" => fsig(vec![fixed("string")], b, 1),
        "remove_file" | "mkdir" => aret(vec![fixed("string")], n, 1, Some(1)),
        "list_dir" => fsig(vec![fixed("string")], arr_str, 1),
        "read_line" => fsig(vec![], s, 0),
        "read_all" => fsig(vec![], s, 0),
        "args" => fsig(vec![], arr_str, 0),
        "exit" => aret(vec![fixed("int")], n, 0, Some(1)),
        "cwd" | "temp_dir" => fsig(vec![], s, 0),
        // ---- path ----------------------------------------------------------
        "path_join" => fsig(vec![fixed("string"), fixed("string")], s, 2),
        "basename" | "dirname" | "extension" | "path_normalize" | "path_absolute" => {
            fsig(vec![fixed("string")], s, 1)
        }
        // ---- time ----------------------------------------------------------
        "time_ms" | "now_ms" => fsig(vec![], i, 0),
        "is_leap" => fsig(vec![fixed("int")], b, 1),
        "is_leap_year" => fsig(vec![fixed("int")], b, 1),
        // ---- system --------------------------------------------------------
        "platform" | "arch" | "hostname" | "username" | "home_dir" | "exe_path" => {
            fsig(vec![], s, 0)
        }
        "cpu_count" | "pid" => fsig(vec![], i, 0),
        "sleep_ms" => aret(vec![fixed("int")], n, 1, Some(1)),
        "env_all" => fsig(vec![], map_any, 0),
        // ---- bits ----------------------------------------------------------
        "popcount" | "clz" | "ctz" | "bit_length" | "bit_get" | "swap_bytes" | "reverse_bits" => {
            fsig(vec![fixed("int")], i, 1)
        }
        "rotl" | "rotr" => fsig(vec![fixed("int"), fixed("int")], i, 2),
        "bit_set" | "bit_clear" => fsig(vec![fixed("int"), fixed("int")], i, 2),
        // ---- fmtx ----------------------------------------------------------
        "format" => aret(vec![fixed("string"), Any], s, 1, None),
        "pad_center" => aret(vec![fixed("string"), fixed("int"), fixed("string")], s, 2, Some(3)),
        "commafy" => fsig(vec![Num], s, 1),
        "bytes" => fsig(vec![fixed("int")], s, 1),
        "plural" => aret(vec![Num, fixed("string")], s, 2, Some(2)),
        "title_case" | "snake_case" | "camel_case" | "kebab_case" => {
            fsig(vec![fixed("string")], s, 1)
        }
        "wrap" | "indent" | "center_block" | "truncate_words" => {
            aret(vec![fixed("string"), fixed("int")], s, 2, Some(2))
        }
        // ---- misc ----------------------------------------------------------
        "csv_parse" => fsig(vec![fixed("string")], Type::Array(Box::new(Type::Any)), 1),
        "csv_format" => fsig(vec![Arr], s, 1),
        "uuid4" => fsig(vec![], s, 0),
        "format_float" => aret(vec![Num, fixed("int")], s, 1, Some(2)),
        "parse_float" => sig(vec![fixed("string")], RS::Any, 1, Some(1)),
        "hex_dump" => fsig(vec![fixed("string")], s, 1),
        "percent" => fsig(vec![Num, Num], s, 2),
        _ => return None,
    };
    Some(sig)
}

/// Every builtin name for which this table carries a signature.
#[allow(dead_code)]
pub fn listed_names() -> Vec<&'static str> {
    // Kept in sync with `signature` by construction: probe a fixed candidate
    // list at runtime. The parity test in `typecheck` also checks that every
    // listed name exists in `builtins::names()` or the native list.
    let mut out = Vec::new();
    for name in crate::builtins::names() {
        if signature(name).is_some() {
            out.push(*name);
        }
    }
    out
}
