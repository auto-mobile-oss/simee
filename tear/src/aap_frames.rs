//! `aap-frames`: Android Auto's frame layer, `sim_aap::frame`'s `split`, `FrameReader` and
//! `Assembler`, as the head unit's link composes them: messages of three channels are cut into
//! frames, the frames of different channels are interleaved on one byte stream, and the bytes
//! reach the reader in pieces the model picks.
//!
//! `Send` cuts a message into frames and queues them for its channel (a channel has one message in
//! flight, as the assembler requires); `Interleave` puts a channel's next frame on the wire;
//! `Deliver` hands the reader `n` bytes and every frame it returns to the assembler; `BadTotal`
//! queues a three-frame message whose first frame announces a wrong total.
//!
//! Invariants:
//! - `per-channel-round-trip`: each channel's messages come out of the assembler whole and in
//!   order, however the channels' frames interleave and the bytes split; the last frame of a
//!   message always completes it.
//! - `bad-total-refused`: a message whose announced total disagrees with its frames is an error by
//!   its last frame at the latest, never a message; the other channels are not disturbed.
//!
//! `--plant-bug` assembles every channel in one buffer.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_aap::frame::{Assembler, CONTROL, ENCRYPTED, FIRST, Frame, FrameReader, LAST, MAX_MESSAGE, MAX_PAYLOAD, Message, split};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "one-buffer";
const CHANNELS: usize = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// A message of `len` body bytes on `channel`, with `flags` (`CONTROL` and/or `ENCRYPTED`), if
    /// the channel has none in flight.
    Send { channel: u8, len: u32, flags: u8 },
    /// The next frame of `channel` goes on the wire.
    Interleave { channel: u8 },
    /// `n` bytes of the wire reach the reader (0: all of them).
    Deliver { n: u16 },
    /// A message on `channel` whose first frame announces its size wrong: by `delta` bytes, or (0)
    /// over the largest message.
    BadTotal { channel: u8, delta: i32 },
}

/// A frame waiting for its turn on the wire, and what the model knows of it.
struct Queued {
    frame: Frame,
    bad: bool,
}

/// What the model remembers of each frame on the wire, in order.
struct Meta {
    channel: u8,
    bad: bool,
    last: bool,
}

/// The planted bug: one buffer for every channel.
#[derive(Default)]
struct OneBuffer {
    buf: Vec<u8>,
    channel: u8,
    flags: u8,
}

impl OneBuffer {
    fn push(&mut self, f: Frame) -> Option<Message> {
        if f.flags & FIRST != 0 {
            self.buf.clear();
            self.channel = f.channel;
            self.flags = f.flags & (CONTROL | ENCRYPTED);
        }
        self.buf.extend_from_slice(&f.payload);
        (f.flags & LAST != 0).then(|| Message { channel: self.channel, flags: self.flags, payload: std::mem::take(&mut self.buf) })
    }
}

pub struct Bench {
    queued: [VecDeque<Queued>; CHANNELS],
    /// Messages sent per channel, not yet out of the assembler.
    expected: [VecDeque<Message>; CHANNELS],
    wire: VecDeque<u8>,
    meta: VecDeque<Meta>,
    reader: FrameReader,
    asm: Assembler,
    one: OneBuffer,
    /// A bad message on this channel has been refused since its first frame.
    refused: [bool; CHANNELS],
    planted: bool,
    counter: u8,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn body(&mut self, len: u32) -> Vec<u8> {
        (0..len)
            .map(|_| {
                self.counter = self.counter.wrapping_add(1);
                self.counter
            })
            .collect()
    }

    fn busy(&self, ch: usize) -> bool {
        !self.queued[ch].is_empty()
    }

    /// Reader frames go to the assembler; every result is judged against what was sent.
    fn pump(&mut self) -> Result<(), Failure> {
        loop {
            let frame = match self.reader.next_frame() {
                Ok(Some(f)) => f,
                Ok(None) => return Ok(()),
                Err(e) => return Err(breach("per-channel-round-trip", format!("the reader failed: {e}"))),
            };
            let Some(meta) = self.meta.pop_front() else {
                return Err(breach("per-channel-round-trip", format!("a frame nobody sent: {frame:?}")));
            };
            let ch = usize::from(frame.channel);
            if frame.channel != meta.channel {
                return Err(breach("per-channel-round-trip", format!("a frame of channel {} came out as {}", meta.channel, frame.channel)));
            }
            let result = if self.planted { Ok(self.one.push(frame)) } else { self.asm.push(frame) };
            if meta.bad {
                match result {
                    Ok(Some(m)) => {
                        return Err(breach(
                            "bad-total-refused",
                            format!("channel {ch}: a message of {} bytes with a wrong total", m.payload.len()),
                        ));
                    }
                    Ok(None) => {}
                    Err(_) => self.refused[ch] = true,
                }
                if meta.last && !self.refused[ch] {
                    return Err(breach(
                        "bad-total-refused",
                        format!("channel {ch}: the last frame came and the wrong total was never refused"),
                    ));
                }
                if meta.last {
                    self.refused[ch] = false;
                }
                continue;
            }
            match result {
                Err(e) => return Err(breach("per-channel-round-trip", format!("channel {ch}: a good frame was refused: {e}"))),
                Ok(None) if meta.last => {
                    return Err(breach("per-channel-round-trip", format!("channel {ch}: the last frame of a message completed nothing")));
                }
                Ok(None) => {}
                Ok(Some(m)) => {
                    let Some(want) = self.expected[ch].pop_front() else {
                        return Err(breach(
                            "per-channel-round-trip",
                            format!("channel {ch}: a message nobody sent ({} bytes)", m.payload.len()),
                        ));
                    };
                    if m != want {
                        return Err(breach(
                            "per-channel-round-trip",
                            format!(
                                "channel {ch}: {} bytes (flags {}) out, {} bytes (flags {}) sent",
                                m.payload.len(),
                                m.flags,
                                want.payload.len(),
                                want.flags
                            ),
                        ));
                    }
                }
            }
        }
    }
}

pub struct AapHost;

impl Host for AapHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench {
            queued: Default::default(),
            expected: Default::default(),
            wire: VecDeque::new(),
            meta: VecDeque::new(),
            reader: FrameReader::default(),
            asm: Assembler::default(),
            one: OneBuffer::default(),
            refused: [false; CHANNELS],
            planted: ctx.bug.as_deref() == Some(BUG),
            counter: 0,
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Send { channel, len, flags } => {
                let ch = usize::from(channel);
                if b.busy(ch) {
                    return Ok(json!({ "skip": true }));
                }
                let body = b.body(len);
                let m = Message::new(channel, flags, 0x8001, &body);
                let frames = split(&m);
                let n = frames.len();
                b.queued[ch].extend(frames.into_iter().map(|frame| Queued { frame, bad: false }));
                b.expected[ch].push_back(m);
                json!({ "frames": n })
            }
            Act::Interleave { channel } => {
                let ch = usize::from(channel);
                let Some(q) = b.queued[ch].pop_front() else { return Ok(json!({ "skip": true })) };
                let last = q.frame.flags & LAST != 0;
                b.meta.push_back(Meta { channel, bad: q.bad, last });
                b.wire.extend(q.frame.encode());
                json!({ "channel": channel, "last": last })
            }
            Act::Deliver { n } => {
                let n = if n == 0 { b.wire.len() } else { usize::from(n).min(b.wire.len()) };
                let piece: Vec<u8> = b.wire.drain(..n).collect();
                b.reader.push(&piece);
                b.pump()?;
                json!({ "delivered": n, "left": b.wire.len() })
            }
            Act::BadTotal { channel, delta } => {
                let ch = usize::from(channel);
                if b.busy(ch) {
                    return Ok(json!({ "skip": true }));
                }
                // Three frames: two full ones and a short one.
                let real = 2 * MAX_PAYLOAD + 5;
                let total = if delta == 0 { MAX_MESSAGE as u32 + 1 } else { (real as i64 + i64::from(delta)).max(0) as u32 };
                let fill = |n: usize, b: &mut Bench| b.body(n as u32);
                let frame = |flags: u8, total: Option<u32>, n: usize, b: &mut Bench| Queued {
                    frame: Frame { channel, flags, total, payload: fill(n, b) },
                    bad: true,
                };
                let frames = [frame(FIRST, Some(total), MAX_PAYLOAD, b), frame(0, None, MAX_PAYLOAD, b), frame(LAST, None, 5, b)];
                b.queued[ch].extend(frames);
                json!({ "total": total, "real": real })
            }
        })
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let queued: Vec<usize> = b.queued.iter().map(VecDeque::len).collect();
        let expected: Vec<usize> = b.expected.iter().map(VecDeque::len).collect();
        Some(json!({ "queued": queued, "expected": expected, "wire": b.wire.len() }))
    }
}

pub struct AapFramesTest;

impl Test for AapFramesTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "aap-frames".into(),
            description: Some("sim_aap::frame: messages of several channels interleaved on one byte stream, bytes split anywhere".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["aap".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("aap", AapHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for channel in 0..CHANNELS as u8 {
            for len in [0, 100, 16_400, 40_000] {
                for flags in [0, CONTROL, ENCRYPTED | CONTROL] {
                    c.push(Choice::exact(Act::Send { channel, len, flags }));
                }
            }
            c.push(Choice::exact(Act::Interleave { channel }).weight(6));
            for delta in [1, -1, 1000, -20_000, 0] {
                c.push(Choice::exact(Act::BadTotal { channel, delta }));
            }
        }
        for n in [0, 1, 3, 4, 7, 8, 100, 16_390] {
            c.push(Choice::exact(Act::Deliver { n }).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("aap", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
