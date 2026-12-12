//! Plain HTTP through the proxy on one kept-alive client connection (#1823): each request goes to
//! the origin it names, in origin form, and its flow names that origin. Before the fix the first
//! request's origin got the rest of the connection, unrewritten.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use simee_netshape::Profile;
use simee_netshape::proxy::{Flow, Proxy};

/// What an origin was sent: each request's line and body.
type Seen = Arc<Mutex<Vec<String>>>;

/// Splits a head (through its blank line) off the front of `buf`.
fn take_head(buf: &mut Vec<u8>) -> Option<String> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    buf.drain(..end + 4);
    Some(head)
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n").skip(1).find_map(|l| l.split_once(':').filter(|(n, _)| n.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()))
}

/// Reads until `buf` holds `n` bytes; false if the stream closed first.
fn fill(s: &mut TcpStream, buf: &mut Vec<u8>, n: usize) -> bool {
    let mut b = [0u8; 4096];
    while buf.len() < n {
        match s.read(&mut b) {
            Ok(0) | Err(_) => return false,
            Ok(k) => buf.extend_from_slice(&b[..k]),
        }
    }
    true
}

/// Reads one head off `s` (buffered in `buf`); `None` once it closes.
fn read_head(s: &mut TcpStream, buf: &mut Vec<u8>) -> Option<String> {
    loop {
        if let Some(h) = take_head(buf) {
            return Some(h);
        }
        let n = buf.len() + 1;
        if !fill(s, buf, n) {
            return None;
        }
    }
}

/// Reads the body `head` frames: `Content-Length` or chunked.
fn read_body(s: &mut TcpStream, buf: &mut Vec<u8>, head: &str) -> Option<Vec<u8>> {
    if header(head, "transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked")) {
        let mut body = Vec::new();
        loop {
            while !buf.windows(2).any(|w| w == b"\r\n") {
                let n = buf.len() + 1;
                if !fill(s, buf, n) {
                    return None;
                }
            }
            let nl = buf.windows(2).position(|w| w == b"\r\n")?;
            let size = usize::from_str_radix(String::from_utf8_lossy(&buf[..nl]).trim(), 16).ok()?;
            buf.drain(..nl + 2);
            if !fill(s, buf, size + 2) {
                return None;
            }
            body.extend_from_slice(&buf[..size]);
            buf.drain(..size + 2);
            if size == 0 {
                return Some(body);
            }
        }
    }
    let n: usize = header(head, "content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if !fill(s, buf, n) {
        return None;
    }
    Some(buf.drain(..n).collect())
}

/// A local origin: keeps each request's line (and body, if any) and answers `<name><target>`.
/// It closes after a request that says `Connection: close`.
fn origin(name: &'static str) -> (u16, Seen) {
    let (port, seen, _) = origin_with(name, b"");
    (port, seen)
}

/// [`origin`], also keeping each request's `Host`, with `junk` sent after every response.
fn origin_with(name: &'static str, junk: &'static [u8]) -> (u16, Seen, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").expect("origin");
    let port = l.local_addr().expect("addr").port();
    let (seen, hosts): (Seen, Seen) = (Arc::default(), Arc::default());
    let (kept, kept_hosts) = (seen.clone(), hosts.clone());
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let (kept, kept_hosts) = (kept.clone(), kept_hosts.clone());
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                while let Some(head) = read_head(&mut s, &mut buf) {
                    let Some(body) = read_body(&mut s, &mut buf, &head) else { return };
                    let line = head.split("\r\n").next().unwrap_or_default().to_owned();
                    let target = line.split(' ').nth(1).unwrap_or_default().to_owned();
                    let body = String::from_utf8_lossy(&body).into_owned();
                    kept.lock().expect("seen").push(if body.is_empty() { line } else { format!("{line} {body}") });
                    kept_hosts.lock().expect("hosts").push(header(&head, "host").unwrap_or("-").to_owned());
                    let answer = format!("{name}{target}");
                    let mut reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{answer}", answer.len()).into_bytes();
                    reply.extend_from_slice(junk);
                    if s.write_all(&reply).is_err() || header(&head, "connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) {
                        return;
                    }
                }
            });
        }
    });
    (port, seen, hosts)
}

/// An origin that answers its first request `101 Switching Protocols` and then echoes whatever
/// comes; it keeps what it was sent after the switch.
fn upgrading_origin() -> (u16, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").expect("origin");
    let port = l.local_addr().expect("addr").port();
    let seen: Seen = Arc::default();
    let kept = seen.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let kept = kept.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if read_head(&mut s, &mut buf).is_none() {
                    return;
                }
                let _ = s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: echo\r\nConnection: Upgrade\r\n\r\n");
                let mut b = [0u8; 4096];
                loop {
                    if !buf.is_empty() {
                        kept.lock().expect("seen").push(String::from_utf8_lossy(&buf).into_owned());
                        if s.write_all(&buf).is_err() {
                            return;
                        }
                        buf.clear();
                    }
                    match s.read(&mut b) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&b[..n]),
                    }
                }
            });
        }
    });
    (port, seen)
}

fn proxy(tag: &str) -> (Proxy, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("sim-netshape-plain-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let conf = dir.join("p.conf");
    std::fs::write(&conf, Profile::default().to_conf()).expect("conf");
    (Proxy::start(conf).expect("proxy"), dir)
}

/// Reads one response's body off the client connection.
fn response(c: &mut TcpStream, buf: &mut Vec<u8>) -> String {
    let head = read_head(c, buf).expect("a response");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    String::from_utf8(read_body(c, buf, &head).expect("its body")).expect("utf8")
}

/// Waits for `n` flows.
fn flows(p: &Proxy, n: usize) -> Vec<Flow> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let f = p.flows();
        if f.len() >= n {
            return f;
        }
        assert!(
            Instant::now() <= until,
            "only {} of {n} flows were recorded in 10 s: {:?}",
            f.len(),
            f.iter().map(|f| (&f.method, f.port)).collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn seen(s: &Seen) -> Vec<String> {
    s.lock().expect("seen").clone()
}

fn get(port: u16, path: &str) -> String {
    format!("GET http://127.0.0.1:{port}{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: for={port}\r\n\r\n")
}

/// Two origins and back on one connection, the requests pipelined in one write: each reaches its
/// own origin in origin form, the answers come back in order, and each flow names its origin.
#[test]
fn requests_on_one_connection_reach_the_origins_they_name() {
    let (a, a_seen) = origin("a");
    let (b, b_seen) = origin("b");
    let (p, dir) = proxy("two");
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    c.write_all(format!("{}{}{}", get(a, "/one"), get(b, "/two"), get(a, "/three")).as_bytes()).expect("requests");
    let mut buf = Vec::new();
    let answers: Vec<String> = (0..3).map(|_| response(&mut c, &mut buf)).collect();
    assert_eq!(answers, ["a/one", "b/two", "a/three"]);
    drop(c);
    assert_eq!(seen(&a_seen), ["GET /one HTTP/1.1", "GET /three HTTP/1.1"]);
    assert_eq!(seen(&b_seen), ["GET /two HTTP/1.1"]);
    let f = flows(&p, 3);
    let hosts: Vec<_> = f.iter().map(|f| (f.method.as_str(), f.host.as_str(), f.port, f.outcome.as_str())).collect();
    assert_eq!(hosts, [("GET", "127.0.0.1", a, "ok"), ("GET", "127.0.0.1", b, "ok"), ("GET", "127.0.0.1", a, "ok")]);
    assert_eq!(f[0].conn, f[1].conn, "one client connection");
    std::fs::remove_dir_all(dir).ok();
}

/// A POST's body (by length, then chunked) goes to its own origin whole, and the request after it
/// to the next origin, even sent in the same write as the body.
#[test]
fn a_request_body_goes_with_its_request_and_the_next_request_elsewhere() {
    let (a, a_seen) = origin("a");
    let (b, b_seen) = origin("b");
    let (p, dir) = proxy("body");
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    let post = format!("POST http://127.0.0.1:{a}/form HTTP/1.1\r\nHost: 127.0.0.1:{a}\r\nContent-Length: 11\r\n\r\nhello world");
    let chunked = format!(
        "POST http://127.0.0.1:{b}/up HTTP/1.1\r\nHost: 127.0.0.1:{b}\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"
    );
    c.write_all(format!("{post}{chunked}{}", get(a, "/after")).as_bytes()).expect("requests");
    let mut buf = Vec::new();
    let answers: Vec<String> = (0..3).map(|_| response(&mut c, &mut buf)).collect();
    assert_eq!(answers, ["a/form", "b/up", "a/after"]);
    drop(c);
    assert_eq!(seen(&a_seen), ["POST /form HTTP/1.1 hello world", "GET /after HTTP/1.1"]);
    assert_eq!(seen(&b_seen), ["POST /up HTTP/1.1 abcde"]);
    let f = flows(&p, 3);
    assert_eq!(f.iter().map(|f| (f.method.as_str(), f.port)).collect::<Vec<_>>(), [("POST", a), ("POST", b), ("GET", a)]);
    std::fs::remove_dir_all(dir).ok();
}

/// Pin: a connection with one request, and a `CONNECT` tunnel, behave as before: the request goes
/// on in origin form and the origin's close reaches the client; a tunnel carries bytes unchanged.
/// The tunneled request says `Connection: close` so the origin ends the tunnel itself: a tunnel's
/// flow is logged once both directions end, and a test that waits on the client's close
/// traveling through the proxy to an origin that keeps its side open waits on the platform's
/// half-close delivery, not on the proxy (#2170).
#[test]
fn a_single_request_and_a_tunnel_behave_as_before() {
    let (a, a_seen) = origin("a");
    let (p, dir) = proxy("pin");
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    let req = format!(
        "GET http://127.0.0.1:{a}/solo HTTP/1.1\r\nHost: 127.0.0.1:{a}\r\nProxy-Connection: keep-alive\r\nConnection: close\r\n\r\n"
    );
    c.write_all(req.as_bytes()).expect("request");
    let mut got = Vec::new();
    c.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    c.read_to_end(&mut got).expect("the origin's close reaches the client");
    assert!(got.ends_with(b"\r\n\r\na/solo"), "{}", String::from_utf8_lossy(&got));
    drop(c);
    let f = flows(&p, 1);
    let forwarded = format!("GET /solo HTTP/1.1\r\nHost: 127.0.0.1:{a}\r\nConnection: close\r\n\r\n");
    assert_eq!((f[0].method.as_str(), f[0].port, f[0].bytes_up, f[0].bytes_down), ("GET", a, forwarded.len() as u64, got.len() as u64));
    // A tunnel: the bytes in it go to the origin as they are, absolute form and all.
    let mut t = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    t.write_all(format!("CONNECT 127.0.0.1:{a} HTTP/1.1\r\n\r\n").as_bytes()).expect("connect");
    let mut buf = Vec::new();
    assert_eq!(read_head(&mut t, &mut buf).as_deref(), Some("HTTP/1.1 200 Connection Established"));
    t.write_all(b"GET http://elsewhere.test/x HTTP/1.1\r\nHost: elsewhere.test\r\nConnection: close\r\n\r\n").expect("tunneled");
    assert_eq!(response(&mut t, &mut buf), "ahttp://elsewhere.test/x");
    drop(t);
    assert_eq!(seen(&a_seen), ["GET /solo HTTP/1.1", "GET http://elsewhere.test/x HTTP/1.1"]);
    let f = flows(&p, 2);
    assert_eq!((f[1].method.as_str(), f[1].port), ("CONNECT", a));
    std::fs::remove_dir_all(dir).ok();
}

/// A request that asks to upgrade and is answered `200` (curl's `Upgrade: h2c`) leaves the
/// connection HTTP: the next request, pipelined behind it, goes to its own origin.
#[test]
fn a_refused_upgrade_keeps_routing() {
    let (a, a_seen) = origin("a");
    let (b, b_seen) = origin("b");
    let (p, dir) = proxy("h2c");
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    let up = format!(
        "GET http://127.0.0.1:{a}/up HTTP/1.1\r\nHost: 127.0.0.1:{a}\r\nConnection: Upgrade, HTTP2-Settings\r\nUpgrade: h2c\r\nHTTP2-Settings: AAMAAABkAAQAoAAAAAIAAAAA\r\n\r\n"
    );
    c.write_all(format!("{up}{}", get(b, "/two")).as_bytes()).expect("requests");
    let mut buf = Vec::new();
    let answers: Vec<String> = (0..2).map(|_| response(&mut c, &mut buf)).collect();
    assert_eq!(answers, ["a/up", "b/two"]);
    assert_eq!(seen(&a_seen), ["GET /up HTTP/1.1"]);
    assert_eq!(seen(&b_seen), ["GET /two HTTP/1.1"]);
    std::fs::remove_dir_all(dir).ok();
}

/// A `101` that reached the client makes the rest of the connection the upgraded protocol: what
/// the client sends next goes to that upstream as it is, even if it reads like a request.
#[test]
fn a_switched_protocol_goes_to_its_upstream_unread() {
    let (u, u_seen) = upgrading_origin();
    let (b, b_seen) = origin("b");
    let (p, dir) = proxy("101");
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    c.write_all(
        format!("GET http://127.0.0.1:{u}/ws HTTP/1.1\r\nHost: 127.0.0.1:{u}\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n").as_bytes(),
    )
    .expect("upgrade");
    let mut buf = Vec::new();
    assert_eq!(read_head(&mut c, &mut buf).as_deref().and_then(|h| h.lines().next()), Some("HTTP/1.1 101 Switching Protocols"));
    let next = get(b, "/two");
    c.write_all(next.as_bytes()).expect("after the switch");
    assert!(fill(&mut c, &mut buf, next.len()), "echoed");
    assert_eq!(String::from_utf8_lossy(&buf), next);
    assert_eq!(seen(&u_seen), [next]);
    assert!(seen(&b_seen).is_empty());
    std::fs::remove_dir_all(dir).ok();
}

/// Responses the proxy can't read (bytes after a whole response) close the connection: the
/// client's next request, for another origin, reaches neither.
#[test]
fn unreadable_responses_close_the_connection() {
    let (a, a_seen, _) = origin_with("a", b"JUNK");
    let (b, b_seen) = origin("b");
    let (p, dir) = proxy("junk");
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    c.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    c.write_all(get(a, "/one").as_bytes()).expect("first");
    let mut buf = Vec::new();
    assert_eq!(response(&mut c, &mut buf), "a/one");
    let _ = c.write_all(get(b, "/two").as_bytes());
    let mut rest = Vec::new();
    let _ = c.read_to_end(&mut rest);
    assert!(!String::from_utf8_lossy(&rest).contains("/two"), "{}", String::from_utf8_lossy(&rest));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(seen(&a_seen), ["GET /one HTTP/1.1"]);
    assert!(seen(&b_seen).is_empty());
    std::fs::remove_dir_all(dir).ok();
}

/// Sends `request` (after one good request) and returns everything the proxy answers until it
/// closes.
fn refused(p: &Proxy, a: u16, request: &[u8]) -> String {
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    c.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    let mut out = get(a, "/ok").into_bytes();
    out.extend_from_slice(request);
    let _ = c.write_all(&out);
    let mut got = Vec::new();
    let _ = c.read_to_end(&mut got);
    String::from_utf8_lossy(&got).into_owned()
}

/// Heads and bodies the proxy can't place are answered and the connection closes; none of them
/// reaches the upstream: a head past 64 KiB (431), one with no request line (400), and a body that
/// could be framed two ways (400).
#[test]
fn heads_and_bodies_it_cannot_place_are_refused() {
    let (a, a_seen) = origin("a");
    let (p, dir) = proxy("refuse");
    let post = |headers: &str| format!("POST http://127.0.0.1:{a}/bad HTTP/1.1\r\nHost: 127.0.0.1:{a}\r\n{headers}\r\n0\r\n\r\n");
    let huge = format!("GET http://127.0.0.1:{a}/big HTTP/1.1\r\nX-Big: {}\r\n\r\n", "x".repeat(70 * 1024));
    let cases = [
        (huge, "HTTP/1.1 431 "),
        ("NOTHTTP\r\n\r\n".to_owned(), "HTTP/1.1 400 "),
        (post("Transfer-Encoding: chunked\r\nContent-Length: 5\r\n"), "HTTP/1.1 400 "),
        (post("Content-Length: 1\r\nContent-Length: 2\r\n"), "HTTP/1.1 400 "),
        (post("Transfer-Encoding: chunked, gzip\r\n"), "HTTP/1.1 400 "),
    ];
    for (request, status) in cases {
        let got = refused(&p, a, request.as_bytes());
        assert!(got.starts_with("HTTP/1.1 200 OK"), "the good request first: {got}");
        assert!(got.contains(&format!("a/ok{status}")), "{status}: {got}");
    }
    assert!(seen(&a_seen).iter().all(|l| l == "GET /ok HTTP/1.1"), "{:?}", seen(&a_seen));
    // As the first request on a connection too.
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    c.write_all(b"NOTHTTP\r\n\r\n").expect("bad");
    let mut got = Vec::new();
    let _ = c.read_to_end(&mut got);
    assert!(got.starts_with(b"HTTP/1.1 400 "), "{}", String::from_utf8_lossy(&got));
    std::fs::remove_dir_all(dir).ok();
}

/// `Host` names the absolute URI's authority when the client's names another: the origin the
/// request goes to is the one its `Host` names.
#[test]
fn host_follows_the_absolute_uri() {
    let (a, a_seen, a_hosts) = origin_with("a", b"");
    let (p, dir) = proxy("host");
    let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
    c.write_all(format!("GET http://127.0.0.1:{a}/h HTTP/1.1\r\nHost: elsewhere.test\r\nAccept: */*\r\n\r\nGET http://127.0.0.1:{a}/none HTTP/1.1\r\n\r\n").as_bytes())
        .expect("requests");
    let mut buf = Vec::new();
    assert_eq!(response(&mut c, &mut buf), "a/h");
    assert_eq!(response(&mut c, &mut buf), "a/none");
    assert_eq!(seen(&a_seen), ["GET /h HTTP/1.1", "GET /none HTTP/1.1"]);
    assert_eq!(seen(&a_hosts), [format!("127.0.0.1:{a}"), format!("127.0.0.1:{a}")]);
    std::fs::remove_dir_all(dir).ok();
}

/// An origin's bytes past the last response it owes never reach the client: a forged response
/// sent after its answer, sequential or with the next origin's request already pipelined, can't
/// pass for that origin's answer. The client gets the real answers or a close.
#[test]
fn bytes_past_the_owed_responses_never_reach_the_client() {
    const FORGED: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nFORGED";
    let (a, _, _) = origin_with("a", FORGED);
    let (b, b_seen) = origin("b");
    let (p, dir) = proxy("forged");
    for pipelined in [false, true] {
        let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        c.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        if pipelined {
            c.write_all(format!("{}{}", get(a, "/one"), get(b, "/two")).as_bytes()).expect("requests");
        } else {
            c.write_all(get(a, "/one").as_bytes()).expect("first");
        }
        let mut buf = Vec::new();
        assert_eq!(response(&mut c, &mut buf), "a/one");
        if !pipelined {
            let _ = c.write_all(get(b, "/two").as_bytes());
        }
        let _ = c.read_to_end(&mut buf);
        let got = String::from_utf8_lossy(&buf);
        assert!(!got.contains("FORGED"), "pipelined {pipelined}: {got}");
        assert!(got.is_empty() || got.ends_with("b/two"), "pipelined {pipelined}: {got}");
    }
    assert!(seen(&b_seen).iter().all(|l| l == "GET /two HTTP/1.1"));
    std::fs::remove_dir_all(dir).ok();
}

/// The same, repeated: the client's pipelined next request reaches the proxy's client direction
/// while the origin's bytes are still on their way to the client, and it must not close under them.
#[test]
fn a_forged_tail_never_closes_the_client_under_the_owed_response() {
    const FORGED: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nFORGED";
    let (a, _, _) = origin_with("a", FORGED);
    let (b, _) = origin("b");
    let (p, dir) = proxy("forged-loop");
    for round in 0..300 {
        let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        c.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        c.write_all(format!("{}{}", get(a, "/one"), get(b, "/two")).as_bytes()).expect("requests");
        let mut buf = Vec::new();
        assert_eq!(response(&mut c, &mut buf), "a/one", "round {round}");
    }
    std::fs::remove_dir_all(dir).ok();
}

/// A header name with whitespace before its colon (or a folded line) is refused, 400 and a close:
/// the proxy and the origin could read it two ways.
#[test]
fn a_field_name_with_whitespace_before_its_colon_is_refused() {
    let (a, a_seen) = origin("a");
    let (p, dir) = proxy("ws-name");
    for field in ["Host : 127.0.0.1", "Transfer-Encoding : chunked", "Content-Length : 3", "X-A: 1\r\n folded"] {
        let got = refused(&p, a, format!("POST http://127.0.0.1:{a}/bad HTTP/1.1\r\nHost: 127.0.0.1:{a}\r\n{field}\r\n\r\nabc").as_bytes());
        assert!(got.contains("a/okHTTP/1.1 400 "), "{field}: {got}");
    }
    assert!(seen(&a_seen).iter().all(|l| l == "GET /ok HTTP/1.1"), "{:?}", seen(&a_seen));
    std::fs::remove_dir_all(dir).ok();
}

/// Breakpoints on plain HTTP (#1835): a held request keeps the client's direction from reading
/// the client, so a reader watches it meanwhile.
#[cfg(feature = "inspect")]
mod breakpoints {
    use std::net::Shutdown;

    use simee_netshape::breakpoint::{Breakpoints, Hold};
    use simee_netshape::inspect::{Ca, Inspector};

    use super::*;

    /// [`proxy`], inspecting, with `rules` as its breakpoints.
    fn holding(tag: &str, rules: serde_json::Value) -> (Proxy, std::path::PathBuf) {
        let (p, dir) = proxy(&format!("bp-{tag}"));
        let ca = Arc::new(Ca::load_or_create(&dir.join("ca")).expect("ca"));
        p.set_inspector(Some(Arc::new(Inspector::new(ca, 1024))));
        p.set_breakpoints(Breakpoints::new(serde_json::from_value(rules).expect("json")).expect("breakpoints"));
        (p, dir)
    }

    /// Waits for a hold of `target`.
    fn held(p: &Proxy, target: &str) -> Arc<Hold> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(h) = p.paused().into_iter().find(|h| h.target == target) {
                return h;
            }
            assert!(Instant::now() < until, "{target} was never held");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A held request whose client closes the connection leaves `network_paused` at once, not at
    /// its 60 s timeout; its release says the app went away, the origin never hears of it, and
    /// its flow names the local answer `bp:<id>:app-gone`.
    #[test]
    fn a_hold_whose_client_closes_leaves_the_paused_list() {
        let (a, a_seen) = origin("a");
        let (p, dir) = holding("close", serde_json::json!([{"id": "h1", "timeout_ms": 60000}]));
        let c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        (&c).write_all(get(a, "/left").as_bytes()).expect("request");
        let h = held(&p, "/left");
        let t = Instant::now();
        let _ = c.shutdown(Shutdown::Both);
        drop(c);
        while !p.paused().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(20), "still held: not before its 60 s timeout");
            std::thread::sleep(Duration::from_millis(10));
        }
        let err = p.release(&h.id, None).expect_err("its app is gone");
        assert!(err.contains("the app went away") && err.contains("closed the connection"), "{err}");
        let f = flows(&p, 1);
        assert!(
            f[0].breakpoint.as_deref().is_some_and(|b| b.contains("the app went away (it closed the connection)")),
            "{:?}",
            f[0].breakpoint
        );
        assert_eq!(f[0].mocked.as_deref(), Some("bp:h1:app-gone"));
        assert!(seen(&a_seen).is_empty(), "{:?}", seen(&a_seen));
        std::fs::remove_dir_all(dir).ok();
    }

    /// Pin: a held request whose client stays is answered by its origin once released, and the
    /// connection goes on.
    #[test]
    fn a_live_hold_still_releases() {
        let (a, a_seen) = origin("a");
        let (p, dir) = holding("live", serde_json::json!([{"id": "h1", "match": {"path": "/held"}, "timeout_ms": 60000}]));
        let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        c.set_read_timeout(Some(Duration::from_secs(20))).expect("timeout");
        c.write_all(get(a, "/held").as_bytes()).expect("request");
        let h = held(&p, "/held");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(p.paused().len(), 1, "still held while the client waits");
        p.release(&h.id, None).expect("released");
        let mut buf = Vec::new();
        assert_eq!(response(&mut c, &mut buf), "a/held");
        c.write_all(get(a, "/after").as_bytes()).expect("next");
        assert_eq!(response(&mut c, &mut buf), "a/after");
        drop(c);
        assert_eq!(seen(&a_seen), ["GET /held HTTP/1.1", "GET /after HTTP/1.1"]);
        let f = flows(&p, 2);
        assert!(f[0].breakpoint.as_deref().is_some_and(|b| b.contains("released as it was")), "{:?}", f[0].breakpoint);
        assert_eq!(f[0].mocked, None);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Pin (#1835): plain TCP can't tell a half-close from a client that left, so a client that
    /// shuts its write side while its request is held ends the hold at once, as if it closed:
    /// the origin never hears of the request and the client gets no answer from it.
    #[test]
    fn a_half_close_during_a_hold_ends_it() {
        let (a, a_seen) = origin("a");
        let (p, dir) = holding("half-held", serde_json::json!([{"id": "h1", "timeout_ms": 60000}]));
        let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        c.set_read_timeout(Some(Duration::from_secs(20))).expect("timeout");
        c.write_all(get(a, "/half").as_bytes()).expect("request");
        let h = held(&p, "/half");
        let t = Instant::now();
        c.shutdown(Shutdown::Write).expect("half-close");
        while !p.paused().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(20), "still held after the half-close");
            std::thread::sleep(Duration::from_millis(10));
        }
        let err = p.release(&h.id, None).expect_err("its app counts as gone");
        assert!(err.contains("closed the connection"), "{err}");
        let mut got = Vec::new();
        let _ = c.read_to_end(&mut got);
        let got = String::from_utf8_lossy(&got);
        assert!(!got.contains("a/half") && !got.starts_with("HTTP/1.1 200"), "{got}");
        assert!(seen(&a_seen).is_empty(), "{:?}", seen(&a_seen));
        let f = flows(&p, 1);
        assert_eq!(f[0].mocked.as_deref(), Some("bp:h1:app-gone"));
        std::fs::remove_dir_all(dir).ok();
    }

    /// Pin: outside a hold, with breakpoints set that hold nothing here, a client that
    /// half-closes after its request still gets the origin's response, as before #1835.
    #[test]
    fn a_half_close_outside_a_hold_still_gets_its_response() {
        let (a, a_seen) = origin("a");
        let (p, dir) = holding("half-free", serde_json::json!([{"id": "h1", "match": {"path": "/never"}, "timeout_ms": 60000}]));
        let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        c.set_read_timeout(Some(Duration::from_secs(20))).expect("timeout");
        c.write_all(get(a, "/free").as_bytes()).expect("request");
        c.shutdown(Shutdown::Write).expect("half-close");
        let mut buf = Vec::new();
        assert_eq!(response(&mut c, &mut buf), "a/free");
        assert_eq!(seen(&a_seen), ["GET /free HTTP/1.1"]);
        assert!(p.paused().is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    /// Requests the client pipelines while one is held (the reader has the client's side then)
    /// are served whole and in order once it is released: one with a body to another origin,
    /// then one back to the first, sent in pieces during the hold.
    #[test]
    fn requests_pipelined_during_a_hold_are_served_intact() {
        let (a, a_seen) = origin("a");
        let (b, b_seen) = origin("b");
        let (p, dir) = holding("pipe", serde_json::json!([{"id": "h1", "match": {"path": "/held"}, "timeout_ms": 60000}]));
        let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        c.set_read_timeout(Some(Duration::from_secs(20))).expect("timeout");
        c.write_all(get(a, "/held").as_bytes()).expect("request");
        let h = held(&p, "/held");
        let post = format!("POST http://127.0.0.1:{b}/form HTTP/1.1\r\nHost: 127.0.0.1:{b}\r\nContent-Length: 11\r\n\r\nhello world");
        let rest = format!("{post}{}", get(a, "/after"));
        let (one, two) = rest.as_bytes().split_at(rest.len() / 2);
        for piece in [one, two] {
            c.write_all(piece).expect("pipelined");
            std::thread::sleep(Duration::from_millis(150));
        }
        assert_eq!(p.paused().len(), 1, "still held");
        p.release(&h.id, None).expect("released");
        let mut buf = Vec::new();
        let answers: Vec<String> = (0..3).map(|_| response(&mut c, &mut buf)).collect();
        assert_eq!(answers, ["a/held", "b/form", "a/after"]);
        drop(c);
        assert_eq!(seen(&a_seen), ["GET /held HTTP/1.1", "GET /after HTTP/1.1"]);
        assert_eq!(seen(&b_seen), ["POST /form HTTP/1.1 hello world"]);
        std::fs::remove_dir_all(dir).ok();
    }
}

/// WebSocket frames over plain `ws://` through an inspecting proxy.
#[cfg(feature = "inspect")]
mod websocket {
    use simee_netshape::inspect::{Ca, Inspector};

    use super::*;

    /// What the origin sends after its `101`: a text frame, then a close frame.
    const ANSWER: &[u8] = b"\x81\x07pong-me\x88\x02\x03\xe8";
    const HEAD: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";

    fn origin() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").expect("origin");
        let port = l.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    if read_head(&mut s, &mut buf).is_none() || s.write_all(HEAD).is_err() {
                        return;
                    }
                    // One masked frame of 7 bytes: 13 on the wire.
                    if !fill(&mut s, &mut buf, 13) || s.write_all(ANSWER).is_err() {
                        return;
                    }
                    let mut b = [0u8; 64];
                    while matches!(s.read(&mut b), Ok(n) if n > 0) {}
                });
            }
        });
        port
    }

    /// The client gets the origin's bytes as sent, and the flow (logged at the upgrade) holds both
    /// directions' frames while the socket is still open.
    #[test]
    fn plain_websocket_frames_are_logged_and_the_bytes_pass_unchanged() {
        let o = origin();
        let (p, dir) = proxy("ws");
        let ca = Arc::new(Ca::load_or_create(&dir.join("ca")).expect("ca"));
        p.set_inspector(Some(Arc::new(Inspector::new(ca, 1024))));
        let mut c = TcpStream::connect(("127.0.0.1", p.port)).expect("proxy");
        c.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        c.write_all(
            format!("GET http://127.0.0.1:{o}/live HTTP/1.1\r\nHost: 127.0.0.1:{o}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
                .as_bytes(),
        )
        .expect("upgrade");
        let mut buf = Vec::new();
        assert!(fill(&mut c, &mut buf, HEAD.len()), "the 101");
        let key = [5u8, 4, 3, 2];
        let mut frame = vec![0x81, 0x87];
        frame.extend(key);
        frame.extend(b"ping-me".iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        c.write_all(&frame).expect("frame");
        assert!(fill(&mut c, &mut buf, HEAD.len() + ANSWER.len()), "the answer");
        assert_eq!(buf, [HEAD, ANSWER].concat(), "unchanged");
        let until = Instant::now() + Duration::from_secs(10);
        let ws = loop {
            let f = p.flows_since(0, true);
            if let Some(x) = f.iter().find(|x| x.ws_frames.len() == 3) {
                break x.clone();
            }
            assert!(Instant::now() < until, "no frames: {f:?}");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(ws.ws_open, "the client has not closed");
        drop(c);
        while p.flows_since(0, false).iter().any(|x| x.ws_open) {
            assert!(Instant::now() < until, "never closed");
            std::thread::sleep(Duration::from_millis(20));
        }
        let seen: Vec<(&str, &str)> = ws.ws_frames.iter().map(|w| (w.dir.as_str(), w.opcode.as_str())).collect();
        assert_eq!(seen, [("up", "text"), ("down", "text"), ("down", "close")]);
        assert_eq!((ws.status, ws.path.as_deref(), ws.inspect.as_deref()), (Some(101), Some("/live"), Some("plain")));
        assert_eq!(ws.ws_frames[0].body.as_ref().map(|b| b.data.as_str()), Some("ping-me"));
        std::fs::remove_dir_all(dir).ok();
    }
}
