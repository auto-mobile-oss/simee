//! Mock rules on an HTTP/1.1 connection (#708). The device's requests are read head by head: one
//! a rule answers never reaches the origin (its body is read and dropped) and its canned response
//! is queued; one a rule rewrites goes on changed; the rest go on as they came. The origin's
//! responses are read in turn, rewritten when their request's rule says so, and each answer goes
//! to the device in request order, so a pipelined mock waits for the origin's answers before it.
//! A head that can't be read, an upgrade (`101`), or too many requests waiting hands the rest of
//! the connection over unchanged.

use std::collections::VecDeque;

use crate::h1::{Framing, body_step, framing, take_head};
use crate::mock::{Answer, Mocker, Out, Request, Rewrite, Rule, Rules};

/// The most answers waiting their turn before the connection is passed through unchanged.
const MAX_QUEUE: usize = 64;

/// An answer the device is owed, in request order.
#[derive(Debug)]
enum Slot {
    /// The origin answers; `head` for a `HEAD` request (no body follows).
    Origin { head: bool, rewrite: Option<Rewrite> },
    /// simee answers with `bytes` once the request's body is all in (`ready`).
    Mock { bytes: Vec<u8>, ready: bool },
}

/// A request whose rule waits before acting.
#[derive(Debug)]
struct Pending {
    raw: Vec<u8>,
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    framing: Framing,
    rule: Rule,
}

#[derive(Debug)]
enum Up {
    Head,
    /// The rest of a request's body: dropped when a rule answered it.
    Body(Framing, bool),
}

#[derive(Debug)]
enum Down {
    Head,
    /// The rest of a response's body: dropped when a rewrite replaced it.
    Body(Framing, bool),
}

/// The HTTP/1.1 mocker for one connection.
#[derive(Debug)]
pub(crate) struct MockH1 {
    up: Up,
    up_buf: Vec<u8>,
    down: Down,
    down_buf: Vec<u8>,
    queue: VecDeque<Slot>,
    /// Requests read so far.
    n: u32,
    pending: Option<Pending>,
    /// Everything passes as it is from here on.
    raw: bool,
}

impl Default for MockH1 {
    fn default() -> Self {
        MockH1 {
            up: Up::Head,
            up_buf: Vec::new(),
            down: Down::Head,
            down_buf: Vec::new(),
            queue: VecDeque::new(),
            n: 0,
            pending: None,
            raw: false,
        }
    }
}

/// The head at the front of `buf` as it was sent and parsed, if it is all there.
fn next_head(buf: &mut Vec<u8>) -> Result<Option<(Vec<u8>, crate::h1::Head)>, &'static str> {
    while buf.starts_with(b"\r\n") {
        buf.drain(..2);
    }
    let raw = match buf.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(end) => buf[..end + 4].to_vec(),
        None => Vec::new(),
    };
    Ok(take_head(buf)?.map(|h| (raw, h)))
}

fn head_bytes(first: &str, headers: &[(String, String)]) -> Vec<u8> {
    let mut out = format!("{first}\r\n").into_bytes();
    for (n, v) in headers {
        out.extend_from_slice(format!("{n}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out
}

impl MockH1 {
    /// Hands the connection over: what is buffered goes on as it is.
    fn go_raw(&mut self, out: &mut Out) {
        self.raw = true;
        out.origin.append(&mut self.up_buf);
        // Answers still queued go first, in order, and then whatever the origin sent.
        while let Some(Slot::Mock { bytes, .. }) = self.queue.pop_front() {
            out.device.extend_from_slice(&bytes);
        }
        self.queue.clear();
        out.device.append(&mut self.down_buf);
    }

    /// Sends the answers now due: mocks at the front of the queue whose requests are all in.
    fn flush(&mut self, out: &mut Out) {
        while let Some(Slot::Mock { ready: true, .. }) = self.queue.front() {
            if let Some(Slot::Mock { bytes, .. }) = self.queue.pop_front() {
                out.device.extend_from_slice(&bytes);
            }
        }
    }

    /// Decides a request whose head was read: answered, rewritten or sent on.
    fn decide(&mut self, p: Pending, rules: &Rules, out: &mut Out) {
        let Pending { raw, method, mut target, version, mut headers, framing, rule } = p;
        let body = !matches!(framing, Framing::None);
        out.marks.push((self.n, rule.id.clone()));
        if rule.respond.is_some() {
            let answer: Answer = rules.answer(&rule);
            let continues = crate::capture::header(&headers, "expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue"));
            if body && continues && self.queue.is_empty() {
                // The app waits to be told to send its body; simee reads it and drops it.
                out.device.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
            }
            self.queue.push_back(Slot::Mock { bytes: answer.h1(method.eq_ignore_ascii_case("HEAD")), ready: !body });
            self.up = if body { Up::Body(framing, true) } else { Up::Head };
            self.flush(out);
            return;
        }
        let bytes = match &rule.rewrite_request {
            Some(rw) => {
                crate::mock::rewrite_request(rw, &mut target, &mut headers);
                head_bytes(&format!("{method} {target} {version}"), &headers)
            }
            None => raw,
        };
        out.origin.extend_from_slice(&bytes);
        self.queue.push_back(Slot::Origin { head: method.eq_ignore_ascii_case("HEAD"), rewrite: Rewrite::of(rules, &rule) });
        self.up = if body { Up::Body(framing, false) } else { Up::Head };
    }

    fn run_up(&mut self, rules: &Rules, out: &mut Out) {
        loop {
            if self.raw {
                out.origin.append(&mut self.up_buf);
                return;
            }
            match &mut self.up {
                Up::Head => {
                    let (raw, head) = match next_head(&mut self.up_buf) {
                        Ok(Some(h)) => h,
                        Ok(None) => return,
                        Err(_) => {
                            // Not HTTP simee can read: the origin says what it makes of it.
                            return self.go_raw(out);
                        }
                    };
                    let (Some(method), Some(target)) = (head.first.first(), head.first.get(1)) else {
                        self.up_buf.splice(0..0, raw);
                        return self.go_raw(out);
                    };
                    let version = head.first.get(2).cloned().unwrap_or_else(|| "HTTP/1.1".into());
                    let Ok(f) = framing(&head.headers, false) else {
                        self.up_buf.splice(0..0, raw);
                        return self.go_raw(out);
                    };
                    if self.queue.len() >= MAX_QUEUE {
                        self.up_buf.splice(0..0, raw);
                        return self.go_raw(out);
                    }
                    self.n += 1;
                    let (uri_host, path) = match crate::proxy::split_uri(target) {
                        Some((h, _, p)) => (h, p),
                        None => (String::new(), target.clone()),
                    };
                    let host = crate::capture::header(&head.headers, "host").map_or(uri_host, |h| crate::proxy::split_host(h, 0).0);
                    let req = Request { method, host: &host, target: &path, headers: &head.headers };
                    let Some(rule) = rules.find(&req).cloned() else {
                        out.origin.extend_from_slice(&raw);
                        self.queue.push_back(Slot::Origin { head: method.eq_ignore_ascii_case("HEAD"), rewrite: None });
                        self.up = if matches!(f, Framing::None) { Up::Head } else { Up::Body(f, false) };
                        continue;
                    };
                    let p =
                        Pending { raw, method: method.clone(), target: target.clone(), version, headers: head.headers, framing: f, rule };
                    if p.rule.delay_ms > 0 {
                        out.wait = Some(p.rule.delay());
                        self.pending = Some(p);
                        return;
                    }
                    self.decide(p, rules, out);
                }
                Up::Body(f, dropped) => {
                    let dropped = *dropped;
                    let mut payload = Vec::new();
                    let Ok((used, done)) = body_step(f, &self.up_buf, &mut payload) else {
                        return self.go_raw(out);
                    };
                    let taken: Vec<u8> = self.up_buf.drain(..used).collect();
                    if !dropped {
                        out.origin.extend_from_slice(&taken);
                    }
                    if done {
                        self.up = Up::Head;
                        if dropped {
                            if let Some(Slot::Mock { ready, .. }) = self.queue.back_mut() {
                                *ready = true;
                            }
                            self.flush(out);
                        }
                    } else if self.up_buf.is_empty() {
                        return;
                    }
                }
            }
        }
    }

    fn run_down(&mut self, out: &mut Out) {
        loop {
            if self.raw {
                out.device.append(&mut self.down_buf);
                return;
            }
            match &mut self.down {
                Down::Head => {
                    let Some(Slot::Origin { .. }) = self.queue.front() else {
                        // An answer with no request waiting for one: not simee's to place.
                        if self.down_buf.is_empty() {
                            return;
                        }
                        return self.go_raw(out);
                    };
                    let (raw, head) = match next_head(&mut self.down_buf) {
                        Ok(Some(h)) => h,
                        Ok(None) => return,
                        Err(_) => return self.go_raw(out),
                    };
                    let Some(mut status) = head.first.get(1).and_then(|s| s.parse::<u16>().ok()) else {
                        self.down_buf.splice(0..0, raw);
                        return self.go_raw(out);
                    };
                    if status == 101 {
                        out.device.extend_from_slice(&raw);
                        return self.go_raw(out);
                    }
                    if (100..200).contains(&status) {
                        out.device.extend_from_slice(&raw);
                        continue;
                    }
                    let Some(Slot::Origin { head: head_req, rewrite }) = self.queue.front() else { return };
                    let no_body = *head_req || status == 204 || status == 304;
                    let f = if no_body { Framing::None } else { framing(&head.headers, true).unwrap_or(Framing::UntilClose) };
                    let replace = match rewrite {
                        None => {
                            out.device.extend_from_slice(&raw);
                            false
                        }
                        Some(rw) => {
                            let mut headers = head.headers;
                            rw.head(&mut status, &mut headers);
                            let version = head.first.first().map_or("HTTP/1.1", String::as_str);
                            let first = format!("{version} {status} {}", crate::har::reason(status));
                            match &rw.body {
                                Some(body) => {
                                    headers.push(("content-length".into(), body.len().to_string()));
                                    out.device.extend_from_slice(&head_bytes(&first, &headers));
                                    if !*head_req {
                                        out.device.extend_from_slice(body);
                                    }
                                    true
                                }
                                None => {
                                    out.device.extend_from_slice(&head_bytes(&first, &headers));
                                    false
                                }
                            }
                        }
                    };
                    if matches!(f, Framing::None) {
                        self.queue.pop_front();
                        self.flush(out);
                    } else {
                        self.down = Down::Body(f, replace);
                    }
                }
                Down::Body(f, replaced) => {
                    let replaced = *replaced;
                    let mut payload = Vec::new();
                    let Ok((used, done)) = body_step(f, &self.down_buf, &mut payload) else {
                        return self.go_raw(out);
                    };
                    let taken: Vec<u8> = self.down_buf.drain(..used).collect();
                    if !replaced {
                        out.device.extend_from_slice(&taken);
                    }
                    if done {
                        self.down = Down::Head;
                        self.queue.pop_front();
                        self.flush(out);
                    } else if self.down_buf.is_empty() {
                        return;
                    }
                }
            }
        }
    }
}

impl Mocker for MockH1 {
    fn client(&mut self, data: &[u8], rules: &Rules) -> Out {
        let mut out = Out::default();
        self.up_buf.extend_from_slice(data);
        if self.pending.is_none() {
            self.run_up(rules, &mut out);
        }
        out
    }

    fn resume(&mut self, rules: &Rules) -> Out {
        let mut out = Out::default();
        if let Some(p) = self.pending.take() {
            self.decide(p, rules, &mut out);
        }
        self.run_up(rules, &mut out);
        out
    }

    fn server(&mut self, data: &[u8]) -> Out {
        let mut out = Out::default();
        self.down_buf.extend_from_slice(data);
        self.run_down(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rules(v: serde_json::Value) -> Rules {
        Rules::parse(&v.to_string(), None).expect("rules")
    }

    fn text(b: &[u8]) -> String {
        String::from_utf8_lossy(b).into_owned()
    }

    #[test]
    fn a_mocked_request_never_reaches_the_origin_and_answers_in_order() {
        let r = rules(json!([
            {"id": "teapot", "match": {"path": "/tea"}, "respond": {"status": 404, "headers": [["x-mock", "1"]], "body": "short and stout"}},
        ]));
        let mut m = MockH1::default();
        // Pipelined: /a goes to the origin, /tea (with a body) is answered, /b goes on.
        let out =
            m.client(b"GET /a HTTP/1.1\r\nHost: api.test\r\n\r\nPOST /tea HTTP/1.1\r\nHost: api.test\r\nContent-Length: 4\r\n\r\nmi", &r);
        assert_eq!(text(&out.origin), "GET /a HTTP/1.1\r\nHost: api.test\r\n\r\n");
        assert!(out.device.is_empty(), "the mock waits for /a's answer and its own body");
        assert_eq!(out.marks, [(2, "teapot".to_owned())]);
        let out = m.client(b"lkGET /b HTTP/1.1\r\nHost: api.test\r\n\r\n", &r);
        assert_eq!(text(&out.origin), "GET /b HTTP/1.1\r\nHost: api.test\r\n\r\n", "the body was dropped");
        assert!(out.device.is_empty());
        // /a's answer in two pieces, then the mock goes right after it, then /b's.
        let out = m.server(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\no");
        assert_eq!(text(&out.device), "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\no");
        let out = m.server(b"kHTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nb");
        assert_eq!(
            text(&out.device),
            "kHTTP/1.1 404 Not Found\r\nx-mock: 1\r\ncontent-length: 15\r\n\r\nshort and stoutHTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nb"
        );
    }

    #[test]
    fn a_mock_with_nothing_ahead_answers_at_once_and_expect_continue_is_honoured() {
        let r = rules(json!([{"id": "up", "match": {"method": "PUT"}, "respond": {"status": 201}}]));
        let mut m = MockH1::default();
        let out = m.client(b"PUT /f HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nContent-Length: 3\r\n\r\n", &r);
        assert_eq!(text(&out.device), "HTTP/1.1 100 Continue\r\n\r\n");
        assert!(out.origin.is_empty());
        let out = m.client(b"abc", &r);
        assert_eq!(text(&out.device), "HTTP/1.1 201 Created\r\ncontent-length: 0\r\n\r\n");
    }

    #[test]
    fn delays_hold_the_request_and_rewrites_change_both_ways() {
        let r = rules(json!([
            {"id": "slow", "match": {"path": "/slow"}, "delay_ms": 250,
             "rewrite_request": {"path": "/fast?x=1", "set_headers": [["x-test", "1"]], "remove_headers": ["cookie"]},
             "rewrite_response": {"status": 503, "set_headers": [["retry-after", "3"]], "body": {"down": true}}},
        ]));
        let mut m = MockH1::default();
        let out = m.client(b"GET /slow HTTP/1.1\r\nHost: x\r\nCookie: a=b\r\n\r\nGET /next HTTP/1.1\r\nHost: x\r\n\r\n", &r);
        assert_eq!(out.wait, Some(std::time::Duration::from_millis(250)));
        assert!(out.origin.is_empty(), "nothing goes on while it waits");
        assert!(m.client(b"", &r).origin.is_empty(), "nor when more comes in");
        let out = m.resume(&r);
        assert_eq!(text(&out.origin), "GET /fast?x=1 HTTP/1.1\r\nHost: x\r\nx-test: 1\r\n\r\nGET /next HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(out.marks, [(1, "slow".to_owned())]);
        // The origin's chunked answer is replaced whole; the next one passes untouched.
        let out = m.server(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nETag: 1\r\n\r\n5\r\nhello\r\n0\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n",
        );
        assert_eq!(
            text(&out.device),
            "HTTP/1.1 503 Service Unavailable\r\nETag: 1\r\nretry-after: 3\r\ncontent-type: application/json\r\ncontent-length: 13\r\n\r\n\
             {\"down\":true}HTTP/1.1 204 No Content\r\n\r\n"
        );
    }

    #[test]
    fn upgrades_and_unreadable_heads_pass_the_rest_through() {
        let r = rules(json!([{"id": "all", "respond": {}}]));
        let mut m = MockH1::default();
        let none = rules(json!([]));
        let out = m.client(b"GET /ws HTTP/1.1\r\nUpgrade: websocket\r\n\r\n", &none);
        assert_eq!(text(&out.origin), "GET /ws HTTP/1.1\r\nUpgrade: websocket\r\n\r\n");
        let out = m.server(b"HTTP/1.1 101 Switching Protocols\r\n\r\n\x81\x02hi");
        assert_eq!(out.device, b"HTTP/1.1 101 Switching Protocols\r\n\r\n\x81\x02hi");
        assert_eq!(m.client(b"GET / HTTP/1.1\r\n\r\n", &r).origin, b"GET / HTTP/1.1\r\n\r\n", "frames now, not requests");
        let mut bad = MockH1::default();
        let out = bad.client(b"GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n", &r);
        assert_eq!(out.origin, b"GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n");
        assert!(bad.raw);
    }
}
