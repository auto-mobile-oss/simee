//! Protocol conformance on both transports: the revisions the server speaks, pinned, and how it
//! negotiates them, checked against the rules of the specification each one comes from. The server
//! runs in this process against a stub backend, so this needs no device, no network beyond
//! loopback and no other program: stdio is served from a real OS pipe, Streamable HTTP from a
//! loopback socket. `.github/workflows/mcp-conformance.yml` runs it on its own; docs/mcp.md
//! "Conformance" says what it covers and why it is written here rather than driven by an outside tool.
//!
//! The rules, by revision:
//! - 2026-07-28 (stateless): every request carries `_meta` with
//!   `io.modelcontextprotocol/protocolVersion` and `io.modelcontextprotocol/clientCapabilities`
//!   (missing: -32602, and 400 on HTTP); a version the server doesn't speak is -32022 with the
//!   `supported` list; `server/discover` lists the versions. On HTTP the `MCP-Protocol-Version`,
//!   `Mcp-Method` and `Mcp-Name` headers are required and must match the body (400, -32020), and an
//!   unknown method is 404 with -32601.
//! - 2025-11-25, 2025-06-18, 2025-03-26: `initialize` answers with the version asked for when the
//!   server speaks it, else the newest it speaks; on HTTP that opens a session (`Mcp-Session-Id`)
//!   that every later request names, and a `MCP-Protocol-Version` it doesn't speak is 400.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use simee_mcp::rpc::{LEGACY, MODERN};
use simee_mcp::{Backend, Toolsets, http};

/// The revisions the server speaks, newest first. Changing this list is a protocol change: update
/// docs/mcp.md "Protocol" with it.
const SUPPORTED: [&str; 4] = ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"];
/// A revision the server doesn't speak (the first one, and its HTTP+SSE transport).
const OLDEST: &str = "2024-11-05";

const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;
const INVALID_PARAMS: i64 = -32602;
const METHOD_NOT_FOUND: i64 = -32601;

const WAIT: Duration = Duration::from_secs(10);

/// Answers every method with an empty object: nothing here reaches a device.
struct Stub;

impl Backend for Stub {
    fn call(&self, _method: &str, _params: &Value) -> Result<Value, String> {
        Ok(json!({}))
    }
}

fn meta(version: &str) -> Value {
    json!({"io.modelcontextprotocol/protocolVersion": version, "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "conformance", "version": "1"}})
}

fn with_meta(mut params: Value, version: &str) -> Value {
    params["_meta"] = meta(version);
    params
}

fn error_code(response: &Value) -> Option<i64> {
    response["error"]["code"].as_i64()
}

// ---- stdio ----

/// `simee_mcp::serve` reading one end of an OS pipe, as `simee mcp` reads stdin, and answering
/// through a sink, as it writes stdout.
struct Stdio {
    input: Option<std::io::PipeWriter>,
    output: Receiver<String>,
    server: Option<std::thread::JoinHandle<()>>,
    next: u64,
}

impl Stdio {
    fn start() -> Stdio {
        let (reader, writer) = std::io::pipe().expect("a pipe");
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let sink: simee_mcp::tasks::Sink = Arc::new(move |line: String| drop(tx.lock().expect("sink").send(line)));
        let server = std::thread::spawn(move || {
            simee_mcp::serve(Arc::new(Stub), BufReader::new(reader), sink, Toolsets::all()).expect("served");
        });
        Stdio { input: Some(writer), output: rx, server: Some(server), next: 1 }
    }

    /// Sends a request and returns its response; every line the server writes must be JSON-RPC.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let input = self.input.as_mut().expect("open");
        writeln!(input, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).expect("write");
        loop {
            let line = self.output.recv_timeout(WAIT).unwrap_or_else(|_| panic!("no response to {method} within {WAIT:?}"));
            let message: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON-RPC: {line:?}: {e}"));
            assert_eq!(message["jsonrpc"], "2.0", "{message}");
            if message["id"] == id {
                return message;
            }
        }
    }

    fn notify(&mut self, method: &str) {
        let input = self.input.as_mut().expect("open");
        writeln!(input, "{}", json!({"jsonrpc": "2.0", "method": method})).expect("write");
    }
}

impl Drop for Stdio {
    fn drop(&mut self) {
        // Closing the pipe ends the server, as closing stdin ends `simee mcp`.
        drop(self.input.take());
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

#[test]
fn stdio_discover_lists_exactly_the_supported_revisions() {
    let mut s = Stdio::start();
    let found = s.request("server/discover", json!({"_meta": meta(MODERN)}));
    assert_eq!(found["result"]["supportedVersions"], json!(SUPPORTED), "{found}");
    // `server/discover` is the probe a client sends before it knows the version: it needs none.
    let probe = s.request("server/discover", json!({}));
    assert_eq!(probe["result"]["supportedVersions"], json!(SUPPORTED), "{probe}");
    assert_eq!(std::iter::once(MODERN).chain(LEGACY.iter().copied()).collect::<Vec<_>>(), SUPPORTED, "the server's own list");
}

#[test]
fn stdio_a_current_request_is_served_and_an_unknown_version_is_refused_with_the_list() {
    let mut s = Stdio::start();
    let tools = s.request("tools/list", json!({"_meta": meta(MODERN)}));
    assert!(tools["result"]["tools"].as_array().is_some_and(|t| !t.is_empty()), "{tools}");
    assert_eq!(tools["result"]["resultType"], "complete", "{tools}");
    for asked in ["1900-01-01", OLDEST, "2025-11-25"] {
        // A legacy revision is negotiated with `initialize`, never named per request.
        let refused = s.request("tools/list", json!({"_meta": meta(asked)}));
        assert_eq!(error_code(&refused), Some(UNSUPPORTED_VERSION), "{asked}: {refused}");
        assert_eq!(refused["error"]["data"]["supported"], json!(SUPPORTED), "{refused}");
        assert_eq!(refused["error"]["data"]["requested"], asked, "{refused}");
    }
}

#[test]
fn stdio_a_current_request_without_its_required_meta_is_invalid_params() {
    let mut s = Stdio::start();
    let no_caps = s.request("tools/list", json!({"_meta": {"io.modelcontextprotocol/protocolVersion": MODERN}}));
    assert_eq!(error_code(&no_caps), Some(INVALID_PARAMS), "{no_caps}");
    assert!(no_caps["error"]["message"].as_str().is_some_and(|m| m.contains("clientCapabilities")), "{no_caps}");
    let no_meta = s.request("tools/list", json!({}));
    assert_eq!(error_code(&no_meta), Some(INVALID_PARAMS), "{no_meta}");
    let unknown = s.request("no/such/method", json!({"_meta": meta(MODERN)}));
    assert_eq!(error_code(&unknown), Some(METHOD_NOT_FOUND), "{unknown}");
}

#[test]
fn stdio_initialize_agrees_on_each_older_revision_and_offers_the_newest_for_one_it_lacks() {
    for (asked, agreed) in
        [("2025-11-25", "2025-11-25"), ("2025-06-18", "2025-06-18"), ("2025-03-26", "2025-03-26"), (OLDEST, "2025-11-25")]
    {
        let mut s = Stdio::start();
        let init =
            s.request("initialize", json!({"protocolVersion": asked, "capabilities": {}, "clientInfo": {"name": "c", "version": "1"}}));
        assert_eq!(init["result"]["protocolVersion"], agreed, "{asked}: {init}");
        assert_eq!(init["result"]["serverInfo"]["name"], "simee", "{init}");
        s.notify("notifications/initialized");
        let tools = s.request("tools/list", json!({}));
        let list = tools["result"]["tools"].as_array().unwrap_or_else(|| panic!("{agreed}: {tools}"));
        // Output schemas came in 2025-06-18; a 2025-03-26 client is never sent one.
        let schemas = list.iter().any(|t| t.get("outputSchema").is_some());
        assert_eq!(schemas, agreed != "2025-03-26", "{agreed}");
        assert!(tools["result"].get("resultType").is_none(), "{agreed}: the older shape has no resultType");
    }
}

// ---- Streamable HTTP ----

/// One HTTP reply: status, headers (names lowercased) and the JSON-RPC message in its body (a JSON
/// object, or an event stream's last message).
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    message: Value,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

struct Http {
    _running: http::Running,
    addr: SocketAddr,
    next: u64,
}

impl Http {
    fn start() -> Http {
        let mut config = http::Config::new("127.0.0.1:0".parse().expect("addr"));
        config.no_auth = true;
        config.toolsets = Toolsets::all();
        let running = http::start(Arc::new(Stub), config).expect("the server starts");
        let addr = running.addr();
        Http { _running: running, addr, next: 1 }
    }

    /// POSTs `body` with exactly these extra headers on a connection of its own.
    fn post(&self, body: &Value, headers: &[(&str, &str)]) -> Reply {
        let body = body.to_string();
        let mut head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
             Content-Length: {}\r\nConnection: close\r\n",
            http::ENDPOINT,
            self.addr,
            body.len()
        );
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        let mut stream = TcpStream::connect(self.addr).expect("connect");
        stream.set_read_timeout(Some(WAIT)).expect("timeout");
        stream.write_all(format!("{head}\r\n{body}").as_bytes()).expect("write");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).expect("status line");
        let status = line.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("a status line: {line:?}"));
        let mut headers = Vec::new();
        loop {
            line.clear();
            reader.read_line(&mut line).expect("header");
            let l = line.trim_end();
            if l.is_empty() {
                break;
            }
            let (n, v) = l.split_once(':').expect("a header");
            headers.push((n.to_ascii_lowercase(), v.trim().to_owned()));
        }
        let mut raw = Vec::new();
        reader.read_to_end(&mut raw).expect("body");
        let chunked = headers.iter().any(|(n, v)| n == "transfer-encoding" && v == "chunked");
        let text = String::from_utf8(if chunked { dechunk(&raw) } else { raw }).expect("UTF-8");
        let message = if text.trim().is_empty() {
            Value::Null
        } else if headers.iter().any(|(n, v)| n == "content-type" && v.starts_with("text/event-stream")) {
            text.lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .next_back()
                .map_or(Value::Null, |d| serde_json::from_str(d).expect("JSON"))
        } else {
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("a JSON body ({e}): {text:?}"))
        };
        Reply { status, headers, message }
    }

    fn body(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    /// A current-revision request as a conforming client sends it: `_meta`, and the three
    /// headers mirroring it.
    fn modern(&mut self, method: &str, params: Value) -> Reply {
        let name = params.get("name").or_else(|| params.get("uri")).and_then(Value::as_str).map(str::to_owned);
        let body = self.body(method, with_meta(params, MODERN));
        let mut headers = vec![("MCP-Protocol-Version", MODERN), ("Mcp-Method", method)];
        if let Some(name) = &name {
            headers.push(("Mcp-Name", name));
        }
        self.post(&body, &headers)
    }
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let end = raw.windows(2).position(|w| w == b"\r\n").expect("a chunk size");
        let size = usize::from_str_radix(std::str::from_utf8(&raw[..end]).expect("ASCII").trim(), 16).expect("hex");
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&raw[end + 2..end + 2 + size]);
        raw = &raw[end + 2 + size + 2..];
    }
}

#[test]
fn http_discover_lists_exactly_the_supported_revisions() {
    let mut h = Http::start();
    let found = h.modern("server/discover", json!({}));
    assert_eq!(found.status, 200);
    assert_eq!(found.message["result"]["supportedVersions"], json!(SUPPORTED), "{}", found.message);
    assert_eq!(found.header("mcp-session-id"), None, "the current revision has no sessions");
}

#[test]
fn http_a_conforming_current_request_is_served_without_a_session() {
    let mut h = Http::start();
    for (method, params) in [
        ("tools/list", json!({})),
        ("tools/call", json!({"name": "identity", "arguments": {}})),
        ("prompts/list", json!({})),
        ("resources/list", json!({})),
    ] {
        let reply = h.modern(method, params);
        assert_eq!(reply.status, 200, "{method}: {}", reply.message);
        assert!(reply.message.get("result").is_some(), "{method}: {}", reply.message);
        assert_eq!(reply.header("mcp-session-id"), None, "{method}");
    }
}

#[test]
fn http_the_version_header_is_required_supported_and_matches_meta() {
    let mut h = Http::start();
    let body = h.body("tools/list", with_meta(json!({}), MODERN));
    let missing = h.post(&body, &[("Mcp-Method", "tools/list")]);
    assert_eq!((missing.status, error_code(&missing.message)), (400, Some(HEADER_MISMATCH)), "{}", missing.message);

    let mismatched = h.post(&body, &[("MCP-Protocol-Version", "2025-11-25"), ("Mcp-Method", "tools/list")]);
    assert_eq!((mismatched.status, error_code(&mismatched.message)), (400, Some(HEADER_MISMATCH)), "{}", mismatched.message);

    let old = h.body("tools/list", with_meta(json!({}), "1900-01-01"));
    let unsupported = h.post(&old, &[("MCP-Protocol-Version", "1900-01-01"), ("Mcp-Method", "tools/list")]);
    assert_eq!((unsupported.status, error_code(&unsupported.message)), (400, Some(UNSUPPORTED_VERSION)), "{}", unsupported.message);
    assert_eq!(unsupported.message["error"]["data"]["supported"], json!(SUPPORTED));
}

#[test]
fn http_the_method_and_name_headers_are_required_and_match_the_body() {
    let mut h = Http::start();
    let list = h.body("tools/list", with_meta(json!({}), MODERN));
    let no_method = h.post(&list, &[("MCP-Protocol-Version", MODERN)]);
    assert_eq!((no_method.status, error_code(&no_method.message)), (400, Some(HEADER_MISMATCH)), "{}", no_method.message);
    let wrong_method = h.post(&list, &[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "prompts/list")]);
    assert_eq!((wrong_method.status, error_code(&wrong_method.message)), (400, Some(HEADER_MISMATCH)), "{}", wrong_method.message);
    // Method names are case-sensitive.
    let cased = h.post(&list, &[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "Tools/List")]);
    assert_eq!(cased.status, 400, "{}", cased.message);
    // Header names are not.
    let lower = h.post(&list, &[("mcp-protocol-version", MODERN), ("MCP-METHOD", "tools/list")]);
    assert_eq!(lower.status, 200, "{}", lower.message);

    let call = h.body("tools/call", with_meta(json!({"name": "identity", "arguments": {}}), MODERN));
    let base = [("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/call")];
    let no_name = h.post(&call, &base);
    assert_eq!((no_name.status, error_code(&no_name.message)), (400, Some(HEADER_MISMATCH)), "{}", no_name.message);
    let wrong_name = h.post(&call, &[base[0], base[1], ("Mcp-Name", "devices")]);
    assert_eq!((wrong_name.status, error_code(&wrong_name.message)), (400, Some(HEADER_MISMATCH)), "{}", wrong_name.message);
    // The Base64 sentinel form is decoded before it is compared ("identity").
    let encoded = h.post(&call, &[base[0], base[1], ("Mcp-Name", "=?base64?aWRlbnRpdHk=?=")]);
    assert_eq!(encoded.status, 200, "{}", encoded.message);
    let bad_base64 = h.post(&call, &[base[0], base[1], ("Mcp-Name", "=?base64?!!!?=")]);
    assert_eq!((bad_base64.status, error_code(&bad_base64.message)), (400, Some(HEADER_MISMATCH)), "{}", bad_base64.message);

    // `resources/read` names its `uri`.
    let read = h.body("resources/read", with_meta(json!({"uri": "simee://devices"}), MODERN));
    let read_headers = [("MCP-Protocol-Version", MODERN), ("Mcp-Method", "resources/read")];
    let no_uri = h.post(&read, &read_headers);
    assert_eq!((no_uri.status, error_code(&no_uri.message)), (400, Some(HEADER_MISMATCH)), "{}", no_uri.message);
    let named = h.post(&read, &[read_headers[0], read_headers[1], ("Mcp-Name", "simee://devices")]);
    assert_eq!(named.status, 200, "{}", named.message);
}

#[test]
fn http_a_current_request_without_capabilities_is_400_invalid_params_and_an_unknown_method_404() {
    let mut h = Http::start();
    let body = h.body("tools/list", json!({"_meta": {"io.modelcontextprotocol/protocolVersion": MODERN}}));
    let no_caps = h.post(&body, &[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/list")]);
    assert_eq!((no_caps.status, error_code(&no_caps.message)), (400, Some(INVALID_PARAMS)), "{}", no_caps.message);

    let unknown = h.modern("no/such/method", json!({}));
    assert_eq!((unknown.status, error_code(&unknown.message)), (404, Some(METHOD_NOT_FOUND)), "{}", unknown.message);
}

#[test]
fn http_initialize_opens_a_session_on_each_older_revision() {
    let mut h = Http::start();
    for (asked, agreed) in
        [("2025-11-25", "2025-11-25"), ("2025-06-18", "2025-06-18"), ("2025-03-26", "2025-03-26"), (OLDEST, "2025-11-25")]
    {
        let init = h.body("initialize", json!({"protocolVersion": asked, "capabilities": {}, "clientInfo": {"name": "c", "version": "1"}}));
        // 2025-03-26 had no version header, and `initialize` comes before the version is known.
        let reply = h.post(&init, &[]);
        assert_eq!(reply.status, 200, "{asked}: {}", reply.message);
        assert_eq!(reply.message["result"]["protocolVersion"], agreed, "{asked}: {}", reply.message);
        let session = reply.header("mcp-session-id").unwrap_or_else(|| panic!("{asked}: a session id")).to_owned();
        let initialized = h.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), &[("Mcp-Session-Id", &session)]);
        assert_eq!(initialized.status, 202, "{asked}");

        // From 2025-06-18 on, a client names the agreed revision in the header.
        let header: Vec<(&str, &str)> = if agreed == "2025-03-26" {
            vec![("Mcp-Session-Id", &session)]
        } else {
            vec![("Mcp-Session-Id", &session), ("MCP-Protocol-Version", agreed)]
        };
        let list = h.body("tools/list", json!({}));
        let tools = h.post(&list, &header);
        assert_eq!(tools.status, 200, "{agreed}: {}", tools.message);
        assert!(tools.message["result"]["tools"].as_array().is_some_and(|t| !t.is_empty()), "{agreed}: {}", tools.message);

        let unsupported = h.post(&list, &[("Mcp-Session-Id", &session), ("MCP-Protocol-Version", "1900-01-01")]);
        assert_eq!(unsupported.status, 400, "{agreed}: {}", unsupported.message);
    }
}

#[test]
fn http_an_older_request_without_a_session_is_refused() {
    let mut h = Http::start();
    let list = h.body("tools/list", json!({}));
    let reply = h.post(&list, &[("MCP-Protocol-Version", "2025-11-25")]);
    assert_eq!(reply.status, 400, "{}", reply.message);
    let gone = h.post(&list, &[("Mcp-Session-Id", "0123456789abcdef0123456789abcdef"), ("MCP-Protocol-Version", "2025-11-25")]);
    assert_eq!(gone.status, 404, "{}", gone.message);
}
