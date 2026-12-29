window.NOVA_DEMOS = [
  {
    "id": "hello_ufcs",
    "title": "UFCS & Generics",
    "file": "hello_ufcs.nova",
    "wasm": "demos/hello_ufcs.wasm",
    "description": "UFCS method chaining, generic id<T>, f-strings, and pow() in WASM.",
    "source": "// Nova v0.13: UFCS chaining, generic functions, and f-strings in WASM.\n\nfn id<T>(x: T) -> T {\n    return x;\n}\n\nfn double(x: int) -> int {\n    return x * 2;\n}\n\nfn add(x: int, y: int) -> int {\n    return x + y;\n}\n\nlet label = \"  nova wasm  \".trim().upper();\nlet score = 5.double().add(3).id();\nlet sorted = [9, 3, 7, 1, 5].sort();\nprint(f\"banner: {label}\");\nprint(f\"score:  {score}\");\nprint(f\"sorted: {sorted}\");\nprint(f\"pow:    {pow(2, 10)} (2^10), sqrt(9)={pow(9.0, 0.5)}\");\n"
  },
  {
    "id": "fibonacci",
    "title": "Fibonacci",
    "file": "fibonacci.nova",
    "wasm": "demos/fibonacci.wasm",
    "description": "Recursive and iterative Fibonacci executing inside WASI.",
    "source": "// Recursive and iterative Fibonacci executing inside a WASI WebAssembly module.\n\nfn fib_rec(n: int) -> int {\n    if n <= 1 {\n        return n;\n    }\n    return fib_rec(n - 1) + fib_rec(n - 2);\n}\n\nfn fib_iter(n: int) -> int {\n    let a = 0;\n    let b = 1;\n    for _ in 0..n {\n        let next = a + b;\n        a = b;\n        b = next;\n    }\n    return a;\n}\n\nprint(\"fib_rec(20) =\", fib_rec(20));\nprint(\"fib_iter(45) =\", fib_iter(45));\n"
  },
  {
    "id": "json_crypto",
    "title": "JSON & Crypto",
    "file": "json_crypto.nova",
    "wasm": "demos/json_crypto.wasm",
    "description": "Pure-WASM RFC 8259 JSON plus SHA-256, HMAC-SHA-256, CRC-32, and Adler-32.",
    "source": "// Pure-WASM JSON (RFC 8259) + FIPS 180-4 SHA-256 + HMAC-SHA-256 + CRC-32.\n\nlet raw = \"{\\\"lang\\\":\\\"Nova\\\",\\\"features\\\":[\\\"wasm\\\",\\\"ufcs\\\",\\\"generics\\\"],\\\"version\\\":13}\";\nlet data = json_parse(raw);\nprint(json_pretty(data));\nprint(\"sha256('abc'):\", sha256(\"abc\"));\nprint(\"hmac_sha256:  \", hmac_sha256(\"secret\", \"nova-wasm\"));\nprint(\"crc32:        \", crc32(\"123456789\"));\nprint(\"adler32:      \", adler32(\"Wikipedia\"));\n"
  },
  {
    "id": "regex_unicode",
    "title": "Regex & Unicode",
    "file": "regex_unicode.nova",
    "wasm": "demos/regex_unicode.wasm",
    "description": "Pure-WASM regex engine plus full Unicode casing and trimming.",
    "source": "// Pure-WASM regex engine + full Unicode case conversion & trimming.\n\nlet text = \"user=ali role=admin year=2026\";\nprint(\"pairs:\", re_find_all(\"\\\\w+=\\\\w+\", text));\nprint(\"swap: \", re_replace(\"(\\\\w+)=(\\\\w+)\", text, \"$2:$1\"));\nprint(\"date: \", re_groups(\"(\\\\d{4})-(\\\\d{2})-(\\\\d{2})\", \"build 2026-12-29\"));\nprint(\"split:\", re_split(\"[,;]+\\\\s*\", \"rust, wasm;;c99, vm\"));\nprint(\"upper:\", upper(\"café straße привет αβγ\"));\nprint(\"lower:\", lower(\"CAFÉ ÜBER ПРИВЕТ ΑΒΓ\"));\nprint(\"trim: \", \"[\" + trim(\"  \\u{00a0}\\u{2003}nova\\u{3000}\\n \") + \"]\");\n"
  },
  {
    "id": "closures_try",
    "title": "Closures & Try/Catch",
    "file": "closures_try.nova",
    "wasm": "demos/closures_try.wasm",
    "description": "Lexical closures, destructuring, maps, arrays, and exception handling.",
    "source": "// Closures, destructuring, maps, arrays, and try/catch running in WASM.\n\nfn make_adder(base: int) {\n    return fn(x) { base + x };\n}\n\nlet add10 = make_adder(10);\nlet [a, b, c] = [10, 20, 30];\nlet {name, rank} = {\"rank\": 1, \"name\": \"nova\"};\nprint(name, rank, a + b + c, add10(7));\n\ntry {\n    let m = {};\n    print(m[\"missing\"]);\n} catch e {\n    print(\"caught key_not_found:\", contains(e, \"key not found\"));\n}\n"
  }
];
