//! Nova bytecode → WebAssembly (WASI preview1) backend.
//!
//! `compile_to_wasm` turns a compiled [`Program`] into a self-contained WASI
//! command module (exported `_start`) that reproduces `nova run` for the
//! supported subset of the language:
//!
//! * values: nil, bool, int, float and (immutable, heap-allocated) string,
//!   plus ranges as iteration sources;
//! * operations: integer/float arithmetic, comparisons, bitwise ops,
//!   truthiness, jumps, functions (frames, locals, recursion), globals and
//!   the `print` / `str` / `len` / `assert` / `range` builtins;
//! * strings: a data-section string table for constants plus a bump heap for
//!   concatenation and conversions.
//!
//! The module embeds the whole bytecode as a flat instruction table and runs
//! it with a stack machine written directly in WebAssembly: an operand stack
//! of 16-byte tagged slots (tag `i32` + payload `i64`) in linear memory, a
//! locals stack for call frames and a frame stack for return addresses. Output
//! goes through the WASI `fd_write` import (`wasi_snapshot_preview1`), so the
//! module runs on `wasmtime`, `node --experimental-wasi-unstable-preview1` or
//! any other preview1 host.
//!
//! Supported constructs include arrays, maps, indexing, closures (by-value
//! capture), try/catch/throw (catching both explicit throws and runtime
//! errors), array/map destructuring, and `print` / `str` / `len` / `assert` /
//! `range` / `push` / `pop` / `int` / `float` / `type` / `map` / `keys` /
//! `values` / `has` / `del` / `get`. Other stdlib builtins are rejected at
//! compile time with `wasm: builtin '<name>' is not supported by the WASM
//! backend yet`; the backend never emits an invalid module.
//!
//! Known limits of the subset: float display is exact for integral values and
//! prints at most 6 fractional digits (the VM prints the shortest round-trip
//! form); runtime errors write a short message to stderr and trap instead of
//! reproducing the VM's diagnostic text; memory is a fixed arena (1 MiB heap,
//! 16k operand slots, 16k local slots, 4096 frames) and exhausting it traps.
//!
//! The WASM binary format is emitted by hand (LEB128, sections, opcodes): the
//! crate has no dependencies and this file adds none.

use crate::bytecode::{Op, Program};
use crate::value::Value;
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Compile a Nova bytecode [`Program`] to a WASI preview1 WebAssembly module.
///
/// `source_name` is recorded as the module name of the emitted binary (name
/// section) and appears in nothing else. Returns the module bytes, or a
/// `wasm: … is not supported by the WASM backend yet` error when the program
/// uses a feature outside the supported subset.
pub fn compile_to_wasm(program: &Program, source_name: &str) -> Result<Vec<u8>, String> {
    let lowered = Lowered::build(program)?;
    let layout = DataLayout::build(&lowered);
    let module = build_module(&lowered, &layout, source_name);
    Ok(module)
}

// ---------------------------------------------------------------------------
// Runtime value tags (mirror crate::value::Tag)
// ---------------------------------------------------------------------------

const T_NIL: i32 = 0;
const T_BOOL: i32 = 1;
const T_INT: i32 = 2;
const T_FLOAT: i32 = 3;
const T_STR: i32 = 4;
const T_ARRAY: i32 = 5;
const T_RANGE: i32 = 6;
const T_FUNCTION: i32 = 7;
const T_BUILTIN: i32 = 8;
const T_MAP: i32 = 9;
/// Slot that was never assigned: reading it is a runtime error.
const T_UNDEF: i32 = 10;
/// Closure heap object: [chunk_idx i32 @0, ncap i32 @4, data_ptr i32 @8, pad @12].
const T_CLOSURE: i32 = 11;

// Builtin ids of the native builtins (must match VM::new registration order).
const B_PRINT: i32 = 0;
const B_LEN: i32 = 1;
const B_STR: i32 = 4;
const B_ASSERT: i32 = 8;
const B_RANGE: i32 = 9;

/// Native builtin names, in id order (the globals VM::new registers).
const NATIVE_BUILTINS: &[&str] = &[
    "print", "len", "push", "pop", "str", "int", "float", "type", "assert", "range",
];

fn builtin_id(name: &str) -> Option<u8> {
    if let Some(i) = NATIVE_BUILTINS.iter().position(|n| *n == name) {
        return Some(i as u8);
    }
    crate::builtins::names()
        .iter()
        .position(|n| *n == name)
        .map(|i| crate::builtins::FIRST_ID + i as u8)
}

fn builtin_supported(id: i32) -> bool {
    if id == B_PRINT || id == B_LEN || id == B_STR || id == B_ASSERT || id == B_RANGE {
        return true;
    }
    for name in [
        "push", "pop", "int", "float", "type", "map", "keys", "values", "has", "del", "get",
        "abs", "min", "max", "floor", "ceil", "round", "sqrt",
        "upper", "lower", "trim", "contains", "starts_with", "ends_with", "index_of",
        "repeat", "ord", "chr", "chars", "lines", "split", "join", "replace",
        "substr", "slice", "find", "sum", "reverse", "sort",
        "popcount", "clz", "ctz", "bit_length", "rotl", "rotr", "bit_get", "bit_set", "bit_clear", "swap_bytes", "reverse_bits",
        "trunc", "sign", "clamp", "lerp", "hypot", "deg", "rad",
        "pow", "sha256", "crc32", "adler32", "hmac_sha256",
        "json_parse", "json_stringify", "json_pretty", "json_valid",
        "re_match", "re_find", "re_find_all", "re_replace", "re_split", "re_groups",
    ] {
        if let Some(i) = builtin_id(name) {
            if i as i32 == id {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Memory layout
// ---------------------------------------------------------------------------

/// Operand stack: 16-byte slots.
const STACK_BASE: u32 = 1024;
const STACK_SLOTS: u32 = 16384;
/// Locals stack (one slot per local per frame).
const LOCALS_BASE: u32 = STACK_BASE + STACK_SLOTS * 16;
const LOCAL_SLOTS: u32 = 16384;
/// Frame stack: each frame is 16 bytes { ret_ip: i32, ret_base: i32, pad }.
const FRAMES_BASE: u32 = LOCALS_BASE + LOCAL_SLOTS * 16;
const FRAME_SLOTS: u32 = 4096;
/// Exception handler stack: 32 bytes { frames_len, catch_ip, base, stack_len, locals_len, pad }.
const HANDLERS_BASE: u32 = FRAMES_BASE + FRAME_SLOTS * 16;
const HANDLER_SLOTS: u32 = 1024;
/// Static data (tables, string table, scratch buffers) starts here.
const DATA_BASE: u32 = HANDLERS_BASE + HANDLER_SLOTS * 32;
/// Bump heap for strings and ranges.
const HEAP_SIZE: u32 = 1 << 20;

const PAGE: u32 = 65536;

// ---------------------------------------------------------------------------
// Internal opcodes of the flattened instruction table
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum WOp {
    Const = 0,
    Pop,
    True,
    False,
    Nil,
    GetGlobal,
    SetGlobal,
    GetLocal,
    SetLocal,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Not,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    BitNot,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Jump,
    JumpIfFalse,
    JumpIfTrue,
    Call,
    Return,
    MakeRange,
    IterLen,
    IterGet,
    Dup,
    RetNil,
    Halt,
    MakeArray,
    GetIndex,
    SetIndex,
    MakeClosure,
    Try,
    EndTry,
    Throw,
    UnpackArray,
    UnpackMap,
}

impl WOp {
    const COUNT: usize = 48;
}

// ---------------------------------------------------------------------------
// Lowering: Nova bytecode → flat instruction table + tables
// ---------------------------------------------------------------------------

/// One flattened instruction.
#[derive(Debug, Clone, Copy)]
struct Instr {
    op: WOp,
    a: i32,
    b: i32,
    line: i32,
}

/// A constant that survived validation (strings resolved later).
#[derive(Debug, Clone)]
enum ConstVal {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    StrArray(Vec<String>),
}

#[derive(Debug, Clone, Copy)]
enum GInit {
    Function(u32),
    Builtin(i32),
    Undef,
}

#[derive(Debug, Clone)]
struct GlobalDef {
    init: GInit,
}

#[derive(Debug, Clone, Copy)]
struct ChunkMeta {
    start: u32,
    nlocals: u32,
    arity: u32,
}

struct Lowered {
    instrs: Vec<Instr>,
    chunks: Vec<ChunkMeta>,
    /// Flat constant table; instructions carry absolute constant indices.
    consts: Vec<ConstVal>,
    globals: Vec<GlobalDef>,
}

fn unsupported(feature: &str) -> String {
    format!(
        "wasm: {} is not supported by the WASM backend yet",
        feature
    )
}

impl Lowered {
    fn build(program: &Program) -> Result<Lowered, String> {
        // ---- pass 1: collect global names (GetGlobal / SetGlobal operands) ----
        struct GlobalScan {
            name: String,
            has_set: bool,
            first_get_main: Option<usize>,
            first_set_main: Option<usize>,
        }
        let mut global_scans: Vec<GlobalScan> = Vec::new();
        let mut global_index: HashMap<String, u32> = HashMap::new();
        for (ci, ch) in program.chunks.iter().enumerate() {
            for (ip, op) in ch.code.iter().enumerate() {
                let (idx, is_set) = match op {
                    Op::GetGlobal(i) => (*i, false),
                    Op::SetGlobal(i) => (*i, true),
                    _ => continue,
                };
                let name = ch
                    .consts
                    .get(idx as usize)
                    .and_then(|v| v.as_str_ref())
                    .ok_or_else(|| "internal: global name is not a string".to_string())?
                    .to_string();
                let slot = match global_index.get(&name) {
                    Some(&s) => s as usize,
                    None => {
                        let s = global_scans.len();
                        global_index.insert(name.clone(), s as u32);
                        global_scans.push(GlobalScan {
                            name,
                            has_set: false,
                            first_get_main: None,
                            first_set_main: None,
                        });
                        s
                    }
                };
                let entry = &mut global_scans[slot];
                if is_set {
                    entry.has_set = true;
                    if ci == 0 && entry.first_set_main.is_none() {
                        entry.first_set_main = Some(ip);
                    }
                } else if ci == 0 && entry.first_get_main.is_none() {
                    entry.first_get_main = Some(ip);
                }
            }
        }

        // ---- resolve each global's initial value ----
        let mut globals: Vec<GlobalDef> = Vec::with_capacity(global_scans.len());
        for g in &global_scans {
            let read_before_set_in_main = match (g.first_get_main, g.first_set_main) {
                (Some(get_ip), Some(set_ip)) => get_ip < set_ip,
                (Some(_), None) => true,
                (None, _) => false,
            };
            let init = if let Some((_, rel)) = program.functions.iter().find(|(n, _)| n == &g.name) {
                GInit::Function(*rel as u32)
            } else if let Some(id) = builtin_id(&g.name) {
                if !builtin_supported(id as i32) {
                    if g.has_set && !read_before_set_in_main {
                        GInit::Undef
                    } else {
                        return Err(unsupported(&format!("builtin '{}'", g.name)));
                    }
                } else {
                    GInit::Builtin(id as i32)
                }
            } else {
                GInit::Undef
            };
            globals.push(GlobalDef { init });
        }

        // ---- pass 2: flatten instructions and constants ----
        let mut instrs: Vec<Instr> = Vec::new();
        let mut chunks: Vec<ChunkMeta> = Vec::new();
        let mut consts: Vec<ConstVal> = Vec::new();
        let mut const_base: Vec<u32> = Vec::new();

        for (ci, ch) in program.chunks.iter().enumerate() {
            let start = instrs.len() as u32;
            let cbase = consts.len() as u32;
            const_base.push(cbase);
            for (ip, op) in ch.code.iter().enumerate() {
                let line = ch.lines.get(ip).copied().unwrap_or(0) as i32;
                let instr = lower_op(op, ch, start, cbase, &global_index, line)?;
                instrs.push(instr);
            }
            // Falling off the end of a chunk: implicit `return nil` for
            // functions, end of program for the entry chunk. Jump targets
            // pointing one past the last instruction land here.
            instrs.push(Instr {
                op: if ci == 0 { WOp::Halt } else { WOp::RetNil },
                a: 0,
                b: 0,
                line: 0,
            });
            chunks.push(ChunkMeta {
                start,
                nlocals: ch.nlocals as u32,
                arity: ch.arity as u32,
            });
            for v in &ch.consts {
                consts.push(const_val(v)?);
            }
        }

        Ok(Lowered {
            instrs,
            chunks,
            consts,
            globals,
        })
    }
}

fn const_val(v: &Value) -> Result<ConstVal, String> {
    if v.is_nil() {
        return Ok(ConstVal::Nil);
    }
    if let Some(b) = v.as_bool() {
        return Ok(ConstVal::Bool(b));
    }
    if let Some(i) = v.as_int() {
        return Ok(ConstVal::Int(i));
    }
    if let Some(f) = v.as_float() {
        return Ok(ConstVal::Float(f));
    }
    if let Some(s) = v.as_str_ref() {
        return Ok(ConstVal::Str(s.to_string()));
    }
    if let Some(arr) = v.as_array() {
        let items = arr.borrow();
        let mut keys = Vec::with_capacity(items.len());
        for item in items.iter() {
            match item.as_str_ref() {
                Some(s) => keys.push(s.to_string()),
                None => return Err(unsupported("non-string array constant")),
            }
        }
        return Ok(ConstVal::StrArray(keys));
    }
    Err(unsupported(&format!("{} constant", v.type_name())))
}

fn lower_op(
    op: &Op,
    ch: &crate::bytecode::Chunk,
    chunk_start: u32,
    const_base: u32,
    globals: &HashMap<String, u32>,
    line: i32,
) -> Result<Instr, String> {
    use WOp as W;
    let simple = |op: WOp| Instr {
        op,
        a: 0,
        b: 0,
        line,
    };
    let global = |i: u32| -> Result<Instr, String> {
        let name = ch
            .consts
            .get(i as usize)
            .and_then(|v| v.as_str_ref())
            .ok_or_else(|| "internal: global name is not a string".to_string())?;
        let slot = *globals
            .get(name)
            .ok_or_else(|| "internal: global slot missing".to_string())?;
        Ok(Instr {
            op: W::GetGlobal,
            a: slot as i32,
            b: 0,
            line,
        })
    };
    Ok(match op {
        Op::Const(i) => Instr {
            op: W::Const,
            a: (const_base + *i) as i32,
            b: 0,
            line,
        },
        Op::Pop => simple(W::Pop),
        Op::True => simple(W::True),
        Op::False => simple(W::False),
        Op::Nil => simple(W::Nil),
        Op::GetGlobal(i) => global(*i)?,
        Op::SetGlobal(i) => Instr {
            op: W::SetGlobal,
            a: global(*i)?.a,
            b: 0,
            line,
        },
        Op::GetLocal(s) => Instr {
            op: W::GetLocal,
            a: *s as i32,
            b: 0,
            line,
        },
        Op::SetLocal(s) => Instr {
            op: W::SetLocal,
            a: *s as i32,
            b: 0,
            line,
        },
        Op::Add => simple(W::Add),
        Op::Sub => simple(W::Sub),
        Op::Mul => simple(W::Mul),
        Op::Div => simple(W::Div),
        Op::Mod => simple(W::Mod),
        Op::Neg => simple(W::Neg),
        Op::Not => simple(W::Not),
        Op::BitAnd => simple(W::BitAnd),
        Op::BitOr => simple(W::BitOr),
        Op::BitXor => simple(W::BitXor),
        Op::Shl => simple(W::Shl),
        Op::Shr => simple(W::Shr),
        Op::BitNot => simple(W::BitNot),
        Op::Eq => simple(W::Eq),
        Op::Ne => simple(W::Ne),
        Op::Lt => simple(W::Lt),
        Op::Le => simple(W::Le),
        Op::Gt => simple(W::Gt),
        Op::Ge => simple(W::Ge),
        Op::Jump(t) => Instr {
            op: W::Jump,
            a: (chunk_start + *t) as i32,
            b: 0,
            line,
        },
        Op::JumpIfFalse(t) => Instr {
            op: W::JumpIfFalse,
            a: (chunk_start + *t) as i32,
            b: 0,
            line,
        },
        Op::JumpIfTrue(t) => Instr {
            op: W::JumpIfTrue,
            a: (chunk_start + *t) as i32,
            b: 0,
            line,
        },
        Op::Call(argc) => Instr {
            op: W::Call,
            a: *argc as i32,
            b: 0,
            line,
        },
        Op::Return => simple(W::Return),
        Op::MakeRange => simple(W::MakeRange),
        Op::IterLen => simple(W::IterLen),
        Op::IterGet => simple(W::IterGet),
        Op::Dup => simple(W::Dup),
        Op::MakeArray(n) => Instr {
            op: W::MakeArray,
            a: *n as i32,
            b: 0,
            line,
        },
        Op::MakeClosure(chunk_idx, ncap) => Instr {
            op: W::MakeClosure,
            a: *chunk_idx as i32,
            b: *ncap as i32,
            line,
        },
        Op::Try(t) => Instr {
            op: W::Try,
            a: (chunk_start + *t) as i32,
            b: 0,
            line,
        },
        Op::EndTry => simple(W::EndTry),
        Op::Throw => simple(W::Throw),
        Op::UnpackArray(n) => Instr {
            op: W::UnpackArray,
            a: *n as i32,
            b: 0,
            line,
        },
        Op::UnpackMap(k) => Instr {
            op: W::UnpackMap,
            a: (const_base + *k) as i32,
            b: 0,
            line,
        },
        Op::GetIndex => simple(W::GetIndex),
        Op::SetIndex => simple(W::SetIndex),
    })
}

// ---------------------------------------------------------------------------
// Data layout: string table, tables and scratch buffers in linear memory
// ---------------------------------------------------------------------------

struct DataLayout {
    /// The single active data segment, placed at [`DATA_BASE`].
    data: Vec<u8>,
    pages: u32,
    heap_base: u32,
    heap_end: u32,
    globals_abs: u32,
    consts_abs: u32,
    instr_abs: u32,
    chunk_abs: u32,
    iovec_abs: u32,
    nwritten_abs: u32,
    numbuf_abs: u32,
    k256_abs: u32,
    crypto_buf_abs: u32,
    json_state_abs: u32,
    re_state_abs: u32,
    upper_multi_idx_abs: u32,
    upper_multi_idx_len: u32,
    upper_multi_bytes_abs: u32,
    upper_runs_abs: u32,
    upper_runs_len: u32,
    lower_multi_idx_abs: u32,
    lower_multi_idx_len: u32,
    lower_multi_bytes_abs: u32,
    lower_runs_abs: u32,
    lower_runs_len: u32,
    ws_ranges_abs: u32,
    ws_ranges_len: u32,
    /// Static message → (absolute offset, len) in the data segment.
    msg: HashMap<&'static str, (u32, u32)>,
    /// Every interned string → (absolute offset, len).
    strs: HashMap<String, (u32, u32)>,
}

/// Static strings every module needs. `MESSAGES` are runtime-error texts.
const STATIC_STRINGS: &[&str] = &[
    "true", "false", "nil", "\n", " ", "..", "-", "NaN", "inf", "<value>",
    "<function>", "<builtin>", "...", "assertion failed: ",
    "error: runtime error at line ", ": ", "[", "]", ", ", "{", "}", ": ",
    "\"", "bool", "int", "float", "string", "array", "range", "function",
    "builtin", "map", "null",
];

const MESSAGES: &[&str] = &[
    "division by zero",
    "modulo by zero",
    "division overflow",
    "value is not callable",
    "undefined variable",
    "function arity mismatch",
    "operand stack overflow",
    "call depth exceeded",
    "heap exhausted",
    "value is not iterable",
    "unsupported operand types",
    "iteration index out of range",
    "cannot compare values",
    "cannot convert value to string",
    "index out of range",
    "assertion failed",
    "pop from empty array",
    "key not found",
    "map: expected an even number of elements",
    "cannot convert value to int",
    "cannot convert value to float",
    "value is not a map",
    "map expects an array",
    "exception handler stack overflow",
    "cannot destructure value as array",
    "cannot destructure array: too short",
    "cannot destructure value as map",
    "sqrt of negative number",
    "split expects a non-empty separator",
    "ord expects a non-empty string",
    "chr expects a valid Unicode codepoint",
    "repeat expects a non-negative count",
    "min expects a non-empty array",
    "max expects a non-empty array",
    "sort expects all numbers or all strings",
    "expected a number",
    "expected a string",
    "expected an int",
    "expected an array",
    "expected a string or array",
    "bit index out of range (expected 0..63)",
    "clamp: lo must not exceed hi",
    "expected a bool",
    "json_parse: invalid JSON",
    "json_parse: maximum nesting depth exceeded",
    "json_stringify: cannot serialize non-finite float",
    "json_stringify: cannot serialize value",
    "json_stringify: map keys must be strings",
    "json_stringify: maximum nesting depth exceeded",
    "re: invalid pattern",
    "re: pattern step limit exceeded",
];

fn pack(off: u32, len: u32) -> i64 {
    (((len as u64) << 32) | off as u64) as i64
}

fn align16(v: u32) -> u32 {
    (v + 15) & !15
}

impl DataLayout {
    fn build(l: &Lowered) -> DataLayout {
        // ---- 1. intern every string first (offsets must be stable) ----
        let mut data: Vec<u8> = Vec::new();
        let mut strs: HashMap<String, (u32, u32)> = HashMap::new();
        let intern = |s: &str, data: &mut Vec<u8>, strs: &mut HashMap<String, (u32, u32)>| {
            if let Some(v) = strs.get(s) {
                return *v;
            }
            let off = DATA_BASE + data.len() as u32;
            data.extend_from_slice(s.as_bytes());
            let v = (off, s.len() as u32);
            strs.insert(s.to_string(), v);
            v
        };
        for s in STATIC_STRINGS {
            intern(s, &mut data, &mut strs);
        }
        for m in MESSAGES {
            intern(m, &mut data, &mut strs);
        }
        for c in &l.consts {
            match c {
                ConstVal::Str(s) => {
                    intern(s, &mut data, &mut strs);
                }
                ConstVal::StrArray(items) => {
                    for s in items {
                        intern(s, &mut data, &mut strs);
                    }
                }
                _ => {}
            }
        }
        let mut msg: HashMap<&'static str, (u32, u32)> = HashMap::new();
        for m in MESSAGES {
            msg.insert(m, strs[*m]);
        }

        // ---- 2. tables (addresses depend only on the strings above) ----
        let globals_abs = DATA_BASE + data.len() as u32;
        for g in &l.globals {
            let (tag, payload): (i32, i64) = match g.init {
                GInit::Function(rel) => (T_FUNCTION, rel as i64),
                GInit::Builtin(id) => (T_BUILTIN, id as i64),
                GInit::Undef => (T_UNDEF, 0),
            };
            push_slot(&mut data, tag, payload);
        }

        // Emit static array buffers + headers for StrArray constants first.
        let mut arr_hdrs: Vec<Option<u32>> = Vec::with_capacity(l.consts.len());
        for c in &l.consts {
            if let ConstVal::StrArray(items) = c {
                let buf_abs = DATA_BASE + data.len() as u32;
                for s in items {
                    let (off, len) = strs[s];
                    push_slot(&mut data, T_STR, pack(off, len));
                }
                let hdr_abs = DATA_BASE + data.len() as u32;
                let n = items.len() as u32;
                data.extend_from_slice(&n.to_le_bytes());
                data.extend_from_slice(&n.to_le_bytes());
                data.extend_from_slice(&buf_abs.to_le_bytes());
                data.extend_from_slice(&0u32.to_le_bytes());
                arr_hdrs.push(Some(hdr_abs));
            } else {
                arr_hdrs.push(None);
            }
        }

        let consts_abs = DATA_BASE + data.len() as u32;
        for (ci, c) in l.consts.iter().enumerate() {
            let (tag, payload) = match c {
                ConstVal::Nil => (T_NIL, 0),
                ConstVal::Bool(b) => (T_BOOL, *b as i64),
                ConstVal::Int(i) => (T_INT, *i),
                ConstVal::Float(f) => (T_FLOAT, f.to_bits() as i64),
                ConstVal::Str(s) => {
                    let (off, len) = strs[s];
                    (T_STR, pack(off, len))
                }
                ConstVal::StrArray(_) => (T_ARRAY, arr_hdrs[ci].expect("hdr") as i64),
            };
            push_slot(&mut data, tag, payload);
        }

        let instr_abs = DATA_BASE + data.len() as u32;
        for ins in &l.instrs {
            data.extend_from_slice(&(ins.op as u8 as u32).to_le_bytes());
            data.extend_from_slice(&(ins.a as u32).to_le_bytes());
            data.extend_from_slice(&(ins.b as u32).to_le_bytes());
            data.extend_from_slice(&(ins.line as u32).to_le_bytes());
        }

        let chunk_abs = DATA_BASE + data.len() as u32;
        for c in &l.chunks {
            data.extend_from_slice(&c.start.to_le_bytes());
            data.extend_from_slice(&c.nlocals.to_le_bytes());
            data.extend_from_slice(&c.arity.to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
        }

        // ---- 3. scratch ----
        let iovec_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&[0u8; 8]);
        let nwritten_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&[0u8; 4]);
        let numbuf_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&[0u8; 64]);

        // SHA-256 round constants (FIPS 180-4)
        let k256_abs = DATA_BASE + data.len() as u32;
        const K256: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        for kw in K256 {
            data.extend_from_slice(&kw.to_le_bytes());
        }
        // Crypto scratch: out32(0), h32(32), ipad64(64), opad64(128), blk64(192), w256(256), inner32(512)
        let crypto_buf_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&[0u8; 544]);
        let json_state_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&[0u8; 64]);
        let re_state_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&[0u8; 128]);

        // Unicode case & whitespace tables generated from Rust std (exact VM parity).
        let (upper_multi_idx, upper_multi_bytes, upper_runs) = build_case_tables(true);
        let (lower_multi_idx, lower_multi_bytes, lower_runs) = build_case_tables(false);
        let ws_ranges = build_ws_ranges();

        let pad4 = |d: &mut Vec<u8>| {
            while d.len() % 4 != 0 {
                d.push(0);
            }
        };
        pad4(&mut data);
        let upper_multi_idx_abs = DATA_BASE + data.len() as u32;
        let upper_multi_idx_len = upper_multi_idx.len() as u32;
        for (cp, off, len) in upper_multi_idx {
            data.extend_from_slice(&cp.to_le_bytes());
            data.extend_from_slice(&(off as u32).to_le_bytes());
            data.extend_from_slice(&(len as u32).to_le_bytes());
        }
        let upper_multi_bytes_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&upper_multi_bytes);
        pad4(&mut data);
        let upper_runs_abs = DATA_BASE + data.len() as u32;
        let upper_runs_len = upper_runs.len() as u32;
        for (st, en, step, delta) in upper_runs {
            data.extend_from_slice(&st.to_le_bytes());
            data.extend_from_slice(&en.to_le_bytes());
            data.extend_from_slice(&step.to_le_bytes());
            data.extend_from_slice(&delta.to_le_bytes());
        }
        let lower_multi_idx_abs = DATA_BASE + data.len() as u32;
        let lower_multi_idx_len = lower_multi_idx.len() as u32;
        for (cp, off, len) in lower_multi_idx {
            data.extend_from_slice(&cp.to_le_bytes());
            data.extend_from_slice(&(off as u32).to_le_bytes());
            data.extend_from_slice(&(len as u32).to_le_bytes());
        }
        let lower_multi_bytes_abs = DATA_BASE + data.len() as u32;
        data.extend_from_slice(&lower_multi_bytes);
        pad4(&mut data);
        let lower_runs_abs = DATA_BASE + data.len() as u32;
        let lower_runs_len = lower_runs.len() as u32;
        for (st, en, step, delta) in lower_runs {
            data.extend_from_slice(&st.to_le_bytes());
            data.extend_from_slice(&en.to_le_bytes());
            data.extend_from_slice(&step.to_le_bytes());
            data.extend_from_slice(&delta.to_le_bytes());
        }
        let ws_ranges_abs = DATA_BASE + data.len() as u32;
        let ws_ranges_len = ws_ranges.len() as u32;
        for (st, en) in ws_ranges {
            data.extend_from_slice(&st.to_le_bytes());
            data.extend_from_slice(&en.to_le_bytes());
        }

        let heap_base = align16(DATA_BASE + data.len() as u32);
        let heap_end = heap_base + HEAP_SIZE;
        // Extra zero-initialized scratch above heap_end for regex bt/undo/saves (0 file bytes).
        let pages = (heap_end + 131072 + PAGE - 1) / PAGE;

        DataLayout {
            data,
            pages,
            heap_base,
            heap_end,
            globals_abs,
            consts_abs,
            instr_abs,
            chunk_abs,
            iovec_abs,
            nwritten_abs,
            numbuf_abs,
            k256_abs,
            crypto_buf_abs,
            json_state_abs,
            re_state_abs,
            upper_multi_idx_abs,
            upper_multi_idx_len,
            upper_multi_bytes_abs,
            upper_runs_abs,
            upper_runs_len,
            lower_multi_idx_abs,
            lower_multi_idx_len,
            lower_multi_bytes_abs,
            lower_runs_abs,
            lower_runs_len,
            ws_ranges_abs,
            ws_ranges_len,
            msg,
            strs,
        }
    }

    fn msg(&self, m: &str) -> (u32, u32) {
        self.msg[m]
    }
}

fn push_slot(out: &mut Vec<u8>, tag: i32, payload: i64) {
    out.extend_from_slice(&(tag as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // padding: payload sits at +8
    out.extend_from_slice(&(payload as u64).to_le_bytes());
}

/// Build compact sorted Unicode case-mapping tables directly from Rust std
/// (`char::to_uppercase` / `char::to_lowercase`) so WASM matches the VM across
/// all non-ASCII Unicode codepoints 0x80..=0x10FFFF.
fn build_case_tables(to_upper: bool) -> (Vec<(u32, usize, usize)>, Vec<u8>, Vec<(u32, u32, u32, i32)>) {
    let mut multi_idx: Vec<(u32, usize, usize)> = Vec::new();
    let mut multi_bytes: Vec<u8> = Vec::new();
    let mut singles: Vec<(u32, i32)> = Vec::new();
    for cp in 0x80u32..=0x10ffffu32 {
        let Some(ch) = char::from_u32(cp) else { continue };
        let mapped: String = if to_upper {
            ch.to_uppercase().collect()
        } else {
            ch.to_lowercase().collect()
        };
        let mut it = mapped.chars();
        let Some(first) = it.next() else { continue };
        if it.next().is_none() {
            if first != ch {
                singles.push((cp, first as i32 - cp as i32));
            }
        } else {
            let off = multi_bytes.len();
            multi_bytes.extend_from_slice(mapped.as_bytes());
            multi_idx.push((cp, off, mapped.len()));
        }
    }
    let mut runs: Vec<(u32, u32, u32, i32)> = Vec::new();
    let mut i = 0;
    while i < singles.len() {
        let (st, delta) = singles[i];
        if i + 1 < singles.len() && singles[i + 1].1 == delta {
            let step = singles[i + 1].0 - st;
            if step == 1 || step == 2 {
                let mut end = singles[i + 1].0;
                let mut j = i + 2;
                while j < singles.len() && singles[j].1 == delta && singles[j].0 == end + step {
                    end = singles[j].0;
                    j += 1;
                }
                runs.push((st, end, step, delta));
                i = j;
                continue;
            }
        }
        runs.push((st, st, 1, delta));
        i += 1;
    }
    (multi_idx, multi_bytes, runs)
}

fn build_ws_ranges() -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut cur: Option<(u32, u32)> = None;
    for cp in 0u32..=0x10ffffu32 {
        let Some(ch) = char::from_u32(cp) else { continue };
        if ch.is_whitespace() {
            match cur {
                Some((st, en)) if en + 1 == cp => cur = Some((st, cp)),
                Some(r) => {
                    ranges.push(r);
                    cur = Some((cp, cp));
                }
                None => cur = Some((cp, cp)),
            }
        }
    }
    if let Some(r) = cur {
        ranges.push(r);
    }
    ranges
}

// ---------------------------------------------------------------------------
// WASM binary encoding primitives
// ---------------------------------------------------------------------------

fn uleb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn sleb64(mut v: i64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        let done = (v == 0 && b & 0x40 == 0) || (v == -1 && b & 0x40 != 0);
        out.push(if done { b } else { b | 0x80 });
        if done {
            break;
        }
    }
}

fn sleb32(v: i32, out: &mut Vec<u8>) {
    sleb64(v as i64, out)
}

fn push_name(s: &str, out: &mut Vec<u8>) {
    uleb(s.len() as u32, out);
    out.extend_from_slice(s.as_bytes());
}

fn push_section(id: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    uleb(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

// ---------------------------------------------------------------------------
// Instruction emitter
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Vt {
    I32,
    I64,
    F64,
}

impl Vt {
    fn byte(self) -> u8 {
        match self {
            Vt::I32 => 0x7f,
            Vt::I64 => 0x7e,
            Vt::F64 => 0x7c,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ctl {
    Block,
    Loop,
    If,
}

/// A function body under construction: instruction bytes plus the declared
/// locals and the control stack used to resolve branch depths.
struct Code {
    bytes: Vec<u8>,
    ctl: Vec<Ctl>,
    /// Non-parameter locals, run-length encoded as (count, type).
    locals: Vec<(u32, Vt)>,
    nlocals: u32,
    nparams: u32,
    unwind: Option<usize>,
}

impl Code {
    fn new(nparams: u32) -> Code {
        Code {
            bytes: Vec::new(),
            ctl: Vec::new(),
            locals: Vec::new(),
            nlocals: 0,
            nparams,
            unwind: None,
        }
    }

    /// Declare a new local of type `t`, returning its index.
    fn local(&mut self, t: Vt) -> u32 {
        let idx = self.nparams + self.nlocals;
        self.nlocals += 1;
        match self.locals.last_mut() {
            Some((n, lt)) if *lt == t => *n += 1,
            _ => self.locals.push((1, t)),
        }
        idx
    }

    fn raw(&mut self, b: u8) {
        self.bytes.push(b);
    }
    fn u(&mut self, v: u32) {
        uleb(v, &mut self.bytes);
    }

    fn i32_const(&mut self, v: i32) {
        self.raw(0x41);
        sleb32(v, &mut self.bytes);
    }
    fn i64_const(&mut self, v: i64) {
        self.raw(0x42);
        sleb64(v, &mut self.bytes);
    }
    fn f64_const(&mut self, v: f64) {
        self.raw(0x44);
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }
    fn local_get(&mut self, i: u32) {
        self.raw(0x20);
        self.u(i);
    }
    fn local_set(&mut self, i: u32) {
        self.raw(0x21);
        self.u(i);
    }
    fn local_tee(&mut self, i: u32) {
        self.raw(0x22);
        self.u(i);
    }
    fn global_get(&mut self, i: u32) {
        self.raw(0x23);
        self.u(i);
    }
    fn global_set(&mut self, i: u32) {
        self.raw(0x24);
        self.u(i);
    }
    fn call(&mut self, f: u32) {
        self.raw(0x10);
        self.u(f);
    }
    fn drop(&mut self) {
        self.raw(0x1a);
    }
    fn return_(&mut self) {
        self.raw(0x0f);
    }
    fn unreachable(&mut self) {
        self.raw(0x00);
    }

    fn block(&mut self) -> usize {
        self.raw(0x02);
        self.raw(0x40);
        self.ctl.push(Ctl::Block);
        self.ctl.len() - 1
    }
    fn loop_(&mut self) -> usize {
        self.raw(0x03);
        self.raw(0x40);
        self.ctl.push(Ctl::Loop);
        self.ctl.len() - 1
    }
    fn if_(&mut self) -> usize {
        self.raw(0x04);
        self.raw(0x40);
        self.ctl.push(Ctl::If);
        self.ctl.len() - 1
    }
    fn else_(&mut self) {
        debug_assert_eq!(self.ctl.last(), Some(&Ctl::If));
        self.raw(0x05);
    }
    fn end(&mut self) {
        self.ctl.pop().expect("end without open block");
        self.raw(0x0b);
    }
    fn depth(&self, label: usize) -> u32 {
        (self.ctl.len() - 1 - label) as u32
    }
    fn br(&mut self, label: usize) {
        self.raw(0x0c);
        self.u(self.depth(label));
    }
    fn br_if(&mut self, label: usize) {
        self.raw(0x0d);
        self.u(self.depth(label));
    }
    fn br_table(&mut self, labels: &[usize], default: usize) {
        self.raw(0x0e);
        self.u(labels.len() as u32);
        for &l in labels {
            self.u(self.depth(l));
        }
        self.u(self.depth(default));
    }

    fn i32_load(&mut self, off: u32) {
        self.raw(0x28);
        self.u(2);
        self.u(off);
    }
    fn i64_load(&mut self, off: u32) {
        self.raw(0x29);
        self.u(3);
        self.u(off);
    }
    fn i32_load8_u(&mut self, off: u32) {
        self.raw(0x2d);
        self.u(0);
        self.u(off);
    }
    fn i32_store(&mut self, off: u32) {
        self.raw(0x36);
        self.u(2);
        self.u(off);
    }
    fn i64_store(&mut self, off: u32) {
        self.raw(0x37);
        self.u(3);
        self.u(off);
    }
    fn i32_store8(&mut self, off: u32) {
        self.raw(0x3a);
        self.u(0);
        self.u(off);
    }
    fn memory_copy(&mut self) {
        self.raw(0xfc);
        self.u(10);
        self.u(0);
        self.u(0);
    }
    fn memory_fill(&mut self) {
        self.raw(0xfc);
        self.u(11);
        self.u(0);
    }

    fn op(&mut self, b: u8) {
        self.raw(b);
    }

    /// Encode the locals declaration + body (caller adds the final `end`).
    fn body(&self) -> Vec<u8> {
        debug_assert!(self.ctl.is_empty(), "unclosed control frames");
        let mut out = Vec::new();
        uleb(self.locals.len() as u32, &mut out);
        for (n, t) in &self.locals {
            uleb(*n, &mut out);
            out.push(t.byte());
        }
        out.extend_from_slice(&self.bytes);
        out.push(0x0b); // function end
        out
    }
}

// ---------------------------------------------------------------------------
// Module builder
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
struct Sig {
    params: Vec<Vt>,
    results: Vec<Vt>,
}

struct FuncDef {
    sig: Sig,
    code: Code,
}

struct ModuleBuilder {
    types: Vec<Sig>,
    /// (module, name, type index) for the single WASI import.
    imports: Vec<(String, String, u32)>,
    funcs: Vec<FuncDef>,
    globals: Vec<(Vt, bool, Vec<u8>)>,
    exports: Vec<(String, u8, u32)>,
    memory_pages: u32,
    data: Vec<u8>,
}

impl ModuleBuilder {
    fn new() -> ModuleBuilder {
        ModuleBuilder {
            types: Vec::new(),
            imports: Vec::new(),
            funcs: Vec::new(),
            globals: Vec::new(),
            exports: Vec::new(),
            memory_pages: 0,
            data: Vec::new(),
        }
    }

    fn type_idx(&mut self, sig: &Sig) -> u32 {
        if let Some(i) = self.types.iter().position(|t| t == sig) {
            return i as u32;
        }
        self.types.push(sig.clone());
        (self.types.len() - 1) as u32
    }

    fn add_func(&mut self, params: Vec<Vt>, results: Vec<Vt>, code: Code) -> u32 {
        let sig = Sig { params, results };
        self.type_idx(&sig);
        let idx = self.imports.len() as u32 + self.funcs.len() as u32;
        self.funcs.push(FuncDef { sig, code });
        idx
    }

    fn to_bytes(self, module_name: Option<&str>) -> Vec<u8> {
        let mut out: Vec<u8> = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

        // Type section
        let mut p = Vec::new();
        uleb(self.types.len() as u32, &mut p);
        for t in &self.types {
            p.push(0x60);
            uleb(t.params.len() as u32, &mut p);
            for v in &t.params {
                p.push(v.byte());
            }
            uleb(t.results.len() as u32, &mut p);
            for v in &t.results {
                p.push(v.byte());
            }
        }
        push_section(1, &p, &mut out);

        // Import section
        if !self.imports.is_empty() {
            let mut p = Vec::new();
            uleb(self.imports.len() as u32, &mut p);
            for (m, n, t) in &self.imports {
                push_name(m, &mut p);
                push_name(n, &mut p);
                p.push(0x00); // func import
                uleb(*t, &mut p);
            }
            push_section(2, &p, &mut out);
        }

        // Function section
        let mut p = Vec::new();
        uleb(self.funcs.len() as u32, &mut p);
        for f in &self.funcs {
            let t = self
                .types
                .iter()
                .position(|t| *t == f.sig)
                .expect("function type is registered") as u32;
            uleb(t, &mut p);
        }
        push_section(3, &p, &mut out);

        // Memory section
        let mut p = Vec::new();
        uleb(1, &mut p);
        p.push(0x00); // min only
        uleb(self.memory_pages, &mut p);
        push_section(5, &p, &mut out);

        // Global section
        if !self.globals.is_empty() {
            let mut p = Vec::new();
            uleb(self.globals.len() as u32, &mut p);
            for (t, mutable, init) in &self.globals {
                p.push(t.byte());
                p.push(*mutable as u8);
                p.extend_from_slice(init);
                p.push(0x0b);
            }
            push_section(6, &p, &mut out);
        }

        // Export section
        let mut p = Vec::new();
        uleb(self.exports.len() as u32, &mut p);
        for (name, kind, idx) in &self.exports {
            push_name(name, &mut p);
            p.push(*kind);
            uleb(*idx, &mut p);
        }
        push_section(7, &p, &mut out);

        // Code section
        let mut p = Vec::new();
        uleb(self.funcs.len() as u32, &mut p);
        for f in &self.funcs {
            let body = f.code.body();
            uleb(body.len() as u32, &mut p);
            p.extend_from_slice(&body);
        }
        push_section(10, &p, &mut out);

        // Data section (one active segment at DATA_BASE)
        let mut p = Vec::new();
        uleb(1, &mut p);
        p.push(0x00); // active, memory 0
        p.push(0x41); // i32.const
        sleb32(DATA_BASE as i32, &mut p);
        p.push(0x0b);
        uleb(self.data.len() as u32, &mut p);
        p.extend_from_slice(&self.data);
        push_section(11, &p, &mut out);

        // Name section (module name only)
        if let Some(name) = module_name {
            let mut sub = Vec::new();
            push_name(name, &mut sub);
            let mut p = Vec::new();
            push_name("name", &mut p);
            p.push(0x00);
            uleb(sub.len() as u32, &mut p);
            p.extend_from_slice(&sub);
            push_section(0, &p, &mut out);
        }

        out
    }
}

// ---------------------------------------------------------------------------
// Helper function indices
// ---------------------------------------------------------------------------

/// WASM function index of every runtime helper, filled as functions are built.
#[derive(Clone, Copy, Default)]
struct Ids {
    write: u32,
    alloc: u32,
    itoa: u32,
    print_int_fd: u32,
    fmt_f64: u32,
    print_f64: u32,
    print_value: u32,
    print_args: u32,
    concat: u32,
    str_eq: u32,
    str_cmp: u32,
    chars_len: u32,
    char_at: u32,
    int_to_str: u32,
    str_of: u32,
    truthy: u32,
    eqv: u32,
    cmpv: u32,
    fail_msg: u32,
    map_find: u32,
    map_put: u32,
    map_new: u32,
    arr_append: u32,
    parse_int: u32,
    parse_float: u32,
    round_f64: u32,
    str_find_bytes: u32,
    str_count_chars: u32,
    str_starts_with: u32,
    str_ends_with: u32,
    str_case: u32,
    str_trim: u32,
    str_repeat: u32,
    utf8_len: u32,
    utf8_ord: u32,
    utf8_chr: u32,
    str_chars: u32,
    str_lines: u32,
    str_split: u32,
    str_replace: u32,
    str_reverse: u32,
    str_slice: u32,
    arr_new: u32,
    arr_sort: u32,
    swap_bytes: u32,
    reverse_bits: u32,
    hypot_f64: u32,
    ln_f64: u32,
    exp_f64: u32,
    pow_f64: u32,
    sha256_raw: u32,
    sha256_hex: u32,
    hmac_sha256: u32,
    crc32: u32,
    adler32: u32,
    is_ws_cp: u32,
    buf_push_byte: u32,
    buf_push_utf8: u32,
    json_skip_ws: u32,
    json_hex4: u32,
    json_parse_str: u32,
    json_parse_num: u32,
    json_parse_val: u32,
    json_parse_top: u32,
    json_escape_str: u32,
    json_write_val: u32,
    json_serialize: u32,
    re_emit: u32,
    re_class_push: u32,
    re_shift_split: u32,
    re_copy_range: u32,
    re_peek_cp: u32,
    re_next_cp: u32,
    re_parse_uint: u32,
    re_parse_class: u32,
    re_parse_atom: u32,
    re_parse_repeat: u32,
    re_parse_concat: u32,
    re_parse_alt: u32,
    re_compile: u32,
    re_exec_at: u32,
    re_find_from: u32,
    re_replace_str: u32,
    run: u32,
}

/// Mutable module globals.
const G_HEAP: u32 = 0;
const G_HSP: u32 = 1;
const G_THROWING: u32 = 2;
const G_THROW_VAL: u32 = 3;
const G_THROW_LINE: u32 = 4;
const G_PARSE_OK: u32 = 5;
const G_DEPTH: u32 = 6;
const MAX_DEPTH: i32 = 100;

/// Store a static byte string at an absolute address (used for "NaN"/"inf").
fn store_bytes(c: &mut Code, at: u32, bytes: &[u8]) {
    for (i, b) in bytes.iter().enumerate() {
        c.i32_const((at + i as u32) as i32);
        c.i32_const(*b as i32);
        c.i32_store8(0);
    }
}

// ---------------------------------------------------------------------------
// Helper: write(ptr, len, fd) -> ()   [WASI fd_write]
// ---------------------------------------------------------------------------

fn gen_write(m: &mut ModuleBuilder, d: &DataLayout) -> u32 {
    let mut c = Code::new(3);
    let (ptr, len, fd) = (0u32, 1u32, 2u32);
    c.i32_const(d.iovec_abs as i32);
    c.local_get(ptr);
    c.i32_store(0);
    c.i32_const(d.iovec_abs as i32);
    c.local_get(len);
    c.i32_store(4);
    c.local_get(fd);
    c.i32_const(d.iovec_abs as i32);
    c.i32_const(1);
    c.i32_const(d.nwritten_abs as i32);
    c.call(0);
    c.drop();
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32], vec![], c)
}

// ---------------------------------------------------------------------------
// Helper: itoa(v: i64) -> i32   [decimal digits at NUMBUF, returns length]
// ---------------------------------------------------------------------------

fn gen_itoa(m: &mut ModuleBuilder, d: &DataLayout) -> u32 {
    let mut c = Code::new(1);
    let v = 0u32;
    let u = c.local(Vt::I64);
    let neg = c.local(Vt::I32);
    let ptr = c.local(Vt::I32);
    let end = c.local(Vt::I32);
    let dgt = c.local(Vt::I64);
    // neg = v < 0
    c.local_get(v);
    c.i64_const(0);
    c.op(0x53);
    c.local_set(neg);
    // u = neg ? 0 - v : v
    c.local_get(neg);
    c.if_();
    c.i64_const(0);
    c.local_get(v);
    c.op(0x7d);
    c.local_set(u);
    c.else_();
    c.local_get(v);
    c.local_set(u);
    c.end();
    // ptr = end = NUMBUF + 32
    c.i32_const((d.numbuf_abs + 32) as i32);
    c.local_tee(end);
    c.local_set(ptr);
    // if u == 0 → "0"
    c.local_get(u);
    c.op(0x50);
    c.if_();
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6b);
    c.local_tee(ptr);
    c.i32_const(48);
    c.i32_store8(0);
    c.else_();
    let lp = c.loop_();
    // dgt = u % 10
    c.local_get(u);
    c.i64_const(10);
    c.op(0x82);
    c.local_set(dgt);
    // ptr -= 1; store8(ptr, dgt + '0')
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6b);
    c.local_tee(ptr);
    c.local_get(dgt);
    c.op(0xa7);
    c.i32_const(48);
    c.op(0x6a);
    c.i32_store8(0);
    // u /= 10; continue while u != 0
    c.local_get(u);
    c.i64_const(10);
    c.op(0x80);
    c.local_tee(u);
    c.op(0x50);
    c.op(0x45);
    c.br_if(lp);
    c.end();
    c.end();
    // negative sign
    c.local_get(neg);
    c.if_();
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6b);
    c.local_tee(ptr);
    c.i32_const(45);
    c.i32_store8(0);
    c.end();
    // memory.copy(NUMBUF, ptr, end - ptr)
    c.i32_const(d.numbuf_abs as i32);
    c.local_get(ptr);
    c.local_get(end);
    c.local_get(ptr);
    c.op(0x6b);
    c.memory_copy();
    // return end - ptr
    c.local_get(end);
    c.local_get(ptr);
    c.op(0x6b);
    m.add_func(vec![Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: print_int_fd(v: i64, fd: i32) -> ()
// ---------------------------------------------------------------------------

fn gen_print_int_fd(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (v, fd) = (0u32, 1u32);
    c.i32_const(d.numbuf_abs as i32);
    c.local_get(v);
    c.call(ids.itoa);
    c.local_get(fd);
    c.call(ids.write);
    m.add_func(vec![Vt::I64, Vt::I32], vec![], c)
}

// ---------------------------------------------------------------------------
// Helper: fmt_f64(bits: i64) -> i32
//   Formats the absolute value of the float at NUMBUF, returns the length.
//   Integral values print exactly; fractional values print up to 6 digits;
//   huge magnitudes fall back to a 6-digit scientific approximation.
// ---------------------------------------------------------------------------

fn gen_fmt_f64(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let v = 0u32;
    let f = c.local(Vt::F64);
    let g = c.local(Vt::F64);
    let h = c.local(Vt::F64);
    let n = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let exp = c.local(Vt::I32);
    let dot = c.local(Vt::I32);
    let trim = c.local(Vt::I32);
    let nb = d.numbuf_abs as i32;

    // f = abs(reinterpret(bits))
    c.local_get(v);
    c.op(0xbf);
    c.op(0x99);
    c.local_set(f);

    // NaN
    c.local_get(f);
    c.local_get(f);
    c.op(0x62);
    c.if_();
    store_bytes(&mut c, d.numbuf_abs, b"NaN");
    c.i32_const(3);
    c.return_();
    c.end();

    // infinity: (f - f) != 0
    c.local_get(f);
    c.local_get(f);
    c.op(0xa1);
    c.f64_const(0.0);
    c.op(0x62);
    c.if_();
    store_bytes(&mut c, d.numbuf_abs, b"inf");
    c.i32_const(3);
    c.return_();
    c.end();

    // if f > 9.2e18 → scientific approximation
    c.local_get(f);
    c.f64_const(9.2e18);
    c.op(0x64);
    c.if_();
    c.i32_const(0);
    c.local_set(exp);
    let lp = c.loop_();
    let done = c.block();
    c.local_get(f);
    c.f64_const(10.0);
    c.op(0x63); // f < 10 → done
    c.br_if(done);
    c.local_get(f);
    c.f64_const(10.0);
    c.op(0xa3);
    c.local_set(f);
    c.local_get(exp);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(exp);
    c.br(lp);
    c.end();
    c.end();
    // exponent digits first, parked at NUMBUF + 16
    c.local_get(exp);
    c.op(0xac);
    c.call(ids.itoa);
    c.local_set(i);
    c.i32_const((d.numbuf_abs + 16) as i32);
    c.i32_const(d.numbuf_abs as i32);
    c.local_get(i);
    c.memory_copy();
    // mantissa integer part (single digit) at NUMBUF
    c.local_get(f);
    c.op(0x9d);
    c.op(0xb0);
    c.call(ids.itoa);
    c.local_set(n);
    // '.' and 5 fractional digits
    c.i32_const(nb);
    c.local_get(n);
    c.op(0x6a);
    c.i32_const(46);
    c.i32_store8(0);
    c.local_get(n);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(n);
    c.local_get(f);
    c.op(0x9d);
    c.local_get(f);
    c.op(0xa1);
    c.local_set(g);
    for _ in 0..5 {
        c.local_get(g);
        c.f64_const(10.0);
        c.op(0xa2);
        c.local_tee(g);
        c.op(0x9d);
        c.local_set(h);
        c.i32_const(nb);
        c.local_get(n);
        c.op(0x6a);
        c.local_get(h);
        c.op(0xaa);
        c.i32_const(48);
        c.op(0x6a);
        c.i32_store8(0);
        c.local_get(n);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(n);
        c.local_get(g);
        c.local_get(h);
        c.op(0xa1);
        c.local_set(g);
    }
    // 'e'
    c.i32_const(nb);
    c.local_get(n);
    c.op(0x6a);
    c.i32_const(101);
    c.i32_store8(0);
    c.local_get(n);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(n);
    // exponent digits after 'e'
    c.i32_const(nb);
    c.local_get(n);
    c.op(0x6a);
    c.i32_const((d.numbuf_abs + 16) as i32);
    c.local_get(i);
    c.memory_copy();
    c.local_get(n);
    c.local_get(i);
    c.op(0x6a);
    c.return_();
    c.end();

    // normal path: whole part
    c.local_get(f);
    c.op(0x9d); // trunc
    c.local_tee(g);
    c.op(0xb0); // i64.trunc_f64_s
    c.call(ids.itoa);
    c.local_set(n);
    // frac = f - whole
    c.local_get(f);
    c.local_get(g);
    c.op(0xa1);
    c.local_set(g);
    c.local_get(g);
    c.f64_const(0.0);
    c.op(0x64); // frac > 0
    c.if_();
    // remember where the fraction starts and the last significant digit
    c.local_get(n);
    c.local_set(dot);
    c.i32_const(0);
    c.local_set(trim);
    // '.' at NUMBUF + n
    c.i32_const(nb);
    c.local_get(n);
    c.op(0x6a);
    c.i32_const(46);
    c.i32_store8(0);
    c.local_get(n);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(n);
    c.i32_const(0);
    c.local_set(i);
    let exit = c.block();
    let lp = c.loop_();
    // g *= 10; h = trunc(g)
    c.local_get(g);
    c.f64_const(10.0);
    c.op(0xa2);
    c.local_tee(g);
    c.op(0x9d);
    c.local_set(h);
    // store digit
    c.i32_const(nb);
    c.local_get(n);
    c.op(0x6a);
    c.local_get(h);
    c.op(0xaa); // i32.trunc_f64_s
    c.i32_const(48);
    c.op(0x6a);
    c.i32_store8(0);
    // remember the last non-zero digit
    c.local_get(h);
    c.op(0xaa);
    c.if_();
    c.local_get(n);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(trim);
    c.end();
    c.local_get(n);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(n);
    // g -= h
    c.local_get(g);
    c.local_get(h);
    c.op(0xa1);
    c.local_set(g);
    // i += 1; stop after 6 digits or when the remainder is zero
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_tee(i);
    c.i32_const(6);
    c.op(0x4e); // i >= 6
    c.br_if(exit);
    c.local_get(g);
    c.f64_const(0.0);
    c.op(0x61);
    c.br_if(exit);
    c.br(lp);
    c.end();
    c.end();
    // drop trailing zeros: n = trim > dot ? trim : dot
    c.local_get(trim);
    c.local_get(dot);
    c.op(0x4a);
    c.if_();
    c.local_get(trim);
    c.local_set(n);
    c.else_();
    c.local_get(dot);
    c.local_set(n);
    c.end();
    c.end();
    c.local_get(n);
    m.add_func(vec![Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: alloc(n: i32) -> i32   [bump allocator on the heap region]
// ---------------------------------------------------------------------------

fn gen_alloc(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let n = 0u32;
    // n = (n + 15) & !15
    c.local_get(n);
    c.i32_const(15);
    c.op(0x6a);
    c.i32_const(-16);
    c.op(0x71);
    c.local_set(n);
    // if heap_ptr + n > HEAP_END → error
    c.global_get(G_HEAP);
    c.local_get(n);
    c.op(0x6a);
    c.i32_const(d.heap_end as i32);
    c.op(0x4a); // i32.gt_u
    c.if_();
    let (mp, ml) = d.msg("heap exhausted");
    c.i32_const(mp as i32);
    c.i32_const(ml as i32);
    c.i32_const(2);
    c.call(ids.write);
    c.unreachable();
    c.end();
    // heap_ptr += n; return heap_ptr - n
    c.global_get(G_HEAP);
    c.local_get(n);
    c.op(0x6a);
    c.global_set(G_HEAP);
    c.global_get(G_HEAP);
    c.local_get(n);
    c.op(0x6b);
    m.add_func(vec![Vt::I32], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: print_f64(bits: i64, fd: i32) -> ()
// ---------------------------------------------------------------------------

fn gen_print_f64(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (v, fd) = (0u32, 1u32);
    let f = c.local(Vt::F64);
    c.local_get(v);
    c.op(0xbf);
    c.local_set(f);
    // NaN
    c.local_get(f);
    c.local_get(f);
    c.op(0x62);
    c.if_();
    let (p, l) = d.strs["NaN"];
    c.i32_const(p as i32);
    c.i32_const(l as i32);
    c.local_get(fd);
    c.call(ids.write);
    c.return_();
    c.end();
    // infinity
    c.local_get(f);
    c.local_get(f);
    c.op(0xa1);
    c.f64_const(0.0);
    c.op(0x62);
    c.if_();
    c.local_get(f);
    c.f64_const(0.0);
    c.op(0x63);
    c.if_();
    let (p, l) = d.strs["-"];
    c.i32_const(p as i32);
    c.i32_const(l as i32);
    c.local_get(fd);
    c.call(ids.write);
    c.end();
    let (p, l) = d.strs["inf"];
    c.i32_const(p as i32);
    c.i32_const(l as i32);
    c.local_get(fd);
    c.call(ids.write);
    c.return_();
    c.end();
    // sign
    c.local_get(f);
    c.f64_const(0.0);
    c.op(0x63);
    c.if_();
    let (p, l) = d.strs["-"];
    c.i32_const(p as i32);
    c.i32_const(l as i32);
    c.local_get(fd);
    c.call(ids.write);
    c.end();
    // digits
    c.i32_const(d.numbuf_abs as i32);
    c.local_get(v);
    c.call(ids.fmt_f64);
    c.local_get(fd);
    c.call(ids.write);
    m.add_func(vec![Vt::I64, Vt::I32], vec![], c)
}

// ---------------------------------------------------------------------------
// Helper: print_value(tag: i32, val: i64, fd: i32) -> ()
// ---------------------------------------------------------------------------

fn gen_print_value(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (tag, val, fd) = (0u32, 1u32, 2u32);
    let s = c.local(Vt::I64);
    let write_static = |c: &mut Code, s: &str, fd: u32| {
        let (p, l) = d.strs[s];
        c.i32_const(p as i32);
        c.i32_const(l as i32);
        c.local_get(fd);
        c.call(ids.write);
    };
    // int
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.local_get(fd);
    c.call(ids.print_int_fd);
    c.return_();
    c.end();
    // float
    c.local_get(tag);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.local_get(fd);
    c.call(ids.print_f64);
    c.return_();
    c.end();
    // bool
    c.local_get(tag);
    c.i32_const(T_BOOL);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.i64_const(0);
    c.op(0x52); // i64.ne
    c.if_();
    write_static(&mut c, "true", fd);
    c.else_();
    write_static(&mut c, "false", fd);
    c.end();
    c.return_();
    c.end();
    // nil
    c.local_get(tag);
    c.i32_const(T_NIL);
    c.op(0x46);
    c.if_();
    write_static(&mut c, "nil", fd);
    c.return_();
    c.end();
    // string
    c.local_get(tag);
    c.i32_const(T_STR);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.op(0xa7); // offset
    c.local_get(val);
    c.i64_const(32);
    c.op(0x88); // len
    c.op(0xa7);
    c.local_get(fd);
    c.call(ids.write);
    c.return_();
    c.end();
    // range → start..end
    c.local_get(tag);
    c.i32_const(T_RANGE);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.op(0xa7); // i32.wrap_i64
    c.i64_load(0);
    c.local_get(fd);
    c.call(ids.print_int_fd);
    write_static(&mut c, "..", fd);
    c.local_get(val);
    c.op(0xa7); // i32.wrap_i64
    c.i64_load(8);
    c.local_get(fd);
    c.call(ids.print_int_fd);
    c.return_();
    c.end();
    // array / map / function / closure / builtin display string via str_of
    c.local_get(tag);
    c.i32_const(T_ARRAY);
    c.op(0x46);
    c.local_get(tag);
    c.i32_const(T_MAP);
    c.op(0x46);
    c.op(0x72);
    c.local_get(tag);
    c.i32_const(T_FUNCTION);
    c.op(0x46);
    c.op(0x72);
    c.local_get(tag);
    c.i32_const(T_CLOSURE);
    c.op(0x46);
    c.op(0x72);
    c.local_get(tag);
    c.i32_const(T_BUILTIN);
    c.op(0x46);
    c.op(0x72);
    c.if_();
    c.local_get(tag);
    c.local_get(val);
    c.call(ids.str_of);
    c.local_set(s);
    c.local_get(s);
    c.op(0xa7);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_get(fd);
    c.call(ids.write);
    c.return_();
    c.end();
    // fallback
    write_static(&mut c, "<value>", fd);
    m.add_func(vec![Vt::I32, Vt::I64, Vt::I32], vec![], c)
}

// ---------------------------------------------------------------------------
// Helper: print_args(base_slot: i32, n: i32, fd: i32) -> ()
// ---------------------------------------------------------------------------

fn gen_print_args(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (base, n, fd) = (0u32, 1u32, 2u32);
    let k = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    c.i32_const(0);
    c.local_set(k);
    let exit = c.block();
    let top = c.loop_();
    // while k < n
    c.local_get(k);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(exit);
    // separator
    c.local_get(k);
    c.i32_const(0);
    c.op(0x4a);
    c.if_();
    let (p, l) = d.strs[" "];
    c.i32_const(p as i32);
    c.i32_const(l as i32);
    c.local_get(fd);
    c.call(ids.write);
    c.end();
    // print_value(stack[base + k])
    c.i32_const(STACK_BASE as i32);
    c.local_get(base);
    c.local_get(k);
    c.op(0x6a);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(addr);
    c.i32_load(0);
    c.local_get(addr);
    c.i64_load(8);
    c.local_get(fd);
    c.call(ids.print_value);
    // k += 1
    c.local_get(k);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(k);
    c.br(top);
    c.end();
    c.end();
    // trailing newline
    let (p, l) = d.strs["\n"];
    c.i32_const(p as i32);
    c.i32_const(l as i32);
    c.local_get(fd);
    c.call(ids.write);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32], vec![], c)
}

// ---------------------------------------------------------------------------
// Helper: concat(a: i64, b: i64) -> i64   [packed (offset, len) strings]
// ---------------------------------------------------------------------------

fn gen_concat(m: &mut ModuleBuilder, _d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (a, b) = (0u32, 1u32);
    let ao = c.local(Vt::I32);
    let al = c.local(Vt::I32);
    let bo = c.local(Vt::I32);
    let bl = c.local(Vt::I32);
    let tl = c.local(Vt::I32);
    let p = c.local(Vt::I32);
    c.local_get(a);
    c.op(0xa7);
    c.local_set(ao);
    c.local_get(a);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(al);
    c.local_get(b);
    c.op(0xa7);
    c.local_set(bo);
    c.local_get(b);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(bl);
    c.local_get(al);
    c.local_get(bl);
    c.op(0x6a);
    c.local_tee(tl);
    c.call(ids.alloc);
    c.local_set(p);
    c.local_get(p);
    c.local_get(ao);
    c.local_get(al);
    c.memory_copy();
    c.local_get(p);
    c.local_get(al);
    c.op(0x6a);
    c.local_get(bo);
    c.local_get(bl);
    c.memory_copy();
    // pack(p, tl)
    c.local_get(tl);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.local_get(p);
    c.op(0xad);
    c.op(0x84);
    m.add_func(vec![Vt::I64, Vt::I64], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// Helper: str_eq(a: i64, b: i64) -> i32
// ---------------------------------------------------------------------------

fn gen_str_eq(m: &mut ModuleBuilder, _d: &DataLayout) -> u32 {
    let mut c = Code::new(2);
    let (a, b) = (0u32, 1u32);
    let ao = c.local(Vt::I32);
    let al = c.local(Vt::I32);
    let bo = c.local(Vt::I32);
    let bl = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    c.local_get(a);
    c.op(0xa7);
    c.local_set(ao);
    c.local_get(a);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(al);
    c.local_get(b);
    c.op(0xa7);
    c.local_set(bo);
    c.local_get(b);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(bl);
    c.local_get(al);
    c.local_get(bl);
    c.op(0x47);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.i32_const(0);
    c.local_set(i);
    let top = c.loop_();
    c.local_get(i);
    c.local_get(al);
    c.op(0x4e);
    c.if_();
    c.i32_const(1);
    c.return_();
    c.end();
    c.local_get(ao);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_get(bo);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.op(0x47);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(top);
    c.end();
    c.i32_const(1);
    m.add_func(vec![Vt::I64, Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: str_cmp(a: i64, b: i64) -> i32   [byte-lexicographic, -1/0/1]
// ---------------------------------------------------------------------------

fn gen_str_cmp(m: &mut ModuleBuilder, _d: &DataLayout) -> u32 {
    let mut c = Code::new(2);
    let (a, b) = (0u32, 1u32);
    let ao = c.local(Vt::I32);
    let al = c.local(Vt::I32);
    let bo = c.local(Vt::I32);
    let bl = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let x = c.local(Vt::I32);
    let y = c.local(Vt::I32);
    c.local_get(a);
    c.op(0xa7);
    c.local_set(ao);
    c.local_get(a);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(al);
    c.local_get(b);
    c.op(0xa7);
    c.local_set(bo);
    c.local_get(b);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(bl);
    c.i32_const(0);
    c.local_set(i);
    let top = c.loop_();
    // i >= al && i >= bl → 0
    c.local_get(i);
    c.local_get(al);
    c.op(0x4e);
    c.local_get(i);
    c.local_get(bl);
    c.op(0x4e);
    c.op(0x71);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    // i >= al → -1
    c.local_get(i);
    c.local_get(al);
    c.op(0x4e);
    c.if_();
    c.i32_const(-1);
    c.return_();
    c.end();
    // i >= bl → 1
    c.local_get(i);
    c.local_get(bl);
    c.op(0x4e);
    c.if_();
    c.i32_const(1);
    c.return_();
    c.end();
    c.local_get(ao);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_set(x);
    c.local_get(bo);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_set(y);
    c.local_get(x);
    c.local_get(y);
    c.op(0x49); // lt_u
    c.if_();
    c.i32_const(-1);
    c.return_();
    c.end();
    c.local_get(x);
    c.local_get(y);
    c.op(0x4b); // gt_u
    c.if_();
    c.i32_const(1);
    c.return_();
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(top);
    c.end();
    c.i32_const(0);
    m.add_func(vec![Vt::I64, Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: chars_len(packed: i64) -> i32   [UTF-8 code point count]
// ---------------------------------------------------------------------------

/// Emit `len = utf8 length of the byte in local b` into local `len`.
fn emit_char_len(c: &mut Code, b: u32, len: u32) {
    c.local_get(b);
    c.i32_const(0x80);
    c.op(0x49); // b < 0x80
    c.if_();
    c.i32_const(1);
    c.local_set(len);
    c.else_();
    c.local_get(b);
    c.i32_const(0xE0);
    c.op(0x49);
    c.if_();
    c.i32_const(2);
    c.local_set(len);
    c.else_();
    c.local_get(b);
    c.i32_const(0xF0);
    c.op(0x49);
    c.if_();
    c.i32_const(3);
    c.local_set(len);
    c.else_();
    c.i32_const(4);
    c.local_set(len);
    c.end();
    c.end();
    c.end();
}

fn gen_chars_len(m: &mut ModuleBuilder, _d: &DataLayout) -> u32 {
    let mut c = Code::new(1);
    let v = 0u32;
    let off = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let n = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let cl = c.local(Vt::I32);
    c.local_get(v);
    c.op(0xa7);
    c.local_set(off);
    c.local_get(v);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(len);
    c.i32_const(0);
    c.local_set(i);
    c.i32_const(0);
    c.local_set(n);
    let exit = c.block();
    let top = c.loop_();
    c.local_get(i);
    c.local_get(len);
    c.op(0x4e);
    c.br_if(exit);
    c.local_get(off);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_set(b);
    emit_char_len(&mut c, b, cl);
    c.local_get(i);
    c.local_get(cl);
    c.op(0x6a);
    c.local_set(i);
    c.local_get(n);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(n);
    c.br(top);
    c.end();
    c.end();
    c.local_get(n);
    m.add_func(vec![Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: char_at(packed: i64, idx: i64) -> i64
// ---------------------------------------------------------------------------

fn gen_char_at(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (v, idx) = (0u32, 1u32);
    let off = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let k = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let cl = c.local(Vt::I32);
    c.local_get(v);
    c.op(0xa7);
    c.local_set(off);
    c.local_get(v);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(len);
    c.i32_const(0);
    c.local_set(i);
    c.i32_const(0);
    c.local_set(k);
    // negative index → error
    c.local_get(idx);
    c.i64_const(0);
    c.op(0x53);
    c.if_();
    let (mp, ml) = d.msg("index out of range");
    c.i32_const(0);
    c.i32_const(mp as i32);
    c.i32_const(ml as i32);
    c.call(ids.fail_msg);
    c.unreachable();
    c.end();
    let exit = c.block();
    let top = c.loop_();
    c.local_get(i);
    c.local_get(len);
    c.op(0x4e);
    c.br_if(exit);
    c.local_get(off);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_set(b);
    emit_char_len(&mut c, b, cl);
    // if k == idx → return pack(off + i, cl)
    c.local_get(k);
    c.op(0xac);
    c.local_get(idx);
    c.op(0x51); // i64.eq
    c.if_();
    c.local_get(cl);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.local_get(off);
    c.local_get(i);
    c.op(0x6a);
    c.op(0xad);
    c.op(0x84);
    c.return_();
    c.end();
    c.local_get(i);
    c.local_get(cl);
    c.op(0x6a);
    c.local_set(i);
    c.local_get(k);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(k);
    c.br(top);
    c.end();
    c.end();
    let (mp, ml) = d.msg("index out of range");
    c.i32_const(0);
    c.i32_const(mp as i32);
    c.i32_const(ml as i32);
    c.call(ids.fail_msg);
    c.unreachable();
    m.add_func(vec![Vt::I64, Vt::I64], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// Helper: int_to_str(v: i64) -> i64
// ---------------------------------------------------------------------------

fn gen_int_to_str(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let v = 0u32;
    let len = c.local(Vt::I32);
    let p = c.local(Vt::I32);
    c.local_get(v);
    c.call(ids.itoa);
    c.local_tee(len);
    c.call(ids.alloc);
    c.local_set(p);
    c.local_get(p);
    c.i32_const(d.numbuf_abs as i32);
    c.local_get(len);
    c.memory_copy();
    // pack(p, len)
    c.local_get(len);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.local_get(p);
    c.op(0xad);
    c.op(0x84);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// Helper: str_of(tag: i32, val: i64) -> i64
// ---------------------------------------------------------------------------

fn gen_str_of(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (tag, val) = (0u32, 1u32);
    let len = c.local(Vt::I32);
    let p = c.local(Vt::I32);
    let s = c.local(Vt::I64);
    let n = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let res = c.local(Vt::I64);
    let et = c.local(Vt::I32);
    let ev = c.local(Vt::I64);
    let packed = |key: &str| -> i64 {
        let (o, l) = d.strs[key];
        pack(o, l)
    };
    // string → itself
    c.local_get(tag);
    c.i32_const(T_STR);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.return_();
    c.end();
    // int
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.call(ids.int_to_str);
    c.return_();
    c.end();
    // bool
    c.local_get(tag);
    c.i32_const(T_BOOL);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.i64_const(0);
    c.op(0x52);
    c.if_();
    c.i64_const(packed("true"));
    c.return_();
    c.else_();
    c.i64_const(packed("false"));
    c.return_();
    c.end();
    c.end();
    // nil
    c.local_get(tag);
    c.i32_const(T_NIL);
    c.op(0x46);
    c.if_();
    c.i64_const(packed("nil"));
    c.return_();
    c.end();
    // float
    c.local_get(tag);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.call(ids.fmt_f64);
    c.local_tee(len);
    c.call(ids.alloc);
    c.local_set(p);
    c.local_get(p);
    c.i32_const(d.numbuf_abs as i32);
    c.local_get(len);
    c.memory_copy();
    c.local_get(len);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.local_get(p);
    c.op(0xad);
    c.op(0x84);
    c.local_set(s);
    // negative → "-" + s
    c.local_get(val);
    c.op(0xbf);
    c.f64_const(0.0);
    c.op(0x63);
    c.if_();
    c.i64_const(packed("-"));
    c.local_get(s);
    c.call(ids.concat);
    c.return_();
    c.end();
    c.local_get(s);
    c.return_();
    c.end();
    // range → "start..end"
    c.local_get(tag);
    c.i32_const(T_RANGE);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.op(0xa7);
    c.i64_load(0);
    c.call(ids.int_to_str);
    c.i64_const(packed(".."));
    c.call(ids.concat);
    c.local_get(val);
    c.op(0xa7);
    c.i64_load(8);
    c.call(ids.int_to_str);
    c.call(ids.concat);
    c.return_();
    c.end();
    // function / closure -> "<function>"
    c.local_get(tag);
    c.i32_const(T_FUNCTION);
    c.op(0x46);
    c.local_get(tag);
    c.i32_const(T_CLOSURE);
    c.op(0x46);
    c.op(0x72);
    c.if_();
    c.i64_const(packed("<function>"));
    c.return_();
    c.end();
    // builtin -> "<builtin>"
    c.local_get(tag);
    c.i32_const(T_BUILTIN);
    c.op(0x46);
    c.if_();
    c.i64_const(packed("<builtin>"));
    c.return_();
    c.end();
    // array -> "[a, b]"
    c.local_get(tag);
    c.i32_const(T_ARRAY);
    c.op(0x46);
    c.if_();
    c.global_get(G_DEPTH);
    c.i32_const(MAX_DEPTH);
    c.op(0x4e);
    c.if_();
    c.i64_const(packed("..."));
    c.return_();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6a);
    c.global_set(G_DEPTH);
    c.local_get(val);
    c.op(0xa7);
    c.local_tee(p);
    c.i32_load(0);
    c.local_set(n);
    c.local_get(p);
    c.i32_load(8);
    c.local_set(data);
    c.i64_const(packed("["));
    c.local_set(res);
    c.i32_const(0);
    c.local_set(i);
    let arr_exit = c.block();
    let arr_top = c.loop_();
    c.local_get(i);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(arr_exit);
    c.local_get(i);
    c.i32_const(0);
    c.op(0x4a);
    c.if_();
    c.local_get(res);
    c.i64_const(packed(", "));
    c.call(ids.concat);
    c.local_set(res);
    c.end();
    c.local_get(data);
    c.local_get(i);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(p);
    c.i32_load(0);
    c.local_set(et);
    c.local_get(p);
    c.i64_load(8);
    c.local_set(ev);
    c.local_get(res);
    c.local_get(et);
    c.local_get(ev);
    c.call(ids.str_of);
    c.call(ids.concat);
    c.local_set(res);
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(arr_top);
    c.end();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6b);
    c.global_set(G_DEPTH);
    c.local_get(res);
    c.i64_const(packed("]"));
    c.call(ids.concat);
    c.return_();
    c.end();
    // map -> {"k": v, ...}
    c.local_get(tag);
    c.i32_const(T_MAP);
    c.op(0x46);
    c.if_();
    c.global_get(G_DEPTH);
    c.i32_const(MAX_DEPTH);
    c.op(0x4e);
    c.if_();
    c.i64_const(packed("..."));
    c.return_();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6a);
    c.global_set(G_DEPTH);
    c.local_get(val);
    c.op(0xa7);
    c.local_tee(p);
    c.i32_load(0);
    c.local_set(n);
    c.local_get(p);
    c.i32_load(8);
    c.local_set(data);
    c.i64_const(packed("{"));
    c.local_set(res);
    c.i32_const(0);
    c.local_set(i);
    let map_exit = c.block();
    let map_top = c.loop_();
    c.local_get(i);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(map_exit);
    c.local_get(i);
    c.i32_const(0);
    c.op(0x4a);
    c.if_();
    c.local_get(res);
    c.i64_const(packed(", "));
    c.call(ids.concat);
    c.local_set(res);
    c.end();
    // entry = data + i*32
    c.local_get(data);
    c.local_get(i);
    c.i32_const(5);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(p);
    c.i32_load(0);
    c.local_set(et);
    c.local_get(p);
    c.i64_load(8);
    c.local_set(ev);
    // key: string keys are quoted
    c.local_get(et);
    c.i32_const(T_STR);
    c.op(0x46);
    c.if_();
    c.local_get(res);
    c.i64_const(packed("\""));
    c.call(ids.concat);
    c.local_set(res);
    c.local_get(res);
    c.local_get(ev);
    c.call(ids.concat);
    c.local_set(res);
    c.local_get(res);
    c.i64_const(packed("\""));
    c.call(ids.concat);
    c.local_set(res);
    c.else_();
    c.local_get(res);
    c.local_get(et);
    c.local_get(ev);
    c.call(ids.str_of);
    c.call(ids.concat);
    c.local_set(res);
    c.end();
    c.local_get(res);
    c.i64_const(packed(": "));
    c.call(ids.concat);
    c.local_set(res);
    // value slot at entry + 16
    c.local_get(p);
    c.i32_load(16);
    c.local_set(et);
    c.local_get(p);
    c.i64_load(24);
    c.local_set(ev);
    c.local_get(res);
    c.local_get(et);
    c.local_get(ev);
    c.call(ids.str_of);
    c.call(ids.concat);
    c.local_set(res);
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(map_top);
    c.end();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6b);
    c.global_set(G_DEPTH);
    c.local_get(res);
    c.i64_const(packed("}"));
    c.call(ids.concat);
    c.return_();
    c.end();
    // unsupported
    let (mp, ml) = d.msg("cannot convert value to string");
    c.i32_const(0);
    c.i32_const(mp as i32);
    c.i32_const(ml as i32);
    c.call(ids.fail_msg);
    c.unreachable();
    m.add_func(vec![Vt::I32, Vt::I64], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// Helper: truthy(tag: i32, val: i64) -> i32
// ---------------------------------------------------------------------------

fn gen_truthy(m: &mut ModuleBuilder, _d: &DataLayout) -> u32 {
    let mut c = Code::new(2);
    let (tag, val) = (0u32, 1u32);
    c.local_get(tag);
    c.i32_const(T_NIL);
    c.op(0x46);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.local_get(tag);
    c.i32_const(T_BOOL);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.i64_const(0);
    c.op(0x52);
    c.return_();
    c.end();
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.i64_const(0);
    c.op(0x52);
    c.return_();
    c.end();
    c.local_get(tag);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.op(0xbf);
    c.f64_const(0.0);
    c.op(0x62);
    c.return_();
    c.end();
    c.local_get(tag);
    c.i32_const(T_STR);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.i64_const(32);
    c.op(0x88);
    c.op(0x50);
    c.op(0x45);
    c.return_();
    c.end();
    c.i32_const(1);
    m.add_func(vec![Vt::I32, Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: eqv(tag, val, tag2, val2) -> i32
// ---------------------------------------------------------------------------

fn gen_eqv(m: &mut ModuleBuilder, _d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(4);
    let (tag, val, tag2, val2) = (0u32, 1u32, 2u32, 3u32);
    let f = c.local(Vt::F64);
    let g = c.local(Vt::F64);
    let i = c.local(Vt::I32);
    let n = c.local(Vt::I32);
    let p = c.local(Vt::I32);
    let q = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    let ta = c.local(Vt::I32);
    let va = c.local(Vt::I64);
    let kt = c.local(Vt::I32);
    let kv = c.local(Vt::I64);
    let vt = c.local(Vt::I32);
    let vv = c.local(Vt::I64);
    let j = c.local(Vt::I32);
    let found = c.local(Vt::I32);
    // int/int
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_INT);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.local_get(val2);
    c.op(0x51);
    c.return_();
    c.end();
    // float/float
    c.local_get(tag);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.op(0xbf);
    c.local_get(val2);
    c.op(0xbf);
    c.op(0x61);
    c.return_();
    c.end();
    // int/float
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.op(0xb9);
    c.local_get(val2);
    c.op(0xbf);
    c.op(0x61);
    c.return_();
    c.end();
    // float/int
    c.local_get(tag);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_INT);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.op(0xbf);
    c.local_get(val2);
    c.op(0xb9);
    c.op(0x61);
    c.return_();
    c.end();
    // str/str
    c.local_get(tag);
    c.i32_const(T_STR);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_STR);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.local_get(val2);
    c.call(ids.str_eq);
    c.return_();
    c.end();
    // range/range field equality
    c.local_get(tag);
    c.i32_const(T_RANGE);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_RANGE);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.op(0xa7);
    c.i64_load(0);
    c.local_get(val2);
    c.op(0xa7);
    c.i64_load(0);
    c.op(0x51);
    c.local_get(val);
    c.op(0xa7);
    c.i64_load(8);
    c.local_get(val2);
    c.op(0xa7);
    c.i64_load(8);
    c.op(0x51);
    c.op(0x71);
    c.return_();
    c.end();
    // array/array deep equality (depth-capped)
    c.local_get(tag);
    c.i32_const(T_ARRAY);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_ARRAY);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.local_get(val2);
    c.op(0x51);
    c.if_();
    c.i32_const(1);
    c.return_();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(MAX_DEPTH);
    c.op(0x4e);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.local_get(val);
    c.op(0xa7);
    c.local_set(p);
    c.local_get(val2);
    c.op(0xa7);
    c.local_set(q);
    c.local_get(p);
    c.i32_load(0);
    c.local_tee(n);
    c.local_get(q);
    c.i32_load(0);
    c.op(0x47);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6a);
    c.global_set(G_DEPTH);
    c.i32_const(1);
    c.local_set(found);
    c.i32_const(0);
    c.local_set(i);
    let aex = c.block();
    let alp = c.loop_();
    c.local_get(i);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(aex);
    c.local_get(p);
    c.i32_load(8);
    c.local_get(i);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_set(addr);
    c.local_get(addr);
    c.i32_load(0);
    c.local_set(ta);
    c.local_get(addr);
    c.i64_load(8);
    c.local_set(va);
    c.local_get(q);
    c.i32_load(8);
    c.local_get(i);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_set(addr);
    c.local_get(ta);
    c.local_get(va);
    c.local_get(addr);
    c.i32_load(0);
    c.local_get(addr);
    c.i64_load(8);
    c.call(ids.eqv);
    c.op(0x45);
    c.if_();
    c.i32_const(0);
    c.local_set(found);
    c.br(aex);
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(alp);
    c.end();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6b);
    c.global_set(G_DEPTH);
    c.local_get(found);
    c.return_();
    c.end();
    // map/map deep equality (order-insensitive, depth-capped)
    c.local_get(tag);
    c.i32_const(T_MAP);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_MAP);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.local_get(val2);
    c.op(0x51);
    c.if_();
    c.i32_const(1);
    c.return_();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(MAX_DEPTH);
    c.op(0x4e);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.local_get(val);
    c.op(0xa7);
    c.local_set(p);
    c.local_get(val2);
    c.op(0xa7);
    c.local_set(q);
    c.local_get(p);
    c.i32_load(0);
    c.local_tee(n);
    c.local_get(q);
    c.i32_load(0);
    c.op(0x47);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6a);
    c.global_set(G_DEPTH);
    c.i32_const(1);
    c.local_set(ta);
    c.i32_const(0);
    c.local_set(i);
    let mex = c.block();
    let mlp = c.loop_();
    c.local_get(i);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(mex);
    c.local_get(p);
    c.i32_load(8);
    c.local_get(i);
    c.i32_const(5);
    c.op(0x74);
    c.op(0x6a);
    c.local_set(addr);
    c.local_get(addr);
    c.i32_load(0);
    c.local_set(kt);
    c.local_get(addr);
    c.i64_load(8);
    c.local_set(kv);
    c.local_get(addr);
    c.i32_load(16);
    c.local_set(vt);
    c.local_get(addr);
    c.i64_load(24);
    c.local_set(vv);
    c.i32_const(0);
    c.local_set(found);
    c.i32_const(0);
    c.local_set(j);
    let iex = c.block();
    let ilp = c.loop_();
    c.local_get(j);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(iex);
    c.local_get(q);
    c.i32_load(8);
    c.local_get(j);
    c.i32_const(5);
    c.op(0x74);
    c.op(0x6a);
    c.local_set(addr);
    c.local_get(kt);
    c.local_get(kv);
    c.local_get(addr);
    c.i32_load(0);
    c.local_get(addr);
    c.i64_load(8);
    c.call(ids.eqv);
    c.if_();
    c.i32_const(1);
    c.local_set(found);
    c.local_get(vt);
    c.local_get(vv);
    c.local_get(addr);
    c.i32_load(16);
    c.local_get(addr);
    c.i64_load(24);
    c.call(ids.eqv);
    c.op(0x45);
    c.if_();
    c.i32_const(0);
    c.local_set(ta);
    c.br(mex);
    c.end();
    c.br(iex);
    c.end();
    c.local_get(j);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(j);
    c.br(ilp);
    c.end();
    c.end();
    c.local_get(found);
    c.op(0x45);
    c.if_();
    c.i32_const(0);
    c.local_set(ta);
    c.br(mex);
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(mlp);
    c.end();
    c.end();
    c.global_get(G_DEPTH);
    c.i32_const(1);
    c.op(0x6b);
    c.global_set(G_DEPTH);
    c.local_get(ta);
    c.return_();
    c.end();
    // same tag → payload equality
    c.local_get(tag);
    c.local_get(tag2);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.local_get(val2);
    c.op(0x51);
    c.return_();
    c.end();
    let _ = (&f, &g);
    c.i32_const(0);
    m.add_func(vec![Vt::I32, Vt::I64, Vt::I32, Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: map_new(cap: i32) -> i32   [header ptr]
// ---------------------------------------------------------------------------

fn gen_map_new(m: &mut ModuleBuilder, _d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let cap = 0u32;
    let h = c.local(Vt::I32);
    let buf = c.local(Vt::I32);
    c.i32_const(16);
    c.call(ids.alloc);
    c.local_set(h);
    c.local_get(cap);
    c.i32_const(5);
    c.op(0x74);
    c.call(ids.alloc);
    c.local_set(buf);
    c.local_get(h);
    c.i32_const(0);
    c.i32_store(0);
    c.local_get(h);
    c.local_get(cap);
    c.i32_store(4);
    c.local_get(h);
    c.local_get(buf);
    c.i32_store(8);
    c.local_get(h);
    m.add_func(vec![Vt::I32], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: map_find(mh: i32, kt: i32, kv: i64) -> i32   [-1 if missing]
// ---------------------------------------------------------------------------

fn gen_map_find(m: &mut ModuleBuilder, _d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (mh, kt, kv) = (0u32, 1u32, 2u32);
    let n = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    c.local_get(mh);
    c.i32_load(0);
    c.local_set(n);
    c.local_get(mh);
    c.i32_load(8);
    c.local_set(data);
    c.i32_const(0);
    c.local_set(i);
    let ex = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(ex);
    c.local_get(data);
    c.local_get(i);
    c.i32_const(5);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(addr);
    c.i32_load(0);
    c.local_get(addr);
    c.i64_load(8);
    c.local_get(kt);
    c.local_get(kv);
    c.call(ids.eqv);
    c.if_();
    c.local_get(i);
    c.return_();
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.i32_const(-1);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: map_put(mh: i32, kt: i32, kv: i64, vt: i32, vv: i64) -> ()
// ---------------------------------------------------------------------------

fn gen_map_put(m: &mut ModuleBuilder, _d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(5);
    let (mh, kt, kv, vt, vv) = (0u32, 1u32, 2u32, 3u32, 4u32);
    let idx = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let cap = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let ncap = c.local(Vt::I32);
    let nbuf = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    c.local_get(mh);
    c.local_get(kt);
    c.local_get(kv);
    c.call(ids.map_find);
    c.local_set(idx);
    c.local_get(mh);
    c.i32_load(8);
    c.local_set(data);
    // existing key -> overwrite value slot in place
    c.local_get(idx);
    c.i32_const(0);
    c.op(0x4e);
    c.if_();
    c.local_get(data);
    c.local_get(idx);
    c.i32_const(5);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(addr);
    c.local_get(vt);
    c.i32_store(16);
    c.local_get(addr);
    c.local_get(vv);
    c.i64_store(24);
    c.return_();
    c.end();
    // new key -> grow if full
    c.local_get(mh);
    c.i32_load(0);
    c.local_set(len);
    c.local_get(mh);
    c.i32_load(4);
    c.local_set(cap);
    c.local_get(len);
    c.local_get(cap);
    c.op(0x46);
    c.if_();
    c.local_get(cap);
    c.i32_const(1);
    c.op(0x74);
    c.local_tee(ncap);
    c.op(0x45);
    c.if_();
    c.i32_const(4);
    c.local_set(ncap);
    c.end();
    c.local_get(ncap);
    c.i32_const(5);
    c.op(0x74);
    c.call(ids.alloc);
    c.local_set(nbuf);
    c.local_get(nbuf);
    c.local_get(data);
    c.local_get(len);
    c.i32_const(5);
    c.op(0x74);
    c.memory_copy();
    c.local_get(nbuf);
    c.local_set(data);
    c.local_get(mh);
    c.local_get(nbuf);
    c.i32_store(8);
    c.local_get(mh);
    c.local_get(ncap);
    c.i32_store(4);
    c.end();
    // append new entry at data + len * 32
    c.local_get(data);
    c.local_get(len);
    c.i32_const(5);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(addr);
    c.local_get(kt);
    c.i32_store(0);
    c.local_get(addr);
    c.local_get(kv);
    c.i64_store(8);
    c.local_get(addr);
    c.local_get(vt);
    c.i32_store(16);
    c.local_get(addr);
    c.local_get(vv);
    c.i64_store(24);
    c.local_get(mh);
    c.local_get(len);
    c.i32_const(1);
    c.op(0x6a);
    c.i32_store(0);
    m.add_func(
        vec![Vt::I32, Vt::I32, Vt::I64, Vt::I32, Vt::I64],
        vec![],
        c,
    )
}

// ---------------------------------------------------------------------------
// Helper: arr_append(arr: i32, tag: i32, val: i64) -> ()
// ---------------------------------------------------------------------------

fn gen_arr_append(m: &mut ModuleBuilder, _d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (arr, tag, val) = (0u32, 1u32, 2u32);
    let len = c.local(Vt::I32);
    let cap = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let ncap = c.local(Vt::I32);
    let nbuf = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    c.local_get(arr);
    c.i32_load(0);
    c.local_set(len);
    c.local_get(arr);
    c.i32_load(4);
    c.local_set(cap);
    c.local_get(arr);
    c.i32_load(8);
    c.local_set(data);
    c.local_get(len);
    c.local_get(cap);
    c.op(0x46);
    c.if_();
    c.local_get(cap);
    c.i32_const(1);
    c.op(0x74);
    c.local_tee(ncap);
    c.op(0x45);
    c.if_();
    c.i32_const(4);
    c.local_set(ncap);
    c.end();
    c.local_get(ncap);
    c.i32_const(4);
    c.op(0x74);
    c.call(ids.alloc);
    c.local_set(nbuf);
    c.local_get(nbuf);
    c.local_get(data);
    c.local_get(len);
    c.i32_const(4);
    c.op(0x74);
    c.memory_copy();
    c.local_get(nbuf);
    c.local_set(data);
    c.local_get(arr);
    c.local_get(nbuf);
    c.i32_store(8);
    c.local_get(arr);
    c.local_get(ncap);
    c.i32_store(4);
    c.end();
    c.local_get(data);
    c.local_get(len);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(addr);
    c.local_get(tag);
    c.i32_store(0);
    c.local_get(addr);
    c.local_get(val);
    c.i64_store(8);
    c.local_get(arr);
    c.local_get(len);
    c.i32_const(1);
    c.op(0x6a);
    c.i32_store(0);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I64], vec![], c)
}

// ---------------------------------------------------------------------------
// Helper: cmpv(tag, val, tag2, val2) -> i32   [-1/0/1, fails when incomparable]
// ---------------------------------------------------------------------------

fn gen_cmpv(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(4);
    let (tag, val, tag2, val2) = (0u32, 1u32, 2u32, 3u32);
    let f = c.local(Vt::F64);
    let g = c.local(Vt::F64);
    // int/int
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_INT);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.local_get(val2);
    c.op(0x53);
    c.if_();
    c.i32_const(-1);
    c.return_();
    c.end();
    c.local_get(val);
    c.local_get(val2);
    c.op(0x55);
    c.if_();
    c.i32_const(1);
    c.return_();
    c.end();
    c.i32_const(0);
    c.return_();
    c.end();
    // numeric
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.local_get(tag);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.op(0x72);
    c.local_get(tag2);
    c.i32_const(T_INT);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.op(0x72);
    c.op(0x71);
    c.if_();
    // f = to_f64(tag, val)
    c.local_get(tag);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(val);
    c.op(0xb9);
    c.local_set(f);
    c.else_();
    c.local_get(val);
    c.op(0xbf);
    c.local_set(f);
    c.end();
    // g = to_f64(tag2, val2)
    c.local_get(tag2);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(val2);
    c.op(0xb9);
    c.local_set(g);
    c.else_();
    c.local_get(val2);
    c.op(0xbf);
    c.local_set(g);
    c.end();
    c.local_get(f);
    c.local_get(g);
    c.op(0x63);
    c.if_();
    c.i32_const(-1);
    c.return_();
    c.end();
    c.local_get(f);
    c.local_get(g);
    c.op(0x64);
    c.if_();
    c.i32_const(1);
    c.return_();
    c.end();
    c.i32_const(0);
    c.return_();
    c.end();
    // str/str
    c.local_get(tag);
    c.i32_const(T_STR);
    c.op(0x46);
    c.local_get(tag2);
    c.i32_const(T_STR);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.local_get(val);
    c.local_get(val2);
    c.call(ids.str_cmp);
    c.return_();
    c.end();
    // unsupported -> signal catchable error via G_THROWING / G_THROW_VAL
    let (mp, ml) = d.msg("cannot compare values");
    c.i32_const(1);
    c.global_set(G_THROWING);
    c.i64_const(pack(mp, ml));
    c.global_set(G_THROW_VAL);
    c.i32_const(0);
    m.add_func(vec![Vt::I32, Vt::I64, Vt::I32, Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: parse_int(s: i64) -> i64   [sets G_PARSE_OK = 1 on success, 0 else]
// ---------------------------------------------------------------------------

fn gen_parse_int(m: &mut ModuleBuilder, _d: &DataLayout) -> u32 {
    let mut c = Code::new(1);
    let s = 0u32;
    let ptr = c.local(Vt::I32);
    let end = c.local(Vt::I32);
    let ch = c.local(Vt::I32);
    let neg = c.local(Vt::I32);
    let digits = c.local(Vt::I32);
    let acc = c.local(Vt::I64);
    let dgt = c.local(Vt::I64);
    let limit = c.local(Vt::I64);
    c.i32_const(0);
    c.global_set(G_PARSE_OK);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(ptr);
    c.local_get(ptr);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.op(0x6a);
    c.local_set(end);
    // trim leading ASCII whitespace (32, 9, 10, 13)
    let tl_ex = c.block();
    let tl_lp = c.loop_();
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.br_if(tl_ex);
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.local_tee(ch);
    c.i32_const(32);
    c.op(0x46);
    c.local_get(ch);
    c.i32_const(9);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(10);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(13);
    c.op(0x46);
    c.op(0x72);
    c.op(0x45);
    c.br_if(tl_ex);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.br(tl_lp);
    c.end();
    c.end();
    // trim trailing ASCII whitespace
    let tr_ex = c.block();
    let tr_lp = c.loop_();
    c.local_get(end);
    c.local_get(ptr);
    c.op(0x4c);
    c.br_if(tr_ex);
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.i32_load8_u(0);
    c.local_tee(ch);
    c.i32_const(32);
    c.op(0x46);
    c.local_get(ch);
    c.i32_const(9);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(10);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(13);
    c.op(0x46);
    c.op(0x72);
    c.op(0x45);
    c.br_if(tr_ex);
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.local_set(end);
    c.br(tr_lp);
    c.end();
    c.end();
    // empty -> fail
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    // optional sign
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.local_tee(ch);
    c.i32_const(45); // '-'
    c.op(0x46);
    c.if_();
    c.i32_const(1);
    c.local_set(neg);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.else_();
    c.local_get(ch);
    c.i32_const(43); // '+'
    c.op(0x46);
    c.if_();
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.end();
    c.end();
    // accumulate negatively to handle i64::MIN cleanly
    c.i64_const(0);
    c.local_set(acc);
    c.i32_const(0);
    c.local_set(digits);
    let dl_ex = c.block();
    let dl_lp = c.loop_();
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.br_if(dl_ex);
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(48);
    c.op(0x6b);
    c.local_tee(ch);
    c.i32_const(9);
    c.op(0x4b); // unsigned > 9 -> invalid digit
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.local_get(ch);
    c.op(0xad);
    c.local_set(dgt);
    // overflow check: limit = (i64::MIN + dgt) / 10; if acc < limit -> fail
    c.i64_const(i64::MIN);
    c.local_get(dgt);
    c.op(0x7c);
    c.i64_const(10);
    c.op(0x7f); // i64.div_s
    c.local_set(limit);
    c.local_get(acc);
    c.local_get(limit);
    c.op(0x53); // i64.lt_s
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.local_get(acc);
    c.i64_const(10);
    c.op(0x7e); // i64.mul
    c.local_get(dgt);
    c.op(0x7d); // i64.sub
    c.local_set(acc);
    c.local_get(digits);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(digits);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.br(dl_lp);
    c.end();
    c.end();
    c.local_get(digits);
    c.op(0x45);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.local_get(neg);
    c.if_();
    c.i32_const(1);
    c.global_set(G_PARSE_OK);
    c.local_get(acc);
    c.return_();
    c.end();
    // positive: reject i64::MIN (i.e. 2^63)
    c.local_get(acc);
    c.i64_const(i64::MIN);
    c.op(0x51);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.i32_const(1);
    c.global_set(G_PARSE_OK);
    c.i64_const(0);
    c.local_get(acc);
    c.op(0x7d);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// Helper: parse_float(s: i64) -> i64   [f64 bits; G_PARSE_OK = 1 on success]
// ---------------------------------------------------------------------------

fn gen_parse_float(m: &mut ModuleBuilder, _d: &DataLayout) -> u32 {
    let mut c = Code::new(1);
    let s = 0u32;
    let ptr = c.local(Vt::I32);
    let end = c.local(Vt::I32);
    let ch = c.local(Vt::I32);
    let neg = c.local(Vt::I32);
    let digits = c.local(Vt::I32);
    let exp_neg = c.local(Vt::I32);
    let exp_digits = c.local(Vt::I32);
    let exp = c.local(Vt::I32);
    let rem = c.local(Vt::I32);
    let acc = c.local(Vt::F64);
    let scale = c.local(Vt::F64);
    c.i32_const(0);
    c.global_set(G_PARSE_OK);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(ptr);
    c.local_get(ptr);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.op(0x6a);
    c.local_set(end);
    // trim leading whitespace
    let tl_ex = c.block();
    let tl_lp = c.loop_();
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.br_if(tl_ex);
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.local_tee(ch);
    c.i32_const(32);
    c.op(0x46);
    c.local_get(ch);
    c.i32_const(9);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(10);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(13);
    c.op(0x46);
    c.op(0x72);
    c.op(0x45);
    c.br_if(tl_ex);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.br(tl_lp);
    c.end();
    c.end();
    // trim trailing whitespace
    let tr_ex = c.block();
    let tr_lp = c.loop_();
    c.local_get(end);
    c.local_get(ptr);
    c.op(0x4c);
    c.br_if(tr_ex);
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.i32_load8_u(0);
    c.local_tee(ch);
    c.i32_const(32);
    c.op(0x46);
    c.local_get(ch);
    c.i32_const(9);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(10);
    c.op(0x46);
    c.op(0x72);
    c.local_get(ch);
    c.i32_const(13);
    c.op(0x46);
    c.op(0x72);
    c.op(0x45);
    c.br_if(tr_ex);
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.local_set(end);
    c.br(tr_lp);
    c.end();
    c.end();
    // empty -> fail
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    // optional sign
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.local_tee(ch);
    c.i32_const(45);
    c.op(0x46);
    c.if_();
    c.i32_const(1);
    c.local_set(neg);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.else_();
    c.local_get(ch);
    c.i32_const(43);
    c.op(0x46);
    c.if_();
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.end();
    c.end();
    // check special tokens: "inf" / "nan" (length 3, ASCII lowercase folded)
    c.local_get(end);
    c.local_get(ptr);
    c.op(0x6b);
    c.i32_const(3);
    c.op(0x46);
    c.if_();
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(32);
    c.op(0x72);
    c.i32_const(b'i' as i32);
    c.op(0x46);
    c.local_get(ptr);
    c.i32_load8_u(1);
    c.i32_const(32);
    c.op(0x72);
    c.i32_const(b'n' as i32);
    c.op(0x46);
    c.op(0x71);
    c.local_get(ptr);
    c.i32_load8_u(2);
    c.i32_const(32);
    c.op(0x72);
    c.i32_const(b'f' as i32);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.i32_const(1);
    c.global_set(G_PARSE_OK);
    c.local_get(neg);
    c.if_();
    c.i64_const(f64::NEG_INFINITY.to_bits() as i64);
    c.return_();
    c.end();
    c.i64_const(f64::INFINITY.to_bits() as i64);
    c.return_();
    c.end();
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(32);
    c.op(0x72);
    c.i32_const(b'n' as i32);
    c.op(0x46);
    c.local_get(ptr);
    c.i32_load8_u(1);
    c.i32_const(32);
    c.op(0x72);
    c.i32_const(b'a' as i32);
    c.op(0x46);
    c.op(0x71);
    c.local_get(ptr);
    c.i32_load8_u(2);
    c.i32_const(32);
    c.op(0x72);
    c.i32_const(b'n' as i32);
    c.op(0x46);
    c.op(0x71);
    c.if_();
    c.i32_const(1);
    c.global_set(G_PARSE_OK);
    c.i64_const(f64::NAN.to_bits() as i64);
    c.return_();
    c.end();
    c.end();
    // integer digits
    c.f64_const(0.0);
    c.local_set(acc);
    c.i32_const(0);
    c.local_set(digits);
    let il_ex = c.block();
    let il_lp = c.loop_();
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.br_if(il_ex);
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(48);
    c.op(0x6b);
    c.local_tee(ch);
    c.i32_const(9);
    c.op(0x4b);
    c.br_if(il_ex);
    c.local_get(acc);
    c.f64_const(10.0);
    c.op(0xa2); // f64.mul
    c.local_get(ch);
    c.op(0xb7); // f64.convert_i32_s
    c.op(0xa0); // f64.add
    c.local_set(acc);
    c.local_get(digits);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(digits);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.br(il_lp);
    c.end();
    c.end();
    // optional fractional part
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x48);
    c.if_();
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(b'.' as i32);
    c.op(0x46);
    c.if_();
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.f64_const(0.1);
    c.local_set(scale);
    let fl_ex = c.block();
    let fl_lp = c.loop_();
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.br_if(fl_ex);
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(48);
    c.op(0x6b);
    c.local_tee(ch);
    c.i32_const(9);
    c.op(0x4b);
    c.br_if(fl_ex);
    c.local_get(acc);
    c.local_get(ch);
    c.op(0xb7);
    c.local_get(scale);
    c.op(0xa2);
    c.op(0xa0);
    c.local_set(acc);
    c.local_get(scale);
    c.f64_const(0.1);
    c.op(0xa2);
    c.local_set(scale);
    c.local_get(digits);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(digits);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.br(fl_lp);
    c.end();
    c.end();
    c.end();
    c.end();
    // must have seen at least one digit
    c.local_get(digits);
    c.op(0x45);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    // optional exponent
    c.i32_const(0);
    c.local_set(exp);
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x48);
    c.if_();
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(32);
    c.op(0x72);
    c.i32_const(b'e' as i32);
    c.op(0x46);
    c.if_();
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.local_tee(ch);
    c.i32_const(45);
    c.op(0x46);
    c.if_();
    c.i32_const(1);
    c.local_set(exp_neg);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.else_();
    c.local_get(ch);
    c.i32_const(43);
    c.op(0x46);
    c.if_();
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.end();
    c.end();
    c.i32_const(0);
    c.local_set(exp_digits);
    let el_ex = c.block();
    let el_lp = c.loop_();
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x4e);
    c.br_if(el_ex);
    c.local_get(ptr);
    c.i32_load8_u(0);
    c.i32_const(48);
    c.op(0x6b);
    c.local_tee(ch);
    c.i32_const(9);
    c.op(0x4b);
    c.br_if(el_ex);
    // clamp huge exponents so loop stays fast (overflow/underflow naturally yields inf/0)
    c.local_get(exp);
    c.i32_const(1000);
    c.op(0x48);
    c.if_();
    c.local_get(exp);
    c.i32_const(10);
    c.op(0x6c); // i32.mul
    c.local_get(ch);
    c.op(0x6a);
    c.local_set(exp);
    c.end();
    c.local_get(exp_digits);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(exp_digits);
    c.local_get(ptr);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ptr);
    c.br(el_lp);
    c.end();
    c.end();
    c.local_get(exp_digits);
    c.op(0x45);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.end();
    c.end();
    // trailing junk -> fail
    c.local_get(ptr);
    c.local_get(end);
    c.op(0x47);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    // apply exponent via binary exponentiation on scale = 10.0^exp
    c.local_get(exp);
    c.i32_const(0);
    c.op(0x4a);
    c.if_();
    c.f64_const(1.0);
    c.local_set(scale);
    c.local_get(exp);
    c.local_set(rem);
    let pow_ex = c.block();
    let pow_lp = c.loop_();
    c.local_get(rem);
    c.op(0x45);
    c.br_if(pow_ex);
    c.local_get(scale);
    c.f64_const(10.0);
    c.op(0xa2);
    c.local_set(scale);
    c.local_get(rem);
    c.i32_const(1);
    c.op(0x6b);
    c.local_set(rem);
    c.br(pow_lp);
    c.end();
    c.end();
    c.local_get(exp_neg);
    c.if_();
    c.local_get(acc);
    c.local_get(scale);
    c.op(0xa3); // f64.div
    c.local_set(acc);
    c.else_();
    c.local_get(acc);
    c.local_get(scale);
    c.op(0xa2); // f64.mul
    c.local_set(acc);
    c.end();
    c.end();
    c.local_get(neg);
    c.if_();
    c.local_get(acc);
    c.op(0x9a); // f64.neg
    c.local_set(acc);
    c.end();
    c.i32_const(1);
    c.global_set(G_PARSE_OK);
    c.local_get(acc);
    c.op(0xbd); // i64.reinterpret_f64
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// Helper: fail_msg(line: i32, msg_ptr: i32, msg_len: i32) -> ()  [never returns]
// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// Stdlib helpers (math, UTF-8 string, and array builtins)
// ---------------------------------------------------------------------------

/// round_f64(x: f64) -> f64 (halves away from zero, matching Rust f64::round).
fn gen_round_f64(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let _ = c.local(Vt::F64);
    let x = 0;
    let t = 1;
    // |x| >= 2^52 || x == 0.0 || x != x => return x
    c.local_get(x);
    c.op(0x99);
    c.f64_const(4503599627370496.0);
    c.op(0x66);
    c.local_get(x);
    c.f64_const(0.0);
    c.op(0x61);
    c.op(0x72);
    c.local_get(x);
    c.local_get(x);
    c.op(0x62);
    c.op(0x72);
    c.if_();
    c.local_get(x);
    c.return_();
    c.end();
    c.local_get(x);
    c.f64_const(0.0);
    c.op(0x66);
    c.if_();
    c.local_get(x);
    c.op(0x9c);
    c.local_set(t);
    c.local_get(x);
    c.local_get(t);
    c.op(0xa1);
    c.f64_const(0.5);
    c.op(0x66);
    c.if_();
    c.local_get(t);
    c.f64_const(1.0);
    c.op(0xa0);
    c.return_();
    c.end();
    c.local_get(t);
    c.return_();
    c.else_();
    c.local_get(x);
    c.op(0x9b);
    c.local_set(t);
    c.local_get(t);
    c.local_get(x);
    c.op(0xa1);
    c.f64_const(0.5);
    c.op(0x66);
    c.if_();
    c.local_get(t);
    c.f64_const(1.0);
    c.op(0xa1);
    c.return_();
    c.end();
    c.local_get(t);
    c.return_();
    c.end();
    c.local_get(x);
    m.add_func(vec![Vt::F64], vec![Vt::F64], c)
}

/// str_find_bytes(hp, hl, np, nl) -> i32 byte index or -1.
fn gen_str_find_bytes(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(4);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (hp, hl, np, nl, i, j, lim) = (0, 1, 2, 3, 4, 5, 6);
    c.local_get(nl);
    c.op(0x45);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.local_get(nl);
    c.local_get(hl);
    c.op(0x4b);
    c.if_();
    c.i32_const(-1);
    c.return_();
    c.end();
    c.local_get(hl);
    c.local_get(nl);
    c.op(0x6b);
    c.local_set(lim);
    c.i32_const(0);
    c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(lim);
    c.op(0x4a);
    c.br_if(out);
    c.i32_const(0);
    c.local_set(j);
    let miss = c.block();
    let inner = c.loop_();
    c.local_get(j);
    c.local_get(nl);
    c.op(0x4f);
    c.if_();
    c.local_get(i);
    c.return_();
    c.end();
    c.local_get(hp);
    c.local_get(i);
    c.op(0x6a);
    c.local_get(j);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_get(np);
    c.local_get(j);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.op(0x47);
    c.br_if(miss);
    c.local_get(j);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(j);
    c.br(inner);
    c.end();
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.i32_const(-1);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// str_count_chars(ptr, byte_off) -> i32 UTF-8 scalar count in [ptr, ptr+byte_off).
fn gen_str_count_chars(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(2);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (ptr, blen, i, n) = (0, 1, 2, 3);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(blen);
    c.op(0x4f);
    c.br_if(out);
    c.local_get(ptr);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.i32_const(0xc0);
    c.op(0x71);
    c.i32_const(0x80);
    c.op(0x47);
    c.if_();
    c.local_get(n);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(n);
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(n);
    m.add_func(vec![Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// str_starts_with(sp, sl, pp, pl) -> i32 (0 or 1).
fn gen_str_starts_with(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(4);
    let _ = c.local(Vt::I32);
    let (sp, sl, pp, pl, i) = (0, 1, 2, 3, 4);
    c.local_get(pl);
    c.local_get(sl);
    c.op(0x4b);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(pl);
    c.op(0x4f);
    c.br_if(out);
    c.local_get(sp);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_get(pp);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.op(0x47);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.i32_const(1);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// str_ends_with(sp, sl, xp, xl) -> i32 (0 or 1).
fn gen_str_ends_with(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(4);
    let (sp, sl, xp, xl) = (0, 1, 2, 3);
    c.local_get(xl);
    c.local_get(sl);
    c.op(0x4b);
    c.if_();
    c.i32_const(0);
    c.return_();
    c.end();
    c.local_get(sp);
    c.local_get(sl);
    c.local_get(xl);
    c.op(0x6b);
    c.op(0x6a);
    c.local_get(xl);
    c.local_get(xp);
    c.local_get(xl);
    c.call(ids.str_starts_with);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// buf_push_byte(hdr: i32, byte: i32) -> ().
/// Byte-buffer header: { len: i32 @+0, cap: i32 @+4, data: i32 @+8 }.
fn gen_buf_push_byte(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (hdr, byte) = (0u32, 1u32);
    let len = c.local(Vt::I32);
    let cap = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let ncap = c.local(Vt::I32);
    let ndata = c.local(Vt::I32);
    c.local_get(hdr); c.i32_load(0); c.local_set(len);
    c.local_get(hdr); c.i32_load(4); c.local_set(cap);
    c.local_get(hdr); c.i32_load(8); c.local_set(data);
    c.local_get(len); c.local_get(cap); c.op(0x4f);
    c.if_();
    c.local_get(cap); c.i32_const(1); c.op(0x74); c.local_set(ncap);
    c.local_get(ncap); c.i32_const(32); c.op(0x48);
    c.if_(); c.i32_const(32); c.local_set(ncap); c.end();
    c.local_get(ncap); c.call(ids.alloc); c.local_set(ndata);
    c.local_get(len);
    c.if_();
    c.local_get(ndata); c.local_get(data); c.local_get(len); c.memory_copy();
    c.end();
    c.local_get(hdr); c.local_get(ncap); c.i32_store(4);
    c.local_get(hdr); c.local_get(ndata); c.i32_store(8);
    c.local_get(ndata); c.local_set(data);
    c.end();
    c.local_get(data); c.local_get(len); c.op(0x6a); c.local_get(byte); c.i32_store8(0);
    c.local_get(hdr); c.local_get(len); c.i32_const(1); c.op(0x6a); c.i32_store(0);
    m.add_func(vec![Vt::I32, Vt::I32], vec![], c)
}

/// buf_push_utf8(hdr: i32, cp: i32) -> ().
fn gen_buf_push_utf8(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (hdr, cp) = (0u32, 1u32);
    c.local_get(cp); c.i32_const(0x80); c.op(0x49);
    c.if_();
    c.local_get(hdr); c.local_get(cp); c.call(ids.buf_push_byte);
    c.else_();
    c.local_get(cp); c.i32_const(0x800); c.op(0x49);
    c.if_();
    c.local_get(hdr); c.i32_const(0xc0); c.local_get(cp); c.i32_const(6); c.op(0x76); c.op(0x72); c.call(ids.buf_push_byte);
    c.local_get(hdr); c.i32_const(0x80); c.local_get(cp); c.i32_const(0x3f); c.op(0x71); c.op(0x72); c.call(ids.buf_push_byte);
    c.else_();
    c.local_get(cp); c.i32_const(0x10000); c.op(0x49);
    c.if_();
    c.local_get(hdr); c.i32_const(0xe0); c.local_get(cp); c.i32_const(12); c.op(0x76); c.op(0x72); c.call(ids.buf_push_byte);
    c.local_get(hdr); c.i32_const(0x80); c.local_get(cp); c.i32_const(6); c.op(0x76); c.i32_const(0x3f); c.op(0x71); c.op(0x72); c.call(ids.buf_push_byte);
    c.local_get(hdr); c.i32_const(0x80); c.local_get(cp); c.i32_const(0x3f); c.op(0x71); c.op(0x72); c.call(ids.buf_push_byte);
    c.else_();
    c.local_get(hdr); c.i32_const(0xf0); c.local_get(cp); c.i32_const(18); c.op(0x76); c.op(0x72); c.call(ids.buf_push_byte);
    c.local_get(hdr); c.i32_const(0x80); c.local_get(cp); c.i32_const(12); c.op(0x76); c.i32_const(0x3f); c.op(0x71); c.op(0x72); c.call(ids.buf_push_byte);
    c.local_get(hdr); c.i32_const(0x80); c.local_get(cp); c.i32_const(6); c.op(0x76); c.i32_const(0x3f); c.op(0x71); c.op(0x72); c.call(ids.buf_push_byte);
    c.local_get(hdr); c.i32_const(0x80); c.local_get(cp); c.i32_const(0x3f); c.op(0x71); c.op(0x72); c.call(ids.buf_push_byte);
    c.end();
    c.end();
    c.end();
    m.add_func(vec![Vt::I32, Vt::I32], vec![], c)
}

/// is_ws_cp(cp: i32) -> i32 (exact Unicode char::is_whitespace()).
fn gen_is_ws_cp(m: &mut ModuleBuilder, d: &DataLayout) -> u32 {
    let mut c = Code::new(1);
    let cp = 0u32;
    let lo = c.local(Vt::I32);
    let hi = c.local(Vt::I32);
    let mid = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    // ASCII fast path
    c.local_get(cp); c.i32_const(128); c.op(0x49);
    c.if_();
    c.local_get(cp); c.i32_const(32); c.op(0x46);
    c.local_get(cp); c.i32_const(9); c.op(0x4f);
    c.local_get(cp); c.i32_const(13); c.op(0x4d);
    c.op(0x71); c.op(0x72);
    c.return_();
    c.end();
    // Binary search ws_ranges
    c.i32_const(0); c.local_set(lo);
    c.i32_const(d.ws_ranges_len as i32); c.local_set(hi);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(lo); c.local_get(hi); c.op(0x4e); c.br_if(out);
    c.local_get(lo); c.local_get(hi); c.op(0x6a); c.i32_const(1); c.op(0x76); c.local_set(mid);
    c.i32_const(d.ws_ranges_abs as i32); c.local_get(mid); c.i32_const(3); c.op(0x74); c.op(0x6a); c.local_set(addr);
    c.local_get(cp); c.local_get(addr); c.i32_load(0); c.op(0x49);
    c.if_();
    c.local_get(mid); c.local_set(hi);
    c.else_();
    c.local_get(cp); c.local_get(addr); c.i32_load(4); c.op(0x4b);
    c.if_();
    c.local_get(mid); c.i32_const(1); c.op(0x6a); c.local_set(lo);
    c.else_();
    c.i32_const(1); c.return_();
    c.end();
    c.end();
    c.br(lp);
    c.end();
    c.end();
    c.i32_const(0);
    m.add_func(vec![Vt::I32], vec![Vt::I32], c)
}

/// str_case(s: i64, to_upper: i32) -> i64 (full Unicode case conversion via std tables).
fn gen_str_case(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (s, up) = (0u32, 1u32);
    let sp = c.local(Vt::I32);
    let sl = c.local(Vt::I32);
    let hdr = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let w = c.local(Vt::I32);
    let cp = c.local(Vt::I32);
    let midx_abs = c.local(Vt::I32);
    let midx_len = c.local(Vt::I32);
    let mbytes_abs = c.local(Vt::I32);
    let runs_abs = c.local(Vt::I32);
    let runs_len = c.local(Vt::I32);
    let lo = c.local(Vt::I32);
    let hi = c.local(Vt::I32);
    let mid = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    let moff = c.local(Vt::I32);
    let mlen = c.local(Vt::I32);
    let j = c.local(Vt::I32);
    let st = c.local(Vt::I32);
    let en = c.local(Vt::I32);
    let step = c.local(Vt::I32);

    c.local_get(s); c.op(0xa7); c.local_set(sp);
    c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(sl);
    c.local_get(sl); c.op(0x45);
    c.if_(); c.local_get(s); c.return_(); c.end();

    // Select upper/lower table pointers
    c.local_get(up);
    c.if_();
    c.i32_const(d.upper_multi_idx_abs as i32); c.local_set(midx_abs);
    c.i32_const(d.upper_multi_idx_len as i32); c.local_set(midx_len);
    c.i32_const(d.upper_multi_bytes_abs as i32); c.local_set(mbytes_abs);
    c.i32_const(d.upper_runs_abs as i32); c.local_set(runs_abs);
    c.i32_const(d.upper_runs_len as i32); c.local_set(runs_len);
    c.else_();
    c.i32_const(d.lower_multi_idx_abs as i32); c.local_set(midx_abs);
    c.i32_const(d.lower_multi_idx_len as i32); c.local_set(midx_len);
    c.i32_const(d.lower_multi_bytes_abs as i32); c.local_set(mbytes_abs);
    c.i32_const(d.lower_runs_abs as i32); c.local_set(runs_abs);
    c.i32_const(d.lower_runs_len as i32); c.local_set(runs_len);
    c.end();

    // Allocate growable byte buffer header (cap = sl)
    c.i32_const(16); c.call(ids.alloc); c.local_set(hdr);
    c.local_get(hdr); c.i32_const(0); c.i32_store(0);
    c.local_get(hdr); c.local_get(sl); c.i32_store(4);
    c.local_get(hdr); c.local_get(sl); c.call(ids.alloc); c.i32_store(8);

    c.i32_const(0); c.local_set(i);
    let done_all = c.block();
    let main_lp = c.loop_();
    c.local_get(i); c.local_get(sl); c.op(0x4f); c.br_if(done_all);
    c.local_get(sp); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.local_set(cp);
    // ASCII fast path
    c.local_get(cp); c.i32_const(0x80); c.op(0x49);
    c.if_();
    c.local_get(up);
    c.if_();
    c.local_get(cp); c.i32_const(b'a' as i32); c.op(0x4f);
    c.local_get(cp); c.i32_const(b'z' as i32); c.op(0x4d);
    c.op(0x71);
    c.if_(); c.local_get(cp); c.i32_const(32); c.op(0x6b); c.local_set(cp); c.end();
    c.else_();
    c.local_get(cp); c.i32_const(b'A' as i32); c.op(0x4f);
    c.local_get(cp); c.i32_const(b'Z' as i32); c.op(0x4d);
    c.op(0x71);
    c.if_(); c.local_get(cp); c.i32_const(32); c.op(0x6a); c.local_set(cp); c.end();
    c.end();
    c.local_get(hdr); c.local_get(cp); c.call(ids.buf_push_byte);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(main_lp);
    c.end();

    // Non-ASCII UTF-8 decode
    c.local_get(sp); c.local_get(i); c.local_get(sl); c.call(ids.utf8_len); c.local_set(w);
    c.local_get(sp); c.local_get(i); c.op(0x6a); c.op(0xad);
    c.local_get(w); c.op(0xad); c.i64_const(32); c.op(0x86); c.op(0x84);
    c.call(ids.utf8_ord); c.op(0xa7); c.local_set(cp);

    // Search multi-char expansion table (entry = 12 bytes: cp, off, len)
    let emitted = c.block();
    c.i32_const(0); c.local_set(lo);
    c.local_get(midx_len); c.local_set(hi);
    let m_end = c.block();
    let m_lp = c.loop_();
    c.local_get(lo); c.local_get(hi); c.op(0x4e); c.br_if(m_end);
    c.local_get(lo); c.local_get(hi); c.op(0x6a); c.i32_const(1); c.op(0x76); c.local_set(mid);
    c.local_get(midx_abs); c.local_get(mid); c.i32_const(12); c.op(0x6c); c.op(0x6a); c.local_set(addr);
    c.local_get(addr); c.i32_load(0); c.local_set(st);
    c.local_get(cp); c.local_get(st); c.op(0x49);
    c.if_();
    c.local_get(mid); c.local_set(hi);
    c.else_();
    c.local_get(cp); c.local_get(st); c.op(0x4b);
    c.if_();
    c.local_get(mid); c.i32_const(1); c.op(0x6a); c.local_set(lo);
    c.else_();
    // Found multi expansion!
    c.local_get(addr); c.i32_load(4); c.local_set(moff);
    c.local_get(addr); c.i32_load(8); c.local_set(mlen);
    c.i32_const(0); c.local_set(j);
    let cp_out = c.block();
    let cp_lp = c.loop_();
    c.local_get(j); c.local_get(mlen); c.op(0x4f); c.br_if(cp_out);
    c.local_get(hdr);
    c.local_get(mbytes_abs); c.local_get(moff); c.op(0x6a); c.local_get(j); c.op(0x6a); c.i32_load8_u(0);
    c.call(ids.buf_push_byte);
    c.local_get(j); c.i32_const(1); c.op(0x6a); c.local_set(j);
    c.br(cp_lp);
    c.end();
    c.end();
    c.br(emitted);
    c.end();
    c.end();
    c.br(m_lp);
    c.end();
    c.end();

    // Greek final sigma heuristic for to_lowercase: U+03A3 ('Σ') -> U+03C2 ('ς')
    // when not followed by a cased letter (simplified: next byte is end or ASCII non-letter / WS).
    // Search 1-to-1 run table (entry = 16 bytes: start, end, step, delta)
    c.i32_const(0); c.local_set(lo);
    c.local_get(runs_len); c.local_set(hi);
    let r_end = c.block();
    let r_lp = c.loop_();
    c.local_get(lo); c.local_get(hi); c.op(0x4e); c.br_if(r_end);
    c.local_get(lo); c.local_get(hi); c.op(0x6a); c.i32_const(1); c.op(0x76); c.local_set(mid);
    c.local_get(runs_abs); c.local_get(mid); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(addr);
    c.local_get(addr); c.i32_load(0); c.local_set(st);
    c.local_get(addr); c.i32_load(4); c.local_set(en);
    c.local_get(cp); c.local_get(st); c.op(0x49);
    c.if_();
    c.local_get(mid); c.local_set(hi);
    c.else_();
    c.local_get(cp); c.local_get(en); c.op(0x4b);
    c.if_();
    c.local_get(mid); c.i32_const(1); c.op(0x6a); c.local_set(lo);
    c.else_();
    c.local_get(addr); c.i32_load(8); c.local_set(step);
    c.local_get(step); c.i32_const(1); c.op(0x46);
    c.local_get(cp); c.local_get(st); c.op(0x6b); c.local_get(step); c.op(0x70); c.op(0x45);
    c.op(0x72);
    c.if_();
    c.local_get(cp); c.local_get(addr); c.i32_load(12); c.op(0x6a); c.local_set(cp);
    c.end();
    c.br(r_end);
    c.end();
    c.end();
    c.br(r_lp);
    c.end();
    c.end();
    c.local_get(hdr); c.local_get(cp); c.call(ids.buf_push_utf8);

    c.end(); // emitted
    c.local_get(i); c.local_get(w); c.op(0x6a); c.local_set(i);
    c.br(main_lp);
    c.end();
    c.end();

    c.local_get(hdr); c.i32_load(8); c.op(0xad);
    c.local_get(hdr); c.i32_load(0); c.op(0xad);
    c.i64_const(32); c.op(0x86); c.op(0x84);
    m.add_func(vec![Vt::I64, Vt::I32], vec![Vt::I64], c)
}

/// str_trim(s: i64) -> i64 (full Unicode whitespace trim via std ranges).
fn gen_str_trim(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let s = 0u32;
    let sp = c.local(Vt::I32);
    let sl = c.local(Vt::I32);
    let lo = c.local(Vt::I32);
    let hi = c.local(Vt::I32);
    let w = c.local(Vt::I32);
    let st = c.local(Vt::I32);
    let cp = c.local(Vt::I32);

    c.local_get(s); c.op(0xa7); c.local_set(sp);
    c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(sl);
    c.i32_const(0); c.local_set(lo);
    c.local_get(sl); c.local_set(hi);

    // Trim leading Unicode whitespace
    let o1 = c.block();
    let l1 = c.loop_();
    c.local_get(lo); c.local_get(hi); c.op(0x4f); c.br_if(o1);
    c.local_get(sp); c.local_get(lo); c.local_get(hi); c.call(ids.utf8_len); c.local_set(w);
    c.local_get(sp); c.local_get(lo); c.op(0x6a); c.op(0xad);
    c.local_get(w); c.op(0xad); c.i64_const(32); c.op(0x86); c.op(0x84);
    c.call(ids.utf8_ord); c.op(0xa7); c.local_set(cp);
    c.local_get(cp); c.call(ids.is_ws_cp); c.op(0x45); c.br_if(o1);
    c.local_get(lo); c.local_get(w); c.op(0x6a); c.local_set(lo);
    c.br(l1);
    c.end();
    c.end();

    // Trim trailing Unicode whitespace
    let o2 = c.block();
    let l2 = c.loop_();
    c.local_get(hi); c.local_get(lo); c.op(0x4d); c.br_if(o2);
    c.local_get(hi); c.i32_const(1); c.op(0x6b); c.local_set(st);
    let bs_o = c.block();
    let bs_l = c.loop_();
    c.local_get(st); c.local_get(lo); c.op(0x4d); c.br_if(bs_o);
    c.local_get(sp); c.local_get(st); c.op(0x6a); c.i32_load8_u(0);
    c.i32_const(0xc0); c.op(0x71); c.i32_const(0x80); c.op(0x47); c.br_if(bs_o);
    c.local_get(st); c.i32_const(1); c.op(0x6b); c.local_set(st);
    c.br(bs_l);
    c.end();
    c.end();
    c.local_get(hi); c.local_get(st); c.op(0x6b); c.local_set(w);
    c.local_get(sp); c.local_get(st); c.op(0x6a); c.op(0xad);
    c.local_get(w); c.op(0xad); c.i64_const(32); c.op(0x86); c.op(0x84);
    c.call(ids.utf8_ord); c.op(0xa7); c.local_set(cp);
    c.local_get(cp); c.call(ids.is_ws_cp); c.op(0x45); c.br_if(o2);
    c.local_get(st); c.local_set(hi);
    c.br(l2);
    c.end();
    c.end();

    c.local_get(sp); c.local_get(lo); c.op(0x6a); c.op(0xad);
    c.local_get(hi); c.local_get(lo); c.op(0x6b); c.op(0xad);
    c.i64_const(32); c.op(0x86); c.op(0x84);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

/// str_repeat(s: i64, count: i32) -> i64.
fn gen_str_repeat(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (s, n, sp, sl, tot, dst, i) = (0, 1, 2, 3, 4, 5, 6);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(sp);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(sl);
    c.local_get(sl);
    c.op(0x45);
    c.local_get(n);
    c.op(0x45);
    c.op(0x72);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.local_get(sl);
    c.local_get(n);
    c.op(0x6c);
    c.local_set(tot);
    c.local_get(tot);
    c.call(ids.alloc);
    c.local_set(dst);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(n);
    c.op(0x4f);
    c.br_if(out);
    c.local_get(dst);
    c.local_get(i);
    c.local_get(sl);
    c.op(0x6c);
    c.op(0x6a);
    c.local_get(sp);
    c.local_get(sl);
    c.memory_copy();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(dst);
    c.op(0xad);
    c.local_get(tot);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    m.add_func(vec![Vt::I64, Vt::I32], vec![Vt::I64], c)
}

/// utf8_len(ptr, off, end) -> i32 byte width of UTF-8 char at ptr+off.
fn gen_utf8_len(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(3);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (ptr, off, end, b, w) = (0, 1, 2, 3, 4);
    c.local_get(ptr);
    c.local_get(off);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.local_set(b);
    c.i32_const(1);
    c.local_set(w);
    c.local_get(b);
    c.i32_const(0x80);
    c.op(0x4f);
    c.if_();
    c.local_get(b);
    c.i32_const(0xe0);
    c.op(0x49);
    c.if_();
    c.i32_const(2);
    c.local_set(w);
    c.else_();
    c.local_get(b);
    c.i32_const(0xf0);
    c.op(0x49);
    c.if_();
    c.i32_const(3);
    c.local_set(w);
    c.else_();
    c.i32_const(4);
    c.local_set(w);
    c.end();
    c.end();
    c.end();
    c.local_get(off);
    c.local_get(w);
    c.op(0x6a);
    c.local_get(end);
    c.op(0x4b);
    c.if_();
    c.local_get(end);
    c.local_get(off);
    c.op(0x6b);
    c.local_set(w);
    c.end();
    c.local_get(w);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// utf8_ord(s: i64) -> i64 codepoint of first UTF-8 scalar in non-empty s.
fn gen_utf8_ord(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (s, ptr, b0) = (0, 1, 2);
    c.local_get(s);
    c.op(0xa7);
    c.local_tee(ptr);
    c.i32_load8_u(0);
    c.local_set(b0);
    c.local_get(b0);
    c.i32_const(0x80);
    c.op(0x49);
    c.if_();
    c.local_get(b0);
    c.op(0xad);
    c.return_();
    c.end();
    c.local_get(b0);
    c.i32_const(0xe0);
    c.op(0x49);
    c.if_();
    c.local_get(b0);
    c.i32_const(0x1f);
    c.op(0x71);
    c.i32_const(6);
    c.op(0x74);
    c.local_get(ptr);
    c.i32_load8_u(1);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.op(0xad);
    c.return_();
    c.end();
    c.local_get(b0);
    c.i32_const(0xf0);
    c.op(0x49);
    c.if_();
    c.local_get(b0);
    c.i32_const(0x0f);
    c.op(0x71);
    c.i32_const(12);
    c.op(0x74);
    c.local_get(ptr);
    c.i32_load8_u(1);
    c.i32_const(0x3f);
    c.op(0x71);
    c.i32_const(6);
    c.op(0x74);
    c.op(0x72);
    c.local_get(ptr);
    c.i32_load8_u(2);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.op(0xad);
    c.return_();
    c.end();
    c.local_get(b0);
    c.i32_const(0x07);
    c.op(0x71);
    c.i32_const(18);
    c.op(0x74);
    c.local_get(ptr);
    c.i32_load8_u(1);
    c.i32_const(0x3f);
    c.op(0x71);
    c.i32_const(12);
    c.op(0x74);
    c.op(0x72);
    c.local_get(ptr);
    c.i32_load8_u(2);
    c.i32_const(0x3f);
    c.op(0x71);
    c.i32_const(6);
    c.op(0x74);
    c.op(0x72);
    c.local_get(ptr);
    c.i32_load8_u(3);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.op(0xad);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

/// utf8_chr(cp: i32) -> i64 (valid Unicode scalar value assumed).
fn gen_utf8_chr(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (cp, dst, len) = (0, 1, 2);
    c.i32_const(4);
    c.call(ids.alloc);
    c.local_set(dst);
    c.local_get(cp);
    c.i32_const(0x80);
    c.op(0x49);
    c.if_();
    c.local_get(dst);
    c.local_get(cp);
    c.i32_store8(0);
    c.i32_const(1);
    c.local_set(len);
    c.else_();
    c.local_get(cp);
    c.i32_const(0x800);
    c.op(0x49);
    c.if_();
    c.local_get(dst);
    c.i32_const(0xc0);
    c.local_get(cp);
    c.i32_const(6);
    c.op(0x76);
    c.op(0x72);
    c.i32_store8(0);
    c.local_get(dst);
    c.i32_const(0x80);
    c.local_get(cp);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.i32_store8(1);
    c.i32_const(2);
    c.local_set(len);
    c.else_();
    c.local_get(cp);
    c.i32_const(0x10000);
    c.op(0x49);
    c.if_();
    c.local_get(dst);
    c.i32_const(0xe0);
    c.local_get(cp);
    c.i32_const(12);
    c.op(0x76);
    c.op(0x72);
    c.i32_store8(0);
    c.local_get(dst);
    c.i32_const(0x80);
    c.local_get(cp);
    c.i32_const(6);
    c.op(0x76);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.i32_store8(1);
    c.local_get(dst);
    c.i32_const(0x80);
    c.local_get(cp);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.i32_store8(2);
    c.i32_const(3);
    c.local_set(len);
    c.else_();
    c.local_get(dst);
    c.i32_const(0xf0);
    c.local_get(cp);
    c.i32_const(18);
    c.op(0x76);
    c.op(0x72);
    c.i32_store8(0);
    c.local_get(dst);
    c.i32_const(0x80);
    c.local_get(cp);
    c.i32_const(12);
    c.op(0x76);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.i32_store8(1);
    c.local_get(dst);
    c.i32_const(0x80);
    c.local_get(cp);
    c.i32_const(6);
    c.op(0x76);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.i32_store8(2);
    c.local_get(dst);
    c.i32_const(0x80);
    c.local_get(cp);
    c.i32_const(0x3f);
    c.op(0x71);
    c.op(0x72);
    c.i32_store8(3);
    c.i32_const(4);
    c.local_set(len);
    c.end();
    c.end();
    c.end();
    c.local_get(dst);
    c.op(0xad);
    c.local_get(len);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    m.add_func(vec![Vt::I32], vec![Vt::I64], c)
}

/// arr_new(cap: i32) -> i32 header ptr.
fn gen_arr_new(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (cap, h, buf) = (0, 1, 2);
    c.i32_const(16);
    c.call(ids.alloc);
    c.local_set(h);
    c.local_get(cap);
    c.i32_const(4);
    c.op(0x74);
    c.call(ids.alloc);
    c.local_set(buf);
    c.local_get(h);
    c.i32_const(0);
    c.i32_store(0);
    c.local_get(h);
    c.local_get(cap);
    c.i32_store(4);
    c.local_get(h);
    c.local_get(buf);
    c.i32_store(8);
    c.local_get(h);
    m.add_func(vec![Vt::I32], vec![Vt::I32], c)
}

/// str_chars(s: i64) -> i32 array header ptr.
fn gen_str_chars(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (s, sp, sl, arr, i, w) = (0, 1, 2, 3, 4, 5);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(sp);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(sl);
    c.local_get(s);
    c.call(ids.chars_len);
    c.call(ids.arr_new);
    c.local_set(arr);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(sl);
    c.op(0x4f);
    c.br_if(out);
    c.local_get(sp);
    c.local_get(i);
    c.local_get(sl);
    c.call(ids.utf8_len);
    c.local_set(w);
    c.local_get(arr);
    c.i32_const(T_STR);
    c.local_get(sp);
    c.local_get(i);
    c.op(0x6a);
    c.op(0xad);
    c.local_get(w);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    c.call(ids.arr_append);
    c.local_get(i);
    c.local_get(w);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(arr);
    m.add_func(vec![Vt::I64], vec![Vt::I32], c)
}

/// str_lines(s: i64) -> i32 array header ptr.
fn gen_str_lines(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (s, sp, sl, arr, start, i, end) = (0, 1, 2, 3, 4, 5, 6);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(sp);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(sl);
    c.i32_const(4);
    c.call(ids.arr_new);
    c.local_set(arr);
    c.local_get(sl);
    c.op(0x45);
    c.if_();
    c.local_get(arr);
    c.return_();
    c.end();
    // drop trailing '\n'
    c.local_get(sp);
    c.local_get(sl);
    c.i32_const(1);
    c.op(0x6b);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.i32_const(10);
    c.op(0x46);
    c.if_();
    c.local_get(sl);
    c.i32_const(1);
    c.op(0x6b);
    c.local_set(sl);
    c.end();
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(sl);
    c.op(0x4f);
    c.br_if(out);
    c.local_get(sp);
    c.local_get(i);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.i32_const(10);
    c.op(0x46);
    c.if_();
    c.local_get(i);
    c.local_set(end);
    c.local_get(end);
    c.local_get(start);
    c.op(0x4b);
    c.if_();
    c.local_get(sp);
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.i32_const(13);
    c.op(0x46);
    c.if_();
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.local_set(end);
    c.end();
    c.end();
    c.local_get(arr);
    c.i32_const(T_STR);
    c.local_get(sp);
    c.local_get(start);
    c.op(0x6a);
    c.op(0xad);
    c.local_get(end);
    c.local_get(start);
    c.op(0x6b);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    c.call(ids.arr_append);
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(start);
    c.end();
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    // final line
    c.local_get(sl);
    c.local_set(end);
    c.local_get(end);
    c.local_get(start);
    c.op(0x4b);
    c.if_();
    c.local_get(sp);
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.op(0x6a);
    c.i32_load8_u(0);
    c.i32_const(13);
    c.op(0x46);
    c.if_();
    c.local_get(end);
    c.i32_const(1);
    c.op(0x6b);
    c.local_set(end);
    c.end();
    c.end();
    c.local_get(arr);
    c.i32_const(T_STR);
    c.local_get(sp);
    c.local_get(start);
    c.op(0x6a);
    c.op(0xad);
    c.local_get(end);
    c.local_get(start);
    c.op(0x6b);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    c.call(ids.arr_append);
    c.local_get(arr);
    m.add_func(vec![Vt::I64], vec![Vt::I32], c)
}

/// str_split(s: i64, sep: i64) -> i32 array header ptr (sep non-empty).
fn gen_str_split(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (s, sep, sp, sl, pp, pl, arr, pos, hit) = (0, 1, 2, 3, 4, 5, 6, 7, 8);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(sp);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(sl);
    c.local_get(sep);
    c.op(0xa7);
    c.local_set(pp);
    c.local_get(sep);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(pl);
    c.i32_const(4);
    c.call(ids.arr_new);
    c.local_set(arr);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.local_get(sl);
    c.local_get(pos);
    c.op(0x6b);
    c.local_get(pp);
    c.local_get(pl);
    c.call(ids.str_find_bytes);
    c.local_tee(hit);
    c.i32_const(0);
    c.op(0x48);
    c.br_if(out);
    c.local_get(arr);
    c.i32_const(T_STR);
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.op(0xad);
    c.local_get(hit);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    c.call(ids.arr_append);
    c.local_get(pos);
    c.local_get(hit);
    c.op(0x6a);
    c.local_get(pl);
    c.op(0x6a);
    c.local_set(pos);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(arr);
    c.i32_const(T_STR);
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.op(0xad);
    c.local_get(sl);
    c.local_get(pos);
    c.op(0x6b);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    c.call(ids.arr_append);
    c.local_get(arr);
    m.add_func(vec![Vt::I64, Vt::I64], vec![Vt::I32], c)
}

/// str_replace(s: i64, from: i64, to: i64) -> i64 (exact UTF-8 boundary handling when from == "").
fn gen_str_replace(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    // params: s(0), from(1), to(2)
    // locals: sp(3), sl(4), fp(5), fl(6), tp(7), tl(8), pos(9), hit(10), tot(11), dst(12), outp(13)
    let (s, from, to, sp, sl, fp, fl, tp, tl, pos, hit, tot, dst, outp) =
        (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(sp);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(sl);
    c.local_get(from);
    c.op(0xa7);
    c.local_set(fp);
    c.local_get(from);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(fl);
    c.local_get(to);
    c.op(0xa7);
    c.local_set(tp);
    c.local_get(to);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(tl);

    // Special case: empty `from` inserts `to` at every UTF-8 char boundary.
    c.local_get(fl);
    c.op(0x45);
    c.if_();
    c.local_get(s);
    c.call(ids.chars_len);
    c.i32_const(1);
    c.op(0x6a);
    c.local_get(tl);
    c.op(0x6c);
    c.local_get(sl);
    c.op(0x6a);
    c.local_set(tot);
    c.local_get(tot);
    c.call(ids.alloc);
    c.local_set(dst);
    c.i32_const(0);
    c.local_set(pos);
    c.i32_const(0);
    c.local_set(outp);
    let oe = c.block();
    let le = c.loop_();
    c.local_get(tl);
    c.if_();
    c.local_get(dst);
    c.local_get(outp);
    c.op(0x6a);
    c.local_get(tp);
    c.local_get(tl);
    c.memory_copy();
    c.local_get(outp);
    c.local_get(tl);
    c.op(0x6a);
    c.local_set(outp);
    c.end();
    c.local_get(pos);
    c.local_get(sl);
    c.op(0x4f);
    c.br_if(oe);
    c.local_get(sp);
    c.local_get(pos);
    c.local_get(sl);
    c.call(ids.utf8_len);
    c.local_set(hit);
    c.local_get(dst);
    c.local_get(outp);
    c.op(0x6a);
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.local_get(hit);
    c.memory_copy();
    c.local_get(outp);
    c.local_get(hit);
    c.op(0x6a);
    c.local_set(outp);
    c.local_get(pos);
    c.local_get(hit);
    c.op(0x6a);
    c.local_set(pos);
    c.br(le);
    c.end();
    c.end();
    c.local_get(dst);
    c.op(0xad);
    c.local_get(tot);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    c.return_();
    c.end();

    // Pass 1: compute total output length.
    c.i32_const(0);
    c.local_set(pos);
    c.i32_const(0);
    c.local_set(tot);
    let o1 = c.block();
    let l1 = c.loop_();
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.local_get(sl);
    c.local_get(pos);
    c.op(0x6b);
    c.local_get(fp);
    c.local_get(fl);
    c.call(ids.str_find_bytes);
    c.local_tee(hit);
    c.i32_const(0);
    c.op(0x48);
    c.br_if(o1);
    c.local_get(tot);
    c.local_get(hit);
    c.op(0x6a);
    c.local_get(tl);
    c.op(0x6a);
    c.local_set(tot);
    c.local_get(pos);
    c.local_get(hit);
    c.op(0x6a);
    c.local_get(fl);
    c.op(0x6a);
    c.local_set(pos);
    c.br(l1);
    c.end();
    c.end();
    c.local_get(tot);
    c.local_get(sl);
    c.local_get(pos);
    c.op(0x6b);
    c.op(0x6a);
    c.local_set(tot);
    c.local_get(tot);
    c.call(ids.alloc);
    c.local_set(dst);

    // Pass 2: copy chunks.
    c.i32_const(0);
    c.local_set(pos);
    c.i32_const(0);
    c.local_set(outp);
    let o2 = c.block();
    let l2 = c.loop_();
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.local_get(sl);
    c.local_get(pos);
    c.op(0x6b);
    c.local_get(fp);
    c.local_get(fl);
    c.call(ids.str_find_bytes);
    c.local_tee(hit);
    c.i32_const(0);
    c.op(0x48);
    c.br_if(o2);
    c.local_get(hit);
    c.if_();
    c.local_get(dst);
    c.local_get(outp);
    c.op(0x6a);
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.local_get(hit);
    c.memory_copy();
    c.local_get(outp);
    c.local_get(hit);
    c.op(0x6a);
    c.local_set(outp);
    c.end();
    c.local_get(tl);
    c.if_();
    c.local_get(dst);
    c.local_get(outp);
    c.op(0x6a);
    c.local_get(tp);
    c.local_get(tl);
    c.memory_copy();
    c.local_get(outp);
    c.local_get(tl);
    c.op(0x6a);
    c.local_set(outp);
    c.end();
    c.local_get(pos);
    c.local_get(hit);
    c.op(0x6a);
    c.local_get(fl);
    c.op(0x6a);
    c.local_set(pos);
    c.br(l2);
    c.end();
    c.end();
    c.local_get(sl);
    c.local_get(pos);
    c.op(0x6b);
    c.local_tee(hit);
    c.if_();
    c.local_get(dst);
    c.local_get(outp);
    c.op(0x6a);
    c.local_get(sp);
    c.local_get(pos);
    c.op(0x6a);
    c.local_get(hit);
    c.memory_copy();
    c.end();
    c.local_get(dst);
    c.op(0xad);
    c.local_get(tot);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    m.add_func(vec![Vt::I64, Vt::I64, Vt::I64], vec![Vt::I64], c)
}

/// str_reverse(s: i64) -> i64 (reverses UTF-8 scalar values).
fn gen_str_reverse(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (s, sp, sl, dst, i, w) = (0, 1, 2, 3, 4, 5);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(sp);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(sl);
    c.local_get(sl);
    c.op(0x45);
    c.if_();
    c.local_get(s);
    c.return_();
    c.end();
    c.local_get(sl);
    c.call(ids.alloc);
    c.local_set(dst);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(sl);
    c.op(0x4f);
    c.br_if(out);
    c.local_get(sp);
    c.local_get(i);
    c.local_get(sl);
    c.call(ids.utf8_len);
    c.local_set(w);
    c.local_get(dst);
    c.local_get(sl);
    c.local_get(i);
    c.op(0x6b);
    c.local_get(w);
    c.op(0x6b);
    c.op(0x6a);
    c.local_get(sp);
    c.local_get(i);
    c.op(0x6a);
    c.local_get(w);
    c.memory_copy();
    c.local_get(i);
    c.local_get(w);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(dst);
    c.op(0xad);
    c.local_get(sl);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

/// str_slice(s: i64, start_char: i32, end_char: i32) -> i64 (clamped [start_char, end_char)).
fn gen_str_slice(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let (s, a, b, sp, sl, i, ci, b0, b1, w) = (0, 1, 2, 3, 4, 5, 6, 7, 8, 9);
    c.local_get(s);
    c.op(0xa7);
    c.local_set(sp);
    c.local_get(s);
    c.i64_const(32);
    c.op(0x88);
    c.op(0xa7);
    c.local_set(sl);
    c.local_get(b);
    c.local_get(a);
    c.op(0x4c);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.local_get(sl);
    c.local_set(b0);
    c.local_get(sl);
    c.local_set(b1);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(ci);
    c.local_get(a);
    c.op(0x46);
    c.if_();
    c.local_get(i);
    c.local_set(b0);
    c.end();
    c.local_get(ci);
    c.local_get(b);
    c.op(0x46);
    c.if_();
    c.local_get(i);
    c.local_set(b1);
    c.br(out);
    c.end();
    c.local_get(i);
    c.local_get(sl);
    c.op(0x4f);
    c.br_if(out);
    c.local_get(sp);
    c.local_get(i);
    c.local_get(sl);
    c.call(ids.utf8_len);
    c.local_set(w);
    c.local_get(i);
    c.local_get(w);
    c.op(0x6a);
    c.local_set(i);
    c.local_get(ci);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(ci);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(b1);
    c.local_get(b0);
    c.op(0x4c);
    c.if_();
    c.i64_const(0);
    c.return_();
    c.end();
    c.local_get(sp);
    c.local_get(b0);
    c.op(0x6a);
    c.op(0xad);
    c.local_get(b1);
    c.local_get(b0);
    c.op(0x6b);
    c.op(0xad);
    c.i64_const(32);
    c.op(0x86);
    c.op(0x84);
    m.add_func(vec![Vt::I64, Vt::I32, Vt::I32], vec![Vt::I64], c)
}

/// arr_sort(arr: i32, mode: i32) -> () (mode 0 = numeric, mode 1 = string). Insertion sort (stable).
fn gen_arr_sort(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I64);
    let _ = c.local(Vt::I32);
    let _ = c.local(Vt::I64);
    let _ = c.local(Vt::F64);
    let _ = c.local(Vt::F64);
    let _ = c.local(Vt::I32);
    // params: arr(0), mode(1)
    // locals: n(2), data(3), i(4), j(5), kt(6), kv(7), pt(8), pv(9), f(10), g(11), gt(12)
    let (arr, mode, n, data, i, j, kt, kv, pt, pv, f, g, gt) =
        (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12);
    c.local_get(arr);
    c.i32_load(0);
    c.local_set(n);
    c.local_get(arr);
    c.i32_load(8);
    c.local_set(data);
    c.i32_const(1);
    c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.local_get(n);
    c.op(0x4e);
    c.br_if(out);
    c.local_get(data);
    c.local_get(i);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(j);
    c.i32_load(0);
    c.local_set(kt);
    c.local_get(j);
    c.i64_load(8);
    c.local_set(kv);
    c.local_get(i);
    c.local_set(j);
    let done = c.block();
    let inner = c.loop_();
    c.local_get(j);
    c.i32_const(0);
    c.op(0x4c);
    c.br_if(done);
    c.local_get(data);
    c.local_get(j);
    c.i32_const(1);
    c.op(0x6b);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(pt);
    c.i64_load(8);
    c.local_set(pv);
    c.local_get(pt);
    c.i32_load(0);
    c.local_set(pt);
    c.i32_const(0);
    c.local_set(gt);
    c.local_get(mode);
    c.if_();
    c.local_get(pv);
    c.local_get(kv);
    c.call(ids.str_cmp);
    c.i32_const(0);
    c.op(0x4a);
    c.local_set(gt);
    c.else_();
    // numeric: convert pt/pv -> f, kt/kv -> g
    c.local_get(pt);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(pv);
    c.op(0xb9);
    c.local_set(f);
    c.else_();
    c.local_get(pv);
    c.op(0xbf);
    c.local_set(f);
    c.end();
    c.local_get(kt);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(kv);
    c.op(0xb9);
    c.local_set(g);
    c.else_();
    c.local_get(kv);
    c.op(0xbf);
    c.local_set(g);
    c.end();
    c.local_get(f);
    c.local_get(g);
    c.op(0x64);
    c.local_set(gt);
    c.end();
    c.local_get(gt);
    c.op(0x45);
    c.br_if(done);
    c.local_get(data);
    c.local_get(j);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(gt);
    c.local_get(pt);
    c.i32_store(0);
    c.local_get(gt);
    c.local_get(pv);
    c.i64_store(8);
    c.local_get(j);
    c.i32_const(1);
    c.op(0x6b);
    c.local_set(j);
    c.br(inner);
    c.end();
    c.end();
    c.local_get(data);
    c.local_get(j);
    c.i32_const(4);
    c.op(0x74);
    c.op(0x6a);
    c.local_tee(gt);
    c.local_get(kt);
    c.i32_store(0);
    c.local_get(gt);
    c.local_get(kv);
    c.i64_store(8);
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    m.add_func(vec![Vt::I32, Vt::I32], vec![], c)
}

/// swap_bytes(x: i64) -> i64 (endianness swap).
fn gen_swap_bytes(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let x = 0u32;
    let out = c.local(Vt::I64);
    let i = c.local(Vt::I32);
    let ex = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.i32_const(8);
    c.op(0x4e);
    c.br_if(ex);
    c.local_get(out);
    c.i64_const(8);
    c.op(0x86);
    c.local_get(x);
    c.local_get(i);
    c.i32_const(3);
    c.op(0x74);
    c.op(0xad);
    c.op(0x88);
    c.i64_const(0xff);
    c.op(0x83);
    c.op(0x84);
    c.local_set(out);
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(out);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

/// reverse_bits(x: i64) -> i64 (reverse all 64 bits).
fn gen_reverse_bits(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let x = 0u32;
    let out = c.local(Vt::I64);
    let i = c.local(Vt::I32);
    let ex = c.block();
    let lp = c.loop_();
    c.local_get(i);
    c.i32_const(64);
    c.op(0x4e);
    c.br_if(ex);
    c.local_get(out);
    c.i64_const(1);
    c.op(0x86);
    c.local_get(x);
    c.i64_const(1);
    c.op(0x83);
    c.op(0x84);
    c.local_set(out);
    c.local_get(x);
    c.i64_const(1);
    c.op(0x88);
    c.local_set(x);
    c.local_get(i);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(out);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

/// hypot_f64(a: f64, b: f64) -> f64 (scaled to avoid spurious overflow/underflow).
fn gen_hypot_f64(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(2);
    let (a, b) = (0u32, 1u32);
    let ax = c.local(Vt::F64);
    let ay = c.local(Vt::F64);
    let hi = c.local(Vt::F64);
    let lo = c.local(Vt::F64);
    let r = c.local(Vt::F64);
    c.local_get(a);
    c.op(0x99);
    c.local_set(ax);
    c.local_get(b);
    c.op(0x99);
    c.local_set(ay);
    // If either is +inf, return +inf (matches IEEE / Rust f64::hypot even with NaN).
    c.local_get(ax);
    c.f64_const(f64::INFINITY);
    c.op(0x61);
    c.local_get(ay);
    c.f64_const(f64::INFINITY);
    c.op(0x61);
    c.op(0x72);
    c.if_();
    c.f64_const(f64::INFINITY);
    c.return_();
    c.end();
    // hi = max, lo = min; if hi == 0 return 0; if hi != hi return NaN.
    c.local_get(ax);
    c.local_get(ay);
    c.op(0x64);
    c.if_();
    c.local_get(ax);
    c.local_set(hi);
    c.local_get(ay);
    c.local_set(lo);
    c.else_();
    c.local_get(ay);
    c.local_set(hi);
    c.local_get(ax);
    c.local_set(lo);
    c.end();
    c.local_get(hi);
    c.f64_const(0.0);
    c.op(0x61);
    c.if_();
    c.f64_const(0.0);
    c.return_();
    c.end();
    c.local_get(lo);
    c.local_get(hi);
    c.op(0xa3);
    c.local_set(r);
    c.local_get(hi);
    c.f64_const(1.0);
    c.local_get(r);
    c.local_get(r);
    c.op(0xa2);
    c.op(0xa0);
    c.op(0x9f);
    c.op(0xa2);
    m.add_func(vec![Vt::F64, Vt::F64], vec![Vt::F64], c)
}

/// ln_f64(x: f64) -> f64 (IEEE-range-reduced atanh series, < 2 ULP).
fn gen_ln_f64(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let x = 0u32;
    let bits = c.local(Vt::I64);
    let e = c.local(Vt::I64);
    let k = c.local(Vt::I32);
    let mf = c.local(Vt::F64);
    let t = c.local(Vt::F64);
    let t2 = c.local(Vt::F64);
    let s = c.local(Vt::F64);

    // NaN or x < 0 -> NaN
    c.local_get(x); c.local_get(x); c.op(0x62);
    c.local_get(x); c.f64_const(0.0); c.op(0x63);
    c.op(0x72);
    c.if_(); c.f64_const(f64::NAN); c.return_(); c.end();
    // x == 0 -> -inf
    c.local_get(x); c.f64_const(0.0); c.op(0x61);
    c.if_(); c.f64_const(f64::NEG_INFINITY); c.return_(); c.end();
    // x == +inf -> +inf
    c.local_get(x); c.f64_const(f64::INFINITY); c.op(0x61);
    c.if_(); c.f64_const(f64::INFINITY); c.return_(); c.end();
    // x == 1 -> 0
    c.local_get(x); c.f64_const(1.0); c.op(0x61);
    c.if_(); c.f64_const(0.0); c.return_(); c.end();

    c.local_get(x); c.op(0xbd); c.local_set(bits);
    c.local_get(bits); c.i64_const(52); c.op(0x88); c.i64_const(0x7ff); c.op(0x83); c.local_set(e);
    c.i32_const(0); c.local_set(k);
    // subnormal scaling
    c.local_get(e); c.op(0x50);
    c.if_();
    c.local_get(x); c.f64_const(18014398509481984.0); c.op(0xa2); // 2^54
    c.op(0xbd); c.local_set(bits);
    c.local_get(bits); c.i64_const(52); c.op(0x88); c.i64_const(0x7ff); c.op(0x83); c.local_set(e);
    c.i32_const(-54); c.local_set(k);
    c.end();
    // k += (e as i32) - 1023
    c.local_get(k); c.local_get(e); c.op(0xa7); c.i32_const(1023); c.op(0x6b); c.op(0x6a); c.local_set(k);
    // mf = f64 in [1, 2)
    c.local_get(bits); c.i64_const(0x000f_ffff_ffff_ffffu64 as i64); c.op(0x83);
    c.i64_const(0x3ff0_0000_0000_0000u64 as i64); c.op(0x84);
    c.op(0xbf); c.local_set(mf);
    // Normalize into [sqrt(0.5), sqrt(2)]
    c.local_get(mf); c.f64_const(std::f64::consts::SQRT_2); c.op(0x64);
    c.if_();
    c.local_get(mf); c.f64_const(0.5); c.op(0xa2); c.local_set(mf);
    c.local_get(k); c.i32_const(1); c.op(0x6a); c.local_set(k);
    c.end();
    // t = (m - 1) / (m + 1), ln(m) = 2 * t * sum_{j=0..9} t^{2j} / (2j + 1)
    c.local_get(mf); c.f64_const(1.0); c.op(0xa1);
    c.local_get(mf); c.f64_const(1.0); c.op(0xa0);
    c.op(0xa3); c.local_set(t);
    c.local_get(t); c.local_get(t); c.op(0xa2); c.local_set(t2);
    c.f64_const(1.0 / 19.0); c.local_set(s);
    for denom in [17.0f64, 15.0, 13.0, 11.0, 9.0, 7.0, 5.0, 3.0, 1.0] {
        c.local_get(s); c.local_get(t2); c.op(0xa2);
        c.f64_const(1.0 / denom); c.op(0xa0);
        c.local_set(s);
    }
    c.local_get(s); c.local_get(t); c.op(0xa2); c.f64_const(2.0); c.op(0xa2);
    c.local_get(k); c.op(0xb7); c.f64_const(6.93147180369123816490e-01); c.op(0xa2); c.op(0xa0);
    c.local_get(k); c.op(0xb7); c.f64_const(1.90821492927058770002e-10); c.op(0xa2); c.op(0xa0);
    m.add_func(vec![Vt::F64], vec![Vt::F64], c)
}

/// exp_f64(x: f64) -> f64 (Cody-Waite reduction + degree-13 Taylor polynomial).
fn gen_exp_f64(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let x = 0u32;
    let k = c.local(Vt::I32);
    let kf = c.local(Vt::F64);
    let r = c.local(Vt::F64);
    let p = c.local(Vt::F64);
    let k1 = c.local(Vt::I32);

    c.local_get(x); c.local_get(x); c.op(0x62);
    c.if_(); c.f64_const(f64::NAN); c.return_(); c.end();
    c.local_get(x); c.f64_const(709.782712893384); c.op(0x64);
    c.if_(); c.f64_const(f64::INFINITY); c.return_(); c.end();
    c.local_get(x); c.f64_const(-745.1332191019412); c.op(0x63);
    c.if_(); c.f64_const(0.0); c.return_(); c.end();

    // k = trunc(x / ln2 +/- 0.5)
    c.local_get(x); c.f64_const(std::f64::consts::LOG2_E); c.op(0xa2); c.local_set(r);
    c.local_get(x); c.f64_const(0.0); c.op(0x66);
    c.if_(); c.local_get(r); c.f64_const(0.5); c.op(0xa0); c.local_set(r);
    c.else_(); c.local_get(r); c.f64_const(0.5); c.op(0xa1); c.local_set(r); c.end();
    c.local_get(r);
    c.op(0x9d); c.local_tee(kf); c.op(0xaa); c.local_set(k);

    // r = (x - k*LN2_HI) - k*LN2_LO
    c.local_get(x);
    c.local_get(kf); c.f64_const(6.93147180369123816490e-01); c.op(0xa2); c.op(0xa1);
    c.local_get(kf); c.f64_const(1.90821492927058770002e-10); c.op(0xa2); c.op(0xa1);
    c.local_set(r);

    // Horner degree 13
    c.f64_const(1.0); c.local_set(p);
    for d in [13.0f64, 12.0, 11.0, 10.0, 9.0, 8.0, 7.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0] {
        c.local_get(p); c.local_get(r); c.op(0xa2); c.f64_const(d); c.op(0xa3);
        c.f64_const(1.0); c.op(0xa0);
        c.local_set(p);
    }
    // Scale by 2^k safely (split near overflow/subnormal boundaries)
    c.local_get(k); c.i32_const(1023); c.op(0x4a);
    c.if_();
    c.local_get(k); c.i32_const(512); c.op(0x6b); c.local_set(k1);
    c.local_get(p);
    c.local_get(k1); c.i32_const(1023); c.op(0x6a); c.op(0xad); c.i64_const(52); c.op(0x86); c.op(0xbf); c.op(0xa2);
    c.f64_const(f64::from_bits((512u64 + 1023) << 52)); c.op(0xa2);
    c.return_();
    c.end();
    c.local_get(k); c.i32_const(-1022); c.op(0x48);
    c.if_();
    c.local_get(k); c.i32_const(512); c.op(0x6a); c.local_set(k1);
    c.local_get(p);
    c.local_get(k1); c.i32_const(1023); c.op(0x6a); c.op(0xad); c.i64_const(52); c.op(0x86); c.op(0xbf); c.op(0xa2);
    c.f64_const(f64::from_bits(((-512i64 + 1023) as u64) << 52)); c.op(0xa2);
    c.return_();
    c.end();
    c.local_get(p);
    c.local_get(k); c.i32_const(1023); c.op(0x6a); c.op(0xad); c.i64_const(52); c.op(0x86); c.op(0xbf); c.op(0xa2);
    m.add_func(vec![Vt::F64], vec![Vt::F64], c)
}

/// pow_f64(a: f64, b: f64) -> f64 (IEEE-754 edge cases + exp(b * ln(|a|))).
fn gen_pow_f64(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (a, b) = (0u32, 1u32);
    let aa = c.local(Vt::F64);
    let neg = c.local(Vt::I32);
    let odd = c.local(Vt::I32);
    let res = c.local(Vt::F64);

    // b == 0 -> 1.0
    c.local_get(b); c.f64_const(0.0); c.op(0x61);
    c.if_(); c.f64_const(1.0); c.return_(); c.end();
    // a == 1.0 -> 1.0
    c.local_get(a); c.f64_const(1.0); c.op(0x61);
    c.if_(); c.f64_const(1.0); c.return_(); c.end();
    // NaN
    c.local_get(a); c.local_get(a); c.op(0x62);
    c.local_get(b); c.local_get(b); c.op(0x62);
    c.op(0x72);
    c.if_(); c.f64_const(f64::NAN); c.return_(); c.end();
    // odd = (b == trunc(b)) && (b - 2.0 * trunc(b * 0.5) != 0.0)
    c.local_get(b); c.local_get(b); c.op(0x9d); c.op(0x61);
    c.local_get(b); c.local_get(b); c.f64_const(0.5); c.op(0xa2); c.op(0x9d); c.f64_const(2.0); c.op(0xa2); c.op(0xa1); c.f64_const(0.0); c.op(0x62);
    c.op(0x71);
    c.local_set(odd);
    // neg = signbit(a)
    c.local_get(a); c.op(0xbd); c.i64_const(63); c.op(0x88); c.op(0xa7); c.local_set(neg);
    c.local_get(a); c.op(0x99); c.local_set(aa);

    // b == +inf / -inf
    c.local_get(b); c.op(0x99); c.f64_const(f64::INFINITY); c.op(0x61);
    c.if_();
    c.local_get(aa); c.f64_const(1.0); c.op(0x61);
    c.if_(); c.f64_const(1.0); c.return_(); c.end();
    c.local_get(aa); c.f64_const(1.0); c.op(0x64);
    c.local_get(b); c.f64_const(0.0); c.op(0x64);
    c.op(0x46);
    c.if_(); c.f64_const(f64::INFINITY); c.return_(); c.else_(); c.f64_const(0.0); c.return_(); c.end();
    c.end();

    // a == 0.0
    c.local_get(aa); c.f64_const(0.0); c.op(0x61);
    c.if_();
    c.local_get(b); c.f64_const(0.0); c.op(0x63);
    c.if_();
    c.local_get(neg); c.local_get(odd); c.op(0x71);
    c.if_(); c.f64_const(f64::NEG_INFINITY); c.return_(); c.else_(); c.f64_const(f64::INFINITY); c.return_(); c.end();
    c.end();
    c.local_get(neg); c.local_get(odd); c.op(0x71);
    c.if_(); c.f64_const(-0.0); c.return_(); c.else_(); c.f64_const(0.0); c.return_(); c.end();
    c.end();

    // a == +-inf
    c.local_get(aa); c.f64_const(f64::INFINITY); c.op(0x61);
    c.if_();
    c.local_get(b); c.f64_const(0.0); c.op(0x64);
    c.if_(); c.f64_const(f64::INFINITY); c.local_set(res); c.else_(); c.f64_const(0.0); c.local_set(res); c.end();
    c.local_get(neg); c.local_get(odd); c.op(0x71);
    c.if_(); c.local_get(res); c.op(0x9a); c.return_(); c.else_(); c.local_get(res); c.return_(); c.end();
    c.end();

    // a < 0: require integer b
    c.local_get(a); c.f64_const(0.0); c.op(0x63);
    c.if_();
    c.local_get(b); c.local_get(b); c.op(0x9d); c.op(0x62);
    c.if_(); c.f64_const(f64::NAN); c.return_(); c.end();
    c.end();

    // Fast exact sqrt for positive b == 0.5
    c.local_get(b); c.f64_const(0.5); c.op(0x61);
    c.if_(); c.local_get(aa); c.op(0x9f); c.return_(); c.end();

    // Exact integer-exponent f64 path (matches powi for |b| <= 1e6, avoiding exp/ln 1-ULP drift).
    c.local_get(b); c.local_get(b); c.op(0x9d); c.op(0x61);
    c.local_get(b); c.op(0x99); c.f64_const(1_000_000.0); c.op(0x65); c.op(0x71);
    c.if_();
    let ei = c.local(Vt::I32);
    let eneg = c.local(Vt::I32);
    let base_f = c.local(Vt::F64);
    c.local_get(b); c.op(0xaa); c.local_set(ei);
    c.i32_const(0); c.local_set(eneg);
    c.local_get(ei); c.i32_const(0); c.op(0x48);
    c.if_(); c.i32_const(1); c.local_set(eneg); c.i32_const(0); c.local_get(ei); c.op(0x6b); c.local_set(ei); c.end();
    c.local_get(a); c.local_set(base_f);
    c.f64_const(1.0); c.local_set(res);
    let ipo = c.block();
    let ipl = c.loop_();
    c.local_get(ei); c.op(0x45); c.br_if(ipo);
    c.local_get(ei); c.i32_const(1); c.op(0x71);
    c.if_(); c.local_get(res); c.local_get(base_f); c.op(0xa2); c.local_set(res); c.end();
    c.local_get(base_f); c.local_get(base_f); c.op(0xa2); c.local_set(base_f);
    c.local_get(ei); c.i32_const(1); c.op(0x76); c.local_set(ei);
    c.br(ipl);
    c.end();
    c.end();
    c.local_get(eneg);
    c.if_(); c.f64_const(1.0); c.local_get(res); c.op(0xa3); c.return_(); c.end();
    c.local_get(res); c.return_();
    c.end();

    // General: exp(b * ln(|a|)), negated when a < 0 && odd(b)
    c.local_get(b);
    c.local_get(aa); c.call(ids.ln_f64);
    c.op(0xa2);
    c.call(ids.exp_f64);
    c.local_set(res);
    c.local_get(a); c.f64_const(0.0); c.op(0x63);
    c.local_get(odd); c.op(0x71);
    c.if_(); c.local_get(res); c.op(0x9a); c.return_(); c.end();
    c.local_get(res);
    m.add_func(vec![Vt::F64, Vt::F64], vec![Vt::F64], c)
}

/// sha256_raw(ptr: i32, len: i32, out: i32) -> () (FIPS 180-4, zero heap alloc).
fn gen_sha256_raw(m: &mut ModuleBuilder, d: &DataLayout) -> u32 {
    let mut c = Code::new(3);
    let (ptr, len, out) = (0u32, 1u32, 2u32);
    let hbase = d.crypto_buf_abs as i32 + 32;
    let blk = d.crypto_buf_abs as i32 + 192;
    let wbase = d.crypto_buf_abs as i32 + 256;
    let kbase = d.k256_abs as i32;

    let pos = c.local(Vt::I32);
    let rem = c.local(Vt::I32);
    let need_extra = c.local(Vt::I32);
    let done_pad = c.local(Vt::I32);
    let bitlen = c.local(Vt::I64);
    let i = c.local(Vt::I32);
    let va = c.local(Vt::I32);
    let vb = c.local(Vt::I32);
    let vc = c.local(Vt::I32);
    let vd = c.local(Vt::I32);
    let ve = c.local(Vt::I32);
    let vf = c.local(Vt::I32);
    let vg = c.local(Vt::I32);
    let vh = c.local(Vt::I32);
    let s0 = c.local(Vt::I32);
    let s1 = c.local(Vt::I32);
    let t1 = c.local(Vt::I32);
    let t2 = c.local(Vt::I32);
    let wi = c.local(Vt::I32);
    let wp = c.local(Vt::I32);

    // Init H[0..8]
    const H0: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    for (idx_h, hv) in H0.iter().enumerate() {
        c.i32_const(hbase + (idx_h as i32) * 4);
        c.i32_const(*hv as i32);
        c.i32_store(0);
    }

    c.local_get(len); c.op(0xad); c.i64_const(3); c.op(0x86); c.local_set(bitlen);
    c.i32_const(0); c.local_set(pos);
    c.i32_const(0); c.local_set(need_extra);
    c.i32_const(0); c.local_set(done_pad);

    let all_done = c.block();
    let blk_lp = c.loop_();
    // Fill 64-byte block at blk
    c.local_get(len); c.local_get(pos); c.op(0x6b); c.local_set(rem);
    c.local_get(done_pad); c.if_(); c.br(all_done); c.end();

    c.local_get(rem); c.i32_const(64); c.op(0x4f);
    c.if_();
    c.i32_const(blk); c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_const(64); c.memory_copy();
    c.local_get(pos); c.i32_const(64); c.op(0x6a); c.local_set(pos);
    c.else_();
    c.i32_const(blk); c.i32_const(0); c.i32_const(64); c.memory_fill();
    c.local_get(need_extra); c.op(0x45);
    c.if_();
    c.local_get(rem); c.i32_const(0); c.op(0x4a);
    c.if_();
    c.i32_const(blk); c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.local_get(rem); c.memory_copy();
    c.end();
    c.i32_const(blk); c.local_get(rem); c.op(0x6a); c.i32_const(0x80); c.i32_store8(0);
    c.local_get(len); c.local_set(pos);
    c.local_get(rem); c.i32_const(56); c.op(0x49);
    c.if_();
    for bi in 0..8 {
        c.i32_const(blk + 56 + bi);
        c.local_get(bitlen); c.i64_const(((7 - bi) * 8) as i64); c.op(0x88); c.op(0xa7);
        c.i32_store8(0);
    }
    c.i32_const(1); c.local_set(done_pad);
    c.else_();
    c.i32_const(1); c.local_set(need_extra);
    c.end();
    c.else_();
    for bi in 0..8 {
        c.i32_const(blk + 56 + bi);
        c.local_get(bitlen); c.i64_const(((7 - bi) * 8) as i64); c.op(0x88); c.op(0xa7);
        c.i32_store8(0);
    }
    c.i32_const(1); c.local_set(done_pad);
    c.end();
    c.end();

    // Load W[0..16] big-endian
    c.i32_const(0); c.local_set(i);
    let w1_out = c.block();
    let w1_lp = c.loop_();
    c.local_get(i); c.i32_const(16); c.op(0x4f); c.br_if(w1_out);
    c.i32_const(blk); c.local_get(i); c.i32_const(2); c.op(0x74); c.op(0x6a); c.local_set(wp);
    c.i32_const(wbase); c.local_get(i); c.i32_const(2); c.op(0x74); c.op(0x6a);
    c.local_get(wp); c.i32_load8_u(0); c.i32_const(24); c.op(0x74);
    c.local_get(wp); c.i32_load8_u(1); c.i32_const(16); c.op(0x74); c.op(0x72);
    c.local_get(wp); c.i32_load8_u(2); c.i32_const(8); c.op(0x74); c.op(0x72);
    c.local_get(wp); c.i32_load8_u(3); c.op(0x72);
    c.i32_store(0);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(w1_lp);
    c.end();
    c.end();

    // Expand W[16..64]
    c.i32_const(16); c.local_set(i);
    let w2_out = c.block();
    let w2_lp = c.loop_();
    c.local_get(i); c.i32_const(64); c.op(0x4f); c.br_if(w2_out);
    c.i32_const(wbase); c.local_get(i); c.i32_const(2); c.op(0x74); c.op(0x6a); c.local_set(wp);
    // s0 = rotr(w[i-15], 7) ^ rotr(w[i-15], 18) ^ (w[i-15] >> 3)
    c.i32_const(wbase); c.local_get(i); c.i32_const(15); c.op(0x6b); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_load(0); c.local_set(wi);
    c.local_get(wi); c.i32_const(7); c.op(0x78);
    c.local_get(wi); c.i32_const(18); c.op(0x78); c.op(0x73);
    c.local_get(wi); c.i32_const(3); c.op(0x76); c.op(0x73);
    c.local_set(s0);
    // s1 = rotr(w[i-2], 17) ^ rotr(w[i-2], 19) ^ (w[i-2] >> 10)
    c.i32_const(wbase); c.local_get(i); c.i32_const(2); c.op(0x6b); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_load(0); c.local_set(wi);
    c.local_get(wi); c.i32_const(17); c.op(0x78);
    c.local_get(wi); c.i32_const(19); c.op(0x78); c.op(0x73);
    c.local_get(wi); c.i32_const(10); c.op(0x76); c.op(0x73);
    c.local_set(s1);
    c.local_get(wp);
    c.i32_const(wbase); c.local_get(i); c.i32_const(16); c.op(0x6b); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_load(0);
    c.local_get(s0); c.op(0x6a);
    c.i32_const(wbase); c.local_get(i); c.i32_const(7); c.op(0x6b); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_load(0);
    c.op(0x6a);
    c.local_get(s1); c.op(0x6a);
    c.i32_store(0);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(w2_lp);
    c.end();
    c.end();

    // Load working state
    for (loc, off) in [(va,0),(vb,4),(vc,8),(vd,12),(ve,16),(vf,20),(vg,24),(vh,28)] {
        c.i32_const(hbase + off); c.i32_load(0); c.local_set(loc);
    }

    // 64 compression rounds
    c.i32_const(0); c.local_set(i);
    let r_out = c.block();
    let r_lp = c.loop_();
    c.local_get(i); c.i32_const(64); c.op(0x4f); c.br_if(r_out);
    // s1 = rotr(e,6) ^ rotr(e,11) ^ rotr(e,25)
    c.local_get(ve); c.i32_const(6); c.op(0x78);
    c.local_get(ve); c.i32_const(11); c.op(0x78); c.op(0x73);
    c.local_get(ve); c.i32_const(25); c.op(0x78); c.op(0x73);
    c.local_set(s1);
    // ch = (e & f) ^ ((~e) & g)
    c.local_get(ve); c.local_get(vf); c.op(0x71);
    c.local_get(ve); c.i32_const(-1); c.op(0x73); c.local_get(vg); c.op(0x71);
    c.op(0x73);
    // temp1 = h + s1 + ch + K[i] + W[i]
    c.local_get(vh); c.op(0x6a); c.local_get(s1); c.op(0x6a);
    c.i32_const(kbase); c.local_get(i); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_load(0); c.op(0x6a);
    c.i32_const(wbase); c.local_get(i); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_load(0); c.op(0x6a);
    c.local_set(t1);
    // s0 = rotr(a,2) ^ rotr(a,13) ^ rotr(a,22)
    c.local_get(va); c.i32_const(2); c.op(0x78);
    c.local_get(va); c.i32_const(13); c.op(0x78); c.op(0x73);
    c.local_get(va); c.i32_const(22); c.op(0x78); c.op(0x73);
    c.local_set(s0);
    // maj = (a & b) ^ (a & c) ^ (b & c)
    c.local_get(va); c.local_get(vb); c.op(0x71);
    c.local_get(va); c.local_get(vc); c.op(0x71); c.op(0x73);
    c.local_get(vb); c.local_get(vc); c.op(0x71); c.op(0x73);
    c.local_get(s0); c.op(0x6a);
    c.local_set(t2);
    c.local_get(vg); c.local_set(vh);
    c.local_get(vf); c.local_set(vg);
    c.local_get(ve); c.local_set(vf);
    c.local_get(vd); c.local_get(t1); c.op(0x6a); c.local_set(ve);
    c.local_get(vc); c.local_set(vd);
    c.local_get(vb); c.local_set(vc);
    c.local_get(va); c.local_set(vb);
    c.local_get(t1); c.local_get(t2); c.op(0x6a); c.local_set(va);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(r_lp);
    c.end();
    c.end();

    for (loc, off) in [(va,0),(vb,4),(vc,8),(vd,12),(ve,16),(vf,20),(vg,24),(vh,28)] {
        c.i32_const(hbase + off);
        c.i32_const(hbase + off); c.i32_load(0); c.local_get(loc); c.op(0x6a);
        c.i32_store(0);
    }
    c.br(blk_lp);
    c.end();
    c.end();

    // Write 32-byte big-endian digest to out
    for idx_h in 0..8i32 {
        c.i32_const(hbase + idx_h * 4); c.i32_load(0); c.local_set(wi);
        for bi in 0..4i32 {
            c.local_get(out); c.i32_const(idx_h * 4 + bi); c.op(0x6a);
            c.local_get(wi); c.i32_const((3 - bi) * 8); c.op(0x76);
            c.i32_store8(0);
        }
    }
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32], vec![], c)
}

/// sha256_hex(s: i64) -> i64 (64-char lowercase hex SHA-256 string).
fn gen_sha256_hex(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let s = 0u32;
    let out = d.crypto_buf_abs as i32;
    let dst = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let nib = c.local(Vt::I32);
    c.local_get(s); c.op(0xa7);
    c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7);
    c.i32_const(out);
    c.call(ids.sha256_raw);
    c.i32_const(64); c.call(ids.alloc); c.local_set(dst);
    c.i32_const(0); c.local_set(i);
    let done = c.block();
    let lp = c.loop_();
    c.local_get(i); c.i32_const(32); c.op(0x4f); c.br_if(done);
    c.i32_const(out); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    for (shift, off) in [(4i32, 0i32), (0i32, 1i32)] {
        c.local_get(b); c.i32_const(shift); c.op(0x76); c.i32_const(15); c.op(0x71); c.local_set(nib);
        c.local_get(dst); c.local_get(i); c.i32_const(1); c.op(0x74); c.op(0x6a); c.i32_const(off); c.op(0x6a);
        c.local_get(nib); c.i32_const(10); c.op(0x49);
        c.if_(); c.local_get(nib); c.i32_const(b'0' as i32); c.op(0x6a); c.local_set(nib);
        c.else_(); c.local_get(nib); c.i32_const(b'a' as i32 - 10); c.op(0x6a); c.local_set(nib); c.end();
        c.local_get(nib);
        c.i32_store8(0);
    }
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(dst); c.op(0xad); c.i64_const(64i64 << 32); c.op(0x84);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

/// hmac_sha256(key: i64, msg: i64) -> i64 (RFC 2104, 64-byte block).
fn gen_hmac_sha256(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (key, msg) = (0u32, 1u32);
    let ipad = d.crypto_buf_abs as i32 + 64;
    let opad = d.crypto_buf_abs as i32 + 128;
    let inner = d.crypto_buf_abs as i32 + 512;
    let kptr = c.local(Vt::I32);
    let klen = c.local(Vt::I32);
    let mptr = c.local(Vt::I32);
    let mlen = c.local(Vt::I32);
    let saved = c.local(Vt::I32);
    let tmpbuf = c.local(Vt::I32);
    let i = c.local(Vt::I32);

    c.local_get(key); c.op(0xa7); c.local_set(kptr);
    c.local_get(key); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(klen);
    c.local_get(msg); c.op(0xa7); c.local_set(mptr);
    c.local_get(msg); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(mlen);

    c.i32_const(ipad); c.i32_const(0); c.i32_const(64); c.memory_fill();
    c.local_get(klen); c.i32_const(64); c.op(0x4a);
    c.if_();
    c.local_get(kptr); c.local_get(klen); c.i32_const(ipad); c.call(ids.sha256_raw);
    c.else_();
    c.local_get(klen);
    c.if_();
    c.i32_const(ipad); c.local_get(kptr); c.local_get(klen); c.memory_copy();
    c.end();
    c.end();

    // Build ipad ^ 0x36 and opad ^ 0x5c
    c.i32_const(0); c.local_set(i);
    let p_out = c.block();
    let p_lp = c.loop_();
    c.local_get(i); c.i32_const(64); c.op(0x4f); c.br_if(p_out);
    c.i32_const(opad); c.local_get(i); c.op(0x6a);
    c.i32_const(ipad); c.local_get(i); c.op(0x6a); c.i32_load8_u(0);
    c.i32_const(0x5c); c.op(0x73); c.i32_store8(0);
    c.i32_const(ipad); c.local_get(i); c.op(0x6a);
    c.i32_const(ipad); c.local_get(i); c.op(0x6a); c.i32_load8_u(0);
    c.i32_const(0x36); c.op(0x73); c.i32_store8(0);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(p_lp);
    c.end();
    c.end();

    // inner = sha256(ipad || msg) using reclaimed temp heap slice
    c.global_get(G_HEAP); c.local_set(saved);
    c.i32_const(64); c.local_get(mlen); c.op(0x6a); c.call(ids.alloc); c.local_set(tmpbuf);
    c.local_get(tmpbuf); c.i32_const(ipad); c.i32_const(64); c.memory_copy();
    c.local_get(mlen);
    c.if_();
    c.local_get(tmpbuf); c.i32_const(64); c.op(0x6a); c.local_get(mptr); c.local_get(mlen); c.memory_copy();
    c.end();
    c.local_get(tmpbuf); c.i32_const(64); c.local_get(mlen); c.op(0x6a); c.i32_const(inner); c.call(ids.sha256_raw);
    c.local_get(saved); c.global_set(G_HEAP);

    // outer = sha256(opad || inner) -> hex string
    c.global_get(G_HEAP); c.local_set(saved);
    c.i32_const(96); c.call(ids.alloc); c.local_set(tmpbuf);
    c.local_get(tmpbuf); c.i32_const(opad); c.i32_const(64); c.memory_copy();
    c.local_get(tmpbuf); c.i32_const(64); c.op(0x6a); c.i32_const(inner); c.i32_const(32); c.memory_copy();
    c.local_get(tmpbuf); c.i32_const(96); c.i32_const(inner); c.call(ids.sha256_raw);
    c.local_get(saved); c.global_set(G_HEAP);
    // Format inner (32 bytes) to fresh 64-byte hex string
    c.i32_const(64); c.call(ids.alloc); c.local_set(tmpbuf);
    c.i32_const(0); c.local_set(i);
    let h_out = c.block();
    let h_lp = c.loop_();
    c.local_get(i); c.i32_const(32); c.op(0x4f); c.br_if(h_out);
    c.i32_const(inner); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.local_set(klen);
    for (shift, off) in [(4i32, 0i32), (0i32, 1i32)] {
        c.local_get(klen); c.i32_const(shift); c.op(0x76); c.i32_const(15); c.op(0x71); c.local_set(mlen);
        c.local_get(tmpbuf); c.local_get(i); c.i32_const(1); c.op(0x74); c.op(0x6a); c.i32_const(off); c.op(0x6a);
        c.local_get(mlen); c.i32_const(10); c.op(0x49);
        c.if_(); c.local_get(mlen); c.i32_const(b'0' as i32); c.op(0x6a); c.local_set(mlen);
        c.else_(); c.local_get(mlen); c.i32_const(b'a' as i32 - 10); c.op(0x6a); c.local_set(mlen); c.end();
        c.local_get(mlen); c.i32_store8(0);
    }
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(h_lp);
    c.end();
    c.end();
    c.local_get(tmpbuf); c.op(0xad); c.i64_const(64i64 << 32); c.op(0x84);
    m.add_func(vec![Vt::I64, Vt::I64], vec![Vt::I64], c)
}

/// crc32(s: i64) -> i64 (IEEE 802.3 polynomial 0xEDB88320).
fn gen_crc32(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let s = 0u32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let j = c.local(Vt::I32);
    let crc = c.local(Vt::I32);
    c.local_get(s); c.op(0xa7); c.local_set(ptr);
    c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(len);
    c.i32_const(-1); c.local_set(crc);
    c.i32_const(0); c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i); c.local_get(len); c.op(0x4f); c.br_if(out);
    c.local_get(crc);
    c.local_get(ptr); c.local_get(i); c.op(0x6a); c.i32_load8_u(0);
    c.op(0x73); c.local_set(crc);
    c.i32_const(0); c.local_set(j);
    let bo = c.block();
    let bl = c.loop_();
    c.local_get(j); c.i32_const(8); c.op(0x4f); c.br_if(bo);
    c.local_get(crc); c.i32_const(1); c.op(0x76);
    c.i32_const(0xedb88320u32 as i32);
    c.i32_const(0); c.local_get(crc); c.i32_const(1); c.op(0x71); c.op(0x6b);
    c.op(0x71); c.op(0x73); c.local_set(crc);
    c.local_get(j); c.i32_const(1); c.op(0x6a); c.local_set(j);
    c.br(bl);
    c.end();
    c.end();
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(crc); c.i32_const(-1); c.op(0x73); c.op(0xad);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

/// adler32(s: i64) -> i64 (RFC 1950).
fn gen_adler32(m: &mut ModuleBuilder) -> u32 {
    let mut c = Code::new(1);
    let s = 0u32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let s1 = c.local(Vt::I32);
    let s2 = c.local(Vt::I32);
    c.local_get(s); c.op(0xa7); c.local_set(ptr);
    c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(len);
    c.i32_const(1); c.local_set(s1);
    c.i32_const(0); c.local_set(s2);
    c.i32_const(0); c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i); c.local_get(len); c.op(0x4f); c.br_if(out);
    c.local_get(s1); c.local_get(ptr); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.op(0x6a);
    c.i32_const(65521); c.op(0x70); c.local_set(s1);
    c.local_get(s2); c.local_get(s1); c.op(0x6a);
    c.i32_const(65521); c.op(0x70); c.local_set(s2);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(s2); c.i32_const(16); c.op(0x74); c.local_get(s1); c.op(0x72); c.op(0xad);
    m.add_func(vec![Vt::I64], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// JSON parser & serializer (RFC 8259, depth limit 500)
// json_state_abs layout:
//   +0: ptr (i32), +4: len (i32), +8: pos (i32), +12: depth (i32), +16: err (i32)
//   err: 0 = ok, 1 = invalid JSON, 2 = maximum nesting depth exceeded
// ---------------------------------------------------------------------------

fn gen_json_skip_ws(m: &mut ModuleBuilder, d: &DataLayout) -> u32 {
    let mut c = Code::new(0);
    let st = d.json_state_abs as i32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    c.i32_const(st); c.i32_load(0); c.local_set(ptr);
    c.i32_const(st); c.i32_load(4); c.local_set(len);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(pos); c.local_get(len); c.op(0x4f); c.br_if(out);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(0x20); c.op(0x46);
    c.local_get(b); c.i32_const(0x09); c.op(0x46); c.op(0x72);
    c.local_get(b); c.i32_const(0x0a); c.op(0x46); c.op(0x72);
    c.local_get(b); c.i32_const(0x0d); c.op(0x46); c.op(0x72);
    c.op(0x45); c.br_if(out);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.br(lp);
    c.end();
    c.end();
    c.i32_const(st); c.local_get(pos); c.i32_store(8);
    m.add_func(vec![], vec![], c)
}

/// json_hex4() -> i32 (0..=0xffff, or -1 on error). Advances pos by 4.
fn gen_json_hex4(m: &mut ModuleBuilder, d: &DataLayout) -> u32 {
    let mut c = Code::new(0);
    let st = d.json_state_abs as i32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let acc = c.local(Vt::I32);
    c.i32_const(st); c.i32_load(0); c.local_set(ptr);
    c.i32_const(st); c.i32_load(4); c.local_set(len);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.i32_const(4); c.op(0x6a); c.local_get(len); c.op(0x4b);
    c.if_(); c.i32_const(-1); c.return_(); c.end();
    c.i32_const(0); c.local_set(acc);
    c.i32_const(0); c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i); c.i32_const(4); c.op(0x4f); c.br_if(out);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'0' as i32); c.op(0x4f);
    c.local_get(b); c.i32_const(b'9' as i32); c.op(0x4d); c.op(0x71);
    c.if_();
    c.local_get(b); c.i32_const(b'0' as i32); c.op(0x6b); c.local_set(b);
    c.else_();
    c.local_get(b); c.i32_const(b'a' as i32); c.op(0x4f);
    c.local_get(b); c.i32_const(b'f' as i32); c.op(0x4d); c.op(0x71);
    c.if_();
    c.local_get(b); c.i32_const(b'a' as i32 - 10); c.op(0x6b); c.local_set(b);
    c.else_();
    c.local_get(b); c.i32_const(b'A' as i32); c.op(0x4f);
    c.local_get(b); c.i32_const(b'F' as i32); c.op(0x4d); c.op(0x71);
    c.if_();
    c.local_get(b); c.i32_const(b'A' as i32 - 10); c.op(0x6b); c.local_set(b);
    c.else_();
    c.i32_const(-1); c.return_();
    c.end();
    c.end();
    c.end();
    c.local_get(acc); c.i32_const(4); c.op(0x74); c.local_get(b); c.op(0x72); c.local_set(acc);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.i32_const(st); c.local_get(pos); c.i32_const(4); c.op(0x6a); c.i32_store(8);
    c.local_get(acc);
    m.add_func(vec![], vec![Vt::I32], c)
}

/// json_parse_str() -> i64 packed string (sets json_state.err=1 on failure).
fn gen_json_parse_str(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(0);
    let st = d.json_state_abs as i32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let hdr = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let cp = c.local(Vt::I32);
    let lo = c.local(Vt::I32);

    c.i32_const(st); c.i32_load(0); c.local_set(ptr);
    c.i32_const(st); c.i32_load(4); c.local_set(len);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    // Expect opening '"'
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.i32_const(b'"' as i32); c.op(0x47);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);

    c.i32_const(16); c.call(ids.alloc); c.local_set(hdr);
    c.local_get(hdr); c.i32_const(0); c.i32_store(0);
    c.local_get(hdr); c.i32_const(0); c.i32_store(4);
    c.local_get(hdr); c.i32_const(0); c.i32_store(8);

    let out = c.block();
    let lp = c.loop_();
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'"' as i32); c.op(0x46);
    c.if_();
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.br(out);
    c.end();
    // Unescaped control char < 0x20 is illegal in RFC 8259
    c.local_get(b); c.i32_const(0x20); c.op(0x49);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();

    c.local_get(b); c.i32_const(b'\\' as i32); c.op(0x46);
    c.if_();
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_tee(pos);
    c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    let esc_done = c.block();
    for (ch, mapped) in [
        (b'"', b'"'), (b'\\', b'\\'), (b'/', b'/'),
        (b'b', 0x08), (b'f', 0x0c), (b'n', b'\n'), (b'r', b'\r'), (b't', b'\t'),
    ] {
        c.local_get(b); c.i32_const(ch as i32); c.op(0x46);
        c.if_();
        c.local_get(hdr); c.i32_const(mapped as i32); c.call(ids.buf_push_byte);
        c.br(esc_done);
        c.end();
    }
    c.local_get(b); c.i32_const(b'u' as i32); c.op(0x46);
    c.if_();
    c.i32_const(st); c.local_get(pos); c.i32_store(8);
    c.call(ids.json_hex4); c.local_set(cp);
    c.local_get(cp); c.i32_const(0); c.op(0x48);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    // Surrogate pair handling
    c.local_get(cp); c.i32_const(0xd800); c.op(0x4f);
    c.local_get(cp); c.i32_const(0xdbff); c.op(0x4d); c.op(0x71);
    c.if_();
    c.local_get(pos); c.i32_const(2); c.op(0x6a); c.local_get(len); c.op(0x4b);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.i32_const(b'\\' as i32); c.op(0x47);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(1); c.i32_const(b'u' as i32); c.op(0x47);
    c.op(0x72);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.i32_const(st); c.local_get(pos); c.i32_const(2); c.op(0x6a); c.i32_store(8);
    c.call(ids.json_hex4); c.local_set(lo);
    c.local_get(lo); c.i32_const(0xdc00); c.op(0x48);
    c.local_get(lo); c.i32_const(0xdfff); c.op(0x4a); c.op(0x72);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.i32_const(0x10000);
    c.local_get(cp); c.i32_const(0xd800); c.op(0x6b); c.i32_const(10); c.op(0x74); c.op(0x6a);
    c.local_get(lo); c.i32_const(0xdc00); c.op(0x6b); c.op(0x6a);
    c.local_set(cp);
    c.else_();
    c.local_get(cp); c.i32_const(0xdc00); c.op(0x4f);
    c.local_get(cp); c.i32_const(0xdfff); c.op(0x4d); c.op(0x71);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_(); c.end();
    c.end();
    c.local_get(hdr); c.local_get(cp); c.call(ids.buf_push_utf8);
    c.br(esc_done);
    c.end();
    // Unknown escape
    c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i64_const(0); c.return_();
    c.end(); // esc_done
    c.else_();
    c.local_get(hdr); c.local_get(b); c.call(ids.buf_push_byte);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.end();
    c.br(lp);
    c.end();
    c.end();
    c.i32_const(st); c.local_get(pos); c.i32_store(8);
    c.local_get(hdr); c.i32_load(8); c.op(0xad);
    c.local_get(hdr); c.i32_load(0); c.op(0xad);
    c.i64_const(32); c.op(0x86); c.op(0x84);
    m.add_func(vec![], vec![Vt::I64], c)
}

/// json_parse_num(out_slot: i32) -> () (strict RFC 8259 number parsing).
fn gen_json_parse_num(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let out = 0u32;
    let st = d.json_state_abs as i32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let start = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let has_frac_exp = c.local(Vt::I32);
    let s = c.local(Vt::I64);
    let iv = c.local(Vt::I64);
    let fv = c.local(Vt::F64);
    let digits = c.local(Vt::I32);

    c.i32_const(st); c.i32_load(0); c.local_set(ptr);
    c.i32_const(st); c.i32_load(4); c.local_set(len);
    c.i32_const(st); c.i32_load(8); c.local_tee(pos); c.local_set(start);
    c.i32_const(0); c.local_set(has_frac_exp);

    // optional '-'
    c.local_get(pos); c.local_get(len); c.op(0x49);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.i32_const(b'-' as i32); c.op(0x46);
    c.if_(); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos); c.end();
    c.end();

    // integer part: '0' | [1-9][0-9]*
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'0' as i32); c.op(0x46);
    c.if_();
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.else_();
    c.local_get(b); c.i32_const(b'1' as i32); c.op(0x4f);
    c.local_get(b); c.i32_const(b'9' as i32); c.op(0x4d); c.op(0x71);
    c.if_();
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    let d1_o = c.block();
    let d1_l = c.loop_();
    c.local_get(pos); c.local_get(len); c.op(0x4f); c.br_if(d1_o);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'0' as i32); c.op(0x49);
    c.local_get(b); c.i32_const(b'9' as i32); c.op(0x4b); c.op(0x72); c.br_if(d1_o);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.br(d1_l);
    c.end();
    c.end();
    c.else_();
    c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_();
    c.end();
    c.end();

    // optional fraction
    c.local_get(pos); c.local_get(len); c.op(0x49);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.i32_const(b'.' as i32); c.op(0x46);
    c.if_();
    c.i32_const(1); c.local_set(has_frac_exp);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.i32_const(0); c.local_set(digits);
    let f_o = c.block();
    let f_l = c.loop_();
    c.local_get(pos); c.local_get(len); c.op(0x4f); c.br_if(f_o);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'0' as i32); c.op(0x49);
    c.local_get(b); c.i32_const(b'9' as i32); c.op(0x4b); c.op(0x72); c.br_if(f_o);
    c.local_get(digits); c.i32_const(1); c.op(0x6a); c.local_set(digits);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.br(f_l);
    c.end();
    c.end();
    c.local_get(digits); c.op(0x45);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.end();
    c.end();

    // optional exponent
    c.local_get(pos); c.local_get(len); c.op(0x49);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'e' as i32); c.op(0x46);
    c.local_get(b); c.i32_const(b'E' as i32); c.op(0x46); c.op(0x72);
    c.if_();
    c.i32_const(1); c.local_set(has_frac_exp);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x49);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'+' as i32); c.op(0x46);
    c.local_get(b); c.i32_const(b'-' as i32); c.op(0x46); c.op(0x72);
    c.if_(); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos); c.end();
    c.end();
    c.i32_const(0); c.local_set(digits);
    let e_o = c.block();
    let e_l = c.loop_();
    c.local_get(pos); c.local_get(len); c.op(0x4f); c.br_if(e_o);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'0' as i32); c.op(0x49);
    c.local_get(b); c.i32_const(b'9' as i32); c.op(0x4b); c.op(0x72); c.br_if(e_o);
    c.local_get(digits); c.i32_const(1); c.op(0x6a); c.local_set(digits);
    c.local_get(pos); c.i32_const(1); c.op(0x6a); c.local_set(pos);
    c.br(e_l);
    c.end();
    c.end();
    c.local_get(digits); c.op(0x45);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.end();
    c.end();

    c.i32_const(st); c.local_get(pos); c.i32_store(8);
    // Pack slice [start..pos]
    c.local_get(ptr); c.local_get(start); c.op(0x6a); c.op(0xad);
    c.local_get(pos); c.local_get(start); c.op(0x6b); c.op(0xad);
    c.i64_const(32); c.op(0x86); c.op(0x84);
    c.local_set(s);

    c.local_get(has_frac_exp); c.op(0x45);
    c.if_();
    c.local_get(s); c.call(ids.parse_int); c.local_set(iv);
    c.global_get(G_PARSE_OK);
    c.if_();
    c.local_get(out); c.i32_const(T_INT); c.i32_store(0);
    c.local_get(out); c.local_get(iv); c.i64_store(8);
    c.return_();
    c.end();
    c.end();

    c.local_get(s); c.call(ids.parse_float); c.op(0xbf); c.local_set(fv);
    c.global_get(G_PARSE_OK); c.op(0x45);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    // Reject non-finite overflow
    c.local_get(fv); c.local_get(fv); c.op(0xa1); c.f64_const(0.0); c.op(0x62);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    // Integral & fits i64 -> T_INT (matches builtins_json.rs!)
    c.local_get(fv); c.local_get(fv); c.op(0x9d); c.op(0x61);
    c.local_get(fv); c.f64_const(-9223372036854775808.0); c.op(0x66); c.op(0x71);
    c.local_get(fv); c.f64_const(9223372036854775808.0); c.op(0x63); c.op(0x71);
    c.if_();
    c.local_get(out); c.i32_const(T_INT); c.i32_store(0);
    c.local_get(out); c.local_get(fv); c.op(0xb0); c.i64_store(8);
    c.else_();
    c.local_get(out); c.i32_const(T_FLOAT); c.i32_store(0);
    c.local_get(out); c.local_get(fv); c.op(0xbd); c.i64_store(8);
    c.end();
    m.add_func(vec![Vt::I32], vec![], c)
}

/// json_parse_val(out_slot: i32) -> () (self-recursive, depth cap 500).
fn gen_json_parse_val(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let out = 0u32;
    let st = d.json_state_abs as i32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let depth = c.local(Vt::I32);
    let cont = c.local(Vt::I32);
    let slot = c.local(Vt::I32);
    let key = c.local(Vt::I64);
    let first = c.local(Vt::I32);

    c.call(ids.json_skip_ws);
    c.i32_const(st); c.i32_load(0); c.local_set(ptr);
    c.i32_const(st); c.i32_load(4); c.local_set(len);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();

    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);

    // null
    c.local_get(b); c.i32_const(b'n' as i32); c.op(0x46);
    c.if_();
    c.local_get(pos); c.i32_const(4); c.op(0x6a); c.local_get(len); c.op(0x4d);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(1); c.i32_const(b'u' as i32); c.op(0x46);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(2); c.i32_const(b'l' as i32); c.op(0x46); c.op(0x71);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(3); c.i32_const(b'l' as i32); c.op(0x46); c.op(0x71);
    c.if_();
    c.i32_const(st); c.local_get(pos); c.i32_const(4); c.op(0x6a); c.i32_store(8);
    c.local_get(out); c.i32_const(T_NIL); c.i32_store(0);
    c.local_get(out); c.i64_const(0); c.i64_store(8);
    c.return_();
    c.end();
    c.end();
    c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_();
    c.end();

    // true
    c.local_get(b); c.i32_const(b't' as i32); c.op(0x46);
    c.if_();
    c.local_get(pos); c.i32_const(4); c.op(0x6a); c.local_get(len); c.op(0x4d);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(1); c.i32_const(b'r' as i32); c.op(0x46);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(2); c.i32_const(b'u' as i32); c.op(0x46); c.op(0x71);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(3); c.i32_const(b'e' as i32); c.op(0x46); c.op(0x71);
    c.if_();
    c.i32_const(st); c.local_get(pos); c.i32_const(4); c.op(0x6a); c.i32_store(8);
    c.local_get(out); c.i32_const(T_BOOL); c.i32_store(0);
    c.local_get(out); c.i64_const(1); c.i64_store(8);
    c.return_();
    c.end();
    c.end();
    c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_();
    c.end();

    // false
    c.local_get(b); c.i32_const(b'f' as i32); c.op(0x46);
    c.if_();
    c.local_get(pos); c.i32_const(5); c.op(0x6a); c.local_get(len); c.op(0x4d);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(1); c.i32_const(b'a' as i32); c.op(0x46);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(2); c.i32_const(b'l' as i32); c.op(0x46); c.op(0x71);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(3); c.i32_const(b's' as i32); c.op(0x46); c.op(0x71);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(4); c.i32_const(b'e' as i32); c.op(0x46); c.op(0x71);
    c.if_();
    c.i32_const(st); c.local_get(pos); c.i32_const(5); c.op(0x6a); c.i32_store(8);
    c.local_get(out); c.i32_const(T_BOOL); c.i32_store(0);
    c.local_get(out); c.i64_const(0); c.i64_store(8);
    c.return_();
    c.end();
    c.end();
    c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_();
    c.end();

    // string
    c.local_get(b); c.i32_const(b'"' as i32); c.op(0x46);
    c.if_();
    c.call(ids.json_parse_str); c.local_set(key);
    c.local_get(out); c.i32_const(T_STR); c.i32_store(0);
    c.local_get(out); c.local_get(key); c.i64_store(8);
    c.return_();
    c.end();

    // array
    c.local_get(b); c.i32_const(b'[' as i32); c.op(0x46);
    c.if_();
    c.i32_const(st); c.i32_load(12); c.local_tee(depth);
    c.i32_const(500); c.op(0x4e);
    c.if_(); c.i32_const(st); c.i32_const(2); c.i32_store(16); c.return_(); c.end();
    c.i32_const(st); c.local_get(depth); c.i32_const(1); c.op(0x6a); c.i32_store(12);
    c.i32_const(st); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.i32_store(8);
    c.i32_const(0); c.call(ids.arr_new); c.local_set(cont);
    c.call(ids.json_skip_ws);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x49);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.i32_const(b']' as i32); c.op(0x46);
    c.if_();
    c.i32_const(st); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.i32_store(8);
    c.i32_const(st); c.local_get(depth); c.i32_store(12);
    c.local_get(out); c.i32_const(T_ARRAY); c.i32_store(0);
    c.local_get(out); c.local_get(cont); c.op(0xad); c.i64_store(8);
    c.return_();
    c.end();
    c.end();
    c.i32_const(16); c.call(ids.alloc); c.local_set(slot);
    let a_out = c.block();
    let a_lp = c.loop_();
    c.local_get(slot); c.call(ids.json_parse_val);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.local_get(cont); c.local_get(slot); c.i32_load(0); c.local_get(slot); c.i64_load(8);
    c.call(ids.arr_append);
    c.call(ids.json_skip_ws);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.i32_const(st); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.i32_store(8);
    c.local_get(b); c.i32_const(b']' as i32); c.op(0x46); c.br_if(a_out);
    c.local_get(b); c.i32_const(b',' as i32); c.op(0x47);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.br(a_lp);
    c.end();
    c.end();
    c.i32_const(st); c.local_get(depth); c.i32_store(12);
    c.local_get(out); c.i32_const(T_ARRAY); c.i32_store(0);
    c.local_get(out); c.local_get(cont); c.op(0xad); c.i64_store(8);
    c.return_();
    c.end();

    // object
    c.local_get(b); c.i32_const(b'{' as i32); c.op(0x46);
    c.if_();
    c.i32_const(st); c.i32_load(12); c.local_tee(depth);
    c.i32_const(500); c.op(0x4e);
    c.if_(); c.i32_const(st); c.i32_const(2); c.i32_store(16); c.return_(); c.end();
    c.i32_const(st); c.local_get(depth); c.i32_const(1); c.op(0x6a); c.i32_store(12);
    c.i32_const(st); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.i32_store(8);
    c.i32_const(4); c.call(ids.map_new); c.local_set(cont);
    c.call(ids.json_skip_ws);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x49);
    c.if_();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.i32_const(b'}' as i32); c.op(0x46);
    c.if_();
    c.i32_const(st); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.i32_store(8);
    c.i32_const(st); c.local_get(depth); c.i32_store(12);
    c.local_get(out); c.i32_const(T_MAP); c.i32_store(0);
    c.local_get(out); c.local_get(cont); c.op(0xad); c.i64_store(8);
    c.return_();
    c.end();
    c.end();
    c.i32_const(16); c.call(ids.alloc); c.local_set(slot);
    c.i32_const(1); c.local_set(first);
    let o_out = c.block();
    let o_lp = c.loop_();
    c.local_get(first); c.drop();
    c.call(ids.json_skip_ws);
    c.call(ids.json_parse_str); c.local_set(key);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.call(ids.json_skip_ws);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.i32_const(b':' as i32); c.op(0x47);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.i32_const(st); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.i32_store(8);
    c.local_get(slot); c.call(ids.json_parse_val);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.local_get(cont); c.i32_const(T_STR); c.local_get(key);
    c.local_get(slot); c.i32_load(0); c.local_get(slot); c.i64_load(8);
    c.call(ids.map_put);
    c.call(ids.json_skip_ws);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.i32_const(st); c.local_get(pos); c.i32_const(1); c.op(0x6a); c.i32_store(8);
    c.local_get(b); c.i32_const(b'}' as i32); c.op(0x46); c.br_if(o_out);
    c.local_get(b); c.i32_const(b',' as i32); c.op(0x47);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.i32_const(0); c.local_set(first);
    c.br(o_lp);
    c.end();
    c.end();
    c.i32_const(st); c.local_get(depth); c.i32_store(12);
    c.local_get(out); c.i32_const(T_MAP); c.i32_store(0);
    c.local_get(out); c.local_get(cont); c.op(0xad); c.i64_store(8);
    c.return_();
    c.end();

    // number
    c.local_get(b); c.i32_const(b'-' as i32); c.op(0x46);
    c.local_get(b); c.i32_const(b'0' as i32); c.op(0x4f);
    c.local_get(b); c.i32_const(b'9' as i32); c.op(0x4d); c.op(0x71); c.op(0x72);
    c.if_();
    c.local_get(out); c.call(ids.json_parse_num);
    c.return_();
    c.end();

    c.i32_const(st); c.i32_const(1); c.i32_store(16);
    m.add_func(vec![Vt::I32], vec![], c)
}

/// json_parse_top(s: i64, out_slot: i32) -> i32 (err code: 0 ok, 1 invalid, 2 depth).
fn gen_json_parse_top(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (s, out) = (0u32, 1u32);
    let st = d.json_state_abs as i32;
    c.i32_const(st); c.local_get(s); c.op(0xa7); c.i32_store(0);
    c.i32_const(st); c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.i32_store(4);
    c.i32_const(st); c.i32_const(0); c.i32_store(8);
    c.i32_const(st); c.i32_const(0); c.i32_store(12);
    c.i32_const(st); c.i32_const(0); c.i32_store(16);
    c.local_get(out); c.call(ids.json_parse_val);
    c.i32_const(st); c.i32_load(16);
    c.if_(); c.i32_const(st); c.i32_load(16); c.return_(); c.end();
    c.call(ids.json_skip_ws);
    c.i32_const(st); c.i32_load(8); c.i32_const(st); c.i32_load(4); c.op(0x47);
    c.if_(); c.i32_const(1); c.return_(); c.end();
    c.i32_const(0);
    m.add_func(vec![Vt::I64, Vt::I32], vec![Vt::I32], c)
}

/// json_escape_str(hdr: i32, s: i64) -> ().
fn gen_json_escape_str(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (hdr, s) = (0u32, 1u32);
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let nib = c.local(Vt::I32);
    c.local_get(s); c.op(0xa7); c.local_set(ptr);
    c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(len);
    c.local_get(hdr); c.i32_const(b'"' as i32); c.call(ids.buf_push_byte);
    c.i32_const(0); c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i); c.local_get(len); c.op(0x4f); c.br_if(out);
    c.local_get(ptr); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    let next = c.block();
    for (ch, esc) in [(b'"', b'"'), (b'\\', b'\\'), (0x08, b'b'), (0x0c, b'f'), (b'\n', b'n'), (b'\r', b'r'), (b'\t', b't')] {
        c.local_get(b); c.i32_const(ch as i32); c.op(0x46);
        c.if_();
        c.local_get(hdr); c.i32_const(b'\\' as i32); c.call(ids.buf_push_byte);
        c.local_get(hdr); c.i32_const(esc as i32); c.call(ids.buf_push_byte);
        c.br(next);
        c.end();
    }
    c.local_get(b); c.i32_const(0x20); c.op(0x49);
    c.if_();
    for ch in b"\\u00" {
        c.local_get(hdr); c.i32_const(*ch as i32); c.call(ids.buf_push_byte);
    }
    for sh in [4i32, 0i32] {
        c.local_get(b); c.i32_const(sh); c.op(0x76); c.i32_const(15); c.op(0x71); c.local_set(nib);
        c.local_get(hdr);
        c.local_get(nib); c.i32_const(10); c.op(0x49);
        c.if_(); c.local_get(nib); c.i32_const(b'0' as i32); c.op(0x6a); c.local_set(nib);
        c.else_(); c.local_get(nib); c.i32_const(b'a' as i32 - 10); c.op(0x6a); c.local_set(nib); c.end();
        c.local_get(nib); c.call(ids.buf_push_byte);
    }
    c.br(next);
    c.end();
    c.local_get(hdr); c.local_get(b); c.call(ids.buf_push_byte);
    c.end(); // next
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(hdr); c.i32_const(b'"' as i32); c.call(ids.buf_push_byte);
    m.add_func(vec![Vt::I32, Vt::I64], vec![], c)
}

/// json_write_val(hdr, tag, val, pretty, depth) -> i32 (0 ok, 1 non-finite, 2 bad type, 3 bad key, 4 max depth).
fn gen_json_write_val(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(5);
    let (hdr, tag, val, pretty, depth) = (0u32, 1u32, 2u32, 3u32, 4u32);
    let i = c.local(Vt::I32);
    let n = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let addr = c.local(Vt::I32);
    let err = c.local(Vt::I32);
    let has_dot = c.local(Vt::I32);
    let b = c.local(Vt::I32);
    let f = c.local(Vt::F64);
    let j = c.local(Vt::I32);
    let s = c.local(Vt::I64);
    let emit_indent = |c: &mut Code, lvl: u32, i_loc: u32| {
        c.i32_const(0); c.local_set(i_loc);
        let io = c.block();
        let il = c.loop_();
        c.local_get(i_loc); c.local_get(lvl); c.i32_const(1); c.op(0x74); c.op(0x4f); c.br_if(io);
        c.local_get(hdr); c.i32_const(b' ' as i32); c.call(ids.buf_push_byte);
        c.local_get(i_loc); c.i32_const(1); c.op(0x6a); c.local_set(i_loc);
        c.br(il);
        c.end();
        c.end();
    };
    let emit_lit = |c: &mut Code, bs: &[u8]| {
        for ch in bs {
            c.local_get(hdr); c.i32_const(*ch as i32); c.call(ids.buf_push_byte);
        }
    };

    // nil
    c.local_get(tag); c.i32_const(T_NIL); c.op(0x46);
    c.if_(); emit_lit(&mut c, b"null"); c.i32_const(0); c.return_(); c.end();
    // bool
    c.local_get(tag); c.i32_const(T_BOOL); c.op(0x46);
    c.if_();
    c.local_get(val); c.i64_const(0); c.op(0x52);
    c.if_(); emit_lit(&mut c, b"true"); c.else_(); emit_lit(&mut c, b"false"); c.end();
    c.i32_const(0); c.return_();
    c.end();
    // int
    c.local_get(tag); c.i32_const(T_INT); c.op(0x46);
    c.if_();
    c.local_get(val); c.call(ids.int_to_str); c.local_set(s);
    c.local_get(s); c.op(0xa7); c.local_set(data);
    c.local_get(s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(n);
    c.i32_const(0); c.local_set(i);
    let io = c.block();
    let il = c.loop_();
    c.local_get(i); c.local_get(n); c.op(0x4f); c.br_if(io);
    c.local_get(hdr); c.local_get(data); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.call(ids.buf_push_byte);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(il);
    c.end();
    c.end();
    c.i32_const(0); c.return_();
    c.end();
    // float
    c.local_get(tag); c.i32_const(T_FLOAT); c.op(0x46);
    c.if_();
    c.local_get(val); c.op(0xbf); c.local_set(f);
    c.local_get(f); c.local_get(f); c.op(0x62);
    c.local_get(f); c.local_get(f); c.op(0xa1); c.f64_const(0.0); c.op(0x62); c.op(0x72);
    c.if_(); c.i32_const(1); c.return_(); c.end();
    c.local_get(val); c.i64_const(63); c.op(0x88); c.op(0xa7);
    c.if_(); c.local_get(hdr); c.i32_const(b'-' as i32); c.call(ids.buf_push_byte); c.end();
    c.local_get(val); c.call(ids.fmt_f64); c.local_set(n);
    c.i32_const(0); c.local_set(has_dot);
    c.i32_const(0); c.local_set(i);
    let fo = c.block();
    let fl = c.loop_();
    c.local_get(i); c.local_get(n); c.op(0x4f); c.br_if(fo);
    c.i32_const(d.numbuf_abs as i32); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.local_set(b);
    c.local_get(b); c.i32_const(b'.' as i32); c.op(0x46);
    c.local_get(b); c.i32_const(b'e' as i32); c.op(0x46); c.op(0x72);
    c.local_get(b); c.i32_const(b'E' as i32); c.op(0x46); c.op(0x72);
    c.if_(); c.i32_const(1); c.local_set(has_dot); c.end();
    c.local_get(hdr); c.local_get(b); c.call(ids.buf_push_byte);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(fl);
    c.end();
    c.end();
    c.local_get(has_dot); c.op(0x45);
    c.if_(); emit_lit(&mut c, b".0"); c.end();
    c.i32_const(0); c.return_();
    c.end();
    // string
    c.local_get(tag); c.i32_const(T_STR); c.op(0x46);
    c.if_();
    c.local_get(hdr); c.local_get(val); c.call(ids.json_escape_str);
    c.i32_const(0); c.return_();
    c.end();
    // array
    c.local_get(tag); c.i32_const(T_ARRAY); c.op(0x46);
    c.if_();
    c.local_get(depth); c.i32_const(500); c.op(0x4e);
    c.if_(); c.i32_const(4); c.return_(); c.end();
    c.local_get(val); c.op(0xa7); c.local_tee(addr); c.i32_load(0); c.local_set(n);
    c.local_get(addr); c.i32_load(8); c.local_set(data);
    c.local_get(n); c.op(0x45);
    c.if_(); emit_lit(&mut c, b"[]"); c.i32_const(0); c.return_(); c.end();
    c.local_get(hdr); c.i32_const(b'[' as i32); c.call(ids.buf_push_byte);
    c.local_get(pretty); c.if_(); c.local_get(hdr); c.i32_const(b'\n' as i32); c.call(ids.buf_push_byte); c.end();
    c.i32_const(0); c.local_set(i);
    let ao = c.block();
    let al = c.loop_();
    c.local_get(i); c.local_get(n); c.op(0x4f); c.br_if(ao);
    c.local_get(i);
    c.if_();
    c.local_get(hdr); c.i32_const(b',' as i32); c.call(ids.buf_push_byte);
    c.local_get(pretty); c.if_(); c.local_get(hdr); c.i32_const(b'\n' as i32); c.call(ids.buf_push_byte); c.end();
    c.end();
    c.local_get(pretty);
    c.if_();
    c.local_get(depth); c.i32_const(1); c.op(0x6a); c.local_set(b);
    emit_indent(&mut c, b, j);
    c.end();
    c.local_get(data); c.local_get(i); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(addr);
    c.local_get(hdr); c.local_get(addr); c.i32_load(0); c.local_get(addr); c.i64_load(8);
    c.local_get(pretty); c.local_get(depth); c.i32_const(1); c.op(0x6a);
    c.call(ids.json_write_val); c.local_tee(err);
    c.if_(); c.local_get(err); c.return_(); c.end();
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(al);
    c.end();
    c.end();
    c.local_get(pretty);
    c.if_();
    c.local_get(hdr); c.i32_const(b'\n' as i32); c.call(ids.buf_push_byte);
    emit_indent(&mut c, depth, j);
    c.end();
    c.local_get(hdr); c.i32_const(b']' as i32); c.call(ids.buf_push_byte);
    c.i32_const(0); c.return_();
    c.end();
    // map
    c.local_get(tag); c.i32_const(T_MAP); c.op(0x46);
    c.if_();
    c.local_get(depth); c.i32_const(500); c.op(0x4e);
    c.if_(); c.i32_const(4); c.return_(); c.end();
    c.local_get(val); c.op(0xa7); c.local_tee(addr); c.i32_load(0); c.local_set(n);
    c.local_get(addr); c.i32_load(8); c.local_set(data);
    c.local_get(n); c.op(0x45);
    c.if_(); emit_lit(&mut c, b"{}"); c.i32_const(0); c.return_(); c.end();
    c.local_get(hdr); c.i32_const(b'{' as i32); c.call(ids.buf_push_byte);
    c.local_get(pretty); c.if_(); c.local_get(hdr); c.i32_const(b'\n' as i32); c.call(ids.buf_push_byte); c.end();
    c.i32_const(0); c.local_set(i);
    let mo = c.block();
    let ml = c.loop_();
    c.local_get(i); c.local_get(n); c.op(0x4f); c.br_if(mo);
    c.local_get(i);
    c.if_();
    c.local_get(hdr); c.i32_const(b',' as i32); c.call(ids.buf_push_byte);
    c.local_get(pretty); c.if_(); c.local_get(hdr); c.i32_const(b'\n' as i32); c.call(ids.buf_push_byte); c.end();
    c.end();
    c.local_get(pretty);
    c.if_();
    c.local_get(depth); c.i32_const(1); c.op(0x6a); c.local_set(b);
    emit_indent(&mut c, b, j);
    c.end();
    c.local_get(data); c.local_get(i); c.i32_const(5); c.op(0x74); c.op(0x6a); c.local_set(addr);
    c.local_get(addr); c.i32_load(0); c.i32_const(T_STR); c.op(0x47);
    c.if_(); c.i32_const(3); c.return_(); c.end();
    c.local_get(hdr); c.local_get(addr); c.i64_load(8); c.call(ids.json_escape_str);
    c.local_get(hdr); c.i32_const(b':' as i32); c.call(ids.buf_push_byte);
    c.local_get(pretty); c.if_(); c.local_get(hdr); c.i32_const(b' ' as i32); c.call(ids.buf_push_byte); c.end();
    c.local_get(hdr); c.local_get(addr); c.i32_load(16); c.local_get(addr); c.i64_load(24);
    c.local_get(pretty); c.local_get(depth); c.i32_const(1); c.op(0x6a);
    c.call(ids.json_write_val); c.local_tee(err);
    c.if_(); c.local_get(err); c.return_(); c.end();
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(ml);
    c.end();
    c.end();
    c.local_get(pretty);
    c.if_();
    c.local_get(hdr); c.i32_const(b'\n' as i32); c.call(ids.buf_push_byte);
    emit_indent(&mut c, depth, j);
    c.end();
    c.local_get(hdr); c.i32_const(b'}' as i32); c.call(ids.buf_push_byte);
    c.i32_const(0); c.return_();
    c.end();
    // unsupported (function/builtin/range)
    c.i32_const(2);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I64, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// json_serialize(tag, val, pretty, out_err_ptr) -> i64 packed string.
fn gen_json_serialize(m: &mut ModuleBuilder, ids: Ids) -> u32 {
    let mut c = Code::new(4);
    let (tag, val, pretty, err_out) = (0u32, 1u32, 2u32, 3u32);
    let hdr = c.local(Vt::I32);
    c.i32_const(16); c.call(ids.alloc); c.local_set(hdr);
    c.local_get(hdr); c.i32_const(0); c.i32_store(0);
    c.local_get(hdr); c.i32_const(0); c.i32_store(4);
    c.local_get(hdr); c.i32_const(0); c.i32_store(8);
    c.local_get(err_out);
    c.local_get(hdr); c.local_get(tag); c.local_get(val); c.local_get(pretty); c.i32_const(0);
    c.call(ids.json_write_val);
    c.i32_store(0);
    c.local_get(hdr); c.i32_load(8); c.op(0xad);
    c.local_get(hdr); c.i32_load(0); c.op(0xad);
    c.i64_const(32); c.op(0x86); c.op(0x84);
    m.add_func(vec![Vt::I32, Vt::I64, Vt::I32, Vt::I32], vec![Vt::I64], c)
}

// ---------------------------------------------------------------------------
// Regex-lite compiler + undo-log backtracking VM (matches builtins_re.rs)
// re_state_abs layout:
//   +0:  pat_ptr, +4: pat_len, +8: pat_pos, +12: ngroups, +16: err (0 ok, 1 bad pat, 2 step limit)
//   +24: text_ptr, +28: text_len
//   +48: hdr_insts {len, cap, data} (16B/inst: op, a, b, c)
//   +64: hdr_classes {len, cap, data} (16B/item: kind, lo, hi, pad)
// Scratch above heap_end (128 KiB, zero file bytes):
//   +0:      bt_stack (4096 * 12B = 49152B)
//   +49152:  undo_stack (8192 * 8B = 65536B)
//   +114688: saves (2048 * 4B = 8192B)
// Inst ops: 0=Char, 1=Any, 2=Class(neg,st,cnt), 3=Start, 4=End, 5=Save, 6=Split, 7=Jmp, 8=Match
// ClassItem kinds: 0=Ch, 1=Range, 2=Digit, 3=Word, 4=Space, 5=NotDigit, 6=NotWord, 7=NotSpace
// ---------------------------------------------------------------------------

fn gen_re_push16_helper(m: &mut ModuleBuilder, ids: Ids, hdr_off: i32, d: &DataLayout) -> u32 {
    let mut c = Code::new(4);
    let (a0, a1, a2, a3) = (0u32, 1u32, 2u32, 3u32);
    let hdr = d.re_state_abs as i32 + hdr_off;
    let len = c.local(Vt::I32);
    let cap = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let ncap = c.local(Vt::I32);
    let ndata = c.local(Vt::I32);
    let dst = c.local(Vt::I32);
    c.i32_const(hdr); c.i32_load(0); c.local_set(len);
    c.i32_const(hdr); c.i32_load(4); c.local_set(cap);
    c.i32_const(hdr); c.i32_load(8); c.local_set(data);
    c.local_get(len); c.i32_const(16); c.op(0x6a); c.local_get(cap); c.op(0x4a);
    c.if_();
    c.local_get(cap); c.i32_const(1); c.op(0x74); c.local_set(ncap);
    c.local_get(ncap); c.i32_const(256); c.op(0x48);
    c.if_(); c.i32_const(256); c.local_set(ncap); c.end();
    c.local_get(ncap); c.call(ids.alloc); c.local_set(ndata);
    c.local_get(len);
    c.if_(); c.local_get(ndata); c.local_get(data); c.local_get(len); c.memory_copy(); c.end();
    c.i32_const(hdr); c.local_get(ncap); c.i32_store(4);
    c.i32_const(hdr); c.local_get(ndata); c.i32_store(8);
    c.local_get(ndata); c.local_set(data);
    c.end();
    c.local_get(data); c.local_get(len); c.op(0x6a); c.local_set(dst);
    c.local_get(dst); c.local_get(a0); c.i32_store(0);
    c.local_get(dst); c.local_get(a1); c.i32_store(4);
    c.local_get(dst); c.local_get(a2); c.i32_store(8);
    c.local_get(dst); c.local_get(a3); c.i32_store(12);
    c.i32_const(hdr); c.local_get(len); c.i32_const(16); c.op(0x6a); c.i32_store(0);
    c.local_get(len); c.i32_const(4); c.op(0x76);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// re_shift_split(start, end, op, a, b) -> () (insert Split/Jmp at start, shift [start..end] +1).
fn gen_re_shift_split(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(5);
    let (start, end, op, a, b) = (0u32, 1u32, 2u32, 3u32, 4u32);
    let hdr = d.re_state_abs as i32 + 48;
    let data = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let p = c.local(Vt::I32);
    let iop = c.local(Vt::I32);
    let ia = c.local(Vt::I32);
    // Reserve 1 extra instruction slot at tail
    c.i32_const(0); c.i32_const(0); c.i32_const(0); c.i32_const(0);
    c.call(ids.re_emit); c.drop();
    c.i32_const(hdr); c.i32_load(8); c.local_set(data);
    // Shift [start..end] -> [start+1..end+1]
    c.local_get(end); c.local_get(start); c.op(0x4a);
    c.if_();
    c.local_get(data); c.local_get(start); c.i32_const(1); c.op(0x6a); c.i32_const(4); c.op(0x74); c.op(0x6a);
    c.local_get(data); c.local_get(start); c.i32_const(4); c.op(0x74); c.op(0x6a);
    c.local_get(end); c.local_get(start); c.op(0x6b); c.i32_const(4); c.op(0x74);
    c.memory_copy();
    c.end();
    // Adjust targets >= start in [start+1..end+1]
    c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i); c.local_get(end); c.i32_const(1); c.op(0x6a); c.op(0x4f); c.br_if(out);
    c.local_get(data); c.local_get(i); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.i32_load(0); c.local_set(iop);
    c.local_get(iop); c.i32_const(6); c.op(0x46);
    c.local_get(iop); c.i32_const(7); c.op(0x46); c.op(0x72);
    c.if_();
    c.local_get(p); c.i32_load(4); c.local_set(ia);
    c.local_get(ia); c.local_get(start); c.op(0x4e);
    c.if_(); c.local_get(p); c.local_get(ia); c.i32_const(1); c.op(0x6a); c.i32_store(4); c.end();
    c.local_get(iop); c.i32_const(6); c.op(0x46);
    c.if_();
    c.local_get(p); c.i32_load(8); c.local_set(ia);
    c.local_get(ia); c.local_get(start); c.op(0x4e);
    c.if_(); c.local_get(p); c.local_get(ia); c.i32_const(1); c.op(0x6a); c.i32_store(8); c.end();
    c.end();
    c.end();
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    // Write new instruction at start
    c.local_get(data); c.local_get(start); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.local_get(op); c.i32_store(0);
    c.local_get(p); c.local_get(a); c.i32_store(4);
    c.local_get(p); c.local_get(b); c.i32_store(8);
    c.local_get(p); c.i32_const(0); c.i32_store(12);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32, Vt::I32, Vt::I32], vec![], c)
}

/// re_copy_range(src_start, src_end) -> dst_start (clones bytecode slice, shifting Jump/Split targets).
fn gen_re_copy_range(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(2);
    let (src_start, src_end) = (0u32, 1u32);
    let hdr = d.re_state_abs as i32 + 48;
    let dst_start = c.local(Vt::I32);
    let delta = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let data = c.local(Vt::I32);
    let p = c.local(Vt::I32);
    let iop = c.local(Vt::I32);
    let ia = c.local(Vt::I32);
    let ib = c.local(Vt::I32);
    let ic = c.local(Vt::I32);

    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_tee(dst_start);
    c.local_get(src_start); c.op(0x6b); c.local_set(delta);
    c.local_get(src_start); c.local_set(i);
    let out = c.block();
    let lp = c.loop_();
    c.local_get(i); c.local_get(src_end); c.op(0x4f); c.br_if(out);
    c.i32_const(hdr); c.i32_load(8); c.local_set(data);
    c.local_get(data); c.local_get(i); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.i32_load(0); c.local_set(iop);
    c.local_get(p); c.i32_load(4); c.local_set(ia);
    c.local_get(p); c.i32_load(8); c.local_set(ib);
    c.local_get(p); c.i32_load(12); c.local_set(ic);
    c.local_get(iop); c.i32_const(6); c.op(0x46);
    c.if_();
    c.local_get(ia); c.local_get(delta); c.op(0x6a); c.local_set(ia);
    c.local_get(ib); c.local_get(delta); c.op(0x6a); c.local_set(ib);
    c.else_();
    c.local_get(iop); c.i32_const(7); c.op(0x46);
    c.if_();
    c.local_get(ia); c.local_get(delta); c.op(0x6a); c.local_set(ia);
    c.end();
    c.end();
    c.local_get(iop); c.local_get(ia); c.local_get(ib); c.local_get(ic);
    c.call(ids.re_emit); c.drop();
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(lp);
    c.end();
    c.end();
    c.local_get(dst_start);
    m.add_func(vec![Vt::I32, Vt::I32], vec![Vt::I32], c)
}

fn gen_re_peek_next_cp(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids, advance: bool) -> u32 {
    let mut c = Code::new(0);
    let st = d.re_state_abs as i32;
    let ptr = c.local(Vt::I32);
    let len = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let w = c.local(Vt::I32);
    let cp = c.local(Vt::I32);
    c.i32_const(st); c.i32_load(0); c.local_set(ptr);
    c.i32_const(st); c.i32_load(4); c.local_set(len);
    c.i32_const(st); c.i32_load(8); c.local_set(pos);
    c.local_get(pos); c.local_get(len); c.op(0x4f);
    c.if_(); c.i32_const(-1); c.return_(); c.end();
    c.local_get(ptr); c.local_get(pos); c.local_get(len); c.call(ids.utf8_len); c.local_set(w);
    c.local_get(ptr); c.local_get(pos); c.op(0x6a); c.op(0xad);
    c.local_get(w); c.op(0xad); c.i64_const(32); c.op(0x86); c.op(0x84);
    c.call(ids.utf8_ord); c.op(0xa7); c.local_set(cp);
    if advance {
        c.i32_const(st); c.local_get(pos); c.local_get(w); c.op(0x6a); c.i32_store(8);
    }
    c.local_get(cp);
    m.add_func(vec![], vec![Vt::I32], c)
}

fn gen_re_parse_uint(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(0);
    let _st = d.re_state_abs as i32;
    let ch = c.local(Vt::I32);
    let acc = c.local(Vt::I32);
    let any = c.local(Vt::I32);
    c.i32_const(0); c.local_set(acc);
    c.i32_const(0); c.local_set(any);
    let out = c.block();
    let lp = c.loop_();
    c.call(ids.re_peek_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(b'0' as i32); c.op(0x48);
    c.local_get(ch); c.i32_const(b'9' as i32); c.op(0x4a); c.op(0x72); c.br_if(out);
    c.call(ids.re_next_cp); c.drop();
    c.i32_const(1); c.local_set(any);
    c.local_get(acc); c.i32_const(10000); c.op(0x4c);
    c.if_();
    c.local_get(acc); c.i32_const(10); c.op(0x6c);
    c.local_get(ch); c.i32_const(b'0' as i32); c.op(0x6b); c.op(0x6a);
    c.local_set(acc);
    c.end();
    c.br(lp);
    c.end();
    c.end();
    c.local_get(any); c.op(0x45);
    c.if_(); c.i32_const(-1); c.return_(); c.end();
    c.local_get(acc);
    m.add_func(vec![], vec![Vt::I32], c)
}

fn emit_re_escape_class(c: &mut Code, ids: Ids, ch_loc: u32, in_class: bool, out_kind_or_cp: u32, is_kind_loc: u32) {
    // Sets is_kind_loc=1 and out_kind_or_cp=kind (2..=7), or is_kind_loc=0 and out_kind_or_cp=char
    c.i32_const(1); c.local_set(is_kind_loc);
    let done = c.block();
    for (esc, kind) in [
        (b'd', 2i32), (b'w', 3), (b's', 4), (b'D', 5), (b'W', 6), (b'S', 7),
    ] {
        c.local_get(ch_loc); c.i32_const(esc as i32); c.op(0x46);
        c.if_(); c.i32_const(kind); c.local_set(out_kind_or_cp); c.br(done); c.end();
    }
    c.i32_const(0); c.local_set(is_kind_loc);
    for (esc, lit) in [(b'n', b'\n'), (b'r', b'\r'), (b't', b'\t')] {
        c.local_get(ch_loc); c.i32_const(esc as i32); c.op(0x46);
        c.if_(); c.i32_const(lit as i32); c.local_set(out_kind_or_cp); c.br(done); c.end();
    }
    let _ = (ids, in_class);
    c.local_get(ch_loc); c.local_set(out_kind_or_cp);
    c.end();
}

fn gen_re_parse_class(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(0);
    let st = d.re_state_abs as i32;
    let ch = c.local(Vt::I32);
    let neg = c.local(Vt::I32);
    let first = c.local(Vt::I32);
    let start_cls = c.local(Vt::I32);
    let val = c.local(Vt::I32);
    let is_kind = c.local(Vt::I32);
    let ch2 = c.local(Vt::I32);
    let saved = c.local(Vt::I32);
    let cnt = c.local(Vt::I32);

    c.i32_const(st + 64); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(start_cls);
    c.i32_const(0); c.local_set(neg);
    c.call(ids.re_peek_cp); c.i32_const(b'^' as i32); c.op(0x46);
    c.if_(); c.call(ids.re_next_cp); c.drop(); c.i32_const(1); c.local_set(neg); c.end();

    c.i32_const(1); c.local_set(first);
    let out = c.block();
    let lp = c.loop_();
    c.call(ids.re_peek_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(-1); c.op(0x46);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.local_get(ch); c.i32_const(b']' as i32); c.op(0x46);
    c.local_get(first); c.op(0x45); c.op(0x71);
    c.if_(); c.call(ids.re_next_cp); c.drop(); c.br(out); c.end();
    c.i32_const(0); c.local_set(first);
    c.call(ids.re_next_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(b'\\' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(-1); c.op(0x46);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    emit_re_escape_class(&mut c, ids, ch, true, val, is_kind);
    c.local_get(is_kind);
    c.if_();
    c.local_get(val); c.i32_const(0); c.i32_const(0); c.i32_const(0);
    c.call(ids.re_class_push); c.drop();
    c.br(lp);
    c.end();
    c.local_get(val); c.local_set(ch);
    c.end();

    // Check range: c1 - c2 (unless next is ']' or EOF)
    c.call(ids.re_peek_cp); c.i32_const(b'-' as i32); c.op(0x46);
    c.if_();
    c.i32_const(st); c.i32_load(8); c.local_set(saved);
    c.call(ids.re_next_cp); c.drop();
    c.call(ids.re_peek_cp); c.local_set(ch2);
    c.local_get(ch2); c.i32_const(b']' as i32); c.op(0x46);
    c.local_get(ch2); c.i32_const(-1); c.op(0x46); c.op(0x72);
    c.if_();
    c.i32_const(st); c.local_get(saved); c.i32_store(8);
    c.else_();
    c.call(ids.re_next_cp); c.local_set(ch2);
    c.local_get(ch2); c.i32_const(b'\\' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.local_set(ch2);
    c.local_get(ch2); c.i32_const(-1); c.op(0x46);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    emit_re_escape_class(&mut c, ids, ch2, true, val, is_kind);
    c.local_get(is_kind);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.local_get(val); c.local_set(ch2);
    c.end();
    c.local_get(ch2); c.local_get(ch); c.op(0x49);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.i32_const(1); c.local_get(ch); c.local_get(ch2); c.i32_const(0);
    c.call(ids.re_class_push); c.drop();
    c.br(lp);
    c.end();
    c.end();

    c.i32_const(0); c.local_get(ch); c.local_get(ch); c.i32_const(0);
    c.call(ids.re_class_push); c.drop();
    c.br(lp);
    c.end();
    c.end();

    c.i32_const(st + 64); c.i32_load(0); c.i32_const(4); c.op(0x76);
    c.local_get(start_cls); c.op(0x6b); c.local_set(cnt);
    c.i32_const(2); c.local_get(neg); c.local_get(start_cls); c.local_get(cnt);
    c.call(ids.re_emit); c.drop();
    m.add_func(vec![], vec![], c)
}

fn gen_re_parse_atom(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(0);
    let st = d.re_state_abs as i32;
    let ch = c.local(Vt::I32);
    let g = c.local(Vt::I32);
    let val = c.local(Vt::I32);
    let is_kind = c.local(Vt::I32);
    let cls_idx = c.local(Vt::I32);
    let saved = c.local(Vt::I32);

    c.call(ids.re_next_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(-1); c.op(0x46);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();

    c.local_get(ch); c.i32_const(b'.' as i32); c.op(0x46);
    c.if_(); c.i32_const(1); c.i32_const(0); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop(); c.return_(); c.end();
    c.local_get(ch); c.i32_const(b'^' as i32); c.op(0x46);
    c.if_(); c.i32_const(3); c.i32_const(0); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop(); c.return_(); c.end();
    c.local_get(ch); c.i32_const(b'$' as i32); c.op(0x46);
    c.if_(); c.i32_const(4); c.i32_const(0); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop(); c.return_(); c.end();
    c.local_get(ch); c.i32_const(b'[' as i32); c.op(0x46);
    c.if_(); c.call(ids.re_parse_class); c.return_(); c.end();
    c.local_get(ch); c.i32_const(b'\\' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(-1); c.op(0x46);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    emit_re_escape_class(&mut c, ids, ch, false, val, is_kind);
    c.local_get(is_kind);
    c.if_();
    c.i32_const(st + 64); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(cls_idx);
    c.local_get(val); c.i32_const(0); c.i32_const(0); c.i32_const(0); c.call(ids.re_class_push); c.drop();
    c.i32_const(2); c.i32_const(0); c.local_get(cls_idx); c.i32_const(1); c.call(ids.re_emit); c.drop();
    c.else_();
    c.i32_const(0); c.local_get(val); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.end();
    c.return_();
    c.end();

    c.local_get(ch); c.i32_const(b'(' as i32); c.op(0x46);
    c.if_();
    // Non-capturing (?:...)
    c.i32_const(st); c.i32_load(8); c.local_set(saved);
    c.call(ids.re_peek_cp); c.i32_const(b'?' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.call(ids.re_peek_cp); c.i32_const(b':' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.call(ids.re_parse_alt);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.call(ids.re_next_cp); c.i32_const(b')' as i32); c.op(0x47);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.end();
    c.return_();
    c.end();
    c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_();
    c.end();
    let _ = saved;
    c.i32_const(st); c.i32_load(12); c.i32_const(1); c.op(0x6a); c.local_set(g);
    c.local_get(g); c.i32_const(1000); c.op(0x4a);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.i32_const(st); c.local_get(g); c.i32_store(12);
    c.i32_const(5); c.local_get(g); c.i32_const(1); c.op(0x74); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.call(ids.re_parse_alt);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.call(ids.re_next_cp); c.i32_const(b')' as i32); c.op(0x47);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();
    c.i32_const(5); c.local_get(g); c.i32_const(1); c.op(0x74); c.i32_const(1); c.op(0x6a); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.return_();
    c.end();

    c.local_get(ch); c.i32_const(b')' as i32); c.op(0x46);
    c.local_get(ch); c.i32_const(b'|' as i32); c.op(0x46); c.op(0x72);
    c.local_get(ch); c.i32_const(b'*' as i32); c.op(0x46); c.op(0x72);
    c.local_get(ch); c.i32_const(b'+' as i32); c.op(0x46); c.op(0x72);
    c.local_get(ch); c.i32_const(b'?' as i32); c.op(0x46); c.op(0x72);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();

    c.i32_const(0); c.local_get(ch); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    m.add_func(vec![], vec![], c)
}

fn gen_re_parse_repeat(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(0);
    let st = d.re_state_abs as i32;
    let hdr = st + 48;
    let start = c.local(Vt::I32);
    let end = c.local(Vt::I32);
    let ch = c.local(Vt::I32);
    let greedy = c.local(Vt::I32);
    let rmin = c.local(Vt::I32);
    let rmax = c.local(Vt::I32);
    let saved = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let cs = c.local(Vt::I32);
    let ce = c.local(Vt::I32);
    let has_rep = c.local(Vt::I32);

    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(start);
    c.call(ids.re_parse_atom);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(end);

    c.i32_const(0); c.local_set(has_rep);
    c.call(ids.re_peek_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(b'*' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.i32_const(0); c.local_set(rmin); c.i32_const(-1); c.local_set(rmax); c.i32_const(1); c.local_set(has_rep);
    c.else_();
    c.local_get(ch); c.i32_const(b'+' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.i32_const(1); c.local_set(rmin); c.i32_const(-1); c.local_set(rmax); c.i32_const(1); c.local_set(has_rep);
    c.else_();
    c.local_get(ch); c.i32_const(b'?' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.i32_const(0); c.local_set(rmin); c.i32_const(1); c.local_set(rmax); c.i32_const(1); c.local_set(has_rep);
    c.else_();
    c.local_get(ch); c.i32_const(b'{' as i32); c.op(0x46);
    c.if_();
    c.i32_const(st); c.i32_load(8); c.local_set(saved);
    c.call(ids.re_next_cp); c.drop();
    c.call(ids.re_parse_uint); c.local_set(rmin);
    c.local_get(rmin); c.i32_const(0); c.op(0x4e);
    c.if_();
    c.call(ids.re_peek_cp); c.i32_const(b'}' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.local_get(rmin); c.local_set(rmax); c.i32_const(1); c.local_set(has_rep);
    c.else_();
    c.call(ids.re_peek_cp); c.i32_const(b',' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.call(ids.re_peek_cp); c.i32_const(b'}' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.i32_const(-1); c.local_set(rmax); c.i32_const(1); c.local_set(has_rep);
    c.else_();
    c.call(ids.re_parse_uint); c.local_set(rmax);
    c.local_get(rmax); c.i32_const(0); c.op(0x4e);
    c.if_();
    c.call(ids.re_peek_cp); c.i32_const(b'}' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.i32_const(1); c.local_set(has_rep);
    c.end();
    c.end();
    c.end();
    c.end();
    c.end();
    c.end();
    c.local_get(has_rep); c.op(0x45);
    c.if_(); c.i32_const(st); c.local_get(saved); c.i32_store(8); c.end();
    c.end();
    c.end();
    c.end();
    c.end();

    c.local_get(has_rep); c.op(0x45);
    c.if_(); c.return_(); c.end();

    // Validate min/max <= 1000 and max >= min
    c.local_get(rmin); c.i32_const(1000); c.op(0x4a);
    c.local_get(rmax); c.i32_const(1000); c.op(0x4a); c.op(0x72);
    c.local_get(rmax); c.i32_const(0); c.op(0x4e);
    c.local_get(rmax); c.local_get(rmin); c.op(0x48); c.op(0x71); c.op(0x72);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.return_(); c.end();

    c.i32_const(1); c.local_set(greedy);
    c.call(ids.re_peek_cp); c.i32_const(b'?' as i32); c.op(0x46);
    c.if_(); c.call(ids.re_next_cp); c.drop(); c.i32_const(0); c.local_set(greedy); c.end();

    // Fast path: * (0, -1)
    c.local_get(rmin); c.op(0x45);
    c.local_get(rmax); c.i32_const(-1); c.op(0x46); c.op(0x71);
    c.if_();
    c.local_get(start); c.local_get(end); c.i32_const(6);
    c.local_get(greedy);
    c.if_(); c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_set(cs); c.local_get(end); c.i32_const(2); c.op(0x6a); c.local_set(ce);
    c.else_(); c.local_get(end); c.i32_const(2); c.op(0x6a); c.local_set(cs); c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_set(ce); c.end();
    c.local_get(cs); c.local_get(ce);
    c.call(ids.re_shift_split);
    c.i32_const(7); c.local_get(start); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.return_();
    c.end();

    // Fast path: + (1, -1)
    c.local_get(rmin); c.i32_const(1); c.op(0x46);
    c.local_get(rmax); c.i32_const(-1); c.op(0x46); c.op(0x71);
    c.if_();
    c.i32_const(6);
    c.local_get(greedy);
    c.if_(); c.local_get(start); c.local_set(cs); c.local_get(end); c.i32_const(1); c.op(0x6a); c.local_set(ce);
    c.else_(); c.local_get(end); c.i32_const(1); c.op(0x6a); c.local_set(cs); c.local_get(start); c.local_set(ce); c.end();
    c.local_get(cs); c.local_get(ce);
    c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.return_();
    c.end();

    // Fast path: ? (0, 1)
    c.local_get(rmin); c.op(0x45);
    c.local_get(rmax); c.i32_const(1); c.op(0x46); c.op(0x71);
    c.if_();
    c.local_get(start); c.local_get(end); c.i32_const(6);
    c.local_get(greedy);
    c.if_(); c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(end); c.i32_const(1); c.op(0x6a); c.local_set(ch);
    c.else_(); c.local_get(end); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_set(ch); c.end();
    c.local_get(saved); c.local_get(ch);
    c.call(ids.re_shift_split);
    c.return_();
    c.end();

    // General {min, max}: save original copy bounds [start..end]
    c.local_get(rmin); c.op(0x45);
    c.local_get(rmax); c.op(0x45); c.op(0x71);
    c.if_();
    c.i32_const(hdr); c.local_get(start); c.i32_const(4); c.op(0x74); c.i32_store(0);
    c.return_();
    c.end();

    // If min == 0, shift/wrap optional copies around [start..end]
    c.local_get(rmin); c.op(0x45);
    c.if_();
    c.local_get(start); c.local_get(end); c.call(ids.re_copy_range); c.local_set(cs);
    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(ce);
    c.local_get(start); c.local_get(end); c.i32_const(6);
    c.local_get(greedy);
    c.if_(); c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(end); c.i32_const(1); c.op(0x6a); c.local_set(ch);
    c.else_(); c.local_get(end); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_set(ch); c.end();
    c.local_get(saved); c.local_get(ch);
    c.call(ids.re_shift_split);
    // Remaining optional copies: rmax - 1 (Note: cs/ce shifted +1)
    c.local_get(cs); c.i32_const(1); c.op(0x6a); c.local_set(cs);
    c.local_get(ce); c.i32_const(1); c.op(0x6a); c.local_set(ce);
    c.i32_const(hdr); c.local_get(cs); c.i32_const(4); c.op(0x74); c.i32_store(0);
    c.i32_const(1); c.local_set(i);
    let o0 = c.block();
    let l0 = c.loop_();
    c.local_get(i); c.local_get(rmax); c.op(0x4f); c.br_if(o0);
    c.local_get(start); c.i32_const(1); c.op(0x6a); c.local_get(end); c.i32_const(1); c.op(0x6a);
    c.call(ids.re_copy_range); c.local_set(cs);
    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(ce);
    c.local_get(cs); c.local_get(ce); c.i32_const(6);
    c.local_get(greedy);
    c.if_(); c.local_get(cs); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(ce); c.i32_const(1); c.op(0x6a); c.local_set(ch);
    c.else_(); c.local_get(ce); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(cs); c.i32_const(1); c.op(0x6a); c.local_set(ch); c.end();
    c.local_get(saved); c.local_get(ch);
    c.call(ids.re_shift_split);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(l0);
    c.end();
    c.end();
    c.return_();
    c.end();

    // min >= 1: emit min - 1 extra copies
    c.local_get(start); c.local_set(cs);
    c.local_get(end); c.local_set(ce);
    c.i32_const(1); c.local_set(i);
    let o1 = c.block();
    let l1 = c.loop_();
    c.local_get(i); c.local_get(rmin); c.op(0x4f); c.br_if(o1);
    c.local_get(start); c.local_get(end); c.call(ids.re_copy_range); c.local_set(cs);
    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(ce);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(l1);
    c.end();
    c.end();
    // If max == -1: add one+ tail on the last copy
    c.local_get(rmax); c.i32_const(-1); c.op(0x46);
    c.if_();
    c.i32_const(6);
    c.local_get(greedy);
    c.if_(); c.local_get(cs); c.local_set(saved); c.local_get(ce); c.i32_const(1); c.op(0x6a); c.local_set(ch);
    c.else_(); c.local_get(ce); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(cs); c.local_set(ch); c.end();
    c.local_get(saved); c.local_get(ch);
    c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.return_();
    c.end();
    // Emit max - min optional copies
    c.local_get(rmin); c.local_set(i);
    let o2 = c.block();
    let l2 = c.loop_();
    c.local_get(i); c.local_get(rmax); c.op(0x4f); c.br_if(o2);
    c.local_get(start); c.local_get(end); c.call(ids.re_copy_range); c.local_set(cs);
    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(ce);
    c.local_get(cs); c.local_get(ce); c.i32_const(6);
    c.local_get(greedy);
    c.if_(); c.local_get(cs); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(ce); c.i32_const(1); c.op(0x6a); c.local_set(ch);
    c.else_(); c.local_get(ce); c.i32_const(1); c.op(0x6a); c.local_set(saved); c.local_get(cs); c.i32_const(1); c.op(0x6a); c.local_set(ch); c.end();
    c.local_get(saved); c.local_get(ch);
    c.call(ids.re_shift_split);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(l2);
    c.end();
    c.end();
    m.add_func(vec![], vec![], c)
}

fn gen_re_parse_concat(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(0);
    let st = d.re_state_abs as i32;
    let ch = c.local(Vt::I32);
    let out = c.block();
    let lp = c.loop_();
    c.call(ids.re_peek_cp); c.local_set(ch);
    c.local_get(ch); c.i32_const(-1); c.op(0x46);
    c.local_get(ch); c.i32_const(b'|' as i32); c.op(0x46); c.op(0x72);
    c.local_get(ch); c.i32_const(b')' as i32); c.op(0x46); c.op(0x72);
    c.br_if(out);
    c.call(ids.re_parse_repeat);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.br(lp);
    c.end();
    c.end();
    m.add_func(vec![], vec![], c)
}

fn gen_re_parse_alt(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(0);
    let st = d.re_state_abs as i32;
    let hdr = st + 48;
    let bstart = c.local(Vt::I32);
    let bend = c.local(Vt::I32);
    let jmp_idx = c.local(Vt::I32);
    let end_all = c.local(Vt::I32);
    let p = c.local(Vt::I32);

    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(bstart);
    c.call(ids.re_parse_concat);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();

    c.call(ids.re_peek_cp); c.i32_const(b'|' as i32); c.op(0x46);
    c.if_();
    c.call(ids.re_next_cp); c.drop();
    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(bend);
    // Insert Split(bstart+1, bend+2) at bstart, emit Jmp(placeholder) at bend+1
    c.local_get(bstart); c.local_get(bend); c.i32_const(6);
    c.local_get(bstart); c.i32_const(1); c.op(0x6a);
    c.local_get(bend); c.i32_const(2); c.op(0x6a);
    c.call(ids.re_shift_split);
    c.i32_const(7); c.i32_const(0); c.i32_const(0); c.i32_const(0);
    c.call(ids.re_emit); c.local_set(jmp_idx);
    // Right side recursively handles 3+ branches cleanly!
    c.call(ids.re_parse_alt);
    c.i32_const(st); c.i32_load(16); c.if_(); c.return_(); c.end();
    c.i32_const(hdr); c.i32_load(0); c.i32_const(4); c.op(0x76); c.local_set(end_all);
    c.i32_const(hdr); c.i32_load(8); c.local_get(jmp_idx); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.local_get(end_all); c.i32_store(4);
    c.end();
    m.add_func(vec![], vec![], c)
}

/// re_compile(pat: i64) -> i32 (0 ok, 1 invalid pattern).
fn gen_re_compile(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(1);
    let pat = 0u32;
    let st = d.re_state_abs as i32;
    c.i32_const(st); c.local_get(pat); c.op(0xa7); c.i32_store(0);
    c.i32_const(st); c.local_get(pat); c.i64_const(32); c.op(0x88); c.op(0xa7); c.i32_store(4);
    c.i32_const(st); c.i32_const(0); c.i32_store(8);
    c.i32_const(st); c.i32_const(0); c.i32_store(12);
    c.i32_const(st); c.i32_const(0); c.i32_store(16);
    c.i32_const(st + 48); c.i32_const(0); c.i32_store(0);
    c.i32_const(st + 48); c.i32_const(0); c.i32_store(4);
    c.i32_const(st + 48); c.i32_const(0); c.i32_store(8);
    c.i32_const(st + 64); c.i32_const(0); c.i32_store(0);
    c.i32_const(st + 64); c.i32_const(0); c.i32_store(4);
    c.i32_const(st + 64); c.i32_const(0); c.i32_store(8);

    c.i32_const(5); c.i32_const(0); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.call(ids.re_parse_alt);
    c.i32_const(st); c.i32_load(16); c.if_(); c.i32_const(1); c.return_(); c.end();
    c.i32_const(st); c.i32_load(8); c.i32_const(st); c.i32_load(4); c.op(0x47);
    c.if_(); c.i32_const(st); c.i32_const(1); c.i32_store(16); c.i32_const(1); c.return_(); c.end();
    c.i32_const(5); c.i32_const(1); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.i32_const(8); c.i32_const(0); c.i32_const(0); c.i32_const(0); c.call(ids.re_emit); c.drop();
    c.i32_const(0);
    m.add_func(vec![Vt::I64], vec![Vt::I32], c)
}

/// re_exec_at(text_ptr, text_len, start_byte) -> i32 (end_byte >= 0, -1 no match, -2 step limit).
fn gen_re_exec_at(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (tptr, tlen, start_pos) = (0u32, 1u32, 2u32);
    let st = d.re_state_abs as i32;
    let bt_base = d.heap_end as i32;
    let undo_base = d.heap_end as i32 + 49152;
    let saves_base = d.heap_end as i32 + 114688;
    let nslots = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let pc = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let bt_top = c.local(Vt::I32);
    let undo_top = c.local(Vt::I32);
    let steps = c.local(Vt::I32);
    let idata = c.local(Vt::I32);
    let cdata = c.local(Vt::I32);
    let p = c.local(Vt::I32);
    let iop = c.local(Vt::I32);
    let ia = c.local(Vt::I32);
    let ib = c.local(Vt::I32);
    let ic = c.local(Vt::I32);
    let w = c.local(Vt::I32);
    let cp = c.local(Vt::I32);
    let matched = c.local(Vt::I32);
    let ci = c.local(Vt::I32);
    let cptr = c.local(Vt::I32);
    let ckind = c.local(Vt::I32);
    let target_undo = c.local(Vt::I32);
    let is_word = c.local(Vt::I32);
    let is_digit = c.local(Vt::I32);

    c.i32_const(st); c.i32_load(12); c.i32_const(1); c.op(0x6a); c.i32_const(1); c.op(0x74); c.local_set(nslots);
    c.i32_const(0); c.local_set(i);
    let init_o = c.block();
    let init_l = c.loop_();
    c.local_get(i); c.local_get(nslots); c.op(0x4f); c.br_if(init_o);
    c.i32_const(saves_base); c.local_get(i); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_const(-1); c.i32_store(0);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(init_l);
    c.end();
    c.end();

    c.i32_const(st + 48); c.i32_load(8); c.local_set(idata);
    c.i32_const(st + 64); c.i32_load(8); c.local_set(cdata);
    c.i32_const(0); c.local_set(pc);
    c.local_get(start_pos); c.local_set(pos);
    c.i32_const(0); c.local_set(bt_top);
    c.i32_const(0); c.local_set(undo_top);
    c.i32_const(0); c.local_set(steps);

    let main_lp = c.loop_();
    c.local_get(steps); c.i32_const(1); c.op(0x6a); c.local_tee(steps);
    c.i32_const(1_000_000); c.op(0x4a);
    c.if_(); c.i32_const(-2); c.return_(); c.end();

    c.local_get(idata); c.local_get(pc); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.i32_load(0); c.local_set(iop);
    c.local_get(p); c.i32_load(4); c.local_set(ia);
    c.local_get(p); c.i32_load(8); c.local_set(ib);
    c.local_get(p); c.i32_load(12); c.local_set(ic);

    let fail_lbl = c.block();
    // 0: Char(ia)
    c.local_get(iop); c.op(0x45);
    c.if_();
    c.local_get(pos); c.local_get(tlen); c.op(0x49);
    c.if_();
    c.local_get(tptr); c.local_get(pos); c.local_get(tlen); c.call(ids.utf8_len); c.local_set(w);
    c.local_get(tptr); c.local_get(pos); c.op(0x6a); c.op(0xad);
    c.local_get(w); c.op(0xad); c.i64_const(32); c.op(0x86); c.op(0x84);
    c.call(ids.utf8_ord); c.op(0xa7); c.local_get(ia); c.op(0x46);
    c.if_();
    c.local_get(pos); c.local_get(w); c.op(0x6a); c.local_set(pos);
    c.local_get(pc); c.i32_const(1); c.op(0x6a); c.local_set(pc);
    c.br(main_lp);
    c.end();
    c.end();
    c.br(fail_lbl);
    c.end();
    // 1: Any (not '\n')
    c.local_get(iop); c.i32_const(1); c.op(0x46);
    c.if_();
    c.local_get(pos); c.local_get(tlen); c.op(0x49);
    c.if_();
    c.local_get(tptr); c.local_get(pos); c.local_get(tlen); c.call(ids.utf8_len); c.local_set(w);
    c.local_get(tptr); c.local_get(pos); c.op(0x6a); c.op(0xad);
    c.local_get(w); c.op(0xad); c.i64_const(32); c.op(0x86); c.op(0x84);
    c.call(ids.utf8_ord); c.op(0xa7); c.i32_const(b'\n' as i32); c.op(0x47);
    c.if_();
    c.local_get(pos); c.local_get(w); c.op(0x6a); c.local_set(pos);
    c.local_get(pc); c.i32_const(1); c.op(0x6a); c.local_set(pc);
    c.br(main_lp);
    c.end();
    c.end();
    c.br(fail_lbl);
    c.end();
    // 2: Class(neg=ia, start=ib, count=ic)
    c.local_get(iop); c.i32_const(2); c.op(0x46);
    c.if_();
    c.local_get(pos); c.local_get(tlen); c.op(0x49);
    c.if_();
    c.local_get(tptr); c.local_get(pos); c.local_get(tlen); c.call(ids.utf8_len); c.local_set(w);
    c.local_get(tptr); c.local_get(pos); c.op(0x6a); c.op(0xad);
    c.local_get(w); c.op(0xad); c.i64_const(32); c.op(0x86); c.op(0x84);
    c.call(ids.utf8_ord); c.op(0xa7); c.local_set(cp);
    c.local_get(cp); c.i32_const(b'0' as i32); c.op(0x4f);
    c.local_get(cp); c.i32_const(b'9' as i32); c.op(0x4d); c.op(0x71); c.local_set(is_digit);
    c.local_get(is_digit);
    c.local_get(cp); c.i32_const(b'a' as i32); c.op(0x4f); c.local_get(cp); c.i32_const(b'z' as i32); c.op(0x4d); c.op(0x71); c.op(0x72);
    c.local_get(cp); c.i32_const(b'A' as i32); c.op(0x4f); c.local_get(cp); c.i32_const(b'Z' as i32); c.op(0x4d); c.op(0x71); c.op(0x72);
    c.local_get(cp); c.i32_const(b'_' as i32); c.op(0x46); c.op(0x72);
    c.local_set(is_word);
    c.i32_const(0); c.local_set(matched);
    c.i32_const(0); c.local_set(ci);
    let cl_o = c.block();
    let cl_l = c.loop_();
    c.local_get(ci); c.local_get(ic); c.op(0x4f); c.br_if(cl_o);
    c.local_get(cdata); c.local_get(ib); c.local_get(ci); c.op(0x6a); c.i32_const(4); c.op(0x74); c.op(0x6a); c.local_set(cptr);
    c.local_get(cptr); c.i32_load(0); c.local_set(ckind);
    c.local_get(ckind); c.op(0x45);
    c.if_(); c.local_get(cp); c.local_get(cptr); c.i32_load(4); c.op(0x46); c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end(); c.end();
    c.local_get(ckind); c.i32_const(1); c.op(0x46);
    c.if_();
    c.local_get(cp); c.local_get(cptr); c.i32_load(4); c.op(0x4f);
    c.local_get(cp); c.local_get(cptr); c.i32_load(8); c.op(0x4d); c.op(0x71);
    c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end();
    c.end();
    c.local_get(ckind); c.i32_const(2); c.op(0x46); c.if_(); c.local_get(is_digit); c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end(); c.end();
    c.local_get(ckind); c.i32_const(3); c.op(0x46); c.if_(); c.local_get(is_word); c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end(); c.end();
    c.local_get(ckind); c.i32_const(4); c.op(0x46); c.if_(); c.local_get(cp); c.call(ids.is_ws_cp); c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end(); c.end();
    c.local_get(ckind); c.i32_const(5); c.op(0x46); c.if_(); c.local_get(is_digit); c.op(0x45); c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end(); c.end();
    c.local_get(ckind); c.i32_const(6); c.op(0x46); c.if_(); c.local_get(is_word); c.op(0x45); c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end(); c.end();
    c.local_get(ckind); c.i32_const(7); c.op(0x46); c.if_(); c.local_get(cp); c.call(ids.is_ws_cp); c.op(0x45); c.if_(); c.i32_const(1); c.local_set(matched); c.br(cl_o); c.end(); c.end();
    c.local_get(ci); c.i32_const(1); c.op(0x6a); c.local_set(ci);
    c.br(cl_l);
    c.end();
    c.end();
    c.local_get(ia); c.if_(); c.local_get(matched); c.op(0x45); c.local_set(matched); c.end();
    c.local_get(matched);
    c.if_();
    c.local_get(pos); c.local_get(w); c.op(0x6a); c.local_set(pos);
    c.local_get(pc); c.i32_const(1); c.op(0x6a); c.local_set(pc);
    c.br(main_lp);
    c.end();
    c.end();
    c.br(fail_lbl);
    c.end();
    // 3: Start (^)
    c.local_get(iop); c.i32_const(3); c.op(0x46);
    c.if_();
    c.local_get(pos); c.op(0x45);
    c.if_(); c.local_get(pc); c.i32_const(1); c.op(0x6a); c.local_set(pc); c.br(main_lp); c.end();
    c.br(fail_lbl);
    c.end();
    // 4: End ($)
    c.local_get(iop); c.i32_const(4); c.op(0x46);
    c.if_();
    c.local_get(pos); c.local_get(tlen); c.op(0x46);
    c.if_(); c.local_get(pc); c.i32_const(1); c.op(0x6a); c.local_set(pc); c.br(main_lp); c.end();
    c.br(fail_lbl);
    c.end();
    // 5: Save(ia)
    c.local_get(iop); c.i32_const(5); c.op(0x46);
    c.if_();
    c.local_get(undo_top); c.i32_const(8192); c.op(0x49);
    c.if_();
    c.i32_const(undo_base); c.local_get(undo_top); c.i32_const(3); c.op(0x74); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.local_get(ia); c.i32_store(0);
    c.local_get(p); c.i32_const(saves_base); c.local_get(ia); c.i32_const(2); c.op(0x74); c.op(0x6a); c.i32_load(0); c.i32_store(4);
    c.local_get(undo_top); c.i32_const(1); c.op(0x6a); c.local_set(undo_top);
    c.end();
    c.i32_const(saves_base); c.local_get(ia); c.i32_const(2); c.op(0x74); c.op(0x6a); c.local_get(pos); c.i32_store(0);
    c.local_get(pc); c.i32_const(1); c.op(0x6a); c.local_set(pc);
    c.br(main_lp);
    c.end();
    // 6: Split(ia, ib)
    c.local_get(iop); c.i32_const(6); c.op(0x46);
    c.if_();
    c.local_get(bt_top); c.i32_const(4096); c.op(0x49);
    c.if_();
    c.i32_const(bt_base); c.local_get(bt_top); c.i32_const(12); c.op(0x6c); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.local_get(ib); c.i32_store(0);
    c.local_get(p); c.local_get(pos); c.i32_store(4);
    c.local_get(p); c.local_get(undo_top); c.i32_store(8);
    c.local_get(bt_top); c.i32_const(1); c.op(0x6a); c.local_set(bt_top);
    c.end();
    c.local_get(ia); c.local_set(pc);
    c.br(main_lp);
    c.end();
    // 7: Jmp(ia)
    c.local_get(iop); c.i32_const(7); c.op(0x46);
    c.if_(); c.local_get(ia); c.local_set(pc); c.br(main_lp); c.end();
    // 8: Match
    c.local_get(pos); c.return_();
    c.end(); // fail_lbl

    // Backtrack
    c.local_get(bt_top); c.op(0x45);
    c.if_(); c.i32_const(-1); c.return_(); c.end();
    c.local_get(bt_top); c.i32_const(1); c.op(0x6b); c.local_tee(bt_top);
    c.i32_const(12); c.op(0x6c); c.i32_const(bt_base); c.op(0x6a); c.local_set(p);
    c.local_get(p); c.i32_load(0); c.local_set(pc);
    c.local_get(p); c.i32_load(4); c.local_set(pos);
    c.local_get(p); c.i32_load(8); c.local_set(target_undo);
    let u_o = c.block();
    let u_l = c.loop_();
    c.local_get(undo_top); c.local_get(target_undo); c.op(0x4d); c.br_if(u_o);
    c.local_get(undo_top); c.i32_const(1); c.op(0x6b); c.local_tee(undo_top);
    c.i32_const(3); c.op(0x74); c.i32_const(undo_base); c.op(0x6a); c.local_set(p);
    c.i32_const(saves_base); c.local_get(p); c.i32_load(0); c.i32_const(2); c.op(0x74); c.op(0x6a);
    c.local_get(p); c.i32_load(4); c.i32_store(0);
    c.br(u_l);
    c.end();
    c.end();
    c.br(main_lp);
    c.end();
    c.i32_const(-1);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// re_find_from(tptr, tlen, start_byte) -> i32 (end_byte >= 0, -1 no match, -2 step limit).
/// Populates saves[0]=match_start, saves[1]=match_end, saves[2..]=groups.
fn gen_re_find_from(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (tptr, tlen, start) = (0u32, 1u32, 2u32);
    let pos = c.local(Vt::I32);
    let r = c.local(Vt::I32);
    let w = c.local(Vt::I32);
    let _ = d;
    c.local_get(start); c.local_set(pos);
    let lp = c.loop_();
    c.local_get(tptr); c.local_get(tlen); c.local_get(pos);
    c.call(ids.re_exec_at); c.local_set(r);
    c.local_get(r); c.i32_const(-2); c.op(0x46); c.if_(); c.i32_const(-2); c.return_(); c.end();
    c.local_get(r); c.i32_const(0); c.op(0x4e); c.if_(); c.local_get(r); c.return_(); c.end();
    c.local_get(pos); c.local_get(tlen); c.op(0x4f); c.if_(); c.i32_const(-1); c.return_(); c.end();
    c.local_get(tptr); c.local_get(pos); c.local_get(tlen); c.call(ids.utf8_len); c.local_set(w);
    c.local_get(pos); c.local_get(w); c.op(0x6a); c.local_set(pos);
    c.br(lp);
    c.end();
    c.i32_const(-1);
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32], vec![Vt::I32], c)
}

/// re_replace_str(text: i64, repl: i64, out_err_ptr: i32) -> i64.
fn gen_re_replace_str(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (text_s, repl_s, err_out) = (0u32, 1u32, 2u32);
    let st = d.re_state_abs as i32;
    let saves_base = d.heap_end as i32 + 114688;
    let tptr = c.local(Vt::I32);
    let tlen = c.local(Vt::I32);
    let rptr = c.local(Vt::I32);
    let rlen = c.local(Vt::I32);
    let hdr = c.local(Vt::I32);
    let pos = c.local(Vt::I32);
    let mstart = c.local(Vt::I32);
    let mend = c.local(Vt::I32);
    let i = c.local(Vt::I32);
    let ri = c.local(Vt::I32);
    let ch = c.local(Vt::I32);
    let grp = c.local(Vt::I32);
    let gs = c.local(Vt::I32);
    let ge = c.local(Vt::I32);
    let ngroups = c.local(Vt::I32);
    let w = c.local(Vt::I32);

    c.local_get(err_out); c.i32_const(0); c.i32_store(0);
    c.local_get(text_s); c.op(0xa7); c.local_set(tptr);
    c.local_get(text_s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(tlen);
    c.local_get(repl_s); c.op(0xa7); c.local_set(rptr);
    c.local_get(repl_s); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(rlen);
    c.i32_const(st); c.i32_load(12); c.local_set(ngroups);

    c.i32_const(16); c.call(ids.alloc); c.local_set(hdr);
    c.local_get(hdr); c.i32_const(0); c.i32_store(0);
    c.local_get(hdr); c.i32_const(0); c.i32_store(4);
    c.local_get(hdr); c.i32_const(0); c.i32_store(8);

    c.i32_const(0); c.local_set(pos);
    let done = c.block();
    let lp = c.loop_();
    c.local_get(tptr); c.local_get(tlen); c.local_get(pos);
    c.call(ids.re_find_from); c.local_set(mend);
    c.local_get(mend); c.i32_const(-2); c.op(0x46);
    c.if_(); c.local_get(err_out); c.i32_const(2); c.i32_store(0); c.i64_const(0); c.return_(); c.end();
    c.local_get(mend); c.i32_const(0); c.op(0x48); c.br_if(done);
    c.i32_const(saves_base); c.i32_load(0); c.local_set(mstart);

    // Emit text[pos..mstart]
    c.local_get(pos); c.local_set(i);
    let p1o = c.block();
    let p1l = c.loop_();
    c.local_get(i); c.local_get(mstart); c.op(0x4f); c.br_if(p1o);
    c.local_get(hdr); c.local_get(tptr); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.call(ids.buf_push_byte);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(p1l);
    c.end();
    c.end();

    // Expand replacement ($0-$9, $$)
    c.i32_const(0); c.local_set(ri);
    let rpo = c.block();
    let rpl = c.loop_();
    c.local_get(ri); c.local_get(rlen); c.op(0x4f); c.br_if(rpo);
    c.local_get(rptr); c.local_get(ri); c.op(0x6a); c.i32_load8_u(0); c.local_set(ch);
    c.local_get(ch); c.i32_const(b'$' as i32); c.op(0x46);
    c.local_get(ri); c.i32_const(1); c.op(0x6a); c.local_get(rlen); c.op(0x49); c.op(0x71);
    c.if_();
    c.local_get(rptr); c.local_get(ri); c.op(0x6a); c.i32_load8_u(1); c.local_set(ch);
    c.local_get(ch); c.i32_const(b'$' as i32); c.op(0x46);
    c.if_();
    c.local_get(hdr); c.i32_const(b'$' as i32); c.call(ids.buf_push_byte);
    c.local_get(ri); c.i32_const(2); c.op(0x6a); c.local_set(ri);
    c.br(rpl);
    c.end();
    c.local_get(ch); c.i32_const(b'0' as i32); c.op(0x4f);
    c.local_get(ch); c.i32_const(b'9' as i32); c.op(0x4d); c.op(0x71);
    c.if_();
    c.local_get(ch); c.i32_const(b'0' as i32); c.op(0x6b); c.local_set(grp);
    c.local_get(grp); c.local_get(ngroups); c.op(0x4d);
    c.if_();
    c.i32_const(saves_base); c.local_get(grp); c.i32_const(1); c.op(0x74); c.i32_const(2); c.op(0x74); c.op(0x6a); c.local_tee(i); c.i32_load(0); c.local_set(gs);
    c.local_get(i); c.i32_load(4); c.local_set(ge);
    c.local_get(gs); c.i32_const(0); c.op(0x4e);
    c.local_get(ge); c.local_get(gs); c.op(0x4e); c.op(0x71);
    c.if_();
    c.local_get(gs); c.local_set(i);
    let go = c.block();
    let gl = c.loop_();
    c.local_get(i); c.local_get(ge); c.op(0x4f); c.br_if(go);
    c.local_get(hdr); c.local_get(tptr); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.call(ids.buf_push_byte);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(gl);
    c.end();
    c.end();
    c.end();
    c.end();
    c.local_get(ri); c.i32_const(2); c.op(0x6a); c.local_set(ri);
    c.br(rpl);
    c.end();
    c.local_get(hdr); c.i32_const(b'$' as i32); c.call(ids.buf_push_byte);
    c.local_get(ri); c.i32_const(1); c.op(0x6a); c.local_set(ri);
    c.br(rpl);
    c.end();
    c.local_get(hdr); c.local_get(ch); c.call(ids.buf_push_byte);
    c.local_get(ri); c.i32_const(1); c.op(0x6a); c.local_set(ri);
    c.br(rpl);
    c.end();
    c.end();

    // Advance past match (if zero-width, emit 1 char to guarantee progress)
    c.local_get(mend); c.local_get(mstart); c.op(0x46);
    c.if_();
    c.local_get(mstart); c.local_get(tlen); c.op(0x4f); c.br_if(done);
    c.local_get(tptr); c.local_get(mstart); c.local_get(tlen); c.call(ids.utf8_len); c.local_set(w);
    c.i32_const(0); c.local_set(i);
    let zo = c.block();
    let zl = c.loop_();
    c.local_get(i); c.local_get(w); c.op(0x4f); c.br_if(zo);
    c.local_get(hdr); c.local_get(tptr); c.local_get(mstart); c.op(0x6a); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.call(ids.buf_push_byte);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(zl);
    c.end();
    c.end();
    c.local_get(mstart); c.local_get(w); c.op(0x6a); c.local_set(pos);
    c.else_();
    c.local_get(mend); c.local_set(pos);
    c.end();
    c.br(lp);
    c.end();
    c.end();

    // Emit remainder text[pos..tlen]
    c.local_get(pos); c.local_set(i);
    let tail_o = c.block();
    let tail_l = c.loop_();
    c.local_get(i); c.local_get(tlen); c.op(0x4f); c.br_if(tail_o);
    c.local_get(hdr); c.local_get(tptr); c.local_get(i); c.op(0x6a); c.i32_load8_u(0); c.call(ids.buf_push_byte);
    c.local_get(i); c.i32_const(1); c.op(0x6a); c.local_set(i);
    c.br(tail_l);
    c.end();
    c.end();

    c.local_get(hdr); c.i32_load(8); c.op(0xad);
    c.local_get(hdr); c.i32_load(0); c.op(0xad);
    c.i64_const(32); c.op(0x86); c.op(0x84);
    m.add_func(vec![Vt::I64, Vt::I64, Vt::I32], vec![Vt::I64], c)
}

fn gen_fail_msg(m: &mut ModuleBuilder, d: &DataLayout, ids: Ids) -> u32 {
    let mut c = Code::new(3);
    let (line, ptr, len) = (0u32, 1u32, 2u32);
    let (pp, pl) = d.strs["error: runtime error at line "];
    c.i32_const(pp as i32);
    c.i32_const(pl as i32);
    c.i32_const(2);
    c.call(ids.write);
    c.i32_const(d.numbuf_abs as i32);
    c.local_get(line);
    c.op(0xac);
    c.call(ids.itoa);
    c.i32_const(2);
    c.call(ids.write);
    let (cp, cl) = d.strs[": "];
    c.i32_const(cp as i32);
    c.i32_const(cl as i32);
    c.i32_const(2);
    c.call(ids.write);
    c.local_get(ptr);
    c.local_get(len);
    c.i32_const(2);
    c.call(ids.write);
    let (np, nl) = d.strs["\n"];
    c.i32_const(np as i32);
    c.i32_const(nl as i32);
    c.i32_const(2);
    c.call(ids.write);
    c.unreachable();
    m.add_func(vec![Vt::I32, Vt::I32, Vt::I32], vec![], c)
}

// ---------------------------------------------------------------------------
// Emit helpers shared by the interpreter handlers
// ---------------------------------------------------------------------------

fn emit_pop(c: &mut Code, sp: u32, tag: u32, val: u32, addr: u32) {
    c.local_get(sp);
    c.i32_const(1);
    c.op(0x6b);
    c.local_tee(sp);
    c.i32_const(4);
    c.op(0x74);
    c.i32_const(STACK_BASE as i32);
    c.op(0x6a);
    c.local_tee(addr);
    c.i32_load(0);
    c.local_set(tag);
    c.local_get(addr);
    c.i64_load(8);
    c.local_set(val);
}

fn emit_pop2(c: &mut Code, sp: u32, tag: u32, val: u32, tag2: u32, val2: u32, addr: u32) {
    emit_pop(c, sp, tag, val, addr);
    c.local_get(tag);
    c.local_set(tag2);
    c.local_get(val);
    c.local_set(val2);
    emit_pop(c, sp, tag, val, addr);
}

fn emit_fail(c: &mut Code, d: &DataLayout, ids: Ids, line: u32, msg: &str) {
    let (mp, ml) = d.msg(msg);
    if let Some(u) = c.unwind {
        c.local_get(line);
        c.global_set(G_THROW_LINE);
        c.i64_const(pack(mp, ml));
        c.global_set(G_THROW_VAL);
        c.br(u);
    } else {
        c.local_get(line);
        c.i32_const(mp as i32);
        c.i32_const(ml as i32);
        c.call(ids.fail_msg);
        c.unreachable();
    }
}

fn emit_push(
    c: &mut Code,
    d: &DataLayout,
    ids: Ids,
    line: u32,
    sp: u32,
    tag: u32,
    val: u32,
    addr: u32,
) {
    c.local_get(sp);
    c.i32_const(STACK_SLOTS as i32);
    c.op(0x4f);
    c.if_();
    emit_fail(c, d, ids, line, "operand stack overflow");
    c.end();
    c.local_get(sp);
    c.i32_const(4);
    c.op(0x74);
    c.i32_const(STACK_BASE as i32);
    c.op(0x6a);
    c.local_tee(addr);
    c.local_get(tag);
    c.i32_store(0);
    c.local_get(addr);
    c.local_get(val);
    c.i64_store(8);
    c.local_get(sp);
    c.i32_const(1);
    c.op(0x6a);
    c.local_set(sp);
}

/// Leave `tag_local is int or float` on the WASM stack.
fn emit_is_num(c: &mut Code, tag_local: u32) {
    c.local_get(tag_local);
    c.i32_const(T_INT);
    c.op(0x46);
    c.local_get(tag_local);
    c.i32_const(T_FLOAT);
    c.op(0x46);
    c.op(0x72);
}

/// `dest = tag_local == int ? convert(val_local) : reinterpret(val_local)`.
fn emit_to_f64(c: &mut Code, tag_local: u32, val_local: u32, dest: u32) {
    c.local_get(tag_local);
    c.i32_const(T_INT);
    c.op(0x46);
    c.if_();
    c.local_get(val_local);
    c.op(0xb9);
    c.local_set(dest);
    c.else_();
    c.local_get(val_local);
    c.op(0xbf);
    c.local_set(dest);
    c.end();
}

// ---------------------------------------------------------------------------
// The interpreter: one WASM function running the flattened bytecode
// ---------------------------------------------------------------------------

struct Interp<'a> {
    c: Code,
    d: &'a DataLayout,
    ids: Ids,
    ip: u32,
    base: u32,
    sp: u32,
    lsp: u32,
    fp: u32,
    op: u32,
    a: u32,
    b: u32,
    line: u32,
    addr: u32,
    tag: u32,
    val: u32,
    tag2: u32,
    val2: u32,
    tmp: u32,
    idx: u32,
    n: u32,
    k: u32,
    f: u32,
    g: u32,
}

impl<'a> Interp<'a> {
    fn new(d: &'a DataLayout, ids: Ids) -> Interp<'a> {
        let mut c = Code::new(0);
        let ip = c.local(Vt::I32);
        let base = c.local(Vt::I32);
        let sp = c.local(Vt::I32);
        let lsp = c.local(Vt::I32);
        let fp = c.local(Vt::I32);
        let op = c.local(Vt::I32);
        let a = c.local(Vt::I32);
        let b = c.local(Vt::I32);
        let line = c.local(Vt::I32);
        let addr = c.local(Vt::I32);
        let tag = c.local(Vt::I32);
        let val = c.local(Vt::I64);
        let tag2 = c.local(Vt::I32);
        let val2 = c.local(Vt::I64);
        let tmp = c.local(Vt::I32);
        let idx = c.local(Vt::I32);
        let n = c.local(Vt::I32);
        let k = c.local(Vt::I32);
        let f = c.local(Vt::F64);
        let g = c.local(Vt::F64);
        Interp {
            c,
            d,
            ids,
            ip,
            base,
            sp,
            lsp,
            fp,
            op,
            a,
            b,
            line,
            addr,
            tag,
            val,
            tag2,
            val2,
            tmp,
            idx,
            n,
            k,
            f,
            g,
        }
    }

    fn pop(&mut self) {
        emit_pop(&mut self.c, self.sp, self.tag, self.val, self.addr);
    }

    fn pop2(&mut self) {
        emit_pop2(
            &mut self.c,
            self.sp,
            self.tag,
            self.val,
            self.tag2,
            self.val2,
            self.addr,
        );
    }

    fn push(&mut self) {
        emit_push(
            &mut self.c,
            self.d,
            self.ids,
            self.line,
            self.sp,
            self.tag,
            self.val,
            self.addr,
        );
    }

    fn push_const(&mut self, tag: i32, val: i64) {
        self.c.i32_const(tag);
        self.c.local_set(self.tag);
        self.c.i64_const(val);
        self.c.local_set(self.val);
        self.push();
    }


    // ---- fetch ----

    fn fetch(&mut self) {
        let (c, ip, op, a, b, line, addr, instr_abs) = (
            &mut self.c,
            self.ip,
            self.op,
            self.a,
            self.b,
            self.line,
            self.addr,
            self.d.instr_abs,
        );
        c.local_get(ip);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(instr_abs as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(op);
        c.local_get(addr);
        c.i32_load(4);
        c.local_set(a);
        c.local_get(addr);
        c.i32_load(8);
        c.local_set(b);
        c.local_get(addr);
        c.i32_load(12);
        c.local_set(line);
        c.local_get(ip);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(ip);
    }

    // ---- handlers ----

    fn h_const(&mut self) {
        let (a, addr, tag, val) = (self.a, self.addr, self.tag, self.val);
        let consts_abs = self.d.consts_abs;
        let c = &mut self.c;
        c.local_get(a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(consts_abs as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        self.push();
    }

    fn h_pop(&mut self) {
        let (c, sp) = (&mut self.c, self.sp);
        c.local_get(sp);
        c.i32_const(0);
        c.op(0x4a);
        c.if_();
        c.local_get(sp);
        c.i32_const(1);
        c.op(0x6b);
        c.local_set(sp);
        c.end();
    }

    fn h_get_global(&mut self) {
        let (a, addr, tag, val) = (self.a, self.addr, self.tag, self.val);
        let (d, ids, line) = (self.d, self.ids, self.line);
        let globals_abs = d.globals_abs;
        let c = &mut self.c;
        c.local_get(a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(globals_abs as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.i32_const(T_UNDEF);
        c.op(0x46);
        c.if_();
        emit_fail(c, d, ids, line, "undefined variable");
        c.end();
        c.local_get(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        self.push();
    }

    fn h_set_global(&mut self) {
        self.pop();
        let (a, addr, tag, val) = (self.a, self.addr, self.tag, self.val);
        let globals_abs = self.d.globals_abs;
        let c = &mut self.c;
        c.local_get(a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(globals_abs as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.local_get(tag);
        c.i32_store(0);
        c.local_get(addr);
        c.local_get(val);
        c.i64_store(8);
    }

    fn h_get_local(&mut self) {
        let (a, base, addr, tag, val) = (self.a, self.base, self.addr, self.tag, self.val);
        let c = &mut self.c;
        c.local_get(base);
        c.local_get(a);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(LOCALS_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        self.push();
    }

    fn h_set_local(&mut self) {
        self.pop();
        let (a, base, addr, tag, val) = (self.a, self.base, self.addr, self.tag, self.val);
        let c = &mut self.c;
        c.local_get(base);
        c.local_get(a);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(LOCALS_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.local_get(tag);
        c.i32_store(0);
        c.local_get(addr);
        c.local_get(val);
        c.i64_store(8);
    }

    /// Integer / float binary op (no string case).
    fn h_bin_num(&mut self, iop: u8, fop: u8, msg: &str) {
        self.pop2();
        let (tag, tag2, val, val2, f, g) =
            (self.tag, self.tag2, self.val, self.val2, self.f, self.g);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.op(0x71);
        c.if_();
        c.local_get(val);
        c.local_get(val2);
        c.op(iop);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        emit_is_num(c, tag);
        emit_is_num(c, tag2);
        c.op(0x71);
        c.if_();
        emit_to_f64(c, tag, val, f);
        emit_to_f64(c, tag2, val2, g);
        c.local_get(f);
        c.local_get(g);
        c.op(fop);
        c.op(0xbd);
        c.local_set(val);
        c.i32_const(T_FLOAT);
        c.local_set(tag);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, msg);
        c.end();
        c.end();
        self.push();
    }

    fn h_add(&mut self) {
        self.pop2();
        let (tag, tag2, val, val2, f, g) =
            (self.tag, self.tag2, self.val, self.val2, self.f, self.g);
        let c = &mut self.c;
        // int + int
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.op(0x71);
        c.if_();
        c.local_get(val);
        c.local_get(val2);
        c.op(0x7c);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        // numeric mix
        emit_is_num(c, tag);
        emit_is_num(c, tag2);
        c.op(0x71);
        c.if_();
        emit_to_f64(c, tag, val, f);
        emit_to_f64(c, tag2, val2, g);
        c.local_get(f);
        c.local_get(g);
        c.op(0xa0);
        c.op(0xbd);
        c.local_set(val);
        c.i32_const(T_FLOAT);
        c.local_set(tag);
        c.else_();
        // string + any / any + string (matches VM display coercion; enables f-strings)
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x46);
        c.op(0x72);
        c.if_();
        c.local_get(tag);
        c.local_get(val);
        c.call(self.ids.str_of);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(self.ids.str_of);
        c.call(self.ids.concat);
        c.local_set(val);
        c.i32_const(T_STR);
        c.local_set(tag);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "unsupported operand types");
        c.end();
        c.end();
        c.end();
        self.push();
    }

    fn h_div(&mut self) {
        self.pop2();
        let (tag, tag2, val, val2, f, g) =
            (self.tag, self.tag2, self.val, self.val2, self.f, self.g);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.op(0x71);
        c.if_();
        c.local_get(val2);
        c.op(0x50);
        c.if_();
        emit_fail(c, self.d, self.ids, self.line, "division by zero");
        c.end();
        c.local_get(val);
        c.i64_const(i64::MIN);
        c.op(0x51);
        c.local_get(val2);
        c.i64_const(-1);
        c.op(0x51);
        c.op(0x71);
        c.if_();
        emit_fail(c, self.d, self.ids, self.line, "division overflow");
        c.end();
        c.local_get(val);
        c.local_get(val2);
        c.op(0x7f);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        emit_is_num(c, tag);
        emit_is_num(c, tag2);
        c.op(0x71);
        c.if_();
        emit_to_f64(c, tag, val, f);
        emit_to_f64(c, tag2, val2, g);
        c.local_get(f);
        c.local_get(g);
        c.op(0xa3);
        c.op(0xbd);
        c.local_set(val);
        c.i32_const(T_FLOAT);
        c.local_set(tag);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "unsupported operand types");
        c.end();
        c.end();
        self.push();
    }

    fn h_mod(&mut self) {
        self.pop2();
        let (tag, tag2, val, val2, f, g) =
            (self.tag, self.tag2, self.val, self.val2, self.f, self.g);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.op(0x71);
        c.if_();
        c.local_get(val2);
        c.op(0x50);
        c.if_();
        emit_fail(c, self.d, self.ids, self.line, "modulo by zero");
        c.end();
        c.local_get(val);
        c.local_get(val2);
        c.op(0x81);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        emit_is_num(c, tag);
        emit_is_num(c, tag2);
        c.op(0x71);
        c.if_();
        emit_to_f64(c, tag, val, f);
        emit_to_f64(c, tag2, val2, g);
        // f - trunc(f / g) * g
        c.local_get(f);
        c.local_get(f);
        c.local_get(g);
        c.op(0xa3);
        c.op(0x9d);
        c.local_get(g);
        c.op(0xa2);
        c.op(0xa1);
        c.op(0xbd);
        c.local_set(val);
        c.i32_const(T_FLOAT);
        c.local_set(tag);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "unsupported operand types");
        c.end();
        c.end();
        self.push();
    }

    fn h_neg(&mut self) {
        self.pop();
        let (tag, val) = (self.tag, self.val);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.i64_const(0);
        c.local_get(val);
        c.op(0x7d);
        c.local_set(val);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.op(0xbf);
        c.op(0x9a);
        c.op(0xbd);
        c.local_set(val);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "unsupported operand types");
        c.end();
        c.end();
        self.push();
    }

    fn h_not(&mut self) {
        self.pop();
        let (tag, val, ids) = (self.tag, self.val, self.ids);
        let c = &mut self.c;
        c.local_get(tag);
        c.local_get(val);
        c.call(ids.truthy);
        c.op(0x45);
        c.op(0xad);
        c.local_set(val);
        c.i32_const(T_BOOL);
        c.local_set(tag);
        self.push();
    }

    fn h_bitop(&mut self, iop: u8, msg: &str) {
        self.pop2();
        let (tag, tag2, val, val2) = (self.tag, self.tag2, self.val, self.val2);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.op(0x71);
        c.if_();
        c.local_get(val);
        c.local_get(val2);
        c.op(iop);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, msg);
        c.end();
        self.push();
    }

    fn h_bitnot(&mut self) {
        self.pop();
        let (tag, val) = (self.tag, self.val);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.i64_const(-1);
        c.op(0x85);
        c.local_set(val);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "unsupported operand types");
        c.end();
        self.push();
    }

    fn h_eq(&mut self, negate: bool) {
        self.pop2();
        let (tag, tag2, val, val2, ids) = (self.tag, self.tag2, self.val, self.val2, self.ids);
        let c = &mut self.c;
        c.local_get(tag);
        c.local_get(val);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.eqv);
        if negate {
            c.op(0x45);
        }
        c.op(0xad);
        c.local_set(val);
        c.i32_const(T_BOOL);
        c.local_set(tag);
        self.push();
    }

    fn h_cmp(&mut self, test: u8, rhs: i32) {
        self.pop2();
        let (tag, tag2, val, val2, ids) = (self.tag, self.tag2, self.val, self.val2, self.ids);
        let c = &mut self.c;
        c.local_get(tag);
        c.local_get(val);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.cmpv);
        c.global_get(G_THROWING);
        c.if_();
        c.i32_const(0);
        c.global_set(G_THROWING);
        c.local_get(self.line);
        c.global_set(G_THROW_LINE);
        let u = c.unwind.expect("unwind label set in run");
        c.br(u);
        c.end();
        c.i32_const(rhs);
        c.op(test);
        c.op(0xad);
        c.local_set(val);
        c.i32_const(T_BOOL);
        c.local_set(tag);
        self.push();
    }

    fn h_jump(&mut self) {
        let (c, a, ip) = (&mut self.c, self.a, self.ip);
        c.local_get(a);
        c.local_set(ip);
    }

    fn h_jump_if(&mut self, jump_if_true: bool) {
        self.pop();
        let (tag, val, a, ip, ids) = (self.tag, self.val, self.a, self.ip, self.ids);
        let c = &mut self.c;
        c.local_get(tag);
        c.local_get(val);
        c.call(ids.truthy);
        if !jump_if_true {
            c.op(0x45);
        }
        c.if_();
        c.local_get(a);
        c.local_set(ip);
        c.end();
    }

    fn h_call(&mut self) {
        let (sp, a, idx, addr, tag, val) =
            (self.sp, self.a, self.idx, self.addr, self.tag, self.val);
        let (d, ids, line) = (self.d, self.ids, self.line);
        {
            let c = &mut self.c;
            // idx = sp - argc - 1
            c.local_get(sp);
            c.local_get(a);
            c.i32_const(1);
            c.op(0x6a);
            c.op(0x6b);
            c.local_set(idx);
            c.local_get(idx);
            c.i32_const(0);
            c.op(0x48);
            c.if_();
            emit_fail(c, d, ids, line, "value is not callable");
            c.end();
            // callee tag / payload
            c.local_get(idx);
            c.i32_const(4);
            c.op(0x74);
            c.i32_const(STACK_BASE as i32);
            c.op(0x6a);
            c.local_tee(addr);
            c.i32_load(0);
            c.local_set(tag);
            c.local_get(addr);
            c.i64_load(8);
            c.local_set(val);
            c.local_get(tag);
            c.i32_const(T_FUNCTION);
            c.op(0x46);
            c.local_get(tag);
            c.i32_const(T_CLOSURE);
            c.op(0x46);
            c.op(0x72);
            c.if_();
        }
        self.h_call_user();
        {
            let c = &mut self.c;
            c.else_();
            c.local_get(tag);
            c.i32_const(T_BUILTIN);
            c.op(0x46);
            c.if_();
        }
        self.h_call_builtin();
        {
            let c = &mut self.c;
            c.else_();
            emit_fail(c, d, ids, line, "value is not callable");
            c.end();
            c.end();
        }
    }

    /// User-function / closure call path: push a frame, copy args + captures,
    /// and jump into the callee chunk.
    fn h_call_user(&mut self) {
        let (sp, a, b, idx, addr, tag, val, tmp, n, k, ip, base, lsp, fp) = (
            self.sp, self.a, self.b, self.idx, self.addr, self.tag, self.val, self.tmp, self.n,
            self.k, self.ip, self.base, self.lsp, self.fp,
        );
        let (d, ids, line) = (self.d, self.ids, self.line);
        let c = &mut self.c;
        // Resolve chunk_idx -> k, ncap -> tmp, caps_ptr -> b
        c.local_get(tag);
        c.i32_const(T_CLOSURE);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.op(0xa7);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(k);
        c.local_get(addr);
        c.i32_load(4);
        c.local_set(tmp);
        c.local_get(addr);
        c.i32_load(8);
        c.local_set(b);
        c.else_();
        c.local_get(val);
        c.op(0xa7);
        c.local_set(k);
        c.i32_const(0);
        c.local_set(tmp);
        c.i32_const(0);
        c.local_set(b);
        c.end();
        // n = chunk table entry for the callee
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(d.chunk_abs as i32);
        c.op(0x6a);
        c.local_set(n);
        // arity check
        c.local_get(n);
        c.i32_load(8);
        c.local_get(a);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        // frame depth check
        c.local_get(fp);
        c.i32_const(FRAME_SLOTS as i32);
        c.op(0x4f);
        c.if_();
        emit_fail(c, d, ids, line, "call depth exceeded");
        c.end();
        // slots = max(nlocals, argc + ncap) -> k
        c.local_get(a);
        c.local_get(tmp);
        c.op(0x6a);
        c.local_set(k);
        c.local_get(n);
        c.i32_load(4);
        c.local_get(k);
        c.op(0x4a);
        c.if_();
        c.local_get(n);
        c.i32_load(4);
        c.local_set(k);
        c.end();
        // locals area overflow check BEFORE writing any local slot
        c.local_get(lsp);
        c.local_get(k);
        c.op(0x6a);
        c.i32_const(LOCAL_SLOTS as i32);
        c.op(0x4a);
        c.if_();
        emit_fail(c, d, ids, line, "call depth exceeded");
        c.end();
        // save frame {ip, base}
        c.i32_const(FRAMES_BASE as i32);
        c.local_get(fp);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.local_get(ip);
        c.i32_store(0);
        c.local_get(addr);
        c.local_get(base);
        c.i32_store(4);
        c.local_get(fp);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(fp);
        // base = lsp
        c.local_get(lsp);
        c.local_set(base);
        // move args: memory.copy(LOCALS_BASE + base*16, STACK_BASE + (idx+1)*16, argc*16)
        c.i32_const(LOCALS_BASE as i32);
        c.local_get(base);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.i32_const(STACK_BASE as i32);
        c.local_get(idx);
        c.i32_const(1);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_get(a);
        c.i32_const(4);
        c.op(0x74);
        c.memory_copy();
        // copy captures after args when calling a closure
        c.local_get(tmp);
        c.i32_const(0);
        c.op(0x4a);
        c.if_();
        c.i32_const(LOCALS_BASE as i32);
        c.local_get(base);
        c.local_get(a);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_get(b);
        c.local_get(tmp);
        c.i32_const(4);
        c.op(0x74);
        c.memory_copy();
        c.end();
        // nil-fill the remaining locals: base + a + tmp .. base + k
        c.i32_const(LOCALS_BASE as i32);
        c.local_get(base);
        c.local_get(a);
        c.op(0x6a);
        c.local_get(tmp);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.i32_const(0);
        c.local_get(k);
        c.local_get(a);
        c.op(0x6b);
        c.local_get(tmp);
        c.op(0x6b);
        c.i32_const(4);
        c.op(0x74);
        c.memory_fill();
        // lsp = base + slots
        c.local_get(base);
        c.local_get(k);
        c.op(0x6a);
        c.local_set(lsp);
        // sp = idx
        c.local_get(idx);
        c.local_set(sp);
        // ip = chunk start
        c.local_get(n);
        c.i32_load(0);
        c.local_set(ip);
    }

    /// Builtin call path: only the WASM backend's supported builtins.
    fn h_call_builtin(&mut self) {
        let (sp, a, idx, addr, tag, tag2, val2, tmp) = (
            self.sp, self.a, self.idx, self.addr, self.tag, self.tag2, self.val2, self.tmp,
        );
        let b = self.b;
        let (d, ids, line, val) = (self.d, self.ids, self.line, self.val);
        let (n, k) = (self.n, self.k);
        let c = &mut self.c;
        // default result: nil
        c.i32_const(T_NIL);
        c.local_set(tag2);
        c.i64_const(0);
        c.local_set(val2);
        // tmp = builtin id
        c.local_get(val);
        c.op(0xa7);
        c.local_set(tmp);
        let done = c.block();
        let bid = |n: &str| builtin_id(n).expect("builtin id") as i32;
        let packed = |k: &str| -> i64 {
            let (o, l) = d.strs[k];
            pack(o, l)
        };
        let load_arg = |c: &mut Code, off: i32, t: u32, v: u32| {
            c.local_get(idx);
            c.i32_const(off);
            c.op(0x6a);
            c.i32_const(4);
            c.op(0x74);
            c.i32_const(STACK_BASE as i32);
            c.op(0x6a);
            c.local_tee(addr);
            c.i32_load(0);
            c.local_set(t);
            c.local_get(addr);
            c.i64_load(8);
            c.local_set(v);
        };
        // ---- print ----
        c.local_get(tmp);
        c.i32_const(B_PRINT);
        c.op(0x46);
        c.if_();
        c.local_get(idx);
        c.i32_const(1);
        c.op(0x6a);
        c.local_get(a);
        c.i32_const(1);
        c.call(ids.print_args);
        c.br(done);
        c.end();
        // ---- assert ----
        c.local_get(tmp);
        c.i32_const(B_ASSERT);
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x48);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        c.local_get(idx);
        c.i32_const(1);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(STACK_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_get(addr);
        c.i64_load(8);
        c.call(ids.truthy);
        c.op(0x45);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x4e);
        c.if_();
        load_arg(c, 2, tag, val);
        c.i64_const(packed("assertion failed: "));
        c.local_get(tag);
        c.local_get(val);
        c.call(ids.str_of);
        c.call(ids.concat);
        c.global_set(G_THROW_VAL);
        c.local_get(line);
        c.global_set(G_THROW_LINE);
        let u = c.unwind.expect("unwind label");
        c.br(u);
        c.else_();
        emit_fail(c, d, ids, line, "assertion failed");
        c.end();
        c.end();
        c.br(done);
        c.end();
        // ---- range ----
        c.local_get(tmp);
        c.i32_const(B_RANGE);
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        // first bound → tag/val
        c.local_get(idx);
        c.i32_const(1);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(STACK_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        // second bound → tag2/val2
        c.local_get(idx);
        c.i32_const(2);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(STACK_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag2);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val2);
        // both ints?
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.op(0x71);
        c.if_();
        c.i32_const(16);
        c.call(ids.alloc);
        c.local_tee(addr);
        c.local_get(val);
        c.i64_store(0);
        c.local_get(addr);
        c.local_get(val2);
        c.i64_store(8);
        c.i32_const(T_RANGE);
        c.local_set(tag2);
        c.local_get(addr);
        c.op(0xad);
        c.local_set(val2);
        c.else_();
        emit_fail(c, d, ids, line, "unsupported operand types");
        c.end();
        c.br(done);
        c.end();
        // ---- push / pop / map / keys / values / has / del / get / type / int / float ----
        // ---- push(array, value) -> array ----
        c.local_get(tmp);
        c.i32_const(bid("push"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "unsupported operand types");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.arr_append);
        c.local_get(tag);
        c.local_set(tag2);
        c.local_get(val);
        c.local_set(val2);
        c.br(done);
        c.end();
        // ---- pop(array) -> last element ----
        c.local_get(tmp);
        c.i32_const(bid("pop"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "unsupported operand types");
        c.end();
        c.local_get(val2);
        c.op(0xa7);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(n);
        c.op(0x45);
        c.if_();
        emit_fail(c, d, ids, line, "pop from empty array");
        c.end();
        c.local_get(n);
        c.i32_const(1);
        c.op(0x6b);
        c.local_set(n);
        c.local_get(addr);
        c.local_get(n);
        c.i32_store(0);
        c.local_get(addr);
        c.i32_load(8);
        c.local_get(n);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_set(k);
        c.local_get(k);
        c.i32_load(0);
        c.local_set(tag2);
        c.local_get(k);
        c.i64_load(8);
        c.local_set(val2);
        c.br(done);
        c.end();
        // ---- map() / map([k, v, ...]) ----
        c.local_get(tmp);
        c.i32_const(bid("map"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x4a);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        c.local_get(a);
        c.op(0x45);
        c.if_();
        c.i32_const(0);
        c.call(ids.map_new);
        c.local_set(addr);
        c.i32_const(T_MAP);
        c.local_set(tag2);
        c.local_get(addr);
        c.op(0xad);
        c.local_set(val2);
        c.br(done);
        c.end();
        load_arg(c, 1, tag, val);
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "map expects an array");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_set(addr);
        c.local_get(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(n);
        c.i32_const(1);
        c.op(0x71);
        c.if_();
        emit_fail(c, d, ids, line, "map: expected an even number of elements");
        c.end();
        c.local_get(n);
        c.i32_const(1);
        c.op(0x76);
        c.call(ids.map_new);
        c.local_set(b);
        c.i32_const(0);
        c.local_set(k);
        let mp_exit = c.block();
        let mp_top = c.loop_();
        c.local_get(k);
        c.local_get(n);
        c.op(0x4e);
        c.br_if(mp_exit);
        c.local_get(addr);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_set(tmp);
        c.local_get(b);
        c.local_get(tmp);
        c.i32_load(0);
        c.local_get(tmp);
        c.i64_load(8);
        c.local_get(tmp);
        c.i32_load(16);
        c.local_get(tmp);
        c.i64_load(24);
        c.call(ids.map_put);
        c.local_get(k);
        c.i32_const(2);
        c.op(0x6a);
        c.local_set(k);
        c.br(mp_top);
        c.end();
        c.end();
        c.i32_const(T_MAP);
        c.local_set(tag2);
        c.local_get(b);
        c.op(0xad);
        c.local_set(val2);
        c.br(done);
        c.end();
        // ---- keys(m) / values(m) ----
        for (nm, voff) in [("keys", 0u32), ("values", 16u32)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag, val);
            c.local_get(tag);
            c.i32_const(T_MAP);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "value is not a map");
            c.end();
            c.local_get(val);
            c.op(0xa7);
            c.local_set(addr);
            c.local_get(addr);
            c.i32_load(0);
            c.local_set(n);
            c.i32_const(16);
            c.call(ids.alloc);
            c.local_set(b);
            c.local_get(n);
            c.i32_const(4);
            c.op(0x74);
            c.call(ids.alloc);
            c.local_set(tmp);
            c.local_get(b);
            c.local_get(n);
            c.i32_store(0);
            c.local_get(b);
            c.local_get(n);
            c.i32_store(4);
            c.local_get(b);
            c.local_get(tmp);
            c.i32_store(8);
            c.i32_const(0);
            c.local_set(k);
            let ex = c.block();
            let lp = c.loop_();
            c.local_get(k);
            c.local_get(n);
            c.op(0x4e);
            c.br_if(ex);
            c.local_get(tmp);
            c.local_get(k);
            c.i32_const(4);
            c.op(0x74);
            c.op(0x6a);
            c.local_get(addr);
            c.i32_load(8);
            c.local_get(k);
            c.i32_const(5);
            c.op(0x74);
            c.op(0x6a);
            c.i32_load(voff);
            c.i32_store(0);
            c.local_get(tmp);
            c.local_get(k);
            c.i32_const(4);
            c.op(0x74);
            c.op(0x6a);
            c.local_get(addr);
            c.i32_load(8);
            c.local_get(k);
            c.i32_const(5);
            c.op(0x74);
            c.op(0x6a);
            c.i64_load(voff + 8);
            c.i64_store(8);
            c.local_get(k);
            c.i32_const(1);
            c.op(0x6a);
            c.local_set(k);
            c.br(lp);
            c.end();
            c.end();
            c.i32_const(T_ARRAY);
            c.local_set(tag2);
            c.local_get(b);
            c.op(0xad);
            c.local_set(val2);
            c.br(done);
            c.end();
        }
        // ---- has(m, key) -> bool ----
        c.local_get(tmp);
        c.i32_const(bid("has"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_MAP);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "value is not a map");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.map_find);
        c.i32_const(0);
        c.op(0x4e);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_BOOL);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- del(m, key) -> bool ----
        c.local_get(tmp);
        c.i32_const(bid("del"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_MAP);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "value is not a map");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_set(addr);
        c.local_get(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(addr);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.map_find);
        c.local_set(k);
        c.local_get(k);
        c.i32_const(0);
        c.op(0x4e);
        c.if_();
        c.local_get(addr);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(5);
        c.op(0x74);
        c.op(0x6a);
        c.local_get(addr);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(5);
        c.op(0x74);
        c.op(0x6a);
        c.i32_const(32);
        c.op(0x6a);
        c.local_get(n);
        c.local_get(k);
        c.op(0x6b);
        c.i32_const(1);
        c.op(0x6b);
        c.i32_const(5);
        c.op(0x74);
        c.memory_copy();
        c.local_get(addr);
        c.local_get(n);
        c.i32_const(1);
        c.op(0x6b);
        c.i32_store(0);
        c.i64_const(1);
        c.local_set(val2);
        c.else_();
        c.i64_const(0);
        c.local_set(val2);
        c.end();
        c.i32_const(T_BOOL);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- get(m, key[, default]) ----
        c.local_get(tmp);
        c.i32_const(bid("get"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x48);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        c.local_get(a);
        c.i32_const(3);
        c.op(0x4a);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        c.local_get(tag);
        c.i32_const(T_MAP);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "value is not a map");
        c.end();
        load_arg(c, 2, tag2, val2);
        c.local_get(val);
        c.op(0xa7);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.map_find);
        c.local_set(k);
        c.local_get(k);
        c.i32_const(0);
        c.op(0x4e);
        c.if_();
        c.local_get(val);
        c.op(0xa7);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(5);
        c.op(0x74);
        c.op(0x6a);
        c.i32_const(16);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag2);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val2);
        c.else_();
        c.local_get(a);
        c.i32_const(3);
        c.op(0x46);
        c.if_();
        load_arg(c, 3, tag2, val2);
        c.else_();
        c.i32_const(T_NIL);
        c.local_set(tag2);
        c.i64_const(0);
        c.local_set(val2);
        c.end();
        c.end();
        c.br(done);
        c.end();
        // ---- type(x) ----
        c.local_get(tmp);
        c.i32_const(bid("type"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        for (t, nm) in [
            (T_NIL, "nil"),
            (T_BOOL, "bool"),
            (T_INT, "int"),
            (T_FLOAT, "float"),
            (T_STR, "string"),
            (T_ARRAY, "array"),
            (T_RANGE, "range"),
            (T_FUNCTION, "function"),
            (T_CLOSURE, "function"),
            (T_BUILTIN, "builtin"),
            (T_MAP, "map"),
        ] {
            c.local_get(tag2);
            c.i32_const(t);
            c.op(0x46);
            c.if_();
            c.i64_const(packed(nm));
            c.local_set(val2);
            c.i32_const(T_STR);
            c.local_set(tag2);
            c.br(done);
            c.end();
        }
        c.i64_const(packed("nil"));
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- int(x) ----
        c.local_get(tmp);
        c.i32_const(bid("int"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xbf);
        c.op(0xb0);
        c.local_set(val2);
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_BOOL);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x52);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.call(ids.parse_int);
        c.local_set(val2);
        c.global_get(G_PARSE_OK);
        c.if_();
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        c.end();
        c.local_get(tag2);
        c.i32_const(T_NIL);
        c.op(0x46);
        c.if_();
        c.i64_const(0);
        c.local_set(val2);
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        emit_fail(c, d, ids, line, "cannot convert value to int");
        c.end();
        // ---- float(x) ----
        c.local_get(tmp);
        c.i32_const(bid("float"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xb9);
        c.op(0xbd);
        c.local_set(val2);
        c.i32_const(T_FLOAT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_BOOL);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x52);
        c.if_();
        c.i64_const(1.0f64.to_bits() as i64);
        c.local_set(val2);
        c.else_();
        c.i64_const(0);
        c.local_set(val2);
        c.end();
        c.i32_const(T_FLOAT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.call(ids.parse_float);
        c.local_set(val2);
        c.global_get(G_PARSE_OK);
        c.if_();
        c.i32_const(T_FLOAT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        c.end();
        emit_fail(c, d, ids, line, "cannot convert value to float");
        c.end();
        // ---- abs(x) ----
        c.local_get(tmp);
        c.i32_const(bid("abs"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i64_const(0);
        c.local_get(val2);
        c.op(0x7d);
        c.local_set(val2);
        c.end();
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xbf);
        c.op(0x99);
        c.op(0xbd);
        c.local_set(val2);
        c.br(done);
        c.end();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        // ---- floor / ceil / round / sqrt ----
        for (nm, opcode) in [("floor", 0x9cu8), ("ceil", 0x9bu8), ("round", 0u8), ("sqrt", 0x9fu8)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val2);
            c.op(0xb9);
            c.local_set(self.f);
            c.else_();
            c.local_get(tag2);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.if_();
            c.local_get(val2);
            c.op(0xbf);
            c.local_set(self.f);
            c.else_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            c.end();
            if nm == "sqrt" {
                c.local_get(self.f);
                c.f64_const(0.0);
                c.op(0x63);
                c.if_();
                emit_fail(c, d, ids, line, "sqrt of negative number");
                c.end();
            }
            c.local_get(self.f);
            if nm == "round" {
                c.call(ids.round_f64);
            } else {
                c.op(opcode);
            }
            c.op(0xbd);
            c.local_set(val2);
            c.i32_const(T_FLOAT);
            c.local_set(tag2);
            c.br(done);
            c.end();
        }
        // ---- min / max (1 array arg or 2 numeric args) ----
        for (nm, want_min) in [("min", true), ("max", false)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(2);
            c.op(0x46);
            c.if_();
            load_arg(c, 1, tag, val);
            load_arg(c, 2, tag2, val2);
            // ensure both numeric
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x46);
            c.local_get(tag);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.op(0x72);
            c.op(0x45);
            c.if_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x46);
            c.local_get(tag2);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.op(0x72);
            c.op(0x45);
            c.if_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            // both int
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x46);
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x46);
            c.op(0x71);
            c.if_();
            c.local_get(val);
            c.local_get(val2);
            c.op(if want_min { 0x53 } else { 0x55 });
            c.if_();
            c.local_get(val);
            c.local_set(val2);
            c.end();
            c.i32_const(T_INT);
            c.local_set(tag2);
            c.br(done);
            c.end();
            // float path
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val);
            c.op(0xb9);
            c.local_set(self.f);
            c.else_();
            c.local_get(val);
            c.op(0xbf);
            c.local_set(self.f);
            c.end();
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val2);
            c.op(0xb9);
            c.local_set(self.g);
            c.else_();
            c.local_get(val2);
            c.op(0xbf);
            c.local_set(self.g);
            c.end();
            c.local_get(self.f);
            c.local_get(self.g);
            c.op(if want_min { 0x65 } else { 0x66 });
            c.if_();
            c.local_get(self.f);
            c.op(0xbd);
            c.local_set(val2);
            c.else_();
            c.local_get(self.g);
            c.op(0xbd);
            c.local_set(val2);
            c.end();
            c.i32_const(T_FLOAT);
            c.local_set(tag2);
            c.br(done);
            c.end();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag, val);
            c.local_get(tag);
            c.i32_const(T_ARRAY);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "expected an array");
            c.end();
            c.local_get(val);
            c.op(0xa7);
            c.local_tee(addr);
            c.i32_load(0);
            c.local_set(n);
            c.local_get(n);
            c.op(0x45);
            c.if_();
            emit_fail(c, d, ids, line, if want_min { "min expects a non-empty array" } else { "max expects a non-empty array" });
            c.end();
            c.local_get(addr);
            c.i32_load(8);
            c.local_set(b);
            // best = elem[0]; use tag2/val2 for best, self.f for best_f, tmp=all_int (1)
            c.local_get(b);
            c.i32_load(0);
            c.local_set(tag2);
            c.local_get(b);
            c.i64_load(8);
            c.local_set(val2);
            c.i32_const(1);
            c.local_set(tmp);
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val2);
            c.op(0xb9);
            c.local_set(self.f);
            c.else_();
            c.local_get(tag2);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.if_();
            c.i32_const(0);
            c.local_set(tmp);
            c.local_get(val2);
            c.op(0xbf);
            c.local_set(self.f);
            c.else_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            c.end();
            c.i32_const(1);
            c.local_set(k);
            let mm_ex = c.block();
            let mm_lp = c.loop_();
            c.local_get(k);
            c.local_get(n);
            c.op(0x4e);
            c.br_if(mm_ex);
            c.local_get(b);
            c.local_get(k);
            c.i32_const(4);
            c.op(0x74);
            c.op(0x6a);
            c.local_tee(addr);
            c.i32_load(0);
            c.local_set(tag);
            c.local_get(addr);
            c.i64_load(8);
            c.local_set(val);
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val);
            c.op(0xb9);
            c.local_set(self.g);
            c.else_();
            c.local_get(tag);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.if_();
            c.i32_const(0);
            c.local_set(tmp);
            c.local_get(val);
            c.op(0xbf);
            c.local_set(self.g);
            c.else_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            c.end();
            c.local_get(self.g);
            c.local_get(self.f);
            c.op(if want_min { 0x63 } else { 0x64 });
            c.if_();
            c.local_get(self.g);
            c.local_set(self.f);
            c.local_get(tag);
            c.local_set(tag2);
            c.local_get(val);
            c.local_set(val2);
            c.end();
            c.local_get(k);
            c.i32_const(1);
            c.op(0x6a);
            c.local_set(k);
            c.br(mm_lp);
            c.end();
            c.end();
            c.local_get(tmp);
            c.if_();
            c.i32_const(T_INT);
            c.local_set(tag2);
            c.else_();
            c.i32_const(T_FLOAT);
            c.local_set(tag2);
            c.local_get(self.f);
            c.op(0xbd);
            c.local_set(val2);
            c.end();
            c.br(done);
            c.end();
        }
        // ---- upper(s) / lower(s) ----
        for (nm, up) in [("upper", 1i32), ("lower", 0i32)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2);
            c.i32_const(T_STR);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "expected a string");
            c.end();
            c.local_get(val2);
            c.i32_const(up);
            c.call(ids.str_case);
            c.local_set(val2);
            c.br(done);
            c.end();
        }
        // ---- trim(s) ----
        c.local_get(tmp);
        c.i32_const(bid("trim"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(val2);
        c.call(ids.str_trim);
        c.local_set(val2);
        c.br(done);
        c.end();
        // ---- starts_with / ends_with ----
        for (nm, is_start) in [("starts_with", true), ("ends_with", false)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(2);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag, val);
            load_arg(c, 2, tag2, val2);
            c.local_get(tag);
            c.i32_const(T_STR);
            c.op(0x47);
            c.local_get(tag2);
            c.i32_const(T_STR);
            c.op(0x47);
            c.op(0x72);
            c.if_();
            emit_fail(c, d, ids, line, "expected a string");
            c.end();
            c.local_get(val);
            c.op(0xa7);
            c.local_get(val);
            c.i64_const(32);
            c.op(0x88);
            c.op(0xa7);
            c.local_get(val2);
            c.op(0xa7);
            c.local_get(val2);
            c.i64_const(32);
            c.op(0x88);
            c.op(0xa7);
            c.call(if is_start { ids.str_starts_with } else { ids.str_ends_with });
            c.op(0xad);
            c.local_set(val2);
            c.i32_const(T_BOOL);
            c.local_set(tag2);
            c.br(done);
            c.end();
        }
        // ---- contains(hay, needle) ----
        c.local_get(tmp);
        c.i32_const(bid("contains"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_get(val);
        c.i64_const(32);
        c.op(0x88);
        c.op(0xa7);
        c.local_get(val2);
        c.op(0xa7);
        c.local_get(val2);
        c.i64_const(32);
        c.op(0x88);
        c.op(0xa7);
        c.call(ids.str_find_bytes);
        c.i32_const(0);
        c.op(0x4e);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_BOOL);
        c.local_set(tag2);
        c.br(done);
        c.end();
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string or array");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(addr);
        c.i32_load(8);
        c.local_set(b);
        c.i32_const(0);
        c.local_set(k);
        let cn_ex = c.block();
        let cn_lp = c.loop_();
        c.local_get(k);
        c.local_get(n);
        c.op(0x4e);
        c.br_if(cn_ex);
        c.local_get(b);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_get(addr);
        c.i64_load(8);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.eqv);
        c.if_();
        c.i32_const(T_BOOL);
        c.local_set(tag2);
        c.i64_const(1);
        c.local_set(val2);
        c.br(done);
        c.end();
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(k);
        c.br(cn_lp);
        c.end();
        c.end();
        c.i32_const(T_BOOL);
        c.local_set(tag2);
        c.i64_const(0);
        c.local_set(val2);
        c.br(done);
        c.end();
        // ---- index_of(hay, needle) / find(arr, value) ----
        for nm in ["index_of", "find"] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(2);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag, val);
            load_arg(c, 2, tag2, val2);
            if nm == "index_of" {
                c.local_get(tag);
                c.i32_const(T_STR);
                c.op(0x46);
                c.if_();
                c.local_get(tag2);
                c.i32_const(T_STR);
                c.op(0x47);
                c.if_();
                emit_fail(c, d, ids, line, "expected a string");
                c.end();
                c.local_get(val);
                c.op(0xa7);
                c.local_get(val);
                c.i64_const(32);
                c.op(0x88);
                c.op(0xa7);
                c.local_get(val2);
                c.op(0xa7);
                c.local_get(val2);
                c.i64_const(32);
                c.op(0x88);
                c.op(0xa7);
                c.call(ids.str_find_bytes);
                c.local_tee(k);
                c.i32_const(0);
                c.op(0x48);
                c.if_();
                c.i64_const(-1);
                c.local_set(val2);
                c.else_();
                c.local_get(val);
                c.op(0xa7);
                c.local_get(k);
                c.call(ids.str_count_chars);
                c.op(0xad);
                c.local_set(val2);
                c.end();
                c.i32_const(T_INT);
                c.local_set(tag2);
                c.br(done);
                c.end();
            }
            c.local_get(tag);
            c.i32_const(T_ARRAY);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, if nm == "index_of" { "expected a string or array" } else { "expected an array" });
            c.end();
            c.local_get(val);
            c.op(0xa7);
            c.local_tee(addr);
            c.i32_load(0);
            c.local_set(n);
            c.local_get(addr);
            c.i32_load(8);
            c.local_set(b);
            c.i32_const(0);
            c.local_set(k);
            let ix_ex = c.block();
            let ix_lp = c.loop_();
            c.local_get(k);
            c.local_get(n);
            c.op(0x4e);
            c.br_if(ix_ex);
            c.local_get(b);
            c.local_get(k);
            c.i32_const(4);
            c.op(0x74);
            c.op(0x6a);
            c.local_tee(addr);
            c.i32_load(0);
            c.local_get(addr);
            c.i64_load(8);
            c.local_get(tag2);
            c.local_get(val2);
            c.call(ids.eqv);
            c.if_();
            c.i32_const(T_INT);
            c.local_set(tag2);
            c.local_get(k);
            c.op(0xad);
            c.local_set(val2);
            c.br(done);
            c.end();
            c.local_get(k);
            c.i32_const(1);
            c.op(0x6a);
            c.local_set(k);
            c.br(ix_lp);
            c.end();
            c.end();
            c.i32_const(T_INT);
            c.local_set(tag2);
            c.i64_const(-1);
            c.local_set(val2);
            c.br(done);
            c.end();
        }
        // ---- repeat(s, n) ----
        c.local_get(tmp);
        c.i32_const(bid("repeat"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        emit_fail(c, d, ids, line, "repeat expects a non-negative count");
        c.end();
        c.local_get(val);
        c.local_get(val2);
        c.op(0xa7);
        c.call(ids.str_repeat);
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- ord(s) ----
        c.local_get(tmp);
        c.i32_const(bid("ord"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(val2);
        c.i64_const(32);
        c.op(0x88);
        c.op(0xa7);
        c.op(0x45);
        c.if_();
        emit_fail(c, d, ids, line, "ord expects a non-empty string");
        c.end();
        c.local_get(val2);
        c.call(ids.utf8_ord);
        c.local_set(val2);
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- chr(n) ----
        c.local_get(tmp);
        c.i32_const(bid("chr"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.local_get(val2);
        c.i64_const(0x10ffff);
        c.op(0x55);
        c.op(0x72);
        c.local_get(val2);
        c.i64_const(0xd800);
        c.op(0x59);
        c.local_get(val2);
        c.i64_const(0xdfff);
        c.op(0x57);
        c.op(0x71);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "chr expects a valid Unicode codepoint");
        c.end();
        c.local_get(val2);
        c.op(0xa7);
        c.call(ids.utf8_chr);
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- chars(s) / lines(s) ----
        for (nm, is_lines) in [("chars", false), ("lines", true)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2);
            c.i32_const(T_STR);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "expected a string");
            c.end();
            c.local_get(val2);
            c.call(if is_lines { ids.str_lines } else { ids.str_chars });
            c.op(0xad);
            c.local_set(val2);
            c.i32_const(T_ARRAY);
            c.local_set(tag2);
            c.br(done);
            c.end();
        }
        // ---- split(s, sep) ----
        c.local_get(tmp);
        c.i32_const(bid("split"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x47);
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x47);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(val2);
        c.i64_const(32);
        c.op(0x88);
        c.op(0xa7);
        c.op(0x45);
        c.if_();
        emit_fail(c, d, ids, line, "split expects a non-empty separator");
        c.end();
        c.local_get(val);
        c.local_get(val2);
        c.call(ids.str_split);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_ARRAY);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- join(arr, sep) ----
        c.local_get(tmp);
        c.i32_const(bid("join"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an array");
        c.end();
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(addr);
        c.i32_load(8);
        c.local_set(b);
        // val2 holds sep; use val for accumulated string!
        c.i64_const(0);
        c.local_set(val);
        c.i32_const(0);
        c.local_set(k);
        let jn_ex = c.block();
        let jn_lp = c.loop_();
        c.local_get(k);
        c.local_get(n);
        c.op(0x4e);
        c.br_if(jn_ex);
        c.local_get(k);
        c.if_();
        c.local_get(val);
        c.local_get(val2);
        c.call(ids.concat);
        c.local_set(val);
        c.end();
        c.local_get(val);
        c.local_get(b);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_get(addr);
        c.i64_load(8);
        c.call(ids.str_of);
        c.call(ids.concat);
        c.local_set(val);
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(k);
        c.br(jn_lp);
        c.end();
        c.end();
        c.local_get(val);
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- replace(s, from, to) ----
        c.local_get(tmp);
        c.i32_const(bid("replace"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(3);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x47);
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x47);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(val);
        c.local_get(val2);
        load_arg(c, 3, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        c.local_get(val2);
        c.call(ids.str_replace);
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- substr(s, start, len?) ----
        c.local_get(tmp);
        c.i32_const(bid("substr"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.local_get(a);
        c.i32_const(3);
        c.op(0x47);
        c.op(0x71);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string");
        c.end();
        load_arg(c, 2, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val);
        c.call(ids.chars_len);
        c.local_set(n);
        // start -> k (clamped [0, n])
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.local_get(n);
        c.op(0xad);
        c.local_get(val2);
        c.op(0x7c);
        c.local_set(val2);
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i32_const(0);
        c.local_set(k);
        c.else_();
        c.local_get(val2);
        c.local_get(n);
        c.op(0xad);
        c.op(0x55);
        c.if_();
        c.local_get(n);
        c.local_set(k);
        c.else_();
        c.local_get(val2);
        c.op(0xa7);
        c.local_set(k);
        c.end();
        c.end();
        // end -> b
        c.local_get(a);
        c.i32_const(3);
        c.op(0x46);
        c.if_();
        load_arg(c, 3, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.i64_const(0);
        c.local_set(val2);
        c.br(done);
        c.end();
        c.local_get(val2);
        c.local_get(n);
        c.local_get(k);
        c.op(0x6b);
        c.op(0xad);
        c.op(0x55);
        c.if_();
        c.local_get(n);
        c.local_set(b);
        c.else_();
        c.local_get(k);
        c.local_get(val2);
        c.op(0xa7);
        c.op(0x6a);
        c.local_set(b);
        c.end();
        c.else_();
        c.local_get(n);
        c.local_set(b);
        c.end();
        c.local_get(val);
        c.local_get(k);
        c.local_get(b);
        c.call(ids.str_slice);
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- slice(x, start, end?) ----
        c.local_get(tmp);
        c.i32_const(bid("slice"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.local_get(a);
        c.i32_const(3);
        c.op(0x47);
        c.op(0x71);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x47);
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.op(0x71);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string or array");
        c.end();
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.call(ids.chars_len);
        c.local_set(n);
        c.else_();
        c.local_get(val);
        c.op(0xa7);
        c.i32_load(0);
        c.local_set(n);
        c.end();
        // start -> k
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.local_get(n);
        c.op(0xad);
        c.local_get(val2);
        c.op(0x7c);
        c.local_set(val2);
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i32_const(0);
        c.local_set(k);
        c.else_();
        c.local_get(val2);
        c.local_get(n);
        c.op(0xad);
        c.op(0x55);
        c.if_();
        c.local_get(n);
        c.local_set(k);
        c.else_();
        c.local_get(val2);
        c.op(0xa7);
        c.local_set(k);
        c.end();
        c.end();
        // end -> b
        c.local_get(a);
        c.i32_const(3);
        c.op(0x46);
        c.if_();
        load_arg(c, 3, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.local_get(n);
        c.op(0xad);
        c.local_get(val2);
        c.op(0x7c);
        c.local_set(val2);
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i32_const(0);
        c.local_set(b);
        c.else_();
        c.local_get(val2);
        c.local_get(n);
        c.op(0xad);
        c.op(0x55);
        c.if_();
        c.local_get(n);
        c.local_set(b);
        c.else_();
        c.local_get(val2);
        c.op(0xa7);
        c.local_set(b);
        c.end();
        c.end();
        c.else_();
        c.local_get(n);
        c.local_set(b);
        c.end();
        c.local_get(b);
        c.local_get(k);
        c.op(0x48);
        c.if_();
        c.local_get(k);
        c.local_set(b);
        c.end();
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.local_get(k);
        c.local_get(b);
        c.call(ids.str_slice);
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // array slice [k, b)
        c.local_get(b);
        c.local_get(k);
        c.op(0x6b);
        c.local_set(n);
        c.local_get(n);
        c.call(ids.arr_new);
        c.local_set(addr);
        c.local_get(addr);
        c.local_get(n);
        c.i32_store(0);
        c.local_get(n);
        c.if_();
        c.local_get(addr);
        c.i32_load(8);
        c.local_get(val);
        c.op(0xa7);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_get(n);
        c.i32_const(4);
        c.op(0x74);
        c.memory_copy();
        c.end();
        c.local_get(addr);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_ARRAY);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- sum(arr) ----
        c.local_get(tmp);
        c.i32_const(bid("sum"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an array");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(addr);
        c.i32_load(8);
        c.local_set(b);
        c.i32_const(0);
        c.local_set(tmp); // any_float
        c.i64_const(0);
        c.local_set(val2); // int_sum
        c.f64_const(0.0);
        c.local_set(self.f); // float_sum
        c.i32_const(0);
        c.local_set(k);
        let sm_ex = c.block();
        let sm_lp = c.loop_();
        c.local_get(k);
        c.local_get(n);
        c.op(0x4e);
        c.br_if(sm_ex);
        c.local_get(b);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.local_get(val);
        c.op(0x7c);
        c.local_set(val2);
        c.local_get(self.f);
        c.local_get(val);
        c.op(0xb9);
        c.op(0xa0);
        c.local_set(self.f);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.i32_const(1);
        c.local_set(tmp);
        c.local_get(self.f);
        c.local_get(val);
        c.op(0xbf);
        c.op(0xa0);
        c.local_set(self.f);
        c.else_();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        c.end();
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(k);
        c.br(sm_lp);
        c.end();
        c.end();
        c.local_get(tmp);
        c.if_();
        c.i32_const(T_FLOAT);
        c.local_set(tag2);
        c.local_get(self.f);
        c.op(0xbd);
        c.local_set(val2);
        c.else_();
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.end();
        c.br(done);
        c.end();
        // ---- reverse(x) ----
        c.local_get(tmp);
        c.i32_const(bid("reverse"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.call(ids.str_reverse);
        c.local_set(val2);
        c.br(done);
        c.end();
        c.local_get(tag2);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a string or array");
        c.end();
        c.local_get(val2);
        c.op(0xa7);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(addr);
        c.i32_load(8);
        c.local_set(b);
        c.local_get(n);
        c.call(ids.arr_new);
        c.local_set(tmp);
        c.local_get(tmp);
        c.local_get(n);
        c.i32_store(0);
        c.i32_const(0);
        c.local_set(k);
        let rv_ex = c.block();
        let rv_lp = c.loop_();
        c.local_get(k);
        c.local_get(n);
        c.op(0x4e);
        c.br_if(rv_ex);
        c.local_get(b);
        c.local_get(n);
        c.i32_const(1);
        c.op(0x6b);
        c.local_get(k);
        c.op(0x6b);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_set(addr);
        c.local_get(tmp);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_get(addr);
        c.i32_load(0);
        c.i32_store(0);
        c.local_get(tmp);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_get(addr);
        c.i64_load(8);
        c.i64_store(8);
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(k);
        c.br(rv_lp);
        c.end();
        c.end();
        c.local_get(tmp);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_ARRAY);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- sort(arr) ----
        c.local_get(tmp);
        c.i32_const(bid("sort"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an array");
        c.end();
        c.local_get(val2);
        c.op(0xa7);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(addr);
        c.i32_load(8);
        c.local_set(b);
        c.local_get(n);
        c.i32_const(2);
        c.op(0x48);
        c.if_();
        c.br(done);
        c.end();
        // detect all_num (tag==INT||FLOAT) or all_str (tag==STR)
        c.i32_const(1);
        c.local_set(tmp); // all_num
        c.i32_const(1);
        c.local_set(tag); // all_str
        c.i32_const(0);
        c.local_set(k);
        let st_ex = c.block();
        let st_lp = c.loop_();
        c.local_get(k);
        c.local_get(n);
        c.op(0x4e);
        c.br_if(st_ex);
        c.local_get(b);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.i32_load(0);
        c.local_set(addr);
        c.local_get(addr);
        c.i32_const(T_INT);
        c.op(0x47);
        c.local_get(addr);
        c.i32_const(T_FLOAT);
        c.op(0x47);
        c.op(0x71);
        c.if_();
        c.i32_const(0);
        c.local_set(tmp);
        c.end();
        c.local_get(addr);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        c.i32_const(0);
        c.local_set(tag);
        c.end();
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(k);
        c.br(st_lp);
        c.end();
        c.end();
        c.local_get(tmp);
        c.if_();
        c.local_get(val2);
        c.op(0xa7);
        c.i32_const(0);
        c.call(ids.arr_sort);
        c.br(done);
        c.end();
        c.local_get(tag);
        c.if_();
        c.local_get(val2);
        c.op(0xa7);
        c.i32_const(1);
        c.call(ids.arr_sort);
        c.br(done);
        c.end();
        emit_fail(c, d, ids, line, "sort expects all numbers or all strings");
        c.end();
        // ---- bits builtins (native WASM i64.clz/ctz/popcnt/rotl/rotr) ----
        for (nm, op_byte) in [("popcount", 0x7bu8), ("clz", 0x79u8), ("ctz", 0x7au8)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "expected an int");
            c.end();
            c.local_get(val2);
            c.op(op_byte);
            c.local_set(val2);
            c.br(done);
            c.end();
        }
        // ---- bit_length(x) ----
        c.local_get(tmp);
        c.i32_const(bid("bit_length"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i64_const(0);
        c.local_get(val2);
        c.op(0x7d);
        c.local_set(val2);
        c.end();
        c.i64_const(64);
        c.local_get(val2);
        c.op(0x79);
        c.op(0x7d);
        c.local_set(val2);
        c.br(done);
        c.end();
        // ---- rotl / rotr ----
        for (nm, op_byte) in [("rotl", 0x89u8), ("rotr", 0x8au8)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(2);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag, val);
            load_arg(c, 2, tag2, val2);
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x47);
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x47);
            c.op(0x72);
            c.if_();
            emit_fail(c, d, ids, line, "expected an int");
            c.end();
            c.local_get(val);
            c.local_get(val2);
            c.i64_const(63);
            c.op(0x83);
            c.op(op_byte);
            c.local_set(val2);
            c.i32_const(T_INT);
            c.local_set(tag2);
            c.br(done);
            c.end();
        }
        // ---- bit_get(x, n) ----
        c.local_get(tmp);
        c.i32_const(bid("bit_get"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x47);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.local_get(val2);
        c.i64_const(64);
        c.op(0x59);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "bit index out of range (expected 0..63)");
        c.end();
        c.local_get(val);
        c.local_get(val2);
        c.op(0x88);
        c.i64_const(1);
        c.op(0x83);
        c.local_set(val2);
        c.i32_const(T_BOOL);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- bit_clear(x, n) ----
        c.local_get(tmp);
        c.i32_const(bid("bit_clear"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x47);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.local_get(val2);
        c.i64_const(64);
        c.op(0x59);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "bit index out of range (expected 0..63)");
        c.end();
        c.local_get(val);
        c.i64_const(1);
        c.local_get(val2);
        c.op(0x86);
        c.i64_const(-1);
        c.op(0x85);
        c.op(0x83);
        c.local_set(val2);
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- bit_set(x, n, on) ----
        c.local_get(tmp);
        c.i32_const(bid("bit_set"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(3);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x47);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "expected an int");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.local_get(val2);
        c.i64_const(64);
        c.op(0x59);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "bit index out of range (expected 0..63)");
        c.end();
        c.local_get(val2);
        c.op(0xa7);
        c.local_set(k);
        // reload n from arg2 already in k, load arg3 into tag/val2
        load_arg(c, 3, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_BOOL);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a bool");
        c.end();
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x52);
        c.if_();
        c.local_get(val);
        c.i64_const(1);
        c.local_get(k);
        c.op(0xad);
        c.op(0x86);
        c.op(0x84);
        c.local_set(val2);
        c.else_();
        c.local_get(val);
        c.i64_const(1);
        c.local_get(k);
        c.op(0xad);
        c.op(0x86);
        c.i64_const(-1);
        c.op(0x85);
        c.op(0x83);
        c.local_set(val2);
        c.end();
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- swap_bytes / reverse_bits ----
        for (nm, fid) in [("swap_bytes", ids.swap_bytes), ("reverse_bits", ids.reverse_bits)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "expected an int");
            c.end();
            c.local_get(val2);
            c.call(fid);
            c.local_set(val2);
            c.br(done);
            c.end();
        }
        // ---- trunc / deg / rad ----
        for nm in ["trunc", "deg", "rad"] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a);
            c.i32_const(1);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "function arity mismatch");
            c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val2);
            c.op(0xb9);
            c.local_set(self.f);
            c.else_();
            c.local_get(tag2);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.if_();
            c.local_get(val2);
            c.op(0xbf);
            c.local_set(self.f);
            c.else_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            c.end();
            c.local_get(self.f);
            match nm {
                "trunc" => { c.op(0x9d); }
                "deg" => { c.f64_const(180.0 / std::f64::consts::PI); c.op(0xa2); }
                _ => { c.f64_const(std::f64::consts::PI / 180.0); c.op(0xa2); }
            }
            c.op(0xbd);
            c.local_set(val2);
            c.i32_const(T_FLOAT);
            c.local_set(tag2);
            c.br(done);
            c.end();
        }
        // ---- sign(x) -> int ----
        c.local_get(tmp);
        c.i32_const(bid("sign"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xb9);
        c.local_set(self.f);
        c.else_();
        c.local_get(tag2);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xbf);
        c.local_set(self.f);
        c.else_();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        c.end();
        c.i64_const(0);
        c.local_set(val2);
        c.local_get(self.f);
        c.f64_const(0.0);
        c.op(0x64);
        c.if_();
        c.i64_const(1);
        c.local_set(val2);
        c.else_();
        c.local_get(self.f);
        c.f64_const(0.0);
        c.op(0x63);
        c.if_();
        c.i64_const(-1);
        c.local_set(val2);
        c.end();
        c.end();
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- hypot(a, b) -> float ----
        c.local_get(tmp);
        c.i32_const(bid("hypot"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.op(0xb9);
        c.local_set(self.f);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.op(0xbf);
        c.local_set(self.f);
        c.else_();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        c.end();
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xb9);
        c.local_set(self.g);
        c.else_();
        c.local_get(tag2);
        c.i32_const(T_FLOAT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xbf);
        c.local_set(self.g);
        c.else_();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        c.end();
        c.local_get(self.f);
        c.local_get(self.g);
        c.call(ids.hypot_f64);
        c.op(0xbd);
        c.local_set(val2);
        c.i32_const(T_FLOAT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- clamp(x, lo, hi) -> float ----
        c.local_get(tmp);
        c.i32_const(bid("clamp"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(3);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        // helper: load arg -> f64 local
        for (off, dst_f) in [(1i32, self.f), (2i32, self.g)] {
            load_arg(c, off, tag, val);
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val);
            c.op(0xb9);
            c.local_set(dst_f);
            c.else_();
            c.local_get(tag);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.if_();
            c.local_get(val);
            c.op(0xbf);
            c.local_set(dst_f);
            c.else_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            c.end();
        }
        // arg3 (hi) -> tag2/val2 -> compute in stack via local f (x), g (lo), val2 (hi bits)
        load_arg(c, 3, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xb9);
        c.op(0xbd);
        c.local_set(val2);
        c.else_();
        c.local_get(tag2);
        c.i32_const(T_FLOAT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        c.end();
        c.local_get(self.g);
        c.local_get(val2);
        c.op(0xbf);
        c.op(0x64);
        c.if_();
        emit_fail(c, d, ids, line, "clamp: lo must not exceed hi");
        c.end();
        c.local_get(self.f);
        c.local_get(self.g);
        c.op(0x63);
        c.if_();
        c.local_get(self.g);
        c.op(0xbd);
        c.local_set(val2);
        c.else_();
        c.local_get(self.f);
        c.local_get(val2);
        c.op(0xbf);
        c.op(0x64);
        c.if_();
        // val2 already holds hi bits
        c.else_();
        c.local_get(self.f);
        c.op(0xbd);
        c.local_set(val2);
        c.end();
        c.end();
        c.i32_const(T_FLOAT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- lerp(a, b, t) -> float ----
        c.local_get(tmp);
        c.i32_const(bid("lerp"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(3);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        for (off, dst_f) in [(1i32, self.f), (2i32, self.g)] {
            load_arg(c, off, tag, val);
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x46);
            c.if_();
            c.local_get(val);
            c.op(0xb9);
            c.local_set(dst_f);
            c.else_();
            c.local_get(tag);
            c.i32_const(T_FLOAT);
            c.op(0x46);
            c.if_();
            c.local_get(val);
            c.op(0xbf);
            c.local_set(dst_f);
            c.else_();
            emit_fail(c, d, ids, line, "expected a number");
            c.end();
            c.end();
        }
        load_arg(c, 3, tag2, val2);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xb9);
        c.op(0xbd);
        c.local_set(val2);
        c.else_();
        c.local_get(tag2);
        c.i32_const(T_FLOAT);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        c.end();
        c.local_get(self.f);
        c.local_get(self.g);
        c.local_get(self.f);
        c.op(0xa1);
        c.local_get(val2);
        c.op(0xbf);
        c.op(0xa2);
        c.op(0xa0);
        c.op(0xbd);
        c.local_set(val2);
        c.i32_const(T_FLOAT);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- pow(a, b) -> int|float ----
        c.local_get(tmp);
        c.i32_const(bid("pow"));
        c.op(0x46);
        c.if_();
        c.local_get(a);
        c.i32_const(2);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        // Check both numeric
        c.local_get(tag); c.i32_const(T_INT); c.op(0x47);
        c.local_get(tag); c.i32_const(T_FLOAT); c.op(0x47);
        c.op(0x71);
        c.local_get(tag2); c.i32_const(T_INT); c.op(0x47);
        c.local_get(tag2); c.i32_const(T_FLOAT); c.op(0x47);
        c.op(0x71);
        c.op(0x72);
        c.if_();
        emit_fail(c, d, ids, line, "expected a number");
        c.end();
        // Fast exact wrapping integer power when both int and exp >= 0
        c.local_get(tag); c.i32_const(T_INT); c.op(0x46);
        c.local_get(tag2); c.i32_const(T_INT); c.op(0x46);
        c.op(0x71);
        c.local_get(val2); c.i64_const(0); c.op(0x59);
        c.op(0x71);
        c.if_();
        // Use tmp = res_lo? No, val/val2 are i64; track res in val2? Save exp in k (u32)!
        // Note: if exp >= 64, binary exponentiation still works using val2! Keep base in val, res in self.f (reinterpreted i64)!
        c.i64_const(1); c.op(0xbf); c.local_set(self.f); // res bits = 1i64
        let pw_out = c.block();
        let pw_lp = c.loop_();
        c.local_get(val2); c.op(0x50); c.br_if(pw_out);
        c.local_get(val2); c.i64_const(1); c.op(0x83); c.i64_const(0); c.op(0x52);
        c.if_();
        c.local_get(self.f); c.op(0xbd); c.local_get(val); c.op(0x7e); c.op(0xbf); c.local_set(self.f);
        c.end();
        c.local_get(val); c.local_get(val); c.op(0x7e); c.local_set(val);
        c.local_get(val2); c.i64_const(1); c.op(0x88); c.local_set(val2);
        c.br(pw_lp);
        c.end();
        c.end();
        c.local_get(self.f); c.op(0xbd); c.local_set(val2);
        c.i32_const(T_INT); c.local_set(tag2);
        c.br(done);
        c.end();
        // Float path
        c.local_get(tag); c.i32_const(T_INT); c.op(0x46);
        c.if_(); c.local_get(val); c.op(0xb9); c.local_set(self.f);
        c.else_(); c.local_get(val); c.op(0xbf); c.local_set(self.f); c.end();
        c.local_get(tag2); c.i32_const(T_INT); c.op(0x46);
        c.if_(); c.local_get(val2); c.op(0xb9); c.local_set(self.g);
        c.else_(); c.local_get(val2); c.op(0xbf); c.local_set(self.g); c.end();
        c.local_get(self.f); c.local_get(self.g); c.call(ids.pow_f64);
        c.op(0xbd); c.local_set(val2);
        c.i32_const(T_FLOAT); c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- sha256(s) / crc32(s) / adler32(s) ----
        for (nm, ret_tag, fn_pick) in [
            ("sha256", T_STR, 0u8),
            ("crc32", T_INT, 1u8),
            ("adler32", T_INT, 2u8),
        ] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a); c.i32_const(1); c.op(0x47);
            c.if_(); emit_fail(c, d, ids, line, "function arity mismatch"); c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2); c.i32_const(T_STR); c.op(0x47);
            c.if_(); emit_fail(c, d, ids, line, "expected a string"); c.end();
            c.local_get(val2);
            c.call(match fn_pick {
                0 => ids.sha256_hex,
                1 => ids.crc32,
                _ => ids.adler32,
            });
            c.local_set(val2);
            c.i32_const(ret_tag); c.local_set(tag2);
            c.br(done);
            c.end();
        }
        // ---- hmac_sha256(key, msg) ----
        c.local_get(tmp);
        c.i32_const(bid("hmac_sha256"));
        c.op(0x46);
        c.if_();
        c.local_get(a); c.i32_const(2); c.op(0x47);
        c.if_(); emit_fail(c, d, ids, line, "function arity mismatch"); c.end();
        load_arg(c, 1, tag, val);
        load_arg(c, 2, tag2, val2);
        c.local_get(tag); c.i32_const(T_STR); c.op(0x47);
        c.local_get(tag2); c.i32_const(T_STR); c.op(0x47);
        c.op(0x72);
        c.if_(); emit_fail(c, d, ids, line, "expected a string"); c.end();
        c.local_get(val); c.local_get(val2); c.call(ids.hmac_sha256);
        c.local_set(val2);
        c.i32_const(T_STR); c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- json_parse(s) / json_valid(s) ----
        for (nm, is_valid) in [("json_parse", false), ("json_valid", true)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a); c.i32_const(1); c.op(0x47);
            c.if_(); emit_fail(c, d, ids, line, "function arity mismatch"); c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2); c.i32_const(T_STR); c.op(0x47);
            c.if_(); emit_fail(c, d, ids, line, "expected a string"); c.end();
            c.local_get(val2);
            c.i32_const(d.json_state_abs as i32 + 32);
            c.call(ids.json_parse_top);
            c.local_set(k);
            if is_valid {
                c.local_get(k); c.op(0x45); c.op(0xad); c.local_set(val2);
                c.i32_const(T_BOOL); c.local_set(tag2);
            } else {
                c.local_get(k); c.i32_const(1); c.op(0x46);
                c.if_(); emit_fail(c, d, ids, line, "json_parse: invalid JSON"); c.end();
                c.local_get(k); c.i32_const(2); c.op(0x46);
                c.if_(); emit_fail(c, d, ids, line, "json_parse: maximum nesting depth exceeded"); c.end();
                c.i32_const(d.json_state_abs as i32 + 32); c.i32_load(0); c.local_set(tag2);
                c.i32_const(d.json_state_abs as i32 + 32); c.i64_load(8); c.local_set(val2);
            }
            c.br(done);
            c.end();
        }
        // ---- json_stringify(v) / json_pretty(v) ----
        for (nm, pretty) in [("json_stringify", 0i32), ("json_pretty", 1i32)] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a); c.i32_const(1); c.op(0x47);
            c.if_(); emit_fail(c, d, ids, line, "function arity mismatch"); c.end();
            load_arg(c, 1, tag2, val2);
            c.local_get(tag2); c.local_get(val2); c.i32_const(pretty);
            c.i32_const(d.json_state_abs as i32 + 48);
            c.call(ids.json_serialize);
            c.local_set(val2);
            c.i32_const(d.json_state_abs as i32 + 48); c.i32_load(0); c.local_set(k);
            c.local_get(k); c.i32_const(1); c.op(0x46);
            c.if_(); emit_fail(c, d, ids, line, "json_stringify: cannot serialize non-finite float"); c.end();
            c.local_get(k); c.i32_const(2); c.op(0x46);
            c.if_(); emit_fail(c, d, ids, line, "json_stringify: cannot serialize value"); c.end();
            c.local_get(k); c.i32_const(3); c.op(0x46);
            c.if_(); emit_fail(c, d, ids, line, "json_stringify: map keys must be strings"); c.end();
            c.local_get(k); c.i32_const(4); c.op(0x46);
            c.if_(); emit_fail(c, d, ids, line, "json_stringify: maximum nesting depth exceeded"); c.end();
            c.i32_const(T_STR); c.local_set(tag2);
            c.br(done);
            c.end();
        }
        // ---- re_match / re_find / re_groups / re_find_all / re_split (pat, text) ----
        for (nm, mode) in [
            ("re_match", 0u8),
            ("re_find", 1),
            ("re_groups", 2),
            ("re_find_all", 3),
            ("re_split", 4),
        ] {
            c.local_get(tmp);
            c.i32_const(bid(nm));
            c.op(0x46);
            c.if_();
            c.local_get(a); c.i32_const(2); c.op(0x47);
            c.if_(); emit_fail(c, d, ids, line, "function arity mismatch"); c.end();
            load_arg(c, 1, tag, val);
            load_arg(c, 2, tag2, val2);
            c.local_get(tag); c.i32_const(T_STR); c.op(0x47);
            c.local_get(tag2); c.i32_const(T_STR); c.op(0x47); c.op(0x72);
            c.if_(); emit_fail(c, d, ids, line, "expected a string"); c.end();
            c.local_get(val); c.call(ids.re_compile);
            c.if_(); emit_fail(c, d, ids, line, "re: invalid pattern"); c.end();
            // Store text ptr/len in val/tag? Use n = tptr, b = tlen!
            c.local_get(val2); c.op(0xa7); c.local_set(n);
            c.local_get(val2); c.i64_const(32); c.op(0x88); c.op(0xa7); c.local_set(b);
            let saves_base = d.heap_end as i32 + 114688;
            let re_st = d.re_state_abs as i32;
            c.i32_const(re_st + 100); c.local_get(idx); c.i32_store(0);
            c.i32_const(re_st + 104); c.local_get(a); c.i32_store(0);
            if mode == 0 || mode == 1 || mode == 2 {
                c.local_get(n); c.local_get(b); c.i32_const(0); c.call(ids.re_find_from); c.local_set(k);
                c.local_get(k); c.i32_const(-2); c.op(0x46);
                c.if_(); emit_fail(c, d, ids, line, "re: pattern step limit exceeded"); c.end();
                if mode == 0 {
                    c.local_get(k); c.i32_const(0); c.op(0x4e); c.op(0xad); c.local_set(val2);
                    c.i32_const(T_BOOL); c.local_set(tag2);
                } else if mode == 1 {
                    c.local_get(k); c.i32_const(0); c.op(0x48);
                    c.if_();
                    c.i32_const(T_NIL); c.local_set(tag2); c.i64_const(0); c.local_set(val2);
                    c.else_();
                    c.i32_const(saves_base); c.i32_load(0); c.local_set(tmp);
                    c.local_get(n); c.local_get(tmp); c.op(0x6a); c.op(0xad);
                    c.local_get(k); c.local_get(tmp); c.op(0x6b); c.op(0xad);
                    c.i64_const(32); c.op(0x86); c.op(0x84); c.local_set(val2);
                    c.i32_const(T_STR); c.local_set(tag2);
                    c.end();
                } else {
                    c.local_get(k); c.i32_const(0); c.op(0x48);
                    c.if_();
                    c.i32_const(T_NIL); c.local_set(tag2); c.i64_const(0); c.local_set(val2);
                    c.else_();
                    c.i32_const(d.re_state_abs as i32); c.i32_load(12); c.i32_const(1); c.op(0x6a); c.local_set(tmp); // ngroups+1
                    c.local_get(tmp); c.call(ids.arr_new); c.local_set(addr);
                    c.i32_const(0); c.local_set(k);
                    let gro = c.block();
                    let grl = c.loop_();
                    c.local_get(k); c.local_get(tmp); c.op(0x4f); c.br_if(gro);
                    c.i32_const(saves_base); c.local_get(k); c.i32_const(3); c.op(0x74); c.op(0x6a); c.local_set(idx);
                    c.local_get(idx); c.i32_load(0); c.local_set(tag);
                    c.local_get(idx); c.i32_load(4); c.local_set(a);
                    c.local_get(tag); c.i32_const(0); c.op(0x48);
                    c.local_get(a); c.local_get(tag); c.op(0x48); c.op(0x72);
                    c.if_();
                    c.local_get(addr); c.i32_const(T_NIL); c.i64_const(0); c.call(ids.arr_append);
                    c.else_();
                    c.local_get(addr); c.i32_const(T_STR);
                    c.local_get(n); c.local_get(tag); c.op(0x6a); c.op(0xad);
                    c.local_get(a); c.local_get(tag); c.op(0x6b); c.op(0xad);
                    c.i64_const(32); c.op(0x86); c.op(0x84);
                    c.call(ids.arr_append);
                    c.end();
                    c.local_get(k); c.i32_const(1); c.op(0x6a); c.local_set(k);
                    c.br(grl);
                    c.end();
                    c.end();
                    c.local_get(addr); c.op(0xad); c.local_set(val2);
                    c.i32_const(T_ARRAY); c.local_set(tag2);
                    c.end();
                }
            } else {
                // re_find_all (mode=3) / re_split (mode=4)
                c.i32_const(0); c.call(ids.arr_new); c.local_set(addr); // result array
                c.i32_const(0); c.local_set(idx); // search_pos
                c.i32_const(0); c.local_set(tag); // last_split_pos (mode=4)
                let flo = c.block();
                let fll = c.loop_();
                c.local_get(n); c.local_get(b); c.local_get(idx); c.call(ids.re_find_from); c.local_set(k);
                c.local_get(k); c.i32_const(-2); c.op(0x46);
                c.if_(); emit_fail(c, d, ids, line, "re: pattern step limit exceeded"); c.end();
                c.local_get(k); c.i32_const(0); c.op(0x48); c.br_if(flo);
                c.i32_const(saves_base); c.i32_load(0); c.local_set(tmp); // mstart
                if mode == 3 {
                    c.local_get(addr); c.i32_const(T_STR);
                    c.local_get(n); c.local_get(tmp); c.op(0x6a); c.op(0xad);
                    c.local_get(k); c.local_get(tmp); c.op(0x6b); c.op(0xad);
                    c.i64_const(32); c.op(0x86); c.op(0x84);
                    c.call(ids.arr_append);
                } else {
                    c.local_get(addr); c.i32_const(T_STR);
                    c.local_get(n); c.local_get(tag); c.op(0x6a); c.op(0xad);
                    c.local_get(tmp); c.local_get(tag); c.op(0x6b); c.op(0xad);
                    c.i64_const(32); c.op(0x86); c.op(0x84);
                    c.call(ids.arr_append);
                    c.local_get(k); c.local_set(tag);
                }
                c.local_get(k); c.local_get(tmp); c.op(0x46);
                c.if_();
                c.local_get(k); c.local_get(b); c.op(0x4f); c.br_if(flo);
                c.local_get(k); c.local_get(n); c.local_get(k); c.local_get(b); c.call(ids.utf8_len); c.op(0x6a); c.local_set(idx);
                c.else_();
                c.local_get(k); c.local_set(idx);
                c.end();
                c.br(fll);
                c.end();
                c.end();
                if mode == 4 {
                    c.local_get(addr); c.i32_const(T_STR);
                    c.local_get(n); c.local_get(tag); c.op(0x6a); c.op(0xad);
                    c.local_get(b); c.local_get(tag); c.op(0x6b); c.op(0xad);
                    c.i64_const(32); c.op(0x86); c.op(0x84);
                    c.call(ids.arr_append);
                }
                c.local_get(addr); c.op(0xad); c.local_set(val2);
                c.i32_const(T_ARRAY); c.local_set(tag2);
            }
            c.i32_const(re_st + 100); c.i32_load(0); c.local_set(idx);
            c.i32_const(re_st + 104); c.i32_load(0); c.local_set(a);
            c.br(done);
            c.end();
        }
        // ---- re_replace(pat, text, repl) ----
        c.local_get(tmp);
        c.i32_const(bid("re_replace"));
        c.op(0x46);
        c.if_();
        c.local_get(a); c.i32_const(3); c.op(0x47);
        c.if_(); emit_fail(c, d, ids, line, "function arity mismatch"); c.end();
        load_arg(c, 1, tag, val);
        c.local_get(tag); c.i32_const(T_STR); c.op(0x47);
        c.if_(); emit_fail(c, d, ids, line, "expected a string"); c.end();
        c.local_get(val); c.call(ids.re_compile);
        c.if_(); emit_fail(c, d, ids, line, "re: invalid pattern"); c.end();
        load_arg(c, 2, tag, val);
        load_arg(c, 3, tag2, val2);
        c.local_get(tag); c.i32_const(T_STR); c.op(0x47);
        c.local_get(tag2); c.i32_const(T_STR); c.op(0x47); c.op(0x72);
        c.if_(); emit_fail(c, d, ids, line, "expected a string"); c.end();
        c.local_get(val); c.local_get(val2);
        c.i32_const(d.re_state_abs as i32 + 96);
        c.call(ids.re_replace_str);
        c.local_set(val2);
        c.i32_const(d.re_state_abs as i32 + 96); c.i32_load(0);
        c.if_(); emit_fail(c, d, ids, line, "re: pattern step limit exceeded"); c.end();
        c.i32_const(T_STR); c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- str / len: exactly one argument ----
        c.local_get(a);
        c.i32_const(1);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "function arity mismatch");
        c.end();
        // load the argument → tag2/val2
        c.local_get(idx);
        c.i32_const(1);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(STACK_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag2);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val2);
        // ---- str ----
        c.local_get(tmp);
        c.i32_const(B_STR);
        c.op(0x46);
        c.if_();
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.str_of);
        c.local_set(val2);
        c.i32_const(T_STR);
        c.local_set(tag2);
        c.br(done);
        c.end();
        // ---- len: string or range ----
        c.local_get(tag2);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.call(ids.chars_len);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.else_();
        c.local_get(tag2);
        c.i32_const(T_RANGE);
        c.op(0x46);
        c.if_();
        c.local_get(val2);
        c.op(0xa7);
        c.i64_load(8);
        c.local_get(val2);
        c.op(0xa7);
        c.i64_load(0);
        c.op(0x7d);
        c.local_set(val2);
        c.local_get(val2);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i64_const(0);
        c.local_set(val2);
        c.end();
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.else_();
        c.local_get(tag2);
        c.i32_const(T_ARRAY);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_MAP);
        c.op(0x46);
        c.op(0x72);
        c.if_();
        c.local_get(val2);
        c.op(0xa7);
        c.i32_load(0);
        c.op(0xad);
        c.local_set(val2);
        c.i32_const(T_INT);
        c.local_set(tag2);
        c.else_();
        emit_fail(c, d, ids, line, "value is not iterable");
        c.end();
        c.end();
        c.end();
        c.br(done);
        // any other builtin id is impossible: lowering rejects it
        emit_fail(c, d, ids, line, "value is not callable");
        c.end(); // done
        // epilogue: drop callee + args, push the result
        c.local_get(idx);
        c.local_set(sp);
        c.local_get(tag2);
        c.local_set(tag);
        c.local_get(val2);
        c.local_set(val);
        emit_push(c, d, ids, line, sp, tag, val, addr);
    }
    fn h_return(&mut self, pop_result: bool) {
        let (base, lsp, fp, ip, addr, tag, val) =
            (self.base, self.lsp, self.fp, self.ip, self.addr, self.tag, self.val);
        let (sp, d, ids, line) = (self.sp, self.d, self.ids, self.line);
        let c = &mut self.c;
        if pop_result {
            c.local_get(sp);
            c.i32_const(0);
            c.op(0x4a);
            c.if_();
            emit_pop(c, sp, tag, val, addr);
            c.else_();
            c.i32_const(T_NIL);
            c.local_set(tag);
            c.i64_const(0);
            c.local_set(val);
            c.end();
        } else {
            c.i32_const(T_NIL);
            c.local_set(tag);
            c.i64_const(0);
            c.local_set(val);
        }
        // drop the frame's locals
        c.local_get(base);
        c.local_set(lsp);
        // top-level frame → halt
        c.local_get(fp);
        c.op(0x45);
        c.if_();
        c.return_();
        c.end();
        // restore caller frame
        c.local_get(fp);
        c.i32_const(1);
        c.op(0x6b);
        c.local_tee(fp);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(FRAMES_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(ip);
        c.local_get(addr);
        c.i32_load(4);
        c.local_set(base);
        // Pop any try handlers registered by the frame we just exited.
        let hd_ex = c.block();
        let hd_lp = c.loop_();
        c.global_get(G_HSP);
        c.op(0x45);
        c.br_if(hd_ex);
        c.global_get(G_HSP);
        c.i32_const(1);
        c.op(0x6b);
        c.i32_const(5);
        c.op(0x74);
        c.i32_const(HANDLERS_BASE as i32);
        c.op(0x6a);
        c.i32_load(0); // handler.frames_len
        c.local_get(fp);
        c.op(0x4c); // <= fp -> keep
        c.br_if(hd_ex);
        c.global_get(G_HSP);
        c.i32_const(1);
        c.op(0x6b);
        c.global_set(G_HSP);
        c.br(hd_lp);
        c.end();
        c.end();
        emit_push(c, d, ids, line, sp, tag, val, addr);
    }

    fn h_make_range(&mut self) {
        self.pop2();
        let (tag, tag2, val, val2, addr) = (self.tag, self.tag2, self.val, self.val2, self.addr);
        let ids = self.ids;
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_INT);
        c.op(0x46);
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x46);
        c.op(0x71);
        c.if_();
        c.i32_const(16);
        c.call(ids.alloc);
        c.local_tee(addr);
        c.local_get(val);
        c.i64_store(0);
        c.local_get(addr);
        c.local_get(val2);
        c.i64_store(8);
        c.i32_const(T_RANGE);
        c.local_set(tag);
        c.local_get(addr);
        c.op(0xad);
        c.local_set(val);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "unsupported operand types");
        c.end();
        self.push();
    }

    fn h_iter_len(&mut self) {
        self.pop();
        let (tag, val, ids) = (self.tag, self.val, self.ids);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_RANGE);
        c.op(0x46);
        c.if_();
        // max(0, end - start)
        c.local_get(val);
        c.op(0xa7);
        c.i64_load(8);
        c.local_get(val);
        c.op(0xa7);
        c.i64_load(0);
        c.op(0x7d);
        c.local_set(val);
        c.local_get(val);
        c.i64_const(0);
        c.op(0x53);
        c.if_();
        c.i64_const(0);
        c.local_set(val);
        c.end();
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x46);
        c.local_get(tag);
        c.i32_const(T_MAP);
        c.op(0x46);
        c.op(0x72);
        c.if_();
        c.local_get(val);
        c.op(0xa7);
        c.i32_load(0);
        c.op(0xad);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.call(ids.chars_len);
        c.op(0xad);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "value is not iterable");
        c.end();
        c.end();
        c.end();
        self.push();
    }

    fn h_iter_get(&mut self) {
        self.pop2();
        let (tag, tag2, val, val2, ids) = (self.tag, self.tag2, self.val, self.val2, self.ids);
        let (n, k, addr) = (self.n, self.k, self.addr);
        let c = &mut self.c;
        // index must be an int
        c.local_get(tag2);
        c.i32_const(T_INT);
        c.op(0x47);
        c.if_();
        emit_fail(c, self.d, self.ids, self.line, "unsupported operand types");
        c.end();
        c.local_get(tag);
        c.i32_const(T_RANGE);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.op(0xa7);
        c.i64_load(0);
        c.local_get(val2);
        c.op(0x7c);
        c.local_set(val);
        c.i32_const(T_INT);
        c.local_set(tag);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.op(0xa7);
        c.local_set(addr); // header ptr
        c.local_get(addr);
        c.i32_load(0);
        c.local_set(n); // len
        c.local_get(val2);
        c.op(0xa7);
        c.local_set(k);
        // idx >= len (unsigned) -> out of range
        c.local_get(k);
        c.local_get(n);
        c.op(0x4f);
        c.if_();
        emit_fail(c, self.d, self.ids, self.line, "iteration index out of range");
        c.end();
        c.local_get(addr);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_MAP);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.op(0xa7);
        c.local_set(addr);
        c.local_get(addr);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(val2);
        c.op(0xa7);
        c.local_set(k);
        c.local_get(k);
        c.local_get(n);
        c.op(0x4f);
        c.if_();
        emit_fail(c, self.d, self.ids, self.line, "iteration index out of range");
        c.end();
        c.local_get(addr);
        c.i32_load(8);
        c.local_get(k);
        c.i32_const(5);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        c.else_();
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x46);
        c.if_();
        c.local_get(val);
        c.local_get(val2);
        c.call(ids.char_at);
        c.local_set(val);
        c.i32_const(T_STR);
        c.local_set(tag);
        c.else_();
        emit_fail(c, self.d, self.ids, self.line, "value is not iterable");
        c.end();
        c.end();
        c.end();
        c.end();
        self.push();
    }

    fn h_make_array(&mut self) {
        let (sp, a, addr, tmp, tag, val) =
            (self.sp, self.a, self.addr, self.tmp, self.tag, self.val);
        let ids = self.ids;
        {
            let c = &mut self.c;
            // header = alloc(16): [len @0, cap @4, data_ptr @8, pad @12]
            c.i32_const(16);
            c.call(ids.alloc);
            c.local_set(addr);
            // buffer = alloc(n * 16)
            c.local_get(a);
            c.i32_const(4);
            c.op(0x74);
            c.call(ids.alloc);
            c.local_set(tmp);
            // header.len = n, header.cap = n, header.data = buffer
            c.local_get(addr);
            c.local_get(a);
            c.i32_store(0);
            c.local_get(addr);
            c.local_get(a);
            c.i32_store(4);
            c.local_get(addr);
            c.local_get(tmp);
            c.i32_store(8);
            // copy n slots from the operand stack into the buffer
            c.local_get(tmp); // dest
            c.local_get(sp);
            c.local_get(a);
            c.op(0x6b); // sp - n
            c.i32_const(4);
            c.op(0x74);
            c.i32_const(STACK_BASE as i32);
            c.op(0x6a); // src
            c.local_get(a);
            c.i32_const(4);
            c.op(0x74); // len = n * 16
            c.memory_copy();
            // sp -= n
            c.local_get(sp);
            c.local_get(a);
            c.op(0x6b);
            c.local_set(sp);
            c.i32_const(T_ARRAY);
            c.local_set(tag);
            c.local_get(addr);
            c.op(0xad);
            c.local_set(val);
        }
        self.push();
    }

    fn h_get_index(&mut self) {
        // stack: [target, index]; tag/val = target, tag2/val2 = index
        self.pop2();
        let (tag, val, tag2, val2, ids) =
            (self.tag, self.val, self.tag2, self.val2, self.ids);
        let (idx, n, k) = (self.idx, self.n, self.k);
        let (d, line) = (self.d, self.line);
        {
            let c = &mut self.c;
            // array index (int index required)
            c.local_get(tag);
            c.i32_const(T_ARRAY);
            c.op(0x46);
            c.if_();
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "unsupported operand types");
            c.end();
            c.local_get(val);
            c.op(0xa7);
            c.local_set(idx); // header ptr
            c.local_get(idx);
            c.i32_load(0);
            c.local_set(n); // len
            c.local_get(val2);
            c.op(0xa7);
            c.local_set(k); // index
            // negative index
            c.local_get(k);
            c.i32_const(0);
            c.op(0x48);
            c.if_();
            c.local_get(k);
            c.local_get(n);
            c.op(0x6a);
            c.local_set(k);
            c.end();
            // bounds: k < 0 || k >= n
            c.local_get(k);
            c.i32_const(0);
            c.op(0x48);
            c.local_get(k);
            c.local_get(n);
            c.op(0x4e);
            c.op(0x72);
            c.if_();
            emit_fail(c, d, ids, line, "index out of range");
            c.end();
            // addr = data + k*16
            c.local_get(idx);
            c.i32_load(8);
            c.local_get(k);
            c.i32_const(4);
            c.op(0x74);
            c.op(0x6a);
            c.local_tee(self.addr);
            c.i32_load(0);
            c.local_set(tag);
            c.local_get(self.addr);
            c.i64_load(8);
            c.local_set(val);
            c.else_();
            // string index (int index required)
            c.local_get(tag);
            c.i32_const(T_STR);
            c.op(0x46);
            c.if_();
            c.local_get(tag2);
            c.i32_const(T_INT);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "unsupported operand types");
            c.end();
            c.local_get(val);
            c.call(ids.chars_len);
            c.local_set(n);
            c.local_get(val2);
            c.op(0xa7);
            c.local_set(k);
            c.local_get(k);
            c.i32_const(0);
            c.op(0x48);
            c.if_();
            c.local_get(k);
            c.local_get(n);
            c.op(0x6a);
            c.local_set(k);
            c.end();
            c.local_get(k);
            c.i32_const(0);
            c.op(0x48);
            c.local_get(k);
            c.local_get(n);
            c.op(0x4e);
            c.op(0x72);
            c.if_();
            emit_fail(c, d, ids, line, "index out of range");
            c.end();
            c.local_get(val);
            c.local_get(k);
            c.op(0xad);
            c.call(ids.char_at);
            c.local_set(val);
            c.i32_const(T_STR);
            c.local_set(tag);
            c.else_();
            // map index
            c.local_get(tag);
            c.i32_const(T_MAP);
            c.op(0x46);
            c.if_();
            c.local_get(val);
            c.op(0xa7);
            c.local_get(tag2);
            c.local_get(val2);
            c.call(ids.map_find);
            c.local_set(k);
            c.local_get(k);
            c.i32_const(0);
            c.op(0x48);
            c.if_();
            emit_fail(c, d, ids, line, "key not found");
            c.end();
            // value slot = data + k*32 + 16
            c.local_get(val);
            c.op(0xa7);
            c.i32_load(8);
            c.local_get(k);
            c.i32_const(5);
            c.op(0x74);
            c.op(0x6a);
            c.i32_const(16);
            c.op(0x6a);
            c.local_tee(idx);
            c.i32_load(0);
            c.local_set(tag);
            c.local_get(idx);
            c.i64_load(8);
            c.local_set(val);
            c.else_();
            emit_fail(c, d, ids, line, "unsupported operand types");
            c.end();
            c.end();
            c.end();
        }
        self.push();
    }

    fn h_set_index(&mut self) {
        // stack: [target, index, value]; after pop2: tag2/val2 = value, tag/val = index
        self.pop2();
        let (tag, val, tag2, val2, ids) =
            (self.tag, self.val, self.tag2, self.val2, self.ids);
        let (sp, idx, n, k, tmp, addr) =
            (self.sp, self.idx, self.n, self.k, self.tmp, self.addr);
        let (d, line) = (self.d, self.line);
        {
            let c = &mut self.c;
            // target slot sits at sp - 1 after the two pops
            c.local_get(sp);
            c.i32_const(1);
            c.op(0x6b);
            c.i32_const(4);
            c.op(0x74);
            c.i32_const(STACK_BASE as i32);
            c.op(0x6a);
            c.local_tee(addr);
            c.i32_load(0);
            c.local_set(tmp); // target tag
            c.local_get(addr);
            c.i32_load(8);
            c.local_set(idx); // header ptr
            // consume the target slot
            c.local_get(sp);
            c.i32_const(1);
            c.op(0x6b);
            c.local_set(sp);
            // array or map target
            c.local_get(tmp);
            c.i32_const(T_ARRAY);
            c.op(0x46);
            c.if_();
            c.local_get(tag);
            c.i32_const(T_INT);
            c.op(0x47);
            c.if_();
            emit_fail(c, d, ids, line, "unsupported operand types");
            c.end();
            c.local_get(idx);
            c.i32_load(0);
            c.local_set(n);
            c.local_get(val);
            c.op(0xa7);
            c.local_set(k);
            c.local_get(k);
            c.i32_const(0);
            c.op(0x48);
            c.if_();
            c.local_get(k);
            c.local_get(n);
            c.op(0x6a);
            c.local_set(k);
            c.end();
            c.local_get(k);
            c.i32_const(0);
            c.op(0x48);
            c.local_get(k);
            c.local_get(n);
            c.op(0x4e);
            c.op(0x72);
            c.if_();
            emit_fail(c, d, ids, line, "index out of range");
            c.end();
            c.local_get(idx);
            c.i32_load(8);
            c.local_get(k);
            c.i32_const(4);
            c.op(0x74);
            c.op(0x6a);
            c.local_set(addr);
            c.local_get(addr);
            c.local_get(tag2);
            c.i32_store(0);
            c.local_get(addr);
            c.local_get(val2);
            c.i64_store(8);
            c.else_();
            // map target
            c.local_get(tmp);
            c.i32_const(T_MAP);
            c.op(0x46);
            c.if_();
            c.local_get(idx);
            c.local_get(tag);
            c.local_get(val);
            c.local_get(tag2);
            c.local_get(val2);
            c.call(ids.map_put);
            c.else_();
            emit_fail(c, d, ids, line, "unsupported operand types");
            c.end();
            c.end();
            // leave the assigned value on the stack
            c.local_get(tag2);
            c.local_set(tag);
            c.local_get(val2);
            c.local_set(val);
        }
        self.push();
    }

    fn h_make_closure(&mut self) {
        let (sp, a, b, addr, tmp, tag, val) = (
            self.sp, self.a, self.b, self.addr, self.tmp, self.tag, self.val,
        );
        let ids = self.ids;
        {
            let c = &mut self.c;
            // header = alloc(16): [chunk_idx @0, ncap @4, data_ptr @8, pad @12]
            c.i32_const(16);
            c.call(ids.alloc);
            c.local_set(addr);
            c.local_get(b);
            c.i32_const(4);
            c.op(0x74);
            c.call(ids.alloc);
            c.local_set(tmp);
            c.local_get(addr);
            c.local_get(a);
            c.i32_store(0);
            c.local_get(addr);
            c.local_get(b);
            c.i32_store(4);
            c.local_get(addr);
            c.local_get(tmp);
            c.i32_store(8);
            c.local_get(b);
            c.i32_const(0);
            c.op(0x4a);
            c.if_();
            c.local_get(tmp);
            c.local_get(sp);
            c.local_get(b);
            c.op(0x6b);
            c.i32_const(4);
            c.op(0x74);
            c.i32_const(STACK_BASE as i32);
            c.op(0x6a);
            c.local_get(b);
            c.i32_const(4);
            c.op(0x74);
            c.memory_copy();
            c.local_get(sp);
            c.local_get(b);
            c.op(0x6b);
            c.local_set(sp);
            c.end();
            c.i32_const(T_CLOSURE);
            c.local_set(tag);
            c.local_get(addr);
            c.op(0xad);
            c.local_set(val);
        }
        self.push();
    }

    fn h_try(&mut self) {
        let (a, fp, base, sp, lsp, addr) =
            (self.a, self.fp, self.base, self.sp, self.lsp, self.addr);
        let (d, ids, line) = (self.d, self.ids, self.line);
        let c = &mut self.c;
        c.global_get(G_HSP);
        c.i32_const(HANDLER_SLOTS as i32);
        c.op(0x4f);
        c.if_();
        emit_fail(c, d, ids, line, "exception handler stack overflow");
        c.end();
        c.global_get(G_HSP);
        c.i32_const(5);
        c.op(0x74);
        c.i32_const(HANDLERS_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.local_get(fp);
        c.i32_store(0);
        c.local_get(addr);
        c.local_get(a);
        c.i32_store(4);
        c.local_get(addr);
        c.local_get(base);
        c.i32_store(8);
        c.local_get(addr);
        c.local_get(sp);
        c.i32_store(12);
        c.local_get(addr);
        c.local_get(lsp);
        c.i32_store(16);
        c.global_get(G_HSP);
        c.i32_const(1);
        c.op(0x6a);
        c.global_set(G_HSP);
    }

    fn h_end_try(&mut self) {
        let c = &mut self.c;
        c.global_get(G_HSP);
        c.i32_const(0);
        c.op(0x4a);
        c.if_();
        c.global_get(G_HSP);
        c.i32_const(1);
        c.op(0x6b);
        c.global_set(G_HSP);
        c.end();
    }

    fn h_throw(&mut self) {
        self.pop();
        let (tag, val, line, ids) = (self.tag, self.val, self.line, self.ids);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_STR);
        c.op(0x47);
        c.if_();
        c.local_get(tag);
        c.local_get(val);
        c.call(ids.str_of);
        c.local_set(val);
        c.end();
        c.local_get(line);
        c.global_set(G_THROW_LINE);
        c.local_get(val);
        c.global_set(G_THROW_VAL);
        let u = c.unwind.expect("unwind label set in run");
        c.br(u);
    }

    fn h_unpack_array(&mut self) {
        self.pop();
        let (a, tag, val, idx, n, k, addr, sp) = (
            self.a, self.tag, self.val, self.idx, self.n, self.k, self.addr, self.sp,
        );
        let (d, ids, line) = (self.d, self.ids, self.line);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_ARRAY);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "cannot destructure value as array");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_tee(idx);
        c.i32_load(0);
        c.local_set(n);
        c.local_get(n);
        c.local_get(a);
        c.op(0x48);
        c.if_();
        emit_fail(c, d, ids, line, "cannot destructure array: too short");
        c.end();
        c.local_get(idx);
        c.i32_load(8);
        c.local_set(n); // data ptr
        c.local_get(a);
        c.local_set(k);
        let ex = c.block();
        let lp = c.loop_();
        c.local_get(k);
        c.i32_const(0);
        c.op(0x4c);
        c.br_if(ex);
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6b);
        c.local_set(k);
        c.local_get(n);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        emit_push(c, d, ids, line, sp, tag, val, addr);
        c.br(lp);
        c.end();
        c.end();
    }

    fn h_unpack_map(&mut self) {
        self.pop();
        let (a, b, tag, val, tag2, val2, idx, n, k, tmp, addr, sp) = (
            self.a, self.b, self.tag, self.val, self.tag2, self.val2, self.idx, self.n, self.k,
            self.tmp, self.addr, self.sp,
        );
        let (d, ids, line) = (self.d, self.ids, self.line);
        let c = &mut self.c;
        c.local_get(tag);
        c.i32_const(T_MAP);
        c.op(0x47);
        c.if_();
        emit_fail(c, d, ids, line, "cannot destructure value as map");
        c.end();
        c.local_get(val);
        c.op(0xa7);
        c.local_set(idx); // map header ptr
        // consts[a] holds StrArray header ptr
        c.local_get(a);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(d.consts_abs as i32);
        c.op(0x6a);
        c.i32_load(8);
        c.local_tee(tmp);
        c.i32_load(0);
        c.local_set(n); // number of keys
        c.local_get(tmp);
        c.i32_load(8);
        c.local_set(b); // keys buffer ptr
        // pass 1: verify all keys exist
        c.i32_const(0);
        c.local_set(k);
        let v_ex = c.block();
        let v_lp = c.loop_();
        c.local_get(k);
        c.local_get(n);
        c.op(0x4e);
        c.br_if(v_ex);
        c.local_get(b);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag2);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val2);
        c.local_get(idx);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.map_find);
        c.i32_const(0);
        c.op(0x48);
        c.if_();
        emit_fail(c, d, ids, line, "key not found");
        c.end();
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(k);
        c.br(v_lp);
        c.end();
        c.end();
        // pass 2: push values in reverse order
        c.local_get(n);
        c.local_set(k);
        let p_ex = c.block();
        let p_lp = c.loop_();
        c.local_get(k);
        c.i32_const(0);
        c.op(0x4c);
        c.br_if(p_ex);
        c.local_get(k);
        c.i32_const(1);
        c.op(0x6b);
        c.local_set(k);
        c.local_get(b);
        c.local_get(k);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag2);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val2);
        c.local_get(idx);
        c.local_get(tag2);
        c.local_get(val2);
        c.call(ids.map_find);
        c.local_set(tmp);
        c.local_get(idx);
        c.i32_load(8);
        c.local_get(tmp);
        c.i32_const(5);
        c.op(0x74);
        c.op(0x6a);
        c.i32_const(16);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        emit_push(c, d, ids, line, sp, tag, val, addr);
        c.br(p_lp);
        c.end();
        c.end();
    }

    fn h_dup(&mut self) {
        let (sp, addr, tag, val) = (self.sp, self.addr, self.tag, self.val);
        let c = &mut self.c;
        c.local_get(sp);
        c.i32_const(0);
        c.op(0x4a);
        c.if_();
        c.local_get(sp);
        c.i32_const(1);
        c.op(0x6b);
        c.i32_const(4);
        c.op(0x74);
        c.i32_const(STACK_BASE as i32);
        c.op(0x6a);
        c.local_tee(addr);
        c.i32_load(0);
        c.local_set(tag);
        c.local_get(addr);
        c.i64_load(8);
        c.local_set(val);
        c.else_();
        c.i32_const(T_NIL);
        c.local_set(tag);
        c.i64_const(0);
        c.local_set(val);
        c.end();
        self.push();
    }

    fn handler(&mut self, op: WOp) {
        match op {
            WOp::Const => self.h_const(),
            WOp::Pop => self.h_pop(),
            WOp::True => self.push_const(T_BOOL, 1),
            WOp::False => self.push_const(T_BOOL, 0),
            WOp::Nil => self.push_const(T_NIL, 0),
            WOp::GetGlobal => self.h_get_global(),
            WOp::SetGlobal => self.h_set_global(),
            WOp::GetLocal => self.h_get_local(),
            WOp::SetLocal => self.h_set_local(),
            WOp::Add => self.h_add(),
            WOp::Sub => self.h_bin_num(0x7d, 0xa1, "unsupported operand types"),
            WOp::Mul => self.h_bin_num(0x7e, 0xa2, "unsupported operand types"),
            WOp::Div => self.h_div(),
            WOp::Mod => self.h_mod(),
            WOp::Neg => self.h_neg(),
            WOp::Not => self.h_not(),
            WOp::BitAnd => self.h_bitop(0x83, "unsupported operand types"),
            WOp::BitOr => self.h_bitop(0x84, "unsupported operand types"),
            WOp::BitXor => self.h_bitop(0x85, "unsupported operand types"),
            WOp::Shl => self.h_bitop(0x86, "unsupported operand types"),
            WOp::Shr => self.h_bitop(0x87, "unsupported operand types"),
            WOp::BitNot => self.h_bitnot(),
            WOp::Eq => self.h_eq(false),
            WOp::Ne => self.h_eq(true),
            WOp::Lt => self.h_cmp(0x46, -1),
            WOp::Le => self.h_cmp(0x47, 1),
            WOp::Gt => self.h_cmp(0x46, 1),
            WOp::Ge => self.h_cmp(0x47, -1),
            WOp::Jump => self.h_jump(),
            WOp::JumpIfFalse => self.h_jump_if(false),
            WOp::JumpIfTrue => self.h_jump_if(true),
            WOp::Call => self.h_call(),
            WOp::Return => self.h_return(true),
            WOp::MakeRange => self.h_make_range(),
            WOp::IterLen => self.h_iter_len(),
            WOp::IterGet => self.h_iter_get(),
            WOp::Dup => self.h_dup(),
            WOp::RetNil => self.h_return(false),
            WOp::Halt => self.c.return_(),
            WOp::MakeArray => self.h_make_array(),
            WOp::GetIndex => self.h_get_index(),
            WOp::SetIndex => self.h_set_index(),
            WOp::MakeClosure => self.h_make_closure(),
            WOp::Try => self.h_try(),
            WOp::EndTry => self.h_end_try(),
            WOp::Throw => self.h_throw(),
            WOp::UnpackArray => self.h_unpack_array(),
            WOp::UnpackMap => self.h_unpack_map(),
        }
    }
}

/// All internal opcodes in table order.
const OPS: [WOp; WOp::COUNT] = [
    WOp::Const,
    WOp::Pop,
    WOp::True,
    WOp::False,
    WOp::Nil,
    WOp::GetGlobal,
    WOp::SetGlobal,
    WOp::GetLocal,
    WOp::SetLocal,
    WOp::Add,
    WOp::Sub,
    WOp::Mul,
    WOp::Div,
    WOp::Mod,
    WOp::Neg,
    WOp::Not,
    WOp::BitAnd,
    WOp::BitOr,
    WOp::BitXor,
    WOp::Shl,
    WOp::Shr,
    WOp::BitNot,
    WOp::Eq,
    WOp::Ne,
    WOp::Lt,
    WOp::Le,
    WOp::Gt,
    WOp::Ge,
    WOp::Jump,
    WOp::JumpIfFalse,
    WOp::JumpIfTrue,
    WOp::Call,
    WOp::Return,
    WOp::MakeRange,
    WOp::IterLen,
    WOp::IterGet,
    WOp::Dup,
    WOp::RetNil,
    WOp::Halt,
    WOp::MakeArray,
    WOp::GetIndex,
    WOp::SetIndex,
    WOp::MakeClosure,
    WOp::Try,
    WOp::EndTry,
    WOp::Throw,
    WOp::UnpackArray,
    WOp::UnpackMap,
];

/// Emit the `run` function: the dispatch loop around every handler.
fn emit_run(m: &mut ModuleBuilder, l: &Lowered, d: &DataLayout, ids: Ids) -> u32 {
    let mut it = Interp::new(d, ids);
    let main_locals = l.chunks.first().map_or(0, |c| c.nlocals);
    // No instructions (an empty Program): an empty entry function.
    if l.instrs.is_empty() {
        return m.add_func(vec![], vec![], it.c);
    }
    // Entry frame: main chunk's locals are nil-initialized.
    it.c.i32_const(LOCALS_BASE as i32);
    it.c.i32_const(0);
    it.c.i32_const((main_locals * 16) as i32);
    it.c.memory_fill();
    it.c.i32_const(main_locals as i32);
    it.c.local_set(it.lsp);

    let dispatch = it.c.loop_();
    let unwind = it.c.block();
    it.c.unwind = Some(unwind);
    let outer = it.c.block();
    let mut labels: Vec<usize> = Vec::with_capacity(WOp::COUNT);
    for _ in 0..WOp::COUNT {
        labels.push(it.c.block());
    }
    it.fetch();
    it.c.local_get(it.op);
    it.c.br_table(&labels, outer);
    for i in (0..WOp::COUNT).rev() {
        it.c.end();
        it.handler(OPS[i]);
        it.c.br(dispatch);
    }
    it.c.end(); // outer
    it.c.unreachable();
    it.c.end(); // unwind
    it.c.unwind = None;
    // Unwind path: if a try handler is active, restore it and push the message.
    it.c.global_get(G_HSP);
    it.c.op(0x45);
    it.c.if_();
    it.c.global_get(G_THROW_LINE);
    it.c.global_get(G_THROW_VAL);
    it.c.op(0xa7);
    it.c.global_get(G_THROW_VAL);
    it.c.i64_const(32);
    it.c.op(0x88);
    it.c.op(0xa7);
    it.c.call(ids.fail_msg);
    it.c.unreachable();
    it.c.end();
    it.c.global_get(G_HSP);
    it.c.i32_const(1);
    it.c.op(0x6b);
    it.c.global_set(G_HSP);
    it.c.global_get(G_HSP);
    it.c.i32_const(5);
    it.c.op(0x74);
    it.c.i32_const(HANDLERS_BASE as i32);
    it.c.op(0x6a);
    it.c.local_tee(it.addr);
    it.c.i32_load(0);
    it.c.local_set(it.fp);
    it.c.local_get(it.addr);
    it.c.i32_load(4);
    it.c.local_set(it.ip);
    it.c.local_get(it.addr);
    it.c.i32_load(8);
    it.c.local_set(it.base);
    it.c.local_get(it.addr);
    it.c.i32_load(12);
    it.c.local_set(it.sp);
    it.c.local_get(it.addr);
    it.c.i32_load(16);
    it.c.local_set(it.lsp);
    it.c.i32_const(T_STR);
    it.c.local_set(it.tag);
    it.c.global_get(G_THROW_VAL);
    it.c.local_set(it.val);
    emit_push(
        &mut it.c,
        d,
        ids,
        it.line,
        it.sp,
        it.tag,
        it.val,
        it.addr,
    );
    it.c.br(dispatch);
    it.c.end(); // dispatch loop
    it.c.unreachable();
    m.add_func(vec![], vec![], it.c)
}

// ---------------------------------------------------------------------------
// Module assembly
// ---------------------------------------------------------------------------

fn build_module(l: &Lowered, d: &DataLayout, source_name: &str) -> Vec<u8> {
    let mut m = ModuleBuilder::new();

    // WASI import: fd_write(fd, iovs, iovs_len, nwritten) -> errno
    let ft = m.type_idx(&Sig {
        params: vec![Vt::I32, Vt::I32, Vt::I32, Vt::I32],
        results: vec![Vt::I32],
    });
    m.imports.push((
        "wasi_snapshot_preview1".to_string(),
        "fd_write".to_string(),
        ft,
    ));

    // Mutable globals: G_HEAP, G_HSP, G_THROWING, G_THROW_VAL, G_THROW_LINE, G_PARSE_OK, G_DEPTH.
    let i32_init = |v: i32| {
        let mut init = vec![0x41];
        sleb32(v, &mut init);
        init
    };
    let i64_init = |v: i64| {
        let mut init = vec![0x42];
        sleb64(v, &mut init);
        init
    };
    m.globals.push((Vt::I32, true, i32_init(d.heap_base as i32)));
    m.globals.push((Vt::I32, true, i32_init(0)));
    m.globals.push((Vt::I32, true, i32_init(0)));
    m.globals.push((Vt::I64, true, i64_init(0)));
    m.globals.push((Vt::I32, true, i32_init(0)));
    m.globals.push((Vt::I32, true, i32_init(0)));
    m.globals.push((Vt::I32, true, i32_init(0)));

    // Helpers, in dependency order.
    let mut ids = Ids::default();
    ids.write = gen_write(&mut m, d);
    ids.itoa = gen_itoa(&mut m, d);
    ids.fail_msg = gen_fail_msg(&mut m, d, ids);
    ids.alloc = gen_alloc(&mut m, d, ids);
    ids.print_int_fd = gen_print_int_fd(&mut m, d, ids);
    ids.fmt_f64 = gen_fmt_f64(&mut m, d, ids);
    ids.print_f64 = gen_print_f64(&mut m, d, ids);
    ids.concat = gen_concat(&mut m, d, ids);
    ids.str_eq = gen_str_eq(&mut m, d);
    ids.str_cmp = gen_str_cmp(&mut m, d);
    ids.chars_len = gen_chars_len(&mut m, d);
    ids.char_at = gen_char_at(&mut m, d, ids);
    ids.int_to_str = gen_int_to_str(&mut m, d, ids);
    ids.str_of = (m.imports.len() + m.funcs.len()) as u32;
    let str_of_id = gen_str_of(&mut m, d, ids);
    debug_assert_eq!(ids.str_of, str_of_id);
    ids.print_value = gen_print_value(&mut m, d, ids);
    ids.print_args = gen_print_args(&mut m, d, ids);
    ids.truthy = gen_truthy(&mut m, d);
    ids.eqv = (m.imports.len() + m.funcs.len()) as u32;
    let eqv_id = gen_eqv(&mut m, d, ids);
    debug_assert_eq!(ids.eqv, eqv_id);
    ids.cmpv = gen_cmpv(&mut m, d, ids);
    ids.map_find = gen_map_find(&mut m, d, ids);
    ids.map_new = gen_map_new(&mut m, d, ids);
    ids.map_put = gen_map_put(&mut m, d, ids);
    ids.arr_append = gen_arr_append(&mut m, d, ids);
    ids.parse_int = gen_parse_int(&mut m, d);
    ids.parse_float = gen_parse_float(&mut m, d);
    ids.round_f64 = gen_round_f64(&mut m);
    ids.str_find_bytes = gen_str_find_bytes(&mut m);
    ids.str_count_chars = gen_str_count_chars(&mut m);
    ids.str_starts_with = gen_str_starts_with(&mut m);
    ids.str_ends_with = gen_str_ends_with(&mut m, ids);
    ids.str_repeat = gen_str_repeat(&mut m, ids);
    ids.utf8_len = gen_utf8_len(&mut m);
    ids.utf8_ord = gen_utf8_ord(&mut m);
    ids.utf8_chr = gen_utf8_chr(&mut m, ids);
    ids.buf_push_byte = gen_buf_push_byte(&mut m, ids);
    ids.buf_push_utf8 = gen_buf_push_utf8(&mut m, ids);
    ids.is_ws_cp = gen_is_ws_cp(&mut m, d);
    ids.str_case = gen_str_case(&mut m, d, ids);
    ids.str_trim = gen_str_trim(&mut m, ids);
    ids.arr_new = gen_arr_new(&mut m, ids);
    ids.str_chars = gen_str_chars(&mut m, ids);
    ids.str_lines = gen_str_lines(&mut m, ids);
    ids.str_split = gen_str_split(&mut m, ids);
    ids.str_replace = gen_str_replace(&mut m, ids);
    ids.str_reverse = gen_str_reverse(&mut m, ids);
    ids.str_slice = gen_str_slice(&mut m, ids);
    ids.arr_sort = gen_arr_sort(&mut m, ids);
    ids.swap_bytes = gen_swap_bytes(&mut m);
    ids.reverse_bits = gen_reverse_bits(&mut m);
    ids.hypot_f64 = gen_hypot_f64(&mut m);
    ids.ln_f64 = gen_ln_f64(&mut m);
    ids.exp_f64 = gen_exp_f64(&mut m);
    ids.pow_f64 = gen_pow_f64(&mut m, ids);
    ids.sha256_raw = gen_sha256_raw(&mut m, d);
    ids.sha256_hex = gen_sha256_hex(&mut m, d, ids);
    ids.hmac_sha256 = gen_hmac_sha256(&mut m, d, ids);
    ids.crc32 = gen_crc32(&mut m);
    ids.adler32 = gen_adler32(&mut m);
    ids.json_skip_ws = gen_json_skip_ws(&mut m, d);
    ids.json_hex4 = gen_json_hex4(&mut m, d);
    ids.json_parse_str = gen_json_parse_str(&mut m, d, ids);
    ids.json_parse_num = gen_json_parse_num(&mut m, d, ids);
    ids.json_parse_val = (m.imports.len() + m.funcs.len()) as u32;
    let jpv_id = gen_json_parse_val(&mut m, d, ids);
    debug_assert_eq!(ids.json_parse_val, jpv_id);
    ids.json_parse_top = gen_json_parse_top(&mut m, d, ids);
    ids.json_escape_str = gen_json_escape_str(&mut m, ids);
    ids.json_write_val = (m.imports.len() + m.funcs.len()) as u32;
    let jwv_id = gen_json_write_val(&mut m, d, ids);
    debug_assert_eq!(ids.json_write_val, jwv_id);
    ids.json_serialize = gen_json_serialize(&mut m, ids);
    ids.re_emit = gen_re_push16_helper(&mut m, ids, 48, d);
    ids.re_class_push = gen_re_push16_helper(&mut m, ids, 64, d);
    ids.re_shift_split = gen_re_shift_split(&mut m, d, ids);
    ids.re_copy_range = gen_re_copy_range(&mut m, d, ids);
    ids.re_peek_cp = gen_re_peek_next_cp(&mut m, d, ids, false);
    ids.re_next_cp = gen_re_peek_next_cp(&mut m, d, ids, true);
    ids.re_parse_uint = gen_re_parse_uint(&mut m, d, ids);
    ids.re_parse_class = gen_re_parse_class(&mut m, d, ids);
    let next_f = (m.imports.len() + m.funcs.len()) as u32;
    ids.re_parse_atom = next_f;
    ids.re_parse_repeat = next_f + 1;
    ids.re_parse_concat = next_f + 2;
    ids.re_parse_alt = next_f + 3;
    let rpa = gen_re_parse_atom(&mut m, d, ids);
    let rpr = gen_re_parse_repeat(&mut m, d, ids);
    let rpc = gen_re_parse_concat(&mut m, d, ids);
    let rpl = gen_re_parse_alt(&mut m, d, ids);
    debug_assert_eq!(ids.re_parse_atom, rpa);
    debug_assert_eq!(ids.re_parse_repeat, rpr);
    debug_assert_eq!(ids.re_parse_concat, rpc);
    debug_assert_eq!(ids.re_parse_alt, rpl);
    ids.re_compile = gen_re_compile(&mut m, d, ids);
    ids.re_exec_at = gen_re_exec_at(&mut m, d, ids);
    ids.re_find_from = gen_re_find_from(&mut m, d, ids);
    ids.re_replace_str = gen_re_replace_str(&mut m, d, ids);
    ids.run = emit_run(&mut m, l, d, ids);

    m.exports.push(("_start".to_string(), 0, ids.run));
    m.exports.push(("memory".to_string(), 2, 0));
    m.memory_pages = d.pages;
    m.data = d.data.clone();
    m.to_bytes(Some(source_name))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler;
    use crate::lexer;
    use crate::parser;

    fn compile(src: &str) -> Result<crate::bytecode::Program, String> {
        lexer::lex(src)
            .and_then(parser::parse_program)
            .and_then(|stmts| compiler::compile(&stmts))
    }

    fn wasm_of(src: &str) -> Vec<u8> {
        let p = compile(src).expect("nova compile");
        compile_to_wasm(&p, "test.nova").expect("wasm compile")
    }

    fn uleb_at(b: &[u8], mut i: usize) -> (u32, usize) {
        let mut v = 0u32;
        let mut shift = 0;
        loop {
            let byte = b[i];
            v |= ((byte & 0x7f) as u32) << shift;
            i += 1;
            shift += 7;
            if byte & 0x80 == 0 {
                return (v, i);
            }
        }
    }

    /// `(section id, payload start, payload len)` for every section, with the
    /// module magic/version checked and the payloads asserted to tile the
    /// whole binary exactly.
    fn sections(b: &[u8]) -> Vec<(u8, usize, usize)> {
        assert!(b.len() > 8);
        assert_eq!(
            &b[..8],
            &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00],
            "magic + version"
        );
        let mut out = Vec::new();
        let mut i = 8;
        while i < b.len() {
            let id = b[i];
            let (len, next) = uleb_at(b, i + 1);
            assert!(next + len as usize <= b.len(), "section {} overruns", id);
            out.push((id, next, len as usize));
            i = next + len as usize;
        }
        assert_eq!(i, b.len(), "section lengths must tile the module exactly");
        out
    }

    fn section_text(b: &[u8], secs: &[(u8, usize, usize)], id: u8) -> String {
        let (_, off, len) = secs.iter().find(|s| s.0 == id).expect("section present");
        String::from_utf8_lossy(&b[*off..*off + *len]).into_owned()
    }

    #[test]
    fn magic_version_and_sections() {
        let b = wasm_of("print(1 + 2);");
        let secs = sections(&b);
        let ids: Vec<u8> = secs.iter().map(|s| s.0).collect();
        // type, import, function, memory, global, export, code, data, name(custom)
        assert_eq!(ids, vec![1, 2, 3, 5, 6, 7, 10, 11, 0]);
        let mut uniq = ids.clone();
        uniq.dedup();
        assert_eq!(uniq, ids, "no section repeats");
    }

    #[test]
    fn imports_fd_write_and_exports_start() {
        let b = wasm_of("print(1 + 2);");
        let secs = sections(&b);
        let import = section_text(&b, &secs, 2);
        assert!(import.contains("wasi_snapshot_preview1"), "{}", import);
        assert!(import.contains("fd_write"), "{}", import);
        let export = section_text(&b, &secs, 7);
        assert!(export.contains("_start"), "{}", export);
        assert!(export.contains("memory"), "{}", export);
    }

    #[test]
    fn data_section_carries_constants_and_tables() {
        let src = r#"print("hello wasm", 42);"#;
        let b = wasm_of(src);
        let secs = sections(&b);
        let data = section_text(&b, &secs, 11);
        assert!(data.contains("hello wasm"), "string constant missing");
        let lowered = Lowered::build(&compile(src).unwrap()).unwrap();
        assert!(lowered.instrs.len() >= 5, "{:?}", lowered.instrs);
        assert_eq!(lowered.chunks.len(), 1);
    }

    #[test]
    fn output_is_deterministic() {
        let a = wasm_of("fn f(n) { return n * 2; } print(f(21));");
        let b = wasm_of("fn f(n) { return n * 2; } print(f(21));");
        assert_eq!(a, b);
    }

    #[test]
    fn every_jump_target_is_in_bounds() {
        let src = r#"
fn fib(n) {
    if n < 2 { return n; }
    return fib(n - 1) + fib(n - 2);
}
let i = 0;
while i < 10 { print(fib(i)); i += 1; }
for k in 0..5 { if k == 2 { continue; } print(k); }
"#;
        let lowered = Lowered::build(&compile(src).unwrap()).unwrap();
        let n = lowered.instrs.len() as i32;
        for ins in &lowered.instrs {
            if matches!(ins.op, WOp::Jump | WOp::JumpIfFalse | WOp::JumpIfTrue) {
                assert!(ins.a >= 0 && ins.a < n, "jump out of bounds: {:?}", ins);
            }
        }
    }

    #[test]
    fn unsupported_features_are_rejected_at_compile_time() {
        // Every Nova bytecode opcode is now lowered; unsupported stdlib builtins
        // are still rejected cleanly at compile time rather than emitting traps.
        let cases = [
            ("print(read_file(\"x.txt\"));", "builtin 'read_file'"),
            ("print(http_get(\"http://x\"));", "builtin 'http_get'"),
            ("print(tcp_connect(\"127.0.0.1\", 80));", "builtin 'tcp_connect'"),
        ];
        for (src, feature) in cases {
            let p = compile(src).unwrap();
            let err = compile_to_wasm(&p, "t.nova").unwrap_err();
            assert_eq!(
                err,
                format!("wasm: {} is not supported by the WASM backend yet", feature),
                "source: {}",
                src
            );
        }
    }

    #[test]
    fn unsupported_builtin_is_rejected_at_compile_time() {
        let p = compile("print(time_ms());").unwrap();
        let err = compile_to_wasm(&p, "t.nova").unwrap_err();
        assert_eq!(
            err,
            "wasm: builtin 'time_ms' is not supported by the WASM backend yet"
        );
    }

    #[test]
    fn empty_program_still_emits_a_valid_module() {
        let b = wasm_of("");
        let secs = sections(&b);
        assert!(secs.iter().any(|s| s.0 == 10), "code section present");
        assert!(secs.iter().any(|s| s.0 == 11), "data section present");
    }

    // ---- execution (needs node with WASI; skipped when node is absent) ----

    const WASI_RUNNER: &str = r#"
const { WASI } = require('node:wasi');
const fs = require('node:fs');
const bytes = fs.readFileSync(process.argv[2]);
if (!WebAssembly.validate(bytes)) { try { new WebAssembly.Module(bytes); } catch (e) { console.error('invalid wasm:', e.message); } process.exit(2); }
const wasi = new WASI({ version: 'preview1', args: [], env: {} });
const mod = new WebAssembly.Module(bytes);
const inst = new WebAssembly.Instance(mod, wasi.getImportObject());
wasi.start(inst);
"#;

    fn node_available() -> bool {
        std::process::Command::new("node")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run_under_node(wasm: &[u8]) -> String {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nova_wasm_test_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wasm_path = dir.join("prog.wasm");
        let js_path = dir.join("run.js");
        std::fs::write(&wasm_path, wasm).unwrap();
        std::fs::write(&js_path, WASI_RUNNER).unwrap();
        let out = std::process::Command::new("node")
            .arg(&js_path)
            .arg(&wasm_path)
            .output()
            .expect("node runs");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.status.success(),
            "wasm run failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn check_output(src: &str, expected: &str) {
        if !node_available() {
            return;
        }
        assert_eq!(run_under_node(&wasm_of(src)), expected, "source: {}", src);
    }

    #[test]
    fn executes_fib() {
        check_output(
            r#"
fn fib(n) {
    if n < 2 { return n; }
    return fib(n - 1) + fib(n - 2);
}
for i in 0..10 { print("fib(" + str(i) + ") =", fib(i)); }
"#,
            "fib(0) = 0\nfib(1) = 1\nfib(2) = 1\nfib(3) = 2\nfib(4) = 3\nfib(5) = 5\nfib(6) = 8\nfib(7) = 13\nfib(8) = 21\nfib(9) = 34\n",
        );
    }

    #[test]
    fn executes_fizzbuzz() {
        check_output(
            r#"
for i in 1..16 {
    if i % 15 == 0 { print("FizzBuzz"); }
    else if i % 3 == 0 { print("Fizz"); }
    else if i % 5 == 0 { print("Buzz"); }
    else { print(i); }
}
"#,
            "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz\n",
        );
    }

    #[test]
    fn executes_strings_bitwise_and_while() {
        check_output(
            r#"let s = ""; let x = 0;
while x < 8 { s += str(x & 3); x += 1; }
print(s, x, 1 << 6, 255 >> 4, ~0);"#,
            "01230123 8 64 15 -1\n",
        );
    }

    #[test]
    fn executes_functions_globals_and_recursion() {
        check_output(
            r#"
let calls = 0;
fn fact(n) {
    calls += 1;
    if n <= 1 { return 1; }
    return n * fact(n - 1);
}
print(fact(20), fact(0), calls);
"#,
            "2432902008176640000 1 21\n",
        );
    }

    #[test]
    fn executes_floats_and_comparisons() {
        check_output(
            r#"print(1.5 + 2.25, 10.0 / 4.0, 1.5 < 2.5, 2.0 >= 2, 1 == 1.0);"#,
            "3.75 2.5 true true true\n",
        );
    }

    #[test]
    fn executes_string_iteration_and_comparison() {
        check_output(
            "for ch in \"abc\" { print(ch); }\nprint(\"abc\" < \"abd\", \"same\" == \"same\", len(\"h\u{e9}llo\"));",
            "a\nb\nc\ntrue true 5\n",
        );
    }

    fn run_under_node_raw(wasm: &[u8]) -> (bool, String, String) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nova_wasm_raw_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wasm_path = dir.join("prog.wasm");
        let js_path = dir.join("run.js");
        std::fs::write(&wasm_path, wasm).unwrap();
        std::fs::write(&js_path, WASI_RUNNER).unwrap();
        let out = std::process::Command::new("node")
            .arg(&js_path)
            .arg(&wasm_path)
            .output()
            .expect("node runs");
        let _ = std::fs::remove_dir_all(&dir);
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn check_wasm_fails(src: &str, expected_substr: &str) {
        if !node_available() {
            return;
        }
        let (ok, _out, err) = run_under_node_raw(&wasm_of(src));
        assert!(!ok, "expected failure for: {}", src);
        assert!(
            err.contains(expected_substr),
            "expected stderr containing {:?}, got {:?}",
            expected_substr,
            err
        );
    }

    fn check_matches_vm(src: &str) {
        if !node_available() {
            return;
        }
        let prog = compile(src).expect("nova compile");
        let mut machine = crate::vm::VM::new();
        machine.set_output_capture(true);
        machine.run_program(&prog).expect("vm run");
        let vm_out = machine.take_output();
        let wasm = compile_to_wasm(&prog, "parity.nova").expect("wasm compile");
        let wasm_out = run_under_node(&wasm);
        assert_eq!(wasm_out, vm_out, "VM vs WASM mismatch for:\n{}", src);
    }

    #[test]
    fn executes_arrays_operations_and_iteration() {
        check_matches_vm(
            r#"
let a = [1, "two", true, nil];
print(a, len(a), type(a));
print(a[0], a[-1], a[1]);
a[1] = "TWO";
let b = push(a, 5);
print(a, b == a, len(a));
let last = pop(a);
print(last, len(a), a);
for x in a { print("item:", x); }
print(str([1, [2, 3]]), [] == [], [1, 2] == [1, 2], [1, 2] == [2, 1]);
"#,
        );
    }

    #[test]
    fn executes_maps_operations_and_iteration() {
        check_matches_vm(
            r#"
let m = {"a": 1, "b": 2};
print(m, len(m), type(m));
print(m["a"], has(m, "b"), has(m, "z"));
print(get(m, "a"), get(m, "z"), get(m, "z", 99));
m["a"] = 10;
m["c"] = 3;
print(keys(m), values(m));
print(del(m, "b"), del(m, "b"), len(m));
for k in m { print("key:", k, "val:", m[k]); }
let e = map();
let m2 = map(["x", 1, "y", 2, "x", 9]);
print(e, m2, {"y": 2, "x": 9} == m2, {"y": 2, "x": 8} == m2);
print(str({"k": [1, {"nested": true}]}));
"#,
        );
    }

    #[test]
    fn executes_deep_equality_and_range_display() {
        check_matches_vm(
            r#"
print(range(1, 4) == range(1, 4), range(1, 4) == range(1, 5));
print([[1, 1.0], {"a": [2, 3]}] == [[1.0, 1], {"a": [2, 3]}]);
print(type(print), str(print));
fn helper(x) { return x; }
print(type(helper), str(helper));
print(int("  -42  "), int("+7"), int(3.9), int(true), int(false), int(nil));
print(int("9223372036854775807"), int("-9223372036854775808"));
print(float("  3.5 "), float("-0.25"), float("2e3"), float("5e-2"), float(true), float(false), float(4));
"#,
        );
    }

    #[test]
    fn executes_closures_and_higher_order_functions() {
        check_matches_vm(
            r#"
fn make_adder(x) {
    return fn(y) { x + y };
}
let add5 = make_adder(5);
let add10 = make_adder(10);
print(type(add5), str(add5), add5(3), add10(3));
let v = 100;
let snap = fn(d) { v + d };
v = 999;
print(snap(1));
let base = 1;
let f = fn(a) { fn(b) { a + b + base } };
print(f(2)(3));
fn apply_twice(g, x) { return g(g(x)); }
print(apply_twice(fn(n) { n * 2 }, 3));
"#,
        );
    }

    #[test]
    fn executes_try_catch_throw_and_runtime_errors() {
        check_matches_vm(
            r#"
try { throw "boom"; } catch e { print("c1:", e); }
try { throw 123; } catch e { print("c2:", e); }
try { let x = 1 / 0; print(x); } catch e { print("c3: ok"); }
try { let x = 1 % 0; print(x); } catch e { print("c4: ok"); }
try { let a = []; pop(a); } catch e { print("c5:", e); }
try { let m = {}; print(m["nope"]); } catch e { print("c6: ok"); }
try { let a = [1]; print(a[5]); } catch e { print("c7: ok"); }
try { print(1 < "a"); } catch e { print("c8: ok"); }
try { assert(false, "bad state"); } catch e { print("c9:", e); }
try { print(int("abc")); } catch e { print("c10: ok"); }
try { print(float("1.2.3")); } catch e { print("c11: ok"); }
try {
    try { throw "inner"; } catch e { throw "re:" + e; }
} catch e2 { print("c12:", e2); }
fn early_ret() {
    try { return 42; } catch e { return 0; }
}
print("r:", early_ret());
try { throw "after"; } catch e { print("c13:", e); }
"#,
        );
    }

    #[test]
    fn executes_array_and_map_destructuring() {
        check_matches_vm(
            r#"
let [a, b, c] = [10, 20, 30];
print(a, b, c);
let {name, score} = {"score": 99, "name": "nova"};
print(name, score);
try { let [x, y] = [1]; print(x, y); } catch e { print("d1: ok"); }
try { let {missing} = {"a": 1}; print(missing); } catch e { print("d2: ok"); }
try { let [x] = 42; print(x); } catch e { print("d3: ok"); }
try { let {x} = [1]; print(x); } catch e { print("d4: ok"); }
"#,
        );
    }

    #[test]
    fn uncaught_runtime_error_exits_nonzero() {
        check_wasm_fails("throw \"fatal\";", "fatal");
        check_wasm_fails("print(int(\"9223372036854775808\"));", "cannot convert value to int");
        check_wasm_fails("let m = {}; print(m[\"k\"]);", "key not found");
    }

    #[test]
    fn deeply_nested_containers_do_not_overflow_stack() {
        check_matches_vm(
            r#"
let a = [];
let b = [];
for i in 0..120 {
    a = [a];
    b = [b];
}
print(a == b);
print(str(a));
"#,
        );
    }

    #[test]
    fn map_and_array_growth_preserve_elements() {
        check_matches_vm(
            r#"
let a = [];
for i in 0..40 { push(a, i * 2); }
let m = map();
for i in 0..40 { m["k" + str(i)] = i; }
print(len(a), a[0], a[39], a[-1]);
print(len(m), m["k0"], m["k39"], has(m, "k20"));
"#,
        );
    }

    #[test]
    fn executes_fstring_coercion_via_h_add() {
        check_matches_vm(
            r#"
print(1 + "a", "a" + 1);
print(true + "!", "!" + false);
print(nil + "?", "?" + nil);
print(1.5 + "x", "x" + 2.25);
print([1, 2] + "!", "!" + [3]);
print({"k": 1} + "!", "!" + {"a": 2});
let x = nil;
print(f"n={42} f={1.5} b={true} z={nil} a={[1, 2]} q={x ?? \"no\"}");
"#,
        );
    }

    #[test]
    fn shadowed_unsupported_builtin_compiles_and_matches_vm() {
        check_matches_vm(
            r#"
let env = map();
env["k"] = 7;
print(env["k"]);
let time_ms = 123;
fn read_env() { return env["k"] + time_ms; }
print(read_env());
"#,
        );
        for bad in [
            "print(env(\"PATH\"));",
            "let env = env(\"PATH\"); print(env);",
            "fn f() { let x = env(\"PATH\"); } f();",
        ] {
            let p = compile(bad).unwrap();
            let err = compile_to_wasm(&p, "t.nova").unwrap_err();
            assert_eq!(
                err,
                "wasm: builtin 'env' is not supported by the WASM backend yet",
                "source: {}",
                bad
            );
        }
    }

    #[test]
    fn executes_pow_and_crypto_matching_vm() {
        check_matches_vm(
            r#"
print(pow(2, 10), pow(2, 0), pow(0, 0), pow(-2, 3));
print(pow(2, 62), pow(2, 63));
print(pow(2, -1), pow(9.0, 0.5), pow(2.0, 3), pow(-2.0, 3), pow(-2.0, 2));
print(sha256(""));
print(sha256("abc"));
print(sha256(repeat("a", 55)));
print(sha256(repeat("a", 56)));
print(sha256(repeat("a", 64)));
print(sha256(repeat("a", 130)));
print(hmac_sha256("key", "The quick brown fox jumps over the lazy dog"));
print(hmac_sha256(repeat("k", 80), "msg"));
print(crc32(""), crc32("123456789"));
print(adler32(""), adler32("Wikipedia"));
"#,
        );
    }

    #[test]
    fn executes_unicode_case_and_trim_matching_vm() {
        check_matches_vm(
            r#"
print(upper("café"), upper("straße"), upper("über"), upper("привет"), upper("αβγ"));
print(lower("CAFÉ"), lower("ÜBER"), lower("ПРИВЕТ"), lower("ΑΒΓ"));
print(trim("  \t\u{00a0}\u{2003}hello\u{3000}\r\n  "));
"#,
        );
    }

    #[test]
    fn executes_json_builtins_matching_vm() {
        check_matches_vm(
            r#"
let j = "{\"a\":1,\"b\":1.5,\"c\":1.0,\"d\":1e2,\"e\":true,\"f\":false,\"g\":null,\"h\":\"x\\n\\u0041\\uD83D\\uDE00\",\"i\":[1,[2,3]],\"dup\":1,\"dup\":2}";
let v = json_parse(j);
print(type(v["a"]), type(v["b"]), type(v["c"]), type(v["d"]));
print(v["e"], v["f"], v["g"], v["h"], v["dup"], v["i"][1][1]);
print(json_stringify(v));
print(json_pretty({"k": [1, 2], "empty": {}}));
print(json_valid("{}"), json_valid("[1,2,]"), json_valid("01"), json_valid("{\"a\":1}x"), json_valid("\"\\u0000\""));
try { json_parse("{bad"); } catch e { print("jp1: ok"); }
try { json_stringify(fn() { 1 }); } catch e { print("js1: ok"); }
try { json_stringify(map([1, 2])); } catch e { print("js2: ok"); }
try { json_stringify(0.0 / 0.0); } catch e { print("js3: ok"); }
"#,
        );
    }

    #[test]
    fn executes_regex_builtins_matching_vm() {
        check_matches_vm(
            r#"
print(re_match("\\d+", "abc123def"), re_match("^\\d+$", "abc123"));
print(re_find("[a-z]+", "123hello456"), re_find("xyz", "abc"));
print(re_find_all("\\d+", "a1 b22 c333"));
print(re_find_all("a|b|c", "xaybzc"));
print(re_replace("(\\w+)=(\\d+)", "a=1 b=22", "$2:$1($$)"));
print(re_replace("a*", "bb", "X"));
print(re_split("[,;]+\\s*", "a, b;;c,d"));
print(re_groups("(\\d{4})-(\\d{2})-(\\d{2})", "date 2026-12-29!"));
print(re_groups("^(?:foo|bar)(\\d+)?$", "bar"));
print(re_find("[a-z]{2,4}?", "abcdef"));
try { re_match("[unclosed", "a"); } catch e { print("re1: ok"); }
try { re_match("a(b", "ab"); } catch e { print("re2: ok"); }
"#,
        );
    }
}




