//! Black-box CLI tests for `nova pkg`.
//!
//! Every test spawns the real binary (`CARGO_BIN_EXE_nova`) with
//! `current_dir` set to a scratch project and `NOVA_REGISTRY` pointed at a
//! scratch registry, so the operator's real `~/.nova/registry` is never
//! touched. Directories are removed when the test ends.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const EXE: &str = env!("CARGO_BIN_EXE_nova");

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let seq = DIR_SEQ.fetch_add(1, Ordering::SeqCst);
        let path = env::temp_dir().join(format!(
            "nova_pkg_lang_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        if path.exists() {
            fs::remove_dir_all(&path).expect("clean temp dir");
        }
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Run `nova pkg <args>` in `cwd` against the scratch `registry`.
fn pkg_in(cwd: &Path, registry: &Path, args: &[&str]) -> Out {
    let out = Command::new(EXE)
        .arg("pkg")
        .args(args)
        .current_dir(cwd)
        .env("NOVA_REGISTRY", registry)
        .output()
        .expect("spawn nova");
    Out {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, content).expect("write file");
}

#[test]
fn cli_pkg_lifecycle() {
    let root = TempDir::new("life");
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    let registry = root.join("registry");

    // init
    let o = pkg_in(&app, &registry, &["init"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("initialized"), "{}", o.stdout);
    assert!(app.join("nova.toml").is_file());

    // publish a package
    let lib = root.join("greet");
    write(
        &lib.join("nova.toml"),
        "[package]\nname = \"greet\"\nversion = \"0.2.0\"\n",
    );
    write(&lib.join("src").join("greet.nova"), "fn hi() { return 1; }\n");
    let o = pkg_in(&app, &registry, &["publish", lib.to_str().unwrap()]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(registry.join("greet").join("0.2.0").is_dir());

    // add + list
    let o = pkg_in(&app, &registry, &["add", "greet"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(app.join("nova_modules").join("greet").is_dir());
    let o = pkg_in(&app, &registry, &["list"]);
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("greet 0.2.0 installed"), "{}", o.stdout);

    // search
    let o = pkg_in(&app, &registry, &["search", "gre"]);
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("greet 0.2.0"), "{}", o.stdout);

    // install after wiping the modules dir
    fs::remove_dir_all(app.join("nova_modules")).unwrap();
    let o = pkg_in(&app, &registry, &["install"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("installed 1 package"), "{}", o.stdout);
    assert!(app.join("nova_modules").join("greet").join("src").join("greet.nova").is_file());

    // remove
    let o = pkg_in(&app, &registry, &["remove", "greet"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(!app.join("nova_modules").join("greet").exists());
    let o = pkg_in(&app, &registry, &["list"]);
    assert!(o.stdout.contains("no dependencies"), "{}", o.stdout);
}

#[test]
fn cli_pkg_errors_exit_1() {
    let root = TempDir::new("err");
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    let registry = root.join("registry");

    // add without a manifest
    let o = pkg_in(&app, &registry, &["add", "ghost"]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("pkg:"), "{}", o.stderr);

    // unknown package after init
    let o = pkg_in(&app, &registry, &["init"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    let o = pkg_in(&app, &registry, &["add", "ghost"]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("not found"), "{}", o.stderr);

    // unknown command and missing subcommand
    let o = pkg_in(&app, &registry, &["frobnicate"]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("unknown command"), "{}", o.stderr);
    let o = pkg_in(&app, &registry, &[]);
    assert_eq!(o.code, 1);

    // help is a success
    let o = pkg_in(&app, &registry, &["help"]);
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("usage:"), "{}", o.stdout);
}
