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
//! Anything outside the subset (arrays, maps, closures, try/catch,
//! destructuring, indexing, other builtins, …) is rejected at compile time
//! with `wasm: <feature> is not supported by the WASM backend yet`; the
//! backend never emits an invalid module.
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
#[allow(dead_code)]
const T_ARRAY: i32 = 5;
const T_RANGE: i32 = 6;
const T_FUNCTION: i32 = 7;
const T_BUILTIN: i32 = 8;
#[allow(dead_code)]
const T_MAP: i32 = 9;
/// Slot that was never assigned: reading it is a runtime error.
const T_UNDEF: i32 = 10;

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
    id == B_PRINT || id == B_LEN || id == B_STR || id == B_ASSERT || id == B_RANGE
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
/// Static data (tables, string table, scratch buffers) starts here.
const DATA_BASE: u32 = FRAMES_BASE + FRAME_SLOTS * 16;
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
}

impl WOp {
    const COUNT: usize = 39;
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
        let mut global_names: Vec<String> = Vec::new();
        let mut global_index: HashMap<String, u32> = HashMap::new();
        for ch in &program.chunks {
            for op in &ch.code {
                let idx = match op {
                    Op::GetGlobal(i) | Op::SetGlobal(i) => *i,
                    _ => continue,
                };
                let name = ch
                    .consts
                    .get(idx as usize)
                    .and_then(|v| v.as_str_ref())
                    .ok_or_else(|| "internal: global name is not a string".to_string())?
                    .to_string();
                if !global_index.contains_key(&name) {
                    global_index.insert(name.clone(), global_names.len() as u32);
                    global_names.push(name);
                }
            }
        }

        // ---- resolve each global's initial value ----
        let mut globals: Vec<GlobalDef> = Vec::with_capacity(global_names.len());
        for name in &global_names {
            let init = if let Some((_, rel)) = program.functions.iter().find(|(n, _)| n == name) {
                GInit::Function(*rel as u32)
            } else if let Some(id) = builtin_id(name) {
                if !builtin_supported(id as i32) {
                    return Err(unsupported(&format!("builtin '{}'", name)));
                }
                GInit::Builtin(id as i32)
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
        Op::MakeArray(_) => return Err(unsupported("the array type")),
        Op::MakeClosure(_, _) => return Err(unsupported("the closure type")),
        Op::Try(_) | Op::EndTry | Op::Throw => return Err(unsupported("try/catch")),
        Op::UnpackArray(_) | Op::UnpackMap(_) => return Err(unsupported("destructuring")),
        Op::GetIndex | Op::SetIndex => return Err(unsupported("indexing")),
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
    /// Static message → (absolute offset, len) in the data segment.
    msg: HashMap<&'static str, (u32, u32)>,
    /// Every interned string → (absolute offset, len).
    strs: HashMap<String, (u32, u32)>,
}

/// Static strings every module needs. `MESSAGES` are runtime-error texts.
const STATIC_STRINGS: &[&str] = &[
    "true", "false", "nil", "\n", " ", "..", "-", "NaN", "inf", "<value>",
    "error: runtime error at line ", ": ",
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
            if let ConstVal::Str(s) = c {
                intern(s, &mut data, &mut strs);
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

        let consts_abs = DATA_BASE + data.len() as u32;
        for c in &l.consts {
            let (tag, payload) = match c {
                ConstVal::Nil => (T_NIL, 0),
                ConstVal::Bool(b) => (T_BOOL, *b as i64),
                ConstVal::Int(i) => (T_INT, *i),
                ConstVal::Float(f) => (T_FLOAT, f.to_bits() as i64),
                ConstVal::Str(s) => {
                    let (off, len) = strs[s];
                    (T_STR, pack(off, len))
                }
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

        let heap_base = align16(DATA_BASE + data.len() as u32);
        let heap_end = heap_base + HEAP_SIZE;
        let pages = (heap_end + PAGE - 1) / PAGE;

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
}

impl Code {
    fn new(nparams: u32) -> Code {
        Code {
            bytes: Vec::new(),
            ctl: Vec::new(),
            locals: Vec::new(),
            nlocals: 0,
            nparams,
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
    run: u32,
}

/// The heap pointer is the module's only mutable global.
const G_HEAP: u32 = 0;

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
    // unsupported
    let (mp, ml) = d.msg("cannot compare values");
    c.i32_const(0);
    c.i32_const(mp as i32);
    c.i32_const(ml as i32);
    c.call(ids.fail_msg);
    c.unreachable();
    m.add_func(vec![Vt::I32, Vt::I64, Vt::I32, Vt::I64], vec![Vt::I32], c)
}

// ---------------------------------------------------------------------------
// Helper: fail_msg(line: i32, msg_ptr: i32, msg_len: i32) -> ()  [never returns]
// ---------------------------------------------------------------------------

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
    c.local_get(line);
    c.i32_const(mp as i32);
    c.i32_const(ml as i32);
    c.call(ids.fail_msg);
    c.unreachable();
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
        // string + string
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

    /// User-function call path: push a frame and jump into the callee chunk.
    fn h_call_user(&mut self) {
        let (sp, a, idx, addr, val, n, k, ip, base, lsp, fp) = (
            self.sp, self.a, self.idx, self.addr, self.val, self.n, self.k, self.ip, self.base,
            self.lsp, self.fp,
        );
        let (d, ids, line) = (self.d, self.ids, self.line);
        let c = &mut self.c;
        // n = chunk table entry for the callee
        c.local_get(val);
        c.op(0xa7);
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
        // slots = max(nlocals, argc) → k
        c.local_get(n);
        c.i32_load(4);
        c.local_set(k);
        c.local_get(k);
        c.local_get(a);
        c.op(0x4a);
        c.if_();
        c.else_();
        c.local_get(a);
        c.local_set(k);
        c.end();
        // locals area overflow check
        c.local_get(lsp);
        c.local_get(k);
        c.op(0x6a);
        c.i32_const(LOCAL_SLOTS as i32);
        c.op(0x4a);
        c.if_();
        emit_fail(c, d, ids, line, "call depth exceeded");
        c.end();
        // nil-fill the remaining locals
        c.i32_const(LOCALS_BASE as i32);
        c.local_get(base);
        c.local_get(a);
        c.op(0x6a);
        c.i32_const(4);
        c.op(0x74);
        c.op(0x6a);
        c.i32_const(0);
        c.local_get(k);
        c.local_get(a);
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
        let (d, ids, line, val) = (self.d, self.ids, self.line, self.val);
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
        emit_fail(c, d, ids, line, "assertion failed");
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
        emit_fail(c, d, ids, line, "value is not iterable");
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
        self.push();
    }

    fn h_iter_get(&mut self) {
        self.pop2();
        let (tag, tag2, val, val2, ids) = (self.tag, self.tag2, self.val, self.val2, self.ids);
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
        self.push();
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

    // Mutable heap pointer global.
    let mut init = Vec::new();
    init.push(0x41);
    sleb32(d.heap_base as i32, &mut init);
    m.globals.push((Vt::I32, true, init));

    // Helpers, in dependency order.
    let mut ids = Ids::default();
    ids.write = gen_write(&mut m, d);
    ids.itoa = gen_itoa(&mut m, d);
    ids.fail_msg = gen_fail_msg(&mut m, d, ids);
    ids.alloc = gen_alloc(&mut m, d, ids);
    ids.print_int_fd = gen_print_int_fd(&mut m, d, ids);
    ids.fmt_f64 = gen_fmt_f64(&mut m, d, ids);
    ids.print_f64 = gen_print_f64(&mut m, d, ids);
    ids.print_value = gen_print_value(&mut m, d, ids);
    ids.print_args = gen_print_args(&mut m, d, ids);
    ids.concat = gen_concat(&mut m, d, ids);
    ids.str_eq = gen_str_eq(&mut m, d);
    ids.str_cmp = gen_str_cmp(&mut m, d);
    ids.chars_len = gen_chars_len(&mut m, d);
    ids.char_at = gen_char_at(&mut m, d, ids);
    ids.int_to_str = gen_int_to_str(&mut m, d, ids);
    ids.str_of = gen_str_of(&mut m, d, ids);
    ids.truthy = gen_truthy(&mut m, d);
    ids.eqv = gen_eqv(&mut m, d, ids);
    ids.cmpv = gen_cmpv(&mut m, d, ids);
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
        let cases = [
            ("let a = [1, 2]; print(a);", "the array type"),
            ("let m = {\"k\": 1}; print(m);", "builtin 'map'"),
            (
                "let f = fn(x) { return x + 1; }; print(f(1));",
                "the closure type",
            ),
            ("try { print(1); } catch e { print(e); }", "try/catch"),
            (
                "fn f(v) { let [x, y] = v; return x; } print(f(1));",
                "destructuring",
            ),
            ("let s = \"ab\"; print(s[0]);", "indexing"),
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
        let p = compile("let a = []; push(a, 1);").unwrap();
        let err = compile_to_wasm(&p, "t.nova").unwrap_err();
        assert_eq!(
            err,
            "wasm: builtin 'push' is not supported by the WASM backend yet"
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
if (!WebAssembly.validate(bytes)) { console.error('invalid wasm'); process.exit(2); }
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
}




