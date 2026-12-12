//! `adb-wire`: the host side of the adb wire protocol, `emu_proto::adb_wire` (as `sim_core::adb_wire`)'s `Decoder`,
//! `Handshake` and `Stream`, composed as `sim-android`'s native transport composes them
//! (`crates/sim-android/src/adb/native.rs`: `connect` feeds the handshake and then sets the
//! decoder's checksum and size from the device's `CNXN`; `Chan::read` acks each write; a pooled
//! connection carries one stream after another), against a fake adbd in the model.
//!
//! The device's bytes reach the host in pieces the model picks (one byte, a header, everything),
//! so every split of a message is tried; streams on one connection follow each other, and the
//! device's messages for an earlier stream (a late `WRTE`, a late `CLSE`) arrive on the next.
//!
//! Invariants:
//! - `split-invariant`: the host decodes exactly the messages the device sent, in order, however
//!   the bytes were split.
//! - `auth-order`: the host answers the first token with a signature, the second with its public
//!   key, and refuses the third.
//! - `data-in-order`: the bytes the host reads on a stream are the device's writes on it, in order;
//!   nothing meant for another stream.
//! - `ack-each`: every device write on the open stream gets one `OKAY` with the stream's ids.
//! - `flow-control`: a host write goes only once the device took the last one, and never before the
//!   stream opened (one crossing the device's `CLSE` on the wire is legal).
//!
//! `--plant-bug` feeds the decoder each piece twice when the piece is a single byte.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::adb_wire::{
    self as wire, A_AUTH, A_CLSE, A_CNXN, A_OKAY, A_WRTE, AUTH_RSAPUBLICKEY, AUTH_SIGNATURE, AUTH_TOKEN, Decoder, Event, Handshake,
    Message, Step, Stream,
};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "byte-fed-twice";
/// The device's stream id, the same for every stream (adbd counts its own).
const REMOTE: u32 = 77;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// The device asks for a signature (`AUTH` with a token).
    Token,
    /// The device's `CNXN`: old (checksums) or current, and its max payload.
    Connect { old: bool },
    /// The host opens the next stream on this connection.
    Open,
    /// The device accepts (`OKAY`) or refuses (`CLSE`) the open stream.
    Accept { ok: bool },
    /// The device writes `len` bytes on the open stream (or, `late`, on the one before it).
    DevWrite { len: u16, late: bool },
    /// The device takes the host's last write.
    DevAck,
    /// The device closes the open stream (or, `late`, the one before it again).
    DevClose { late: bool },
    /// The host writes `len` bytes, if its stream lets it.
    HostWrite { len: u16 },
    /// The host closes its stream.
    HostClose,
    /// `n` bytes of what the device sent reach the host (0: all of them).
    Deliver { n: u8 },
}

/// What the fake adbd knows.
#[derive(Default)]
struct Adbd {
    /// Tokens sent.
    tokens: u32,
    /// Tokens the host has decoded: its answers are to the last of them.
    seen: u32,
    online: bool,
    /// The host's id for the open stream, and the one before it.
    open: Option<u32>,
    prev: Option<u32>,
    accepted: bool,
    closed: bool,
    /// A host write the device hasn't acked.
    owes_ack: bool,
    /// Device writes the host hasn't acked.
    unacked: u32,
    /// What it sent on the open stream, for `data-in-order`.
    sent_data: Vec<u8>,
    counter: u8,
}

pub struct Bench {
    dev: Adbd,
    wire_bytes: VecDeque<u8>,
    /// Every message the device sent, encoded, in order, not yet decoded by the host.
    in_flight: VecDeque<Message>,
    dec: Decoder,
    hs: Handshake,
    online: bool,
    hs_refused: bool,
    stream: Option<Stream>,
    next_local: u32,
    /// What the host read on the open stream.
    got: Vec<u8>,
    /// Host writes in flight to the device (the model delivers host-to-device at once).
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn send(&mut self, m: Message) {
        self.wire_bytes.extend(m.encode());
        self.in_flight.push_back(m);
    }

    fn payload(&mut self, len: u16) -> Vec<u8> {
        (0..len)
            .map(|_| {
                self.dev.counter = self.dev.counter.wrapping_add(1);
                self.dev.counter
            })
            .collect()
    }

    /// A message from the host to the device: the fake adbd's side of it.
    fn deliver_to_device(&mut self, m: &Message) -> Result<(), Failure> {
        match m.command {
            A_AUTH if m.arg0 == AUTH_SIGNATURE => {
                if self.dev.seen != 1 {
                    return Err(breach("auth-order", format!("a signature after token {}", self.dev.seen)));
                }
            }
            A_AUTH if m.arg0 == AUTH_RSAPUBLICKEY => {
                if self.dev.seen != 2 {
                    return Err(breach("auth-order", format!("the public key after token {}", self.dev.seen)));
                }
            }
            A_OKAY => {
                if Some(m.arg0) != self.dev.open || m.arg1 != REMOTE {
                    return Err(breach("ack-each", format!("OKAY({}, {}) for stream {:?}", m.arg0, m.arg1, self.dev.open)));
                }
                if self.dev.unacked == 0 {
                    return Err(breach("ack-each", "an OKAY for no device write"));
                }
                self.dev.unacked -= 1;
            }
            // A write that crosses the device's `CLSE` on the wire is legal; adbd drops it.
            A_WRTE if self.dev.closed => {}
            A_WRTE => {
                if !self.dev.accepted || self.dev.owes_ack {
                    return Err(breach(
                        "flow-control",
                        format!("a host write with accepted {}, last unacked {}", self.dev.accepted, self.dev.owes_ack),
                    ));
                }
                self.dev.owes_ack = true;
            }
            _ => {}
        }
        Ok(())
    }

    /// Decodes whatever whole messages have arrived and hands each to the host's state machine.
    fn pump(&mut self) -> Result<(), Failure> {
        loop {
            let m = match self.dec.message() {
                Ok(Some(m)) => m,
                Ok(None) => return Ok(()),
                Err(e) => return Err(breach("split-invariant", format!("the host's decoder failed: {e}"))),
            };
            let Some(want) = self.in_flight.pop_front() else {
                return Err(breach("split-invariant", format!("decoded {m:?}, which the device never sent")));
            };
            if m != want {
                return Err(breach("split-invariant", format!("decoded {m:?}, the device sent {want:?}")));
            }
            if !self.online {
                if self.hs_refused {
                    continue;
                }
                if m.command == A_AUTH {
                    self.dev.seen += 1;
                }
                let mut sign = |token: &[u8]| token.iter().rev().copied().collect::<Vec<u8>>();
                match self.hs.on(m, &mut sign, "QUFBQQ== host@simee", true) {
                    Ok(Step::Send(reply)) => self.deliver_to_device(&reply)?,
                    Ok(Step::Online(device)) => {
                        self.dec.check = device.checks_sums();
                        self.dec.max_payload = wire::MAX_PAYLOAD.max(device.max_payload);
                        self.online = true;
                    }
                    Err(e) => {
                        if self.dev.seen != 3 {
                            return Err(breach("auth-order", format!("the handshake ended after token {}: {e}", self.dev.seen)));
                        }
                        self.hs_refused = true;
                    }
                }
                continue;
            }
            let Some(stream) = self.stream.as_mut() else { continue };
            let local = stream.local;
            match stream.on(m.clone()) {
                Ok(Event::Data { bytes, ack }) => {
                    if m.arg1 != local {
                        return Err(breach("data-in-order", format!("stream {local} took a write for stream {}", m.arg1)));
                    }
                    self.got.extend_from_slice(&bytes);
                    if !self.dev.sent_data.starts_with(&self.got) {
                        return Err(breach(
                            "data-in-order",
                            format!("stream {local} read {} bytes that aren't the device's", self.got.len()),
                        ));
                    }
                    self.deliver_to_device(&ack)?;
                }
                Ok(_) => {}
                Err(e) => return Err(breach("data-in-order", format!("stream {local} refused {m:?}: {e}"))),
            }
        }
    }
}

pub struct AdbHost;

impl Host for AdbHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let mut hs = Handshake::default();
        let _cnxn = hs.start();
        Ok(Bench {
            dev: Adbd::default(),
            wire_bytes: VecDeque::new(),
            in_flight: VecDeque::new(),
            dec: Decoder::default(),
            hs,
            online: false,
            hs_refused: false,
            stream: None,
            next_local: 1,
            got: Vec::new(),
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Token => {
                if b.dev.online || b.dev.tokens >= 3 {
                    return Ok(json!({ "skip": true }));
                }
                b.dev.tokens += 1;
                let token: Vec<u8> = (0..wire::TOKEN_SIZE).map(|i| i as u8 ^ b.dev.tokens as u8).collect();
                b.send(Message::new(A_AUTH, AUTH_TOKEN, 0, token));
                json!({ "token": b.dev.tokens })
            }
            Act::Connect { old } => {
                if b.dev.online || b.dev.tokens >= 3 {
                    return Ok(json!({ "skip": true }));
                }
                b.dev.online = true;
                let version = if old { 0x0100_0000 } else { wire::VERSION };
                b.send(Message::new(A_CNXN, version, wire::MAX_PAYLOAD_V1, "device::features=shell_v2"));
                json!({ "online": true })
            }
            Act::Open => {
                if !b.online {
                    return Ok(json!({ "skip": true }));
                }
                let (stream, msg) = Stream::open(b.next_local, "shell,v2,raw:true");
                b.next_local += 1;
                b.deliver_to_device(&msg)?;
                b.dev.prev = b.dev.open.take().filter(|_| !b.dev.closed).or(b.dev.prev);
                b.dev.prev = b.stream.as_ref().map(|s| s.local).or(b.dev.prev);
                b.dev.open = Some(stream.local);
                b.dev.accepted = false;
                b.dev.closed = false;
                b.dev.owes_ack = false;
                b.dev.unacked = 0;
                b.dev.sent_data.clear();
                b.got.clear();
                b.stream = Some(stream);
                json!({ "local": b.next_local - 1 })
            }
            Act::Accept { ok } => {
                let Some(local) = b.dev.open.filter(|_| !b.dev.accepted && !b.dev.closed) else { return Ok(json!({ "skip": true })) };
                if ok {
                    b.dev.accepted = true;
                    b.send(Message::new(A_OKAY, REMOTE, local, Vec::new()));
                } else {
                    b.dev.closed = true;
                    b.send(Message::new(A_CLSE, 0, local, Vec::new()));
                }
                json!({ "accepted": ok })
            }
            Act::DevWrite { len, late } => {
                let target = if late { b.dev.prev } else { b.dev.open.filter(|_| b.dev.accepted && !b.dev.closed) };
                let Some(local) = target else { return Ok(json!({ "skip": true })) };
                let data = b.payload(len);
                if !late {
                    b.dev.sent_data.extend_from_slice(&data);
                    b.dev.unacked += 1;
                }
                b.send(Message::new(A_WRTE, REMOTE, local, data));
                json!({ "wrote": len, "late": late })
            }
            Act::DevAck => {
                let Some(local) = b.dev.open.filter(|_| b.dev.owes_ack && !b.dev.closed) else { return Ok(json!({ "skip": true })) };
                b.dev.owes_ack = false;
                b.send(Message::new(A_OKAY, REMOTE, local, Vec::new()));
                json!({ "acked": true })
            }
            Act::DevClose { late } => {
                let target = if late { b.dev.prev } else { b.dev.open.filter(|_| b.dev.accepted && !b.dev.closed) };
                let Some(local) = target else { return Ok(json!({ "skip": true })) };
                if !late {
                    b.dev.closed = true;
                }
                b.send(Message::new(A_CLSE, REMOTE, local, Vec::new()));
                json!({ "closed": local })
            }
            Act::HostWrite { len } => {
                let Some(stream) = b.stream.as_mut() else { return Ok(json!({ "skip": true })) };
                let data = vec![0xa5; usize::from(len)];
                match stream.write(&data) {
                    Ok(msg) => {
                        b.deliver_to_device(&msg)?;
                        json!({ "wrote": len })
                    }
                    Err(e) => {
                        // Refused: it must be one of the cases flow control forbids.
                        let s = b.stream.as_ref().map(|s| (s.remote.is_some(), s.unacked, s.closed));
                        if let Some((true, false, false)) = s {
                            return Err(breach("flow-control", format!("an open, idle stream refused a write: {e}")));
                        }
                        json!({ "refused": true })
                    }
                }
            }
            Act::HostClose => {
                let Some(stream) = b.stream.as_mut() else { return Ok(json!({ "skip": true })) };
                if stream.closed {
                    return Ok(json!({ "skip": true }));
                }
                let _clse = stream.close();
                json!({ "closed": true })
            }
            Act::Deliver { n } => {
                let n = if n == 0 { b.wire_bytes.len() } else { usize::from(n).min(b.wire_bytes.len()) };
                let piece: Vec<u8> = b.wire_bytes.drain(..n).collect();
                b.dec.feed(&piece);
                if b.planted && piece.len() == 1 {
                    b.dec.feed(&piece);
                }
                b.pump()?;
                json!({ "delivered": n, "left": b.wire_bytes.len() })
            }
        })
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let s = b.stream.as_ref().map(|s| json!([s.local, s.remote, s.unacked, s.closed]));
        Some(json!({ "online": b.online, "stream": s, "got": b.got.len(), "wire": b.wire_bytes.len(), "in_flight": b.in_flight.len() }))
    }
}

pub struct AdbWireTest;

impl Test for AdbWireTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "adb-wire".into(),
            description: Some("emu_proto::adb_wire: the handshake and streams on one connection, bytes split anywhere".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["adb".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("adb", AdbHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Token),
            Choice::exact(Act::Connect { old: false }).weight(2),
            Choice::exact(Act::Connect { old: true }),
            Choice::exact(Act::Open).weight(2),
            Choice::exact(Act::Accept { ok: true }).weight(3),
            Choice::exact(Act::Accept { ok: false }),
            Choice::exact(Act::DevAck).weight(2),
            Choice::exact(Act::DevClose { late: false }),
            Choice::exact(Act::DevClose { late: true }),
            Choice::exact(Act::HostClose),
        ];
        for len in [0, 1, 300] {
            c.push(Choice::exact(Act::DevWrite { len, late: false }).weight(2));
            c.push(Choice::exact(Act::HostWrite { len }));
        }
        c.push(Choice::exact(Act::DevWrite { len: 5, late: true }));
        for n in [0, 1, 7, 24, 25, 200] {
            c.push(Choice::exact(Act::Deliver { n }).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("adb", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
