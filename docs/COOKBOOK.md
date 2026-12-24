# Nova Cookbook - 34 v0.1 recipes + 17 v0.5 recipes + 8 v0.6 recipes + 8 v0.7 recipes + 10 v0.8 recipes

R01-R34 are pure v0.1 Nova, zero stdlib (v0.1 has only the 10 builtins). Every v0.1 code block was
concatenated in order into one verification program and run on the reference binary: exit 0, output
equals the quoted notes. Top-level demo variables are prefixed `rNN_` so the blocks never collide
when concatenated. R17 needs `gcd` (R16), R25 needs `count_value` (R24), R34 needs `reverse_in_place` (R02).

R35-R51 use v0.5 features (`match`, `import`, `try`/`catch`/`throw`, closures, the
`map`/`filter`/`reduce`/`for_each` higher-order builtins, maps and JSON). Each was run as its own file
on the v0.5.0 reference binary and the quoted output is the real stdout; the `import` recipes need the
files shown on disk.

R52-R59 use v0.6 features (structs, the 12 formatting builtins, closures as stateful objects,
match-based dispatch, imports, `try`/`catch` pipelines, map-centric data modeling and JSON). Each was
run as its own file on the v0.6.0 reference binary and the quoted output is the real stdout; R56 needs
the two files shown on disk.

R60-R67 use v0.7 features (bitwise operators, labeled loops, destructuring, `const`, float `%` and
exponent literals, the path/time/system/bits builtins). Each was run as its own file on the v0.7.0
reference binary and the quoted output is the real stdout.

R68-R77 use v0.8 features (namespaced/selective imports, nested destructuring, inclusive range
fidelity, range patterns in `match`, the text/net/misc builtins, and the extended C backend). Each
was run as its own file on the v0.8.0 reference binary and the quoted output is the real stdout;
R68, R69 and R76 need the extra files shown on disk.

### R01 - Swap two variables
```nova
let r01_a = 1;
let r01_b = 2;
let r01_t = r01_a;
r01_a = r01_b;
r01_b = r01_t;
print(r01_a, r01_b);
```
Note: prints `2 1` - temp-variable swap; ints/floats/strings copy by value (`let` alone is enough for those).

### R02 - Reverse an array in place
```nova
fn reverse_in_place(a) {
    let i = 0;
    let j = len(a) - 1;
    while i < j {
        let t = a[i];
        a[i] = a[j];
        a[j] = t;
        i += 1;
        j -= 1;
    }
}
let r02 = [1, 2, 3, 4, 5];
reverse_in_place(r02);
print(r02);
```
Note: prints `[5, 4, 3, 2, 1]` - two-pointer swap; mutates the caller's array (arrays are references).

### R03 - Bubble sort ascending
```nova
fn bubble_sort(a) {
    let n = len(a);
    let i = 0;
    while i < n {
        let j = 0;
        let swapped = false;
        while j < n - 1 - i {
            if a[j] > a[j + 1] {
                let t = a[j];
                a[j] = a[j + 1];
                a[j + 1] = t;
                swapped = true;
            }
            j += 1;
        }
        if !swapped { break; }
        i += 1;
    }
}
let r03 = [5, 1, 4, 2, 8];
bubble_sort(r03);
print(r03);
```
Note: prints `[1, 2, 4, 5, 8]` - early exit on a clean pass; works for numbers or all-strings arrays.

### R04 - Linear search
```nova
fn linear_search(a, x) {
    let i = 0;
    while i < len(a) {
        if a[i] == x { return i; }
        i += 1;
    }
    return -1;
}
print(linear_search([10, 20, 30], 20), linear_search([10, 20, 30], 99));
```
Note: prints `1 -1` - returns the first index or `-1`; `==` is deep for arrays.

### R05 - Binary search (sorted array)
```nova
fn binary_search(a, x) {
    let lo = 0;
    let hi = len(a) - 1;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        if a[mid] == x { return mid; }
        if a[mid] < x { lo = mid + 1; } else { hi = mid - 1; }
    }
    return -1;
}
let r05 = [1, 3, 5, 7, 9, 11];
print(binary_search(r05, 7), binary_search(r05, 4));
```
Note: prints `3 -1` - `mid = lo + (hi - lo) / 2` avoids overflow; requires ascending order.

### R06 - Map via loop
```nova
fn map_square(a) {
    let out = [];
    for v in a { push(out, v * v); }
    return out;
}
print(map_square([1, 2, 3, 4]));
```
Note: prints `[1, 4, 9, 16]` - build a fresh output array; use `push` on it.

### R07 - Filter via loop
```nova
fn filter_even(a) {
    let out = [];
    for v in a {
        if v % 2 == 0 { push(out, v); }
    }
    return out;
}
print(filter_even([1, 2, 3, 4, 5, 6]));
```
Note: prints `[2, 4, 6]` - `%` works on ints and floats; predicates become `if` guards.

### R08 - Reduce via loop (sum / product)
```nova
fn reduce_sum(a) {
    let acc = 0;
    for v in a { acc += v; }
    return acc;
}
fn reduce_product(a) {
    let acc = 1;
    for v in a { acc *= v; }
    return acc;
}
print(reduce_sum([1, 2, 3, 4]), reduce_product([1, 2, 3, 4]));
```
Note: prints `10 24` - initial accumulator values are identity elements (0 for sum, 1 for product).

### R09 - String repeat
```nova
fn repeat_str(s, n) {
    let out = "";
    let i = 0;
    while i < n {
        out = out + s;
        i += 1;
    }
    return out;
}
print(repeat_str("ab", 3));
print(len(repeat_str("x", 0)));
```
Note: prints `ababab` then `0` - v0.1 has no `s * n`, so loop with `+`.

### R10 - starts_with / ends_with / contains
```nova
fn starts_with(s, pre) {
    if len(pre) > len(s) { return false; }
    let i = 0;
    while i < len(pre) {
        if s[i] != pre[i] { return false; }
        i += 1;
    }
    return true;
}
fn ends_with(s, suf) {
    if len(suf) > len(s) { return false; }
    let off = len(s) - len(suf);
    let i = 0;
    while i < len(suf) {
        if s[off + i] != suf[i] { return false; }
        i += 1;
    }
    return true;
}
fn substr_eq(s, start, sub) {
    let i = 0;
    while i < len(sub) {
        if s[start + i] != sub[i] { return false; }
        i += 1;
    }
    return true;
}
fn str_contains(s, sub) {
    if len(sub) == 0 { return true; }
    if len(sub) > len(s) { return false; }
    let i = 0;
    while i + len(sub) <= len(s) {
        if substr_eq(s, i, sub) { return true; }
        i += 1;
    }
    return false;
}
print(starts_with("hello", "he"), starts_with("hello", "lo"), ends_with("hello", "lo"), ends_with("hello", "he"), str_contains("hello", "ell"), str_contains("hello", "xyz"));
```
Note: prints `true false true false true false` - pure index loops; guard `len(sub) > len(s)` before comparing.

### R11 - Join array into a string with a separator
```nova
fn join_str(a, sep) {
    let out = "";
    let i = 0;
    while i < len(a) {
        if i > 0 { out = out + sep; }
        out = out + str(a[i]);
        i += 1;
    }
    return out;
}
print(join_str(["a", "b", "c"], ", "));
print(join_str([1, 2, 3], "-"));
```
Note: prints `a, b, c` then `1-2-3` - `str()` makes it work for any element type.

### R12 - Split a string on a single-character separator
```nova
fn split_char(s, sep) {
    let out = [];
    let cur = "";
    for ch in s {
        if ch == sep {
            push(out, cur);
            cur = "";
        } else {
            cur = cur + ch;
        }
    }
    push(out, cur);
    return out;
}
print(split_char("a,b,,c", ","));
```
Note: prints `[a, b, , c]` - the final `push` keeps the tail after the last separator (including empties).

### R13 - Max and min of an array
```nova
fn max_of(a) {
    if len(a) == 0 { return nil; }
    let m = a[0];
    for v in a {
        if v > m { m = v; }
    }
    return m;
}
fn min_of(a) {
    if len(a) == 0 { return nil; }
    let m = a[0];
    for v in a {
        if v < m { m = v; }
    }
    return m;
}
print(max_of([3, 9, 2, 7]), min_of([3, 9, 2, 7]), max_of([]));
```
Note: prints `9 2 nil` - seed with `a[0]` (not 0); empty arrays return `nil`.

### R14 - Sum of an array
```nova
fn sum_of(a) {
    let total = 0;
    for v in a { total += v; }
    return total;
}
print(sum_of([1, 2, 3, 4, 5]), sum_of([]));
```
Note: prints `15 0` - empty array sums to 0.

### R15 - Clamp
```nova
fn clamp(x, lo, hi) {
    if x < lo { return lo; }
    if x > hi { return hi; }
    return x;
}
print(clamp(5, 0, 10), clamp(-3, 0, 10), clamp(42, 0, 10));
```
Note: prints `5 0 10` - two early returns, assumes `lo <= hi`.

### R16 - GCD (Euclid)
```nova
fn gcd(a, b) {
    let x = a;
    let y = b;
    if x < 0 { x = -x; }
    if y < 0 { y = -y; }
    while y != 0 {
        let t = x % y;
        x = y;
        y = t;
    }
    return x;
}
print(gcd(48, 18), gcd(17, 5), gcd(-12, 8));
```
Note: prints `6 1 4` - works on negatives because params are copied into local `x`/`y` first.

### R17 - LCM (uses `gcd` from R16)
```nova
fn lcm(a, b) {
    if a == 0 || b == 0 { return 0; }
    let g = gcd(a, b);
    let p = a / g * b;
    if p < 0 { return -p; }
    return p;
}
print(lcm(4, 6), lcm(0, 5), lcm(21, 6));
```
Note: prints `12 0 42` - divide before multiplying to keep intermediates small; zero maps to 0.

### R18 - Primality test
```nova
fn is_prime(n) {
    if n < 2 { return false; }
    if n % 2 == 0 { return n == 2; }
    let d = 3;
    while d * d <= n {
        if n % d == 0 { return false; }
        d += 2;
    }
    return true;
}
print(is_prime(1), is_prime(2), is_prime(17), is_prime(21), is_prime(97));
```
Note: prints `false true true false true` - trial division by odd `d` up to `sqrt(n)`.

### R19 - Fibonacci (iterative)
```nova
fn fib_iter(n) {
    if n < 0 { return 0; }
    let a = 0;
    let b = 1;
    let i = 0;
    while i < n {
        let t = a + b;
        a = b;
        b = t;
        i += 1;
    }
    return a;
}
print(fib_iter(0), fib_iter(1), fib_iter(10), fib_iter(50));
```
Note: prints `0 1 55 12586269025` - O(n) time, O(1) space; plain ints wrap on overflow only past fib(92).

### R20 - Fibonacci with memo array
```nova
fn fib_memo(n, memo) {
    if n < 2 { return n; }
    if memo[n] != -1 { return memo[n]; }
    let v = fib_memo(n - 1, memo) + fib_memo(n - 2, memo);
    memo[n] = v;
    return v;
}
fn fib_fast(n) {
    let memo = [];
    let i = 0;
    while i <= n {
        push(memo, -1);
        i += 1;
    }
    return fib_memo(n, memo);
}
print(fib_fast(10), fib_fast(80));
```
Note: prints `55 23416728348467685` - `-1` sentinel, array passed by reference so writes persist.

### R21 - Character digit to int, int to digit character
```nova
fn char_to_digit(ch) {
    if ch < "0" || ch > "9" { return -1; }
    return int(ch);
}
fn digit_to_char(d) {
    if d < 0 || d > 9 { return "?"; }
    return str(d);
}
print(char_to_digit("7"), char_to_digit("x"), digit_to_char(3), digit_to_char(42));
```
Note: prints `7 -1 3 ?` - string ordering validates the digit, `int("7")` parses, `str(3)` renders.

### R22 - 2D arrays and grid init
```nova
fn make_grid(rows, cols, val) {
    let g = [];
    let r = 0;
    while r < rows {
        let row = [];
        let c = 0;
        while c < cols {
            push(row, val);
            c += 1;
        }
        push(g, row);
        r += 1;
    }
    return g;
}
let r22_grid = make_grid(2, 3, 0);
r22_grid[1][2] = 7;
print(r22_grid);
print(r22_grid[1][2], r22_grid[0][0], len(r22_grid), len(r22_grid[0]));
```
Note: prints `[[0, 0, 0], [0, 0, 7]]` then `7 0 2 3` - each row must be a fresh `[]` inside the loop.

### R23 - Sum a 2D grid
```nova
fn grid_sum(g) {
    let total = 0;
    for row in g {
        for v in row { total += v; }
    }
    return total;
}
let r23_grid = [[1, 2, 3], [4, 5, 6]];
print(grid_sum(r23_grid));
```
Note: prints `21` - nested `for` over rows then cells.

### R24 - Count occurrences
```nova
fn count_value(a, v) {
    let n = 0;
    for x in a {
        if x == v { n += 1; }
    }
    return n;
}
fn count_char(s, ch) {
    let n = 0;
    for c in s {
        if c == ch { n += 1; }
    }
    return n;
}
print(count_value([1, 2, 2, 3, 2], 2), count_char("banana", "a"));
```
Note: prints `3 3` - one helper for arrays, one for strings (`for c in s` yields 1-char strings).

### R25 - Dedupe with parallel arrays (uses `count_value` from R24)
```nova
fn dedupe(a) {
    let seen = [];
    let out = [];
    for v in a {
        if count_value(seen, v) == 0 {
            push(seen, v);
            push(out, v);
        }
    }
    return out;
}
print(dedupe([3, 1, 3, 2, 1, 4]));
```
Note: prints `[3, 1, 2, 4]` - keeps first-seen order via the `seen` membership array.

### R26 - Stack via push / pop builtins
```nova
let r26_stack = [];
push(r26_stack, 1);
push(r26_stack, 2);
push(r26_stack, 3);
print(pop(r26_stack), pop(r26_stack), r26_stack, len(r26_stack));
```
Note: prints `3 2 [1] 1` - `pop` returns the last element; args evaluate left to right, so `r26_stack` shows after both pops.

### R27 - Queue via array + head index
```nova
let r27_q = [];
let r27_head = 0;
push(r27_q, 10);
push(r27_q, 20);
push(r27_q, 30);
while r27_head < len(r27_q) {
    print("dequeue", r27_q[r27_head]);
    r27_head += 1;
}
print("remaining:", len(r27_q) - r27_head);
```
Note: prints `dequeue 10`, `dequeue 20`, `dequeue 30`, `remaining: 0` - O(1) dequeue; `head` is just an int cursor.

### R28 - Accumulate a string (reverse string, build CSV row)
```nova
fn reverse_str(s) {
    let out = "";
    let i = len(s) - 1;
    while i >= 0 {
        out = out + s[i];
        i -= 1;
    }
    return out;
}
print(reverse_str("nova"));
let r28 = "";
for v in [1, 2, 3] {
    if len(r28) > 0 { r28 = r28 + ","; }
    r28 = r28 + str(v);
}
print(r28);
```
Note: prints `avon` then `1,2,3` - seed with `""`, prepend the separator only after the first item.

### R29 - Early exit with break / return
```nova
fn first_negative(a) {
    let i = 0;
    while i < len(a) {
        if a[i] < 0 { return i; }
        i += 1;
    }
    return -1;
}
let r29 = [4, 8, -2, 5];
let r29_found = -1;
let r29_idx = 0;
while r29_idx < len(r29) {
    if r29[r29_idx] < 0 {
        r29_found = r29_idx;
        break;
    }
    r29_idx += 1;
}
print(first_negative(r29), r29_found);
```
Note: prints `2 2` - `return` exits the function, `break` exits the loop and keeps the locals.

### R30 - Nested loop exit with a flag (no labels in v0.1)
```nova
fn find_pair(a, target) {
    let i = 0;
    let done = false;
    let pi = -1;
    let pj = -1;
    while i < len(a) && !done {
        let j = i + 1;
        while j < len(a) {
            if a[i] + a[j] == target {
                pi = i;
                pj = j;
                done = true;
                break;
            }
            j += 1;
        }
        i += 1;
    }
    if !done { return nil; }
    return [pi, pj];
}
print(find_pair([2, 7, 11, 15], 9), find_pair([1, 2], 100));
```
Note: prints `[0, 1] nil` - inner `break` + boolean flag checked in the outer condition; record data before breaking.

### R31 - Recursion: accumulator style vs return style
```nova
fn sum_to_acc(n, acc) {
    if n == 0 { return acc; }
    return sum_to_acc(n - 1, acc + n);
}
fn sum_to_ret(n) {
    if n == 0 { return 0; }
    return n + sum_to_ret(n - 1);
}
print(sum_to_acc(100, 0), sum_to_ret(100));
```
Note: prints `5050 5050` - accumulator threads the partial result as a parameter; return style combines on the way back.

### R32 - Assert-based test block
```nova
fn add_one(x) { return x + 1; }
assert(add_one(1) == 2, "add_one(1)");
assert(add_one(-1) == 0, "add_one(-1)");
assert(len("nova") == 4, "len");
print("all checks passed");
```
Note: prints `all checks passed` - `assert` stays silent on success and aborts with `assertion failed: <msg>` on failure.

### R33 - Palindrome check
```nova
fn is_palindrome(s) {
    let i = 0;
    let j = len(s) - 1;
    while i < j {
        if s[i] != s[j] { return false; }
        i += 1;
        j -= 1;
    }
    return true;
}
print(is_palindrome("racecar"), is_palindrome("nova"), is_palindrome(""));
```
Note: prints `true false true` - empty string is a palindrome.

### R34 - Digits of an integer (uses `reverse_in_place` from R02)
```nova
fn digits(n) {
    if n == 0 { return [0]; }
    let x = n;
    if x < 0 { x = -x; }
    let out = [];
    while x > 0 {
        push(out, x % 10);
        x = x / 10;
    }
    reverse_in_place(out);
    return out;
}
print(digits(2025), digits(0));
```
Note: prints `[2, 0, 2, 5] [0]` - `% 10` peels digits in reverse; int `/` truncates; zero is a special case.

---

## v0.5 recipes

### R35 - Literal dispatch with match

Problem: replace an if/elif ladder that compares one value against literals.
```nova
fn http_status(code) {
    return match code {
        200 | 201 | 204 => "ok",
        301 | 302 => "redirect",
        400 => "bad request",
        401 | 403 => "denied",
        404 => "not found",
        500 | 502 | 503 => "server error",
        _ if code >= 100 && code < 600 => "other",
        _ => "invalid"
    };
}
for code in [200, 302, 404, 418, 503, 999] {
    print(code, http_status(code));
}
```
Note: prints `200 ok`, `302 redirect`, `404 not found`, `418 other`, `503 server error`, `999 invalid` - arms are tried top to bottom, `|` shares one body, the guard catches the remaining valid codes and `_` is the fallback.

### R36 - Numeric buckets with guards

Problem: classify a number by interval. Patterns compare with `==`, so intervals need guards.
```nova
fn bucket(n) {
    return match n {
        _ if n < 0 => "negative",
        _ if n < 10 => "small",
        _ if n < 100 => "medium",
        _ => "large"
    };
}
for n in [-5, 0, 9, 10, 99, 100, 1000] { print(n, bucket(n)); }
```
Note: prints `-5 negative`, `0 small`, `9 small`, `10 medium`, `99 medium`, `100 large`, `1000 large` - `1..5` as a pattern never matches an int (a range is compared by `==`), so use `_ if` guards for ranges.

### R37 - Dispatch on type()

Problem: one function that formats any value.
```nova
fn describe(v) {
    return match type(v) {
        "int" | "float" => "number " + str(v),
        "string" => "string of len " + str(len(v)),
        "array" => "array of " + str(len(v)),
        "map" => "map with " + str(len(keys(v))) + " keys",
        "nil" => "nothing",
        _ => "other: " + type(v)
    };
}
for v in [42, 3.5, "hi", [1, 2], {"a": 1}, nil, true] { print(describe(v)); }
```
Note: prints `number 42`, `number 3.5`, `string of len 2`, `array of 2`, `map with 1 keys`, `nothing`, `other: bool` - `type()` returns a string, so this is literal dispatch again.

### R38 - match as an expression returning a map

Problem: compute a small record in one expression.
```nova
fn classify(n) {
    return match n {
        0 => {"kind": "zero", "sign": 0},
        _ if n > 0 => {"kind": "pos", "sign": match n % 2 { 0 => "even", _ => "odd" }},
        _ => {"kind": "neg", "sign": "odd"}
    };
}
let r = classify(-3);
print(r);
print(r["kind"], r["sign"]);
```
Note: prints `{"kind": neg, "sign": odd}` then `neg odd` - arms can be any expression (here a map literal), and a nested match is just another expression.

### R39 - Parse a token with match + try/catch

Problem: `"true"`/`"false"`/`"null"` are literals, everything else is numeric if it parses.
```nova
fn try_num(s) {
    try { return int(s); } catch e { }
    try { return float(s); } catch e { }
    return nil;
}
fn parse_scalar(tok) {
    let num = try_num(tok);
    return match tok {
        "true" => true,
        "false" => false,
        "null" => nil,
        _ => match num { nil => tok, _ => num }
    };
}
for t in ["true", "false", "null", "42", "3.5", "hello"] {
    let v = parse_scalar(t);
    print(t, "->", v, "(" + type(v) + ")");
}
```
Note: prints `true -> true (bool)`, `false -> false (bool)`, `null -> nil (nil)`, `42 -> 42 (int)`, `3.5 -> 3.5 (float)`, `hello -> hello (string)` - `int()`/`float()` failures are catchable runtime errors; the empty catch body falls through to the next attempt.

### R40 - Parse key=value pairs with try/catch

Problem: turn `"port=8080, host=localhost"` into a map with real types.
```nova
fn try_num(s) {
    try { return int(s); } catch e { }
    try { return float(s); } catch e { }
    return s;
}
fn parse_kv(line) {
    let out = {};
    for pair in split(line, ",") {
        let kv = split_once(pair, "=");
        if kv == nil { throw f"bad pair: '{pair}'"; }
        out[trim(kv[0])] = try_num(trim(kv[1]));
    }
    return out;
}
print(parse_kv("port=8080, host=localhost, ratio=0.75"));
try {
    parse_kv("port=8080,broken");
} catch e {
    print("error:", e);
}
```
Note: prints `{"port": 8080, "host": localhost, "ratio": 0.75}` then `error: bad pair: 'broken'` - `split_once` returns `nil` when the separator is absent, and `throw` carries an f-string.

### R41 - Multi-file program with import

Problem: split helpers across files. Three files on disk:

`lib/mathx.nova`
```nova
fn square(n) { return n * n; }
fn cube(n) { return n * square(n); }
let mathx_version = "1.0";
```

`lib/stats.nova`
```nova
import "mathx.nova";
fn variance(xs) {
    let mean = reduce(xs, 0.0, fn(acc, x) { acc + x }) / len(xs);
    return reduce(xs, 0.0, fn(acc, x) { acc + (x - mean) * (x - mean) }) / len(xs);
}
```

`main.nova`
```nova
import "lib/stats.nova";
import "lib/mathx.nova";
print("square(7) =", square(7));
print("cube(3) =", cube(3));
print("variance =", variance([2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]));
print("version", mathx_version);
```

Running `nova run main.nova`:
```
square(7) = 49
cube(3) = 27
variance = 4
version 1.0
```
Note: paths resolve relative to the importing file (same output from any CWD); each canonical file is inlined once (`mathx.nova` arrives via both `stats.nova` and `main.nova`, the second import is skipped); `fn` names are hoisted so import order does not matter for functions.

### R42 - When NOT to import

`import` is textual inlining, not a module system. Four limits, each verified:

1. **Not inside a function or block** - imports are expanded before compilation:
```nova
fn f() {
    import "bad.nova";
}
f();
```
Output: `error: line 2: import must be expanded before compilation` (the REPL gives the same error, `line 1`).

2. **No namespaces** - two files declaring the same function collide:
```nova
// a.nova: fn twice() { return 2; }
// b.nova: fn twice() { return 22; }
import "a.nova";
import "b.nova";
print(twice());
```
Output: `error: line 1: duplicate function 'twice'`. Rename one.

3. **No include guard for the entry file** - a module that imports the entry inlines it again:
```nova
// self.nova
import "self.nova";
print("hello");
```
Output: `hello` twice. Do not import the file you are running.

4. **Later inlined `let` overwrites earlier globals** - inline order is execution order:
```nova
let mode = "dev";
print("before", mode);
import "cfg.nova";     // cfg.nova: let mode = "prod";
print("after", mode);
```
Output: `before dev` then `after prod`.

### R43 - Closure factory

Problem: build specialized functions from parameters.
```nova
fn make_adder(k) {
    return fn(x) { x + k };
}
let add10 = make_adder(10);
let add100 = make_adder(100);
print(add10(5), add100(5), add10(1));

fn make_counter() {
    let cell = [0];              // array = reference, so state is shared
    return fn() { cell[0] += 1; return cell[0]; };
}
let c = make_counter();
print(c(), c(), c());
```
Note: prints `15 105 11` then `1 2 3` - each closure captures its own copy of `k`; the counter uses a one-element array because captured ints are copies (see R44).

### R44 - Closure state that survives calls

Problem: a counter closure over a plain int resets every call, because locals are captured by value at creation.
```nova
fn make_counter_bad() {
    let n = 0;                  // int = copied into every call
    return fn() { n += 1; return n; };
}
let bad = make_counter_bad();
print(bad(), bad(), bad());

fn make_counter() {
    let cell = [0];             // array = shared reference
    return fn() { cell[0] += 1; return cell[0]; };
}
let good = make_counter();
print(good(), good(), good());

fn make_fact() {
    let cell = [nil];           // a cell lets a closure call itself
    cell[0] = fn(n) {
        if n < 2 { return 1; }
        return n * cell[0](n - 1);
    };
    return cell[0];
}
print(make_fact()(5));
```
Note: prints `1 1 1` (bad), `1 2 3` (good), `120` (fact) - the captured int is re-copied into each call frame, while an array is one shared reference. A closure cannot call itself through its own `let` name; the cell indirection works.

### R45 - HOF pipeline (filter -> map -> reduce)

Problem: sum the squares of the even numbers without writing loops.
```nova
let nums = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
let squares_of_evens = map(filter(nums, fn(x) { x % 2 == 0 }), fn(x) { x * x });
print(squares_of_evens);
let total = reduce(nums, 0, fn(acc, x) { acc + x });
let product = reduce([1, 2, 3, 4], fn(acc, x) { acc * x });
print(total, product);
for_each(["ada", "bo"], fn(name) { print("hello " + name); });
```
Note: prints `[4, 16, 36, 64, 100]`, `55 24`, `hello ada`, `hello bo` - `filter`/`map` return new arrays, `reduce` folds, `for_each` is for side effects only (returns nil).

### R46 - reduce forms and for_each

Problem: know what `reduce` does with and without an initial accumulator.
```nova
let xs = [1, 2, 3, 4];
print(reduce(xs, 0, fn(acc, x) { acc + x }));   // with init
print(reduce(xs, fn(acc, x) { acc + x }));       // acc = first element
print(reduce([], fn(acc, x) { acc + x }));       // empty + no init = nil
print(reduce([], 10, fn(acc, x) { acc + x }));   // empty + init = init
for_each(["ada", "bo"], fn(name) { print("hello " + name); });
```
Note: prints `10`, `10`, `nil`, `10`, `hello ada`, `hello bo` - `reduce(iter, fn)` skips the first element into the accumulator; `reduce(iter, init, fn)` starts from `init`. The callback is always the 2nd argument (or 3rd with an init) - passing init in the callback slot gives `int is not callable`.

### R47 - Result maps instead of exceptions

Problem: let the caller decide what to do with a failure.
```nova
fn safe_div(a, b) {
    if b == 0 {
        return {"ok": false, "error": "division by zero"};
    }
    return {"ok": true, "value": a / b};
}
fn show(r) {
    if r["ok"] {
        print("value =", r["value"]);
    } else {
        print("error =", r["error"]);
    }
}
show(safe_div(10, 2));
show(safe_div(1, 0));
```
Note: prints `value = 5` then `error = division by zero` - no control flow is hidden; the map carries both outcomes.

### R48 - Rethrow with context

Problem: add where/what to an error without losing the original message.
```nova
fn load_user(id) {
    try {
        if id < 0 { throw "bad id"; }
        if id > 100 { int("x"); }        // runtime error, caught below
        return {"id": id};
    } catch e {
        throw f"load_user({id}) failed: {e}";
    }
}
try { load_user(-1); } catch e { print("caught:", e); }
try { load_user(200); } catch e { print("caught:", e); }
print(load_user(7));
```
Note: prints `caught: load_user(-1) failed: bad id`, `caught: load_user(200) failed: cannot convert 'x' to int`, then `{"id": 7}` - catch catches `throw` and runtime errors alike; rethrowing from a catch replaces the message unless you include `e`.

### R49 - Validate input and reject it

Problem: a parse function that either returns a clean value or throws a useful message.
```nova
fn to_int(s) {
    try {
        return int(trim(s));
    } catch e {
        throw f"not an integer: '{s}'";
    }
}
fn parse_age(s) {
    let n = to_int(s);
    if n < 0 || n > 150 { throw f"age out of range: {n}"; }
    return n;
}
for raw in [" 42 ", "7", "abc", "-5", "200"] {
    try {
        print(raw, "->", parse_age(raw));
    } catch e {
        print(raw, "-> rejected:", e);
    }
}
```
Note: prints ` 42  -> 42`, `7 -> 7`, `abc -> rejected: not an integer: 'abc'`, `-5 -> rejected: age out of range: -5`, `200 -> rejected: age out of range: 200` - the per-item try keeps one bad input from killing the loop.

### R50 - JSON round-trip

Problem: parse JSON, edit it as a map, serialize it back.
```nova
let raw = "{\"name\": \"ada\", \"tags\": [\"math\", \"code\"], \"age\": 36}";
let user = json_parse(raw);
print(user["name"], user["age"], len(user["tags"]));
user["age"] += 1;
user["active"] = true;
let out = json_stringify(user);
print(out);
print(json_pretty(user));
print(json_parse(out)["age"]);
```
Note: prints `ada 36 2`, the compact JSON `{"name":"ada","tags":["math","code"],"age":37,"active":true}`, the pretty form below, then `37` - `json_parse` returns maps/arrays/scalars that behave like native Nova values, so you edit the parsed map and serialize it again.
```
{
  "name": "ada",
  "tags": [
    "math",
    "code"
  ],
  "age": 37,
  "active": true
}
```

### R51 - Guard JSON with json_valid

Problem: check before parsing so a bad document becomes a value, not an abort.
```nova
fn maybe_json(s) {
    if !json_valid(s) { return {"ok": false, "error": "invalid json"}; }
    return {"ok": true, "value": json_parse(s)};
}
fn show(r) {
    if r["ok"] { print("parsed:", r["value"]); } else { print("error:", r["error"]); }
}
show(maybe_json("{\"a\": 1}"));
show(maybe_json("{oops"));
print(get({"a": 1}, "b", 99), has({"a": 1}, "a"));
```
Note: prints `parsed: {"a": 1}`, `error: invalid json`, `99 true` - `json_valid` never throws; `json_parse` on bad input does (`json_parse: expected string key in object at byte 1`).

---

# v0.6 additions

### R52 - Structs: constructor, defaults, field sugar

Problem: group named fields into a record without classes.
```nova
struct Point { x, y };
let p = Point(1, 2);          // constructor returns the map {"x": 1, "y": 2}
p.x += 10;                   // .field read/write/compound assign = map indexing
print(p, p.x, p.y);

struct Config { host = "localhost", port = 8080, name };
let c = Config(nil, nil, "svc");   // nil picks the default (fixed arity)
print(c.host, c.port, c.name);
let c2 = Config("example.com", 443, "web");
print(c2.host, c2.port);

struct Span { start = 0, end = start + 1 };   // defaults can use earlier fields
print(Span(nil, nil), Span(5, nil));
```
Note: prints `{"x": 11, "y": 2} 11 2`, `localhost 8080 svc`, `example.com 443`, `{"start": 0, "end": 1} {"start": 5, "end": 6}` - a struct declaration is a hoisted constructor fn; the result is an ordinary map, so `.x` is exactly `["x"]` and defaults apply only when the argument is `nil`.

### R53 - Formatting with the 12 format builtins

Problem: pad, abbreviate, pluralize and re-case text without hand-rolling it.
```nova
print(format("{} + {} = {}", 1, 2, 3));   // {} in order; {{ }} are literal braces
print(format("{{x}} = {}", 42));
print(pad_center("hi", 6, "-"));
print(commafy(1234567), commafy(3.14159));
print(bytes(999), bytes(1536), bytes(1048576));
print(plural(1, "item"), plural(2, "item"), plural(21, "berry"), plural(3, "box"));
print(title_case("hello wORLD"));
print(snake_case("HTTPServer"), camel_case("hello world"), kebab_case("Hello World"));
print(wrap("the quick brown fox jumps", 10));
print(indent("a\nb", 2));
print(center_block("a\nbb", 6));
```
Note: the real stdout is
```
1 + 2 = 3
{x} = 42
--hi--
1,234,567 3.14159
999 B 1.5 KB 1.0 MB
1 item 2 items 21 berries 3 boxes
Hello World
http_server helloWorld hello-world
the quick
brown fox
jumps
  a
  b
  a
  bb
```
- `format` requires the placeholder count to equal the value count (`format: 2 placeholder(s) but 1 value(s)` otherwise).
- `bytes` uses 1024-based units up to EB; `plural` treats 1 and -1 as singular and applies -ies/-es rules.
- `wrap` never breaks a word longer than the width; `indent` and `center_block` leave empty lines alone.

### R54 - Closures as stateful objects

Problem: keep private mutable state without classes - a closure over an array cell.
```nova
fn make_counter() {
    let cell = [0];          // captured by value, but the array contents are shared
    return fn() {
        cell[0] += 1;
        return cell[0];
    };
}
let c1 = make_counter();
let c2 = make_counter();
print(c1(), c1(), c1(), c2());   // independent state per closure

fn make_account(balance) {
    let cell = [balance];
    return {
        "deposit":  fn(n) { cell[0] += n; return cell[0]; },
        "withdraw": fn(n) {
            if n > cell[0] { throw "insufficient funds"; }
            cell[0] -= n;
            return cell[0];
        },
        "balance":  fn() { return cell[0]; },
    };
}
let acct = make_account(100);
acct.deposit(50);
print(acct.balance());
try { acct.withdraw(1000); } catch e { print("caught:", e); }
print(acct.balance());
```
Note: prints `1 2 3 1`, `150`, `caught: insufficient funds`, `150` - each closure captures its own cell; a plain captured int would reset to a fresh copy on every call, so mutable state lives in an array or map. The returned map of closures is the v0.6 stand-in for an object.

### R55 - Match-based dispatch

Problem: route on a value's type or a command name without if/elif chains.
```nova
fn arity(v) {
    return match type(v) {
        "int"    => "number",
        "float"  => "number",
        "string" => "text",
        "array"  => "list",
        "map"    => "record",
        _        => "other",
    };
}
print(arity(1), arity(1.5), arity("x"), arity([1]), arity({"a": 1}), arity(nil));

fn fail(msg) { throw msg; }

fn apply(op, a, b) {
    return match op {
        "add" => a + b,
        "sub" => a - b,
        "mul" => a * b,
        "div" if b != 0 => a / b,
        "div" => fail("division by zero"),
        _     => fail("unknown op: " + op),
    };
}
print(apply("add", 6, 7), apply("div", 9, 3));
try { apply("div", 1, 0); } catch e { print("caught:", e); }
try { apply("pow", 2, 3); } catch e { print("caught:", e); }

fn token_kind(tok) {
    return match tok {
        "(" | ")" | "{" | "}" => "punct",
        "+" | "-" | "*" | "/" => "op",
        "" => "empty",
        _ if contains("0123456789", substr(tok, 0, 1)) => "number",
        _ => "word",
    };
}
print(token_kind("("), token_kind("*"), token_kind("42abc"), token_kind("hello"));
```
Note: prints `number number text list record other`, `13 3`, `caught: division by zero`, `caught: unknown op: pow`, `punct op number word` - arms are expressions with or-patterns and guards; `throw` is not an expression, so arm bodies call a helper that throws. Always keep a `_` arm.

### R56 - Import your own modules

Problem: split a program across files with shared structs and functions.
```nova
// r56_shapes.nova - a module is just a file; its top level runs once on import
struct Circle { radius };
struct Rect { w, h };

fn circle_area(c) { return 3.14159 * c.radius * c.radius; }
fn rect_area(r) { return r.w * r.h; }

fn area_of(shape) {
    return match shape.kind {
        "circle" => circle_area(shape),
        "rect"   => rect_area(shape),
        _        => 0,
    };
}
fn describe(s) { return f"{s} with area {round(area_of(s))}"; }
print("[shapes module loaded]");
```
```nova
// app.nova
import "r56_shapes.nova";
import "r56_shapes.nova";   // second import is a no-op

let c = Circle(2);
let r = Rect(3, 4);
c.kind = "circle";
r.kind = "rect";
print(area_of(c), area_of(r));
print(describe(c), describe(r));
```
Note: `nova run app.nova` (with `r56_shapes.nova` beside it) prints `[shapes module loaded]`, `12.56636 12`, `{"radius": 2, "kind": circle} with area 13 {"w": 3, "h": 4, "kind": rect} with area 12` - paths resolve relative to the importing file and a file is inlined once, so the module's `print` runs once. There are no namespaces: prefix module-level names to avoid collisions. A cycle does not error - the cyclic file's body is inlined and runs again.

### R57 - try/catch error pipelines

Problem: turn failures into values, add context, and clean up before an error escapes.
```nova
fn parse_age(s) {
    let n = int(s);                  // throws cannot convert 'x' to int
    if n < 0 || n > 150 { throw "age out of range: " + str(n); }
    return n;
}
fn safe_parse_age(s) {
    try {
        return {"ok": true, "value": parse_age(s)};
    } catch e {
        return {"ok": false, "error": e};
    }
}
for s in ["42", "abc", "-3", "200"] {
    let r = safe_parse_age(s);
    if r.ok { print(s, "->", r.value); } else { print(s, "-> error:", r.error); }
}

fn try_or(default, f) {
    try { return f(); } catch e { return default; }
}
print(try_or(0, fn() { return int("7"); }), try_or(0, fn() { return int("nope"); }));

fn load(key) {
    try {
        if key == "missing" { throw "key not found: " + key; }
        return "value-" + key;
    } catch e {
        throw "load failed: " + e;    // rethrow with context
    }
}
try { load("missing"); } catch e { print("outer:", e); }

let state = [];
fn risky() {
    push(state, "enter");
    try {
        push(state, "work");
        throw "boom";
    } catch e {
        push(state, "cleanup");      // cleanup runs before the error escapes
        throw "wrapped: " + e;
    }
}
try { risky(); } catch e { print(e); }
print(state);
```
Note: prints `42 -> 42`, `abc -> error: cannot convert 'abc' to int`, `-3 -> error: age out of range: -3`, `200 -> error: age out of range: 200`, `7 0`, `outer: load failed: key not found: missing`, `wrapped: boom`, `[enter, work, cleanup]` - `try`/`catch` is a statement, so the result is assigned inside the blocks; `catch e` binds the message string for its block only.

### R58 - Map-centric data modeling (get / has / del)

Problem: use a map as the primary data structure - counters, indexes, nested records.
```nova
let inventory = {};
inventory["apples"] = 3;                 // insert
inventory["pears"] = 7;
inventory["apples"] += 2;                // update via index

print(has(inventory, "apples"), has(inventory, "kiwis"));
print(get(inventory, "apples"), get(inventory, "kiwis", 0));   // default when missing
del(inventory, "pears");
print(inventory, len(inventory));

fn bump(m, k, by) {
    m[k] = get(m, k, 0) + by;            // safe read-modify-write
    return m[k];
}
print(bump(inventory, "apples", 10), bump(inventory, "kiwis", 1));
print(inventory);

let text = "to be or not to be that is the question";
let freq = {};
for w in split(text, " ") {
    freq[w] = get(freq, w, 0) + 1;       // grouped aggregation
}
print(freq);
print(keys(freq), values(freq));

let users = {};
users["ada"] = {"age": 36, "city": "london"};
users["bob"] = {"age": 41, "city": "paris"};
users["ada"]["age"] += 1;
print(users["ada"], users["bob"]["city"]);
for name in users {
    print(f"{name}: {users[name]["age"]}");   // nested braces in interpolation
}
```
Note: prints `true false`, `5 0`, `{"apples": 5} 1`, `15 1`, `{"apples": 15, "kiwis": 1}`, the frequency map `{"to": 2, "be": 2, "or": 1, "not": 1, "that": 1, "is": 1, "the": 1, "question": 1}`, `[to, be, or, not, that, is, the, question] [2, 2, 1, 1, 1, 1, 1, 1]`, `{"age": 37, "city": london} paris`, `ada: 37`, `bob: 41` - indexing a missing key aborts (`key not found: k`), so use `get(m, k, default)` or `has` first. `for k in m` iterates keys in insertion order. Map operations are O(n).

### R59 - JSON round-trips

Problem: move a whole data structure through JSON - to disk, over a wire, or back.
```nova
let doc = {"name": "ada", "age": 36, "tags": ["math", "code"], "active": true, "score": 9.5, "meta": nil};

let s = json_stringify(doc);
print(s);
let back = json_parse(s);
print(back);
print(type(back), type(back["tags"]), back["tags"][0], back["age"] + 1);

print(json_pretty(doc));

for raw in ["{\"ok\": 1}", "[1, 2, 3]", "{bad}"] {
    if json_valid(raw) {
        print("valid:", json_parse(raw));
    } else {
        print("invalid:", raw);
    }
}

write_file("r59.json", json_stringify(doc));
let loaded = json_parse(read_file("r59.json"));
print(loaded["name"], len(loaded["tags"]));
```
Note: prints the compact JSON `{"name":"ada","age":36,"tags":["math","code"],"active":true,"score":9.5,"meta":null}`, then the map display `{"name": ada, "age": 36, "tags": [math, code], "active": true, "score": 9.5, "meta": nil}`, `map array math 37`, the pretty block below, `valid: {"ok": 1}`, `valid: [1, 2, 3]`, `invalid: {bad}`, `ada 2` - `nil` round-trips as JSON `null` and comes back as `nil`; numbers keep int/float kinds; `json_valid` guards untrusted input before `json_parse`.
```
{
  "name": "ada",
  "age": 36,
  "tags": [
    "math",
    "code"
  ],
  "active": true,
  "score": 9.5,
  "meta": null
}
```

---

# v0.7 additions

### R60 - Bit flags with bitwise operators

Problem: pack several boolean options into one int without an array of bools.
```nova
let FLAG_READ = 1 << 0;    // 1
let FLAG_WRITE = 1 << 1;   // 2
let FLAG_EXEC = 1 << 2;    // 4

let perms = FLAG_READ | FLAG_EXEC;
print(perms);                          // 5
print(perms & FLAG_READ, perms & FLAG_WRITE);   // 1 0

perms = perms | FLAG_WRITE;             // set
print(perms, perms ^ FLAG_WRITE);       // 7 5  (xor toggles)
print(perms & ~FLAG_EXEC);              // 3  (and-not clears)
print(perms >> 1 & 1);                  // 1  (test bit 1)

fn has_flag(mask, flag) { return (mask & flag) != 0; }   // parens matter: & is below ==
print(has_flag(perms, FLAG_WRITE), has_flag(perms, FLAG_READ));   // true true
```
Note: prints `5`, `1 0`, `7 5`, `3`, `1`, `true true` - bitwise operators are int-only, `~` is bitwise NOT (`~5 == -6`), and there is no `&=` compound assignment, so write `x = x & y`.

### R61 - Labeled loops: break out of nested search

Problem: stop both loops as soon as an inner loop finds something.
```nova
let grid = [
    [".", ".", "#"],
    [".", "#", "."],
    ["#", ".", "."],
];
let hit = nil;
'rows: for r in 0..len(grid) {
    for c in 0..len(grid[r]) {
        if grid[r][c] == "#" {
            hit = [r, c];
            break 'rows;                // leaves BOTH loops
        }
    }
}
print(hit);                             // [0, 2]

let found = [];
'outer: for i in 0..4 {
    for j in 0..4 {
        if i * j == 2 {
            push(found, f"{i}x{j}");
            continue 'outer;            // next i, skipping rest of j loop
        }
    }
}
print(found);                           // [1x2, 2x1]
```
Note: prints `[0, 2]` and `[1x2, 2x1]` - a label is written `'name:` before `while`/`for`/`loop`; `break 'name;`/`continue 'name;` target that loop. An unknown label is a compile error (`no enclosing loop labeled 'rows' for 'break'`).

### R62 - Destructuring: multiple return values and record fields

Problem: pull several values out of an array or map in one `let`.
```nova
fn min_max(a) {
    let [lo, hi] = [a[0], a[0]];         // seed both from the first element
    for v in a {
        if v < lo { lo = v; }
        if v > hi { hi = v; }
    }
    return [lo, hi];                    // caller destructures the pair
}
let [lo, hi] = min_max([3, 1, 4, 1, 5]);
print(lo, hi);                          // 1 5

let point = {"x": 3, "y": -2};
let {x, y} = point;                      // map pattern binds by key
print(x, y);                            // 3 -2

let pair = [1, 2];
let [a, b] = pair;
print(b, a);                            // 2 1
```
Note: prints `1 5`, `3 -2`, `2 1` - a missing array element or map key is a runtime error (`cannot destructure array of length 1 into 2 element(s)`, `key not found: x`), while extra elements/keys are ignored. v0.8 patterns nest too - see R70.

### R63 - `const` for configuration values

Problem: make a value that the compiler refuses to let anyone reassign.
```nova
const MAX_RETRIES = 3;
const BASE_URL = "https://api.example.com";

fn fetch(path) { return BASE_URL + path; }
print(fetch("/users"), MAX_RETRIES);     // https://api.example.com/users 3
```
Note: prints `https://api.example.com/users 3` - `MAX_RETRIES = 4;` or `MAX_RETRIES += 1;` anywhere in the program is a compile error: `line N: cannot assign to constant 'MAX_RETRIES'`. Use `const` for tuning knobs and magic strings.

### R64 - Float remainders and exponent literals

Problem: write scientific-notation numbers and take remainders of floats.
```nova
print(10 % 3, 10.5 % 3);      // 1 1.5   (float remainder when either side is float)
print(2e3 + 1, 1.25e-1);      // 2001 0.125
print(0.1 + 0.2);             // 0.30000000000000004  (float display is round-trip)
print(round(1e3 / 3 * 100) / 100);   // 333.33
```
Note: prints `1 1.5`, `2001 0.125`, `0.30000000000000004`, `333.33` - `1e3` is a FLOAT (`type(1e3) == "float"`), the exponent accepts `e`/`E`, an optional sign and needs digits; `1.0 % 0.0` is `NaN`, int `2 % 0` errors `modulo by zero`.

### R65 - Bit builtins: popcount, rotations, bit access

Problem: inspect and manipulate the 64-bit representation of an int.
```nova
let mask = 0;
mask = bit_set(mask, 0, true);           // set bit 0 -> 1
mask = bit_set(mask, 3, true);           // set bit 3 -> 9
print(mask, bit_get(mask, 3), bit_get(mask, 2));   // 9 true false
print(popcount(mask), bit_length(mask));           // 2 4
print(bit_clear(mask, 0));                          // 8
print(clz(1), ctz(8));                              // 63 3
print(rotl(15, 4), rotr(240, 4));                   // 240 15
print(swap_bytes(1));                              // 72057594037927936
```
Note: prints `9 true false`, `2 4`, `8`, `63 3`, `240 15`, `72057594037927936` - `bit_get` returns a bool; `bit_set(x, n, on)` takes a bool third argument; bit indexes must be 0..63; rotations take the count mod 64 (negative counts rotate the other way).

### R66 - Path builtins: split, rebuild, normalize

Problem: manipulate file paths portably without string surgery.
```nova
let p = "C:/projects/app/src/main.nova";
print(basename(p));               // main.nova
print(dirname(p));                // C:\projects\app\src
print(extension(p));              // nova
print(path_join(dirname(p), "lib.nova"));   // C:\projects\app\src\lib.nova
print(path_normalize("a//b/./c/../d"));     // a\b\d
print(path_absolute("foo") == path_join(cwd(), "foo"));   // true
print(path_join(dirname(p), basename(p)) == path_normalize(p));   // true
```
Note: real stdout as annotated (separator is `\` on Windows, `/` elsewhere) - `path_join` takes exactly 2 arguments, `extension` returns `nil` when there is no extension, and `path_absolute` is `path_normalize(path_join(cwd(), p))` for relative input.

### R67 - Time and system info without extra builtins

Problem: turn a Unix timestamp into calendar fields and inspect the machine.
```nova
let t = 1700000000;
let parts = date_parts(t);
print(parts);
print(time_format(t, "%Y-%m-%d %H:%M:%S"));
print(days_in_month(parts.year, parts.month), is_leap(parts.year));
print(platform(), arch());
print(hostname() != "", username() != "", home_dir() != "", pid() > 0);
print(cpu_count() >= 1, len(env_all()) > 0);
let start = now_ms();
sleep_ms(5);
print(now_ms() >= start);
```
Note: prints `{"year": 2023, "month": 11, "day": 14, "hour": 22, "min": 13, "sec": 20, "weekday": 2, "doy": 318}`, `2023-11-14 22:13:20`, `30 false`, `windows x86_64`, `true true true true`, `true true`, `true` - all time functions are UTC; `time_format` supports `%Y %m %d %H %M %S %j %w %%`; `date_parts` returns a map, so `parts.year` is field sugar. `is_leap` matters for February: `days_in_month(2024, 2)` is 29, `days_in_month(2023, 2)` is 28.

---

# v0.8 additions

### R68 - Namespaced imports: keep a module's names under one map

Problem: import a helper file without dumping its names into your global namespace.
Two files on disk:
```nova
// lib.nova
fn greet(name) { return "hi " + name; }
fn add(a, b) { return a + b; }
let lib_const = 41;
```
```nova
// main.nova
import "lib.nova" as ns;      // ns = map of lib.nova's top-level definitions
print(ns.greet("ada"));       // hi ada   (ns.greet is sugar for ns["greet"])
print(ns.add(20, 22));        // 42
print(ns.lib_const);         // 41
print(type(ns), keys(ns));    // map [greet, add, lib_const]
```
Note: prints `hi ada`, `42`, `41`, `map [greet, add, lib_const]` - nothing leaks unprefixed: a bare `greet("x")` after this import is a runtime error `undefined variable 'greet'`. `ns` is an ordinary map, so indexing (`ns["add"](1, 2)`), `keys`, `get` and `has` all work on it. Plain `import "x.nova";` is unchanged.

### R69 - Selective imports with aliases

Problem: pull just a couple of names out of a module, renaming one to avoid a clash.
```nova
// main.nova   (lib.nova from R68)
import { greet, add as plus } from "lib.nova";
print(greet("bob"));         // hi bob
print(plus(1, 2));           // 3
```
Note: only the listed names are bound - `add(1, 2)` is `undefined variable 'add'` and `lib_const` was not imported. A name the file does not define is a compile-time error: `line 1: 'lib.nova' has no top-level definition 'missing'`. Empty braces (`import {} from "lib.nova";`) are legal; a trailing comma is allowed.

### R70 - Nested destructuring

Problem: pull values out of arrays inside maps inside arrays in one `let`.
```nova
let [a, [b, c]] = [1, [2, 3]];
print(a, b, c);                                       // 1 2 3
let {x, y: {z}} = {"x": 10, "y": {"z": 20}};
print(x, z);                                          // 10 20
let [p, {q: [r, s]}] = [7, {"q": [8, 9]}];
print(p, r, s);                                       // 7 8 9
```
Note: patterns nest to any depth, arrays and maps mixed. A map entry is `key` (binds the same name) or `key: pattern`. Shape mismatches are the same runtime errors as flat patterns, e.g. `cannot destructure int as array` / `cannot destructure int as map`. Only `let` destructures (`const [a] = [1];` is still `expected identifier, found LBracket`).

### R71 - Inclusive ranges: loops, length, display

Problem: use `..=` without being surprised by how it prints.
```nova
for i in 0..=3 { print(i); }     // 0 1 2 3  - inclusive loop
let r = 1..=5;
print(len(r));                  // 5
print(r[4]);                    // 5
print(r);                       // 1..6  - runtime value is a..(b + 1)
```
Note: `..=` is inclusive at runtime by desugaring to `a..(b + 1)`, so a range value prints with the exclusive upper bound (`0..=3` prints `0..4`, `len(0..=3)` is 4). `nova fmt` preserves `..=` exactly as written in source.

### R72 - Range patterns in `match`

Problem: classify numbers into buckets with ranges instead of guard chains.
```nova
fn bucket(n) {
    return match n {
        0..10 => "low",         // 0-9   (end-exclusive)
        10..=99 => "mid",       // 10-99 (end-inclusive)
        100..1000 => "high",    // 100-999
        _ => "huge",
    };
}
print(bucket(9), bucket(10), bucket(99), bucket(500), bucket(1000));
```
Note: prints `low mid mid high huge` - before v0.8 a range pattern compared a range value and never matched. Now it tests membership of the int or float scrutinee (`match 4.999 { 1..5 => ... }` matches, `5.0` does not). Bounds are expressions evaluated in the enclosing scope (`let lo = 10; match 15 { lo..20 => ... }` matches).

### R73 - Text cleanup builtins

Problem: turn messy user text into clean output.
```nova
print(slugify("Hello, World! 42"));                     // hello-world-42
print(truncate_words("the quick brown fox jumps", 3));   // the quick brown...
print(levenshtein("kitten", "sitting"));                 // 3
print(percent(1, 4));                                   // 25%
print(format_float(3.14159, 2));                        // 3.14
print(parse_float("2.5") + 1.0);                        // 3.5
```
Note: prints `hello-world-42`, `the quick brown...`, `3`, `25%`, `3.14`, `3.5` - part of the nine new `text` builtins: `csv_parse csv_format format_float parse_float hex_dump levenshtein slugify truncate_words percent`.

### R74 - CSV roundtrip

Problem: parse CSV text and write CSV back out.
```nova
let rows = csv_parse("name,score\nada,36\nbob,41\n");
print(rows);                     // [[name, score], [ada, 36], [bob, 41]]
print(rows[1][0], rows[1][1]);    // ada 36
print(csv_format([["a", "b"], [1, 2]]));   // a,b  then  1,2
print(csv_parse("a,\"b,c\"\n1,2"));        // [[a, b,c], [1, 2]]
```
Note: `csv_parse` returns an array of rows, each row an array of strings (quoted fields keep their commas); `csv_format` takes rows of any values and emits one line per row with `\n` separators.

### R75 - `uuid4` and `hex_dump`

Problem: generate an id and inspect bytes.
```nova
let id = uuid4();
print(len(id), id[8] == "-");     // 36 true
print(hex_dump("AB"));           // offset, hex bytes, ASCII gutter (see Note)
```
Note: prints `36 true` and one hex-dump line: `00000000  41 42                                            |AB|` - `uuid4()` is a random v4 UUID string (36 chars, dashes at positions 8/13/18/23), `hex_dump` prints the byte offset, each byte as two hex digits and an ASCII gutter per 16-byte row. Both are in the `misc`/`text` catalog groups.

### R76 - Compile a program to a native exe with `nova cc`

Problem: run a Nova program without the VM (match + closure + exception in one file).
```nova
// native.nova
fn make_adder(n) { return fn(x) { x + n; }; }
fn safe_div(a, b) { if b == 0 { throw "div by zero"; } return a / b; }
let add10 = make_adder(10);
print(match add10(5) { 15 => "fifteen", _ => "other" });
try {
    print(safe_div(9, 3));
    print(safe_div(1, 0));
} catch e {
    print("caught:", e);
}
```
```powershell
nova cc native.nova -o native.exe
.\native.exe
```
Note: prints `cc: built native.exe` then `fifteen`, `3`, `caught: div by zero` - v0.8's C backend handles `match`, closures, `try`/`catch`/`throw`, map literals and ranges. Still rejected: destructuring `let` (`cc: destructuring lets are not supported by the C backend yet`) and builtins outside the C prelude set (ids 0-47): `pad_left`, `format`, `json_*`, `re_*` compile but fail at runtime with `undefined variable 'pad_left'`. `..=` in cc behaves as an exclusive range.

### R77 - Network builtins that degrade gracefully in the sandbox

Problem: use the `net` builtins but keep working under `NOVA_SANDBOX=1`.
```nova
try {
    let ips = dns_lookup("localhost");
    print(len(ips) >= 1);        // true
} catch e {
    print("net disabled");      // what NOVA_SANDBOX=1 prints
}
```
Note: the nine `net` builtins (`tcp_connect tcp_send tcp_recv tcp_close tcp_shutdown http_get dns_lookup local_ip set_timeout`) all raise `<name>: net: disabled by NOVA_SANDBOX` when the sandbox env var is set - wrap them in `try`/`catch` to fall back. Without the sandbox this prints `true` on the loopback lookup; `local_ip()` returns this machine's address.
