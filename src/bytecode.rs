//! Nova bytecode: opcodes, chunks, programs, disassembler.

use crate::value::Value;

#[derive(Debug, Clone, Copy)]
pub enum Op {
    /// Push constants[idx]
    Const(u32),
    /// Discard top of stack
    Pop,
    True,
    False,
    Nil,
    /// Push globals[name_consts[idx]]
    GetGlobal(u32),
    /// Pop value into globals[name_consts[idx]]
    SetGlobal(u32),
    /// Push frame.locals[slot]
    GetLocal(u16),
    /// Pop value into frame.locals[slot]
    SetLocal(u16),
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Not,
    /// Pop b, pop a; push `a & b` (ints only).
    BitAnd,
    /// Pop b, pop a; push `a | b` (ints only).
    BitOr,
    /// Pop b, pop a; push `a ^ b` (ints only).
    BitXor,
    /// Pop b, pop a; push `a << b` (ints only, shift masked to 0..63).
    Shl,
    /// Pop b, pop a; push `a >> b` (arithmetic; ints only, masked to 0..63).
    Shr,
    /// Pop a; push `~a` (ints only).
    BitNot,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// Unconditional jump to instruction index
    Jump(u32),
    /// Pop value; jump if not truthy
    JumpIfFalse(u32),
    /// Pop value; jump if truthy
    JumpIfTrue(u32),
    /// Call with argc arguments: stack is [callee, arg0, ... argN-1]
    Call(u8),
    Return,
    /// Build array from top n stack values
    MakeArray(u16),
    /// Pop end, pop start; push Range(start, end)
    MakeRange,
    /// Pop index, pop target; push element
    GetIndex,
    /// Pop value, pop index, pop target; set target[index]=value; push value
    SetIndex,
    /// Pop iterable; push length
    IterLen,
    /// Pop index, pop iterable; push element at index
    IterGet,
    /// Duplicate top of stack
    #[allow(dead_code)]
    Dup,
    /// Build a closure from `ncap` captured values: push a callable value.
    /// Operand is the program-relative chunk index of the lambda body.
    MakeClosure(u32, u8),
    /// Push an exception handler targeting the catch block at this
    /// instruction index (same chunk).
    Try(u32),
    /// Pop the innermost exception handler (normal completion of a try body).
    EndTry,
    /// Pop a value and raise it as an error: the string itself, or the
    /// value's display form for non-strings.
    Throw,
    /// Destructure the top array into its first `n` elements: pop the value,
    /// raise when it is not an array or is too short, then push the elements
    /// in reverse (so `SetLocal`/`SetGlobal` binds them left to right).
    UnpackArray(u16),
    /// Destructure the top map by key: pop the value, raise when it is not a
    /// map or a key is missing, then push the values in reverse. The operand
    /// is the constant index of an array of key strings.
    UnpackMap(u32),
}

#[derive(Clone)]
pub struct Chunk {
    pub name: String,
    pub arity: u8,
    pub nlocals: u16,
    pub code: Vec<Op>,
    pub consts: Vec<Value>,
    /// Source line for each instruction (parallel to `code`)
    pub lines: Vec<u32>,
}

pub struct Program {
    /// chunks[0] is the entry point ("<main>"); chunks[1..] are functions.
    pub chunks: Vec<Chunk>,
    /// (function name, chunk index within this program)
    pub functions: Vec<(String, usize)>,
}

pub fn disassemble(program: &Program) -> String {
    let mut out = String::new();
    for (ci, ch) in program.chunks.iter().enumerate() {
        out.push_str(&format!(
            "--- chunk {} '{}' (arity {}, locals {}) ---\n",
            ci, ch.name, ch.arity, ch.nlocals
        ));
        for (ip, op) in ch.code.iter().enumerate() {
            let extra = match op {
                Op::Const(i) => format!(" ; {}", ch.consts[*i as usize].display()),
                Op::GetGlobal(i) => format!(" ; {}", ch.consts[*i as usize].display()),
                Op::SetGlobal(i) => format!(" ; {}", ch.consts[*i as usize].display()),
                Op::MakeClosure(c, n) => format!(" ; chunk {} captures {}", c, n),
                _ => String::new(),
            };
            out.push_str(&format!("{:04} {:?}{}\n", ip, op, extra));
        }
    }
    out
}
