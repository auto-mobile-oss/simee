//! Replay (#648): re-sends a request inspection captured, from the host, through the device's own
//! proxy, so the device's shaping profile (offline, loss, latency, rates, per-host rules) applies
//! to it as it did to the original.
//!
//! - **What can be replayed.** A flow with a decoded request ([`Request::from_flow`]): its method,
//!   URL and headers, and its body whole. A tunnel inspection didn't decode, a body cut at the
//!   inspector's limit, or headers the log freed can't be sent as they were, so they are refused
//!   with the reason.
//! - **On the wire.** Always HTTP/1.1, whatever the original spoke: an HTTP/2 request's
//!   pseudo-headers become the request line and `Host`, and hop-by-hop headers (`Connection`,
//!   `Transfer-Encoding`, `TE`, `Upgrade`...) are dropped. The body is sent with a
//!   `Content-Length` and `Connection: close`. A body whose `Content-Encoding` inspection undid is
//!   sent decoded, without that header.
//! - **Through the proxy.** Plain HTTP goes to the proxy in absolute form; HTTPS opens a `CONNECT`
//!   tunnel and speaks TLS inside it. With inspection on, the proxy decrypts the replay as it does
//!   the device's traffic (so the client trusts the simee CA as well as the public roots), and the
//!   replay is logged as a new flow.
//! - **The answer** is a [`Flow`] read by the same HTTP/1.1 watcher the proxy uses: status,
//!   headers, the body cut at a limit (its `Content-Encoding` undone), the time to the response
//!   head and in all. A refusal by the profile (offline, loss) reads as the proxy closing the
//!   connection.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use crate::capture::Watcher as _;
use crate::proxy::{Flow, split_host};

/// Headers a replay never sends as captured: they describe the original connection (or HTTP/2),
/// or are set again for the new request.
const NOT_SENT: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "http2-settings",
    "host",
    "content-length",
];

/// A request to send again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    /// `http` or `https`.
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// The path and query (origin form).
    pub target: String,
    /// The headers to send, in order, without the hop-by-hop ones, `Host` or `Content-Length`.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Trailer fields the original sent after its body, which a replay leaves out.
    pub trailers_dropped: usize,
}

impl Request {
    /// The request `f` captured, or why it can't be sent as it was.
    pub fn from_flow(f: &Flow) -> Result<Request, String> {
        let seq = f.seq;
        let Some(url) = f.url.as_deref() else {
            return Err(format!(
                "flow {seq} has no captured request: it is a {} tunnel inspection didn't decode (network_inspect {{on: true}} decodes it, unless the host pins its certificate or passes \
                 through; make the request again)",
                f.method
            ));
        };
        let (scheme, host, port, target) = parse_url(url).ok_or_else(|| format!("flow {seq}'s URL `{url}` isn't one simee can send"))?;
        if f.method.is_empty() || f.method.eq_ignore_ascii_case("CONNECT") || f.method.contains(char::is_whitespace) {
            return Err(format!("flow {seq}'s method `{}` can't be replayed", f.method));
        }
        if f.inspect_note.as_deref().is_some_and(|n| n.contains("headers cut")) {
            return Err(format!("flow {seq}'s headers were cut when it was captured (the proxy's memory budget was full)"));
        }
        if f.request_headers.len() <= f.request_trailers {
            return Err(format!(
                "flow {seq}'s request headers weren't kept (the log frees the oldest flows' headers past its 64 MiB budget)"
            ));
        }
        let size = f.request_body_size.unwrap_or(0);
        let (body, decoded) = match (&f.request_body, size) {
            (_, 0) => (Vec::new(), false),
            (None, _) => {
                return Err(format!(
                    "flow {seq}'s request body ({size} bytes) wasn't kept (inspection was off, or the log freed it past its 64 MiB \
                     budget)"
                ));
            }
            (Some(b), _) if b.truncated => {
                return Err(format!(
                    "flow {seq}'s request body was cut to its first bytes ({size} sent): raise network_inspect's body_limit and \
                     capture it again"
                ));
            }
            (Some(b), _) => (b.bytes(), b.decoded.is_some()),
        };
        if crate::capture::header(&f.request_headers, "content-type")
            .is_some_and(|t| t.trim().to_ascii_lowercase().starts_with("application/grpc"))
        {
            return Err(format!("flow {seq} is a gRPC call, which needs HTTP/2 and its trailers: a replay speaks HTTP/1.1"));
        }
        // Trailers came after the body; a replay sends a body with a Content-Length and none.
        let head_len = f.request_headers.len().saturating_sub(f.request_trailers);
        let mut headers: Vec<(String, String)> = Vec::new();
        for (n, v) in &f.request_headers[..head_len] {
            let lower = n.trim().to_ascii_lowercase();
            if lower.starts_with(':') || NOT_SENT.contains(&lower.as_str()) || (decoded && lower == "content-encoding") {
                continue;
            }
            // HTTP/2 may split cookies across fields; HTTP/1.1 takes one Cookie line, the pairs
            // joined with "; " (RFC 9113 §8.2.3, RFC 6265 §5.4), where the first one was.
            if lower == "cookie"
                && let Some((_, joined)) = headers.iter_mut().find(|(h, _)| h.eq_ignore_ascii_case("cookie"))
            {
                joined.push_str("; ");
                joined.push_str(v);
                continue;
            }
            headers.push((n.clone(), v.clone()));
        }
        let trailers_dropped = f.request_headers.len() - head_len;
        Ok(Request { method: f.method.clone(), scheme, host, port, target, headers, body, trailers_dropped })
    }

    /// `host[:port]`, the port only when it isn't the scheme's, an IPv6 address in brackets.
    pub fn authority(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let default = if self.scheme == "https" { 443 } else { 80 };
        if self.port == default { host } else { format!("{host}:{}", self.port) }
    }

    pub fn url(&self) -> String {
        format!("{}://{}{}", self.scheme, self.authority(), self.target)
    }

    /// The request as HTTP/1.1 bytes: in origin form inside a tunnel, in absolute form (`absolute`)
    /// to the proxy.
    pub fn to_bytes(&self, absolute: bool) -> Vec<u8> {
        let target = if absolute { self.url() } else { self.target.clone() };
        let mut head = format!("{} {target} HTTP/1.1\r\nHost: {}\r\n", self.method, self.authority());
        for (n, v) in &self.headers {
            head.push_str(&format!("{n}: {v}\r\n"));
        }
        let with_body = !self.body.is_empty() || matches!(self.method.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH");
        if with_body {
            head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        head.push_str("Connection: close\r\n\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

/// A URL's scheme (`http` or `https`), host, port and origin-form target (`/` when it has none;
/// no fragment).
pub fn parse_url(url: &str) -> Option<(String, String, u16, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let rest = rest.split('#').next().unwrap_or_default();
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, target) = rest.split_at(split);
    if authority.is_empty() || authority.contains('@') || authority.contains(char::is_whitespace) {
        return None;
    }
    let (host, port) = split_host(authority, default);
    if host.is_empty() || port == 0 {
        return None;
    }
    let target = match target {
        "" => "/".to_owned(),
        t if t.starts_with('?') => format!("/{t}"),
        t => t.to_owned(),
    };
    (!target.contains(char::is_whitespace)).then_some((scheme, host, port, target))
}

/// How to send a replay.
pub struct Options {
    /// Bytes of the response body kept.
    pub body_limit: usize,
    /// How long the whole exchange may take.
    pub timeout: Duration,
    /// The TLS client for an HTTPS request (`inspect` builds): it should trust the simee CA, which
    /// an inspecting proxy signs with, as well as the public roots.
    #[cfg(feature = "inspect")]
    pub tls: Option<std::sync::Arc<rustls::ClientConfig>>,
}

/// A connection to read and write, plain or TLS.
pub trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// Sends `req` through the proxy on `127.0.0.1:proxy_port` and reads the answer: a [`Flow`] with
/// its status, headers, body (cut at the limit), `ttfb_ms` and `millis`, or an `outcome` saying
/// why there was none. It never panics on what the network does.
pub fn send(proxy_port: u16, req: &Request, opts: &Options) -> Flow {
    send_from(proxy_port, req, opts, &mut |_| ())
}

/// [`send`], telling `connected` the replay's own port once it reached the proxy, before it sends
/// anything.
pub fn send_from(proxy_port: u16, req: &Request, opts: &Options, connected: &mut dyn FnMut(u16)) -> Flow {
    let started = Instant::now();
    let deadline = started + opts.timeout;
    let bytes = req.to_bytes(req.scheme == "http");
    let mut w = crate::h1::H1::new(if req.scheme == "https" { "https" } else { "http" }, opts.body_limit.max(1));
    let _ = w.client(&bytes, started);
    let failed = |why: String| {
        let mut f = Flow::connection(&req.method, &req.host, req.port);
        f.url = Some(req.url());
        f.scheme = Some(req.scheme.clone());
        f.path = Some(req.target.clone());
        f.outcome = format!("failed: {why}");
        f.millis = started.elapsed().as_millis() as u64;
        f
    };
    let mut stream = match open(proxy_port, req, deadline, opts, connected) {
        Ok(s) => s,
        Err(e) => return failed(e),
    };
    if let Err(e) = stream.write_all(&bytes).and_then(|()| stream.flush()) {
        return failed(format!("sending the request: {e}"));
    }
    let mut buf = vec![0u8; 16 * 1024];
    let mut error = None;
    loop {
        if Instant::now() >= deadline {
            error = Some(format!("no whole response within {} s", opts.timeout.as_secs()));
            break;
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(x) = w.server(&buf[..n], Instant::now()).into_iter().next() {
                    return x.into_flow(&req.host, req.port, "replay", Instant::now());
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
            // A TLS peer that closes without close_notify, after a response read to its end.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => {
                error = Some(format!("reading the response: {e}"));
                break;
            }
        }
    }
    match w.close(Instant::now()).into_iter().next() {
        Some(mut x) => {
            if x.status.is_none()
                && let Some(e) = error
            {
                x.error = Some(e);
            }
            x.into_flow(&req.host, req.port, "replay", Instant::now())
        }
        None => failed(error.unwrap_or_else(|| "the connection closed before a response".into())),
    }
}

/// A connection that reaches the origin through the proxy: the proxy itself for plain HTTP, a
/// `CONNECT` tunnel with TLS inside for HTTPS.
fn open(
    proxy_port: u16,
    req: &Request,
    deadline: Instant,
    opts: &Options,
    connected: &mut dyn FnMut(u16),
) -> Result<Box<dyn Stream>, String> {
    let left = || deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    let mut tcp = TcpStream::connect_timeout(&([127, 0, 0, 1], proxy_port).into(), left())
        .map_err(|e| format!("the device's proxy on port {proxy_port}: {e}"))?;
    // Reads wake at least every 250 ms, so the deadline is checked.
    let _ = tcp.set_read_timeout(Some(left().min(Duration::from_millis(250))));
    let _ = tcp.set_write_timeout(Some(left()));
    let _ = tcp.set_nodelay(true);
    if let Ok(ours) = tcp.local_addr() {
        connected(ours.port());
    }
    if req.scheme == "http" {
        return Ok(Box::new(tcp));
    }
    let authority = if req.host.contains(':') { format!("[{}]:{}", req.host, req.port) } else { format!("{}:{}", req.host, req.port) };
    tcp.write_all(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes())
        .map_err(|e| format!("opening a tunnel through the device's proxy: {e}"))?;
    let line = read_connect_reply(&mut tcp, deadline)?;
    if line.split_whitespace().nth(1) != Some("200") {
        return Err(format!("the device's proxy answered `{line}` (it couldn't reach {authority})"));
    }
    tls(tcp, &req.host, deadline, opts)
}

/// The status line of the proxy's answer to `CONNECT`, its head read to its end (and no further).
fn read_connect_reply(tcp: &mut TcpStream, deadline: Instant) -> Result<String, String> {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if Instant::now() >= deadline || head.len() > 8192 {
            return Err("the device's proxy didn't answer the tunnel in time".into());
        }
        match tcp.read(&mut b) {
            Ok(0) => {
                return Err("the device's proxy closed the connection: its shaping profile is offline, or dropped it (loss)".into());
            }
            Ok(_) => head.push(b[0]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
            Err(e) => return Err(format!("reading the proxy's answer: {e}")),
        }
    }
    Ok(String::from_utf8_lossy(&head).lines().next().unwrap_or_default().to_owned())
}

#[cfg(feature = "inspect")]
fn tls(tcp: TcpStream, host: &str, deadline: Instant, opts: &Options) -> Result<Box<dyn Stream>, String> {
    handshake(tcp, host, deadline, opts.tls.clone().ok_or("no TLS client for an HTTPS replay")?)
}

/// TLS over `tcp`, whose read timeout says how often the deadline is looked at.
#[cfg(feature = "inspect")]
fn handshake(
    mut tcp: TcpStream,
    host: &str,
    deadline: Instant,
    config: std::sync::Arc<rustls::ClientConfig>,
) -> Result<Box<dyn Stream>, String> {
    let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|e| format!("`{host}` isn't a server name: {e}"))?;
    let mut conn = rustls::ClientConnection::new(config, name).map_err(|e| e.to_string())?;
    while conn.is_handshaking() {
        if Instant::now() >= deadline {
            return Err("the TLS handshake didn't finish in time".into());
        }
        match conn.complete_io(&mut tcp) {
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
            Err(e) => return Err(format!("TLS with {host}: {e}")),
        }
    }
    Ok(Box::new(rustls::StreamOwned::new(conn, tcp)))
}

#[cfg(not(feature = "inspect"))]
fn tls(_: TcpStream, _: &str, _: Instant, _: &Options) -> Result<Box<dyn Stream>, String> {
    Err("replaying HTTPS needs a simee built with `--features inspect`".into())
}

/// TLS to `host` over `tcp`, a connection the caller made itself, trusting the public roots only.
/// `tcp` needs a read timeout: it is how often the deadline is looked at.
#[cfg(feature = "inspect")]
pub fn public_tls(tcp: TcpStream, host: &str, deadline: Instant) -> Result<Box<dyn Stream>, String> {
    static CONFIG: std::sync::OnceLock<Result<std::sync::Arc<rustls::ClientConfig>, String>> = std::sync::OnceLock::new();
    handshake(tcp, host, deadline, CONFIG.get_or_init(|| tls_client(&[])).clone()?)
}

/// This build has no TLS client.
#[cfg(not(feature = "inspect"))]
pub fn public_tls(_: TcpStream, _: &str, _: Instant) -> Result<Box<dyn Stream>, String> {
    Err("a TLS connection needs a simee built with `--features inspect`".into())
}

/// A TLS client for replays: the public (Mozilla) roots and `extra` (the simee CA's DER, which an
/// inspecting proxy signs with), HTTP/1.1 only.
#[cfg(feature = "inspect")]
pub fn tls_client(extra: &[&[u8]]) -> Result<std::sync::Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for der in extra {
        roots.add(rustls::pki_types::CertificateDer::from(der.to_vec())).map_err(|e| format!("a root for replays: {e}"))?;
    }
    let mut config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(std::sync::Arc::new(config))
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::capture::Body;

    fn captured() -> Flow {
        let mut f = Flow::connection("POST", "api.test", 443);
        f.seq = 3;
        f.url = Some("https://api.test/v1/items?x=1".into());
        f.protocol = Some("h2".into());
        f.request_headers = vec![
            (":method".into(), "POST".into()),
            ("content-type".into(), "application/json".into()),
            ("authorization".into(), "Bearer t".into()),
            ("content-encoding".into(), "gzip".into()),
            ("te".into(), "trailers".into()),
            ("content-length".into(), "99".into()),
        ];
        f.request_body_size = Some(30);
        f.request_body =
            Some(Body { size: 30, encoding: "utf8".into(), data: r#"{"a":1}"#.into(), decoded: Some("gzip".into()), ..Body::default() });
        f.inspect = Some("decrypted".into());
        f
    }

    /// An HTTP/2 request becomes HTTP/1.1: pseudo-headers and hop-by-hop headers go, a decoded
    /// body loses its Content-Encoding, and Host, Content-Length and Connection are set.
    #[test]
    fn a_captured_request_is_rebuilt_as_http1() {
        let r = Request::from_flow(&captured()).expect("replayable");
        assert_eq!((r.scheme.as_str(), r.host.as_str(), r.port, r.target.as_str()), ("https", "api.test", 443, "/v1/items?x=1"));
        assert_eq!(r.headers, vec![("content-type".into(), "application/json".into()), ("authorization".into(), "Bearer t".into())]);
        let text = String::from_utf8(r.to_bytes(false)).expect("utf8");
        assert_eq!(
            text,
            "POST /v1/items?x=1 HTTP/1.1\r\nHost: api.test\r\ncontent-type: application/json\r\nauthorization: Bearer t\r\n\
             Content-Length: 7\r\nConnection: close\r\n\r\n{\"a\":1}"
        );
        // Plain HTTP goes to the proxy in absolute form; a port that isn't the scheme's stays.
        let mut f = captured();
        f.url = Some("http://[::1]:8080".into());
        f.method = "GET".into();
        f.request_body = None;
        f.request_body_size = Some(0);
        let r = Request::from_flow(&f).expect("replayable");
        assert!(String::from_utf8(r.to_bytes(true)).expect("utf8").starts_with("GET http://[::1]:8080/ HTTP/1.1\r\nHost: [::1]:8080\r\n"));
        // A body that wasn't text is sent as the bytes it was.
        let mut f = captured();
        f.request_body = Some(Body { size: 3, encoding: "base64".into(), data: "AAEC".into(), ..Body::default() });
        f.request_body_size = Some(3);
        let r = Request::from_flow(&f).expect("replayable");
        assert_eq!(r.body, vec![0, 1, 2]);
        assert!(r.headers.iter().any(|(n, _)| n == "content-encoding"), "a body sent as it was keeps its encoding");
    }

    /// HTTP/2's split cookies go out as one Cookie line, joined with "; " where the first was;
    /// trailers are left out and counted.
    #[test]
    fn split_cookies_are_joined_and_trailers_left_out() {
        let mut f = captured();
        f.request_headers = vec![
            ("cookie".into(), "a=1".into()),
            ("accept".into(), "*/*".into()),
            ("cookie".into(), "sid=X".into()),
            ("Cookie".into(), "c=3".into()),
            ("grpc-timeout".into(), "1S".into()),
        ];
        f.request_trailers = 1;
        let r = Request::from_flow(&f).expect("replayable");
        assert_eq!(r.headers, vec![("cookie".into(), "a=1; sid=X; c=3".into()), ("accept".into(), "*/*".into())]);
        assert_eq!(r.trailers_dropped, 1);
        let text = String::from_utf8(r.to_bytes(false)).expect("utf8");
        assert_eq!(text.matches("ookie:").count(), 1, "{text}");
        // A trailer count past the list (its headers freed since) takes nothing it shouldn't.
        f.request_trailers = 99;
        assert!(Request::from_flow(&f).expect_err("no head left").contains("headers weren't kept"));
    }

    /// What can't be sent as it was is refused, with why.
    #[test]
    fn requests_not_captured_whole_are_refused() {
        let refused = |f: Flow| Request::from_flow(&f).expect_err("refused");
        assert!(refused(Flow::connection("CONNECT", "a.test", 443)).contains("tunnel"));
        let mut f = captured();
        f.request_body = None;
        assert!(refused(f).contains("wasn't kept"));
        let mut f = captured();
        f.request_body.as_mut().expect("body").truncated = true;
        assert!(refused(f).contains("body_limit"));
        let mut f = captured();
        f.request_headers.clear();
        assert!(refused(f).contains("headers weren't kept"));
        let mut f = captured();
        f.inspect_note = Some("headers cut: the proxy's memory budget was full".into());
        assert!(refused(f).contains("cut"));
        let mut f = captured();
        f.url = Some("ftp://a.test/x".into());
        assert!(refused(f).contains("isn't one"));
        let mut f = captured();
        f.request_headers.push(("content-type".into(), "application/grpc+proto".into()));
        f.request_headers.retain(|(n, v)| n != "content-type" || v.starts_with("application/grpc"));
        assert!(refused(f).contains("gRPC"));
    }

    #[test]
    fn urls_parse_to_where_and_what() {
        let p = |u: &str| parse_url(u);
        assert_eq!(p("https://a.test"), Some(("https".into(), "a.test".into(), 443, "/".into())));
        assert_eq!(p("HTTP://a.test:81?q#f"), Some(("http".into(), "a.test".into(), 81, "/?q".into())));
        assert_eq!(p("https://[::1]:9/p"), Some(("https".into(), "::1".into(), 9, "/p".into())));
        assert_eq!(p("https://user@a.test/"), None);
        assert_eq!(p("https:///x"), None);
        assert_eq!(p("https://a.test/a b"), None);
    }

    /// A plain HTTP origin that answers each request with what it got, and the proxy in front of
    /// it: a replay goes through the proxy (its profile's latency applies) and reads the answer.
    #[test]
    fn a_plain_replay_goes_through_the_proxy_and_is_shaped() {
        let origin = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut c in origin.incoming().flatten() {
                let mut got = Vec::new();
                let mut b = [0u8; 4096];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") || !got.ends_with(b"{\"a\":1}") {
                    match c.read(&mut b) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&b[..n]),
                    }
                }
                let echo = String::from_utf8_lossy(&got).replace("\r\n", "|");
                let reply = format!("HTTP/1.1 201 Created\r\nContent-Type: text/plain\r\nSet-Cookie: s=1\r\n\r\n{echo}");
                let _ = c.write_all(reply.as_bytes());
            }
        });
        let dir = std::env::temp_dir().join(format!("sim-netshape-replay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let conf = dir.join("p.conf");
        std::fs::write(&conf, crate::Profile { latency_ms: 50, ..crate::Profile::default() }.to_conf()).expect("conf");
        let proxy = crate::proxy::Proxy::start(conf.clone()).expect("proxy");
        let mut f = captured();
        f.url = Some(format!("http://127.0.0.1:{port}/echo"));
        let req = Request::from_flow(&f).expect("replayable");
        let opts = Options {
            body_limit: 1 << 20,
            timeout: Duration::from_secs(10),
            #[cfg(feature = "inspect")]
            tls: None,
        };
        let got = send(proxy.port, &req, &opts);
        assert_eq!((got.status, got.outcome.as_str()), (Some(201), "ok"), "{got:?}");
        assert!(got.millis >= 50, "the profile's latency applies: {} ms", got.millis);
        let body = got.response_body.expect("body").data;
        assert!(body.starts_with("POST /echo HTTP/1.1|Host: 127.0.0.1:"), "{body}");
        assert!(body.contains("authorization: Bearer t|") && body.ends_with("{\"a\":1}"), "{body}");
        assert_eq!(got.response_headers[1], ("Set-Cookie".into(), "s=1".into()));
        assert!(got.ttfb_ms.is_some_and(|t| t <= got.millis));
        // Offline: the proxy refuses it, and the replay says so.
        std::fs::write(&conf, crate::Profile { offline: true, ..crate::Profile::default() }.to_conf()).expect("conf");
        std::thread::sleep(Duration::from_millis(300));
        let off = send(proxy.port, &req, &opts);
        assert!(off.status.is_none() && off.outcome.starts_with("failed: "), "{off:?}");
        // No proxy listening: an error, not a hang.
        drop(proxy);
        let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
        let gone = closed.local_addr().expect("addr").port();
        drop(closed);
        let none = send(gone, &req, &opts);
        assert!(none.outcome.contains("the device's proxy"), "{none:?}");
        std::fs::remove_dir_all(dir).ok();
    }
}
