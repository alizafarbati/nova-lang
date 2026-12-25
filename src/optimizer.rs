//! Nova bytecode optimizer — semantics-preserving passes over `Program`/`Chunk`.
//!
//! Passes (all idempotent, run to a bounded fixpoint of at most `MAX_ROUNDS`
//! rounds per chunk):
//!
//! 1. **Constant folding** — `Const(a); Const(b); <binop>` and `Const(a); Neg`
//!    collapse to a single `Const(result)`; `True|False|Nil; Not` collapses to
//!    the opposite boolean opcode; `Const(v); Not` folds via the VM's own
//!    `Value::truthy()`; a constant condition before `JumpIfFalse` /
//!    `JumpIfTrue` (`True|False|Nil` or `Const(v)`) collapses to either the
//!    unconditional `Jump(target)` or nothing (fallthrough). Arithmetic
//!    replicates the VM exactly
//!    (wrapping ints, truncating int division, int↔float coercion, string
//!    concatenation via `Value::display`, VM comparison rules). Any fold that
//!    would raise a runtime error (division/modulo by zero, int division
//!    overflow, incompatible types) is left untouched so the error still fires
//!    at the same instruction and line.
//! 2. **Peephole** — dead `Const/GetLocal/GetGlobal/True/False/Nil; Pop`,
//!    `Dup; Pop` (net no-op), `GetLocal(s); SetLocal(s)`,
//!    `Not; JumpIfFalse/JumpIfTrue` merge, and `Jump(t)` to the immediately
//!    following instruction.
//! 3. **Jump threading** — retarget `Jump`/`JumpIfFalse`/`JumpIfTrue` through
//!    chains of unconditional `Jump`s (cycle-guarded).
//! 4. **Dead code elimination** — reachability from ip 0 (operand-aware:
//!    `Jump` has one successor, `Return` none, conditional jumps two) with
//!    full jump-target remapping.
//!
//! v3 additions (same bounded fixpoint, same invariants):
//!
//! 5. **Constant index** — `Const(target); Const(idx); GetIndex` collapses to
//!    `Const(target[idx])` for immutable targets (strings and ranges), using
//!    the VM's exact indexing rules: negative indices wrap, strings index by
//!    byte for ASCII and by character otherwise. Out-of-range or non-int
//!    indices are left untouched so the runtime error still fires at the same
//!    instruction and line. Mutable targets (arrays/maps) are never folded:
//!    their run-time contents may differ from the compile-time snapshot.
//! 6. **Algebraic identities** — `x + 0`, `x - 0` and `x * 1` are removed when
//!    `x` is proven to be an int by a small abstract stack-type analysis. Int
//!    arithmetic is exact and wrapping, so these are identities; they are
//!    *not* exact for floats (`-0.0 + 0.0`, NaN payloads), strings
//!    (`x + ""` only for strings, `x + 0` concatenates "0") or untyped values,
//!    so those cases are kept.
//! 7. **Double negation** — `Not; Not` is removed when the operand is proven
//!    to be a bool. For any other value `!!x` is `x != 0`, not `x`.
//! 8. **Dead stores** — `Const(k); SetLocal(s)` is removed when `s` is never
//!    read before being overwritten on any path (bitset liveness over the
//!    chunk's control-flow graph, including try/catch edges). Also drops
//!    `GetLocal(s); Pop` (existing) and jumps that only reach the next live
//!    instruction after compaction.
//! 9. **Branch inversion** — `JumpIfFalse(t); Jump(u)` where `t` is the
//!    instruction right after the jump collapses to `JumpIfTrue(u)` and the
//!    unconditional jump is deleted (symmetric for `JumpIfTrue`).
//!
//! Invariants maintained after every transform:
//! * `Chunk::lines` is parallel to `Chunk::code`.
//! * Every jump target is remapped through an old→new instruction index map;
//!   a target landing on a deleted instruction is redirected to the next
//!   surviving instruction (or the chunk end).
//! * No rewrite ever touches an instruction that is the interior of a pattern
//!   while a jump targets that interior index.

use crate::bytecode::{Chunk, Op, Program};
use crate::value::Value;
use std::cmp::Ordering;
use std::rc::Rc;

/// Counters for transformations performed by the optimizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OptStats {
    pub folded: usize,
    pub jumps_threaded: usize,
    pub dead_removed: usize,
    pub peepholes: usize,
}

/// Upper bound on optimization rounds per chunk (fixpoint guard).
const MAX_ROUNDS: usize = 16;

/// Optimize every chunk of `program` in place; returns aggregate statistics.
///
/// When the environment variable `NOVA_OPT_TRACE=1` is set and at least one
/// transformation was performed, a single summary line is written to stderr:
/// `opt: folded=X jumps=Y dead=Z peepholes=W`.
pub fn optimize(program: &mut Program) -> OptStats {
    let mut total = OptStats::default();
    for chunk in program.chunks.iter_mut() {
        let s = optimize_chunk(chunk);
        total.folded += s.folded;
        total.jumps_threaded += s.jumps_threaded;
        total.dead_removed += s.dead_removed;
        total.peepholes += s.peepholes;
    }
    if total.folded + total.jumps_threaded + total.dead_removed + total.peepholes > 0
        && std::env::var("NOVA_OPT_TRACE").ok().as_deref() == Some("1")
    {
        eprintln!(
            "opt: folded={} jumps={} dead={} peepholes={}",
            total.folded, total.jumps_threaded, total.dead_removed, total.peepholes
        );
    }
    total
}

/// Optimize a single chunk in place until fixpoint (bounded by `MAX_ROUNDS`).
pub fn optimize_chunk(chunk: &mut Chunk) -> OptStats {
    let mut stats = OptStats::default();
    // Defensive: `lines` must always stay parallel to `code`.
    if chunk.lines.len() != chunk.code.len() {
        let last = chunk.lines.last().copied().unwrap_or(0);
        chunk.lines.resize(chunk.code.len(), last);
    }
    for _ in 0..MAX_ROUNDS {
        if !round(chunk, &mut stats) {
            break;
        }
    }
    stats
}

// ---------------------------------------------------------------------------
// One optimization round: thread -> fold/peephole -> compact -> DCE
// ---------------------------------------------------------------------------

fn round(chunk: &mut Chunk, stats: &mut OptStats) -> bool {
    let len = chunk.code.len();
    if len == 0 {
        return false;
    }
    let mut changed = false;

    // ---- Phase 1: jump threading ------------------------------------------
    for i in 0..len {
        let op = chunk.code[i];
        match op {
            Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                let nt = resolve_chain(&chunk.code, t);
                if nt != t {
                    chunk.code[i] = match op {
                        Op::Jump(_) => Op::Jump(nt),
                        Op::JumpIfFalse(_) => Op::JumpIfFalse(nt),
                        _ => Op::JumpIfTrue(nt),
                    };
                    stats.jumps_threaded += 1;
                    changed = true;
                }
            }
            _ => {}
        }
    }

    // Jump-target bitmap for this round's index space. Rewrites are not
    // allowed to delete an interior instruction that is a jump target.
    let mut targeted = vec![false; len];
    for &op in &chunk.code {
        match op {
            Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::Try(t) => {
                let ti = t as usize;
                if ti < len {
                    targeted[ti] = true;
                }
            }
            _ => {}
        }
    }

    // Facts for the v3 passes, computed once per round in this round's index
    // space. Every rewrite below is semantics-preserving and stack-neutral, so
    // these facts stay valid for later pattern matches in the same round.
    let types = abstract_stack_types(chunk, &targeted);
    let live_out = if chunk.nlocals > 0 {
        Some(local_liveness(&chunk.code, chunk.nlocals))
    } else {
        None
    };

    // ---- Phase 2: constant folding + peephole rewrites --------------------
    let mut code: Vec<Option<Op>> = chunk.code.iter().map(|&o| Some(o)).collect();
    let mut lines: Vec<Option<u32>> = chunk.lines.iter().map(|&l| Some(l)).collect();

    let mut i = 0usize;
    while i < len {
        let op = match code[i] {
            Some(o) => o,
            None => {
                i += 1;
                continue;
            }
        };
        match op {
            Op::Const(a) => {
                if let Some(p1) = next_live(&code, i + 1) {
                    if !targeted[p1] {
                        match code[p1] {
                            // Const(_); Pop -> (nothing)
                            Some(Op::Pop) => {
                                code[i] = None;
                                lines[i] = None;
                                code[p1] = None;
                                lines[p1] = None;
                                stats.peepholes += 1;
                                changed = true;
                                continue;
                            }
                            // Const(a); Neg -> Const(neg(a))
                            Some(Op::Neg) => {
                                let folded = chunk.consts.get(a as usize).and_then(fold_neg);
                                if let Some(v) = folded {
                                    let k = intern_const(&mut chunk.consts, &v);
                                    code[i] = Some(Op::Const(k));
                                    lines[i] = lines[p1];
                                    code[p1] = None;
                                    lines[p1] = None;
                                    stats.folded += 1;
                                    changed = true;
                                    continue;
                                }
                            }
                            // Const(a); BitNot -> Const(!a) for int constants.
                            Some(Op::BitNot) => {
                                let folded = chunk
                                    .consts
                                    .get(a as usize)
                                    .and_then(|v| v.as_int())
                                    .map(|i| Value::Int(!i));
                                if let Some(v) = folded {
                                    let k = intern_const(&mut chunk.consts, &v);
                                    code[i] = Some(Op::Const(k));
                                    lines[i] = lines[p1];
                                    code[p1] = None;
                                    lines[p1] = None;
                                    stats.folded += 1;
                                    changed = true;
                                    continue;
                                }
                            }
                            // Const(a); Const(b); <binop> -> Const(a op b)
                            Some(Op::Const(b)) => {
                                if let Some(p2) = next_live(&code, p1 + 1) {
                                    if !targeted[p2] {
                                        if let Some(binop) = binary_of(code[p2]) {
                                            let folded = match (
                                                chunk.consts.get(a as usize),
                                                chunk.consts.get(b as usize),
                                            ) {
                                                (Some(va), Some(vb)) => {
                                                    fold_binary(binop, va, vb)
                                                }
                                                _ => None,
                                            };
                                            if let Some(v) = folded {
                                                let k = intern_const(&mut chunk.consts, &v);
                                                code[i] = Some(Op::Const(k));
                                                lines[i] = lines[p2];
                                                code[p1] = None;
                                                lines[p1] = None;
                                                code[p2] = None;
                                                lines[p2] = None;
                                                stats.folded += 1;
                                                changed = true;
                                                continue;
                                            }
                                        }
                                    }
                                }
                            }
                            // Const(v); Not -> Const(!truthy(v)). Uses the VM's
                            // own `Value::truthy()` so nil/false/0/0.0/"" are
                            // falsy and everything else is truthy — exact.
                            Some(Op::Not) => {
                                if let Some(v) = chunk.consts.get(a as usize) {
                                    let folded = Value::Bool(!v.truthy());
                                    let k = intern_const(&mut chunk.consts, &folded);
                                    code[i] = Some(Op::Const(k));
                                    lines[i] = lines[p1];
                                    code[p1] = None;
                                    lines[p1] = None;
                                    stats.folded += 1;
                                    changed = true;
                                    continue;
                                }
                            }
                            // Const(v); JumpIfFalse/JumpIfTrue(t) -> either an
                            // unconditional Jump(t) (branch always taken) or
                            // nothing at all (branch never taken; falls through).
                            Some(Op::JumpIfFalse(t)) | Some(Op::JumpIfTrue(t)) => {
                                if let Some(v) = chunk.consts.get(a as usize) {
                                    let truthy = v.truthy();
                                    let is_jif = matches!(code[p1], Some(Op::JumpIfFalse(_)));
                                    let always_jump = if is_jif { !truthy } else { truthy };
                                    if always_jump {
                                        code[i] = Some(Op::Jump(t));
                                        lines[i] = lines[p1];
                                    } else {
                                        code[i] = None;
                                        lines[i] = None;
                                    }
                                    code[p1] = None;
                                    lines[p1] = None;
                                    stats.folded += 1;
                                    changed = true;
                                    continue;
                                }
                            }
                            _ => {}
                        }
                    }
                    // Dead store: `Const(k); SetLocal(s)` where `s` is never
                    // read before being overwritten on any path.
                    if let (Some(Op::SetLocal(s)), Some(live)) = (code[p1], live_out.as_ref()) {
                        if (s as usize) < chunk.nlocals as usize && !local_is_live(&live[p1], s) {
                            code[i] = None;
                            lines[i] = None;
                            code[p1] = None;
                            lines[p1] = None;
                            stats.dead_removed += 2;
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            Op::True | Op::False | Op::Nil => {
                if let Some(p1) = next_live(&code, i + 1) {
                    if !targeted[p1] {
                        match code[p1] {
                            // True|False|Nil; Pop -> (nothing)
                            Some(Op::Pop) => {
                                code[i] = None;
                                lines[i] = None;
                                code[p1] = None;
                                lines[p1] = None;
                                stats.peepholes += 1;
                                changed = true;
                                continue;
                            }
                            // True|False|Nil; Not -> False|True|True
                            Some(Op::Not) => {
                                let repl = match op {
                                    Op::True => Op::False,
                                    Op::False | Op::Nil => Op::True,
                                    _ => op,
                                };
                                code[i] = Some(repl);
                                lines[i] = lines[p1];
                                code[p1] = None;
                                lines[p1] = None;
                                stats.folded += 1;
                                changed = true;
                                continue;
                            }
                            // True|False|Nil; JumpIfFalse/JumpIfTrue(t) ->
                            // constant branch: unconditional Jump(t) when the
                            // branch is always taken, otherwise both vanish.
                            Some(Op::JumpIfFalse(t)) | Some(Op::JumpIfTrue(t)) => {
                                let const_truthy = matches!(op, Op::True);
                                let is_jif = matches!(code[p1], Some(Op::JumpIfFalse(_)));
                                let always_jump = if is_jif { !const_truthy } else { const_truthy };
                                if always_jump {
                                    code[i] = Some(Op::Jump(t));
                                    lines[i] = lines[p1];
                                } else {
                                    code[i] = None;
                                    lines[i] = None;
                                }
                                code[p1] = None;
                                lines[p1] = None;
                                stats.folded += 1;
                                changed = true;
                                continue;
                            }
                            _ => {}
                        }
                    }
                }
            }
            // Dup; Pop: duplicate the top value, then discard the copy — net
            // stack effect zero, no observable side effects.
            Op::Dup => {
                if let Some(p1) = next_live(&code, i + 1) {
                    if !targeted[p1] && matches!(code[p1], Some(Op::Pop)) {
                        code[i] = None;
                        lines[i] = None;
                        code[p1] = None;
                        lines[p1] = None;
                        stats.peepholes += 1;
                        changed = true;
                        continue;
                    }
                }
            }
            Op::GetLocal(s) => {
                if let Some(p1) = next_live(&code, i + 1) {
                    if !targeted[p1] {
                        let dead = match code[p1] {
                            Some(Op::Pop) => true,
                            Some(Op::SetLocal(t)) => t == s,
                            _ => false,
                        };
                        if dead {
                            code[i] = None;
                            lines[i] = None;
                            code[p1] = None;
                            lines[p1] = None;
                            stats.peepholes += 1;
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            Op::GetGlobal(_) => {
                if let Some(p1) = next_live(&code, i + 1) {
                    if !targeted[p1] && matches!(code[p1], Some(Op::Pop)) {
                        code[i] = None;
                        lines[i] = None;
                        code[p1] = None;
                        lines[p1] = None;
                        stats.peepholes += 1;
                        changed = true;
                        continue;
                    }
                }
            }
            Op::Not => {
                if let Some(p1) = next_live(&code, i + 1) {
                    if !targeted[p1] {
                        // v3: `Not; Not` is the identity on proven bools.
                        if p1 == i + 1
                            && matches!(code[p1], Some(Op::Not))
                            && slot_type(&types, i, 0).map_or(false, |s| s.ty == Ty::Bool)
                        {
                            code[i] = None;
                            lines[i] = None;
                            code[p1] = None;
                            lines[p1] = None;
                            stats.peepholes += 1;
                            changed = true;
                            continue;
                        }
                        let merged = match code[p1] {
                            Some(Op::JumpIfFalse(t)) => Some(Op::JumpIfTrue(t)),
                            Some(Op::JumpIfTrue(t)) => Some(Op::JumpIfFalse(t)),
                            _ => None,
                        };
                        if let Some(m) = merged {
                            code[i] = Some(m);
                            lines[i] = lines[p1];
                            code[p1] = None;
                            lines[p1] = None;
                            stats.peepholes += 1;
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            // v3: branch inversion. `JumpIfFalse(t); Jump(u)` where `t` is the
            // instruction right after the jump: false goes to `t`, true runs
            // `Jump(u)`. Deleting the jump makes false fall through to `t`, so
            // the pair is exactly `JumpIfTrue(u)` (symmetric for JumpIfTrue).
            Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                if i + 1 < len && !targeted[i + 1] {
                    if let Some(Op::Jump(u)) = code[i + 1] {
                        // `u == i + 1` is a Jump self-loop: the taken branch
                        // would spin forever, and deleting it would change that.
                        if u as usize != i + 1 && next_live(&code, i + 2) == Some(t as usize) {
                            code[i] = Some(match op {
                                Op::JumpIfFalse(_) => Op::JumpIfTrue(u),
                                _ => Op::JumpIfFalse(u),
                            });
                            lines[i] = lines[i + 1];
                            code[i + 1] = None;
                            lines[i + 1] = None;
                            stats.peepholes += 1;
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            // v3: `x + 0`, `x - 0`, `x * 1`, `x | 0`, `x ^ 0`, `x << 0`,
            // `x >> 0`, `x & -1` when `x` is proven int, plus strength reduction
            // `x * 2^k -> x << k` (exact for two's-complement wrapping i64).
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr => {
                if i > 0 && !targeted[i] && !targeted[i - 1] {
                    if let Some(Op::Const(k)) = code[i - 1] {
                        let konst_int = chunk.consts.get(k as usize).and_then(|v| v.as_int());
                        let ident = match op {
                            Op::Add | Op::Sub | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => {
                                konst_int == Some(0)
                            }
                            Op::Mul => konst_int == Some(1),
                            Op::BitAnd => konst_int == Some(-1),
                            _ => false,
                        };
                        let pushed_here = slot_type(&types, i, 0)
                            .map_or(false, |s| s.konst == Some((i - 1, k)));
                        let lhs_int =
                            slot_type(&types, i, 1).map_or(false, |s| s.ty == Ty::Int);
                        if ident && pushed_here && lhs_int {
                            code[i - 1] = None;
                            lines[i - 1] = None;
                            code[i] = None;
                            lines[i] = None;
                            stats.folded += 1;
                            changed = true;
                            continue;
                        }
                        if matches!(op, Op::Mul) && pushed_here && lhs_int {
                            if let Some(v) = konst_int {
                                if v > 1 && (v as u64).is_power_of_two() {
                                    let shift = (v as u64).trailing_zeros() as i64;
                                    let sk = intern_const(&mut chunk.consts, &Value::Int(shift));
                                    code[i - 1] = Some(Op::Const(sk));
                                    code[i] = Some(Op::Shl);
                                    stats.folded += 1;
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            // v3: `Const(target); Const(idx); GetIndex` -> `Const(element)`.
            Op::GetIndex => {
                if i >= 2 && !targeted[i] && !targeted[i - 1] && !targeted[i - 2] {
                    if let (Some(Op::Const(ka)), Some(Op::Const(kb))) = (code[i - 2], code[i - 1]) {
                        let folded = match (
                            chunk.consts.get(ka as usize),
                            chunk.consts.get(kb as usize),
                        ) {
                            (Some(target), Some(idx)) => fold_get_index(target, idx),
                            _ => None,
                        };
                        if let Some(v) = folded {
                            let k = intern_const(&mut chunk.consts, &v);
                            code[i] = Some(Op::Const(k));
                            code[i - 1] = None;
                            lines[i - 1] = None;
                            code[i - 2] = None;
                            lines[i - 2] = None;
                            stats.folded += 1;
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            // Jump(t) to the immediately following instruction -> delete.
            Op::Jump(t) => {
                if t as usize == i + 1 || next_live(&code, i + 1) == Some(t as usize) {
                    code[i] = None;
                    lines[i] = None;
                    stats.peepholes += 1;
                    changed = true;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }

    // ---- Phase 3: compact holes + remap jump targets ------------------------
    if code.iter().any(|o| o.is_none()) {
        let keep: Vec<bool> = code.iter().map(|o| o.is_some()).collect();
        let (new_code, new_lines) = compact(&code, &lines, &keep);
        chunk.code = new_code;
        chunk.lines = new_lines;
        changed = true;
    } else if changed {
        // In-place rewrites (e.g. `Mul 2^k -> Shl k`) leave no holes, so write
        // the rewritten stream back to `chunk` directly.
        chunk.code = code.into_iter().map(|o| o.expect("no holes")).collect();
        chunk.lines = lines.into_iter().map(|l| l.unwrap_or(0)).collect();
    }

    // ---- Phase 4: dead code elimination ------------------------------------
    let clen = chunk.code.len();
    if clen > 0 {
        let mut reach = vec![false; clen];
        let mut stack: Vec<usize> = vec![0];
        while let Some(idx) = stack.pop() {
            if idx >= clen || reach[idx] {
                continue;
            }
            reach[idx] = true;
            match chunk.code[idx] {
                Op::Jump(t) => {
                    let ti = t as usize;
                    if ti < clen {
                        stack.push(ti);
                    }
                }
                Op::Return => {}
                Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                    if idx + 1 < clen {
                        stack.push(idx + 1);
                    }
                    let ti = t as usize;
                    if ti < clen {
                        stack.push(ti);
                    }
                }
                // A try body falls through; its catch block is entered from
                // the handler unwind, so both successors are reachable.
                Op::Try(t) => {
                    if idx + 1 < clen {
                        stack.push(idx + 1);
                    }
                    let ti = t as usize;
                    if ti < clen {
                        stack.push(ti);
                    }
                }
                _ => {
                    if idx + 1 < clen {
                        stack.push(idx + 1);
                    }
                }
            }
        }
        let dead = reach.iter().filter(|&&r| !r).count();
        if dead > 0 {
            let mut map = vec![0u32; clen + 1];
            let mut acc = 0u32;
            for j in 0..clen {
                map[j] = acc;
                if reach[j] {
                    acc += 1;
                }
            }
            map[clen] = acc;
            let new_len = acc as usize;
            let mut new_code: Vec<Op> = Vec::with_capacity(new_len);
            let mut new_lines: Vec<u32> = Vec::with_capacity(new_len);
            for j in 0..clen {
                if reach[j] {
                    let op = chunk.code[j];
                    let mapped = match op {
                        Op::Jump(t) => Op::Jump(map_target(t, &map, clen, new_len)),
                        Op::JumpIfFalse(t) => {
                            Op::JumpIfFalse(map_target(t, &map, clen, new_len))
                        }
                        Op::JumpIfTrue(t) => {
                            Op::JumpIfTrue(map_target(t, &map, clen, new_len))
                        }
                        Op::Try(t) => Op::Try(map_target(t, &map, clen, new_len)),
                        other => other,
                    };
                    new_code.push(mapped);
                    new_lines.push(chunk.lines.get(j).copied().unwrap_or(0));
                }
            }
            chunk.code = new_code;
            chunk.lines = new_lines;
            stats.dead_removed += dead;
            changed = true;
        }
    }

    changed
}

// ---------------------------------------------------------------------------
// Helpers: index mapping / compaction / threading
// ---------------------------------------------------------------------------

/// Map an old jump target through `map` (`map[j]` = number of surviving
/// instructions strictly before old index `j`). A deleted target therefore
/// resolves to the next surviving instruction; anything at or past the old end
/// maps to the new end of the chunk.
fn map_target(t: u32, map: &[u32], old_len: usize, new_len: usize) -> u32 {
    let ti = t as usize;
    if ti >= old_len {
        new_len as u32
    } else {
        map[ti]
    }
}

/// Compact `code`/`lines` keeping only indices with `keep[j] == true`,
/// remapping every jump target. Returns `(new_code, new_lines)`.
fn compact(code: &[Option<Op>], lines: &[Option<u32>], keep: &[bool]) -> (Vec<Op>, Vec<u32>) {
    let old_len = code.len();
    let mut map = vec![0u32; old_len + 1];
    let mut acc = 0u32;
    for j in 0..old_len {
        map[j] = acc;
        if keep[j] {
            acc += 1;
        }
    }
    map[old_len] = acc;
    let new_len = acc as usize;
    let mut new_code: Vec<Op> = Vec::with_capacity(new_len);
    let mut new_lines: Vec<u32> = Vec::with_capacity(new_len);
    for j in 0..old_len {
        if keep[j] {
            if let Some(op) = code[j] {
                let mapped = match op {
                    Op::Jump(t) => Op::Jump(map_target(t, &map, old_len, new_len)),
                    Op::JumpIfFalse(t) => {
                        Op::JumpIfFalse(map_target(t, &map, old_len, new_len))
                    }
                    Op::JumpIfTrue(t) => Op::JumpIfTrue(map_target(t, &map, old_len, new_len)),
                    Op::Try(t) => Op::Try(map_target(t, &map, old_len, new_len)),
                    other => other,
                };
                new_code.push(mapped);
                new_lines.push(lines[j].unwrap_or(0));
            }
        }
    }
    (new_code, new_lines)
}

/// Follow a chain of unconditional `Jump`s starting at `t0`. Self-loops stop
/// the walk; cycles fall back to the original target (bounded iterations).
fn resolve_chain(code: &[Op], t0: u32) -> u32 {
    let n = code.len() as u32;
    let mut t = t0;
    let mut steps = 0u32;
    let limit = n.saturating_add(1);
    while t < n {
        match code[t as usize] {
            Op::Jump(u) if u != t => {
                t = u;
                steps += 1;
                if steps > limit {
                    return t0; // cycle guard: leave the jump untouched
                }
            }
            _ => return t,
        }
    }
    t
}

/// First index `>= from` whose slot is still live (`Some`).
fn next_live(code: &[Option<Op>], from: usize) -> Option<usize> {
    let mut j = from;
    while j < code.len() {
        if code[j].is_some() {
            return Some(j);
        }
        j += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Abstract stack types and local liveness (v3 passes)
// ---------------------------------------------------------------------------

/// Abstract value type for the symbolic stack. Only the distinctions the
/// identities need are tracked precisely (`Int`, `Bool`, `Str`); everything
/// else is an approximation that can only make a rewrite *less* likely.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    Nil,
    Bool,
    Int,
    Float,
    Str,
    Array,
    Map,
    Range,
    Function,
    Unknown,
}

fn ty_of_value(v: &Value) -> Ty {
    if v.is_nil() {
        Ty::Nil
    } else if v.as_bool().is_some() {
        Ty::Bool
    } else if v.as_int().is_some() {
        Ty::Int
    } else if v.as_float().is_some() {
        Ty::Float
    } else if v.as_str_ref().is_some() {
        Ty::Str
    } else if v.as_array_cell().is_some() {
        Ty::Array
    } else if v.as_map_cell().is_some() {
        Ty::Map
    } else if v.as_range().is_some() {
        Ty::Range
    } else {
        Ty::Function
    }
}

fn is_num(t: Ty) -> bool {
    t == Ty::Int || t == Ty::Float
}

/// Result type of `a + b` on the success path (mirrors `vm::add_values`).
fn ty_add(a: Ty, b: Ty) -> Ty {
    if a == Ty::Str || b == Ty::Str {
        Ty::Str
    } else if a == Ty::Int && b == Ty::Int {
        Ty::Int
    } else if is_num(a) && is_num(b) {
        Ty::Float
    } else {
        Ty::Unknown
    }
}

/// Result type of `a - b`, `a * b` and `a / b` (only ints and floats work).
fn ty_arith(a: Ty, b: Ty) -> Ty {
    if a == Ty::Int && b == Ty::Int {
        Ty::Int
    } else if is_num(a) && is_num(b) {
        Ty::Float
    } else {
        Ty::Unknown
    }
}

/// One abstract stack slot: the type plus, when the slot still holds exactly
/// the value pushed by a `Const` instruction, that instruction's index and
/// constant index (used to delete the push when an identity consumes it).
#[derive(Clone, Copy)]
struct ASlot {
    ty: Ty,
    konst: Option<(usize, u32)>,
}

impl ASlot {
    fn unknown() -> ASlot {
        ASlot {
            ty: Ty::Unknown,
            konst: None,
        }
    }

    fn of(ty: Ty) -> ASlot {
        ASlot { ty, konst: None }
    }
}

fn pop_slot(stack: &mut Vec<ASlot>) -> ASlot {
    stack.pop().unwrap_or_else(ASlot::unknown)
}

/// Symbolic stack before every instruction, following the chunk's linear
/// fall-through structure. Every jump target (and try handler) is a join
/// point: the incoming stack is modelled as "nothing known" (everything below
/// is `Unknown`), which is a sound over-approximation. `None` marks
/// instructions reachable only through a jump, a handler, or after an
/// unconditional transfer.
fn abstract_stack_types(chunk: &Chunk, targeted: &[bool]) -> Vec<Option<Vec<ASlot>>> {
    let code = &chunk.code;
    let n = code.len();
    let mut before: Vec<Option<Vec<ASlot>>> = vec![None; n];
    let mut stack: Vec<ASlot> = Vec::new();
    // Types of frame locals established by writes earlier in the same block.
    // Cleared at every join point, which keeps the facts path-exact.
    let mut locals: Vec<Ty> = vec![Ty::Unknown; chunk.nlocals as usize];
    let mut linear = true;
    for i in 0..n {
        if targeted[i] {
            stack.clear();
            locals.iter_mut().for_each(|t| *t = Ty::Unknown);
            linear = true;
        }
        if !linear {
            continue;
        }
        before[i] = Some(stack.clone());
        match code[i] {
            Op::Const(k) => {
                let ty = chunk
                    .consts
                    .get(k as usize)
                    .map(ty_of_value)
                    .unwrap_or(Ty::Unknown);
                stack.push(ASlot {
                    ty,
                    konst: Some((i, k)),
                });
            }
            Op::Pop => {
                stack.pop();
            }
            Op::True | Op::False => stack.push(ASlot::of(Ty::Bool)),
            Op::Nil => stack.push(ASlot::of(Ty::Nil)),
            Op::GetGlobal(_) => stack.push(ASlot::unknown()),
            Op::GetLocal(s) => {
                let ty = locals.get(s as usize).copied().unwrap_or(Ty::Unknown);
                stack.push(ASlot::of(ty));
            }
            Op::SetGlobal(_) => {
                stack.pop();
            }
            Op::SetLocal(s) => {
                let v = pop_slot(&mut stack);
                if let Some(slot) = locals.get_mut(s as usize) {
                    *slot = v.ty;
                }
            }
            Op::Add => {
                let b = pop_slot(&mut stack);
                let a = pop_slot(&mut stack);
                stack.push(ASlot::of(ty_add(a.ty, b.ty)));
            }
            Op::Sub | Op::Mul | Op::Div => {
                let b = pop_slot(&mut stack);
                let a = pop_slot(&mut stack);
                stack.push(ASlot::of(ty_arith(a.ty, b.ty)));
            }
            Op::Mod => {
                let b = pop_slot(&mut stack);
                let a = pop_slot(&mut stack);
                stack.push(ASlot::of(ty_arith(a.ty, b.ty)));
            }
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => {
                let b = pop_slot(&mut stack);
                let a = pop_slot(&mut stack);
                stack.push(ASlot::of(if a.ty == Ty::Int && b.ty == Ty::Int {
                    Ty::Int
                } else {
                    Ty::Unknown
                }));
            }
            Op::BitNot => {
                let a = pop_slot(&mut stack);
                stack.push(ASlot::of(if a.ty == Ty::Int {
                    Ty::Int
                } else {
                    Ty::Unknown
                }));
            }
            Op::Neg => {
                let a = pop_slot(&mut stack);
                stack.push(ASlot::of(match a.ty {
                    Ty::Int => Ty::Int,
                    Ty::Float => Ty::Float,
                    _ => Ty::Unknown,
                }));
            }
            Op::Not => {
                stack.pop();
                stack.push(ASlot::of(Ty::Bool));
            }
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                stack.pop();
                stack.pop();
                stack.push(ASlot::of(Ty::Bool));
            }
            Op::Jump(_) => linear = false,
            Op::JumpIfFalse(_) | Op::JumpIfTrue(_) => {
                stack.pop();
            }
            Op::Call(argc) => {
                for _ in 0..=argc {
                    stack.pop();
                }
                stack.push(ASlot::unknown());
            }
            Op::Return => linear = false,
            Op::MakeArray(n) => {
                for _ in 0..n {
                    stack.pop();
                }
                stack.push(ASlot::of(Ty::Array));
            }
            Op::MakeRange => {
                stack.pop();
                stack.pop();
                stack.push(ASlot::of(Ty::Range));
            }
            Op::GetIndex => {
                stack.pop();
                stack.pop();
                stack.push(ASlot::unknown());
            }
            Op::SetIndex => {
                stack.pop();
                stack.pop();
                stack.pop();
                stack.push(ASlot::unknown());
            }
            Op::IterLen => {
                stack.pop();
                stack.push(ASlot::of(Ty::Int));
            }
            Op::IterGet => {
                stack.pop();
                stack.pop();
                stack.push(ASlot::unknown());
            }
            Op::Dup => {
                let top = stack.last().copied().unwrap_or_else(ASlot::unknown);
                stack.push(top);
            }
            Op::MakeClosure(_, _) => stack.push(ASlot::of(Ty::Function)),
            Op::UnpackArray(n) => {
                stack.pop();
                for _ in 0..n {
                    stack.push(ASlot::unknown());
                }
            }
            Op::UnpackMap(k) => {
                stack.pop();
                let count = chunk
                    .consts
                    .get(k as usize)
                    .and_then(|v| v.as_array_cell())
                    .map(|c| c.borrow().len())
                    .unwrap_or(0);
                for _ in 0..count {
                    stack.push(ASlot::unknown());
                }
            }
            Op::Try(_) | Op::EndTry => {}
            Op::Throw => {
                stack.pop();
                linear = false;
            }
        }
    }
    before
}

/// Type of the stack slot `from_top` (0 = top) before instruction `i`, when
/// known.
fn slot_type(types: &[Option<Vec<ASlot>>], i: usize, from_top: usize) -> Option<ASlot> {
    let stack = types.get(i)?.as_ref()?;
    if stack.len() > from_top {
        Some(stack[stack.len() - 1 - from_top])
    } else {
        None
    }
}

/// Successors of instruction `i` in the chunk's control-flow graph
/// (`usize::MAX` = none). `Try` has both a fall-through edge and its handler.
fn successors(code: &[Op], i: usize) -> [usize; 2] {
    let n = code.len();
    let mut out = [usize::MAX; 2];
    match code[i] {
        Op::Jump(t) => {
            if (t as usize) < n {
                out[0] = t as usize;
            }
        }
        Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::Try(t) => {
            if i + 1 < n {
                out[0] = i + 1;
            }
            if (t as usize) < n {
                out[1] = t as usize;
            }
        }
        Op::Return => {}
        _ => {
            if i + 1 < n {
                out[0] = i + 1;
            }
        }
    }
    out
}

/// Bitset liveness of frame locals: for every instruction, the set of slots
/// that may be read on some path before being overwritten (backward dataflow
/// over the CFG; `SetLocal` kills, `GetLocal` generates).
fn local_liveness(code: &[Op], nlocals: u16) -> Vec<Vec<u64>> {
    let n = code.len();
    let words = (nlocals as usize + 63) / 64;
    if n == 0 || words == 0 {
        return vec![Vec::new(); n];
    }
    let mut live_in = vec![0u64; n * words];
    loop {
        let mut changed = false;
        for i in (0..n).rev() {
            let mut next = vec![0u64; words];
            for s in successors(code, i) {
                if s != usize::MAX {
                    for w in 0..words {
                        next[w] |= live_in[s * words + w];
                    }
                }
            }
            match code[i] {
                Op::GetLocal(slot) => {
                    let s = slot as usize;
                    if s < nlocals as usize {
                        next[s / 64] |= 1 << (s % 64);
                    }
                }
                Op::SetLocal(slot) => {
                    let s = slot as usize;
                    if s < nlocals as usize {
                        next[s / 64] &= !(1 << (s % 64));
                    }
                }
                _ => {}
            }
            let dst = &mut live_in[i * words..(i + 1) * words];
            if dst != next.as_slice() {
                dst.copy_from_slice(&next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (0..n)
        .map(|i| {
            let mut out = vec![0u64; words];
            for s in successors(code, i) {
                if s != usize::MAX {
                    for w in 0..words {
                        out[w] |= live_in[s * words + w];
                    }
                }
            }
            out
        })
        .collect()
}

fn local_is_live(out: &[u64], slot: u16) -> bool {
    let s = slot as usize;
    out.get(s / 64).map_or(false, |w| (w >> (s % 64)) & 1 == 1)
}

// ---------------------------------------------------------------------------
// Constant folding — mirrors vm.rs semantics exactly
// ---------------------------------------------------------------------------

fn binary_of(op: Option<Op>) -> Option<Op> {
    match op {
        Some(o) if is_binary(o) => Some(o),
        _ => None,
    }
}

fn is_binary(op: Op) -> bool {
    matches!(
        op,
        Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Eq
            | Op::Ne
            | Op::Lt
            | Op::Le
            | Op::Gt
            | Op::Ge
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
    )
}

fn fold_neg(v: &Value) -> Option<Value> {
    if let Some(i) = v.as_int() {
        Some(Value::Int(i.wrapping_neg()))
    } else if let Some(f) = v.as_float() {
        Some(Value::Float(-f))
    } else {
        None
    }
}

/// Compute `a <op> b` at compile time using the VM's exact arithmetic.
/// Returns `None` whenever the runtime would raise an error (division or
/// modulo by zero, division overflow, incompatible operand types) or when the
/// result cannot be represented as a constant — in those cases the original
/// instruction sequence is preserved so the runtime behavior is unchanged.
fn fold_binary(op: Op, a: &Value, b: &Value) -> Option<Value> {
    let ta = a.type_name();
    let tb = b.type_name();
    let num = |t: &str| t == "int" || t == "float";

    match op {
        Op::Add => {
            if ta == "int" && tb == "int" {
                Some(Value::Int(a.as_int()?.wrapping_add(b.as_int()?)))
            } else if num(ta) && num(tb) {
                Some(Value::Float(a.as_num()? + b.as_num()?))
            } else if ta == "string" || tb == "string" {
                // VM: (Str(x), y) -> format!("{}{}", x, y.display())
                //     (x, Str(y)) -> format!("{}{}", x.display(), y)
                let scalar = |t: &str| matches!(t, "int" | "float" | "string" | "bool" | "nil");
                if !scalar(ta) || !scalar(tb) {
                    return None;
                }
                let sa = match a.as_str() {
                    Some(s) => s.to_string(),
                    None => a.display(),
                };
                let sb = match b.as_str() {
                    Some(s) => s.to_string(),
                    None => b.display(),
                };
                Some(Value::Str(Rc::new(format!("{}{}", sa, sb))))
            } else {
                None
            }
        }
        Op::Sub => {
            if ta == "int" && tb == "int" {
                Some(Value::Int(a.as_int()?.wrapping_sub(b.as_int()?)))
            } else if num(ta) && num(tb) {
                Some(Value::Float(a.as_num()? - b.as_num()?))
            } else {
                None
            }
        }
        Op::Mul => {
            if ta == "int" && tb == "int" {
                Some(Value::Int(a.as_int()?.wrapping_mul(b.as_int()?)))
            } else if num(ta) && num(tb) {
                Some(Value::Float(a.as_num()? * b.as_num()?))
            } else {
                None
            }
        }
        Op::Div => {
            if ta == "int" && tb == "int" {
                let x = a.as_int()?;
                let y = b.as_int()?;
                if y == 0 {
                    return None; // runtime error: division by zero
                }
                x.checked_div(y).map(Value::Int) // None => "division overflow"
            } else if num(ta) && num(tb) {
                Some(Value::Float(a.as_num()? / b.as_num()?))
            } else {
                None
            }
        }
        Op::Mod => {
            if ta == "int" && tb == "int" {
                let x = a.as_int()?;
                let y = b.as_int()?;
                if y == 0 {
                    return None; // runtime error: modulo by zero
                }
                Some(Value::Int(x.wrapping_rem(y)))
            } else if num(ta) && num(tb) {
                // Float remainder (Rust `%`), exactly like the VM.
                Some(Value::Float(a.as_num()? % b.as_num()?))
            } else {
                None // runtime error "cannot mod ..."
            }
        }
        Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => {
            if ta == "int" && tb == "int" {
                let x = a.as_int()?;
                let y = b.as_int()?;
                Some(Value::Int(match op {
                    Op::BitAnd => x & y,
                    Op::BitOr => x | y,
                    Op::BitXor => x ^ y,
                    Op::Shl => x.wrapping_shl(y as u32),
                    _ => x.wrapping_shr(y as u32),
                }))
            } else {
                None // runtime error: bitwise ops require ints
            }
        }
        Op::Eq | Op::Ne => {
            // Arrays compare by deep contents / shared identity; never fold.
            if ta == "array" || tb == "array" {
                return None;
            }
            let eq = a.eq_value(b);
            let result = if matches!(op, Op::Ne) { !eq } else { eq };
            Some(Value::Bool(result))
        }
        Op::Lt | Op::Le | Op::Gt | Op::Ge => {
            let ord = match (ta, tb) {
                ("int", "int") => a.as_int()?.cmp(&b.as_int()?),
                ("float", "float") => a
                    .as_float()?
                    .partial_cmp(&b.as_float()?)
                    .unwrap_or(Ordering::Equal),
                ("int", "float") => (a.as_int()? as f64)
                    .partial_cmp(&b.as_float()?)
                    .unwrap_or(Ordering::Equal),
                ("float", "int") => a
                    .as_float()?
                    .partial_cmp(&(b.as_int()? as f64))
                    .unwrap_or(Ordering::Equal),
                ("string", "string") => {
                    let sa = a.as_str()?;
                    let sb = b.as_str()?;
                    sa.as_str().cmp(sb.as_str())
                }
                _ => return None, // runtime error: cannot compare
            };
            let result = match op {
                Op::Lt => ord == Ordering::Less,
                Op::Le => ord == Ordering::Less || ord == Ordering::Equal,
                Op::Gt => ord == Ordering::Greater,
                _ => ord == Ordering::Greater || ord == Ordering::Equal, // Ge
            };
            Some(Value::Bool(result))
        }
        _ => None,
    }
}

/// Compile-time `target[idx]` following the VM's exact `get_index` rules.
/// Only immutable targets are folded (strings and ranges): arrays and maps are
/// shared mutable cells whose run-time contents may differ from the
/// compile-time snapshot, so folding them could change behavior once they are
/// mutated. Every case the VM would reject (non-int index, index out of range,
/// non-indexable target) returns `None`, keeping the runtime error intact.
fn fold_get_index(target: &Value, idx: &Value) -> Option<Value> {
    let i = idx.as_int()?;
    if let Some(s) = target.as_str_ref() {
        if s.is_ascii() {
            let count = s.len() as i64;
            let mut ii = i;
            if ii < 0 {
                ii += count;
            }
            if ii < 0 || ii >= count {
                return None;
            }
            let b = s.as_bytes()[ii as usize];
            return Some(Value::Str(Rc::new((b as char).to_string())));
        }
        let count = s.chars().count() as i64;
        let mut ii = i;
        if ii < 0 {
            ii += count;
        }
        if ii < 0 || ii >= count {
            return None;
        }
        return Some(Value::Str(Rc::new(
            s.chars().nth(ii as usize).unwrap().to_string(),
        )));
    }
    if let Some((a, b)) = target.as_range() {
        let len = (b - a).max(0);
        let mut ii = i;
        if ii < 0 {
            ii += len;
        }
        if ii < 0 || ii >= len {
            return None;
        }
        return Some(Value::Int(a + ii));
    }
    None
}

/// Strict constant equality for the constant pool (same rules as the
/// compiler's `const_eq`: `Int(1)` and `Float(1.0)` stay distinct, floats
/// compare by bit pattern).
fn const_same(a: &Value, b: &Value) -> bool {
    if a.type_name() != b.type_name() {
        return false;
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (a.as_float(), b.as_float()) {
        return x.to_bits() == y.to_bits();
    }
    if let (Some(x), Some(y)) = (a.as_str(), b.as_str()) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (a.as_bool(), b.as_bool()) {
        return x == y;
    }
    if a.is_nil() && b.is_nil() {
        return true;
    }
    if let (Some((a1, b1)), Some((a2, b2))) = (a.as_range(), b.as_range()) {
        return a1 == a2 && b1 == b2;
    }
    if let (Some(x), Some(y)) = (a.as_function(), b.as_function()) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (a.as_builtin(), b.as_builtin()) {
        return x == y;
    }
    false
}

/// Add `v` to the constant pool (reusing an identical existing entry) and
/// return its index.
fn intern_const(consts: &mut Vec<Value>, v: &Value) -> u32 {
    for (i, c) in consts.iter().enumerate() {
        if const_same(c, v) {
            return i as u32;
        }
    }
    consts.push(v.clone());
    (consts.len() - 1) as u32
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::disassemble;
    use crate::{compiler, lexer, parser};

    fn compile(src: &str) -> Program {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse_program(tokens).expect("parse");
        compiler::compile(&stmts).expect("compile")
    }

    fn opt_src(src: &str) -> (Program, OptStats) {
        let mut p = compile(src);
        let s = optimize(&mut p);
        (p, s)
    }

    fn make_chunk(code: Vec<Op>, consts: Vec<Value>) -> Chunk {
        let n = code.len();
        Chunk {
            name: "t".into(),
            arity: 0,
            nlocals: 0,
            code,
            consts,
            lines: (1..=n as u32).collect(),
        }
    }

    fn has_const_int(p: &Program, v: i64) -> bool {
        p.chunks
            .iter()
            .any(|c| c.consts.iter().any(|x| x.as_int() == Some(v)))
    }

    fn has_const_float_bits(p: &Program, v: f64) -> bool {
        p.chunks.iter().any(|c| {
            c.consts
                .iter()
                .any(|x| x.as_float().map(|f| f.to_bits()) == Some(v.to_bits()))
        })
    }

    fn has_const_str(p: &Program, v: &str) -> bool {
        p.chunks
            .iter()
            .any(|c| c.consts.iter().any(|x| x.as_str().map(|s| s.as_str() == v) == Some(true)))
    }

    fn has_const_bool(p: &Program, v: bool) -> bool {
        p.chunks
            .iter()
            .any(|c| c.consts.iter().any(|x| x.as_bool() == Some(v)))
    }

    fn chunk0_has(p: &Program, pred: impl Fn(Op) -> bool) -> bool {
        p.chunks[0].code.iter().any(|&o| pred(o))
    }

    // ---- constant folding -------------------------------------------------

    #[test]
    fn fold_arithmetic_precedence() {
        let (p, s) = opt_src("let x = 1 + 2 * 3;");
        assert_eq!(s.folded, 2, "expected 2 folds, got {:?}", s);
        assert!(has_const_int(&p, 7), "const 7 missing");
        assert!(p.chunks[0].consts.iter().any(|c| c.as_int() == Some(7)));
        assert!(!chunk0_has(&p, |o| matches!(o, Op::Add | Op::Mul)));
        let d = disassemble(&p);
        assert!(d.contains("; 7"), "disasm: {}", d);
    }

    #[test]
    fn fold_wrapping_int_arithmetic() {
        let (p, _) = opt_src("let a = 9223372036854775807 + 1; let b = -9223372036854775807 - 2; let c = 9223372036854775807 * 2;");
        assert!(has_const_int(&p, i64::MIN), "i64::MIN wrap missing");
        assert!(has_const_int(&p, i64::MAX), "i64::MAX present from literal");
        // -9223372036854775807 - 2 wraps to 9223372036854775807
        let d = disassemble(&p);
        assert!(d.contains("-9223372036854775808"), "disasm: {}", d);
        assert!(!chunk0_has(&p, |o| matches!(o, Op::Add | Op::Sub | Op::Mul)));
    }

    #[test]
    fn fold_div_mod_int_truncation() {
        let (p, _) = opt_src("let a = 10 / 3; let b = -7 % 3; let c = 7 % -3; let d = -7 / 2;");
        assert!(has_const_int(&p, 3));
        assert!(has_const_int(&p, -1));
        assert!(has_const_int(&p, 1));
        assert!(has_const_int(&p, -3));
        assert!(!chunk0_has(&p, |o| matches!(o, Op::Div | Op::Mod)));
    }

    #[test]
    fn div_and_mod_by_zero_not_folded() {
        for src in ["let x = 1 / 0;", "let x = 5 % 0;"] {
            let (p, _) = opt_src(src);
            assert!(chunk0_has(&p, |o| matches!(o, Op::Div | Op::Mod)), "src: {}", src);
        }
    }

    #[test]
    fn int_div_overflow_not_folded() {
        let (p, _) = opt_src("let x = (-9223372036854775807 - 1) / -1;");
        assert!(chunk0_has(&p, |o| matches!(o, Op::Div)), "overflow div must remain");
        assert!(has_const_int(&p, i64::MIN), "operand should still fold to MIN");
    }

    #[test]
    fn fold_float_and_coercion() {
        let (p, _) = opt_src("let a = 2.5 + 1.5; let b = 1 + 2.5; let c = 10.0 / 4; let d = 5 / 2.0;");
        assert!(has_const_float_bits(&p, 4.0));
        assert!(has_const_float_bits(&p, 3.5));
        assert!(has_const_float_bits(&p, 2.5));
        assert!(!chunk0_has(&p, |o| matches!(o, Op::Add | Op::Div)));
    }

    #[test]
    fn fold_string_concat_via_display() {
        let (p, _) = opt_src(
            "let a = \"ab\" + \"cd\"; let b = \"n=\" + 5; let c = 2.5 + \"!\"; let d = 1 + \"x\";",
        );
        assert!(has_const_str(&p, "abcd"));
        assert!(has_const_str(&p, "n=5"));
        assert!(has_const_str(&p, "2.5!"));
        assert!(has_const_str(&p, "1x"));
        assert!(!chunk0_has(&p, |o| matches!(o, Op::Add)));
    }

    #[test]
    fn fold_comparisons_and_equality() {
        let (p, _) = opt_src(
            "let a = 1 < 2; let b = 1 == 1.0; let c = \"a\" < \"b\"; let d = 2 >= 3; let e = 1 != 2;",
        );
        assert!(has_const_bool(&p, true));
        assert!(has_const_bool(&p, false));
        assert!(!chunk0_has(&p, |o| matches!(
            o,
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge
        )));
    }

    #[test]
    fn incomparable_and_mismatched_ops_not_folded() {
        let (p, _) = opt_src("let a = 1 < \"a\"; let b = \"a\" - \"b\"; let c = \"a\" % 2; let d = true + 1;");
        assert!(chunk0_has(&p, |o| matches!(o, Op::Lt)));
        assert!(chunk0_has(&p, |o| matches!(o, Op::Sub)));
        assert!(chunk0_has(&p, |o| matches!(o, Op::Mod)));
        assert!(chunk0_has(&p, |o| matches!(o, Op::Add)));
    }

    #[test]
    fn fold_bitwise() {
        let (p, _) = opt_src(
            "let a = 6 & 3; let b = 6 | 3; let c = 6 ^ 3; let d = 1 << 4; let e = -16 >> 2; let f = ~5;",
        );
        assert!(has_const_int(&p, 2));
        assert!(has_const_int(&p, 7));
        assert!(has_const_int(&p, 5));
        assert!(has_const_int(&p, 16));
        assert!(has_const_int(&p, -4));
        assert!(has_const_int(&p, -6));
        assert!(!chunk0_has(&p, |o| matches!(
            o,
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::BitNot
        )));
    }

    #[test]
    fn fold_float_mod() {
        let (p, _) = opt_src("let a = 5.5 % 2.0; let b = 5 % 2.5; let c = -5.5 % 2;");
        assert!(has_const_float_bits(&p, 1.5));
        assert!(has_const_float_bits(&p, 0.0));
        assert!(has_const_float_bits(&p, -1.5));
        assert!(!chunk0_has(&p, |o| matches!(o, Op::Mod)));
    }

    #[test]
    fn fold_unary_neg_and_not() {
        let (p, _) = opt_src("let a = !true; let b = !false; let c = !nil; let d = -5; let e = -(1 + 2);");
        assert!(has_const_int(&p, -5));
        assert!(has_const_int(&p, -3));
        assert!(!chunk0_has(&p, |o| matches!(o, Op::Neg | Op::Not)));
        // !true -> False, !false -> True, !nil -> True
        assert!(p.chunks[0].code.iter().any(|o| matches!(o, Op::True)));
        assert!(p.chunks[0].code.iter().any(|o| matches!(o, Op::False)));
    }

    #[test]
    fn neg_on_non_number_not_folded() {
        let (p, _) = opt_src("let a = -nil;");
        assert!(chunk0_has(&p, |o| matches!(o, Op::Neg)));
    }

    // ---- peephole ----------------------------------------------------------

    #[test]
    fn peephole_dead_pairs_direct_chunk() {
        let mut c = make_chunk(
            vec![
                Op::True,
                Op::Pop,
                Op::Const(0),
                Op::Pop,
                Op::GetLocal(0),
                Op::SetLocal(0),
                Op::GetLocal(1),
                Op::Pop,
                Op::GetGlobal(0),
                Op::Pop,
                Op::Nil,
            ],
            vec![Value::Str(Rc::new("x".to_string()))],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 5, "stats: {:?}", s);
        assert_eq!(c.code.len(), 1);
        assert!(matches!(c.code[0], Op::Nil));
        assert_eq!(c.lines, vec![11], "line of surviving instruction kept");
    }

    #[test]
    fn peephole_getlocal_other_slot_kept() {
        let mut c = make_chunk(vec![Op::GetLocal(0), Op::SetLocal(1), Op::Nil], vec![]);
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 0);
        assert_eq!(c.code.len(), 3);
    }

    #[test]
    fn peephole_not_jump_merge() {
        // Not; JumpIfFalse(2) -> JumpIfTrue(remapped)
        let mut c = make_chunk(
            vec![
                Op::Not,
                Op::JumpIfFalse(2),
                Op::True,
                Op::Nil,
            ],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert!(s.peepholes >= 1);
        assert!(matches!(c.code[0], Op::JumpIfTrue(1)), "code: {:?}", c.code);
        assert_eq!(c.code.len(), 3);
        assert_eq!(c.lines.len(), c.code.len());

        // Not; JumpIfTrue(2) -> JumpIfFalse(remapped)
        let mut c2 = make_chunk(
            vec![
                Op::Not,
                Op::JumpIfTrue(2),
                Op::False,
                Op::Nil,
            ],
            vec![],
        );
        let s2 = optimize_chunk(&mut c2);
        assert!(s2.peepholes >= 1);
        assert!(
            matches!(c2.code[0], Op::JumpIfFalse(1)),
            "code: {:?}",
            c2.code
        );
    }

    #[test]
    fn peephole_jump_to_next_deleted() {
        let mut c = make_chunk(vec![Op::Jump(1), Op::Nil, Op::True], vec![]);
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 1);
        assert_eq!(c.code.len(), 2);
        assert!(matches!(c.code[0], Op::Nil));
        assert!(matches!(c.code[1], Op::True));
        assert_eq!(c.lines, vec![2, 3]);
    }

    #[test]
    fn jump_to_end_kept() {
        // Jump(code.len()) means "implicit return" — must not be deleted or
        // retargeted to garbage.
        let mut c = make_chunk(vec![Op::Jump(1)], vec![]);
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 1, "Jump(len) after last instr is fallthrough-equivalent here");
        assert!(c.code.is_empty());

        let mut c2 = make_chunk(vec![Op::JumpIfFalse(1), Op::Nil], vec![]);
        let s2 = optimize_chunk(&mut c2);
        assert_eq!(s2.peepholes, 0);
        assert_eq!(c2.code.len(), 2);
        assert!(matches!(c2.code[0], Op::JumpIfFalse(1)));
        assert!(matches!(c2.code[1], Op::Nil));
    }

    // ---- threading + DCE ----------------------------------------------------

    #[test]
    fn threading_and_dead_code() {
        let mut c = make_chunk(
            vec![
                Op::Jump(1),  // 0 -> 1 (a Jump to 3)
                Op::Jump(3),  // 1 -> 3
                Op::Pop,      // 2 unreachable
                Op::True,     // 3
            ],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.jumps_threaded, 1, "stats: {:?}", s);
        assert_eq!(s.dead_removed, 2, "stats: {:?}", s);
        assert_eq!(s.peepholes, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 1);
        assert!(matches!(c.code[0], Op::True));
        assert_eq!(c.lines, vec![4]);
    }

    #[test]
    fn jump_chain_retarget() {
        // Forward chain without deletion: JumpIfFalse(0) target trampoline.
        let mut c = make_chunk(
            vec![
                Op::JumpIfFalse(2), // 0: cond jump
                Op::Nil,            // 1
                Op::Jump(3),        // 2: trampoline -> 3
                Op::True,           // 3
                Op::Return,
            ],
            vec![],
        );
        // Keep the trampoline reachable (fallthrough from 1).
        let s = optimize_chunk(&mut c);
        assert!(s.jumps_threaded >= 1, "stats: {:?}", s);
        assert!(matches!(c.code[0], Op::JumpIfFalse(2)), "code: {:?}", c.code);
    }

    #[test]
    fn jump_cycle_guard() {
        // Two-Jump cycle: threading must not hang. The cycle collapses to a
        // single self-loop, which is the same infinite loop (no stack change,
        // no output) as the original trampoline pair.
        let mut c = make_chunk(vec![Op::Jump(1), Op::Jump(0)], vec![]);
        let _s = optimize_chunk(&mut c);
        assert_eq!(c.code.len(), 1, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::Jump(0)), "code: {:?}", c.code);
        assert_eq!(c.lines.len(), 1);
        // Idempotent on the canonical self-loop and stable.
        let s2 = optimize_chunk(&mut c);
        assert_eq!(s2, OptStats::default());
        assert_eq!(c.code.len(), 1);
        assert!(matches!(c.code[0], Op::Jump(0)));
    }

    #[test]
    fn dce_keeps_loop_and_both_branches() {
        let mut c = make_chunk(
            vec![
                Op::GetLocal(0),    // 0 (runtime condition: not a foldable constant)
                Op::JumpIfFalse(4), // 1 -> 4
                Op::True,           // 2
                Op::Jump(0),        // 3 back edge
                Op::Nil,            // 4
                Op::Return,         // 5
                Op::Pop,            // 6 dead
                Op::True,           // 7 dead
            ],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.dead_removed, 2, "stats: {:?}", s);
        assert_eq!(c.code.len(), 6);
        assert_eq!(c.lines.len(), 6);
        assert!(matches!(c.code[1], Op::JumpIfFalse(4)));
        assert!(matches!(c.code[3], Op::Jump(0)));
    }

    #[test]
    fn jump_target_remapped_after_deletion() {
        // Target index lands on a deleted instruction -> next surviving one.
        let mut c = make_chunk(
            vec![
                Op::JumpIfFalse(1), // 0
                Op::Const(0),       // 1: Const; Pop deleted
                Op::Pop,            // 2
                Op::Nil,            // 3
            ],
            vec![Value::Int(9)],
        );
        // Interior (2) is targeted? No: target is 1 (start of Const;Pop).
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 2);
        assert!(matches!(c.code[0], Op::JumpIfFalse(1)));
        assert!(matches!(c.code[1], Op::Nil));
        assert_eq!(c.lines, vec![1, 4]);
    }

    #[test]
    fn targeted_interior_blocks_rewrite() {
        // JumpIfFalse targets index 1 (the Pop inside Const;Pop) -> no delete.
        let mut c = make_chunk(
            vec![
                Op::Const(0),
                Op::Pop,
                Op::JumpIfFalse(1),
                Op::Nil,
            ],
            vec![Value::Int(1)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 0);
        assert_eq!(c.code.len(), 4);
        assert!(matches!(c.code[0], Op::Const(0)));
        assert!(matches!(c.code[1], Op::Pop));
    }

    // ---- idempotence / invariants -------------------------------------------

    fn assert_lines_parallel(p: &Program) {
        for ch in &p.chunks {
            assert_eq!(
                ch.lines.len(),
                ch.code.len(),
                "lines not parallel in chunk '{}'",
                ch.name
            );
        }
    }

    #[test]
    fn idempotent_on_self_test_suite() {
        let src = include_str!("../examples/tests.nova");
        let mut p = compile(src);
        let s1 = optimize(&mut p);
        assert!(s1.folded > 0, "expected folding on tests.nova: {:?}", s1);
        assert_lines_parallel(&p);
        let d1 = disassemble(&p);
        let s2 = optimize(&mut p);
        assert_eq!(s2, OptStats::default(), "second optimize did work: {:?}", s2);
        let d2 = disassemble(&p);
        assert_eq!(d1, d2, "optimizer is not idempotent on tests.nova");
    }

    #[test]
    fn idempotent_on_battery_programs() {
        let programs = [
            "let x = 1; x; print(x + 2 * 3);",
            "fn f(a) { a = a; a; return a + 1; } print(f(5));",
            "let i = 0; let s = 0; while i < 10 { if i == 3 { continue; } if i == 8 { break; } s += i; i += 1; } print(s);",
            "let a = [1, 2, 3]; a[0] += 5; print(a[-1], a[0] - 2, len(a));",
            "fn fib(n) { if n < 2 { return n; } return fib(n - 1) + fib(n - 2); } print(fib(8));",
            "print(!true, !nil, - -5, \"a\" + \"b\" + 1, 10 / 3, 10 % 3);",
            "let s = 0; for x in 0..10 { for y in 0..10 { if y > x { break; } s += x * y; } } print(s);",
        ];
        for src in programs {
            let mut p = compile(src);
            let _s1 = optimize(&mut p);
            assert_lines_parallel(&p);
            let d1 = disassemble(&p);
            let s2 = optimize(&mut p);
            assert_eq!(
                s2,
                OptStats::default(),
                "second pass did work on `{}`: {:?}",
                src,
                s2
            );
            assert_eq!(d1, disassemble(&p), "not idempotent on `{}`", src);
        }
    }

    #[test]
    fn lines_stay_parallel_on_examples() {
        let examples = [
            include_str!("../examples/arrays.nova"),
            include_str!("../examples/factorial.nova"),
            include_str!("../examples/fib.nova"),
            include_str!("../examples/fizzbuzz.nova"),
            include_str!("../examples/hello.nova"),
            include_str!("../examples/primes.nova"),
            include_str!("../examples/tests.nova"),
        ];
        for src in examples {
            let mut p = compile(src);
            optimize(&mut p);
            assert_lines_parallel(&p);
        }
    }

    #[test]
    fn folded_const_takes_last_line() {
        // Const(1)@5; Const(2)@6; Add@7 -> Const(3) takes line 7 (the line of
        // the last folded instruction), following instructions keep their lines.
        let mut c = make_chunk(
            vec![Op::Const(0), Op::Const(1), Op::Add, Op::Nil],
            vec![Value::Int(1), Value::Int(2)],
        );
        c.lines = vec![5, 6, 7, 8];
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 2);
        assert_eq!(c.lines, vec![7, 8], "folded const must take line of last folded op");
        assert!(matches!(c.code[0], Op::Const(k) if c.consts[k as usize].as_int() == Some(3)));
        assert!(matches!(c.code[1], Op::Nil));
    }

    fn assert_structural_invariants(p: &Program) {
        for ch in &p.chunks {
            assert_eq!(ch.lines.len(), ch.code.len(), "lines parallel '{}'", ch.name);
            let n = ch.code.len();
            for (ip, &op) in ch.code.iter().enumerate() {
                match op {
                    Op::Const(i) | Op::GetGlobal(i) | Op::SetGlobal(i) => {
                        assert!(
                            (i as usize) < ch.consts.len(),
                            "chunk '{}' ip {}: const index {} out of bounds (len {})",
                            ch.name,
                            ip,
                            i,
                            ch.consts.len()
                        );
                    }
                    Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                        assert!(
                            (t as usize) <= n,
                            "chunk '{}' ip {}: jump target {} beyond code len {}",
                            ch.name,
                            ip,
                            t,
                            n
                        );
                    }
                    _ => {}
                }
            }
            // DCE guarantee: every instruction in the chunk is reachable.
            if n > 0 {
                let mut reach = vec![false; n];
                let mut stack = vec![0usize];
                while let Some(idx) = stack.pop() {
                    if idx >= n || reach[idx] {
                        continue;
                    }
                    reach[idx] = true;
                    match ch.code[idx] {
                        Op::Jump(t) => {
                            if (t as usize) < n {
                                stack.push(t as usize);
                            }
                        }
                        Op::Return => {}
                        Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                            if idx + 1 < n {
                                stack.push(idx + 1);
                            }
                            if (t as usize) < n {
                                stack.push(t as usize);
                            }
                        }
                        _ => {
                            if idx + 1 < n {
                                stack.push(idx + 1);
                            }
                        }
                    }
                }
                for ip in 0..n {
                    assert!(
                        reach[ip],
                        "chunk '{}' still has unreachable instruction at {}: {:?}",
                        ch.name, ip, ch.code[ip]
                    );
                }
            }
            let _ = disassemble(p);
        }
    }

    #[test]
    fn structural_invariants_hold_on_examples() {
        let examples = [
            include_str!("../examples/arrays.nova"),
            include_str!("../examples/factorial.nova"),
            include_str!("../examples/fib.nova"),
            include_str!("../examples/fizzbuzz.nova"),
            include_str!("../examples/hello.nova"),
            include_str!("../examples/primes.nova"),
            include_str!("../examples/tests.nova"),
        ];
        for src in examples {
            let mut p = compile(src);
            optimize(&mut p);
            assert_structural_invariants(&p);
            // Second pass must be a no-op and preserve invariants.
            let s2 = optimize(&mut p);
            assert_eq!(s2, OptStats::default());
            assert_structural_invariants(&p);
        }
    }

    #[test]
    fn structural_invariants_hold_on_edge_programs() {
        let programs = [
            "fn first_break(n) { let i = 0; while i < n { if i == 2 { break; } i += 1; } } print(first_break(5));",
            "let j = 0; while j < 3 { j += 1; }",
            "let t = 0; for x in 0..6 { if x == 4 { break; } t += x; } print(t);",
            "fn dead(n) { if n > 0 { return 1; let z = 2; return z; } return 0; } print(dead(1), dead(-1));",
            "let a = [1, 2, 3]; a[0] += 10; a[-1] *= 2; print(a);",
        ];
        for src in programs {
            let mut p = compile(src);
            optimize(&mut p);
            assert_structural_invariants(&p);
            let s2 = optimize(&mut p);
            assert_eq!(s2, OptStats::default(), "not idempotent: {}", src);
        }
    }

    #[test]
    fn vm_error_preserved_after_optimize() {
        // Division by zero still errors with the identical message/line.
        let mut p = compile("print(1 / 0);");
        optimize(&mut p);
        let mut vm = crate::vm::VM::new();
        let err = vm.run_program(&p).expect_err("must error");
        assert!(
            err.contains("division by zero") && err.contains("line 1"),
            "err: {}",
            err
        );

        // Modulo by zero too.
        let mut p2 = compile("print(5 % 0);");
        optimize(&mut p2);
        let mut vm2 = crate::vm::VM::new();
        let err2 = vm2.run_program(&p2).expect_err("must error");
        assert!(err2.contains("modulo by zero"), "err: {}", err2);
    }

    #[test]
    fn try_catch_target_survives_optimization() {
        // Try/EndTry/Throw pass through folding, compaction and DCE with the
        // catch target remapped; the optimized program still catches.
        let (p, _) = opt_src(
            r#"
let out = "";
try {
    if true { throw "boom"; }
    out = "not reached";
} catch e {
    out = e + "!";
}
"#,
        );
        let mut vm = crate::vm::VM::new();
        vm.run_program(&p).expect("optimized program must run");
        assert_eq!(vm.globals().get("out").unwrap().display(), "boom!");
    }

    #[test]
    fn optimize_stats_are_zero_on_empty_chunk() {
        let mut c = make_chunk(vec![], vec![]);
        let s = optimize_chunk(&mut c);
        assert_eq!(s, OptStats::default());
        assert!(c.code.is_empty() && c.lines.is_empty());
    }

    // ---- v0.3 passes: constant branches, Const+Not, Dup;Pop ---------------

    #[test]
    fn true_jump_if_false_is_deleted() {
        // True; JumpIfFalse(t) never branches -> both instructions vanish.
        let mut c = make_chunk(
            vec![Op::True, Op::JumpIfFalse(3), Op::Nil, Op::True],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 2, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::Nil));
        assert!(matches!(c.code[1], Op::True));
        assert_eq!(c.lines, vec![3, 4]);
        // Idempotent.
        assert_eq!(optimize_chunk(&mut c), OptStats::default());
    }

    #[test]
    fn false_jump_if_false_becomes_jump() {
        // False; JumpIfFalse(3) always branches -> Jump(3); the skipped Nil is
        // dead and the jump lands on True -> Return.
        let mut c = make_chunk(
            vec![Op::False, Op::JumpIfFalse(3), Op::Nil, Op::True, Op::Return],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 1, "stats: {:?}", s);
        assert_eq!(s.dead_removed, 1, "Nil between jump and target dies: {:?}", s);
        assert_eq!(s.peepholes, 1, "jump-to-next removed: {:?}", s);
        assert_eq!(c.code.len(), 2, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::True));
        assert!(matches!(c.code[1], Op::Return));
        assert_eq!(c.lines, vec![4, 5]);
        assert_eq!(optimize_chunk(&mut c), OptStats::default());
    }

    #[test]
    fn true_jump_if_true_becomes_jump_and_false_jump_if_true_vanish() {
        // True; JumpIfTrue(2) -> Jump(2)
        let mut c = make_chunk(
            vec![Op::True, Op::JumpIfTrue(3), Op::Nil, Op::True, Op::Return],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert!(s.folded >= 1, "stats: {:?}", s);
        assert!(matches!(c.code[0], Op::True), "code: {:?}", c.code);
        assert_eq!(c.code.len(), 2, "code: {:?}", c.code);

        // False; JumpIfTrue(t) never branches -> both vanish
        let mut c2 = make_chunk(
            vec![Op::False, Op::JumpIfTrue(3), Op::Nil, Op::True],
            vec![],
        );
        let s2 = optimize_chunk(&mut c2);
        assert_eq!(s2.folded, 1, "stats: {:?}", s2);
        assert_eq!(c2.code.len(), 2, "code: {:?}", c2.code);
        assert!(matches!(c2.code[0], Op::Nil));
        assert!(matches!(c2.code[1], Op::True));
        assert_eq!(c2.lines, vec![3, 4]);

        // Nil is falsy: Nil; JumpIfTrue(t) vanishes, Nil; JumpIfFalse(t) -> Jump(t)
        let mut c3 = make_chunk(vec![Op::Nil, Op::JumpIfTrue(2), Op::True, Op::Nil], vec![]);
        let s3 = optimize_chunk(&mut c3);
        assert_eq!(s3.folded, 1, "stats: {:?}", s3);
        assert_eq!(c3.code.len(), 2, "code: {:?}", c3.code);
        // Nil; JumpIfFalse(2) -> Jump(2) -> lands on True, Nil.
        let mut c4 = make_chunk(vec![Op::Nil, Op::JumpIfFalse(2), Op::True, Op::Nil], vec![]);
        let s4 = optimize_chunk(&mut c4);
        assert_eq!(s4.folded, 1, "stats: {:?}", s4);
        assert_eq!(c4.code.len(), 2, "code: {:?}", c4.code);
        assert!(matches!(c4.code[0], Op::True));
        assert!(matches!(c4.code[1], Op::Nil));
        assert_eq!(c4.lines, vec![3, 4]);
    }

    #[test]
    fn const_values_fold_into_branches() {
        // Const(false); JumpIfFalse(3) -> Jump(3): the Nil between the branch
        // and its target dies, leaving True; Return.
        let mut c = make_chunk(
            vec![Op::Const(0), Op::JumpIfFalse(3), Op::Nil, Op::True, Op::Return],
            vec![Value::Bool(false)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 1, "stats: {:?}", s);
        assert_eq!(s.dead_removed, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 2, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::True));
        assert!(matches!(c.code[1], Op::Return));
        assert_eq!(c.lines, vec![4, 5]);

        // Const(1); JumpIfFalse(t) never branches.
        let mut c2 = make_chunk(
            vec![Op::Const(0), Op::JumpIfFalse(2), Op::Nil],
            vec![Value::Int(1)],
        );
        let s2 = optimize_chunk(&mut c2);
        assert_eq!(s2.folded, 1, "stats: {:?}", s2);
        assert_eq!(c2.code.len(), 1, "code: {:?}", c2.code);
        assert!(matches!(c2.code[0], Op::Nil));

        // Int 0 is falsy (VM truthiness), non-empty string truthy, empty string falsy.
        for (v, jif_taken) in [
            (Value::Int(0), true),
            (Value::Float(0.0), true),
            (Value::Str(Rc::new(String::new())), true),
            (Value::Str(Rc::new("x".to_string())), false),
            (Value::Int(-3), false),
        ] {
            // Falsy condition: jump to 3 (True; Return), Nil between dies.
            // Truthy condition: branch vanishes -> Nil; True; Return.
            let mut cj = make_chunk(
                vec![Op::Const(0), Op::JumpIfFalse(3), Op::Nil, Op::True, Op::Return],
                vec![v.clone()],
            );
            optimize_chunk(&mut cj);
            if jif_taken {
                assert_eq!(cj.code.len(), 2, "taken {:?}: {:?}", v, cj.code);
                assert!(matches!(cj.code[0], Op::True), "taken {:?}: {:?}", v, cj.code);
                assert!(matches!(cj.code[1], Op::Return), "taken {:?}: {:?}", v, cj.code);
            } else {
                assert_eq!(cj.code.len(), 3, "not taken {:?}: {:?}", v, cj.code);
                assert!(matches!(cj.code[0], Op::Nil), "not taken {:?}: {:?}", v, cj.code);
            }
        }

        // Const(true); JumpIfTrue(3) -> Jump(3) -> True; Return
        let mut c3 = make_chunk(
            vec![Op::Const(0), Op::JumpIfTrue(3), Op::Nil, Op::True, Op::Return],
            vec![Value::Bool(true)],
        );
        let s3 = optimize_chunk(&mut c3);
        assert_eq!(s3.folded, 1);
        assert_eq!(c3.code.len(), 2, "code: {:?}", c3.code);
        assert!(matches!(c3.code[0], Op::True));
    }

    #[test]
    fn const_not_folds_via_vm_truthiness() {
        let cases: &[(Value, bool)] = &[
            (Value::Bool(true), false),
            (Value::Bool(false), true),
            (Value::Nil, true),
            (Value::Int(0), true),
            (Value::Int(5), false),
            (Value::Float(0.5), false),
            (Value::Str(Rc::new(String::new())), true),
            (Value::Str(Rc::new("a".to_string())), false),
        ];
        for (v, expected) in cases {
            let mut c = make_chunk(vec![Op::Const(0), Op::Not, Op::Return], vec![v.clone()]);
            let s = optimize_chunk(&mut c);
            assert_eq!(s.folded, 1, "stats for {:?}: {:?}", v, s);
            assert_eq!(c.code.len(), 2, "code for {:?}: {:?}", v, c.code);
            match c.code[0] {
                Op::Const(k) => {
                    assert_eq!(
                        c.consts[k as usize].as_bool(),
                        Some(*expected),
                        "const-not {:?}",
                        v
                    );
                }
                other => panic!("expected Const for {:?}, got {:?}", v, other),
            }
            assert_eq!(c.lines, vec![2, 3]);
        }
    }

    #[test]
    fn dup_pop_is_removed() {
        let mut c = make_chunk(
            vec![Op::True, Op::Dup, Op::Pop, Op::Nil, Op::Return],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 3, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::True));
        assert!(matches!(c.code[1], Op::Nil));
        assert!(matches!(c.code[2], Op::Return));
        assert_eq!(c.lines, vec![1, 4, 5]);
        assert_eq!(optimize_chunk(&mut c), OptStats::default());

        // Interior Pop targeted by a jump: rewrite must not swallow it.
        let mut c2 = make_chunk(vec![Op::Dup, Op::Pop, Op::JumpIfFalse(1), Op::Nil], vec![]);
        let s2 = optimize_chunk(&mut c2);
        assert_eq!(s2.peepholes, 0, "stats: {:?}", s2);
        assert_eq!(c2.code.len(), 4, "code: {:?}", c2.code);
        assert!(matches!(c2.code[0], Op::Dup));
        assert!(matches!(c2.code[1], Op::Pop));
    }

    #[test]
    fn literal_false_condition_program_keeps_vm_behavior() {
        // `if false { ... }` body becomes unreachable and is pruned; a
        // following statement still runs and the disasm has no JumpIfFalse
        // for the literal branch.
        let (p, s) = opt_src("if false { print(\"never\"); } if true { print(\"yes\"); }");
        assert!(s.folded >= 2, "stats: {:?}", s);
        assert!(s.dead_removed >= 1, "stats: {:?}", s);
        let d = disassemble(&p);
        assert!(!d.contains("never"), "dead branch const should be pruned:\n{}", d);
        let mut vm = crate::vm::VM::new();
        vm.run_program(&p).expect("optimized program runs");
        // Second pass is a no-op.
        let mut p2 = compile("if false { print(\"never\"); } if true { print(\"yes\"); }");
        optimize(&mut p2);
        assert_eq!(optimize(&mut p2), OptStats::default());
    }

    // ---- v3 passes: constant index, identities, double not, dead stores ----

    #[test]
    fn getindex_const_str_folds() {
        let mut c = make_chunk(
            vec![Op::Const(0), Op::Const(1), Op::GetIndex, Op::Return],
            vec![Value::Str(Rc::new("hello".to_string())), Value::Int(1)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 2, "code: {:?}", c.code);
        match c.code[0] {
            Op::Const(k) => assert_eq!(c.consts[k as usize].as_str().unwrap().as_str(), "e"),
            other => panic!("expected Const, got {:?}", other),
        }
        assert!(matches!(c.code[1], Op::Return));
        assert_eq!(c.lines, vec![3, 4], "folded read keeps the GetIndex line");
        assert_eq!(optimize_chunk(&mut c), OptStats::default());
    }

    #[test]
    fn getindex_const_negative_and_unicode() {
        // Negative indices wrap and unicode strings index by character,
        // exactly like the VM.
        for (idx, expect) in [(-1i64, "o"), (1, "é")] {
            let mut c = make_chunk(
                vec![Op::Const(0), Op::Const(1), Op::GetIndex, Op::Return],
                vec![Value::Str(Rc::new("héllo".to_string())), Value::Int(idx)],
            );
            optimize_chunk(&mut c);
            match c.code[0] {
                Op::Const(k) => assert_eq!(
                    c.consts[k as usize].as_str().unwrap().as_str(),
                    expect,
                    "idx {}",
                    idx
                ),
                other => panic!("idx {}: expected Const, got {:?}", idx, other),
            }
        }
    }

    #[test]
    fn getindex_const_range_folds() {
        let mut c = make_chunk(
            vec![Op::Const(0), Op::Const(1), Op::GetIndex, Op::Return],
            vec![Value::Range(2, 6), Value::Int(-1)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 1, "stats: {:?}", s);
        match c.code[0] {
            Op::Const(k) => assert_eq!(c.consts[k as usize].as_int(), Some(5)),
            other => panic!("expected Const, got {:?}", other),
        }
    }

    #[test]
    fn getindex_error_cases_not_folded() {
        let cases = [
            (Value::Str(Rc::new("ab".to_string())), Value::Int(5)),
            (Value::Str(Rc::new("ab".to_string())), Value::Int(-3)),
            (
                Value::Str(Rc::new("ab".to_string())),
                Value::Str(Rc::new("x".to_string())),
            ),
            (Value::Range(0, 2), Value::Int(2)),
            (Value::Range(0, 2), Value::Float(1.0)),
            (Value::Int(7), Value::Int(0)),
        ];
        for (target, idx) in cases {
            let mut c = make_chunk(
                vec![Op::Const(0), Op::Const(1), Op::GetIndex, Op::Return],
                vec![target.clone(), idx.clone()],
            );
            let s = optimize_chunk(&mut c);
            assert_eq!(s.folded, 0, "{:?}[{:?}] must not fold", target, idx);
            assert!(
                matches!(c.code[2], Op::GetIndex),
                "{:?}[{:?}]: {:?}",
                target,
                idx,
                c.code
            );
        }
    }

    #[test]
    fn getindex_targeted_interior_not_folded() {
        // JumpIfFalse(2) targets the second Const: the pattern interior is a
        // join point, so it must not be rewritten.
        let mut c = make_chunk(
            vec![
                Op::JumpIfFalse(2),
                Op::Const(0),
                Op::Const(1),
                Op::GetIndex,
                Op::Nil,
            ],
            vec![Value::Str(Rc::new("ab".to_string())), Value::Int(0)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 0, "stats: {:?}", s);
        assert_eq!(c.code.len(), 5, "code: {:?}", c.code);
    }

    #[test]
    fn algebraic_identities_on_proven_int() {
        // IterLen always pushes an Int, so the identities are exact.
        let cases = [
            (Op::Add, Value::Int(0), true),
            (Op::Sub, Value::Int(0), true),
            (Op::Mul, Value::Int(1), true),
            (Op::Add, Value::Int(1), false),
            (Op::Sub, Value::Int(1), false),
            (Op::Mul, Value::Int(0), false),
            (Op::Add, Value::Float(0.0), false),
            (Op::Sub, Value::Float(0.0), false),
            (Op::Mul, Value::Float(1.0), false),
        ];
        for (op, cst, folds) in cases {
            let mut c = make_chunk(
                vec![Op::IterLen, Op::Const(0), op, Op::Return],
                vec![cst.clone()],
            );
            let s = optimize_chunk(&mut c);
            if folds {
                assert_eq!(s.folded, 1, "{:?} {:?}: {:?}", op, cst, s);
                assert_eq!(c.code.len(), 2, "{:?} {:?}: {:?}", op, cst, c.code);
                assert!(matches!(c.code[0], Op::IterLen));
                assert!(matches!(c.code[1], Op::Return));
            } else {
                assert_eq!(s.folded, 0, "{:?} {:?}: {:?}", op, cst, s);
                assert_eq!(c.code.len(), 4, "{:?} {:?}: {:?}", op, cst, c.code);
            }
            assert_eq!(c.lines.len(), c.code.len());
        }
    }

    #[test]
    fn bitwise_identities_and_mul_strength_reduction() {
        let idents = [
            (Op::BitOr, 0),
            (Op::BitXor, 0),
            (Op::Shl, 0),
            (Op::Shr, 0),
            (Op::BitAnd, -1),
        ];
        for (op, cst) in idents {
            let mut c = make_chunk(
                vec![Op::IterLen, Op::Const(0), op, Op::Return],
                vec![Value::Int(cst)],
            );
            let s = optimize_chunk(&mut c);
            assert_eq!(s.folded, 1, "{:?} {}: {:?}", op, cst, s);
            assert_eq!(c.code.len(), 2, "{:?} {}: {:?}", op, cst, c.code);
            assert!(matches!(c.code[0], Op::IterLen));
            assert!(matches!(c.code[1], Op::Return));
        }
        // x * 8 -> x << 3 for proven int
        let mut c = make_chunk(
            vec![Op::IterLen, Op::Const(0), Op::Mul, Op::Return],
            vec![Value::Int(8)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 1, "{:?}", s);
        assert!(matches!(c.code[2], Op::Shl), "code: {:?}", c.code);
        assert_eq!(
            match c.code[1] {
                Op::Const(k) => c.consts[k as usize].as_int(),
                _ => None,
            },
            Some(3)
        );
        // Untyped Global * 8 is NOT turned into Shl (could be float/string).
        let mut u = make_chunk(
            vec![Op::GetGlobal(0), Op::Const(1), Op::Mul, Op::Return],
            vec![Value::Str(Rc::new("x".into())), Value::Int(8)],
        );
        let su = optimize_chunk(&mut u);
        assert_eq!(su.folded, 0, "{:?}", su);
        assert!(matches!(u.code[2], Op::Mul));
    }

    #[test]
    fn algebraic_identity_needs_proven_int() {
        // GetGlobal is untyped: `x + 0` is not an identity for every value.
        let mut c = make_chunk(
            vec![Op::GetGlobal(0), Op::Const(1), Op::Add, Op::Return],
            vec![Value::Str(Rc::new("x".to_string())), Value::Int(0)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 0, "stats: {:?}", s);
        assert_eq!(c.code.len(), 4, "code: {:?}", c.code);
    }

    #[test]
    fn algebraic_identity_skipped_when_targeted() {
        // A jump lands on the Add: the entry stack is unknown, so no rewrite.
        let mut c = make_chunk(
            vec![Op::IterLen, Op::Const(0), Op::Add, Op::GetLocal(0), Op::JumpIfFalse(2)],
            vec![Value::Int(0)],
        );
        c.nlocals = 1;
        let s = optimize_chunk(&mut c);
        assert_eq!(s.folded, 0, "stats: {:?}", s);
        assert!(matches!(c.code[2], Op::Add), "code: {:?}", c.code);
    }

    #[test]
    fn double_not_removed_for_proven_bool() {
        // IterLen < IterLen is a comparison, hence a bool.
        let mut c = make_chunk(
            vec![Op::IterLen, Op::IterLen, Op::Lt, Op::Not, Op::Not, Op::Return],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 1, "stats: {:?}", s);
        assert_eq!(c.code.len(), 4, "code: {:?}", c.code);
        assert!(matches!(c.code[3], Op::Return));
        assert_eq!(c.lines.len(), c.code.len());
        assert_eq!(optimize_chunk(&mut c), OptStats::default());
    }

    #[test]
    fn double_not_kept_when_not_proven_bool() {
        // Untyped global: !!x is `x != 0`, not x.
        let mut c = make_chunk(
            vec![Op::GetGlobal(0), Op::Not, Op::Not, Op::Return],
            vec![Value::Str(Rc::new("g".to_string()))],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 0, "stats: {:?}", s);
        assert_eq!(c.code.len(), 4);
        // Int: !!5 == true, not 5.
        let mut c2 = make_chunk(vec![Op::IterLen, Op::Not, Op::Not, Op::Return], vec![]);
        let s2 = optimize_chunk(&mut c2);
        assert_eq!(s2.peepholes, 0, "stats: {:?}", s2);
        assert_eq!(c2.code.len(), 4);
    }

    #[test]
    fn dead_const_store_removed() {
        let mut c = make_chunk(
            vec![Op::Const(0), Op::SetLocal(0), Op::Nil, Op::Return],
            vec![Value::Int(7)],
        );
        c.nlocals = 1;
        let s = optimize_chunk(&mut c);
        assert_eq!(s.dead_removed, 2, "stats: {:?}", s);
        assert_eq!(c.code.len(), 2, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::Nil));
        assert!(matches!(c.code[1], Op::Return));
        assert_eq!(c.lines, vec![3, 4]);
        assert_eq!(optimize_chunk(&mut c), OptStats::default());
    }

    #[test]
    fn live_const_store_kept() {
        let mut c = make_chunk(
            vec![Op::Const(0), Op::SetLocal(0), Op::GetLocal(0), Op::Return],
            vec![Value::Int(7)],
        );
        c.nlocals = 1;
        let s = optimize_chunk(&mut c);
        assert_eq!(s.dead_removed, 0, "stats: {:?}", s);
        assert_eq!(c.code.len(), 4);
    }

    #[test]
    fn dead_store_read_on_branch_kept() {
        // The local is read on the branch path, so liveness keeps the store.
        let mut c = make_chunk(
            vec![
                Op::Const(0),       // 0
                Op::SetLocal(0),    // 1
                Op::GetGlobal(1),   // 2: runtime condition
                Op::JumpIfFalse(5), // 3
                Op::Nil,            // 4
                Op::GetLocal(0),    // 5: read
                Op::Return,         // 6
            ],
            vec![Value::Int(7), Value::Str(Rc::new("cond".to_string()))],
        );
        c.nlocals = 1;
        let s = optimize_chunk(&mut c);
        assert_eq!(s.dead_removed, 0, "stats: {:?}", s);
        assert!(matches!(c.code[1], Op::SetLocal(0)), "code: {:?}", c.code);
    }

    #[test]
    fn dead_store_before_overwrite_removed() {
        let mut c = make_chunk(
            vec![
                Op::Const(0),
                Op::SetLocal(0),
                Op::Const(1),
                Op::SetLocal(0),
                Op::GetLocal(0),
                Op::Return,
            ],
            vec![Value::Int(1), Value::Int(2)],
        );
        c.nlocals = 1;
        let s = optimize_chunk(&mut c);
        assert_eq!(s.dead_removed, 2, "stats: {:?}", s);
        assert_eq!(c.code.len(), 4, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::Const(_)));
        assert!(matches!(c.code[1], Op::SetLocal(0)));
        assert!(matches!(c.code[2], Op::GetLocal(0)));
    }

    #[test]
    fn const_store_to_invalid_slot_kept() {
        // slot >= nlocals: never rewrite (the VM write would be out of bounds).
        let mut c = make_chunk(
            vec![Op::Const(0), Op::SetLocal(9), Op::Return],
            vec![Value::Int(1)],
        );
        c.nlocals = 1;
        let s = optimize_chunk(&mut c);
        assert_eq!(s.dead_removed, 0, "stats: {:?}", s);
        assert_eq!(c.code.len(), 3);
    }

    #[test]
    fn branch_inversion_collapses_jump_over_jump() {
        let mut c = make_chunk(
            vec![
                Op::JumpIfFalse(2),
                Op::Jump(4),
                Op::Nil,
                Op::Nil,
                Op::True,
                Op::Return,
            ],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 1, "stats: {:?}", s);
        assert!(matches!(c.code[0], Op::JumpIfTrue(3)), "code: {:?}", c.code);
        assert_eq!(c.code.len(), 5, "code: {:?}", c.code);

        // Symmetric: JumpIfTrue(t); Jump(u); t: -> JumpIfFalse(u)
        let mut c2 = make_chunk(
            vec![
                Op::JumpIfTrue(2),
                Op::Jump(4),
                Op::Nil,
                Op::Nil,
                Op::True,
                Op::Return,
            ],
            vec![],
        );
        let s2 = optimize_chunk(&mut c2);
        assert_eq!(s2.peepholes, 1, "stats: {:?}", s2);
        assert!(
            matches!(c2.code[0], Op::JumpIfFalse(3)),
            "code: {:?}",
            c2.code
        );
    }

    #[test]
    fn branch_inversion_skipped_when_jump_targeted() {
        // Try(1) targets the unconditional Jump, so it cannot be deleted.
        let mut c = make_chunk(
            vec![
                Op::JumpIfFalse(2),
                Op::Jump(4),
                Op::Try(1),
                Op::Nil,
                Op::True,
                Op::Return,
            ],
            vec![],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 0, "stats: {:?}", s);
        assert!(matches!(c.code[0], Op::JumpIfFalse(2)), "code: {:?}", c.code);
        assert!(matches!(c.code[1], Op::Jump(4)), "code: {:?}", c.code);
    }

    #[test]
    fn branch_inversion_skipped_for_jump_self_loop() {
        // Jump(1) loops forever on the taken branch; it must not be deleted.
        let mut c = make_chunk(vec![Op::JumpIfFalse(2), Op::Jump(1), Op::Nil], vec![]);
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 0, "stats: {:?}", s);
        assert!(matches!(c.code[1], Op::Jump(1)), "code: {:?}", c.code);
    }

    #[test]
    fn jump_to_next_live_after_hole_deleted() {
        // Const; Pop is deleted first, leaving Jump(3); <hole>; Nil: the jump
        // now reaches the next live instruction and is removed next round.
        let mut c = make_chunk(
            vec![Op::Jump(3), Op::Const(0), Op::Pop, Op::Nil],
            vec![Value::Int(1)],
        );
        let s = optimize_chunk(&mut c);
        assert_eq!(s.peepholes, 2, "stats: {:?}", s);
        assert_eq!(c.code.len(), 1, "code: {:?}", c.code);
        assert!(matches!(c.code[0], Op::Nil));
    }

    // ---- v3 differential: optimized vs unoptimized execution ---------------

    fn examples_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples")
    }

    fn example_files() -> Vec<std::path::PathBuf> {
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(examples_dir())
            .expect("read examples dir")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("nova"))
            .collect();
        files.sort();
        files
    }

    fn compile_example(path: &std::path::Path) -> Program {
        let src = std::fs::read_to_string(path).expect("read example");
        let tokens = lexer::lex(&src).expect("lex example");
        let stmts = parser::parse_program(tokens).expect("parse example");
        let stmts = crate::modules::expand(stmts, path.parent().unwrap()).expect("expand example");
        compiler::compile(&stmts).expect("compile example")
    }

    fn run_vm(program: &Program) -> Result<(), String> {
        let mut vm = crate::vm::VM::new();
        vm.run_program(program)
    }

    #[test]
    fn differential_examples_opt_vs_noopt() {
        let files = example_files();
        assert!(
            files.len() >= 22,
            "expected >= 22 examples, found {}",
            files.len()
        );
        for path in &files {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let noopt = compile_example(path);
            let mut opt = compile_example(path);
            let stats = optimize(&mut opt);
            let a = run_vm(&noopt);
            let b = run_vm(&opt);
            match (&a, &b) {
                (Ok(()), Ok(())) => {}
                (Err(ea), Err(eb)) => {
                    assert_eq!(ea, eb, "[{}] error differs with optimizer", name)
                }
                _ => panic!(
                    "[{}] outcome differs: noopt={:?} opt={:?} (stats {:?})",
                    name, a, b, stats
                ),
            }
            for ch in &opt.chunks {
                assert_eq!(ch.lines.len(), ch.code.len(), "[{}] lines not parallel", name);
            }
            assert_eq!(
                optimize(&mut opt),
                OptStats::default(),
                "[{}] optimizer not idempotent",
                name
            );
        }
    }

    /// The `nova` binary next to the test executable (present for
    /// `cargo test --release`), used for full stdout/stderr differential runs.
    fn nova_binary() -> Option<std::path::PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?.parent()?;
        for name in ["nova.exe", "nova"] {
            let p = dir.join(name);
            if p.exists() {
                return Some(p);
            }
        }
        None
    }

    fn run_cli(bin: &std::path::Path, path: &std::path::Path, noopt: bool) -> std::process::Output {
        let mut cmd = std::process::Command::new(bin);
        cmd.arg("run").arg(path);
        if noopt {
            cmd.env("NOVA_NO_OPT", "1");
        } else {
            cmd.env_remove("NOVA_NO_OPT");
        }
        cmd.env_remove("NOVA_OPT_TRACE");
        cmd.output().expect("spawn nova")
    }

    fn assert_same_cli_output(bin: &std::path::Path, path: &std::path::Path, name: &str) {
        let a = run_cli(bin, path, false);
        let b = run_cli(bin, path, true);
        assert_eq!(a.status.code(), b.status.code(), "[{}] exit code", name);
        assert_eq!(
            String::from_utf8_lossy(&a.stdout).replace("\r\n", "\n"),
            String::from_utf8_lossy(&b.stdout).replace("\r\n", "\n"),
            "[{}] stdout differs with/without optimizer",
            name
        );
        assert_eq!(
            String::from_utf8_lossy(&a.stderr).replace("\r\n", "\n"),
            String::from_utf8_lossy(&b.stderr).replace("\r\n", "\n"),
            "[{}] stderr differs with/without optimizer",
            name
        );
    }

    #[test]
    fn differential_examples_cli_output() {
        let Some(bin) = nova_binary() else {
            return; // binary not built (e.g. `cargo test --lib`): covered above in-process
        };
        for path in example_files() {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            assert_same_cli_output(&bin, &path, &name);
        }
    }

    /// Programs that make each v3 pass fire, so the differential runs are
    /// meaningful (the assertion below proves the pass actually triggered).
    const V3_PROGRAMS: &[(&str, &str)] = &[
        (
            "getindex_const",
            "let s = \"héllo\"; print(s[0], s[1], s[-1], s[4]);",
        ),
        (
            "identities",
            "fn f() { let a = 5; a = a + 0; a = a - 0; a = a * 1; return a; }\nprint(f());",
        ),
        (
            "double_not",
            "fn g() { let t = 1 < 2; let u = t; return !!u; }\nprint(g(), !!(3 == 3), !(1 < 2));",
        ),
        (
            "dead_store",
            "fn h() { let b = 1; b = 2; b = 3; return b; }\nprint(h());",
        ),
        (
            "branch_inversion",
            "fn f2(n) { return match n { 0 => \"zero\", 1 => \"one\", _ => \"many\" }; }\nfn f5(n) { for i in 0..n { if i % 2 == 0 { continue; } if i > 4 { break; } } return n; }\nprint(f2(0), f2(1), f2(7), f5(6));",
        ),
    ];

    #[test]
    fn differential_v3_programs_opt_vs_noopt() {
        for (name, src) in V3_PROGRAMS {
            let noopt = compile(src);
            let mut opt = compile(src);
            let stats = optimize(&mut opt);
            assert!(
                stats.folded + stats.peepholes + stats.dead_removed > 0,
                "[{}] v3 passes did not fire: {:?}",
                name,
                stats
            );
            let a = run_vm(&noopt);
            let b = run_vm(&opt);
            match (&a, &b) {
                (Ok(()), Ok(())) => {}
                (Err(ea), Err(eb)) => assert_eq!(ea, eb, "[{}] error differs", name),
                _ => panic!("[{}] outcome differs: noopt={:?} opt={:?}", name, a, b),
            }
            assert_eq!(
                optimize(&mut opt),
                OptStats::default(),
                "[{}] optimizer not idempotent",
                name
            );
        }
    }

    #[test]
    fn differential_v3_programs_cli_output() {
        let Some(bin) = nova_binary() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("nova_opt_v3_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        for (name, src) in V3_PROGRAMS {
            let path = dir.join(format!("{}.nova", name));
            std::fs::write(&path, src).expect("write program");
            assert_same_cli_output(&bin, &path, name);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
