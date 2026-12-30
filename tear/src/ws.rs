//! `ws`: `sim_netshape::ws::Session`, the traffic inspector's WebSocket decoder (one `Decoder` per
//! direction), fed what a model peer wrote: frames built field by field (text, binary and
//! continuations, masked the way each direction's peer masks, ping and pong between fragments,
//! 7-bit, 16-bit and 64-bit lengths) and permessage-deflate with `flate2`'s `Compress` (context
//! takeover or a reset after every message, a message's compressed bytes split across its
//! fragments).
//!
//! A trial's seed picks what the `101` response negotiated (no extension, takeover, or no context
//! takeover) and whether the proxy has a small memory budget. Payloads repeat one phrase, so a
//! later message compresses to back-references into an earlier one: a decoder whose inflate
//! context drifted reads garbage or gives up.
//!
//! `Deliver` hands the decoder the next `n` wire bytes of one direction (split anywhere, inside
//! a header, a mask, a payload), `Flush` the rest. `Junk` appends arbitrary bytes to a direction's
//! wire (after which the model stops comparing that direction) and `Probe` feeds them to a fresh
//! session in pieces.
//!
//! Invariants:
//! - `round-trip`: every message and control frame decodes to what was sent, in order: opcode,
//!   size, fragment count, compression, a wrong mask noted, and the payload when it was kept
//!   (a message keeps at most its limit; a full budget drops a payload and says so).
//! - `no-panic`: any bytes, in any pieces, give entries and at most one `invalid`, never a panic.
//! - `invalid-once`: a direction goes `invalid` at most once and emits nothing after.
//!
//! `--plant-bug` tells the decoder to reset its inflate context after every message when the peer
//! keeps its own (takeover), the bug "reset the deflate context between messages when takeover is on".

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};

use flate2::{Compress, Compression, FlushCompress};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_netshape::capture::Budget;
use sim_netshape::ws::{Deflate, Session, WsFrame};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "reset-each-message";
/// The most payload bytes a message keeps.
const LIMIT: usize = 200;
/// The proxy's body budget in the trials that have one: it fills after a few messages.
const BUDGET: usize = 700;
const PHRASE: &[u8] = b"the quick brown fox jumps over the lazy dog; ";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Kind {
    Text,
    Binary,
    /// A continuation of the open message.
    Cont,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// One data frame of `len` payload bytes. `deflate` marks a new message compressed (when
    /// negotiated); `wrong_mask` masks it the way the other direction's peer would.
    Frame { up: bool, kind: Kind, fin: bool, len: u32, deflate: bool, wrong_mask: bool },
    /// A ping or pong, at any point (between fragments too).
    Control { up: bool, pong: bool, len: u8 },
    /// The decoder gets the next `n` wire bytes of a direction.
    Deliver { up: bool, n: u16 },
    /// The decoder gets all of them, and has decoded every frame sent.
    Flush { up: bool },
    /// Arbitrary bytes join a direction's wire.
    Junk { up: bool, seed: u64 },
    /// Arbitrary bytes, in pieces, to a fresh session.
    Probe { seed: u64, piece: u8 },
}

/// What a sent message or control frame must decode to.
struct Want {
    op: &'static str,
    size: u64,
    fragments: u32,
    compressed: bool,
    payload: Vec<u8>,
    wrong_mask: bool,
}

struct Open {
    binary: bool,
    compressed: bool,
    plain: Vec<u8>,
    fragments: u32,
}

#[derive(Default)]
struct Side {
    wire: Vec<u8>,
    peer: Option<Compress>,
    open: Option<Open>,
    want: VecDeque<Want>,
    wrong_pending: bool,
    tainted: bool,
    dead: bool,
}

pub struct Bench {
    session: Session,
    up: Side,
    down: Side,
    reset_each: bool,
    frames: u64,
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

/// A small xorshift: the same bytes for a seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u8
    }
}

/// Bytes of the repeating payload from `from` on: the phrase (text) or a byte ramp (binary).
fn pattern(binary: bool, from: usize, len: usize) -> Vec<u8> {
    (from..from + len).map(|i| if binary { (i % 251) as u8 } else { PHRASE[i % PHRASE.len()] }).collect()
}

fn deflate(c: &mut Compress, data: &[u8], flush: FlushCompress) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let start = c.total_in();
    loop {
        let used = (c.total_in() - start) as usize;
        c.compress_vec(&data[used..], &mut out, flush).expect("deflate");
        if (c.total_in() - start) as usize == data.len() && out.len() < out.capacity() {
            return out;
        }
        out.reserve(64);
    }
}

/// One frame's bytes, the payload masked when `mask`.
fn frame_bytes(op: u8, fin: bool, rsv1: bool, mask: Option<[u8; 4]>, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![op | if fin { 0x80 } else { 0 } | if rsv1 { 0x40 } else { 0 }];
    let m = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(m | n as u8),
        n if n <= 0xffff => out.extend([m | 126, (n >> 8) as u8, n as u8]),
        n => {
            out.push(m | 127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(key) => {
            out.extend(key);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        }
        None => out.extend(payload),
    }
    out
}

/// Arbitrary bytes of a few shapes: noise, a huge declared length, a compressed first frame with
/// noise for data, a run of control frames with noise lengths.
fn junk(seed: u64) -> Vec<u8> {
    let mut r = Rng(seed | 1);
    let mut out = Vec::new();
    match seed % 4 {
        0 => out.extend((0..40).map(|_| r.next())),
        1 => {
            out.extend([0x81, 0x7f]);
            out.extend((0..8).map(|_| r.next()));
            out.extend((0..16).map(|_| r.next()));
        }
        2 => {
            out.extend([0xc1, 0x20]);
            out.extend((0..32).map(|_| r.next()));
            out.extend([0x81, 0x03, b'a', b'b', b'c']);
        }
        _ => {
            for _ in 0..6 {
                out.extend([0x88 | (r.next() & 3), r.next() & 0x87]);
                out.extend((0..(r.next() % 6)).map(|_| r.next()));
            }
        }
    }
    out
}

impl Bench {
    fn side(&mut self, up: bool) -> &mut Side {
        if up { &mut self.up } else { &mut self.down }
    }

    fn feed(&mut self, up: bool, n: usize) -> Result<Value, Failure> {
        let at = self.frames;
        self.frames += 1;
        let side = if up { &mut self.up } else { &mut self.down };
        let n = n.min(side.wire.len());
        let bytes: Vec<u8> = side.wire.drain(..n).collect();
        let got = catch_unwind(AssertUnwindSafe(|| self.session.feed(up, &bytes, at)))
            .map_err(|_| breach("no-panic", format!("the session panicked on {} bytes of the {} wire", bytes.len(), dir(up))))?;
        let side = if up { &mut self.up } else { &mut self.down };
        for f in &got {
            if side.dead {
                return Err(breach("invalid-once", format!("the {} direction emitted {:?} after it went invalid", dir(up), f.opcode)));
            }
            if f.opcode == "invalid" {
                side.dead = true;
            }
            if side.tainted {
                continue;
            }
            if f.opcode == "invalid" {
                return Err(breach("round-trip", format!("the {} decoder gave up on a valid stream: {:?}", dir(up), f.error)));
            }
            let Some(want) = side.want.pop_front() else {
                return Err(breach("round-trip", format!("the {} decoder made {:?}, nothing was sent", dir(up), f.opcode)));
            };
            check(up, f, &want)?;
        }
        Ok(json!({ "fed": n, "entries": got.len() }))
    }
}

fn dir(up: bool) -> &'static str {
    if up { "up" } else { "down" }
}

fn check(up: bool, f: &WsFrame, want: &Want) -> Result<(), Failure> {
    let d = dir(up);
    let same = f.dir == d
        && f.opcode == want.op
        && f.size == want.size
        && f.fragments == want.fragments
        && f.compressed == want.compressed
        && f.error.is_some() == want.wrong_mask;
    if !same {
        return Err(breach(
            "round-trip",
            format!(
                "{d}: decoded {} size {} in {} fragments (compressed {}, error {:?}), sent {} size {} in {} (compressed {}, wrong mask {})",
                f.opcode, f.size, f.fragments, f.compressed, f.error, want.op, want.size, want.fragments, want.compressed, want.wrong_mask
            ),
        ));
    }
    if f.payload_dropped {
        return Ok(());
    }
    let kept = f.body.as_ref().map(|b| b.bytes());
    match kept {
        None if want.size == 0 => {}
        None => {
            return Err(breach("round-trip", format!("{d}: a {} byte {} lost its payload with nothing dropping it", want.size, want.op)));
        }
        Some(bytes) => {
            let whole = want.payload.len() <= LIMIT || want.op == "ping" || want.op == "pong";
            if (whole && bytes != want.payload) || (!whole && !want.payload.starts_with(&bytes)) {
                return Err(breach(
                    "round-trip",
                    format!("{d}: {} decoded to {} payload bytes that differ from the {} sent", want.op, bytes.len(), want.payload.len()),
                ));
            }
        }
    }
    Ok(())
}

pub struct WsHost;

impl Host for WsHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let h = ctx.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
        let planted = ctx.bug.as_deref() == Some(BUG);
        // 0: no extension, 1: takeover, 2: no context takeover.
        let neg = h % 3;
        let budget = (h / 3).is_multiple_of(4);
        // The peer's compressor resets after a message when no context takeover was negotiated; the
        // planted bug tells the decoder to reset when the peer didn't.
        let reset_each = neg == 2;
        let told = reset_each || (planted && neg == 1);
        let deflate = (neg != 0).then_some(Deflate { client_no_context_takeover: told, server_no_context_takeover: told });
        let session = Session::new(LIMIT, budget.then(|| Budget::new(BUDGET)), deflate);
        let side = || Side { peer: (neg != 0).then(|| Compress::new(Compression::default(), false)), ..Side::default() };
        Ok(Bench { session, up: side(), down: side(), reset_each, frames: 0, planted })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Frame { up, kind, fin, len, deflate: want_deflate, wrong_mask } => {
                let reset_each = b.reset_each;
                let side = b.side(up);
                if side.tainted {
                    return Ok(json!({ "skip": "tainted" }));
                }
                let op = match kind {
                    Kind::Text | Kind::Binary => {
                        if side.open.is_some() {
                            return Ok(json!({ "skip": "message open" }));
                        }
                        side.open = Some(Open {
                            binary: matches!(kind, Kind::Binary),
                            compressed: want_deflate && side.peer.is_some(),
                            plain: Vec::new(),
                            fragments: 0,
                        });
                        if matches!(kind, Kind::Text) { 1 } else { 2 }
                    }
                    Kind::Cont => {
                        if side.open.is_none() {
                            return Ok(json!({ "skip": "no message" }));
                        }
                        0
                    }
                };
                let open = side.open.as_mut().expect("open message");
                let chunk = pattern(open.binary, open.plain.len(), len as usize);
                let first = open.fragments == 0;
                open.plain.extend_from_slice(&chunk);
                open.fragments += 1;
                let payload = if open.compressed {
                    let peer = side.peer.as_mut().expect("compressor");
                    let mut data = deflate(peer, &chunk, if fin { FlushCompress::Sync } else { FlushCompress::None });
                    if fin {
                        // An empty message right after a sync flush leaves nothing to flush; a
                        // peer sends a lone `00` for it (RFC 7692 7.2.3.6): an empty stored block.
                        if data.ends_with(&[0, 0, 0xff, 0xff]) {
                            data.truncate(data.len() - 4);
                        } else {
                            assert!(data.is_empty(), "a sync flush ends with 00 00 ff ff");
                            data.push(0);
                        }
                        if reset_each {
                            peer.reset();
                        }
                    }
                    data
                } else {
                    chunk
                };
                let key = [0x37 ^ (b.frames as u8), 0xfa, 0x21, 0x3d ^ (len as u8)];
                let side = b.side(up);
                let masked = up != wrong_mask;
                let rsv1 = first && side.open.as_ref().is_some_and(|o| o.compressed);
                side.wire.extend(frame_bytes(op, fin, rsv1, masked.then_some(key), &payload));
                side.wrong_pending |= wrong_mask;
                if fin {
                    let open = side.open.take().expect("open message");
                    let wrong = std::mem::take(&mut side.wrong_pending);
                    side.want.push_back(Want {
                        op: if open.binary { "binary" } else { "text" },
                        size: open.plain.len() as u64,
                        fragments: open.fragments,
                        compressed: open.compressed,
                        payload: open.plain,
                        wrong_mask: wrong,
                    });
                }
                b.frames += 1;
                json!({ "frame": op, "fin": fin, "wire": b.side(up).wire.len() })
            }
            Act::Control { up, pong, len } => {
                let side = b.side(up);
                if side.tainted {
                    return Ok(json!({ "skip": "tainted" }));
                }
                let payload = pattern(false, 3, usize::from(len).min(125));
                let key = [0x11, 0x22, 0x33, 0x44];
                side.wire.extend(frame_bytes(if pong { 10 } else { 9 }, true, false, up.then_some(key), &payload));
                let wrong = std::mem::take(&mut side.wrong_pending);
                // A control frame masked as its direction's peer masks it never notes a mask.
                side.want.push_back(Want {
                    op: if pong { "pong" } else { "ping" },
                    size: payload.len() as u64,
                    fragments: 1,
                    compressed: false,
                    payload,
                    wrong_mask: wrong,
                });
                json!({ "control": pong })
            }
            Act::Deliver { up, n } => b.feed(up, usize::from(n))?,
            Act::Flush { up } => {
                let r = b.feed(up, usize::MAX)?;
                let side = b.side(up);
                if !side.tainted && !side.want.is_empty() {
                    return Err(breach("round-trip", format!("the {} decoder made nothing of {} sent entries", dir(up), side.want.len())));
                }
                r
            }
            Act::Junk { up, seed } => {
                let side = b.side(up);
                side.wire.extend(junk(seed));
                side.tainted = true;
                json!({ "junk": seed })
            }
            Act::Probe { seed, piece } => {
                let bytes = junk(seed);
                let piece = usize::from(piece % 9) + 1;
                for neg in [None, Some(false)] {
                    for up in [true, false] {
                        let mut s = Session::new(
                            LIMIT,
                            None,
                            neg.map(|t| Deflate { client_no_context_takeover: t, server_no_context_takeover: t }),
                        );
                        let run = catch_unwind(AssertUnwindSafe(|| bytes.chunks(piece).flat_map(|c| s.feed(up, c, 0)).collect::<Vec<_>>()));
                        let Ok(out) = run else {
                            return Err(breach("no-panic", format!("a session panicked on {bytes:02x?} in pieces of {piece}")));
                        };
                        let invalid = out.iter().position(|f| f.opcode == "invalid");
                        if invalid.is_some_and(|i| i + 1 != out.len()) || out.iter().filter(|f| f.opcode == "invalid").count() > 1 {
                            return Err(breach("invalid-once", format!("a direction made entries after `invalid` on {bytes:02x?}")));
                        }
                    }
                }
                json!({ "probe": seed })
            }
        })
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({
            "up": { "wire": b.up.wire.len(), "want": b.up.want.len(), "tainted": b.up.tainted, "dead": b.up.dead },
            "down": { "wire": b.down.wire.len(), "want": b.down.want.len(), "tainted": b.down.tainted, "dead": b.down.dead },
            "planted": b.planted,
        }))
    }
}

pub struct WsTest;

impl Test for WsTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "ws".into(),
            description: Some(
                "sim-netshape's WebSocket session: frames, fragments, controls between them, permessage-deflate, split anywhere".into(),
            ),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            hosts: vec!["ws".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ws", WsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        // Few choices: Tear's cost per run grows with their number.
        let frame = |up, kind, fin, len, deflate| Choice::exact(Act::Frame { up, kind, fin, len, deflate, wrong_mask: false });
        let mut c = Vec::new();
        for up in [true, false] {
            for kind in [Kind::Text, Kind::Binary] {
                // Whole messages, compressed (when negotiated) or not; then the pieces of one.
                for len in [0, 130, 300] {
                    c.push(frame(up, kind, true, len, true).weight(3));
                }
                c.push(frame(up, kind, true, 40, false).weight(2));
                c.push(frame(up, kind, false, 7, true).weight(3));
                c.push(frame(up, kind, false, 90, false));
            }
            c.push(frame(up, Kind::Cont, false, 9, false).weight(2));
            c.push(frame(up, Kind::Cont, true, 9, false).weight(3));
            c.push(Choice::exact(Act::Frame { up, kind: Kind::Text, fin: true, len: 12, deflate: false, wrong_mask: true }));
            c.push(Choice::exact(Act::Frame { up, kind: Kind::Cont, fin: false, len: 3, deflate: false, wrong_mask: true }));
            c.push(Choice::exact(Act::Control { up, pong: false, len: 20 }).weight(2));
            c.push(Choice::exact(Act::Control { up, pong: true, len: 0 }));
            c.push(Choice::exact(Act::Control { up, pong: false, len: 125 }));
            for n in [1, 3, 64, 1000] {
                c.push(Choice::exact(Act::Deliver { up, n }).weight(3));
            }
            c.push(Choice::exact(Act::Flush { up }).weight(4));
            c.push(Choice::exact(Act::Junk { up, seed: 5 + u64::from(up) }));
        }
        // A length that takes the 8-byte form.
        c.push(frame(true, Kind::Text, true, 70_000, true));
        c.push(frame(false, Kind::Binary, true, 70_000, false));
        for seed in [1, 2, 3, 4] {
            c.push(Choice::exact(Act::Probe { seed, piece: seed as u8 }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("ws", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
