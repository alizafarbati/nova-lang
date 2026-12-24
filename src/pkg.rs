//! `nova pkg` - the package manager MVP.
//!
//! Zero dependencies: the manifest / lockfile format is a small hand-rolled
//! TOML subset (tables, array-of-tables, `key = "string"` pairs; every other
//! line is preserved verbatim) and the checksums use a local SHA-256
//! implementation (FIPS 180-4).
//!
//! # Commands
//!
//! ```text
//! nova pkg init                    create nova.toml in the current directory
//! nova pkg add <name[@ver]|path|git-url[#ref]>
//!                                  add a dependency (registry, local dir, git)
//! nova pkg remove <name>           drop a dependency
//! nova pkg list                    show the declared dependencies
//! nova pkg install                restore every dependency recorded in nova.lock
//! nova pkg publish <dir>          publish a package directory to the local registry
//! nova pkg search [substr]        list packages in the local registry
//! ```
//!
//! # Git dependencies
//!
//! `add` accepts a git URL (`https://`, `http://`, `ssh://`, `git://`,
//! `file://`, an scp-style `git@host:org/repo`, or a bare repository
//! directory) with an optional `#<ref>` (tag, branch or commit), with or
//! without a leading `git+`:
//!
//! ```text
//! nova pkg add https://example.com/org/lib
//! nova pkg add git+https://example.com/org/lib#v1.2.0
//! nova pkg add file:///C:/repos/lib.git#main
//! ```
//!
//! The repository is cloned (or fetched when already cached) to
//! `~/.nova/git/<name>-<hash>` (override the root with `NOVA_GIT_CACHE`),
//! the ref is resolved to a commit and checked out; `nova.toml` must live at
//! the repository root. `git` from `PATH` does the network and object work -
//! it is required only for git dependencies. The manifest records
//! `name = "git+<url>[#<ref>]"` and `nova.lock` records `git = "<url>"` plus
//! the resolved `commit = "<sha>"`; `install` checks out that exact commit
//! again and fails if the checkout does not match the lock.
//!
//! `nova pkg` is a CLI tool, not sandboxed program code: like the registry
//! commands it ignores `NOVA_SANDBOX` (git clone/fetch is network access).
//!
//!
//! # Registry layout
//!
//! The local registry lives at `%USERPROFILE%\.nova\registry` (Windows) /
//! `$HOME/.nova/registry` elsewhere, overridable with `NOVA_REGISTRY`:
//!
//! ```text
//! <registry>/<name>/<version>/     nova.toml + src/ or *.nova files
//! ```
//!
//! # Project layout
//!
//! ```text
//! nova.toml          manifest ([package] name/version, [dependencies])
//! nova.lock          lockfile ([[package]] name/version/sha256)
//! nova_modules/<name>/  installed package copies
//! ```
//!
//! `nova.toml`:
//!
//! ```toml
//! [package]
//! name = "app"
//! version = "0.1.0"
//!
//! [dependencies]
//! greet = "0.2.0"
//! ```
//!
//! `nova.lock`:
//!
//! ```toml
//! [[package]]
//! name = "greet"
//! version = "0.2.0"
//! sha256 = "<digest>"
//! ```
//!
//! Git-sourced packages add `git = "<url>"` and `commit = "<full sha>"` to
//! their `[[package]]` entry (`sha256` still covers the checked-out tree
//! copied into `nova_modules/`, excluding `.git`, `nova.lock` and
//! `nova_modules`). A lockfile entry with `git` but an invalid or missing
//! `commit` is rejected before anything is cloned or copied.
//!
//! The digest is SHA-256 over one `"<rel/path> <sha256-of-file>\n"` line per
//! file, sorted by relative path (so it is stable across machines and only
//! depends on file names and contents).
//!
//! Errors print as `pkg: <reason>` on stderr and exit 1; success exits 0.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MANIFEST: &str = "nova.toml";
const LOCKFILE: &str = "nova.lock";
const MODULES_DIR: &str = "nova_modules";
const DEFAULT_VERSION: &str = "0.1.0";

const USAGE: &str = "\
usage: nova pkg <command> [args]

commands:
  init                     create nova.toml in the current directory
  add <name[@ver]|path|git-url[#ref]>
                           add a dependency (registry name, local package dir,
                           or git URL with optional #tag/#branch/#commit)
  remove <name>            drop a dependency
  list                     show the declared dependencies
  install                  restore every dependency recorded in nova.lock
  publish <dir>            publish a package directory to the local registry
  search [substr]          list packages in the local registry";

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Working context: the project directory (manifest, lockfile, modules) and
/// the registry root.
struct Pkg {
    project: PathBuf,
    registry: PathBuf,
}

impl Pkg {
    fn from_env() -> Result<Pkg, String> {
        let project = env::current_dir()
            .map_err(|e| format!("cannot determine the current directory: {}", e))?;
        Ok(Pkg {
            project,
            registry: registry_root(),
        })
    }
}

/// `NOVA_REGISTRY` when set, else `<home>/.nova/registry`.
fn registry_root() -> PathBuf {
    if let Some(dir) = env::var_os("NOVA_REGISTRY") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    home_dir().join(".nova").join("registry")
}

fn home_dir() -> PathBuf {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `NOVA_GIT_CACHE` when set, else `<home>/.nova/git`.
fn git_cache_root() -> PathBuf {
    if let Some(dir) = env::var_os("NOVA_GIT_CACHE") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    home_dir().join(".nova").join("git")
}

/// Entry point for `nova pkg <command> ...`. Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let pkg = match Pkg::from_env() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pkg: {}", e);
            return 1;
        }
    };
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("{}", USAGE);
        return 1;
    };
    let rest = &args[1..];
    let result = match cmd {
        "init" => no_arg(rest, "init").and_then(|()| cmd_init(&pkg)),
        "add" => one_arg(rest, "add <name[@ver]|path|git-url[#ref]>").and_then(|a| cmd_add(&pkg, a)),
        "remove" => one_arg(rest, "remove <name>").and_then(|a| cmd_remove(&pkg, a)),
        "list" => no_arg(rest, "list").and_then(|()| cmd_list(&pkg)),
        "install" => no_arg(rest, "install").and_then(|()| cmd_install(&pkg)),
        "publish" => one_arg(rest, "publish <dir>").and_then(|a| cmd_publish(&pkg, a)),
        "search" => search_arg(rest).and_then(|s| cmd_search(&pkg, s)),
        "help" | "--help" | "-h" => {
            println!("{}", USAGE);
            return 0;
        }
        other => {
            eprintln!("pkg: unknown command '{}'", other);
            eprintln!("{}", USAGE);
            return 1;
        }
    };
    match result {
        Ok(msg) => {
            for line in msg.lines() {
                println!("{}", line);
            }
            0
        }
        Err(e) => {
            if e.starts_with("usage:") {
                eprintln!("{}", e);
            } else {
                eprintln!("pkg: {}", e);
            }
            1
        }
    }
}

fn no_arg(rest: &[String], cmd: &str) -> Result<(), String> {
    if rest.is_empty() {
        Ok(())
    } else {
        Err(format!("usage: nova pkg {}", cmd))
    }
}

fn one_arg<'a>(rest: &'a [String], usage: &str) -> Result<&'a str, String> {
    match rest {
        [a] => Ok(a),
        _ => Err(format!("usage: nova pkg {}", usage)),
    }
}

fn search_arg(rest: &[String]) -> Result<Option<&str>, String> {
    match rest {
        [] => Ok(None),
        [a] => Ok(Some(a)),
        _ => Err("usage: nova pkg search [substr]".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// `nova pkg init` - write a fresh `nova.toml` with the directory name as the
/// package name and version `0.1.0`.
fn cmd_init(p: &Pkg) -> Result<String, String> {
    let path = p.project.join(MANIFEST);
    if path.exists() {
        return Err(format!(
            "{} already exists in '{}'",
            MANIFEST,
            p.project.display()
        ));
    }
    let name = sanitize_name(
        p.project
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("nova_package"),
    );
    let mut doc = TomlDoc::default();
    set_str(&mut doc, "package", "name", &name);
    set_str(&mut doc, "package", "version", DEFAULT_VERSION);
    write_doc(&path, &doc)?;
    Ok(format!(
        "pkg: initialized '{}' {} in {}",
        name,
        DEFAULT_VERSION,
        path.display()
    ))
}

/// `nova pkg add <name[@ver]|path|git-url[#ref]>` - copy a package (registry,
/// local dir or git checkout) into `nova_modules/<name>/` and record it in
/// `nova.toml` + `nova.lock`.
fn cmd_add(p: &Pkg, spec: &str) -> Result<String, String> {
    let mut doc = require_manifest(&p.project)?;
    let resolved = resolve_spec(p, spec)?;
    let dest = p.project.join(MODULES_DIR).join(&resolved.name);
    let same = fs::canonicalize(&resolved.src).ok() == fs::canonicalize(&dest).ok() && dest.exists();
    if !same {
        replace_dir(&resolved.src, &dest, &[MODULES_DIR, LOCKFILE, ".git"])?;
    }
    let dep_value = match &resolved.git {
        Some(g) => g.manifest_value(),
        None => resolved.version.clone(),
    };
    set_str(&mut doc, "dependencies", &resolved.name, &dep_value);
    write_doc(&p.project.join(MANIFEST), &doc)?;
    let digest = dir_digest(&dest)?;
    let mut lock = read_lock_or_empty(&p.project);
    let (git, commit) = match &resolved.git {
        Some(g) => (g.url.clone(), g.commit.clone()),
        None => (String::new(), String::new()),
    };
    upsert(
        &mut lock,
        LockEntry {
            name: resolved.name.clone(),
            version: resolved.version.clone(),
            sha256: digest,
            git,
            commit,
        },
    );
    write_lock(&p.project, &lock)?;
    Ok(match &resolved.git {
        Some(g) => format!(
            "pkg: added {} {} (git {}@{})",
            resolved.name, resolved.version, g.url, g.commit
        ),
        None => format!("pkg: added {} {}", resolved.name, resolved.version),
    })
}

/// `nova pkg remove <name>` - drop the dependency from the manifest, the
/// lockfile and `nova_modules/`.
fn cmd_remove(p: &Pkg, name: &str) -> Result<String, String> {
    if !valid_name(name) {
        return Err(format!("invalid package name '{}'", name));
    }
    let mut doc = require_manifest(&p.project)?;
    let mut lock = read_lock_or_empty(&p.project);
    let had_manifest = remove_key(&mut doc, "dependencies", name);
    let before = lock.len();
    lock.retain(|e| e.name != name);
    let had_lock = lock.len() != before;
    let dest = p.project.join(MODULES_DIR).join(name);
    let had_dir = dest.exists();
    if !had_manifest && !had_lock && !had_dir {
        return Err(format!("'{}' is not a dependency", name));
    }
    if had_dir {
        fs::remove_dir_all(&dest)
            .map_err(|e| format!("cannot remove '{}': {}", dest.display(), e))?;
    }
    if had_manifest {
        write_doc(&p.project.join(MANIFEST), &doc)?;
    }
    if had_lock {
        write_lock(&p.project, &lock)?;
    }
    Ok(format!("pkg: removed {}", name))
}

/// `nova pkg list` - one `name version state (source)` line per declared
/// dependency, sorted by name. The source is `registry` for registry/local
/// packages and `git <url>@<commit>` for git dependencies.
fn cmd_list(p: &Pkg) -> Result<String, String> {
    let doc = require_manifest(&p.project)?;
    let deps = dependencies(&doc);
    if deps.is_empty() {
        return Ok("pkg: no dependencies".to_string());
    }
    let lock = read_lock_or_empty(&p.project);
    let mut lines = Vec::with_capacity(deps.len());
    for (name, value) in deps {
        let installed = p.project.join(MODULES_DIR).join(&name).is_dir();
        let state = if installed { "installed" } else { "missing" };
        let entry = lock.iter().find(|e| e.name == name);
        let line = match parse_git_spec(&value) {
            Ok(Some(gs)) => {
                let version = entry.map(|e| e.version.as_str()).unwrap_or("?");
                let commit = entry
                    .map(|e| e.commit.as_str())
                    .filter(|c| !c.is_empty())
                    .unwrap_or("unlocked");
                format!(
                    "{} {} {} (git {}@{})",
                    name, version, state, gs.url, commit
                )
            }
            _ => format!("{} {} {} (registry)", name, value, state),
        };
        lines.push(line);
    }
    Ok(lines.join("\n"))
}

/// `nova pkg install` - restore every lockfile entry into `nova_modules/`:
/// registry entries from the local registry (checksum verified), git entries
/// from a checkout of the locked commit (commit and checksum verified).
fn cmd_install(p: &Pkg) -> Result<String, String> {
    let lock = read_lock(&p.project)?;
    if lock.is_empty() {
        return Ok("pkg: nothing to install".to_string());
    }
    let mut count = 0usize;
    let skip: &[&str] = &[MODULES_DIR, LOCKFILE, ".git"];
    for entry in &lock {
        if !entry.git.is_empty() {
            install_git_entry(p, entry)?;
            count += 1;
            continue;
        }
        let src = p.registry.join(&entry.name).join(&entry.version);
        if !src.is_dir() {
            return Err(format!(
                "'{}' {} not found in registry ({})",
                entry.name,
                entry.version,
                src.display()
            ));
        }
        let dest = p.project.join(MODULES_DIR).join(&entry.name);
        // Check the registry copy's digest before removing anything from the
        // project. A skip-listed top-level entry (nova_modules, nova.lock,
        // .git) is dropped by the copy, so its digest is only comparable after
        // the copy; in every other case a mismatch aborts without touching
        // the destination.
        if !entry.sha256.is_empty() {
            let src_digest = dir_digest(&src)?;
            if src_digest != entry.sha256 && !has_skipped_entry(&src, skip) {
                return Err(format!(
                    "checksum mismatch for '{}' {} (lock {}, got {})",
                    entry.name, entry.version, entry.sha256, src_digest
                ));
            }
        }
        replace_dir(&src, &dest, skip)?;
        let got = dir_digest(&dest)?;
        if !entry.sha256.is_empty() && got != entry.sha256 {
            let _ = fs::remove_dir_all(&dest);
            return Err(format!(
                "checksum mismatch for '{}' {} (lock {}, got {})",
                entry.name, entry.version, entry.sha256, got
            ));
        }
        count += 1;
    }
    Ok(format!("pkg: installed {} package(s)", count))
}

/// Restore one git lockfile entry: clone/fetch the cached repository, check
/// out exactly the locked commit, verify HEAD and the package manifest, then
/// copy into `nova_modules/<name>` and verify the recorded tree digest.
fn install_git_entry(p: &Pkg, entry: &LockEntry) -> Result<(), String> {
    let (dir, fetch_err) = ensure_git_cache(&entry.git)?;
    let checkout = checkout_commit(&dir, &entry.commit).and_then(|()| git_head(&dir));
    let head = match checkout {
        Ok(h) => h,
        Err(e) => {
            let detail = match fetch_err {
                Some(fe) => format!("{}; fetch failed: {}", e, fe),
                None => e,
            };
            return Err(format!(
                "git commit mismatch for '{}' {}: locked commit {} in '{}' cannot be checked out ({})",
                entry.name, entry.version, entry.commit, entry.git, detail
            ));
        }
    };
    if !head.eq_ignore_ascii_case(&entry.commit) {
        return Err(format!(
            "git commit mismatch for '{}' {}: lock {}, got {}",
            entry.name, entry.version, entry.commit, head
        ));
    }
    let manifest = dir.join(MANIFEST);
    if !manifest.is_file() {
        return Err(format!(
            "git repository '{}' at {} has no {} at its root",
            entry.git, entry.commit, MANIFEST
        ));
    }
    let doc = read_doc(&manifest)?;
    let (name, version) = checked_manifest_id(&doc, &manifest)?;
    if name != entry.name || version != entry.version {
        return Err(format!(
            "git package mismatch for '{}' at {}: lock expects {} {}, repository has {} {}",
            entry.git, entry.commit, entry.name, entry.version, name, version
        ));
    }
    let dest = p.project.join(MODULES_DIR).join(&entry.name);
    replace_dir(&dir, &dest, &[MODULES_DIR, LOCKFILE, ".git"])?;
    if !entry.sha256.is_empty() {
        let got = dir_digest(&dest)?;
        if got != entry.sha256 {
            let _ = fs::remove_dir_all(&dest);
            return Err(format!(
                "checksum mismatch for '{}' {} (lock {}, got {})",
                entry.name, entry.version, entry.sha256, got
            ));
        }
    }
    Ok(())
}

/// True when `src` has a top-level entry that `copy_dir` would skip.
fn has_skipped_entry(src: &Path, skip: &[&str]) -> bool {
    fs::read_dir(src)
        .map(|rd| {
            rd.flatten().any(|e| {
                e.file_name()
                    .to_str()
                    .map(|n| skip.contains(&n))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// `nova pkg publish <dir>` - copy a package directory into
/// `<registry>/<name>/<version>/`. Re-publishing an existing version fails.
fn cmd_publish(p: &Pkg, arg: &str) -> Result<String, String> {
    let dir = PathBuf::from(arg);
    if !dir.is_dir() {
        return Err(format!("'{}' is not a directory", arg));
    }
    let manifest = dir.join(MANIFEST);
    if !manifest.is_file() {
        return Err(format!("no {} in '{}'", MANIFEST, dir.display()));
    }
    let doc = read_doc(&manifest)?;
    let (name, version) = checked_manifest_id(&doc, &manifest)?;
    let dst = p.registry.join(&name).join(&version);
    if dst.exists() {
        return Err(format!("'{}' {} is already published", name, version));
    }
    replace_dir(&dir, &dst, &[MODULES_DIR, LOCKFILE, ".git"])?;
    Ok(format!(
        "pkg: published {} {} to {}",
        name,
        version,
        dst.display()
    ))
}

/// `nova pkg search [substr]` - every registry package whose `name version`
/// line contains `substr` (all packages when omitted), sorted.
fn cmd_search(p: &Pkg, substr: Option<&str>) -> Result<String, String> {
    let mut rows: Vec<(String, String)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&p.registry) {
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(vd) = fs::read_dir(&path) else { continue };
            for v in vd.flatten() {
                let vp = v.path();
                if !vp.is_dir() {
                    continue;
                }
                if let Some(ver) = vp.file_name().and_then(|n| n.to_str()) {
                    let line = format!("{} {}", name, ver);
                    if substr.map_or(true, |s| line.contains(s)) {
                        rows.push((name.to_string(), ver.to_string()));
                    }
                }
            }
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| version_cmp(&a.1, &b.1)));
    if rows.is_empty() {
        return Ok(match substr {
            Some(s) => format!("pkg: no packages matching '{}'", s),
            None => "pkg: registry is empty".to_string(),
        });
    }
    Ok(rows
        .iter()
        .map(|(n, v)| format!("{} {}", n, v))
        .collect::<Vec<_>>()
        .join("\n"))
}

// ---------------------------------------------------------------------------
// Spec resolution
// ---------------------------------------------------------------------------

/// A resolved dependency: identity, the directory to copy from, and git
/// provenance when it came from a git repository.
struct ResolvedDep {
    name: String,
    version: String,
    src: PathBuf,
    git: Option<GitSource>,
}

#[derive(Clone, Debug)]
struct GitSource {
    url: String,
    git_ref: Option<String>,
    commit: String,
}

impl GitSource {
    /// Manifest value recorded for a git dependency.
    fn manifest_value(&self) -> String {
        match &self.git_ref {
            Some(r) => format!("git+{}#{}", self.url, r),
            None => format!("git+{}", self.url),
        }
    }
}

/// A parsed git dependency spec: URL (without `git+` / `#ref`) and optional ref.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GitSpec {
    url: String,
    git_ref: Option<String>,
}

/// Resolve an `add` argument to a [`ResolvedDep`].
///
/// A git URL (`https://`, `http://`, `ssh://`, `git://`, `file://`, scp-like
/// `git@host:org/repo`, or `git+` prefixed, with optional `#<ref>`) is cloned
/// into the git cache and checked out at the resolved commit. An existing
/// directory is a local package: its `nova.toml` supplies the name/version
/// (bare `*.nova` dirs fall back to the directory name and `0.1.0`, while a
/// bare git repository directory is treated as a git source). Anything else
/// is `name[@ver]` looked up in the registry; without a version the highest
/// published one is picked.
fn resolve_spec(p: &Pkg, spec: &str) -> Result<ResolvedDep, String> {
    if let Some(gs) = parse_git_spec(spec)? {
        return resolve_git(gs);
    }
    let local = PathBuf::from(spec);
    if local.is_dir() {
        let manifest = local.join(MANIFEST);
        if manifest.is_file() {
            let doc = read_doc(&manifest)?;
            let (name, version) = checked_manifest_id(&doc, &manifest)?;
            return Ok(ResolvedDep {
                name,
                version,
                src: local,
                git: None,
            });
        }
        if is_bare_git_repo(&local) {
            return resolve_git(GitSpec {
                url: path_to_file_url(&local),
                git_ref: None,
            });
        }
        let name = local
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .ok_or_else(|| format!("cannot derive a package name from '{}'", spec))?;
        if !valid_name(&name) {
            return Err(format!("invalid package name '{}'", name));
        }
        return Ok(ResolvedDep {
            name,
            version: DEFAULT_VERSION.to_string(),
            src: local,
            git: None,
        });
    }
    if local.exists() {
        return Err(format!("'{}' is not a package directory", spec));
    }

    let (name, want) = match spec.split_once('@') {
        Some((n, v)) => (n, Some(v)),
        None => (spec, None),
    };
    if !valid_name(name) {
        return Err(format!("invalid package name '{}'", name));
    }
    if let Some(v) = want {
        if v.is_empty() {
            return Err(format!("empty version in '{}'", spec));
        }
        if !valid_name(v) {
            return Err(format!("invalid package version '{}'", v));
        }
    }
    let name_dir = p.registry.join(name);
    if !name_dir.is_dir() {
        return Err(format!(
            "'{}' not found in registry ({})",
            name,
            name_dir.display()
        ));
    }
    let version = match want {
        Some(v) => {
            if !name_dir.join(v).is_dir() {
                return Err(format!("'{}' {} not found in registry", name, v));
            }
            v.to_string()
        }
        None => {
            let mut versions = version_dirs(&name_dir)?;
            versions.sort_by(|a, b| version_cmp(a, b));
            versions
                .pop()
                .ok_or_else(|| format!("'{}' has no published versions", name))?
        }
    };
    Ok(ResolvedDep {
        name: name.to_string(),
        src: name_dir.join(&version),
        version,
        git: None,
    })
}

// ---------------------------------------------------------------------------
// Git dependency sources
// ---------------------------------------------------------------------------

/// Recognize a git dependency spec. Returns `Ok(None)` when the spec is not a
/// git URL (normal registry / local specs), and an error for malformed git
/// specs so a typo does not silently fall through to the registry.
fn parse_git_spec(spec: &str) -> Result<Option<GitSpec>, String> {
    let (body, raw_ref) = match spec.split_once('#') {
        Some((b, r)) => (b, Some(r)),
        None => (spec, None),
    };
    let (url, forced) = match body.strip_prefix("git+") {
        Some(rest) => (rest, true),
        None => (body, false),
    };
    if !forced && !has_git_scheme(url) {
        return Ok(None);
    }
    if !valid_git_url(url) {
        return Err(format!("invalid git URL '{}'", spec));
    }
    let git_ref = match raw_ref {
        Some("") => return Err(format!("empty git ref in '{}'", spec)),
        Some(r) => {
            if !valid_git_ref(r) {
                return Err(format!("invalid git ref '{}'", r));
            }
            Some(r.to_string())
        }
        None => None,
    };
    Ok(Some(GitSpec {
        url: url.to_string(),
        git_ref,
    }))
}

fn has_git_scheme(url: &str) -> bool {
    url.starts_with("https://")
        || url.starts_with("http://")
        || url.starts_with("ssh://")
        || url.starts_with("git://")
        || url.starts_with("file://")
        || is_scp_git_url(url)
}

/// `git@host:org/repo` (scp-like, no scheme).
fn is_scp_git_url(url: &str) -> bool {
    match url.split_once(':') {
        Some((host, path)) => {
            !host.is_empty()
                && host.contains('@')
                && !host.contains('/')
                && !host.contains('\\')
                && !path.is_empty()
        }
        None => false,
    }
}

fn valid_git_url(url: &str) -> bool {
    !url.is_empty()
        && !url.starts_with('-')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && has_git_scheme(url)
}

fn valid_git_ref(r: &str) -> bool {
    if r.is_empty()
        || r.len() > 255
        || r.starts_with('-')
        || r.starts_with('/')
        || r.starts_with('.')
        || r.ends_with('/')
        || r.ends_with('.')
        || r.contains("..")
        || r.contains("//")
        || r.contains("@{")
    {
        return false;
    }
    r.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '+'))
}

/// A full SHA-1 (40 hex) or SHA-256 (64 hex) commit id.
fn valid_git_commit(c: &str) -> bool {
    (c.len() == 40 || c.len() == 64) && c.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A bare repository directory has `HEAD`, `objects/` and `refs/` at its root.
fn is_bare_git_repo(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

/// `file://` URL for a local directory (bare repository passed as a path).
fn path_to_file_url(path: &Path) -> String {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = canon.to_string_lossy().replace('\\', "/");
    let raw = raw.strip_prefix("//?/").unwrap_or(&raw).to_string();
    let mut enc = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '%' => enc.push_str("%25"),
            ' ' => enc.push_str("%20"),
            '#' => enc.push_str("%23"),
            '?' => enc.push_str("%3F"),
            c => enc.push(c),
        }
    }
    if enc.starts_with('/') {
        format!("file://{}", enc)
    } else {
        format!("file:///{}", enc)
    }
}

/// Cache directory for a git URL: `<cache>/<repo-name>-<first 16 hex of
/// SHA-256(url)>`, where the cache root is `NOVA_GIT_CACHE` or
/// `<home>/.nova/git`.
fn git_cache_dir(url: &str) -> PathBuf {
    let base = url
        .trim_end_matches('/')
        .rsplit(|c| c == '/' || c == ':')
        .next()
        .unwrap_or("repo");
    let base = base.strip_suffix(".git").unwrap_or(base);
    let base = if base.is_empty() {
        "repo".to_string()
    } else {
        sanitize_name(base)
    };
    let hex = to_hex(&sha256_bytes(url.as_bytes()));
    git_cache_root().join(format!("{}-{}", base, &hex[..16]))
}

/// Collapse git's multi-line stderr into one line for `pkg: ...` errors.
fn one_line(text: &str) -> String {
    let joined = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    if joined.is_empty() {
        "git failed".to_string()
    } else {
        joined
    }
}

/// Run `git` (deterministic checkout settings, no interactive prompts) and
/// return trimmed stdout on success or a single-line error with git's stderr.
fn git_run(cwd: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg("core.autocrlf=false")
        .arg("-c")
        .arg("advice.detachedHead=false")
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(dir) = cwd {
        cmd.arg("-C").arg(dir);
    }
    cmd.args(args);
    let out = cmd.output().map_err(|e| {
        format!(
            "cannot run 'git': {} (git is required for git dependencies)",
            e
        )
    })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(one_line(&String::from_utf8_lossy(&out.stderr)))
    }
}

/// `git_run` for ref probes (`rev-parse --verify --quiet`): `None` when the
/// probe fails instead of surfacing stderr.
fn git_try(cwd: &Path, args: &[&str]) -> Option<String> {
    git_run(Some(cwd), args).ok().filter(|s| !s.is_empty())
}

fn git_head(dir: &Path) -> Result<String, String> {
    git_run(Some(dir), &["rev-parse", "HEAD^{commit}"])
}

/// Clone `url` into the cache, or fetch when already cached. A fetch failure
/// on an existing cache is returned as `Some(err)` so callers can still use
/// the cached objects (offline install) and surface the error only when ref
/// resolution itself fails.
fn ensure_git_cache(url: &str) -> Result<(PathBuf, Option<String>), String> {
    let dir = git_cache_dir(url);
    if dir.join(".git").is_dir() {
        let fetch = git_run(
            Some(&dir),
            &["fetch", "--quiet", "--tags", "--force", "--prune", "origin"],
        );
        return Ok((dir, fetch.err()));
    }
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("cannot clear git cache '{}': {}", dir.display(), e))?;
    }
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create git cache '{}': {}", parent.display(), e))?;
    }
    let dir_str = dir
        .to_str()
        .ok_or_else(|| format!("git cache path '{}' is not valid UTF-8", dir.display()))?;
    git_run(None, &["clone", "--quiet", "--", url, dir_str]).map_err(|e| {
        let _ = fs::remove_dir_all(&dir);
        format!("cannot clone git repository '{}': {}", url, e)
    })?;
    Ok((dir, None))
}

/// Resolve a requested tag/branch/commit (or the remote default branch) to a
/// full commit hash in the cached checkout.
fn resolve_git_ref(dir: &Path, want: Option<&str>) -> Result<String, String> {
    match want {
        Some(r) => {
            let candidates = [
                format!("refs/tags/{}^{{commit}}", r),
                format!("refs/remotes/origin/{}^{{commit}}", r),
                format!("{}^{{commit}}", r),
            ];
            for cand in &candidates {
                if let Some(sha) = git_try(dir, &["rev-parse", "--verify", "--quiet", cand]) {
                    if valid_git_commit(&sha) {
                        return Ok(sha.to_ascii_lowercase());
                    }
                }
            }
            if git_run(Some(dir), &["fetch", "--quiet", "origin", r]).is_ok() {
                if let Some(sha) =
                    git_try(dir, &["rev-parse", "--verify", "--quiet", "FETCH_HEAD^{commit}"])
                {
                    if valid_git_commit(&sha) {
                        return Ok(sha.to_ascii_lowercase());
                    }
                }
            }
            Err(format!("unknown git ref '{}'", r))
        }
        None => {
            if let Some(sha) = git_try(dir, &["rev-parse", "--verify", "--quiet", "origin/HEAD^{commit}"]) {
                if valid_git_commit(&sha) {
                    return Ok(sha.to_ascii_lowercase());
                }
            }
            let _ = git_run(Some(dir), &["remote", "set-head", "origin", "--auto"]);
            if let Some(sha) = git_try(dir, &["rev-parse", "--verify", "--quiet", "origin/HEAD^{commit}"]) {
                if valid_git_commit(&sha) {
                    return Ok(sha.to_ascii_lowercase());
                }
            }
            if let Some(sha) = git_try(dir, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) {
                if valid_git_commit(&sha) {
                    return Ok(sha.to_ascii_lowercase());
                }
            }
            Err("cannot determine the repository HEAD".to_string())
        }
    }
}

/// Check out `commit` detached and reset/clean the worktree so the tree that
/// gets copied is exactly the committed tree.
fn checkout_commit(dir: &Path, commit: &str) -> Result<(), String> {
    git_run(
        Some(dir),
        &["checkout", "--quiet", "--detach", "--force", commit],
    )?;
    git_run(Some(dir), &["reset", "--quiet", "--hard", commit])?;
    git_run(Some(dir), &["clean", "--quiet", "-fdx"])?;
    Ok(())
}

/// Resolve a git spec for `nova pkg add`: clone/fetch, resolve ref, check out
/// the commit, and read `nova.toml` from the repository root.
fn resolve_git(gs: GitSpec) -> Result<ResolvedDep, String> {
    let (dir, fetch_err) = ensure_git_cache(&gs.url)?;
    let commit = match resolve_git_ref(&dir, gs.git_ref.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            let detail = match fetch_err {
                Some(fe) => format!("{}; fetch failed: {}", e, fe),
                None => e,
            };
            return Err(format!(
                "cannot resolve git dependency '{}': {}",
                gs.url, detail
            ));
        }
    };
    checkout_commit(&dir, &commit).map_err(|e| {
        format!(
            "cannot check out git commit {} from '{}': {}",
            commit, gs.url, e
        )
    })?;
    let head = git_head(&dir)?;
    if !head.eq_ignore_ascii_case(&commit) {
        return Err(format!(
            "git checkout mismatch for '{}': expected {}, got {}",
            gs.url, commit, head
        ));
    }
    let manifest = dir.join(MANIFEST);
    if !manifest.is_file() {
        return Err(format!(
            "git repository '{}' has no {} at its root",
            gs.url, MANIFEST
        ));
    }
    let doc = read_doc(&manifest)?;
    let (name, version) = checked_manifest_id(&doc, &manifest)?;
    Ok(ResolvedDep {
        name,
        version,
        src: dir,
        git: Some(GitSource {
            url: gs.url,
            git_ref: gs.git_ref,
            commit,
        }),
    })
}

fn version_dirs(dir: &Path) -> Result<Vec<String>, String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("cannot read '{}': {}", dir.display(), e))?;
    let mut out = Vec::new();
    for entry in rd.flatten() {
        if entry.path().is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                if valid_name(name) {
                    out.push(name.to_string());
                }
            }
        }
    }
    Ok(out)
}

/// Numeric-aware version ordering: `0.2.0 < 0.10.0`, `1.0 == 1.0.0`.
fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let sa: Vec<&str> = a.split('.').collect();
    let sb: Vec<&str> = b.split('.').collect();
    for i in 0..sa.len().max(sb.len()) {
        let x = sa.get(i).copied().unwrap_or("0");
        let y = sb.get(i).copied().unwrap_or("0");
        let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(n), Ok(m)) => n.cmp(&m),
            _ => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Package names are used as single path components, so separators and dot
/// names are rejected.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn sanitize_name(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        "nova_package".to_string()
    } else {
        out
    }
}

// ---------------------------------------------------------------------------
// Manifest / lockfile helpers
// ---------------------------------------------------------------------------

fn manifest_path(project: &Path) -> PathBuf {
    project.join(MANIFEST)
}

fn require_manifest(project: &Path) -> Result<TomlDoc, String> {
    let path = manifest_path(project);
    if !path.is_file() {
        return Err(format!(
            "no {} found (run 'nova pkg init' first)",
            MANIFEST
        ));
    }
    read_doc(&path)
}

/// `[package] name` (plus version, defaulted) from a manifest.
fn manifest_id(doc: &TomlDoc) -> Option<(String, String)> {
    let name = doc.get_str("package", "name")?.to_string();
    let version = doc
        .get_str("package", "version")
        .unwrap_or(DEFAULT_VERSION)
        .to_string();
    Some((name, version))
}

/// `manifest_id` plus the path-component checks every caller that joins the
/// name/version onto a directory needs (`publish`, `add`).
fn checked_manifest_id(doc: &TomlDoc, manifest: &Path) -> Result<(String, String), String> {
    let (name, version) = manifest_id(doc)
        .ok_or_else(|| format!("'{}' has no [package] name", manifest.display()))?;
    if !valid_name(&name) {
        return Err(format!(
            "'{}': invalid package name '{}'",
            manifest.display(),
            name
        ));
    }
    if !valid_name(&version) {
        return Err(format!(
            "'{}': invalid package version '{}'",
            manifest.display(),
            version
        ));
    }
    Ok((name, version))
}

/// `[dependencies]` as sorted `(name, version)` pairs.
fn dependencies(doc: &TomlDoc) -> Vec<(String, String)> {
    let mut deps: Vec<(String, String)> = doc
        .section("dependencies")
        .map(|sec| {
            sec.entries()
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    deps.sort_by(|a, b| a.0.cmp(&b.0));
    deps
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LockEntry {
    name: String,
    version: String,
    sha256: String,
    /// Git repository URL for git-sourced packages; empty for registry /
    /// local packages.
    git: String,
    /// Resolved full commit hash for git-sourced packages; empty otherwise.
    commit: String,
}

fn read_lock(project: &Path) -> Result<Vec<LockEntry>, String> {
    let path = project.join(LOCKFILE);
    if !path.is_file() {
        return Err(format!(
            "no {} found (run 'nova pkg add' first)",
            LOCKFILE
        ));
    }
    let doc = read_doc(&path)?;
    let mut out = Vec::new();
    for sec in doc
        .sections
        .iter()
        .filter(|s| s.array && s.name == "package")
    {
        let name = sec
            .get_str("name")
            .ok_or_else(|| format!("{}: [[package]] without 'name'", LOCKFILE))?;
        let version = sec
            .get_str("version")
            .ok_or_else(|| format!("{}: [[package]] '{}' without 'version'", LOCKFILE, name))?;
        // Both fields become path components (`<registry>/<name>/<version>`
        // and `nova_modules/<name>`) and are used in `remove_dir_all`, so a
        // hand-written lockfile must not smuggle in `..`, `.` or separators.
        if !valid_name(name) {
            return Err(format!("{}: invalid package name '{}'", LOCKFILE, name));
        }
        if !valid_name(version) {
            return Err(format!(
                "{}: invalid version '{}' for '{}'",
                LOCKFILE, version, name
            ));
        }
        let sha256 = sec.get_str("sha256").unwrap_or("").to_string();
        let git = sec.get_str("git").unwrap_or("").to_string();
        let mut commit = sec.get_str("commit").unwrap_or("").to_string();
        if git.is_empty() {
            if !commit.is_empty() {
                return Err(format!(
                    "{}: [[package]] '{}' has 'commit' without 'git'",
                    LOCKFILE, name
                ));
            }
        } else {
            if !valid_git_url(&git) {
                return Err(format!(
                    "{}: invalid git URL '{}' for '{}'",
                    LOCKFILE, git, name
                ));
            }
            if commit.is_empty() {
                return Err(format!(
                    "{}: [[package]] '{}' has 'git' without 'commit'",
                    LOCKFILE, name
                ));
            }
            if !valid_git_commit(&commit) {
                return Err(format!(
                    "{}: invalid git commit '{}' for '{}'",
                    LOCKFILE, commit, name
                ));
            }
            commit = commit.to_ascii_lowercase();
        }
        out.push(LockEntry {
            name: name.to_string(),
            version: version.to_string(),
            sha256,
            git,
            commit,
        });
    }
    Ok(out)
}

fn read_lock_or_empty(project: &Path) -> Vec<LockEntry> {
    read_lock(project).unwrap_or_default()
}

fn write_lock(project: &Path, entries: &[LockEntry]) -> Result<(), String> {
    let mut doc = TomlDoc::default();
    for e in entries {
        let mut lines = vec![
            TomlLine::Key("name".to_string(), TomlValue::Str(e.name.clone())),
            TomlLine::Key("version".to_string(), TomlValue::Str(e.version.clone())),
            TomlLine::Key("sha256".to_string(), TomlValue::Str(e.sha256.clone())),
        ];
        if !e.git.is_empty() {
            lines.push(TomlLine::Key(
                "git".to_string(),
                TomlValue::Str(e.git.clone()),
            ));
            lines.push(TomlLine::Key(
                "commit".to_string(),
                TomlValue::Str(e.commit.clone()),
            ));
        }
        doc.sections.push(TomlSection {
            name: "package".to_string(),
            array: true,
            lines,
        });
    }
    write_doc(&project.join(LOCKFILE), &doc)
}

fn upsert(entries: &mut Vec<LockEntry>, entry: LockEntry) {
    match entries.iter_mut().find(|e| e.name == entry.name) {
        Some(slot) => *slot = entry,
        None => entries.push(entry),
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
}

// ---------------------------------------------------------------------------
// Minimal TOML subset
// ---------------------------------------------------------------------------

/// A TOML document as ordered sections. Unknown lines are kept as
/// [`TomlLine::Raw`] so a rewrite never drops content it did not understand.
#[derive(Clone, Debug, Default)]
struct TomlDoc {
    sections: Vec<TomlSection>,
}

#[derive(Clone, Debug)]
struct TomlSection {
    /// Empty for the preamble (keys before the first table header).
    name: String,
    /// True for `[[name]]` array-of-tables sections.
    array: bool,
    lines: Vec<TomlLine>,
}

#[derive(Clone, Debug)]
enum TomlLine {
    Key(String, TomlValue),
    Raw(String),
}

#[derive(Clone, Debug)]
enum TomlValue {
    Str(String),
    Raw(String),
}

impl TomlDoc {
    fn section(&self, name: &str) -> Option<&TomlSection> {
        self.sections.iter().find(|s| !s.array && s.name == name)
    }

    fn get_str(&self, section: &str, key: &str) -> Option<&str> {
        self.section(section)?.get_str(key)
    }
}

impl TomlSection {
    fn get_str(&self, key: &str) -> Option<&str> {
        self.lines.iter().find_map(|l| match l {
            TomlLine::Key(k, TomlValue::Str(v)) if k == key => Some(v.as_str()),
            _ => None,
        })
    }

    /// Every `key = "string"` pair, in file order.
    fn entries(&self) -> Vec<(&str, &str)> {
        self.lines
            .iter()
            .filter_map(|l| match l {
                TomlLine::Key(k, TomlValue::Str(v)) => Some((k.as_str(), v.as_str())),
                _ => None,
            })
            .collect()
    }
}

fn parse_toml(text: &str) -> Result<TomlDoc, String> {
    // A UTF-8 BOM (PowerShell 5.1 `Set-Content -Encoding utf8` writes one)
    // would otherwise glue itself to the first line and turn a `[package]`
    // header into Raw text.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut doc = TomlDoc::default();
    let mut cur: Option<usize> = None;
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("[[") {
            if let Some(end) = line.find("]]") {
                doc.sections.push(TomlSection {
                    name: line[2..end].trim().to_string(),
                    array: true,
                    lines: Vec::new(),
                });
                cur = Some(doc.sections.len() - 1);
                continue;
            }
            return Err(format!("line {}: malformed table header '{}'", idx + 1, line));
        }
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                doc.sections.push(TomlSection {
                    name: line[1..end].trim().to_string(),
                    array: false,
                    lines: Vec::new(),
                });
                cur = Some(doc.sections.len() - 1);
                continue;
            }
            return Err(format!("line {}: malformed table header '{}'", idx + 1, line));
        }
        let mut in_str = false;
        let mut esc = false;
        let mut eq = None;
        for (i, ch) in line.char_indices() {
            if in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                }
            } else if ch == '"' {
                in_str = true;
            } else if ch == '=' {
                eq = Some(i);
                break;
            }
        }
        let entry = match eq {
            Some(i) => {
                let key = line[..i].trim();
                let value = line[i + 1..].trim();
                if key.is_empty() {
                    TomlLine::Raw(line.to_string())
                } else {
                    TomlLine::Key(key.to_string(), parse_toml_value(value))
                }
            }
            None => TomlLine::Raw(line.to_string()),
        };
        push_line(&mut doc, &mut cur, entry);
    }
    Ok(doc)
}

fn push_line(doc: &mut TomlDoc, cur: &mut Option<usize>, line: TomlLine) {
    let idx = match cur {
        Some(i) => *i,
        None => {
            doc.sections.push(TomlSection {
                name: String::new(),
                array: false,
                lines: Vec::new(),
            });
            *cur = Some(doc.sections.len() - 1);
            doc.sections.len() - 1
        }
    };
    doc.sections[idx].lines.push(line);
}

fn parse_toml_value(v: &str) -> TomlValue {
    if let Some(inner) = v.strip_prefix('"') {
        if let Some(s) = parse_basic_string(inner) {
            return TomlValue::Str(s);
        }
    }
    TomlValue::Raw(v.to_string())
}

/// Body of a basic TOML string, after the opening quote. Trailing content
/// (comments, ...) after the closing quote is ignored.
fn parse_basic_string(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            },
            c => out.push(c),
        }
    }
    None
}

fn render_toml(doc: &TomlDoc) -> String {
    let mut out = String::new();
    for sec in &doc.sections {
        if !sec.name.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            if sec.array {
                out.push_str("[[");
                out.push_str(&sec.name);
                out.push_str("]]\n");
            } else {
                out.push('[');
                out.push_str(&sec.name);
                out.push_str("]\n");
            }
        }
        for line in &sec.lines {
            match line {
                TomlLine::Key(k, v) => {
                    out.push_str(k);
                    out.push_str(" = ");
                    match v {
                        TomlValue::Str(s) => out.push_str(&quote_toml(s)),
                        TomlValue::Raw(r) => out.push_str(r),
                    }
                    out.push('\n');
                }
                TomlLine::Raw(r) => {
                    out.push_str(r);
                    out.push('\n');
                }
            }
        }
    }
    out
}

fn quote_toml(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn set_str(doc: &mut TomlDoc, section: &str, key: &str, value: &str) {
    let idx = match doc
        .sections
        .iter()
        .position(|s| !s.array && s.name == section)
    {
        Some(i) => i,
        None => {
            doc.sections.push(TomlSection {
                name: section.to_string(),
                array: false,
                lines: Vec::new(),
            });
            doc.sections.len() - 1
        }
    };
    let lines = &mut doc.sections[idx].lines;
    if let Some(TomlLine::Key(_, v)) = lines
        .iter_mut()
        .find(|l| matches!(l, TomlLine::Key(k, _) if k == key))
    {
        *v = TomlValue::Str(value.to_string());
    } else {
        lines.push(TomlLine::Key(
            key.to_string(),
            TomlValue::Str(value.to_string()),
        ));
    }
}

fn remove_key(doc: &mut TomlDoc, section: &str, key: &str) -> bool {
    let mut removed = false;
    for sec in doc
        .sections
        .iter_mut()
        .filter(|s| !s.array && s.name == section)
    {
        let before = sec.lines.len();
        sec.lines
            .retain(|l| !matches!(l, TomlLine::Key(k, _) if k == key));
        removed |= sec.lines.len() != before;
    }
    removed
}

fn read_doc(path: &Path) -> Result<TomlDoc, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
    parse_toml(&text).map_err(|e| format!("'{}': {}", path.display(), e))
}

fn write_doc(path: &Path, doc: &TomlDoc) -> Result<(), String> {
    fs::write(path, render_toml(doc))
        .map_err(|e| format!("cannot write '{}': {}", path.display(), e))
}

// ---------------------------------------------------------------------------
// Filesystem helpers
// ---------------------------------------------------------------------------

/// True for a symlink or (on Windows) a junction / any other reparse point,
/// which `is_dir`/`is_file` would silently follow.
fn is_link_like(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Recursively copy `src` into `dst` (created). Top-level entries whose name
/// is in `skip` are ignored; nested directories are copied in full. Symlinks
/// and junctions are refused rather than followed, so a package cannot pull
/// in files from outside its own tree.
fn copy_dir(src: &Path, dst: &Path, skip: &[&str]) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("cannot create '{}': {}", dst.display(), e))?;
    let rd = fs::read_dir(src).map_err(|e| format!("cannot read '{}': {}", src.display(), e))?;
    let mut entries: Vec<PathBuf> = rd
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot read '{}': {}", src.display(), e))?;
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if skip.contains(&name) {
            continue;
        }
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
        if is_link_like(&meta) {
            return Err(format!(
                "cannot copy '{}': refusing to follow a symlink or junction",
                path.display()
            ));
        }
        let target = dst.join(name);
        if meta.is_dir() {
            copy_dir(&path, &target, &[])?;
        } else if meta.is_file() {
            fs::copy(&path, &target).map_err(|e| {
                format!(
                    "cannot copy '{}' to '{}': {}",
                    path.display(),
                    target.display(),
                    e
                )
            })?;
        }
    }
    Ok(())
}

/// Replace `dst` with a fresh copy of `src`.
fn replace_dir(src: &Path, dst: &Path, skip: &[&str]) -> Result<(), String> {
    if dst.is_dir() {
        fs::remove_dir_all(dst)
            .map_err(|e| format!("cannot remove '{}': {}", dst.display(), e))?;
    } else if dst.exists() {
        fs::remove_file(dst)
            .map_err(|e| format!("cannot remove '{}': {}", dst.display(), e))?;
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create '{}': {}", parent.display(), e))?;
    }
    copy_dir(src, dst, skip)
}

/// Deterministic directory digest: SHA-256 over one
/// `"<rel/path> <sha256-of-file>\n"` line per file, sorted by relative path.
fn dir_digest(root: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_files(root, Path::new(""), &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut manifest = String::new();
    for (rel, abs) in &files {
        let data =
            fs::read(abs).map_err(|e| format!("cannot read '{}': {}", abs.display(), e))?;
        manifest.push_str(rel);
        manifest.push(' ');
        manifest.push_str(&to_hex(&sha256_bytes(&data)));
        manifest.push('\n');
    }
    Ok(to_hex(&sha256_bytes(manifest.as_bytes())))
}

fn collect_files(
    root: &Path,
    rel: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let rd = fs::read_dir(root).map_err(|e| format!("cannot read '{}': {}", root.display(), e))?;
    let mut entries: Vec<PathBuf> = rd
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot read '{}': {}", root.display(), e))?;
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name() else {
            continue;
        };
        let rel_path = rel.join(name);
        if path.is_dir() {
            collect_files(&path, &rel_path, out)?;
        } else if path.is_file() {
            out.push((rel_path.to_string_lossy().replace('\\', "/"), path));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4) - local copy, no cross-module dependency
// ---------------------------------------------------------------------------

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K256[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Unique scratch directory per test call, removed by the test.
    fn tmp_dir(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "nova_pkg_{}_{}_{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        if d.exists() {
            fs::remove_dir_all(&d).unwrap();
        }
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A Pkg context rooted at explicit directories (never the real registry).
    fn pkg(project: &Path, registry: &Path) -> Pkg {
        Pkg {
            project: project.to_path_buf(),
            registry: registry.to_path_buf(),
        }
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            to_hex(&sha256_bytes(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_hex(&sha256_bytes(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            to_hex(&sha256_bytes(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn toml_subset_roundtrips() {
        let text = "# top comment\n[package]\nname = \"demo\"\nversion = \"1.2.3\"\n\n\
                    [dependencies]\nfoo = \"0.1.0\"\nbar = \"2.0.0\"\n\n\
                    [[package]]\nname = \"foo\"\nversion = \"0.1.0\"\nsha256 = \"ab\"\n";
        let doc = parse_toml(text).unwrap();
        assert_eq!(doc.get_str("package", "name"), Some("demo"));
        assert_eq!(doc.get_str("dependencies", "bar"), Some("2.0.0"));
        let out = render_toml(&doc);
        assert!(out.contains("# top comment"), "{}", out);
        let doc2 = parse_toml(&out).unwrap();
        assert_eq!(doc2.get_str("package", "version"), Some("1.2.3"));
        let arrays: Vec<&TomlSection> = doc2
            .sections
            .iter()
            .filter(|s| s.array && s.name == "package")
            .collect();
        assert_eq!(arrays.len(), 1);
        assert_eq!(arrays[0].get_str("sha256"), Some("ab"));
    }

    #[test]
    fn versions_compare_numerically() {
        use std::cmp::Ordering;
        assert_eq!(version_cmp("0.2.0", "0.10.0"), Ordering::Less);
        assert_eq!(version_cmp("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(version_cmp("2", "1.9.9"), Ordering::Greater);
    }

    #[test]
    fn full_lifecycle() {
        let root = tmp_dir("life");
        let project = root.join("app");
        let registry = root.join("registry");
        fs::create_dir_all(&project).unwrap();
        let p = pkg(&project, &registry);

        // init writes the manifest and refuses to clobber it.
        let msg = cmd_init(&p).unwrap();
        assert!(msg.contains("initialized"), "{}", msg);
        let manifest = read(&project.join("nova.toml"));
        assert!(manifest.contains("name = \"app\""), "{}", manifest);
        assert!(manifest.contains("version = \"0.1.0\""), "{}", manifest);
        assert!(cmd_init(&p).is_err(), "second init must fail");

        // A package to publish: nova.toml + src/*.nova.
        let lib = root.join("greet");
        write(
            &lib.join("nova.toml"),
            "[package]\nname = \"greet\"\nversion = \"0.2.0\"\n",
        );
        write(&lib.join("src").join("greet.nova"), "fn hello() { return \"hi\"; }\n");
        write(&lib.join("src").join("util.nova"), "fn twice(x) { return x * 2; }\n");

        // publish copies into <registry>/<name>/<version>/ and refuses dupes.
        let msg = cmd_publish(&p, lib.to_str().unwrap()).unwrap();
        assert!(msg.contains("published greet 0.2.0"), "{}", msg);
        assert!(registry
            .join("greet")
            .join("0.2.0")
            .join("src")
            .join("greet.nova")
            .is_file());
        assert!(cmd_publish(&p, lib.to_str().unwrap()).is_err());

        // search filters on the "name version" line.
        assert_eq!(cmd_search(&p, Some("gre")).unwrap(), "greet 0.2.0");
        assert!(cmd_search(&p, Some("zzz")).unwrap().contains("no packages"));

        // add by name copies to nova_modules and records toml + lock.
        let msg = cmd_add(&p, "greet").unwrap();
        assert!(msg.contains("added greet 0.2.0"), "{}", msg);
        assert!(project
            .join("nova_modules")
            .join("greet")
            .join("src")
            .join("greet.nova")
            .is_file());
        let manifest = read(&project.join("nova.toml"));
        assert!(manifest.contains("greet = \"0.2.0\""), "{}", manifest);
        let lock = read(&project.join("nova.lock"));
        assert!(lock.contains("[[package]]"), "{}", lock);
        assert!(lock.contains("name = \"greet\""), "{}", lock);
        assert!(lock.contains("sha256 = \""), "{}", lock);

        // list reports installed state.
        let out = cmd_list(&p).unwrap();
        assert!(out.contains("greet 0.2.0 installed"), "{}", out);

        // install restores a wiped nova_modules and verifies the checksum.
        fs::remove_dir_all(project.join("nova_modules")).unwrap();
        assert!(cmd_list(&p).unwrap().contains("greet 0.2.0 missing"));
        let msg = cmd_install(&p).unwrap();
        assert!(msg.contains("installed 1 package"), "{}", msg);
        assert!(project
            .join("nova_modules")
            .join("greet")
            .join("src")
            .join("util.nova")
            .is_file());

        // A tampered registry copy is rejected by the lockfile checksum.
        write(
            &registry
                .join("greet")
                .join("0.2.0")
                .join("src")
                .join("greet.nova"),
            "fn hello() { return \"tampered\"; }\n",
        );
        let err = cmd_install(&p).unwrap_err();
        assert!(err.contains("checksum mismatch"), "{}", err);

        // remove drops the directory, the manifest entry and the lock entry.
        let msg = cmd_remove(&p, "greet").unwrap();
        assert!(msg.contains("removed greet"), "{}", msg);
        assert!(!project.join("nova_modules").join("greet").exists());
        assert!(!read(&project.join("nova.toml")).contains("greet"));
        assert!(!read(&project.join("nova.lock")).contains("greet"));
        assert!(cmd_remove(&p, "greet").is_err(), "double remove must fail");
    }

    #[test]
    fn add_picks_highest_version_and_honours_pin() {
        let root = tmp_dir("ver");
        let project = root.join("app");
        let registry = root.join("registry");
        fs::create_dir_all(&project).unwrap();
        let p = pkg(&project, &registry);
        cmd_init(&p).unwrap();
        for v in ["0.2.0", "0.10.0", "0.9.1"] {
            let src = root.join(format!("multi-{}", v));
            write(
                &src.join("nova.toml"),
                &format!("[package]\nname = \"multi\"\nversion = \"{}\"\n", v),
            );
            write(&src.join("multi.nova"), "fn f() { return 1; }\n");
            cmd_publish(&p, src.to_str().unwrap()).unwrap();
        }
        // Highest numeric version wins, not the lexicographic maximum.
        cmd_add(&p, "multi").unwrap();
        assert!(
            read(&project.join("nova.toml")).contains("multi = \"0.10.0\""),
            "{}",
            read(&project.join("nova.toml"))
        );
        // An explicit pin overrides it.
        cmd_add(&p, "multi@0.2.0").unwrap();
        assert!(read(&project.join("nova.toml")).contains("multi = \"0.2.0\""));
        // Unknown versions and names are clean errors.
        let err = cmd_add(&p, "multi@9.9.9").unwrap_err();
        assert!(err.contains("not found"), "{}", err);
        let err = cmd_add(&p, "nope").unwrap_err();
        assert!(err.contains("not found"), "{}", err);
        // Search without a filter lists every published version, sorted.
        let all = cmd_search(&p, None).unwrap();
        assert_eq!(
            all,
            "multi 0.2.0\nmulti 0.9.1\nmulti 0.10.0",
            "{}",
            all
        );
    }

    #[test]
    fn add_local_path_records_metadata() {
        let root = tmp_dir("path");
        let project = root.join("app");
        fs::create_dir_all(&project).unwrap();
        let p = pkg(&project, &root.join("registry"));
        cmd_init(&p).unwrap();
        let local = root.join("locallib");
        write(
            &local.join("nova.toml"),
            "[package]\nname = \"locallib\"\nversion = \"3.1.4\"\n",
        );
        write(&local.join("locallib.nova"), "fn g() { return 2; }\n");
        cmd_add(&p, local.to_str().unwrap()).unwrap();
        assert!(project
            .join("nova_modules")
            .join("locallib")
            .join("locallib.nova")
            .is_file());
        assert!(read(&project.join("nova.toml")).contains("locallib = \"3.1.4\""));
        // A bare directory of *.nova files falls back to dir name + 0.1.0.
        let bare = root.join("bare");
        write(&bare.join("one.nova"), "fn one() { return 1; }\n");
        cmd_add(&p, bare.to_str().unwrap()).unwrap();
        assert!(read(&project.join("nova.toml")).contains("bare = \"0.1.0\""));
    }

    #[test]
    fn commands_need_a_manifest() {
        let root = tmp_dir("nomanifest");
        let p = pkg(&root, &root.join("registry"));
        let err = cmd_add(&p, "foo").unwrap_err();
        assert!(err.contains("nova.toml"), "{}", err);
        assert!(cmd_list(&p).is_err());
        // install needs a lockfile, not just a manifest.
        assert!(cmd_install(&p).is_err());
        // remove/name validation.
        let err = cmd_remove(&p, "../escape").unwrap_err();
        assert!(err.contains("invalid package name"), "{}", err);
    }

    #[test]
    fn lockfile_names_are_validated_before_any_path_is_touched() {
        let root = tmp_dir("lockval");
        let project = root.join("app");
        fs::create_dir_all(&project).unwrap();
        let p = pkg(&project, &root.join("registry"));
        write(
            &project.join("nova.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        );
        fs::write(project.join("keepme.txt"), "keep").unwrap();
        for bad in ["..", "../../victim", "a/b", ".", ""] {
            write(
                &project.join("nova.lock"),
                &format!(
                    "[[package]]\nname = \"{}\"\nversion = \"1.0.0\"\nsha256 = \"\"\n",
                    bad
                ),
            );
            let err = cmd_install(&p).unwrap_err();
            assert!(
                err.contains("invalid package name"),
                "bad name {:?}: {}",
                bad,
                err
            );
            assert!(
                project.join("keepme.txt").is_file(),
                "project touched for {:?}",
                bad
            );
        }
        // The version is a path component too.
        write(
            &project.join("nova.lock"),
            "[[package]]\nname = \"greet\"\nversion = \"../x\"\nsha256 = \"\"\n",
        );
        let err = cmd_install(&p).unwrap_err();
        assert!(err.contains("invalid version"), "{}", err);
    }

    #[test]
    fn publish_and_local_add_reject_unsafe_manifest_names() {
        let root = tmp_dir("pubval");
        let project = root.join("app");
        fs::create_dir_all(&project).unwrap();
        write(
            &project.join("nova.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        );
        let p = pkg(&project, &root.join("registry"));
        let src = root.join("evil");
        write(
            &src.join("nova.toml"),
            "[package]\nname = \"..\"\nversion = \"1.0.0\"\n",
        );
        write(&src.join("evil.nova"), "fn f() { return 1; }\n");
        let err = cmd_publish(&p, src.to_str().unwrap()).unwrap_err();
        assert!(err.contains("invalid package name"), "{}", err);
        let err = cmd_add(&p, src.to_str().unwrap()).unwrap_err();
        assert!(err.contains("invalid package name"), "{}", err);
    }

    #[test]
    fn add_rejects_traversal_versions_from_the_registry() {
        let root = tmp_dir("verval");
        let project = root.join("app");
        let registry = root.join("registry");
        fs::create_dir_all(&project).unwrap();
        let p = pkg(&project, &registry);
        cmd_init(&p).unwrap();
        let src = root.join("pkg");
        write(
            &src.join("nova.toml"),
            "[package]\nname = \"okpkg\"\nversion = \"1.0.0\"\n",
        );
        write(&src.join("okpkg.nova"), "fn f() { return 1; }\n");
        cmd_publish(&p, src.to_str().unwrap()).unwrap();
        for bad in ["..", "../x", "1.0.0/../..", "1.0.0\\..", ""] {
            let spec = format!("okpkg@{}", bad);
            let err = cmd_add(&p, &spec).unwrap_err();
            assert!(
                err.contains("invalid package version")
                    || err.contains("empty version")
                    || err.contains("cannot derive a package name"),
                "spec {:?}: {}",
                spec,
                err
            );
            assert!(
                !project.join("nova_modules").join("okpkg").exists(),
                "copied for {:?}",
                bad
            );
        }
    }

    #[test]
    fn parse_toml_strips_a_utf8_bom() {
        let doc =
            parse_toml("\u{feff}[package]\nname = \"bom\"\nversion = \"0.1.0\"\n").unwrap();
        assert_eq!(doc.get_str("package", "name"), Some("bom"));
        let lock =
            parse_toml("\u{feff}[[package]]\nname = \"x\"\nversion = \"1.0.0\"\n").unwrap();
        assert!(lock.sections.iter().any(|s| s.array && s.name == "package"));
    }

    #[test]
    fn git_specs_parse_and_validate() {
        // Non-git specs fall through untouched.
        assert_eq!(parse_git_spec("greet").unwrap(), None);
        assert_eq!(parse_git_spec("greet@0.2.0").unwrap(), None);
        assert_eq!(parse_git_spec("0.2.0").unwrap(), None);
        assert_eq!(parse_git_spec("C:\\repos\\pkg").unwrap(), None);

        let gs = parse_git_spec("git+https://example.com/org/lib.git#v1.2.3")
            .unwrap()
            .unwrap();
        assert_eq!(gs.url, "https://example.com/org/lib.git");
        assert_eq!(gs.git_ref.as_deref(), Some("v1.2.3"));
        let gs = parse_git_spec("file:///C:/repos/lib#main").unwrap().unwrap();
        assert_eq!(gs.url, "file:///C:/repos/lib");
        assert_eq!(gs.git_ref.as_deref(), Some("main"));
        let gs = parse_git_spec("git@github.com:org/repo#feature/x")
            .unwrap()
            .unwrap();
        assert_eq!(gs.url, "git@github.com:org/repo");
        assert_eq!(gs.git_ref.as_deref(), Some("feature/x"));
        let gs = parse_git_spec("https://example.com/org/lib")
            .unwrap()
            .unwrap();
        assert_eq!(gs.git_ref, None);

        for bad in [
            "git+",
            "git+bogus",
            "git+ftp://example.com/lib",
            "https://example.com/a#",
            "https://example.com/a#-x",
            "https://example.com/a#a..b",
            "https://example.com/a#a b",
            "https://example.com/a#one#two",
            "https://example.com/a b",
        ] {
            assert!(parse_git_spec(bad).is_err(), "should reject {:?}", bad);
        }

        assert!(valid_git_ref("v1.0.0"));
        assert!(valid_git_ref("feature/x-1"));
        assert!(valid_git_ref("+refs/heads/main"));
        assert!(!valid_git_ref(""));
        assert!(!valid_git_ref("--upload-pack=x"));
        assert!(!valid_git_ref("a..b"));
        assert!(!valid_git_ref("a b"));
        assert!(!valid_git_ref("/leading"));
        assert!(!valid_git_ref("trailing."));
        assert!(valid_git_commit(&"a".repeat(40)));
        assert!(valid_git_commit(&"A".repeat(64)));
        assert!(!valid_git_commit("abc123"));
        assert!(!valid_git_commit(&"g".repeat(40)));
    }

    #[test]
    fn lockfile_roundtrips_git_entries() {
        let root = tmp_dir("gitlock");
        let entries = vec![
            LockEntry {
                name: "a".into(),
                version: "1.0.0".into(),
                sha256: "aa".into(),
                git: "https://example.com/a".into(),
                commit: "0123456789abcdef0123456789abcdef01234567".into(),
            },
            LockEntry {
                name: "b".into(),
                version: "2.0.0".into(),
                sha256: "bb".into(),
                git: String::new(),
                commit: String::new(),
            },
        ];
        write_lock(&root, &entries).unwrap();
        let text = read(&root.join("nova.lock"));
        assert!(
            text.contains("git = \"https://example.com/a\""),
            "{}",
            text
        );
        assert!(
            text.contains("commit = \"0123456789abcdef0123456789abcdef01234567\""),
            "{}",
            text
        );
        // Registry entries keep the original three-field shape.
        let plain = text.rsplit("[[package]]").next().unwrap();
        assert!(!plain.contains("git = "), "{}", text);
        let back = read_lock(&root).unwrap();
        assert_eq!(back, entries);

        // Uppercase commit hex normalizes during read.
        write(
            &root.join("nova.lock"),
            "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsha256 = \"\"\n\
             git = \"https://example.com/a\"\ncommit = \"0123456789ABCDEF0123456789ABCDEF01234567\"\n",
        );
        assert_eq!(read_lock(&root).unwrap()[0].commit, "0123456789abcdef0123456789abcdef01234567");

        // Invalid combinations are rejected at lockfile read time.
        write(
            &root.join("nova.lock"),
            "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsha256 = \"\"\n\
             git = \"https://example.com/a\"\ncommit = \"nothex\"\n",
        );
        let err = read_lock(&root).unwrap_err();
        assert!(err.contains("invalid git commit"), "{}", err);
        write(
            &root.join("nova.lock"),
            "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsha256 = \"\"\n\
             git = \"https://example.com/a\"\n",
        );
        let err = read_lock(&root).unwrap_err();
        assert!(err.contains("without 'commit'"), "{}", err);
        write(
            &root.join("nova.lock"),
            "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsha256 = \"\"\n\
             commit = \"0123456789abcdef0123456789abcdef01234567\"\n",
        );
        let err = read_lock(&root).unwrap_err();
        assert!(err.contains("without 'git'"), "{}", err);
        write(
            &root.join("nova.lock"),
            "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsha256 = \"\"\n\
             git = \"--upload-pack=evil\"\ncommit = \"0123456789abcdef0123456789abcdef01234567\"\n",
        );
        let err = read_lock(&root).unwrap_err();
        assert!(err.contains("invalid git URL"), "{}", err);
    }
}
