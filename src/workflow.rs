//! Project memory and dependency-ordered, checkpointed CLI jobs.
use crate::agent::*;
use std::collections::{BTreeMap, BTreeSet};
pub fn memory(a: &[&str]) -> R<J> {
    let _guard = lock("memory")?;
    let file = store()?.join("memory.json");
    let db = if file.try_exists()? {
        parse(&fs::read_to_string(&file)?)?
    } else {
        obj(vec![("revision", num(0)), ("entries", J::Obj(vec![]))])
    };
    let (Some(J::Num(rev)), Some(J::Obj(entries))) = (db.get("revision"), db.get("entries")) else {
        return Err("invalid store".into());
    };
    let mut items = entries.clone();
    items.retain(|(_, v)| matches!(v.get("expires"),Some(J::Num(t)) if *t==0.0||*t>now() as f64));
    if a == ["list"] {
        return Ok(J::Arr(items.iter().map(|(k, _)| s(k)).collect()));
    }
    let key = *a.get(1).ok_or("memory get|put|delete <key>")?;
    valid_name(key)?;
    let existing = items.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    if matches!(a, ["get", _]) {
        return existing.ok_or("missing or expired key".into());
    }
    let (value, options) = match a {
        ["put", _, raw, rest @ ..] => (Some(parse(raw)?), rest),
        ["delete", _, rest @ ..] if existing.is_some() => (None, rest),
        _ => {
            return Err(
                "memory put <key> <json> [--if-rev N] [--ttl seconds] | delete <key>".into(),
            )
        }
    };
    let mut expiry = 0;
    for pair in options.chunks(2) {
        match pair {
            ["--if-rev", n] => {
                if existing
                    .as_ref()
                    .and_then(|v| v.get("revision"))
                    .cloned()
                    .unwrap_or(num(0))
                    != num(n.parse()?)
                {
                    return Err("revision conflict".into());
                }
            }
            ["--ttl", n] if value.is_some() => {
                let ttl = n.parse::<u32>()?;
                if ttl == 0 {
                    return Err("expected positive ttl".into());
                }
                expiry = now() + ttl as u64
            }
            _ => return Err("invalid memory option".into()),
        }
    }
    let next = J::Num(rev + 1.0);
    items.retain(|(k, _)| k != key);
    if let Some(v) = value {
        items.push((
            key.into(),
            obj(vec![
                ("value", v),
                ("revision", next.clone()),
                ("expires", num(expiry)),
            ]),
        ))
    }
    let text = encode(&obj(vec![
        ("revision", next.clone()),
        ("entries", J::Obj(items)),
    ]));
    if text.len() > 4 << 20 {
        return Err("project quota exceeded".into());
    }
    atomic(&file, &text)?;
    Ok(obj(vec![("key", s(key)), ("revision", next)]))
}
fn array<'a>(j: &'a J, k: &str) -> R<&'a [J]> {
    match j.get(k) {
        Some(J::Arr(v)) => Ok(v),
        None => Ok(&[]),
        _ => Err(format!("expected array {k}").into()),
    }
}
pub fn flow(a: &[&str]) -> R<J> {
    let [action, id] = a else {
        return Err("flow run|resume|status|cancel <workflow.json>".into());
    };
    let text = fs::read_to_string(safe(id)?)?;
    let doc = parse(&text)?;
    let name = field(&doc, "name")?;
    valid_name(name)?;
    let dir = store()?;
    let checkpoint = dir.join(format!("flow-{name}.json"));
    let stop = dir.join(format!("flow-{name}.cancel"));
    if *action == "status" {
        return Ok(parse(&fs::read_to_string(checkpoint)?)?);
    }
    if *action == "cancel" {
        atomic(&stop, "cancel")?;
        return Ok(s("cancellation requested"));
    }
    let _guard = lock(&format!("flow-{name}"))?;
    let mut tasks = BTreeMap::new();
    let mut signature = text;
    for step in array(&doc, "steps")? {
        let key = field(step, "id")?;
        valid_name(key)?;
        let script = safe(field(step, "file")?)?;
        signature.push_str(&digest(&fs::read(&script)?));
        let deps = array(step, "needs")?
            .iter()
            .map(|v| v.as_str().ok_or("expected dependency name"))
            .collect::<Result<Vec<_>, _>>()?;
        let retries = match step.get("retries") {
            None => 0,
            Some(J::Num(n)) if (0.0..=3.0).contains(n) && n.fract() == 0.0 => *n as usize,
            _ => return Err("retries must be 0..3".into()),
        };
        let mut inputs = vec![];
        for k in array(step, "memory")? {
            let value = memory(&["get", k.as_str().ok_or("invalid memory key")?])?;
            signature.push_str(&digest(encode(&value).as_bytes()));
            inputs.push(encode(value.get("value").ok_or("missing value")?))
        }
        if tasks.insert(key, (script, deps, retries, inputs)).is_some() {
            return Err("duplicate step".into());
        }
    }
    if tasks.is_empty() || tasks.len() > 64 {
        return Err("expected 1..64 steps".into());
    }
    let mut checked = BTreeSet::new();
    let mut waves = vec![];
    while checked.len() < tasks.len() {
        let ready: Vec<_> = tasks
            .iter()
            .filter(|(k, (_, d, _, _))| {
                !checked.contains(**k) && d.iter().all(|v| checked.contains(v))
            })
            .map(|(k, _)| *k)
            .take(4)
            .collect();
        if ready.is_empty() {
            return Err("cycle or missing dependency".into());
        }
        checked.extend(ready.iter().copied());
        waves.push(ready);
    }
    let hash = digest(signature.as_bytes());
    let mut results = match *action {
        "run" => vec![],
        "resume" => {
            let previous = parse(&fs::read_to_string(&checkpoint)?)?;
            if field(&previous, "hash")? != hash {
                return Err("workflow or inputs changed".into());
            }
            let Some(J::Obj(items)) = previous.get("outputs") else {
                return Err("bad checkpoint".into());
            };
            items.clone()
        }
        _ => return Err("unknown workflow action".into()),
    };
    if stop.try_exists()? {
        fs::remove_file(&stop)?
    }
    let save = |status: &str, out: &Vec<(String, J)>| -> R<J> {
        let result = obj(vec![
            ("name", s(name)),
            ("hash", s(&hash)),
            ("status", s(status)),
            ("outputs", J::Obj(out.clone())),
        ]);
        atomic(&checkpoint, &encode(&result))?;
        Ok(result)
    };
    save("running", &results)?;
    let exe = std::env::current_exe()?;
    for wave in waves {
        let mut handles = vec![];
        for key in wave {
            if results.iter().any(|(k, _)| k == key) {
                continue;
            }
            let (script, deps, retries, inputs) = &tasks[key];
            let mut args = vec![
                "run".to_string(),
                "--sandbox".into(),
                "--limit-ops".into(),
                "5000000".into(),
                "--timeout".into(),
                "5000".into(),
                "--limit-mem".into(),
                "33554432".into(),
                script.to_str().ok_or("bad path")?.into(),
            ];
            for d in deps {
                args.push(
                    results
                        .iter()
                        .find(|(k, _)| k == d)
                        .and_then(|(_, v)| v.as_str())
                        .ok_or("missing output")?
                        .trim_end()
                        .to_owned(),
                )
            }
            args.extend(inputs.clone());
            let (exe, stop, retries) = (exe.clone(), stop.clone(), *retries);
            handles.push((
                key,
                std::thread::spawn(move || -> Result<String, String> {
                    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
                    for n in 0..=retries {
                        if stop.exists() {
                            return Err("cancelled".into());
                        }
                        let (out, err, code) = crate::mcp::run_child_captured(
                            &exe,
                            &args,
                            std::time::Duration::from_secs(7),
                        )?;
                        if code == Some(0) {
                            return if out.len() <= 16384 {
                                Ok(out)
                            } else {
                                Err("output exceeds 16 KiB".into())
                            };
                        }
                        if n == retries {
                            return Err(err);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100 << n));
                    }
                    unreachable!()
                }),
            ));
        }
        let mut failure = None;
        for (key, h) in handles {
            match h.join().map_err(|_| "worker panic")? {
                Ok(out) => {
                    results.push((key.into(), s(&out)));
                    save("running", &results)?;
                }
                Err(e) => failure = Some(format!("{key}: {e}")),
            }
        }
        if stop.exists() {
            save("cancelled", &results)?;
            return Err("cancelled".into());
        }
        if let Some(e) = failure {
            save("failed", &results)?;
            return Err(e.into());
        }
    }
    save("completed", &results)
}
