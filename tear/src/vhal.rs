//! `vhal`: the vehicle HAL's emulator channel, `emu_proto::vhal`'s `Deframer` and `Tracker`, as
//! the car pipe composes them: the host registers each command it sends (`Tracker::expect`), the
//! guest answers in order and sends `SET_PROPERTY_ASYNC` on its own, and the bytes reach the
//! tracker in pieces the model picks, in either of the guest's two framings (4 hex digits of
//! length, or a big-endian length with the top bit set, which the guest uses from 64 KiB).
//!
//! `Command` registers one of six commands (the sixth is one the tracker has no reply type for);
//! `Reply` is the guest answering the oldest command it has not answered, `Async` a property
//! change on its own, `Stray` a reply nobody asked for, `Junk` a frame that doesn't decode;
//! `Abandon` is a caller giving up on a command; `Deliver` hands the tracker `n` bytes; `Reset`
//! is a new connection (the guest's VHAL restarted). Nothing here crosses a frame over 16 MiB
//! (the deframer skips those), and a header that isn't hex is not generated (the deframer drops
//! its buffer: there is no way to resynchronize, so there is nothing to compare with).
//!
//! Invariants:
//! - `frames-whole`: the deframer returns exactly the payloads the guest sent, in order, however
//!   the bytes were split and whichever framing each frame used.
//! - `fifo-by-type`: a reply is returned with the id of the oldest registered command waiting
//!   for that reply type, and a reply nobody waits for is returned to nobody.
//! - `abandoned-dropped`: the late reply of an abandoned command is dropped, and doesn't answer
//!   the next command of its type.
//! - `latest-value`: the tracker holds, for each (property, area) (an absent area is 0), the
//!   last value the guest reported by `SET_PROPERTY_ASYNC` or an OK `GET_PROPERTY(_ALL)_RESP`,
//!   and nothing a reset or an error status didn't leave out.
//! - `bad-counted`: every frame that doesn't decode is counted in `bad_frames` and nothing
//!   else; the frames around it are not disturbed.
//!
//! `--plant-bug` never tells the tracker that a caller gave up.

use std::collections::{BTreeMap, VecDeque};

use emu_proto::vhal::{Deframer, Message, MsgType, PropValue, Tracker, reply_type};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "abandon-forgotten";
/// A message type the tracker has no reply type for.
const UNKNOWN_CMD: i32 = 99;
/// The (unlisted) type of the guest's answer to it.
const UNKNOWN_RESP: i32 = 13;
/// The properties and areas the guest reports on (area 0 is also what an absent area means).
const PROPS: [i32; 3] = [0x1140_0400, 0x1140_0401, 0x1160_0207];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// The host sends command `kind` (0 get property, 1 set property, 2 get config all, 3 get
    /// property all, 4 debug, 5 unknown) and registers it.
    Command { kind: u8 },
    /// The guest answers its oldest command, with `status` (`None`: absent) and, in the answers
    /// that carry values, `values` of them; `big` picks the framing.
    Reply { status: Option<i32>, values: u16, big: bool },
    /// The guest reports `values` property values on its own.
    Async { values: u16, big: bool },
    /// The guest sends a reply of type `ty` that no command asked for.
    Stray { ty: i32, values: u16 },
    /// The guest sends a frame that is not a message.
    Junk { big: bool },
    /// The caller of the `which`th command still registered gives up on it.
    Abandon { which: u8 },
    /// `n` bytes of the guest's stream reach the tracker (0: all of them).
    Deliver { n: u16 },
    /// A new connection: the tracker forgets everything, and so does the wire.
    Reset,
}

/// A command the guest hasn't answered.
struct Cmd {
    msg_type: i32,
}

/// What the model knows of a command the tracker has registered.
struct Pend {
    id: u64,
    reply: i32,
    abandoned: bool,
}

/// A frame on the wire: where it ends in the stream, its payload, and whether it is junk.
struct Wired {
    end: usize,
    payload: Vec<u8>,
    junk: bool,
}

pub struct Bench {
    tracker: Tracker,
    /// A second deframer, fed the same pieces: the tracker's own is private.
    mirror: Deframer,
    wire: VecDeque<u8>,
    frames: VecDeque<Wired>,
    sent_pos: usize,
    delivered_pos: usize,
    cmds: VecDeque<Cmd>,
    pending: Vec<Pend>,
    values: BTreeMap<(i32, i32), PropValue>,
    bad: u64,
    last_id: Option<u64>,
    counter: i32,
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn values(&mut self, n: u16) -> Vec<PropValue> {
        (0..n)
            .map(|i| {
                self.counter += 1;
                PropValue {
                    prop: PROPS[usize::from(i) % PROPS.len()],
                    // An absent area and area 0 are the same slot.
                    area_id: [None, Some(0), Some(1)][usize::from(i / 3) % 3],
                    int32_values: vec![self.counter],
                    ..PropValue::default()
                }
            })
            .collect()
    }

    /// Puts `payload` on the wire in the guest's framing: hex up to 0xffff bytes, the
    /// big-endian header from 64 KiB (and when `big`).
    fn put(&mut self, payload: Vec<u8>, big: bool, junk: bool) {
        let mut bytes = if big || payload.len() > 0xffff {
            (payload.len() as u32 | 0x8000_0000).to_be_bytes().to_vec()
        } else {
            format!("{:04x}", payload.len()).into_bytes()
        };
        bytes.extend_from_slice(&payload);
        self.sent_pos += bytes.len();
        self.wire.extend(bytes);
        self.frames.push_back(Wired { end: self.sent_pos, payload, junk });
    }

    fn say(&mut self, msg: Message, big: bool) {
        self.put(msg.encode(), big, false);
    }

    /// What a delivered frame does to the model, and the replies the tracker owes for it.
    fn take(&mut self, f: Wired, owed: &mut Vec<(u64, Message)>, abandoned: &mut Vec<u64>) -> Result<(), Failure> {
        let Ok(msg) = Message::decode(&f.payload) else {
            if !f.junk {
                return Err(breach("bad-counted", "the model's own message didn't decode"));
            }
            self.bad += 1;
            return Ok(());
        };
        if f.junk {
            return Err(breach("bad-counted", "the model's junk decoded"));
        }
        let records =
            msg.is(MsgType::SetPropertyAsync) || (msg.ok() && (msg.is(MsgType::GetPropertyResp) || msg.is(MsgType::GetPropertyAllResp)));
        if records {
            for v in &msg.values {
                self.values.insert((v.prop, v.area()), v.clone());
            }
        }
        if let Some(i) = self.pending.iter().position(|p| p.reply == msg.msg_type) {
            let p = self.pending.remove(i);
            if p.abandoned {
                abandoned.push(p.id);
            } else {
                owed.push((p.id, msg));
            }
        }
        Ok(())
    }

    fn deliver(&mut self, n: usize) -> Result<(), Failure> {
        let piece: Vec<u8> = self.wire.drain(..n).collect();
        self.delivered_pos += n;
        let payloads = self.mirror.push(&piece);
        let got = self.tracker.feed(&piece);
        let mut done = Vec::new();
        while self.frames.front().is_some_and(|f| f.end <= self.delivered_pos) {
            done.extend(self.frames.pop_front());
        }
        if payloads.len() != done.len() || payloads.iter().zip(&done).any(|(p, f)| *p != f.payload) {
            return Err(breach(
                "frames-whole",
                format!("the deframer returned {} payloads for the {} frames the guest completed", payloads.len(), done.len()),
            ));
        }
        let (mut owed, mut dropped) = (Vec::new(), Vec::new());
        for f in done {
            self.take(f, &mut owed, &mut dropped)?;
        }
        if self.tracker.bad_frames != self.bad {
            return Err(breach("bad-counted", format!("bad_frames is {}, {} frames didn't decode", self.tracker.bad_frames, self.bad)));
        }
        if let Some((id, _)) = got.iter().find(|(id, _)| dropped.contains(id)) {
            return Err(breach("abandoned-dropped", format!("the reply of abandoned command {id} was returned")));
        }
        if got != owed {
            let ids = |v: &[(u64, Message)]| v.iter().map(|(id, _)| *id).collect::<Vec<_>>();
            return Err(breach("fifo-by-type", format!("replies for commands {:?}, the model expects {:?}", ids(&got), ids(&owed))));
        }
        let held: Vec<&PropValue> = self.tracker.values().collect();
        if held.len() != self.values.len() || held.iter().zip(self.values.values()).any(|(a, b)| *a != b) {
            return Err(breach("latest-value", format!("the tracker holds {} values, the model {}", held.len(), self.values.len())));
        }
        for (&(prop, area), want) in &self.values {
            if self.tracker.value(prop, area) != Some(want) {
                return Err(breach("latest-value", format!("value({prop:#x}, {area}) isn't the guest's last")));
            }
        }
        Ok(())
    }
}

pub struct VhalHost;

impl Host for VhalHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench {
            tracker: Tracker::default(),
            mirror: Deframer::default(),
            wire: VecDeque::new(),
            frames: VecDeque::new(),
            sent_pos: 0,
            delivered_pos: 0,
            cmds: VecDeque::new(),
            pending: Vec::new(),
            values: BTreeMap::new(),
            bad: 0,
            last_id: None,
            counter: 0,
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Command { kind } => {
                let msg = match kind {
                    0 => Message::get_property(PROPS[0], 0),
                    1 => Message::set_property(PropValue { prop: PROPS[1], int32_values: vec![3], ..PropValue::default() }),
                    2 => Message::get_config_all(),
                    3 => Message::get_property_all(),
                    4 => Message { msg_type: MsgType::DebugCmd as i32, debug_commands: vec!["x".into()], ..Message::default() },
                    _ => Message { msg_type: UNKNOWN_CMD, ..Message::default() },
                };
                let id = b.tracker.expect(&msg);
                match (id, reply_type(msg.msg_type)) {
                    (Some(id), Some(reply)) => {
                        if b.last_id.is_some_and(|last| id <= last) {
                            return Err(breach("fifo-by-type", format!("command id {id} after {:?}", b.last_id)));
                        }
                        b.last_id = Some(id);
                        b.pending.push(Pend { id, reply: reply as i32, abandoned: false });
                        while b.pending.len() > 64 {
                            b.pending.remove(0);
                        }
                    }
                    (None, None) => {}
                    (id, reply) => {
                        return Err(breach("fifo-by-type", format!("expect gave {id:?} for a command with reply type {reply:?}")));
                    }
                }
                b.cmds.push_back(Cmd { msg_type: msg.msg_type });
                json!({ "registered": id })
            }
            Act::Reply { status, values, big } => {
                let Some(cmd) = b.cmds.pop_front() else { return Ok(json!({ "skip": true })) };
                let msg_type = reply_type(cmd.msg_type).map_or(UNKNOWN_RESP, |t| t as i32);
                let carries = msg_type == MsgType::GetPropertyResp as i32 || msg_type == MsgType::GetPropertyAllResp as i32;
                let status = if msg_type == UNKNOWN_RESP { Some(2) } else { status };
                let values = if carries { b.values(values) } else { Vec::new() };
                b.say(Message { msg_type, status, values, ..Message::default() }, big);
                json!({ "reply": msg_type })
            }
            Act::Async { values, big } => {
                let values = b.values(values);
                b.say(Message { msg_type: MsgType::SetPropertyAsync as i32, values, ..Message::default() }, big);
                json!({ "async": true })
            }
            Act::Stray { ty, values } => {
                let values = b.values(values);
                b.say(Message { msg_type: ty, status: Some(0), values, ..Message::default() }, false);
                json!({ "stray": ty })
            }
            Act::Junk { big } => {
                // The truncated message of `vhal`'s own tests.
                b.put(vec![0x08, 0x08, 0x2a, 0x05, 0x08], big, true);
                json!({ "junk": true })
            }
            Act::Abandon { which } => {
                let open: Vec<usize> = (0..b.pending.len()).filter(|&i| !b.pending[i].abandoned).collect();
                if open.is_empty() {
                    return Ok(json!({ "skip": true }));
                }
                let i = open[usize::from(which) % open.len()];
                b.pending[i].abandoned = true;
                if !b.planted {
                    b.tracker.abandon(b.pending[i].id);
                }
                json!({ "abandoned": b.pending[i].id })
            }
            Act::Deliver { n } => {
                let n = if n == 0 { b.wire.len() } else { usize::from(n).min(b.wire.len()) };
                b.deliver(n)?;
                json!({ "delivered": n, "left": b.wire.len() })
            }
            Act::Reset => {
                b.tracker.reset();
                b.mirror = Deframer::default();
                b.wire.clear();
                b.frames.clear();
                b.delivered_pos = b.sent_pos;
                b.cmds.clear();
                b.pending.clear();
                b.values.clear();
                b.bad = 0;
                if b.tracker.bad_frames != 0 || b.tracker.values().next().is_some() {
                    return Err(breach("latest-value", "a reset left values or counts behind"));
                }
                json!({ "reset": true })
            }
        })
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({
            "wire": b.wire.len(),
            "frames": b.frames.len(),
            "cmds": b.cmds.len(),
            "pending": b.pending.len(),
            "values": b.values.len(),
            "bad": b.bad,
        }))
    }
}

pub struct VhalTest;

impl Test for VhalTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "vhal".into(),
            description: Some(
                "emu_proto::vhal: the guest's frames in two framings, split anywhere, and the tracker's replies and values".into(),
            ),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["vhal".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("vhal", VhalHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for kind in 0..6 {
            c.push(Choice::exact(Act::Command { kind }).weight(if kind == 5 { 1 } else { 2 }));
        }
        for status in [Some(0), None, Some(1)] {
            for values in [1, 4, 600, 9000] {
                // The 9000 values make a frame over 64 KiB: it can only use the big-endian header.
                c.push(Choice::exact(Act::Reply { status, values, big: false }).weight(if values == 9000 { 1 } else { 3 }));
            }
        }
        c.push(Choice::exact(Act::Reply { status: Some(0), values: 2, big: true }).weight(2));
        c.push(Choice::exact(Act::Async { values: 2, big: false }).weight(2));
        c.push(Choice::exact(Act::Async { values: 5, big: true }));
        for ty in [MsgType::GetPropertyResp as i32, MsgType::SetPropertyResp as i32, MsgType::DebugResp as i32] {
            c.push(Choice::exact(Act::Stray { ty, values: 2 }));
        }
        c.push(Choice::exact(Act::Junk { big: false }));
        c.push(Choice::exact(Act::Junk { big: true }));
        for which in [0, 1, 2] {
            c.push(Choice::exact(Act::Abandon { which }).weight(2));
        }
        c.push(Choice::exact(Act::Reset));
        for n in [0, 1, 3, 4, 5, 100, 4096] {
            c.push(Choice::exact(Act::Deliver { n }).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("vhal", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
