//! Optional, explicitly authorized local stdio MCP providers.
use crate::agent::*;
use std::{
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
struct Client {
    child: std::process::Child,
    input: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
    deadline: Instant,
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Client {
    fn start(conf: &J) -> R<Self> {
        let cmd = field(conf, "command")?;
        if !Path::new(cmd).is_absolute() {
            return Err("use an absolute trusted provider executable".into());
        }
        let mut command = Command::new(cmd);
        if let Some(J::Arr(args)) = conf.get("args") {
            for arg in args {
                command.arg(arg.as_str().ok_or("invalid argument")?);
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take().ok_or("provider stdin")?;
        let mut out = BufReader::new(child.stdout.take().ok_or("provider stdout")?);
        let (tx, lines) = std::sync::mpsc::sync_channel(4);
        std::thread::spawn(move || loop {
            let mut line = String::new();
            if !matches!(
                out.by_ref().take(1_048_577).read_line(&mut line),
                Ok(1..=1_048_576)
            ) || tx.send(line).is_err()
            {
                break;
            }
        });
        let mut client = Self {
            child,
            input,
            lines,
            deadline: Instant::now() + Duration::from_secs(20),
        };
        let init = client.rpc(
            1,
            "initialize",
            obj(vec![
                ("protocolVersion", s("2025-03-26")),
                ("capabilities", obj(vec![])),
                (
                    "clientInfo",
                    obj(vec![("name", s("nova")), ("version", s(crate::VERSION))]),
                ),
            ]),
        )?;
        if !matches!(
            field(&init, "protocolVersion")?,
            "2025-03-26" | "2024-11-05" | "2025-06-18" | "2025-11-25"
        ) {
            return Err("unsupported protocol".into());
        }
        writeln!(
            client.input,
            "{}",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        )?;
        Ok(client)
    }
    fn rpc(&mut self, id: u64, method: &str, params: J) -> R<J> {
        let msg = encode(&obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", num(id)),
            ("method", s(method)),
            ("params", params),
        ]));
        writeln!(self.input, "{msg}")?;
        loop {
            let t = self
                .deadline
                .checked_duration_since(Instant::now())
                .ok_or("provider timeout")?;
            let response = parse(&self.lines.recv_timeout(t)?)?;
            if response.get("id").is_none() {
                continue;
            }
            if response.get("id") != Some(&num(id)) || response.get("error").is_some() {
                return Err("provider RPC failed".into());
            }
            return response
                .get("result")
                .cloned()
                .ok_or("missing provider result".into());
        }
    }
}
fn validate(data: &J, schema: &J) -> R<()> {
    let J::Obj(fields) = data else {
        return Err("expected object".into());
    };
    if let Some(J::Arr(required)) = schema.get("required") {
        for key in required {
            if data.get(key.as_str().ok_or("bad schema")?).is_none() {
                return Err("required field missing".into());
            }
        }
    }
    for (key, v) in fields {
        let prop = schema
            .get("properties")
            .and_then(|props| props.get(key))
            .ok_or("unknown field")?;
        let ok = match (field(prop, "type")?, v) {
            ("string", J::Str(_)) | ("boolean", J::Bool(_)) | ("array", J::Arr(_)) => true,
            ("number", J::Num(x)) => x.is_finite(),
            ("integer", J::Num(x)) => x.fract() == 0.0,
            ("object", J::Obj(_)) => validate(v, prop).is_ok(),
            _ => false,
        };
        if !ok {
            return Err(format!("wrong type for {key}").into());
        }
    }
    Ok(())
}
fn invoke(conf: &J, name: &str, args: J) -> R<J> {
    let Some(J::Arr(names)) = conf.get("allow") else {
        return Err("no allowed tools".into());
    };
    if !names.contains(&s(name)) {
        return Err("tool denied by allow list".into());
    }
    let mut client = Client::start(conf)?;
    let listing = client.rpc(2, "tools/list", obj(vec![]))?;
    let Some(J::Arr(tools)) = listing.get("tools") else {
        return Err("bad catalog".into());
    };
    let tool = tools
        .iter()
        .find(|t| t.get("name") == Some(&s(name)))
        .ok_or("unknown tool")?;
    validate(&args, tool.get("inputSchema").ok_or("missing schema")?)?;
    let result = client.rpc(
        3,
        "tools/call",
        obj(vec![("name", s(name)), ("arguments", args)]),
    )?;
    if result.get("isError") == Some(&J::Bool(true)) {
        return Err("tool reported failure".into());
    }
    Ok(result)
}
fn load(path: &str) -> R<J> {
    Ok(parse(&fs::read_to_string(safe(path)?)?)?)
}
pub fn tools(a: &[&str]) -> R<J> {
    match a{
 ["list",config,"--approve"]=>Client::start(&load(config)?)?.rpc(2,"tools/list",obj(vec![])),
 ["call",config,name,input,"--approve"]=>invoke(&load(config)?,name,load(input)?),
 ["openapi",file]=>{
 let spec=load(file)?;let Some(J::Obj(paths))=spec.get("paths")else{return Err("no paths".into())};
 let mut result=vec![];
 for (path,entry) in paths{for method in ["get","post","put","patch","delete"]{if let Some(op)=entry.get(method){
 result.push(obj(vec![("name",op.get("operationId").cloned().unwrap_or_else(||s(&format!("{method} {path}")))),("method",s(method)),("path",s(path)),("parameters",op.get("parameters").cloned().unwrap_or(J::Arr(vec![]))),("body",op.get("requestBody").cloned().unwrap_or(J::Null))]))
 }}}
 Ok(J::Arr(result))
 },
 _=>Err("tools list <config> --approve | call <config> <tool> <input.json> --approve | openapi <spec.json>".into())}
}
pub fn ai(a: &[&str]) -> R<J> {
    let ["extract", config, input, schema, "--approve"] = a else {
        return Err("ai extract <config> <text-file> <schema.json> --approve".into());
    };
    let conf = load(config)?;
    let schema = load(schema)?;
    let text = fs::read_to_string(safe(input)?)?;
    if text.len() > 65536 {
        return Err("input exceeds 64 KiB".into());
    }
    let (Some(J::Num(limit)), Some(J::Num(cost))) = (conf.get("budget"), conf.get("cost")) else {
        return Err("configure budget and cost in integer credits".into());
    };
    if cost.fract() != 0.0 || limit.fract() != 0.0 || *cost < 1.0 || *limit > 1e12 {
        return Err("invalid credits".into());
    }
    let key = field(&conf, "account")?;
    valid_name(key)?;
    let spent = {
        let _guard = lock("credits")?;
        let path = store()?.join(format!("credits-{key}"));
        let spent = if path.try_exists()? {
            fs::read_to_string(&path)?.parse::<u64>()?
        } else {
            0
        };
        if spent as f64 + cost > *limit {
            return Err("budget exhausted".into());
        }
        let next = spent + *cost as u64;
        atomic(&path, &next.to_string())?;
        next
    };
    let result = invoke(
        &conf,
        field(&conf, "model_tool")?,
        obj(vec![
            ("text", s(&text)),
            ("schema_json", s(&encode(&schema))),
        ]),
    )?;
    let data = result
        .get("structuredContent")
        .ok_or("missing structured content")?;
    validate(data, &schema)?;
    Ok(obj(vec![
        ("data", data.clone()),
        ("reserved_total", num(spent)),
    ]))
}
