//! What the live preview server answers (`prototype {action: serve}`): which requests it lets in, its
//! addresses and its documents, without a socket. `/<token>/` lists the prototypes, `/<token>/p?id=` is a
//! prototype's live page, which holds the exported page in a frame and loads it again on each change, and
//! `/<token>/page?id=` and `/<token>/events?id=` are that page and its server-sent events. Ported from
//! AutoMobile's `prototypePreviewRoutes.ts`, whose ids are path segments and whose addresses have no token.
//!
//! Any page in the user's browser, and any local user, can send this server a request. So the token in the
//! address must match, `Host` must be the server's own name (a name an attacker points at 127.0.0.1 isn't),
//! and an `Origin`, when a browser sends one, must be the server itself.

use std::fmt::Write as _;
use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest as _, Sha256};

use crate::platform_blocks::percent_decode;
use crate::web_page::escape;

/// The live page's script (AutoMobile's, without variants): it loads the frame once the events are
/// subscribed, so no change lands unseen between the two, and again on each change.
const SCRIPT: &str = r#"(() => {
const frame = document.querySelector("iframe");
const status = document.querySelector("[data-status]");
const events = new EventSource(document.body.dataset.events);
let revision;
events.addEventListener("revision", (event) => {
status.textContent = "Live";
if (event.data === revision) return;
revision = event.data;
frame.src = frame.dataset.page + "&revision=" + revision;
});
events.onerror = () => { status.textContent = events.readyState === EventSource.CLOSED ? "Stopped" : "Reconnecting"; };
})();"#;

const CSS: &str = "html,body{margin:0;height:100%;font:14px system-ui,-apple-system,Roboto,sans-serif}\
body{display:flex;flex-direction:column}\
header{display:flex;gap:12px;align-items:center;padding:6px 12px;border-bottom:1px solid #ccc}\
iframe{flex:1;border:0;width:100%}main{padding:16px}";

static LIVE_POLICY: LazyLock<String> = LazyLock::new(|| {
    let hash = STANDARD.encode(Sha256::digest(SCRIPT));
    format!(
        "default-src 'none'; script-src 'sha256-{hash}'; style-src 'unsafe-inline'; img-src data:; connect-src 'self'; frame-src 'self'; frame-ancestors 'none'"
    )
});
const STILL_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'";
/// The exported page has its own policy; the header only stops other sites framing it.
const PAGE_POLICY: &str = "frame-ancestors 'self'";
/// What every answer says: keep nothing, guess no type, tell no site the address (it holds the token).
const HEADERS: &str = "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n";

/// The head that opens an event stream.
pub fn events_head() -> String {
    format!("HTTP/1.1 200 OK\r\n{HEADERS}Content-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n")
}

/// The event that says which revision a prototype is at.
pub fn revision_event(revision: u64) -> String {
    format!("event: revision\ndata: {revision}\n\n")
}

/// Where a preview server is, and what a request must know to be let in.
#[derive(Clone, Debug)]
pub struct Site {
    pub port: u16,
    /// Hex, so it needs no escape in an address.
    pub token: String,
}

/// A request that was let in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Index,
    /// The live page; `frame` is a device frame's id.
    Live {
        id: String,
        frame: Option<String>,
    },
    Page {
        id: String,
        frame: Option<String>,
    },
    Events {
        id: String,
    },
}

/// A whole answer, head and body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer(pub String);

fn answer(status: &str, kind: &str, policy: &str, body: &str) -> Answer {
    Answer(format!(
        "HTTP/1.1 {status}\r\n{HEADERS}Content-Type: text/{kind}; charset=utf-8\r\nContent-Security-Policy: {policy}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ))
}

/// A plain-text answer that isn't the page asked for.
pub fn refusal(status: &str, why: &str) -> Answer {
    answer(status, "plain", STILL_POLICY, why)
}

fn document(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <link rel=\"icon\" href=\"data:,\"><title>{}</title><style>{CSS}</style></head>{body}</html>\n",
        escape(title)
    )
}

/// `text` as one value of a query.
fn encode(text: &str) -> String {
    text.bytes().fold(String::with_capacity(text.len()), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

fn query(id: &str, frame: Option<&str>) -> String {
    let frame = frame.map(|f| format!("&frame={}", encode(f))).unwrap_or_default();
    format!("id={}{frame}", encode(id))
}

impl Site {
    /// The address of a prototype's live page, or of the list of them.
    pub fn url(&self, id: Option<&str>) -> String {
        let page = id.map(|id| format!("p?{}", query(id, None))).unwrap_or_default();
        format!("http://127.0.0.1:{}/{}/{page}", self.port, self.token)
    }

    /// Whether `host`, a `Host` value or an origin's, is this server.
    fn is_own(&self, host: &str) -> bool {
        host.rsplit_once(':')
            .is_some_and(|(name, port)| port == self.port.to_string() && (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")))
    }

    /// What a request, given as its head, asks for, or why it isn't let in.
    pub fn route(&self, head: &str) -> Result<Route, Answer> {
        let bad = || refusal("400 Bad Request", "Not a request this server reads");
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap_or_default().split(' ');
        let (Some(method), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) = (first.next(), first.next(), first.next(), first.next())
        else {
            return Err(bad());
        };
        let (mut hosts, mut origins) = (Vec::new(), Vec::new());
        for line in lines.take_while(|l| !l.is_empty()) {
            let (name, value) = line.split_once(':').ok_or_else(bad)?;
            if name.eq_ignore_ascii_case("host") {
                hosts.push(value.trim());
            } else if name.eq_ignore_ascii_case("origin") {
                origins.push(value.trim());
            }
        }
        if !matches!(hosts[..], [host] if self.is_own(host)) {
            return Err(refusal("421 Misdirected Request", "This server answers its loopback address only"));
        }
        if !origins.iter().all(|o| o.strip_prefix("http://").is_some_and(|host| self.is_own(host))) {
            return Err(refusal("403 Forbidden", "This server answers its own pages only"));
        }
        if method != "GET" {
            return Err(refusal("405 Method Not Allowed", "Only GET is served"));
        }
        let missing = || refusal("404 Not Found", "Not found");
        let (path, params) = target.split_once('?').unwrap_or((target, ""));
        let (token, page) = path.strip_prefix('/').and_then(|p| p.split_once('/')).ok_or_else(missing)?;
        // Every byte is compared, so the time taken doesn't say how many were right.
        let differ = token.bytes().zip(self.token.bytes()).fold(0, |d, (a, b)| d | (a ^ b));
        if differ != 0 || token.len() != self.token.len() {
            return Err(missing());
        }
        let param = |name: &str| {
            let given = params.split('&').find_map(|p| p.split_once('=').filter(|(n, _)| *n == name))?.1;
            percent_decode(given).filter(|v| !v.is_empty())
        };
        let id = || param("id").ok_or_else(missing);
        match page {
            "" => Ok(Route::Index),
            "p" => Ok(Route::Live { id: id()?, frame: param("frame") }),
            "page" => Ok(Route::Page { id: id()?, frame: param("frame") }),
            "events" => Ok(Route::Events { id: id()? }),
            _ => Err(missing()),
        }
    }
}

/// The list of prototypes.
pub fn index<'a>(ids: impl Iterator<Item = &'a str>) -> Answer {
    let mut list = String::new();
    for id in ids {
        let _ = write!(list, "<li><a href=\"p?{}\">{}</a></li>", escape(&query(id, None)), escape(id));
    }
    let list = if list.is_empty() { "<p>No prototype shown yet. Show one and reload.</p>".to_owned() } else { format!("<ul>{list}</ul>") };
    answer("200 OK", "html", STILL_POLICY, &document("Prototypes", &format!("<body><main><h1>Prototypes</h1>{list}</main></body>")))
}

/// A prototype's live page.
pub fn live(id: &str, frame: Option<&str>) -> Answer {
    let body = format!(
        "<body data-events=\"events?{}\"><header><a href=\"./\">All prototypes</a><strong>{name}</strong><span data-status>Connecting</span></header>\
         <iframe title=\"{name}\" data-page=\"page?{}\"></iframe><script>{SCRIPT}</script></body>",
        escape(&query(id, None)),
        escape(&query(id, frame)),
        name = escape(id),
    );
    answer("200 OK", "html", &LIVE_POLICY, &document(id, &body))
}

/// The exported page (`web_page::render_page`).
pub fn page(html: &str) -> Answer {
    answer("200 OK", "html", PAGE_POLICY, html)
}

/// What stands in for the page of a prototype that wasn't shown yet.
pub fn waiting(id: &str) -> Answer {
    let note = format!("Prototype \"{id}\" hasn't been shown yet. Show it and this page loads it.");
    answer("404 Not Found", "html", STILL_POLICY, &document(id, &format!("<body><main><p>{}</p></main></body>", escape(&note))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site() -> Site {
        Site { port: 4100, token: "0a1b".into() }
    }

    fn ask(line: &str, headers: &str) -> Result<Route, String> {
        site().route(&format!("{line}\r\n{headers}\r\n\r\n")).map_err(|a| a.0.lines().next().unwrap_or_default().to_owned())
    }

    #[test]
    fn a_request_needs_the_token_the_host_and_no_other_origin() {
        let get = "GET /0a1b/ HTTP/1.1";
        assert_eq!(ask(get, "Host: 127.0.0.1:4100"), Ok(Route::Index));
        assert_eq!(ask(get, "host: LOCALHOST:4100\r\nOrigin: http://127.0.0.1:4100"), Ok(Route::Index));
        for host in [
            "X: y",
            "Host: evil.example:4100",
            "Host: 127.0.0.1",
            "Host: 127.0.0.1:41",
            "Host: 127.0.0.1.evil.example:4100",
            "Host: 127.0.0.1:4100\r\nHost: evil.example:4100",
        ] {
            assert_eq!(ask(get, host), Err("HTTP/1.1 421 Misdirected Request".into()), "{host}");
        }
        for origin in ["null", "https://127.0.0.1:4100", "http://127.0.0.1:4101", "http://evil.example:4100"] {
            let headers = format!("Host: 127.0.0.1:4100\r\nOrigin: {origin}");
            assert_eq!(ask(get, &headers), Err("HTTP/1.1 403 Forbidden".into()), "{origin}");
        }
        for path in ["/", "/0a1b", "/0a1c/", "/0a1/", "/0a1bb/", "//", "/0a1b/other", "/0a1b/p", "/0a1b/p?id="] {
            assert_eq!(ask(&format!("GET {path} HTTP/1.1"), "Host: 127.0.0.1:4100"), Err("HTTP/1.1 404 Not Found".into()), "{path}");
        }
        assert_eq!(ask("POST /0a1b/ HTTP/1.1", "Host: 127.0.0.1:4100"), Err("HTTP/1.1 405 Method Not Allowed".into()));
        for line in ["", "GET /0a1b/", "GET /0a1b/ HTTP/1.1 x", "GET /0a1b/ HTTP/2"] {
            assert_eq!(ask(line, "Host: 127.0.0.1:4100"), Err("HTTP/1.1 400 Bad Request".into()), "{line}");
        }
    }

    #[test]
    fn any_id_goes_through_an_address_and_stays_text() {
        for id in ["home", "..", "a/b?c&d=e%f", "\"><script>alert(1)</script>", "\u{e9}\u{1f600} +"] {
            let url = site().url(Some(id));
            let path = url.strip_prefix("http://127.0.0.1:4100").expect("this server");
            let routed = ask(&format!("GET {path}&frame=iphone-16 HTTP/1.1"), "Host: 127.0.0.1:4100");
            assert_eq!(routed, Ok(Route::Live { id: id.into(), frame: Some("iphone-16".into()) }));
            for Answer(html) in [index([id].into_iter()), live(id, Some(id)), waiting(id)] {
                assert!(!html.contains("<script>alert"), "{html}");
                assert!(html.contains(&escape(id)), "{html}");
            }
        }
        assert!(index(std::iter::empty()).0.contains("No prototype shown"));
    }

    #[test]
    fn an_answer_says_its_length_and_leaks_no_address() {
        let Answer(text) = page("<p>\u{e9}</p>");
        let (head, body) = text.split_once("\r\n\r\n").expect("a head and a body");
        assert!(head.contains(&format!("Content-Length: {}", body.len())), "{head}");
        for line in ["Referrer-Policy: no-referrer", "Cache-Control: no-store", "frame-ancestors 'self'"] {
            assert!(head.contains(line), "{line}");
        }
        assert!(live("a", None).0.contains("script-src 'sha256-"));
    }
}
