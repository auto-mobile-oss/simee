//! `avcc-stream`: the browser stream's `Framer` and `Reader` (`crates/sim-recording/src/avcc_stream.rs`):
//! access units in, envelopes out, and the envelopes read back from bytes that arrive in pieces.
//!
//! `Push` hands the framer a keyframe (SPS, PPS, IDR) or a delta of some length, `Lost` says units
//! were dropped upstream, and `Feed { n }` hands the reader the next `n` bytes the framer wrote
//! (the interleaving is the action, so a replay is exact, as in `adb-wire`'s `Deliver`).
//!
//! Invariants:
//! - `no-delta-after-loss`: after `Lost` (and before the first keyframe) a delta writes nothing
//!   until a keyframe has gone out.
//! - `round-trip`: the reader decodes exactly the envelopes the framer wrote, in order, however the
//!   bytes were split.
//!
//! `--plant-bug` forgets the loss flag after one dropped delta: the model puts the framer back to
//! the state it had after its last keyframe, as the planted code would leave it.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_recording::avcc_stream::{Envelope, Framed, Framer, Reader};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "forgotten-loss";
const SPS: &[u8] = &[0x67, 0x42, 0xc0, 0x1f, 0xab, 0xcd];
const PPS: &[u8] = &[0x68, 0xce, 0x3c, 0x80];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Key { len: u8 },
    Delta { len: u8 },
    Lost,
    Feed { n: u8 },
}

pub struct Bench {
    framer: Framer,
    /// The framer as it was after the last keyframe, for the planted bug.
    after_key: Option<Framer>,
    reader: Reader,
    out: Vec<u8>,
    fed: usize,
    /// Frames the framer wrote and the reader hasn't returned yet.
    expect: VecDeque<(u64, bool, Vec<u8>)>,
    /// Whether a delta must be dropped: before the first keyframe and after a loss.
    waiting: bool,
    pts: u64,
    planted: bool,
    dropped_once: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn annex_b(units: &[&[u8]]) -> Vec<u8> {
    units.iter().flat_map(|u| [&[0, 0, 0, 1][..], u].concat()).collect()
}

fn sample(units: &[&[u8]]) -> Vec<u8> {
    units.iter().flat_map(|u| [&(u.len() as u32).to_be_bytes()[..], u].concat()).collect()
}

fn nal(header: u8, len: u8) -> Vec<u8> {
    let mut v = vec![header];
    v.extend((0..len).map(|i| i.wrapping_mul(7).wrapping_add(1) | 1));
    v
}

pub struct StreamHost;

impl Host for StreamHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench {
            framer: Framer::new(),
            after_key: None,
            reader: Reader::new(),
            out: Vec::new(),
            fed: 0,
            expect: VecDeque::new(),
            waiting: true,
            pts: 0,
            planted: ctx.bug.as_deref() == Some(BUG),
            dropped_once: false,
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Key { len } => {
                b.pts += 33_000;
                let idr = nal(0x65, len);
                let before = b.out.len();
                let got = b.framer.push(&annex_b(&[SPS, PPS, &idr]), b.pts, true, &mut b.out);
                if !matches!(got, Ok(Framed::Sent { .. })) {
                    return Err(breach("round-trip", format!("a keyframe got {got:?}")));
                }
                b.expect.push_back((b.pts, true, sample(&[&idr])));
                b.waiting = false;
                b.after_key = Some(b.framer.clone());
                Ok(json!({ "key": b.out.len() - before }))
            }
            Act::Delta { len } => {
                b.pts += 33_000;
                let p = nal(0x41, len);
                let before = b.out.len();
                let got = b.framer.push(&annex_b(&[&p]), b.pts, false, &mut b.out);
                if b.waiting {
                    if got != Ok(Framed::Skipped) || b.out.len() != before {
                        return Err(breach(
                            "no-delta-after-loss",
                            format!("a delta while waiting for a keyframe: {got:?}, {} bytes written", b.out.len() - before),
                        ));
                    }
                    if b.planted && !b.dropped_once {
                        b.dropped_once = true;
                        if let Some(k) = &b.after_key {
                            b.framer = k.clone();
                        }
                    }
                    return Ok(json!({ "skipped": true }));
                }
                if got != Ok(Framed::Sent { config: false }) {
                    return Err(breach("round-trip", format!("a delta after a keyframe got {got:?}")));
                }
                b.expect.push_back((b.pts, false, sample(&[&p])));
                Ok(json!({ "delta": b.out.len() - before }))
            }
            Act::Lost => {
                b.framer.lost();
                b.waiting = true;
                b.dropped_once = false;
                Ok(json!({ "lost": true }))
            }
            Act::Feed { n } => {
                let end = (b.fed + usize::from(n)).min(b.out.len());
                b.reader.feed(&b.out[b.fed..end]);
                b.fed = end;
                let mut read = 0;
                loop {
                    match b.reader.envelope() {
                        Ok(None) => break,
                        Ok(Some(Envelope::Config(_))) => {}
                        Ok(Some(Envelope::Frame { pts_us, key, sample })) => {
                            if b.expect.pop_front() != Some((pts_us, key, sample)) {
                                return Err(breach("round-trip", format!("the frame at {pts_us} µs isn't the next one written")));
                            }
                            read += 1;
                        }
                        Ok(Some(Envelope::End(_))) => return Err(breach("round-trip", "an End envelope nobody wrote")),
                        Err(e) => return Err(breach("round-trip", format!("the reader failed: {e}"))),
                    }
                }
                if b.fed == b.out.len() && (!b.expect.is_empty() || b.reader.pending() != 0) {
                    return Err(breach(
                        "round-trip",
                        format!("all bytes fed, {} frames and {} bytes left", b.expect.len(), b.reader.pending()),
                    ));
                }
                Ok(json!({ "fed": n, "frames": read }))
            }
        }
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "written": b.out.len(), "fed": b.fed, "waiting": b.waiting }))
    }
}

pub struct AvccStreamTest;

impl Test for AvccStreamTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "avcc-stream".into(),
            description: Some("the browser stream's framer after losses and its reader over any split of the bytes".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["stream".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("stream", StreamHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for len in [0, 20] {
            c.push(Choice::exact(Act::Key { len }));
        }
        for len in [0, 3, 40] {
            c.push(Choice::exact(Act::Delta { len }).weight(4));
        }
        c.push(Choice::exact(Act::Lost).weight(2));
        for n in [1, 3, 5, 9, 17, 200] {
            c.push(Choice::exact(Act::Feed { n }).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("stream", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
