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

// ---------------------------------------------------------------------------
// Git dependency sources (local bare repository fixtures, offline)
// ---------------------------------------------------------------------------

/// Run `nova pkg <args>` with `NOVA_GIT_CACHE` pointed at a scratch cache.
fn pkg_git(cwd: &Path, registry: &Path, cache: &Path, args: &[&str]) -> Out {
    let out = Command::new(EXE)
        .arg("pkg")
        .args(args)
        .current_dir(cwd)
        .env("NOVA_REGISTRY", registry)
        .env("NOVA_GIT_CACHE", cache)
        .output()
        .expect("spawn nova");
    Out {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// Run a git command in `cwd` with isolated, deterministic config.
fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-c")
        .arg("core.autocrlf=false")
        .arg("-c")
        .arg("user.name=Nova Test")
        .arg("-c")
        .arg("user.email=nova@example.invalid")
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("init.defaultBranch=main")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn file_url(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    format!("file:///{}", s.trim_start_matches('/'))
}

struct GitRepo {
    bare: PathBuf,
    url: String,
    commit_a: String,
    commit_b: String,
    commit_feat: String,
}

/// Three-commit fixture published as a bare repo:
/// `v1.0.0` (0.1.0, marker "a") -> main `v2.0.0` (0.2.0, "b"), plus branch
/// `feat` (0.3.0, "feat") branched off main.
fn build_git_repo(root: &Path) -> GitRepo {
    let work = root.join("gdep-work");
    fs::create_dir_all(&work).unwrap();
    write(
        &work.join("nova.toml"),
        "[package]\nname = \"gdep\"\nversion = \"0.1.0\"\n",
    );
    write(
        &work.join("src").join("marker.nova"),
        "fn marker() { return \"a\"; }\n",
    );
    git(&work, &["init", "-q", "."]);
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "a"]);
    let commit_a = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["tag", "v1.0.0"]);

    write(
        &work.join("nova.toml"),
        "[package]\nname = \"gdep\"\nversion = \"0.2.0\"\n",
    );
    write(
        &work.join("src").join("marker.nova"),
        "fn marker() { return \"b\"; }\n",
    );
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "b"]);
    let commit_b = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["tag", "v2.0.0"]);

    git(&work, &["checkout", "-q", "-b", "feat"]);
    write(
        &work.join("nova.toml"),
        "[package]\nname = \"gdep\"\nversion = \"0.3.0\"\n",
    );
    write(
        &work.join("src").join("marker.nova"),
        "fn marker() { return \"feat\"; }\n",
    );
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "feat"]);
    let commit_feat = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "main"]);

    let bare = root.join("gdep.git");
    git(
        root,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let url = file_url(&bare);
    GitRepo {
        bare,
        url,
        commit_a,
        commit_b,
        commit_feat,
    }
}

fn marker_of(app: &Path) -> String {
    fs::read_to_string(
        app.join("nova_modules")
            .join("gdep")
            .join("src")
            .join("marker.nova"),
    )
    .expect("read installed marker")
}

#[test]
fn cli_pkg_git_add_refs_lock_and_list() {
    let root = TempDir::new("gitrefs");
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    let registry = root.join("registry");
    let cache = root.join("gitcache");
    assert_eq!(pkg_git(&app, &registry, &cache, &["init"]).code, 0);
    let repo = build_git_repo(&root.path);

    // Tag ref: file:// URL#v1.0.0.
    let spec = format!("{}#v1.0.0", repo.url);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("added gdep 0.1.0"), "{}", o.stdout);
    assert!(o.stdout.contains(&repo.commit_a), "{}", o.stdout);
    assert!(marker_of(&app).contains("\"a\""));
    let manifest = fs::read_to_string(app.join("nova.toml")).unwrap();
    assert!(
        manifest.contains(&format!("gdep = \"git+{}#v1.0.0\"", repo.url)),
        "{}",
        manifest
    );
    let lock = fs::read_to_string(app.join("nova.lock")).unwrap();
    assert!(lock.contains(&format!("git = \"{}\"", repo.url)), "{}", lock);
    assert!(
        lock.contains(&format!("commit = \"{}\"", repo.commit_a)),
        "{}",
        lock
    );
    assert!(lock.contains("name = \"gdep\""), "{}", lock);
    assert!(lock.contains("version = \"0.1.0\""), "{}", lock);
    let o = pkg_git(&app, &registry, &cache, &["list"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(
        o.stdout.contains(&format!(
            "gdep 0.1.0 installed (git {}@{})",
            repo.url, repo.commit_a
        )),
        "{}",
        o.stdout
    );

    // Branch ref: #feat.
    let spec = format!("{}#feat", repo.url);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("added gdep 0.3.0"), "{}", o.stdout);
    assert!(marker_of(&app).contains("feat"));
    let lock = fs::read_to_string(app.join("nova.lock")).unwrap();
    assert!(
        lock.contains(&format!("commit = \"{}\"", repo.commit_feat)),
        "{}",
        lock
    );

    // Explicit commit ref with git+ prefix.
    let spec = format!("git+{}#{}", repo.url, repo.commit_a);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("added gdep 0.1.0"), "{}", o.stdout);
    assert!(marker_of(&app).contains("\"a\""));
    let lock = fs::read_to_string(app.join("nova.lock")).unwrap();
    assert!(
        lock.contains(&format!("commit = \"{}\"", repo.commit_a)),
        "{}",
        lock
    );

    // No ref: git+ URL tracks the remote default branch (main -> commit_b).
    let spec = format!("git+{}", repo.url);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("added gdep 0.2.0"), "{}", o.stdout);
    assert!(marker_of(&app).contains("\"b\""));
    let lock = fs::read_to_string(app.join("nova.lock")).unwrap();
    assert!(
        lock.contains(&format!("commit = \"{}\"", repo.commit_b)),
        "{}",
        lock
    );
    assert!(lock.contains(&format!("git = \"{}\"", repo.url)), "{}", lock);
    let manifest = fs::read_to_string(app.join("nova.toml")).unwrap();
    assert!(
        manifest.contains(&format!("gdep = \"git+{}\"", repo.url)),
        "{}",
        manifest
    );

    // The clone cache lives under NOVA_GIT_CACHE.
    let cache_entries: Vec<String> = fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        cache_entries.iter().any(|n| n.starts_with("gdep-")),
        "{:?}",
        cache_entries
    );

    // remove drops manifest, lock and modules for git deps too.
    let o = pkg_git(&app, &registry, &cache, &["remove", "gdep"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(!app.join("nova_modules").join("gdep").exists());
    assert!(!fs::read_to_string(app.join("nova.toml"))
        .unwrap()
        .contains("gdep"));
    assert!(!fs::read_to_string(app.join("nova.lock"))
        .unwrap()
        .contains("gdep"));
}

#[test]
fn cli_pkg_git_install_from_cache_and_lock_verification() {
    let root = TempDir::new("gitinstall");
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    let registry = root.join("registry");
    let cache = root.join("gitcache");
    assert_eq!(pkg_git(&app, &registry, &cache, &["init"]).code, 0);
    let repo = build_git_repo(&root.path);
    let spec = format!("{}#v1.0.0", repo.url);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);

    // Wipe modules AND the remote: install must succeed from the git cache.
    fs::remove_dir_all(app.join("nova_modules")).unwrap();
    fs::remove_dir_all(&repo.bare).unwrap();
    let o = pkg_git(&app, &registry, &cache, &["list"]);
    assert!(o.stdout.contains("gdep 0.1.0 missing"), "{}", o.stdout);
    let o = pkg_git(&app, &registry, &cache, &["install"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("installed 1 package"), "{}", o.stdout);
    assert!(marker_of(&app).contains("\"a\""));

    // Tampered lock commit (commit that does not exist) fails with pkg: error.
    let lock_path = app.join("nova.lock");
    let lock = fs::read_to_string(&lock_path).unwrap();
    let bad = lock.replace(&repo.commit_a, &"0".repeat(40));
    assert_ne!(lock, bad);
    fs::write(&lock_path, &bad).unwrap();
    fs::remove_dir_all(app.join("nova_modules")).unwrap();
    let o = pkg_git(&app, &registry, &cache, &["install"]);
    assert_eq!(o.code, 1, "stdout: {}", o.stdout);
    assert!(o.stderr.contains("pkg:"), "{}", o.stderr);
    assert!(o.stderr.contains("commit mismatch"), "{}", o.stderr);
    assert!(!app.join("nova_modules").join("gdep").exists());

    // Tampered lock commit pointing at another real commit is also rejected
    // (manifest/checksum no longer match the locked tree).
    let bad_other = lock.replace(&repo.commit_a, &repo.commit_b);
    fs::write(&lock_path, &bad_other).unwrap();
    let o = pkg_git(&app, &registry, &cache, &["install"]);
    assert_eq!(o.code, 1, "stdout: {}", o.stdout);
    assert!(o.stderr.contains("pkg:"), "{}", o.stderr);
    assert!(o.stderr.contains("mismatch"), "{}", o.stderr);
    assert!(!app.join("nova_modules").join("gdep").exists());

    // Restoring the lock makes install work again from the cache.
    fs::write(&lock_path, &lock).unwrap();
    let o = pkg_git(&app, &registry, &cache, &["install"]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(marker_of(&app).contains("\"a\""));
}

#[test]
fn cli_pkg_git_bare_path_and_clean_errors() {
    let root = TempDir::new("gitbare");
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    let registry = root.join("registry");
    let cache = root.join("gitcache");
    assert_eq!(pkg_git(&app, &registry, &cache, &["init"]).code, 0);
    let repo = build_git_repo(&root.path);

    // A plain path to a bare repository is accepted as a git source.
    let o = pkg_git(&app, &registry, &cache, &["add", repo.bare.to_str().unwrap()]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.contains("added gdep 0.2.0"), "{}", o.stdout);
    let lock = fs::read_to_string(app.join("nova.lock")).unwrap();
    assert!(lock.contains("git = \"file:///"), "{}", lock);
    assert!(
        lock.contains(&format!("commit = \"{}\"", repo.commit_b)),
        "{}",
        lock
    );
    let o = pkg_git(&app, &registry, &cache, &["list"]);
    assert!(
        o.stdout
            .contains(&format!("gdep 0.2.0 installed (git file:///")),
        "{}",
        o.stdout
    );
    let manifest_before = fs::read_to_string(app.join("nova.toml")).unwrap();
    let lock_before = lock.clone();

    // Unknown ref -> clean pkg: error.
    let spec = format!("{}#no-such-ref", repo.url);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 1, "stdout: {}", o.stdout);
    assert!(o.stderr.contains("pkg:"), "{}", o.stderr);
    assert!(
        o.stderr.contains("unknown git ref 'no-such-ref'"),
        "{}",
        o.stderr
    );

    // Option-looking ref is rejected before git sees it.
    let spec = format!("{}#--upload-pack=evil", repo.url);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("pkg: invalid git ref"), "{}", o.stderr);

    // Bad URL -> clean single-line pkg: error.
    let missing = root.join("missing.git");
    let spec = file_url(&missing);
    let o = pkg_git(&app, &registry, &cache, &["add", &spec]);
    assert_eq!(o.code, 1, "stdout: {}", o.stdout);
    assert!(o.stderr.starts_with("pkg: "), "{}", o.stderr);
    assert!(
        o.stderr.contains("cannot clone git repository"),
        "{}",
        o.stderr
    );
    assert_eq!(o.stderr.trim().lines().count(), 1, "{}", o.stderr);

    // Malformed git spec.
    let o = pkg_git(&app, &registry, &cache, &["add", "git+not-a-url"]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("pkg: invalid git URL"), "{}", o.stderr);

    // Failed adds left the existing dependency untouched.
    assert_eq!(
        fs::read_to_string(app.join("nova.toml")).unwrap(),
        manifest_before
    );
    assert_eq!(
        fs::read_to_string(app.join("nova.lock")).unwrap(),
        lock_before
    );
}

#[test]
fn cli_pkg_git_requires_root_manifest_and_valid_lock() {
    let root = TempDir::new("gitnomani");
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    let registry = root.join("registry");
    let cache = root.join("gitcache");
    assert_eq!(pkg_git(&app, &registry, &cache, &["init"]).code, 0);

    // Repository without nova.toml at its root is rejected.
    let work = root.join("nomanifest-work");
    fs::create_dir_all(&work).unwrap();
    write(&work.join("lib.nova"), "fn x() { return 1; }\n");
    git(&work, &["init", "-q", "."]);
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "init"]);
    let bare = root.join("nomanifest.git");
    git(
        &root.path,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let o = pkg_git(&app, &registry, &cache, &["add", &file_url(&bare)]);
    assert_eq!(o.code, 1, "stdout: {}", o.stdout);
    assert!(o.stderr.contains("pkg:"), "{}", o.stderr);
    assert!(
        o.stderr.contains("has no nova.toml at its root"),
        "{}",
        o.stderr
    );
    assert!(!app.join("nova_modules").exists());

    // Lockfile git entries are validated before cloning/copying.
    let lock = app.join("nova.lock");
    write(
        &lock,
        "[[package]]\nname = \"gdep\"\nversion = \"0.1.0\"\nsha256 = \"\"\n\
         git = \"https://example.invalid/gdep\"\ncommit = \"not-a-sha\"\n",
    );
    let o = pkg_git(&app, &registry, &cache, &["install"]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("pkg:"), "{}", o.stderr);
    assert!(o.stderr.contains("invalid git commit"), "{}", o.stderr);

    write(
        &lock,
        "[[package]]\nname = \"gdep\"\nversion = \"0.1.0\"\nsha256 = \"\"\n\
         git = \"https://example.invalid/gdep\"\n",
    );
    let o = pkg_git(&app, &registry, &cache, &["install"]);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("has 'git' without 'commit'"), "{}", o.stderr);

    write(
        &lock,
        "[[package]]\nname = \"gdep\"\nversion = \"0.1.0\"\nsha256 = \"\"\n\
         commit = \"0123456789abcdef0123456789abcdef01234567\"\n",
    );
    let o = pkg_git(&app, &registry, &cache, &["install"]);
    assert_eq!(o.code, 1);
    assert!(
        o.stderr.contains("has 'commit' without 'git'"),
        "{}",
        o.stderr
    );
}
