//! The connections against servers on loopback sockets, reached under names a test makes known
//! (the policy refuses the addresses themselves).
#![allow(clippy::unwrap_used)]

use std::net::{Ipv4Addr, TcpListener};
use std::sync::Mutex;
use std::thread;

use serde_json::{Value, json};
use sim_prototype::host::{FromDevice, parse};

use super::*;

/// A server that hands each connection to `serve`, in turn, with its number.
fn server(serve: impl Fn(usize, TcpStream) + Send + 'static) -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let at = listener.local_addr().unwrap();
    thread::spawn(move || listener.incoming().flatten().enumerate().for_each(|(n, c)| serve(n, c)));
    at
}

/// A server that reads each request and answers `answer(number, head)`, then closes. It reads the body too: closing with
/// bytes unread resets the connection, and on Windows the client then loses the answer.
fn answering(answer: impl Fn(usize, &str) -> String + Send + 'static) -> SocketAddr {
    server(move |n, mut c| {
        let head = head_of(&mut c);
        let length = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |v| v.parse().unwrap());
        let _ = c.read_exact(&mut vec![0; length]);
        let _ = c.write_all(answer(n, &head).as_bytes());
    })
}

fn head_of(c: &mut TcpStream) -> String {
    let (mut got, mut b) = (Vec::new(), [0; 1]);
    while !got.ends_with(b"\r\n\r\n") && c.read(&mut b).unwrap_or(0) == 1 {
        got.push(b[0]);
    }
    String::from_utf8(got).unwrap()
}

fn net(names: &[(&str, SocketAddr)]) -> Net {
    let mut net = Net::new(Mocks::default());
    net.known = names.iter().map(|(n, a)| ((*n).to_owned(), *a)).collect();
    net
}

fn get(net: &Net, fields: Value) -> Result<Answered, Problem> {
    let mut body = json!({"requestId": "r", "prototypeId": "p", "method": "GET", "timeoutMs": 5000});
    body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    let FromDevice::Call(asked) = parse("prototype_request", body.as_object().unwrap()) else { panic!("{body} refused") };
    call(net, &asked, &AtomicBool::new(false))
}

fn opened(fields: Value) -> Open {
    let mut body = json!({"connectionId": "c", "prototypeId": "p", "channel": "x", "kind": "websocket"});
    body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    let FromDevice::Open(open) = parse("prototype_channel_open", body.as_object().unwrap()) else { panic!("{body} refused") };
    open
}

/// Keeps what a channel told, and ends it (by saying nobody listens) after `until` messages.
struct Kept {
    told: Mutex<Vec<String>>,
    until: usize,
}

impl Kept {
    fn until(until: usize) -> Kept {
        Kept { told: Mutex::default(), until }
    }
}

impl Tells for Kept {
    fn opened(&self, protocol: Option<&str>) -> bool {
        self.told.lock().unwrap().push(format!("opened {}", protocol.unwrap_or("-")));
        true
    }

    fn message(&self, data: &str, event: Option<&str>, id: Option<&str>) -> bool {
        let mut told = self.told.lock().unwrap();
        told.push(format!("{data}|{}|{}", event.unwrap_or("-"), id.unwrap_or("-")));
        told.len() <= self.until
    }
}

#[test]
fn a_call_gets_status_headers_and_json() {
    let at = answering(|_, head| {
        let body = json!({"head": head}).to_string();
        format!("HTTP/1.1 201 Created\r\nX-A: 1\r\nContent-Length: {}\r\n\r\n{body}", body.len())
    });
    let net = net(&[("api.test", at)]);
    let got =
        get(&net, json!({"method": "POST", "url": "http://api.test/v1?q=1", "headers": {"X-Key": "k"}, "body": {"b": 1, "a": 2}})).unwrap();
    assert_eq!((got.status, got.headers["x-a"].as_str()), (201, "1"));
    let head = got.body["head"].as_str().unwrap();
    assert!(head.starts_with("POST /v1?q=1 HTTP/1.1\r\nHost: api.test\r\nX-Key: k\r\nContent-Type: application/json\r\n"), "{head}");
    assert!(head.contains("Content-Length: 13\r\n"), "{head}");
}

/// Another origin gets none of the spec's headers, and a POST answered with 302 becomes a GET.
#[test]
fn redirects_are_followed_without_the_specs_headers() {
    let there = answering(|_, head| format!("HTTP/1.1 200 OK\r\n\r\n{head}"));
    let here = answering(|n, _| match n {
        0 => "HTTP/1.1 307 T\r\nLocation: /again\r\n\r\n".into(),
        _ => "HTTP/1.1 302 F\r\nLocation: http://other.test/x\r\n\r\n".into(),
    });
    let net = net(&[("api.test", here), ("other.test", there)]);
    let got =
        get(&net, json!({"method": "POST", "url": "http://api.test/", "headers": {"Authorization": "secret"}, "body": {"a": 1}})).unwrap();
    let head = got.body.as_str().unwrap();
    assert!(head.starts_with("GET /x HTTP/1.1\r\n"), "{head}");
    assert!(!head.contains("secret") && !head.to_lowercase().contains("content-type"), "{head}");
}

#[test]
fn what_goes_wrong_has_its_code() {
    let ended = |answer: &'static str| answering(move |_, _| answer.to_owned());
    let silent = server(|_, c| thread::sleep(Duration::from_secs(if c.local_addr().is_ok() { 3 } else { 0 })));
    let gone = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap();
    let big = answering(|_, _| format!("HTTP/1.1 200 OK\r\n\r\n{}", "a".repeat(max_response_bytes() + 1)));
    let net = net(&[
        ("loop.test", ended("HTTP/1.1 301 M\r\nLocation: /\r\n\r\n")),
        ("nowhere.test", ended("HTTP/1.1 301 M\r\n\r\n")),
        ("local.test", ended("HTTP/1.1 301 M\r\nLocation: http://127.0.0.1/\r\n\r\n")),
        ("null.test", ended("HTTP/1.1 200 OK\r\n\r\nnull")),
        ("cut.test", ended("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc")),
        ("mute.test", ended("")),
        ("silent.test", silent),
        ("gone.test", gone),
        ("big.test", big),
    ]);
    for (url, code) in [
        ("http://loop.test/", "network"),
        ("http://nowhere.test/", "invalid_response"),
        ("http://local.test/", "blocked_destination"),
        ("http://null.test/", "invalid_response"),
        ("http://cut.test/", "network"),
        ("http://mute.test/", "network"),
        ("http://silent.test/", "timeout"),
        ("http://gone.test/", "connection_refused"),
        ("http://big.test/", "too_large"),
        ("http://localhost/", "blocked_destination"),
        ("http://127.0.0.1/", "blocked_destination"),
        ("http://192.168.1.9:3001/", "blocked_destination"),
        ("http://192.168.1.9:8765/", "blocked_destination"),
        ("ws://api.test/", "invalid_url"),
    ] {
        // Windows asks a closed port again for about two seconds before it calls it refused.
        let limit = if code == "connection_refused" { 10_000 } else { 400 };
        let problem = get(&net, json!({"url": url, "timeoutMs": limit})).unwrap_err();
        assert_eq!(problem.code, code, "{url}: {}", problem.message);
    }
    let problem = get(&net, json!({"url": "http://loop.test/", "headers": {"Cookie": "a"}})).unwrap_err();
    assert_eq!(problem.code, "invalid_request");
}

#[test]
fn an_error_answer_keeps_its_status_and_no_body() {
    let net = net(&[("api.test", answering(|_, _| "HTTP/1.1 503 Busy\r\nRetry-After: 9\r\n\r\nplease wait".into()))]);
    let got = get(&net, json!({"url": "http://api.test/"})).unwrap();
    assert_eq!((got.status, &got.body, got.headers["retry-after"].as_str()), (503, &Value::Null, "9"));
}

#[test]
fn an_event_stream_tells_its_events_and_ends_with_the_server() {
    let at = answering(|_, head| {
        assert!(head.contains("Last-Event-ID: 4\r\n") && head.contains("Accept: text/event-stream\r\n"), "{head}");
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\r\ndata: a\n\nid: 5\nevent: x\ndata: b\n\n".into()
    });
    let net = net(&[("feed.test", at), ("no.test", answering(|_, _| "HTTP/1.1 403 No\r\n\r\n".into()))]);
    let (kept, stop) = (Kept::until(9), AtomicBool::new(false));
    let open = opened(json!({"kind": "sse", "url": "http://feed.test/", "lastEventId": "4"}));
    assert_eq!(events(&net, &open, &kept, &stop).unwrap(), Closed::default());
    assert_eq!(*kept.told.lock().unwrap(), ["opened -", "a|-|4", "b|x|5"]);
    let refused = events(&net, &opened(json!({"kind": "sse", "url": "http://no.test/"})), &kept, &stop).unwrap_err();
    assert_eq!((refused.code, refused.status), ("handshake_failed", Some(403)));
}

/// A WebSocket server that greets, then echoes until it is told `end`, and hands back what closed it.
fn echoing() -> (SocketAddr, mpsc::Receiver<String>) {
    let (tell, told) = mpsc::channel();
    let at = server(move |_, c| {
        let mut ws = tungstenite::accept(c).unwrap();
        ws.send(Message::text("hello")).unwrap();
        loop {
            match ws.read() {
                Ok(Message::Text(t)) if t.as_str() == "end" => {
                    ws.close(Some(CloseFrame { code: CloseCode::from(4001), reason: "over".into() })).unwrap();
                }
                Ok(Message::Text(t)) => ws.send(Message::text(format!("echo {t}"))).unwrap(),
                Ok(Message::Close(frame)) => {
                    let _ = tell.send(frame.map(|f| format!("{} {}", u16::from(f.code), f.reason)).unwrap_or_default());
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
    (at, told)
}

#[test]
fn a_websocket_carries_messages_until_either_side_closes() {
    let (at, told) = echoing();
    let net = net(&[("chat.test", at)]);
    let open = opened(json!({"url": "ws://chat.test/room", "headers": {"Authorization": "x"}}));
    let stop = AtomicBool::new(false);
    // The server closes.
    let (send, commands) = mpsc::channel();
    let kept = Kept::until(9);
    send.send(Command::Send("a".into())).unwrap();
    send.send(Command::Send("end".into())).unwrap();
    let closed = websocket(&net, &open, &kept, &commands, &stop).unwrap();
    assert_eq!(closed, Closed { code: Some(4001), reason: Some("over".into()) });
    assert_eq!(*kept.told.lock().unwrap(), ["opened -", "hello|-|-", "echo a|-|-"]);
    let _ = told.recv_timeout(Duration::from_secs(5));
    // The device closes.
    let (send, commands) = mpsc::channel();
    send.send(Command::Close(Some(1000), Some("bye".into()))).unwrap();
    let closed = websocket(&net, &open, &Kept::until(9), &commands, &stop).unwrap();
    assert_eq!(closed.code, Some(1000));
    assert_eq!(told.recv_timeout(Duration::from_secs(5)).unwrap(), "1000 bye");
}

#[test]
fn a_websocket_that_cannot_open_says_why() {
    let gone = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap();
    let net = net(&[("no.test", answering(|_, _| "HTTP/1.1 401 No\r\nContent-Length: 0\r\n\r\n".into())), ("gone.test", gone)]);
    let (_send, commands) = mpsc::channel();
    for (url, code, status) in [
        ("ws://no.test/", "handshake_failed", Some(401)),
        ("ws://gone.test/", "connection_refused", None),
        ("ws://127.0.0.1/", "blocked_destination", None),
        ("http://no.test/", "invalid_url", None),
    ] {
        let problem = websocket(&net, &opened(json!({"url": url})), &Kept::until(1), &commands, &AtomicBool::new(false)).unwrap_err();
        assert_eq!((problem.code, problem.status), (code, status), "{url}");
    }
}

#[test]
fn a_message_over_the_limit_ends_the_channel() {
    let at = server(|_, c| {
        let mut ws = tungstenite::accept(c).unwrap();
        let _ = ws.send(Message::text("a".repeat(max_frame_bytes() + 1)));
        while ws.read().is_ok() {}
    });
    let (_send, commands) = mpsc::channel();
    let open = opened(json!({"url": "ws://big.test/"}));
    let problem = websocket(&net(&[("big.test", at)]), &open, &Kept::until(1), &commands, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(problem.code, "too_large");
}

/// What is stopped lets go of the server soon, and says nothing.
#[test]
fn a_stop_ends_what_waits() {
    let (at, told) = echoing();
    let net = net(&[("chat.test", at)]);
    let stop = AtomicBool::new(false);
    let (_send, commands) = mpsc::channel();
    let open = opened(json!({"url": "ws://chat.test/"}));
    thread::scope(|s| {
        let (net, open, stopped) = (&net, &open, &stop);
        let running = s.spawn(move || websocket(net, open, &Kept::until(9), &commands, stopped));
        thread::sleep(Duration::from_millis(100));
        stop.store(true, Ordering::Relaxed);
        running.join().unwrap().ok();
    });
    let _ = told.recv_timeout(Duration::from_secs(5));
    let refused = get_stopped(&net);
    assert_eq!(refused.code, "cancelled");
}

fn get_stopped(net: &Net) -> Problem {
    let body = json!({"requestId": "r", "prototypeId": "p", "method": "GET", "url": "http://chat.test/"});
    let FromDevice::Call(asked) = parse("prototype_request", body.as_object().unwrap()) else { panic!("refused") };
    call(net, &asked, &AtomicBool::new(true)).unwrap_err()
}
