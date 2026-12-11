//! WebSocket frames after a `101 Switching Protocols` (RFC 6455, RFC 7692): a decoder per direction
//! that only observes. The relay passes every byte through unchanged, so nothing here can stall
//! or alter it: a frame it can't make sense of ends the decoding of that connection (one `invalid`
//! entry says why) and the relay goes on.
//!
//! Bounded: a header is at most 14 bytes, a message keeps at most `limit` bytes of its payload (the
//! rest is counted, not held, and fed through the inflater so a compressed stream stays in step),
//! a control payload is at most 125 bytes, the frames kept per connection are at most
//! [`MAX_FRAMES`] and `limit` bytes of payload together (the oldest go first), and a deflated
//! message inflates to at most [`MAX_INFLATED`] bytes.

use std::collections::VecDeque;
use std::sync::Arc;

use flate2::{Decompress, FlushDecompress, Status};
use serde::{Deserialize, Serialize};

use crate::capture::{Body, BodyBuf, Budget, header};

/// The most frames kept per connection; past it the oldest are dropped (and counted).
pub const MAX_FRAMES: usize = 1000;
/// The most one deflated message may inflate to before the decoder gives up on the connection.
pub const MAX_INFLATED: u64 = 32 << 20;
/// A control frame's payload limit (RFC 6455 5.5).
const MAX_CONTROL: usize = 125;
/// The inflater's output block.
const BLOCK: usize = 16 * 1024;

/// One frame (a message, once its fragments are joined) as logged.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsFrame {
    /// Milliseconds after the upgrade request started that the frame ended.
    #[serde(default)]
    pub at_ms: u64,
    /// `up` (the device sent it) or `down`.
    #[serde(default)]
    pub dir: String,
    /// `text`, `binary`, `ping`, `pong`, `close`, or `invalid` (the decoder gave up: `error` says why).
    #[serde(default)]
    pub opcode: String,
    /// Payload bytes, unmasked and (when `compressed`) inflated, whether or not they are kept.
    #[serde(default)]
    pub size: u64,
    /// The frames the message came in (1 when it wasn't fragmented).
    #[serde(default)]
    pub fragments: u32,
    /// Whether permessage-deflate compressed it on the wire.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compressed: bool,
    /// A close frame's status code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The payload as kept (a close frame's reason): only in a listing that asks for bodies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    /// The proxy's memory budget was full, so the payload is cut short or not kept (the entry is).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub payload_dropped: bool,
}

impl WsFrame {
    /// Bytes its kept payload holds.
    pub fn held(&self) -> usize {
        self.body.as_ref().map_or(0, Body::held)
    }
}

/// What the `101` response negotiated of permessage-deflate: whether each side resets its
/// compression context after every message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deflate {
    pub client_no_context_takeover: bool,
    pub server_no_context_takeover: bool,
}

/// The permessage-deflate the `101` response's `Sec-WebSocket-Extensions` accepted, if any. The
/// response decides, not the request's offer.
pub fn negotiated(response_headers: &[(String, String)]) -> Option<Deflate> {
    let mut found = None;
    for (name, value) in response_headers {
        if !name.eq_ignore_ascii_case("sec-websocket-extensions") {
            continue;
        }
        for ext in value.split(',') {
            let mut parts = ext.split(';').map(|p| p.trim().to_ascii_lowercase());
            if parts.next().as_deref() != Some("permessage-deflate") {
                continue;
            }
            let params: Vec<String> = parts.collect();
            found = Some(Deflate {
                client_no_context_takeover: params.iter().any(|p| p == "client_no_context_takeover"),
                server_no_context_takeover: params.iter().any(|p| p == "server_no_context_takeover"),
            });
        }
    }
    found
}

/// Whether the upgrade response is a WebSocket's.
pub fn is_websocket(response_headers: &[(String, String)]) -> bool {
    header(response_headers, "upgrade").is_some_and(|u| u.trim().eq_ignore_ascii_case("websocket"))
}

struct Inflater {
    d: Decompress,
    reset_each: bool,
    block: Vec<u8>,
    /// A final block ended the stream and nothing has been read since: the sync tail's stored
    /// block then carries its own header byte.
    fresh: bool,
}

impl Inflater {
    fn new(reset_each: bool) -> Self {
        Inflater { d: Decompress::new(false), reset_each, block: vec![0; BLOCK], fresh: false }
    }

    /// Inflates `input` (`last`: the message's end, with the stripped `00 00 ff ff` tail put
    /// back) into `body`, counting what it made in `made`.
    fn feed(&mut self, input: &[u8], last: bool, body: &mut BodyBuf, made: &mut u64) -> Result<(), &'static str> {
        self.run(input, FlushDecompress::None, body, made)?;
        if last {
            let tail: &[u8] = if self.fresh { &[0, 0, 0, 0xff, 0xff] } else { &[0, 0, 0xff, 0xff] };
            self.run(tail, FlushDecompress::Sync, body, made)?;
            self.fresh = false;
            if self.reset_each {
                self.d.reset(false);
            }
        }
        Ok(())
    }

    fn run(&mut self, mut input: &[u8], flush: FlushDecompress, body: &mut BodyBuf, made: &mut u64) -> Result<(), &'static str> {
        loop {
            let (before_in, before_out) = (self.d.total_in(), self.d.total_out());
            let status = self.d.decompress(input, &mut self.block, flush).map_err(|_| "bad permessage-deflate data")?;
            let used = (self.d.total_in() - before_in) as usize;
            let out = (self.d.total_out() - before_out) as usize;
            input = &input[used.min(input.len())..];
            if used > 0 {
                self.fresh = false;
            }
            body.push(&self.block[..out]);
            *made += out as u64;
            if *made > MAX_INFLATED {
                return Err("a deflated message is too large");
            }
            if status == Status::StreamEnd {
                // A final block (BFINAL) ends the deflate stream; the peer starts a new one.
                self.d.reset(false);
                self.fresh = true;
                if input.is_empty() {
                    return Ok(());
                }
                continue;
            }
            if (used == 0 && out == 0) || (input.is_empty() && out < self.block.len()) {
                return Ok(());
            }
        }
    }
}

struct Frame {
    op: u8,
    fin: bool,
    mask: Option<[u8; 4]>,
    left: u64,
    /// Payload bytes read so far (the mask's phase).
    at: u64,
}

struct Message {
    op: u8,
    compressed: bool,
    body: BodyBuf,
    fragments: u32,
    inflated: u64,
}

/// One direction's decoder.
pub struct Decoder {
    dir: &'static str,
    limit: usize,
    budget: Option<Arc<Budget>>,
    inflater: Option<Inflater>,
    head: Vec<u8>,
    frame: Option<Frame>,
    message: Option<Message>,
    control: Vec<u8>,
    /// A frame since the last entry was masked the wrong way for its direction.
    wrong_mask: bool,
    dead: bool,
}

impl Decoder {
    /// A decoder for the frames `up` (the device's) or down, keeping at most `limit` payload bytes
    /// per message; `deflate` when permessage-deflate was negotiated, with whether this side's
    /// compressor resets after every message.
    pub fn new(up: bool, limit: usize, budget: Option<Arc<Budget>>, deflate: Option<bool>) -> Self {
        Decoder {
            dir: if up { "up" } else { "down" },
            limit,
            budget,
            inflater: deflate.map(Inflater::new),
            head: Vec::with_capacity(14),
            frame: None,
            message: None,
            control: Vec::new(),
            wrong_mask: false,
            dead: false,
        }
    }

    /// Feeds bytes as they came off the wire; `at_ms` stamps the frames that end in them.
    pub fn feed(&mut self, data: &[u8], at_ms: u64, out: &mut Vec<WsFrame>) {
        let mut i = 0;
        while i < data.len() && !self.dead {
            match self.frame.take() {
                None => i += self.header(&data[i..], at_ms, out),
                Some(mut f) => {
                    let n = f.left.min((data.len() - i) as u64) as usize;
                    let mut chunk = data[i..i + n].to_vec();
                    if let Some(m) = f.mask {
                        for (k, b) in chunk.iter_mut().enumerate() {
                            *b ^= m[((f.at + k as u64) % 4) as usize];
                        }
                    }
                    i += n;
                    f.at += n as u64;
                    f.left -= n as u64;
                    let end = f.left == 0;
                    let (op, fin) = (f.op, f.fin);
                    self.frame = (!end).then_some(f);
                    self.payload(op, &chunk, at_ms, out);
                    if end && !self.dead {
                        self.end(op, fin, at_ms, out);
                    }
                }
            }
        }
    }

    /// Takes header bytes from `data`; how many it used.
    fn header(&mut self, data: &[u8], at_ms: u64, out: &mut Vec<WsFrame>) -> usize {
        let mut used = 0;
        let need = |h: &[u8]| match h.get(1) {
            None => 2,
            Some(b) => {
                2 + match b & 0x7f {
                    126 => 2,
                    127 => 8,
                    _ => 0,
                } + if b & 0x80 != 0 { 4 } else { 0 }
            }
        };
        while self.head.len() < need(&self.head) && used < data.len() {
            self.head.push(data[used]);
            used += 1;
        }
        if self.head.len() < need(&self.head) {
            return used;
        }
        let h = std::mem::take(&mut self.head);
        let (op, fin, rsv) = (h[0] & 0x0f, h[0] & 0x80 != 0, h[0] & 0x70);
        let masked = h[1] & 0x80 != 0;
        let (len, at) = match h[1] & 0x7f {
            126 => (u64::from(u16::from_be_bytes([h[2], h[3]])), 4),
            127 => (u64::from_be_bytes([h[2], h[3], h[4], h[5], h[6], h[7], h[8], h[9]]), 10),
            n => (u64::from(n), 2),
        };
        let mask = masked.then(|| [h[at], h[at + 1], h[at + 2], h[at + 3]]);
        // RFC 6455 5.1: a client's frames are masked, a server's are not.
        self.wrong_mask |= masked != (self.dir == "up");
        let control = op >= 8;
        let compressed = rsv & 0x40 != 0;
        let bad = if rsv & 0x30 != 0 || (compressed && (self.inflater.is_none() || control || op == 0)) {
            Some("a reserved bit is set")
        } else if !matches!(op, 0..=2 | 8..=10) {
            Some("a reserved opcode")
        } else if len >> 63 != 0 {
            Some("a frame length with its top bit set")
        } else if control && (len > MAX_CONTROL as u64 || !fin) {
            Some("a control frame over 125 bytes or fragmented")
        } else if op == 0 && self.message.is_none() {
            Some("a continuation with no message to continue")
        } else if (op == 1 || op == 2) && self.message.is_some() {
            Some("a new message inside an unfinished one")
        } else {
            None
        };
        if let Some(why) = bad {
            self.give_up(why, at_ms, out);
            return used;
        }
        if op == 1 || op == 2 {
            self.message =
                Some(Message { op, compressed, body: BodyBuf::budgeted(self.limit, self.budget.clone()), fragments: 0, inflated: 0 });
        }
        if let Some(m) = self.message.as_mut().filter(|_| !control) {
            m.fragments += 1;
        }
        if len == 0 {
            self.end(op, fin, at_ms, out);
        } else {
            self.frame = Some(Frame { op, fin, mask, left: len, at: 0 });
        }
        used
    }

    fn payload(&mut self, op: u8, chunk: &[u8], at_ms: u64, out: &mut Vec<WsFrame>) {
        if op >= 8 {
            self.control.extend_from_slice(chunk);
            return;
        }
        let Some(m) = self.message.as_mut() else { return };
        let result = match (m.compressed, self.inflater.as_mut()) {
            (true, Some(inf)) => inf.feed(chunk, false, &mut m.body, &mut m.inflated),
            _ => {
                m.body.push(chunk);
                Ok(())
            }
        };
        if let Err(why) = result {
            self.give_up(why, at_ms, out);
        }
    }

    /// A frame's last byte arrived.
    fn end(&mut self, op: u8, fin: bool, at_ms: u64, out: &mut Vec<WsFrame>) {
        if op >= 8 {
            let payload = std::mem::take(&mut self.control);
            out.push(self.control_frame(op, &payload, at_ms));
            return;
        }
        if !fin {
            return;
        }
        let Some(mut m) = self.message.take() else { return };
        if m.compressed
            && let Some(inf) = self.inflater.as_mut()
            && let Err(why) = inf.feed(&[], true, &mut m.body, &mut m.inflated)
        {
            self.give_up(why, at_ms, out);
            return;
        }
        let (size, truncated) = (m.body.total(), m.body.total() > m.body.kept() as u64);
        let starved = m.body.starved();
        let body = m.body.finish(&[]).filter(|b| !(starved && b.data.is_empty()));
        let mask_note = self.mask_error();
        let bad_text = m.op == 1 && !truncated && body.as_ref().is_some_and(|b| b.encoding == "base64");
        out.push(WsFrame {
            at_ms,
            dir: self.dir.into(),
            opcode: if m.op == 1 { "text" } else { "binary" }.into(),
            size,
            fragments: m.fragments,
            compressed: m.compressed,
            error: bad_text.then(|| "a text frame that is not valid UTF-8".to_owned()).or(mask_note),
            body,
            payload_dropped: starved,
            ..WsFrame::default()
        });
    }

    /// Takes the note of a frame masked the wrong way, once.
    fn mask_error(&mut self) -> Option<String> {
        std::mem::take(&mut self.wrong_mask)
            .then(|| if self.dir == "up" { "a client frame that isn't masked" } else { "a server frame that is masked" }.to_owned())
    }

    fn control_frame(&mut self, op: u8, payload: &[u8], at_ms: u64) -> WsFrame {
        let mut f = WsFrame { at_ms, dir: self.dir.into(), fragments: 1, ..WsFrame::default() };
        let mut data = payload;
        f.opcode = match op {
            8 => {
                match payload {
                    [] => {}
                    [_] => f.error = Some("a close payload of one byte".into()),
                    [hi, lo, rest @ ..] => {
                        let code = u16::from_be_bytes([*hi, *lo]);
                        f.close_code = Some(code);
                        data = rest;
                        // RFC 6455 7.4: the codes a peer may send, and a UTF-8 reason.
                        if !matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999) {
                            f.error = Some(format!("a close code that may not be sent ({code})"));
                        } else if std::str::from_utf8(rest).is_err() {
                            f.error = Some("a close reason that is not valid UTF-8".into());
                        }
                    }
                }
                "close"
            }
            9 => "ping",
            _ => "pong",
        }
        .into();
        f.error = f.error.take().or_else(|| self.mask_error());
        f.size = data.len() as u64;
        let mut b = BodyBuf::new(MAX_CONTROL);
        b.push(data);
        f.body = b.finish(&[]);
        f
    }

    /// Stops decoding this direction: what follows isn't a frame stream the decoder can follow.
    fn give_up(&mut self, why: &str, at_ms: u64, out: &mut Vec<WsFrame>) {
        self.dead = true;
        self.frame = None;
        self.message = None;
        out.push(WsFrame {
            at_ms,
            dir: self.dir.into(),
            opcode: "invalid".into(),
            error: Some(format!("not decoded past this point ({why})")),
            ..WsFrame::default()
        });
    }
}

/// A connection's two decoders and the frames they kept.
pub struct Session {
    up: Decoder,
    down: Decoder,
    frames: VecDeque<WsFrame>,
    dropped: u64,
    held: usize,
    keep: usize,
    budget: Option<Arc<Budget>>,
}

impl Session {
    /// A session keeping at most `limit` payload bytes per message and in all, taken from `budget`.
    pub fn new(limit: usize, budget: Option<Arc<Budget>>, deflate: Option<Deflate>) -> Self {
        Session {
            up: Decoder::new(true, limit, budget.clone(), deflate.map(|d| d.client_no_context_takeover)),
            down: Decoder::new(false, limit, budget.clone(), deflate.map(|d| d.server_no_context_takeover)),
            frames: VecDeque::new(),
            dropped: 0,
            held: 0,
            keep: limit,
            budget,
        }
    }

    pub fn feed(&mut self, up: bool, data: &[u8], at_ms: u64) {
        let mut out = Vec::new();
        if up { &mut self.up } else { &mut self.down }.feed(data, at_ms, &mut out);
        for f in out {
            let mut f = f;
            // Charged as an HTTP body is: from the proxy's budget, which asks the log to free old
            // bodies first. With no room the payload goes and the entry stays.
            let want = f.held();
            let got = match &self.budget {
                Some(b) if want > 0 => b.take(want),
                _ => want,
            };
            if got < want {
                // A budget that filled between the body's last byte and here.
                if let Some(b) = &self.budget {
                    b.give(got);
                }
                f.body = None;
                f.payload_dropped = true;
            } else {
                self.held += want;
            }
            self.frames.push_back(f);
            while self.frames.len() > MAX_FRAMES || (self.held > self.keep && self.frames.len() > 1) {
                let Some(old) = self.frames.pop_front() else { break };
                self.release(old.held());
                self.dropped += 1;
            }
        }
    }

    fn release(&mut self, n: usize) {
        self.held -= n;
        if let Some(b) = &self.budget {
            b.give(n);
        }
    }

    /// The frames kept and how many older ones were dropped. Their budget goes back: the log
    /// counts the flow they join.
    pub fn take(&mut self) -> (Vec<WsFrame>, u64) {
        let held = self.held;
        self.release(held);
        (std::mem::take(&mut self.frames).into(), self.dropped)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let held = self.held;
        self.release(held);
    }
}

#[cfg(test)]
mod tests {
    use flate2::{Compress, Compression, FlushCompress};

    use super::*;

    const KEY: [u8; 4] = [0x37, 0xfa, 0x21, 0x3d];

    /// One frame's bytes; `mask` masks the payload with [`KEY`].
    fn frame(op: u8, fin: bool, rsv1: bool, mask: bool, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![op | if fin { 0x80 } else { 0 } | if rsv1 { 0x40 } else { 0 }];
        let m = if mask { 0x80 } else { 0 };
        match payload.len() {
            n if n < 126 => out.push(m | n as u8),
            n if n <= 0xffff => out.extend([m | 126, (n >> 8) as u8, n as u8]),
            n => {
                out.push(m | 127);
                out.extend((n as u64).to_be_bytes());
            }
        }
        if mask {
            out.extend(KEY);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ KEY[i % 4]));
        } else {
            out.extend(payload);
        }
        out
    }

    fn decode(up: bool, deflate: Option<bool>, limit: usize, wire: &[u8]) -> Vec<WsFrame> {
        let mut d = Decoder::new(up, limit, None, deflate);
        let mut out = Vec::new();
        d.feed(wire, 7, &mut out);
        out
    }

    fn text(f: &WsFrame) -> &str {
        f.body.as_ref().map_or("", |b| b.data.as_str())
    }

    /// Compresses messages the way a permessage-deflate peer does: raw deflate, a sync flush, the
    /// `00 00 ff ff` tail stripped, the context kept (or not) between messages.
    struct Peer(Compress, bool);

    impl Peer {
        fn new(reset: bool) -> Self {
            Peer(Compress::new(Compression::default(), false), reset)
        }

        fn message(&mut self, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(data.len() + 64);
            self.0.compress_vec(data, &mut out, FlushCompress::Sync).expect("deflate");
            assert!(out.ends_with(&[0, 0, 0xff, 0xff]));
            out.truncate(out.len() - 4);
            if self.1 {
                self.0.reset();
            }
            out
        }
    }

    #[test]
    fn text_binary_ping_pong_and_close_frames() {
        let mut wire = frame(1, true, false, true, b"hello");
        wire.extend(frame(2, true, false, true, &[0, 159, 146, 150]));
        wire.extend(frame(9, true, false, true, b"are you there"));
        wire.extend(frame(10, true, false, false, b"are you there"));
        wire.extend(frame(8, true, false, false, &[&1000u16.to_be_bytes()[..], b"bye"].concat()));
        let got = decode(true, None, 1024, &wire);
        let ops: Vec<&str> = got.iter().map(|f| f.opcode.as_str()).collect();
        assert_eq!(ops, ["text", "binary", "ping", "pong", "close"]);
        assert_eq!((text(&got[0]), got[0].size, got[0].dir.as_str(), got[0].at_ms), ("hello", 5, "up", 7));
        assert_eq!((got[1].body.as_ref().expect("body").encoding.as_str(), got[1].size), ("base64", 4));
        assert_eq!(got[1].body.as_ref().expect("body").bytes(), [0, 159, 146, 150]);
        assert_eq!(text(&got[2]), "are you there");
        assert_eq!((got[4].close_code, text(&got[4])), (Some(1000), "bye"));
    }

    #[test]
    fn masking_goes_both_ways_and_unmasks() {
        let masked = frame(1, true, false, true, b"from the device");
        assert_ne!(&masked[masked.len() - 15..], b"from the device");
        assert_eq!(text(&decode(true, None, 1024, &masked)[0]), "from the device");
        // A server's frames aren't masked; a decoder reads either, whichever way it's fed.
        assert_eq!(text(&decode(false, None, 1024, &frame(1, true, false, false, b"from the origin"))[0]), "from the origin");
        assert_eq!(text(&decode(false, None, 1024, &frame(1, true, false, true, b"masked down"))[0]), "masked down");
        assert_eq!(text(&decode(true, None, 1024, &frame(1, true, false, false, b"bare up"))[0]), "bare up");
    }

    #[test]
    fn fragments_join_and_a_ping_may_sit_between_them() {
        let mut wire = frame(1, false, false, true, b"Fra");
        wire.extend(frame(9, true, false, true, b"mid"));
        wire.extend(frame(0, false, false, true, b"gme"));
        wire.extend(frame(0, true, false, true, b"nts!"));
        let got = decode(true, None, 1024, &wire);
        assert_eq!(got.iter().map(|f| f.opcode.as_str()).collect::<Vec<_>>(), ["ping", "text"]);
        assert_eq!((text(&got[1]), got[1].fragments, got[1].size), ("Fragments!", 3, 10));
    }

    #[test]
    fn a_header_and_payload_split_across_reads_decode_the_same() {
        let mut wire = frame(1, true, false, true, &[b'a'; 300]);
        wire.extend(frame(2, true, false, false, &[7; 70000]));
        let whole = decode(true, None, 1 << 20, &wire);
        let mut d = Decoder::new(true, 1 << 20, None, None);
        let mut piecemeal = Vec::new();
        for b in &wire {
            d.feed(std::slice::from_ref(b), 7, &mut piecemeal);
        }
        assert_eq!(whole.len(), 2);
        assert_eq!(whole, piecemeal);
        assert_eq!((whole[0].size, whole[1].size), (300, 70000));
    }

    #[test]
    fn a_long_payload_keeps_the_limit_and_counts_the_rest() {
        let got = decode(true, None, 16, &frame(1, true, false, true, &[b'x'; 5000]));
        assert_eq!(got[0].size, 5000);
        let body = got[0].body.as_ref().expect("body");
        assert_eq!((body.data.len(), body.truncated, body.size), (16, true, 5000));
        assert!(got[0].error.is_none(), "a cut text frame isn't called invalid UTF-8");
    }

    #[test]
    fn a_zero_length_frame_and_an_empty_close() {
        let mut wire = frame(1, true, false, true, b"");
        wire.extend(frame(8, true, false, false, b""));
        let got = decode(true, None, 16, &wire);
        assert_eq!((got[0].opcode.as_str(), got[0].size, got[0].body.is_none()), ("text", 0, true));
        assert_eq!((got[1].opcode.as_str(), got[1].close_code), ("close", None));
    }

    #[test]
    fn invalid_utf8_in_a_text_frame_is_kept_as_base64_and_flagged() {
        let got = decode(false, None, 64, &frame(1, true, false, false, &[b'o', b'k', 0xff, 0xfe]));
        assert_eq!(got[0].error.as_deref(), Some("a text frame that is not valid UTF-8"));
        assert_eq!(got[0].body.as_ref().expect("body").bytes(), [b'o', b'k', 0xff, 0xfe]);
    }

    /// Hostile frames end the decoding with one `invalid` entry, never a panic, and decode nothing
    /// after.
    #[test]
    fn hostile_frames_end_the_decoding() {
        let huge = {
            let mut f = vec![0x82, 127];
            f.extend(u64::MAX.to_be_bytes());
            f
        };
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("a control frame over 125 bytes", frame(9, true, false, true, &[0; 126])),
            ("fragmented", frame(9, false, false, true, b"x")),
            ("a control frame over 125 bytes", frame(8, true, false, false, &[0; 200])),
            ("top bit", huge),
            ("reserved bit", vec![0xb1, 0]),
            ("reserved opcode", frame(3, true, false, true, b"x")),
            ("reserved opcode", frame(11, true, false, true, b"x")),
            ("continuation with no message", frame(0, true, false, true, b"x")),
            ("a new message inside", [frame(1, false, false, true, b"a"), frame(1, true, false, true, b"b")].concat()),
            ("reserved bit", frame(1, true, true, true, b"deflated, but never negotiated")),
        ];
        for (why, wire) in cases {
            let mut wire = wire;
            wire.extend(frame(1, true, false, true, b"after"));
            let got = decode(true, None, 1024, &wire);
            let last = got.last().expect("an entry");
            assert_eq!(last.opcode, "invalid", "{why}: {got:?}");
            assert!(last.error.as_deref().is_some_and(|e| e.contains(why)), "{why}: {last:?}");
            assert!(got.iter().all(|f| text(f) != "after"), "{why}: decoded past the violation");
            assert_eq!(got.iter().filter(|f| f.opcode == "invalid").count(), 1, "{why}");
        }
    }

    /// An oversize length costs nothing until its bytes come: it streams, keeping the limit.
    #[test]
    fn an_oversize_length_is_streamed_not_allocated() {
        let mut d = Decoder::new(true, 8, None, None);
        let mut out = Vec::new();
        let mut head = vec![0x82, 127];
        head.extend((1u64 << 40).to_be_bytes());
        d.feed(&head, 0, &mut out);
        for _ in 0..64 {
            d.feed(&[1; 4096], 0, &mut out);
        }
        assert!(out.is_empty());
        assert!(d.message.as_ref().is_some_and(|m| m.body.kept() == 8 && m.body.total() == 64 * 4096));
    }

    #[test]
    fn garbage_never_panics() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for round in 0..300 {
            let wire: Vec<u8> = (0..round * 3 + 2)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            for (up, deflate) in [(true, None), (false, Some(false)), (true, Some(true))] {
                let mut d = Decoder::new(up, 32, None, deflate);
                let mut out = Vec::new();
                for chunk in wire.chunks(7) {
                    d.feed(chunk, 0, &mut out);
                }
            }
        }
    }

    #[test]
    fn deflated_messages_with_context_takeover() {
        let mut peer = Peer::new(false);
        let first = peer.message(b"{\"type\":\"tick\",\"n\":1}");
        let second = peer.message(b"{\"type\":\"tick\",\"n\":2}");
        // The second leans on the first's window: it is shorter, and only a decoder that kept its
        // context inflates it.
        assert!(second.len() < first.len());
        let mut wire = frame(1, true, true, true, &first);
        wire.extend(frame(1, true, true, true, &second));
        let got = decode(true, Some(false), 1024, &wire);
        assert_eq!((text(&got[0]), got[0].compressed), ("{\"type\":\"tick\",\"n\":1}", true));
        assert_eq!(text(&got[1]), "{\"type\":\"tick\",\"n\":2}");
        assert_eq!(got[1].size, 21);
    }

    #[test]
    fn deflated_messages_without_context_takeover() {
        let mut peer = Peer::new(true);
        let (first, second) = (peer.message(b"the same words twice"), peer.message(b"the same words twice"));
        assert_eq!(first, second, "each message stands alone");
        let mut wire = frame(2, true, true, false, &first);
        wire.extend(frame(2, true, true, false, &second));
        let got = decode(false, Some(true), 1024, &wire);
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|f| f.body.as_ref().expect("body").bytes() == b"the same words twice"));
    }

    #[test]
    fn a_deflated_message_in_fragments_and_a_stored_one_between() {
        let mut peer = Peer::new(false);
        let msg = peer.message(b"fragmented and compressed, over three frames");
        let (a, rest) = msg.split_at(5);
        let (b, c) = rest.split_at(7);
        let mut wire = frame(1, false, true, true, a);
        wire.extend(frame(10, true, false, true, b""));
        wire.extend(frame(0, false, false, true, b));
        wire.extend(frame(0, true, false, true, c));
        // An uncompressed message (RSV1 clear) between compressed ones is allowed.
        wire.extend(frame(1, true, false, true, b"plain"));
        let got = decode(true, Some(false), 1024, &wire);
        assert_eq!(got.iter().map(|f| f.opcode.as_str()).collect::<Vec<_>>(), ["pong", "text", "text"]);
        assert_eq!((text(&got[1]), got[1].fragments), ("fragmented and compressed, over three frames", 3));
        assert_eq!((text(&got[2]), got[2].compressed), ("plain", false));
    }

    #[test]
    fn bad_deflate_data_ends_the_decoding() {
        let got = decode(true, Some(false), 1024, &frame(1, true, true, true, &[0xff, 0xff, 0xff, 0xff, 0xff]));
        assert_eq!(got.last().expect("entry").opcode, "invalid");
    }

    /// A deflate bomb inflates only to the limit kept and the cap counted, then stops the decoding.
    #[test]
    fn a_deflate_bomb_is_bounded() {
        let mut peer = Peer::new(false);
        let bomb = peer.message(&vec![0u8; 40 << 20]);
        assert!(bomb.len() < 200_000, "{}", bomb.len());
        let got = decode(true, Some(false), 64, &frame(2, true, true, true, &bomb));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].opcode, "invalid");
        assert!(got[0].error.as_deref().is_some_and(|e| e.contains("too large")), "{:?}", got[0]);
    }

    #[test]
    fn extensions_come_from_the_response() {
        let h = |v: &str| vec![("Sec-WebSocket-Extensions".to_owned(), v.to_owned())];
        assert_eq!(negotiated(&[]), None);
        assert_eq!(negotiated(&h("x-webkit-deflate-frame")), None);
        assert_eq!(
            negotiated(&h("permessage-deflate")),
            Some(Deflate { client_no_context_takeover: false, server_no_context_takeover: false })
        );
        assert_eq!(
            negotiated(&h("foo, Permessage-Deflate; server_no_context_takeover; client_max_window_bits=15")),
            Some(Deflate { client_no_context_takeover: false, server_no_context_takeover: true })
        );
        assert_eq!(
            negotiated(&h("permessage-deflate; client_no_context_takeover")),
            Some(Deflate { client_no_context_takeover: true, server_no_context_takeover: false })
        );
    }

    #[test]
    fn a_session_keeps_the_newest_frames_within_its_limit() {
        let budget = Budget::new(1 << 20);
        let mut s = Session::new(100, Some(budget.clone()), None);
        for i in 0..10u8 {
            s.feed(true, &frame(1, true, false, true, &[b'a' + i; 40]), u64::from(i));
        }
        assert!(budget.used() <= 100 + 40, "{}", budget.used());
        let (frames, dropped) = s.take();
        assert_eq!(budget.used(), 0, "the log counts them from here");
        assert!(frames.len() <= 3 && dropped >= 7, "{} kept, {dropped} dropped", frames.len());
        assert_eq!(frames.last().expect("newest").at_ms, 9);
        assert_eq!(frames.len() as u64 + dropped, 10);
    }

    #[test]
    fn a_session_gives_its_budget_back_when_dropped() {
        let budget = Budget::new(1 << 20);
        let mut s = Session::new(1000, Some(budget.clone()), None);
        s.feed(false, &frame(1, true, false, false, b"held"), 0);
        assert_eq!(budget.used(), 4);
        drop(s);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn frames_masked_the_wrong_way_are_flagged() {
        let up = decode(true, None, 64, &frame(1, true, false, false, b"bare"));
        assert_eq!(up[0].error.as_deref(), Some("a client frame that isn't masked"));
        let down = decode(false, None, 64, &[frame(9, true, false, true, b"p"), frame(1, true, false, true, b"t")].concat());
        assert!(down.iter().all(|f| f.error.as_deref() == Some("a server frame that is masked")), "{down:?}");
        let fine = decode(true, None, 64, &frame(1, true, false, true, b"ok"));
        assert_eq!(fine[0].error, None);
    }

    #[test]
    fn close_codes_and_reasons_are_validated() {
        let close =
            |code: u16, reason: &[u8]| decode(false, None, 64, &frame(8, true, false, false, &[&code.to_be_bytes()[..], reason].concat()));
        assert_eq!(close(1000, b"bye")[0].error, None);
        assert_eq!(close(4001, b"")[0].error, None);
        for code in [0u16, 999, 1004, 1005, 1006, 1015, 1016, 2999, 5000] {
            assert!(close(code, b"")[0].error.as_deref().is_some_and(|e| e.contains("close code")), "{code}");
        }
        assert!(close(1000, &[0xff, 0xfe])[0].error.as_deref().is_some_and(|e| e.contains("reason")));
    }

    /// A message whose last deflate block is final (BFINAL) ends that deflate stream; the next
    /// message must still come out, not empty.
    #[test]
    fn a_final_deflate_block_does_not_blank_later_messages() {
        let mut c = Compress::new(Compression::default(), false);
        let mut finished = Vec::with_capacity(256);
        c.compress_vec(b"first, ended with BFINAL", &mut finished, FlushCompress::Finish).expect("finish");
        let mut peer = Peer::new(false);
        let second = peer.message(b"second message");
        let mut wire = frame(1, true, true, true, &finished);
        wire.extend(frame(1, true, true, true, &second));
        let got = decode(true, Some(false), 1024, &wire);
        assert_eq!(got.iter().map(text).collect::<Vec<_>>(), ["first, ended with BFINAL", "second message"]);
    }

    /// With no room in the budget a frame keeps its entry and loses its payload; room that frees
    /// again keeps later payloads.
    #[test]
    fn a_full_budget_drops_payloads_and_keeps_entries() {
        let budget = Budget::new(10);
        let mut s = Session::new(1000, Some(budget.clone()), None);
        s.feed(true, &frame(1, true, false, true, b"12345678"), 0);
        s.feed(true, &frame(1, true, false, true, b"abcdefgh"), 1);
        s.feed(true, &frame(1, true, false, true, b"ijklmnop"), 2);
        assert_eq!(budget.used(), 10);
        let (frames, _) = s.take();
        assert_eq!(frames.len(), 3);
        assert!(frames[0].body.is_some() && !frames[0].payload_dropped);
        // Cut to the 2 bytes of room, then none.
        assert_eq!((frames[1].body.as_ref().map(|b| b.data.as_str()), frames[1].payload_dropped), (Some("ab"), true));
        assert!(frames[2].body.is_none() && frames[2].payload_dropped);
        assert_eq!((frames[1].size, frames[2].size), (8, 8));
        assert_eq!(budget.used(), 0);
    }

    /// Long-lived sockets can't hold the proxy's budget against HTTP bodies: what they keep is
    /// capped and charged like a body, and a body that finds the budget spent still gets room
    /// once the sockets have used what they may.
    #[test]
    fn open_sockets_leave_room_for_http_bodies() {
        let budget = Budget::new(1000);
        let mut sockets: Vec<Session> = (0..8).map(|_| Session::new(100, Some(budget.clone()), None)).collect();
        for s in &mut sockets {
            for i in 0..50u8 {
                s.feed(false, &frame(2, true, false, false, &[i; 60]), u64::from(i));
            }
        }
        assert!(budget.used() <= 1000, "{}", budget.used());
        let mut http = BodyBuf::budgeted(1000, Some(budget.clone()));
        http.push(&[1; 200]);
        assert!(http.kept() > 0 || budget.used() == budget.max(), "sockets hold at most their caps ({} used)", budget.used());
        assert!(sockets.iter().all(|s| s.held <= 100));
    }

    #[test]
    fn a_zero_limit_keeps_the_entries_and_no_payloads() {
        let got = decode(true, None, 0, &frame(1, true, false, true, b"secret"));
        assert_eq!((got[0].opcode.as_str(), got[0].size), ("text", 6));
        assert_eq!(got[0].held(), 0);
    }
}
