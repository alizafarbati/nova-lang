//! Nova networking builtins (v0.8, wave 11) — extension module.
//!
//! Follows the frozen stdlib-module contract used by `builtins_json.rs`:
//! `names()` / `docs()` / `call(rel, args)`, where `rel` is the 0-based index
//! into `names()` and `docs()[i].name == names()[i]` for every i.
//!
//! Design notes
//! ------------
//! * TCP sockets live in a global, Mutex-protected handle table:
//!   `tcp_connect` returns an int handle (starting at 1, monotonic, never
//!   reused) and every other `tcp_*` builtin takes it back. A stale handle
//!   can therefore never alias a newer connection.
//! * Every connection gets a 5 s connect timeout and 5 s read/write
//!   timeouts by default; `set_timeout(handle, ms)` overrides the read/write
//!   timeouts (0 clears them, i.e. block forever).
//! * `tcp_recv` returns nil at end of stream and decodes the received bytes
//!   as lossy UTF-8 (`max` is clamped to 16 MiB).
//! * `http_get` speaks plain HTTP/1.1 over the same std-only stack: it parses
//!   `http://host[:port]/path`, sends `GET ... Connection: close`, reads the
//!   status line and headers, and returns the response body. `Content-Length`
//!   and `Transfer-Encoding: chunked` bodies are decoded exactly; a body with
//!   neither is read until EOF (a read timeout returns what arrived). Non-2xx
//!   statuses are errors and the body is capped at 8 MiB. `https://` is
//!   rejected with `http_get: https not supported (no TLS)` because Nova has
//!   no TLS stack (zero dependencies).
//! * Every builtin here is gated by [`crate::capabilities`] exactly like
//!   `builtins_io`: when network access is disabled it returns
//!   `<name>: net: disabled by NOVA_SANDBOX` without touching the network.
//!   The gate starts disabled when `NOVA_SANDBOX=1` is set at first use.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs, UdpSocket};
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::builtins::BuiltinDoc;
use crate::value::Value;

const NAMES: &[&str] = &[
    "tcp_connect",
    "tcp_send",
    "tcp_recv",
    "tcp_close",
    "tcp_shutdown",
    "http_get",
    "dns_lookup",
    "local_ip",
    "set_timeout",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "tcp_connect", signature: "tcp_connect(host, port) -> int", description: "Open a TCP connection to host:port and return an int handle for the other tcp builtins; connect times out after 5 s and the socket gets 5 s read/write timeouts by default.", category: "net" },
    BuiltinDoc { name: "tcp_send", signature: "tcp_send(handle, data) -> int", description: "Send the whole string data over the TCP connection handle; returns the number of bytes (UTF-8) sent.", category: "net" },
    BuiltinDoc { name: "tcp_recv", signature: "tcp_recv(handle, max) -> string|nil", description: "Read up to max bytes from the TCP connection handle and return them as a (lossy UTF-8) string, or nil at end of stream; max must be positive and is clamped to 16 MiB.", category: "net" },
    BuiltinDoc { name: "tcp_close", signature: "tcp_close(handle) -> nil", description: "Close the TCP connection handle (freeing its table slot); errors on an unknown handle.", category: "net" },
    BuiltinDoc { name: "tcp_shutdown", signature: "tcp_shutdown(handle) -> nil", description: "Shut down both directions of the TCP connection handle without closing it; errors on an unknown handle.", category: "net" },
    BuiltinDoc { name: "http_get", signature: "http_get(url) -> string", description: "Fetch http://host[:port]/path and return the response body; decodes Content-Length and chunked bodies, errors on non-2xx status, rejects https (no TLS) and caps the body at 8 MiB.", category: "net" },
    BuiltinDoc { name: "dns_lookup", signature: "dns_lookup(host) -> array", description: "Resolve host to an array of unique IP address strings (IPv4 and IPv6).", category: "net" },
    BuiltinDoc { name: "local_ip", signature: "local_ip() -> string|nil", description: "Best-effort local IP address used for the default route, or nil when it cannot be determined; no packets are sent.", category: "net" },
    BuiltinDoc { name: "set_timeout", signature: "set_timeout(handle, ms) -> nil", description: "Set the read and write timeout of the TCP connection handle to ms milliseconds; 0 clears the timeout (block forever).", category: "net" },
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
    let name = match NAMES.get(rel as usize) {
        Some(n) => *n,
        None => return Err(format!("unknown builtin id {}", rel)),
    };
    match name {
        "tcp_connect" => b_tcp_connect(&args),
        "tcp_send" => b_tcp_send(&args),
        "tcp_recv" => b_tcp_recv(&args),
        "tcp_close" => b_tcp_close(&args),
        "tcp_shutdown" => b_tcp_shutdown(&args),
        "http_get" => b_http_get(&args),
        "dns_lookup" => b_dns_lookup(&args),
        "local_ip" => b_local_ip(&args),
        "set_timeout" => b_set_timeout(&args),
        _ => Err(format!("unknown builtin id {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// shelf: constants, handle table, shared helpers
// ---------------------------------------------------------------------------

/// Default connect timeout in milliseconds.
const CONNECT_TIMEOUT_MS: u64 = 5_000;
/// Default read/write timeout applied to every socket, in milliseconds.
const IO_TIMEOUT_MS: u64 = 5_000;
/// Largest body `http_get` will buffer.
const MAX_HTTP_BODY: usize = 8 * 1024 * 1024;
/// Largest response header block `http_get` will buffer.
const MAX_HTTP_HEAD: usize = 64 * 1024;
/// Largest single `tcp_recv` allocation (the `max` argument is clamped here).
const MAX_RECV: i64 = 16 * 1024 * 1024;

/// Open TCP connections, keyed by their int handle. `Mutex::new(Vec::new())`
/// is const-initializable, so no lazy statics are needed.
static HANDLES: Mutex<Vec<(i64, TcpStream)>> = Mutex::new(Vec::new());
/// Next handle to hand out; handles are monotonic and never reused.
static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

/// Lock the handle table, recovering from a poisoned mutex.
fn handles() -> std::sync::MutexGuard<'static, Vec<(i64, TcpStream)>> {
    HANDLES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

fn arr_val(v: Vec<Value>) -> Value {
    Value::Array(Rc::new(RefCell::new(v)))
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn need_str(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

fn need_int(name: &str, v: &Value) -> Result<i64, String> {
    v.as_int()
        .ok_or_else(|| format!("{} expects an int, got {}", name, v.type_name()))
}

/// Capability gate: a disabled network capability blocks every operation.
fn net_allowed(name: &str) -> Result<(), String> {
    crate::capabilities::check(crate::capabilities::Perm::NetConnect, name)
}

/// Map an I/O error to `<name>: <reason>`, naming timeouts explicitly.
fn io_err(name: &str, e: std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            format!("{}: timed out", name)
        }
        _ => format!("{}: {}", name, e),
    }
}

/// Apply the default socket options (5 s read/write timeouts, no Nagle).
fn tune(stream: &TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(IO_TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(IO_TIMEOUT_MS)));
    let _ = stream.set_nodelay(true);
}

/// Resolve `host:port` and connect to the first address that accepts,
/// within [`CONNECT_TIMEOUT_MS`].
fn connect_stream(name: &str, host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("{}: cannot resolve '{}': {}", name, host, e))?;
    let mut last: Option<std::io::Error> = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, Duration::from_millis(CONNECT_TIMEOUT_MS)) {
            Ok(stream) => {
                tune(&stream);
                return Ok(stream);
            }
            Err(e) => last = Some(e),
        }
    }
    match last {
        Some(e) => Err(format!("{}: cannot connect to {}:{}: {}", name, host, port, e)),
        None => Err(format!("{}: cannot resolve '{}': no addresses", name, host)),
    }
}

/// Borrow the connection for `handle`, or explain that it is gone.
fn stream_mut<'a>(
    name: &str,
    table: &'a mut Vec<(i64, TcpStream)>,
    handle: i64,
) -> Result<&'a mut TcpStream, String> {
    table
        .iter_mut()
        .find(|(id, _)| *id == handle)
        .map(|(_, stream)| stream)
        .ok_or_else(|| format!("{}: unknown handle {}", name, handle))
}

// ---------------------------------------------------------------------------
// builtin wrappers
// ---------------------------------------------------------------------------

fn b_tcp_connect(args: &[Value]) -> Result<Value, String> {
    arity("tcp_connect", args, 2)?;
    let host = need_str("tcp_connect", &args[0])?;
    let port = need_int("tcp_connect", &args[1])?;
    if !(0..=65535).contains(&port) {
        return Err(format!("tcp_connect: port out of range: {}", port));
    }
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net(
            "tcp_connect",
            &format!("{}:{}", host, port),
            None,
            None,
        );
        return Ok(Value::Int(crate::capabilities::dry_run_next_tcp_handle()));
    }
    net_allowed("tcp_connect")?;
    let stream = connect_stream("tcp_connect", host.as_str(), port as u16)?;
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    handles().push((handle, stream));
    Ok(Value::Int(handle))
}

fn b_tcp_send(args: &[Value]) -> Result<Value, String> {
    arity("tcp_send", args, 2)?;
    let handle = need_int("tcp_send", &args[0])?;
    let data = need_str("tcp_send", &args[1])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net(
            "tcp_send",
            &format!("handle:{}", handle),
            None,
            Some(data.len()),
        );
        return Ok(Value::Int(data.len() as i64));
    }
    net_allowed("tcp_send")?;
    let mut table = handles();
    let stream = stream_mut("tcp_send", &mut table, handle)?;
    stream
        .write_all(data.as_bytes())
        .map_err(|e| io_err("tcp_send", e))?;
    Ok(Value::Int(data.len() as i64))
}

fn b_tcp_recv(args: &[Value]) -> Result<Value, String> {
    arity("tcp_recv", args, 2)?;
    let handle = need_int("tcp_recv", &args[0])?;
    let max = need_int("tcp_recv", &args[1])?;
    if max <= 0 {
        return Err(format!("tcp_recv: max must be positive, got {}", max));
    }
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net(
            "tcp_recv",
            &format!("handle:{}", handle),
            None,
            Some(max.min(MAX_RECV) as usize),
        );
        return Ok(str_val(String::new()));
    }
    net_allowed("tcp_recv")?;
    let max = max.min(MAX_RECV) as usize;
    let mut buf = vec![0u8; max];
    let mut table = handles();
    let stream = stream_mut("tcp_recv", &mut table, handle)?;
    let n = stream.read(&mut buf).map_err(|e| io_err("tcp_recv", e))?;
    if n == 0 {
        return Ok(Value::Nil);
    }
    Ok(str_val(String::from_utf8_lossy(&buf[..n]).into_owned()))
}

fn b_tcp_close(args: &[Value]) -> Result<Value, String> {
    arity("tcp_close", args, 1)?;
    let handle = need_int("tcp_close", &args[0])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net(
            "tcp_close",
            &format!("handle:{}", handle),
            None,
            None,
        );
        return Ok(Value::Nil);
    }
    net_allowed("tcp_close")?;
    let mut table = handles();
    let pos = table
        .iter()
        .position(|(id, _)| *id == handle)
        .ok_or_else(|| format!("tcp_close: unknown handle {}", handle))?;
    let (_, stream) = table.remove(pos);
    drop(stream); // dropping the TcpStream closes the socket
    Ok(Value::Nil)
}

fn b_tcp_shutdown(args: &[Value]) -> Result<Value, String> {
    arity("tcp_shutdown", args, 1)?;
    let handle = need_int("tcp_shutdown", &args[0])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net(
            "tcp_shutdown",
            &format!("handle:{}", handle),
            None,
            None,
        );
        return Ok(Value::Nil);
    }
    net_allowed("tcp_shutdown")?;
    let mut table = handles();
    let stream = stream_mut("tcp_shutdown", &mut table, handle)?;
    stream
        .shutdown(Shutdown::Both)
        .map_err(|e| io_err("tcp_shutdown", e))?;
    Ok(Value::Nil)
}

fn b_set_timeout(args: &[Value]) -> Result<Value, String> {
    arity("set_timeout", args, 2)?;
    let handle = need_int("set_timeout", &args[0])?;
    let ms = need_int("set_timeout", &args[1])?;
    if ms < 0 {
        return Err(format!("set_timeout: timeout must be >= 0, got {}", ms));
    }
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net(
            "set_timeout",
            &format!("handle:{}", handle),
            None,
            None,
        );
        return Ok(Value::Nil);
    }
    net_allowed("set_timeout")?;
    let timeout = if ms == 0 {
        None
    } else {
        Some(Duration::from_millis(ms as u64))
    };
    let mut table = handles();
    let stream = stream_mut("set_timeout", &mut table, handle)?;
    stream
        .set_read_timeout(timeout)
        .map_err(|e| io_err("set_timeout", e))?;
    stream
        .set_write_timeout(timeout)
        .map_err(|e| io_err("set_timeout", e))?;
    Ok(Value::Nil)
}

fn b_dns_lookup(args: &[Value]) -> Result<Value, String> {
    arity("dns_lookup", args, 1)?;
    let host = need_str("dns_lookup", &args[0])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net("dns_lookup", host.as_str(), None, None);
        return Ok(arr_val(Vec::new()));
    }
    net_allowed("dns_lookup")?;
    let addrs = (host.as_str(), 0u16)
        .to_socket_addrs()
        .map_err(|e| format!("dns_lookup: cannot resolve '{}': {}", host, e))?;
    let mut seen: Vec<String> = Vec::new();
    for addr in addrs {
        let ip = addr.ip().to_string();
        if !seen.contains(&ip) {
            seen.push(ip);
        }
    }
    Ok(arr_val(seen.into_iter().map(str_val).collect()))
}

fn b_local_ip(args: &[Value]) -> Result<Value, String> {
    arity("local_ip", args, 0)?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net("local_ip", "local", None, None);
        return Ok(Value::Nil);
    }
    net_allowed("local_ip")?;
    // Connecting a UDP socket sends no packets; it only asks the OS which
    // local address would be used to route to the probe target.
    for probe in ["8.8.8.8:80", "192.0.2.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    return Ok(str_val(addr.ip().to_string()));
                }
            }
        }
    }
    Ok(Value::Nil)
}

fn b_http_get(args: &[Value]) -> Result<Value, String> {
    arity("http_get", args, 1)?;
    let url = need_str("http_get", &args[0])?;
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net("http_get", url.as_str(), Some("GET"), None);
        return Ok(str_val(String::new()));
    }
    net_allowed("http_get")?;
    http_get_impl(url.as_str())
}

// ---------------------------------------------------------------------------
// http_get: URL parsing + a tiny HTTP/1.1 response reader
// ---------------------------------------------------------------------------

/// Parse `http://host[:port]/path` into (host, port, path).
fn parse_http_url(url: &str) -> Result<(String, u16, String), String> {
    let (scheme, rest) = match url.find("://") {
        Some(pos) => (&url[..pos], &url[pos + 3..]),
        None => {
            return Err("http_get: invalid url (expected http://host[:port]/path)".to_string())
        }
    };
    if scheme.eq_ignore_ascii_case("https") {
        return Err("http_get: https not supported (no TLS)".to_string());
    }
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(format!("http_get: unsupported scheme '{}'", scheme));
    }

    let (authority, raw_path) = match rest.find(['/', '?', '#']) {
        Some(pos) => (&rest[..pos], &rest[pos..]),
        None => (rest, "/"),
    };
    let path = raw_path.split('#').next().unwrap_or("/");
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{}", path)
    };

    let (host, port) = parse_authority(authority)?;
    Ok((host, port, path))
}

/// Split `[userinfo@]host[:port]` (IPv6 hosts in brackets) into (host, port).
fn parse_authority(authority: &str) -> Result<(String, u16), String> {
    let authority = match authority.rfind('@') {
        Some(pos) => &authority[pos + 1..],
        None => authority,
    };
    if authority.is_empty() {
        return Err("http_get: missing host".to_string());
    }
    let (host, port_str) = match authority.strip_prefix('[') {
        Some(bracketed) => match bracketed.find(']') {
            Some(end) => {
                let host = &bracketed[..end];
                let after = &bracketed[end + 1..];
                match after.strip_prefix(':') {
                    Some(port) => (host, Some(port)),
                    None if after.is_empty() => (host, None),
                    None => return Err("http_get: invalid url authority".to_string()),
                }
            }
            None => return Err("http_get: invalid IPv6 host".to_string()),
        },
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    if host.is_empty() {
        return Err("http_get: missing host".to_string());
    }
    let port = match port_str {
        None | Some("") => 80,
        Some(p) => p
            .parse::<u16>()
            .map_err(|_| format!("http_get: invalid port '{}'", p))?,
    };
    Ok((host.to_string(), port))
}

/// Read the status line plus headers, skipping 1xx interim responses.
fn read_http_head(reader: &mut BufReader<TcpStream>) -> Result<(u16, Vec<(String, String)>), String> {
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| io_err("http_get", e))?;
        if n == 0 {
            return Err("http_get: connection closed before response".to_string());
        }
        let mut parts = line.split_whitespace();
        let version = parts.next().unwrap_or("");
        let code = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/") {
            return Err(format!(
                "http_get: malformed status line '{}'",
                line.trim_end()
            ));
        }
        let status: u16 = code
            .parse()
            .map_err(|_| format!("http_get: malformed status code '{}'", code))?;

        let mut headers: Vec<(String, String)> = Vec::new();
        let mut total = line.len();
        loop {
            let mut header = String::new();
            let n = reader
                .read_line(&mut header)
                .map_err(|e| io_err("http_get", e))?;
            if n == 0 {
                return Err("http_get: connection closed in headers".to_string());
            }
            total += n;
            if total > MAX_HTTP_HEAD {
                return Err("http_get: response headers too large".to_string());
            }
            if header == "\r\n" || header == "\n" {
                break;
            }
            let header = header.trim_end_matches(['\r', '\n']);
            match header.split_once(':') {
                Some((k, v)) => headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string())),
                None => headers.push((header.to_ascii_lowercase(), String::new())),
            }
        }
        if (100..200).contains(&status) {
            continue; // interim response: read the real one next
        }
        return Ok((status, headers));
    }
}

/// Decode a `Transfer-Encoding: chunked` body.
fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| io_err("http_get", e))?;
        if n == 0 {
            return Err("http_get: truncated chunked body".to_string());
        }
        let size_text = line.trim_end_matches(['\r', '\n']);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("http_get: invalid chunk size '{}'", size_text))?;
        if size == 0 {
            // Consume the trailer section up to its blank line.
            loop {
                let mut trailer = String::new();
                let n = reader
                    .read_line(&mut trailer)
                    .map_err(|e| io_err("http_get", e))?;
                if n == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            return Ok(out);
        }
        if out.len() + size > MAX_HTTP_BODY {
            return Err(format!(
                "http_get: response body too large (>{} bytes)",
                MAX_HTTP_BODY
            ));
        }
        let mut chunk = vec![0u8; size];
        reader
            .read_exact(&mut chunk)
            .map_err(|e| io_err("http_get", e))?;
        out.extend_from_slice(&chunk);
        // Every chunk is followed by CRLF.
        let mut end = String::new();
        reader
            .read_line(&mut end)
            .map_err(|e| io_err("http_get", e))?;
    }
}

fn http_get_impl(url: &str) -> Result<Value, String> {
    let (host, port, path) = parse_http_url(url)?;
    let mut stream = connect_stream("http_get", &host, port)?;

    let host_header = if port == 80 {
        host.clone()
    } else if host.contains(':') {
        format!("[{}]:{}", host, port)
    } else {
        format!("{}:{}", host, port)
    };
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Nova/{}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        path,
        host_header,
        env!("CARGO_PKG_VERSION")
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| io_err("http_get", e))?;
    stream.flush().map_err(|e| io_err("http_get", e))?;

    let mut reader = BufReader::new(stream);
    let (status, headers) = read_http_head(&mut reader)?;
    if !(200..=299).contains(&status) {
        return Err(format!("http_get: HTTP status {}", status));
    }

    let content_length = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .map(|(_, v)| {
            v.parse::<usize>()
                .map_err(|_| format!("http_get: invalid Content-Length '{}'", v))
        })
        .transpose()?;
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));

    let body: Vec<u8> = if chunked {
        read_chunked_body(&mut reader)?
    } else if let Some(len) = content_length {
        if len > MAX_HTTP_BODY {
            return Err(format!(
                "http_get: response body too large ({} bytes)",
                len
            ));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| io_err("http_get", e))?;
        buf
    } else {
        // No framing: read until EOF; a timeout returns what arrived so far.
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > MAX_HTTP_BODY {
                        return Err(format!(
                            "http_get: response body too large (>{} bytes)",
                            MAX_HTTP_BODY
                        ));
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(e) => return Err(io_err("http_get", e)),
            }
        }
        buf
    };
    Ok(str_val(String::from_utf8_lossy(&body).into_owned()))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::net::{IpAddr, TcpListener};

    /// Tests mutate the process-wide capabilities, so they serialize here.
    static CAPS_LOCK: Mutex<()> = Mutex::new(());

    /// Restores the capabilities on drop (even when a test panics).
    struct CapsRestore(crate::capabilities::Caps);
    impl Drop for CapsRestore {
        fn drop(&mut self) {
            crate::capabilities::set(self.0);
        }
    }

    /// Serialize tests and run `f` with every capability enabled.
    fn with_caps<T>(f: impl FnOnce() -> T) -> T {
        let _guard = CAPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let restore = CapsRestore(crate::capabilities::get());
        crate::capabilities::set(crate::capabilities::Caps::all());
        let out = f();
        drop(restore);
        out
    }

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn i(x: i64) -> Value {
        Value::Int(x)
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
    fn list(v: &Value) -> Vec<Value> {
        v.as_array().expect("expected array").borrow().clone()
    }

    /// Bind an ephemeral localhost port and serve one canned HTTP response
    /// to the first client (reading its request headers first).
    fn serve_once(response: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let port = listener.local_addr().expect("local addr").port();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut req: Vec<u8> = Vec::new();
                let mut buf = [0u8; 512];
                loop {
                    match sock.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if req.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = sock.write_all(response.as_bytes());
            }
        });
        port
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 9, "expected 9 net builtins");
        assert_eq!(
            ns,
            &[
                "tcp_connect",
                "tcp_send",
                "tcp_recv",
                "tcp_close",
                "tcp_shutdown",
                "http_get",
                "dns_lookup",
                "local_ip",
                "set_timeout"
            ]
        );
        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert_eq!(d.category, "net", "category of {}", n);
        }
        assert_eq!(seen.len(), 9);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        with_caps(|| {
            assert_eq!(call(9, vec![]).unwrap_err(), "unknown builtin id 9");
            assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
            for &n in names() {
                if n == "local_ip" {
                    let e = err(n, vec![Value::Nil]);
                    assert!(
                        e.contains("local_ip") && e.contains("expects 0 argument(s)"),
                        "{}",
                        e
                    );
                    continue;
                }
                let e = err(n, vec![]);
                assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
                assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
            }
            assert_eq!(err("tcp_connect", vec![s("h")]), "tcp_connect expects 2 argument(s)");
            assert_eq!(err("tcp_connect", vec![i(1), i(2)]), "tcp_connect expects a string, got int");
            assert_eq!(err("tcp_connect", vec![s("h"), s("p")]), "tcp_connect expects an int, got string");
            assert_eq!(err("tcp_send", vec![s("h"), s("x")]), "tcp_send expects an int, got string");
            assert_eq!(err("tcp_send", vec![i(1), i(2)]), "tcp_send expects a string, got int");
            assert_eq!(err("tcp_recv", vec![i(1)]), "tcp_recv expects 2 argument(s)");
            assert_eq!(err("set_timeout", vec![i(1)]), "set_timeout expects 2 argument(s)");
        });
    }

    // ----- dns / local ip ---------------------------------------------------

    #[test]
    fn dns_lookup_localhost() {
        with_caps(|| {
            let v = ok("dns_lookup", vec![s("localhost")]);
            let ips = list(&v);
            assert!(!ips.is_empty(), "localhost must resolve to at least one address");
            let mut unique: HashSet<String> = HashSet::new();
            for ip in ips {
                let t = text(&ip);
                assert!(t.parse::<IpAddr>().is_ok(), "not an IP: {}", t);
                assert!(unique.insert(t), "duplicate address in dns_lookup result");
            }
            assert_eq!(err("dns_lookup", vec![i(1)]), "dns_lookup expects a string, got int");
        });
    }

    #[test]
    fn local_ip_is_string_or_nil() {
        with_caps(|| {
            let v = ok("local_ip", vec![]);
            match v.as_str() {
                Some(t) => assert!(t.as_str().parse::<IpAddr>().is_ok(), "not an IP: {}", t),
                None => assert!(v.is_nil(), "local_ip must return a string or nil, got {}", v.type_name()),
            }
        });
    }

    // ----- tcp --------------------------------------------------------------

    #[test]
    fn tcp_roundtrip_with_listener() {
        with_caps(|| {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let server = std::thread::spawn(move || {
                let (mut sock, _) = listener.accept().expect("accept");
                let mut got = [0u8; 4];
                sock.read_exact(&mut got).expect("read ping");
                assert_eq!(&got, b"ping");
                sock.write_all(b"pong").expect("write pong");
                // sock drops here -> connection closes -> client sees EOF
            });

            let h = ok("tcp_connect", vec![s("127.0.0.1"), i(port as i64)]);
            let handle = h.as_int().expect("handle is int");
            assert!(handle > 0, "handles start at 1, got {}", handle);
            assert_eq!(ok("tcp_send", vec![h.clone(), s("ping")]).as_int(), Some(4));
            assert_eq!(text(&ok("tcp_recv", vec![h.clone(), i(4)])), "pong");
            assert!(ok("tcp_recv", vec![h.clone(), i(10)]).is_nil(), "EOF must be nil");
            assert!(ok("tcp_close", vec![h]).is_nil());
            server.join().expect("server thread");
        });
    }

    #[test]
    fn tcp_handle_lifecycle_and_errors() {
        with_caps(|| {
            assert_eq!(err("tcp_send", vec![i(9999), s("x")]), "tcp_send: unknown handle 9999");
            assert_eq!(err("tcp_close", vec![i(9999)]), "tcp_close: unknown handle 9999");
            assert_eq!(err("tcp_shutdown", vec![i(9999)]), "tcp_shutdown: unknown handle 9999");
            assert_eq!(err("tcp_recv", vec![i(9999), i(0)]), "tcp_recv: max must be positive, got 0");
            assert_eq!(err("tcp_recv", vec![i(9999), i(-1)]), "tcp_recv: max must be positive, got -1");
            assert_eq!(err("set_timeout", vec![i(9999), i(-5)]), "set_timeout: timeout must be >= 0, got -5");
            assert_eq!(err("tcp_connect", vec![s("127.0.0.1"), i(70000)]), "tcp_connect: port out of range: 70000");

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let server = std::thread::spawn(move || {
                if let Ok((mut sock, _)) = listener.accept() {
                    let mut b = [0u8; 1];
                    let _ = sock.read(&mut b); // returns 0 after client shutdown
                }
            });
            let h = ok("tcp_connect", vec![s("127.0.0.1"), i(port as i64)]);
            let handle = h.as_int().expect("handle");
            assert!(ok("set_timeout", vec![h.clone(), i(250)]).is_nil());
            assert!(ok("set_timeout", vec![h.clone(), i(0)]).is_nil());
            assert!(ok("tcp_shutdown", vec![h.clone()]).is_nil());
            assert!(ok("tcp_close", vec![h.clone()]).is_nil());
            assert_eq!(err("tcp_close", vec![h]), format!("tcp_close: unknown handle {}", handle));
            server.join().expect("server thread");
        });
    }

    #[test]
    fn tcp_connect_refused_and_bad_host() {
        with_caps(|| {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            drop(listener);
            let e = err("tcp_connect", vec![s("127.0.0.1"), i(port as i64)]);
            assert!(e.starts_with("tcp_connect: cannot connect"), "{}", e);

            let e = err("tcp_connect", vec![s("no-such-host.invalid"), i(80)]);
            assert!(e.starts_with("tcp_connect: cannot resolve"), "{}", e);

            let e = err("dns_lookup", vec![s("no-such-host.invalid")]);
            assert!(e.starts_with("dns_lookup: cannot resolve"), "{}", e);
        });
    }

    // ----- http -------------------------------------------------------------

    const RESP_OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello http";
    const RESP_CHUNKED: &str =
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n6\r\n chunk\r\n0\r\n\r\n";
    const RESP_UNTIL_EOF: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nuntil eof";
    const RESP_404: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope";

    #[test]
    fn http_get_reads_local_responses() {
        with_caps(|| {
            let port = serve_once(RESP_OK);
            assert_eq!(
                text(&ok("http_get", vec![s(&format!("http://127.0.0.1:{}/hello", port))])),
                "hello http"
            );
            let port = serve_once(RESP_CHUNKED);
            assert_eq!(
                text(&ok("http_get", vec![s(&format!("http://127.0.0.1:{}/chunked", port))])),
                "hello chunk"
            );
            let port = serve_once(RESP_UNTIL_EOF);
            assert_eq!(
                text(&ok("http_get", vec![s(&format!("http://localhost:{}/eof", port))])),
                "until eof"
            );
        });
    }

    #[test]
    fn http_get_error_paths() {
        with_caps(|| {
            assert_eq!(
                err("http_get", vec![s("https://example.com/")]),
                "http_get: https not supported (no TLS)"
            );
            assert_eq!(
                err("http_get", vec![s("ftp://example.com/")]),
                "http_get: unsupported scheme 'ftp'"
            );
            assert_eq!(
                err("http_get", vec![s("example.com")]),
                "http_get: invalid url (expected http://host[:port]/path)"
            );
            assert_eq!(err("http_get", vec![s("http:///no-host")]), "http_get: missing host");
            assert_eq!(
                err("http_get", vec![s("http://host:notaport/")]),
                "http_get: invalid port 'notaport'"
            );
            assert_eq!(err("http_get", vec![i(1)]), "http_get expects a string, got int");

            let port = serve_once(RESP_404);
            assert_eq!(
                err("http_get", vec![s(&format!("http://127.0.0.1:{}/", port))]),
                "http_get: HTTP status 404"
            );

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            drop(listener);
            let e = err("http_get", vec![s(&format!("http://127.0.0.1:{}/", port))]);
            assert!(e.starts_with("http_get: cannot connect"), "{}", e);
        });
    }

    // ----- sandbox ----------------------------------------------------------

    #[test]
    fn sandbox_gates_network_ops() {
        with_caps(|| {
            crate::capabilities::set(crate::capabilities::Caps { net_connect: false, ..crate::capabilities::Caps::all() });
            let probes: Vec<(&str, Vec<Value>)> = vec![
                ("tcp_connect", vec![s("127.0.0.1"), i(1)]),
                ("tcp_send", vec![i(1), s("x")]),
                ("tcp_recv", vec![i(1), i(1)]),
                ("tcp_close", vec![i(1)]),
                ("tcp_shutdown", vec![i(1)]),
                ("http_get", vec![s("http://127.0.0.1:1/")]),
                ("dns_lookup", vec![s("localhost")]),
                ("local_ip", vec![]),
                ("set_timeout", vec![i(1), i(1)]),
            ];
            assert_eq!(probes.len(), names().len(), "probe every net builtin");
            for (n, a) in probes {
                assert_eq!(err(n, a), format!("{}: net: disabled by NOVA_SANDBOX", n));
            }
        });
    }
}
