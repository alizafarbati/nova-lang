//! Host-side commands. Nova programs never receive a journal handle.
pub(crate) use crate::mcp::{
    jobj as obj, json_to_string as encode, jstr as s, parse_json as parse, Json as J,
};
pub(crate) use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
pub(crate) type R<T> = Result<T, Box<dyn std::error::Error>>;
pub(crate) fn field<'a>(j: &'a J, k: &str) -> R<&'a str> {
    j.get(k)
        .and_then(J::as_str)
        .ok_or_else(|| format!("missing string {k}").into())
}
pub(crate) fn num(x: u64) -> J {
    J::Num(x as f64)
}
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub(crate) fn digest(b: &[u8]) -> String {
    crate::builtins_crypto::sha256_bytes(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}
pub(crate) fn valid_name(n: &str) -> R<()> {
    if n.is_empty()
        || n.len() > 96
        || !n
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
    {
        return Err("expected a simple alphanumeric name with optional - or _".into());
    }
    Ok(())
}
pub(crate) fn safe(raw: &str) -> R<PathBuf> {
    let root = std::env::current_dir()?;
    let path = Path::new(raw);
    let relative = if path.is_absolute() {
        path.strip_prefix(&root)?
    } else {
        path
    };
    let mut p = root.clone();
    for c in relative.components() {
        if c == std::path::Component::CurDir {
            continue;
        }
        let std::path::Component::Normal(part) = c else {
            return Err("path must stay within project".into());
        };
        let name = part.to_str().ok_or("invalid path")?;
        if name.starts_with('.') || name.contains(':') || name.ends_with([' ', '.']) {
            return Err("hidden, device or ambiguous path".into());
        }
        p.push(part);
        match p.symlink_metadata() {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err("links are unsupported".into());
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if m.file_attributes() & 0x400 != 0 {
                        return Err("reparse points unsupported".into());
                    }
                }
                if !p.canonicalize()?.starts_with(root.canonicalize()?) {
                    return Err("outside project".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    if p == root || !p.parent().is_some_and(Path::is_dir) {
        return Err("expected file under existing project directory".into());
    }
    Ok(p)
}
pub(crate) fn store() -> R<PathBuf> {
    let p = std::env::current_dir()?.join(".nova-agent");
    if !p.try_exists()? {
        let b = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&p)?;
    }
    if !p.is_dir()
        || p.is_symlink()
        || p.canonicalize()?.parent() != Some(std::env::current_dir()?.canonicalize()?.as_path())
    {
        return Err("invalid state directory".into());
    }
    Ok(p)
}
pub(crate) fn lock(key: &str) -> R<fs::File> {
    let p = store()?.join(format!("{key}.lock"));
    if p.is_symlink() {
        return Err("invalid lock".into());
    }
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(p)?;
    f.try_lock().map_err(|_| "resource busy")?;
    Ok(f)
}
pub(crate) fn atomic(p: &Path, data: &str) -> R<()> {
    let tmp = p.parent().ok_or("missing parent")?.join(format!(
        ".nova-stage-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    let res = (|| -> R<()> {
        if p.is_symlink() {
            return Err("refusing link".into());
        }
        if p.exists() {
            f.set_permissions(p.metadata()?.permissions())?
        }
        f.write_all(data.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, p)?;
        #[cfg(unix)]
        fs::File::open(p.parent().unwrap())?.sync_all()?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(tmp);
    }
    res
}
fn fix(raw: &str, apply: bool) -> R<J> {
    let p = safe(raw)?;
    let src = fs::read_to_string(&p)?;
    let edits = parse(&crate::lsp::repair_json(&src))?;
    let J::Arr(items) = &edits else {
        return Err("invalid edits".into());
    };
    let mut ranges = vec![];
    for e in items {
        let start = e
            .get("range")
            .and_then(|r| r.get("start"))
            .ok_or("missing range")?;
        let (Some(J::Num(line)), Some(J::Num(col))) = (start.get("line"), start.get("character"))
        else {
            return Err("invalid position".into());
        };
        let mut lines = src.split_inclusive('\n');
        let base = lines
            .by_ref()
            .take(*line as usize)
            .map(str::len)
            .sum::<usize>();
        let pos = base
            + lines
                .next()
                .ok_or("invalid line")?
                .char_indices()
                .nth(*col as usize)
                .ok_or("invalid column")?
                .0;
        let old = field(e, "expected")?;
        if !src[pos..].starts_with(old) {
            return Err("stale range".into());
        }
        ranges.push((pos, pos + old.len(), field(e, "replacement")?));
    }
    if apply && !ranges.is_empty() {
        ranges.sort();
        let mut updated = src.clone();
        let mut end = src.len();
        for (lo, hi, repl) in ranges.into_iter().rev() {
            if hi > end {
                return Err("overlapping edits".into());
            }
            updated.replace_range(lo..hi, repl);
            end = lo;
        }
        crate::compile_source(&updated, crate::base_of(raw))?;
        if fs::read_to_string(&p)? != src {
            return Err("file changed".into());
        }
        atomic(&p, &updated)?;
    }
    Ok(obj(vec![("edits", edits), ("applied", J::Bool(apply))]))
}
pub(crate) fn dispatch(a: &[String]) -> R<J> {
    let args: Vec<&str> = a
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "--json")
        .collect();
    match args.as_slice() {
        ["memory", rest @ ..] => crate::workflow::memory(rest),
        ["flow", rest @ ..] => crate::workflow::flow(rest),
        ["tools", rest @ ..] => crate::adapter::tools(rest),
        ["ai", rest @ ..] => crate::adapter::ai(rest),
        ["agent", rest @ ..] => crate::host::agent(rest),
        ["jobs", rest @ ..] => crate::host::jobs(rest),
        ["fix", p] => fix(p, false),
        ["fix", p, "--apply"] => fix(p, true),
        ["plan", p] => crate::journal::plan(p),
        [op @ ("apply" | "recover" | "undo"), id, "--approve"] => crate::journal::change(op, id),
        _ => Err("invalid command or missing --approve (see nova help)".into()),
    }
}
pub(crate) fn cli(a: &[String]) -> i32 {
    let (ok, body) = match dispatch(a) {
        Ok(v) => (true, v),
        Err(e) => (false, s(&e.to_string())),
    };
    println!(
        "{}",
        encode(&obj(vec![
            ("schema_version", num(1)),
            ("ok", J::Bool(ok)),
            (if ok { "result" } else { "error" }, body)
        ]))
    );
    i32::from(!ok)
}
