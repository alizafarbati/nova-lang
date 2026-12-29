//! Stable error-code registry for Nova diagnostics.
//!
//! Nova reports errors as plain strings (`error: line N: ...` from the front
//! end, `error: runtime error in <chunk> at line N: ...` from the VM). Those
//! strings are great for humans and awkward for tooling: an editor, a CI job
//! or an LLM agent should not have to pattern-match prose. This module assigns
//! a stable code to every error family and exposes:
//!
//! - [`code_for`] - classify an arbitrary Nova error message;
//! - [`explain`] - long-form explanation, cause and fix for a code;
//! - [`error_json`] - one-line machine-readable record;
//! - [`codes`] - the whole registry as `(code, title)` pairs.
//!
//! # Code ranges
//!
//! | Range | Stage |
//! |---|---|
//! | `E00xx` | lexer |
//! | `E01xx` | parser |
//! | `E02xx` | compiler / module loader / name resolution |
//! | `E03xx` | runtime (VM and builtins) |
//! | `E04xx` | host services (io, net, regex, json) |
//! | `E05xx` | bytecode loading and internal invariants |
//! | `E06xx` | test runner |
//! | `E07xx` | command line |
//!
//! Codes are append-only: a code never changes meaning and is never reused
//! for a different family. New families get new codes.
//!
//! # Matching rules
//!
//! [`code_for`] lowercases the message (ASCII case folding)
//! and walks an ordered rule table; the first rule whose fragments all occur
//! as substrings wins. Rules run from most specific to most general, so
//! `json_parse: unexpected end of input at byte 0` is a JSON error (`E0403`)
//! rather than the parser's end-of-input code (`E0002`), and
//! `tcp_connect: port out of range: 70000` is a network error (`E0401`)
//! rather than an index error (`E0303`).
//!
//! Unrecognized messages fall back to `E0300` (runtime error). That is the
//! deliberate default: most strings that reach this module come from
//! execution, and an uncaught `throw` carries nothing but the thrown value
//! (`boom`, `42`), which no pattern can classify further.

use std::sync::OnceLock;

/// One row of the registry.
struct Entry {
    /// Stable code: `E` followed by four digits.
    code: &'static str,
    /// Short human title, used by [`codes`].
    title: &'static str,
    /// One-line remediation hint, used by [`error_json`].
    hint: &'static str,
    /// Multi-line explanation with a cause and a fix.
    explain: &'static str,
}

/// The registry. Order is presentation order for [`codes`]; lookup by code is
/// linear over a few dozen entries, which is far cheaper than any index.
static REGISTRY: &[Entry] = &[
    Entry {
        code: "E0001",
        title: "lexical error",
        hint: "Close the string/comment and remove invalid characters.",
        explain: concat!(
            "A lexical error: the source could not be split into tokens.\n",
            "\n",
            "Cause: an unterminated string, block comment or interpolation, an unknown ",
            "escape sequence, an integer literal that does not fit in 64 bits, or a ",
            "character that is not valid Nova syntax.\n",
            "\n",
            "Fix: close the string or comment, use a supported escape (\\n \\t \\r \\\\ \\\" \\0), ",
            "and remove the stray character."
        ),
    },
    Entry {
        code: "E0002",
        title: "unexpected end of input",
        hint: "Add the missing closing token; the input ended too early.",
        explain: concat!(
            "The input ended in the middle of a construct.\n",
            "\n",
            "Cause: an unclosed block, call, array or interpolation, or a statement that ",
            "needs another token after it.\n",
            "\n",
            "Fix: add the missing closing token or finish the statement. The REPL treats ",
            "this code as \"keep typing\" and continues the input buffer instead of failing."
        ),
    },
    Entry {
        code: "E0100",
        title: "parse error",
        hint: "Repair the syntax at the reported line.",
        explain: concat!(
            "A generic syntax error that does not fit a more specific parse code.\n",
            "\n",
            "Cause: an invalid assignment target (`1 = 2;`), a label before something ",
            "that is not a loop, trailing tokens after a REPL expression, or malformed ",
            "interpolation syntax.\n",
            "\n",
            "Fix: read the line number in the message and repair the grammar there."
        ),
    },
    Entry {
        code: "E0101",
        title: "unexpected token",
        hint: "Remove or replace the stray token.",
        explain: concat!(
            "The parser met a token it cannot use at that position.\n",
            "\n",
            "Cause: a stray operator or separator (`;;`, `,`, `*`), a keyword where an ",
            "expression is required, or a block in expression position.\n",
            "\n",
            "Fix: remove the token or replace it with the construct the grammar expects."
        ),
    },
    Entry {
        code: "E0102",
        title: "expected token",
        hint: "Add the expected token at the reported line.",
        explain: concat!(
            "The parser wanted a specific token and found something else.\n",
            "\n",
            "Cause: a missing `;`, `)`, `}`, `]`, `=`, `in` or identifier, usually just ",
            "before the reported line.\n",
            "\n",
            "Fix: add the expected token at the reported line."
        ),
    },
    Entry {
        code: "E0110",
        title: "nesting too deep",
        hint: "Flatten the expression into smaller pieces.",
        explain: concat!(
            "An expression or block is nested past the parser's recursion cap (320 levels).\n",
            "\n",
            "Cause: pathological input - hundreds of nested parentheses, arrays, calls, ",
            "if blocks or interpolations - or generated code with runaway nesting.\n",
            "\n",
            "Fix: flatten the expression into intermediate variables."
        ),
    },
    Entry {
        code: "E0200",
        title: "compile error",
        hint: "Restructure the code as the message suggests.",
        explain: concat!(
            "A compile-time error that does not fit a more specific compile code.\n",
            "\n",
            "Cause: a construct that parses but cannot be compiled, such as a named ",
            "function declared inside a closure.\n",
            "\n",
            "Fix: restructure the code as the message suggests."
        ),
    },
    Entry {
        code: "E0201",
        title: "undefined variable",
        hint: "Declare the variable before use or fix the spelling.",
        explain: concat!(
            "A name was read that is neither a local nor a global.\n",
            "\n",
            "Cause: a typo, a variable used before its `let`, a closure that refers to a ",
            "name not yet defined, or a catch binding used outside its catch block.\n",
            "\n",
            "Fix: declare the variable first (`let x = ...;`) or correct the spelling. ",
            "The message may suggest a close name with `(did you mean ...?)`."
        ),
    },
    Entry {
        code: "E0202",
        title: "cannot assign to constant",
        hint: "Use another name, or declare it with let.",
        explain: concat!(
            "An assignment targets a name declared with `const`.\n",
            "\n",
            "Cause: plain (`C = 1;`) or compound (`C += 1;`) assignment to a const, anywhere ",
            "in the program - const is a property of the name, not of a slot.\n",
            "\n",
            "Fix: use a different name, or declare it with `let` if it must change."
        ),
    },
    Entry {
        code: "E0203",
        title: "break/continue outside loop",
        hint: "Move it inside a loop or remove it.",
        explain: concat!(
            "`break` or `continue` appears outside any loop.\n",
            "\n",
            "Cause: a stray break/continue at top level or in a function that is not ",
            "inside a loop.\n",
            "\n",
            "Fix: wrap it in `while`/`for`/`loop`, or delete it."
        ),
    },
    Entry {
        code: "E0204",
        title: "import must be expanded",
        hint: "Move the import to the top level of the file.",
        explain: concat!(
            "An import statement reached the compiler.\n",
            "\n",
            "Cause: `import` inside a function or block; imports are top-level statements ",
            "only and are expanded before compilation.\n",
            "\n",
            "Fix: move the import to the top level of the file."
        ),
    },
    Entry {
        code: "E0205",
        title: "cyclic import",
        hint: "Break the import cycle via a third module.",
        explain: concat!(
            "A module imports itself, directly or through a chain.\n",
            "\n",
            "Cause: `a.nova` imports `b.nova` which imports `a.nova` (namespaced imports ",
            "detect the cycle and fail).\n",
            "\n",
            "Fix: break the cycle - move shared declarations into a third module."
        ),
    },
    Entry {
        code: "E0206",
        title: "duplicate declaration",
        hint: "Rename one of the duplicate declarations.",
        explain: concat!(
            "Two declarations share a name.\n",
            "\n",
            "Cause: two `fn f` declarations anywhere in the program (functions are hoisted ",
            "globally, even from blocks), or two imported files declaring the same function.\n",
            "\n",
            "Fix: rename one of them."
        ),
    },
    Entry {
        code: "E0207",
        title: "limit exceeded",
        hint: "Pass arrays/maps instead of huge argument lists.",
        explain: concat!(
            "A hard compiler limit was exceeded.\n",
            "\n",
            "Cause: more than 255 parameters, arguments or closure parameters, too many ",
            "captured variables, or a map literal with more than 32767 entries.\n",
            "\n",
            "Fix: pass an array or map instead of long argument lists, and split large literals."
        ),
    },
    Entry {
        code: "E0208",
        title: "return outside function",
        hint: "Move the return into a function or delete it.",
        explain: concat!(
            "`return` appears at top level.\n",
            "\n",
            "Cause: a return statement outside any function body.\n",
            "\n",
            "Fix: move it into a function or delete it."
        ),
    },
    Entry {
        code: "E0209",
        title: "invalid label",
        hint: "Attach the label to a loop or drop it.",
        explain: concat!(
            "A loop label is malformed or does not resolve.\n",
            "\n",
            "Cause: a label not attached to `loop`/`while`/`for`, or `break 'x` / ",
            "`continue 'x` with no enclosing loop labeled `x`.\n",
            "\n",
            "Fix: attach the label to an enclosing loop or drop it."
        ),
    },
    Entry {
        code: "E0300",
        title: "runtime error",
        hint: "Read the runtime error line and message for details.",
        explain: concat!(
            "A runtime error that does not fit a more specific runtime code - also the ",
            "default for unrecognized messages.\n",
            "\n",
            "Cause: anything the VM raises while executing, including an uncaught `throw` ",
            "whose message is just the thrown value.\n",
            "\n",
            "Fix: read the full runtime error line (chunk and line number) and the message text."
        ),
    },
    Entry {
        code: "E0301",
        title: "division by zero",
        hint: "Guard the divisor before dividing.",
        explain: concat!(
            "Integer division or modulo by zero.\n",
            "\n",
            "Cause: `n / 0` or `n % 0`.\n",
            "\n",
            "Fix: guard the divisor: `if d != 0 { q = n / d; }`."
        ),
    },
    Entry {
        code: "E0302",
        title: "assertion failed",
        hint: "Fix the invariant or the input that broke it.",
        explain: concat!(
            "An `assert` condition was falsy.\n",
            "\n",
            "Cause: a broken invariant, or `assert()` called with a false value; the optional ",
            "second argument is appended after `assertion failed: `.\n",
            "\n",
            "Fix: fix the invariant or the input. If the message says `no matching arm in ",
            "match`, see E0310."
        ),
    },
    Entry {
        code: "E0303",
        title: "index out of range",
        hint: "Keep the index within 0..len-1 and do not mutate while iterating.",
        explain: concat!(
            "An index is outside the container or has the wrong type.\n",
            "\n",
            "Cause: `a[i]` with `i >= len(a)` or `i < -len(a)`, a float or string index, or ",
            "an array that shrank while it was being iterated.\n",
            "\n",
            "Fix: keep `0 <= i < len(a)` (negative indexes count from the end) and do not ",
            "mutate an array while iterating it."
        ),
    },
    Entry {
        code: "E0304",
        title: "key not found",
        hint: "Use has() or get() with a default before indexing.",
        explain: concat!(
            "A map has no such key.\n",
            "\n",
            "Cause: `m[\"k\"]` on a missing key, a numeric index into a map, a missing struct ",
            "field, or a destructuring pattern naming a missing key.\n",
            "\n",
            "Fix: check with `has(m, k)` or use `get(m, k, default)`."
        ),
    },
    Entry {
        code: "E0305",
        title: "value is not callable",
        hint: "Call a function value, not a number/string/nil.",
        explain: concat!(
            "Code tried to call a value that is not a function or builtin.\n",
            "\n",
            "Cause: `x()` where x is an int/string/nil, or a function name that was ",
            "reassigned to a non-function.\n",
            "\n",
            "Fix: call a function value, and do not overwrite function names."
        ),
    },
    Entry {
        code: "E0306",
        title: "arity mismatch",
        hint: "Pass the exact number of arguments the callee expects.",
        explain: concat!(
            "A call passed the wrong number of arguments.\n",
            "\n",
            "Cause: a user function or builtin called with too few or too many arguments ",
            "(user functions require the exact count; there are no defaults or varargs).\n",
            "\n",
            "Fix: pass the expected number of arguments."
        ),
    },
    Entry {
        code: "E0307",
        title: "type error",
        hint: "Convert values explicitly or check type() first.",
        explain: concat!(
            "An operation got operands of the wrong type.\n",
            "\n",
            "Cause: arithmetic or comparison on incompatible values (`cannot add int and ",
            "array`, `cannot compare bool and bool`), bitwise operators on non-ints, or a ",
            "builtin rejecting an argument type.\n",
            "\n",
            "Fix: convert explicitly with `int()`, `float()` or `str()`, or check `type(x)` first."
        ),
    },
    Entry {
        code: "E0308",
        title: "value is not iterable",
        hint: "Iterate a range, array or string instead.",
        explain: concat!(
            "A `for` loop tried to iterate a value that is not iterable.\n",
            "\n",
            "Cause: `for x in 5 { }` - only ranges, arrays, strings and maps iterate.\n",
            "\n",
            "Fix: iterate a range (`0..n`), an array, or `keys(m)` for a map."
        ),
    },
    Entry {
        code: "E0309",
        title: "closure refers to unloaded code",
        hint: "Recreate the closure from live code.",
        explain: concat!(
            "A closure captured a function handle whose chunk is no longer loaded.\n",
            "\n",
            "Cause: a closure outlived the code it refers to - typically a stale handle ",
            "after code was unloaded or serialized.\n",
            "\n",
            "Fix: recreate the closure from live code; avoid storing closures across unload ",
            "boundaries."
        ),
    },
    Entry {
        code: "E0310",
        title: "no matching arm in match",
        hint: "Add a catch-all `_ => ...` arm.",
        explain: concat!(
            "A `match` expression had no arm that matched.\n",
            "\n",
            "Cause: no `_` arm, every guard was false, or the match had no arms at all. ",
            "Reported as `assertion failed: no matching arm in match` at the line of the match.\n",
            "\n",
            "Fix: add a catch-all `_ => ...` arm or cover the value."
        ),
    },
    Entry {
        code: "E0311",
        title: "value is not indexable",
        hint: "Index only arrays, strings, ranges and maps.",
        explain: concat!(
            "Indexing or index assignment was applied to a non-container.\n",
            "\n",
            "Cause: `x[0]` where x is int/bool/nil/float/function, or `x[0] = v` where x is ",
            "not an array or map (strings are immutable).\n",
            "\n",
            "Fix: index only arrays, strings, ranges and maps; rebuild strings with `+` ",
            "instead of mutating them."
        ),
    },
    Entry {
        code: "E0312",
        title: "conversion error",
        hint: "Validate the input before converting.",
        explain: concat!(
            "`int()` or `float()` could not convert the value.\n",
            "\n",
            "Cause: a non-numeric string such as `int(\"abc\")` or `int(\"1.5\")`, or a ",
            "range/array/nil passed to `int()`/`float()`.\n",
            "\n",
            "Fix: validate the input first, or convert elements individually ",
            "(`int(float(\"1.5\"))` truncates a float string)."
        ),
    },
    Entry {
        code: "E0313",
        title: "destructuring error",
        hint: "Match the pattern to the value's shape.",
        explain: concat!(
            "A destructuring `let` could not match the value.\n",
            "\n",
            "Cause: an array pattern asks for more elements than the array has, an array ",
            "pattern is applied to a string, or a map pattern to an array.\n",
            "\n",
            "Fix: pass the right shape, or bind fewer names (extra array elements are ignored)."
        ),
    },
    Entry {
        code: "E0314",
        title: "format error",
        hint: "Match placeholders to values; escape braces as {{ and }}.",
        explain: concat!(
            "The `format()` template and its values disagree.\n",
            "\n",
            "Cause: a placeholder count mismatch, an unterminated placeholder, or an ",
            "unmatched `}` in the template.\n",
            "\n",
            "Fix: pass one value per `{}` placeholder and escape literal braces as `{{` and `}}`."
        ),
    },
    Entry {
        code: "E0315",
        title: "empty container",
        hint: "Check for emptiness before the operation.",
        explain: concat!(
            "An operation needed a non-empty value.\n",
            "\n",
            "Cause: `pop([])` or a random range with no values.\n",
            "\n",
            "Fix: check `len(a) > 0` (or the range bounds) before the operation."
        ),
    },
    Entry {
        code: "E0316",
        title: "arithmetic overflow",
        hint: "Special-case the operands or use floats.",
        explain: concat!(
            "An integer operation overflowed.\n",
            "\n",
            "Cause: `i64::MIN / -1`, or similar overflow in checked arithmetic.\n",
            "\n",
            "Fix: special-case the operands or use floats for the magnitude."
        ),
    },
    Entry {
        code: "E0317",
        title: "memory limit exceeded",
        hint: "Reduce live allocations or increase --limit-mem.",
        explain: concat!(
            "The VM exceeded its configured heap memory cap (`--limit-mem` / `set_mem_limit`).\n",
            "\n",
            "Cause: a large string/array allocation or unbounded container growth exceeded ",
            "the configured memory limit. This limit cannot be caught by `try`/`catch`.\n",
            "\n",
            "Fix: drop unused references, process data in smaller chunks, or raise the limit."
        ),
    },
    Entry {
        code: "E0400",
        title: "io error",
        hint: "Check the path, permissions and sandbox setting.",
        explain: concat!(
            "A filesystem or process IO operation failed.\n",
            "\n",
            "Cause: a missing file, a directory used as a file, permission denied, a sandbox ",
            "restriction (`NOVA_SANDBOX`), or an import that cannot be read.\n",
            "\n",
            "Fix: check the path and permissions; the OS error text is included after the path."
        ),
    },
    Entry {
        code: "E0401",
        title: "net error",
        hint: "Check host/port/URL and connectivity.",
        explain: concat!(
            "A network builtin failed.\n",
            "\n",
            "Cause: DNS resolution failure, connection refused or timed out, an invalid URL, ",
            "https without TLS, a non-2xx HTTP status, a truncated response, or `NOVA_SANDBOX`.\n",
            "\n",
            "Fix: check host/port/URL and connectivity; the message includes the underlying ",
            "OS error where available."
        ),
    },
    Entry {
        code: "E0402",
        title: "regex error",
        hint: "Fix the pattern or avoid nested quantifiers.",
        explain: concat!(
            "The regex engine rejected the pattern or hit a limit.\n",
            "\n",
            "Cause: an unbalanced group or bad escape (the message names the char ",
            "position), or catastrophic backtracking hitting the step limit.\n",
            "\n",
            "Fix: fix the pattern at the reported position; rewrite nested quantifiers such ",
            "as `(a+)+` as `a+`."
        ),
    },
    Entry {
        code: "E0403",
        title: "json error",
        hint: "Validate with json_valid() and convert unsupported values.",
        explain: concat!(
            "JSON parsing or serialization failed.\n",
            "\n",
            "Cause: invalid JSON text (the message gives the reason and byte offset), or a ",
            "value that cannot be serialized (function, builtin, range, non-finite float, ",
            "non-string map key).\n",
            "\n",
            "Fix: validate with `json_valid(s)` first, and convert unsupported values to ",
            "strings or numbers."
        ),
    },
    Entry {
        code: "E0500",
        title: "corrupt bytecode or internal error",
        hint: "Rebuild the bytecode with the current nova build.",
        explain: concat!(
            "Bytecode could not be loaded, or an internal invariant broke.\n",
            "\n",
            "Cause: bad magic, unsupported format version, checksum mismatch, truncated data, ",
            "invalid UTF-8 in names, or an internal VM/compiler error.\n",
            "\n",
            "Fix: rebuild the `.novac` file with the current `nova build`; report internal ",
            "errors with the full message."
        ),
    },
    Entry {
        code: "E0600",
        title: "test failure",
        hint: "Run the failing test file directly and fix the cause.",
        explain: concat!(
            "At least one test file failed (the `tests_nova` runner).\n",
            "\n",
            "Cause: a test file raised a lex/parse/compile/runtime error, or the summary ",
            "reported `failed > 0`.\n",
            "\n",
            "Fix: run the failing file directly (`nova run <file>`) and fix the underlying ",
            "error; use `--fail-fast` to stop at the first failure."
        ),
    },
    Entry {
        code: "E0700",
        title: "command line error",
        hint: "Check the usage line and the arguments.",
        explain: concat!(
            "The `nova` CLI or test runner was invoked incorrectly.\n",
            "\n",
            "Cause: missing file argument, unknown flag, unknown subcommand, a path that does ",
            "not exist, or a failed external tool (`gcc`).\n",
            "\n",
            "Fix: check the usage line for the subcommand (`nova help`) and pass valid arguments."
        ),
    },
    Entry {
        code: "E0800",
        title: "type mismatch",
        hint: "Change the value or the annotation so the types match.",
        explain: concat!(
            "A value does not satisfy a declared (hard) type.\n", "\n",
            "Cause: a `let x: T = ...` or `const x: T = ...` initializer, an `x = v` reassignment of a hard binding, or a compile-time check produced a value whose type is not assignable to the annotation.\n", "\n",
            "Fix: convert the value (`int()`, `str()`, `float()`), or change/remove the annotation."
        ),
    },
    Entry {
        code: "E0801",
        title: "argument type mismatch",
        hint: "Pass an argument of the declared type, or relax the parameter hint.",
        explain: concat!(
            "A call passed an argument whose type is not compatible with the declared parameter type.\n", "\n",
            "Cause: wrong value type at the call site (user function, function value or builtin signature).\n", "\n",
            "Fix: pass a compatible value or relax the parameter hint."
        ),
    },
    Entry {
        code: "E0802",
        title: "return type mismatch",
        hint: "Return the declared type on every path, or update the return hint.",
        explain: concat!(
            "A return statement (or falling off the end of the function) disagrees with the declared return type.\n", "\n",
            "Cause: returned value type differs from `-> T`, or not every path returns a `T`.\n", "\n",
            "Fix: return the declared type on every path or update the `-> T` hint."
        ),
    },
    Entry {
        code: "E0803",
        title: "invalid operands",
        hint: "Use operands the operator accepts.",
        explain: concat!(
            "An operator was applied to operand types it does not accept.\n", "\n",
            "Cause: e.g. `int - string`, bitwise operators on non-ints, ordering comparisons across unrelated types, indexing with a non-int key for arrays.\n", "\n",
            "Fix: convert operands or use the right operator (`+` concatenates when either side is a string)."
        ),
    },
    Entry {
        code: "E0804",
        title: "value is not indexable",
        hint: "Only arrays, strings, ranges and maps can be indexed.",
        explain: concat!(
            "Indexing was applied to a value that cannot be indexed.\n", "\n",
            "Cause: `x[i]` where `x` is e.g. `int`, `bool` or `nil`.\n", "\n",
            "Fix: index only arrays, strings, ranges or maps."
        ),
    },
    Entry {
        code: "E0805",
        title: "wrong number of arguments",
        hint: "Pass the number of arguments the function or builtin expects.",
        explain: concat!(
            "A call passed a different number of arguments than the callee accepts.\n", "\n",
            "Cause: too few or too many arguments in a call to a function or a documented builtin.\n", "\n",
            "Fix: match the declared parameter list."
        ),
    },
    Entry {
        code: "E0806",
        title: "value is not callable",
        hint: "Call a function value instead of a non-callable value.",
        explain: concat!(
            "The callee expression is not a function.\n", "\n",
            "Cause: calling a value with a known non-function type (e.g. `(1)(2)` or a callback argument that is an `int`).\n", "\n",
            "Fix: call a function or lambda, or check the value with `type()`."
        ),
    },
    Entry {
        code: "E0807",
        title: "value is not iterable",
        hint: "Iterate over an array, string, range or map.",
        explain: concat!(
            "A `for` loop or higher-order function was applied to a value that cannot be iterated.\n", "\n",
            "Cause: iterating over `int`, `bool`, `nil`, or a function.\n", "\n",
            "Fix: iterate over arrays, strings, ranges or maps."
        ),
    },
    Entry {
        code: "E0808",
        title: "invalid field access",
        hint: "Access fields on a map (structs are maps).",
        explain: concat!(
            "A field access `.name` (string index sugar) was applied to a value that is not a map.\n", "\n",
            "Cause: `x.field` where `x` has a known non-map type.\n", "\n",
            "Fix: access fields on maps / struct values only."
        ),
    },
    Entry {
        code: "E0809",
        title: "map key type mismatch",
        hint: "Use a key of the type the map declares, or widen the map type.",
        explain: concat!(
            "A map was indexed with a key of the wrong type.\n", "\n",
            "Cause: e.g. `map<string, int>` indexed with an `int`.\n", "\n",
            "Fix: use a key of the declared key type or annotate the map as `map`."
        ),
    },
    Entry {
        code: "E0810",
        title: "missing type annotation",
        hint: "Add a type hint (`name: TYPE` / `-> TYPE`) or use gradual mode.",
        explain: concat!(
            "Strict mode requires annotations on function parameters and return types.\n", "\n",
            "Cause: a `fn` parameter or `-> T` return hint is missing while `--typecheck=strict` (or `NOVA_TYPECHECK=strict`) is active.\n", "\n",
            "Fix: annotate the parameter or return type, or switch to gradual mode."
        ),
    },
    Entry {
        code: "E0811",
        title: "inferred type conflict",
        hint: "Keep assignments consistent, or annotate the binding to make it hard.",
        explain: concat!(
            "Strict mode found a value that conflicts with an inferred (soft) type.\n", "\n",
            "Cause: a variable inferred as one type is later assigned a value of an incompatible type.\n", "\n",
            "Fix: keep the types consistent or annotate the binding so the mismatch becomes a normal E0800."
        ),
    },
    Entry {
        code: "E0812",
        title: "undefined variable",
        hint: "Declare the variable before using it (or use gradual mode).",
        explain: concat!(
            "Strict mode found a name that is not declared anywhere.\n", "\n",
            "Cause: a variable or function name used in an expression that is not a local, global, function or builtin.\n", "\n",
            "Fix: declare the name, import it, or use gradual mode."
        ),
    },
];

/// Non-fatal warnings (kept separate from `REGISTRY` so error-code registry
/// invariants remain `E`-prefixed).
static WARNINGS: &[Entry] = &[
    Entry {
        code: "W0801",
        title: "mutation of by-value captured local",
        hint: "Wrap the captured state in an array or map (e.g. `let st = [0]`) so closures share mutations.",
        explain: concat!(
            "An assignment inside a closure mutates a local variable captured from an enclosing scope.\n", "\n",
            "Cause: Nova closures capture enclosing local bindings by value (a snapshot at closure creation time). ",
            "Reassigning the variable (`x = ...` or `x += ...`) inside the closure only mutates the closure's ",
            "private copy and is not visible outside or across calls.\n", "\n",
            "Fix: wrap shared mutable state in an array or map (e.g. `let st = [0]; ... st[0] += 1;`) ",
            "or move the state to a top-level binding."
        ),
    },
];

/// Fallback code for messages no rule recognizes (runtime error).
const DEFAULT_CODE: &str = "E0300";

/// A matching rule: every fragment must occur in the lowercased message.
struct Rule {
    all: &'static [&'static str],
    code: &'static str,
}

/// Terse table syntax: `["fragment", ...] => "E0300"`.
macro_rules! rules {
    ($( [$($fragment:literal),* $(,)?] => $code:literal ),* $(,)?) => {
        &[ $( Rule { all: &[$($fragment),*], code: $code } ),* ]
    };
}

/// Ordered matching rules, most specific first. The first rule whose
/// fragments all occur in the message decides the code.
static RULES: &[Rule] = rules![
    // 0. Static type checker diagnostics (E08xx): specific messages first.
    ["missing type annotation"] => "E0810",
    ["inferred as"] => "E0811",
    ["argument(s) but got"] => "E0805",
    ["argument ", " expects "] => "E0801",
    ["return type mismatch"] => "E0802",
    ["can complete without returning"] => "E0802",
    ["map key type mismatch"] => "E0809",
    ["undefined variable", "(not declared)"] => "E0812",
    ["type mismatch"] => "E0800",
    ["cannot assign value of type"] => "E0800",
    ["cannot access field"] => "E0808",
    ["cannot index value of type"] => "E0804",
    ["cannot iterate over value of type"] => "E0807",
    ["value of type", "is not callable"] => "E0806",
    ["operator '"] => "E0803",
    ["cannot index"] => "E0803",
    // 1. Bytecode loading and internal invariants.
    ["corrupt bytecode"] => "E0500",
    ["checksum mismatch"] => "E0500",
    ["bad magic"] => "E0500",
    ["unsupported version"] => "E0500",
    ["unsupported value type"] => "E0500",
    ["program has no chunks"] => "E0500",
    ["exceeds u32 range"] => "E0500",
    ["mutably borrowed"] => "E0500",
    ["internal:"] => "E0500",
    ["unknown builtin"] => "E0500",
    ["builtin id"] => "E0500",
    // 2. Builtin subsystems: their prefix wins over generic parse/runtime words
    //    (`json_parse: expected ':' ...` is JSON, not a parser error).
    ["json_"] => "E0403",
    ["re: "] => "E0402",
    ["unknown regex builtin"] => "E0402",
    ["format: "] => "E0314",
    ["http_get:"] => "E0401",
    ["tcp_"] => "E0401",
    ["dns_lookup"] => "E0401",
    ["set_timeout"] => "E0401",
    ["net: disabled"] => "E0401",
    ["cannot resolve"] => "E0401",
    ["cannot connect"] => "E0401",
    ["connection closed"] => "E0401",
    // 3. IO and command line.
    ["io: disabled"] => "E0400",
    ["cannot read"] => "E0400",
    ["cannot write"] => "E0400",
    ["cannot open"] => "E0400",
    ["cannot remove"] => "E0400",
    ["cannot create"] => "E0400",
    ["cannot import"] => "E0400",
    ["usage: nova"] => "E0700",
    ["unknown flag"] => "E0700",
    ["requires a value"] => "E0700",
    ["does not exist"] => "E0700",
    ["gcc failed"] => "E0700",
    ["failed to run gcc"] => "E0700",
    // 4. Test-runner summaries.
    ["failed", "total"] => "E0600",
    ["fail ", ".nova"] => "E0600",
    ["test failure"] => "E0600",
    // 5. Specific compiler / VM semantics.
    ["no matching arm in match"] => "E0310",
    ["closure refers to unloaded code"] => "E0309",
    ["invalid closure handle"] => "E0309",
    ["nesting too deep"] => "E0110",
    ["import must be expanded"] => "E0204",
    ["cyclic namespaced import"] => "E0205",
    ["duplicate function"] => "E0206",
    ["cannot assign to constant"] => "E0202",
    ["outside of a loop"] => "E0203",
    ["outside of a function"] => "E0208",
    ["no enclosing loop labeled"] => "E0209",
    ["label must be followed"] => "E0209",
    ["named functions are not allowed"] => "E0200",
    ["too many parameters"] => "E0207",
    ["too many arguments"] => "E0207",
    ["too many entries"] => "E0207",
    ["captures too many"] => "E0207",
    // 6. Lexer.
    ["unterminated block comment"] => "E0001",
    ["unterminated string literal"] => "E0001",
    ["unterminated interpolation"] => "E0001",
    ["empty interpolation"] => "E0001",
    ["unknown escape"] => "E0001",
    ["invalid integer"] => "E0001",
    ["unexpected character"] => "E0001",
    // 7. Parser.
    ["unexpected end of input"] => "E0002",
    ["unexpected token"] => "E0101",
    ["expected", ", found"] => "E0102",
    ["invalid assignment target"] => "E0100",
    ["unexpected trailing input"] => "E0100",
    // 8. Runtime families.
    ["division by zero"] => "E0301",
    ["modulo by zero"] => "E0301",
    ["division overflow"] => "E0316",
    ["undefined variable"] => "E0201",
    ["assertion failed"] => "E0302",
    ["out of range"] => "E0303",
    ["index must be an int"] => "E0303",
    ["array index must be an int"] => "E0303",
    ["key not found"] => "E0304",
    ["is not callable"] => "E0305",
    ["expects ", "argument"] => "E0306",
    ["is not iterable"] => "E0308",
    ["is not indexable"] => "E0311",
    ["cannot assign into"] => "E0311",
    ["cannot destructure"] => "E0313",
    ["cannot convert"] => "E0312",
    ["cannot apply"] => "E0307",
    ["cannot add"] => "E0307",
    ["cannot subtract"] => "E0307",
    ["cannot multiply"] => "E0307",
    ["cannot divide"] => "E0307",
    ["cannot mod"] => "E0307",
    ["cannot compare"] => "E0307",
    ["cannot negate"] => "E0307",
    ["expects two ints"] => "E0307",
    ["expects ", "got "] => "E0307",
    ["must be "] => "E0307",
    ["pop from empty"] => "E0315",
    ["empty range"] => "E0315",
    ["memory limit exceeded"] => "E0317",
];

/// Classify a Nova error message into a stable error code.
///
/// The message may be a raw front-end string (`line 2: expected ';', found ...`),
/// a full VM line (`runtime error in <main> at line 1: division by zero`), a
/// CLI line (`error: cannot read 'x.nova': ...`) or just the inner text
/// (`division by zero`). Matching is ASCII case-insensitive and substring-based,
/// most specific rule first; unrecognized messages return `E0300`.
pub fn code_for(message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    for rule in RULES {
        if rule.all.iter().all(|fragment| lower.contains(fragment)) {
            return rule.code;
        }
    }
    DEFAULT_CODE
}

/// Look up the long-form explanation for a code (case-insensitive, trims
/// surrounding whitespace). Returns `None` for an unknown code.
pub fn explain(code: &str) -> Option<&'static str> {
    let code = code.trim();
    REGISTRY
        .iter()
        .chain(WARNINGS.iter())
        .find(|entry| entry.code.eq_ignore_ascii_case(code))
        .map(|entry| entry.explain)
}


/// Classify a diagnostic into one of the agent-runtime result kinds:
/// `compile_error`, `type_error`, `runtime_error`, `permission_error`,
/// `limit_error`, `timeout_error`, or `internal_error`.
/// (`"success"` is emitted on `ok: true` envelopes.)
pub fn kind_for(code: &str, message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if lower.contains("disabled by nova_sandbox")
        || lower.contains("permission denied")
        || lower.contains("outside the workspace root")
        || lower.contains("io: disabled")
        || lower.contains("net: disabled")
        || lower.contains("process: disabled")
        || lower.contains("threads: disabled")
    {
        return "permission_error";
    }
    if lower.contains("time limit exceeded") || lower.contains("timed out") {
        return "timeout_error";
    }
    if lower.contains("operation limit exceeded")
        || lower.contains("op limit exceeded")
        || lower.contains("memory limit exceeded")
        || lower.contains("instruction limit")
        || lower.contains("call depth exceeded")
        || lower.contains("operand stack overflow")
        || lower.contains("handler stack overflow")
        || lower.contains("limit exceeded")
        || lower.contains("source exceeds maximum size")
    {
        return "limit_error";
    }
    if code == "E0500" || lower.contains("internal:") || lower.contains("internal error") || lower.contains("panicked") {
        return "internal_error";
    }
    if code.starts_with("E08") {
        return "type_error";
    }
    if code == "E0201" && lower.starts_with("runtime error") {
        return "runtime_error";
    }
    if code.starts_with("E00") || code.starts_with("E01") || code.starts_with("E02") {
        return "compile_error";
    }
    "runtime_error"
}

/// Extract a 1-based source line number from common Nova diagnostic formats
/// (`line N`, `at line N`).
pub fn extract_line(message: &str) -> Option<u32> {
    let lower = message.to_ascii_lowercase();
    let mut search = lower.as_str();
    while let Some(pos) = search.find("line ") {
        let rest = &search[pos + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u32>() {
            if n > 0 {
                return Some(n);
            }
        }
        search = &rest[digits.len()..];
    }
    None
}

/// Extract a 1-based source column number when present (`col N`, `column N`).
pub fn extract_column(message: &str) -> Option<u32> {
    let lower = message.to_ascii_lowercase();
    for marker in ["column ", "col "] {
        if let Some(pos) = lower.find(marker) {
            let rest = &lower[pos + marker.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Render a rich single-line JSON diagnostic record for agent runtimes:
///
/// ```text
/// {"code":"...","kind":"...","message":"...","file":...,"line":...,"column":...,"hint":"...","suggestion":"..."}
/// ```
///
/// Preserves `code`, `message`, and `hint` for compatibility with [`error_json`]
/// while adding `kind`, `file`, `line`, `column`, and `suggestion`.
pub fn error_json_rich(message: &str, file: Option<&str>) -> String {
    let code = code_for(message);
    let kind = kind_for(code, message);
    let hint = hint_for(code);
    let mut out = String::with_capacity(message.len() + 180);
    out.push_str("{\"code\":\"");
    out.push_str(code);
    out.push_str("\",\"kind\":\"");
    out.push_str(kind);
    out.push_str("\",\"message\":\"");
    escape_json_into(&mut out, message);
    out.push_str("\",\"file\":");
    match file {
        Some(f) => {
            out.push('"');
            escape_json_into(&mut out, f);
            out.push('"');
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"line\":");
    match extract_line(message) {
        Some(n) => out.push_str(&n.to_string()),
        None => out.push_str("null"),
    }
    out.push_str(",\"column\":");
    match extract_column(message) {
        Some(n) => out.push_str(&n.to_string()),
        None => out.push_str("null"),
    }
    out.push_str(",\"hint\":\"");
    escape_json_into(&mut out, hint);
    out.push_str("\",\"suggestion\":\"");
    escape_json_into(&mut out, hint);
    out.push_str("\"}");
    out
}

/// Render a one-line machine-readable record for an error message:
///
/// ```text
/// {"code":"E0300","message":"...","hint":"..."}
/// ```
///
/// Keys appear in exactly that order, strings are JSON-escaped (quotes,
/// backslashes, `\n`, `\r`, `\t`, `\b`, `\f`, other control chars as
/// `\u00XX`), and no newline is ever emitted - the result is safe to put on
/// one log line or to parse as JSON.
#[allow(dead_code)]
pub fn error_json(message: &str) -> String {
    let code = code_for(message);
    let mut out = String::with_capacity(message.len() + 96);
    out.push_str("{\"code\":\"");
    out.push_str(code);
    out.push_str("\",\"message\":\"");
    escape_json_into(&mut out, message);
    out.push_str("\",\"hint\":\"");
    escape_json_into(&mut out, hint_for(code));
    out.push_str("\"}");
    out
}

/// The registry as `(code, short title)` pairs, in code order.
pub fn codes() -> &'static [(&'static str, &'static str)] {
    static PAIRS: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    PAIRS
        .get_or_init(|| REGISTRY.iter().map(|entry| (entry.code, entry.title)).collect())
        .as_slice()
}

/// One-line hint for a code; a generic sentence for an unknown code.
fn hint_for(code: &str) -> &'static str {
    REGISTRY
        .iter()
        .chain(WARNINGS.iter())
        .find(|entry| entry.code == code)
        .map(|entry| entry.hint)
        .unwrap_or("No hint available for this code.")
}

/// Append the JSON string body of `s` (without the surrounding quotes).
fn escape_json_into(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;
    use std::rc::Rc;

    /// Real messages copied from `src/lexer.rs`, `parser.rs`, `compiler.rs`,
    /// `vm.rs`, `modules.rs`, `testrunner.rs`, `serialize.rs`, the builtins and
    /// `docs/ERRORS.md`. Every code in the registry has at least one entry.
    const REAL_SAMPLES: &[(&str, &str)] = &[
        // lexer
        ("line 3: unterminated block comment", "E0001"),
        ("line 1: unterminated string literal", "E0001"),
        ("line 1: unknown escape '\\q'", "E0001"),
        ("line 1: invalid integer '9223372036854775808'", "E0001"),
        ("line 1: unexpected character '.'", "E0001"),
        ("line 1: unexpected character '&' (did you mean '&&'?)", "E0001"),
        ("line 1: empty interpolation '{}'", "E0001"),
        // parser
        ("line 2: unexpected end of input, expected ';'", "E0002"),
        ("line 1: unexpected end of input", "E0002"),
        ("line 1: unexpected token Semi", "E0101"),
        ("line 1: unexpected token after expression", "E0101"),
        ("line 1: unexpected token Label(\"foo\")", "E0101"),
        ("line 1: expected ')', found Semi", "E0102"),
        ("line 2: expected a string path after 'import', found Ident(\"name\")", "E0102"),
        ("line 1: nesting too deep (max 320)", "E0110"),
        ("line 1: invalid assignment target", "E0100"),
        ("line 1: a label must be followed by 'loop', 'while' or 'for'", "E0209"),
        ("line 1: in interpolation: unexpected trailing input", "E0100"),
        // compiler / modules
        (
            "line 1: named functions are not allowed inside closures; use `let f = fn(...) { ... }`",
            "E0200",
        ),
        ("line 2: cannot assign to constant 'C'", "E0202"),
        ("line 1: 'break' outside of a loop", "E0203"),
        ("line 1: 'continue' outside of a loop", "E0203"),
        ("line 1: 'return' outside of a function", "E0208"),
        ("line 1: no enclosing loop labeled 'nope' for 'break'", "E0209"),
        ("line 2: import must be expanded before compilation", "E0204"),
        ("line 1: cyclic namespaced import 'a.nova'", "E0205"),
        ("line 1: duplicate function 'twice'", "E0206"),
        ("line 1: too many arguments (max 255)", "E0207"),
        ("line 1: function 'f' has too many parameters", "E0207"),
        ("line 1: closure captures too many variables", "E0207"),
        (
            "line 1: cannot import 'nope.nova': The system cannot find the file specified. (os error 2)",
            "E0400",
        ),
        ("line 1: in import 'bad.nova': line 1: unexpected token Semi", "E0101"),
        // runtime / VM
        ("runtime error in <main> at line 2: undefined variable 'total'", "E0201"),
        ("runtime error in <closure@2> at line 2: undefined variable 'n' (did you mean 'ln'?)", "E0201"),
        ("runtime error in <main> at line 1: division by zero", "E0301"),
        ("runtime error in <main> at line 2: modulo by zero", "E0301"),
        ("runtime error in <main> at line 1: division overflow", "E0316"),
        ("runtime error in <main> at line 1: assertion failed", "E0302"),
        ("runtime error in <main> at line 1: assertion failed: boom 3", "E0302"),
        (
            "runtime error in pick at line 2: assertion failed: no matching arm in match",
            "E0310",
        ),
        ("runtime error in <main> at line 1: index 5 out of range (length 3)", "E0303"),
        ("runtime error in <main> at line 1: index must be an int, got float", "E0303"),
        ("runtime error in <main> at line 1: array index must be an int, got string", "E0303"),
        ("runtime error in <main> at line 1: key not found: z", "E0304"),
        ("runtime error in <main> at line 1: nil is not callable", "E0305"),
        (
            "runtime error in <main> at line 2: function 'add' expects 2 argument(s), got 1",
            "E0306",
        ),
        ("runtime error in <main> at line 1: len expects 1 argument", "E0306"),
        ("runtime error in <main> at line 1: range expects 2 arguments", "E0306"),
        ("runtime error in <main> at line 1: cannot add int and array", "E0307"),
        ("runtime error in <main> at line 1: cannot compare string and int", "E0307"),
        ("runtime error in <main> at line 1: cannot apply '&' to float and int", "E0307"),
        ("runtime error in <main> at line 1: len expects string or array, got int", "E0307"),
        ("runtime error in <main> at line 1: push expects an array, got int", "E0307"),
        ("runtime error in <main> at line 1: range expects two ints", "E0307"),
        ("runtime error in <main> at line 1: int is not iterable", "E0308"),
        ("runtime error in <main> at line 1: closure refers to unloaded code", "E0309"),
        ("runtime error in <main> at line 1: bool is not indexable", "E0311"),
        ("runtime error in <main> at line 1: cannot assign into int value", "E0311"),
        ("runtime error in <main> at line 1: cannot convert 'abc' to int", "E0312"),
        ("runtime error in <main> at line 1: cannot convert range to float", "E0312"),
        (
            "runtime error in <main> at line 1: cannot destructure array of length 1 into 2 element(s)",
            "E0313",
        ),
        ("runtime error in <main> at line 1: format: 2 placeholder(s) but 1 value(s)", "E0314"),
        (
            "runtime error in <main> at line 1: format: unmatched '}' at char 0 (use }} for a literal brace)",
            "E0314",
        ),
        ("runtime error in <main> at line 1: pop from empty array", "E0315"),
        ("memory limit exceeded (67108864 bytes)", "E0317"),
        ("runtime error in <main> at line 1: boom", "E0300"),
        ("42", "E0300"),
        // host services
        (
            "error: cannot read 'nope.nova': The system cannot find the file specified. (os error 2)",
            "E0400",
        ),
        (
            "read_file: cannot read 'x.txt': The system cannot find the file specified. (os error 2)",
            "E0400",
        ),
        ("http_get: https not supported (no TLS)", "E0401"),
        (
            "tcp_connect: cannot connect to 127.0.0.1:1: Connection refused. (os error 10061)",
            "E0401",
        ),
        ("dns_lookup: cannot resolve 'no-such-host.invalid': ...", "E0401"),
        ("re: missing ')' at char 1", "E0402"),
        ("re: pattern step limit exceeded", "E0402"),
        ("json_parse: invalid number (leading zero) at byte 0", "E0403"),
        ("json_parse: unexpected end of input at byte 0", "E0403"),
        ("json_stringify: cannot serialize function", "E0403"),
        // bytecode / internal
        ("corrupt bytecode: checksum mismatch", "E0500"),
        (
            "corrupt bytecode: unsupported version 1 (rebuild with nova build)",
            "E0500",
        ),
        ("internal: global name is not a string", "E0500"),
        // test runner / CLI
        ("3 passed, 2 failed, 5 total in 12.346 ms", "E0600"),
        ("usage: nova run <file.nova>", "E0700"),
        ("unknown flag '--nope'", "E0700"),
        ("--filter requires a value", "E0700"),
        ("target 'nope' does not exist", "E0700"),
        // static type checker (E08xx)
        ("line 1: type mismatch: expected int, found string", "E0800"),
        (
            "line 2: cannot assign value of type string to 'x': expected int",
            "E0800",
        ),
        ("line 1: argument 1 of 'add' expects int, found string", "E0801"),
        (
            "line 1: return type mismatch: expected int, found string",
            "E0802",
        ),
        (
            "line 1: function 'f' can complete without returning int",
            "E0802",
        ),
        (
            "line 1: operator '+' cannot be applied to int and string",
            "E0803",
        ),
        (
            "line 1: unary operator '-' cannot be applied to bool",
            "E0803",
        ),
        ("line 1: cannot index int with string", "E0803"),
        ("line 1: cannot index value of type nil", "E0804"),
        ("line 1: 'add' expects 2 argument(s) but got 1", "E0805"),
        ("line 1: value of type int is not callable", "E0806"),
        ("line 1: cannot iterate over value of type int", "E0807"),
        (
            "line 1: cannot access field 'x' on value of type int",
            "E0808",
        ),
        (
            "line 1: map key type mismatch: expected string, found int",
            "E0809",
        ),
        (
            "line 1: missing type annotation for parameter 'x' of 'f'",
            "E0810",
        ),
        (
            "line 1: missing type annotation for return type of 'f'",
            "E0810",
        ),
        (
            "line 1: type mismatch: 'x' inferred as int, found string",
            "E0811",
        ),
        ("line 1: undefined variable 'nope' (not declared)", "E0812"),
    ];

    #[test]
    fn registry_is_consistent() {
        let mut seen = std::collections::HashSet::new();
        for (code, title) in codes() {
            assert_eq!(code.len(), 5, "code must be E + 4 digits: {}", code);
            assert!(code.starts_with('E'), "code must start with E: {}", code);
            assert!(
                code[1..].chars().all(|c| c.is_ascii_digit()),
                "code must be E + 4 digits: {}",
                code
            );
            assert!(seen.insert(*code), "duplicate code {}", code);
            assert!(!title.is_empty(), "empty title for {}", code);
            let why = explain(code).unwrap_or_else(|| panic!("no explain for {}", code));
            assert!(
                why.contains("Cause:") && why.contains("Fix:"),
                "explain for {} must carry Cause and Fix",
                code
            );
            assert!(!hint_for(code).is_empty(), "empty hint for {}", code);
        }
        assert_eq!(seen.len(), REGISTRY.len());
        assert_eq!(codes().len(), REGISTRY.len());
    }

    #[test]
    fn rules_are_well_formed() {
        let known: Vec<&str> = REGISTRY.iter().map(|entry| entry.code).collect();
        for rule in RULES {
            assert!(known.contains(&rule.code), "rule points at unknown code {}", rule.code);
            assert!(!rule.all.is_empty(), "rule {} has no fragments", rule.code);
            for fragment in rule.all {
                assert!(!fragment.is_empty(), "empty fragment in rule {}", rule.code);
                assert_eq!(
                    *fragment,
                    fragment.to_ascii_lowercase(),
                    "fragment {:?} must be lowercase",
                    fragment
                );
            }
        }
    }

    #[test]
    fn code_for_classifies_real_messages() {
        for (message, want) in REAL_SAMPLES {
            assert_eq!(code_for(message), *want, "message: {:?}", message);
        }
    }

    #[test]
    fn every_code_has_a_real_sample() {
        for (code, title) in codes() {
            assert!(
                REAL_SAMPLES.iter().any(|(_, c)| c == code),
                "no real sample covers {} ({})",
                code,
                title
            );
        }
    }

    #[test]
    fn unknown_messages_default_to_runtime_error() {
        assert_eq!(code_for(""), "E0300");
        assert_eq!(code_for("something nobody wrote"), "E0300");
        assert_eq!(code_for("42"), "E0300");
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert_eq!(code_for("LINE 1: UNEXPECTED TOKEN SEMI"), "E0101");
        assert_eq!(code_for("Error: Cannot Read 'x': denied"), "E0400");
    }

    #[test]
    fn explain_known_and_unknown() {
        assert!(explain("E0001").is_some());
        assert!(explain(" e0001 ").is_some());
        assert!(explain("W0801").is_some());
        assert!(explain(" w0801 ").is_some());
        assert_eq!(explain("E9999"), None);
        assert_eq!(explain(""), None);
    }

    #[test]
    fn error_json_escapes_and_stays_on_one_line() {
        let message = "a \"quoted\" \\ backslash\nnewline\ttab\u{1}";
        let out = error_json(message);
        assert!(!out.contains('\n'), "must be single line: {}", out);
        let expected = "{\"code\":\"E0300\",\"message\":\"a \\\"quoted\\\" \\\\ backslash\\nnewline\\ttab\\u0001\",\"hint\":\"Read the runtime error line and message for details.\"}";
        assert_eq!(out, expected);
    }

    #[test]
    fn error_json_parses_as_documented_shape() {
        let message = "line 1: unexpected character '&' (did you mean '&&'?)\nsecond line \\ end";
        let out = error_json(message);
        assert_eq!(out.matches('\n').count(), 0);
        let parsed = crate::builtins_json::call(0, vec![Value::Str(Rc::new(out.clone()))])
            .expect("error_json output must be valid JSON");
        let map = parsed.as_map().expect("error_json output must be an object");
        let entries = map.borrow();
        assert_eq!(entries.len(), 3, "exactly code/message/hint: {}", out);
        let field = |name: &str| -> String {
            entries
                .iter()
                .find(|(k, _)| k.as_str_ref() == Some(name))
                .and_then(|(_, v)| v.as_str_ref().map(|s| s.to_string()))
                .unwrap_or_else(|| panic!("missing field {:?} in {}", name, out))
        };
        assert_eq!(field("code"), "E0001");
        assert_eq!(field("message"), message);
        assert_eq!(field("hint"), hint_for("E0001"));
    }

    #[test]
    fn kind_for_distinguishes_all_error_categories() {
        assert_eq!(kind_for(code_for("line 1: unexpected token Semi"), "line 1: unexpected token Semi"), "compile_error");
        assert_eq!(kind_for(code_for("line 2: type mismatch: expected int, found string"), "line 2: type mismatch: expected int, found string"), "type_error");
        assert_eq!(kind_for(code_for("runtime error in <main> at line 1: division by zero"), "runtime error in <main> at line 1: division by zero"), "runtime_error");
        assert_eq!(kind_for(code_for("runtime error in <main> at line 1: undefined variable 'x'"), "runtime error in <main> at line 1: undefined variable 'x'"), "runtime_error");
        assert_eq!(kind_for(code_for("write_file: io: disabled by NOVA_SANDBOX"), "write_file: io: disabled by NOVA_SANDBOX"), "permission_error");
        assert_eq!(kind_for(code_for("thread_run: threads: disabled by NOVA_SANDBOX (threads.create)"), "thread_run: threads: disabled by NOVA_SANDBOX (threads.create)"), "permission_error");
        assert_eq!(kind_for(code_for("op limit exceeded (1000)"), "op limit exceeded (1000)"), "limit_error");
        assert_eq!(kind_for(code_for("time limit exceeded (150 ms)"), "time limit exceeded (150 ms)"), "timeout_error");
        assert_eq!(kind_for(code_for("internal: bad invariant"), "internal: bad invariant"), "internal_error");
    }

    #[test]
    fn extract_line_and_column_parse_diagnostics() {
        assert_eq!(extract_line("line 12: unexpected token"), Some(12));
        assert_eq!(extract_line("runtime error in <main> at line 7: boom"), Some(7));
        assert_eq!(extract_line("no position here"), None);
        assert_eq!(extract_column("line 3, column 9: bad token"), Some(9));
        assert_eq!(extract_column("line 3 col 4: bad token"), Some(4));
        assert_eq!(extract_column("line 3: bad token"), None);
    }

    #[test]
    fn error_json_rich_emits_structured_fields() {
        let out = error_json_rich("line 4, col 2: type mismatch: expected int, found string", Some("a.nova"));
        assert!(!out.contains('\n'));
        let parsed = crate::builtins_json::call(0, vec![Value::Str(Rc::new(out.clone()))]).unwrap();
        let m = parsed.as_map().unwrap();
        let get = |k: &str| {
            m.borrow()
                .iter()
                .find(|(kk, _)| kk.as_str_ref() == Some(k))
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("code").unwrap().as_str_ref(), Some("E0800"));
        assert_eq!(get("kind").unwrap().as_str_ref(), Some("type_error"));
        assert_eq!(get("file").unwrap().as_str_ref(), Some("a.nova"));
        assert_eq!(get("line").unwrap().as_int(), Some(4));
        assert_eq!(get("column").unwrap().as_int(), Some(2));
        assert!(get("suggestion").unwrap().as_str_ref().unwrap().len() > 0);
        assert!(get("hint").unwrap().as_str_ref().unwrap().len() > 0);
    }
}
