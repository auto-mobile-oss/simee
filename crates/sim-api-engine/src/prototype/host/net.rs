//! The connections a host makes for a prototype: an HTTP call, a server-sent event stream and a
//! WebSocket, each to an address checked by the strict egress policy
//! (`sim_guest::local_network::egress`). A name is resolved once, every address it gives must be
//! allowed, and the connection goes to one of those: a name that answers differently later reaches
//! nothing. Each runs on a thread of its own and ends soon after its stop flag is set.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sim_guest::local_network::egress::{Strict, check_url};
use sim_netshape::replay::{Stream, public_tls};
use sim_prototype::host::http::{self, Body, Head};
use sim_prototype::host::{
    Answered, Call, EventStream, Open, Problem, Url, decode_body, describes_body, encode_body, header_problem, max_frame_bytes,
    max_response_bytes, open_timeout, redirected, too_large,
};
use sim_prototype::mock;
use tungstenite::client::ClientRequestBuilder;
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Error as WsError, HandshakeError, Message, WebSocket};

use super::mocks::Mocks;

/// How long a read waits before the stop flag, the deadline and what is to be sent are looked at.
pub(super) const TICK: Duration = Duration::from_millis(20);
/// The longest a write may block on a server that reads nothing.
const WRITE: Duration = Duration::from_secs(10);
/// How often a WebSocket is pinged; one still owed an answer by then is taken for gone.
const PING_EVERY: Duration = Duration::from_secs(25);
/// How long a server may take to answer a close.
const CLOSE_WAIT: Duration = Duration::from_secs(3);
/// Redirects followed.
const MAX_HOPS: usize = 5;
/// Ports of AutoMobile's daemon and CtrlProxy, refused on private addresses: a prototype must not
/// drive the tool that shows it.
const DAEMON_PORTS: std::ops::RangeInclusive<u16> = 3000..=3010;
const CTRL_PROXY_PORT: u16 = 8765;

/// Where connections may go.
pub(super) struct Net {
    policy: Strict,
    /// What answers under the mock backends' name, which never gets here to be connected to.
    mocks: Mocks,
    /// Names a test serves itself, on a loopback address the policy refuses.
    #[cfg(any(test, feature = "testing"))]
    pub known: std::collections::HashMap<String, SocketAddr>,
}

impl Net {
    pub fn new(mocks: Mocks) -> Net {
        let policy = Strict { daemon_ports: DAEMON_PORTS.chain([CTRL_PROXY_PORT]).collect() };
        Net {
            policy,
            mocks,
            #[cfg(any(test, feature = "testing"))]
            known: std::collections::HashMap::new(),
        }
    }

    /// The addresses to try for `url`, all of them allowed.
    fn addresses(&self, url: &Url, end: &End) -> Result<Vec<SocketAddr>, Problem> {
        #[cfg(any(test, feature = "testing"))]
        if let Some(at) = self.known.get(&url.host) {
            return Ok(vec![*at]);
        }
        check_url(&url.host, url.port, &self.policy).map_err(|_| Problem::blocked())?;
        let found = match url.host.parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, url.port)],
            Err(_) => resolve(&url.host, url.port, end)?,
        };
        if found.is_empty() {
            return Err(Problem::new("network", "The destination did not resolve to an address."));
        }
        if found.iter().any(|a| !self.policy.permits_address(&a.ip().to_string(), url.port)) {
            return Err(Problem::blocked());
        }
        Ok(found)
    }

    /// A connection to `url`, over TLS when it asks for it.
    fn dial(&self, url: &Url, end: &End) -> Result<Polled, Problem> {
        let mut last = None;
        for at in self.addresses(url, end)? {
            match TcpStream::connect_timeout(&at, end.left()?) {
                Ok(tcp) => {
                    let set = tcp.set_nodelay(true).and(tcp.set_read_timeout(Some(TICK))).and(tcp.set_write_timeout(Some(WRITE)));
                    set.map_err(|_| broke())?;
                    if !url.secure() {
                        return Ok(Polled(Box::new(tcp)));
                    }
                    let tls = public_tls(tcp, &url.host, end.at);
                    end.left()?;
                    return tls.map(Polled).map_err(|e| Problem::new("network", format!("The connection is not secure: {e}.")));
                }
                Err(e) => last = Some(e.kind()),
            }
        }
        end.left()?;
        Err(if last == Some(ErrorKind::ConnectionRefused) {
            Problem::new("connection_refused", "Connection refused.")
        } else {
            Problem::new("network", "The destination could not be reached.")
        })
    }
}

/// The system's resolver can't be interrupted, so it runs on a thread that is left behind when the
/// answer is no longer wanted.
fn resolve(host: &str, port: u16, end: &End) -> Result<Vec<SocketAddr>, Problem> {
    let (tell, told) = mpsc::channel();
    let name = host.to_owned();
    std::thread::spawn(move || {
        let _ = tell.send((name.as_str(), port).to_socket_addrs().map(Iterator::collect));
    });
    loop {
        match told.recv_timeout(end.left()?.min(TICK)) {
            Ok(found) => return Ok(found.unwrap_or_default()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(Vec::new()),
        }
    }
}

fn broke() -> Problem {
    Problem::new("network", "The connection failed.")
}

/// When to give up: at a deadline, or when what asked no longer wants an answer.
pub(super) struct End<'a> {
    at: Instant,
    /// What running out of time is reported as.
    late: String,
    stop: &'a AtomicBool,
}

impl End<'_> {
    pub(super) fn left(&self) -> Result<Duration, Problem> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(Problem::new("cancelled", "Request was cancelled."));
        }
        let left = self.at.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(Problem::new("timeout", self.late.clone())) } else { Ok(left) }
    }
}

/// A connection whose reads give up after a tick, always as `WouldBlock` (Windows says `TimedOut`).
struct Polled(Box<dyn Stream>);

impl Read for Polled {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf).map_err(|e| if e.kind() == ErrorKind::TimedOut { ErrorKind::WouldBlock.into() } else { e })
    }
}

impl Write for Polled {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Reads what has come: `None` when nothing has yet, 0 at the end of the connection.
fn read(conn: &mut Polled, buf: &mut [u8]) -> Result<Option<usize>, Problem> {
    match conn.read(buf) {
        Ok(n) => Ok(Some(n)),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(None),
        // A TLS peer that closed without saying so: the framing knows whether that was the end.
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(Some(0)),
        Err(_) => Err(broke()),
    }
}

/// A request, as redirects leave it.
struct Ask {
    method: String,
    /// The spec's own headers; another origin doesn't get them.
    headers: Vec<(String, String)>,
    /// Headers every hop gets.
    always: Vec<(String, String)>,
    /// The body, and whether it is JSON.
    body: Option<(Vec<u8>, bool)>,
}

/// An answer that is no redirect.
struct Reached {
    conn: Polled,
    head: Head,
    /// What came of the body with the head.
    rest: Vec<u8>,
    method: String,
}

/// Sends `ask` and follows its redirects, each hop checked as the first was. `misdirected` is the
/// code of a redirect that leads nowhere.
fn send(net: &Net, mut url: Url, mut ask: Ask, end: &End, misdirected: &'static str) -> Result<Reached, Problem> {
    for hop in 0.. {
        let mut headers = ask.headers.clone();
        headers.retain(|(name, _)| !ask.always.iter().any(|(a, _)| a.eq_ignore_ascii_case(name)));
        headers.extend(ask.always.iter().cloned());
        if ask.body.as_ref().is_some_and(|(_, json)| *json) && !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type")) {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        let mut conn = net.dial(&url, end)?;
        let bytes = http::request(&ask.method, &url, &headers, ask.body.as_ref().map(|(b, _)| b.as_slice()));
        conn.write_all(&bytes).and_then(|()| conn.flush()).map_err(|_| broke())?;
        let (mut got, mut buf) = (Vec::new(), vec![0; 16 << 10]);
        let (head, length) = loop {
            if let Some(read) = Head::read(&got)? {
                break read;
            }
            end.left()?;
            match read(&mut conn, &mut buf)? {
                Some(0) => return Err(Problem::new("network", "The connection closed before a response.")),
                Some(n) => got.extend_from_slice(&buf[..n]),
                None => {}
            }
        };
        if !matches!(head.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(Reached { conn, head, rest: got.split_off(length), method: ask.method });
        }
        if hop == MAX_HOPS {
            return Err(Problem::new("network", "Too many redirects."));
        }
        let location = head
            .header("location")
            .filter(|l| !l.is_empty())
            .ok_or_else(|| Problem::new(misdirected, "Redirect response has no Location header."))?;
        let next = url.join(location).map_err(|_| Problem::new(misdirected, "Redirect Location is not a valid URL."))?;
        if url.secure() && !next.secure() {
            return Err(Problem::new("blocked_destination", "The destination is not permitted: scheme downgrade."));
        }
        // What a spec wrote may be a credential for this server only.
        if !next.same_origin(&url) {
            ask.headers.clear();
        }
        let (method, keeps_body) = redirected(head.status, &ask.method);
        ask.method = method.to_owned();
        if !keeps_body {
            ask.body = None;
            ask.headers.retain(|(name, _)| !describes_body(name));
        }
        url = next;
    }
    Err(broke())
}

/// Makes `call`. A problem of code `cancelled` is nobody's to hear.
pub(super) fn call(net: &Net, call: &Call, stop: &AtomicBool) -> Result<Answered, Problem> {
    let end = End { at: Instant::now() + call.timeout, late: format!("Request timed out after {}ms.", call.timeout.as_millis()), stop };
    let url = Url::parse(&call.url, &["http", "https"])?;
    if let Some(problem) = header_problem(&call.headers, false) {
        return Err(problem);
    }
    if let Some(target) = mock::target(&call.url) {
        return net.mocks.call(target, call, &end);
    }
    let ask = Ask { method: call.method.clone(), headers: call.headers.clone(), always: Vec::new(), body: encode_body(call) };
    let Reached { mut conn, head, rest, method } = send(net, url, ask, &end, "invalid_response")?;
    let mut answered = Answered { status: head.status, headers: head.joined(), body: serde_json::Value::Null };
    // The status decides the outcome of the rest, and their bodies are never used.
    if !(200..300).contains(&head.status) {
        return Ok(answered);
    }
    let mut body = Body::new(&head, &method)?;
    let mut content = body.push(&rest)?;
    let mut buf = vec![0; 16 << 10];
    loop {
        if content.len() > max_response_bytes() {
            return Err(Problem::new("too_large", format!("Response body exceeds {} bytes.", max_response_bytes())));
        }
        if body.finished() {
            break;
        }
        end.left()?;
        match read(&mut conn, &mut buf)? {
            Some(0) => {
                body.end()?;
                break;
            }
            Some(n) => content.extend(body.push(&buf[..n])?),
            None => {}
        }
    }
    answered.body = decode_body(&content)?;
    Ok(answered)
}

/// What a channel tells as it runs. A false answer says nobody listens any more.
pub(super) trait Tells {
    fn opened(&self, protocol: Option<&str>) -> bool;
    fn message(&self, data: &str, event: Option<&str>, id: Option<&str>) -> bool;
}

/// How a channel ended when nothing broke.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Closed {
    pub code: Option<u16>,
    pub reason: Option<String>,
}

/// What the device asks of an open WebSocket.
#[derive(Debug)]
pub(super) enum Command {
    Send(String),
    Close(Option<u16>, Option<String>),
}

fn opening<'a>(stop: &'a AtomicBool, what: &str) -> End<'a> {
    End { at: Instant::now() + open_timeout(), late: format!("The {what} handshake timed out."), stop }
}

/// Reads the event stream `open` names until the server ends it.
pub(super) fn events(net: &Net, open: &Open, tells: &dyn Tells, stop: &AtomicBool) -> Result<Closed, Problem> {
    let end = opening(stop, "event stream");
    let url = Url::parse(&open.url, &["http", "https"])?;
    if let Some(problem) = header_problem(&open.headers, true) {
        return Err(problem);
    }
    let mut always = vec![("Accept".to_owned(), "text/event-stream".to_owned()), ("Cache-Control".to_owned(), "no-cache".to_owned())];
    if let Some(id) = &open.last_event_id {
        if id.contains(['\0', '\r', '\n']) {
            return Err(Problem::new("invalid_request", "A header value contains a CR, LF or NUL character."));
        }
        always.push(("Last-Event-ID".into(), id.clone()));
    }
    if let Some(target) = mock::target(&open.url) {
        return net.mocks.channel(target, open, tells, None, stop);
    }
    let ask = Ask { method: "GET".into(), headers: open.headers.clone(), always, body: None };
    let Reached { mut conn, head, rest, method } = send(net, url, ask, &end, "network")?;
    let stream = head.header("content-type").is_some_and(|t| t.to_ascii_lowercase().starts_with("text/event-stream"));
    if head.status != 200 || !stream {
        let message = if head.status == 200 {
            "The server did not answer with text/event-stream.".to_owned()
        } else {
            format!("The server answered the event stream with HTTP {}.", head.status)
        };
        return Err(Problem { code: "handshake_failed", message, status: Some(head.status) });
    }
    let mut body = Body::new(&head, &method)?;
    let mut parser = EventStream::resumed(open.last_event_id.as_deref());
    tells.opened(None);
    let (mut bytes, mut buf) = (rest, vec![0; 16 << 10]);
    loop {
        for event in parser.push(&body.push(&bytes)?)? {
            if !tells.message(&event.data, event.event.as_deref(), event.id.as_deref()) {
                return Ok(Closed::default());
            }
        }
        if body.finished() {
            return Ok(Closed::default());
        }
        bytes.clear();
        if stop.load(Ordering::Relaxed) {
            return Ok(Closed::default());
        }
        match read(&mut conn, &mut buf)? {
            Some(0) => {
                body.end()?;
                return Ok(Closed::default());
            }
            Some(n) => bytes.extend_from_slice(&buf[..n]),
            None => {}
        }
    }
}

/// Keeps the WebSocket `open` names until either side closes it.
pub(super) fn websocket(
    net: &Net,
    open: &Open,
    tells: &dyn Tells,
    commands: &mpsc::Receiver<Command>,
    stop: &AtomicBool,
) -> Result<Closed, Problem> {
    let url = Url::parse(&open.url, &["ws", "wss"])?;
    if let Some(problem) = header_problem(&open.headers, true) {
        return Err(problem);
    }
    if let Some(target) = mock::target(&open.url) {
        return net.mocks.channel(target, open, tells, Some(commands), stop);
    }
    let mut socket = {
        let end = opening(stop, "WebSocket");
        let (socket, protocol) = upgrade(net, &url, open, &end)?;
        tells.opened(protocol.as_deref());
        socket
    };
    let mut ping_at = Instant::now() + PING_EVERY;
    let mut owed_pong = false;
    // Since when, and as what, a close waits for the server's own.
    let mut closing: Option<(Instant, Closed)> = None;
    let mut last = Closed { code: Some(1005), reason: None };
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = socket.close(Some(CloseFrame { code: CloseCode::Away, reason: "Cancelled".into() }));
            let _ = socket.flush();
            return Ok(Closed::default());
        }
        while let Ok(command) = commands.try_recv() {
            match command {
                Command::Send(data) => settled(socket.send(Message::text(data)))?,
                Command::Close(code, reason) => {
                    let code = code.unwrap_or(1000);
                    let frame = CloseFrame { code: CloseCode::from(code), reason: reason.clone().unwrap_or_default().into() };
                    settled(socket.close(Some(frame)))?;
                    closing = Some((Instant::now(), Closed { code: Some(code), reason }));
                }
            }
        }
        if let Some((since, closed)) = &mut closing
            && since.elapsed() >= CLOSE_WAIT
        {
            return Ok(std::mem::take(closed));
        }
        if closing.is_none() && Instant::now() >= ping_at {
            if owed_pong {
                return Err(Problem::new("network", "The server stopped answering pings."));
            }
            settled(socket.send(Message::Ping(Vec::new().into())))?;
            owed_pong = true;
            ping_at = Instant::now() + PING_EVERY;
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                if closing.is_none() && !tells.message(text.as_str(), None, None) {
                    return Ok(Closed::default());
                }
            }
            Ok(Message::Pong(_)) => owed_pong = false,
            Ok(Message::Close(Some(frame))) => {
                last = Closed { code: Some(frame.code.into()), reason: Some(frame.reason.to_string()).filter(|r| !r.is_empty()) };
            }
            Ok(_) => {}
            Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => return Ok(last),
            Err(WsError::Capacity(_)) => return Err(too_large()),
            // Cut without a word: what a browser calls 1006.
            Err(WsError::Protocol(tungstenite::error::ProtocolError::ResetWithoutClosingHandshake)) => {
                return Ok(Closed { code: Some(1006), reason: None });
            }
            Err(WsError::Io(e)) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof) => {
                return Ok(Closed { code: Some(1006), reason: None });
            }
            Err(_) => return Err(broke()),
        }
    }
}

/// A frame the connection has no room for yet waits in the socket and goes with a later read.
fn settled(sent: Result<(), WsError>) -> Result<(), Problem> {
    match sent {
        Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        // The read that follows says how the connection ended.
        Err(WsError::ConnectionClosed | WsError::AlreadyClosed | WsError::Protocol(_)) => Ok(()),
        other => other.map_err(|_| broke()),
    }
}

fn upgrade(net: &Net, url: &Url, open: &Open, end: &End) -> Result<(WebSocket<Polled>, Option<String>), Problem> {
    let conn = net.dial(url, end)?;
    let uri = format!("{}://{}{}", url.scheme, url.authority(), url.target);
    let uri = uri.parse().map_err(|_| Problem::new("invalid_url", "The URL can't be sent."))?;
    let mut request = ClientRequestBuilder::new(uri);
    for (name, value) in &open.headers {
        request = request.with_header(name, value);
    }
    for protocol in &open.protocols {
        request = request.with_sub_protocol(protocol);
    }
    let config =
        tungstenite::protocol::WebSocketConfig::default().max_message_size(Some(max_frame_bytes())).max_frame_size(Some(max_frame_bytes()));
    let mut attempt = tungstenite::client::client_with_config(request, conn, Some(config));
    loop {
        attempt = match attempt {
            Ok((socket, response)) => {
                let protocol = response.headers().get("sec-websocket-protocol").and_then(|p| p.to_str().ok()).map(str::to_owned);
                return Ok((socket, protocol));
            }
            Err(HandshakeError::Interrupted(half)) => {
                end.left()?;
                half.handshake()
            }
            Err(HandshakeError::Failure(WsError::Http(response))) => {
                let status = response.status().as_u16();
                let message = format!("The server answered the WebSocket upgrade with HTTP {status}.");
                return Err(Problem { code: "handshake_failed", message, status: Some(status) });
            }
            Err(HandshakeError::Failure(_)) => return Err(broke()),
        };
    }
}

#[cfg(test)]
mod tests;
