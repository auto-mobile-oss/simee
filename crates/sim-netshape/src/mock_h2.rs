//! Mock rules on an HTTP/2 connection (#708). Frames are relayed whole, and every header block
//! in either direction is decoded and sent on re-encoded as literals ([`crate::hpack::encode`]),
//! so a block simee drops, changes or makes leaves no peer's dynamic table out of step.
//!
//! - A stream a rule answers is never opened at the origin (stream ids may skip): simee sends the
//!   device its HEADERS and DATA, drops the device's DATA for it and gives that flow-control
//!   credit back itself. The device's connection-level WINDOW_UPDATE frames are reduced by what simee
//!   sent, so the origin's view of the device's window stays its own.
//! - A rule's delay on an answered stream holds that stream only; on a forwarded one it holds the
//!   device's frames to the origin (a later stream can't be opened first).
//! - A response rewrite changes the status and fields; one that replaces the body ends the stream
//!   to the device with the new body and drops (and acknowledges to the origin) the origin's.
//!
//! - Nothing simee makes reaches the device before the origin's first frame: a server's preface
//!   (its SETTINGS) must come first (RFC 9113 §3.4), and curl and Safari give up on a connection
//!   whose first frame is anything else (#1811). An answer ready earlier waits for it.
//!
//! - A hold whose app went away (#1824) ends there: a held request whose stream the device
//!   resets never reaches the origin (the frames waiting behind it are read ahead for that); a
//!   held response's stream the device resets is reset at the origin as it always is. The
//!   registry hears of it through [`Source::reset`]; a release that came first wins, and the
//!   request goes on with the reset behind it. A GOAWAY from the device ends nothing: its
//!   last-stream-id is about the origin's streams (RFC 9113 §6.8), so a held request waits on
//!   and the GOAWAY goes to the origin behind it.
//!
//! Not covered: the device's connection window is assumed large enough for the origin's DATA in
//! flight plus a mock's (apps' HTTP/2 stacks open it to megabytes); a mock body sent while the
//! origin fills the window could overrun a peer that keeps the 64 KiB default.

use crate::breakpoint::{Pause, RespBp, Source, Stage};
use crate::hpack::{Decoder, Field};
use crate::mock::{Mocker, Out, Request, Rewrite, Rule, Rules};
use std::collections::HashMap;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const PRIORITY: u8 = 2;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PUSH_PROMISE: u8 = 5;
#[cfg(test)]
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY_FLAG: u8 = 0x20;

/// The largest frame simee sends: the least every peer must accept.
const CHUNK: usize = 16 * 1024;
/// The largest frame read (the most SETTINGS_MAX_FRAME_SIZE allows).
const MAX_FRAME: usize = (1 << 24) - 1;
/// The most a header block may hold.
const MAX_BLOCK: usize = 1 << 20;

/// A frame: its header and payload.
pub(crate) fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut f = vec![(len >> 16) as u8, (len >> 8) as u8, len as u8, kind, flags];
    f.extend_from_slice(&(stream & 0x7fff_ffff).to_be_bytes());
    f.extend_from_slice(payload);
    f
}

fn window_update(stream: u32, n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    // An increment is at most 2^31 - 1: a larger credit goes in more than one.
    let mut left = n;
    while left > 0 {
        let step = left.min(0x7fff_ffff);
        out.extend(frame(WINDOW_UPDATE, 0, stream, &(step as u32).to_be_bytes()));
        left -= step;
    }
    out
}

/// A header block as HEADERS (or PUSH_PROMISE, its promised stream first) and CONTINUATION frames.
fn block_frames(kind: u8, stream: u32, promised: Option<u32>, fields: &[Field], end_stream: bool) -> Vec<u8> {
    let mut block = Vec::new();
    if let Some(p) = promised {
        block.extend_from_slice(&(p & 0x7fff_ffff).to_be_bytes());
    }
    block.extend(crate::hpack::encode(fields));
    let mut out = Vec::new();
    let mut chunks = block.chunks(CHUNK).peekable();
    let mut first = true;
    if block.is_empty() {
        return frame(kind, END_HEADERS | if end_stream { END_STREAM } else { 0 }, stream, &[]);
    }
    while let Some(c) = chunks.next() {
        let last = chunks.peek().is_none();
        let mut flags = if last { END_HEADERS } else { 0 };
        if first && end_stream {
            flags |= END_STREAM;
        }
        out.extend(frame(if first { kind } else { CONTINUATION }, flags, stream, c));
        first = false;
    }
    out
}

/// A body as DATA frames, the last ending the stream.
fn data_frames(stream: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunks = body.chunks(CHUNK).peekable();
    while let Some(c) = chunks.next() {
        out.extend(frame(DATA, if chunks.peek().is_none() { END_STREAM } else { 0 }, stream, c));
    }
    out
}

/// A response's header list: `:status` first, then the fields with their names lowercased (as
/// HTTP/2 requires).
fn response_fields(status: u16, headers: &[(String, String)]) -> Vec<Field> {
    let mut fields = vec![(":status".to_owned(), status.to_string())];
    fields.extend(headers.iter().map(|(n, v)| (n.to_ascii_lowercase(), v.clone())));
    fields
}

/// A whole response: HEADERS (with the length) and the body, unless `head_only`.
fn response_frames(stream: u32, status: u16, headers: &[(String, String)], body: &[u8], head_only: bool) -> Vec<u8> {
    let mut h = headers.to_vec();
    h.push(("content-length".into(), body.len().to_string()));
    let fields = response_fields(status, &h);
    let empty = head_only || body.is_empty();
    let mut out = block_frames(HEADERS, stream, None, &fields, empty);
    if !empty {
        out.extend(data_frames(stream, body));
    }
    out
}

/// Strips a frame's padding (and a HEADERS frame's priority fields) off its payload.
fn unpad(payload: &[u8], flags: u8, priority: bool) -> Option<&[u8]> {
    let mut p = payload;
    let pad = if flags & PADDED != 0 {
        let (&n, rest) = p.split_first()?;
        p = rest;
        usize::from(n)
    } else {
        0
    };
    if priority && flags & PRIORITY_FLAG != 0 {
        p = p.get(5..)?;
    }
    p.get(..p.len().checked_sub(pad)?)
}

/// A whole frame read.
struct Frame {
    kind: u8,
    flags: u8,
    stream: u32,
    payload: Vec<u8>,
}

/// A header block: waiting for CONTINUATIONs (`block` the bytes so far), or complete and decoded
/// (`fields`).
#[derive(Debug)]
struct Block {
    /// HEADERS or PUSH_PROMISE.
    kind: u8,
    stream: u32,
    end_stream: bool,
    /// A PUSH_PROMISE's promised stream.
    promised: Option<u32>,
    block: Vec<u8>,
    fields: Vec<Field>,
}

/// One direction's frame reader.
#[derive(Default)]
struct Dir {
    buf: Vec<u8>,
    preface_left: usize,
    hpack: Decoder,
    /// A header block waiting for CONTINUATIONs.
    pending: Option<Block>,
}

impl Dir {
    /// The next whole frame.
    fn next(&mut self) -> Result<Option<Frame>, &'static str> {
        if self.buf.len() < 9 {
            return Ok(None);
        }
        let len = (usize::from(self.buf[0]) << 16) | (usize::from(self.buf[1]) << 8) | usize::from(self.buf[2]);
        if len > MAX_FRAME {
            return Err("a frame larger than HTTP/2 allows");
        }
        if self.buf.len() < 9 + len {
            return Ok(None);
        }
        let f: Vec<u8> = self.buf.drain(..9 + len).collect();
        let stream = u32::from_be_bytes([f[5], f[6], f[7], f[8]]) & 0x7fff_ffff;
        Ok(Some(Frame { kind: f[3], flags: f[4], stream, payload: f[9..].to_vec() }))
    }

    /// The (kind, stream) of each whole frame waiting in the buffer, without reading them.
    fn ahead(&self) -> impl Iterator<Item = (u8, u32)> + '_ {
        let mut at = 0;
        std::iter::from_fn(move || {
            let h = self.buf.get(at..at + 9)?;
            let len = (usize::from(h[0]) << 16) | (usize::from(h[1]) << 8) | usize::from(h[2]);
            if self.buf.len() < at + 9 + len {
                return None;
            }
            at += 9 + len;
            Some((h[3], u32::from_be_bytes([h[5], h[6], h[7], h[8]]) & 0x7fff_ffff))
        })
    }

    /// Adds a HEADERS, PUSH_PROMISE or CONTINUATION frame; the whole block when it is complete.
    fn block(&mut self, kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Result<Option<Block>, &'static str> {
        let mut b = if kind == CONTINUATION {
            let Some(mut b) = self.pending.take() else { return Err("CONTINUATION without a header block") };
            if b.stream != stream {
                return Err("CONTINUATION on another stream");
            }
            b.block.extend_from_slice(payload);
            b
        } else {
            let mut frag = unpad(payload, flags, kind == HEADERS).ok_or("a frame's padding is past its end")?;
            let promised = if kind == PUSH_PROMISE {
                let id = frag.get(..4).ok_or("short PUSH_PROMISE")?;
                let id = u32::from_be_bytes([id[0], id[1], id[2], id[3]]) & 0x7fff_ffff;
                frag = &frag[4..];
                Some(id)
            } else {
                None
            };
            let end_stream = kind == HEADERS && flags & END_STREAM != 0;
            Block { kind, stream, end_stream, promised, block: frag.to_vec(), fields: Vec::new() }
        };
        if b.block.len() > MAX_BLOCK {
            return Err("header block too large");
        }
        if flags & END_HEADERS == 0 {
            self.pending = Some(b);
            return Ok(None);
        }
        b.fields = self.hpack.decode(&b.block).map_err(|e| e.0)?;
        Ok(Some(b))
    }
}

/// What simee does with one stream beyond relaying it.
#[derive(Debug, Default)]
struct Stream {
    /// simee answers it; the origin never hears of it.
    mocked: bool,
    /// The answer waiting for its delay, and its body's length.
    later: Option<(Vec<u8>, u64)>,
    /// The answer went out.
    answered: bool,
    /// The device ended its side.
    up_done: bool,
    /// A `HEAD` request.
    head: bool,
    rewrite: Option<Rewrite>,
    /// The origin's body is being dropped: a rewrite replaced it.
    replaced: bool,
    /// The breakpoint that holds its response (#709), until it has.
    bp: Option<RespBp>,
    /// The response a breakpoint holds, and what came after its head.
    held: Option<HeldDown>,
}

/// A response held by a breakpoint: its head, and the origin's later frames for the stream, which
/// wait in order behind it while the other streams go on.
#[derive(Debug)]
struct HeldDown {
    head: Block,
    events: Vec<Event>,
}

#[derive(Debug)]
enum Event {
    Frame { kind: u8, flags: u8, payload: Vec<u8> },
    Block(Block),
}

/// A request a breakpoint holds: the device's frames after it wait in `up.buf`.
struct HeldReq {
    stream: u32,
    end_stream: bool,
    fields: Vec<Field>,
}

/// The HTTP/2 mocker for one connection.
pub(crate) struct MockH2 {
    up: Dir,
    down: Dir,
    streams: HashMap<u32, Stream>,
    /// The highest stream the device has opened.
    last: u32,
    /// Body bytes simee sent the device that its connection-level WINDOW_UPDATE frames will count.
    debt: u64,
    /// Frames for the origin held while a rule's delay runs.
    held: Option<Vec<u8>>,
    failed: bool,
    /// Breakpoints (#709), as they were when the connection opened.
    bps: Source,
    /// The request a breakpoint holds: the device's frames are not read further meanwhile, so no
    /// later stream opens at the origin first (stream ids only go up).
    hold: Option<HeldReq>,
    /// The origin's first frame (its preface) has gone to the device.
    down_open: bool,
    /// Bytes simee made for the device before that, sent right after it.
    early: Vec<u8>,
}

impl Default for MockH2 {
    fn default() -> Self {
        MockH2 {
            up: Dir { preface_left: PREFACE.len(), ..Dir::default() },
            down: Dir::default(),
            streams: HashMap::new(),
            last: 0,
            debt: 0,
            held: None,
            failed: false,
            bps: Source::default(),
            hold: None,
            down_open: false,
            early: Vec::new(),
        }
    }
}

fn pseudo<'a>(fields: &'a [Field], name: &str) -> Option<&'a str> {
    fields.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

impl MockH2 {
    /// A mocker for a connection that meets `bps` too.
    pub fn with_breakpoints(bps: impl Into<Source>) -> Self {
        MockH2 { bps: bps.into(), ..MockH2::default() }
    }

    /// Holds what `out` has for the device until the origin's preface has gone first.
    fn gate(&mut self, mut out: Out) -> Out {
        if !self.down_open {
            self.early.append(&mut out.device);
        }
        out
    }

    fn fail(&mut self, why: &'static str, out: &mut Out) {
        self.failed = true;
        out.fail = Some(why);
    }

    /// Forgets a stream once nothing more is owed on it.
    fn tidy(&mut self, stream: u32) {
        if self.streams.get(&stream).is_some_and(|s| s.mocked && s.answered && s.up_done) {
            self.streams.remove(&stream);
        }
    }

    fn run_up(&mut self, rules: &Rules, out: &mut Out) {
        if self.up.preface_left > 0 {
            let n = self.up.preface_left.min(self.up.buf.len());
            let at = PREFACE.len() - self.up.preface_left;
            if self.up.buf[..n] != PREFACE[at..at + n] {
                return self.fail("no HTTP/2 preface", out);
            }
            out.origin.extend(self.up.buf.drain(..n));
            self.up.preface_left -= n;
            if self.up.preface_left > 0 {
                return;
            }
        }
        loop {
            while self.held.is_none() && self.hold.is_none() && !self.failed {
                let f = match self.up.next() {
                    Ok(Some(f)) => f,
                    Ok(None) => return,
                    Err(e) => return self.fail(e, out),
                };
                self.up_frame(f.kind, f.flags, f.stream, &f.payload, rules, out);
            }
            if self.failed || !self.drop_abandoned_hold() {
                return;
            }
        }
    }

    /// The held request's app gave up on it when what waits behind it resets its stream (#1824):
    /// it goes nowhere, and the device's frames are read on. Returns whether it did: not when a
    /// release came first, since the request then goes on and the reset follows it.
    fn drop_abandoned_hold(&mut self) -> bool {
        let Some(stream) = self.hold.as_ref().map(|h| h.stream) else { return false };
        if !self.up.ahead().any(|(kind, s)| kind == RST_STREAM && s == stream) || !self.bps.reset(Stage::Request, stream) {
            return false;
        }
        self.drop_held_request(stream);
        true
    }

    /// Forgets the held request on `stream`, which the origin never heard of: the device's frames
    /// for it are dropped (their credit given back) as for an answered stream, until it is reset.
    fn drop_held_request(&mut self, stream: u32) {
        if let Some(h) = self.hold.take_if(|h| h.stream == stream) {
            self.streams.insert(stream, Stream { mocked: true, answered: true, up_done: h.end_stream, ..Stream::default() });
        }
    }

    fn up_frame(&mut self, kind: u8, flags: u8, stream: u32, payload: &[u8], rules: &Rules, out: &mut Out) {
        if self.up.pending.is_some() && kind != CONTINUATION {
            return self.fail("a frame inside a header block", out);
        }
        let mocked = self.streams.get(&stream).is_some_and(|s| s.mocked);
        match kind {
            HEADERS | PUSH_PROMISE | CONTINUATION => match self.up.block(kind, flags, stream, payload) {
                Ok(Some(b)) => self.request(b.stream, b.end_stream, b.fields, rules, out),
                Ok(None) => {}
                Err(e) => self.fail(e, out),
            },
            DATA if mocked => {
                // Dropped, and its credit given back so the device's window doesn't shrink.
                let n = payload.len() as u64;
                out.device.extend(window_update(0, n));
                let st = self.streams.get_mut(&stream);
                if flags & END_STREAM != 0 {
                    if let Some(st) = st {
                        st.up_done = true;
                    }
                    self.tidy(stream);
                } else {
                    out.device.extend(window_update(stream, n));
                }
            }
            WINDOW_UPDATE if stream == 0 => {
                let inc = payload.get(..4).map_or(0, |c| u64::from(u32::from_be_bytes([c[0], c[1], c[2], c[3]]) & 0x7fff_ffff));
                let take = inc.min(self.debt);
                self.debt -= take;
                if inc > take {
                    out.origin.extend(window_update(0, inc - take));
                }
            }
            RST_STREAM if mocked => {
                if let Some(st) = self.streams.remove(&stream)
                    && let Some((_, len)) = st.later
                {
                    // Its answer will never go: the device won't count it.
                    self.debt = self.debt.saturating_sub(len);
                }
            }
            WINDOW_UPDATE | PRIORITY if mocked => {}
            _ => {
                if kind == RST_STREAM && self.streams.remove(&stream).is_some_and(|st| st.held.is_some()) {
                    // The app gave up on a response a breakpoint holds.
                    self.bps.reset(Stage::Response, stream);
                }
                out.origin.extend(frame(kind, flags, stream, payload));
            }
        }
    }

    /// A complete request header block from the device on `stream`.
    fn request(&mut self, stream: u32, end_stream: bool, fields: Vec<Field>, rules: &Rules, out: &mut Out) {
        if stream <= self.last {
            // Trailers.
            match self.streams.get_mut(&stream) {
                Some(st) if st.mocked => {
                    st.up_done |= end_stream;
                    self.tidy(stream);
                }
                _ => out.origin.extend(block_frames(HEADERS, stream, None, &fields, end_stream)),
            }
            return;
        }
        self.last = stream;
        let (pseudo_fields, regular): (Vec<Field>, Vec<Field>) = fields.iter().cloned().partition(|(n, _)| n.starts_with(':'));
        let method = pseudo(&pseudo_fields, ":method").unwrap_or("GET").to_owned();
        let target = pseudo(&pseudo_fields, ":path").unwrap_or("/").to_owned();
        let host = pseudo(&pseudo_fields, ":authority")
            .or_else(|| crate::capture::header(&regular, "host"))
            .map(|a| crate::proxy::split_host(a, 0).0)
            .unwrap_or_default();
        let req = Request { method: &method, host: &host, target: &target, headers: &regular };
        // A breakpoint holds the request where it is, for the caller to edit.
        if let Some(b) = self.bps.find(Stage::Request, &req) {
            out.pauses.push(Pause {
                key: stream,
                stage: Stage::Request,
                breakpoint: b.id.clone(),
                timeout: b.timeout(),
                host: host.clone(),
                method: method.clone(),
                target: target.clone(),
                headers: regular.clone(),
                status: None,
                response_headers: Vec::new(),
                blocking: false,
            });
            self.hold = Some(HeldReq { stream, end_stream, fields });
            return;
        }
        self.dispatch(stream, end_stream, fields, None, rules, out);
    }

    /// Decides a request: answered, rewritten or sent on. `forced` is the rule a breakpoint's
    /// edit made, which decides it instead of the mock rules.
    fn dispatch(&mut self, stream: u32, end_stream: bool, mut fields: Vec<Field>, forced: Option<Rule>, rules: &Rules, out: &mut Out) {
        let (pseudo_fields, regular): (Vec<Field>, Vec<Field>) = fields.iter().cloned().partition(|(n, _)| n.starts_with(':'));
        let method = pseudo(&pseudo_fields, ":method").unwrap_or("GET").to_owned();
        let target = pseudo(&pseudo_fields, ":path").unwrap_or("/").to_owned();
        let host = pseudo(&pseudo_fields, ":authority")
            .or_else(|| crate::capture::header(&regular, "host"))
            .map(|a| crate::proxy::split_host(a, 0).0)
            .unwrap_or_default();
        let req = Request { method: &method, host: &host, target: &target, headers: &regular };
        let head = method.eq_ignore_ascii_case("HEAD");
        let bp = self.bps.find(Stage::Response, &req).map(|b| RespBp::new(&b, &host, &method, &target, &regular));
        let found = forced.or_else(|| rules.find(&req).cloned());
        let Some(rule) = found else {
            if bp.is_some() {
                self.streams.insert(stream, Stream { head, bp, ..Stream::default() });
            }
            out.origin.extend(block_frames(HEADERS, stream, None, &fields, end_stream));
            return;
        };
        out.marks.push((stream, rule.id.clone()));
        if rule.respond.is_some() {
            let a = rules.answer(&rule);
            let frames = response_frames(stream, a.status, &a.headers, &a.body, head);
            let len = if head { 0 } else { a.body.len() as u64 };
            self.debt += len;
            let mut st = Stream { mocked: true, up_done: end_stream, head, ..Stream::default() };
            if rule.delay_ms > 0 {
                st.later = Some((frames, len));
                out.later.push((rule.delay(), stream));
            } else {
                st.answered = true;
                out.device.extend(frames);
            }
            self.streams.insert(stream, st);
            self.tidy(stream);
            return;
        }
        if let Some(rw) = &rule.rewrite_request {
            let mut path = target.clone();
            let mut regular = regular;
            crate::mock::rewrite_request(rw, &mut path, &mut regular);
            fields = pseudo_fields
                .into_iter()
                .map(|(n, v)| if n == ":path" { (n, path.clone()) } else { (n, v) })
                .chain(regular.into_iter().map(|(n, v)| (n.to_ascii_lowercase(), v)))
                .collect();
        }
        let rewrite = Rewrite::of(rules, &rule);
        if rewrite.is_some() || bp.is_some() {
            self.streams.insert(stream, Stream { rewrite, head, bp, ..Stream::default() });
        }
        let frames = block_frames(HEADERS, stream, None, &fields, end_stream);
        if rule.delay_ms > 0 {
            self.held = Some(frames);
            out.wait = Some(rule.delay());
        } else {
            out.origin.extend(frames);
        }
    }

    fn run_down(&mut self, out: &mut Out) {
        while !self.failed {
            let Frame { kind, flags, stream, payload } = match self.down.next() {
                Ok(Some(f)) => f,
                Ok(None) => return,
                Err(e) => return self.fail(e, out),
            };
            if self.down.pending.is_some() && kind != CONTINUATION {
                return self.fail("a frame inside a header block", out);
            }
            // What the origin sends on a stream a breakpoint holds waits, in order, behind its head.
            let held = self.streams.get(&stream).is_some_and(|s| s.held.is_some());
            match kind {
                HEADERS | PUSH_PROMISE | CONTINUATION => match self.down.block(kind, flags, stream, &payload) {
                    Ok(Some(b)) if held => self.hold_event(stream, Event::Block(b)),
                    Ok(Some(b)) => self.response(b, out),
                    Ok(None) => {}
                    Err(e) => return self.fail(e, out),
                },
                _ if held => self.hold_event(stream, Event::Frame { kind, flags, payload }),
                _ => self.down_frame(kind, flags, stream, &payload, out),
            }
            if !self.down_open {
                self.down_open = true;
                out.device.append(&mut self.early);
            }
        }
    }

    fn hold_event(&mut self, stream: u32, e: Event) {
        if let Some(h) = self.streams.get_mut(&stream).and_then(|s| s.held.as_mut()) {
            h.events.push(e);
        }
    }

    /// A frame from the origin that isn't a header block.
    fn down_frame(&mut self, kind: u8, flags: u8, stream: u32, payload: &[u8], out: &mut Out) {
        let replaced = self.streams.get(&stream).is_some_and(|s| s.replaced);
        match kind {
            DATA if replaced => {
                // The device has its new body: the origin's is dropped and acknowledged here.
                let n = payload.len() as u64;
                out.origin.extend(window_update(0, n));
                if flags & END_STREAM != 0 {
                    self.streams.remove(&stream);
                } else {
                    out.origin.extend(window_update(stream, n));
                }
            }
            RST_STREAM if replaced => {
                self.streams.remove(&stream);
            }
            _ => {
                if (kind == DATA && flags & END_STREAM != 0) || kind == RST_STREAM {
                    self.streams.remove(&stream);
                }
                out.device.extend(frame(kind, flags, stream, payload));
            }
        }
    }

    /// A complete header block from the origin.
    fn response(&mut self, b: Block, out: &mut Out) {
        // A breakpoint holds the first final response of a stream it matched.
        if b.kind == HEADERS
            && let Some(status) = pseudo(&b.fields, ":status").and_then(|s| s.parse::<u16>().ok())
            && status >= 200
            && let Some(st) = self.streams.get_mut(&b.stream)
            && let Some(bp) = st.bp.take()
        {
            let headers = b.fields.iter().filter(|(n, _)| !n.starts_with(':')).cloned().collect();
            out.pauses.push(bp.pause(b.stream, status, headers, false));
            st.held = Some(HeldDown { head: b, events: Vec::new() });
            return;
        }
        let Block { kind, stream, end_stream, promised, fields, .. } = b;
        if kind == PUSH_PROMISE {
            out.device.extend(block_frames(PUSH_PROMISE, stream, promised, &fields, false));
            return;
        }
        let st = self.streams.get_mut(&stream);
        let status = pseudo(&fields, ":status").and_then(|s| s.parse::<u16>().ok());
        match (st, status) {
            // Trailers after a replaced body: the device's stream has ended.
            (Some(st), _) if st.replaced => {
                if end_stream {
                    self.streams.remove(&stream);
                }
            }
            (Some(st), Some(mut status)) if status >= 200 && st.rewrite.is_some() => {
                let rw = st.rewrite.take().unwrap_or_default();
                let mut headers: Vec<Field> = fields.into_iter().filter(|(n, _)| !n.starts_with(':')).collect();
                rw.head(&mut status, &mut headers);
                match rw.body {
                    Some(body) => {
                        let len = if st.head { 0 } else { body.len() as u64 };
                        self.debt += len;
                        out.device.extend(response_frames(stream, status, &headers, &body, st.head));
                        if end_stream {
                            self.streams.remove(&stream);
                        } else {
                            st.replaced = true;
                        }
                    }
                    None => {
                        out.device.extend(block_frames(HEADERS, stream, None, &response_fields(status, &headers), end_stream));
                        if end_stream {
                            self.streams.remove(&stream);
                        }
                    }
                }
            }
            _ => {
                out.device.extend(block_frames(HEADERS, stream, None, &fields, end_stream));
                if end_stream && status.is_none_or(|s| s >= 200) {
                    self.streams.remove(&stream);
                }
            }
        }
    }
}

impl Mocker for MockH2 {
    fn client(&mut self, data: &[u8], rules: &Rules) -> Out {
        let mut out = Out::default();
        if self.failed {
            return out;
        }
        self.up.buf.extend_from_slice(data);
        self.run_up(rules, &mut out);
        self.gate(out)
    }

    fn resume(&mut self, rules: &Rules) -> Out {
        let mut out = Out::default();
        if let Some(held) = self.held.take() {
            out.origin = held;
        }
        self.run_up(rules, &mut out);
        self.gate(out)
    }

    fn server(&mut self, data: &[u8]) -> Out {
        let mut out = Out::default();
        if self.failed {
            return out;
        }
        self.down.buf.extend_from_slice(data);
        self.run_down(&mut out);
        out
    }

    fn resume_hold(&mut self, stage: Stage, key: u32, edit: Option<Rule>, rules: &Rules) -> Out {
        let mut out = Out::default();
        match stage {
            Stage::Request => {
                if self.bps.is_gone(Stage::Request, key) {
                    // Its app went away (#1824): the origin never hears of it.
                    self.drop_held_request(key);
                } else {
                    let Some(h) = self.hold.take_if(|h| h.stream == key) else { return out };
                    self.dispatch(h.stream, h.end_stream, h.fields, edit, rules, &mut out);
                }
                self.run_up(rules, &mut out);
            }
            Stage::Response if self.bps.is_gone(Stage::Response, key) => {
                // Its app went away without resetting the stream (it closed the connection):
                // the origin's side of it ends too.
                if self.streams.remove(&key).is_some() {
                    out.origin.extend(frame(RST_STREAM, 0, key, &8u32.to_be_bytes()));
                }
            }
            Stage::Response => {
                let Some(held) = self.streams.get_mut(&key).and_then(|st| {
                    let h = st.held.take()?;
                    if let Some(rule) = &edit {
                        st.rewrite = Rewrite::of(rules, rule);
                    }
                    Some(h)
                }) else {
                    return out;
                };
                self.response(held.head, &mut out);
                for e in held.events {
                    match e {
                        Event::Block(b) => self.response(b, &mut out),
                        Event::Frame { kind, flags, payload } => self.down_frame(kind, flags, key, &payload, &mut out),
                    }
                }
            }
        }
        self.gate(out)
    }

    fn origin_closed(&mut self) -> Vec<u8> {
        // Answers made or still due need a preface the origin will never send now: simee's own,
        // an empty SETTINGS (every setting at its default).
        if self.down_open || (self.early.is_empty() && !self.streams.values().any(|s| s.mocked)) {
            return Vec::new();
        }
        self.down_open = true;
        let mut out = frame(SETTINGS, 0, 0, &[]);
        out.append(&mut self.early);
        out
    }

    fn release(&mut self, stream: u32) -> Vec<u8> {
        let Some(st) = self.streams.get_mut(&stream) else { return Vec::new() };
        let Some((frames, _)) = st.later.take() else { return Vec::new() };
        st.answered = true;
        self.tidy(stream);
        let out = self.gate(Out { device: frames, ..Out::default() });
        out.device
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use std::sync::Arc;

    use crate::breakpoint::{Breakpoints, Stage};
    use crate::h2::tests::block;

    fn rules(v: serde_json::Value) -> Rules {
        Rules::parse(&v.to_string(), None).expect("rules")
    }

    /// Splits bytes into frames: (kind, flags, stream, payload).
    fn frames(mut b: &[u8]) -> Vec<(u8, u8, u32, Vec<u8>)> {
        let mut out = Vec::new();
        while b.len() >= 9 {
            let len = (usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2]);
            out.push((b[3], b[4], u32::from_be_bytes([b[5], b[6], b[7], b[8]]), b[9..9 + len].to_vec()));
            b = &b[9 + len..];
        }
        assert!(b.is_empty(), "whole frames only");
        out
    }

    fn decode(d: &mut Decoder, f: &(u8, u8, u32, Vec<u8>)) -> Vec<Field> {
        d.decode(&f.3).expect("block")
    }

    fn get(fields: &[(&str, &str)]) -> Vec<u8> {
        block(fields)
    }

    #[test]
    fn an_answered_stream_never_opens_upstream_and_its_credit_comes_back() {
        let r = rules(json!([{"id": "items", "match": {"path": "/items"}, "respond": {"status": 200, "body": {"items": []}}}]));
        let mut m = MockH2::default();
        assert_eq!(frames(&m.server(&frame(4, 0, 0, &[])).device).len(), 1, "the origin's preface");
        let mut c = PREFACE.to_vec();
        c.extend(frame(4, 0, 0, &[]));
        // An indexed literal: it enters the device's table, which only the decoder here sees.
        let mut b1 = vec![0x40, 1, b'x', 1, b'1'];
        b1.extend(get(&[(":method", "POST"), (":path", "/items"), (":authority", "api.test")]));
        c.extend(frame(HEADERS, END_HEADERS, 1, &b1));
        c.extend(frame(DATA, END_STREAM, 1, b"{}"));
        // Stream 3 refers to the table entry (index 62): re-encoded as a literal for the origin.
        let mut b3 = vec![0xbe];
        b3.extend(get(&[(":method", "GET"), (":path", "/other"), (":authority", "api.test")]));
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 3, &b3));
        c.extend(frame(WINDOW_UPDATE, 0, 0, &100u32.to_be_bytes()));
        let out = m.client(&c, &r);
        assert_eq!(out.marks, [(1, "items".to_owned())]);
        let up = frames(&out.origin[PREFACE.len()..]);
        assert_eq!(up.iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(4, 0), (HEADERS, 3), (WINDOW_UPDATE, 0)]);
        let mut origin = Decoder::default();
        let f3 = decode(&mut origin, &up[1]);
        assert_eq!(f3[0], ("x".to_owned(), "1".to_owned()), "the device's indexed field, as a literal");
        assert_eq!(up[2].3, (100u32 - 12).to_be_bytes(), "the 12 body bytes simee sent the device aren't the origin's");
        let down = frames(&out.device);
        assert_eq!(
            down.iter().map(|f| (f.0, f.1, f.2)).collect::<Vec<_>>(),
            [(HEADERS, END_HEADERS, 1), (DATA, END_STREAM, 1), (WINDOW_UPDATE, 0, 0)]
        );
        let mut device = Decoder::default();
        let h = decode(&mut device, &down[0]);
        assert_eq!(
            h,
            [
                (":status".to_owned(), "200".to_owned()),
                ("content-type".to_owned(), "application/json".to_owned()),
                ("content-length".to_owned(), "12".to_owned())
            ]
        );
        assert_eq!(down[1].3, br#"{"items":[]}"#);
        assert_eq!(down[2].3, 2u32.to_be_bytes(), "the dropped body's credit");
        assert!(m.streams.is_empty(), "the stream is done");
    }

    /// curl's and Safari's order (#1811): the client preface, SETTINGS and the request in one
    /// write, before the origin has said anything. The server preface (SETTINGS) must be the
    /// device's first frame (RFC 9113 §3.4), so the answer waits for the origin's.
    #[test]
    fn an_answer_never_reaches_the_device_before_the_origins_preface() {
        let r = rules(json!([{"id": "m", "match": {"path": "/anything/*"}, "respond": {"status": 200, "body": "mocked"}}]));
        let mut m = MockH2::default();
        let mut c = PREFACE.to_vec();
        c.extend(frame(4, 0, 0, &[0, 3, 0, 0, 0, 100]));
        c.extend(frame(WINDOW_UPDATE, 0, 0, &10_000_000u32.to_be_bytes()));
        c.extend(frame(
            HEADERS,
            END_HEADERS | END_STREAM,
            1,
            &get(&[(":method", "GET"), (":scheme", "https"), (":path", "/anything/z"), (":authority", "httpbin.org")]),
        ));
        let out = m.client(&c, &r);
        assert_eq!(out.marks, [(1, "m".to_owned())]);
        assert!(out.device.is_empty(), "nothing before the server's preface: {:?}", frames(&out.device));
        // The origin's preface, then its ACK of the device's SETTINGS.
        let mut s = frame(4, 0, 0, &[0, 3, 0, 0, 0, 128]);
        s.extend(frame(4, 1, 0, &[]));
        let out = m.server(&s);
        let down = frames(&out.device);
        assert_eq!(
            down.iter().map(|f| (f.0, f.1, f.2)).collect::<Vec<_>>(),
            [(4, 0, 0), (HEADERS, END_HEADERS, 1), (DATA, END_STREAM, 1), (4, 1, 0)],
            "SETTINGS first, the answer right after it"
        );
        assert_eq!(decode(&mut Decoder::default(), &down[1])[0], (":status".to_owned(), "200".to_owned()));
        assert_eq!(down[2].3, b"mocked");
        // Once the preface has gone, answers go at once.
        let out = m.client(
            &frame(
                HEADERS,
                END_HEADERS | END_STREAM,
                3,
                &get(&[(":method", "GET"), (":path", "/anything/y"), (":authority", "httpbin.org")]),
            ),
            &r,
        );
        assert_eq!(frames(&out.device).iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 3), (DATA, 3)]);
        assert!(m.early.is_empty() && m.streams.is_empty());
    }

    #[test]
    fn a_delayed_answer_due_before_the_origins_preface_waits_for_it() {
        let r = rules(json!([{"id": "slow", "match": {"path": "/slow"}, "delay_ms": 10, "respond": {"body": "late"}}]));
        let mut m = MockH2::default();
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/slow")])));
        m.client(&c, &r);
        assert!(m.release(1).is_empty(), "held until the origin's preface");
        let down = frames(&m.server(&frame(4, 0, 0, &[])).device);
        assert_eq!(down.iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(4, 0), (HEADERS, 1), (DATA, 1)]);
    }

    #[test]
    fn an_origin_that_closes_before_its_preface_leaves_simee_to_send_one() {
        let r = rules(json!([{"id": "m", "match": {"path": "/a"}, "respond": {"body": "x"}},
            {"id": "slow", "match": {"path": "/slow"}, "delay_ms": 10, "respond": {"body": "late"}}]));
        // Nothing mocked: the device hears only the close.
        let mut plain = MockH2::default();
        plain.client(PREFACE, &r);
        assert!(plain.origin_closed().is_empty());
        // An answer made: an empty SETTINGS, then it.
        let mut m = MockH2::default();
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/a")])));
        assert!(m.client(&c, &r).device.is_empty());
        let down = frames(&m.origin_closed());
        assert_eq!(
            down.iter().map(|f| (f.0, f.1, f.2)).collect::<Vec<_>>(),
            [(SETTINGS, 0, 0), (HEADERS, END_HEADERS, 1), (DATA, END_STREAM, 1)]
        );
        assert!(down[0].3.is_empty() && down[2].3 == b"x");
        assert!(m.origin_closed().is_empty(), "once");
        // An answer still due: the preface now, the answer when it is.
        let mut m = MockH2::default();
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/slow")])));
        m.client(&c, &r);
        assert_eq!(frames(&m.origin_closed()).iter().map(|f| f.0).collect::<Vec<_>>(), [SETTINGS]);
        assert_eq!(frames(&m.release(1)).iter().map(|f| f.0).collect::<Vec<_>>(), [HEADERS, DATA]);
    }

    #[test]
    fn a_delayed_answer_holds_its_stream_only_and_a_reset_cancels_it() {
        let r = rules(json!([{"id": "slow", "match": {"path": "/slow*"}, "delay_ms": 500, "respond": {"body": "late"}}]));
        let mut m = MockH2::default();
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/slow")])));
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 3, &get(&[(":method", "GET"), (":path", "/fast")])));
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 5, &get(&[(":method", "GET"), (":path", "/slower")])));
        let out = m.client(&c, &r);
        assert_eq!(out.later, [(std::time::Duration::from_millis(500), 1), (std::time::Duration::from_millis(500), 5)]);
        assert!(out.device.is_empty() && out.wait.is_none());
        assert_eq!(frames(&out.origin[PREFACE.len()..]).iter().map(|f| f.2).collect::<Vec<_>>(), [3], "stream 3 went on at once");
        assert_eq!(m.debt, 8);
        // The device gives up on stream 5 before its answer is due.
        let out = m.client(&frame(RST_STREAM, 0, 5, &8u32.to_be_bytes()), &r);
        assert!(out.origin.is_empty(), "the origin never knew stream 5");
        assert_eq!(m.debt, 4);
        m.server(&frame(4, 0, 0, &[]));
        assert!(m.release(5).is_empty());
        let late = frames(&m.release(1));
        assert_eq!((late[1].0, late[1].1, late[1].3.as_slice()), (DATA, END_STREAM, &b"late"[..]));
        assert!(m.release(1).is_empty(), "once");
        assert!(m.streams.is_empty());
    }

    #[test]
    fn rewrites_change_the_request_and_replace_the_response() {
        let r = rules(json!([{"id": "rw", "match": {"host": "api.test"}, "delay_ms": 100,
            "rewrite_request": {"path": "/v2", "set_headers": [["X-Flag", "on"]]},
            "rewrite_response": {"status": 500, "body": "boom"}}]));
        let mut m = MockH2::default();
        let mut c = PREFACE.to_vec();
        c.extend(frame(
            HEADERS,
            END_HEADERS | END_STREAM,
            1,
            &get(&[(":method", "GET"), (":path", "/v1"), (":authority", "api.test:443")]),
        ));
        c.extend(frame(PRIORITY, 0, 1, &[0, 0, 0, 0, 16]));
        let out = m.client(&c, &r);
        assert_eq!((out.wait, out.origin.as_slice()), (Some(std::time::Duration::from_millis(100)), PREFACE));
        assert!(m.client(&frame(6, 0, 0, &[0; 8]), &r).origin.is_empty(), "held while it waits");
        let out = m.resume(&r);
        let up = frames(&out.origin);
        assert_eq!(up.iter().map(|f| f.0).collect::<Vec<_>>(), [HEADERS, PRIORITY, 6]);
        let f = decode(&mut Decoder::default(), &up[0]);
        assert!(f.contains(&(":path".to_owned(), "/v2".to_owned())) && f.contains(&("x-flag".to_owned(), "on".to_owned())), "{f:?}");
        // The origin answers with a body in two DATA frames: the device gets the new one.
        let mut s = frame(HEADERS, END_HEADERS, 1, &get(&[(":status", "200"), ("content-encoding", "gzip"), ("etag", "e")]));
        s.extend(frame(DATA, 0, 1, b"abc"));
        s.extend(frame(DATA, END_STREAM, 1, b"de"));
        let out = m.server(&s);
        let down = frames(&out.device);
        assert_eq!(down.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>(), [(HEADERS, END_HEADERS), (DATA, END_STREAM)]);
        assert_eq!(
            decode(&mut Decoder::default(), &down[0]),
            [(":status".to_owned(), "500".to_owned()), ("etag".to_owned(), "e".to_owned()), ("content-length".to_owned(), "4".to_owned())]
        );
        assert_eq!(down[1].3, b"boom");
        let acks = frames(&out.origin);
        assert_eq!(
            acks.iter().map(|f| (f.0, f.2, f.3.clone())).collect::<Vec<_>>(),
            [
                (WINDOW_UPDATE, 0, 3u32.to_be_bytes().to_vec()),
                (WINDOW_UPDATE, 1, 3u32.to_be_bytes().to_vec()),
                (WINDOW_UPDATE, 0, 2u32.to_be_bytes().to_vec())
            ]
        );
        assert_eq!(m.debt, 4);
        assert!(m.streams.is_empty());
    }

    #[test]
    fn large_blocks_and_bodies_are_split_and_bad_blocks_fail() {
        let big = "v".repeat(20_000);
        let f = block_frames(HEADERS, 1, None, &[("x".to_owned(), big.clone())], true);
        let fs = frames(&f);
        assert_eq!(fs.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>(), [(HEADERS, END_STREAM), (CONTINUATION, END_HEADERS)]);
        let mut whole = fs[0].3.clone();
        whole.extend(&fs[1].3);
        assert_eq!(Decoder::default().decode(&whole).expect("block")[0].1, big);
        let body = vec![7u8; CHUNK + 5];
        let d = frames(&data_frames(3, &body));
        assert_eq!(d.iter().map(|f| (f.1, f.3.len())).collect::<Vec<_>>(), [(0, CHUNK), (END_STREAM, 5)]);
        let mut m = MockH2::default();
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS, 1, &[0xbe]));
        let out = m.client(&c, &Rules::default());
        assert_eq!(out.fail, Some("index past the table"));
        assert!(m.client(b"more", &Rules::default()).origin.is_empty());
    }

    fn bps(v: serde_json::Value) -> Arc<Breakpoints> {
        Arc::new(Breakpoints::new(serde_json::from_value(v).expect("json")).expect("breakpoints"))
    }

    fn edit(stage: Stage, v: serde_json::Value) -> Option<crate::mock::Rule> {
        serde_json::from_value::<crate::breakpoint::Edit>(v).expect("edit").rule(stage, "b").expect("rule")
    }

    #[test]
    fn a_held_request_keeps_the_origin_from_it_and_goes_on_edited() {
        let none = rules(json!([]));
        let mut m = MockH2::with_breakpoints(bps(json!([{"id": "b", "match": {"path": "/pay"}}])));
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/a")])));
        c.extend(frame(HEADERS, END_HEADERS, 3, &get(&[(":method", "POST"), (":path", "/pay"), (":authority", "api.test")])));
        c.extend(frame(DATA, END_STREAM, 3, b"{}"));
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 5, &get(&[(":method", "GET"), (":path", "/b")])));
        let out = m.client(&c, &none);
        let up = frames(&out.origin[PREFACE.len()..]);
        assert_eq!(up.iter().map(|f| f.2).collect::<Vec<_>>(), [1], "what came before it goes on; what follows waits");
        let [p] = &out.pauses[..] else { panic!("one pause: {:?}", out.pauses) };
        assert_eq!((p.key, p.stage, p.target.as_str(), p.host.as_str(), p.blocking), (3, Stage::Request, "/pay", "api.test", false));
        // The origin's answer to stream 1 still gets through while 3 is held.
        let down = m.server(&frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":status", "204")])));
        assert_eq!(frames(&down.device).len(), 1);
        let out = m.resume_hold(
            Stage::Request,
            3,
            edit(Stage::Request, json!({"rewrite_request": {"path": "/pay?dry=1", "set_headers": [["x-edited", "1"]]}})),
            &none,
        );
        let up = frames(&out.origin);
        assert_eq!(up.iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 3), (DATA, 3), (HEADERS, 5)]);
        let f = decode(&mut Decoder::default(), &up[0]);
        assert!(
            f.contains(&(":path".to_owned(), "/pay?dry=1".to_owned())) && f.contains(&("x-edited".to_owned(), "1".to_owned())),
            "{f:?}"
        );
        assert_eq!(out.marks, [(3, "bp:b".to_owned())]);
    }

    #[test]
    fn a_held_request_can_be_answered_and_its_body_is_dropped() {
        let none = rules(json!([]));
        let mut m = MockH2::with_breakpoints(bps(json!([{"id": "b"}])));
        m.server(&frame(4, 0, 0, &[]));
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS, 1, &get(&[(":method", "POST"), (":path", "/x")])));
        c.extend(frame(DATA, END_STREAM, 1, b"abcd"));
        let out = m.client(&c, &none);
        assert_eq!(out.pauses.len(), 1);
        let out = m.resume_hold(Stage::Request, 1, edit(Stage::Request, json!({"respond": {"status": 503, "body": "down"}})), &none);
        assert_eq!(frames(&out.origin).len(), 0, "the origin never hears of it");
        let down = frames(&out.device);
        let kinds: Vec<_> = down.iter().map(|f| (f.0, f.2)).collect();
        assert!(kinds.contains(&(HEADERS, 1)) && kinds.contains(&(DATA, 1)), "{kinds:?}");
        assert!(kinds.contains(&(WINDOW_UPDATE, 0)), "the body it dropped is acknowledged: {kinds:?}");
        assert!(m.streams.is_empty());
    }

    #[test]
    fn a_held_request_answered_before_the_origins_preface_waits_for_it() {
        let none = rules(json!([]));
        let mut m = MockH2::with_breakpoints(bps(json!([{"id": "b"}])));
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS, 1, &get(&[(":method", "POST"), (":path", "/x")])));
        c.extend(frame(DATA, END_STREAM, 1, b"abcd"));
        assert_eq!(m.client(&c, &none).pauses.len(), 1);
        let out = m.resume_hold(Stage::Request, 1, edit(Stage::Request, json!({"respond": {"status": 503, "body": "down"}})), &none);
        assert!(out.device.is_empty(), "nothing before the server's preface: {:?}", frames(&out.device));
        let down = frames(&m.server(&frame(SETTINGS, 0, 0, &[])).device);
        assert_eq!(down.first().map(|f| (f.0, f.2)), Some((SETTINGS, 0)), "SETTINGS first");
        let kinds: Vec<_> = down[1..].iter().map(|f| (f.0, f.2)).collect();
        assert!(kinds.contains(&(HEADERS, 1)) && kinds.contains(&(DATA, 1)), "then the answer: {kinds:?}");
    }

    #[test]
    fn a_held_response_holds_its_stream_only_and_the_edit_replaces_its_body() {
        let none = rules(json!([]));
        let mut m = MockH2::with_breakpoints(bps(json!([{"id": "b", "on": "response", "match": {"path": "/slow"}}])));
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/slow")])));
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 3, &get(&[(":method", "GET"), (":path", "/fast")])));
        let out = m.client(&c, &none);
        assert!(out.pauses.is_empty(), "requests go on");
        assert_eq!(frames(&out.origin[PREFACE.len()..]).len(), 2);
        let mut s = frame(HEADERS, END_HEADERS, 1, &get(&[(":status", "200")]));
        s.extend(frame(DATA, 0, 1, b"abc"));
        s.extend(frame(HEADERS, END_HEADERS, 3, &get(&[(":status", "200")])));
        s.extend(frame(DATA, END_STREAM, 3, b"ok"));
        s.extend(frame(DATA, END_STREAM, 1, b"de"));
        let out = m.server(&s);
        let [p] = &out.pauses[..] else { panic!("one pause") };
        assert_eq!((p.key, p.stage, p.status, p.blocking), (1, Stage::Response, Some(200), false));
        let down = frames(&out.device);
        assert_eq!(down.iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 3), (DATA, 3)], "stream 3 flowed past stream 1");
        let out =
            m.resume_hold(Stage::Response, 1, edit(Stage::Response, json!({"rewrite_response": {"status": 502, "body": "edited"}})), &none);
        let down = frames(&out.device);
        assert_eq!(down.iter().map(|f| (f.0, f.1, f.2)).collect::<Vec<_>>(), [(HEADERS, END_HEADERS, 1), (DATA, END_STREAM, 1)]);
        assert_eq!(decode(&mut Decoder::default(), &down[0])[0], (":status".to_owned(), "502".to_owned()));
        assert_eq!(down[1].3, b"edited");
        assert!(frames(&out.origin).iter().any(|f| f.0 == WINDOW_UPDATE), "the origin's body is acknowledged");
        assert!(m.streams.is_empty());
    }

    #[test]
    fn a_held_response_released_as_it_was_passes_its_frames_in_order() {
        let none = rules(json!([]));
        let mut m = MockH2::with_breakpoints(bps(json!([{"id": "b", "on": "response"}])));
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/x")])));
        m.client(&c, &none);
        let mut s = frame(HEADERS, END_HEADERS, 1, &get(&[(":status", "200")]));
        s.extend(frame(DATA, 0, 1, b"abc"));
        s.extend(frame(DATA, END_STREAM, 1, b"de"));
        let out = m.server(&s);
        assert_eq!(out.pauses.len(), 1);
        assert!(out.device.is_empty());
        let out = m.resume_hold(Stage::Response, 1, None, &none);
        assert_eq!(frames(&out.device).iter().map(|f| (f.0, f.3.clone().len())).collect::<Vec<_>>().len(), 3);
        let down = frames(&out.device);
        assert_eq!((down[1].3.as_slice(), down[2].3.as_slice()), (&b"abc"[..], &b"de"[..]));
        assert!(m.streams.is_empty());
    }

    /// #1824: a hold whose app went away leaves the registry, and what was held goes nowhere.
    #[test]
    fn a_hold_whose_stream_the_app_resets_or_abandons_goes_nowhere() {
        use crate::breakpoint::{Conn, Registry};
        let none = rules(json!([]));
        let reg = Arc::new(Registry::default());
        reg.set(
            Breakpoints::new(
                serde_json::from_value(json!([
                    {"id": "b", "match": {"path": "/pay"}},
                    {"id": "r", "on": "response", "match": {"path": "/slow"}},
                ]))
                .expect("json"),
            )
            .expect("breakpoints"),
        );
        let mut m = MockH2::with_breakpoints(Source::Conn(Conn::new(reg.clone(), false)));
        let open = |out: &Out| out.pauses.iter().map(|p| reg.open(p).expect("room")).collect::<Vec<_>>();

        // A held request, part of its body sent, then reset: the origin never hears of stream 1.
        let mut c = PREFACE.to_vec();
        c.extend(frame(SETTINGS, 0, 0, &[]));
        c.extend(frame(HEADERS, END_HEADERS, 1, &get(&[(":method", "POST"), (":path", "/pay"), (":authority", "api.test")])));
        c.extend(frame(DATA, 0, 1, b"half"));
        let out = m.client(&c, &none);
        let [held] = &open(&out)[..] else { panic!("one hold") };
        assert_eq!(reg.paused().len(), 1);
        m.server(&frame(SETTINGS, 0, 0, &[]));
        let mut c = frame(DATA, 0, 1, b"more");
        c.extend(frame(RST_STREAM, 0, 1, &8u32.to_be_bytes()));
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 3, &get(&[(":method", "GET"), (":path", "/slow")])));
        let out = m.client(&c, &none);
        let up = frames(&out.origin);
        assert_eq!(up.iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 3)], "nothing of stream 1 goes on");
        let credit: u32 = frames(&out.device)
            .iter()
            .filter(|f| f.0 == WINDOW_UPDATE && f.2 == 0)
            .map(|f| u32::from_be_bytes([f.3[0], f.3[1], f.3[2], f.3[3]]))
            .sum();
        assert_eq!(credit, 8, "the dropped body's credit comes back");
        assert!(reg.paused().is_empty(), "the reset hold left the list");
        assert!(reg.release(&held.id, None).expect_err("gone").contains("reset the stream"));
        let out = m.resume_hold(Stage::Request, 1, None, &none);
        assert!(out.origin.is_empty() && out.device.is_empty(), "its timer finds nothing to send");

        // A held response whose stream the app resets: the origin hears the reset, as always.
        let out = m.server(&frame(HEADERS, END_HEADERS, 3, &get(&[(":status", "200")])));
        let [resp] = &open(&out)[..] else { panic!("one hold") };
        let out = m.client(&frame(RST_STREAM, 0, 3, &8u32.to_be_bytes()), &none);
        assert_eq!(frames(&out.origin).iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(RST_STREAM, 3)]);
        assert!(reg.paused().is_empty());
        assert!(reg.release(&resp.id, None).is_err());
        let out = m.resume_hold(Stage::Response, 3, None, &none);
        assert!(out.device.is_empty(), "nothing goes to a stream the app reset");

        // A GOAWAY(NO_ERROR) behind a held request ends nothing (RFC 9113 §6.8: its last-stream-id
        // is about the origin's streams): the request stays held, and once released it goes to the
        // origin with the GOAWAY behind it.
        let out = m.client(&frame(HEADERS, END_HEADERS | END_STREAM, 5, &get(&[(":method", "GET"), (":path", "/pay")])), &none);
        let [last] = &open(&out)[..] else { panic!("one hold") };
        let out = m.client(&frame(GOAWAY, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 0]), &none);
        assert!(out.origin.is_empty(), "the GOAWAY waits behind the held request");
        assert_eq!(reg.paused().len(), 1, "still held");
        reg.release(&last.id, None).expect("released");
        let out = m.resume_hold(Stage::Request, 5, None, &none);
        assert_eq!(frames(&out.origin).iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 5), (GOAWAY, 0)]);
        let out = m.server(&frame(HEADERS, END_HEADERS | END_STREAM, 5, &get(&[(":status", "200")])));
        assert_eq!(frames(&out.device).iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 5)], "answered");
    }

    /// #1824: a release that came before the app's reset wins: the request goes to the origin and
    /// the reset follows it, so `released` is never said of a request that is then dropped.
    #[test]
    fn a_reset_after_a_release_follows_the_released_request() {
        use crate::breakpoint::{Conn, Registry};
        let none = rules(json!([]));
        let reg = Arc::new(Registry::default());
        reg.set(Breakpoints::new(serde_json::from_value(json!([{"id": "b"}])).expect("json")).expect("breakpoints"));
        let mut m = MockH2::with_breakpoints(Source::Conn(Conn::new(reg.clone(), false)));
        let mut c = PREFACE.to_vec();
        c.extend(frame(SETTINGS, 0, 0, &[]));
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/a")])));
        let out = m.client(&c, &none);
        let [held] = &out.pauses.iter().map(|p| reg.open(p).expect("room")).collect::<Vec<_>>()[..] else { panic!("one hold") };
        m.server(&frame(SETTINGS, 0, 0, &[]));
        reg.release(&held.id, None).expect("released");
        // The reset comes before the relay's timer sends the released request on.
        let out = m.client(&frame(RST_STREAM, 0, 1, &8u32.to_be_bytes()), &none);
        assert!(out.origin.is_empty(), "the reset waits behind the request");
        let o = held.poll().expect("released");
        assert!(o.note.contains("released as it was"), "{}", o.note);
        let out = m.resume_hold(Stage::Request, 1, o.edit, &none);
        assert_eq!(frames(&out.origin).iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 1), (RST_STREAM, 1)]);
    }

    /// #1824: the timer of a hold that ended earlier never sends on the request held after it.
    #[test]
    fn resuming_an_old_hold_leaves_a_later_one_held() {
        let none = rules(json!([]));
        let mut m = MockH2::with_breakpoints(bps(json!([{"id": "b"}])));
        let mut c = PREFACE.to_vec();
        c.extend(frame(HEADERS, END_HEADERS | END_STREAM, 1, &get(&[(":method", "GET"), (":path", "/a")])));
        let out = m.client(&c, &none);
        assert_eq!(out.pauses.len(), 1);
        assert!(m.resume_hold(Stage::Request, 9, None, &none).origin.is_empty(), "stream 9 isn't what is held");
        let out = m.resume_hold(Stage::Request, 1, None, &none);
        assert_eq!(frames(&out.origin).iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(HEADERS, 1)]);
    }
}
