//! HTTP/1.1 as bytes, for a host's side of a prototype's calls and event streams: the request
//! head written, the response head and its body read as they come.

use std::collections::BTreeMap;

use super::{Problem, Url};

/// The longest response head read.
const MAX_HEAD: usize = 64 << 10;
/// The longest chunk size line, extensions included.
const MAX_CHUNK_LINE: usize = 4 << 10;

fn has(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
}

/// The bytes of a request: `headers` as they are, and those it needs beside them.
pub fn request(method: &str, url: &Url, headers: &[(String, String)], body: Option<&[u8]>) -> Vec<u8> {
    let mut head = format!("{method} {} HTTP/1.1\r\nHost: {}\r\n", url.target, url.authority());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    for (name, value) in [("Accept", "*/*"), ("Accept-Encoding", "identity"), ("User-Agent", "simee")] {
        if !has(headers, name) {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if body.is_some() || matches!(method, "POST" | "PUT" | "PATCH") {
        head.push_str(&format!("Content-Length: {}\r\n", body.map_or(0, <[u8]>::len)));
    }
    head.push_str("Connection: close\r\n\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body.unwrap_or_default());
    out
}

fn broken(what: &str) -> Problem {
    Problem::new("network", format!("The server's answer is not HTTP: {what}."))
}

/// A response's status and headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    /// Names in lowercase, in the order they came.
    pub headers: Vec<(String, String)>,
}

impl Head {
    /// Reads the head at the start of `bytes`, and how long it is; `None` until it is whole.
    /// Interim answers (`100 Continue`, `103 Early Hints`) are read past.
    pub fn read(bytes: &[u8]) -> Result<Option<(Head, usize)>, Problem> {
        let mut from = 0;
        loop {
            let Some(end) = bytes[from..].windows(4).position(|w| w == b"\r\n\r\n") else {
                return if bytes.len() - from > MAX_HEAD { Err(broken("its headers don't end")) } else { Ok(None) };
            };
            let head = Head::parse(&String::from_utf8_lossy(&bytes[from..from + end]))?;
            from += end + 4;
            if !(100..200).contains(&head.status) {
                return Ok(Some((head, from)));
            }
            if head.status == 101 {
                return Err(broken("it switched protocols unasked"));
            }
        }
    }

    fn parse(text: &str) -> Result<Head, Problem> {
        let mut lines = text.split("\r\n");
        let status = lines
            .next()
            .filter(|l| l.starts_with("HTTP/1."))
            .and_then(|l| l.split(' ').nth(1))
            .filter(|s| s.len() == 3)
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|s| *s >= 100)
            .ok_or_else(|| broken("no status line"))?;
        let headers = lines
            .map(|line| line.split_once(':').map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned())))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| broken("a header without a colon"))?;
        Ok(Head { status, headers })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The headers by name; one sent more than once has its values joined with `, `.
    pub fn joined(&self) -> BTreeMap<String, String> {
        let mut out: BTreeMap<String, String> = BTreeMap::new();
        for (name, value) in &self.headers {
            out.entry(name.clone())
                .and_modify(|all| {
                    all.push_str(", ");
                    all.push_str(value);
                })
                .or_insert_with(|| value.clone());
        }
        out
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Framing {
    /// This many bytes are left.
    Length(u64),
    /// To the end of the connection.
    Open,
    /// A chunk's size line, so far.
    ChunkSize(Vec<u8>),
    ChunkData(u64),
    /// The line end after a chunk's data.
    ChunkEnd,
    /// The trailer after the last chunk: how long its current line is.
    Trailer(usize),
    Done,
}

/// A response body, taken out of its framing as it comes.
#[derive(Debug)]
pub struct Body {
    framing: Framing,
}

impl Body {
    /// The body `head` announces for a request made with `method`.
    pub fn new(head: &Head, method: &str) -> Result<Body, Problem> {
        if head.header("content-encoding").is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("identity")) {
            return Err(Problem::new("invalid_response", "The response is compressed, which was not asked for."));
        }
        let length = || head.header("content-length").map(|n| n.parse::<u64>().map_err(|_| broken("a bad Content-Length"))).transpose();
        let framing = if method == "HEAD" || matches!(head.status, 204 | 304) {
            Framing::Done
        } else if let Some(coding) = head.header("transfer-encoding") {
            if !coding.eq_ignore_ascii_case("chunked") {
                return Err(broken("an unknown Transfer-Encoding"));
            }
            Framing::ChunkSize(Vec::new())
        } else {
            match length()? {
                Some(0) => Framing::Done,
                Some(n) => Framing::Length(n),
                None => Framing::Open,
            }
        };
        Ok(Body { framing })
    }

    /// The content in the next `bytes` of the connection.
    pub fn push(&mut self, mut bytes: &[u8]) -> Result<Vec<u8>, Problem> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            match &mut self.framing {
                Framing::Done => break,
                Framing::Open => {
                    out.extend_from_slice(bytes);
                    break;
                }
                Framing::Length(left) | Framing::ChunkData(left) => {
                    let n = bytes.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                    out.extend_from_slice(&bytes[..n]);
                    bytes = &bytes[n..];
                    *left -= n as u64;
                    if *left == 0 {
                        self.framing = if matches!(self.framing, Framing::Length(_)) { Framing::Done } else { Framing::ChunkEnd };
                    }
                }
                Framing::ChunkSize(line) => {
                    let b = bytes[0];
                    bytes = &bytes[1..];
                    if b != b'\n' {
                        line.push(b);
                        if line.len() > MAX_CHUNK_LINE {
                            return Err(broken("a chunk size that doesn't end"));
                        }
                        continue;
                    }
                    let text = String::from_utf8_lossy(line);
                    let size = text.split(';').next().unwrap_or_default().trim();
                    let digits = !size.is_empty() && size.bytes().all(|b| b.is_ascii_hexdigit());
                    let size = u64::from_str_radix(size, 16).ok().filter(|_| digits).ok_or_else(|| broken("a bad chunk size"))?;
                    self.framing = if size == 0 { Framing::Trailer(0) } else { Framing::ChunkData(size) };
                }
                Framing::ChunkEnd => {
                    match bytes[0] {
                        b'\r' => {}
                        b'\n' => self.framing = Framing::ChunkSize(Vec::new()),
                        _ => return Err(broken("a chunk longer than its size")),
                    }
                    bytes = &bytes[1..];
                }
                Framing::Trailer(line) => {
                    match bytes[0] {
                        b'\r' => {}
                        b'\n' if *line == 0 => self.framing = Framing::Done,
                        b'\n' => *line = 0,
                        _ => *line += 1,
                    }
                    bytes = &bytes[1..];
                }
            }
        }
        Ok(out)
    }

    /// Whether the body is over, with no need for the connection to close.
    pub fn finished(&self) -> bool {
        self.framing == Framing::Done
    }

    /// The connection closed: whether the body was whole.
    pub fn end(&self) -> Result<(), Problem> {
        if matches!(self.framing, Framing::Done | Framing::Open) {
            Ok(())
        } else {
            Err(Problem::new("network", "The connection closed before the response ended."))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn head(text: &str) -> Head {
        Head::read(text.as_bytes()).unwrap().unwrap().0
    }

    #[test]
    fn a_request_names_its_host_and_length() {
        let url = Url::parse("http://a.test:8080/x?y=1", &["http"]).unwrap();
        let headers = vec![("accept".to_owned(), "text/plain".to_owned())];
        assert_eq!(
            String::from_utf8(request("POST", &url, &headers, Some(b"hi"))).unwrap(),
            "POST /x?y=1 HTTP/1.1\r\nHost: a.test:8080\r\naccept: text/plain\r\nAccept-Encoding: identity\r\nUser-Agent: simee\r\n\
             Content-Length: 2\r\nConnection: close\r\n\r\nhi"
        );
        assert!(!String::from_utf8(request("GET", &url, &[], None)).unwrap().contains("Content-Length"));
    }

    #[test]
    fn a_head_is_read_once_it_is_whole() {
        let text = "HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\nHTTP/1.1 200 OK\r\nSet-Cookie: a\r\nX: 1\r\nset-cookie: b\r\n\r\nbody";
        for cut in 0..text.len() - 4 {
            assert_eq!(Head::read(&text.as_bytes()[..cut]).unwrap(), None, "{cut}");
        }
        let (head, length) = Head::read(text.as_bytes()).unwrap().unwrap();
        assert_eq!((head.status, &text[length..]), (200, "body"));
        assert_eq!(head.joined(), BTreeMap::from([("set-cookie".into(), "a, b".into()), ("x".into(), "1".into())]));
        for bad in ["SSH-2.0\r\n\r\n", "HTTP/1.1 20\r\n\r\n", "HTTP/1.1 200 OK\r\nnope\r\n\r\n", "HTTP/1.1 101 Switching\r\n\r\n"] {
            assert_eq!(Head::read(bad.as_bytes()).unwrap_err().code, "network", "{bad}");
        }
        assert!(Head::read(&vec![b'a'; MAX_HEAD + 1]).is_err());
    }

    /// The same body however its bytes are cut.
    #[test]
    fn a_body_comes_out_of_its_framing() {
        for (headers, wire, body, finished) in [
            ("Content-Length: 5", "helloEXTRA", "hello", true),
            ("Content-Length: 0", "", "", true),
            ("Transfer-Encoding: chunked", "3\r\nhel\r\n2;x=1\r\nlo\r\n0\r\nT: 1\r\n\r\n", "hello", true),
            ("X: 1", "hello", "hello", false),
        ] {
            let head = head(&format!("HTTP/1.1 200 OK\r\n{headers}\r\n\r\n"));
            for size in 1..=wire.len().max(1) {
                let mut reader = Body::new(&head, "GET").unwrap();
                let got: Vec<u8> = wire.as_bytes().chunks(size).flat_map(|c| reader.push(c).unwrap()).collect();
                assert_eq!((String::from_utf8(got).unwrap().as_str(), reader.finished()), (body, finished), "{headers} by {size}");
                assert!(reader.end().is_ok());
            }
        }
        let long = head("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n");
        assert!(Body::new(&long, "HEAD").unwrap().finished());
        let mut cut = Body::new(&long, "GET").unwrap();
        cut.push(b"he").unwrap();
        assert_eq!(cut.end().unwrap_err().code, "network");
    }

    #[test]
    fn framing_that_makes_no_sense_is_refused() {
        for headers in ["Content-Length: -1", "Transfer-Encoding: gzip, chunked"] {
            assert!(Body::new(&head(&format!("HTTP/1.1 200 OK\r\n{headers}\r\n\r\n")), "GET").is_err(), "{headers}");
        }
        assert_eq!(Body::new(&head("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n"), "GET").unwrap_err().code, "invalid_response");
        for wire in ["zz\r\n", "+3\r\nabc", "\r\n", "1\r\nab", "fffffffffffffffff\r\n"] {
            let mut reader = Body::new(&head("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"), "GET").unwrap();
            assert!(reader.push(wire.as_bytes()).is_err(), "{wire:?}");
        }
    }
}
