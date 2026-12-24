# Nova Architecture

Nova is a small scripting language implemented as a zero-dependency Rust crate
(`Cargo.toml` has no `[dependencies]` section). It ships two artifacts from one
source tree: the `nova` CLI binary (`src/main.rs`, declared at `Cargo.toml:7-9`)
and the `nova` library (`src/lib.rs`) used for embedding
(`docs/EMBEDDING.md`, `src/lib.rs:1-10`).

The execution model is a tree-walking front end feeding a stack-based bytecode
VM:

- **compile-time**: source → tokens → AST → (imports inlined) → bytecode →
  optimizer;
- **run-time**: bytecode → `vm::VM` (with globals, closures and an exception
  handler stack);
- **alternative back end**: AST → C99 → gcc (`nova cc`).

The same crate also carries the toolchain around that core: formatter,
`.novac` serializer, LSP server, REPL, test runner and benchmark runner.

---

## 1. System overview

```
                       ┌──────────────────────────── src/main.rs ───────────────────────────┐
                       │  CLI dispatch (run/check/disasm/build/fmt/test/bench/cc/lsp/repl/…) │
                       └───────────────┬─────────────────────────────────────────────────────┘
                                       │
   .nova source ──► lexer.rs ──► parser.rs ──► modules.rs ──► compiler.rs ──► optimizer.rs
                     Tokens       Vec<Stmt>     imports         bytecode::      bytecode::
                                  (ast.rs)     inlined         Program         Program
                                                                                  │
                                                        ┌─────────────────────────┤
                                                        │                         │
                                                        ▼                         ▼
                                                     vm.rs                 serialize.rs
                                              (execute, globals,       (.novac encode/decode
                                               closures, handlers)      with CRC-32 + validation)
                                                        │
                                                        ▼
                                              builtins*.rs (192 catalog names; 10 native in vm.rs)

   parallel paths:
     fmt.rs        source ─► canonical source        (nova fmt)
     codegen_c.rs  AST ─► C99 ─► gcc ─► native exe   (nova cc)
     lsp.rs        JSON-RPC over stdio               (nova lsp)
     repl.rs       persistent VM session             (nova repl)
     testrunner.rs *_test.nova discovery + run      (nova test)
     benchcmd.rs   bench/**/*.nova timing           (nova bench)
     docgen.rs     builtin catalog ─► JSON/markdown (nova doc / gen-guide)
```

Two crate roots compile the same modules twice: `src/lib.rs:12-37` declares the
library modules (no `lsp`, no `benchcmd`), while `src/main.rs:3-30` declares all
of them for the binary. That is why `cargo test` runs two unit-test targets
(the library and the binary) with slightly different test counts.

## 2. The compilation pipeline

The canonical pipeline is `compile_source` in `src/main.rs:74-83`, mirrored by
`nova::compile` in `src/lib.rs:44-53`:

| Stage | Code | Input → Output |
|---|---|---|
| 1. Lex | `lexer::lex` (`src/lexer.rs:103`) | `&str` → `Vec<Token>` (`Token` at `src/lexer.rs:97-101`: `kind: Tok`, `line`) |
| 2. Parse | `parser::parse_program` (`src/parser.rs:15`) | `Vec<Token>` → `Vec<Stmt>` (`src/ast.rs:120`) |
| 3. Expand imports | `modules::expand` (`src/modules.rs:13`) | `Vec<Stmt>` → `Vec<Stmt>` with `import` statements inlined |
| 4. Compile | `compiler::compile` (`src/compiler.rs:47`) | `&[Stmt]` → `bytecode::Program` |
| 5. Optimize | `optimizer::optimize` (`src/optimizer.rs:84`) | `Program` → `Program` (skipped when `NOVA_NO_OPT=1`, `src/main.rs:79`) |
| 6. Run | `vm::VM::run_program` (`src/vm.rs:83`) | `&Program` → `Result<(), String>` |

Error model: every stage returns `Result<_, String>` with `"line N: ..."`
messages from the lexer/parser/compiler and
`"runtime error in <chunk> at line N: ..."` from the VM
(`src/vm.rs:147-150`).

### 2.1 Lexer

Hand-written scanner over `Vec<char>` (`src/lexer.rs:103-509`). It skips a UTF-8
BOM (`:109-112`), tracks line numbers, handles `//` and `/* */` comments
(`:127-156`), numbers with exponents (`:293-342`), keywords/identifiers
(`:344-380`) and all multi-character operators via longest-match on the next two
characters (`:382-502`).

String literals are special: a plain `"..."` keeps braces literal, while
`f"..."` enables interpolation. The lexer itself splits an f-string into
`InterpSeg::Lit` / `InterpSeg::Expr` segments (`src/lexer.rs:5-8`, `:158-291`)
by scanning balanced braces with string-awareness; the parser later re-lexes
each expression segment (`src/parser.rs:930-948`).

### 2.2 Parser

Recursive descent with precedence climbing (`src/parser.rs`). One
`parse_expr` entry (`:350`) descends through the precedence ladder:

```
range (:367)  →  or (:389)  →  and (:405)  →  bit-or (:423)  →  bit-xor (:439)
→  bit-and (:455)  →  equality (:471)  →  comparison (:492)  →  shift (:516)
→  term (:537)  →  factor (:558)  →  unary (:580)  →  power (:609)
→  postfix (:625)  →  primary (:823)
```

`postfix` handles calls `f(...)`, indexing `t[i]` and field access `x.y`, which
is desugared to `x["y"]` (`src/parser.rs:656-664`). Notable desugarings that
happen in the parser, so the AST stays small:

| Surface syntax | AST produced | Code |
|---|---|---|
| `a..=b` | `Range(a, b + 1)` | `src/parser.rs:372-383` |
| `loop { }` | `While(Bool(true), body)` | `src/parser.rs:201-209` |
| `x.field` | `Index(x, Str("field"))` | `src/parser.rs:656-664` |
| `struct P { x, y = 0 };` | hoisted `fn P(x, y) { if y == nil { y = 0; } return {"x": x, "y": y}; }` | `src/parser.rs:687-753` |
| `f"a {x}"` | `"" + "a" + x` (left-assoc `+` chain) | `src/parser.rs:908-924` |
| `elif` | nested `If` statement | `src/parser.rs:337-341` |

`MatchArm` (`src/ast.rs:58-64`) keeps literal patterns, an optional guard and
the arm body; the parser sets `no_pipe` while reading patterns so `1 | 2` is two
patterns, not bitwise-or (`src/parser.rs:9-11`, `:789-793`).

### 2.3 Module expansion

`modules::expand` (`src/modules.rs:13-47`) walks statements, and for each
`Stmt::Import` lexes and parses the file at `base.join(path)`, recursively
expanding its imports before splicing the statements in place. A `HashSet` of
canonicalized paths guarantees each file is inlined at most once (`:28-31`), so
diamond imports and cycles are harmless. There are no namespaces: every imported
definition lands in the same global scope.

---

## 3. Value representation

`Value` (`src/value.rs:37-43`) is a 16-byte tagged struct, verified with
`std::mem::size_of` (`Value = 16 bytes, Option<Value> = 16 bytes`):

```rust
/// Tagged runtime value (16 bytes).
pub struct Value {
    tag: Tag,
    payload: u64,
    /// Keeps `Value` `!Send` + `!Sync` (it owns `Rc`s), matching the
    /// thread-affinity of the enum representation it replaces.
    _marker: PhantomData<*const ()>,
}
```

`Tag` (`src/value.rs:21-34`) has ten kinds:

| Tag | payload holds | Accessors |
|---|---|---|
| `Nil` | unused | `is_nil()` (`:340`) |
| `Bool` | `0`/`1` | `as_bool()` (`:344`) |
| `Int` | `i64` bits | `as_int()` (`:352`) |
| `Float` | `f64::to_bits` | `as_float()` (`:360`), `as_num()` (`:368`) |
| `Str` | `Rc<String>` raw pointer | `as_str()` (`:376`), `as_str_ref()` (`:439`) |
| `Array` | `Rc<RefCell<Vec<Value>>>` raw pointer | `as_array()` (`:388`), `as_array_cell()` (`:447`) |
| `Range` | `Rc<(i64, i64)>` raw pointer | `as_range()` (`:413`) |
| `Function` | `usize` chunk handle (or closure handle) | `as_function()` (`:421`) |
| `Builtin` | `u8` builtin id | `as_builtin()` (`:429`) |
| `Map` | `Rc<RefCell<Vec<(Value, Value)>>>` raw pointer | `as_map()` (`:401`), `as_map_cell()` (`:455`) |

Heap-bearing kinds store raw `Rc` pointers in the payload, and `Clone`/`Drop`
are implemented by hand (`src/value.rs:179-226`) to keep the strong counts
balanced. `Map` is an insertion-ordered association list, so map operations are
O(n) (`map_get_cell` at `:530`, `map_set_cell` at `:541`, `map_del_cell` at
`:553`).

Semantics baked into `Value`:

- `truthy()` (`:234-243`): `nil`, `false`, `0`, `0.0` and `""` are falsy;
  everything else is truthy.
- `display()` (`:261-297`): user-facing text. Strings are raw, arrays are
  `[1, 2]`, maps are `{"k": v}` (string keys quoted), floats that are integral
  print without a fractional part.
- `eq_value()` (`:299-336`): structural equality for strings/arrays/maps,
  cross-type numeric equality between `Int` and `Float`.

## 4. Chunk / Program model

Bytecode is organized as `Chunk` and `Program` (`src/bytecode.rs:85-100`):

```rust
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
```

Conventions: `chunks[0]` is always the entry point; named functions occupy
`chunks[1..1+fn_count]` (`src/compiler.rs:47-108`); lambda chunks are appended
after them from the shared `extras` pool (`src/compiler.rs:98-99`). Jump
targets are instruction indices within the chunk, and `target == code.len()`
means "fall off the end" (implicit `return nil`, `src/vm.rs:156-175`; the
serializer documents the same rule at `src/serialize.rs:62`).

The instruction set is `Op` (`src/bytecode.rs:6-82`): 44 variants covering
constants and globals, locals, arithmetic/comparison/bitwise ops, jumps, calls,
aggregates (`MakeArray`, `MakeRange`), indexing, iteration (`IterLen`,
`IterGet`), `MakeClosure`, and the exception trio `Try`/`EndTry`/`Throw`.
`disassemble` (`:102-121`) renders a `Program` as the `--- chunk N 'name'
(arity A, locals L) ---` text used by `nova disasm`.

## 5. The VM: frames, operand stack and call convention

`VM` (`src/vm.rs:39-43`) owns `chunks: Vec<Chunk>`, `globals: HashMap<String,
Value>` and `closures: Vec<Closure>`. `VM::new` (`:46-69`) eagerly installs the
10 native builtins (`print`…`range`, ids `0..=9`) and every extended builtin
from `builtins::names()` as globals.

`execute` (`src/vm.rs:110-696`) is one big loop with four machine stacks:

| State | Type | Role |
|---|---|---|
| operand stack | `Vec<Value>` | expression temporaries |
| locals | `Vec<Value>` | one flat stack shared by all frames |
| frames | `Vec<Frame>` | saved caller state (`chunk`, `ip`, `base`) |
| handlers | `Vec<Handler>` | active exception handlers |

The *active* frame's `cid`/`ip`/`base` live in plain locals, so a call is a
three-word struct move rather than a heap allocation (`src/vm.rs:10-17`,
`:494-501`).

**Call convention** (`Op::Call`, `src/vm.rs:442-525`): before a call the
operand stack is `[callee, arg0, …, argN-1]`.

1. Arity is checked exactly against `chunks[fn_chunk].arity` (`:473-479`).
2. Arguments are drained from the operand stack into `locals`, the callee is
   discarded, and closure captures (if any) are appended after the arguments
   (`:483-489`).
3. `new_base = locals.len() - (argc + ncap)`; the frame is padded to
   `max(nlocals, argc + ncap)` slots with `nil` (`:490-493`).
4. The caller's `(chunk, ip, base)` is pushed as a `Frame`, then `cid/ip/base`
   switch to the callee.

`Op::Return` (`:526-545`) pops the return value, truncates `locals` back to the
frame's `base`, restores the caller and pushes the value. Falling off the end of
a chunk does an implicit `return nil` (`:156-175`). Both paths drop any
exception handlers registered by the frame being left (`:164-170`,
`:534-540`).

`GetLocal(s)` reads `locals[base + s]` and `SetLocal(s)` writes it
(`:219-226`) — slots are frame-relative.

Fast paths: int `Add/Sub/Mul` operate directly on `as_int()` before falling
back to the generic value helpers (`:227-262`); comparison ops likewise
(`:375-426`). The arithmetic/compare helpers (`add_values` `:910`, …,
`compare_values` `:1012`) define the full type-coercion matrix (int/float
mixing, string concatenation, etc.). Division and modulo by zero raise runtime
errors (`:267-269`, `:285-287`).

Indexing is `get_index` (`src/vm.rs:1031-1090`): maps first (any key type),
then arrays/strings/ranges with negative-index support. `SetIndex`
(`:582-618`) mutates arrays in place and maps via `map_set_cell`, pushing the
assigned value.

Undefined globals produce a "did you mean" message built from a Levenshtein
distance over existing global names (`undefined_var_msg`, `src/vm.rs:1124-1147`).

## 6. Closures

A closure is `Closure { chunk: usize, captures: Vec<Value> }`
(`src/vm.rs:22-26`). Function handles are `usize`s stored in `Value`'s payload;
handles at or above `CLOSURE_BASE = 1 << 40` index the VM closure table instead
of the chunk list (`src/vm.rs:19-20`, checked at `:449-463`).

At compile time, `Expr::FnLit` (`src/compiler.rs:1023-1078`) collects **every
visible local** by name (innermost binding wins, ordered by slot), removes names
that are shadowed by parameters, and emits `GetLocal(slot)` for each capture
before `MakeClosure(chunk_index, ncap)` (`:1030-1077`). The lambda's chunk is
compiled eagerly into the shared `extras` vector, with parameter slots declared
first and capture slots after them (`:1058-1073`).

At run time `Op::MakeClosure` (`src/vm.rs:552-561`) pops `ncap` values off the
stack and pushes `Value::Function(CLOSURE_BASE + index)`. Captures are a **by-value
snapshot at closure-creation time**; because the opcode executes every time the
`FnLit` is evaluated, closures created in a loop capture that iteration's values.
Inside the closure the captures are ordinary locals (slots after the
parameters), so reads/writes never alias the outer variable.

`Program::chunks` are rebased when a program is loaded into a VM that already
has chunks (REPL): `run_program` adds the current chunk offset to every
`Op::MakeClosure` target (`src/vm.rs:83-102`).

## 7. Exception handlers

`try`/`catch`/`throw` is implemented with an explicit handler stack:

- `Handler` (`src/vm.rs:28-37`) records `frames_len`, `cid`, `ip` (the catch
  block), `base`, `stack_len` and `locals_len`.
- `Op::Try(t)` (`:670-679`) pushes a handler targeting instruction `t`.
- `Op::EndTry` (`:680-684`) pops it on normal completion.
- `Op::Throw` (`:685-692`) converts the value to a message (string as-is, other
  values via `display()`) and raises it.
- The `rterr!` macro (`:133-152`) is the single raise path used by every
  fallible opcode: if a handler is active it truncates the operand stack,
  locals and frames to the recorded sizes, restores `cid/ip/base`, pushes the
  message string and continues at the catch block. Otherwise it returns
  `Err("runtime error in <chunk> at line N: <msg>")`.

The compiler emits `Try(catch_ip)` … body … `EndTry; Jump(end)`; the catch
entry binds the message to a fresh local via `SetLocal` (`src/compiler.rs:620-644`).
`break`/`continue` inside a try body emit one `EndTry` per handler opened inside
the loop (`src/compiler.rs:17-24`, `:583-613`), and `return` is cleaned up by the
frame-pop logic in the VM.

## 8. Builtin dispatch

Builtins are ordinary `Value::Builtin(u8)` globals (`src/vm.rs:52-67`).

- Ids `0..=9` are native, implemented in `native_builtin` (`src/vm.rs:751-908`):
  `print len push pop str int float type assert range`. The VM passes them a
  slice over the operand stack, so they allocate no argument vector
  (`src/vm.rs:510-521`).
- Ids from `FIRST_ID = 10` (`src/builtins.rs:22`) are dispatched by
  `builtins::call` (`src/builtins.rs:152-249`), keyed off the `NAMES` table so
  id and name can never drift. The core module owns 32 names; the extension
  modules (`builtins_map`, `builtins_encode`, `builtins_json`,
  `builtins_crypto`, `builtins_mathx`, `builtins_io`, `builtins_re`,
  `builtins_fmtx`, `builtins_path`, `builtins_time`, `builtins_system`,
  `builtins_bits`, `builtins_net`, `builtins_misc`, `builtins_http`,
  `builtins_threads`, `builtins_zip`) are appended in a fixed order in
  `names()` and chained in the same order in `call()`.

That yields **202 callable builtin names** (`10` native + `192` extended,
`nova doc --json` prints the 192 extended ones). Each extension module keeps
`names()`/`docs()` index-aligned and implements `call(rel, args)`.

Four call forms are compiler desugarings rather than ordinary calls: `map`,
`filter`, `for_each`, `reduce` compile to inline loops (`HofKind`,
`src/compiler.rs:26-45`, `:315-434`) when called with the expected arity and not
shadowed by a local. `filter`, `for_each` and `reduce` exist *only* that way;
`map` is also a real builtin (the map constructor). Because of the arity rule,
`map(xs, fn)` is the higher-order form while `map([k1, v1, …])` (one argument,
as emitted for map literals) reaches the builtin map constructor.

## 9. CLI surface

Dispatch is a `match` on `args[1]` in `main` (`src/main.rs:132-387`). Usage text
is `print_usage` (`:38-56`).

| Command | Implementation | Notes |
|---|---|---|
| `nova run <file>` | `run_path` `:108-121` | `.nova` source or `.novac` bytecode |
| `nova check <file>` | `:155-177` | prints `ok: N chunk(s), M function(s), K instruction(s)` |
| `nova disasm <file>` | `:178-193` → `bytecode::disassemble` | source or bytecode |
| `nova build <file> [-o out]` | `:194-232` → `serialize::encode_file` | default output `<stem>.novac` |
| `nova fmt [--check] <file>` | `:233-267` → `fmt::format_source` | `--check` compares exact text |
| `nova test [dir|file] [--json]` | `:268-275` → `testrunner::run` | `--filter`, `--list`, `--fail-fast` only when embedded in the target string (`nova test "tests_nova --list"`) |
| `nova bench [pattern] [--runs N] [--json]` | `:288` → `benchcmd::run` | discovers `bench/**/*.nova` |
| `nova cc <file> [-o exe] [--emit-c]` | `:290-371` → `codegen_c::compile_to_c` | gcc `-O2 -std=c99 … -lm` |
| `nova lsp` | `:289` → `lsp::run` | stdio JSON-RPC |
| `nova repl` | `:372` → `repl::run` | |
| `nova doc [--json]` | `:276-283` → `docgen::{builtins_json, guide_markdown}` | |
| `nova gen-guide` | `:284-287` | prints `guide_markdown()` |
| `nova version` / `help` | `:373-380` | |
| `nova <file>` | `:381` | shorthand for `run` |

CLI arguments after the script are exposed to Nova code through `args()`
(`builtins_io::set_argv`, `src/main.rs:139-145`).

Environment variables:

| Variable | Effect |
|---|---|
| `NOVA_NO_OPT=1` | skip the optimizer (`src/main.rs:79`, `src/lib.rs:49`) |
| `NOVA_OPT_TRACE=1` | optimizer stats line on stderr (`src/optimizer.rs:93-100`) |
| `NOVA_SANDBOX=1` | filesystem builtins refuse to touch disk (`src/builtins_io.rs:93-94`) |
| `NOVA_FUZZ_N` | scales fuzz test case counts (1..=20, `tests/fuzz_lang.rs:22`) |

## 10. The C backend

`nova cc` is a second, independent back end: `codegen_c::compile_to_c`
(`src/codegen_c.rs:2826-2855`) takes the expanded AST and emits one
self-contained C99 file. The generated program embeds a runtime prelude
(`PRELUDE`, `src/codegen_c.rs:79`) that reimplements Nova values in C
(`NvVal` tagged union, heap strings/arrays/maps) with the same display,
arithmetic and comparison semantics, plus a builtin table
(`BUILTINS`, `:19-69`) that must mirror `builtins.rs` order.

It compiles the full language: `match` (including range and binding patterns),
closures, `try`/`catch`/`throw`, maps, labeled loops and destructuring all have
C implementations in the prelude, and the builtin table mirrors the full
catalog. Known gaps: `http_request` supports plaintext HTTP only on this
backend, and Unicode tables beyond Latin-1 / `{:.N}` rounding follow the
prelude's documented limits (see README → Limits). Function hoisting and
global/local analysis mirror the bytecode compiler (`:2827-2853`).

## 11. LSP, REPL, test runner and friends

| Tool | Entry point | What it does |
|---|---|---|
| LSP | `lsp::run` (`src/lsp.rs:1993-2016`) | JSON-RPC 2.0 over stdio with `Content-Length` framing; `handle_message` (`:1858-1990`) serves `initialize`, `didOpen/didChange/didClose` (→ `publishDiagnostics`), `hover`, `completion`, `signatureHelp`, `documentSymbol`, `formatting`, `shutdown`, `exit`. Includes a hand-rolled JSON parser/serializer (`Json`, `:38-45`). |
| REPL | `repl::run` (`src/repl.rs:85`) | persistent `VM`; tries the input as one expression (echoing non-`print` values), else as a program, buffering on "unexpected end of input". Meta commands in `handle_meta` (`:328-420`), listed in `META_COMMANDS` (`:423-427`): `:help :quit :exit :vars :funcs :version :builtins :history :clear :bench :save :type :doc :time :ast :disasm :reset :load :import :complete`. |
| Test runner | `testrunner::run`/`run_with_options` (`src/testrunner.rs:70`, `:91`) | discovers `*_test.nova` (file arg runs any file), runs each in-process via `run_file` (`:342`) through lex→parse→modules→compile→optimize→VM; a file passes if it runs without error (assert failures are runtime errors). `--json` is read from argv; `--list`, `--filter`, `--fail-fast` are parsed out of the target string. |
| Bench runner | `benchcmd::run` (`src/benchcmd.rs:45`) | compiles each `bench/**/*.nova` once, times N runs on a fresh VM, reports min/median. |
| Formatter | `fmt::format_source` (`src/fmt.rs:93`) | lex→parse→pretty-print with comment re-attachment and f-string re-sugaring; idempotent and AST-preserving (`src/fmt.rs:74-76`). |
| Doc generator | `docgen::builtins_json` (`src/docgen.rs:55`), `guide_markdown` (`:97`) | builtin catalog from `builtins::docs()`. |

## 12. Module map

Every file under `src/` (line counts from `@(Get-Content <file>).Count` on the
v0.6.0 tree):

| File | Lines | Role | Key types / functions (line) |
|---|---|---|---|
| `lib.rs` | 154 | library root + embedding API | `compile` (44), `run` (57), `Engine` (66), `Engine::eval` (77) |
| `main.rs` | 387 | CLI binary | `print_usage` (38), `compile_source` (74), `run_path` (108), `main` (132) |
| `lexer.rs` | 509 | tokenizer | `Tok` (11), `Token` (97), `lex` (103) |
| `ast.rs` | 190 | AST types | `Expr` (4), `MatchArm` (58), `UnOp` (66), `BinOp` (74), `AssignOp` (102), `AssignTarget` (113), `Stmt` (120) |
| `parser.rs` | 949 | recursive-descent parser | `parse_program` (15), `parse_expression` (29), `parse_expr` (350), `parse_struct_decl` (687), `parse_match` (777) |
| `modules.rs` | 48 | import inlining | `expand` (13) |
| `value.rs` | 638 | runtime value | `Tag` (23), `Value` (37), `Clone` (179), `Drop` (205), `truthy` (234), `display` (261), `eq_value` (299), `map_*_cell` (530/541/553) |
| `bytecode.rs` | 121 | instruction set + program model | `Op` (6), `Chunk` (85), `Program` (95), `disassemble` (102) |
| `compiler.rs` | 1135 | AST → bytecode | `compile` (47), `collect_fns` (110), `FnCompiler` (156), `emit` (211), `patch` (218), `emit_hof` (315), `stmt` (436), `assign` (667), `expr` (772) |
| `optimizer.rs` | 2808 | bytecode optimizer | `OptStats` (69), `optimize` (84), `optimize_chunk` (105), `round` (124), `abstract_stack_types` (837), `local_liveness` (1036) |
| `vm.rs` | 1147 | bytecode VM | `Frame` (13), `CLOSURE_BASE` (20), `Closure` (23), `Handler` (30), `VM` (39), `run_program` (83), `execute` (110), `rterr!` (133), `native_builtin` (751), `get_index` (1031) |
| `builtins.rs` | 1698 | core stdlib + dispatch | `FIRST_ID` (22), `BuiltinDoc` (26), `NAMES` (33), `DOCS` (72), `names` (111), `docs` (130), `call` (152) |
| `builtins_map.rs` | 283 | 6 map builtins | `NAMES` (20), `names` (62), `docs` (67), `call` (72) |
| `builtins_encode.rs` | 1485 | 22 string + encoding builtins | `NAMES` (22) |
| `builtins_json.rs` | 1224 | 4 JSON builtins | `NAMES` |
| `builtins_crypto.rs` | 910 | 6 hashes + 5 random | `NAMES` |
| `builtins_mathx.rs` | 539 | 18 trigonometry/utility math | `NAMES` |
| `builtins_io.rs` | 366 | 13 I/O builtins | `NAMES`, `set_argv`, sandbox gate (93) |
| `builtins_re.rs` | 914 | 6 regex builtins | `NAMES` |
| `builtins_fmtx.rs` | 1068 | 12 formatting builtins | `NAMES` |
| `builtins_path.rs` | 416 | 6 path builtins | `NAMES` |
| `builtins_time.rs` | 528 | 5 time builtins | `NAMES` |
| `fmt.rs` | 1997 | canonical formatter | `format_source` (93), `format_stmts` (121), `Fmt` (981) |
| `docgen.rs` | 438 | builtin documentation | `json_escape` (30), `builtins_json` (55), `guide_markdown` (97) |
| `serialize.rs` | 2323 | `.novac` v2 encoder/decoder | `encode` (201), `encode_file` (209), `encode_op` (363), `decode` (682), `decode_file` (777), `decode_op` (878), `validate_chunk` (1029) |
| `codegen_c.rs` | 2971 | AST → C99 | `BUILTINS` (19), `PRELUDE` (79), `validate_stmts` (1919), `Cg` (2078), `compile_to_c` (2826) |
| `repl.rs` | 1036 | interactive REPL | `run` (85), `handle_meta` (328), `META_COMMANDS` (423), `cmd_bench` (741) |
| `lsp.rs` | 2571 | language server | `Json` (38), `JsonParser` (84), `handle_message` (1858), `run` (1993) |
| `testrunner.rs` | 611 | `nova test` | `run` (70), `run_with_options` (91), `execute_files` (317), `run_file` (342) |
| `benchcmd.rs` | 426 | `nova bench` | `run` (45) |

Supporting trees: `tests/*.rs` (Rust integration suites), `tests_nova/*.nova`
(language test corpus), `examples/` + `examples/expected/` (golden outputs),
`bench/` (benchmarks), `scripts/` (bench drivers), `spec/nova.ebnf` (grammar),
`docs/` (guides, this architecture note lives at the root).

## 13. Cross-cutting invariants

These hold throughout the codebase and are the first thing to check when
changing it:

1. **`Chunk::lines` stays parallel to `Chunk::code`** — the optimizer repairs it
   defensively (`src/optimizer.rs:107-111`) and the serializer rejects a
   `lines_len` that differs from `code_len` (`src/serialize.rs:844-851`).
2. **Every jump target is remapped when instructions are deleted** — the
   optimizer's compaction/DCE phases (`src/optimizer.rs:551-644`) and the
   serializer's validation (`src/serialize.rs:1074-1084`) both enforce this.
3. **`names()` and `docs()` stay index-aligned** in every builtins module, and
   the test at `src/builtins.rs:838-953` proves it for the whole catalog.
4. **`Value` is only inspected through its accessor API** in builtins,
   serializer and optimizer, never via pattern matching on representation
   (`src/builtins.rs:11-13`, `src/serialize.rs:451-452`).
5. **Semantics are differential-tested**: every optimizer change must keep
   identical stdout/stderr/exit codes with and without `NOVA_NO_OPT=1`
   (`tests/optimizer_v2_lang.rs:1-4`), and the C backend's generated code is
   asserted at the string level in `src/codegen_c.rs:2910-2970` plus compared
   to VM output by hand on the examples (`examples/hello.c`, `fib.c`, …).
