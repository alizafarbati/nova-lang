//! Content-addressed text snapshots. Recovery reverses partially installed changes.
use crate::agent::*;
fn snapshot(p: &Path) -> R<J> {
    if !p.try_exists()? {
        return Ok(J::Null);
    }
    if !p.is_file() || p.metadata()?.len() > 4_194_304 {
        return Err("requires a regular UTF-8 file up to 4 MiB".into());
    }
    Ok(J::Str(fs::read_to_string(p)?))
}
fn fingerprint(p: &Path) -> R<J> {
    if !p.try_exists()? {
        return Ok(J::Null);
    }
    if p.is_dir() {
        let mut names = fs::read_dir(p)?
            .map(|d| d.map(|v| v.file_name()))
            .collect::<Result<Vec<_>, _>>()?;
        names.sort();
        return Ok(s(&digest(format!("{names:?}").as_bytes())));
    }
    if !p.is_file() || p.metadata()?.len() > 16_777_216 {
        return Err("unsupported input".into());
    }
    Ok(s(&digest(&fs::read(p)?)))
}
pub fn plan(raw: &str) -> R<J> {
    let path = safe(raw)?;
    let root = std::env::current_dir()?;
    let src = fs::read_to_string(&path)?;
    let opts = crate::RunOpts {
        dry_run: true,
        limit_ops: Some(5_000_000),
        timeout_ms: Some(5000),
        limit_mem: Some(32 << 20),
        fs_read_roots: vec![root.clone()],
        fs_write_roots: vec![root.clone()],
        ..Default::default()
    };
    let mut vm = crate::vm_for(&opts);
    let mut caps = crate::capabilities::Caps::none();
    caps.fs_read = true;
    caps.fs_write = true;
    vm.set_capabilities(caps);
    vm.set_output_capture(true);
    let (program, _) = crate::compile_source_with_caps(
        &src,
        crate::base_of(raw),
        Some(raw),
        Some(vm.cap_context()),
    )?;
    vm.run_program(&program)?;
    let dr = vm
        .cap_context()
        .overlay_snapshot()
        .ok_or("missing overlay")?;
    if !dr.vfs_bins.is_empty() || !dr.vfs_dirs.is_empty() || !dr.net_ops.is_empty() {
        return Err("only local text file operations can be approved".into());
    }
    let mut files = vec![];
    let mut seen = std::collections::HashSet::new();
    for op in &dr.fs_ops {
        let key = crate::capabilities::vfs_key(&op.path)?;
        if !seen.insert(key.clone()) {
            continue;
        }
        let target = safe(&op.path)?;
        let after = dr
            .vfs_files
            .get(&key)
            .ok_or("unsupported operation")?
            .clone()
            .map_or(J::Null, J::Str);
        if matches!(&after,J::Str(t) if t.len()>4_194_304) {
            return Err("output exceeds 4 MiB".into());
        }
        let before = snapshot(&target)?;
        if before != after {
            files.push(obj(vec![
                ("path", s(&op.path)),
                ("before", before),
                ("after", after),
            ]))
        }
    }
    let mut inputs = vec![];
    for name in dr.reads {
        let p = safe(&name)?;
        inputs.push(obj(vec![("path", s(&name)), ("hash", fingerprint(&p)?)]))
    }
    let expires = now() + 900;
    let manifest = obj(vec![
        ("root", s(root.to_str().ok_or("non-UTF8 project")?)),
        ("source", s(raw)),
        ("hash", s(&digest(src.as_bytes()))),
        ("inputs", J::Arr(inputs)),
        ("expires", num(expires)),
        ("files", J::Arr(files.clone())),
        ("nonce", s(&format!("{:?}", std::time::SystemTime::now()))),
    ]);
    let data = encode(&manifest);
    if data.len() > 16 << 20 {
        return Err("plan exceeds 16 MiB".into());
    }
    let id = digest(data.as_bytes());
    let dir = store()?;
    atomic(&dir.join(format!("{id}.plan")), &data)?;
    Ok(obj(vec![
        ("id", s(&id)),
        ("expires", num(expires)),
        ("scope", s("observed local text changes only")),
        ("stdout", s(&vm.take_output())),
        ("effects", parse(&vm.dry_run_json())?),
        ("files", J::Arr(files)),
    ]))
}
pub fn change(op: &str, id: &str) -> R<J> {
    valid_name(id)?;
    let _guard = lock("journal")?;
    let dir = store()?;
    let data = fs::read_to_string(dir.join(format!("{id}.plan")))?;
    if digest(data.as_bytes()) != id {
        return Err("plan integrity check failed".into());
    }
    let m = parse(&data)?;
    if Path::new(field(&m, "root")?) != std::env::current_dir()? {
        return Err("different project".into());
    }
    let state = dir.join(format!("{id}.status"));
    let status = if state.try_exists()? {
        fs::read_to_string(&state)?
    } else {
        "planned".into()
    };
    match (op, status.as_str()) {
        ("apply", "planned") => {
            if !matches!(m.get("expires"),Some(J::Num(t)) if *t>=now() as f64) {
                return Err("expired plan".into());
            }
            if digest(&fs::read(safe(field(&m, "source")?)?)?) != field(&m, "hash")? {
                return Err("source changed".into());
            }
            if let Some(J::Arr(inputs)) = m.get("inputs") {
                for input in inputs {
                    if Some(&fingerprint(&safe(field(input, "path")?)?)?) != input.get("hash") {
                        return Err("input changed".into());
                    }
                }
            }
        }
        ("undo", "applied") | ("recover", "applying" | "undoing") => (),
        _ => return Err(format!("cannot {op} from {status}").into()),
    }
    let Some(J::Arr(files)) = m.get("files") else {
        return Err("invalid plan".into());
    };
    let mut writes = vec![];
    for entry in files {
        let path = field(entry, "path")?;
        let before = entry.get("before").ok_or("missing before")?;
        let after = entry.get("after").ok_or("missing after")?;
        let (from, to) = if op == "apply" {
            (before, after)
        } else {
            (after, before)
        };
        let current = snapshot(&safe(path)?)?;
        if op == "recover" && current == *to {
            continue;
        }
        if current != *from {
            return Err(format!("conflicting edit: {path}").into());
        }
        writes.push((path, from, to));
    }
    atomic(&state, if op == "apply" { "applying" } else { "undoing" })?;
    for (path, from, to) in writes {
        let p = safe(path)?;
        if snapshot(&p)? != *from {
            return Err(format!("concurrent edit: {path}").into());
        }
        match to {
            J::Str(text) => atomic(&p, text)?,
            J::Null => fs::remove_file(p)?,
            _ => return Err("invalid target".into()),
        }
    }
    let done = if op == "apply" { "applied" } else { "undone" };
    atomic(&state, done)?;
    Ok(obj(vec![("id", s(id)), ("status", s(done))]))
}
