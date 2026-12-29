//! Nova HTTP client builtins (v0.9) — extension module.
//!
//! Follows the frozen stdlib-module contract used by `builtins_json.rs`:
//! `names()` / `docs()` / `call(rel, args)`, where `rel` is the 0-based index
//! into `names()` and `docs()[i].name == names()[i]` for every i.
//!
//! Design notes
//! ------------
//! * `url_parse` is a pure RFC 3986 splitter: it returns a map with the keys
//!   `scheme`, `host`, `port`, `path`, `query` and `fragment` in that order.
//!   `port` is the explicit port as an int, or nil when the URL relies on the
//!   scheme default; every other field is a string ("" when absent). Userinfo
//!   is stripped and IPv6 brackets are removed from the host, while the path
//!   and query stay percent-encoded exactly as written.
//! * `url_encode_component` / `url_decode_component` implement RFC 3986
//!   percent-encoding for a single component: the unreserved bytes
//!   `A-Z a-z 0-9 - . _ ~` are never encoded, every other byte becomes `%XX`
//!   (uppercase hex), so " " becomes "%20". Decoding accepts upper- and
//!   lowercase hex, treats `+` as a literal plus (this is not form encoding),
//!   and rejects truncated/non-hex escapes and non-UTF-8 results.
//! * `http_request` speaks HTTP/1.1 over `std::net::TcpStream` (zero
//!   dependencies): it sends `Connection: close`, reads the status line and
//!   headers (skipping 1xx interim responses), and decodes `Content-Length`
//!   and `Transfer-Encoding: chunked` bodies exactly (a body with neither is
//!   read to EOF). All statuses are normal results: the returned map is
//!   `{"status": int, "headers": map, "body": string}` with lowercase header
//!   names (repeated names joined with ", ") and the body as lossy UTF-8
//!   capped at 8 MiB.
//! * Redirects (301/302/303/307/308 with a `Location` header) are followed up
//!   to 5 times: 303 switches to GET (except HEAD) and 301/302 switch POST to
//!   GET, each dropping the body; relative Locations resolve against the
//!   current URL.
//! * HTTPS: on Windows `http_request` speaks TLS 1.2/1.3 through SChannel
//!   (secur32.dll) with certificate chain validation against the Windows
//!   trust store, so `https://` URLs work with zero crates; on other
//!   platforms `https://` fails with
//!   `http_request: https not supported (no TLS backend on this build)`.
//! * The network builtins are gated by [`crate::capabilities`]: when network
//!   access is disabled they return `http_request: net: disabled by
//!   NOVA_SANDBOX` without touching the network (the pure URL helpers stay
//!   available).

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::rc::Rc;
use std::time::Duration;

use crate::builtins::BuiltinDoc;
use crate::value::{map_get, map_set, Value};

const NAMES: &[&str] = &[
    "url_parse",
    "url_encode_component",
    "url_decode_component",
    "http_request",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "url_parse", signature: "url_parse(url) -> map", description: "Split url into a map with the keys scheme, host, port, path, query and fragment: port is the explicit port as an int (nil when the URL relies on the scheme default), the other fields are strings (\"\" when absent), userinfo is stripped, IPv6 brackets are removed from the host, and path/query stay percent-encoded as written.", category: "http" },
    BuiltinDoc { name: "url_encode_component", signature: "url_encode_component(s) -> string", description: "Percent-encode s as one RFC 3986 URI component: the unreserved bytes A-Z a-z 0-9 - . _ ~ are kept, every other UTF-8 byte becomes %XX with uppercase hex, so a space becomes %20.", category: "http" },
    BuiltinDoc { name: "url_decode_component", signature: "url_decode_component(s) -> string", description: "Decode %XX escapes in s as one RFC 3986 URI component (upper- and lowercase hex accepted, '+' stays a literal plus); errors on a truncated or non-hex escape and on decoded bytes that are not valid UTF-8.", category: "http" },
    BuiltinDoc { name: "http_request", signature: "http_request(method, url, headers?, body?) -> map", description: "Send an HTTP/1.1 request and return a map {status, headers, body}: method is an HTTP token, headers is an optional map of string names to string values, body an optional string (Content-Length is added automatically); plain http only, follows up to 5 redirects (301/302/303/307/308, 303 and POST on 301/302 switch to GET), decodes chunked and Content-Length bodies, lowercase header names with repeats joined by ', ', body capped at 8 MiB.", category: "http" },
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
        "url_parse" => b_url_parse(&args),
        "url_encode_component" => b_url_encode_component(&args),
        "url_decode_component" => b_url_decode_component(&args),
        "http_request" => b_http_request(&args),
        _ => Err(format!("unknown builtin id {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

/// Connect timeout for `http_request`, in milliseconds.
const CONNECT_TIMEOUT_MS: u64 = 5_000;
/// Read/write timeout applied to every socket, in milliseconds.
const IO_TIMEOUT_MS: u64 = 5_000;
/// Largest response body `http_request` will buffer.
const MAX_HTTP_BODY: usize = 8 * 1024 * 1024;
/// Largest response header block `http_request` will buffer.
const MAX_HTTP_HEAD: usize = 64 * 1024;
/// How many redirects `http_request` follows before giving up.
const MAX_REDIRECTS: usize = 5;

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

/// A fresh map plus the cell backing it (no panicking accessor needed).
fn map_new() -> (Value, Rc<RefCell<Vec<(Value, Value)>>>) {
    let cell = Rc::new(RefCell::new(Vec::new()));
    (Value::Map(cell.clone()), cell)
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

/// Resolve `host:port` and connect to the first address that accepts,
/// within [`CONNECT_TIMEOUT_MS`], then apply the default socket timeouts.
fn connect_stream(name: &str, host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("{}: cannot resolve '{}': {}", name, host, e))?;
    let mut last: Option<std::io::Error> = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, Duration::from_millis(CONNECT_TIMEOUT_MS)) {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(IO_TIMEOUT_MS)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(IO_TIMEOUT_MS)));
                let _ = stream.set_nodelay(true);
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

/// RFC 3986 token characters (used for methods and header names).
fn valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
        })
}

// ---------------------------------------------------------------------------
// URL parsing (RFC 3986 split)
// ---------------------------------------------------------------------------

/// One parsed URL: the same six fields `url_parse` publishes.
struct ParsedUrl {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
    query: String,
    fragment: String,
}

/// RFC 3986 scheme: ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ).
fn valid_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Split `[userinfo@]host[:port]` (IPv6 hosts in brackets, brackets removed)
/// into (host, port); an empty port means "no explicit port".
fn parse_authority(authority: &str) -> Result<(String, Option<u16>), String> {
    let authority = match authority.rfind('@') {
        Some(pos) => &authority[pos + 1..],
        None => authority,
    };
    let (host, port_str) = match authority.strip_prefix('[') {
        Some(bracketed) => match bracketed.find(']') {
            Some(end) => {
                let host = &bracketed[..end];
                let after = &bracketed[end + 1..];
                match after.strip_prefix(':') {
                    Some(port) => (host, Some(port)),
                    None if after.is_empty() => (host, None),
                    None => return Err("invalid url authority".to_string()),
                }
            }
            None => return Err("invalid IPv6 host".to_string()),
        },
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    let port = match port_str {
        None | Some("") => None,
        Some(p) => Some(
            p.parse::<u16>()
                .map_err(|_| format!("invalid port '{}'", p))?,
        ),
    };
    Ok((host.to_string(), port))
}

/// Split a URL into its RFC 3986 components; errors carry a bare reason
/// (the caller prefixes the builtin name).
fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    if url.is_empty() {
        return Err("empty url".to_string());
    }
    let colon = url.find(':').ok_or_else(|| "missing scheme".to_string())?;
    let scheme = &url[..colon];
    if !valid_scheme(scheme) {
        return Err(format!("invalid scheme '{}'", scheme));
    }
    let mut rest = &url[colon + 1..];
    let mut host = String::new();
    let mut port = None;
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (h, p) = parse_authority(&after[..end])?;
        host = h;
        port = p;
        rest = &after[end..];
    }
    let (before_frag, fragment) = match rest.find('#') {
        Some(pos) => (&rest[..pos], &rest[pos + 1..]),
        None => (rest, ""),
    };
    let (path, query) = match before_frag.find('?') {
        Some(pos) => (&before_frag[..pos], &before_frag[pos + 1..]),
        None => (before_frag, ""),
    };
    Ok(ParsedUrl {
        scheme: scheme.to_string(),
        host,
        port,
        path: path.to_string(),
        query: query.to_string(),
        fragment: fragment.to_string(),
    })
}

fn b_url_parse(args: &[Value]) -> Result<Value, String> {
    arity("url_parse", args, 1)?;
    let url = need_str("url_parse", &args[0])?;
    let p = parse_url(&url).map_err(|e| format!("url_parse: {}", e))?;
    let (out, cell) = map_new();
    map_set(&cell, str_val("scheme".to_string()), str_val(p.scheme));
    map_set(&cell, str_val("host".to_string()), str_val(p.host));
    map_set(
        &cell,
        str_val("port".to_string()),
        match p.port {
            Some(n) => Value::Int(n as i64),
            None => Value::Nil,
        },
    );
    map_set(&cell, str_val("path".to_string()), str_val(p.path));
    map_set(&cell, str_val("query".to_string()), str_val(p.query));
    map_set(&cell, str_val("fragment".to_string()), str_val(p.fragment));
    Ok(out)
}

// ---------------------------------------------------------------------------
// percent-encoding (RFC 3986)
// ---------------------------------------------------------------------------

/// `%XX` with uppercase hex.
fn push_hex(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[(b >> 4) as usize] as char);
    out.push(HEX[(b & 0x0f) as usize] as char);
}

/// Encode one URI component: unreserved bytes pass through, everything else
/// is percent-encoded byte-wise (UTF-8 input yields UTF-8 escapes).
fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => push_hex(&mut out, b),
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode one URI component: `%XX` escapes become bytes, everything else is
/// literal (including `+`); the result must be valid UTF-8.
fn decode_component(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(format!("truncated percent-escape at byte {}", i));
            }
            match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push((hi << 4) | lo);
                    i += 3;
                }
                _ => return Err(format!("invalid percent-escape at byte {}", i)),
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "decoded bytes are not valid UTF-8".to_string())
}

fn b_url_encode_component(args: &[Value]) -> Result<Value, String> {
    arity("url_encode_component", args, 1)?;
    let s = need_str("url_encode_component", &args[0])?;
    Ok(str_val(encode_component(&s)))
}

fn b_url_decode_component(args: &[Value]) -> Result<Value, String> {
    arity("url_decode_component", args, 1)?;
    let s = need_str("url_decode_component", &args[0])?;
    let decoded = decode_component(&s).map_err(|e| format!("url_decode_component: {}", e))?;
    Ok(str_val(decoded))
}

// ---------------------------------------------------------------------------
// http_request: a tiny HTTP/1.1 client over std::net
// ---------------------------------------------------------------------------

/// One HTTP response, as returned by [`send_once`].
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    /// First value of a (lowercase) header name.
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }
}

fn b_http_request(args: &[Value]) -> Result<Value, String> {
    if !(2..=4).contains(&args.len()) {
        return Err("http_request expects 2 to 4 argument(s)".to_string());
    }
    let method = need_str("http_request", &args[0])?;
    let url = need_str("http_request", &args[1])?;
    let headers = match args.get(2) {
        Some(v) if !v.is_nil() => header_pairs(v)?,
        _ => Vec::new(),
    };
    let body = match args.get(3) {
        Some(v) if !v.is_nil() => Some(need_str("http_request", v)?.as_str().to_string()),
        _ => None,
    };
    if crate::capabilities::is_dry_run() {
        crate::capabilities::dry_run_record_net(
            "http_request",
            url.as_str(),
            Some(method.as_str()),
            body.as_ref().map(|b| b.len()),
        );
        let (out, cell) = map_new();
        {
            let mut pairs = cell.borrow_mut();
            pairs.push((str_val("status".to_string()), Value::Int(0)));
            pairs.push((str_val("headers".to_string()), map_new().0));
            pairs.push((str_val("body".to_string()), str_val(String::new())));
            pairs.push((str_val("dry_run".to_string()), Value::Bool(true)));
        }
        return Ok(out);
    }
    net_allowed("http_request")?;
    http_request_impl(method.as_str(), url.as_str(), &headers, body.as_deref())
}

/// Validate and copy the optional headers map (string names and values only).
fn header_pairs(v: &Value) -> Result<Vec<(String, String)>, String> {
    let m = v
        .as_map()
        .ok_or_else(|| format!("http_request expects a map, got {}", v.type_name()))?;
    let pairs = m.borrow();
    let mut out = Vec::with_capacity(pairs.len());
    for (key, val) in pairs.iter() {
        let name = key.as_str().ok_or_else(|| {
            format!(
                "http_request: header name must be a string, got {}",
                key.type_name()
            )
        })?;
        let value = val.as_str().ok_or_else(|| {
            format!(
                "http_request: header '{}' expects a string value, got {}",
                name,
                val.type_name()
            )
        })?;
        out.push((name.as_str().to_string(), value.as_str().to_string()));
    }
    Ok(out)
}

/// Rebuild `host[:port]` for a Host header or a relative Location.
fn authority_string(p: &ParsedUrl) -> String {
    let host = if p.host.contains(':') {
        format!("[{}]", p.host)
    } else {
        p.host.clone()
    };
    match p.port {
        Some(port) => format!("{}:{}", host, port),
        None => host,
    }
}

/// Resolve a Location header against the URL it came from (RFC 3986 §5.2,
/// simplified: absolute, network-path, absolute-path, query, fragment and
/// relative-path references).
fn resolve_location(base: &str, location: &str) -> String {
    if location.is_empty() {
        return base.to_string();
    }
    if let Some(colon) = location.find(':') {
        if valid_scheme(&location[..colon]) && !location[..colon].contains('/') {
            return location.to_string();
        }
    }
    let p = match parse_url(base) {
        Ok(p) => p,
        Err(_) => return location.to_string(),
    };
    let authority = authority_string(&p);
    if let Some(rest) = location.strip_prefix("//") {
        return format!("{}://{}", p.scheme, rest);
    }
    if location.starts_with('/') {
        return format!("{}://{}{}", p.scheme, authority, location);
    }
    if location.starts_with('?') {
        return format!("{}://{}{}{}", p.scheme, authority, p.path, location);
    }
    if location.starts_with('#') {
        let base_path = if p.query.is_empty() {
            p.path.clone()
        } else {
            format!("{}?{}", p.path, p.query)
        };
        return format!("{}://{}{}{}", p.scheme, authority, base_path, location);
    }
    // Relative path: replace the last segment of the base path.
    let dir = match p.path.rfind('/') {
        Some(pos) => &p.path[..=pos],
        None => "/",
    };
    format!("{}://{}{}{}", p.scheme, authority, dir, location)
}

/// Send the request, following redirects, and return the final response map.
fn http_request_impl(
    method: &str,
    url: &str,
    extra_headers: &[(String, String)],
    body: Option<&str>,
) -> Result<Value, String> {
    if !valid_token(method) {
        return Err(format!("http_request: invalid method '{}'", method));
    }
    if url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("http_request: invalid url (whitespace or control character)".to_string());
    }
    for (name, value) in extra_headers {
        if !valid_token(name) {
            return Err(format!("http_request: invalid header name '{}'", name));
        }
        if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(format!("http_request: invalid header value for '{}'", name));
        }
    }

    let mut current = url.to_string();
    let mut method = method.to_string();
    let mut body: Option<String> = body.map(|s| s.to_string());
    let mut followed = 0usize;
    loop {
        let parsed = parse_url(&current).map_err(|e| format!("http_request: {}", e))?;
        if parsed.scheme.eq_ignore_ascii_case("https") {
            #[cfg(not(windows))]
            return Err(
                "http_request: https not supported (no TLS backend on this build)".to_string(),
            );
        } else if !parsed.scheme.eq_ignore_ascii_case("http") {
            return Err(format!(
                "http_request: unsupported scheme '{}'",
                parsed.scheme
            ));
        }
        if parsed.host.is_empty() {
            return Err("http_request: missing host".to_string());
        }
        let response = send_once(&method, &parsed, extra_headers, body.as_deref())?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(location) = response.header("location") {
                if followed >= MAX_REDIRECTS {
                    return Err(format!(
                        "http_request: too many redirects ({})",
                        MAX_REDIRECTS
                    ));
                }
                followed += 1;
                current = resolve_location(&current, &location);
                match response.status {
                    303 if !method.eq_ignore_ascii_case("HEAD") => {
                        method = "GET".to_string();
                        body = None;
                    }
                    301 | 302 if method.eq_ignore_ascii_case("POST") => {
                        method = "GET".to_string();
                        body = None;
                    }
                    _ => {}
                }
                continue;
            }
        }
        return Ok(response_map(&response));
    }
}

/// Publish a [`Response`] as the Nova result map.
fn response_map(response: &Response) -> Value {
    let (out, cell) = map_new();
    map_set(
        &cell,
        str_val("status".to_string()),
        Value::Int(response.status as i64),
    );
    let (headers, header_cell) = map_new();
    for (name, value) in &response.headers {
        let key = str_val(name.clone());
        let joined = match map_get(&header_cell, &key).and_then(|prev| prev.as_str()) {
            Some(previous) => format!("{}, {}", previous.as_str(), value),
            None => value.clone(),
        };
        map_set(&header_cell, key, str_val(joined));
    }
    map_set(&cell, str_val("headers".to_string()), headers);
    map_set(
        &cell,
        str_val("body".to_string()),
        str_val(response.body.clone()),
    );
    out
}

/// One request/response exchange over a fresh connection.
fn send_once(
    method: &str,
    url: &ParsedUrl,
    extra_headers: &[(String, String)],
    body: Option<&str>,
) -> Result<Response, String> {
    let https = url.scheme.eq_ignore_ascii_case("https");
    let port = url.port.unwrap_or(if https { 443 } else { 80 });
    let mut stream = open_conn("http_request", &url.host, port, https)?;

    let mut path = if url.path.is_empty() {
        "/".to_string()
    } else {
        url.path.clone()
    };
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    if !url.query.is_empty() {
        path.push('?');
        path.push_str(&url.query);
    }

    let host_header = match (port, url.host.contains(':')) {
        (80, _) if !https => url.host.clone(),
        (443, _) if https => url.host.clone(),
        (_, true) => format!("[{}]:{}", url.host, port),
        (_, false) => format!("{}:{}", url.host, port),
    };

    let mut headers: Vec<(String, String)> = vec![
        ("Host".to_string(), host_header),
        (
            "User-Agent".to_string(),
            format!("Nova/{}", env!("CARGO_PKG_VERSION")),
        ),
        ("Accept".to_string(), "*/*".to_string()),
        ("Connection".to_string(), "close".to_string()),
    ];
    let has_content_length = extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
    if let Some(b) = body {
        if !has_content_length {
            headers.push(("Content-Length".to_string(), b.len().to_string()));
        }
    }
    for (name, value) in extra_headers {
        if body.is_none() && name.eq_ignore_ascii_case("content-length") {
            continue; // nothing is sent, so a stale length would desync the request
        }
        match headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            Some((_, v)) => *v = value.clone(),
            None => headers.push((name.clone(), value.clone())),
        }
    }

    let mut request = format!("{} {} HTTP/1.1\r\n", method, path);
    for (name, value) in &headers {
        request.push_str(name);
        request.push_str(": ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|e| io_err("http_request", e))?;
    if let Some(b) = body {
        stream
            .write_all(b.as_bytes())
            .map_err(|e| io_err("http_request", e))?;
    }
    stream.flush().map_err(|e| io_err("http_request", e))?;

    let mut reader = BufReader::new(stream);
    let (status, headers) = read_http_head(&mut reader)?;
    let no_body = method.eq_ignore_ascii_case("HEAD") || status == 204 || status == 304;
    let body = if no_body {
        String::new()
    } else {
        read_http_body(&mut reader, &headers)?
    };
    Ok(Response {
        status,
        headers,
        body,
    })
}

/// Read the status line plus headers, skipping 1xx interim responses.
fn read_http_head(
    reader: &mut BufReader<Conn>,
) -> Result<(u16, Vec<(String, String)>), String> {
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| io_err("http_request", e))?;
        if n == 0 {
            return Err("http_request: connection closed before response".to_string());
        }
        let mut parts = line.split_whitespace();
        let version = parts.next().unwrap_or("");
        let code = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/") {
            return Err(format!(
                "http_request: malformed status line '{}'",
                line.trim_end()
            ));
        }
        let status: u16 = code
            .parse()
            .map_err(|_| format!("http_request: malformed status code '{}'", code))?;

        let mut headers: Vec<(String, String)> = Vec::new();
        let mut total = line.len();
        loop {
            let mut header = String::new();
            let n = reader
                .read_line(&mut header)
                .map_err(|e| io_err("http_request", e))?;
            if n == 0 {
                return Err("http_request: connection closed in headers".to_string());
            }
            total += n;
            if total > MAX_HTTP_HEAD {
                return Err("http_request: response headers too large".to_string());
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
            continue; // interim response: the real one follows
        }
        return Ok((status, headers));
    }
}

/// Decode a `Transfer-Encoding: chunked` body (including the trailer).
fn read_chunked_body(reader: &mut BufReader<Conn>) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| io_err("http_request", e))?;
        if n == 0 {
            return Err("http_request: truncated chunked body".to_string());
        }
        let size_text = line.trim_end_matches(['\r', '\n']);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("http_request: invalid chunk size '{}'", size_text))?;
        if size == 0 {
            loop {
                let mut trailer = String::new();
                let n = reader
                    .read_line(&mut trailer)
                    .map_err(|e| io_err("http_request", e))?;
                if n == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            return Ok(out);
        }
        if out.len() + size > MAX_HTTP_BODY {
            return Err(format!(
                "http_request: response body too large (>{} bytes)",
                MAX_HTTP_BODY
            ));
        }
        let mut chunk = vec![0u8; size];
        reader
            .read_exact(&mut chunk)
            .map_err(|e| io_err("http_request", e))?;
        out.extend_from_slice(&chunk);
        let mut end = String::new();
        reader
            .read_line(&mut end)
            .map_err(|e| io_err("http_request", e))?;
    }
}

/// Read the response body as a lossy UTF-8 string, honoring chunked framing,
/// then Content-Length, then read-to-EOF.
fn read_http_body(
    reader: &mut BufReader<Conn>,
    headers: &[(String, String)],
) -> Result<String, String> {
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let content_length = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .map(|(_, v)| {
            v.parse::<usize>()
                .map_err(|_| format!("http_request: invalid Content-Length '{}'", v))
        })
        .transpose()?;
    let body: Vec<u8> = if chunked {
        read_chunked_body(reader)?
    } else if let Some(len) = content_length {
        if len > MAX_HTTP_BODY {
            return Err(format!("http_request: response body too large ({} bytes)", len));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| io_err("http_request", e))?;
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
                            "http_request: response body too large (>{} bytes)",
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
                Err(e) => return Err(io_err("http_request", e)),
            }
        }
        buf
    };
    Ok(String::from_utf8_lossy(&body).into_owned())
}

// ---------------------------------------------------------------------------
// connection: plain TCP, or TLS over it on Windows
// ---------------------------------------------------------------------------

/// One HTTP connection: a plain socket or a TLS session over one.
enum Conn {
    Plain(TcpStream),
    #[cfg(windows)]
    Tls(Box<tls::TlsStream>),
    /// TLS via the system `openssl` CLI (non-Windows fallback, zero crates).
    #[allow(dead_code)]
    TlsCli(Box<tls_cli::TlsPipe>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(buf),
            #[cfg(windows)]
            Conn::Tls(t) => t.read(buf),
            Conn::TlsCli(t) => t.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(buf),
            #[cfg(windows)]
            Conn::Tls(t) => t.write(buf),
            Conn::TlsCli(t) => t.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            #[cfg(windows)]
            Conn::Tls(t) => t.flush(),
            Conn::TlsCli(t) => t.flush(),
        }
    }
}

/// Connect to `host:port`, wrapping the socket in TLS when asked.
fn open_conn(name: &str, host: &str, port: u16, tls: bool) -> Result<Conn, String> {
    if tls && !cfg!(windows) {
        return tls_cli::connect(name, host, port).map(|p| Conn::TlsCli(Box::new(p)));
    }
    let sock = connect_stream(name, host, port)?;
    if !tls {
        return Ok(Conn::Plain(sock));
    }
    #[cfg(windows)]
    {
        tls::TlsStream::connect(sock, host).map(|t| Conn::Tls(Box::new(t)))
    }
    #[cfg(not(windows))]
    {
        let _ = sock;
        Err(format!(
            "{}: https not supported (no TLS backend on this build)",
            name
        ))
    }
}

/// TLS through the system `openssl` command-line client: the zero-crate
/// fallback on platforms without SChannel (Linux, macOS). Needs an `openssl`
/// binary on PATH; the certificate chain and hostname are verified.
mod tls_cli {
    use std::io::{self, Read, Write};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

    pub struct TlsPipe {
        child: Child,
        input: ChildStdin,
        output: ChildStdout,
    }

    pub fn connect(name: &str, host: &str, port: u16) -> Result<TlsPipe, String> {
        crate::capabilities::check(crate::capabilities::Perm::ProcessSpawn, name)?;
        let target = format!("{}:{}", host, port);
        let mut child = Command::new("openssl")
            .args([
                "s_client",
                "-quiet",
                "-verify_return_error",
                "-verify_hostname",
                host,
                "-servername",
                host,
                "-connect",
                &target,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                format!(
                    "{}: https on this platform needs the 'openssl' command on PATH ({})",
                    name, e
                )
            })?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| format!("{}: cannot open openssl stdin", name))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| format!("{}: cannot open openssl stdout", name))?;
        Ok(TlsPipe {
            child,
            input,
            output,
        })
    }

    impl Read for TlsPipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.output.read(buf)
        }
    }

    impl Write for TlsPipe {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.input.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.input.flush()
        }
    }

    impl Drop for TlsPipe {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// TLS 1.2/1.3 client on top of SChannel (`secur32.dll`), zero crates.
///
/// The unsafe surface is confined to this module. Every buffer handed to
/// SChannel is a live local allocation for the duration of the call, and the
/// credential/context handles are released in `Drop`. Certificate chains are validated by SChannel against the Windows
/// trust store (`SCH_CRED_AUTO_CRED_VALIDATION`), and the server name is
/// additionally checked against the certificate's DNS names.
#[cfg(windows)]
mod tls {
    use std::ffi::c_void;
    use std::io::{self, Read, Write};
    use std::net::TcpStream;
    use std::ptr;

    // -- Win32 types -------------------------------------------------------

    /// `SecHandle`: two pointer-sized opaque values (16 bytes on x64).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SecHandle {
        dw_lower: usize,
        dw_upper: usize,
    }

    type CredHandle = SecHandle;
    type CtxtHandle = SecHandle;

    /// `SECURITY_INTEGER` / `TimeStamp`: two 32-bit halves (8 bytes on x64).
    #[repr(C)]
    struct TimeStamp {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    /// `SecBuffer`: `{u32 cbBuffer; u32 BufferType; void *pvBuffer}` (16 bytes).
    #[repr(C)]
    struct SecBuffer {
        cb_buffer: u32,
        buffer_type: u32,
        pv_buffer: *mut c_void,
    }

    /// `SecBufferDesc`: `{u32 ulVersion; u32 cBuffers; SecBuffer *pBuffers}`.
    #[repr(C)]
    struct SecBufferDesc {
        ul_version: u32,
        c_buffers: u32,
        p_buffers: *mut SecBuffer,
    }

    /// `SecPkgContext_StreamSizes`: five `u32`s (20 bytes).
    #[repr(C)]
    struct SecPkgContextStreamSizes {
        cb_header: u32,
        cb_trailer: u32,
        cb_maximum_message: u32,
        c_buffers: u32,
        cb_block_size: u32,
    }

    /// `SCHANNEL_CRED` (88 bytes on x64), field order from `schannel.h`.
    #[repr(C)]
    struct SchannelCred {
        dw_version: u32,
        c_creds: u32,
        pa_cred: *mut c_void,
        h_root_store: *mut c_void,
        c_mappers: u32,
        aph_mappers: *mut c_void,
        c_supported_algs: u32,
        palg_supported_algs: *mut c_void,
        grbit_enabled_protocols: u32,
        dw_minimum_cipher_strength: u32,
        dw_maximum_cipher_strength: u32,
        dw_session_lifespan: u32,
        dw_flags: u32,
        dw_cred_format: u32,
    }

    // -- constants ---------------------------------------------------------

    type SecStatus = i32;

    const SEC_E_OK: SecStatus = 0;
    const SEC_I_CONTINUE_NEEDED: SecStatus = 0x0009_0312;
    const SEC_I_CONTEXT_EXPIRED: SecStatus = 0x0009_0317;
    const SEC_I_RENEGOTIATE: SecStatus = 0x0009_0321;
    const SEC_I_INCOMPLETE_CREDENTIALS: SecStatus = 0x0009_0324;
    const SEC_E_INCOMPLETE_MESSAGE: SecStatus = 0x8009_0318u32 as i32;
    const SEC_E_UNTRUSTED_ROOT: SecStatus = 0x8009_0325u32 as i32;
    const SEC_E_WRONG_PRINCIPAL: SecStatus = 0x8009_0322u32 as i32;
    const SEC_E_CERT_EXPIRED: SecStatus = 0x8009_0328u32 as i32;
    const SEC_E_ILLEGAL_MESSAGE: SecStatus = 0x8009_0326u32 as i32;
    const SEC_E_MESSAGE_ALTERED: SecStatus = 0x8009_030fu32 as i32;
    const SEC_E_DECRYPT_FAILURE: SecStatus = 0x8009_0900u32 as i32;

    const SECPKG_CRED_OUTBOUND: u32 = 2;
    const SECURITY_NATIVE_DREP: u32 = 0x10;

    const ISC_REQ_REPLAY_DETECT: u32 = 0x4;
    const ISC_REQ_SEQUENCE_DETECT: u32 = 0x8;
    const ISC_REQ_CONFIDENTIALITY: u32 = 0x10;
    const ISC_REQ_EXTENDED_ERROR: u32 = 0x4000;
    const ISC_REQ_STREAM: u32 = 0x8000;

    const SECBUFFER_EMPTY: u32 = 0;
    const SECBUFFER_DATA: u32 = 1;
    const SECBUFFER_TOKEN: u32 = 2;
    const SECBUFFER_EXTRA: u32 = 5;
    const SECBUFFER_STREAM_TRAILER: u32 = 6;
    const SECBUFFER_STREAM_HEADER: u32 = 7;

    const SECPKG_ATTR_STREAM_SIZES: u32 = 4;
    const SECPKG_ATTR_REMOTE_CERT_CONTEXT: u32 = 0x53;

    const SCHANNEL_CRED_VERSION: u32 = 4;
    const SCH_CRED_MANUAL_CRED_VALIDATION: u32 = 0x8;
    const SCH_CRED_NO_DEFAULT_CREDS: u32 = 0x10;
    const SCH_CRED_AUTO_CRED_VALIDATION: u32 = 0x20;

    const CERT_NAME_DNS_TYPE: u32 = 6;
    /// `dwFlags = 2` makes crypt32 return every DNS name in one
    /// NUL-separated buffer (verified empirically on Windows 11).
    const CERT_NAME_ALL_DNS: u32 = 2;

    /// Largest handshake/pending-record buffer before we give up.
    const MAX_TLS_PENDING: usize = 256 * 1024;

    // -- imports -----------------------------------------------------------

    #[link(name = "secur32")]
    extern "system" {
        fn AcquireCredentialsHandleW(
            psz_principal: *const u16,
            psz_package: *const u16,
            f_credential_use: u32,
            pv_logon_id: *mut c_void,
            p_auth_data: *mut c_void,
            p_get_key_fn: *mut c_void,
            pv_get_key_argument: *mut c_void,
            ph_credential: *mut CredHandle,
            pts_expiry: *mut TimeStamp,
        ) -> SecStatus;

        fn FreeCredentialsHandle(ph_credential: *mut CredHandle) -> SecStatus;

        fn InitializeSecurityContextW(
            ph_credential: *mut CredHandle,
            ph_context: *mut CtxtHandle,
            psz_target_name: *const u16,
            f_context_req: u32,
            reserved1: u32,
            target_data_rep: u32,
            p_input: *mut SecBufferDesc,
            reserved2: u32,
            ph_new_context: *mut CtxtHandle,
            p_output: *mut SecBufferDesc,
            pf_context_attr: *mut u32,
            pts_expiry: *mut TimeStamp,
        ) -> SecStatus;

        fn DeleteSecurityContext(ph_context: *mut CtxtHandle) -> SecStatus;

        fn QueryContextAttributesW(
            ph_context: *mut CtxtHandle,
            ul_attribute: u32,
            p_buffer: *mut c_void,
        ) -> SecStatus;

        fn EncryptMessage(
            ph_context: *mut CtxtHandle,
            f_qop: u32,
            p_message: *mut SecBufferDesc,
            message_seq_no: u32,
        ) -> SecStatus;

        fn DecryptMessage(
            ph_context: *mut CtxtHandle,
            p_message: *mut SecBufferDesc,
            message_seq_no: u32,
            p_sequence_number: *mut u32,
        ) -> SecStatus;

    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CertGetNameStringW(
            p_cert_context: *const c_void,
            dw_type: u32,
            dw_flags: u32,
            pv_type_para: *mut c_void,
            psz_name_string: *mut u16,
            cch_name_string: u32,
        ) -> u32;

        fn CertFreeCertificateContext(p_cert_context: *const c_void) -> u32;
    }

    // -- helpers -----------------------------------------------------------

    /// UTF-16, NUL-terminated.
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Map an SSPI status to `http_request: tls: <reason>`.
    fn status_err(status: SecStatus) -> String {
        let reason = match status {
            SEC_E_UNTRUSTED_ROOT => {
                "certificate is not trusted (unknown root certificate)".to_string()
            }
            SEC_E_WRONG_PRINCIPAL => "certificate does not match host".to_string(),
            SEC_E_CERT_EXPIRED => "certificate has expired".to_string(),
            SEC_E_ILLEGAL_MESSAGE => "server sent an illegal TLS message".to_string(),
            SEC_E_MESSAGE_ALTERED => "TLS record was altered in transit".to_string(),
            SEC_E_DECRYPT_FAILURE => "TLS record could not be decrypted".to_string(),
            other => format!("SChannel error 0x{:08x}", other as u32),
        };
        format!("http_request: tls: {}", reason)
    }

    /// RFC 6125-style match of one certificate DNS name against a host.
    fn dns_name_matches(pattern: &str, host: &str) -> bool {
        let pattern = pattern.trim_end_matches('.').to_ascii_lowercase();
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        match pattern.strip_prefix("*.") {
            Some(rest) => match host.split_once('.') {
                Some((label, tail)) => !label.is_empty() && tail == rest,
                None => false,
            },
            None => pattern == host,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::dns_name_matches;

        #[test]
        fn dns_name_matching() {
            assert!(dns_name_matches("example.com", "example.com"));
            assert!(dns_name_matches("EXAMPLE.com", "example.Com"));
            assert!(dns_name_matches("example.com.", "example.com"));
            assert!(dns_name_matches("*.example.com", "www.example.com"));
            assert!(!dns_name_matches("*.example.com", "example.com"));
            assert!(!dns_name_matches("*.example.com", "a.b.example.com"));
            assert!(!dns_name_matches("www.example.com", "www.example.org"));
            assert!(!dns_name_matches("example.com", "notexample.com"));
        }
    }

    /// Every DNS name in the certificate (SAN dNSName entries; the CN when
    /// the certificate carries no SAN).
    fn cert_dns_names(cert: *const c_void) -> Vec<String> {
        let needed = unsafe {
            CertGetNameStringW(
                cert,
                CERT_NAME_DNS_TYPE,
                CERT_NAME_ALL_DNS,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            )
        };
        if needed <= 1 {
            return Vec::new();
        }
        let mut buf = vec![0u16; needed as usize];
        let n = unsafe {
            CertGetNameStringW(
                cert,
                CERT_NAME_DNS_TYPE,
                CERT_NAME_ALL_DNS,
                ptr::null_mut(),
                buf.as_mut_ptr(),
                needed,
            )
        };
        if n <= 1 {
            return Vec::new();
        }
        buf[..n as usize - 1]
            .split(|&c| c == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf16_lossy(part))
            .collect()
    }

    // -- stream ------------------------------------------------------------

    struct StreamSizes {
        header: usize,
        trailer: usize,
        max_message: usize,
    }

    /// A TLS session over a [`TcpStream`], implementing [`Read`] and
    /// [`Write`] with SChannel record encryption.
    pub(super) struct TlsStream {
        sock: TcpStream,
        ctx: CtxtHandle,
        cred: CredHandle,
        sizes: StreamSizes,
        /// Encrypted bytes received but not yet decrypted.
        inbuf: Vec<u8>,
        /// Decrypted bytes not yet handed to the caller.
        plain: Vec<u8>,
        /// The peer closed the session (close_notify) or the socket hit EOF.
        eof: bool,
    }

    impl TlsStream {
        /// Wrap `sock` in TLS for `host`, validating the certificate chain
        /// against the Windows trust store and the name against the cert.
        pub(super) fn connect(sock: TcpStream, host: &str) -> Result<TlsStream, String> {
            Self::connect_with(sock, host, true)
        }

        /// No validation: only the tests use this, to exercise the record
        /// layer against a local self-signed server.
        #[cfg(test)]
        pub(super) fn connect_insecure(
            sock: TcpStream,
            host: &str,
        ) -> Result<TlsStream, String> {
            Self::connect_with(sock, host, false)
        }

        /// `verify = false` skips chain and name validation; tests use it to
        /// exercise the record layer against a local self-signed server.
        fn connect_with(mut sock: TcpStream, host: &str, verify: bool) -> Result<TlsStream, String> {            let mut cred = acquire_cred(verify)?;
            let (ctx, sizes, leftover) = match handshake(&mut sock, host, &mut cred, verify) {
                Ok(v) => v,
                Err(e) => {
                    unsafe { FreeCredentialsHandle(&mut cred) };
                    return Err(e);
                }
            };
            Ok(TlsStream {
                sock,
                ctx,
                cred,
                sizes,
                inbuf: leftover,
                plain: Vec::new(),
                eof: false,
            })
        }

        /// Pull more encrypted bytes from the socket; sets `eof` at the end.
        fn fill(&mut self) -> io::Result<()> {
            if self.inbuf.len() > MAX_TLS_PENDING {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "http_request: tls: pending record buffer overflow",
                ));
            }
            let mut tmp = [0u8; 16 * 1024];
            match self.sock.read(&mut tmp) {
                Ok(0) => self.eof = true,
                Ok(n) => self.inbuf.extend_from_slice(&tmp[..n]),
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
            Ok(())
        }
    }

    impl Read for TlsStream {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            loop {
                if !self.plain.is_empty() {
                    break;
                }
                if self.eof {
                    return Ok(0);
                }
                if self.inbuf.is_empty() {
                    self.fill()?;
                    continue;
                }
                let mut bufs = [
                    SecBuffer {
                        cb_buffer: self.inbuf.len() as u32,
                        buffer_type: SECBUFFER_DATA,
                        pv_buffer: self.inbuf.as_mut_ptr() as *mut c_void,
                    },
                    SecBuffer {
                        cb_buffer: 0,
                        buffer_type: SECBUFFER_EMPTY,
                        pv_buffer: ptr::null_mut(),
                    },
                    SecBuffer {
                        cb_buffer: 0,
                        buffer_type: SECBUFFER_EMPTY,
                        pv_buffer: ptr::null_mut(),
                    },
                    SecBuffer {
                        cb_buffer: 0,
                        buffer_type: SECBUFFER_EMPTY,
                        pv_buffer: ptr::null_mut(),
                    },
                ];
                let mut desc = SecBufferDesc {
                    ul_version: 0,
                    c_buffers: 4,
                    p_buffers: bufs.as_mut_ptr(),
                };
                let status = unsafe { DecryptMessage(&mut self.ctx, &mut desc, 0, ptr::null_mut()) };
                match status {
                    SEC_E_OK => {
                        if bufs[1].buffer_type == SECBUFFER_DATA && bufs[1].cb_buffer > 0 {
                            self.plain = unsafe {
                                std::slice::from_raw_parts(
                                    bufs[1].pv_buffer as *const u8,
                                    bufs[1].cb_buffer as usize,
                                )
                            }
                            .to_vec();
                        }
                        let extra = if bufs[3].buffer_type == SECBUFFER_EXTRA {
                            bufs[3].cb_buffer as usize
                        } else {
                            0
                        };
                        if extra > 0 {
                            let keep = self.inbuf.split_off(self.inbuf.len() - extra);
                            self.inbuf = keep;
                        } else {
                            self.inbuf.clear();
                        }
                    }
                    SEC_I_CONTEXT_EXPIRED => {
                        self.eof = true;
                        return Ok(0);
                    }
                    SEC_I_RENEGOTIATE => {
                        return Err(io::Error::new(
                            io::ErrorKind::Other,
                            "http_request: tls: renegotiation is not supported",
                        ))
                    }
                    SEC_E_INCOMPLETE_MESSAGE => self.fill()?,
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::Other,
                            status_err(other),
                        ))
                    }
                }
            }
            let n = out.len().min(self.plain.len());
            out[..n].copy_from_slice(&self.plain[..n]);
            self.plain.drain(..n);
            Ok(n)
        }
    }

    impl Write for TlsStream {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.is_empty() {
                return Ok(0);
            }
            let max = self.sizes.max_message.max(1);
            for chunk in data.chunks(max) {
                // EncryptMessage rewrites the data buffer in place, so it must
                // be a mutable copy we own.
                let mut payload = chunk.to_vec();
                let mut header = vec![0u8; self.sizes.header];
                let mut trailer = vec![0u8; self.sizes.trailer];
                let mut bufs = [
                    SecBuffer {
                        cb_buffer: header.len() as u32,
                        buffer_type: SECBUFFER_STREAM_HEADER,
                        pv_buffer: header.as_mut_ptr() as *mut c_void,
                    },
                    SecBuffer {
                        cb_buffer: payload.len() as u32,
                        buffer_type: SECBUFFER_DATA,
                        pv_buffer: payload.as_mut_ptr() as *mut c_void,
                    },
                    SecBuffer {
                        cb_buffer: trailer.len() as u32,
                        buffer_type: SECBUFFER_STREAM_TRAILER,
                        pv_buffer: trailer.as_mut_ptr() as *mut c_void,
                    },
                    SecBuffer {
                        cb_buffer: 0,
                        buffer_type: SECBUFFER_EMPTY,
                        pv_buffer: ptr::null_mut(),
                    },
                ];
                let mut desc = SecBufferDesc {
                    ul_version: 0,
                    c_buffers: 4,
                    p_buffers: bufs.as_mut_ptr(),
                };
                let status = unsafe { EncryptMessage(&mut self.ctx, 0, &mut desc, 0) };
                if status != SEC_E_OK {
                    return Err(io::Error::new(io::ErrorKind::Other, status_err(status)));
                }
                let h = bufs[0].cb_buffer as usize;
                let d = bufs[1].cb_buffer as usize;
                let t = bufs[2].cb_buffer as usize;
                self.sock.write_all(&header[..h])?;
                self.sock.write_all(&payload[..d])?;
                self.sock.write_all(&trailer[..t])?;
            }
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.sock.flush()
        }
    }

    impl Drop for TlsStream {
        fn drop(&mut self) {
            unsafe {
                DeleteSecurityContext(&mut self.ctx);
                FreeCredentialsHandle(&mut self.cred);
            }
        }
    }

    // -- handshake ---------------------------------------------------------

    fn acquire_cred(verify: bool) -> Result<CredHandle, String> {
        let mut cred = SecHandle {
            dw_lower: 0,
            dw_upper: 0,
        };
        let mut expiry = TimeStamp {
            dw_low_date_time: 0,
            dw_high_date_time: 0,
        };
        let unisp = wide("Microsoft Unified Security Protocol Provider");
        let mut sch = SchannelCred {
            dw_version: SCHANNEL_CRED_VERSION,
            c_creds: 0,
            pa_cred: ptr::null_mut(),
            h_root_store: ptr::null_mut(),
            c_mappers: 0,
            aph_mappers: ptr::null_mut(),
            c_supported_algs: 0,
            palg_supported_algs: ptr::null_mut(),
            grbit_enabled_protocols: 0,
            dw_minimum_cipher_strength: 0,
            dw_maximum_cipher_strength: 0,
            dw_session_lifespan: 0,
            dw_flags: SCH_CRED_NO_DEFAULT_CREDS
                | if verify {
                    SCH_CRED_AUTO_CRED_VALIDATION
                } else {
                    SCH_CRED_MANUAL_CRED_VALIDATION
                },
            dw_cred_format: 0,
        };
        let status = unsafe {
            AcquireCredentialsHandleW(
                ptr::null(),
                unisp.as_ptr(),
                SECPKG_CRED_OUTBOUND,
                ptr::null_mut(),
                &mut sch as *mut _ as *mut c_void,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut cred,
                &mut expiry,
            )
        };
        if status != SEC_E_OK {
            return Err(status_err(status));
        }
        Ok(cred)
    }

    /// Read more handshake bytes into `inbuf`.
    fn read_more(sock: &mut TcpStream, inbuf: &mut Vec<u8>) -> Result<(), String> {
        if inbuf.len() > MAX_TLS_PENDING {
            return Err("http_request: tls: handshake message too large".to_string());
        }
        let mut tmp = [0u8; 16 * 1024];
        let n = sock
            .read(&mut tmp)
            .map_err(|e| format!("http_request: tls: {}", e))?;
        if n == 0 {
            return Err("http_request: tls: connection closed during handshake".to_string());
        }
        inbuf.extend_from_slice(&tmp[..n]);
        Ok(())
    }

    /// Drive the SChannel handshake to completion; returns the context, the
    /// record sizes, and any bytes that arrived past the handshake (already
    /// encrypted application data).
    fn handshake(
        sock: &mut TcpStream,
        host: &str,
        cred: &mut CredHandle,
        verify: bool,
    ) -> Result<(CtxtHandle, StreamSizes, Vec<u8>), String> {
        let mut ctx: Option<CtxtHandle> = None;
        let driven = handshake_drive(sock, host, cred, verify, &mut ctx);
        match driven {
            Ok((sizes, leftover)) => match ctx {
                Some(c) => Ok((c, sizes, leftover)),
                None => Err("http_request: tls: handshake did not complete".to_string()),
            },
            Err(e) => {
                // Release the partially built context on every error path.
                if let Some(mut c) = ctx {
                    unsafe { DeleteSecurityContext(&mut c) };
                }
                Err(e)
            }
        }
    }

    fn handshake_drive(
        sock: &mut TcpStream,
        host: &str,
        cred: &mut CredHandle,
        verify: bool,
        ctx: &mut Option<CtxtHandle>,
    ) -> Result<(StreamSizes, Vec<u8>), String> {
        let hostw = wide(host);
        let mut inbuf: Vec<u8> = Vec::new();
        let flags = ISC_REQ_SEQUENCE_DETECT
            | ISC_REQ_REPLAY_DETECT
            | ISC_REQ_CONFIDENTIALITY
            | ISC_REQ_EXTENDED_ERROR
            | ISC_REQ_STREAM;
        for _ in 0..256 {
            let old_ctx = *ctx;
            let mut in_token = SecBuffer {
                cb_buffer: inbuf.len() as u32,
                buffer_type: SECBUFFER_TOKEN,
                pv_buffer: inbuf.as_mut_ptr() as *mut c_void,
            };
            let mut in_desc = SecBufferDesc {
                ul_version: 0,
                c_buffers: 1,
                p_buffers: &mut in_token,
            };
            let input = if inbuf.is_empty() {
                ptr::null_mut()
            } else {
                &mut in_desc
            };
            let mut out_mem = vec![0u8; 64 * 1024];
            let mut out_token = SecBuffer {
                cb_buffer: out_mem.len() as u32,
                buffer_type: SECBUFFER_TOKEN,
                pv_buffer: out_mem.as_mut_ptr() as *mut c_void,
            };
            let mut out_desc = SecBufferDesc {
                ul_version: 0,
                c_buffers: 1,
                p_buffers: &mut out_token,
            };
            let mut new_ctx = SecHandle {
                dw_lower: 0,
                dw_upper: 0,
            };
            let mut attrs: u32 = 0;
            let mut old_raw = old_ctx.unwrap_or(SecHandle {
                dw_lower: 0,
                dw_upper: 0,
            });
            let ctx_ptr = if old_ctx.is_some() {
                &mut old_raw
            } else {
                ptr::null_mut()
            };
            let status = unsafe {
                InitializeSecurityContextW(
                    cred,
                    ctx_ptr,
                    hostw.as_ptr(),
                    flags,
                    0,
                    SECURITY_NATIVE_DREP,
                    input,
                    0,
                    &mut new_ctx,
                    &mut out_desc,
                    &mut attrs,
                    ptr::null_mut(),
                )
            };

            // Send whatever token SChannel produced (even on SEC_E_OK: with
            // TLS 1.3 it is a dummy change-cipher-spec the server expects).
            if out_token.cb_buffer > 0 && !out_token.pv_buffer.is_null() {
                let token = unsafe {
                    std::slice::from_raw_parts(
                        out_token.pv_buffer as *const u8,
                        out_token.cb_buffer as usize,
                    )
                };
                sock.write_all(token)
                    .and_then(|_| sock.flush())
                    .map_err(|e| format!("http_request: tls: {}", e))?;
            }

            match status {
                SEC_E_OK | SEC_I_CONTINUE_NEEDED | SEC_I_INCOMPLETE_CREDENTIALS => {
                    if status == SEC_I_INCOMPLETE_CREDENTIALS {
                        return Err(
                            "http_request: tls: server requires a client certificate".to_string()
                        );
                    }
                    // Adopt the context SChannel just created. SChannel often
                    // returns the same handle it was given, so the old context
                    // may only be released when the handle actually changed.
                    if let Some(mut old) = old_ctx {
                        if old.dw_lower != new_ctx.dw_lower || old.dw_upper != new_ctx.dw_upper {
                            unsafe { DeleteSecurityContext(&mut old) };
                        }
                    }
                    // Keep the unconsumed tail of the input token.
                    if in_token.buffer_type == SECBUFFER_EXTRA {
                        let remaining = in_token.cb_buffer as usize;
                        let keep = inbuf.split_off(inbuf.len() - remaining);
                        inbuf = keep;
                    } else {
                        inbuf.clear();
                    }
                    *ctx = Some(new_ctx);
                    if status == SEC_E_OK {
                        break;
                    }
                    read_more(sock, &mut inbuf)?;
                }
                SEC_E_INCOMPLETE_MESSAGE => read_more(sock, &mut inbuf)?,
                other => return Err(status_err(other)),
            }
        }
        let mut local = match *ctx {
            Some(c) => c,
            None => return Err("http_request: tls: handshake did not complete".to_string()),
        };

        let mut raw_sizes = SecPkgContextStreamSizes {
            cb_header: 0,
            cb_trailer: 0,
            cb_maximum_message: 0,
            c_buffers: 0,
            cb_block_size: 0,
        };
        let status = unsafe {
            QueryContextAttributesW(
                &mut local,
                SECPKG_ATTR_STREAM_SIZES,
                &mut raw_sizes as *mut _ as *mut c_void,
            )
        };
        if status != SEC_E_OK {
            return Err(status_err(status));
        }

        if verify {
            check_hostname(&mut local, host)?;
        }
        *ctx = Some(local);

        let sizes = StreamSizes {
            header: raw_sizes.cb_header as usize,
            trailer: raw_sizes.cb_trailer as usize,
            max_message: raw_sizes.cb_maximum_message as usize,
        };
        Ok((sizes, inbuf))
    }

    /// Compare the peer certificate's DNS names with `host`.
    fn check_hostname(ctx: &mut CtxtHandle, host: &str) -> Result<(), String> {
        // IP literals are matched by SChannel's chain validation (IP SANs);
        // RFC 6125 name matching only covers DNS names.
        if host.parse::<std::net::IpAddr>().is_ok() {
            return Ok(());
        }
        let mut cert: *mut c_void = ptr::null_mut();
        let status = unsafe {
            QueryContextAttributesW(
                ctx,
                SECPKG_ATTR_REMOTE_CERT_CONTEXT,
                &mut cert as *mut _ as *mut c_void,
            )
        };
        if status != SEC_E_OK {
            return Err(status_err(status));
        }
        let names = cert_dns_names(cert);
        unsafe { CertFreeCertificateContext(cert) };
        if names.iter().any(|n| dns_name_matches(n, host)) {
            return Ok(());
        }
        Err(format!(
            "http_request: tls: certificate does not match host '{}'",
            host
        ))
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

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
    /// Field of a map value by string key.
    fn mget(v: &Value, key: &str) -> Value {
        let m = v.as_map().expect("expected map");
        map_get(&m, &s(key)).unwrap_or_else(|| panic!("map lacks key '{}'", key))
    }
    fn mtext(v: &Value, key: &str) -> String {
        text(&mget(v, key))
    }
    /// Header value from the `headers` map inside an `http_request` result.
    fn hget(v: &Value, key: &str) -> Value {
        let headers = mget(v, "headers");
        let m = headers.as_map().expect("headers map");
        map_get(&m, &s(key)).unwrap_or_else(|| panic!("headers lack '{}'", key))
    }
    /// Nova map literal for the headers argument.
    fn map_of(pairs: &[(&str, &str)]) -> Value {
        let m = Value::map();
        let cell = m.as_map().expect("map");
        for (k, v) in pairs {
            map_set(&cell, s(k), s(v));
        }
        m
    }

    /// Read one full HTTP request (head + Content-Length body) from a socket.
    fn read_request(sock: &mut TcpStream) -> String {
        let mut req: Vec<u8> = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = sock.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&req[..pos]).to_string();
                let need = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while req.len() < pos + 4 + need {
                    let n = sock.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                break;
            }
        }
        String::from_utf8_lossy(&req).into_owned()
    }

    /// Serve one canned response per connection, logging every request.
    fn serve(
        responses: Vec<&'static str>,
    ) -> (u16, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let port = listener.local_addr().expect("local addr").port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let log2 = Arc::clone(&log);
        let handle = std::thread::spawn(move || {
            for response in responses {
                let (mut sock, _) = listener.accept().expect("accept");
                let request = read_request(&mut sock);
                log2.lock().unwrap().push(request);
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            }
        });
        (port, log, handle)
    }

    const R_200: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Test: yes\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello http";
    const R_CHUNKED: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n6\r\n chunk\r\n0\r\n\r\n";
    const R_EOF: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nuntil eof";
    const R_404: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope";
    const R_DUP: &str = "HTTP/1.1 200 OK\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const R_100: &str = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    const R_HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n";
    const R_204: &str = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
    const R_302: &str = "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const R_303: &str = "HTTP/1.1 303 See Other\r\nLocation: /done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const R_307_REL: &str = "HTTP/1.1 307 Temporary Redirect\r\nLocation: next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const R_302_HTTPS: &str = "HTTP/1.1 302 Found\r\nLocation: https://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const R_302_NOLOC: &str = "HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(
            ns,
            &[
                "url_parse",
                "url_encode_component",
                "url_decode_component",
                "http_request"
            ]
        );
        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(
                d.signature.starts_with(n),
                "signature of {} must start with its name",
                n
            );
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(
                !d.description.contains('\n'),
                "multi-line description for {}",
                n
            );
            assert_eq!(d.category, "http", "category of {}", n);
        }
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        with_caps(|| {
            assert_eq!(call(4, vec![]).unwrap_err(), "unknown builtin id 4");
            assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
            assert_eq!(err("url_parse", vec![]), "url_parse expects 1 argument(s)");
            assert_eq!(err("url_parse", vec![i(1)]), "url_parse expects a string, got int");
            assert_eq!(
                err("url_encode_component", vec![i(1)]),
                "url_encode_component expects a string, got int"
            );
            assert_eq!(
                err("url_decode_component", vec![i(1)]),
                "url_decode_component expects a string, got int"
            );
            assert_eq!(
                err("http_request", vec![]),
                "http_request expects 2 to 4 argument(s)"
            );
            assert_eq!(
                err("http_request", vec![s("GET")]),
                "http_request expects 2 to 4 argument(s)"
            );
            assert_eq!(
                err(
                    "http_request",
                    vec![s("GET"), s("http://h/"), s("h"), s("b"), s("extra")]
                ),
                "http_request expects 2 to 4 argument(s)"
            );
        });
    }

    // ----- url_parse --------------------------------------------------------

    fn parse(url: &str) -> Value {
        ok("url_parse", vec![s(url)])
    }

    #[test]
    fn url_parse_components() {
        let v = parse("https://user:pass@example.com:8443/a/b?x=1&y=2#frag");
        assert_eq!(mtext(&v, "scheme"), "https");
        assert_eq!(mtext(&v, "host"), "example.com");
        assert_eq!(mget(&v, "port").as_int(), Some(8443));
        assert_eq!(mtext(&v, "path"), "/a/b");
        assert_eq!(mtext(&v, "query"), "x=1&y=2");
        assert_eq!(mtext(&v, "fragment"), "frag");

        let v = parse("http://example.com/");
        assert_eq!(mtext(&v, "scheme"), "http");
        assert_eq!(mtext(&v, "host"), "example.com");
        assert!(mget(&v, "port").is_nil(), "no explicit port parses to nil");
        assert_eq!(mtext(&v, "path"), "/");
        assert_eq!(mtext(&v, "query"), "");
        assert_eq!(mtext(&v, "fragment"), "");

        let v = parse("http://example.com");
        assert_eq!(mtext(&v, "host"), "example.com");
        assert_eq!(mtext(&v, "path"), "");

        let v = parse("http://[::1]:8080/x?q#f");
        assert_eq!(mtext(&v, "host"), "::1");
        assert_eq!(mget(&v, "port").as_int(), Some(8080));

        let v = parse("mailto:a@b.c?subject=hi");
        assert_eq!(mtext(&v, "scheme"), "mailto");
        assert_eq!(mtext(&v, "host"), "");
        assert!(mget(&v, "port").is_nil());
        assert_eq!(mtext(&v, "path"), "a@b.c");
        assert_eq!(mtext(&v, "query"), "subject=hi");
        assert_eq!(mtext(&v, "fragment"), "");

        // Every key is always present (six entries, fixed order).
        let m = v.as_map().expect("map");
        let keys: Vec<String> = m
            .borrow()
            .iter()
            .map(|(k, _)| text(k))
            .collect();
        assert_eq!(
            keys,
            vec!["scheme", "host", "port", "path", "query", "fragment"]
        );

        // An empty authority is a valid parse (host ""), rejected later by
        // http_request, not by the splitter.
        let v = parse("http:///x");
        assert_eq!(mtext(&v, "host"), "");
        assert_eq!(mtext(&v, "path"), "/x");
    }

    #[test]
    fn url_parse_errors() {
        assert_eq!(err("url_parse", vec![s("")]), "url_parse: empty url");
        assert_eq!(err("url_parse", vec![s("no-scheme-here")]), "url_parse: missing scheme");
        assert_eq!(err("url_parse", vec![s("1http://x/")]), "url_parse: invalid scheme '1http'");
        assert_eq!(
            err("url_parse", vec![s("http://host:notaport/")]),
            "url_parse: invalid port 'notaport'"
        );
        assert_eq!(
            err("url_parse", vec![s("http://host:99999/")]),
            "url_parse: invalid port '99999'"
        );
        assert_eq!(err("url_parse", vec![s("http://[::1/")]), "url_parse: invalid IPv6 host");
        assert_eq!(
            err("url_parse", vec![s("http://[::1]x/")]),
            "url_parse: invalid url authority"
        );
    }

    // ----- percent-encoding -------------------------------------------------

    #[test]
    fn url_encode_component_cases() {
        let enc = |x: &str| text(&ok("url_encode_component", vec![s(x)]));
        assert_eq!(enc(""), "");
        assert_eq!(enc("abcXYZ019-._~"), "abcXYZ019-._~");
        assert_eq!(enc("a b"), "a%20b");
        assert_eq!(enc("a+b"), "a%2Bb");
        assert_eq!(enc("/?&=#"), "%2F%3F%26%3D%23");
        assert_eq!(enc("é"), "%C3%A9");
        assert_eq!(enc("日本語"), "%E6%97%A5%E6%9C%AC%E8%AA%9E");
        assert_eq!(enc("%"), "%25");
    }

    #[test]
    fn url_decode_component_cases() {
        let dec = |x: &str| text(&ok("url_decode_component", vec![s(x)]));
        assert_eq!(dec(""), "");
        assert_eq!(dec("a%20b"), "a b");
        assert_eq!(dec("a+b"), "a+b");
        assert_eq!(dec("%C3%A9"), "é");
        assert_eq!(dec("%c3%a9"), "é");
        assert_eq!(dec("100%25"), "100%");
        assert_eq!(dec("%41%42"), "AB");

        assert_eq!(
            err("url_decode_component", vec![s("%")]),
            "url_decode_component: truncated percent-escape at byte 0"
        );
        assert_eq!(
            err("url_decode_component", vec![s("ab%2")]),
            "url_decode_component: truncated percent-escape at byte 2"
        );
        assert_eq!(
            err("url_decode_component", vec![s("%zz")]),
            "url_decode_component: invalid percent-escape at byte 0"
        );
        assert_eq!(
            err("url_decode_component", vec![s("%FF")]),
            "url_decode_component: decoded bytes are not valid UTF-8"
        );
    }

    #[test]
    fn url_component_roundtrip() {
        for x in [
            "",
            "plain",
            "a b/c?d=e&f#g",
            "héllo wörld",
            "日本語",
            "100% done",
            "plus+minus",
        ] {
            let encoded = ok("url_encode_component", vec![s(x)]);
            let decoded = ok("url_decode_component", vec![encoded]);
            assert_eq!(text(&decoded), x, "roundtrip of {:?}", x);
        }
    }

    // ----- http_request -----------------------------------------------------

    #[test]
    fn http_request_get_reads_local_responses() {
        with_caps(|| {
            let (port, log, handle) = serve(vec![R_200]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/hello", port))],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(200));
            assert_eq!(mtext(&v, "body"), "hello http");
            assert_eq!(text(&hget(&v, "content-type")), "text/plain");
            assert_eq!(text(&hget(&v, "x-test")), "yes");
            handle.join().expect("server thread");
            let reqs = log.lock().unwrap();
            assert!(
                reqs[0].starts_with(&format!(
                    "GET /hello HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
                    port
                )),
                "{}",
                reqs[0]
            );
            assert!(reqs[0].contains("User-Agent: Nova/"), "{}", reqs[0]);
        });
    }

    #[test]
    fn http_request_decodes_bodies() {
        with_caps(|| {
            let (port, _, handle) = serve(vec![R_CHUNKED]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/chunked", port))],
            );
            assert_eq!(mtext(&v, "body"), "hello chunk");
            handle.join().expect("server thread");

            let (port, _, handle) = serve(vec![R_EOF]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://localhost:{}/eof", port))],
            );
            assert_eq!(mtext(&v, "body"), "until eof");
            handle.join().expect("server thread");

            // A 100 Continue interim response is skipped.
            let (port, _, handle) = serve(vec![R_100]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/", port))],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(200));
            assert_eq!(mtext(&v, "body"), "ok");
            handle.join().expect("server thread");
        });
    }

    #[test]
    fn http_request_status_and_header_map() {
        with_caps(|| {
            // Non-2xx statuses are normal results, not errors.
            let (port, _, handle) = serve(vec![R_404]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/missing", port))],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(404));
            assert_eq!(mtext(&v, "body"), "nope");
            handle.join().expect("server thread");

            // Repeated header names are joined with ", ".
            let (port, _, handle) = serve(vec![R_DUP]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/", port))],
            );
            assert_eq!(text(&hget(&v, "set-cookie")), "a=1, b=2");
            handle.join().expect("server thread");

            // HEAD never reads a body, even with Content-Length present.
            let (port, _, handle) = serve(vec![R_HEAD]);
            let v = ok(
                "http_request",
                vec![s("HEAD"), s(&format!("http://127.0.0.1:{}/", port))],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(200));
            assert_eq!(mtext(&v, "body"), "");
            handle.join().expect("server thread");

            // 204 has no body either.
            let (port, _, handle) = serve(vec![R_204]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/", port))],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(204));
            assert_eq!(mtext(&v, "body"), "");
            handle.join().expect("server thread");
        });
    }

    #[test]
    fn http_request_post_sends_headers_and_body() {
        with_caps(|| {
            let (port, log, handle) = serve(vec![R_200]);
            let v = ok(
                "http_request",
                vec![
                    s("POST"),
                    s(&format!("http://127.0.0.1:{}/submit?q=1", port)),
                    map_of(&[("X-Custom", "abc")]),
                    s("payload"),
                ],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(200));
            handle.join().expect("server thread");
            let reqs = log.lock().unwrap();
            assert!(reqs[0].starts_with("POST /submit?q=1 HTTP/1.1\r\n"), "{}", reqs[0]);
            assert!(reqs[0].contains("X-Custom: abc\r\n"), "{}", reqs[0]);
            assert!(reqs[0].contains("Content-Length: 7\r\n"), "{}", reqs[0]);
            assert!(reqs[0].ends_with("\r\n\r\npayload"), "{}", reqs[0]);
        });
    }

    #[test]
    fn http_request_follows_redirects() {
        with_caps(|| {
            // 302 GET -> GET on the resolved path.
            let (port, log, handle) = serve(vec![R_302, R_200]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/start", port))],
            );
            assert_eq!(mtext(&v, "body"), "hello http");
            handle.join().expect("server thread");
            let reqs = log.lock().unwrap();
            assert!(reqs[1].starts_with("GET /next HTTP/1.1\r\n"), "{}", reqs[1]);
            drop(reqs);

            // 303 turns POST into GET and drops the body (and its
            // Content-Length, even a user-supplied one).
            let (port, log, handle) = serve(vec![R_303, R_200]);
            let v = ok(
                "http_request",
                vec![
                    s("POST"),
                    s(&format!("http://127.0.0.1:{}/form", port)),
                    map_of(&[("X-A", "1"), ("Content-Length", "4")]),
                    s("data"),
                ],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(200));
            handle.join().expect("server thread");
            let reqs = log.lock().unwrap();
            assert!(reqs[0].contains("Content-Length: 4"), "{}", reqs[0]);
            assert!(reqs[1].starts_with("GET /done HTTP/1.1\r\n"), "{}", reqs[1]);
            assert!(!reqs[1].contains("Content-Length"), "{}", reqs[1]);
            assert!(!reqs[1].ends_with("data"), "{}", reqs[1]);
            drop(reqs);

            // 307 keeps method and body; "next" resolves against /a/.
            let (port, log, handle) = serve(vec![R_307_REL, R_200]);
            let v = ok(
                "http_request",
                vec![
                    s("POST"),
                    s(&format!("http://127.0.0.1:{}/a/start", port)),
                    map_of(&[]),
                    s("keep"),
                ],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(200));
            handle.join().expect("server thread");
            let reqs = log.lock().unwrap();
            assert!(reqs[1].starts_with("POST /a/next HTTP/1.1\r\n"), "{}", reqs[1]);
            assert!(reqs[1].contains("Content-Length: 4"), "{}", reqs[1]);
            assert!(reqs[1].ends_with("keep"), "{}", reqs[1]);
            drop(reqs);

            // More than 5 redirects is an error (6 requests total).
            let (port, log, handle) = serve(vec![R_302; 6]);
            let e = err(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/loop", port))],
            );
            assert_eq!(e, "http_request: too many redirects (5)");
            handle.join().expect("server thread");
            assert_eq!(log.lock().unwrap().len(), 6);

            // A redirect to https is followed: on Windows the TLS connect to
            // the closed local port fails; elsewhere there is no TLS backend.
            let (port, _, handle) = serve(vec![R_302_HTTPS]);
            let e = err(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/", port))],
            );
            #[cfg(windows)]
            assert!(e.starts_with("http_request: cannot connect"), "{}", e);
            #[cfg(not(windows))]
            assert_eq!(
                e,
                "http_request: https not supported (no TLS backend on this build)"
            );
            handle.join().expect("server thread");

            // A 3xx without Location is returned as a normal response.
            let (port, _, handle) = serve(vec![R_302_NOLOC]);
            let v = ok(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/", port))],
            );
            assert_eq!(mget(&v, "status").as_int(), Some(302));
            handle.join().expect("server thread");
        });
    }

    #[test]
    fn http_request_error_paths() {
        with_caps(|| {
            let e = err("http_request", vec![s("GET"), s("https://127.0.0.1:1/")]);
            #[cfg(windows)]
            assert!(e.starts_with("http_request: cannot connect"), "{}", e);
            #[cfg(not(windows))]
            assert_eq!(
                e,
                "http_request: https not supported (no TLS backend on this build)"
            );
            assert_eq!(
                err("http_request", vec![s("GET"), s("ftp://example.com/")]),
                "http_request: unsupported scheme 'ftp'"
            );
            assert_eq!(
                err("http_request", vec![s("GET"), s("example.com")]),
                "http_request: missing scheme"
            );
            assert_eq!(
                err("http_request", vec![s("GET"), s("http:///x")]),
                "http_request: missing host"
            );
            assert_eq!(
                err("http_request", vec![s("G ET"), s("http://127.0.0.1:1/")]),
                "http_request: invalid method 'G ET'"
            );
            assert_eq!(
                err(
                    "http_request",
                    vec![s("GET"), s("http://127.0.0.1:1/a\r\nX: y")]
                ),
                "http_request: invalid url (whitespace or control character)"
            );
            assert_eq!(
                err(
                    "http_request",
                    vec![s("GET"), s("http://127.0.0.1:1/"), map_of(&[("Bad:Name", "x")])]
                ),
                "http_request: invalid header name 'Bad:Name'"
            );
            assert_eq!(
                err(
                    "http_request",
                    vec![s("GET"), s("http://127.0.0.1:1/"), map_of(&[("X", "a\r\nb")])]
                ),
                "http_request: invalid header value for 'X'"
            );
            assert_eq!(
                err("http_request", vec![s("GET"), s("http://127.0.0.1:1/"), i(1)]),
                "http_request expects a map, got int"
            );
            assert_eq!(
                err(
                    "http_request",
                    vec![s("GET"), s("http://127.0.0.1:1/"), Value::Nil, i(1)]
                ),
                "http_request expects a string, got int"
            );

            let bad = Value::map();
            map_set(&bad.as_map().expect("map"), s("X"), i(1));
            assert_eq!(
                err("http_request", vec![s("GET"), s("http://127.0.0.1:1/"), bad]),
                "http_request: header 'X' expects a string value, got int"
            );
            let bad = Value::map();
            map_set(&bad.as_map().expect("map"), i(1), s("x"));
            assert_eq!(
                err("http_request", vec![s("GET"), s("http://127.0.0.1:1/"), bad]),
                "http_request: header name must be a string, got int"
            );

            // Connection refused (the port was bound then released).
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            drop(listener);
            let e = err(
                "http_request",
                vec![s("GET"), s(&format!("http://127.0.0.1:{}/", port))],
            );
            assert!(e.starts_with("http_request: cannot connect"), "{}", e);

            let e = err(
                "http_request",
                vec![s("GET"), s("http://no-such-host.invalid/")],
            );
            assert!(e.starts_with("http_request: cannot resolve"), "{}", e);
        });
    }

    // ----- sandbox ----------------------------------------------------------

    #[test]
    fn sandbox_gates_network_ops() {
        with_caps(|| {
            crate::capabilities::set(crate::capabilities::Caps { net_connect: false, ..crate::capabilities::Caps::all() });
            assert_eq!(
                err("http_request", vec![s("GET"), s("http://127.0.0.1:1/")]),
                "http_request: net: disabled by NOVA_SANDBOX"
            );
            // The pure URL helpers keep working while the network gate is shut.
            assert_eq!(mtext(&parse("http://h/p?q#f"), "host"), "h");
            assert_eq!(text(&ok("url_encode_component", vec![s("a b")])), "a%20b");
            assert_eq!(text(&ok("url_decode_component", vec![s("a%20b")])), "a b");
        });
    }

    // ----- https / TLS (Windows SChannel) -------------------------------------

    /// Is openssl on PATH? The local-TLS tests skip when it is not.
    #[cfg(windows)]
    fn openssl_available() -> bool {
        std::process::Command::new("openssl")
            .arg("version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Kills the test TLS server when the test ends (even on panic).
    #[cfg(windows)]
    struct ChildGuard(std::process::Child);

    #[cfg(windows)]
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Start `openssl s_server` with a fresh self-signed cert for localhost;
    /// returns the port and the guarded child, or None when openssl is absent.
    #[cfg(windows)]
    fn tls_server(tag: &str) -> Option<(u16, ChildGuard)> {
        if !openssl_available() {
            return None;
        }
        let dir = std::env::temp_dir().join(format!("nova-tls-{}-{}", std::process::id(), tag));
        std::fs::create_dir_all(&dir).ok()?;
        let key = dir.join("key.pem");
        let cert = dir.join("cert.pem");
        let generated = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "2",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost,IP:127.0.0.1",
            ])
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok()?;
        if !generated.success() {
            return None;
        }
        let port = {
            let probe = TcpListener::bind("127.0.0.1:0").expect("bind probe");
            probe.local_addr().expect("probe addr").port()
        };
        let child = std::process::Command::new("openssl")
            .args(["s_server", "-accept"])
            .arg(port.to_string())
            .arg("-cert")
            .arg(&cert)
            .arg("-key")
            .arg(&key)
            .args(["-www", "-quiet", "-naccept", "3"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let guard = ChildGuard(child);
        // Wait until the port accepts (this probe connection is one accept).
        let mut ready = false;
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !ready {
            return None;
        }
        Some((port, guard))
    }

    /// Handshake, encrypt, decrypt and HTTP exchange over TLS against a local
    /// self-signed server (validation off: this exercises the record layer).
    #[cfg(windows)]
    #[test]
    fn tls_record_layer_roundtrip_against_openssl() {
        let Some((port, _server)) = tls_server("roundtrip") else {
            return;
        };
        let sock = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let mut stream = tls::TlsStream::connect_insecure(sock, "localhost").expect("tls handshake");
        stream
            .write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .expect("tls write");
        stream.flush().expect("tls flush");
        let mut response = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => response.extend_from_slice(&chunk[..n]),
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break
                }
                Err(e) => panic!("tls read failed: {}", e),
            }
        }
        let text = String::from_utf8_lossy(&response);
        assert!(
            text.starts_with("HTTP/1.0 200 ok"),
            "unexpected response: {}",
            &text[..text.len().min(120)]
        );
        assert!(text.len() > 100, "expected a body, got {} bytes", text.len());
    }

    /// With validation on, a self-signed server is rejected during the
    /// handshake (untrusted root), not silently accepted.
    #[cfg(windows)]
    #[test]
    fn tls_verified_mode_rejects_self_signed_server() {
        let Some((port, _server)) = tls_server("reject") else {
            return;
        };
        with_caps(|| {
            let e = err(
                "http_request",
                vec![s("GET"), s(&format!("https://localhost:{}/", port))],
            );
            assert!(e.starts_with("http_request: tls:"), "expected a tls error, got: {}", e);
        });
    }

    /// A server that is not speaking TLS fails the handshake cleanly.
    #[cfg(windows)]
    #[test]
    fn tls_handshake_fails_cleanly_on_non_tls_server() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let _ = sock.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
                let mut sink = [0u8; 1024];
                while matches!(sock.read(&mut sink), Ok(n) if n > 0) {}
            }
        });
        with_caps(|| {
            let e = err(
                "http_request",
                vec![s("GET"), s(&format!("https://127.0.0.1:{}/", port))],
            );
            assert!(e.starts_with("http_request: tls:"), "{}", e);
        });
        handle.join().expect("server thread");
    }

    /// Real HTTPS against a public host. Ignored by default (network access).
    #[cfg(windows)]
    #[test]
    #[ignore = "requires internet access"]
    fn https_real_host_roundtrip() {
        with_caps(|| {
            let v = ok("http_request", vec![s("GET"), s("https://example.com/")]);
            assert_eq!(mget(&v, "status").as_int(), Some(200));
            assert!(text(&mget(&v, "body")).contains("Example Domain"));
        });
    }
}
