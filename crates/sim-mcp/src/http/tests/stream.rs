//! `/stream.avcc`: the device view's live video, over real loopback sockets, from a fake encoder.

use std::sync::atomic::AtomicBool;

use sim_api::video::{AccessUnit, Next};
use sim_recording::avcc_stream::{Envelope, Reader};

use super::*;
use crate::backend::Video;

/// An encoder that never stops: an IDR, then deltas of `size` bytes every `every`. Says it was
/// dropped (its subscription released) through `gone`.
struct Endless {
    n: u64,
    size: usize,
    every: Duration,
    gone: Arc<AtomicBool>,
}

impl Video for Endless {
    fn next(&mut self, _: Duration) -> Next {
        std::thread::sleep(self.every);
        let key = self.n.is_multiple_of(30);
        let mut data = Vec::new();
        if key {
            data.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0xab, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        }
        data.extend_from_slice(&[0, 0, 0, 1, if key { 0x65 } else { 0x41 }]);
        data.resize(data.len() + self.size, 0x5a);
        let unit =
            AccessUnit { data, pts: Duration::from_millis(self.n * 33), keyframe: key, heartbeat: false, encode_time: Duration::ZERO };
        self.n += 1;
        Next::Unit(Arc::new(unit))
    }

    fn lost(&mut self) -> bool {
        false
    }

    fn request_keyframe(&self) {}
}

impl Drop for Endless {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::SeqCst);
    }
}

/// A rig whose backend streams [`Endless`] video of `size`-byte units, with a token on the MCP
/// endpoint; the devices it was asked for, and the flag the last feed sets when dropped.
fn streaming(scratch: &Scratch, size: usize, every: Duration) -> (Rig, String, Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
    streaming_with_stall(scratch, size, every, viewer::STALL)
}

/// `streaming`, with a viewer's write allowed to block for `stall` before it is dropped.
fn streaming_with_stall(
    scratch: &Scratch,
    size: usize,
    every: Duration,
    stall: Duration,
) -> (Rig, String, Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
    let path = scratch.0.join("state/mcp-token");
    let rig = Rig::with(|c| {
        c.no_auth = false;
        c.token_file = Some(path.clone());
        c.limits.stall = stall;
        // A revoked token ends its stream at the next check: soon, here.
        c.limits.recheck = Duration::from_millis(20);
    });
    let token = std::fs::read_to_string(&path).expect("token").trim().to_owned();
    rig.fake.answer("screen", Ok(json!({"width": 1080, "height": 2400})));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let gone = Arc::new(AtomicBool::new(false));
    let (log, flag) = (asked.clone(), gone.clone());
    *rig.fake.video.lock().expect("video") = Some(Box::new(move |device: &str| {
        log.lock().expect("asked").push(device.to_owned());
        flag.store(false, Ordering::SeqCst);
        Ok(Box::new(Endless { n: 0, size, every, gone: flag.clone() }) as Box<dyn Video>)
    }));
    (rig, token, asked, gone)
}

/// Opens the view of `device` as a client with `token` would: the stream URL it is given.
fn view_url(rig: &Rig, token: &str, device: &str) -> String {
    let mut client = rig.client();
    client.token = Some(token.to_owned());
    let response = client.call("tools/call", modern(json!({"name": "device_view", "arguments": {"device": device}}), false));
    let url = response["result"]["structuredContent"]["stream"]["url"].as_str().unwrap_or_else(|| panic!("no stream url: {response}"));
    url.to_owned()
}

/// Sends a GET for `target` (path and query) with `extra` headers and returns the socket with its
/// response head read: status and headers (lowercased names).
fn get(addr: SocketAddr, target: &str, extra: &str) -> (TcpStream, u16, Vec<(String, String)>) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    write!(stream, "GET {target} HTTP/1.1\r\nHost: {addr}\r\n{extra}\r\n").expect("request");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(stream.read(&mut byte).expect("head"), 1, "the head ended early: {}", String::from_utf8_lossy(&head));
        head.push(byte[0]);
    }
    let text = String::from_utf8(head).expect("head is text");
    let mut lines = text.lines();
    let status = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok()).expect("status");
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned())).collect();
    (stream, status, headers)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

fn path_of(url: &str) -> &str {
    &url[url.find("/stream.avcc").expect("path")..]
}

#[test]
fn device_view_over_http_gives_a_stream_url_and_the_view_may_reach_its_origin() {
    let scratch = Scratch::new("stream-view");
    let (rig, token, _, _) = streaming(&scratch, 16, Duration::from_millis(5));
    let origin = format!("http://{}", rig.running.addr());
    let url = view_url(&rig, &token, "phone");
    assert!(url.starts_with(&format!("{origin}/stream.avcc?t=")), "{url}");
    let mut client = rig.client();
    client.token = Some(token);
    let read = client.call("resources/read", modern(json!({"uri": crate::app::URI}), false));
    assert_eq!(read["result"]["contents"][0]["_meta"]["ui"]["csp"]["connectDomains"], json!([origin]), "{read}");
}

#[test]
fn a_ticket_streams_its_device_to_any_origin_config_and_idr_first_in_order() {
    let scratch = Scratch::new("stream-order");
    let (rig, token, asked, gone) = streaming(&scratch, 64, Duration::from_millis(2));
    let url = view_url(&rig, &token, "phone");
    // No bearer token, and the sandboxed frame's own origin: the ticket is the credential.
    let (mut stream, status, headers) = get(rig.running.addr(), path_of(&url), "Origin: https://sandbox.example\r\n");
    assert_eq!(status, 200, "{headers:?}");
    assert_eq!(header(&headers, "content-type"), Some(sim_recording::avcc_stream::CONTENT_TYPE));
    assert_eq!(header(&headers, "access-control-allow-origin"), Some("*"));
    assert_eq!(header(&headers, "cache-control"), Some("no-store"));
    let mut reader = Reader::new();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    while got.len() < 12 {
        let n = stream.read(&mut buf).expect("body");
        assert!(n > 0, "the stream ended after {got:?}");
        reader.feed(&buf[..n]);
        while let Some(e) = reader.envelope().expect("envelope") {
            got.push(e);
        }
    }
    assert!(matches!(got[0], Envelope::Config(_)), "{:?}", got[0]);
    let times: Vec<(u64, bool)> = got[1..]
        .iter()
        .filter_map(|e| match e {
            Envelope::Frame { pts_us, key, .. } => Some((*pts_us, *key)),
            _ => None,
        })
        .collect();
    assert!(times[0].1, "the first frame is an IDR: {times:?}");
    assert!(times.windows(2).all(|w| w[0].0 < w[1].0), "in order: {times:?}");
    assert_eq!(*asked.lock().expect("asked"), vec!["phone".to_owned()]);
    drop(stream);
    // The viewer left: its feed is released and its place freed.
    let deadline = Instant::now() + WAIT;
    while !gone.load(Ordering::SeqCst) || rig.running.shared.viewer.active() > 0 {
        assert!(Instant::now() < deadline, "the stream outlived its viewer");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_stream_without_a_live_ticket_is_refused() {
    let scratch = Scratch::new("stream-refused");
    let (rig, token, asked, _) = streaming(&scratch, 16, Duration::from_millis(5));
    let addr = rig.running.addr();
    for target in ["/stream.avcc", "/stream.avcc?t=00112233445566778899aabbccddeeff", "/stream.avcc?t=not-hex"] {
        let (_, status, headers) = get(addr, target, &format!("Authorization: Bearer {token}\r\n"));
        assert_eq!(status, 403, "{target}: {headers:?}");
        assert_eq!(header(&headers, "access-control-allow-origin"), Some("*"));
    }
    let raw = raw_exchange(addr, format!("POST /stream.avcc HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\n\r\n").as_bytes(), WAIT);
    assert!(raw.starts_with("HTTP/1.1 405"), "{raw}");
    // A browser's private-network preflight is answered.
    let raw = raw_exchange(addr, format!("OPTIONS /stream.avcc HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(), WAIT);
    assert!(raw.starts_with("HTTP/1.1 204") && raw.contains("Access-Control-Allow-Private-Network: true"), "{raw}");
    // A name that isn't loopback is refused on a loopback bind (DNS rebinding), ticket or not.
    let url = view_url(&rig, &token, "phone");
    let raw = raw_exchange(addr, format!("GET {} HTTP/1.1\r\nHost: rebind.example\r\n\r\n", path_of(&url)).as_bytes(), WAIT);
    assert!(raw.starts_with("HTTP/1.1 403"), "{raw}");
    assert!(asked.lock().expect("asked").is_empty(), "no refused request reached the encoder");
}

/// Rotates the rig's token file, which revokes `token`.
fn revoke(scratch: &Scratch) {
    std::fs::write(scratch.0.join("state/mcp-token"), "a-rotated-token-0123456789-abcdefghij\n").expect("rewrite");
}

#[test]
fn a_ticket_does_not_outlive_the_token_that_minted_it() {
    let scratch = Scratch::new("stream-revoked");
    let (rig, token, asked, _) = streaming(&scratch, 16, Duration::from_millis(5));
    let url = view_url(&rig, &token, "phone");
    revoke(&scratch);
    let (_, status, _) = get(rig.running.addr(), path_of(&url), "");
    assert_eq!(status, 403, "a revoked token's ticket opens nothing");
    assert!(asked.lock().expect("asked").is_empty(), "and never reached the encoder");
}

#[test]
fn an_open_stream_ends_when_its_token_is_revoked() {
    let scratch = Scratch::new("stream-revoked-open");
    let (rig, token, _, gone) = streaming(&scratch, 16, Duration::from_millis(5));
    let url = view_url(&rig, &token, "phone");
    let (mut stream, status, _) = get(rig.running.addr(), path_of(&url), "");
    assert_eq!(status, 200);
    revoke(&scratch);
    // A stream that is still running keeps sending: read until it ends or the deadline passes.
    let deadline = Instant::now() + WAIT;
    let mut reader = Reader::new();
    let mut last = None;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let n = stream.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        reader.feed(&buf[..n]);
        while let Some(e) = reader.envelope().expect("envelope") {
            last = Some(e);
        }
    }
    assert!(matches!(&last, Some(Envelope::End(why)) if why.contains("no longer valid")), "the stream outlived its token: {last:?}");
    assert!(gone.load(Ordering::SeqCst), "its feed was released");
}

/// Its token goes while the encoder starts: the viewer still gets its 200, and why there is nothing after it.
#[test]
fn a_stream_that_ends_before_it_begins_says_why() {
    let scratch = Scratch::new("stream-revoked-start");
    let (rig, token, _, gone) = streaming(&scratch, 16, Duration::from_millis(5));
    let (state, flag) = (scratch.0.join("state/mcp-token"), gone);
    *rig.fake.video.lock().expect("video") = Some(Box::new(move |_: &str| {
        std::fs::write(&state, "a-rotated-token-0123456789-abcdefghij\n").expect("rewrite");
        // Past the next check of the token.
        std::thread::sleep(Duration::from_millis(60));
        Ok(Box::new(Endless { n: 0, size: 16, every: Duration::from_millis(5), gone: flag.clone() }) as Box<dyn Video>)
    }));
    let url = view_url(&rig, &token, "phone");
    let (mut stream, status, _) = get(rig.running.addr(), path_of(&url), "");
    assert_eq!(status, 200);
    let mut body = Vec::new();
    stream.read_to_end(&mut body).expect("read");
    let mut reader = Reader::new();
    reader.feed(&body);
    let first = reader.envelope().expect("envelope");
    assert!(matches!(&first, Some(Envelope::End(why)) if why.contains("no longer valid")), "{first:?}");
}

#[test]
fn a_backend_with_no_video_is_a_503_that_says_why() {
    let scratch = Scratch::new("stream-none");
    let (rig, token, _, _) = streaming(&scratch, 16, Duration::from_millis(5));
    *rig.fake.video.lock().expect("video") = None;
    let url = view_url(&rig, &token, "phone");
    let addr = rig.running.addr();
    let raw = raw_exchange(addr, format!("GET {} HTTP/1.1\r\nHost: {addr}\r\n\r\n", path_of(&url)).as_bytes(), WAIT);
    assert!(raw.starts_with("HTTP/1.1 503") && raw.contains("no live video"), "{raw}");
}

#[test]
fn a_viewer_that_stops_reading_is_dropped() {
    let scratch = Scratch::new("stream-slow");
    // 256 KB a unit as fast as it can: the socket's buffers fill within a few units.
    let stall = Duration::from_millis(200);
    let (rig, token, _, gone) = streaming_with_stall(&scratch, 256 << 10, Duration::from_millis(1), stall);
    let url = view_url(&rig, &token, "phone");
    let (stream, status, _) = get(rig.running.addr(), path_of(&url), "");
    assert_eq!(status, 200);
    // Never read again; the server gives up on the write after the stall limit.
    let deadline = Instant::now() + stall + WAIT;
    while !gone.load(Ordering::SeqCst) || rig.running.shared.viewer.active() > 0 {
        assert!(Instant::now() < deadline, "a viewer that stopped reading was never dropped");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
}
