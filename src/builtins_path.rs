//! Nova path builtins (v0.7, wave 7) — extension module.
//!
//! Follows the frozen stdlib-module contract used by `builtins_json.rs` and
//! friends: `names()` / `docs()` / `call(rel, args)` with `rel` a 0-based index
//! into `names()`; `docs()[i].name == names()[i]` for every i.
//!
//! Windows-first:
//! * On Windows `std::path` accepts both `\` and `/` as separators, drive
//!   prefixes (`C:`) and UNC prefixes (`\\server\share`) are understood, and
//!   every path this module returns is rendered with the platform separator
//!   (`\` on Windows, `/` elsewhere).
//! * All operations are lexical: `.` and `..` are resolved as text and never
//!   against the filesystem (symlinks are not followed).
//! * Only `path_absolute` reads the current working directory; nothing here
//!   touches the disk.

use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "path_join",
    "basename",
    "dirname",
    "extension",
    "path_normalize",
    "path_absolute",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "path_join", signature: "path_join(a, b) -> string", description: "Join two path parts with the platform separator (\\ on Windows, / elsewhere): an absolute b replaces a, a rooted b keeps a's drive, and an empty part leaves the other unchanged; both separators are accepted on input.", category: "path" },
    BuiltinDoc { name: "basename", signature: "basename(p) -> string", description: "Last component of p, ignoring trailing separators; \"\" when p is empty, ends in .. or is a root such as C:\\ or /.", category: "path" },
    BuiltinDoc { name: "dirname", signature: "dirname(p) -> string", description: "Everything before the last component of p: dirname(\"a/b\") is \"a\", a bare name or empty path gives \".\", and a root returns itself.", category: "path" },
    BuiltinDoc { name: "extension", signature: "extension(p) -> string|nil", description: "Extension of p's file name without the leading dot (\"gz\" for a.tar.gz), or nil when there is none (no dot, or a dotfile like .gitignore).", category: "path" },
    BuiltinDoc { name: "path_normalize", signature: "path_normalize(p) -> string", description: "Lexically normalize p: drop . components, resolve .. against preceding ones (never above a root, drive or UNC prefix), collapse repeated separators; returns \".\" when nothing remains.", category: "path" },
    BuiltinDoc { name: "path_absolute", signature: "path_absolute(p) -> string", description: "Absolute normalized form of p: a relative p is joined onto the current working directory (an absolute p is kept) and passed through path_normalize.", category: "path" },
];

/// Builtin names in dispatch order. Relative id = index into this slice.
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for this module. `rel` is the 0-based index into `names()`.
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    match rel {
        0 => b_path_join(&args),
        1 => b_basename(&args),
        2 => b_dirname(&args),
        3 => b_extension(&args),
        4 => b_path_normalize(&args),
        5 => b_path_absolute(&args),
        _ => Err(format!("unknown path builtin {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn need_str_ref<'a>(name: &str, v: &'a Value) -> Result<&'a str, String> {
    v.as_str_ref()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

/// Render a path with the platform separator (`\` on Windows).
fn display_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) && s.contains('/') {
        s.replace('/', "\\")
    } else {
        s.into_owned()
    }
}

/// Lexical normalization shared by `path_absolute` and verbatim-prefix fallback.
fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Prefix(pre) => out.push(pre.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
                // A `..` directly under a root/prefix is dropped.
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

#[inline(always)]
fn is_path_sep(b: u8) -> bool {
    if cfg!(windows) {
        b == b'/' || b == b'\\'
    } else {
        b == b'/'
    }
}

/// Zero-extra-alloc lexical normalization matching `display_path(&normalize_path(Path::new(p)))`.
fn normalize_str(p: &str) -> String {
    let bytes = p.as_bytes();
    let n = bytes.len();
    if n == 0 {
        return ".".to_string();
    }

    let mut out = String::with_capacity(n);
    let mut idx = 0usize;
    let mut has_root = false;

    if cfg!(windows) {
        // Fallback for Windows verbatim/device prefixes (`\\?\`, `\\.\`, `//?/`, `//./`).
        if n >= 4
            && is_path_sep(bytes[0])
            && is_path_sep(bytes[1])
            && (bytes[2] == b'?' || bytes[2] == b'.')
            && is_path_sep(bytes[3])
        {
            return display_path(&normalize_path(Path::new(p)));
        }

        if n >= 2 && is_path_sep(bytes[0]) && is_path_sep(bytes[1]) {
            if n == 2 || is_path_sep(bytes[2]) {
                // `\\` or `///...` is a rooted path, not UNC.
                out.push('\\');
                has_root = true;
                while idx < n && is_path_sep(bytes[idx]) {
                    idx += 1;
                }
            } else {
                // UNC candidate: `\\server\share...`
                let srv_start = 2;
                let mut srv_end = srv_start;
                while srv_end < n && !is_path_sep(bytes[srv_end]) {
                    srv_end += 1;
                }
                let mut share_start = srv_end;
                while share_start < n && is_path_sep(bytes[share_start]) {
                    share_start += 1;
                }
                if srv_end == n || share_start == n || share_start > srv_end + 1 {
                    return display_path(&normalize_path(Path::new(p)));
                }
                let mut share_end = share_start;
                while share_end < n && !is_path_sep(bytes[share_end]) {
                    share_end += 1;
                }
                out.push_str("\\\\");
                out.push_str(&p[srv_start..srv_end]);
                out.push('\\');
                out.push_str(&p[share_start..share_end]);
                out.push('\\');
                has_root = true;
                idx = share_end;
                while idx < n && is_path_sep(bytes[idx]) {
                    idx += 1;
                }
            }
        } else if n >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            out.push(bytes[0] as char);
            out.push(':');
            idx = 2;
            if idx < n && is_path_sep(bytes[idx]) {
                out.push('\\');
                has_root = true;
                while idx < n && is_path_sep(bytes[idx]) {
                    idx += 1;
                }
            }
        } else if is_path_sep(bytes[0]) {
            out.push('\\');
            has_root = true;
            while idx < n && is_path_sep(bytes[idx]) {
                idx += 1;
            }
        }
    } else if bytes[0] == b'/' {
        out.push('/');
        has_root = true;
        while idx < n && bytes[idx] == b'/' {
            idx += 1;
        }
    }

    let base_len = out.len();
    let mut normal_depth = 0usize;
    let sep = std::path::MAIN_SEPARATOR;

    while idx < n {
        while idx < n && is_path_sep(bytes[idx]) {
            idx += 1;
        }
        if idx >= n {
            break;
        }
        let start = idx;
        while idx < n && !is_path_sep(bytes[idx]) {
            idx += 1;
        }
        let seg = &p[start..idx];
        if seg == "." {
            continue;
        } else if seg == ".." {
            if normal_depth > 0 {
                normal_depth -= 1;
                if let Some(pos) = out[base_len..].rfind(sep) {
                    out.truncate(base_len + pos);
                } else {
                    out.truncate(base_len);
                }
            } else if !has_root {
                if out.len() > base_len {
                    out.push(sep);
                }
                out.push_str("..");
            }
        } else {
            if out.len() > base_len {
                out.push(sep);
            }
            normal_depth += 1;
            out.push_str(seg);
        }
    }

    if out.is_empty() {
        out.push('.');
    }
    out
}

// ---------------------------------------------------------------------------
// builtins
// ---------------------------------------------------------------------------

fn b_path_join(args: &[Value]) -> Result<Value, String> {
    arity("path_join", args, 2)?;
    let a = need_str_ref("path_join", &args[0])?;
    let b = need_str_ref("path_join", &args[1])?;
    let joined = if a.is_empty() {
        PathBuf::from(b)
    } else if b.is_empty() {
        PathBuf::from(a)
    } else {
        Path::new(a).join(b)
    };
    Ok(str_val(display_path(&joined)))
}

fn b_basename(args: &[Value]) -> Result<Value, String> {
    arity("basename", args, 1)?;
    let p = need_str_ref("basename", &args[0])?;
    let name = Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(str_val(name))
}

fn b_dirname(args: &[Value]) -> Result<Value, String> {
    arity("dirname", args, 1)?;
    let p = need_str_ref("dirname", &args[0])?;
    if p.is_empty() {
        return Ok(str_val(".".to_string()));
    }
    let path = Path::new(p);
    let parent = match path.parent() {
        None => path.to_path_buf(),                     // root: keep it
        Some(par) if par.as_os_str().is_empty() => PathBuf::from("."),
        Some(par) => par.to_path_buf(),
    };
    Ok(str_val(display_path(&parent)))
}

fn b_extension(args: &[Value]) -> Result<Value, String> {
    arity("extension", args, 1)?;
    let p = need_str_ref("extension", &args[0])?;
    match Path::new(p).extension() {
        Some(ext) => Ok(str_val(ext.to_string_lossy().into_owned())),
        None => Ok(Value::Nil),
    }
}

fn b_path_normalize(args: &[Value]) -> Result<Value, String> {
    arity("path_normalize", args, 1)?;
    let p = need_str_ref("path_normalize", &args[0])?;
    Ok(str_val(normalize_str(p)))
}

fn b_path_absolute(args: &[Value]) -> Result<Value, String> {
    arity("path_absolute", args, 1)?;
    let p = need_str_ref("path_absolute", &args[0])?;
    crate::capabilities::check_fs_path(crate::capabilities::Perm::FsRead, "path_absolute", p)?;
    let cwd = std::env::current_dir()
        .map_err(|e| format!("path_absolute: cannot read current directory: {}", e))?;
    Ok(str_val(display_path(&normalize_path(&cwd.join(p)))))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::MAIN_SEPARATOR;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn rel_of(name: &str) -> u8 {
        names()
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered in names()", name))
            as u8
    }
    fn c(name: &str, args: Vec<Value>) -> Result<Value, String> {
        call(rel_of(name), args)
    }
    fn ok(name: &str, args: Vec<Value>) -> Value {
        match c(name, args) {
            Ok(v) => v,
            Err(e) => panic!("{} unexpectedly failed: {}", name, e),
        }
    }
    fn err(name: &str, args: Vec<Value>) -> String {
        match c(name, args) {
            Ok(v) => panic!("{} unexpectedly succeeded with {}", name, v.display()),
            Err(e) => e,
        }
    }
    fn text(v: &Value) -> String {
        v.as_str().expect("expected string").as_str().to_string()
    }
    /// Render `/`-separated expectations with the platform separator.
    fn native(s: &str) -> String {
        s.replace('/', &MAIN_SEPARATOR.to_string())
    }
    fn pv(name: &str, p: &str) -> String {
        text(&ok(name, vec![s(p)]))
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 6, "expected 6 path builtins");
        assert_eq!(
            ns,
            &[
                "path_join",
                "basename",
                "dirname",
                "extension",
                "path_normalize",
                "path_absolute"
            ]
        );

        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "path", "category of {}", n);
        }
        assert_eq!(seen.len(), 6);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(6, vec![]).unwrap_err(), "unknown path builtin 6");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown path builtin 255");
        for &n in names() {
            let e = err(n, vec![]);
            assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
            assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
        }
        assert_eq!(err("path_join", vec![s("a")]), "path_join expects 2 argument(s)");
        assert_eq!(err("basename", vec![s("a"), s("b")]), "basename expects 1 argument(s)");
        assert_eq!(err("basename", vec![Value::Int(1)]), "basename expects a string, got int");
        assert_eq!(
            err("path_join", vec![Value::Nil, s("b")]),
            "path_join expects a string, got nil"
        );
    }

    // ----- path_join --------------------------------------------------------

    #[test]
    fn join_basic() {
        assert_eq!(
            text(&ok("path_join", vec![s("a"), s("b")])),
            format!("a{}b", MAIN_SEPARATOR)
        );
        assert_eq!(
            text(&ok("path_join", vec![s("a/"), s("b")])),
            format!("a{}b", MAIN_SEPARATOR)
        );
        assert_eq!(text(&ok("path_join", vec![s(""), s("b")])), "b");
        assert_eq!(text(&ok("path_join", vec![s("a"), s("")])), "a");
        assert_eq!(text(&ok("path_join", vec![s(""), s("")])), "");
    }

    #[cfg(windows)]
    #[test]
    fn join_windows_semantics() {
        let j = |a: &str, b: &str| text(&ok("path_join", vec![s(a), s(b)]));
        assert_eq!(j("C:\\a", "b"), "C:\\a\\b");
        assert_eq!(j("a/b", "c"), "a\\b\\c");
        assert_eq!(j("C:\\a", "D:\\b"), "D:\\b");
        assert_eq!(j("C:\\a", "\\b"), "C:\\b");
        assert_eq!(j("C:\\a", "b/"), "C:\\a\\b\\");
    }

    // ----- basename ---------------------------------------------------------

    #[test]
    fn basename_cases() {
        assert_eq!(pv("basename", "a/b/c.txt"), "c.txt");
        assert_eq!(pv("basename", "a/b/"), "b");
        assert_eq!(pv("basename", "a"), "a");
        assert_eq!(pv("basename", ""), "");
        assert_eq!(pv("basename", "/"), "");
    }

    #[cfg(windows)]
    #[test]
    fn basename_windows_roots() {
        assert_eq!(pv("basename", "C:\\"), "");
        assert_eq!(pv("basename", "C:\\dir\\file.rs"), "file.rs");
        assert_eq!(pv("basename", "\\\\server\\share"), "");
        assert_eq!(pv("basename", "C:/dir/file.rs"), "file.rs");
    }

    // ----- dirname ----------------------------------------------------------

    #[test]
    fn dirname_cases() {
        assert_eq!(pv("dirname", "a/b/c.txt"), native("a/b"));
        assert_eq!(pv("dirname", "a/b/"), "a");
        assert_eq!(pv("dirname", "a"), ".");
        assert_eq!(pv("dirname", ""), ".");
        assert_eq!(pv("dirname", "."), ".");
        assert_eq!(pv("dirname", "/"), native("/"));
    }

    #[cfg(windows)]
    #[test]
    fn dirname_windows_roots() {
        assert_eq!(pv("dirname", "C:\\"), "C:\\");
        assert_eq!(pv("dirname", "C:\\x"), "C:\\");
        assert_eq!(pv("dirname", "C:x"), "C:");
        assert_eq!(pv("dirname", "\\\\server\\share\\x"), "\\\\server\\share\\");
    }

    // ----- extension --------------------------------------------------------

    #[test]
    fn extension_cases() {
        let ev = |p: &str| ok("extension", vec![s(p)]);
        assert_eq!(text(&ev("a.txt")), "txt");
        assert_eq!(text(&ev("a.tar.gz")), "gz");
        assert_eq!(text(&ev("a.")), "");
        assert!(ev("a").is_nil());
        assert!(ev(".gitignore").is_nil());
        assert!(ev("dir.d/file").is_nil());
        assert!(ev("").is_nil());
    }

    // ----- path_normalize ---------------------------------------------------

    #[test]
    fn normalize_relative() {
        assert_eq!(pv("path_normalize", "a/./b"), native("a/b"));
        assert_eq!(pv("path_normalize", "a//b///c"), native("a/b/c"));
        assert_eq!(pv("path_normalize", "a/b/../c"), native("a/c"));
        assert_eq!(pv("path_normalize", "a/../../b"), native("../b"));
        assert_eq!(pv("path_normalize", "./a"), "a");
        assert_eq!(pv("path_normalize", "a/.."), ".");
        assert_eq!(pv("path_normalize", ""), ".");
        assert_eq!(pv("path_normalize", "."), ".");
        assert_eq!(pv("path_normalize", ".."), "..");
        assert_eq!(pv("path_normalize", "../.."), native("../.."));
    }

    #[cfg(windows)]
    #[test]
    fn normalize_windows_roots() {
        assert_eq!(pv("path_normalize", "C:\\..\\x"), "C:\\x");
        assert_eq!(pv("path_normalize", "C:/a/../b"), "C:\\b");
        assert_eq!(pv("path_normalize", "\\\\server\\share\\..\\x"), "\\\\server\\share\\x");
        assert_eq!(pv("path_normalize", "\\..\\x"), "\\x");
        assert_eq!(pv("path_normalize", "C:a\\..\\..\\b"), "C:..\\b");
    }

    // ----- path_absolute ----------------------------------------------------

    #[test]
    fn absolute_prepends_cwd_and_normalizes() {
        let cwd = std::env::current_dir().expect("cwd");
        let want = display_path(&normalize_path(&cwd.join("x")));
        let got = pv("path_absolute", "x");
        assert_eq!(got, want);
        assert!(Path::new(&got).is_absolute(), "{}", got);
        assert!(got.ends_with('x'), "{}", got);

        let up = pv("path_absolute", "../../../../../../..");
        assert!(Path::new(&up).is_absolute(), "{}", up);
        assert!(!up.contains(".."), ".. must not survive above the root: {}", up);
    }

    #[cfg(windows)]
    #[test]
    fn absolute_windows_forms() {
        assert_eq!(pv("path_absolute", "C:\\Windows\\..\\Windows"), "C:\\Windows");
        let root = pv("path_absolute", "\\");
        assert!(root.ends_with('\\'), "{}", root);
        assert_eq!(pv("path_absolute", "\\x"), format!("{}x", root));
    }

    #[test]
    fn normalize_str_matches_std_path_differential() {
        let cases = [
            "",
            ".",
            "./",
            "./.",
            "..",
            "../",
            "../..",
            "../../..",
            "a",
            "a/",
            "a/.",
            "a/./b",
            "a//b///c",
            "a/b/../c",
            "a/../../b",
            "a/../../b/..",
            "a/..",
            "./a",
            "/",
            "//",
            "///",
            "/.",
            "/..",
            "/../x",
            "/a/b/../c/./d//",
            "root/./a12/b/../c3.txt",
            // Deep path (> 32 segments to exercise SegStack heap spill)
            "s1/s2/s3/s4/s5/s6/s7/s8/s9/s10/s11/s12/s13/s14/s15/s16/s17/s18/s19/s20/s21/s22/s23/s24/s25/s26/s27/s28/s29/s30/s31/s32/s33/s34/../s35",
            "s1/s2/s3/s4/s5/s6/s7/s8/s9/s10/s11/s12/s13/s14/s15/s16/s17/s18/s19/s20/s21/s22/s23/s24/s25/s26/s27/s28/s29/s30/s31/s32/s33/s34/../../../../../../../../../../../../../../../../../../../../../../../../../../../../../../../../../..",
            // Windows forms (also safe to run on POSIX)
            "C:\\",
            "C:/",
            "C:\\.",
            "C:\\..",
            "C:\\..\\x",
            "C:/a/../b",
            "C:\\a\\b\\..\\..\\..\\c",
            "C:a\\..\\..\\b",
            "C:a\\..",
            "C:.",
            "C:..",
            "C:",
            "c:\\foo\\bar\\..",
            "\\",
            "\\.",
            "\\..",
            "\\..\\x",
            "///a/b/../c",
            "\\\\\\a\\b\\..\\c",
            "\\\\server\\share",
            "\\\\server\\share\\",
            "\\\\server\\share\\.",
            "\\\\server\\share\\..",
            "\\\\server\\share\\..\\x",
            "//server/share/a/../b",
            "\\\\server\\\\share\\a",
            "\\\\server",
            "\\\\server\\",
            "\\\\?\\C:\\a\\..\\b",
            "\\\\.\\pipe\\foo\\..\\bar",
            "//?/C:/a/../b",
        ];
        for input in cases {
            let expected = display_path(&normalize_path(Path::new(input)));
            let actual = normalize_str(input);
            assert_eq!(
                actual, expected,
                "normalize_str mismatch for {:?}",
                input
            );
        }
    }
}
