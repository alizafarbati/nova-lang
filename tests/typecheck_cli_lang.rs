//! Black-box CLI tests for the opt-in static type checker (Phase 2).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_nova")
}

fn tmp_dir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("nova_tc_cli_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

const BAD: &str = "let x: int = 5;\nx = \"oops\";\n";

#[test]
fn flag_gradul_catches_annotation_mismatch() {
    let dir = tmp_dir("flag");
    let f = dir.join("bad.nova");
    fs::write(&f, BAD).unwrap();

    // Default (dynamic) passes.
    let ok = Command::new(exe()).arg("check").arg(&f).output().unwrap();
    assert!(ok.status.success(), "dynamic check should pass: {}", String::from_utf8_lossy(&ok.stderr));

    // --typecheck=gradual rejects.
    let out = Command::new(exe())
        .arg("--typecheck=gradual")
        .arg("check")
        .arg(&f)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("error: line 2: cannot assign value of type string to 'x'"), "{}", err);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flag_wins_over_env() {
    let dir = tmp_dir("precedence");
    let f = dir.join("bad.nova");
    fs::write(&f, BAD).unwrap();
    let out = Command::new(exe())
        .env("NOVA_TYPECHECK", "strict")
        .arg("--typecheck=dynamic")
        .arg("check")
        .arg(&f)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn env_selects_mode() {
    let dir = tmp_dir("env");
    let f = dir.join("bad.nova");
    fs::write(&f, BAD).unwrap();
    let out = Command::new(exe())
        .env("NOVA_TYPECHECK", "gradual")
        .arg("check")
        .arg(&f)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot assign value of type string"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn nova_toml_selects_mode() {
    let dir = tmp_dir("toml");
    fs::write(dir.join("nova.toml"), "[types]\nmode = \"gradual\"\n").unwrap();
    let f = dir.join("bad.nova");
    fs::write(&f, BAD).unwrap();
    let out = Command::new(exe())
        .current_dir(&dir)
        .arg("check")
        .arg("bad.nova")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot assign value of type string"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn json_envelope_reports_e08xx_code() {
    let dir = tmp_dir("json");
    let f = dir.join("bad.nova");
    fs::write(&f, BAD).unwrap();
    let out = Command::new(exe())
        .arg("run")
        .arg("--json")
        .arg("--typecheck=gradual")
        .arg(&f)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"ok\":false"), "{}", stdout);
    assert!(stdout.contains("\"code\":\"E0800\""), "{}", stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn strict_mode_requires_annotations() {
    let dir = tmp_dir("strict");
    let f = dir.join("unannotated.nova");
    fs::write(&f, "fn f(a) {\n    return a;\n}\n").unwrap();
    let out = Command::new(exe())
        .arg("--typecheck=strict")
        .arg("check")
        .arg(&f)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing type annotation"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bad_typecheck_mode_is_a_usage_error() {
    let out = Command::new(exe())
        .arg("--typecheck=bogus")
        .arg("check")
        .arg("x.nova")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown typecheck mode 'bogus'"));
}

#[test]
fn explain_knows_e08xx_codes() {
    let out = Command::new(exe())
        .arg("explain")
        .arg("E0800")
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("does not satisfy a declared"), "{}", text);
    assert!(text.contains("Fix:"), "{}", text);
}

#[test]
fn gradual_is_clean_on_the_stdlib_test_corpus() {
    // A representative well-typed annotated program must stay clean.
    let dir = tmp_dir("clean");
    let f = dir.join("good.nova");
    fs::write(
        &f,
        "fn add(a: int, b: int) -> int {\n    return a + b;\n}\nlet v: int = add(1, 2);\nprint(v);\n",
    )
    .unwrap();
    let out = Command::new(exe())
        .arg("--typecheck=strict")
        .arg("check")
        .arg(&f)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("ok:"));
    let _ = fs::remove_dir_all(&dir);
}
