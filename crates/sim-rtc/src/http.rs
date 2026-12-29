//! A minimal blocking HTTP/1.1 client over `std::net`: one request per connection
//! (`Connection: close`), `Content-Length` or chunked bodies, and one deadline for the whole
//! exchange (connect, write, headers and body), so a stalled server can't hang a publisher.
//! `https` goes over `tls.rs`, in a build with the `tls` feature.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::url::{Scheme, Url};
use crate::{Error, Result};

/// Headers past this are a broken or hostile server.
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// An SDP answer is a few KB; error pages are cut short anyway.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Everything read for one response: heads (interim ones too), chunk framing, extensions and
/// trailers included, so no mix of them buffers more than this before the deadline.
const MAX_RESPONSE_BYTES: usize = MAX_BODY_BYTES + 2 * MAX_HEADER_BYTES;

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    /// Header names lowercased, values trimmed, in the order received.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// The first header with this name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The body as text, lossily (SDP and error pages are UTF-8 or ASCII).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Send one request and read the whole response before `timeout` runs out.
pub fn request(method: &str, url: &Url, headers: &[(&str, &str)], body: &[u8], timeout: Duration) -> Result<Response> {
    request_with(method, url, headers, body, timeout, None)
}

/// [`request`], with the one certificate authority to trust for `https` when `ca` (DER) names it.
pub(crate) fn request_with(
    method: &str,
    url: &Url,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
    ca: Option<&[u8]>,
) -> Result<Response> {
    for (name, value) in headers {
        if !valid_token(name) || value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(Error::InvalidInput(format!("header {name:?} has a forbidden character")));
        }
    }
    let deadline = Instant::now() + timeout;
    let mut stream = open(url, deadline, ca)?;

    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: simee-rtc/{}\r\nConnection: close\r\n",
        url.path(),
        url.authority(),
        env!("CARGO_PKG_VERSION"),
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).map_err(|e| io_or_timeout(e, method, url))?;
    stream.write_all(body).map_err(|e| io_or_timeout(e, method, url))?;
    stream.flush().map_err(|e| io_or_timeout(e, method, url))?;

    let mut reader = Reader { stream, buf: Vec::new(), pos: 0, eof: false, total: 0 };
    loop {
        let head = reader.read_head().map_err(|e| e.with_context(method, url))?;
        let mut response = parse_head(&head)?;
        // Interim responses (100 Continue, 103 Early Hints) precede the real one.
        if (100..200).contains(&response.status) && response.status != 101 {
            continue;
        }
        if method != "HEAD" && !matches!(response.status, 204 | 304) {
            response.body = reader.read_body(&response).map_err(|e| e.with_context(method, url))?;
        }
        return Ok(response);
    }
}

/// What a request is written to and its response read from.
trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// A connection to `url`'s host, over TLS for `https`.
fn open(url: &Url, deadline: Instant, ca: Option<&[u8]>) -> Result<Box<dyn Stream>> {
    #[cfg(not(feature = "tls"))]
    let _ = ca;
    match url.scheme() {
        Scheme::Http => Ok(Box::new(Socket { tcp: connect(url, deadline)?, deadline })),
        #[cfg(feature = "tls")]
        Scheme::Https => Ok(Box::new(crate::tls::connect(url, Socket { tcp: connect(url, deadline)?, deadline }, ca)?)),
        #[cfg(not(feature = "tls"))]
        Scheme::Https => Err(no_tls(url)),
    }
}

/// The refusal of `https` in a build without the `tls` feature.
#[cfg(not(feature = "tls"))]
pub(crate) fn no_tls(url: &Url) -> Error {
    Error::Unsupported(format!("{url}: this build has no TLS client for https (build with the `tls` feature)"))
}

/// RFC 9110 §5.6.2.
fn valid_token(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn connect(url: &Url, deadline: Instant) -> Result<TcpStream> {
    let addrs: Vec<SocketAddr> = match url.loopback_ip() {
        Some(ip) => vec![SocketAddr::new(ip, url.port())],
        None => resolve(url, deadline)?,
    };
    let mut last = None;
    for addr in addrs {
        let left = remaining(deadline).ok_or_else(|| Error::Timeout(format!("connecting to {url}")))?;
        match TcpStream::connect_timeout(&addr, left) {
            Ok(s) => {
                // Small requests and responses: don't wait for Nagle. Best effort: a socket the
                // server already reset refuses options (see [`Socket`]), and the write that
                // follows reports the reset as it is.
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    match last {
        Some(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
            Err(Error::Timeout(format!("connecting to {url}")))
        }
        Some(e) => Err(Error::Io(e)),
        None => Err(Error::InvalidInput(format!("{url}: the host resolves to no address"))),
    }
}

/// Resolve the host within the deadline. `getaddrinfo` can't be interrupted, so it runs on a
/// helper thread that is abandoned (it ends when the resolver answers) if the deadline passes.
fn resolve(url: &Url, deadline: Instant) -> Result<Vec<SocketAddr>> {
    let left = remaining(deadline).ok_or_else(|| Error::Timeout(format!("resolving {url}")))?;
    let (host, port) = (url.host().to_owned(), url.port());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("simee-rtc-resolve".into())
        .spawn(move || {
            let _ = tx.send((host.as_str(), port).to_socket_addrs().map(Iterator::collect::<Vec<_>>));
        })
        .map_err(Error::Io)?;
    match rx.recv_timeout(left) {
        Ok(addrs) => Ok(addrs?),
        Err(_) => Err(Error::Timeout(format!("resolving {url}"))),
    }
}

fn remaining(deadline: Instant) -> Option<Duration> {
    deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())
}

/// A socket whose every read and write is bounded by what is left of the deadline: TLS makes
/// several for one of its own, so a bound set once per request would not hold.
///
/// A socket the server has reset takes no options: macOS's `setsockopt` fails with EINVAL (Linux
/// accepts them). A server that replies and closes without reading the whole request (an early
/// error, or a body that arrived after it stopped reading) resets the connection, yet its reply
/// is still there to read. So a failure to set a timeout is left to the read or write that
/// follows, which can't block on a reset socket: a read returns what the server sent, then the
/// reset. Any timeout set before still holds.
pub(crate) struct Socket {
    tcp: TcpStream,
    deadline: Instant,
}

impl Socket {
    fn left(&self) -> std::io::Result<Duration> {
        remaining(self.deadline).ok_or_else(|| std::io::ErrorKind::TimedOut.into())
    }
}

/// A timeout as one kind of error: unix says `WouldBlock`, which TLS would take for a retry.
fn timed_out(e: std::io::Error) -> std::io::Error {
    if e.kind() == std::io::ErrorKind::WouldBlock { std::io::ErrorKind::TimedOut.into() } else { e }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let _ = self.tcp.set_read_timeout(Some(self.left()?));
        self.tcp.read(buf).map_err(timed_out)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.tcp.set_write_timeout(Some(self.left()?));
        self.tcp.write(buf).map_err(timed_out)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

fn io_or_timeout(e: std::io::Error, method: &str, url: &Url) -> Error {
    match e.kind() {
        std::io::ErrorKind::TimedOut => Error::Timeout(format!("{method} {url}")),
        _ => Error::Io(e),
    }
}

enum ReadError {
    Timeout,
    Io(std::io::Error),
    Protocol(String),
}

impl ReadError {
    fn with_context(self, method: &str, url: &Url) -> Error {
        match self {
            ReadError::Timeout => Error::Timeout(format!("{method} {url}")),
            ReadError::Io(e) => Error::Io(e),
            ReadError::Protocol(m) => Error::Protocol(format!("{method} {url}: {m}")),
        }
    }
}

struct Reader<S> {
    stream: S,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    /// Bytes read from the socket so far, over every head, chunk line, trailer and body.
    total: usize,
}

impl<S: Read> Reader<S> {
    /// Read more into `buf`; false at end of stream.
    fn fill(&mut self) -> Result<bool, ReadError> {
        if self.eof {
            return Ok(false);
        }
        if self.total >= MAX_RESPONSE_BYTES {
            return Err(ReadError::Protocol("response too large".into()));
        }
        // What was consumed is dead weight: drop it so the buffer holds only the unread tail.
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let mut chunk = [0u8; 8192];
        match self.stream.read(&mut chunk) {
            Ok(0) => {
                self.eof = true;
                Ok(false)
            }
            Ok(n) => {
                self.total = self.total.saturating_add(n);
                self.buf.extend_from_slice(&chunk[..n]);
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(ReadError::Timeout),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(true),
            Err(e) => Err(ReadError::Io(e)),
        }
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    /// The status line and headers, up to and without the blank line.
    fn read_head(&mut self) -> Result<String, ReadError> {
        loop {
            if let Some(end) = find(self.unread(), b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&self.unread()[..end]).into_owned();
                self.pos += end + 4;
                return Ok(head);
            }
            if self.unread().len() > MAX_HEADER_BYTES {
                return Err(ReadError::Protocol("headers too large".into()));
            }
            if !self.fill()? {
                return Err(ReadError::Protocol("connection closed before the headers ended".into()));
            }
        }
    }

    /// Exactly `n` more bytes.
    fn take(&mut self, n: usize) -> Result<Vec<u8>, ReadError> {
        while self.unread().len() < n {
            if !self.fill()? {
                return Err(ReadError::Protocol("connection closed inside the body".into()));
            }
        }
        let out = self.unread()[..n].to_vec();
        self.pos += n;
        Ok(out)
    }

    fn line(&mut self) -> Result<String, ReadError> {
        loop {
            if let Some(end) = find(self.unread(), b"\r\n") {
                let line = String::from_utf8_lossy(&self.unread()[..end]).into_owned();
                self.pos += end + 2;
                return Ok(line);
            }
            if self.unread().len() > MAX_HEADER_BYTES {
                return Err(ReadError::Protocol("chunk line too long".into()));
            }
            if !self.fill()? {
                return Err(ReadError::Protocol("connection closed inside a chunk".into()));
            }
        }
    }

    fn read_body(&mut self, response: &Response) -> Result<Vec<u8>, ReadError> {
        let chunked = response.header("transfer-encoding").is_some_and(|v| v.split(',').any(|c| c.trim().eq_ignore_ascii_case("chunked")));
        if chunked {
            let mut body = Vec::new();
            loop {
                let line = self.line()?;
                let size = line.split(';').next().unwrap_or_default().trim();
                let size = usize::from_str_radix(size, 16).map_err(|_| ReadError::Protocol(format!("bad chunk size {size:?}")))?;
                if size == 0 {
                    // Trailers, then the blank line.
                    while !self.line()?.is_empty() {}
                    return Ok(body);
                }
                if body.len().checked_add(size).is_none_or(|n| n > MAX_BODY_BYTES) {
                    return Err(ReadError::Protocol("body too large".into()));
                }
                body.extend(self.take(size)?);
                if !self.line()?.is_empty() {
                    return Err(ReadError::Protocol("chunk without its CRLF".into()));
                }
            }
        }
        if let Some(len) = response.header("content-length") {
            let len: usize = len.trim().parse().map_err(|_| ReadError::Protocol(format!("bad Content-Length {len:?}")))?;
            if len > MAX_BODY_BYTES {
                return Err(ReadError::Protocol("body too large".into()));
            }
            return self.take(len);
        }
        // Neither: the body runs to the end of the connection.
        while self.fill()? {
            if self.unread().len() > MAX_BODY_BYTES {
                return Err(ReadError::Protocol("body too large".into()));
            }
        }
        let body = self.unread().to_vec();
        self.pos = self.buf.len();
        Ok(body)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn parse_head(head: &str) -> Result<Response> {
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    let status = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(Error::Protocol(format!("bad status line {status_line:?}")));
    }
    let status: u16 = status
        .parse()
        .ok()
        .filter(|s| (100..600).contains(s))
        .ok_or_else(|| Error::Protocol(format!("bad status line {status_line:?}")))?;
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(|| Error::Protocol(format!("bad header line {line:?}")))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    Ok(Response { status, headers, body: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    /// Serve one connection: read the request head (and a Content-Length body), reply `reply`.
    fn serve_once(reply: &'static [u8]) -> (Url, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut req = Vec::new();
            let mut chunk = [0u8; 4096];
            while find(&req, b"\r\n\r\n").is_none() {
                let n = s.read(&mut chunk).expect("read");
                req.extend_from_slice(&chunk[..n]);
            }
            // The body too: closing with request bytes unread would reset the connection.
            let end = find(&req, b"\r\n\r\n").expect("head") + 4;
            let text = String::from_utf8_lossy(&req[..end]).into_owned();
            let length =
                text.lines().find_map(|l| l.strip_prefix("Content-Length: ")).and_then(|n| n.trim().parse::<usize>().ok()).unwrap_or(0);
            while req.len() < end + length {
                let n = s.read(&mut chunk).expect("read");
                assert!(n > 0, "the client closed inside the body");
                req.extend_from_slice(&chunk[..n]);
            }
            s.write_all(reply).expect("write");
            String::from_utf8_lossy(&req).into_owned()
        });
        (Url::parse(&format!("http://127.0.0.1:{port}/p?q=1")).expect("url"), handle)
    }

    /// A server that replies without reading the request's body resets the connection when it
    /// closes. macOS then refuses socket options (EINVAL), which used to fail the request although
    /// the whole reply had arrived: the flake behind this test's CI failure on PR auto-mobile-oss/simee#309.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_reply_from_a_server_that_reset_the_connection_is_still_read() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            // The head a byte at a time, so the body is never read with it.
            let mut req = Vec::new();
            let mut byte = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut byte).expect("read");
                req.push(byte[0]);
            }
            // Wait until the body is in the socket, leave it unread, reply and close: a reset.
            while s.peek(&mut [0u8; 1]).expect("peek") == 0 {}
            s.write_all(b"HTTP/1.1 413 Content Too Large\r\nContent-Length: 5\r\n\r\nlarge").expect("write");
        });
        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client.write_all(b"POST /p HTTP/1.1\r\nContent-Length: 3\r\n\r\n").expect("head");
        client.write_all(b"v=0").expect("body");
        server.join().expect("server");
        // The reset has landed once the socket refuses options.
        let until = Instant::now() + Duration::from_secs(2);
        while client.set_nodelay(true).is_ok() {
            assert!(Instant::now() < until, "the server's close never reset the connection");
            thread::sleep(Duration::from_millis(1));
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reader = Reader { stream: Socket { tcp: client, deadline }, buf: Vec::new(), pos: 0, eof: false, total: 0 };
        let head = reader.read_head().ok().expect("the reply's head");
        let mut response = parse_head(&head).expect("head");
        response.body = reader.read_body(&response).ok().expect("the reply's body");
        assert_eq!((response.status, response.text().as_str()), (413, "large"));
    }

    #[test]
    fn sends_the_request_and_reads_a_sized_body() {
        let (url, server) = serve_once(b"HTTP/1.1 201 Created\r\nLocation: /r/1\r\nContent-Length: 5\r\n\r\nhello");
        let r = request("POST", &url, &[("Content-Type", "application/sdp")], b"v=0", Duration::from_secs(5)).expect("request");
        assert_eq!((r.status, r.header("LOCATION"), r.text().as_str()), (201, Some("/r/1"), "hello"));
        let req = server.join().expect("server");
        assert!(req.starts_with("POST /p?q=1 HTTP/1.1\r\n"), "{req}");
        assert!(req.contains(&format!("\r\nHost: 127.0.0.1:{}\r\n", url.port())), "{req}");
        assert!(req.contains("\r\nContent-Type: application/sdp\r\n"), "{req}");
        assert!(req.contains("\r\nContent-Length: 3\r\n"), "{req}");
    }

    #[test]
    fn reads_chunked_bodies_and_skips_interim_responses() {
        let (url, server) = serve_once(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;x=y\r\nv=0\n\r\n3\r\nabc\r\n0\r\nTrailer: t\r\n\r\n",
        );
        let r = request("GET", &url, &[], b"", Duration::from_secs(5)).expect("request");
        assert_eq!((r.status, r.text().as_str()), (200, "v=0\nabc"));
        server.join().expect("server");
    }

    #[test]
    fn reads_to_eof_without_a_length_and_nothing_for_204() {
        let (url, server) = serve_once(b"HTTP/1.0 200 OK\r\n\r\nall of it");
        assert_eq!(request("GET", &url, &[], b"", Duration::from_secs(5)).expect("eof").text(), "all of it");
        server.join().expect("server");
        let (url, server) = serve_once(b"HTTP/1.1 204 No Content\r\nETag: \"2\"\r\n\r\n");
        let r = request("DELETE", &url, &[], b"", Duration::from_secs(5)).expect("204");
        assert_eq!((r.status, r.header("etag"), r.body.len()), (204, Some("\"2\""), 0));
        server.join().expect("server");
    }

    /// Accept one connection, read the request head, then run `script` on the stream.
    fn serve_script(script: impl FnOnce(&mut TcpStream) + Send + 'static) -> (Url, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut req = Vec::new();
            let mut chunk = [0u8; 4096];
            while find(&req, b"\r\n\r\n").is_none() {
                let n = s.read(&mut chunk).expect("read");
                req.extend_from_slice(&chunk[..n]);
            }
            script(&mut s);
        });
        (Url::parse(&format!("http://127.0.0.1:{port}/")).expect("url"), handle)
    }

    /// Write `head`, then `piece` over and over until the client hangs up (or 10 s pass).
    fn flood(s: &mut TcpStream, head: &[u8], piece: &[u8]) {
        let _ = s.write_all(head);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if s.write_all(piece).is_err() {
                return;
            }
        }
    }

    #[test]
    fn a_huge_chunk_size_after_a_small_one_is_an_error_not_an_overflow() {
        let (url, server) = serve_script(|s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\nffffffffffffffff\r\n");
        });
        let err = request("GET", &url, &[], b"", Duration::from_secs(5)).expect_err("too large");
        assert!(matches!(err, Error::Protocol(_)), "{err}");
        server.join().expect("server");
    }

    #[test]
    fn endless_interim_heads_trailers_and_extensions_hit_the_response_cap() {
        let cases: [(&[u8], &[u8]); 3] = [
            (b"", b"HTTP/1.1 100 Continue\r\n\r\n"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n", b"X-Trailer: yes\r\n"),
            (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", b"1;ext=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\na\r\n"),
        ];
        for (head, piece) in cases {
            let (url, server) = serve_script(move |s| flood(s, head, piece));
            let start = Instant::now();
            let err = request("GET", &url, &[], b"", Duration::from_secs(8)).expect_err("flood");
            assert!(matches!(err, Error::Protocol(_)), "{err}");
            assert!(start.elapsed() < Duration::from_secs(6), "stopped by the cap, not the deadline");
            server.join().expect("server");
        }
    }

    #[test]
    fn a_body_at_the_cap_in_many_chunks_still_reads() {
        let (url, server) = serve_script(|s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            let chunk = vec![b'x'; 8192];
            for _ in 0..(MAX_BODY_BYTES / 8192) {
                let _ = s.write_all(b"2000\r\n");
                let _ = s.write_all(&chunk);
                let _ = s.write_all(b"\r\n");
            }
            let _ = s.write_all(b"0\r\n\r\n");
        });
        let r = request("GET", &url, &[], b"", Duration::from_secs(10)).expect("a full-size body");
        assert_eq!(r.body.len(), MAX_BODY_BYTES);
        server.join().expect("server");
    }

    #[test]
    fn a_stalled_server_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = Url::parse(&format!("http://127.0.0.1:{}/", listener.local_addr().expect("addr").port())).expect("url");
        let start = Instant::now();
        let err = request("GET", &url, &[], b"", Duration::from_millis(300)).expect_err("stall");
        assert!(matches!(err, Error::Timeout(_)), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(listener);
    }

    #[test]
    fn refuses_broken_responses_and_header_injection() {
        let (url, server) = serve_once(b"SIP/2.0 200 OK\r\n\r\n");
        assert!(matches!(request("GET", &url, &[], b"", Duration::from_secs(5)), Err(Error::Protocol(_))));
        server.join().expect("server");
        let (url, server) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort");
        assert!(matches!(request("GET", &url, &[], b"", Duration::from_secs(5)), Err(Error::Protocol(_))));
        server.join().expect("server");
        let url = Url::parse("http://127.0.0.1:9/").expect("url");
        let err = request("GET", &url, &[("Authorization", "Bearer x\r\nEvil: 1")], b"", Duration::from_secs(1));
        assert!(matches!(err, Err(Error::InvalidInput(_))));
        #[cfg(not(feature = "tls"))]
        {
            let url = Url::parse("https://127.0.0.1:9/").expect("url");
            assert!(matches!(request("GET", &url, &[], b"", Duration::from_secs(1)), Err(Error::Unsupported(_))));
        }
    }
}
