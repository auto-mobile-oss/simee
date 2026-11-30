//! Watches an HTTP/2 connection the proxy relays frame for frame: both TLS ends negotiated `h2`,
//! so the frames pass through unchanged and this reads them on the way. Each stream is one
//! exchange: its request HEADERS and DATA from the device, its response HEADERS and DATA from the
//! origin. Both directions' header blocks go through their own HPACK decoder, so the dynamic
//! tables stay in step with the peers'. A malformed frame or block stops the watching, never the
//! relay.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use crate::capture::{Budget, Exchange, Watcher};
use crate::hpack::Decoder;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const PUSH_PROMISE: u8 = 5;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY: u8 = 0x20;

/// The most a header block (with its CONTINUATIONs) may hold before the watcher gives up.
const MAX_BLOCK: usize = 1 << 20;
/// The largest frame the watcher buffers whole (the default most is 16 KiB; a peer may allow up
/// to 16 MiB); past it the watcher gives up rather than hold it.
const MAX_FRAME: usize = 1 << 20;
/// Streams watched at once on one connection; a stream opened past it isn't logged (each is
/// counted in `skipped`).
pub const MAX_STREAMS: usize = 256;

/// One direction's reader: what's buffered of its next frame, its HPACK decoder, and a header
/// block waiting for CONTINUATION frames.
#[derive(Default)]
struct Reader {
    buf: Vec<u8>,
    preface_left: usize,
    hpack: Decoder,
    /// (stream, block so far, END_STREAM on its HEADERS, the promised stream of a PUSH_PROMISE).
    pending: Option<(u32, Vec<u8>, bool, Option<u32>)>,
}

/// A decoded header block's pieces.
struct Block {
    pseudo: Vec<(String, String)>,
    fields: Vec<(String, String)>,
}

fn split(fields: Vec<(String, String)>) -> Block {
    let (pseudo, fields) = fields.into_iter().partition(|(n, _)| n.starts_with(':'));
    Block { pseudo, fields }
}

fn pseudo<'a>(b: &'a Block, name: &str) -> Option<&'a str> {
    b.pseudo.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

/// Strips a frame's padding (and a HEADERS frame's priority fields) off its payload.
fn unpad(payload: &[u8], flags: u8, priority: bool) -> Result<&[u8], &'static str> {
    let mut p = payload;
    let pad = if flags & PADDED != 0 {
        let (&n, rest) = p.split_first().ok_or("short padded frame")?;
        p = rest;
        usize::from(n)
    } else {
        0
    };
    if priority && flags & PRIORITY != 0 {
        p = p.get(5..).ok_or("short priority fields")?;
    }
    p.get(..p.len().checked_sub(pad).ok_or("padding past the frame")?).ok_or("padding past the frame")
}

/// The HTTP/2 watcher for one connection.
pub struct H2 {
    limit: usize,
    budget: Option<Arc<Budget>>,
    client: Reader,
    server: Reader,
    streams: HashMap<u32, Exchange>,
    /// Streams opened while [`MAX_STREAMS`] were open, not watched.
    pub skipped: u64,
    stopped: Option<&'static str>,
    /// Mock rules' marks for streams not seen yet.
    marks: HashMap<u32, crate::capture::Marks>,
}

impl H2 {
    /// A watcher that keeps at most `limit` bytes of each body.
    pub fn new(limit: usize) -> Self {
        H2 {
            limit,
            budget: None,
            client: Reader { preface_left: PREFACE.len(), ..Reader::default() },
            server: Reader::default(),
            streams: HashMap::new(),
            skipped: 0,
            stopped: None,
            marks: HashMap::new(),
        }
    }

    /// The same, its bodies' bytes taken from the proxy's `budget`.
    pub fn with_budget(mut self, budget: Arc<Budget>) -> Self {
        self.budget = Some(budget);
        self
    }

    fn stop(&mut self, why: &'static str) {
        self.stopped = Some(why);
        for x in self.streams.values_mut() {
            x.error.get_or_insert_with(|| format!("not captured past this point ({why})"));
        }
    }

    fn feed(&mut self, from_client: bool, data: &[u8], now: Instant, done: &mut Vec<Exchange>) -> Result<(), &'static str> {
        let reader = if from_client { &mut self.client } else { &mut self.server };
        let mut data = data;
        if reader.preface_left > 0 {
            let n = reader.preface_left.min(data.len());
            let at = PREFACE.len() - reader.preface_left;
            if data[..n] != PREFACE[at..at + n] {
                return Err("no HTTP/2 preface");
            }
            reader.preface_left -= n;
            data = &data[n..];
        }
        reader.buf.extend_from_slice(data);
        loop {
            let reader = if from_client { &mut self.client } else { &mut self.server };
            if reader.buf.len() < 9 {
                return Ok(());
            }
            let len = (usize::from(reader.buf[0]) << 16) | (usize::from(reader.buf[1]) << 8) | usize::from(reader.buf[2]);
            if len > MAX_FRAME {
                reader.buf = Vec::new();
                return Err("a frame larger than 1 MiB");
            }
            if reader.buf.len() < 9 + len {
                return Ok(());
            }
            let frame: Vec<u8> = reader.buf.drain(..9 + len).collect();
            let (kind, flags) = (frame[3], frame[4]);
            let stream = u32::from_be_bytes([frame[5], frame[6], frame[7], frame[8]]) & 0x7fff_ffff;
            self.frame(from_client, kind, flags, stream, &frame[9..], now, done)?;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &mut self,
        from_client: bool,
        kind: u8,
        flags: u8,
        stream: u32,
        payload: &[u8],
        now: Instant,
        done: &mut Vec<Exchange>,
    ) -> Result<(), &'static str> {
        let reader = if from_client { &mut self.client } else { &mut self.server };
        if reader.pending.is_some() && kind != CONTINUATION {
            return Err("a frame inside a header block");
        }
        match kind {
            HEADERS | PUSH_PROMISE => {
                let mut block = unpad(payload, flags, kind == HEADERS)?;
                let promised = if kind == PUSH_PROMISE {
                    let id = block.get(..4).ok_or("short PUSH_PROMISE")?;
                    let id = u32::from_be_bytes([id[0], id[1], id[2], id[3]]) & 0x7fff_ffff;
                    block = &block[4..];
                    Some(id)
                } else {
                    None
                };
                let end_stream = kind == HEADERS && flags & END_STREAM != 0;
                if flags & END_HEADERS != 0 {
                    let fields = reader.hpack.decode(block).map_err(|e| e.0)?;
                    self.headers(from_client, stream, split(fields), end_stream, promised, now, done);
                } else {
                    reader.pending = Some((stream, block.to_vec(), end_stream, promised));
                }
            }
            CONTINUATION => {
                let Some((s, mut block, end_stream, promised)) = reader.pending.take() else {
                    return Err("CONTINUATION without a header block");
                };
                if s != stream {
                    return Err("CONTINUATION on another stream");
                }
                block.extend_from_slice(payload);
                if block.len() > MAX_BLOCK {
                    return Err("header block too large");
                }
                if flags & END_HEADERS != 0 {
                    let fields = reader.hpack.decode(&block).map_err(|e| e.0)?;
                    self.headers(from_client, stream, split(fields), end_stream, promised, now, done);
                } else {
                    reader.pending = Some((s, block, end_stream, promised));
                }
            }
            DATA => {
                let body = unpad(payload, flags, false)?;
                if let Some(x) = self.streams.get_mut(&stream) {
                    if from_client {
                        x.bytes_up += payload.len() as u64;
                        x.request_body.push(body);
                    } else {
                        x.bytes_down += payload.len() as u64;
                        x.response_body.push(body);
                    }
                }
                if flags & END_STREAM != 0 && !from_client {
                    done.extend(self.streams.remove(&stream));
                }
            }
            RST_STREAM => {
                let code = payload.get(..4).map_or(0, |c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
                if let Some(mut x) = self.streams.remove(&stream) {
                    let who = if from_client { "the app" } else { "the server" };
                    x.error = Some(format!("stream reset by {who} ({})", reset_name(code)));
                    done.push(x);
                }
            }
            // SETTINGS, PING, GOAWAY, WINDOW_UPDATE, PRIORITY: connection housekeeping.
            _ => {}
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn headers(
        &mut self,
        from_client: bool,
        stream: u32,
        block: Block,
        end_stream: bool,
        promised: Option<u32>,
        now: Instant,
        done: &mut Vec<Exchange>,
    ) {
        // A pushed response's request, promised by the server.
        let (stream, from_client) = match promised {
            Some(id) => (id, true),
            None => (stream, from_client),
        };
        if from_client {
            let full = self.streams.len() >= MAX_STREAMS;
            match self.streams.get_mut(&stream) {
                // Request trailers, kept while the list stays within the header list limit.
                Some(x) => {
                    if crate::hpack::list_size(&x.request_headers) + crate::hpack::list_size(&block.fields) <= crate::hpack::MAX_LIST {
                        x.add_request_headers(block.fields);
                    }
                }
                None if full => self.skipped += 1,
                None => {
                    let scheme = pseudo(&block, ":scheme").unwrap_or("https");
                    let scheme = if scheme == "http" { "http" } else { "https" };
                    let mut x = Exchange::budgeted("h2", scheme, self.limit, self.budget.as_ref(), now);
                    x.method = pseudo(&block, ":method").unwrap_or("GET").to_owned();
                    x.path = pseudo(&block, ":path").unwrap_or("/").to_owned();
                    x.authority = pseudo(&block, ":authority").map(|a| crate::proxy::split_host(a, 0).0).unwrap_or_default();
                    x.set_request_headers(block.fields);
                    if let Some(m) = self.marks.remove(&stream) {
                        m.apply(&mut x);
                    }
                    self.streams.insert(stream, x);
                }
            }
            return;
        }
        let Some(x) = self.streams.get_mut(&stream) else { return };
        match pseudo(&block, ":status").and_then(|s| s.parse::<u16>().ok()) {
            // Informational: the final head follows.
            Some(s) if (100..200).contains(&s) => return,
            Some(s) => {
                x.status = Some(s);
                x.responded = Some(now);
                x.set_response_headers(block.fields);
            }
            // Trailers.
            None => {
                if crate::hpack::list_size(&x.response_headers) + crate::hpack::list_size(&block.fields) <= crate::hpack::MAX_LIST {
                    x.add_response_headers(block.fields);
                }
            }
        }
        if end_stream {
            done.extend(self.streams.remove(&stream));
        }
    }
}

/// An RST_STREAM error code's name (RFC 9113 7).
fn reset_name(code: u32) -> String {
    const NAMES: [&str; 14] = [
        "NO_ERROR",
        "PROTOCOL_ERROR",
        "INTERNAL_ERROR",
        "FLOW_CONTROL_ERROR",
        "SETTINGS_TIMEOUT",
        "STREAM_CLOSED",
        "FRAME_SIZE_ERROR",
        "REFUSED_STREAM",
        "CANCEL",
        "COMPRESSION_ERROR",
        "CONNECT_ERROR",
        "ENHANCE_YOUR_CALM",
        "INADEQUATE_SECURITY",
        "HTTP_1_1_REQUIRED",
    ];
    NAMES.get(code as usize).map_or_else(|| format!("error {code}"), |n| (*n).to_owned())
}

impl Watcher for H2 {
    fn mark(&mut self, key: u32, mark: crate::capture::Mark) {
        match self.streams.get_mut(&key) {
            Some(x) => mark.apply(x),
            None if self.marks.len() < MAX_STREAMS => {
                self.marks.entry(key).or_default().add(mark);
            }
            None => {}
        }
    }

    fn client(&mut self, data: &[u8], now: Instant) -> Vec<Exchange> {
        let mut done = Vec::new();
        if self.stopped.is_none()
            && let Err(why) = self.feed(true, data, now, &mut done)
        {
            self.stop(why);
        }
        done
    }

    fn server(&mut self, data: &[u8], now: Instant) -> Vec<Exchange> {
        let mut done = Vec::new();
        if self.stopped.is_none()
            && let Err(why) = self.feed(false, data, now, &mut done)
        {
            self.stop(why);
        }
        done
    }

    fn close(&mut self, _now: Instant) -> Vec<Exchange> {
        let mut out: Vec<(u32, Exchange)> = self.streams.drain().collect();
        out.sort_by_key(|(id, _)| *id);
        out.into_iter()
            .map(|(_, mut x)| {
                if x.error.is_none() {
                    x.error = Some(
                        if x.status.is_some() { "the connection closed mid-response" } else { "the connection closed before the response" }
                            .into(),
                    );
                }
                x
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A frame: its header and payload.
    pub(crate) fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
        let len = payload.len();
        let mut f = vec![(len >> 16) as u8, (len >> 8) as u8, len as u8, kind, flags];
        f.extend_from_slice(&stream.to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    /// A header block of literal fields without indexing (no Huffman), which any decoder reads.
    pub(crate) fn block(fields: &[(&str, &str)]) -> Vec<u8> {
        let mut b = Vec::new();
        for (n, v) in fields {
            b.push(0x00);
            b.push(n.len() as u8);
            b.extend_from_slice(n.as_bytes());
            b.push(v.len() as u8);
            b.extend_from_slice(v.as_bytes());
        }
        b
    }

    #[test]
    fn streams_become_exchanges_with_headers_bodies_and_resets() {
        let mut w = H2::new(1024);
        let now = Instant::now();
        let mut client = PREFACE.to_vec();
        client.extend(frame(4, 0, 0, &[])); // SETTINGS
        let req = block(&[
            (":method", "POST"),
            (":scheme", "https"),
            (":authority", "api.test:443"),
            (":path", "/v1/items?q=1"),
            ("content-type", "application/json"),
        ]);
        // The request head split over HEADERS and CONTINUATION, padded.
        let mut padded = vec![2u8];
        padded.extend_from_slice(&req[..10]);
        padded.extend_from_slice(&[0, 0]);
        client.extend(frame(HEADERS, PADDED, 1, &padded));
        client.extend(frame(CONTINUATION, END_HEADERS, 1, &req[10..]));
        client.extend(frame(DATA, END_STREAM, 1, br#"{"name":"x"}"#));
        client.extend(frame(
            HEADERS,
            END_HEADERS | END_STREAM,
            3,
            &block(&[(":method", "GET"), (":path", "/gone"), (":authority", "api.test")]),
        ));
        // Fed a byte at a time: frames are reassembled.
        for b in &client {
            assert!(w.client(std::slice::from_ref(b), now).is_empty());
        }
        let mut server = frame(4, 0, 0, &[]);
        server.extend(frame(HEADERS, END_HEADERS, 1, &block(&[(":status", "103"), ("link", "</a.css>")])));
        server.extend(frame(HEADERS, END_HEADERS, 1, &block(&[(":status", "201"), ("content-type", "application/json")])));
        server.extend(frame(DATA, 0, 1, b"{\"id\":"));
        server.extend(frame(DATA, END_STREAM, 1, b"7}"));
        server.extend(frame(RST_STREAM, 0, 3, &8u32.to_be_bytes()));
        let done = w.server(&server, now);
        assert_eq!(done.len(), 2);
        let ok = &done[0];
        assert_eq!(
            (ok.method.as_str(), ok.authority.as_str(), ok.path.as_str(), ok.status, ok.protocol),
            ("POST", "api.test", "/v1/items?q=1", Some(201), "h2")
        );
        assert_eq!(ok.request_headers, [("content-type".to_owned(), "application/json".to_owned())]);
        assert_eq!(ok.request_body.clone().finish(&[]).expect("req").data, r#"{"name":"x"}"#);
        assert_eq!(ok.response_body.clone().finish(&[]).expect("resp").data, r#"{"id":7}"#);
        assert_eq!(done[1].error.as_deref(), Some("stream reset by the server (CANCEL)"));
        assert!(w.close(now).is_empty());
    }

    #[test]
    fn open_streams_end_at_close_and_bad_frames_stop_watching() {
        let mut w = H2::new(16);
        let now = Instant::now();
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &block(&[(":method", "GET"), (":path", "/slow")])));
        w.client(&c, now);
        let done = w.close(now);
        assert_eq!(done[0].error.as_deref(), Some("the connection closed before the response"));
        let mut bad = H2::new(16);
        bad.client(b"GET / HTTP/1.1\r\n\r\n", now);
        assert_eq!(bad.stopped, Some("no HTTP/2 preface"));
        let mut broken = H2::new(16);
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS, 1, &[0xbe]));
        broken.client(&c, now);
        assert_eq!(broken.stopped, Some("index past the table"));
        let mut interleaved = H2::new(16);
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, 0, 1, &block(&[(":method", "GET")])));
        c.extend(frame(DATA, 0, 1, b"x"));
        interleaved.client(&c, now);
        assert_eq!(interleaved.stopped, Some("a frame inside a header block"));
    }

    /// The decoded header lists of open streams are held against the proxy's budget too: a
    /// connection's streams can't hold more of them than it has, and they go back with the streams.
    #[test]
    fn open_streams_header_lists_count_against_the_budget() {
        let pad = "p".repeat(100);
        let names = ["x-a", "x-b", "x-c", "x-d", "x-e"];
        let mut fields = vec![(":method", "GET"), (":path", "/")];
        fields.extend(names.iter().map(|n| (*n, pad.as_str())));
        // The pseudo-headers are the exchange's own fields; the list is what the rest make.
        let one: usize = names.iter().map(|n| n.len() + pad.len() + 32).sum();
        let budget = Budget::new(3 * one + 100);
        let mut w = H2::new(16).with_budget(budget.clone());
        let now = Instant::now();
        let mut c = PREFACE.to_vec();
        for i in 0..40u32 {
            c.extend(frame(HEADERS, END_HEADERS, 2 * i + 1, &block(&fields)));
        }
        w.client(&c, now);
        assert_eq!((w.stopped, w.streams.len()), (None, 40));
        assert_eq!(budget.used(), 3 * one, "three streams' lists fit; the others' were not kept");
        let kept = w.streams.values().filter(|x| !x.request_headers.is_empty()).count();
        assert_eq!(kept, 3);
        let done = w.close(now);
        assert_eq!(done.len(), 40);
        assert!(done.iter().all(|x| x.method == "GET" && x.path == "/"), "a stream without its list still has its request line");
        drop(done);
        assert_eq!(budget.used(), 0, "the lists go back with the exchanges");
    }

    /// Many streams uploading at once are held to the proxy's budget, streams past the most
    /// watched aren't kept, and a frame too large to buffer stops the watching.
    #[test]
    fn open_streams_count_against_the_budget_and_are_capped() {
        let budget = Budget::new(64);
        let mut w = H2::new(1024).with_budget(budget.clone());
        let now = Instant::now();
        let mut c = PREFACE.to_vec();
        for i in 0..(MAX_STREAMS as u32 + 4) {
            let id = 2 * i + 1;
            c.extend(frame(HEADERS, END_HEADERS, id, &block(&[(":method", "POST"), (":path", "/up")])));
            c.extend(frame(DATA, 0, id, &[b'x'; 16]));
        }
        w.client(&c, now);
        assert_eq!((w.streams.len(), w.skipped), (MAX_STREAMS, 4));
        assert_eq!(budget.used(), 64, "four streams' worth kept, the rest only counted");
        let kept: usize = w.streams.values().map(|x| x.request_body.kept()).sum();
        let counted: u64 = w.streams.values().map(|x| x.request_body.total()).sum();
        assert_eq!((kept, counted), (64, 16 * MAX_STREAMS as u64));
        drop(w.close(now));
        assert_eq!(budget.used(), 0, "closed streams give their bytes back");
        let mut big = H2::new(16);
        let mut c = PREFACE.to_vec();
        c.extend_from_slice(&[0x20, 0, 0, DATA, 0, 0, 0, 0, 1]);
        big.client(&c, now);
        assert_eq!(big.stopped, Some("a frame larger than 1 MiB"));
    }
}
