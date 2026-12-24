# Embedding Nova in Rust

Nova ships as both a CLI binary (`nova`) and a library crate (`src/lib.rs`).
Zero external dependencies — only `std`.

## Add as a dependency

```toml
# your Cargo.toml
[dependencies]
nova = { path = "../nova-lang" }   # path to a checkout of this repository
```

## Quick start

```rust
use nova::value::Value;

fn main() -> Result<(), String> {
    let mut engine = nova::Engine::new();
    engine.eval("fn sq(x) { return x * x; }")?;
    let out = engine.call("sq", vec![Value::Int(7)])?;
    println!("sq(7) = {}", out.display()); // sq(7) = 49
    Ok(())
}
```

## Public API (v2)

| Item | Signature | Notes |
|---|---|---|
| `nova::compile` | `fn(&str) -> Result<bytecode::Program, String>` | lex → parse → expand imports (relative to cwd) → compile → optimize (unless `NOVA_NO_OPT=1`) |
| `nova::run` | `fn(&str) -> Result<vm::VM, String>` | compile + run on a fresh VM; returns the VM for inspection |
| `Engine::new` | `fn() -> Engine` | session with all builtins registered |
| `Engine::eval` | `fn(&mut self, src: &str) -> Result<(), String>` | compile + run in the session; errors leave the session usable |
| `Engine::call` | `fn(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String>` | invoke a global callable; arguments round-trip through Nova literals |
| `Engine::get` | `fn(&self, name: &str) -> Option<&Value>` | borrow a global by name |
| `Engine::get_global` | `fn(&self, name: &str) -> Option<Value>` | owned snapshot of a global |
| `Engine::globals` | `fn(&self) -> Vec<(String, Value)>` | every global (builtins included), sorted by name |
| `Engine::functions` | `fn(&self) -> Vec<(String, usize)>` | compiled chunks as `(name, arity)`, excluding `<main>` |
| `Engine::eval_file` | `fn(&mut self, path: &str) -> Result<(), String>` | read + expand imports relative to the file + run |
| `Engine::reset` | `fn(&mut self)` | fresh VM: drop all session state, keep builtins |
| `Engine::vm` | `fn(&self) -> &vm::VM` | read-only access to globals / loaded chunks |

All compiler stages are public modules too: `lexer`, `parser`, `ast`,
`compiler`, `optimizer`, `bytecode`, `serialize` (`.novac` bytecode encode/decode),
`value`, `vm`, `builtins*`, `fmt`, `docgen`, `testrunner`, `codegen_c` (AST→C99),
`repl`, `modules`.

## Calling Nova from Rust

`Engine::call` looks up a global callable and invokes it with arguments you
build in Rust:

```rust
let mut engine = nova::Engine::new();
engine.eval("fn greet(name, times) { let out = \"\"; for i in 0..times { out += \"hi \" + name + \"!\"; } return out; }")?;
let out = engine.call("greet", vec![Value::Str(Rc::new("nova".into())), Value::Int(2)])?;
assert_eq!(out.display(), "hi nova!hi nova!");
```

Arguments may be `nil`, `bool`, `int`, `float`, `string`, `range`, or (nested)
`array` / `map` values:

```rust
engine.eval("fn total(xs) { let s = 0; for x in xs { s += x; } return s; }")?;
let nums = Value::Array(Rc::new(RefCell::new(vec![Value::Int(10), Value::Int(20), Value::Int(12)])));
assert_eq!(engine.call("total", vec![nums])?.as_int(), Some(42));
```

Errors are plain strings and the session stays usable afterwards:

```rust
engine.call("missing", vec![]).unwrap_err();   // call: no global named 'missing'
engine.eval("fn one(a) { return a; }")?;
engine.call("one", vec![Value::Int(1), Value::Int(2)]).unwrap_err();
// call: 'one' expects 1 argument(s), got 2
```

## Reading globals and functions

```rust
let mut engine = nova::Engine::new();
engine.eval("let answer = 40 + 2;")?;
engine.eval("fn double(x) { return x * 2; }")?;
println!("{:?}", engine.get_global("answer").map(|v| v.display())); // Some("42")
println!("{:?}", engine.functions());                               // [("double", 1)]
println!("{}", engine.globals().iter().any(|(n, _)| n == "print")); // true
```

`globals()` returns `(name, value)` pairs sorted by name; it includes every
builtin (`print`, `len`, `json_parse`, …) as well as your own definitions.
`functions()` returns one entry per compiled function chunk in definition
order: `("name", arity)`. Lambdas appear as `("<closure@LINE>", arity)`, and a
redefined function appears once per definition. The program entry chunk
`<main>` is excluded.

## Running files

`eval_file` reads a source file, resolves its `import`s relative to the file's
directory (like the CLI), and runs it in the session so its definitions stay
available:

```rust
// main.nova
//   import "lib.nova";
//   let from_file = triple(14);
// lib.nova
//   fn triple(x) { return x * 3; }

engine.eval_file("main.nova")?;
println!("{}", engine.get_global("from_file").unwrap().display()); // 42
```

## Resetting a session

```rust
engine.reset();
println!("{:?}", engine.get_global("answer").map(|v| v.display())); // None
println!("{:?}", engine.functions());                                // []
engine.eval("let b = len([1, 2, 3]);")?;
println!("{}", engine.get_global("b").unwrap().display());          // 3
```

## Reading values

`Value` exposes representation-independent accessors:

```rust
v.is_nil(); v.as_bool(); v.as_int(); v.as_float(); v.as_num();
v.as_str(); v.as_array(); v.as_map(); v.as_range(); v.as_function(); v.as_builtin();
v.truthy(); v.type_name(); v.display(); v.eq_value(&other);
```

## Bytecode files

```rust
let program = nova::compile(src)?;
nova::serialize::encode_file(&program, "out.novac")?;   // CRC32 + varints, version 2
let program = nova::serialize::decode_file("out.novac")?;
```

## Limitations

- `call` works by serializing each argument back to a Nova literal and
  evaluating `let __nova_r = name(__nova_a0, ...);` through the compiler. It is
  a convenience bridge, not a zero-cost ABI: every call compiles a tiny
  program and leaves the temporaries `__nova_a0..`, `__nova_r` in the session
  (they are overwritten by the next call, so use those names for nothing else).
- Aggregate arguments are copied by value: a callee that mutates an array or
  map argument does not modify the caller's original. Aggregate *return*
  values are shared `Rc` handles, not deep copies.
- Arguments of type `function`, `builtin` (and closures) cannot be passed:
  `call: 'id': argument 0: cannot serialize a function value ...`. Non-finite
  floats (`NaN`, `inf`) and aggregates nested more than 64 deep (e.g. cyclic
  structures) also return errors.
- Arity is checked up front for named functions; builtins and closures are
  checked by the VM itself.
- `Value` is `!Send` + `!Sync` (it is `Rc`-backed): keep an `Engine` on one
  thread.
- Nova code runs sandboxed by design: no file, network, or process builtins
  (`env(name)` reads environment variables; `time_ms()` reads the clock).
  Recursion is bounded only by memory (the VM uses heap frames, not the Rust
  stack).
- `codegen_c::compile_to_c` rejects map literals (`cc: map literals are not supported
  by the C backend yet`); everything else transpiles (22/22 examples match).
