//! Nova bytecode binary serialization (`.novac`) — encoder + safe loader.
//!
//! # Format (version 2)
//!
//! Header (10 bytes, fixed):
//! ```text
//!   4 bytes  magic        b"NOVB"
//!   2 bytes  version      u16 LE = 2
//!   4 bytes  checksum     u32 LE = CRC-32 (IEEE, poly 0xEDB88320) of the payload
//! ```
//! followed by the **payload** (all integers inside the payload are either
//! unsigned LEB128 varints or fixed little-endian where noted):
//! ```text
//!   chunk_count  varint (>= 1; chunks[0] is the entry chunk)
//!   per chunk (repeated chunk_count times):
//!     name         varint len + UTF-8 bytes
//!     arity        u8
//!     nlocals      varint (u16 range)
//!     code_len     varint
//!     code         code_len instructions: u8 opcode tag + operands
//!     consts_len   varint
//!     consts       consts_len tagged values
//!     lines_len    varint (MUST equal code_len)
//!     lines        lines_len * varint source line numbers
//!   fn_count       varint
//!   entries        fn_count * (name: varint len + UTF-8 bytes, chunk_index: varint)
//! ```
//!
//! Opcode tags are explicitly assigned (they do not follow `bytecode::Op`
//! declaration order, so new ops append new tags). Variable-width operands
//! are unsigned LEB128 varints; fixed-width operands stay raw:
//! ```text
//!   0  Const(i)          tag 0  + varint (index into consts)
//!   1  Pop               tag 1
//!   2  True              tag 2
//!   3  False             tag 3
//!   4  Nil               tag 4
//!   5  GetGlobal(i)      tag 5  + varint (string const index)
//!   6  SetGlobal(i)      tag 6  + varint (string const index)
//!   7  GetLocal(s)       tag 7  + varint (slot < nlocals)
//!   8  SetLocal(s)       tag 8  + varint (slot < nlocals)
//!   9  Add    10 Sub   11 Mul   12 Div   13 Mod   14 Neg   15 Not
//!   16 Eq     17 Ne    18 Lt    19 Le    20 Gt    21 Ge      (no operands)
//!   22 Jump(t)           tag 22 + varint (target <= code_len)
//!   23 JumpIfFalse(t)    tag 23 + varint (target <= code_len)
//!   24 JumpIfTrue(t)     tag 24 + varint (target <= code_len)
//!   25 Call(argc)        tag 25 + u8
//!   26 Return            tag 26
//!   27 MakeArray(n)      tag 27 + varint (u16 range)
//!   28 MakeRange         tag 28
//!   29 GetIndex          tag 29
//!   30 SetIndex          tag 30
//!   31 IterLen           tag 31
//!   32 IterGet           tag 32
//!   33 Dup               tag 33
//!   34 MakeClosure(rel)  tag 34 + varint (chunk index) + u8 (captures)
//!   35 Try(t)            tag 35 + varint (target <= code_len)
//!   36 EndTry            tag 36
//!   37 Throw             tag 37
//!   38 BitAnd  39 BitOr  40 BitXor  41 Shl  42 Shr  43 BitNot  (no operands)
//!   44 UnpackArray(n)    tag 44 + varint (u16 range)
//!   45 UnpackMap(k)      tag 45 + varint (array-of-strings const index)
//! ```
//! Jump targets may equal `code_len` (implicit `return nil`).
//!
//! Value tags (constant pool entries):
//! ```text
//!   0  nil
//!   1  bool      + u8 (0 = false, 1 = true)
//!   2  int       + i64 LE
//!   3  float     + u64 LE IEEE-754 bits (NaN payloads / -0.0 preserved)
//!   4  string    + varint len + UTF-8 bytes
//!   5  array     + varint count + count tagged values (nesting depth <= 64)
//!   6  range     + i64 LE start + i64 LE end
//!   7  function  + varint chunk index (< chunk_count)
//!   8  builtin   + u8 id
//! ```
//!
//! # Safety
//! `decode` never panics on untrusted input. Header order is: size cap →
//! magic → version (version 1 gets the dedicated "rebuild with nova build"
//! message) → CRC-32 check → payload parsing. Every varint is length- and
//! overflow-checked, every read is bounds-checked before it happens, every
//! count is capped both by a hard limit and by the remaining input bytes (so
//! a corrupt count can never trigger a huge allocation), and every
//! tag/index/local-slot/jump-target/UTF-8 sequence is validated. All failures
//! are `Err("corrupt bytecode: ...")` naming the chunk / instruction /
//! constant where the problem was found.
//!
//! `encode` is the trusted side: it refuses (panics with a clear message) only
//! if handed a program that violates the same limits, which the compiler never
//! produces.

use crate::bytecode::{Chunk, Op, Program};
use crate::value::Value;
use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

const MAGIC: &[u8; 4] = b"NOVB";
const VERSION: u16 = 2;

/// Hard cap on the whole input (and encoded output) in bytes.
const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Hard cap on instructions per chunk.
const MAX_CODE_LEN: usize = 10_000_000;
/// Hard cap on constant pool entries per chunk.
const MAX_CONSTS: usize = 1_000_000;
/// Hard cap on any single string (chunk/function names, string constants), in bytes.
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;
/// Hard cap on array elements per array constant.
const MAX_ARRAY_ELEMS: usize = 1_000_000;
/// Hard cap on array constant nesting depth.
const MAX_ARRAY_DEPTH: usize = 64;

// Opcode tags (enum order of bytecode::Op).
const OP_CONST: u8 = 0;
const OP_POP: u8 = 1;
const OP_TRUE: u8 = 2;
const OP_FALSE: u8 = 3;
const OP_NIL: u8 = 4;
const OP_GET_GLOBAL: u8 = 5;
const OP_SET_GLOBAL: u8 = 6;
const OP_GET_LOCAL: u8 = 7;
const OP_SET_LOCAL: u8 = 8;
const OP_ADD: u8 = 9;
const OP_SUB: u8 = 10;
const OP_MUL: u8 = 11;
const OP_DIV: u8 = 12;
const OP_MOD: u8 = 13;
const OP_NEG: u8 = 14;
const OP_NOT: u8 = 15;
const OP_EQ: u8 = 16;
const OP_NE: u8 = 17;
const OP_LT: u8 = 18;
const OP_LE: u8 = 19;
const OP_GT: u8 = 20;
const OP_GE: u8 = 21;
const OP_JUMP: u8 = 22;
const OP_JUMP_IF_FALSE: u8 = 23;
const OP_JUMP_IF_TRUE: u8 = 24;
const OP_CALL: u8 = 25;
const OP_RETURN: u8 = 26;
const OP_MAKE_ARRAY: u8 = 27;
const OP_MAKE_RANGE: u8 = 28;
const OP_GET_INDEX: u8 = 29;
const OP_SET_INDEX: u8 = 30;
const OP_ITER_LEN: u8 = 31;
const OP_ITER_GET: u8 = 32;
const OP_DUP: u8 = 33;
const OP_MAKE_CLOSURE: u8 = 34;
const OP_TRY: u8 = 35;
const OP_END_TRY: u8 = 36;
const OP_THROW: u8 = 37;
const OP_BIT_AND: u8 = 38;
const OP_BIT_OR: u8 = 39;
const OP_BIT_XOR: u8 = 40;
const OP_SHL: u8 = 41;
const OP_SHR: u8 = 42;
const OP_BIT_NOT: u8 = 43;
const OP_UNPACK_ARRAY: u8 = 44;
const OP_UNPACK_MAP: u8 = 45;

// Value tags.
const VAL_NIL: u8 = 0;
const VAL_BOOL: u8 = 1;
const VAL_INT: u8 = 2;
const VAL_FLOAT: u8 = 3;
const VAL_STR: u8 = 4;
const VAL_ARRAY: u8 = 5;
const VAL_RANGE: u8 = 6;
const VAL_FUNCTION: u8 = 7;
const VAL_BUILTIN: u8 = 8;

fn corrupt(msg: impl AsRef<str>) -> String {
    format!("corrupt bytecode: {}", msg.as_ref())
}

/// CRC-32 (IEEE 802.3, reflected polynomial 0xEDB88320). Check value:
/// `crc32(b"123456789") == 0xCBF43926`.
fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------

/// Serialize a compiled program to the `.novac` binary format (version 2).
///
/// Deterministic: the same program always produces identical bytes.
///
/// Panics only if handed a program that violates the format limits (e.g. a
/// chunk whose `lines` length differs from `code`, deeply nested/cyclic array
/// constants, or an out-of-range function table entry). Compiler output never
/// violates these.
pub fn encode(program: &Program) -> Vec<u8> {
    match try_encode(program) {
        Ok(bytes) => bytes,
        Err(e) => panic!("nova serialize: cannot encode program: {}", e),
    }
}

/// Encode `program` and write it to `path`.
pub fn encode_file(program: &Program, path: &str) -> Result<(), String> {
    let bytes = encode(program);
    fs::write(path, &bytes).map_err(|e| format!("cannot write '{}': {}", path, e))
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Append `v` as an unsigned LEB128 varint (u32).
fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_varint(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn try_encode(program: &Program) -> Result<Vec<u8>, String> {
    let nchunks = program.chunks.len();
    if nchunks == 0 {
        return Err("program has no chunks (chunks[0] must be the entry chunk)".into());
    }
    if nchunks > u32::MAX as usize {
        return Err(format!("chunk count {} exceeds u32 range", nchunks));
    }
    if program.functions.len() > u32::MAX as usize {
        return Err(format!(
            "function count {} exceeds u32 range",
            program.functions.len()
        ));
    }

    let mut payload: Vec<u8> = Vec::new();
    put_varint(&mut payload, nchunks as u32);

    for (ci, ch) in program.chunks.iter().enumerate() {
        encode_chunk(&mut payload, ci, ch)?;
        if payload.len() > MAX_INPUT_BYTES {
            return Err(format!(
                "encoded size exceeds {} byte limit (at chunk {})",
                MAX_INPUT_BYTES, ci
            ));
        }
    }

    put_varint(&mut payload, program.functions.len() as u32);
    for (fi, (name, idx)) in program.functions.iter().enumerate() {
        if name.len() > MAX_STRING_BYTES {
            return Err(format!(
                "function {} name is {} bytes, exceeds {} byte limit",
                fi,
                name.len(),
                MAX_STRING_BYTES
            ));
        }
        if *idx >= nchunks {
            return Err(format!(
                "function {} '{}': chunk index {} out of range (chunk count {})",
                fi, name, idx, nchunks
            ));
        }
        put_str(&mut payload, name);
        put_varint(&mut payload, *idx as u32);
    }

    if payload.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "encoded size {} exceeds {} byte limit",
            payload.len(),
            MAX_INPUT_BYTES
        ));
    }

    let mut out: Vec<u8> = Vec::with_capacity(10 + payload.len());
    out.extend_from_slice(MAGIC);
    put_u16(&mut out, VERSION);
    put_u32(&mut out, crc32(&payload));
    out.extend_from_slice(&payload);
    Ok(out)
}

fn encode_chunk(out: &mut Vec<u8>, ci: usize, ch: &Chunk) -> Result<(), String> {
    if ch.name.len() > MAX_STRING_BYTES {
        return Err(format!(
            "chunk {} name is {} bytes, exceeds {} byte limit",
            ci,
            ch.name.len(),
            MAX_STRING_BYTES
        ));
    }
    if ch.name.len() > u32::MAX as usize {
        return Err(format!("chunk {} name length exceeds u32 range", ci));
    }
    if ch.code.len() > MAX_CODE_LEN {
        return Err(format!(
            "chunk {} '{}': code length {} exceeds limit {}",
            ci,
            ch.name,
            ch.code.len(),
            MAX_CODE_LEN
        ));
    }
    if ch.consts.len() > MAX_CONSTS {
        return Err(format!(
            "chunk {} '{}': const count {} exceeds limit {}",
            ci,
            ch.name,
            ch.consts.len(),
            MAX_CONSTS
        ));
    }
    if ch.lines.len() != ch.code.len() {
        return Err(format!(
            "chunk {} '{}': line table has {} entries but code has {} instruction(s)",
            ci,
            ch.name,
            ch.lines.len(),
            ch.code.len()
        ));
    }

    put_str(out, &ch.name);
    out.push(ch.arity);
    put_varint(out, ch.nlocals as u32);
    put_varint(out, ch.code.len() as u32);
    for op in &ch.code {
        encode_op(out, *op);
    }
    put_varint(out, ch.consts.len() as u32);
    for (ki, v) in ch.consts.iter().enumerate() {
        encode_value(out, v, 0)
            .map_err(|e| format!("chunk {} '{}' const {}: {}", ci, ch.name, ki, e))?;
    }
    put_varint(out, ch.lines.len() as u32);
    for l in &ch.lines {
        put_varint(out, *l);
    }
    Ok(())
}

fn encode_op(out: &mut Vec<u8>, op: Op) {
    // Exhaustive match: adding an `Op` variant breaks this at compile time.
    match op {
        Op::Const(i) => {
            out.push(OP_CONST);
            put_varint(out, i);
        }
        Op::Pop => out.push(OP_POP),
        Op::True => out.push(OP_TRUE),
        Op::False => out.push(OP_FALSE),
        Op::Nil => out.push(OP_NIL),
        Op::GetGlobal(i) => {
            out.push(OP_GET_GLOBAL);
            put_varint(out, i);
        }
        Op::SetGlobal(i) => {
            out.push(OP_SET_GLOBAL);
            put_varint(out, i);
        }
        Op::GetLocal(s) => {
            out.push(OP_GET_LOCAL);
            put_varint(out, s as u32);
        }
        Op::SetLocal(s) => {
            out.push(OP_SET_LOCAL);
            put_varint(out, s as u32);
        }
        Op::Add => out.push(OP_ADD),
        Op::Sub => out.push(OP_SUB),
        Op::Mul => out.push(OP_MUL),
        Op::Div => out.push(OP_DIV),
        Op::Mod => out.push(OP_MOD),
        Op::Neg => out.push(OP_NEG),
        Op::Not => out.push(OP_NOT),
        Op::Eq => out.push(OP_EQ),
        Op::Ne => out.push(OP_NE),
        Op::Lt => out.push(OP_LT),
        Op::Le => out.push(OP_LE),
        Op::Gt => out.push(OP_GT),
        Op::Ge => out.push(OP_GE),
        Op::Jump(t) => {
            out.push(OP_JUMP);
            put_varint(out, t);
        }
        Op::JumpIfFalse(t) => {
            out.push(OP_JUMP_IF_FALSE);
            put_varint(out, t);
        }
        Op::JumpIfTrue(t) => {
            out.push(OP_JUMP_IF_TRUE);
            put_varint(out, t);
        }
        Op::Call(argc) => {
            out.push(OP_CALL);
            out.push(argc);
        }
        Op::Return => out.push(OP_RETURN),
        Op::MakeArray(n) => {
            out.push(OP_MAKE_ARRAY);
            put_varint(out, n as u32);
        }
        Op::MakeRange => out.push(OP_MAKE_RANGE),
        Op::GetIndex => out.push(OP_GET_INDEX),
        Op::SetIndex => out.push(OP_SET_INDEX),
        Op::IterLen => out.push(OP_ITER_LEN),
        Op::IterGet => out.push(OP_ITER_GET),
        Op::Dup => out.push(OP_DUP),
        Op::MakeClosure(rel, ncap) => {
            out.push(OP_MAKE_CLOSURE);
            put_varint(out, rel);
            out.push(ncap);
        }
        Op::Try(t) => {
            out.push(OP_TRY);
            put_varint(out, t);
        }
        Op::EndTry => out.push(OP_END_TRY),
        Op::Throw => out.push(OP_THROW),
        Op::BitAnd => out.push(OP_BIT_AND),
        Op::BitOr => out.push(OP_BIT_OR),
        Op::BitXor => out.push(OP_BIT_XOR),
        Op::Shl => out.push(OP_SHL),
        Op::Shr => out.push(OP_SHR),
        Op::BitNot => out.push(OP_BIT_NOT),
        Op::UnpackArray(n) => {
            out.push(OP_UNPACK_ARRAY);
            put_varint(out, n as u32);
        }
        Op::UnpackMap(k) => {
            out.push(OP_UNPACK_MAP);
            put_varint(out, k);
        }
    }
}

fn encode_value(out: &mut Vec<u8>, v: &Value, depth: usize) -> Result<(), String> {
    // Representation-independent: dispatch on `type_name()` and read through
    // the accessor API only — never match on `Value` variants.
    match v.type_name() {
        "nil" => out.push(VAL_NIL),
        "bool" => {
            let b = v
                .as_bool()
                .ok_or_else(|| "bool value has no bool payload".to_string())?;
            out.push(VAL_BOOL);
            out.push(if b { 1 } else { 0 });
        }
        "int" => {
            let n = v
                .as_int()
                .ok_or_else(|| "int value has no int payload".to_string())?;
            out.push(VAL_INT);
            out.extend_from_slice(&n.to_le_bytes());
        }
        "float" => {
            let f = v
                .as_float()
                .ok_or_else(|| "float value has no float payload".to_string())?;
            out.push(VAL_FLOAT);
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        "string" => {
            let s = v
                .as_str()
                .ok_or_else(|| "string value has no string payload".to_string())?;
            if s.len() > MAX_STRING_BYTES {
                return Err(format!(
                    "string constant is {} bytes, exceeds {} byte limit",
                    s.len(),
                    MAX_STRING_BYTES
                ));
            }
            out.push(VAL_STR);
            put_varint(out, s.len() as u32);
            out.extend_from_slice(s.as_bytes());
        }
        "array" => {
            if depth >= MAX_ARRAY_DEPTH {
                return Err(format!(
                    "array nesting exceeds maximum depth {}",
                    MAX_ARRAY_DEPTH
                ));
            }
            let arr = v
                .as_array()
                .ok_or_else(|| "array value has no array payload".to_string())?;
            let elems = match arr.try_borrow() {
                Ok(b) => b.clone(),
                Err(_) => return Err("array constant is mutably borrowed".into()),
            };
            if elems.len() > MAX_ARRAY_ELEMS {
                return Err(format!(
                    "array constant has {} elements, exceeds limit {}",
                    elems.len(),
                    MAX_ARRAY_ELEMS
                ));
            }
            out.push(VAL_ARRAY);
            put_varint(out, elems.len() as u32);
            for e in &elems {
                encode_value(out, e, depth + 1)?;
            }
        }
        "range" => {
            let (a, b) = v
                .as_range()
                .ok_or_else(|| "range value has no range payload".to_string())?;
            out.push(VAL_RANGE);
            out.extend_from_slice(&a.to_le_bytes());
            out.extend_from_slice(&b.to_le_bytes());
        }
        "function" => {
            let idx = v
                .as_function()
                .ok_or_else(|| "function value has no function payload".to_string())?;
            if idx > u32::MAX as usize {
                return Err(format!("function index {} exceeds u32 range", idx));
            }
            out.push(VAL_FUNCTION);
            put_varint(out, idx as u32);
        }
        "builtin" => {
            let id = v
                .as_builtin()
                .ok_or_else(|| "builtin value has no builtin payload".to_string())?;
            out.push(VAL_BUILTIN);
            out.push(id);
        }
        other => return Err(format!("unsupported value type '{}'", other)),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------

/// Bounds-checked cursor over the encoded bytes. Every read fails with a
/// descriptive `corrupt bytecode: ...` error instead of panicking.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    fn take(&mut self, n: usize, what: &str) -> Result<&'a [u8], String> {
        let start = self.pos;
        let avail = self.data.len() - start;
        if n > avail {
            return Err(corrupt(format!(
                "truncated while reading {} at offset {} (needed {} byte(s), {} available)",
                what, start, n, avail
            )));
        }
        self.pos = start + n;
        Ok(&self.data[start..start + n])
    }

    fn u8(&mut self, what: &str) -> Result<u8, String> {
        Ok(self.take(1, what)?[0])
    }

    fn u16(&mut self, what: &str) -> Result<u16, String> {
        let b = self.take(2, what)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self, what: &str) -> Result<u32, String> {
        let b = self.take(4, what)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self, what: &str) -> Result<u64, String> {
        let b = self.take(8, what)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }

    fn i64(&mut self, what: &str) -> Result<i64, String> {
        let b = self.take(8, what)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(i64::from_le_bytes(a))
    }

    /// Unsigned LEB128 varint, capped at 32 bits and 5 bytes.
    fn varint(&mut self, what: &str) -> Result<u32, String> {
        let start = self.pos;
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            if self.pos >= self.data.len() {
                return Err(corrupt(format!(
                    "truncated while reading {} at offset {} (varint)",
                    what, start
                )));
            }
            let b = self.data[self.pos];
            self.pos += 1;
            result |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift >= 35 {
                return Err(corrupt(format!(
                    "{} at offset {}: varint is longer than 5 bytes",
                    what, start
                )));
            }
        }
        if result > u32::MAX as u64 {
            return Err(corrupt(format!(
                "{} at offset {}: varint {} overflows u32",
                what, start, result
            )));
        }
        Ok(result as u32)
    }

    fn varint_u16(&mut self, what: &str) -> Result<u16, String> {
        let start = self.pos;
        let v = self.varint(what)?;
        if v > u16::MAX as u32 {
            return Err(corrupt(format!(
                "{} at offset {}: value {} exceeds u16 range",
                what, start, v
            )));
        }
        Ok(v as u16)
    }

    /// Length-prefixed UTF-8 string (varint len + bytes), capped at 16 MB.
    fn string(&mut self, what: &str) -> Result<String, String> {
        let len_off = self.pos;
        let len = self.varint(&format!("{} length", what))? as usize;
        if len > MAX_STRING_BYTES {
            return Err(corrupt(format!(
                "{} at offset {}: length {} exceeds {} byte limit",
                what, len_off, len, MAX_STRING_BYTES
            )));
        }
        let data_off = self.pos;
        let bytes = self.take(len, what)?;
        match std::str::from_utf8(bytes) {
            Ok(s) => Ok(s.to_string()),
            Err(e) => Err(corrupt(format!(
                "{} at offset {}: invalid UTF-8: {}",
                what, data_off, e
            ))),
        }
    }
}

/// Decode a `.novac` byte buffer into a `Program`.
///
/// Never panics on untrusted input; every malformed input yields
/// `Err("corrupt bytecode: ...")`.
pub fn decode(bytes: &[u8]) -> Result<Program, String> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(corrupt(format!(
            "input is {} byte(s), exceeds {} byte (64 MB) limit",
            bytes.len(),
            MAX_INPUT_BYTES
        )));
    }
    let mut r = Reader::new(bytes);

    let magic = r.take(4, "magic")?;
    if magic != MAGIC {
        return Err(corrupt(format!(
            "bad magic {:02x} {:02x} {:02x} {:02x} (expected \"NOVB\")",
            magic[0], magic[1], magic[2], magic[3]
        )));
    }
    let version = r.u16("format version")?;
    if version == 1 {
        return Err(corrupt(
            "unsupported version 1 (rebuild with nova build)",
        ));
    }
    if version != VERSION {
        return Err(corrupt(format!(
            "unsupported version {} (expected {})",
            version, VERSION
        )));
    }
    let stored_crc = r.u32("payload checksum")?;
    let payload = &bytes[r.pos..];
    let computed = crc32(payload);
    if computed != stored_crc {
        return Err(corrupt("checksum mismatch"));
    }

    let mut r = Reader::new(payload);

    let chunk_count = r.varint("chunk count")? as usize;
    if chunk_count == 0 {
        return Err(corrupt(
            "chunk count is 0 (chunks[0] must be the entry chunk)",
        ));
    }
    // Each chunk needs at least 6 bytes (name len, arity, nlocals, code_len,
    // consts_len, lines_len — all one-byte varints at minimum).
    if chunk_count > r.remaining() / 6 {
        return Err(corrupt(format!(
            "chunk count {} exceeds remaining input ({} byte(s))",
            chunk_count,
            r.remaining()
        )));
    }
    let mut chunks: Vec<Chunk> = Vec::new();
    for ci in 0..chunk_count {
        chunks.push(decode_chunk(&mut r, ci, chunk_count)?);
    }

    let fn_count = r.varint("function count")? as usize;
    // Each function entry is at least 2 bytes (varint empty-name length + varint index).
    if fn_count > r.remaining() / 2 {
        return Err(corrupt(format!(
            "function count {} exceeds remaining input ({} byte(s))",
            fn_count,
            r.remaining()
        )));
    }
    let mut functions: Vec<(String, usize)> = Vec::new();
    for fi in 0..fn_count {
        let name = r.string(&format!("function {} name", fi))?;
        let idx = r.varint(&format!("function {} '{}' chunk index", fi, name))? as usize;
        if idx >= chunks.len() {
            return Err(corrupt(format!(
                "function {} '{}': chunk index {} out of range (chunk count {})",
                fi,
                name,
                idx,
                chunks.len()
            )));
        }
        functions.push((name, idx));
    }

    if r.remaining() != 0 {
        return Err(corrupt(format!(
            "{} trailing byte(s) after program data (at offset {})",
            r.remaining(),
            r.pos
        )));
    }

    Ok(Program { chunks, functions })
}

/// Read, decode and validate a `.novac` file from disk.
pub fn decode_file(path: &str) -> Result<Program, String> {
    let meta = fs::metadata(path).map_err(|e| format!("cannot read '{}': {}", path, e))?;
    if meta.len() > MAX_INPUT_BYTES as u64 {
        return Err(format!(
            "{} (in '{}')",
            corrupt(format!(
                "input is {} byte(s), exceeds {} byte (64 MB) limit",
                meta.len(),
                MAX_INPUT_BYTES
            )),
            path
        ));
    }
    let bytes = fs::read(path).map_err(|e| format!("cannot read '{}': {}", path, e))?;
    decode(&bytes).map_err(|e| format!("{} (in '{}')", e, path))
}

fn decode_chunk(r: &mut Reader, ci: usize, nchunks: usize) -> Result<Chunk, String> {
    let name = r.string(&format!("chunk {} name", ci))?;
    let arity = r.u8(&format!("chunk {} '{}' arity", ci, name))?;
    let nlocals = r.varint_u16(&format!("chunk {} '{}' nlocals", ci, name))?;

    let code_len = r.varint(&format!("chunk {} '{}' code length", ci, name))? as usize;
    if code_len > MAX_CODE_LEN {
        return Err(corrupt(format!(
            "chunk {} '{}': code length {} exceeds limit {}",
            ci, name, code_len, MAX_CODE_LEN
        )));
    }
    // Every instruction is at least its 1-byte opcode tag.
    if code_len > r.remaining() {
        return Err(corrupt(format!(
            "chunk {} '{}': code length {} exceeds remaining input ({} byte(s))",
            ci,
            name,
            code_len,
            r.remaining()
        )));
    }
    let mut code: Vec<Op> = Vec::new();
    for ip in 0..code_len {
        let tag = r.u8(&format!("chunk {} '{}' opcode at instruction {}", ci, name, ip))?;
        code.push(decode_op(r, tag, ci, &name, ip)?);
    }

    let consts_len = r.varint(&format!("chunk {} '{}' const count", ci, name))? as usize;
    if consts_len > MAX_CONSTS {
        return Err(corrupt(format!(
            "chunk {} '{}': const count {} exceeds limit {}",
            ci, name, consts_len, MAX_CONSTS
        )));
    }
    // Every value is at least its 1-byte tag.
    if consts_len > r.remaining() {
        return Err(corrupt(format!(
            "chunk {} '{}': const count {} exceeds remaining input ({} byte(s))",
            ci,
            name,
            consts_len,
            r.remaining()
        )));
    }
    let mut consts: Vec<Value> = Vec::new();
    for ki in 0..consts_len {
        consts.push(decode_value(r, 0, nchunks, ci, ki)?);
    }

    let lines_len = r.varint(&format!("chunk {} '{}' line table length", ci, name))? as usize;
    if lines_len != code_len {
        return Err(corrupt(format!(
            "chunk {} '{}': line table has {} entries but code has {} instruction(s)",
            ci, name, lines_len, code_len
        )));
    }
    // Every line number is at least its 1-byte varint.
    if lines_len > r.remaining() {
        return Err(corrupt(format!(
            "truncated while reading chunk {} '{}' line table: needed at least {} byte(s), {} available",
            ci,
            name,
            lines_len,
            r.remaining()
        )));
    }
    let mut lines: Vec<u32> = Vec::new();
    for li in 0..lines_len {
        lines.push(r.varint(&format!("chunk {} '{}' line entry {}", ci, name, li))?);
    }

    let chunk = Chunk {
        name,
        arity,
        nlocals,
        code,
        consts,
        lines,
    };
    validate_chunk(ci, &chunk)?;
    Ok(chunk)
}

fn decode_op(r: &mut Reader, tag: u8, ci: usize, chunk: &str, ip: usize) -> Result<Op, String> {
    let operand = format!("chunk {} '{}' instruction {} operand", ci, chunk, ip);
    Ok(match tag {
        OP_CONST => Op::Const(r.varint(&operand)?),
        OP_POP => Op::Pop,
        OP_TRUE => Op::True,
        OP_FALSE => Op::False,
        OP_NIL => Op::Nil,
        OP_GET_GLOBAL => Op::GetGlobal(r.varint(&operand)?),
        OP_SET_GLOBAL => Op::SetGlobal(r.varint(&operand)?),
        OP_GET_LOCAL => Op::GetLocal(r.varint_u16(&operand)?),
        OP_SET_LOCAL => Op::SetLocal(r.varint_u16(&operand)?),
        OP_ADD => Op::Add,
        OP_SUB => Op::Sub,
        OP_MUL => Op::Mul,
        OP_DIV => Op::Div,
        OP_MOD => Op::Mod,
        OP_NEG => Op::Neg,
        OP_NOT => Op::Not,
        OP_EQ => Op::Eq,
        OP_NE => Op::Ne,
        OP_LT => Op::Lt,
        OP_LE => Op::Le,
        OP_GT => Op::Gt,
        OP_GE => Op::Ge,
        OP_JUMP => Op::Jump(r.varint(&operand)?),
        OP_JUMP_IF_FALSE => Op::JumpIfFalse(r.varint(&operand)?),
        OP_JUMP_IF_TRUE => Op::JumpIfTrue(r.varint(&operand)?),
        OP_CALL => Op::Call(r.u8(&operand)?),
        OP_RETURN => Op::Return,
        OP_MAKE_ARRAY => Op::MakeArray(r.varint_u16(&operand)?),
        OP_MAKE_RANGE => Op::MakeRange,
        OP_GET_INDEX => Op::GetIndex,
        OP_SET_INDEX => Op::SetIndex,
        OP_ITER_LEN => Op::IterLen,
        OP_ITER_GET => Op::IterGet,
        OP_DUP => Op::Dup,
        OP_MAKE_CLOSURE => Op::MakeClosure(r.varint(&operand)?, r.u8(&operand)?),
        OP_TRY => Op::Try(r.varint(&operand)?),
        OP_END_TRY => Op::EndTry,
        OP_THROW => Op::Throw,
        OP_BIT_AND => Op::BitAnd,
        OP_BIT_OR => Op::BitOr,
        OP_BIT_XOR => Op::BitXor,
        OP_SHL => Op::Shl,
        OP_SHR => Op::Shr,
        OP_BIT_NOT => Op::BitNot,
        OP_UNPACK_ARRAY => Op::UnpackArray(r.varint_u16(&operand)?),
        OP_UNPACK_MAP => Op::UnpackMap(r.varint(&operand)?),
        other => {
            return Err(corrupt(format!(
                "chunk {} '{}' instruction {} at offset {}: unknown opcode tag {}",
                ci,
                chunk,
                ip,
                r.pos - 1,
                other
            )))
        }
    })
}

fn decode_value(
    r: &mut Reader,
    depth: usize,
    nchunks: usize,
    ci: usize,
    ki: usize,
) -> Result<Value, String> {
    let off = r.pos;
    let tag = r.u8(&format!("chunk {} const {} tag", ci, ki))?;
    match tag {
        VAL_NIL => Ok(Value::Nil),
        VAL_BOOL => {
            let b = r.u8(&format!("chunk {} const {} bool payload", ci, ki))?;
            match b {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                _ => Err(corrupt(format!(
                    "chunk {} const {} at offset {}: invalid bool payload {} (expected 0 or 1)",
                    ci, ki, off, b
                ))),
            }
        }
        VAL_INT => {
            let n = r.i64(&format!("chunk {} const {} int payload", ci, ki))?;
            Ok(Value::Int(n))
        }
        VAL_FLOAT => {
            let bits = r.u64(&format!("chunk {} const {} float payload", ci, ki))?;
            Ok(Value::Float(f64::from_bits(bits)))
        }
        VAL_STR => {
            let s = r.string(&format!("chunk {} const {} string", ci, ki))?;
            Ok(Value::Str(Rc::new(s)))
        }
        VAL_ARRAY => {
            if depth >= MAX_ARRAY_DEPTH {
                return Err(corrupt(format!(
                    "chunk {} const {} at offset {}: array nesting exceeds maximum depth {}",
                    ci, ki, off, MAX_ARRAY_DEPTH
                )));
            }
            let count = r.varint(&format!("chunk {} const {} array length", ci, ki))? as usize;
            if count > MAX_ARRAY_ELEMS {
                return Err(corrupt(format!(
                    "chunk {} const {}: array length {} exceeds limit {}",
                    ci, ki, count, MAX_ARRAY_ELEMS
                )));
            }
            // Every element is at least its 1-byte tag.
            if count > r.remaining() {
                return Err(corrupt(format!(
                    "chunk {} const {}: array length {} exceeds remaining input ({} byte(s))",
                    ci,
                    ki,
                    count,
                    r.remaining()
                )));
            }
            let mut items: Vec<Value> = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_value(r, depth + 1, nchunks, ci, ki)?);
            }
            Ok(Value::Array(Rc::new(RefCell::new(items))))
        }
        VAL_RANGE => {
            let a = r.i64(&format!("chunk {} const {} range start", ci, ki))?;
            let b = r.i64(&format!("chunk {} const {} range end", ci, ki))?;
            Ok(Value::Range(a, b))
        }
        VAL_FUNCTION => {
            let idx = r.varint(&format!("chunk {} const {} function index", ci, ki))? as usize;
            if idx >= nchunks {
                return Err(corrupt(format!(
                    "chunk {} const {}: function index {} out of range (chunk count {})",
                    ci, ki, idx, nchunks
                )));
            }
            Ok(Value::Function(idx))
        }
        VAL_BUILTIN => {
            let id = r.u8(&format!("chunk {} const {} builtin id", ci, ki))?;
            Ok(Value::Builtin(id))
        }
        other => Err(corrupt(format!(
            "chunk {} const {} at offset {}: unknown value tag {}",
            ci, ki, off, other
        ))),
    }
}

/// Semantic validation of a decoded chunk's instruction stream.
fn validate_chunk(ci: usize, ch: &Chunk) -> Result<(), String> {
    let nconsts = ch.consts.len();
    let nlocals = ch.nlocals as usize;
    let ncode = ch.code.len();
    for (ip, op) in ch.code.iter().enumerate() {
        match *op {
            Op::Const(i) => {
                if i as usize >= nconsts {
                    return Err(corrupt(format!(
                        "chunk {} '{}' instruction {}: Const index {} out of range (const pool has {} entries)",
                        ci, ch.name, ip, i, nconsts
                    )));
                }
            }
            Op::GetGlobal(i) | Op::SetGlobal(i) => {
                let which = match *op {
                    Op::GetGlobal(_) => "GetGlobal",
                    _ => "SetGlobal",
                };
                if i as usize >= nconsts {
                    return Err(corrupt(format!(
                        "chunk {} '{}' instruction {}: {} index {} out of range (const pool has {} entries)",
                        ci, ch.name, ip, which, i, nconsts
                    )));
                }
                if ch.consts[i as usize].as_str().is_none() {
                    return Err(corrupt(format!(
                        "chunk {} '{}' instruction {}: {} index {} refers to a {} constant, expected string",
                        ci,
                        ch.name,
                        ip,
                        which,
                        i,
                        ch.consts[i as usize].type_name()
                    )));
                }
            }
            Op::GetLocal(s) | Op::SetLocal(s) => {
                if s as usize >= nlocals {
                    return Err(corrupt(format!(
                        "chunk {} '{}' instruction {}: local slot {} out of range (nlocals = {})",
                        ci, ch.name, ip, s, nlocals
                    )));
                }
            }
            Op::UnpackMap(k) => {
                if k as usize >= nconsts {
                    return Err(corrupt(format!(
                        "chunk {} '{}' instruction {}: UnpackMap index {} out of range (const pool has {} entries)",
                        ci, ch.name, ip, k, nconsts
                    )));
                }
                if ch.consts[k as usize].as_array_cell().is_none() {
                    return Err(corrupt(format!(
                        "chunk {} '{}' instruction {}: UnpackMap index {} refers to a {} constant, expected array",
                        ci,
                        ch.name,
                        ip,
                        k,
                        ch.consts[k as usize].type_name()
                    )));
                }
            }
            Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::Try(t) => {
                // `t == ncode` is legal for jumps: it means "fall off the end"
                // (implicit return nil). A Try target names a catch block, so
                // it is held to the same bound.
                if t as usize > ncode {
                    return Err(corrupt(format!(
                        "chunk {} '{}' instruction {}: jump target {} out of range (code length {})",
                        ci, ch.name, ip, t, ncode
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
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
    use crate::vm::VM;

    fn compile_src(src: &str) -> Program {
        let tokens = lexer::lex(src).expect("lex failed");
        let stmts = parser::parse_program(tokens).expect("parse failed");
        compiler::compile(&stmts).expect("compile failed")
    }

    /// Like [`compile_src`], but resolves `import` statements relative to `base`.
    fn compile_src_at(src: &str, base: &std::path::Path) -> Program {
        let tokens = lexer::lex(src).expect("lex failed");
        let stmts = parser::parse_program(tokens).expect("parse failed");
        let stmts = crate::modules::expand(stmts, base).expect("import expansion failed");
        compiler::compile(&stmts).expect("compile failed")
    }

    fn roundtrip(program: &Program) -> Program {
        let bytes = encode(program);
        assert_eq!(bytes, encode(program), "encode must be deterministic");
        let decoded = decode(&bytes).expect("decode failed");
        let re = encode(&decoded);
        assert_eq!(bytes, re, "encode(decode(bytes)) == bytes");
        assert_eq!(
            crate::bytecode::disassemble(program),
            crate::bytecode::disassemble(&decoded),
            "disassembly must match after roundtrip"
        );
        decoded
    }

    fn assert_value_same(a: &Value, b: &Value) {
        assert_eq!(a.type_name(), b.type_name());
        match a.type_name() {
            "nil" => {}
            "bool" => assert_eq!(a.as_bool(), b.as_bool()),
            "int" => assert_eq!(a.as_int(), b.as_int()),
            "float" => assert_eq!(
                a.as_float().unwrap().to_bits(),
                b.as_float().unwrap().to_bits()
            ),
            "string" => assert_eq!(a.as_str(), b.as_str()),
            "array" => {
                let x = a.as_array().unwrap();
                let y = b.as_array().unwrap();
                let (x, y) = (x.borrow(), y.borrow());
                assert_eq!(x.len(), y.len());
                for (m, n) in x.iter().zip(y.iter()) {
                    assert_value_same(m, n);
                }
            }
            "range" => assert_eq!(a.as_range(), b.as_range()),
            "function" => assert_eq!(a.as_function(), b.as_function()),
            "builtin" => assert_eq!(a.as_builtin(), b.as_builtin()),
            other => panic!("unexpected value type {}", other),
        }
    }

    // --- test-side payload builder for corrupt-input cases ---

    /// Wraps a raw payload with the v2 header (magic + version 2 + CRC-32).
    fn wrap_payload(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(10 + payload.len());
        out.extend_from_slice(b"NOVB");
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&crc32(payload).to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn varint_bytes(v: u32) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, v);
        out
    }

    /// Raw payload builder (varints for all counts/lengths/operands).
    struct Raw(Vec<u8>);

    impl Raw {
        fn empty() -> Raw {
            Raw(Vec::new())
        }
        fn new() -> Raw {
            Raw::empty()
        }
        fn u8(&mut self, v: u8) -> &mut Raw {
            self.0.push(v);
            self
        }
        fn i64(&mut self, v: i64) -> &mut Raw {
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }
        fn varint(&mut self, v: u32) -> &mut Raw {
            put_varint(&mut self.0, v);
            self
        }
        fn raw(&mut self, b: &[u8]) -> &mut Raw {
            self.0.extend_from_slice(b);
            self
        }
        fn string(&mut self, s: &str) -> &mut Raw {
            put_varint(&mut self.0, s.len() as u32);
            self.0.extend_from_slice(s.as_bytes());
            self
        }
        /// Raw payload bytes only (no header).
        fn payload(&self) -> Vec<u8> {
            self.0.clone()
        }
        /// Full file bytes: header + CRC-32 + payload.
        fn done(&self) -> Vec<u8> {
            wrap_payload(&self.0)
        }
    }

    /// Payload of a one-chunk program from raw parts (chunk name, arity 0).
    /// Every argument is exactly what goes on the wire so tests can violate
    /// one rule at a time.
    #[allow(clippy::too_many_arguments)]
    fn raw_payload(
        name: &str,
        nlocals: u16,
        code: &[u8],
        code_len: u32,
        consts: &[u8],
        consts_len: u32,
        lines_len: u32,
        lines: &[u32],
        functions: &[(&str, u32)],
    ) -> Vec<u8> {
        let mut r = Raw::new();
        r.varint(1); // chunk count
        r.string(name);
        r.u8(0); // arity
        r.varint(nlocals as u32);
        r.varint(code_len);
        r.raw(code);
        r.varint(consts_len);
        r.raw(consts);
        r.varint(lines_len);
        for l in lines {
            r.varint(*l);
        }
        r.varint(functions.len() as u32);
        for (n, idx) in functions {
            r.string(n);
            r.varint(*idx);
        }
        r.payload()
    }

    /// Full file bytes for a raw one-chunk program.
    #[allow(clippy::too_many_arguments)]
    fn raw_program(
        name: &str,
        nlocals: u16,
        code: &[u8],
        code_len: u32,
        consts: &[u8],
        consts_len: u32,
        lines_len: u32,
        lines: &[u32],
        functions: &[(&str, u32)],
    ) -> Vec<u8> {
        wrap_payload(&raw_payload(
            name,
            nlocals,
            code,
            code_len,
            consts,
            consts_len,
            lines_len,
            lines,
            functions,
        ))
    }

    fn simple_payload() -> Vec<u8> {
        raw_payload("<main>", 0, &[], 0, &[], 0, 0, &[], &[])
    }

    fn simple_raw() -> Vec<u8> {
        wrap_payload(&simple_payload())
    }

    fn assert_corrupt(bytes: &[u8], needle: &str) {
        match decode(bytes) {
            Ok(_) => panic!("expected Err (needle {:?}), got Ok", needle),
            Err(e) => {
                assert!(
                    e.starts_with("corrupt bytecode:"),
                    "error missing prefix: {}",
                    e
                );
                assert!(
                    e.contains(needle),
                    "error {:?} does not contain {:?}",
                    e,
                    needle
                );
            }
        }
    }

    fn expect_err<T>(r: Result<T, String>) -> String {
        match r {
            Ok(_) => panic!("expected Err, got Ok"),
            Err(e) => e,
        }
    }

    fn consts_bytes(f: impl FnOnce(&mut Raw)) -> Vec<u8> {
        let mut r = Raw::empty();
        f(&mut r);
        r.payload()
    }

    /// Payload that ends immediately after the constant pool bytes, so a
    /// truncated constant payload cannot borrow bytes from later sections.
    fn raw_truncated_consts(consts: &[u8], consts_len: u32) -> Vec<u8> {
        let mut r = Raw::new();
        r.varint(1).string("<main>").u8(0).varint(0).varint(0); // chunk count, name, arity, nlocals, code_len
        r.varint(consts_len);
        r.raw(consts);
        r.done()
    }

    const FIB_SRC: &str = r#"
fn fib(n) {
    if n < 2 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
print(fib(10));
"#;

    const ARRAYS_SRC: &str = r#"
let a = [1, 2, 3];
push(a, 4);
print("array:", a, "len:", len(a));
a[0] = 10;
a[1] += 5;
print("mutated:", a);
print("last item (negative index):", a[-1]);
for x in a {
    print("item:", x);
}
let s = "hello";
for ch in s {
    print("char:", ch);
}
print("reversed-ish:", s[4] + s[3] + s[2] + s[1] + s[0]);
"#;

    const LOOP_SRC: &str = r#"
let total = 0;
for i in 0..10 {
    if i == 2 { continue; }
    if i == 5 { break; }
    total += i;
}
let flag = false;
flag = true && (total == 8 || false);
while flag {
    if flag { break; }
}
print(total, flag);
"#;

    // ---- format primitives -------------------------------------------------

    #[test]
    fn crc32_known_vectors() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b"hello world"), 0x0D4A_1185);
        // CRC is sensitive to a single bit flip.
        let a = crc32(b"nova bytecode");
        let mut v = b"nova bytecode".to_vec();
        v[3] ^= 0x01;
        assert_ne!(a, crc32(&v));
    }

    #[test]
    fn leb128_roundtrip_and_size() {
        for v in [
            0u32,
            1,
            127,
            128,
            129,
            300,
            16_383,
            16_384,
            2_097_151,
            2_097_152,
            u32::MAX,
        ] {
            let mut buf = Vec::new();
            put_varint(&mut buf, v);
            let mut r = Reader::new(&buf);
            assert_eq!(r.varint("test").unwrap(), v, "varint {}", v);
            assert_eq!(r.remaining(), 0);
        }
        // Small values are one byte; 128 takes two.
        let mut buf = Vec::new();
        put_varint(&mut buf, 127);
        assert_eq!(buf.len(), 1);
        buf.clear();
        put_varint(&mut buf, 128);
        assert_eq!(buf.len(), 2);
        assert_eq!(buf, vec![0x80, 0x01]);
        // u32::MAX is exactly 5 bytes.
        buf.clear();
        put_varint(&mut buf, u32::MAX);
        assert_eq!(buf.len(), 5);
    }

    #[test]
    fn varint_overflow_and_truncation_rejected() {
        // 5 continuation bytes -> longer than 5 bytes.
        let payload = vec![0x80, 0x80, 0x80, 0x80, 0x80, 0x80];
        assert_corrupt(&wrap_payload(&payload), "longer than 5 bytes");
        // 5th byte sets bits beyond 32.
        let payload = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x7F];
        assert_corrupt(&wrap_payload(&payload), "overflows u32");
        // Truncated varint at end of payload.
        let payload = vec![0x80];
        assert_corrupt(&wrap_payload(&payload), "truncated");
        // Chunk count varint that overflows.
        let payload = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x1F];
        assert_corrupt(&wrap_payload(&payload), "varint");
    }

    // ---- roundtrip ---------------------------------------------------------

    #[test]
    fn roundtrip_compiled_samples() {
        let fib = compile_src(FIB_SRC);
        let decoded = roundtrip(&fib);
        assert_eq!(decoded.chunks[0].name, "<main>");
        assert_eq!(decoded.functions.len(), 1);
        assert_eq!(decoded.functions[0].0, "fib");
        assert_eq!(decoded.chunks[decoded.functions[0].1].name, "fib");
        assert_eq!(decoded.chunks[decoded.functions[0].1].arity, 1);

        let arrays = compile_src(ARRAYS_SRC);
        roundtrip(&arrays);

        let loops = compile_src(LOOP_SRC);
        roundtrip(&loops);
    }

    #[test]
    fn roundtrip_self_test_example() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join("tests.nova");
        let src = fs::read_to_string(&path).expect("read examples/tests.nova");
        let program = compile_src(&src);
        let decoded = roundtrip(&program);
        let mut machine = VM::new();
        machine
            .run_program(&decoded)
            .expect("decoded self-test example must run cleanly");
    }

    #[test]
    fn decoded_programs_execute() {
        let fib = roundtrip(&compile_src(FIB_SRC));
        let mut machine = VM::new();
        machine.run_program(&fib).expect("decoded fib must run");

        let arrays = roundtrip(&compile_src(ARRAYS_SRC));
        let mut machine = VM::new();
        machine.run_program(&arrays).expect("decoded arrays must run");

        let loops = roundtrip(&compile_src(LOOP_SRC));
        let mut machine = VM::new();
        machine.run_program(&loops).expect("decoded loops must run");
    }

    #[test]
    fn try_catch_roundtrip_and_executes() {
        let src = r#"
let out = "";
try { throw "boom"; } catch e { out = e; }
"#;
        let decoded = roundtrip(&compile_src(src));
        let mut machine = VM::new();
        machine
            .run_program(&decoded)
            .expect("decoded try/catch must run");
        assert_eq!(machine.globals().get("out").unwrap().display(), "boom");
    }

    #[test]
    fn big_const_pool_roundtrip() {
        let mut src = String::from("let x = 0;\nlet s = \"\";\n");
        for i in 1..=5000u32 {
            src.push_str(&format!("x = {};\n", i.wrapping_mul(7919)));
        }
        for i in 0..300u32 {
            src.push_str(&format!("s = \"value_{:04}\";\n", i));
        }
        src.push_str("if x > 0 { s = \"end\"; }\n");
        let program = compile_src(&src);
        let nconsts = program.chunks[0].consts.len();
        assert!(nconsts > 5300, "expected a big const pool, got {}", nconsts);

        let decoded = roundtrip(&program);
        assert_eq!(decoded.chunks[0].consts.len(), nconsts);
        let mut machine = VM::new();
        machine
            .run_program(&decoded)
            .expect("decoded big-const program must run");
    }

    #[test]
    fn all_value_kinds_in_consts_roundtrip() {
        let consts = vec![
            Value::Nil,
            Value::Bool(true),
            Value::Bool(false),
            Value::Int(0),
            Value::Int(-1),
            Value::Int(i64::MIN),
            Value::Int(i64::MAX),
            Value::Float(0.0),
            Value::Float(-0.0),
            Value::Float(1.5),
            Value::Float(f64::INFINITY),
            Value::Float(f64::NEG_INFINITY),
            Value::Float(f64::from_bits(0x7ff8_0000_0000_1234)), // NaN with payload
            Value::Str(Rc::new(String::new())),
            Value::Str(Rc::new("hello".to_string())),
            Value::Str(Rc::new("héllo 世界 — nova".to_string())),
            Value::Range(0, 10),
            Value::Range(-5, -1),
            Value::Range(i64::MIN, i64::MAX),
            Value::Function(0),
            Value::Builtin(0),
            Value::Builtin(9),
            Value::Builtin(255),
            Value::Array(Rc::new(RefCell::new(vec![]))),
            Value::Array(Rc::new(RefCell::new(vec![
                Value::Int(42),
                Value::Str(Rc::new("nested".to_string())),
                Value::Array(Rc::new(RefCell::new(vec![
                    Value::Bool(true),
                    Value::Nil,
                    Value::Range(1, 2),
                ]))),
                Value::Float(2.25),
            ]))),
        ];
        let program = Program {
            chunks: vec![Chunk {
                name: "<main>".to_string(),
                arity: 0,
                nlocals: 0,
                code: Vec::new(),
                consts: consts.clone(),
                lines: Vec::new(),
            }],
            functions: vec![("f".to_string(), 0)],
        };

        let bytes = encode(&program);
        assert_eq!(&bytes[0..4], b"NOVB");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 2);
        let stored_crc = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
        assert_eq!(stored_crc, crc32(&bytes[10..]), "header CRC covers payload");
        let decoded = decode(&bytes).expect("decode all-kinds program");
        assert_eq!(decoded.chunks[0].consts.len(), consts.len());
        for (i, (orig, got)) in consts
            .iter()
            .zip(decoded.chunks[0].consts.iter())
            .enumerate()
        {
            assert_eq!(orig.type_name(), got.type_name(), "const {} type", i);
            assert_value_same(orig, got);
        }
        assert_eq!(encode(&decoded), bytes);
        assert_eq!(decoded.functions, vec![("f".to_string(), 0)]);
    }

    #[test]
    fn encode_covers_every_const_encoding() {
        let consts = vec![
            Value::Nil,
            Value::Bool(true),
            Value::Int(7),
            Value::Float(1.0),
            Value::Str(Rc::new("s".to_string())),
            Value::Array(Rc::new(RefCell::new(vec![Value::Nil]))),
            Value::Range(0, 1),
            Value::Function(0),
            Value::Builtin(1),
        ];
        let program = Program {
            chunks: vec![Chunk {
                name: "<main>".to_string(),
                arity: 0,
                nlocals: 0,
                code: Vec::new(),
                consts,
                lines: Vec::new(),
            }],
            functions: Vec::new(),
        };
        let bytes = encode(&program);
        let decoded = decode(&bytes).expect("decode");
        let c = &decoded.chunks[0].consts;
        assert_eq!(c.len(), 9);
        assert_eq!(c[0].type_name(), "nil");
        assert_eq!(c[1].as_bool(), Some(true));
        assert_eq!(c[2].as_int(), Some(7));
        assert_eq!(c[3].as_float(), Some(1.0));
        assert_eq!(c[4].as_str().map(|s| s.to_string()), Some("s".to_string()));
        assert_eq!(c[5].as_array().map(|a| a.borrow().len()), Some(1));
        assert_eq!(c[6].as_range(), Some((0, 1)));
        assert_eq!(c[7].as_function(), Some(0));
        assert_eq!(c[8].as_builtin(), Some(1));
    }

    #[test]
    fn jump_to_end_of_code_is_valid() {
        let mut code = vec![OP_JUMP];
        code.extend_from_slice(&varint_bytes(1));
        let raw = raw_program("<main>", 0, &code, 1, &[], 0, 1, &[1], &[]);
        let decoded = decode(&raw).expect("jump to code_len must be accepted");
        assert!(matches!(decoded.chunks[0].code[0], Op::Jump(1)));
    }

    #[test]
    fn hand_built_valid_program_decodes() {
        // code: GetLocal(0); GetGlobal(1); Const(0); Add; SetLocal(0); Return
        let mut code: Vec<u8> = Vec::new();
        code.extend_from_slice(&[OP_GET_LOCAL, 0]);
        code.extend_from_slice(&[OP_GET_GLOBAL, 1]);
        code.extend_from_slice(&[OP_CONST, 0]);
        code.push(OP_ADD);
        code.extend_from_slice(&[OP_SET_LOCAL, 0]);
        code.push(OP_RETURN);
        let n_ins = 6u32;
        let consts = consts_bytes(|r| {
            // const 0: int 5
            r.u8(VAL_INT).i64(5);
            // const 1: string "g"
            r.u8(VAL_STR).string("g");
        });
        let raw = raw_program(
            "<main>",
            1,
            &code,
            n_ins,
            &consts,
            2,
            n_ins,
            &[1, 2, 3, 4, 5, 6],
            &[("g", 0)],
        );
        let decoded = decode(&raw).expect("hand-built valid program");
        assert_eq!(decoded.chunks[0].code.len(), 6);
        assert_eq!(decoded.functions, vec![("g".to_string(), 0)]);
    }

    // ---- header / checksum / truncation ------------------------------------

    #[test]
    fn truncated_prefixes_all_rejected() {
        let program = compile_src(FIB_SRC);
        let bytes = encode(&program);
        assert!(bytes.len() > 30 && bytes.len() < 4096, "size {}", bytes.len());
        for cut in 0..bytes.len() {
            assert!(
                decode(&bytes[..cut]).is_err(),
                "prefix of length {} unexpectedly decoded",
                cut
            );
        }
    }

    #[test]
    fn corrupt_headers_rejected() {
        // Empty / short input.
        assert_corrupt(&[], "truncated");
        assert_corrupt(b"N", "truncated");
        assert_corrupt(b"NO", "truncated");
        assert_corrupt(b"NOV", "truncated");
        assert_corrupt(b"NOVB", "truncated");
        // Version bytes truncated.
        assert_corrupt(b"NOVB\x02", "truncated");
        // Bad magic (even with valid version + crc).
        let mut bad = simple_raw();
        bad[0] = b'X';
        assert_corrupt(&bad, "bad magic");
        assert_corrupt(b"NOVA\x02\x00\x00\x00\x00\x00", "bad magic");
        assert_corrupt(b"XXXX\x02\x00", "bad magic");

        // Old v1 files get the dedicated rebuild message (exact match).
        let v1 = b"NOVB\x01\x00rest-of-old-file";
        let err = expect_err(decode(v1));
        assert_eq!(
            err,
            "corrupt bytecode: unsupported version 1 (rebuild with nova build)",
            "v1 error text"
        );

        // Unknown versions.
        let mut v3 = simple_raw();
        v3[4] = 3;
        assert_corrupt(&v3, "unsupported version 3 (expected 2)");
        let mut v257 = simple_raw();
        v257[4] = 1;
        v257[5] = 1; // 257
        assert_corrupt(&v257, "unsupported version 257 (expected 2)");

        // Zero chunks (valid CRC over a payload starting with varint 0).
        let mut z = Raw::new();
        z.varint(0);
        assert_corrupt(&z.done(), "chunk count is 0");

        // Trailing garbage after a valid payload (CRC computed over the
        // payload INCLUDING the garbage, so the checksum passes and the
        // structural trailing check fires).
        let mut payload = simple_payload();
        payload.push(0);
        assert_corrupt(&wrap_payload(&payload), "trailing");

        // Input size cap (64 MB) checked before anything else.
        let big = vec![0u8; MAX_INPUT_BYTES + 1];
        assert_corrupt(&big, "exceeds");
    }

    #[test]
    fn checksum_mismatch_detected() {
        let program = compile_src(FIB_SRC);
        let bytes = encode(&program);
        // Flip one bit in the payload: exact error message.
        let mut bad = bytes.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x40;
        let err = expect_err(decode(&bad));
        assert_eq!(err, "corrupt bytecode: checksum mismatch");

        // Flip one bit in the stored CRC itself.
        let mut bad_crc = bytes.clone();
        bad_crc[6] ^= 0x01;
        assert_eq!(expect_err(decode(&bad_crc)), "corrupt bytecode: checksum mismatch");

        // Truncating payload bytes breaks the checksum too.
        let cut = bytes.len() - 1;
        assert_eq!(expect_err(decode(&bytes[..cut])), "corrupt bytecode: checksum mismatch");

        // Appending a byte after the payload breaks the checksum.
        let mut extra = bytes.clone();
        extra.push(0);
        assert_eq!(expect_err(decode(&extra)), "corrupt bytecode: checksum mismatch");
    }

    // ---- structural validation (payloads wrapped with a valid CRC) ---------

    #[test]
    fn corrupt_chunk_headers_rejected() {
        // Truncated chunk name (6 bytes remain so the chunk-count sanity check
        // passes, then the string length 10 overruns them).
        let mut r = Raw::new();
        r.varint(1).varint(10).raw(b"<main");
        assert_corrupt(&r.done(), "truncated");

        // Invalid UTF-8 in chunk name.
        let mut r = Raw::new();
        r.varint(1);
        r.varint(2).raw(&[0xff, 0xfe]);
        r.u8(0).varint(0).varint(0).varint(0).varint(0).varint(0);
        assert_corrupt(&r.done(), "invalid UTF-8");

        // Chunk name length above 16 MB (varint; no bytes follow).
        let mut r = Raw::new();
        r.varint(1).varint((MAX_STRING_BYTES + 1) as u32);
        assert_corrupt(&r.done(), "exceeds");

        // code_len over the 10M limit.
        let raw = raw_program("<main>", 0, &[], MAX_CODE_LEN as u32 + 1, &[], 0, 0, &[], &[]);
        assert_corrupt(&raw, "code length");

        // code_len claiming more bytes than remain.
        let raw = raw_program("<main>", 0, &[OP_NIL], 50, &[], 0, 0, &[], &[]);
        assert_corrupt(&raw, "exceeds remaining");

        // consts_len over the 1M limit.
        let raw = raw_program("<main>", 0, &[], 0, &[], MAX_CONSTS as u32 + 1, 0, &[], &[]);
        assert_corrupt(&raw, "const count");

        // consts_len claiming more entries than bytes remain.
        let raw = raw_program("<main>", 0, &[], 0, &[VAL_NIL], 20, 0, &[], &[]);
        assert_corrupt(&raw, "exceeds remaining");

        // lines_len != code_len.
        let raw = raw_program("<main>", 0, &[OP_NIL], 1, &[], 0, 0, &[], &[]);
        assert_corrupt(&raw, "line table");
        let raw = raw_program("<main>", 0, &[], 0, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "line table");

        // Line table truncated (length matches but bytes missing).
        let mut lt = Raw::new();
        lt.varint(1)
            .string("<main>")
            .u8(0)
            .varint(0)
            .varint(1)
            .u8(OP_NIL)
            .varint(0)
            .varint(1);
        assert_corrupt(&lt.done(), "line table");

        // chunk count far beyond remaining bytes.
        let mut cc = Raw::new();
        cc.varint(1_000_000).raw(&[0u8; 12]);
        assert_corrupt(&cc.done(), "chunk count 1000000");
    }

    #[test]
    fn corrupt_instructions_rejected() {
        // Unknown opcode tag.
        let raw = raw_program("<main>", 0, &[0xFE], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "unknown opcode tag 254");

        // Truncated operand: the stream ends right after the opcode tag.
        let mut t = Raw::new();
        t.varint(1).string("<main>").u8(0).varint(0).varint(1).u8(OP_CONST);
        assert_corrupt(&t.done(), "truncated");

        // Const index out of range (empty pool).
        let raw = raw_program("<main>", 0, &[OP_CONST, 0], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "Const index 0 out of range");

        // Const index out of range (pool of 1).
        let c = consts_bytes(|r| {
            r.u8(VAL_INT).i64(1);
        });
        let raw = raw_program("<main>", 0, &[OP_CONST, 1], 1, &c, 1, 1, &[1], &[]);
        assert_corrupt(&raw, "Const index 1 out of range");

        // GetGlobal / SetGlobal out of range.
        let raw = raw_program("<main>", 0, &[OP_GET_GLOBAL, 0], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "GetGlobal index 0 out of range");
        let raw = raw_program("<main>", 0, &[OP_SET_GLOBAL, 0], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "SetGlobal index 0 out of range");

        // GetGlobal / SetGlobal pointing at a non-string constant.
        let c = consts_bytes(|r| {
            r.u8(VAL_INT).i64(5);
        });
        let raw = raw_program("<main>", 0, &[OP_GET_GLOBAL, 0], 1, &c, 1, 1, &[1], &[]);
        assert_corrupt(&raw, "expected string");
        let raw = raw_program("<main>", 0, &[OP_SET_GLOBAL, 0], 1, &c, 1, 1, &[1], &[]);
        assert_corrupt(&raw, "expected string");

        // Local slot out of range (nlocals = 1, slot = 1).
        let raw = raw_program("<main>", 1, &[OP_GET_LOCAL, 1], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "local slot 1 out of range");
        let raw = raw_program("<main>", 1, &[OP_SET_LOCAL, 5], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "local slot 5 out of range");
        // nlocals = 0, slot = 0.
        let raw = raw_program("<main>", 0, &[OP_GET_LOCAL, 0], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "local slot 0 out of range");

        // Jump targets out of range.
        let raw = raw_program("<main>", 0, &[OP_JUMP, 2], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "jump target 2 out of range");
        let raw = raw_program("<main>", 0, &[OP_JUMP_IF_FALSE, 9], 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "jump target 9 out of range");
        let mut jit = vec![OP_JUMP_IF_TRUE];
        jit.extend_from_slice(&varint_bytes(255));
        let raw = raw_program("<main>", 0, &jit, 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "jump target 255 out of range");

        // Varint operand overflows u16 for local slot / MakeArray.
        let mut big_slot = vec![OP_GET_LOCAL];
        big_slot.extend_from_slice(&varint_bytes(70_000));
        let raw = raw_program("<main>", 1, &big_slot, 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "exceeds u16 range");
        let mut big_arr = vec![OP_MAKE_ARRAY];
        big_arr.extend_from_slice(&varint_bytes(70_000));
        let raw = raw_program("<main>", 0, &big_arr, 1, &[], 0, 1, &[1], &[]);
        assert_corrupt(&raw, "exceeds u16 range");

        // Call / MakeArray / Dup / all no-operand ops decode fine.
        let mut code: Vec<u8> = Vec::new();
        code.extend_from_slice(&[OP_CALL, 255]);
        code.extend_from_slice(&[OP_MAKE_ARRAY]);
        code.extend_from_slice(&varint_bytes(65535));
        code.push(OP_DUP);
        code.push(OP_POP);
        code.push(OP_TRUE);
        code.push(OP_FALSE);
        code.push(OP_NIL);
        code.push(OP_MAKE_RANGE);
        code.push(OP_GET_INDEX);
        code.push(OP_SET_INDEX);
        code.push(OP_ITER_LEN);
        code.push(OP_ITER_GET);
        code.push(OP_RETURN);
        let n = 13u32;
        let lines: Vec<u32> = (0..n).collect();
        let raw = raw_program("<main>", 0, &code, n, &[], 0, n, &lines, &[]);
        let decoded = decode(&raw).expect("all simple opcodes must decode");
        assert_eq!(decoded.chunks[0].code.len(), 13);
        assert!(matches!(decoded.chunks[0].code[0], Op::Call(255)));
        assert!(matches!(decoded.chunks[0].code[1], Op::MakeArray(65535)));
    }

    #[test]
    fn corrupt_consts_rejected() {
        // Unknown value tag.
        let c = consts_bytes(|r| {
            r.u8(0xAB);
        });
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "unknown value tag 171");

        // Invalid bool payload.
        let c = consts_bytes(|r| {
            r.u8(VAL_BOOL).u8(7);
        });
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "invalid bool payload 7");

        // Truncated int / float / range payloads.
        let c = consts_bytes(|r| {
            r.u8(VAL_INT).raw(&[1, 2, 3]);
        });
        assert_corrupt(&raw_truncated_consts(&c, 1), "truncated");

        let c = consts_bytes(|r| {
            r.u8(VAL_FLOAT).raw(&[0; 4]);
        });
        assert_corrupt(&raw_truncated_consts(&c, 1), "truncated");

        let c = consts_bytes(|r| {
            r.u8(VAL_RANGE).i64(1);
        });
        assert_corrupt(&raw_truncated_consts(&c, 1), "truncated");

        // Invalid UTF-8 in a string constant.
        let c = consts_bytes(|r| {
            r.u8(VAL_STR).varint(2).raw(&[0xff, 0xfe]);
        });
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "invalid UTF-8");

        // String length over 16 MB (declared, no bytes needed).
        let c = consts_bytes(|r| {
            r.u8(VAL_STR).varint((MAX_STRING_BYTES + 1) as u32);
        });
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "exceeds");

        // String truncated.
        let c = consts_bytes(|r| {
            r.u8(VAL_STR).varint(5).raw(b"ab");
        });
        assert_corrupt(&raw_truncated_consts(&c, 1), "truncated");

        // Function constant index out of range (only 1 chunk exists).
        let c = consts_bytes(|r| {
            r.u8(VAL_FUNCTION).varint(1);
        });
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "function index 1 out of range");

        // Array length over the element cap.
        let c = consts_bytes(|r| {
            r.u8(VAL_ARRAY).varint(MAX_ARRAY_ELEMS as u32 + 1);
        });
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "array length");

        // Array length claiming more elements than bytes remain.
        let c = consts_bytes(|r| {
            r.u8(VAL_ARRAY).varint(100).u8(VAL_NIL);
        });
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "exceeds remaining");

        // Array truncated inside an element (claims 2 elements, second int cut short).
        let c = consts_bytes(|r| {
            r.u8(VAL_ARRAY).varint(2).u8(VAL_INT).raw(&[1, 2, 3]);
        });
        assert_corrupt(&raw_truncated_consts(&c, 1), "truncated");
    }

    fn nested_array_consts(depth: usize) -> Vec<u8> {
        let mut r = Raw::empty();
        for _ in 0..depth {
            r.u8(VAL_ARRAY).varint(1);
        }
        r.u8(VAL_NIL);
        r.payload()
    }

    #[test]
    fn array_nesting_depth_cap() {
        // 64 nested arrays are accepted.
        let c = nested_array_consts(MAX_ARRAY_DEPTH);
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        let decoded = decode(&raw).expect("64 levels of array nesting must decode");
        assert_eq!(decoded.chunks[0].consts[0].type_name(), "array");

        // 65 nested arrays are rejected.
        let c = nested_array_consts(MAX_ARRAY_DEPTH + 1);
        let raw = raw_program("<main>", 0, &[], 0, &c, 1, 0, &[], &[]);
        assert_corrupt(&raw, "nesting");

        // Encoder and decoder agree on the cap.
        fn wrap(depth: usize) -> Value {
            let mut v = Value::Nil;
            for _ in 0..depth {
                v = Value::Array(Rc::new(RefCell::new(vec![v])));
            }
            v
        }
        let mk = |v: Value| Program {
            chunks: vec![Chunk {
                name: "<main>".to_string(),
                arity: 0,
                nlocals: 0,
                code: Vec::new(),
                consts: vec![v],
                lines: Vec::new(),
            }],
            functions: Vec::new(),
        };
        let ok = mk(wrap(MAX_ARRAY_DEPTH));
        let bytes = encode(&ok);
        assert!(decode(&bytes).is_ok());
        assert!(std::panic::catch_unwind(|| encode(&mk(wrap(MAX_ARRAY_DEPTH + 1)))).is_err());
    }

    #[test]
    fn corrupt_function_table_rejected() {
        // Function chunk index out of range.
        let raw = raw_program("<main>", 0, &[], 0, &[], 0, 0, &[], &[("f", 1)]);
        assert_corrupt(&raw, "chunk index 1 out of range");

        // Function entry index truncated (varint continuation bit, no next byte).
        let mut r = Raw::new();
        r.varint(1);
        r.string("<main>");
        r.u8(0).varint(0).varint(0).varint(0).varint(0); // arity, nlocals, code_len, consts_len, lines_len
        r.varint(1).string("f").raw(&[0x80]);
        assert_corrupt(&r.done(), "truncated");

        // Function count claiming more entries than bytes remain.
        let mut r = Raw::new();
        r.varint(1);
        r.string("<main>");
        r.u8(0).varint(0).varint(0).varint(0).varint(0);
        r.varint(1000);
        assert_corrupt(&r.done(), "function count 1000");

        // Function name invalid UTF-8.
        let mut r = Raw::new();
        r.varint(1);
        r.string("<main>");
        r.u8(0).varint(0).varint(0).varint(0).varint(0);
        r.varint(1).varint(1).raw(&[0x80]).varint(0);
        assert_corrupt(&r.done(), "invalid UTF-8");

        // Function count varint overflows u32.
        let mut r = Raw::new();
        r.varint(1);
        r.string("<main>");
        r.u8(0).varint(0).varint(0).varint(0).varint(0);
        r.raw(&[0xFF, 0xFF, 0xFF, 0xFF, 0x7F]);
        assert_corrupt(&r.done(), "varint");
    }

    #[test]
    fn file_roundtrip_and_errors() {
        let dir = std::env::temp_dir().join("nova_serialize_tests");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("s8_roundtrip_{}.novac", std::process::id()));
        let path_str = path.to_string_lossy().to_string();

        let program = compile_src(FIB_SRC);
        encode_file(&program, &path_str).expect("encode_file");
        let decoded = decode_file(&path_str).expect("decode_file");
        assert_eq!(
            crate::bytecode::disassemble(&program),
            crate::bytecode::disassemble(&decoded)
        );
        let mut machine = VM::new();
        machine.run_program(&decoded).expect("decoded file runs");

        // Missing file.
        let missing = dir.join("s8_does_not_exist.novac");
        let err = expect_err(decode_file(&missing.to_string_lossy()));
        assert!(err.contains("cannot read"), "err: {}", err);

        // Corrupt file: error is prefixed and names the path.
        let bad = dir.join(format!("s8_bad_{}.novac", std::process::id()));
        fs::write(&bad, b"NOVB\x09\x00rest").unwrap();
        let err = expect_err(decode_file(&bad.to_string_lossy()));
        assert!(err.starts_with("corrupt bytecode:"), "err: {}", err);
        assert!(err.contains("s8_bad_"), "err: {}", err);

        // Old v1 file on disk reports the rebuild hint and the path.
        let old = dir.join(format!("s8_v1_{}.novac", std::process::id()));
        fs::write(&old, b"NOVB\x01\x00ancient-bytecode").unwrap();
        let err = expect_err(decode_file(&old.to_string_lossy()));
        assert!(
            err.contains("unsupported version 1 (rebuild with nova build)"),
            "err: {}",
            err
        );
        assert!(err.contains("s8_v1_"), "err: {}", err);

        // Unwritable output path.
        let err = expect_err(encode_file(
            &program,
            &dir.join("no_such_dir").join("x.novac").to_string_lossy(),
        ));
        assert!(err.contains("cannot write"), "err: {}", err);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&bad);
        let _ = fs::remove_file(&old);
    }

    #[test]
    fn inclusive_range_and_namespaced_import_roundtrip() {
        // `..=` keeps the pre-existing bytecode and namespaced imports are an
        // AST-level rewrite, so `.novac` output is unchanged: pin the roundtrip
        // of a program that uses both.
        let dir = std::env::temp_dir().join(format!("nova_serialize_ns_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("lib.nova"),
            "let base = 10;\nfn add_base(n) { return base + n; }\n",
        )
        .unwrap();
        let src = "import \"lib.nova\" as lib;\n\
                   let out = [];\n\
                   for i in 1..=3 { push(out, lib.add_base(i)); }\n";
        let program = compile_src_at(src, &dir);
        let decoded = roundtrip(&program);
        let mut machine = VM::new();
        machine.run_program(&decoded).expect("decoded program runs");
        assert_eq!(
            machine.globals().get("out").unwrap().display(),
            "[11, 12, 13]"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // ---- fuzz: never panic on hostile input ---------------------------------

    fn xorshift(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    /// A program with every constant kind present, compiled + encoded.
    fn all_kinds_program_bytes() -> Vec<u8> {
        let consts = vec![
            Value::Nil,
            Value::Bool(true),
            Value::Int(-7),
            Value::Float(-0.0),
            Value::Str(Rc::new("fuzz".to_string())),
            Value::Array(Rc::new(RefCell::new(vec![
                Value::Int(1),
                Value::Str(Rc::new("x".to_string())),
            ]))),
            Value::Range(1, 9),
        ];
        let program = Program {
            chunks: vec![Chunk {
                name: "<main>".to_string(),
                arity: 0,
                nlocals: 1,
                code: vec![Op::Const(0), Op::Pop, Op::Const(2), Op::Return],
                consts,
                lines: vec![1, 1, 2, 3],
            }],
            functions: vec![("main".to_string(), 0)],
        };
        encode(&program)
    }

    #[test]
    fn fuzz_truncations_never_panic() {
        let mut bases: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, src) in [
            ("fib", FIB_SRC),
            ("arrays", ARRAYS_SRC),
            ("loops", LOOP_SRC),
        ] {
            bases.push((name.to_string(), encode(&compile_src(src))));
        }
        bases.push(("all_kinds".to_string(), all_kinds_program_bytes()));
        let mut checked = 0usize;
        for (name, bytes) in &bases {
            for cut in 0..bytes.len() {
                // Every proper prefix must be rejected, never panic.
                assert!(
                    decode(&bytes[..cut]).is_err(),
                    "[{}] prefix of length {} unexpectedly decoded",
                    name,
                    cut
                );
                checked += 1;
            }
        }
        assert!(checked > 500, "expected many truncation cases, ran {}", checked);
    }

    #[test]
    fn fuzz_random_byte_flips_never_panic() {
        let bases = [
            encode(&compile_src(FIB_SRC)),
            encode(&compile_src(ARRAYS_SRC)),
            encode(&compile_src(LOOP_SRC)),
            all_kinds_program_bytes(),
        ];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut errors = 0usize;
        let mut ok_cases = 0usize;
        let total = 2000usize;
        for i in 0..total {
            let base = &bases[i % bases.len()];
            let mut b = base.clone();
            let flips = 1 + (xorshift(&mut state) % 3) as usize;
            for _ in 0..flips {
                let idx = (xorshift(&mut state) as usize) % b.len();
                let new = (xorshift(&mut state) & 0xFF) as u8;
                if new == b[idx] {
                    b[idx] ^= 0x01; // ensure the byte actually changes
                } else {
                    b[idx] = new;
                }
            }
            match decode(&b) {
                Ok(_) => ok_cases += 1, // flip inside a payload could only pass if CRC collided
                Err(e) => {
                    assert!(e.starts_with("corrupt bytecode:"), "bad error prefix: {}", e);
                    errors += 1;
                }
            }
        }
        // The CRC-32 header means essentially every mutation is rejected.
        assert_eq!(ok_cases, 0, "no mutated file should verify its CRC");
        assert_eq!(errors, total, "every mutation must be an error");
    }

    #[test]
    fn fuzz_random_payloads_with_valid_crc_never_panic() {
        let mut state: u64 = 0xD1B5_4A32_D192_ED03;
        // Pure random garbage with a correct magic+version header but random CRC.
        for _ in 0..500 {
            let len = (xorshift(&mut state) % 96) as usize;
            let mut b: Vec<u8> = (0..len).map(|_| (xorshift(&mut state) & 0xFF) as u8).collect();
            if len >= 6 {
                b[0..4].copy_from_slice(b"NOVB");
                b[4] = 2;
                b[5] = 0;
            }
            let _ = decode(&b);
        }
        // Random payload bytes wrapped in a VALID CRC header, so the parser is
        // driven deep into chunk/op/const decoding.
        let mut ok_count = 0usize;
        for _ in 0..1500 {
            let len = (xorshift(&mut state) % 80) as usize;
            let payload: Vec<u8> = (0..len).map(|_| (xorshift(&mut state) & 0xFF) as u8).collect();
            let bytes = wrap_payload(&payload);
            match decode(&bytes) {
                Ok(p) => {
                    // If random bytes happen to be a structurally valid
                    // program, encoding must not panic either.
                    ok_count += 1;
                    let _ = encode(&p);
                }
                Err(e) => assert!(e.starts_with("corrupt bytecode:"), "bad error: {}", e),
            }
        }
        // Extremely unlikely any random payload validates; just record it.
        assert!(ok_count <= 5, "unexpectedly many random payloads decoded: {}", ok_count);
    }

    // ---- all 22 examples: encode -> decode -> disasm identical + executes ---

    #[test]
    fn examples_build_decode_disasm_and_run() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let mut files: Vec<std::path::PathBuf> = fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("cannot read {:?}: {}", dir, e))
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("nova"))
            .collect();
        files.sort();
        assert!(files.len() >= 22, "expected >= 22 examples, found {}", files.len());
        let mut total_src = 0usize;
        let mut total_bc = 0usize;
        for path in &files {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let src = fs::read_to_string(path).expect("read example");
            total_src += src.len();
            let program = compile_src_at(&src, path.parent().unwrap());
            let bytes = encode(&program);
            total_bc += bytes.len();
            // Header checks.
            assert_eq!(&bytes[0..4], b"NOVB", "{}", name);
            assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 2, "{}", name);
            let crc = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
            assert_eq!(crc, crc32(&bytes[10..]), "{}: header crc", name);

            let decoded = decode(&bytes).unwrap_or_else(|e| panic!("{}: decode failed: {}", name, e));
            assert_eq!(
                crate::bytecode::disassemble(&program),
                crate::bytecode::disassemble(&decoded),
                "{}: disassembly differs after roundtrip",
                name
            );
            assert_eq!(encode(&decoded), bytes, "{}: re-encode differs", name);
            let mut machine = VM::new();
            machine
                .run_program(&decoded)
                .unwrap_or_else(|e| panic!("{}: decoded program failed to run: {}", name, e));
        }
        // Sanity: v2 output is materially smaller than the source for these examples.
        assert!(
            total_bc < total_src * 2,
            "bytecode unexpectedly huge: {} bytes bc vs {} source",
            total_bc,
            total_src
        );
    }

    /// Every v0.7 opcode (bitwise/shifts, float mod, destructuring) survives an
    /// encode -> decode roundtrip and still runs.
    #[test]
    fn new_syntax_ops_roundtrip() {
        let src = r#"
let a = (6 & 3) | (6 ^ 3);
let b = 1 << 4 >> 1;
let c = ~a;
let d = 5.5 % 2.0;
let [x, y] = [1, 2];
let {k} = {"k": 3};
const Z = 4;
'outer: while a > 0 {
    a = a - 1;
    if a == 1 { continue 'outer; }
    if a == 2 { break 'outer; }
}
assert(Z == 4 && x == 1 && y == 2 && k == 3, "new ops");
"#;
        let program = compile_src(src);
        let bytes = encode(&program);
        let decoded = decode(&bytes).expect("decode failed");
        assert_eq!(encode(&decoded), bytes, "re-encode differs");
        let mut machine = VM::new();
        machine
            .run_program(&decoded)
            .expect("decoded program must run");
    }
}
