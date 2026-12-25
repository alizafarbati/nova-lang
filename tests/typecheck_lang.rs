//! Integration tests for the gradual static type checker (`src/typecheck.rs`).

use nova::typecheck::{check, Diagnostic, Mode};
use std::path::Path;

fn diags(src: &str, mode: Mode) -> Vec<Diagnostic> {
    let tokens = nova::lexer::lex(src).expect("lex should succeed");
    let stmts = nova::parser::parse_program(tokens).expect("parse should succeed");
    let stmts = nova::modules::expand(stmts, Path::new(".")).expect("expand should succeed");
    check(&stmts, mode)
}

fn codes(src: &str, mode: Mode) -> Vec<&'static str> {
    diags(src, mode).into_iter().map(|d| d.code).collect()
}

fn assert_clean(src: &str) {
    let d = diags(src, Mode::Gradual);
    assert!(d.is_empty(), "expected clean, got: {:?}", d.iter().map(|x| x.text()).collect::<Vec<_>>());
}

#[test]
fn dynamic_mode_runs_nothing() {
    let src = r#"
let x: int = 5;
x = "not an int";
"#;
    assert!(diags(src, Mode::Dynamic).is_empty());
    assert!(!diags(src, Mode::Gradual).is_empty());
}

#[test]
fn clean_annotated_program() {
    assert_clean(
        r#"
let x: int = 5;
let y: float = 1.5;
let s: string = "hi";
let b: bool = true;
let n: nil = nil;
let arr: int[] = [1, 2, 3];
let m: map = {"a": 1};
fn add(a: int, b: int) -> int {
    return a + b;
}
let z: int = add(x, 10);
let w = add(1, 2);
"#,
    );
}

#[test]
fn reassignment_of_hard_binding_is_checked() {
    let d = diags("let x: int = 5;\nx = \"no\";\n", Mode::Gradual);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].code, "E0800");
    assert!(d[0].message.contains("cannot assign value of type string to 'x'"), "{}", d[0].message);
    assert_eq!(d[0].line, 2);
}

#[test]
fn non_literal_initializer_mismatch_is_checked() {
    // Literal mismatches are caught by the parser; the checker catches
    // computed values too.
    let d = diags("let x: int = 1 == 1;\n", Mode::Gradual);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].code, "E0800");
    assert!(d[0].message.contains("expected int, found bool"), "{}", d[0].message);
}

#[test]
fn argument_type_mismatch() {
    let src = r#"
fn add(a: int, b: int) -> int {
    return a + b;
}
let z = add(1, "x");
"#;
    let d = diags(src, Mode::Gradual);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].code, "E0801");
    assert!(d[0].message.contains("argument 2 of 'add' expects int, found string"), "{}", d[0].message);
}

#[test]
fn return_type_mismatch() {
    let d = diags("fn f() -> int {\n    return \"s\";\n}\n", Mode::Gradual);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].code, "E0802");
    assert!(d[0].message.contains("return type mismatch: expected int, found string"), "{}", d[0].message);
}

#[test]
fn missing_return_on_some_path() {
    let d = diags("fn f(b: bool) -> int {\n    if b { return 1; }\n}\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0802" && x.message.contains("can complete without returning int")), "{:?}", d);
    // Both branches return: clean.
    assert_clean("fn f(b: bool) -> int {\n    if b { return 1; } else { return 2; }\n}\n");
}

#[test]
fn wrong_number_of_arguments() {
    let d = diags("fn f(a) { return a; }\nlet x = f();\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0805" && x.message.contains("expects 1 argument(s) but got 0")), "{:?}", d);
    let d = diags("let x = len(1, 2);\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0805"), "{:?}", d);
}

#[test]
fn non_callable_value() {
    let d = diags("let x = 5;\nx(1);\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0806"), "{:?}", d);
}

#[test]
fn invalid_operator_operands() {
    let d = diags("let x = 1 - \"a\";\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0803" && x.message.contains("operator '-' cannot be applied")), "{:?}", d);
    // String concatenation with + is always allowed when either side is a string.
    assert_clean("let s = \"a\" + 1;\nlet t = 1 + \"b\";\n");
    // Ordering across unrelated types is invalid.
    let d = diags("let b = 1 < \"x\";\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0803"), "{:?}", d);
}

#[test]
fn indexing_rules() {
    assert_clean("let a = [1, 2];\nlet x = a[0];\nlet s = \"abc\"[1];\nlet m = {\"k\": 1};\nlet v = m[\"k\"];\n");
    let d = diags("let x = 1;\nlet y = x[0];\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0804"), "{:?}", d);
    let d = diags("let a = [1];\nlet y = a[\"x\"];\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0803"), "{:?}", d);
    let d = diags("let m = {\"k\": 1};\nlet y = m[0];\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0809"), "{:?}", d);
    let d = diags("let x = 1;\nlet y = x.foo;\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0808"), "{:?}", d);
}

#[test]
fn iteration_rules() {
    assert_clean("for x in [1, 2] { let y = x; }\nfor c in \"abc\" { let y = c; }\nfor i in 0..3 { let y = i; }\nfor k in {\"a\": 1} { let y = k; }\nfor i, v in [1] { let s = i; let t = v; }\n");
    let d = diags("for x in 5 { let y = x; }\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0807"), "{:?}", d);
}

#[test]
fn higher_order_functions() {
    assert_clean(
        r#"
let xs = [1, 2, 3];
let ys = map(xs, fn(x) { return x * 2; });
let zs = filter(xs, fn(x) { return x > 1; });
for_each(xs, fn(x) { print(x); });
let total = reduce(xs, fn(a, b) { return a + b; });
let total2 = reduce(xs, 0, fn(a, b) { return a + b; });
"#,
    );
    let d = diags("let xs = [1];\nlet ys = map(xs, 5);\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0806"), "{:?}", d);
    // 1-argument map is the map constructor builtin.
    assert_clean("let m = map([\"a\", 1]);\n");
}

#[test]
fn ternary_and_logical_quirks() {
    assert_clean("let t: int = true ? 1 : 2;\nlet u: int = 1 && 2;\nlet v: int = 0 || 7;\n");
    let d = diags("let t: string = true ? 1 : 2;\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
    let d = diags("let u: int = 1 || 2;\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
    let d = diags("let u: string = 0 && 2;\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
}

#[test]
fn match_bindings_and_arm_join() {
    assert_clean(
        r#"
let r = match 5 { n if n > 1 => n + 1, _ => 0 };
let s = match 1 { 1..5 => "low", _ => "high" };
"#,
    );
    let d = diags("let r: string = match 5 { n => n };\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800" && x.message.contains("expected string, found int")), "{:?}", d);
}

#[test]
fn try_catch_binds_a_string() {
    assert_clean(
        r#"
try {
    throw "boom";
} catch e {
    let msg: string = e;
    assert(len(msg) > 0);
}
"#,
    );
    let d = diags("try { throw \"x\"; } catch e { let n: int = e; }\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
}

#[test]
fn builtin_signatures() {
    assert_clean(
        r#"
let n: int = len("abc");
let s: string = upper("abc");
let j: string = json_stringify([1, 2]);
let arr: string[] = split("a,b", ",");
"#,
    );
    let d = diags("let s: string = len(\"abc\");\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
    let d = diags("let x = sqrt(\"nope\");\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0801"), "{:?}", d);
}

#[test]
fn lambdas_infer_their_return_type() {
    assert_clean(
        r#"
let f = fn(x) { return x + 1; };
let g = fn() { 42 };
let h = fn(a, b) { if a { return b; } return 0; };
"#,
    );
    let d = diags("let f = fn() { return 1 == 1; };\nlet b: int = f();\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800" && x.message.contains("expected int, found bool")), "{:?}", d);
}

#[test]
fn lambda_inner_bodies_are_checked() {
    let d = diags("let f = fn() { let x: int = 1 == 1; return x; };\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
}

#[test]
fn strict_requires_function_annotations() {
    let src = "fn f(a) {\n    return a;\n}\n";
    let g = diags(src, Mode::Gradual);
    assert!(g.is_empty(), "{:?}", g);
    let s = diags(src, Mode::Strict);
    assert!(s.iter().any(|x| x.code == "E0810" && x.message.contains("parameter 'a'")), "{:?}", s);
    assert!(s.iter().any(|x| x.code == "E0810" && x.message.contains("return type")), "{:?}", s);
    assert_clean_strict("fn f(a: int) -> int {\n    return a;\n}\n");
}

fn assert_clean_strict(src: &str) {
    let d = diags(src, Mode::Strict);
    assert!(d.is_empty(), "expected strict-clean, got: {:?}", d.iter().map(|x| x.text()).collect::<Vec<_>>());
}

#[test]
fn strict_inferred_conflict_and_undefined() {
    let src = "let x = 1;\nx = \"s\";\n";
    assert!(diags(src, Mode::Gradual).is_empty());
    let s = diags(src, Mode::Strict);
    assert!(s.iter().any(|x| x.code == "E0811" && x.message.contains("inferred as int")), "{:?}", s);

    let u = diags("let y = nope;\n", Mode::Strict);
    assert!(u.iter().any(|x| x.code == "E0812" && x.message.contains("undefined variable 'nope'")), "{:?}", u);
    assert!(diags("let y = nope;\n", Mode::Gradual).is_empty());
}

#[test]
fn strict_annotated_program_is_clean() {
    assert_clean_strict(
        r#"
let x: int = 5;
fn add(a: int, b: int) -> int {
    return a + b;
}
let y: int = add(x, 2);
if y > 3 {
    print(y);
}
"#,
    );
}

#[test]
fn gradual_widens_soft_bindings_silently() {
    let src = "let x = 1;\nx = \"s\";\nlet y = x;\n";
    assert!(diags(src, Mode::Gradual).is_empty());
}

#[test]
fn diagnostics_carry_file_when_given() {
    let tokens = nova::lexer::lex("let x: int = 1 == 1;\n").unwrap();
    let stmts = nova::parser::parse_program(tokens).unwrap();
    let d = nova::typecheck::check_with_file(&stmts, Mode::Gradual, Some("demo.nova"));
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].file.as_deref(), Some("demo.nova"));
}

#[test]
fn recursive_unannotated_function_infers_any() {
    // Unannotated recursion must not fabricate a concrete return type.
    assert_clean(
        r#"
fn fact(n) {
    if n <= 1 { return 1; }
    return n * fact(n - 1);
}
let x = fact(5);
"#,
    );
}

#[test]
fn annotated_recursive_function_is_checked() {
    assert_clean(
        r#"
fn fact(n: int) -> int {
    if n <= 1 { return 1; }
    return n * fact(n - 1);
}
let x: int = fact(5);
"#,
    );
    let d = diags("fn fact(n: int) -> int {\n    if n <= 1 { return 1; }\n    return n * fact(n - 1);\n}\nlet x: string = fact(5);\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
}

#[test]
fn assignment_compound_operator_is_checked() {
    let d = diags("let x = 1;\nx -= \"a\";\n", Mode::Strict);
    assert!(d.iter().any(|x| x.code == "E0803"), "{:?}", d);
    // `+=` with a string is string concatenation at runtime (soft x widens).
    assert_clean("let x = 1;\nx += 2;\nlet s = \"a\";\ns += 1;\nlet y = 3;\ny += \"b\";\n");
    let d = diags("let x: int = 1;\nx += 1.5;\n", Mode::Gradual);
    // int += float produces a float which cannot go back into an int.
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
}

#[test]
fn pow_result_types() {
    assert_clean("let a: int = 2 ** 3;\n");
    let d = diags("let a: string = 2 ** 3;\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800" && x.message.contains("found int")), "{:?}", d);
    let d = diags("let e = -1;\nlet a: int = 2 ** e;\n", Mode::Gradual);
    // exponent is not a non-negative literal: int | float, not assignable to int.
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
}

#[test]
fn destructuring_hints_bind_element_types() {
    assert_clean("let [a, b]: int[] = [1, 2];\nlet s: int = a + b;\n");
    let d = diags("let [a, b]: int[] = [1, 2];\nlet s: string = a;\n", Mode::Gradual);
    assert!(d.iter().any(|x| x.code == "E0800"), "{:?}", d);
}

#[test]
fn clean_stdlib_programs_for_false_positive_gate() {
    // A small sample of builtin signatures that must never produce
    // false positives in gradual mode.
    assert_clean(
        r#"
let parts = split("a,b", ",");
let joined = join(parts, "-");
let trimmed = trim("  x  ");
let total: int = sum([1, 2, 3]);
let sorted = sort([3, 1, 2]);
let found = find([1, 2], 2);
let doc = json_parse("{\"a\": 1}");
let enc = base64_encode("x");
let h = sha256("abc");
let p = path_join("a", "b");
let now = time_ms();
let bit = popcount(7);
let msg = format("{} {}", 1, "x");
let csv = csv_parse("a,b\n1,2");
print(joined, trimmed, total, sorted, found, doc, enc, h, p, now, bit, msg, csv);
"#,
    );
}
