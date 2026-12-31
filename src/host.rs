//! Opt-in scheduling and a single entry point for host operations.
use crate::agent::*;

pub(crate) fn compact(a: &[&str]) -> J {
    let mut items = vec![];
    for sig in [
        "print(...values)",
        "len(value)",
        "push(array, value)",
        "pop(array)",
        "str(value)",
        "int(value)",
        "float(value)",
        "type(value)",
        "assert(condition, [message])",
        "range(start, end)",
    ] {
        if a.is_empty() || a.contains(&"core") || a.contains(&sig.split('(').next().unwrap()) {
            items.push(s(sig));
        }
    }
    items.extend(
        crate::builtins::docs()
            .iter()
            .filter(|d| a.is_empty() || a.contains(&d.category) || a.contains(&d.name))
            .map(|d| s(d.signature)),
    );
    J::Arr(items)
}
fn host(a: &[&str]) -> R<J> {
    match a {
        ["run", path] if path.ends_with(".nova") => crate::journal::plan(path),
        [action @ ("run" | "resume" | "cancel" | "status"), path] => {
            crate::workflow::flow(&[action, path])
        }
        ["undo" | "apply" | "recover" | "fix" | "plan" | "memory" | "tools" | "ai", ..] => {
            let args = a.iter().map(|v| v.to_string()).collect::<Vec<_>>();
            crate::agent::dispatch(&args)
        }
        _ => Err("agent run|resume|cancel|status|plan|fix <file> | apply|undo|recover <id> --approve | memory ... | catalog [category] | logs".into()),
    }
}

pub fn agent(a: &[&str]) -> R<J> {
    if let ["catalog", rest @ ..] = a {
        return Ok(compact(rest));
    }
    let path = store()?.join("events.jsonl");
    if path.is_symlink() {
        return Err("invalid event log".into());
    }
    if a == ["logs"] {
        if !path.try_exists()? {
            return Ok(J::Arr(vec![]));
        }
        let _guard = lock("events")?;
        let records = fs::read_to_string(path)?;
        return Ok(J::Arr(
            records
                .lines()
                .rev()
                .take(100)
                .map(parse)
                .collect::<Result<Vec<_>, _>>()?,
        ));
    }
    let run_id = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    let event = |status: &str| -> R<()> {
        let _guard = lock("events")?;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let row = obj(vec![
            ("run_id", s(&run_id)),
            ("at", num(now())),
            ("command", s(a.first().copied().unwrap_or(""))),
            ("status", s(status)),
        ]);
        writeln!(file, "{}", encode(&row))?;
        file.sync_data()?;
        Ok(())
    };
    event("started")?;
    let result = host(a);
    event(if result.is_err() {
        "failed"
    } else {
        "finished"
    })?;
    Ok(obj(vec![("run_id", s(&run_id)), ("output", result?)]))
}
fn record(name: &str, path: &str, period: u64, due: u64, enabled: bool, hash: &str) -> J {
    obj(vec![
        ("name", s(name)),
        ("file", s(path)),
        ("seconds", num(period)),
        ("next", num(due)),
        ("enabled", J::Bool(enabled)),
        ("hash", s(hash)),
    ])
}
fn number(j: &J, k: &str) -> R<u64> {
    match j.get(k) {
        Some(J::Num(n)) if n.fract() == 0.0 && *n > 0.0 && *n < 1e14 => Ok(*n as u64),
        _ => Err("bad interval".into()),
    }
}
fn fingerprint(file: &str) -> R<String> {
    let mut bytes = fs::read(safe(file)?)?;
    let j = parse(std::str::from_utf8(&bytes)?)?;
    let Some(J::Arr(steps)) = j.get("steps") else {
        return Err("expected steps".into());
    };
    for step in steps {
        bytes.extend_from_slice(digest(&fs::read(safe(field(step, "file")?)?)?).as_bytes());
    }
    Ok(digest(&bytes))
}
pub fn jobs(a: &[&str]) -> R<J> {
    let _guard = lock("jobs")?;
    let dir = store()?;
    if let ["add", name, path, seconds, "--approve"] = a {
        valid_name(name)?;
        let interval = seconds.parse::<u32>()? as u64;
        if interval == 0 {
            return Err("interval must be positive".into());
        }
        let file = dir.join(format!("job-{name}.json"));
        if file.try_exists()? {
            return Err("job exists".into());
        }
        let job = record(name, path, interval, now(), true, &fingerprint(path)?);
        atomic(&file, &encode(&job))?;
        return Ok(job);
    }
    if !matches!(
        a,
        ["list"] | ["run-due"] | ["disable", _] | ["enable", _, "--approve"]
    ) {
        return Err("jobs add <name> <workflow.json> <seconds> --approve | list | disable <name> | enable <name> --approve | run-due".into());
    }
    let mut results = vec![];
    for entry in fs::read_dir(dir)? {
        let file = entry?.path();
        let filename = file.file_name().unwrap().to_string_lossy();
        if !filename.starts_with("job-") || !filename.ends_with(".json") || file.is_symlink() {
            continue;
        }
        let j = parse(&fs::read_to_string(&file)?)?;
        let name = field(&j, "name")?;
        let path = field(&j, "file")?;
        let period = number(&j, "seconds")?;
        let due = number(&j, "next")?;
        let hash = field(&j, "hash")?;
        let enabled = j.get("enabled") == Some(&J::Bool(true));
        match a {
            ["list"] => results.push(j),
            ["run-due"] if enabled && due <= now() => {
                if fingerprint(path).as_deref().ok() != Some(hash) {
                    results.push(obj(vec![
                        ("job", s(name)),
                        ("ok", J::Bool(false)),
                        ("error", s("inputs changed; re-enable to approve")),
                    ]));
                    continue;
                }
                // Claim before dispatch. Missed occurrences coalesce and failures wait until next tick.
                let next = due + ((now().saturating_sub(due)) / period + 1) * period;
                atomic(
                    &file,
                    &encode(&record(name, path, period, next, true, hash)),
                )?;
                let outcome = agent(&["run", path]);
                results.push(obj(vec![
                    ("job", s(name)),
                    ("ok", J::Bool(outcome.is_ok())),
                    ("result", outcome.unwrap_or_else(|e| s(&e.to_string()))),
                ]));
            }
            [op @ ("enable" | "disable"), target, ..] if name == *target => {
                let enable = *op == "enable";
                let hash = if enable {
                    fingerprint(path)?
                } else {
                    hash.to_owned()
                };
                let updated = record(name, path, period, due, enable, &hash);
                atomic(&file, &encode(&updated))?;
                return Ok(updated);
            }
            _ => (),
        }
    }
    if a.len() > 1 {
        return Err("unknown job".into());
    }
    Ok(J::Arr(results))
}
