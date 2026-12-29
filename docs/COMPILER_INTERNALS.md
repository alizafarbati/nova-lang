# Nova Compiler Internals

A walkthrough for compiler hackers: how a Nova source file becomes bytecode,
how each language feature is lowered, where to hook in, and how to test a
change. Everything here is derived from the v0.6.0 source tree; `file:line`
citations are to that tree.

Prerequisites: read `ARCHITECTURE.md` first for the big picture.

Conventions used below:

- `src/...` paths are repository-relative.
- "chunk" = one compiled function body (`bytecode::Chunk`, `src/bytecode.rs:85`).
- `nova disasm` output is real tool output, produced with the release binary.

---

## 1. How a source line becomes bytecode

### 1.1 The pipeline

`compile_source` (`src/main.rs:74-83`), identical in shape to the library's
`nova::compile` (`src/lib.rs:44-53`):

```rust
let tokens = lexer::lex(src)?;                 // src/lexer.rs:103
let stmts  = parser::parse_program(tokens)?;   // src/parser.rs:15
let stmts  = modules::expand(stmts, base)?;    // src/modules.rs:13
let mut program = compiler::compile(&stmts)?;  // src/compiler.rs:47
if env::var("NOVA_NO_OPT").ok().as_deref() != Some("1") {
    optimizer::optimize(&mut program);        // src/optimizer.rs:84
}
```

### 1.2 Worked example

Input file `demo.nova`:

```nova
let x = 2 + 3;
fn add(a, b) { return a + b; }
print(add(x, 4));
```

**Lexer.** `let x = 2 + 3;` becomes
`Let · Ident("x") · Eq · Int(2) · Plus · Int(3) · Semi` (`Tok` variants at
`src/lexer.rs:11-95`).

**Parser.** `parse_stmt` sees `Tok::Let` (`src/parser.rs:158-165`), reads a name,
`=`, one `parse_expr`, and requires a `;` (or `}`). `parse_expr` → `parse_range`
→ … → `parse_term`, so `2 + 3` becomes

```text
Binary { op: Add, left: Int(2), right: Int(3), line: 1 }
```

**Compiler.** `FnCompiler::stmt` (`src/compiler.rs:436`) matches `Stmt::Let`:
evaluate the initializer with `expr` (`:772`), then either `SetLocal` (inside a
function) or `SetGlobal` (top level, `:441-447`).

**Optimizer.** Constant folding turns `Const(2); Const(3); Add` into
`Const(5)` (`src/optimizer.rs:236-265`), appending `5` to the constant pool.

### 1.3 The disassembly, unoptimized

`$env:NOVA_NO_OPT="1"; nova disasm demo.nova`:

```text
--- chunk 0 '<main>' (arity 0, locals 0) ---
0000 Const(0) ; 2
0001 Const(1) ; 3
0002 Add
0003 SetGlobal(2) ; x
0004 GetGlobal(3) ; print
0005 GetGlobal(4) ; add
0006 GetGlobal(2) ; x
0007 Const(5) ; 4
0008 Call(2)
0009 Call(1)
0010 Pop
--- chunk 1 'add' (arity 2, locals 2) ---
0000 GetLocal(0)
0001 GetLocal(1)
0002 Add
0003 Return
```

Read it with the calling convention in mind (`src/vm.rs:442-525`):

- `chunk 0` is `<main>`; `chunk 1` is `add`, hoisted there by `collect_fns`
  (`src/compiler.rs:110-154`) before any body is compiled.
- The constant pool of `<main>` is `0: 2, 1: 3, 2: "x", 3: "print", 4: "add", 5: 4`
  — numbers and *names* share one pool (`global_idx` interns the name string,
  `src/compiler.rs:239-241`).
- `0004-0008`: push `print`, push `add`, push `x`, push `4`, `Call(2)` (call
  `add` with 2 args), then `Call(1)` (call `print` with its result). The operand
  stack at a call is `[callee, arg0, …, argN-1]`.
- `0010 Pop` discards `print`'s return value (`nil`) because the statement's
  value is unused (`Stmt::ExprStmt`, `src/compiler.rs:651-655`).
- In `add`, parameters are locals 0 and 1 and `nlocals = 2` because nothing
  else was declared.

### 1.4 The disassembly, optimized (default)

```text
--- chunk 0 '<main>' (arity 0, locals 0) ---
0000 Const(6) ; 5
0001 SetGlobal(2) ; x
0002 GetGlobal(3) ; print
0003 GetGlobal(4) ; add
0004 GetGlobal(2) ; x
0005 Const(5) ; 4
0006 Call(2)
0007 Call(1)
0008 Pop
--- chunk 1 'add' (arity 2, locals 2) ---
0000 GetLocal(0)
0001 GetLocal(1)
0002 Add
0003 Return
```

Only the first three instructions changed: two pushes and an `Add` collapsed to
one `Const(6)` (constant `6` is the newly interned `5`). Two instructions were
deleted and all following indices shifted down by two.

`NOVA_OPT_TRACE=1` reports the counters (`src/optimizer.rs:93-100`):

```text
opt: folded=1 jumps=0 dead=0 peepholes=0
```

---

## 2. AST shapes

The AST is deliberately small (`src/ast.rs`).

### 2.1 `Expr` (`src/ast.rs:4-54`)

| Variant | Fields | Produced by |
|---|---|---|
| `Int(i64)` / `Float(f64)` / `Str(String)` / `Bool(bool)` / `Nil` | literal | `parse_primary` (`src/parser.rs:823-853`) |
| `Var(String)` | name | identifier |
| `Unary { op, expr, line }` | `UnOp::{Neg, Not, BitNot}` (`:66-72`) | `parse_unary` (`:580-607`) |
| `Binary { op, left, right, line }` | `BinOp` (`:74-100`) | precedence ladder |
| `Call { callee, args, line }` | | `parse_postfix` (`:629-647`) |
| `Index { target, index, line }` | | `t[i]` and `t.field` (`:648-664`) |
| `Array(Vec<Expr>)` | | `[...]` |
| `MapLit(Vec<(Expr, Expr)>, usize)` | key/value pairs + line | `{k: v}` (`:885-907`) |
| `Range(Box<Expr>, Box<Expr>)` | | `a..b`, `a..=b` |
| `Ternary { cond, then_expr, else_expr, line }` | | `c ? a : b` (`:350-365`) |
| `FnLit { params, body, line }` | lambda | `fn(a) { ... }` (`:756-773`) |
| `Match { scrutinee, arms, line }` | `Vec<MatchArm>` | `match` (`:777-821`) |

### 2.2 `Stmt` (`src/ast.rs:120-190`)

`Let`, `Fn`, `If`, `While`, `For { index, var, iter, body }`, `Return`,
`Break`, `Continue`, `Assign { target, op, value }`, `ExprStmt`, `Throw`,
`Try { body, catch_name, catch_body }`, `Block`, `Import`.

Only expressions carry `line` fields; statements carry a `line` of their own
where needed for errors. The compiler passes the statement line down as a
fallback when emitting (`fallback_line` in `FnCompiler::expr`,
`src/compiler.rs:772`).

### 2.3 The REPL is the cheapest AST inspector

`nova repl` then `:ast <expr>` (`src/repl.rs:380-389`) pretty-prints the parsed
expression with `{:#?}`. Real output for `:ast 1 + 2 * 3`:

```text
Binary {
    op: Add,
    left: Int(
        1,
    ),
    right: Binary {
        op: Mul,
        left: Int(
            2,
        ),
        right: Int(
            3,
        ),
        line: 1,
    },
    line: 1,
}
```

Shape of a `match` with an or-pattern and a wildcard (elided sketch, not tool
output): `Match { arms: [MatchArm { patterns: [Int(1), Int(2)], guard: None, body: Str("a") },
MatchArm { patterns: [], guard: None, body: Str("b") }] }` — note that the
wildcard is represented by an **empty** `patterns` vector (`src/ast.rs:58-64`).

Parser-level desugarings (the AST never sees the surface sugar):
`a..=b` → `Range(a, b + 1)` (`src/parser.rs:372-383`), `loop` → `while true`
(`:201-209`), `x.y` → `Index(x, Str("y"))` (`:656-664`), `struct` → constructor
`fn` (`:687-753`), `f"..."` → `"" + "lit" + expr + ...` (`:908-924`),
`elif` → nested `If` (`:337-341`).

---

## 3. Scopes, locals, slots and temps

One `FnCompiler` (`src/compiler.rs:156-170`) compiles one chunk:

```rust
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
    /// Program-relative index of the first lambda chunk (chunks[chunk_base..]).
    chunk_base: usize,
    /// Lambda chunks shared by every FnCompiler in one program.
    extras: Rc<RefCell<Vec<Chunk>>>,
}
```

Rules:

- **Slot allocation is monotonic.** `declare_local` (`:252-257`) and
  `alloc_temp` (`:259-263`) both bump `next_slot`; `end_scope` (`:269-271`) only
  pops the name map. Slots are **never reused** inside a chunk, which is why
  `nlocals` (`finish`, `:273-276`) is simply `next_slot`. Deeply nested code
  therefore grows `nlocals` even when lifetimes don't overlap — correct, just
  not frugal.
- **Resolution walks scopes innermost-first**: `resolve_local` (`:243-250`)
  iterates `self.scopes.iter().rev()`.
- **Top level is not a function.** In `<main>`, `in_function == false`, so
  `let` emits `SetGlobal` and plain variables are globals. Inside any function
  or lambda it emits `SetLocal` (`:441-447`, `:792-799`).
- **Parameters are pre-declared** in the function's first scope before the body
  compiles (`:91-93`).
- **Temps are ordinary slots** with no name; e.g. the `match` scrutinee
  (`:878-880`), the index-assignment target/index (`:726-731`) and the four/five
  HOF temporaries (`:317-321`).
- **Bare expressions vs statements:** `Stmt::ExprStmt` pops the value
  (`:651-655`); a lambda body's final expression is returned implicitly
  (`compile_lambda_body`, `:293-313`).

There is no slot reuse, so `locals` in a disassembly is an upper bound on
simultaneously live slots, not a peak.

---

## 4. Control flow patching

Jumps are emitted with a placeholder target of `0` and back-patched when the
destination is known (`FnCompiler::patch`, `src/compiler.rs:218-227` handles
`Jump`, `JumpIfFalse`, `JumpIfTrue` and `Try`):

```rust
let jf = self.emit(Op::JumpIfFalse(0), l);   // forward branch
self.compile_block(then)?;
let jend = self.emit(Op::Jump(0), l);        // skip the else block
let here = self.chunk.code.len();
self.patch(jf, here);                       // else starts here
...
```

Patterns used by each construct:

| Construct | Shape | Code |
|---|---|---|
| `if/else` | `cond; JumpIfFalse(else); then; Jump(end); else: ...` | `:458-479` |
| `while` | `start: cond; JumpIfFalse(end); body; Jump(start); end:` | `:480-502` |
| `for` | see §5 | `:503-569` |
| `break` | `Jump(0)` collected in `LoopCtx::breaks`, patched to loop end | `:583-594` |
| `continue` | `Jump(0)` collected in `LoopCtx::continues`, patched to the continue point | `:595-614` |
| `a && b` | `a; JumpIfFalse(false); b; Jump(end); false: False; end:` | `:817-827` |
| `a \|\| b` | `a; JumpIfTrue(true); b; Jump(end); true: True; end:` | `:828-838` |
| `c ? a : b` | `c; JumpIfFalse(else); a; Jump(end); else: b; end:` | `:855-871` |

`LoopCtx` (`src/compiler.rs:17-24`) stores the pending break/continue jump
indices, the continue target (`Some(start)` for `while`, `None` for `for` so
continues can be patched to the increment code), and the handler depth at loop
entry so `break`/`continue` from inside a `try` emit the right number of
`EndTry`s first (`:583-613`).

---

## 5. For-loop lowering

`Stmt::For` (`src/compiler.rs:503-569`) compiles to an index loop over any
iterable (array, range, string, map) using the two iteration opcodes `IterLen`
and `IterGet`.

Source:

```nova
let total = 0;
for i in 0..3 { total += i; }
print(total);
```

`NOVA_NO_OPT=1 nova disasm`:

```text
--- chunk 0 '<main>' (arity 0, locals 4) ---
0000 Const(0) ; 0
0001 SetGlobal(1) ; total
0002 Const(0) ; 0
0003 Const(2) ; 3
0004 MakeRange
0005 SetLocal(0)
0006 GetLocal(0)
0007 IterLen
0008 SetLocal(2)
0009 Const(0) ; 0
0010 SetLocal(1)
0011 GetLocal(1)
0012 GetLocal(2)
0013 Lt
0014 JumpIfFalse(28)
0015 GetLocal(0)
0016 GetLocal(1)
0017 IterGet
0018 SetLocal(3)
0019 GetGlobal(1) ; total
0020 GetLocal(3)
0021 Add
0022 SetGlobal(1) ; total
0023 GetLocal(1)
0024 Const(3) ; 1
0025 Add
0026 SetLocal(1)
0027 Jump(11)
0028 GetGlobal(4) ; print
0029 GetGlobal(1) ; total
0030 Call(1)
0031 Pop
```

Slot map: `0` = iterable temp, `1` = index temp, `2` = cached length temp,
`3` = loop variable `i`. The lowering is:

1. `begin_scope`; allocate `it`, `idx`, `len` temps (`:511-514`).
2. Evaluate the iterable once into `it` (`:515-516`).
3. `len = IterLen(it)` **once** (`:517-522`). The comment at `:517-519` explains
   why: strings compute their char count in O(n), so recomputing it per
   iteration made string loops O(n²).
4. `idx = 0`; loop head `if idx < len { ... }` (`:523-530`).
5. Declare the loop variable (and the optional index variable for
   `for i, x in ...`) inside the loop's own scope, fetch `it[idx]` and store it
   (`:531-544`).
6. Compile the body; patch `continue`s to the increment (`:551-556`).
7. `idx = idx + 1; Jump(head)`; patch `break`s and the head jump to the end
   (`:557-567`).

`IterLen`/`IterGet` semantics live in `src/vm.rs:619-665`: arrays by length,
ranges by `end - start`, strings by characters (ASCII fast path), maps by pair
count (iteration yields keys).

Note in the disassembly how constant `0` is shared by `total = 0` and `idx = 0`
(`Const(0)` twice): constant dedup is `const_eq` (`src/compiler.rs:1084-1100`),
which treats `Int(1)` and `Float(1.0)` as different entries but identical ints as
one.

---

## 6. HOF desugaring

`map`, `filter`, `for_each` and `reduce` calls are desugared: when the callee is
a bare `Var(name)`, the name is not shadowed by a local, and the arity matches,
`Expr::Call` compiles an inline loop instead of a call
(`src/compiler.rs:940-983`, `emit_hof` at `:315-434`). `filter`, `for_each` and
`reduce` have no builtin behind them; `map` does (the map constructor), which is
why arity decides which one runs.

- `map(iter, fn)` / `filter(iter, fn)` / `for_each(iter, fn)` require exactly 2
  arguments; `reduce(iter, fn)` or `reduce(iter, init, fn)` accept 2 or 3
  (`:950-975`).
- If a local named `map` exists (`let map = ...`), the check
  `resolve_local(name).is_none()` fails and a normal call is compiled
  (`:948`).
- Temps: `t_it`, `t_f`, `t_i`, `t_out`, `t_acc` (`:317-321`).
- `map`: `out = []; while i < len(it) { push(out, f(it[i])); i += 1; } out`
- `filter`: `out = []; while i < len(it) { if f(it[i]) { push(out, it[i]); } i += 1; } out`
- `for_each`: `while i < len(it) { f(it[i]); i += 1; } nil`
- `reduce` with 2 args seeds `acc = it[0]` (and starts at `i = 1`) when the
  iterable is non-empty, else `acc = nil`; with 3 args `acc = init`
  (`:341-362`).

Disassembly of `let r = map([1, 2], fn(x) { x * 2; });` (`NOVA_NO_OPT=1`):

```text
--- chunk 0 '<main>' (arity 0, locals 5) ---
0000 Const(0) ; 1
0001 Const(1) ; 2
0002 MakeArray(2)
0003 SetLocal(0)
0004 MakeClosure(1, 0) ; chunk 1 captures 0
0005 SetLocal(1)
0006 Const(2) ; 0
0007 SetLocal(2)
0008 MakeArray(0)
0009 SetLocal(3)
0010 GetLocal(2)
0011 GetLocal(0)
0012 IterLen
0013 Lt
0014 JumpIfFalse(29)
0015 GetGlobal(3) ; push
0016 GetLocal(3)
0017 GetLocal(1)
0018 GetLocal(0)
0019 GetLocal(2)
0020 IterGet
0021 Call(1)
0022 Call(2)
0023 Pop
0024 GetLocal(2)
0025 Const(0) ; 1
0026 Add
0027 SetLocal(2)
0028 Jump(10)
0029 GetLocal(3)
0030 SetGlobal(4) ; r
0031 GetGlobal(5) ; print
0032 GetGlobal(4) ; r
0033 Call(1)
0034 Pop
--- chunk 1 '<closure@1>' (arity 1, locals 1) ---
0000 GetLocal(0)
0001 Const(0) ; 2
0002 Mul
0003 Return
```

Gotcha worth knowing: `emit_hof` resolves `push` **as a global at run time**
(`self.global_idx("push")`, `:374`, `:392`), so redefining the global `push`
changes HOF behavior. The `map` HOF and the `map` builtin share a name; the
one-argument form `map(pairs_array)` (emitted by map literals) still reaches the
builtin because the HOF path requires 2 arguments.

---

## 7. Match desugaring

`Expr::Match` compiles to a linear chain of pattern tests (`src/compiler.rs:872-939`):

1. Evaluate the scrutinee once into a temp (`:878-880`).
2. For each arm, for each pattern `p`: `GetLocal(tmp); <p>; Eq; JumpIfTrue(matched)`.
3. If the arm has patterns, emit `Jump(next_arm)` after the tests
   (`:894-898`), patched to just past the arm.
4. If there is a guard: evaluate it, `JumpIfFalse(next)`, then the body and
   `Jump(end)` (`:903-912`). Without a guard: body and `Jump(end)` directly.
5. If **no** arm had an empty `patterns` list (no wildcard), emit a fallback
   `assert(false, "no matching arm in match")` plus `nil` (`:922-934`).
6. Patch all end jumps to the end (`:935-938`).

`match 2 { 1 => "a", 2 => "b", _ => "c" }` (`NOVA_NO_OPT=1`):

```text
--- chunk 0 '<main>' (arity 0, locals 1) ---
0000 Const(0) ; 2
0001 SetLocal(0)
0002 GetLocal(0)
0003 Const(1) ; 1
0004 Eq
0005 JumpIfTrue(7)
0006 Jump(9)
0007 Const(2) ; a
0008 Jump(18)
0009 GetLocal(0)
0010 Const(0) ; 2
0011 Eq
0012 JumpIfTrue(14)
0013 Jump(16)
0014 Const(3) ; b
0015 Jump(18)
0016 Const(4) ; c
0017 Jump(18)
0018 SetGlobal(5) ; y
0019 GetGlobal(6) ; print
0020 GetGlobal(5) ; y
0021 Call(1)
0022 Pop
```

Because patterns are compiled as ordinary expressions, anything expressible can
be a pattern (integers, strings, ranges `1..5`, variables, ...). Matching is
`Op::Eq` on the result, i.e. `Value::eq_value` (`src/vm.rs:357-365`). A guard
`n if n > 5` is simply code emitted after the pattern test.

---

## 8. Closures

`Expr::FnLit` is the only closure constructor (`src/compiler.rs:1023-1078`):

1. Collect all visible locals from all scopes; innermost binding wins
   (keep the largest slot for a duplicated name), drop names shadowed by
   parameters, sort by slot (`:1030-1041`).
2. Reserve a chunk slot in the shared `extras` pool (`:1046-1054`).
3. Emit `GetLocal(slot)` for every capture, in slot order (`:1055-1057`).
4. Compile the lambda in a child `FnCompiler` with `in_lambda = true`:
   parameter slots first, then capture slots (`:1058-1073`).
5. Emit `MakeClosure(chunk_base + rel, ncap)` (`:1074-1077`).

Runtime side (`src/vm.rs`):

- `MakeClosure` (`:552-561`) pops the captures into a `Closure { chunk,
  captures }` stored in `VM::closures`, and pushes
  `Value::Function(CLOSURE_BASE + index)`.
- At `Call` (`:449-463`) a handle `>= CLOSURE_BASE` is translated to
  `(chunk, captures.len())`; the capture values are appended to `locals` after
  the arguments (`:485-489`), so inside the closure body the layout is
  `[param0..paramN-1, cap0..capM-1]`.
- When a program is loaded into a VM that already holds chunks, every
  `MakeClosure` operand is rebased by the chunk offset (`:93-100`).

Example: `fn make_adder(n) { return fn(x) { x + n; }; }` shows the layout
directly:

```text
--- chunk 0 '<main>' (arity 0, locals 0) ---
0000 GetGlobal(0) ; make_adder
0001 Const(1) ; 10
0002 Call(1)
0003 SetGlobal(2) ; add10
0004 GetGlobal(3) ; print
0005 GetGlobal(2) ; add10
0006 Const(4) ; 5
0007 Call(1)
0008 Call(1)
0009 Pop
--- chunk 1 'make_adder' (arity 1, locals 1) ---
0000 GetLocal(0)
0001 MakeClosure(2, 1) ; chunk 2 captures 1
0002 Return
--- chunk 2 '<closure@1>' (arity 1, locals 2) ---
0000 GetLocal(0)
0001 GetLocal(1)
0002 Add
0003 Return
```

`<closure@1>` has `locals 2`: slot 0 is the parameter `x`, slot 1 the captured
`n`.

**Semantics:** captures are a by-value snapshot at the moment `MakeClosure`
executes. Assigning to a captured name inside the closure writes the closure's
own copy, never the outer variable. A closure created inside a loop captures
that iteration's values because the opcode runs each iteration.

---

## 9. Exceptions

Compilation (`Stmt::Try`, `src/compiler.rs:620-644`):

```text
Try(catch_ip)
<body>
EndTry
Jump(end)
catch_ip:  SetLocal(catch_slot)   ; the VM pushes the message string
           <catch body>
end:
```

`Throw` is `expr; Throw` (`:615-619`). The VM (`src/vm.rs`):

- `Handler` (`:28-37`) saves `frames_len`, `cid`, `ip` (catch target), `base`,
  `stack_len`, `locals_len`.
- `Try(t)` (`:670-679`) pushes one. `EndTry` (`:680-684`) pops one. A `Try`
  without a matching `EndTry` on a normal path is an internal error.
- `Throw` (`:685-692`) pops the value and raises it: strings are the message
  verbatim, other values use `display()`.
- `rterr!` (`:133-152`) is shared by every error path in the VM: if a handler
  exists it restores the saved machine state, pushes the message and jumps to
  the catch block; otherwise the error propagates out of `execute` as
  `runtime error in <chunk> at line N: <msg>`.

Interactions:

- `return` inside a `try` body: `Op::Return` pops handlers belonging to the
  frame being left (`:534-540`), so they cannot fire later. Covered by
  `tests/lang.rs:125-137`.
- `break`/`continue` inside a `try` inside a loop: the compiler emits one
  `EndTry` per handler opened inside the loop (`src/compiler.rs:583-613`).
- An error inside the *catch* body is not caught by the same `try` (the
  handler was already popped by the unwind).

Disassembly of `try { throw "boom"; } catch e { print(e); }`:

```text
--- chunk 0 '<main>' (arity 0, locals 1) ---
0000 Try(5)
0001 Const(0) ; boom
0002 Throw
0003 EndTry
0004 Jump(10)
0005 SetLocal(0)
0006 GetGlobal(1) ; print
0007 GetLocal(0)
0008 Call(1)
0009 Pop
```

---

## 10. The optimizer

`optimize` (`src/optimizer.rs:84-102`) runs `optimize_chunk` (`:105-118`) on
every chunk; each chunk iterates `round` (`:124-645`) to a fixpoint with a hard
cap of `MAX_ROUNDS = 16` (`:77`).

### 10.1 Passes

Per the module documentation (`src/optimizer.rs:1-60`), all in one round:

1. **Jump threading** (`:131-149`) — retarget jumps through chains of
   unconditional jumps (`resolve_chain`, `:702`).
2. **Constant folding** (`:190-370`) — `Const a; Const b; binop`,
   `Const; Neg`, `Const; BitNot`, `Const; Not`, `True|False|Nil; Not`, and
   constant conditions before `JumpIfFalse`/`JumpIfTrue`. Folds replicate the
   VM exactly (`fold_binary`, `:1147`; `fold_neg`, `:1132`) and *bail out* when
   the VM would raise (division by zero, overflow, wrong types) so the error
   still fires at the same instruction and line.
3. **Peephole** (`:378-545`) — `push; Pop`, `Dup; Pop`, `GetLocal(s); SetLocal(s)`,
   `Not; JumpIf*` merge, `Jump` to the next instruction, branch inversion.
4. **Dead code elimination** (`:560-642`) — reachability from instruction 0
   with operand-aware successors (`Jump` 1 edge, `Return` none, conditional
   jumps and `Try` 2 edges, `:1006-1031`), then index remapping.
5. **Dead stores** (`:307-319`) — `Const(k); SetLocal(s)` removed when `s` is
   dead-out, computed by bitset liveness (`local_liveness`, `:1036-1092`).
6. **Constant index folding** (`:511-535`) — `Const(target); Const(idx);
   GetIndex` for immutable strings/ranges only (`fold_get_index`, `:1288`).
7. **Algebraic identities** (`:481-510`) — `x + 0`, `x - 0`, `x * 1` only when
   `x` is proven `Int` by the abstract stack analysis.
8. **Double negation** (`:424-439`) — `Not; Not` when the operand is proven
   `Bool`.
9. **Branch inversion** (`:457-480`).

Facts are computed once per round in the current index space:
`abstract_stack_types` (`:837-991`) is a forward linear scan that resets at
jump targets, and `local_liveness` (`:1036`) is a backward bitset dataflow.

### 10.2 Invariants every rewrite must respect

From `src/optimizer.rs:54-60` and the code:

- `chunk.lines` stays parallel to `chunk.code`; a deleted instruction sets
  **both** `code[i] = None` and `lines[i] = None`.
- Never rewrite an instruction that is a jump target. The `targeted` bitmap
  (`:151-164`) guards every pattern (`if !targeted[p1]`).
- A rewrite must be **stack-neutral and side-effect free**; that is also what
  keeps the precomputed `types`/`live_out` facts valid for later matches in
  the same round (`:166-174`).
- Holes are compacted in phase 3 (`:551-558`) with target remapping
  (`map_target`, `:655`); DCE then remaps again (`:607-636`).

### 10.3 How to add an optimizer pass

1. Write the pattern in `round`'s phase-2 loop (`src/optimizer.rs:180-549`)
   or as a new phase. If it needs type or liveness facts, use `slot_type`
   (`:995`) / `local_is_live` (`:1094`).
2. Guard on `targeted[...]` for every instruction you touch.
3. Delete instructions by setting `code[i] = None; lines[i] = None;` and bump
   the matching `OptStats` counter (`:69-74`).
4. Make it stack-neutral, or update every consumer of the stack analysis.
5. Check `NOVA_NO_OPT` differential behavior: `tests/optimizer_v2_lang.rs`
   compares stdout/stderr/exit code of every example with and without the
   optimizer, and asserts the `NOVA_OPT_TRACE=1` line.
6. Add a focused unit test in the `#[cfg(test)]` module at
   `src/optimizer.rs:1379` (it shells out to the binary for differential
   checks).
7. If the pass needs a new fact, extend `ASlot`/`Ty` (`:742-835`) rather than
   recomputing ad hoc.

---

## 11. Adding a builtin

Two routes: the **core** module (`src/builtins.rs`) or an **extension** module
(`src/builtins_*.rs`). Prefer an extension module for anything domain-specific
(like `builtins_map.rs`), the core for general string/array/math/misc helpers.

### 11.1 The id model (read this first)

`FIRST_ID = 10` (`src/builtins.rs:22`), native ids `0..=9` live in `vm.rs`.
The extended id of a name is `FIRST_ID + index in names()`
(`src/builtins.rs:111-127`). `names()` concatenates: core `NAMES` (32), then
`builtins_map`, `builtins_encode`, `builtins_json`, `builtins_crypto`,
`builtins_mathx`, `builtins_io`, `builtins_re`, `builtins_fmtx`,
`builtins_path`, `builtins_time` in exactly that order. Today that is 135
extended names (`nova doc --json` prints 135 entries) for 145 total callable
builtin names.

**Never insert a name in the middle** of a module's `NAMES`: every later id
shifts, and `.novac` constant pools and `Value::Builtin(id)` handles are
id-based. Append at the end of a module's list (or at the end of the last
module).

### 11.2 Core builtin, step by step (e.g. `b_shout`)

1. **Name**: append `"shout"` to `NAMES` (`src/builtins.rs:33-70`).
2. **Doc**: append a `BuiltinDoc` with the same index to `DOCS`
   (`src/builtins.rs:72-105`):
   `BuiltinDoc { name: "shout", signature: "shout(s) -> string", description:
   "...", category: "string" }`. `docs()[i].name == names()[i]` is a tested
   contract (`:838-888`).
3. **Implementation**: add `fn b_shout(args: &[Value]) -> Result<Value, String>`
   near the other string helpers (`:295`+). Use the shared helpers:
   `arity("shout", args, 1)?` (`:263`), `need_str("shout", &args[0])?`
   (`:271`), `str_val(...)` (`:255`).
4. **Dispatch**: add `"shout" => b_shout(&args),` to the `match name` in
   `call` (`:214-247`).
5. **Update the contract test**: `expected_len == 135` at `:858`, and the
   expected-name set at `:898-933`. (This test is what caught every drift in
   the catalog so far.)
6. **C backend (optional)**: `src/codegen_c.rs:19-69` mirrors builtin ids
   0..47 only; anything above is rejected by `nova cc` anyway, so usually
   nothing to do.
7. **Docs**: `nova doc` and `nova gen-guide` regenerate from `docs()`
   automatically (`src/docgen.rs:55`, `:97`). Hand-maintained lists
   (`README.md`, `docs/CHEATSHEET.md`) should be updated by hand.
8. **Tests**: unit tests next to the function in the module's test block
   (`src/builtins.rs:774`) covering success, wrong type, wrong arity. Then a
   `tests_nova/*_test.nova` file (see §13) exercising it end-to-end.

### 11.3 Extension-module builtin (e.g. a new map helper)

Use `src/builtins_map.rs` as the template (it is the smallest complete module,
283 lines):

1. Append the name to that module's `NAMES` (`src/builtins_map.rs:20`) and a
   matching doc to `DOCS` (`:22-59`).
2. Add a `match rel` arm in the module's `call` (`:72-82`) dispatching to your
   new `fn`.
3. Implement it using only the `Value` accessor API (`:10-12` of the module
   docs explain why: representation independence).
4. Update the module's contract test (`:180-197`) and the aggregate count in
   `src/builtins.rs:858`.
5. **Nothing else**: `builtins::names()/docs()/call()` chain the module
   automatically (`src/builtins.rs:115-125`, `:159-208`).

Error-message style: `"<name> expects N argument(s)"` from `arity`, and
`"<name> expects a <type>, got <actual>"` from the `need_*` helpers
(`src/builtins.rs:263-289`).

---

## 12. Adding an opcode

The opcode pipeline has seven stops: five mandatory code changes, one free
(disassembler) and one not applicable (formatter). Case study: the bitwise ops
`BitAnd/BitOr/BitXor/Shl/Shr/BitNot`, which exist in every layer today.

| # | Layer | File / function | What to do |
|---|---|---|---|
| 1 | Definition | `src/bytecode.rs:6-82` | Add the `Op` variant with a doc comment on stack effect. |
| 2 | Bytecode | `src/vm.rs:110-696` | Add the `match op` arm implementing semantics; raise errors with `rterr!`. |
| 3 | Serialization | `src/serialize.rs:115-158`, `:363-448`, `:878-936` | Add an `OP_*` tag constant (append the next free number), an `encode_op` arm (the match is exhaustive, so the compiler forces you), a `decode_op` arm. If operands reference consts/locals/jumps, extend `validate_chunk` (`:1029-1089`). |
| 4 | Compiler | `src/compiler.rs` | Emit it: an expression arm in `expr` (`:772-1081`), or a mapping in `binop_op` (`:1102-1123`) / `assign_binop` (`:1125-1135`) for operators. |
| 5 | Optimizer | `src/optimizer.rs` | `abstract_stack_types` (`:837-991`) has an exhaustive `match` on `Op` — the compiler will force an arm. If it's foldable, add it to `is_binary` (`:1110-1130`) and `fold_binary` (`:1147`). If it is control flow, teach `successors` (`:1006-1031`). |
| 6 | Disassembler | `src/bytecode.rs:102-121` | Nothing to do — it prints `{:?}` of `Op`, so a new variant shows up automatically. Add a `; comment` only if an operand refers to a constant (see `Const`, `GetGlobal`, `MakeClosure`). |
| 7 | Formatter | `src/fmt.rs` | Nothing to do: `fmt` works on the **AST**, not bytecode (`src/fmt.rs:1-4`). |

Mandatory regression pass after adding an opcode:

```powershell
cargo build --release
cargo test --release          # unit + integration, incl. serialize roundtrips
.\target\release\nova.exe test tests_nova
```

The fuzz suite (`tests/fuzz_lang.rs`) also runs programs with and without the
optimizer and corrupts `.novac` files, so a serializer tag mistake is caught
there.

Trace of the bitwise ops through the layers, as a concrete reference:
lexer `&` → `Tok::Amp` (`src/lexer.rs:480-486`), parser `parse_bit_and`
(`src/parser.rs:455-469`), AST `BinOp::BitAnd` (`src/ast.rs:95`), compiler
`binop_op` → `Op::BitAnd` (`src/compiler.rs:1117`), VM arm
(`src/vm.rs:310-343`), serializer tag `OP_BIT_AND = 38`
(`src/serialize.rs:153`), optimizer `is_binary` (`src/optimizer.rs:1124`).

---

## 13. Testing strategy

Two unit-test targets plus eighteen integration suites plus three data-driven
suites. `cargo test --release` runs all of them (1,576 passed, 0 failed,
5 ignored in the 0.13.0 + one-command DX tree).

### 13.1 Unit tests (in-module `#[cfg(test)]`)

The library target runs 641 tests (2 ignored) and the binary target 713
(2 ignored) — they differ because `src/main.rs` also compiles `lsp.rs` and
`benchcmd.rs`, which `lib.rs` does not export. Modules with unit tests: every
`builtins_*` module, `benchcmd`, `capabilities`, `codegen_c`, `codegen_wasm`,
`compiler`, `coverage`, `dap`, `diagnostics`, `docgen`, `fmt`, `lexer`, `lib`,
`lsp`, `mcp`, `modules`, `optimizer`, `pkg`, `repl`, `serialize`,
`testrunner`, `typecheck`, `value`, `vm`. Notably **`parser.rs` has no unit
tests**; it is covered by integration tests and `tests_nova`.

### 13.2 Integration suites (`tests/*.rs`, run against the real binary)

| Suite | Tests | Covers |
|---|---|---|
| `agent_cli_lang.rs` | 17 | agent CLI surface: black-box stdout/stderr/exit-code tests of the agent-facing commands |
| `benchcmd_lang.rs` | 7 | `nova bench` text/JSON reports, patterns, exit codes |
| `cli_lang.rs` | 53 | black-box CLI: every subcommand, exit codes, `.novac` roundtrip, `--json` outputs, error paths |
| `dx_one_command_lang.rs` | 5 | one-command DX: `eval`/`-e` (incl. `--typecheck=strict`, `--json`, `--dry-run`), `new` scaffold + non-empty guard, `doctor` (text + JSON), `completions` (all 4 shells), `install.ps1 -DryRun`/`-LocalPath` |
| `features_lang.rs` | 11 | Stage B language features: `??`, optional chaining `?.`, compound bitwise/shift assignments, `do { } while`, `try`/`catch`/`finally` |
| `fuzz_lang.rs` | 25 | robustness: token soup, generated valid programs (with/without optimizer), corrupt `.novac` truncations/bit flips, pathological nesting, REPL garbage, import edge cases. Scale with `NOVA_FUZZ_N` (1..=20) |
| `io_lang.rs` | 10 | I/O and regex builtins, `NOVA_SANDBOX` gate |
| `lang.rs` | 13 | end-to-end snippets: arithmetic, recursion, loops, arrays, runtime errors (division by zero, arity), caught/uncaught throws, handler cleanup on `return`, disassembler output |
| `optimizer_v2_lang.rs` | 5 | differential: identical stdout/stderr/exit with and without `NOVA_NO_OPT=1`; `NOVA_OPT_TRACE` line |
| `pkg_lang.rs` | 6 | black-box `nova pkg` flows in a scratch project + scratch registry (`NOVA_REGISTRY`), never touching `~/.nova/registry` |
| `r1_ux_fixes_lang.rs` | 5 | regression tests for Milestone M1 (R1.1–R1.4 UX fixes) |
| `repl_v3_lang.rs` | 3 | REPL meta commands over a pipe |
| `scaling_v013_lang.rs` | 4 | v0.13: UFCS + map-method preservation across VM/WASM/C99, generics, flow-sensitive narrowing, column-accurate multi-error diagnostics + `fmt` roundtrip |
| `security_caps_lang.rs` | 3 | structured agent-runtime JSON envelopes + 6-capability least-privilege sandbox + audit log |
| `security_v2_lang.rs` | 5 | directory-scoped `--allow-fs-read`/`--allow-fs-write`, `--limit-mem`/`NOVA_LIMIT_MEM` (E0317), `--dry-run` overlay, MCP `dry_run`/`limit_mem` |
| `stress_limits_lang.rs` | 11 | deep stress, boundary, and differential parity: 100,000-deep tail recursion, large containers, deep nesting, 250-level try/catch/finally, 10,000 closure captures |
| `typecheck_cli_lang.rs` | 9 | black-box `--typecheck` CLI integration (gradual/strict) |
| `typecheck_lang.rs` | 30 | gradual static type checker (`src/typecheck.rs`) |

### 13.3 `tests_nova` (language corpus)

68 `*_test.nova` files run through `nova test tests_nova`; each file is plain
Nova using `assert`, and a file "passes" when it runs without a runtime error
(`src/testrunner.rs:342-353`). They cover the language surface informally:
arrays, strings (unicode, edge cases), maps, structs, closures (incl. deep
capture cases), exceptions (deep/cleanup), match, HOFs, imports, JSON, regex,
f-strings.

Run a subset with `nova test "tests_nova --filter struct --fail-fast"`, or
list with `nova test "tests_nova --list"` (the flags must be part of the quoted
target string; see CONTRIBUTING.md §3).

### 13.4 Examples with goldens

`examples/<name>.nova` + `examples/expected/<name>.out`; `examples/run_all.ps1`
runs each with `nova run` and diffs normalized stdout (61 golden outputs today;
`examples/` holds 68 `.nova` files).
This is the regression net for *observable output*: every example's stdout is
pinned. The examples directory doubles as the differential corpus for the
optimizer (`tests/optimizer_v2_lang.rs`) and the serializer roundtrip tests.

### 13.5 Benchmarks

`bench/**/*.nova` via `nova bench` (`src/benchcmd.rs`) or the historical
`scripts/bench*.ps1` drivers; results are recorded in `bench/RESULTS*.md`.

### 13.6 Which suite do I need for my change?

| Change | Minimum coverage |
|---|---|
| new builtin | its unit tests + a `tests_nova` file |
| new opcode | `cargo test` (serialize roundtrip + fuzz) + `tests_nova` |
| optimizer pass | `tests/optimizer_v2_lang.rs` + a unit test in `optimizer.rs` |
| VM semantics | `tests/lang.rs`, `tests_nova`, examples |
| serializer format | `serialize.rs` roundtrip tests + `tests/fuzz_lang.rs` |
| CLI surface | `tests/cli_lang.rs` |
| C backend | `codegen_c.rs` unit tests + `nova cc` on an example |
| LSP | `lsp.rs` unit tests |
| type checker | `tests/typecheck_lang.rs` + `tests/typecheck_cli_lang.rs` |
| capabilities / limits / dry-run | `tests/security_v2_lang.rs` + `tests/security_caps_lang.rs` |
| one-command DX (`eval`/`new`/`doctor`/`completions`/installers) | `tests/dx_one_command_lang.rs` |
