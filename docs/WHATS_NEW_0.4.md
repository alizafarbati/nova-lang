# Nova v0.4.0 — What's New

v0.4 is a superset of v0.3. Everything in `WHATS_NEW_0.3.md` still works.

## 1. Lambdas and closures

```nova
let double = fn(n) { n * 2 };          // implicit return of the last expression
let add = fn(a, b) { return a + b; };  // explicit return works too
print(double(5));                     // 10
```

- `fn(params) { body }` is an expression: pass it, store it, return it, put it in arrays/maps.
- Closures capture **visible locals by value at creation** (snapshot). Later mutation of the
  original variable does not affect the closure, and mutations made inside the closure do not
  leak out:
  ```nova
  fn make_counter() {
      let n = 0;
      return fn() { n += 1; return n; };
  }
  let c = make_counter();
  print(c());  // 1
  print(c());  // 1  (each call starts from the captured snapshot)
  ```
- Top-level `let` bindings are globals and stay late-bound (shared), not captured.
- Captures nest: a closure inside a closure captures the outer captures.
- `fn` statements (named functions) inside a closure body are a compile error; use
  `let f = fn(...) { ... };` instead.
- Self-recursion via a captured local does not work (the snapshot predates the assignment);
  assign to a global or a named function instead.

## 2. Higher-order functions

`map`, `filter`, `reduce`, `for_each` are desugared by the compiler into inline loops, so the
callback can be a named function, a lambda/closure, or a builtin:

```nova
print(map([1, 2, 3], fn(x) { x * x; }));      // [1, 4, 9]
print(filter([1, 2, 3, 4], fn(x) { x % 2 == 0; })); // [2, 4]
print(reduce([1, 2, 3], fn(a, b) { a + b; })); // 6   (first element is the seed)
print(reduce([1, 2, 3], 10, fn(a, b) { a + b; })); // 16 (explicit seed)
for_each(["1", "2"], fn(s) { print(int(s)); });
print(map(["1", "2"], int));                  // builtin as callback
```

- `map(iterable, f)` works on arrays, strings (chars), ranges and maps (keys). The 1-argument
  `map([k, v, ...])` map constructor is unchanged.
- `reduce(iter, f)` seeds with the first element (nil when empty); `reduce(iter, init, f)` uses
  `init`.

## 3. I/O builtins (13)

`read_file write_file append_file file_exists remove_file list_dir read_line read_all args exit
cwd mkdir temp_dir`

- Set `NOVA_SANDBOX=1` to disable filesystem access (each op errors with
  `io: disabled by NOVA_SANDBOX`).

## 4. Regex builtins (6)

`re_match re_find re_find_all re_replace re_split re_groups` — a hand-rolled backtracking engine:
classes `[a-z]`, `\d \w \s`, groups `(...)` `(?:...)`, alternation `|`, quantifiers `* + ? {n,m}`
(lazy with `?`), anchors `^ $`. Step limit 1,000,000 guards catastrophic backtracking.

## 5. Parser leniency

- A trailing `;` may be omitted before `}`: `fn(x) { x + 1 }` and `if c { f() }` are valid.
- In lambda bodies the trailing expression is the return value.

## 6. Limits

- `nova cc` (C backend) rejects map literals and closures with a clear error.
- `.novac` bytecode files from v0.1/v0.2 (format version 1) must be rebuilt.
