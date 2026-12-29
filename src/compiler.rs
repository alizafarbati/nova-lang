//! Nova compiler — AST to bytecode.

use crate::ast::*;
use crate::bytecode::{Chunk, Op, Program};
use crate::value::Value;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

struct FnDef {
    name: String,
    params: Vec<String>,
    body: Vec<Stmt>,
    line: usize,
}

struct LoopCtx {
    breaks: Vec<usize>,
    continues: Vec<usize>,
    continue_ip: Option<usize>,
    /// Lexical try-handler depth at loop entry: break/continue pop handlers
    /// opened inside the loop body back down to this depth.
    handlers: usize,
    /// Optional `'label` attached to this loop.
    label: Option<String>,
}

/// Higher-order builtins desugared to inline bytecode loops.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HofKind {
    Map,
    Filter,
    ForEach,
    Reduce,
}

impl HofKind {
    fn from_name(n: &str) -> Option<HofKind> {
        match n {
            "map" => Some(HofKind::Map),
            "filter" => Some(HofKind::Filter),
            "for_each" => Some(HofKind::ForEach),
            "reduce" => Some(HofKind::Reduce),
            _ => None,
        }
    }
}

pub fn compile(stmts: &[Stmt]) -> Result<Program, String> {
    let mut fns: Vec<FnDef> = Vec::new();
    collect_fns(stmts, &mut fns)?;
    let extras: Rc<RefCell<Vec<Chunk>>> = Rc::new(RefCell::new(Vec::new()));
    let chunk_base = 1 + fns.len();
    // Every top-level `const` name is a constant for the whole program: an
    // assignment to it is rejected even inside function bodies (a local or
    // parameter with the same name shadows it and is fine).
    let const_globals: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));
    collect_global_consts(stmts, &mut const_globals.borrow_mut());

    let mut chunks: Vec<Chunk> = Vec::new();
    chunks.push(Chunk {
        name: "<main>".into(),
        arity: 0,
        nlocals: 0,
        code: Vec::new(),
        consts: Vec::new(),
        lines: Vec::new(),
    });
    for f in &fns {
        if f.params.len() > 255 {
            return Err(format!(
                "line {}: function '{}' has too many parameters",
                f.line, f.name
            ));
        }
        chunks.push(Chunk {
            name: f.name.clone(),
            arity: f.params.len() as u8,
            nlocals: 0,
            code: Vec::new(),
            consts: Vec::new(),
            lines: Vec::new(),
        });
    }

    let mut main_c = FnCompiler::new_shared("<main>", 0, false, chunk_base, extras.clone());
    main_c.const_globals = const_globals.clone();
    main_c.compile_stmts(stmts)?;
    chunks[0] = main_c.finish();

    for (i, f) in fns.iter().enumerate() {
        let mut fc = FnCompiler::new_shared(
            &f.name,
            f.params.len() as u8,
            true,
            chunk_base,
            extras.clone(),
        );
        fc.const_globals = const_globals.clone();
        for p in &f.params {
            fc.declare_local(p);
        }
        fc.compile_stmts(&f.body)?;
        chunks[i + 1] = fc.finish();
    }

    // Lambda chunks reserved during compilation (relative index chunk_base + i).
    chunks.extend(extras.borrow().iter().cloned());

    let functions: Vec<(String, usize)> = fns
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i + 1))
        .collect();

    Ok(Program { chunks, functions })
}

fn collect_fns(stmts: &[Stmt], out: &mut Vec<FnDef>) -> Result<(), String> {
    for s in stmts {
        collect_fn_stmt(s, out)?;
    }
    Ok(())
}

/// Collect every `const` name declared in top-level code (including nested
/// blocks/branches of the entry chunk). Function bodies are not traversed:
/// a `const` inside a function is local to it.
fn collect_global_consts(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        match s {
            Stmt::Let {
                name,
                kind: LetKind::Const,
                ..
            } => {
                out.insert(name.clone());
            }
            Stmt::If { then, els, .. } => {
                collect_global_consts(then, out);
                if let Some(e) = els {
                    collect_global_consts(e, out);
                }
            }
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::For { body, .. } => {
                collect_global_consts(body, out);
            }
            Stmt::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_global_consts(body, out);
                collect_global_consts(catch_body, out);
                if let Some(f) = finally_body {
                    collect_global_consts(f, out);
                }
            }
            Stmt::Block(b) => collect_global_consts(b, out),
            _ => {}
        }
    }
}

fn collect_fn_stmt(s: &Stmt, out: &mut Vec<FnDef>) -> Result<(), String> {
    match s {
        Stmt::Fn {
            name,
            params,
            body,
            line,
            ..
        } => {
            if out.iter().any(|f| &f.name == name) {
                return Err(format!("line {}: duplicate function '{}'", line, name));
            }
            out.push(FnDef {
                name: name.clone(),
                params: params.clone(),
                body: body.clone(),
                line: *line,
            });
            collect_fns(body, out)?;
        }
        Stmt::If { then, els, .. } => {
            collect_fns(then, out)?;
            if let Some(e) = els {
                collect_fns(e, out)?;
            }
        }
        Stmt::While { body, .. } => collect_fns(body, out)?,
        Stmt::DoWhile { body, .. } => collect_fns(body, out)?,
        Stmt::For { body, .. } => collect_fns(body, out)?,
        Stmt::Try {
            body,
            catch_body,
            finally_body,
            ..
        } => {
            collect_fns(body, out)?;
            collect_fns(catch_body, out)?;
            if let Some(f) = finally_body {
                collect_fns(f, out)?;
            }
        }
        Stmt::Block(b) => collect_fns(b, out)?,
        _ => {}
    }
    Ok(())
}

struct FnCompiler {
    chunk: Chunk,
    scopes: Vec<HashMap<String, u16>>,
    next_slot: u16,
    loops: Vec<LoopCtx>,
    in_function: bool,
    /// True while compiling a closure body (named `fn` statements are rejected).
    in_lambda: bool,
    /// Number of lexically enclosing `try` handlers registered at runtime.
    handlers: usize,
    /// Active `finally` blocks: `(outer_handler_depth, stmts)`.
    finally_stack: Vec<(usize, Vec<Stmt>)>,
    /// Program-relative index of the first lambda chunk (chunks[chunk_base..]).
    chunk_base: usize,
    /// Lambda chunks shared by every FnCompiler in one program.
    extras: Rc<RefCell<Vec<Chunk>>>,
    /// Top-level `const` names (shared across the whole program).
    const_globals: Rc<RefCell<HashSet<String>>>,
    /// Local slots bound by `const`. Slots are never reused, so entries never
    /// need removal when a scope ends.
    const_slots: HashSet<u16>,
}

impl FnCompiler {
    #[allow(dead_code)]
    fn new(name: &str, arity: u8, in_function: bool) -> Self {
        Self::new_shared(
            name,
            arity,
            in_function,
            0,
            Rc::new(RefCell::new(Vec::new())),
        )
    }

    fn new_shared(
        name: &str,
        arity: u8,
        in_function: bool,
        chunk_base: usize,
        extras: Rc<RefCell<Vec<Chunk>>>,
    ) -> Self {
        FnCompiler {
            chunk: Chunk {
                name: name.to_string(),
                arity,
                nlocals: 0,
                code: Vec::new(),
                consts: Vec::new(),
                lines: Vec::new(),
            },
            scopes: vec![HashMap::new()],
            next_slot: 0,
            loops: Vec::new(),
            in_function,
            in_lambda: false,
            handlers: 0,
            finally_stack: Vec::new(),
            chunk_base,
            extras,
            const_globals: Rc::new(RefCell::new(HashSet::new())),
            const_slots: HashSet::new(),
        }
    }

    fn emit(&mut self, op: Op, line: u32) -> usize {
        let ip = self.chunk.code.len();
        self.chunk.code.push(op);
        self.chunk.lines.push(line);
        ip
    }

    fn patch(&mut self, ip: usize, target: usize) {
        let new_op = match self.chunk.code[ip] {
            Op::Jump(_) => Op::Jump(target as u32),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(target as u32),
            Op::JumpIfTrue(_) => Op::JumpIfTrue(target as u32),
            Op::Try(_) => Op::Try(target as u32),
            _ => unreachable!("patch on non-jump"),
        };
        self.chunk.code[ip] = new_op;
    }

    fn add_const(&mut self, v: Value) -> u32 {
        for (i, c) in self.chunk.consts.iter().enumerate() {
            if const_eq(c, &v) {
                return i as u32;
            }
        }
        self.chunk.consts.push(v);
        (self.chunk.consts.len() - 1) as u32
    }

    fn global_idx(&mut self, name: &str) -> u32 {
        self.add_const(Value::Str(Rc::new(name.to_string())))
    }

    fn resolve_local(&self, name: &str) -> Option<u16> {
        for scope in self.scopes.iter().rev() {
            if let Some(slot) = scope.get(name) {
                return Some(*slot);
            }
        }
        None
    }

    fn declare_local(&mut self, name: &str) -> u16 {
        let slot = self.next_slot;
        self.next_slot += 1;
        self.scopes.last_mut().unwrap().insert(name.to_string(), slot);
        slot
    }

    fn alloc_temp(&mut self) -> u16 {
        let slot = self.next_slot;
        self.next_slot += 1;
        slot
    }

    /// Bind the names pushed by an Unpack op, left to right (the VM pushed
    /// them in reverse so the first name is on top).
    /// Destructure the array on top of the stack against `pat`: one
    /// `UnpackArray` validates the value and pushes its elements (first on
    /// top), then each element is bound -- nested patterns simply unpack the
    /// element that is on top at that point. The RHS was evaluated once by the
    /// caller and no temporary is needed: the remaining elements stay on the
    /// operand stack while a nested pattern consumes its own value.
    fn bind_pattern_array(&mut self, pat: &PatternList, line: usize) -> Result<(), String> {
        self.unpack_array(pat.len(), line)?;
        for p in pat.parts() {
            self.bind_pattern(p, line)?;
        }
        Ok(())
    }

    /// Map version of [`FnCompiler::bind_pattern_array`].
    fn bind_pattern_map(&mut self, pat: &PatternList, line: usize) -> Result<(), String> {
        let k = self.map_keys_const(pat.keys());
        self.emit(Op::UnpackMap(k), line as u32);
        for p in pat.parts() {
            self.bind_pattern(p, line)?;
        }
        Ok(())
    }

    /// Bind one (possibly nested) pattern against the value on top of stack.
    fn bind_pattern(&mut self, p: &Pattern, line: usize) -> Result<(), String> {
        match p {
            Pattern::Name(name) => {
                if self.in_function {
                    let slot = self.declare_local(name);
                    self.emit(Op::SetLocal(slot), line as u32);
                } else {
                    let g = self.global_idx(name);
                    self.emit(Op::SetGlobal(g), line as u32);
                }
                Ok(())
            }
            Pattern::Array(parts) => {
                self.unpack_array(parts.len(), line)?;
                for q in parts {
                    self.bind_pattern(q, line)?;
                }
                Ok(())
            }
            Pattern::Map(entries) => {
                let keys: Vec<String> = entries.iter().map(|(k, _)| k.clone()).collect();
                let k = self.map_keys_const(&keys);
                self.emit(Op::UnpackMap(k), line as u32);
                for (_, q) in entries {
                    self.bind_pattern(q, line)?;
                }
                Ok(())
            }
        }
    }

    /// Emit `UnpackArray(n)` with the length range-checked.
    fn unpack_array(&mut self, n: usize, line: usize) -> Result<(), String> {
        let n = u16::try_from(n).map_err(|_| {
            format!(
                "line {}: too many elements in destructuring pattern (max 65535)",
                line
            )
        })?;
        self.emit(Op::UnpackArray(n), line as u32);
        Ok(())
    }

    /// Constant array of map keys for an `UnpackMap` op.
    fn map_keys_const(&mut self, keys: &[String]) -> u32 {
        let keys: Vec<Value> = keys
            .iter()
            .map(|n| Value::Str(Rc::new(n.clone())))
            .collect();
        self.add_const(Value::Array(Rc::new(RefCell::new(keys))))
    }

    /// Index into `self.loops` of the loop a `break`/`continue` refers to:
    /// the innermost loop without a label, else the innermost loop carrying it.
    fn loop_index(&self, label: Option<&str>) -> Option<usize> {
        match label {
            None => self.loops.len().checked_sub(1),
            Some(l) => self
                .loops
                .iter()
                .rposition(|c| c.label.as_deref() == Some(l)),
        }
    }

    fn begin_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn end_scope(&mut self) {
        self.scopes.pop();
    }

    /// Pop handlers down to `target_h`, running any enclosing `finally` blocks
    /// that lie at or above `target_h` (used by `break` and `continue`).
    fn emit_finally_unwind(&mut self, target_h: usize, l: u32) -> Result<(), String> {
        let saved_fins = self.finally_stack.clone();
        let saved_h = self.handlers;
        let mut cur_h = saved_h;
        for i in (0..saved_fins.len()).rev() {
            let (outer_h, ref fbody) = saved_fins[i];
            if outer_h < target_h {
                break;
            }
            while cur_h > outer_h {
                self.emit(Op::EndTry, l);
                cur_h -= 1;
            }
            self.finally_stack = saved_fins[..i].to_vec();
            self.handlers = outer_h;
            self.compile_block(fbody)?;
        }
        while cur_h > target_h {
            self.emit(Op::EndTry, l);
            cur_h -= 1;
        }
        self.finally_stack = saved_fins;
        self.handlers = saved_h;
        Ok(())
    }

    fn finish(mut self) -> Chunk {
        self.chunk.nlocals = self.next_slot;
        self.chunk
    }

    fn compile_stmts(&mut self, stmts: &[Stmt]) -> Result<(), String> {
        for s in stmts {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn compile_block(&mut self, stmts: &[Stmt]) -> Result<(), String> {
        self.begin_scope();
        self.compile_stmts(stmts)?;
        self.end_scope();
        Ok(())
    }

    /// Compile a lambda body: the trailing expression is returned implicitly.
    fn compile_lambda_body(&mut self, body: &[Stmt], line: usize) -> Result<(), String> {
        let l = line as u32;
        let Some((last, rest)) = body.split_last() else {
            self.emit(Op::Nil, l);
            self.emit(Op::Return, l);
            return Ok(());
        };
        self.compile_stmts(rest)?;
        match last {
            Stmt::ExprStmt { expr, line } => {
                self.expr(expr, *line)?;
                self.emit(Op::Return, *line as u32);
            }
            other => {
                self.stmt(other)?;
                self.emit(Op::Nil, l);
                self.emit(Op::Return, l);
            }
        }
        Ok(())
    }

    /// Compile a match arm's value: the statements of a block arm (if any)
    /// first, then the trailing expression. The arm's binding scope is already
    /// open, so block statements and the trailing expression see the bindings.
    fn match_arm_body(&mut self, arm: &MatchArm, line: usize) -> Result<(), String> {
        if let Some(stmts) = &arm.block {
            self.compile_stmts(stmts)?;
        }
        self.expr(&arm.body, line)
    }

    fn emit_hof(&mut self, kind: HofKind, args: &[Expr], line: usize) -> Result<(), String> {
        let l = line as u32;
        let t_it = self.alloc_temp(); // iterable
        let t_f = self.alloc_temp(); // callback
        let t_i = self.alloc_temp(); // index
        let t_out = self.alloc_temp(); // map/filter result
        let t_acc = self.alloc_temp(); // reduce accumulator
        self.expr(&args[0], line)?;
        self.emit(Op::SetLocal(t_it), l);
        // reduce(iter, init, fn): the callback is the 3rd argument.
        let f_idx = if kind == HofKind::Reduce && args.len() == 3 {
            2
        } else {
            1
        };
        self.expr(&args[f_idx], line)?;
        self.emit(Op::SetLocal(t_f), l);
        let zero = self.add_const(Value::Int(0));
        let one = self.add_const(Value::Int(1));
        self.emit(Op::Const(zero), l);
        self.emit(Op::SetLocal(t_i), l);
        match kind {
            HofKind::Map | HofKind::Filter => {
                self.emit(Op::MakeArray(0), l);
                self.emit(Op::SetLocal(t_out), l);
            }
            HofKind::Reduce => {
                if args.len() == 3 {
                    self.expr(&args[1], line)?;
                    self.emit(Op::SetLocal(t_acc), l);
                } else {
                    // acc = it[0] when non-empty, else nil
                    self.emit(Op::GetLocal(t_it), l);
                    self.emit(Op::IterLen, l);
                    self.emit(Op::Const(zero), l);
                    self.emit(Op::Gt, l);
                    let jf = self.emit(Op::JumpIfFalse(0), l);
                    self.emit(Op::GetLocal(t_it), l);
                    self.emit(Op::Const(zero), l);
                    self.emit(Op::IterGet, l);
                    self.emit(Op::SetLocal(t_acc), l);
                    // First element is the initial accumulator: start at 1.
                    self.emit(Op::Const(one), l);
                    self.emit(Op::SetLocal(t_i), l);
                    let here = self.chunk.code.len();
                    self.patch(jf, here);
                }
            }
            HofKind::ForEach => {}
        }
        // while i < len(it) { ... }
        let start = self.chunk.code.len();
        self.emit(Op::GetLocal(t_i), l);
        self.emit(Op::GetLocal(t_it), l);
        self.emit(Op::IterLen, l);
        self.emit(Op::Lt, l);
        let jf = self.emit(Op::JumpIfFalse(0), l);
        match kind {
            HofKind::Map => {
                let p = self.global_idx("push");
                self.emit(Op::GetGlobal(p), l);
                self.emit(Op::GetLocal(t_out), l);
                self.emit(Op::GetLocal(t_f), l);
                self.emit(Op::GetLocal(t_it), l);
                self.emit(Op::GetLocal(t_i), l);
                self.emit(Op::IterGet, l);
                self.emit(Op::Call(1), l);
                self.emit(Op::Call(2), l);
                self.emit(Op::Pop, l);
            }
            HofKind::Filter => {
                self.emit(Op::GetLocal(t_f), l);
                self.emit(Op::GetLocal(t_it), l);
                self.emit(Op::GetLocal(t_i), l);
                self.emit(Op::IterGet, l);
                self.emit(Op::Call(1), l);
                let jskip = self.emit(Op::JumpIfFalse(0), l);
                let p = self.global_idx("push");
                self.emit(Op::GetGlobal(p), l);
                self.emit(Op::GetLocal(t_out), l);
                self.emit(Op::GetLocal(t_it), l);
                self.emit(Op::GetLocal(t_i), l);
                self.emit(Op::IterGet, l);
                self.emit(Op::Call(2), l);
                self.emit(Op::Pop, l);
                let here = self.chunk.code.len();
                self.patch(jskip, here);
            }
            HofKind::ForEach => {
                self.emit(Op::GetLocal(t_f), l);
                self.emit(Op::GetLocal(t_it), l);
                self.emit(Op::GetLocal(t_i), l);
                self.emit(Op::IterGet, l);
                self.emit(Op::Call(1), l);
                self.emit(Op::Pop, l);
            }
            HofKind::Reduce => {
                self.emit(Op::GetLocal(t_f), l);
                self.emit(Op::GetLocal(t_acc), l);
                self.emit(Op::GetLocal(t_it), l);
                self.emit(Op::GetLocal(t_i), l);
                self.emit(Op::IterGet, l);
                self.emit(Op::Call(2), l);
                self.emit(Op::SetLocal(t_acc), l);
            }
        }
        self.emit(Op::GetLocal(t_i), l);
        self.emit(Op::Const(one), l);
        self.emit(Op::Add, l);
        self.emit(Op::SetLocal(t_i), l);
        self.emit(Op::Jump(start as u32), l);
        let end = self.chunk.code.len();
        self.patch(jf, end);
        match kind {
            HofKind::Map | HofKind::Filter => self.emit(Op::GetLocal(t_out), l),
            HofKind::Reduce => self.emit(Op::GetLocal(t_acc), l),
            HofKind::ForEach => self.emit(Op::Nil, l),
        };
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Let {
                name,
                init,
                line,
                kind,
                ..
            } => {
                let l = *line as u32;
                match kind {
                    LetKind::Plain | LetKind::Const => {
                        self.expr(init, *line)?;
                        if self.in_function {
                            let slot = self.declare_local(name);
                            if matches!(kind, LetKind::Const) {
                                self.const_slots.insert(slot);
                            }
                            self.emit(Op::SetLocal(slot), l);
                        } else {
                            let g = self.global_idx(name);
                            self.emit(Op::SetGlobal(g), l);
                        }
                    }
                    // Destructuring: the RHS is evaluated exactly once, then
                    // one Unpack op per pattern level validates it and pushes
                    // the elements.
                    LetKind::Array(pat) => {
                        self.expr(init, *line)?;
                        self.bind_pattern_array(pat, *line)?;
                    }
                    LetKind::Map(pat) => {
                        self.expr(init, *line)?;
                        self.bind_pattern_map(pat, *line)?;
                    }
                }
            }
            Stmt::Fn { line, .. } => {
                if self.in_lambda {
                    return Err(format!(
                        "line {}: named functions are not allowed inside closures; use `let f = fn(...) {{ ... }}`",
                        line
                    ));
                }
                // functions are hoisted and compiled into their own chunks
            }
            Stmt::If {
                cond,
                then,
                els,
                line,
            } => {
                let l = *line as u32;
                self.expr(cond, *line)?;
                let jf = self.emit(Op::JumpIfFalse(0), l);
                self.compile_block(then)?;
                if let Some(e) = els {
                    let jend = self.emit(Op::Jump(0), l);
                    let here = self.chunk.code.len();
                    self.patch(jf, here);
                    self.compile_block(e)?;
                    let end = self.chunk.code.len();
                    self.patch(jend, end);
                } else {
                    let end = self.chunk.code.len();
                    self.patch(jf, end);
                }
            }
            Stmt::While {
                cond,
                body,
                line,
                label,
            } => {
                let l = *line as u32;
                let start = self.chunk.code.len();
                self.expr(cond, *line)?;
                let jf = self.emit(Op::JumpIfFalse(0), l);
                self.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_ip: Some(start),
                    handlers: self.handlers,
                    label: label.clone(),
                });
                self.compile_block(body)?;
                let ctx = self.loops.pop().unwrap();
                self.emit(Op::Jump(start as u32), l);
                let end = self.chunk.code.len();
                self.patch(jf, end);
                for b in ctx.breaks {
                    self.patch(b, end);
                }
                for c in ctx.continues {
                    self.patch(c, start);
                }
            }
            Stmt::For {
                index,
                var,
                iter,
                body,
                line,
                label,
            } => {
                let l = *line as u32;
                self.begin_scope();
                let it = self.alloc_temp();
                let idx = self.alloc_temp();
                let len = self.alloc_temp();
                self.expr(iter, *line)?;
                self.emit(Op::SetLocal(it), l);
                // Hoist the iteration length: strings compute their char count
                // in O(n), so recomputing it per iteration made string loops
                // O(n^2). The length is fixed when the loop starts.
                self.emit(Op::GetLocal(it), l);
                self.emit(Op::IterLen, l);
                self.emit(Op::SetLocal(len), l);
                let zero = self.add_const(Value::Int(0));
                self.emit(Op::Const(zero), l);
                self.emit(Op::SetLocal(idx), l);
                let start = self.chunk.code.len();
                self.emit(Op::GetLocal(idx), l);
                self.emit(Op::GetLocal(len), l);
                self.emit(Op::Lt, l);
                let jf = self.emit(Op::JumpIfFalse(0), l);
                let var_slot = self.declare_local(var);
                let index_slot = match index {
                    Some(name) => Some(self.declare_local(name)),
                    None => None,
                };
                self.emit(Op::GetLocal(it), l);
                self.emit(Op::GetLocal(idx), l);
                self.emit(Op::IterGet, l);
                self.emit(Op::SetLocal(var_slot), l);
                if let Some(islot) = index_slot {
                    // `for i, x in ...`: bind i to the 0-based element index.
                    self.emit(Op::GetLocal(idx), l);
                    self.emit(Op::SetLocal(islot), l);
                }
                self.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_ip: None,
                    handlers: self.handlers,
                    label: label.clone(),
                });
                self.compile_block(body)?;
                let cont_ip = self.chunk.code.len();
                let mut ctx = self.loops.pop().unwrap();
                for c in ctx.continues.drain(..) {
                    self.patch(c, cont_ip);
                }
                self.emit(Op::GetLocal(idx), l);
                let one = self.add_const(Value::Int(1));
                self.emit(Op::Const(one), l);
                self.emit(Op::Add, l);
                self.emit(Op::SetLocal(idx), l);
                self.emit(Op::Jump(start as u32), l);
                let end = self.chunk.code.len();
                self.patch(jf, end);
                for b in ctx.breaks {
                    self.patch(b, end);
                }
                self.end_scope();
            }
            Stmt::DoWhile {
                body,
                cond,
                line,
                label,
            } => {
                let l = *line as u32;
                let start = self.chunk.code.len();
                self.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    continue_ip: None,
                    label: label.clone(),
                    handlers: self.handlers,
                });
                self.compile_block(body)?;
                let cont_ip = self.chunk.code.len();
                let mut ctx = self.loops.pop().unwrap();
                for c in ctx.continues.drain(..) {
                    self.patch(c, cont_ip);
                }
                self.expr(cond, *line)?;
                self.emit(Op::JumpIfTrue(start as u32), l);
                let end = self.chunk.code.len();
                for b in ctx.breaks {
                    self.patch(b, end);
                }
            }
            Stmt::Return { value, line } => {
                if !self.in_function {
                    return Err(format!("line {}: 'return' outside of a function", line));
                }
                let l = *line as u32;
                if self.finally_stack.is_empty() {
                    match value {
                        Some(e) => self.expr(e, *line)?,
                        None => {
                            self.emit(Op::Nil, l);
                        }
                    }
                    self.emit(Op::Return, l);
                } else {
                    let ret_t = self.alloc_temp();
                    match value {
                        Some(e) => self.expr(e, *line)?,
                        None => {
                            self.emit(Op::Nil, l);
                        }
                    }
                    self.emit(Op::SetLocal(ret_t), l);
                    let saved_fins = std::mem::take(&mut self.finally_stack);
                    let saved_h = self.handlers;
                    for i in (0..saved_fins.len()).rev() {
                        let (outer_h, ref fbody) = saved_fins[i];
                        while self.handlers > outer_h {
                            self.emit(Op::EndTry, l);
                            self.handlers -= 1;
                        }
                        self.finally_stack = saved_fins[..i].to_vec();
                        self.compile_block(fbody)?;
                    }
                    self.finally_stack = saved_fins;
                    self.handlers = saved_h;
                    self.emit(Op::GetLocal(ret_t), l);
                    self.emit(Op::Return, l);
                }
            }
            Stmt::Break { line, label } => {
                let l = *line as u32;
                let idx = match self.loop_index(label.as_deref()) {
                    Some(i) => i,
                    None => {
                        return Err(match label {
                            Some(n) => format!(
                                "line {}: no enclosing loop labeled '{}' for 'break'",
                                line, n
                            ),
                            None => format!("line {}: 'break' outside of a loop", line),
                        })
                    }
                };
                let hdepth = self.loops[idx].handlers;
                self.emit_finally_unwind(hdepth, l)?;
                let j = self.emit(Op::Jump(0), l);
                self.loops[idx].breaks.push(j);
            }
            Stmt::Continue { line, label } => {
                let l = *line as u32;
                let idx = match self.loop_index(label.as_deref()) {
                    Some(i) => i,
                    None => {
                        return Err(match label {
                            Some(n) => format!(
                                "line {}: no enclosing loop labeled '{}' for 'continue'",
                                line, n
                            ),
                            None => format!("line {}: 'continue' outside of a loop", line),
                        })
                    }
                };
                let hdepth = self.loops[idx].handlers;
                self.emit_finally_unwind(hdepth, l)?;
                match self.loops[idx].continue_ip {
                    Some(t) => {
                        self.emit(Op::Jump(t as u32), l);
                    }
                    None => {
                        let j = self.emit(Op::Jump(0), l);
                        self.loops[idx].continues.push(j);
                    }
                }
            }
            Stmt::Throw { value, line } => {
                let l = *line as u32;
                self.expr(value, *line)?;
                self.emit(Op::Throw, l);
            }
            Stmt::Try {
                body,
                catch_name,
                catch_body,
                finally_body,
                line,
            } => {
                let l = *line as u32;
                if let Some(fin) = finally_body {
                    let outer_h = self.handlers;
                    let fin_try_ip = self.emit(Op::Try(0), l);
                    self.handlers += 1;
                    self.finally_stack.push((outer_h, fin.clone()));
                    let try_ip = self.emit(Op::Try(0), l);
                    self.handlers += 1;
                    self.compile_block(body)?;
                    self.handlers -= 1;
                    self.emit(Op::EndTry, l);
                    let j_after_catch = self.emit(Op::Jump(0), l);
                    let catch_ip = self.chunk.code.len();
                    self.patch(try_ip, catch_ip);
                    self.begin_scope();
                    let slot = self.declare_local(catch_name);
                    self.emit(Op::SetLocal(slot), l);
                    self.compile_stmts(catch_body)?;
                    self.end_scope();
                    let fin_normal_ip = self.chunk.code.len();
                    self.patch(j_after_catch, fin_normal_ip);
                    self.handlers -= 1;
                    self.emit(Op::EndTry, l);
                    self.finally_stack.pop();
                    self.compile_block(fin)?;
                    let jend = self.emit(Op::Jump(0), l);
                    let fin_err_ip = self.chunk.code.len();
                    self.patch(fin_try_ip, fin_err_ip);
                    let err_t = self.alloc_temp();
                    self.emit(Op::SetLocal(err_t), l);
                    self.compile_block(fin)?;
                    self.emit(Op::GetLocal(err_t), l);
                    self.emit(Op::Throw, l);
                    let end = self.chunk.code.len();
                    self.patch(jend, end);
                } else {
                    let try_ip = self.emit(Op::Try(0), l);
                    self.handlers += 1;
                    self.compile_block(body)?;
                    self.handlers -= 1;
                    self.emit(Op::EndTry, l);
                    let jend = self.emit(Op::Jump(0), l);
                    let catch_ip = self.chunk.code.len();
                    self.patch(try_ip, catch_ip);
                    self.begin_scope();
                    let slot = self.declare_local(catch_name);
                    self.emit(Op::SetLocal(slot), l);
                    self.compile_stmts(catch_body)?;
                    self.end_scope();
                    let end = self.chunk.code.len();
                    self.patch(jend, end);
                }
            }
            Stmt::Assign {
                target,
                op,
                value,
                line,
            } => self.assign(target, *op, value, *line)?,
            Stmt::ExprStmt { expr, line } => {
                let l = *line as u32;
                self.expr(expr, *line)?;
                self.emit(Op::Pop, l);
            }
            Stmt::Import { line, .. } => {
                return Err(format!(
                    "line {}: import must be expanded before compilation",
                    line
                ))
            }
            Stmt::Block(stmts) => self.compile_block(stmts)?,
        }
        Ok(())
    }

    fn assign(
        &mut self,
        target: &AssignTarget,
        op: AssignOp,
        value: &Expr,
        line: usize,
    ) -> Result<(), String> {
        let l = line as u32;
        if let AssignTarget::Var(name) = target {
            let is_const = match self.resolve_local(name) {
                Some(slot) => self.const_slots.contains(&slot),
                None => self.const_globals.borrow().contains(name),
            };
            if is_const {
                return Err(format!(
                    "line {}: cannot assign to constant '{}'",
                    line, name
                ));
            }
        }
        match target {
            AssignTarget::Var(name) => {
                if let Some(slot) = self.resolve_local(name) {
                    match op {
                        AssignOp::Set => {
                            self.expr(value, line)?;
                            self.emit(Op::SetLocal(slot), l);
                        }
                        AssignOp::Pow => {
                            // x **= v  =>  x = pow(x, v)
                            let p = self.global_idx("pow");
                            self.emit(Op::GetGlobal(p), l);
                            self.emit(Op::GetLocal(slot), l);
                            self.expr(value, line)?;
                            self.emit(Op::Call(2), l);
                            self.emit(Op::SetLocal(slot), l);
                        }
                        _ => {
                            self.emit(Op::GetLocal(slot), l);
                            self.expr(value, line)?;
                            let bop = assign_binop(op);
                            self.emit(bop, l);
                            self.emit(Op::SetLocal(slot), l);
                        }
                    }
                } else {
                    let g = self.global_idx(name);
                    match op {
                        AssignOp::Set => {
                            self.expr(value, line)?;
                            self.emit(Op::SetGlobal(g), l);
                        }
                        AssignOp::Pow => {
                            let p = self.global_idx("pow");
                            self.emit(Op::GetGlobal(p), l);
                            self.emit(Op::GetGlobal(g), l);
                            self.expr(value, line)?;
                            self.emit(Op::Call(2), l);
                            self.emit(Op::SetGlobal(g), l);
                        }
                        _ => {
                            self.emit(Op::GetGlobal(g), l);
                            self.expr(value, line)?;
                            let bop = assign_binop(op);
                            self.emit(bop, l);
                            self.emit(Op::SetGlobal(g), l);
                        }
                    }
                }
            }
            AssignTarget::Index { target: t, index: idx } => {
                let ts = self.alloc_temp();
                let is = self.alloc_temp();
                self.expr(t, line)?;
                self.emit(Op::SetLocal(ts), l);
                self.expr(idx, line)?;
                self.emit(Op::SetLocal(is), l);
                match op {
                    AssignOp::Set => {
                        self.emit(Op::GetLocal(ts), l);
                        self.emit(Op::GetLocal(is), l);
                        self.expr(value, line)?;
                        self.emit(Op::SetIndex, l);
                        self.emit(Op::Pop, l);
                    }
                    AssignOp::Pow => {
                        // t[i] **= v  =>  t[i] = pow(t[i], v)
                        self.emit(Op::GetLocal(ts), l);
                        self.emit(Op::GetLocal(is), l);
                        let p = self.global_idx("pow");
                        self.emit(Op::GetGlobal(p), l);
                        self.emit(Op::GetLocal(ts), l);
                        self.emit(Op::GetLocal(is), l);
                        self.emit(Op::GetIndex, l);
                        self.expr(value, line)?;
                        self.emit(Op::Call(2), l);
                        self.emit(Op::SetIndex, l);
                        self.emit(Op::Pop, l);
                    }
                    _ => {
                        self.emit(Op::GetLocal(ts), l);
                        self.emit(Op::GetLocal(is), l);
                        self.emit(Op::GetLocal(ts), l);
                        self.emit(Op::GetLocal(is), l);
                        self.emit(Op::GetIndex, l);
                        self.expr(value, line)?;
                        let bop = assign_binop(op);
                        self.emit(bop, l);
                        self.emit(Op::SetIndex, l);
                        self.emit(Op::Pop, l);
                    }
                }
            }
        }
        Ok(())
    }

    fn expr(&mut self, e: &Expr, fallback_line: usize) -> Result<(), String> {
        match e {
            Expr::Int(i) => {
                let k = self.add_const(Value::Int(*i));
                self.emit(Op::Const(k), fallback_line as u32);
            }
            Expr::Float(f) => {
                let k = self.add_const(Value::Float(*f));
                self.emit(Op::Const(k), fallback_line as u32);
            }
            Expr::Str(s) => {
                let k = self.add_const(Value::Str(Rc::new(s.clone())));
                self.emit(Op::Const(k), fallback_line as u32);
            }
            Expr::Bool(b) => {
                self.emit(if *b { Op::True } else { Op::False }, fallback_line as u32);
            }
            Expr::Nil => {
                self.emit(Op::Nil, fallback_line as u32);
            }
            Expr::Var(name) => {
                if let Some(slot) = self.resolve_local(name) {
                    self.emit(Op::GetLocal(slot), fallback_line as u32);
                } else {
                    let g = self.global_idx(name);
                    self.emit(Op::GetGlobal(g), fallback_line as u32);
                }
            }
            Expr::Unary { op, expr, line } => {
                self.expr(expr, *line)?;
                let opc = match op {
                    UnOp::Neg => Op::Neg,
                    UnOp::Not => Op::Not,
                    UnOp::BitNot => Op::BitNot,
                };
                self.emit(opc, *line as u32);
            }
            Expr::Binary {
                op,
                left,
                right,
                line,
            } => {
                let l = *line as u32;
                match op {
                    BinOp::And => {
                        self.expr(left, *line)?;
                        let jf = self.emit(Op::JumpIfFalse(0), l);
                        self.expr(right, *line)?;
                        let jend = self.emit(Op::Jump(0), l);
                        let here = self.chunk.code.len();
                        self.patch(jf, here);
                        self.emit(Op::False, l);
                        let end = self.chunk.code.len();
                        self.patch(jend, end);
                    }
                    BinOp::Or => {
                        self.expr(left, *line)?;
                        let jt = self.emit(Op::JumpIfTrue(0), l);
                        self.expr(right, *line)?;
                        let jend = self.emit(Op::Jump(0), l);
                        let here = self.chunk.code.len();
                        self.patch(jt, here);
                        self.emit(Op::True, l);
                        let end = self.chunk.code.len();
                        self.patch(jend, end);
                    }
                    BinOp::Coalesce => {
                        self.expr(left, *line)?;
                        self.emit(Op::Dup, l);
                        self.emit(Op::Nil, l);
                        self.emit(Op::Ne, l);
                        let jdone = self.emit(Op::JumpIfTrue(0), l);
                        self.emit(Op::Pop, l);
                        self.expr(right, *line)?;
                        let end = self.chunk.code.len();
                        self.patch(jdone, end);
                    }
                    BinOp::Pow => {
                        // desugar to a call of the global `pow` builtin
                        let g = self.global_idx("pow");
                        self.emit(Op::GetGlobal(g), l);
                        self.expr(left, *line)?;
                        self.expr(right, *line)?;
                        self.emit(Op::Call(2), l);
                    }
                    _ => {
                        self.expr(left, *line)?;
                        self.expr(right, *line)?;
                        let opc = binop_op(*op);
                        self.emit(opc, l);
                    }
                }
            }
            Expr::OptIndex {
                target,
                index,
                line,
            } => {
                let l = *line as u32;
                let ts = self.alloc_temp();
                self.expr(target, *line)?;
                self.emit(Op::SetLocal(ts), l);
                self.emit(Op::GetLocal(ts), l);
                self.emit(Op::Nil, l);
                self.emit(Op::Eq, l);
                let jnil = self.emit(Op::JumpIfTrue(0), l);
                self.emit(Op::GetLocal(ts), l);
                self.expr(index, *line)?;
                self.emit(Op::GetIndex, l);
                let jend = self.emit(Op::Jump(0), l);
                let nil_ip = self.chunk.code.len();
                self.patch(jnil, nil_ip);
                self.emit(Op::Nil, l);
                let end = self.chunk.code.len();
                self.patch(jend, end);
            }
            Expr::MethodCall {
                target,
                method,
                args,
                line,
            } => {
                let l = *line as u32;
                if args.len() > 254 {
                    return Err(format!("line {}: too many arguments (max 254)", line));
                }
                let ts = self.alloc_temp();
                self.expr(target, *line)?;
                self.emit(Op::SetLocal(ts), l);
                // If target is a map containing key `method`, call `target[method](args...)`.
                // Otherwise dispatch via UFCS to `method(target, args...)`.
                let g_type = self.global_idx("type");
                self.emit(Op::GetGlobal(g_type), l);
                self.emit(Op::GetLocal(ts), l);
                self.emit(Op::Call(1), l);
                let c_map = self.add_const(Value::Str(std::rc::Rc::new("map".to_string())));
                self.emit(Op::Const(c_map), l);
                self.emit(Op::Eq, l);
                let j_ufcs1 = self.emit(Op::JumpIfFalse(0), l);
                let g_has = self.global_idx("has");
                self.emit(Op::GetGlobal(g_has), l);
                self.emit(Op::GetLocal(ts), l);
                let c_method = self.add_const(Value::Str(std::rc::Rc::new(method.clone())));
                self.emit(Op::Const(c_method), l);
                self.emit(Op::Call(2), l);
                let j_ufcs2 = self.emit(Op::JumpIfFalse(0), l);
                // Map-method branch
                self.emit(Op::GetLocal(ts), l);
                self.emit(Op::Const(c_method), l);
                self.emit(Op::GetIndex, l);
                for a in args {
                    self.expr(a, *line)?;
                }
                self.emit(Op::Call(args.len() as u8), l);
                let j_end = self.emit(Op::Jump(0), l);
                // UFCS branch: method(target, args...)
                let ufcs_ip = self.chunk.code.len();
                self.patch(j_ufcs1, ufcs_ip);
                self.patch(j_ufcs2, ufcs_ip);
                self.expr(&Expr::Var(method.clone()), *line)?;
                self.emit(Op::GetLocal(ts), l);
                for a in args {
                    self.expr(a, *line)?;
                }
                self.emit(Op::Call((args.len() + 1) as u8), l);
                let end = self.chunk.code.len();
                self.patch(j_end, end);
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                line,
            } => {
                let l = *line as u32;
                self.expr(cond, *line)?;
                let jf = self.emit(Op::JumpIfFalse(0), l);
                self.expr(then_expr, *line)?;
                let jend = self.emit(Op::Jump(0), l);
                let here = self.chunk.code.len();
                self.patch(jf, here);
                self.expr(else_expr, *line)?;
                let end = self.chunk.code.len();
                self.patch(jend, end);
            }
            Expr::Match {
                scrutinee,
                arms,
                line,
            } => {
                let l = *line as u32;
                let tmp = self.alloc_temp();
                self.expr(scrutinee, *line)?;
                self.emit(Op::SetLocal(tmp), l);
                let mut end_jumps: Vec<usize> = Vec::new();
                let mut exhaustive = false;
                for arm in arms {
                    if arm.is_catch_all() {
                        exhaustive = true;
                    }
                    // Or-pattern alternatives must bind the same names; the
                    // arm's bindings are fresh locals that shadow outer names
                    // for its guard and body.
                    let names = arm
                        .binding_names()
                        .map_err(|e| format!("line {}: {}", line, e))?;
                    self.begin_scope();
                    let mut binding_slots: Vec<(String, u16)> = Vec::new();
                    for n in &names {
                        binding_slots.push((n.clone(), self.declare_local(n)));
                    }
                    let mut matched_jumps: Vec<usize> = Vec::new();
                    for pat in &arm.patterns {
                        if let Some(name) = pattern_binding(pat) {
                            // A binding alternative matches every value: bind
                            // the scrutinee and enter the arm. Later
                            // alternatives are unreachable.
                            if let Some((_, slot)) =
                                binding_slots.iter().find(|(n, _)| n == name)
                            {
                                self.emit(Op::GetLocal(tmp), l);
                                self.emit(Op::SetLocal(*slot), l);
                            }
                            matched_jumps.push(self.emit(Op::Jump(0), l));
                            break;
                        }
                        if matches!(pat, Expr::Var(n) if n == "_") {
                            // `_` inside an or-pattern: match anything.
                            matched_jumps.push(self.emit(Op::Jump(0), l));
                            break;
                        }
                        match pat {
                            // Range patterns test the bounds instead of
                            // comparing against a range value: `a..b` matches
                            // `x >= a && x < b`, `a..=b` matches
                            // `x >= a && x <= b` (numbers, and any type the
                            // comparison operators accept, e.g. strings).
                            Expr::Range(start, end) => {
                                self.emit(Op::GetLocal(tmp), l);
                                self.expr(start, *line)?;
                                self.emit(Op::Ge, l);
                                let out = self.emit(Op::JumpIfFalse(0), l);
                                self.emit(Op::GetLocal(tmp), l);
                                self.expr(&end.expr, *line)?;
                                self.emit(if end.inclusive { Op::Le } else { Op::Lt }, l);
                                matched_jumps.push(self.emit(Op::JumpIfTrue(0), l));
                                let next = self.chunk.code.len();
                                self.patch(out, next);
                            }
                            _ => {
                                self.emit(Op::GetLocal(tmp), l);
                                self.expr(pat, *line)?;
                                self.emit(Op::Eq, l);
                                matched_jumps.push(self.emit(Op::JumpIfTrue(0), l));
                            }
                        }
                    }
                    let skip = if arm.patterns.is_empty() {
                        None
                    } else {
                        Some(self.emit(Op::Jump(0), l))
                    };
                    let here = self.chunk.code.len();
                    for j in matched_jumps {
                        self.patch(j, here);
                    }
                    if let Some(g) = &arm.guard {
                        self.expr(g, *line)?;
                        let jf = self.emit(Op::JumpIfFalse(0), l);
                        self.match_arm_body(arm, *line)?;
                        end_jumps.push(self.emit(Op::Jump(0), l));
                        let next = self.chunk.code.len();
                        self.patch(jf, next);
                        if let Some(s) = skip {
                            self.patch(s, next);
                        }
                    } else {
                        self.match_arm_body(arm, *line)?;
                        end_jumps.push(self.emit(Op::Jump(0), l));
                        if let Some(s) = skip {
                            let next = self.chunk.code.len();
                            self.patch(s, next);
                        }
                    }
                    self.end_scope();
                }
                if !exhaustive {
                    // Compile-time warning (not an error): the runtime assert
                    // below still guards the no-match case.
                    eprintln!(
                        "warning: line {}: non-exhaustive match: no wildcard or binding arm",
                        line
                    );
                    // No arm matched: raise a runtime error via assert(false, msg).
                    let gi = self.global_idx("assert");
                    self.emit(Op::GetGlobal(gi), l);
                    self.emit(Op::False, l);
                    let ci = self.add_const(Value::Str(Rc::new(
                        "no matching arm in match".to_string(),
                    )));
                    self.emit(Op::Const(ci), l);
                    self.emit(Op::Call(2), l);
                    self.emit(Op::Pop, l);
                    self.emit(Op::Nil, l);
                }
                let end = self.chunk.code.len();
                for j in end_jumps {
                    self.patch(j, end);
                }
            }
            Expr::Call { callee, args, line } => {
                let l = *line as u32;
                if args.len() > 255 {
                    return Err(format!("line {}: too many arguments (max 255)", line));
                }
                // Higher-order desugaring: map/filter/for_each/reduce compile to
                // an inline loop, so callbacks run through the ordinary Call op.
                if let Expr::Var(name) = callee.as_ref() {
                    if self.resolve_local(name).is_none() {
                        if let Some(kind) = HofKind::from_name(name) {
                            match kind {
                                HofKind::Map => {
                                    if args.len() == 2 {
                                        return self.emit_hof(kind, args, *line);
                                    }
                                }
                                HofKind::Reduce => {
                                    if args.len() == 2 || args.len() == 3 {
                                        return self.emit_hof(kind, args, *line);
                                    }
                                    return Err(format!(
                                        "line {}: reduce expects 2 or 3 arguments (iter, [init,] fn)",
                                        line
                                    ));
                                }
                                _ => {
                                    if args.len() != 2 {
                                        return Err(format!(
                                            "line {}: {} expects 2 arguments (iter, fn)",
                                            line, name
                                        ));
                                    }
                                    return self.emit_hof(kind, args, *line);
                                }
                            }
                        }
                    }
                }
                self.expr(callee, *line)?;
                for a in args {
                    self.expr(a, *line)?;
                }
                self.emit(Op::Call(args.len() as u8), l);
            }
            Expr::Index {
                target,
                index,
                line,
            } => {
                let l = *line as u32;
                self.expr(target, *line)?;
                self.expr(index, *line)?;
                self.emit(Op::GetIndex, l);
            }
            Expr::Array(items) => {
                for it in items {
                    self.expr(it, fallback_line)?;
                }
                self.emit(Op::MakeArray(items.len() as u16), fallback_line as u32);
            }
            Expr::MapLit(pairs, line) => {
                let l = *line as u32;
                if pairs.len() > 32767 {
                    return Err(format!(
                        "line {}: too many entries in map literal (max 32767)",
                        line
                    ));
                }
                // Desugar to `map([k1, v1, k2, v2, ...])`.
                let g = self.global_idx("map");
                self.emit(Op::GetGlobal(g), l);
                for (k, v) in pairs {
                    self.expr(k, *line)?;
                    self.expr(v, *line)?;
                }
                self.emit(Op::MakeArray((pairs.len() * 2) as u16), l);
                self.emit(Op::Call(1), l);
            }
            Expr::Range(a, end) => {
                // `a..b` compiles to a range value. `a..=b` keeps the old
                // desugaring `a..(b + 1)` at the bytecode level so behavior and
                // `.novac` output are unchanged; the `..=` flag only lives in
                // the AST (for the formatter) and is consumed here.
                self.expr(a, fallback_line)?;
                if end.inclusive {
                    // Same fallback line the old `Binary { Add, b, 1 }` node
                    // used: the `..=` token's line.
                    self.expr(&end.expr, end.line)?;
                    let one = self.add_const(Value::Int(1));
                    self.emit(Op::Const(one), end.line as u32);
                    self.emit(Op::Add, end.line as u32);
                } else {
                    self.expr(&end.expr, fallback_line)?;
                }
                self.emit(Op::MakeRange, fallback_line as u32);
            }
            Expr::FnLit { params, body, line } => {
                let l = *line as u32;
                if params.len() > 255 {
                    return Err(format!("line {}: closure has too many parameters", line));
                }
                // Capture every visible local by value (snapshot at creation).
                // Innermost binding wins; order by slot = declaration order.
                let mut cap_map: HashMap<String, u16> = HashMap::new();
                for scope in &self.scopes {
                    for (name, slot) in scope {
                        let e = cap_map.entry(name.clone()).or_insert(*slot);
                        if *slot > *e {
                            *e = *slot;
                        }
                    }
                }
                let mut caps: Vec<(String, u16)> = cap_map.into_iter().collect();
                caps.retain(|(n, _)| !params.contains(n));
                caps.sort_by_key(|(_, s)| *s);
                if caps.len() > 255 {
                    return Err(format!("line {}: closure captures too many variables", line));
                }
                // Reserve the lambda chunk slot, then compile the body.
                let rel = self.extras.borrow().len();
                self.extras.borrow_mut().push(Chunk {
                    name: format!("<closure@{}>", line),
                    arity: params.len() as u8,
                    nlocals: 0,
                    code: Vec::new(),
                    consts: Vec::new(),
                    lines: Vec::new(),
                });
                for (_, slot) in &caps {
                    self.emit(Op::GetLocal(*slot), l);
                }
                let mut lc = FnCompiler::new_shared(
                    &format!("<closure@{}>", line),
                    params.len() as u8,
                    true,
                    self.chunk_base,
                    self.extras.clone(),
                );
                lc.in_lambda = true;
                lc.const_globals = self.const_globals.clone();
                for p in params {
                    lc.declare_local(p);
                }
                for (name, _) in &caps {
                    lc.declare_local(name);
                }
                lc.compile_lambda_body(body, *line)?;
                self.extras.borrow_mut()[rel] = lc.finish();
                self.emit(
                    Op::MakeClosure((self.chunk_base + rel) as u32, caps.len() as u8),
                    l,
                );
            }
        }
        Ok(())
    }
}

/// Strict constant equality for the constant pool: Int(1) and Float(1.0) must
/// NOT dedupe to the same entry.
fn const_eq(a: &Value, b: &Value) -> bool {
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
    false
}

fn binop_op(op: BinOp) -> Op {
    match op {
        BinOp::Add => Op::Add,
        BinOp::Sub => Op::Sub,
        BinOp::Mul => Op::Mul,
        BinOp::Div => Op::Div,
        BinOp::Mod => Op::Mod,
        BinOp::Eq => Op::Eq,
        BinOp::Ne => Op::Ne,
        BinOp::Lt => Op::Lt,
        BinOp::Le => Op::Le,
        BinOp::Gt => Op::Gt,
        BinOp::Ge => Op::Ge,
        BinOp::BitOr => Op::BitOr,
        BinOp::BitXor => Op::BitXor,
        BinOp::BitAnd => Op::BitAnd,
        BinOp::Shl => Op::Shl,
        BinOp::Shr => Op::Shr,
        BinOp::And | BinOp::Or | BinOp::Coalesce => unreachable!("short-circuit ops are compiled with jumps"),
        BinOp::Pow => unreachable!("pow compiles to a call"),
    }
}

fn assign_binop(op: AssignOp) -> Op {
    match op {
        AssignOp::Set => unreachable!("Set is handled separately"),
        AssignOp::Add => Op::Add,
        AssignOp::Sub => Op::Sub,
        AssignOp::Mul => Op::Mul,
        AssignOp::Div => Op::Div,
        AssignOp::Mod => Op::Mod,
        AssignOp::BitAnd => Op::BitAnd,
        AssignOp::BitOr => Op::BitOr,
        AssignOp::BitXor => Op::BitXor,
        AssignOp::Shl => Op::Shl,
        AssignOp::Shr => Op::Shr,
        AssignOp::Pow => unreachable!("Pow is compiled to a pow call"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;
    use crate::parser::parse_program;
    use crate::vm::VM;

    fn compile_src(src: &str) -> Program {
        let tokens = lex(src).expect("lex");
        let stmts = parse_program(tokens).expect("parse");
        compile(&stmts).expect("compile")
    }

    fn run(src: &str) -> VM {
        let program = compile_src(src);
        let mut vm = VM::new();
        vm.run_program(&program).expect("run");
        vm
    }

    fn run_err(src: &str) -> String {
        let program = compile_src(src);
        let mut vm = VM::new();
        vm.run_program(&program).expect_err("must fail")
    }

    fn g(vm: &VM, name: &str) -> String {
        vm.globals()
            .get(name)
            .map(|v| v.display())
            .unwrap_or_else(|| format!("<missing {}>", name))
    }

    #[test]
    fn inclusive_range_keeps_the_old_bytecode() {
        // `1..=3` used to desugar in the parser to `1..3 + 1`; the compiler
        // must still emit exactly that bytecode (same ops, same lines).
        let old = compile_src("let a = 1..3 + 1;\n");
        let new = compile_src("let a = 1..=3;\n");
        assert_eq!(
            crate::bytecode::disassemble(&old),
            crate::bytecode::disassemble(&new),
            "inclusive range bytecode changed"
        );
        assert_eq!(
            crate::serialize::encode(&old),
            crate::serialize::encode(&new),
            ".novac encoding changed"
        );
    }

    #[test]
    fn nested_destructuring_binds_every_level() {
        let vm = run(
            "let [a, [b, c]] = [1, [2, 3]];\n\
             let {x, y: {z}} = {\"x\": 4, \"y\": {\"z\": 5}};\n\
             let [{p}, [q, {r}]] = [{\"p\": 6}, [7, {\"r\": 8}]];\n",
        );
        assert_eq!(g(&vm, "a"), "1");
        assert_eq!(g(&vm, "b"), "2");
        assert_eq!(g(&vm, "c"), "3");
        assert_eq!(g(&vm, "x"), "4");
        assert_eq!(g(&vm, "z"), "5");
        assert_eq!(g(&vm, "p"), "6");
        assert_eq!(g(&vm, "q"), "7");
        assert_eq!(g(&vm, "r"), "8");
    }

    #[test]
    fn nested_destructuring_rhs_runs_once() {
        let vm = run(
            "let calls = 0;\n\
             fn rhs() { calls += 1; return [1, [2, 3]]; }\n\
             let [m, [n, o]] = rhs();\n",
        );
        assert_eq!(g(&vm, "calls"), "1");
        assert_eq!(g(&vm, "m"), "1");
        assert_eq!(g(&vm, "n"), "2");
        assert_eq!(g(&vm, "o"), "3");
    }

    #[test]
    fn nested_destructuring_errors_match_flat_ones() {
        let e = run_err("let [a, [b]] = [1, 2];");
        assert!(e.contains("cannot destructure int as array"), "err: {}", e);
        let e = run_err("let [a, [b]] = 5;");
        assert!(e.contains("cannot destructure int as array"), "err: {}", e);
        let e = run_err("let {k: {j}} = {\"k\": 1};");
        assert!(e.contains("cannot destructure int as map"), "err: {}", e);
        let e = run_err("let {k: {j}} = {\"other\": 1};");
        assert!(e.contains("key not found: k"), "err: {}", e);
        // Same element-count error as the flat form.
        let e = run_err("let [a, b, c] = [1, 2];");
        assert!(e.contains("cannot destructure array of length 2"), "err: {}", e);
    }

    #[test]
    fn range_patterns_match_numbers_in_range() {
        let vm = run(
            "fn bucket(n) {\n\
                 return match n {\n\
                     0..10 => \"low\",\n\
                     10..=99 => \"mid\",\n\
                     _ => \"high\",\n\
                 };\n\
             }\n\
             let a = bucket(0);\n\
             let b = bucket(9);\n\
             let c = bucket(10);\n\
             let d = bucket(99);\n\
             let e = bucket(100);\n\
             let f = match 2.5 { 1..3 => \"float\", _ => \"no\" };\n\
             let h = match 5 { 1 | 5..=8 | 20..30 => \"yes\", _ => \"no\" };\n\
             let i = match 30 { 1 | 5..=8 | 20..30 => \"yes\", _ => \"no\" };\n\
             let j = match 5 { 3..3 => \"empty\", _ => \"none\" };\n",
        );
        assert_eq!(g(&vm, "a"), "low");
        assert_eq!(g(&vm, "b"), "low");
        assert_eq!(g(&vm, "c"), "mid", "inclusive lower bound");
        assert_eq!(g(&vm, "d"), "mid", "inclusive upper bound");
        assert_eq!(g(&vm, "e"), "high");
        assert_eq!(g(&vm, "f"), "float");
        assert_eq!(g(&vm, "h"), "yes");
        assert_eq!(g(&vm, "i"), "no", "exclusive range end");
        assert_eq!(g(&vm, "j"), "none", "empty range");
    }

    #[test]
    fn match_binding_patterns_bind_and_shadow() {
        let vm = run(
            "let n = 99;\n\
             let a = match 7 { 0 => \"zero\", n => f\"got {n}\" };\n\
             let b = match 1 { n => n + 1 };\n\
             let c = n;\n\
             fn double(x) { return match x { x => x * 2 }; }\n\
             let d = double(21);\n",
        );
        assert_eq!(g(&vm, "a"), "got 7");
        assert_eq!(g(&vm, "b"), "2");
        assert_eq!(g(&vm, "c"), "99", "outer binding is restored after the arm");
        assert_eq!(g(&vm, "d"), "42", "binding shadows a parameter");
    }

    #[test]
    fn match_guards_see_bindings() {
        let vm = run(
            "let a = match 5 { n if n > 3 => \"big\", n => f\"small {n}\" };\n\
             let b = match 2 { n if n > 3 => \"big\", n => f\"small {n}\" };\n",
        );
        assert_eq!(g(&vm, "a"), "big");
        assert_eq!(g(&vm, "b"), "small 2");
    }

    #[test]
    fn match_block_arms_yield_their_trailing_expression() {
        let vm = run(
            "let a = match 2 { n => { let d = n * 2; d + 1 } };\n\
             let b = match 2 { n => { n * 2; } };\n\
             let c = match 3 { n => { let t = 3; t + n } };\n\
             fn early(x) { match x { n => { if n < 0 { return \"neg\"; } return f\"ok {n}\"; } } }\n\
             let d = early(-1);\n\
             let e = early(4);\n\
             let found = 0;\n\
             for i in 0..10 { match i { n => { if n == 3 { found = n; break; } } } }\n",
        );
        assert_eq!(g(&vm, "a"), "5");
        assert_eq!(g(&vm, "b"), "nil", "a `;`-terminated statement leaves no value");
        assert_eq!(g(&vm, "c"), "6");
        assert_eq!(g(&vm, "d"), "neg", "return exits the enclosing function");
        assert_eq!(g(&vm, "e"), "ok 4");
        assert_eq!(g(&vm, "found"), "3", "break targets the enclosing loop");
    }

    #[test]
    fn match_or_patterns_bind_consistently() {
        let vm = run("let a = match 8 { n | n => n + 1 };\n");
        assert_eq!(g(&vm, "a"), "9");
        let src = "match 1 { 1 | n => n };";
        let tokens = lex(src).expect("lex");
        let stmts = parse_program(tokens).expect("parse");
        let err = match compile(&stmts) {
            Ok(_) => panic!("mixed bindings must be rejected"),
            Err(e) => e,
        };
        assert!(
            err.contains("or-pattern alternatives must bind the same names"),
            "err: {}",
            err
        );
    }
}
