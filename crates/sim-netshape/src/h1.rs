//! Watches an HTTP/1.1 connection the proxy relays: each request head and body the device sends,
//! each response the origin sends back, matched in order (keep-alive and pipelining alike). It
//! only reads; a head it can't parse (or past 64 KiB) stops the watching, never the relay. An
//! upgrade (`101 Switching Protocols`) ends it too: what follows isn't HTTP. The upgrade's
//! exchange is logged at once; a WebSocket's frames go to `crate::ws` and reach its flow through
//! [`Watcher::ws`] while the socket is open.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use crate::capture::{Budget, Exchange, Watcher, header};

/// The longest head read; past it the watcher gives up.
const MAX_HEAD: usize = 64 * 1024;
/// The most requests waiting for their responses (pipelined) before the watcher gives up.
pub const MAX_OPEN: usize = 64;
/// Why watching stopped at a `101`.
const UPGRADED: &str = "the connection was upgraded";

#[derive(Debug)]
pub(crate) enum Framing {
    /// No body follows.
    None,
    /// This many bytes more.
    Length(u64),
    Chunked(Chunk),
    /// Everything until the connection closes (a response with neither length nor chunking).
    UntilClose,
}

#[derive(Debug)]
pub(crate) enum Chunk {
    /// Reading a chunk-size line.
    Size(Vec<u8>),
    /// This many data bytes left in the chunk.
    Data(u64),
    /// The CRLF after a chunk's data: how many of its bytes are left.
    DataEnd(u8),
    /// Trailer lines after the last chunk, until a blank one.
    Trailers(Vec<u8>),
}

#[derive(Debug)]
enum State {
    Head(Vec<u8>),
    Body(Framing),
}

/// One direction's parser.
#[derive(Debug)]
struct Side {
    state: State,
}

impl Default for Side {
    fn default() -> Self {
        Side { state: State::Head(Vec::new()) }
    }
}

/// Feeds `data` into a body's framing: returns the payload bytes it held and how many input bytes
/// it used, and whether the body ended.
pub(crate) fn body_step<'a>(framing: &mut Framing, data: &'a [u8], payload: &mut Vec<&'a [u8]>) -> Result<(usize, bool), &'static str> {
    match framing {
        Framing::None => Ok((0, true)),
        Framing::UntilClose => {
            payload.push(data);
            Ok((data.len(), false))
        }
        Framing::Length(left) => {
            let n = (*left).min(data.len() as u64) as usize;
            payload.push(&data[..n]);
            *left -= n as u64;
            Ok((n, *left == 0))
        }
        Framing::Chunked(chunk) => {
            let mut used = 0;
            while used < data.len() {
                let rest = &data[used..];
                match chunk {
                    Chunk::Size(line) => {
                        let Some(nl) = rest.iter().position(|&b| b == b'\n') else {
                            line.extend_from_slice(rest);
                            if line.len() > 1024 {
                                return Err("chunk size line too long");
                            }
                            return Ok((data.len(), false));
                        };
                        line.extend_from_slice(&rest[..nl]);
                        used += nl + 1;
                        let text = String::from_utf8_lossy(line);
                        let hex = text.trim().split(';').next().unwrap_or_default().trim();
                        let size = u64::from_str_radix(hex, 16).map_err(|_| "bad chunk size")?;
                        *chunk = if size == 0 { Chunk::Trailers(Vec::new()) } else { Chunk::Data(size) };
                    }
                    Chunk::Data(left) => {
                        let n = (*left).min(rest.len() as u64) as usize;
                        payload.push(&rest[..n]);
                        used += n;
                        *left -= n as u64;
                        if *left == 0 {
                            *chunk = Chunk::DataEnd(2);
                        }
                    }
                    Chunk::DataEnd(left) => {
                        let n = usize::from(*left).min(rest.len());
                        used += n;
                        *left -= n as u8;
                        if *left == 0 {
                            *chunk = Chunk::Size(Vec::new());
                        }
                    }
                    Chunk::Trailers(seen) => {
                        // Ends at a blank line: CRLF straight away, or CRLFCRLF after trailers.
                        for (i, &b) in rest.iter().enumerate() {
                            seen.push(b);
                            if seen.ends_with(b"\r\n\r\n") || seen == b"\r\n" || seen.ends_with(b"\n\n") || seen == b"\n" {
                                return Ok((used + i + 1, true));
                            }
                            if seen.len() > MAX_HEAD {
                                return Err("trailers too long");
                            }
                        }
                        return Ok((data.len(), false));
                    }
                }
            }
            Ok((used, false))
        }
    }
}

/// A parsed head: its first line's words and its header fields.
pub(crate) struct Head {
    pub first: Vec<String>,
    pub headers: Vec<(String, String)>,
    pub len: usize,
}

/// Takes a head off the front of `buf` (through its blank line), if it is all there.
pub(crate) fn take_head(buf: &mut Vec<u8>) -> Result<Option<Head>, &'static str> {
    // Blank lines before a request are allowed (RFC 9112 2.2).
    while buf.starts_with(b"\r\n") {
        buf.drain(..2);
    }
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buf.len() > MAX_HEAD { Err("head too large") } else { Ok(None) };
    };
    let rest = buf.split_off(end + 4);
    let head = std::mem::replace(buf, rest);
    let text = String::from_utf8_lossy(&head[..end]);
    let mut lines = text.split("\r\n");
    let first: Vec<String> = lines.next().unwrap_or_default().splitn(3, ' ').map(str::to_owned).collect();
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned())).collect();
    Ok(Some(Head { first, headers, len: end + 4 }))
}

pub(crate) fn framing(headers: &[(String, String)], until_close: bool) -> Result<Framing, &'static str> {
    if header(headers, "transfer-encoding").is_some_and(|te| te.to_ascii_lowercase().contains("chunked")) {
        return Ok(Framing::Chunked(Chunk::Size(Vec::new())));
    }
    match header(headers, "content-length") {
        Some(n) => match n.trim().parse::<u64>().map_err(|_| "bad content-length")? {
            0 => Ok(Framing::None),
            n => Ok(Framing::Length(n)),
        },
        None if until_close => Ok(Framing::UntilClose),
        None => Ok(Framing::None),
    }
}

/// The HTTP/1.1 watcher for one connection.
pub struct H1 {
    scheme: &'static str,
    limit: usize,
    budget: Option<Arc<Budget>>,
    req: Side,
    resp: Side,
    /// Requests sent whose responses haven't ended, oldest first.
    open: VecDeque<Exchange>,
    /// Whether the newest exchange's request body is still arriving.
    sending: bool,
    /// Why watching stopped (a parse failure or an upgrade); the relay goes on.
    stopped: Option<&'static str>,
    /// Requests seen on the connection.
    seen: u32,
    /// Mock rules' marks by request number, for requests not seen yet.
    marks: std::collections::HashMap<u32, crate::capture::Marks>,
    /// Response bytes fed so far, and how many of them were fed when the last response owed
    /// ended (no request left open): bytes past that answer nothing.
    fed: u64,
    owed_until: u64,
    /// A WebSocket upgrade's decoders and what they ended since the flow was last told.
    ws: Option<Box<Upgraded>>,
    /// Whether a WebSocket's frames are decoded (the plain relay's own counting watcher: no).
    frames: bool,
}

/// An upgraded WebSocket connection being decoded.
struct Upgraded {
    session: crate::ws::Session,
    started: Instant,
    keep: usize,
    bytes_up: u64,
    bytes_down: u64,
    /// Frames ended and not yet handed on: they hold the budget until they are.
    pending: Vec<crate::ws::WsFrame>,
    budget: Option<Arc<Budget>>,
}

impl Upgraded {
    fn feed(&mut self, up: bool, data: &[u8], now: Instant) {
        let n = data.len() as u64;
        *(if up { &mut self.bytes_up } else { &mut self.bytes_down }) += n;
        let at = now.saturating_duration_since(self.started).as_millis() as u64;
        let frames = self.session.feed(up, data, at);
        self.pending.extend(frames);
    }
}

impl Drop for Upgraded {
    fn drop(&mut self) {
        let held: usize = self.pending.iter().map(crate::ws::WsFrame::held).sum();
        if let Some(b) = &self.budget {
            b.give(held);
        }
    }
}

impl H1 {
    /// A watcher for `scheme` (`https` for a decrypted tunnel, `http` for a plain request) that
    /// keeps at most `limit` bytes of each body.
    pub fn new(scheme: &'static str, limit: usize) -> Self {
        H1 {
            scheme,
            limit,
            budget: None,
            req: Side::default(),
            resp: Side::default(),
            open: VecDeque::new(),
            sending: false,
            stopped: None,
            seen: 0,
            marks: std::collections::HashMap::new(),
            fed: 0,
            owed_until: 0,
            ws: None,
            frames: true,
        }
    }

    /// The same, its bodies' bytes taken from the proxy's `budget`.
    pub fn with_budget(mut self, budget: Arc<Budget>) -> Self {
        self.budget = Some(budget);
        self
    }

    /// A watcher that counts and doesn't decode WebSocket frames.
    pub(crate) fn without_frames(mut self) -> Self {
        self.frames = false;
        self
    }

    /// Requests seen whose responses haven't ended: the plain relay (`crate::plain`) changes
    /// upstream only when none is.
    pub(crate) fn waiting(&self) -> usize {
        self.open.len()
    }

    /// How many response bytes fed so far lie inside responses to requests seen: everything
    /// while one is still open, else up to where the last one ended.
    pub(crate) fn owed(&self) -> u64 {
        if self.open.is_empty() { self.owed_until } else { self.fed }
    }

    /// Response bytes fed so far.
    pub(crate) fn fed(&self) -> u64 {
        self.fed
    }

    /// An exchange ended with `remaining` bytes of the input still to read.
    fn ended(&mut self, remaining: usize, done: &mut Vec<Exchange>) {
        done.extend(self.open.pop_front());
        if self.open.is_empty() {
            self.owed_until = self.fed - remaining as u64;
        }
    }

    /// Whether the response side holds no bytes of a head it hasn't finished: after the last
    /// response, anything held is bytes no request asked for.
    pub(crate) fn idle(&self) -> bool {
        matches!(&self.resp.state, State::Head(buf) if buf.is_empty())
    }

    /// Whether watching stopped (a parse failure or an upgrade): what follows can't be counted.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.is_some()
    }

    /// Whether watching stopped at a `101 Switching Protocols`: what follows is another protocol,
    /// not a parse failure.
    pub(crate) fn upgraded(&self) -> bool {
        self.stopped == Some(UPGRADED)
    }

    fn stop(&mut self, why: &'static str) {
        self.stopped = Some(why);
        for x in &mut self.open {
            x.error.get_or_insert_with(|| format!("not captured past this point ({why})"));
        }
    }

    fn request(&mut self, mut data: &[u8], now: Instant) -> Result<(), &'static str> {
        while !data.is_empty() {
            match &mut self.req.state {
                State::Head(buf) => {
                    buf.extend_from_slice(data);
                    data = &[];
                    let Some(head) = take_head(buf)? else { break };
                    let rest = std::mem::take(buf);
                    let [method, target, ..] = head.first.as_slice() else { return Err("bad request line") };
                    if self.open.len() >= MAX_OPEN {
                        return Err("too many requests waiting for responses");
                    }
                    let mut x = Exchange::budgeted("http/1.1", self.scheme, self.limit, self.budget.as_ref(), now);
                    self.seen += 1;
                    if let Some(m) = self.marks.remove(&self.seen) {
                        m.apply(&mut x);
                    }
                    x.method.clone_from(method);
                    x.bytes_up = head.len as u64;
                    // Absolute form (a plain request to the proxy) or origin form.
                    let (host, path) = match crate::proxy::split_uri(target) {
                        Some((h, _, p)) => (h, p),
                        None => (String::new(), target.clone()),
                    };
                    let named = header(&head.headers, "host").map(|h| crate::proxy::split_host(h, 0).0);
                    x.authority = named.unwrap_or(host);
                    x.path = path;
                    let f = framing(&head.headers, false)?;
                    x.set_request_headers(head.headers);
                    self.open.push_back(x);
                    self.sending = !matches!(f, Framing::None);
                    self.req.state = if self.sending { State::Body(f) } else { State::Head(Vec::new()) };
                    // What came after the head goes round again.
                    if !rest.is_empty() {
                        let owned = rest;
                        return self.request(&owned, now);
                    }
                }
                State::Body(f) => {
                    let mut payload = Vec::new();
                    let (used, done) = body_step(f, data, &mut payload)?;
                    if let Some(x) = self.open.back_mut().filter(|_| self.sending) {
                        x.bytes_up += used as u64;
                        for p in payload {
                            x.request_body.push(p);
                        }
                    }
                    data = &data[used..];
                    if done {
                        self.sending = false;
                        self.req.state = State::Head(Vec::new());
                    }
                }
            }
        }
        Ok(())
    }

    fn response(&mut self, mut data: &[u8], now: Instant, done: &mut Vec<Exchange>) -> Result<(), &'static str> {
        while !data.is_empty() {
            match &mut self.resp.state {
                State::Head(buf) => {
                    buf.extend_from_slice(data);
                    data = &[];
                    let Some(head) = take_head(buf)? else { break };
                    let rest = std::mem::take(buf);
                    let status = head.first.get(1).and_then(|s| s.parse::<u16>().ok()).ok_or("bad status line")?;
                    let Some(x) = self.open.front_mut() else { return Err("a response with no request") };
                    x.bytes_down += head.len as u64;
                    if (100..200).contains(&status) && status != 101 {
                        // Informational (100 Continue, 103 Early Hints): the real head follows.
                        if !rest.is_empty() {
                            return self.response(&rest, now, done);
                        }
                        continue;
                    }
                    x.status = Some(status);
                    x.responded = Some(now);
                    let no_body = x.method.eq_ignore_ascii_case("HEAD") || status == 204 || status == 304 || status == 101;
                    let f = if no_body { Framing::None } else { framing(&head.headers, true)? };
                    let websocket = status == 101 && self.frames && crate::ws::is_websocket(&head.headers);
                    let deflate = crate::ws::negotiated(&head.headers);
                    x.set_response_headers(head.headers);
                    if status == 101 {
                        let mut ended = Vec::new();
                        self.ended(rest.len(), &mut ended);
                        if let Some(mut exchange) = ended.pop() {
                            if websocket {
                                exchange.ws_open = true;
                                let mut up = Upgraded {
                                    session: crate::ws::Session::new(self.limit, self.budget.clone(), deflate),
                                    started: exchange.started,
                                    keep: self.limit,
                                    bytes_up: exchange.bytes_up,
                                    bytes_down: exchange.bytes_down + rest.len() as u64,
                                    pending: Vec::new(),
                                    budget: self.budget.clone(),
                                };
                                let at = now.saturating_duration_since(up.started).as_millis() as u64;
                                up.pending = up.session.feed(false, &rest, at);
                                self.ws = Some(Box::new(up));
                            }
                            done.push(exchange);
                        }
                        self.stop(UPGRADED);
                        return Ok(());
                    }
                    if matches!(f, Framing::None) {
                        self.ended(rest.len(), done);
                    } else {
                        self.resp.state = State::Body(f);
                    }
                    if !rest.is_empty() {
                        return self.response(&rest, now, done);
                    }
                }
                State::Body(f) => {
                    let mut payload = Vec::new();
                    let (used, ended) = body_step(f, data, &mut payload)?;
                    if let Some(x) = self.open.front_mut() {
                        x.bytes_down += used as u64;
                        for p in payload {
                            x.response_body.push(p);
                        }
                    }
                    data = &data[used..];
                    if ended {
                        if self.open.len() == 1 && self.sending {
                            // Answered before its body was all sent (a 413): it ends here.
                            self.sending = false;
                            self.req.state = State::Head(Vec::new());
                        }
                        self.ended(data.len(), done);
                        self.resp.state = State::Head(Vec::new());
                    }
                }
            }
        }
        Ok(())
    }
}

impl Watcher for H1 {
    fn client(&mut self, data: &[u8], now: Instant) -> Vec<Exchange> {
        if let Some(w) = &mut self.ws {
            w.feed(true, data, now);
        } else if self.stopped.is_none()
            && let Err(why) = self.request(data, now)
        {
            self.stop(why);
        }
        Vec::new()
    }

    fn server(&mut self, data: &[u8], now: Instant) -> Vec<Exchange> {
        let mut done = Vec::new();
        self.fed += data.len() as u64;
        if let Some(w) = &mut self.ws {
            w.feed(false, data, now);
        } else if self.stopped.is_none()
            && let Err(why) = self.response(data, now, &mut done)
        {
            self.stop(why);
        }
        done
    }

    fn mark(&mut self, key: u32, mark: crate::capture::Mark) {
        if key > self.seen {
            if self.marks.len() < MAX_OPEN {
                self.marks.entry(key).or_default().add(mark);
            }
            return;
        }
        // `open` holds the newest requests, numbers `seen - len + 1 ..= seen`, in order.
        let first = self.seen + 1 - self.open.len() as u32;
        if let Some(x) = key.checked_sub(first).and_then(|i| self.open.get_mut(i as usize)) {
            mark.apply(x);
        }
    }

    fn close(&mut self, _now: Instant) -> Vec<Exchange> {
        let until_close = matches!(self.resp.state, State::Body(Framing::UntilClose));
        let mut out: Vec<Exchange> = self.open.drain(..).collect();
        for (i, x) in out.iter_mut().enumerate() {
            if i == 0 && until_close && x.error.is_none() {
                continue;
            }
            if x.status.is_some() && x.error.is_none() {
                x.error = Some("the connection closed mid-response".into());
            } else if x.status.is_none() && x.error.is_none() {
                x.error = Some("the connection closed before the response".into());
            }
        }
        out
    }

    fn ws(&mut self, now: Instant, closed: bool) -> Option<crate::ws::Delta> {
        let w = self.ws.as_mut()?;
        if w.pending.is_empty() && !closed {
            return None;
        }
        let frames = std::mem::take(&mut w.pending);
        let held = frames.iter().map(crate::ws::WsFrame::held).sum();
        let d = crate::ws::Delta {
            frames,
            held,
            keep: w.keep,
            bytes_up: w.bytes_up,
            bytes_down: w.bytes_down,
            millis: now.saturating_duration_since(w.started).as_millis() as u64,
            closed,
        };
        if closed {
            self.ws = None;
        }
        Some(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(w: &mut H1, client: &[&[u8]], server: &[&[u8]]) -> Vec<Exchange> {
        let now = Instant::now();
        let mut out = Vec::new();
        for c in client {
            out.extend(w.client(c, now));
        }
        for s in server {
            out.extend(w.server(s, now));
        }
        out
    }

    #[test]
    fn keep_alive_requests_are_one_exchange_each() {
        let mut w = H1::new("https", 1024);
        let done = feed(
            &mut w,
            &[b"GET /a?x=1 HTTP/1.1\r\nHost: api.test\r\n\r\nPOST /b HTTP/1.1\r\nHost: api.test:8443\r\nContent-Type: application/json\r\nContent-Length: 7\r\n\r\n{\"a\":1}"],
            &[
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhel",
                b"loHTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n",
                b"2;ext=1\r\nde\r\n0\r\n\r\n",
            ],
        );
        assert_eq!(done.len(), 2);
        assert_eq!(
            (done[0].method.as_str(), done[0].path.as_str(), done[0].authority.as_str(), done[0].status),
            ("GET", "/a?x=1", "api.test", Some(200))
        );
        assert_eq!(done[0].response_body.clone().finish(&done[0].response_headers).expect("body").data, "hello");
        assert_eq!((done[1].method.as_str(), done[1].authority.as_str(), done[1].status), ("POST", "api.test", Some(201)));
        assert_eq!(done[1].request_body.clone().finish(&done[1].request_headers).expect("req").data, "{\"a\":1}");
        assert_eq!(done[1].response_body.clone().finish(&[]).expect("resp").data, "abcde");
        assert!(w.close(Instant::now()).is_empty());
    }

    #[test]
    fn heads_split_byte_by_byte_and_continue_and_head_requests() {
        let mut w = H1::new("http", 1024);
        let req = b"HEAD http://plain.test/x HTTP/1.1\r\n\r\nGET http://plain.test/y HTTP/1.1\r\nExpect: 100-continue\r\n\r\n";
        for b in req.iter() {
            assert!(w.client(std::slice::from_ref(b), Instant::now()).is_empty());
        }
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 304 Not Modified\r\n\r\n";
        let mut done = Vec::new();
        for b in resp.iter() {
            done.extend(w.server(std::slice::from_ref(b), Instant::now()));
        }
        assert_eq!(done.len(), 2);
        // HEAD has no body, whatever its Content-Length says.
        assert_eq!((done[0].status, done[0].path.as_str(), done[0].authority.as_str()), (Some(200), "/x", "plain.test"));
        assert_eq!(done[1].status, Some(304));
    }

    #[test]
    fn a_body_until_close_ends_with_the_connection_and_open_requests_fail() {
        let mut w = H1::new("https", 3);
        feed(&mut w, &[b"GET / HTTP/1.1\r\n\r\nGET /next HTTP/1.1\r\n\r\n"], &[b"HTTP/1.1 200 OK\r\n\r\nstreamed"]);
        let done = w.close(Instant::now());
        assert_eq!(done.len(), 2);
        assert!(done[0].error.is_none());
        let body = done[0].response_body.clone().finish(&[]).expect("body");
        assert_eq!((body.data.as_str(), body.size, body.truncated), ("str", 8, true));
        assert_eq!(done[1].error.as_deref(), Some("the connection closed before the response"));
    }

    #[test]
    fn upgrades_and_garbage_stop_watching_without_panicking() {
        let mut w = H1::new("https", 64);
        let done = feed(
            &mut w,
            &[b"GET /ws HTTP/1.1\r\nUpgrade: websocket\r\n\r\n"],
            &[b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n\x81\x05hello"],
        );
        // A WebSocket's exchange is logged at the upgrade; its frames follow through `ws`.
        assert_eq!((done.len(), done[0].status, done[0].ws_open), (1, Some(101), true));
        assert!(w.stopped.is_some() && w.upgraded());
        let news = w.ws(Instant::now(), false).expect("the first frame");
        assert_eq!((news.frames.len(), news.closed), (1, false));
        assert!(w.ws(Instant::now(), false).is_none(), "nothing new");
        assert!(w.ws(Instant::now(), true).is_some_and(|d| d.closed && d.frames.is_empty()));
        assert!(w.ws(Instant::now(), true).is_none(), "closed once");
        // Another upgrade (`h2c`) is not a WebSocket: logged at once, with no frames to come.
        let mut other = H1::new("https", 64);
        let done =
            feed(&mut other, &[b"GET / HTTP/1.1\r\nUpgrade: h2c\r\n\r\n"], &[b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: h2c\r\n\r\n"]);
        assert_eq!((done.len(), done[0].status, done[0].ws_open), (1, Some(101), false));
        assert!(other.close(Instant::now()).is_empty() && other.ws(Instant::now(), true).is_none());
        let mut bad = H1::new("https", 64);
        feed(&mut bad, &[b"GET / HTTP/1.1\r\nContent-Length: nope\r\n\r\n"], &[]);
        assert_eq!(bad.stopped, Some("bad content-length"));
        let mut huge = H1::new("https", 64);
        huge.client(&vec![b'a'; MAX_HEAD + 10], Instant::now());
        assert_eq!(huge.stopped, Some("head too large"));
        let mut orphan = H1::new("https", 64);
        assert!(orphan.server(b"HTTP/1.1 200 OK\r\n\r\n", Instant::now()).is_empty());
        assert_eq!(orphan.stopped, Some("a response with no request"));
    }

    fn mask(payload: &[u8]) -> Vec<u8> {
        payload.iter().enumerate().map(|(i, b)| b ^ [1u8, 2, 3, 4][i % 4]).collect()
    }

    /// The frames of an upgraded connection come out of `ws` in order, both ways, whatever the
    /// reads split, while the exchange was logged at the upgrade; the totals count the bytes after it.
    #[test]
    fn websocket_frames_come_while_the_socket_is_open() {
        let mut w = H1::new("https", 64);
        let head = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n";
        let mut hello = vec![0x81, 0x85, 1, 2, 3, 4];
        hello.extend(mask(b"hello"));
        let now = Instant::now();
        assert!(w.client(b"GET /chat HTTP/1.1\r\nHost: chat.test\r\nUpgrade: websocket\r\n\r\n", now).is_empty());
        // The first frame arrives with the head; the next in pieces.
        let mut first = head.to_vec();
        first.extend([0x81, 0x03, b'a', b'b', b'c']);
        let done = w.server(&first, now);
        assert_eq!(done.len(), 1, "the upgrade is logged at once");
        let x = &done[0];
        assert_eq!((x.path.as_str(), x.authority.as_str(), x.status, x.ws_open), ("/chat", "chat.test", Some(101), true));
        let one = w.ws(now, false).expect("the first frame, before any close");
        assert_eq!(one.frames.iter().map(|f| (f.dir.as_str(), f.size)).collect::<Vec<_>>(), [("down", 3)]);
        for b in &hello {
            assert!(w.client(std::slice::from_ref(b), now).is_empty());
        }
        w.server(&[0x88, 0x02, 0x03, 0xe8], now);
        let rest = w.ws(now, true).expect("the rest, and the close");
        assert!(w.close(now).is_empty(), "the exchange was logged already");
        let ops: Vec<(&str, &str, u64)> = rest.frames.iter().map(|f| (f.dir.as_str(), f.opcode.as_str(), f.size)).collect();
        assert_eq!(ops, [("up", "text", 5), ("down", "close", 0)]);
        assert_eq!(rest.frames[0].body.as_ref().map(|b| b.data.as_str()), Some("hello"));
        assert_eq!(rest.frames[1].close_code, Some(1000));
        assert!(rest.closed);
        let request = b"GET /chat HTTP/1.1\r\nHost: chat.test\r\nUpgrade: websocket\r\n\r\n";
        assert_eq!((rest.bytes_up, rest.bytes_down), ((request.len() + hello.len()) as u64, (head.len() + 5 + 4) as u64));
    }

    /// Decoding only observes: the watcher can't change a byte, and a frame stream that isn't one
    /// ends in one `invalid` entry while the exchange is still logged.
    #[test]
    fn garbage_after_an_upgrade_is_one_invalid_entry() {
        let mut w = H1::new("https", 64);
        let now = Instant::now();
        w.client(b"GET / HTTP/1.1\r\nUpgrade: websocket\r\n\r\n", now);
        let done = w.server(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n", now);
        assert_eq!(done[0].status, Some(101));
        w.server(&[0xff; 64], now);
        w.server(&[0x81, 0x01, b'x'], now);
        let d = w.ws(now, true).expect("frames");
        assert_eq!(d.frames.len(), 1);
        assert_eq!(d.frames[0].opcode, "invalid");
    }
}
