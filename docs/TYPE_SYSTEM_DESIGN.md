# Nova Static Type System — Design & Test Plan

**Status:** IMPLEMENTED — shipped in Nova 0.12.0. This document is retained as the
design rationale; the implementation summary and deviations are in §22 at the end.

**Baseline:** Nova 0.11.0 at `b303d3d` (after commit `d87003d`, formatter hint fidelity).

**Deliverables covered here:** type-system design, type representation, checker architecture,
scope & symbol resolution, diagnostic codes, test matrix, compatibility analysis, performance
considerations, rollout tasks, open questions.

---

## 1. Executive summary

| Question | Decision (proposed) |
|---|---|
| Is Nova becoming statically typed? | No. Nova stays a dynamically typed language. Static checking is **opt-in, gradual, and erased** before bytecode generation. |
| Default behaviour | `dynamic`: **identical** to today (parser keeps its literal-only check). Zero behavioural change until a later release flips the default after a soak period. |
| What gets checked | Type **annotations** (`let x: int`, `fn f(a: int) -> string`, struct params) plus what is inferable from them. Unannotated code stays dynamic. |
| Modes | `dynamic` (default now) · `gradual` (annotations are hard, rest soft) · `strict` (inferred types hard; every fn param/return must be annotated). |
| Where the checker runs | New module `src/typecheck.rs`, between `modules::expand` and `compiler::compile`. It **never mutates the AST or bytecode**. VM, C backend, WASM backend, `.novac` format are untouched. |
| Type model | Small closed structural type algebra: `Any, Never, Nil, Bool, Int, Float, Str, Range, Array(T), Map(K,V), Fn(FnSig), Union(..)`. No nominal struct types (structs are maps), no user generics in v1. |
| Numeric model | `int` and `float` are **distinct** (like the runtime): mixed arithmetic widens to `float` in arithmetic, but `int` is not silently assignable to a `float` slot. |
| Diagnostics | New stable family **E0800–E0812** registered in `diagnostics.rs` so `nova explain E08xx`, `nova run --json` and `nova check --json` all work. Message style keeps the existing `line N: ...` convention. |
| Hint carrying | Hints move from a parser side-table into optional fields on `Stmt::Let` / `Stmt::Fn` (Option A below) so imports and namespace renames preserve them; the existing slot APIs stay as wrappers. |
| Backends | Unaffected by construction: checking is compile-time-only and hints remain runtime-inert. Same checker result for VM / C / WASM / REPL / tests. |

**The one-line summary:** a real, gradual, erased static type system that is loudly useful when
you annotate and completely invisible when you do not.

---

## 2. Goals and non-goals

### Goals

1. Turn Nova's current "literal-only hint check" into a genuine compile-time type check:
   declarations, assignments, calls, returns, operators, indexing, iteration, closures,
   higher-order functions, match/ternary joins.
2. Stay **gradually typed**: dynamic programs written for 0.11 continue to run and check
   exactly as before.
3. Produce **structured, stable diagnostics** with codes, line numbers, and actionable hints.
4. Keep the checker **erased**: zero runtime cost, zero bytecode change, zero backend divergence.
5. Be **predictable for LLMs and agents**: rules must be explainable by the same tables we
   ship in docs and by `nova explain E08xx`.
6. Stay dependency-free and small: one new source file plus one builtin-signature table,
   no crates, no new IR.

### Non-goals (v1)

- Flow-sensitive typing / control-flow narrowing (`if x != nil { x + 1 }`), SSA, type guards.
- Generic user functions, type classes, traits, dependent or refinement types.
- Nominal record types or distinct struct types (structs remain maps).
- Compile-time exhaustiveness analysis for `match` (existing warning stays as-is; runtime
  assert stays).
- Constant folding / dead-code elimination based on types.
- Typed bytecode, erased-type checks in hot paths, or runtime reflection.
- Soundness against dynamic code: this is a **gradual/trust-the-annotation** system
  (`Any` is consistent with everything). It catches mistakes; it does not prove programs.

---

## 3. Current state (as-built audit, verified on `b303d3d`)

### 3.1 Annotation syntax

`TypeHint` (`src/ast.rs:187-253`) is `{ name: String, dims: usize }` where `name` is one of
`int, float, string, bool, array, map, any, nil` (`TypeHint::NAMES`, 8 names) and `dims` counts
trailing `[]` (so `int[]`, `int[][]`, ... are accepted).

Accepted positions (parser):

| Position | Syntax | Parser location |
|---|---|---|
| Plain let | `let x: int = 5;` / `const c: string = "s";` | `parse_let` plain branch, `src/parser.rs:557-609` |
| Array destructuring | `let [a, b]: int[] = arr;` (hint after the pattern) | `parse_let` array branch |
| Map destructuring | `let {x, y}: map = m;` (hint after the pattern) | `parse_let` map branch |
| Function params | `fn f(a: int, b?: no)…` — each param `name: Type` | `Tok::Fn` branch, uses `parse_opt_hint` (`src/parser.rs:612`) |
| Function return | `fn f(a: int) -> bool { … }` | same branch |

`parse_type_hint` (`src/parser.rs:623-647`) rejects unknown names with
`line N: unknown type '{name}' (expected one of int, float, string, bool, array, map, any, nil)`.

Not supported today (by grammar): lambda params / lambda returns (see `parse_lambda`,
`src/parser.rs:1180` — params are bare identifiers), struct field hints (`struct P { x, y }` has
no hint syntax), union syntax, function-type syntax, generic parameter syntax, optional `?`.

### 3.2 What is actually checked today

Only **literal initializers**: `TypeHint::check` → `TypeHint::literal_type` (`src/ast.rs:225-253`)
maps `Int→int, Float→float, Str→string, Bool→bool, Nil→nil, Array→array, MapLit→map`,
everything else → `None` (accepted unchecked). `check_hint` (`src/parser.rs:1456-1469`)
emits exclusively:

```
line N: type mismatch: expected {hint}, found {literal type}
```

Consequences: `let x: int = f();` is accepted whatever `f` returns; `x = "s"` after
`let x: int = 1` is accepted; `fn f(a: int) -> int { return "s"; }` is accepted; call sites
ignore hints entirely; `array` accepts any array literal and `int[]` accepts **any** array
literal (element types never inspected).

### 3.3 How hints travel today

- Parser produces a side-table: `Annotation { hint, param_hints, ret }` entries keyed by
  `(line, name)` in source order. `parse_program_with_annotation_slots`
  (`src/parser.rs:91`, `pub(crate)`) returns **one slot per** `let`/`const`/destructuring/`fn`/`struct`
  (empty `Annotation` for unhinted statements); `parse_program_with_hints` filters empties;
  `parse_program` (`src/parser.rs:63`) drops them.
- `src/fmt.rs` consumes those slots in source order through `Fmt::take_annotation(line, key)`
  and threads an `ExprCtx { sugar, annotations }` into nested bodies (lambda bodies, match
  block arms, nested `fn`, f-string interpolations) via `render_stmt_body` /
  `render_checked_entries` (commit `d87003d`). Formatter round-trips hints idempotently.
- `src/modules.rs` re-parses imported files through `parse_program` — **hints are dropped at
  import boundaries**, and namespace renaming (`__ns<N>_name` prefixes) performs statement
  rewrites that know nothing about hints.
- The compiler (`src/compiler.rs`), `Stmt` (`src/ast.rs:462+`), bytecode, `.novac`
  (`src/serialize.rs`), VM, C backend and WASM backend never see hints. `Stmt::Let` has
  `{name, init, line, kind}` and `Stmt::Fn` has `{name, params, body, line}` — no hint fields.

### 3.4 Pipeline (where a checker can live)

`src/main.rs:101` `compile_source`:
`lexer::lex → parser::parse_program → modules::expand(stmts, base) → compiler::compile → optimizer::optimize`
(optimizer skipped when `NOVA_NO_OPT=1`). `src/lib.rs:58` `pub fn compile(src)` follows the
same sequence. Other parse call sites: `main.rs:514`, `main.rs:763`, `testrunner.rs`,
`dap.rs`, `lsp.rs`, `repl.rs` (REPL buffers source and re-compiles on complete input).

### 3.5 Runtime semantics the checker must mirror

- Runtime type names (`Value::type_name`, `src/value.rs`): `nil, bool, int, float, string,
  array, range, function, builtin, map`. Structs are maps. No nominal types.
- Arithmetic (`src/vm.rs`):
  - `+` (`add_values`, `vm.rs:1851-1901`): `Int+Int→Int` (wrapping), `Float+Float→Float`,
    `Int+Float` / `Float+Int→Float`; **if either operand is a string → string concatenation**
    (`Str + any` and `any + Str`, the other operand rendered via `display()`); otherwise
    `cannot add T1 and T2`.
  - `-`, `*`, `/` (`sub_values` at `vm.rs:1902`, plus `div_values`): numeric only, same
    widening; `int/int` truncates; divide-by-zero and `INT_MIN / -1` are runtime errors
    (`division overflow`).
  - `%` (`Op::Mod`, `vm.rs:877-891` + `modulo_values`): int×int fast path, floats/mixed via
    `modulo_values`; zero divisor → runtime error.
  - `**` (`Op::Pow` / `pow` builtin): int^int with non-negative exponent → Int (wrapping);
    negative exponent → Float; any Float operand → Float.
  - Unary `-` (`Op::Neg`, `vm.rs:894-903`): int→int, float→float, else error.
  - Bitwise `& | ^ << >>` (`Op::BitAnd…`, `vm.rs:906+`): int×int→int only (shifts wrap/mask at
    runtime); unary `~` int→int.
  - `!` (`Op::Not`): any value → Bool.
  - Comparisons (`compare_values`, `vm.rs:1976-1997`): numbers with numbers (any int/float
    mix) and strings with strings → Bool/Ordering; otherwise runtime `cannot compare`;
    `< <= > >=` produce Bool.
  - `== !=`: any pair (deep for arrays/maps) → Bool; different types compare unequal
    (cross-numeric rules live in `eq_value` in `src/value.rs` — copy its table into fixtures).
  - `&& ||`: value-preserving on the right operand (`1 && 2 == 2`, `0 && 2 == false`,
    `1 || 2 == true`, `0 || 7 == 7`); truthiness accepts every value.
  - Ranges: `a..b` / `a..=b` (the inclusive form is parsed as `a .. (b + 1)`); iteration
    yields ints.
  - Indexing: maps accept any key (missing key → runtime `key not found: <display>`);
    arrays/strings/ranges need int; negative indexes allowed; strings index characters
    (Unicode scalar values).
  - Iteration (`IterLen` / `IterGet`): arrays → elements, strings → one-character strings,
    ranges → ints, maps → keys.
  - Conditionals: any value (Nova truthiness); ternary/match yield a value; match with no arm
    → runtime assert.
- Error classification today (`src/diagnostics.rs`): messages → codes through an ordered
  substring rule table (`RULES`, lines 615-722, `code_for` line 731, fallback `E0300`).
  The existing parse literal error `line N: type mismatch: expected int, found string`
  currently matches the parser rule `["expected", ", found"]` → **E0102**. No test asserts
  that code for this message; `fmt.rs` tests assert the message text only.

### 3.6 Gaps this design closes

1. No type is propagated: declarations, assignments, calls, returns, operators, containers.
2. Hints die at import boundaries and cannot express element/key types.
3. Functions are untyped at their boundaries (params/returns unchecked).
4. Builtins have no machine-readable types (`builtins::BuiltinDoc` carries prose
   `signature: &'static str`, `src/builtins.rs:26-40`; 192 extended + 10 native names).
5. No diagnostics family for type errors (they masquerade as parse errors, code E0102).

---

## 4. Design principles

1. **Gradual by construction.** Every dynamic program is legal; annotations are contracts the
   checker enforces where it can see them. `Any` is consistent with everything.
2. **Hard annotations, soft inference.** A written annotation is a promise (violations are
   errors in `gradual`); an inferred type is a guess (violations widen the guess to `Any`,
   never error, in `gradual`).
3. **Erased before codegen.** The checker is a read-only consumer of the AST. If the checker
   is disabled or says OK, the compiler receives the exact same input as today. `.novac`,
   VM, C, WASM are untouched.
4. **One normative semantics.** Every rule is derived from `src/vm.rs`; anything ambiguous is
   pinned by a differential fixture that runs the same program on the VM and C backend and
   compares to the rule table.
5. **Bounded work.** O(AST nodes), one pass per body plus one signature pass, hard caps on
   union size and diagnostics per file; no fixpoint that can diverge.
6. **Diagnostics are an API.** Stable codes, stable templates, line-accurate, no columns
   (columns do not exist in the AST; tracked as a separate cross-cutting RFC).
7. **No `unsafe`, no dependencies, no side effects.** The checker performs no I/O and cannot
   execute user code.
8. **Never block backend work.** Because checking is pre-codegen, VM, C and WASM all gain
   type checking by construction, and no backend needs to know types exist.

---

## 5. Typing modes and configuration

| Mode | Behaviour | Target |
|---|---|---|
| `dynamic` | **Exactly today.** Parser literal check only; checker not run. | Default in 0.12; unchanged output; zero cost. |
| `gradual` | Run checker. Hard: explicit annotations (let/const/params/returns/struct params/destructuring). Soft: inferred locals/globals, lambda params (Any), unannotated fn returns (inferred soft). Soft conflicts widen to `Any` silently. | Opt-in in 0.12; proposed future default after a soak release. |
| `strict` | As `gradual`, plus: unannotated fn param/return → E0810; inferred locals/globals are hard (conflicts → E0811); unresolved identifiers → E0812. | Opt-in only. |

**Selection (precedence, highest first):**

1. CLI flag on the relevant commands: `--typecheck=dynamic|gradual|strict`
   (also accepted: `--typecheck` alone = `gradual`). Applies to `run`, `check`, `test`,
   `build`, `fmt --check`? — no: `fmt` stays syntax-only; `test` applies to test files.
2. Environment: `NOVA_TYPECHECK=dynamic|gradual|strict`.
3. Project manifest `nova.toml`: `[types] mode = "gradual"` (unknown values are a CLI error,
   E0700-style usage error, not silently ignored).
4. Built-in default: `dynamic`.

Invalid value anywhere → usage error (`error: unknown typecheck mode 'x' (expected dynamic,
gradual or strict)`) exit 1; never silently downgrade.

**Output contract:**

- Text mode: every diagnostic printed as `error: line N: <message>` (plus existing
  `error:`/`warning:` prefix style); then exit 1. Existing warning stream
  (e.g. non-exhaustive match) unchanged.
- `--json` mode (existing envelope): `{"ok":false,"error":{"code":"E0801","message":…,"hint":…}}`
  stays the first diagnostic (backwards compatible); when the checker produces more than one
  diagnostic, add `"diagnostics":[{code,line,message,hint},…]` and keep `"errors"` for
  multi-word? **No**: only one new optional key `diagnostics`; existing keys keep exact shape.
- `nova check --json`: on success gain `"typecheck":{"mode":"gradual","diagnostics":0}`;
  failure uses the same error envelope as above.
- Exit codes: 1 for any type error; 0 when clean; 2 keeps its current meaning (not used here).

---

## 6. Type representation

```rust
// src/typecheck.rs (or src/types.rs) — small, clone-cheap, no lifetimes.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    Any,                      // unknown / dynamic — consistent with everything
    Never,                    // bottom: no value (error paths), assignable to everything
    Nil,
    Bool,
    Int,
    Float,
    Str,
    Range,                    // range values (int bounds); element type is Int
    Array(Box<Type>),         // element type; Array(Any) = untyped array
    Map(Box<Type>, Box<Type>),// key, value; Map(Any, Any) = untyped map
    Fn(FnSig),
    Union(Vec<Type>),         // normalized: flattened, deduped, sorted, never nested
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FnSig {
    pub params: Vec<Type>,    // positional; missing = Any (gradual)
    pub ret: Box<Type>,
    pub variadic: bool,       // false for user fns and lambdas; true for variadic builtins
}
```

### 6.1 Normalization rules (`Type::normalize`)

- `Union` flattens nested unions, dedupes, drops `Never`; if any member is `Any` → `Any`;
  if empty → `Never`; if one member → that member.
- Canonical order: `Nil, Bool, Int, Float, Str, Range, Array, Map, Fn` (stable for display
  and snapshots).
- **Union cap** `MAX_UNION = 4` (const, tunable): joining beyond 4 distinct members widens to
  `Any`. Keeps joins finite and predictable for LLM-facing error text.
- `Int` + `Float` is kept as `Union([Int, Float])` in joins (displayed `int | float`), NOT
  widened, so `let x = flag ? 1 : 1.5` gets `int | float`; arithmetic rules accept it.

### 6.2 Display

`display()` is the source-ish spelling used in diagnostics: `any`, `never`, `nil`, `bool`,
`int`, `float`, `string`, `range`, `int[]`, `map`, `map<string, int>`, `fn(int, string) -> bool`,
`int | float`. `Array(Any)` displays as `array`; `Map(Any, Any)` as `map`; `Array(Int)` as
`int[]`; `Array(Array(Int))` as `int[][]`. This keeps messages readable and close to what a
user wrote in a hint.

### 6.3 TypeHint → Type mapping (v1 grammar, unchanged)

| Hint | Type |
|---|---|
| `int` / `float` / `bool` / `string` / `nil` | `Int` / `Float` / `Bool` / `Str` / `Nil` |
| `any` | `Any` |
| `array` | `Array(Any)` |
| `map` | `Map(Any, Any)` |
| `T[]` (dims = n ≥ 1) | `Array(Type(T))` nested n times; `int[][]` = `Array(Array(Int))` |

No new surface syntax in v1. Candidate future syntax (explicitly out of scope, listed so the
grammar is not surprised later): `map<string, int>`, function types `fn(int) -> string`,
lambda hints `fn(x: int) -> int { … }`, union spelling `int | nil`, optional `T?`, struct
field hints, generic declarations. Each is an **independent** parser/fmt follow-up; the Type
algebra already represents all of them.

### 6.4 Structs, nil, numbers

- **Structs remain maps.** `struct P { x, y }` desugars to a constructor function returning a
  map (existing behaviour). The constructor's signature is `Fn([Any, Any] → Map(Any, Any))`
  in v1; if field hints are added later, the constructor gains typed params. No nominal
  `Type::Struct` is introduced.
- **Nil** is a first-class type. `Union([T, Nil])` is how "possibly nil" appears in inferred
  types. `Nil` is **not** assignable to `T` (and vice versa); annotated `let x: int = nil`
  is an error (the parser already rejects the literal case). Optionals passed to functions
  require a `Union`-accepting parameter once union syntax lands.
- **Numbers:** `Int` and `Float` are distinct everywhere; the only implicit width is inside
  arithmetic (mixed → `Float`) exactly like the runtime. `int → float` assignment is an error
  (`expected float, found int`), with the guidance hint "use `float(x)`; arithmetic mixing
  int and float already produces a float". This is a deliberate strictness choice matching
  the literal-check status quo (`let x: float = 1;` is already an error today).
- **Any** is the gradual escape hatch; **Never** is produced by `throw`, error-typed
  expressions and empty disjunctions.

---

## 7. Type relations

### 7.1 `assignable(actual, expected) -> bool`

The single relation used for initializers, assignments, arguments, returns.

```
assignable(_, Any)        = true
assignable(Any, _)        = true          # gradual: trust annotations at boundaries
assignable(Never, _)      = true
assignable(Union(a), b)   = all members of a are assignable to b
assignable(a, Union(b))   = a is assignable to at least one member of b
assignable(Nil, Nil) = true; same for Bool, Int, Float, Str, Range
assignable(Array(a), Array(b)) = assignable(a, b) && assignable(b, a)
                               # containers are invariant; Any elements are the wildcard
assignable(Map(k1,v1), Map(k2,v2)) = assignable(k1,k2) && assignable(k2,k1)
                                  && assignable(v1,v2) && assignable(v2,v1)
assignable(Fn(f1), Fn(f2)) = arity equal (unless either variadic-compatible) and
                             params contravariant (assignable(p2[i], p1[i])) and
                             returns covariant (assignable(r1, r2))
anything else = false
```

Notes: invariance for arrays/maps reflects mutable containers (runtime lets arrays/maps be
mutated in place). `Array(Any)`/`Map(Any, Any)` are the wildcard container types and behave
as "array/map of unknown" in both directions. If `strict` proves too painful around
containers, relaxing to covariance for read-only positions is a follow-up question (§22).

### 7.2 `join(a, b) -> Type` (least upper bound for inference)

```
join(a, a) = a
join(Never, x) = x ; join(x, Never) = x
join(Any, _) = Any
join(Array(a), Array(b)) = Array(join(a, b))
join(Map(k1,v1), Map(k2,v2)) = Map(join(k1,k2), join(v1,v2))
join(Fn(f1), Fn(f2)) = Fn-like if structurally equal, else Any
join(a, b) = normalize(Union[a, b])   # capped at MAX_UNION -> Any
```

`join` is used for `ternary` branches, `match` arm results, array literal element types, map
literal key/value types, `&&`/`||` fallbacks, and inferred-return accumulation.

### 7.3 Consistency vs assignability

Only one relation is needed for diagnostics (`assignable`). It deliberately treats `Any` as
compatible both ways — the **gradual guarantee** — so the checker never errors on code that
is untyped. In `strict`, a separate `exact(a,b)` predicate (`a == b`, `Any` allowed) is used
for inferred-slot conflicts (E0811), because soft inference has become hard there.

---

## 8. Inference strategy (deliberately simple)

- **Bindings carry `{ ty: Type, hard: bool }`.** `hard = true` iff the user wrote a hint on
  that declaration (or mode is `strict`).
- `let x = expr`: infer `ty = expr_type`, `hard = hint.is_some()`; if annotated, check
  `assignable(expr_ty, hint_ty)` else E0800. In `gradual`, an unannotated `let` is soft.
- **Reassignment to a soft binding:** `hard` assignment checks `assignable`; soft assignment
  computes `join(old, new)`:
  - if `assignable(new, old)` → keep `old` (no narrowing, but a compatible refinement such as
    `Nil → Int` updates `old = join(old,new)`);
  - else → widen the binding to `Any` silently (gradual) / E0811 (strict, using `expected old,
    found new` wording).
  This is what makes `let x = 1; x = "s";` legal in gradual and an error in strict, and keeps
  all existing dynamic programs working.
- **Variable reads** yield the binding's current type. No flow sensitivity: a widening at any
  point (in source order) affects subsequent reads only; the checker walks statements in
  order, so "use before widen" is typed by then-current knowledge. Loops are checked once
  with the binding state recorded at loop entry; assignments inside the loop update the
  binding before the (single) check of later statements. A variable assigned inside a loop a
  type incompatible with its entry type widens after the loop body is checked. (One pass,
  no fixpoint; if a loop body reads a variable it later widens, v1 accepts the conservative
  widening retroactively by widening the binding when the conflict is found — implementation
  detail pinned by fixtures.)
- **Locals** are function-scoped slots in the runtime; for typing we use lexical scopes
  (§9) and map names to one binding table entry per declaration (shadowing creates a new
  entry).
- **Globals (top-level `let`/`const`)**: collected like locals in source order. Function
  bodies are checked against the *final* global table (globals are late-bound at runtime),
  so a function can reference a top-level `let` declared textually after it; if it is
  unannotated and never usable from the function's own text? — inference uses whatever
  type the top-level pass recorded (which may depend on evaluation order; annotated globals
  are order-independent). Functions that read an unannotated global defined later in the
  file see the type the global gets after the top-level pass.
- **Function return types**:
  - annotated (`-> T`): every `return` must be assignable to `T` (E0802); falling off the
    end of the function is a `nil` return — if `nil` is not assignable to `T`, report E0802
    on the function's line (message `function 'f' can fall through without returning
    {T}`? — keep single template, see §13: `missing return: function can complete without
    returning {T}` under E0802, exact wording pinned in 2.2).
  - unannotated: inferred as `join` of all `return` value types and `Nil` if the body can
    fall through. If the function is recursive (its name is referenced inside its own body)
    or part of a mutual-recursion cycle, the inferred return is `Any` (v1: no fixpoint
    needed; `strict` requires the annotation instead → E0810).
  - `return;` contributes `Nil`.
- **Lambda (`FnLit`) return**: inferred the same way (join of returned expressions + Nil for
  fall-through). Lambda **params are `Any` in v1** (the grammar cannot write hints on them).
- **No global type inference beyond the above; no unification variables; no HM.** Any
  expression the rules do not know is typed `Any`, never an error.
- **Widening cap / termination**: every join is capped (`MAX_UNION = 4`); no constraint
  solving loops; inference is single-pass per body, so termination is trivial and cost is
  linear.

---

## 9. Type-checking architecture

### 9.1 Module and public surface

New file `src/typecheck.rs` (wired as `mod typecheck;` in `main.rs` and `pub mod typecheck;`
in `lib.rs`). Suggested public API:

```rust
pub enum Mode { Dynamic, Gradual, Strict }

pub struct Diagnostic {
    pub code: &'static str,     // "E0800".."E0812"
    pub line: usize,
    pub message: String,        // WITHOUT the "line N: " prefix; Display adds it
    pub hint: &'static str,     // short fix suggestion (also stored in diagnostics registry)
}

pub fn check(stmts: &[Stmt], mode: Mode) -> Vec<Diagnostic>;   // empty = ok
pub fn check_program(stmts: &[Stmt], mode: Mode) -> Result<(), Vec<Diagnostic>>;
pub fn parse_mode(s: &str) -> Option<Mode>;
```

The checker **must not mutate** `stmts`; it only reads. No `unsafe`, no I/O, no panics on
any input (fuzzed).

### 9.2 Where it runs

```
lex → parse (with hints) → modules::expand → [typecheck::check] → compiler::compile → optimizer
```

Integration points (all in `main.rs::compile_source`, `lib.rs::compile`, `testrunner.rs`,
`dap.rs`/`lsp.rs` diagnostics on demand, `repl.rs` when compiling a completed buffer):

- `compile_source(src, base, mode)` gains a mode parameter (or reads the resolved global
  config; CLI precedence is resolved once at startup in `main.rs`).
- On diagnostics: return an error type carrying the `Vec<Diagnostic>` (see §13.4 for how it
  reaches text/JSON output without changing existing single-error contracts).
- Modes: `Dynamic` skips both hint parsing and checking on the hot path (call
  `parse_program` as today → guaranteed zero change); `Gradual`/`Strict` use the
  hint-carrying parse (`parse_program_with_hints`-class API).

### 9.3 Hint plumbing across modules (the one invasive decision)

Imports currently drop hints (`modules.rs` re-parses imported files with `parse_program`),
and namespace imports rename top-level declarations. The checker must see hints **after**
expansion, because expansion decides final names and inline order.

**Option A (recommended) — hints live on the AST.**

- Add `hint: Option<TypeHint>` to `Stmt::Let` and `hints: FnHints
  { params: Vec<Option<TypeHint>>, ret: Option<TypeHint> }` to `Stmt::Fn`
  (fields default to `None` at every construction site).
- Parser fills them while parsing (it already computes the same data for `Annotation` slots).
- `parse_program`, `parse_program_with_hints`, `parse_program_with_annotation_slots` remain
  as public wrappers so `fmt.rs` and existing tests keep working unchanged; `fmt.rs` can
  later be simplified to read the AST fields.
- `modules.rs` expansion already rebuilds statements through its renamer (`rename_stmts` /
  `Renamer`); adding `hint: hint.clone()` to its `Stmt::Let`/`Stmt::Fn` rebuilds carries
  hints through plain imports, namespace prefixes and selective renames **for free**, with
  no line/name keying to break.
- Compiler, optimizer, C backend, WASM backend, serializer, DAP, LSP ignore the new fields
  (no bytecode change). This is why "erased before codegen" still holds.
- **Cost:** 34 construction sites of `Stmt::Let`/`Stmt::Fn` gain default fields (compiler 4,
  codegen_c 6, fmt 10, dap 1, lsp 5, modules 8, parser 5). Mechanical, compiler-checked, and
  every site is listed by `cargo build` after the enum change. Serialization does not
  serialize AST.

**Option B (rejected) — side-table keyed by (line, name).** Leaves the AST untouched but
breaks at imports (no line coordination across files), at namespace renames (`__ns0_x` has no
hint entry), and at same-line shadowing. Would require parallel tables through every renamer
— strictly more complex than Option A.

**Option C (rejected) — check each module before expansion.** Duplicates import resolution
and prevents cross-module signature checks (an imported typed function is the main win).

**Decision requested from reviewer:** approve Option A (fields on AST) and its migration
(2.2 in §19). If approved, `parse_program` + `format_stmts` paths can drop the side-table
later; not required for v1.

### 9.4 Checker passes

1. **Pass A — collect top-level declarations** (after expansion, so no `Import` nodes
   remain). Walk top-level `Stmt::Fn` → build signature from hints (`params` missing → `Any`;
   `ret` missing → placeholder `Any`, marked "to infer"); top-level `Stmt::Let`/`Const` →
   if annotated, register `hard` binding now (so functions can reference it regardless of
   position); unannotated globals registered in pass B.
2. **Pass B — walk top-level statements in order**: type initializers, bind globals (record
   inferred types), check assignments/exprs/control flow at top level (top-level code runs
   like a chunk; `return` at top level is already a compile error E0208 — leave that to the
   compiler, checker stays silent).
3. **Pass C — infer unannotated function return types**: for each user fn with `ret` not
   annotated, check its body once with expected-return `Unknown` and record the joined
   `return` types (+ `Nil` on fall-through); recursion references resolve to `Any`
   (§8). Because signatures were collected in pass A, mutual calls see `Any` for
   unannotated functions and exact types for annotated ones in either direction.
4. **Pass D — re-check/emit for function bodies that had annotated returns or strict
   checks**: bodies were already walked in pass C; annotate checks now have the final
   signatures, so pass C can do everything in one walk when `ret` is annotated (known in
   pass A) and only unannotated bodies need deferred return assignment. Implementation may
   merge C/D into one body-walk loop per function.
5. **Pass E — diagnostics assembly**: dedupe, sort by source order (line, then column-less
   stable order), truncate to `MAX_DIAGS = 50` with a final synthetic note (not a diagnostic
   code) "too many type errors; stopping". Return.

State object: `Checker { mode, scopes: Vec<Scope>, fn_stack: Vec<FnContext>, globals: HashMap,
diagnostics: Vec<Diagnostic>, … }`. No global mutable state; each `check()` call is
independent (also makes LSP incremental re-checks and parallel tests safe).

### 9.5 Error recovery (avoiding cascades)

- On a type error, record the diagnostic and continue with the **expected** type (assignment
  contexts) or `Any` (expression contexts) so one mistake does not produce ten follow-ups.
- Unknown identifiers → `Any` (gradual), diagnostic only in strict (E0812).
- Unknown builtins / unknown callee → callee `Any`, arguments checked only for arity if
  known, result `Any`.
- Per-file cap 50 diagnostics (§9.4 pass E).

### 9.6 Integration with other surfaces

| Surface | Behaviour |
|---|---|
| `nova run` / shorthand / `nova build` | Uses resolved mode; on failure prints diagnostics and exits 1 before compiling. |
| `nova check` | Prints diagnostics (all), success summary unchanged plus optional typecheck note. |
| `nova test` | Mode applies per test file (test runner calls the same `compile` pipeline). |
| `nova cc` / `nova wasm` | Same front end; type errors stop before codegen; emitted backends unchanged. |
| REPL | Checks a completed buffer in the resolved mode before running it; expression echo path untouched (expressions have no declarations to check; checker runs on the wrapped source only if annotations present — simplest: skip typecheck in expression mode, run it in program mode). |
| LSP | Publishes type diagnostics with `code: "E08xx"`, `source: "nova"`; reuses `typecheck::check` on the document AST. |
| `nova explain` / docs | Registry entries for every E08xx code (§13). |
| `docs`/`doc --json` | Type-error docs page generated from the registry (automatic). |

---

## 10. Scope and symbol-resolution design

### 10.1 Scopes

| Scope | Introduced by | Contents | Notes |
|---|---|---|---|
| Global | program | hoisted `fn`/`struct` constructors; top-level `let`/`const` in source order | globals are late-bound at runtime; function bodies see the final global table |
| Function | `Fn` body | parameters, then locals | params hard if annotated else `Any` (gradual) |
| Lambda | `FnLit` body | params (`Any` in v1), locals | captures visible locals **by value** at creation point |
| Block | `{ }`, if/else branches, loop bodies, try/catch bodies | `let`/`const` bindings | inner `let x` shadows outer within the block |
| For | `for [i,] x in iter` | `i: Int` (when present), `x: elem_type(iter)` | iteration target must satisfy `iterable` rule (§11.5) |
| Catch | `catch e` | `e: Str` | the caught value is always a string at runtime |
| Match arm | binding patterns | arm binding = scrutinee type (soft) | binding is scoped to the arm (guards + body); `_` binds nothing |

Lookup order: innermost scope → outward → global. Function bodies do not see caller scopes.
Late-bound globals: any top-level name is visible in every function body even if declared
textually later. Unknown name → `Any` in gradual/strict reads, E0812 only in strict.
Shadowing follows the runtime compiler exactly (fixtures: `let x = 1; { let x = "s"; }` then
outer `x: int`).

### 10.2 Declarations

- `let x = e;` — infer from `e`; soft (gradual).
- `let x: T = e;` — `x: T` hard; check `assignable(e, T)` → E0800 on mismatch.
- `const c = e;` / `const c: T = e;` — same typing; const-ness (reassignment error) is the
  compiler's job (E0202), not duplicated here.
- Destructuring `let [a, b]: T[] = e;` — check `assignable(e, T[])`; each name gets the
  element type (`T` when dims ≥ 1, else `Any`); nested patterns consume nested array levels
  as far as the hint's `dims` go; names beyond the hint's depth get `Any`. Without a hint,
  names get `elem_type(e)` for arrays (or `Any`). Map destructuring `let {x, y}: map = e;`
  binds names to `Any` unless the expression type is a typed map (`Map(_, V)` → `V`).
- `fn name(params) -> T { … }` — `name` gets `Fn(params, T)` in the enclosing scope
  (hard iff annotations exist; params unannotated → `Any`).
- `struct P { x, y }` — constructor `P: Fn(Any, Any) → Map(Any, Any)` (fields stay untyped
  in v1; parser rejects field hints today).
- Labels (`'outer`), loop variables, `for` index names live only in their loop scope; they
  are `Any`/`Int` as above.
- Named `fn` inside a lambda body is already a compile error; the checker does not duplicate
  compiler structural errors (E0200 etc.).

### 10.3 Closures

`FnLit` type is `Fn(FnSig { params: [Any × n], ret: inferred })`. Its body is checked in a
child scope whose parent is the lexical scope at the creation site: every visible **local**
binding is visible with its type at creation (capture is by value → later reassignment of
the outer variable does not change the closure's captured type or value; the checker uses the
type at creation). Globals are seen through the global table (late-bound). Mutations inside
a lambda apply to the lambda's local state only (runtime snapshot), so no aliasing analysis
is needed. Lambda params stay `Any` in v1 (grammar has no hint syntax); when lambda hint
syntax lands (future), lambda FnSig gains those types without design changes.

### 10.4 Constants, rebuilds, REPL

- REPL: each completed program buffer is checked against persistent globals. The REPL keeps
  its own environment; the checker is invoked with the current global table snapshot
  (re-using the session source is not needed if the checker API accepts an initial global
  map — add `check_with_globals(stmts, mode, globals)` as a thin internal seam; optional for
  2.1).
- LSP: per-document `check` uses the same entry point; imports resolve to `Any` unless the
  LSP builds the expanded module set (deferred; LSP initially reports local-file
  diagnostics only — documented limit).

---

## 11. Expression and statement typing rules

Everything below is **normative-by-reference to the VM** (`src/vm.rs`). Where the runtime
accepts a value, the rule must accept it; where the runtime errors, the rule may error only
when it is certain from statically known types. `Any` in any operand position produces `Any`
(never a diagnostic).

### 11.1 Literals and containers

| Expression | Type |
|---|---|
| `123` | `Int` |
| `1.5`, `1e3` | `Float` |
| `"s"`, f-string | `Str` (f-string is a `Str`-rooted `+` chain → `Str`) |
| `true` / `false` | `Bool` |
| `nil` | `Nil` |
| `[a, b, …]` | `Array(join(types))`; `[]` → `Array(Never)` |
| `{k: v, …}` | `Map(join keys, join values)`; `{}` → `Map(Any, Any)` |
| `a..b`, `a..=b` | `Range`; operands must be assignable to `Int` (E0803 under E0803 template) |
| lambda `fn(…) { … }` | `Fn(FnSig { params: [Any; n], ret: inferred })` |

### 11.2 Identifiers and indexing

- Variable → binding type (or `Any` if unknown).
- `target[idx]` read:
  - `Array(T)` + `Int` → `T`
  - `Str` + `Int` → `Str`
  - `Range` + `Int` → `Int`
  - `Map(K, V)` + key assignable to `K` → `V` (unknown key type → allowed, `V`)
  - `Any` base → `Any`; `Any` index on a typed container is allowed (index is dynamic)
  - typed base that is not indexable → E0804
  - typed array/string/range indexed by a non-int → E0803 (operator/index template)

### 11.3 Unary and binary operators

The operator table is a direct transcription of the VM; a differential fixture suite
(§18, T6) runs every cell against `nova run` and `nova cc` so the table cannot drift.

| Operator | Operands | Result | Error |
|---|---|---|---|
| unary `-` | `Int` → `Int`; `Float` → `Float`; numeric union → same union; `Any` → `Any` | | E0803 otherwise |
| `!` | anything | `Bool` | never |
| `~` | `Int` | `Int` | E0803 otherwise |
| `+` | `Int,Int`→`Int`; numeric mixed→`Float`; **either side `Str`** → `Str` (runtime concatenation accepts any other operand via `display()`; `Str + Any` → `Str`) | | E0803 otherwise |
| `-` `*` `/` | numeric only: `Int,Int`→`Int`; float/mixed → `Float` | | E0803 otherwise |
| `%` | `Int,Int`→`Int`; float or mixed → `Float` (mirror `modulo_values`) | | E0803 otherwise |
| `**` | `Float` involved → `Float`; `Int,Int` → `Int` if the right side is a non-negative int literal, else `Union([Int, Float])` (negative exponent yields Float at runtime) | | E0803 otherwise |
| `& \| ^ << >>` | `Int,Int` → `Int` | | E0803 otherwise |
| `< <= > >=` | numbers×numbers (any int/float mix) or `Str,Str` → `Bool`; `Any` operand → `Bool` | | E0803 otherwise |
| `== !=` | anything → `Bool` | | never |
| `&&`, `\|\|` | anything; result `join(if left may return a Bool here {Bool} else {Never}, right-type)` (§3.5 value-preserving quirk; literal-truthy/falsy left operands eliminate the `Bool` branch: `1 && x` → type of x; `0 && x` → `Bool`; `0 \|\| x` → type of x; `1 \|\| x` → `Bool`) | | never |
| `a ? b : c` | condition anything; result `join(type(b), type(c))` | | — |

Compound assignment (`+=`, `-=`, `*=`, `/=`, `%=`, `**=`): compute the binary operator rule
on the target's current type and the value, then apply the assignment rule (below). For
`+=` this means `s += 5` on `Str` is fine (Str + Int → Str) while `s -= 5` is E0803.

### 11.4 Calls

`callee, args…`:

1. Resolve callee type.
2. **Named user function** (identifier bound to `Fn(sig)`):
   - arity mismatch → E0805 `expects N argument(s) but got M`.
   - each argument `assignable(arg_i, sig.params[i])` else E0801
     `argument K of 'name' expects T, found U`.
   - result `sig.ret`.
3. **Named builtin** (identifier resolves to builtin name and not shadowed, and not a HOF
   form): look up signature in the builtin type table (§12). Apply arity (E0805) and
   parameter checks where the table gives concrete types; result from table. Unknown
   builtin/no table entry → `Any` result, no argument errors.
4. **HOF forms** (compiler-desugared, must be special-cased — they are not ordinary builtins):

   | Call form | Requirements | Result |
   |---|---|---|
   | `map(iterable, fn)` (exactly 2 args) | arg1 iterable (§11.5); arg2 callable | `Array(cb.ret)` |
   | `filter(iterable, fn)` (2 args) | arg1 iterable; arg2 callable (any return; truthiness) | `Array(elem(iterable))` |
   | `for_each(iterable, fn)` (2 args) | arg1 iterable; arg2 callable | `Nil` |
   | `reduce(iterable, fn)` (2 args) | arg1 iterable; arg2 `Fn([elem, elem] → acc)`; acc = join of ret | `cb.ret` |
   | `reduce(iterable, init, fn)` (3 args) | arg1 iterable; arg2 any; arg3 `Fn([init_ty, elem] → acc)` | `join(init_ty, cb.ret)` |

   `map` with 1 arg is the map **constructor** builtin (`map(array_of_pairs) -> map`), not a
   HOF — dispatch on arity, exactly like the compiler does. Callback may be a named fn, a
   `Fn`-typed variable, a closure, or a builtin name; if the callback type is `Any`, no
   callback checks, result type degrades to `Array(Any)`/`Any`.
5. **Other callable expression** (indexed field, call result of `Fn` type, etc.):
   if `Fn(sig)` apply as user function; if `Any` → result `Any`; otherwise → E0806
   `value of type T is not callable`.
6. **Wrong arity on `map`** when 2/1 forms don't match the compiler's dispatch: mimic the
   compiler's own rules; never diagnose something the compiler accepts.

### 11.5 Iteration (for-loops and HOF first argument)

`iter_elem(T)`:

| Iterable type | Element |
|---|---|
| `Array(E)` | `E` |
| `Str` | `Str` (single-character strings) |
| `Range` | `Int` |
| `Map(K, V)` | `K` (iteration yields keys) |
| `Any` | `Any` |
| anything else | E0807 `cannot iterate over value of type T` |

The hoisted iteration length is a runtime detail; no typing effect.

### 11.6 Statements

- `if`/`elif`/`else`: condition any (truthiness); branches checked in child scopes.
- `while` / `loop`: condition any; body child scope.
- `return e` / `return`: against current fn's expected return type (§8) → E0802
  `return type mismatch: expected T, found U`.
- `throw e`: `e` any; expression type `Never` for joins (in statement position the checker
  records a divergent value; see note below).
- `try { … } catch e { … }`: body in child scope; `e: Str`; catch body in child scope.
  `throw` contributes `Never` to branches; a `try` statement's value-flow effect is ignored
  in v1 (no definite-return analysis).
- `Assign` to variable: hard → `assignable(value_ty, declared)` else E0800
  (`cannot assign U to x: T`-style message template, see §13); soft → join/widen rule (§8).
- `Assign` to index: read-type rule must succeed (E0804/E0803), and value must be
  assignable to the element/value type if known (E0800); typed `Map(K,V)` key check as in
  §11.2.
- `ExprStmt`: type the expression; result discarded.
- `Block`: child scope.
- `Import`: cannot appear after expansion; if it somehow does, ignore (compiler errors).
- No `const` reassignment check (compiler E0202 already covers it); the checker may skip
  detecting it to avoid duplicate diagnostics.

### 11.7 Match expressions

- Scrutinee type `S`.
- Literal patterns: accepted regardless of type (runtime `==`; disjoint types just never
  match — no diagnostic in v1; a `never matches` lint is a possible future warning).
- Range patterns (`Expr::Range` in pattern position): no diagnostic in v1; treated as
  bool-like tests (membership semantics are a runtime check).
- Binding patterns: bind an arm-scoped name of type `S` (soft); identifier patterns are
  bindings, not variable references.
- Guards: any value (truthiness).
- Arms: each arm body typed (`block` arms: last expression / statements walked in an arm
  scope; the arm value is the trailing expression's type or `Nil`). Overall type =
  `join(arm types)`; an arm whose body ends in `throw` contributes `Never`.
- Exhaustiveness: not checked (existing compiler warning `non-exhaustive match` remains; the
  runtime assert remains `no matching arm in match`).

### 11.8 Builtins not covered by the signature table

Anything missing yields `Any` params/return, so no false positives. The table is expected to
cover 100% of names for **arity** (a parity test enforces name coverage), while parameter and
return types start at policy L0/L1 (§12).

---

## 12. Builtin type metadata

### 12.1 Where it lives

New file `src/builtin_types.rs` (compile-time-only, no runtime dependency, no I/O):

```rust
pub struct BuiltinTypeInfo {
    pub name: &'static str,
    pub arity: Arity,                    // Exact(u8) | AtLeast(u8) | Range(u8, u8) | Variadic { min: u8 } | Any
    pub params: &'static [TypeSpec],
    pub ret: RetSpec,
}
pub enum TypeSpec { Any, Fixed(Type), ElemOf(u8), KeyOf(u8), ValueOf(u8), SameAs(u8) }
pub enum RetSpec { Fixed(Type), SameAs(u8), ElemOf(u8), ArrayOf(Box<RetSpec>), MapOf(Box<RetSpec>, Box<RetSpec>), ElemOfArg(u8) }
```

The checker consults this table after special-casing the HOF forms. Builtins that are
untyped (`Any` in and out) simply say so; the table still records arity so E0805 works for
all builtins.

### 12.2 Coverage policy (phased)

| Level | What | Examples |
|---|---|---|
| L0 — arity + return `Any` | every builtin not classified below | `print(x) -> nil`, `eprint(x) -> nil`, `exit(code=Any) -> never` |
| L1 — concrete returns, permissive params (`Any`) | builtins whose return type is fixed regardless of input | `len(x) -> int`, `str(x) -> string`, `type(x) -> string`, `int(x) -> int` (errors at runtime possible), `float(x) -> float`, `time_ms() -> int`, `platform() -> string`, `sha256(s) -> string`, `json_parse(s) -> any`, `re_match(s, p) -> bool`, `json_valid(s) -> bool`, `contains(h,n) -> bool`, `starts_with(s,p) -> bool`, `ends_with(s,x) -> bool`, `file_exists(p) -> bool`, `read_file(p) -> string`, `base64_encode(s) -> string`, `hex_encode(s) -> string`, `url_encode(s) -> string`, `format(f, ...) -> string`, `join(arr, sep) -> string` (params Any), `split(s, sep) -> array` (`Array(Any)`), `split_whitespace(s) -> array`, `lines(s) -> array`, `chars(s) -> array`, `keys(m) -> array`, `values(m) -> array`, `has(m, k) -> bool`, `get(m, k) -> any`, `del(m, k) -> any` (whatever its docs say; exact per docs audited in 2.6) |
| L2 — generic/param-dependent | small closed set with real rules | `len(x)` accepts string/array/map/range (`E0801` on verified-unaccepted types only if runtime really rejects); `push(arr, v) -> nil` checks `arr` is array; `pop(arr) -> elem`; `contains` accepts string or array; `min`/`max` accept two numbers or one array (matching docs' overloads); `sort(arr) -> Array(elem)`; `reverse(x) -> same container or string`; `slice(x, …) -> same as x`; `find(arr, v) -> int`; `sum(arr) -> number`; `map(pairs) -> map` (1-arg constructor); `assert(cond, msg?) -> nil`; `range(a,b?) -> range` |

Notes:
- Polymorphic builtins are a **closed v1 list** documented in the table source; everything
  else uses L0/L1 (no over-fitting).
- `json_parse` returns `Any`, never `Map`/`Array` guesses (no schema inference).
- Builtins with runtime-optional parameters carry `optional_tail` so E0805 doesn't flag
  valid calls (e.g. `substr(s, start, len?)`, `assert(cond, msg?)`, `min(x, y)` vs `min(arr)`).
- Arity parity test: for every name in `builtins::names()` + the 10 VM-native names
  (`print len push pop str int float type assert range`), the table has an entry; and no
  table entry names a non-existent builtin. If a builtin is dispatched in more than one
  module (e.g. `map` HOF vs constructor), the test encodes the disambiguation.
- Docs and table share one source of truth: extend the existing builtin unit test in
  `builtins.rs` (names ↔ docs alignment) to also assert `builtin_types::info(name).is_some()`.

---

## 13. Diagnostic codes (family E08xx)

### 13.1 Registry entries (new family; free range checked against `REGISTRY`)

All entries get `code`, `title`, `hint`, `explain` in `diagnostics.rs` (same format as
existing entries) so `nova explain E08xx` and the generated docs pick them up.

| Code | Title | Trigger | Message template (after `line N: `) |
|---|---|---|---|
| E0800 | type mismatch | initializer / plain assignment / compound assignment result / index assignment value / destructuring hint | `type mismatch: expected {T}, found {U}` (initializer — identical to today's parser text) · `cannot assign value of type {U} to '{name}': expected {T}` (reassignment) |
| E0801 | argument type mismatch | call argument not assignable | `argument {k} of '{callee}' expects {T}, found {U}` |
| E0802 | return type mismatch | `return` or fall-through against annotated return type | `return type mismatch: expected {T}, found {U}` · `function '{name}' can complete without returning {T}` (fall-through) |
| E0803 | invalid operands | binary/unary operator applied to known-incompatible types; non-int range bound; non-int index into array/string/range | `operator '{op}' cannot be applied to {L} and {R}` · `operator '{op}' cannot be applied to {T}` (unary) · `cannot index {T} with {U}` |
| E0804 | not indexable | indexing a known non-container type | `cannot index value of type {T}` |
| E0805 | wrong number of arguments | user fn / builtin / HOF arity mismatch | `'{callee}' expects {n} argument(s) but got {m}` (singular/plural as `argument`/`arguments`; offline review decides final singular form) |
| E0806 | not callable | calling a statically known non-function value | `value of type {T} is not callable` |
| E0807 | not iterable | `for`/HOF over a known non-iterable type | `cannot iterate over value of type {T}` |
| E0808 | invalid field access | `.field` on a statically known non-map value (maps are the only records) | `cannot access field '{f}' on value of type {T}` |
| E0809 | map key mismatch | indexing/assigning a typed map with a key of a statically incompatible type | `map key type mismatch: expected {K}, found {U}` |
| E0810 | missing type annotation | `strict` only: fn param/return without a hint; unannotated recursive fn return | `missing type annotation for {position} of '{name}'` (`parameter 'a'`, `return type`) |
| E0811 | inferred type conflict | `strict` only: assignment invalid against an inferred (now hard) binding | `type mismatch: '{name}' inferred as {T}, found {U}` |
| E0812 | undefined variable | `strict` only: identifier not resolvable in any enclosing scope | `undefined variable '{name}'` |

Reserved for later without renumbering: **E0813** (unreachable/discarded? unused), **E0814**
(match pattern mismatched type warning), etc.

### 13.2 Message style

- Lowercase, no trailing period, exactly one `line N:` prefix produced by the caller/Display
  (`error: line N: <message>` on stderr), consistent with today's compiler errors.
- Names quoted with single quotes (`'f'`); types rendered with `Type::display()` (`int`,
  `string`, `int[]`, `map<string, int>` — non-source spellings like `map<string, int>` /
  `int | float` appear only for inferred types that have no hint spelling).
- Existing parser literal message stays **byte-identical**:
  `line N: type mismatch: expected int, found string`.

### 13.3 Registry + `code_for` ordering

`code_for` is substring-based; the new family must be matched before other families that
would otherwise swallow it (parser `["expected", ", found"] → E0102`, runtime
`["expects ", "argument"] → E0306`). Plan:

1. Add `REGISTRY` entries for E0800–E0812 (so `explain`/`codes` work).
2. Insert a new `RULES` block **at the very top** of `RULES` (before bytecode rules, since
   type messages will contain words like "expected", "argument" and "cannot"):

   ```
   ["type mismatch"] => "E0800"             # covers initializer + reassignment forms? see note
   ["argument ", "expects "] => "E0801"     # careful: E0306's rule is ["expects ", "argument"]
   ...
   ```

   **Problem:** `code_for` cannot reliably distinguish E0800 vs E0801 vs E0802 from prose
   alone (all contain "type mismatch" + "expected"). **Solution:** the checker does not rely
   on `code_for` for its own diagnostics — `Diagnostic::code` is authoritative. Only paths
   that stringify diagnostics (legacy callers) fall back to `code_for`, and the `RULES`
   additions are best-effort ordered so that:
   - `["type mismatch"] → "E0800"` wins over parser's E0102 for the *existing* parser
     literal error (deliberate reclassification: the literal error is now a type error).
     **Compatibility note:** this changes the error code for an existing message from E0102
     to E0800; message text is unchanged and no current test pins that code (verified:
     only message text is asserted in `fmt.rs` tests; `diagnostics.rs` unit vectors can be
     updated deliberately). Alternatively keep parser errors E0102 and have checker-only
     codes carried structurally — reviewer decides (§22 Q3). Recommended: unify under E0800.
   - Distinct templates give distinct substrings for the checker path where needed
     (`["cannot index"]` is currently runtime E0311's "is not indexable"; our text differs).
3. Thread `Diagnostic` objects through the CLI error path structurally (§13.4) so the
   correct code is emitted without text sniffing.

### 13.4 Structured error flow (minimal-invasive)

Today `compile_source` returns `Result<…, String>` and the CLI prints `error: {msg}`; JSON
mode calls `diagnostics::error_json(&msg)`. Phase 2 design:

- Add `pub struct DiagReport { pub diagnostics: Vec<typecheck::Diagnostic> }` or reuse a
  small `CompileError` enum `{ Message(String), Type(Vec<Diagnostic>) }` inside the binary
  crate (main.rs); `lib.rs::compile` gains `compile_typed(src)` (new function; old
  `compile` keeps returning `Result<Program, String>` = first diagnostic joined, so embedders
  don't break).
- Text output: for each diagnostic `eprintln!("error: line {}: {}", d.line, d.message)`.
- JSON output: `{"ok":false,"error":{"code":d0.code,"message":"line N: …","hint":…},"diagnostics":[…]}`.
  `diagnostics` is a new optional array; existing `error` shape is untouched.
- `nova test --json`: typecheck failure in a test file surfaces as that test failing with
  the type error message (same shape as parse errors today).

---

## 14. Compatibility analysis

### 14.1 Behaviour matrix

| Program class | dynamic (default) | gradual (opt-in) | strict (opt-in) |
|---|---|---|---|
| No hints | unchanged (byte-identical) | unchanged behaviour; checker infers softly, widens silently, emits nothing | inference errors (E0811/E0812/E0810) |
| Hints that pass today's literal check, used consistently | unchanged | unchanged, now fully checked | unchanged (plus fn annotations required) |
| Hints violated only by non-literal values (e.g. `let x: int = f();` where f returns string) | unchanged at compile; runtime may not notice | **new compile error** E0800 | same |
| `let x: int = 1; x = "s";` | allowed | **new compile error** E0800 | same |
| `fn f(a: int) -> int { return a + 1; }` | unchanged | fully checked (calls, returns) | same |
| Existing literal mismatch (`let x: int = "s";`) | unchanged message, code E0800 (see §13.3) | same | same |
| Dynamic patterns: `let x = 1; x = "s";` | allowed | allowed (soft widening) | E0811 |
| `import` with hints | hints not carried (unchanged) | carried via expansion (Option A); imported typed fns checked | same |
| REPL | unchanged | program buffers checked | same |
| VM / C / WASM / `.novac` | unchanged | unchanged bytecode/output for accepted programs (checker is read-only) | same |

### 14.2 Guarantees

- In `dynamic` mode the compiled program and all diagnostics are **exactly** as in 0.11
  (the hint-extended `Stmt` fields default to `None`; `parse_program` behaves the same; no
  new code paths execute).
- In `gradual`, only programs that **carry annotations** can newly fail. Unannotated
  programs never produce type diagnostics. Annotated programs that are type-consistent keep
  producing identical runtime output; annotated programs with latent mismatches now fail
  before codegen — that is the feature.
- Accepted programs always produce **identical bytecode** with or without checking
  (checker does not touch AST/bytecode) — verified by a differential test (T6).
- No change to `.novac` format (hints are not serialized; `Stmt` fields are skipped by the
  compiler), no change to C/WASM output, no change to runtime error messages except where
  the new pre-codegen diagnostic legitimately preempts them.
- Formatter: hints already round-trip; Option A simplifies fmt but does not require changing
  its behaviour in the same task. Existing formatter tests remain green (fixture gate).

### 14.3 Deliberate behaviour changes (documented, opt-in)

1. In `gradual`/`strict`, annotated declarations/calls/returns/operators get errors they
   didn't before (the point).
2. `type mismatch` literal errors reclassify from E0102 (parse family) to E0800 (type
   family) once the `RULES` entry is added — in all modes (message unchanged). Decision
   Q3.
3. In `strict` only: unannotated fn signatures and unknown names produce diagnostics.

### 14.4 Docs and tools

- README "Language model" line (`README.md:384`) currently says hints are a literal check —
  update when implementation lands (not in design-only phase).
- `docs/CHEATSHEET.md`, `docs/LLM_GUIDE.md` gain a "Type checking" section from §6/§13
  tables; `nova explain E08xx` auto-documents.
- `nova doc --json` unaffected (builtins only).

---

## 15. Performance considerations

### 15.1 Cost model

- **Zero cost when off:** `dynamic` uses the existing `parse_program` path; the checker is
  never invoked and the hint fields are `None`.
- **Checker cost:** O(AST nodes) time, one pass per function body plus one signature pass.
  Data structures: `HashMap<String, Binding>` per scope (or a `Vec` with linear scan for
  tiny scopes), `Type` enum cloned on joins; types are small (≤ 4-element unions, `Box`
  containers), no interning needed in v1.
- **No AST mutation, no bytecode impact:** runtime and compile-after-check performance are
  unchanged.
- **Allocation discipline:** avoid cloning strings in the hot path (`name: &str` keys,
  display only on diagnostics); joins allocate `Vec` only on union; builtin lookups via
  `&'static` name match (`builtin_types::info` returns a static ref; consider a `match`
  or a `once_cell`-free `static` table — std `OnceLock` is allowed like existing modules).

### 15.2 Bounds and budgets

- `MAX_UNION = 4`, `MAX_DIAGS = 50`, recursion via existing parser depth cap already
  bounds AST nesting (320). The checker itself uses recursion over the AST; deepest legal
  AST is bounded by the parser cap, so no new stack guard is needed (fixtures at depth 300
  with `--typecheck=gradual` must not overflow with the 8 MiB main stack from `build.rs`).
- No fixpoint loops (single pass; see §8) → no worst-case blowup.

### 15.3 Measurement plan (Gate D)

- Add a tiny harness (`scripts/bench_typecheck.ps1` or a test ignored by default) measuring
  `nova check --typecheck=gradual` vs `nova check` on: `examples/` corpus (61 files),
  a generated 5,000-line program, and a 200-function program. Acceptance target:
  ≤ 5 ms added per 1,000 lines on the dev box (report actual; no hard gate until measured);
  no effect on `nova run` of checked-but-clean programs beyond compile-time (< 1 ms per
  script typical).
- Regression check: existing bench suites (bench v3–v6) unchanged (they never enable the
  checker; and even with checking on, runtime output byte-identical).

---

## 16. Security & safety

- The checker is pure: reads AST, returns diagnostics. No I/O, no env, no process, no
  network, no threads, no `unsafe`. It is safe to call on untrusted input (fuzzed).
- No new permissions or trust boundaries. `--typecheck` is a compile-time convenience, not
  a sandbox feature.
- Diagnostics must not echo sensitive data: they only quote source tokens already in the
  user's file (names, types, operator symbols), never environment values or file contents.
- The existing parser's literal check remains active in all modes; the checker is strictly
  additive.
- Denial-of-service: bounded unions, bounded diagnostics, linear passes; no panics — fuzz
  (T7) includes deeply nested, huge-union, and adversarial shadowing sources.

---

## 17. Test matrix

Every tier maps to runnable tests. Fixture ids are referenced by rollout tasks (§18).

### T0 — Unit tests (`#[cfg(test)]` in `src/typecheck.rs` and `src/builtin_types.rs`)

| Id | What |
|---|---|
| T0.1 | `Type::display()` for every variant and normalized union (incl. `int | float`, `int[]`, `map<string, int>`, `fn(int, string) -> bool`) |
| T0.2 | `join()` table: identical, Any, Never, arrays/maps elementwise, union merge, cap→Any, order/dedup |
| T0.3 | `assignable()` table: every pair of scalars, Any both ways, Never→all, union distribution, container invariance incl. `Array(Any)`/`Map(Any,Any)` wildcards, Fn variance + arity, mismatched containers |
| T0.4 | `TypeHint → Type` mapping for all 8 names × dims 0..3 |
| T0.5 | `parse_mode` accepted/rejected strings; precedence resolution helper (flag > env > toml > default) with pure inputs |
| T0.6 | Builtin table invariants: unique names; every name in `builtins::names()` + 10 native has info; no stale entries; every `Fixed(Type)` is a valid `Type`; arity kinds are self-consistent (`Range(min<=max)`, `AtLeast(min)`) |

### T1 — Positive fixtures (accepted in gradual, same runtime output as unchecked)

| Id | Program shape | Expect |
|---|---|---|
| T1.1 | `let x: int = 5; let y: int = x + 1; print(y);` | ok, output `6` |
| T1.2 | `fn add(a: int, b: int) -> int { return a + b; } print(add(2, 3));` | ok, output `5` |
| T1.3 | `let xs: int[] = [1, 2, 3]; let s: int = xs[0] + xs[2];` | ok |
| T1.4 | `let m: map = {"a": 1}; let v: any = m["a"];` and `let n: map<string, int>`-equivalent typed map via builtins (`Map(Str,Int)` from typed operations) | ok |
| T1.5 | `let s: string = "a" + 1;` (+ concat with any type is legal at runtime) | ok |
| T1.6 | `let f: float = 1 + 2.5;` (arithmetic widening inside expression) | ok |
| T1.7 | `let r: range = 1..=3;` and `for i in 1..3 { … }` | ok |
| T1.8 | `fn fact(n: int) -> int { if n < 2 { return 1; } return n * fact(n - 1); }` (recursion with annotation) | ok |
| T1.9 | Mutual recursion with annotations: `even`/`odd` | ok |
| T1.10 | Closure capturing typed local: `let k: int = 3; let f = fn(x) { return x + k; }; print(map([1,2], f));` | ok, `[4, 5]` |
| T1.11 | HOFs with named fn callback typed: `map([1,2], fn(x){return x*2;})`, `filter`, `reduce` 2- and 3-arg, `for_each` | ok, same outputs |
| T1.12 | `let x: any = 1; x = "s";` (`any` accepts everything) | ok |
| T1.13 | `let d: array = []; d = [1];` (Any element wildcard) | ok |
| T1.14 | `const N: int = 3; let xs: int[] = []; for i in 0..N { push(xs, i); }` | ok |
| T1.15 | Destructuring: `let [a, b]: int[] = [1, 2]; let {x}: map = {"x": 9};` | ok |
| T1.16 | `match` returning consistent types; mixed types join (`match n { 0 => 0, _ => "s" }` → `int | string`, allowed when unannotated) | ok |
| T1.17 | `try { throw "boom"; } catch e { let s: string = e; }` (catch binds Str) | ok |
| T1.18 | Unannotated fn returning different types on branches + unannotated caller | ok (soft `Any`/union, no diagnostics) |
| T1.19 | Typed fn passed as value: `let f: any = add; print(f(1,2));` — callable through Any | ok |
| T1.20 | Imports: module A has `fn dbl(x: int) -> int`; main imports it (plain, `as ns`, selective) and calls with int | ok (requires Option A plumbing) |

### T2 — Negative fixtures (one per code; exact message + line; mode `gradual` unless noted)

| Id | Code | Source | Expected message (after `line N: `) |
|---|---|---|---|
| T2.1 | E0800 | `let x: int = "s";` (unchanged literal case) | `type mismatch: expected int, found string` |
| T2.2 | E0800 | `fn g() -> string { return "s"; } let x: int = g();` | `type mismatch: expected int, found string` |
| T2.3 | E0800 | `let x: int = 1; x = "s";` | `cannot assign value of type string to 'x': expected int` |
| T2.4 | E0800 | `let x: int = 1; x += "s";` | operator/assignment message (pinned in 2.3) |
| T2.5 | E0801 | `fn f(a: int) {}; f("s");` | `argument 1 of 'f' expects int, found string` |
| T2.6 | E0801 | second arg wrong: `fn f(a: int, b: bool) {}; f(1, "x");` | `argument 2 of 'f' expects bool, found string` |
| T2.7 | E0802 | `fn f() -> int { return "s"; }` | `return type mismatch: expected int, found string` |
| T2.8 | E0802 | `fn f(a: int) -> int { if a > 0 { return 1; } }` (fall-through) | `function 'f' can complete without returning int` |
| T2.9 | E0803 | `let x: int = "s" - 1;` | `operator '-' cannot be applied to string and int` |
| T2.10 | E0803 | `let x: int = true & 1;` | `operator '&' cannot be applied to bool and int` |
| T2.11 | E0803 | unary: `let x: string = -"s";` | `operator '-' cannot be applied to string` |
| T2.12 | E0803 | `let b: int = "a" < 1;` (compare mismatch) | `operator '<' cannot be applied to string and int` |
| T2.13 | E0804 | `let x: int = 5; let y = x[0];` | `cannot index value of type int` |
| T2.14 | E0805 | `fn f(a: int) {}; f();` / `f(1, 2);` | `'f' expects 1 argument, got 0` (final wording in 2.2) |
| T2.15 | E0805 | builtin arity: `len();` | `'len' expects 1 argument, got 0` |
| T2.16 | E0806 | `let x: int = 1; x();` | `value of type int is not callable` |
| T2.17 | E0807 | `for x in 42 { }` | `cannot iterate over value of type int` |
| T2.18 | E0808 | `let x: int = 5; print(x.field);` | `cannot access field 'field' on value of type int` |
| T2.19 | E0809 | typed map: `let m = map([["a", 1]]); let mm: map<string, int> = m;` (via a typed `m: map<string,int>` source) then `mm[1]` | `map key type mismatch: expected string, found int` (fixture must construct typed map per 2.1 surface) |
| T2.20 | E0810 | strict: `fn f(a) -> int { return 1; }` | `missing type annotation for parameter 'a' of 'f'` |
| T2.21 | E0810 | strict: `fn f() { }` (return missing) | `missing type annotation for return type of 'f'` |
| T2.22 | E0810 | strict: recursive unannotated return: `fn f(n) { if n < 1 { return 0; } return f(n-1); }` | missing return annotation message |
| T2.23 | E0811 | strict: `let x = 1; x = "s";` | `type mismatch: 'x' inferred as int, found string` |
| T2.24 | E0812 | strict: `print(y);` with no declaration | `undefined variable 'y'` |

Each T2 fixture also asserts: exit code 1, stderr contains `error: line N: …`, stdout empty
(or only pre-error output), and `nova run --json` yields `ok:false` with the right `code`.

### T3 — Boundary / corner cases

| Id | Case | Expect |
|---|---|---|
| T3.1 | `Any` operand in every operator position (`let a: any = 1; a + 1`, `a & 1`, `-a`, `a[0]`, `a.f`, `a(1)`) | no diagnostics, type `Any` (except `==`/`!` → Bool) |
| T3.2 | `Str + any` and `any + Str` (concat is legal both ways) | `Str` result (or `Any` if the any is on the left? — rule: the Str side forces Str) |
| T3.3 | `&&`/`||` value-preserving: `let a: int = 1 && 2;` ok; `let b: int = 0 && 2;` → E0800 (Bool) ; `let c: int = 0 || 7;` ok; literal-truthy left elimination | matches VM results for the same expressions (`0 && 2` really is `false`) |
| T3.4 | `**` typing: `let a: int = 2 ** 10;` ok; `let b: float = 2 ** 0.5;` ok; `let c: int = 2 ** -1;` E0800 (int|float includes float → expected int not assignable — check rule: Union([Int,Float]) is not assignable to Int) | as specified |
| T3.5 | `int` vs `float`: `let x: float = 1;` → E0800 (today's literal check: `found int`? — verify today's message is `expected float, found int`; keep); `let y: float = 1 + 2.5;` ok; `let z: float = 1; z = 1;` E0800 |
| T3.6 | Empty containers: `let a: int[] = [];` ok; `let m: map = {};` ok; `let a2: string[] = [1];` → E0800 (Array(Int) not assignable to Array(Str)) |
| T3.7 | Nested arrays: `let g: int[][] = [[1], [2, 3]];` ok; `[[1], ["s"]]` → declared `int[][]` → E0800 |
| T3.8 | Change of element type: `let a: int[] = [1]; a[0] = "s";` → E0800 |
| T3.9 | Map index assignment with a new key on a typed map: allowed if key/value types fit; wrong value → E0800; wrong key → E0809 |
| T3.10 | `.field` sugar on maps (`let p = Point(1,2); p.x`) | ok (map base); on `Any` → Any; on typed non-map → E0808 |
| T3.11 | Shadowing: outer `let x: int = 1;` inner `{ let x = "s"; print(x); } print(x + 1);` | ok; both typed independently |
| T3.12 | Reassignment to a soft local inside a branch and after: `let x = 1; if c { x = 1.5; } x = "s";` | gradual: ok, widens; strict: E0811 on the widening |
| T3.13 | For-loop bindings: `for i, x in [10, 20]` → `i: int`, `x: int`; reassigning `x = "s"` inside body → soft widen/ok; `for c in "abc"` → `c: string`; `for k in {"a": 1}` → `k: string` |
| T3.14 | Closure capture: `let k: int = 1; let f = fn() { return k + 1; }; k = 2;` (soft) — lifetime and type snapshot; closure returning wrong type joined softly | ok in gradual; ret inferred `int` |
| T3.15 | `map` disambiguation: `map([["a", 1]])` (constructor, 1 arg) → `Map(Str, Int)`? (or Any per L2 table) vs `map([1,2], f)` (HOF, 2 args) | both accepted, different result types |
| T3.16 | `reduce` arity 2 vs 3, callback types mismatched | E0801/E0805 as appropriate |
| T3.17 | `match` with binding arm `match x { n if n > 2 => n, _ => 0 }` where `x: int` → arm value int; join int; guard/value mistakes diagnosed | ok for the valid form |
| T3.18 | Range patterns in match on int (no false positive) | ok |
| T3.19 | `throw` inside `if` branch: `fn f(b: bool) -> int { if b { throw "x"; } return 1; }` → ok (Never joins fine, no fall-through error since return follows) | ok |
| T3.20 | `try/catch`: catch name is `Str`; `throw 5` allowed (any value thrown) — `catch e` still `Str` at runtime; assign `let n: int = e;` → E0800 in gradual | as specified |
| T3.21 | Top-level statements: globals + hoisted fns calling functions defined later; global hint before/after use | ok |
| T3.22 | Named fn shadowed by a local `let f = 5; f();` | E0806 (local binding wins) |
| T3.23 | Builtin shadowed by a local `let len = 5; len();` | E0806; `len("abc")` later in another scope → builtin rule again |
| T3.24 | `stdlib` special forms: `assert(cond)` 1 or 2 args, `substr(s, 1)` / `substr(s, 1, 2)`, `min(a, b)` / `min(arr)` | accepted (no E0805 on optional/variadic forms) |
| T3.25 | `print()` with 0 args? (today runtime expects 1 argument? — match the real arity of the native builtin) | fixture pinned to runtime |
| T3.26 | Deep nesting: 300-level nested arrays/parens/match with annotations in gradual mode | no stack overflow, correct result (bounded by parser cap 320) |
| T3.27 | Unicode identifiers/strings do not affect typing; line numbers on multi-line lambdas, f-string interpolations, match block arms with hints | correct line numbers in diagnostics |
| T3.28 | Import cycles with hints don't loop (expansion handles); selective rename carries hints; a module with type errors reports the error with the **module's file/line** (see §20 provenance note) |

### T4 — CLI / JSON / UX integration

| Id | Test |
|---|---|
| T4.1 | `nova check --typecheck=gradual <bad file>` → exit 1, stderr `error: line N: …`, multiple diagnostics in source order |
| T4.2 | `nova run --typecheck=gradual <bad file>` → same diagnostics; program not run |
| T4.3 | `nova run --typecheck=gradual --json <bad file>` → `ok:false`, `error.code == "E0801"`, `diagnostics` array present; good file → `ok:true` unchanged |
| T4.4 | `nova check --json` on a clean typed file → `ok:true` (+ optional typecheck summary); on failure error envelope |
| T4.5 | Mode precedence: CLI overrides env; env overrides `nova.toml`; invalid values error (exit 1, message) |
| T4.6 | `nova explain E0800` … `E0812` all return explanations; `nova explain E0899` unknown → exit 1 (unchanged behaviour) |
| T4.7 | Default mode (no flags/env/toml) with a bad-but-literal-valid annotated program (T2.2) → **compiles and runs as today** (proves default is dynamic and zero-regression) |
| T4.8 | `nova test` with a typed bad test file + `--typecheck=gradual`/config → test reported failed with type error; other tests still run |
| T4.9 | `nova build`/`nova cc`/`nova wasm` with `--typecheck=gradual` bad file → error before codegen; with a good typed file → outputs identical to no-typecheck run |
| T4.10 | REPL: define typed fn with `--typecheck=gradual`; call with wrong arg → diagnostic, session survives |
| T4.11 | `nova fmt --check` on typed sources unchanged; diagnostics lines/line numbers stable |
| T4.12 | Invalid annotations (existing unknown type error) unchanged |

### T5 — Regression gates

- `cargo build --release` 0 warnings.
- `cargo test --release --no-fail-fast` — all existing tests (baseline 1,407 passed / 5
  ignored) still pass in `dynamic`; diagnostic-vector tests updated only where §13.3
  intentionally changes an error code (reviewed diff).
- `nova test tests_nova` → 68/68; `examples/run_all.ps1` → 61/61 (default mode).
- `tests_nova`/examples also run with `NOVA_TYPECHECK=gradual` (via a CI-only step) and —
  expectation: **all existing files contain at most literal-checked hints and should pass**
  the gradual checker; any failure is triaged as either a checker false positive (fix the
  checker) or a genuine latent bug in the sample (fix the sample with review). This is a
  powerful false-positive gate and must be part of definition-of-done.

### T6 — Differential / backends

| Id | Test |
|---|---|
| T6.1 | Same source compiled with and without checker (accepted files) → identical `.novac` bytes? (Hints are not serialized; AST is identical for compiler → `.novac` must be byte-identical). Gate. |
| T6.2 | Same program via `nova run` and `nova cc` on the T1 fixture set → byte-identical stdout/exit; the operator table cells (§11.3) each have a one-line program run on the VM to confirm the runtime result matches the static rule's accepted/rejected verdict. |
| T6.3 | `nova wasm` on the supported subset of T1 fixtures → unchanged output; type checking does not affect it. |
| T6.4 | Runtime error messages preempted by new type errors are listed explicitly (snapshot of which section errors you now catch at compile time vs runtime). |

### T7 — Fuzzing

Extend `tests/fuzz_lang.rs` (or a new `tests/typecheck_fuzz.rs`):
- Random token soup with `--typecheck=gradual|strict` → never panic, never hang, exit in
  {0,1}, bounded diagnostics (≤ 50 + note).
- Generated well-formed typed programs (grammar-based generator seeded) → idempotence:
  `check` twice → same diagnostics; `dynamic` parse never affected.
- Adversarial: 300-level nested `let x: T = …` chains, 1,000 same-name shadowing scopes,
  1,000 distinct union arms (`match` on a string with many arms), 5,000-line file; measure
  time sanity (no exponential blowup).
- Truncated/mutated typed fixtures → clean errors, no panics.

### T8 — Performance gates

- `scripts/bench_typecheck.ps1` (new): `nova check` vs `nova check --typecheck=gradual` on
  the examples corpus and a synthetic 5k-line file; record median ms in
  `docs/TYPE_SYSTEM_PERF.md` when implemented; gate: no more than +1 s on the 5k-line file
  (generous first gate), report variance.
- Confirm `nova run` of typed programs has no runtime overhead (identical `.novac`/output
  is the proof; optional bench v6 row).

---

## 18. Rollout plan (independently reviewable sub-tasks)

Each sub-task is a separate commit (when the user allows commits), each with its own
tests, each reverting cleanly. **No task starts until this design is approved.**

| # | Task | Files | Acceptance |
|---|---|---|---|
| 2.1 | Type core + registry: `Type`, `FnType` display/join/assignable, `Mode`, `Diagnostic`; registry entries E0800–E0812 (title/hint/explain); `RULES` additions; unit tests T0.1–T0.5. No CLI | new `src/typecheck.rs` (types only), `src/diagnostics.rs` | cargo test green; `nova explain E0800` prints; zero behaviour change (module not called yet) |
| 2.2 | Hint plumbing (Option A): add optional hint fields to `Stmt::Let`/`Stmt::Fn`; parser fills them; update all construction sites; `modules.rs` carries them through both expansion paths; wrappers keep `parse_program_with_hints`/slots APIs green; tests: imports with hints reach AST after expand (fixtures); existing suites green | `src/ast.rs`, `src/parser.rs`, `src/modules.rs`, mechanical sites in `compiler.rs`/`codegen_c.rs`/`fmt.rs`/`dap.rs`/`lsp.rs` | build shows every updated site; fmt/parser tests unchanged; 1,407 tests green |
| 2.3 | Builtin type table (`src/builtin_types.rs`) L0/L1 for all 202 names + L2 closed list; parity tests T0.6; special-form HOF metadata | new file + `src/typecheck.rs` glue + test hooks | parity test passes for every builtin name; no runtime change |
| 2.4 | Checker core: scopes, pass A–E, expression/statement rules for everything in §11 except HOF/builtins nuances; check() returns diagnostics; unit tests T0 + tests/typecheck_lang.rs (T1.1–T1.19, T2.1–T2.19, T3 subset) | `src/typecheck.rs`, `tests/typecheck_lang.rs` | checker passes its own suite; library API `typecheck::check`; not yet wired to CLI (tests call check directly via a small harness or `lib` tests) |
| 2.5 | CLI/config/JSON integration: `--typecheck=…`, `NOVA_TYPECHECK`, `nova.toml [types]`, text + JSON output, `check`/`run`/`test`/`build`/`cc`/`wasm`/REPL wiring, LSP diagnostics, T4 tests, `nova explain` tests | `src/main.rs`, `src/lib.rs`, `src/repl.rs`, `src/lsp.rs`, `src/testrunner.rs`, `src/diagnostics.rs`, `tests/cli_lang.rs` (or new `tests/typecheck_cli.rs`) | T4 all green; default dynamic mode shows zero diffs; JSON envelope backwards compatible |
| 2.6 | Deep fixtures: complete T2/T3 matrices; T5 gate (run `tests_nova`/examples under `NOVA_TYPECHECK=gradual` and fix false positives); T6 differential (byte-identical `.novac`; VM/C/WASM spot checks); T7 fuzz; T8 perf script | `tests/typecheck_lang.rs`, `tests/typecheck_fuzz.rs`, `tests/fuzz_lang.rs` or new, `scripts/bench_typecheck.ps1`, `docs/TYPE_SYSTEM_PERF.md` | all gates green; triage log for any new diagnostics on shipped Nova files |
| 2.7 | Docs: type-checking section in README/CHEATSHEET/LLM_GUIDE/ERRORS, `nova explain` coverage, `docs/WHATS_NEW_0.12.md` draft, spec EBNF unchanged (syntax untouched) | docs/ | doc snippets verified by running them; docs claim only implemented behaviour |
| 2.8 | Default flip readiness review (NOT executed automatically): report with soak data, false-positive rate, perf numbers; decision belongs to the reviewer/user | `docs/` | explicit go/no-go; default stays `dynamic` until approved |

Dependency: 2.2 can start in parallel with 2.1/2.3; 2.4 needs 2.1–2.3; 2.5 needs 2.4; 2.6
needs 2.5. Estimated size: 2.1 ~600 lines (incl. tests), 2.2 ~150-250 lines touches 7 files,
2.3 ~700 lines data, 2.4 ~900-1,200 lines, 2.5 ~300 lines, 2.6 mostly test code, 2.7 docs.

---

## 19. Risks & mitigations

| Risk | Likelihood | Mitigation |
|---|---|---|
| False positives on real Nova programs (subtle runtime semantics missed) | Medium | Differential fixtures (T6) derive rules from `vm.rs`; T5 step runs tests_nova/examples under gradual; conservative `Any` fallback for any rule not pinned |
| Scope creep into flow-sensitive/static-everywhere | Medium | Non-goals list; modes gate everything; review before 2.4/2.8 |
| Hint plumbing breaks formatter or imports | Medium | Option A keeps `parse_program_with_hints` wrappers; 2.2 has its own gate (fmt tests + import fixtures); 2.2 reverts independently |
| Union explosion / poor messages | Low-Med | `MAX_UNION=4` → `Any`; display canonicalized; tests assert exact strings |
| Error-code churn breaks consumers | Low | Only `type mismatch` reclass (Q3); message text unchanged; envelope additive (`diagnostics` optional) |
| Diagnostics get swallowed or duplicated by multiple pipelines | Medium | Only one integration point per entry path; `compile_source` is the funnel; dict-style dedupe in 2.5 tests |
| Recursive/mutual inference wrong | Low | v1 rule: unannotated recursive → `Any` (strict requires annotations) |

---

## 20. Open questions for reviewer

Recommended defaults in **bold**; answer inline and these become the frozen contract for
implementation.

- **Q1 — Mode naming/flags:** `dynamic | gradual | strict` with `--typecheck[=MODE]`,
  `NOVA_TYPECHECK`, `nova.toml [types] mode`. **Recommended: yes, as written.**
- **Q2 — Default mode:** keep `dynamic` in the 0.12 release, plan a `gradual` default in a
  later minor after a soak (2.8 report). **Recommended: keep dynamic now.**
- **Q3 — Error-code reclassification:** move `type mismatch` literal errors from E0102 to
  E0800 in the registry (message unchanged), or keep E0102 forever for the parser path?
  **Recommended: unify under E0800** (one type-error family; snapshot/update the existing
  diagnostics unit vectors).
- **Q4 — int→float assignability:** keep strict (`let x: float = 1;` stays an error, as
  today's literal check). **Recommended: keep strict; arithmetic still mixes.**
- **Q5 — Option A (hint fields on AST)** vs alternatives. **Recommended: Option A.**
- **Q6 — Lambda annotations:** defer lambda param/return hints to a separate grammar task,
  or include in Phase 2? **Recommended: defer** (v1 lambda params are `Any`).
- **Q7 — `strict` scope:** require annotations only on fn params/returns, or also on
  top-level globals? **Recommended: fn params/returns only** in v1 (E0810); globals get
  inferred-hard types (E0811 on conflict).
- **Q8 — Container variance:** invariant arrays/maps in v1. **Recommended: invariant**
  (mutable containers); revisit if strict is noisy.
- **Q9 — Builtin table shape:** `src/builtin_types.rs` static table + parity test.
  **Recommended: yes**; L2 special cases limited to the closed list in §12.2.
- **Q10 — Multi-diagnostic JSON:** add optional `"diagnostics":[…]` to the existing error
  envelope, keep `"error"` = first diagnostic. **Recommended: yes.**
- **Q11 — Columns/ranges:** v1 is line-only; column spans are a separate cross-cutting
  AST/RFC task. **Recommended: accept line-only for now.**
- **Q12 — Import provenance in diagnostics:** when an imported module has a type error,
  report the module's line (no filename plumbing exists in `Diagnostic`). Add `file:
  Option<String>` now or later? **Recommended: add `file: Option<String>` to `Diagnostic`
  from 2.1** (cheap, avoids a breaking change later; text prints `file:line` when present).
- **Q13 — Should `gradual` also warn on inferred contradictions** (soft widenings) as
  lint-only diagnostics? **Recommended: no** in v1 (silent widen is the gradual contract);
  reconsider after soak.

---

## 21. Appendix — quick reference

### A. Annotation grammar today (unchanged by this design)

```
type        := basetype ( "[" "]" )*
basetype    := "int" | "float" | "string" | "bool" | "array" | "map" | "any" | "nil"
let_hint    := IDENT ":" type                       # let x: int = 5;
destr_hint  := ( "[" IDENT ("," IDENT)* "]" | "{" IDENT ("," IDENT)* "}" ) ":" type
fn_param    := IDENT ( ":" type )?                  # fn f(a: int, b) -> ...
fn_ret      := "->" type
```

Hints are checked at parse time against literal initializers (`line N: type mismatch: …`)
and are erased before compilation. This design adds checking of everything else without
touching this grammar.

### B. Runtime-vs-checker operator table pointer

Normative runtime code: `add_values` (`vm.rs:1851`), `sub_values` (`vm.rs:1902`),
`modulo_values`, `div_values`, `pow` (`builtins` id `pow`), `compare_values`
(`vm.rs:1976-1997`), `Op::Neg/Not/BitAnd..` (`vm.rs:894-930`), truthiness in
`value.rs::truthy`, equality in `value.rs::eq_value`. The §11.3 table is a transcription;
T6.2 fixtures are the proof.

### C. Existing evidence index (for reviewers)

| Claim | Evidence |
|---|---|
| Type hints syntax, NAMES, literal-only check | `src/ast.rs:187-253` |
| Hint recording & slots per statement | `src/parser.rs:42-60`, `72-110`, `1456-1469` |
| Hint grammar (type names, `[]` dims) | `src/parser.rs:612-647` |
| Hints dropped at function boundaries? no — dropped by `parse_program` | `src/parser.rs:63-70` |
| Formatter carries hints through nested bodies | `src/fmt.rs` (`ExprCtx`, `render_checked_entries`, `render_stmt_body`), commit `d87003d` |
| Imports re-parse without hints; namespace renames | `src/modules.rs` (`expand`, `rename_stmts`, `Renamer`) |
| Pipeline order | `src/main.rs:101-108`, `src/lib.rs:58-70` |
| Runtime operator semantics | `src/vm.rs:877-930`, `1851-1910`, `1976-1997` |
| Diagnostics registry / code matching | `src/diagnostics.rs:595-739` |
| Existing literal message tests | `src/fmt.rs:2456-2479`, `2682-2740` |
| README's current claim ("literal check") | `README.md:384` |
| Baseline test totals | 1,407 passed / 5 ignored; tests_nova 68; examples 61 (`b303d3d`) |

---

*End of design. Implementation landed in v0.12.0 (tasks 2.1–2.8); see §22.*

---

## 22. Implementation status (0.12.0 development line)

This design has been implemented for v0.12.0:

- `src/typecheck.rs` - types (`Type`, `FnSig`), normalization (`union_of`,
  `MAX_UNION = 4`), relations (`assignable`, `join`), modes
  (`dynamic`/`gradual`/`strict`), configuration (`--typecheck[=MODE]` >
  `NOVA_TYPECHECK` > `nova.toml [types] mode` > `dynamic`), scope/symbol
  resolution, expression and statement rules, HOF (`map`/`filter`/`for_each`/
  `reduce`), match bindings, try/catch, lambdas.
- `src/builtin_types.rs` - static signatures for the safe subset of builtins
  (arity, fixed parameters, return shapes); unknown builtins stay `any` and are
  never guessed.
- `src/diagnostics.rs` - E0800..E0812 registered for `nova explain` and
  message-based classification.
- `src/ast.rs` / `src/parser.rs` - `Stmt::Let.hint : Option<TypeHint>` and
  `Stmt::Fn.hints : FnHints` (Option A). The formatter's annotation-slot
  pipeline is unchanged; `modules::expand` renames statements in place so
  hints survive plain, namespaced and selective imports.
- Wiring: `main.rs` (`compile_source`), `lib.rs` (`compile`), `repl.rs`
  (program mode) and `testrunner.rs` all call `typecheck::check_or_error`.

**Refinement made while implementing the test matrix:** in `gradual` mode only
annotation-driven diagnostics are errors (E0800 on hint mismatch / hard
assignment, E0801 against a hard parameter hint, E0802 against a hard return
hint and fallthrough). Diagnostics that rely on inference or builtin
signatures (E0803-E0809: operators, indexing, callability, iteration, field
access, map keys, arity of unannotated calls) are emitted in `strict` mode
only. This keeps existing dynamic programs (including the whole `tests_nova`
corpus, which deliberately triggers runtime errors inside `try`) free of
false positives under `--typecheck=gradual`.

Tests added: `tests/typecheck_lang.rs` (30 library-level cases) and
`tests/typecheck_cli_lang.rs` (9 black-box CLI cases: flag, precedence, env,
`nova.toml`, JSON envelope code, strict annotations, usage error, `explain`,
clean strict program). The full `tests_nova` suite (68 files) and all 61
golden examples also pass under `NOVA_TYPECHECK=gradual`.

---

## 23. Scaling wave additions (shipped in v0.13.0)

- **UFCS (`Expr::MethodCall`):** `x.f(a, b)` dispatches to `x["f"](a, b)` when `x` is a map containing key `"f"`, otherwise to `f(x, a, b)` across VM, `.novac`, WASM (zero new opcodes), C99, `nova fmt`, and `typecheck.rs`.
- **Generics (`FnHints::type_params`, `Type::Param`):** `fn f<T, U>(x: T) -> T` parses, formats, and type-checks with per-call parameter unification and return substitution; erased before code generation.
- **Flow-sensitive type narrowing:** `if x != nil`, `if x == nil`, `if type(x) == "T"`, `&&`/`||`/`!` combinations, and early-return/throw narrowing (`if x == nil { return ...; }`).
- **Column-accurate multi-error diagnostics:** `Token.col` (1-based) in `src/lexer.rs`, `Diagnostic.col` + `resolve_columns()` in `src/typecheck.rs`, multi-error `nova check` / `nova check --json` (`"diagnostics":[{code,severity,line,column,message,hint}, ...]`), and column-accurate ranges in `src/lsp.rs`.
- **Closure capture warning (`W0801`):** warns when a closure mutates a by-value captured local (published by CLI and LSP).
- **Tests:** `tests/r1_ux_fixes_lang.rs` (5 tests) and `tests/scaling_v013_lang.rs` (4 tests, including VM == WASM == C99 UFCS parity).
