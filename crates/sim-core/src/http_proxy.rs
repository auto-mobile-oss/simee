//! The HTTP proxy emu's NAT sends the guest's TCP through: `-http-proxy`, `http_proxy` and the
//! console's `proxy set|clear` (#3596). Each connection is a `CONNECT` tunnel: what to ask the proxy,
//! and what its answer means.

use std::net::{SocketAddr, SocketAddrV4};

use base64::Engine as _;

/// The longest answer to a `CONNECT` read before giving up on it.
const MAX_HEAD: usize = 8 << 10;

/// Where the proxy is and what to present to it.
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    pub addr: SocketAddr,
    /// `user:password` in base64, for `Proxy-Authorization`.
    auth: Option<String>,
}

/// Without the credentials.
impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proxy").field("addr", &self.addr).field("auth", &self.auth.as_ref().map(|_| "...")).finish()
    }
}

/// What the proxy has answered so far.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The answer's head isn't whole yet.
    More,
    /// The tunnel is open; the head is this long, and what follows is the server's.
    Open(usize),
    /// Refused, with the answer's status line (or what is wrong with it).
    Refused(String),
}

impl Proxy {
    /// `[http://][user:password@]host:port`, as stock takes it. `resolve` finds a host name's
    /// address. An error never repeats the credentials.
    pub fn parse(text: &str, resolve: impl Fn(&str, u16) -> Option<SocketAddr>) -> Result<Proxy, String> {
        let text = text.trim();
        let rest = match text.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => rest,
            Some((scheme, _)) => return Err(format!("the proxy is an http:// one, not {scheme}://")),
            None => text,
        };
        // A password may hold an @; a host can't.
        let (auth, at) = match rest.rsplit_once('@') {
            Some((user, at)) => (Some(user), at),
            None => (None, rest),
        };
        let at = at.strip_suffix('/').unwrap_or(at);
        let (host, port) = at.rsplit_once(':').ok_or("missing colon between proxy and port")?;
        let port = port.parse().ok().filter(|p| *p != 0).ok_or("the proxy's port is a number from 1 to 65535")?;
        let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        if host.is_empty() {
            return Err("missing proxy name".into());
        }
        let addr = resolve(host, port).ok_or_else(|| format!("the proxy's name {host} doesn't resolve"))?;
        Ok(Proxy { addr, auth: auth.map(|a| base64::engine::general_purpose::STANDARD.encode(a)) })
    }

    /// The request that opens a tunnel to `to`.
    pub fn connect(&self, to: SocketAddrV4) -> Vec<u8> {
        let auth = self.auth.as_ref().map(|a| format!("Proxy-Authorization: Basic {a}\r\n")).unwrap_or_default();
        format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n{auth}\r\n").into_bytes()
    }
}

/// What `head`, the first bytes the proxy sent, says.
pub fn answer(head: &[u8]) -> Answer {
    let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if head.len() >= MAX_HEAD { Answer::Refused("an answer with no end".into()) } else { Answer::More };
    };
    let line = head.split(|b| *b == b'\r').next().unwrap_or_default();
    let line: String = String::from_utf8_lossy(line).chars().filter(|c| !c.is_control()).take(120).collect();
    let mut words = line.split(' ');
    let http = words.next().is_some_and(|w| w.starts_with("HTTP/1."));
    let status = words.next().unwrap_or_default();
    if http && status.len() == 3 && status.starts_with('2') { Answer::Open(end + 4) } else { Answer::Refused(line) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Proxy, String> {
        Proxy::parse(text, |host, port| {
            host.parse().ok().map(|ip| SocketAddr::new(ip, port)).or_else(|| (host == "proxy.test").then(|| ([10, 9, 8, 7], port).into()))
        })
    }

    #[test]
    fn a_proxy_is_stocks_forms() {
        for (text, addr) in [
            ("http://127.0.0.1:8888", "127.0.0.1:8888"),
            ("127.0.0.1:8888", "127.0.0.1:8888"),
            ("HTTP://proxy.test:3128/", "10.9.8.7:3128"),
            ("http://[::1]:8888", "[::1]:8888"),
        ] {
            let p = parse(text).expect(text);
            assert_eq!((p.addr.to_string().as_str(), &p.auth), (addr, &None), "{text}");
        }
        for bad in ["", "http://", "127.0.0.1", "h:0", ":80", "127.0.0.1:x", "https://127.0.0.1:1", "none.test:80"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn credentials_go_to_the_proxy_and_nowhere_else() {
        let p = parse("http://me:p@ss@127.0.0.1:1").expect("proxy");
        let to = "93.184.215.14:80".parse().expect("address");
        assert_eq!(
            String::from_utf8(p.connect(to)).expect("text"),
            "CONNECT 93.184.215.14:80 HTTP/1.1\r\nHost: 93.184.215.14:80\r\nProxy-Authorization: Basic bWU6cEBzcw==\r\n\r\n"
        );
        assert!(!format!("{p:?}").contains("bWU6"));
        let e = parse("http://me:secret@none.test:1").expect_err("no such host");
        assert!(e.contains("none.test") && !e.contains("secret"), "{e}");
        assert!(!String::from_utf8(parse("127.0.0.1:1").expect("proxy").connect(to)).expect("text").contains("Authorization"));
    }

    #[test]
    fn an_answer_opens_the_tunnel_only_with_a_whole_2xx_head() {
        let ok = b"HTTP/1.1 200 Connection established\r\nVia: x\r\n\r\nSSH-2.0";
        for n in 0..ok.len() - 7 {
            assert_eq!(answer(&ok[..n]), Answer::More, "{n} bytes");
        }
        assert_eq!(answer(ok), Answer::Open(ok.len() - 7));
        assert_eq!(answer(b"HTTP/1.0 200\r\n\r\n"), Answer::Open(16));
        assert_eq!(answer(b"HTTP/1.1 403 Forbidden\r\n\r\nno"), Answer::Refused("HTTP/1.1 403 Forbidden".into()));
        for bad in [&b"SSH-2.0 200 x\r\n\r\n"[..], b"HTTP/1.1 2000\r\n\r\n", b"\r\n\r\n"] {
            assert!(matches!(answer(bad), Answer::Refused(_)));
        }
        assert_eq!(answer(&[b'a'; MAX_HEAD - 1]), Answer::More);
        assert!(matches!(answer(&[b'a'; MAX_HEAD]), Answer::Refused(_)));
    }
}
