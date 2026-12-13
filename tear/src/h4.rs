//! `bt-h4`: the Bluetooth controller's UART framing, `emu_vmm::bt::h4::Parser`, as the guest's
//! `bt_vhci_forwarder` feeds it: HCI packets of the five types are written one after another to
//! the `bluetooth` port, and the bytes reach the parser in pieces the model picks.
//!
//! `Send` puts a packet of `kind` and `len` payload bytes on the stream (the payload's bytes run
//! through the values of the type bytes, so a payload is never mistaken for the start of a packet
//! by luck); `BadType` puts a byte that is no packet type between two packets; `Deliver` hands the
//! parser `n` bytes; `Clear` is the guest closing the port: the parser's partial packet is
//! dropped and so is whatever the old connection had not yet delivered.
//!
//! Invariants:
//! - `round-trip`: the packets come out whole and in order, with their type and header, for any
//!   split of the bytes, and a packet comes out as soon as its last byte arrives, not before.
//! - `clear-resets`: after a `Clear`, no byte from before it is part of a packet.
//! - `skipped-counted`: every byte that is no packet type where one is expected is skipped and
//!   counted in `skipped`, and no other byte is.
//!
//! `--plant-bug` keeps the partial buffer on a clear.

use std::collections::VecDeque;

use emu_vmm::bt::h4::{Kind, Packet, Parser, frame};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "clear-keeps-partial";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// A packet of `kind` (1 command, 2 ACL data, 3 SCO data, 4 event, 5 ISO data) with `len`
    /// payload bytes (cut to the type's largest) and, for ISO, `flags` in the length's top bits.
    Send { kind: u8, len: u16, flags: u8 },
    /// A byte that isn't a packet type, between two packets.
    BadType { byte: u8 },
    /// `n` bytes of the stream reach the parser (0: all of them).
    Deliver { n: u16 },
    /// The guest closed the port.
    Clear,
}

/// One thing on the stream: a packet, or a byte that is none.
enum Item {
    Packet(Packet),
    Junk,
}

struct Wired {
    /// Where the item starts and ends in the stream.
    start: usize,
    end: usize,
    item: Item,
}

pub struct Bench {
    parser: Parser,
    wire: VecDeque<u8>,
    items: VecDeque<Wired>,
    sent_pos: usize,
    delivered_pos: usize,
    /// The junk bytes the parser must have skipped by now.
    skipped: u64,
    /// A clear dropped a partial packet.
    cleared_partial: bool,
    counter: u8,
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn put(&mut self, bytes: Vec<u8>, item: Item) {
        let start = self.sent_pos;
        self.sent_pos += bytes.len();
        self.wire.extend(bytes);
        self.items.push_back(Wired { start, end: self.sent_pos, item });
    }

    fn deliver(&mut self, n: usize) -> Result<(), Failure> {
        let piece: Vec<u8> = self.wire.drain(..n).collect();
        self.delivered_pos += n;
        let got = self.parser.push(&piece);
        let mut want = Vec::new();
        while self.items.front().is_some_and(|w| w.end <= self.delivered_pos) {
            match self.items.pop_front().map(|w| w.item) {
                Some(Item::Packet(p)) => want.push(p),
                Some(Item::Junk) => self.skipped += 1,
                None => {}
            }
        }
        if got != want {
            let name = if self.cleared_partial { "clear-resets" } else { "round-trip" };
            return Err(breach(
                name,
                format!("the parser returned {} packets, the stream completed {}: {got:?} against {want:?}", got.len(), want.len()),
            ));
        }
        if self.parser.skipped != self.skipped {
            return Err(breach(
                "skipped-counted",
                format!("skipped {} bytes, the stream held {} that are no packet type", self.parser.skipped, self.skipped),
            ));
        }
        Ok(())
    }
}

pub struct H4Host;

impl Host for H4Host {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench {
            parser: Parser::default(),
            wire: VecDeque::new(),
            items: VecDeque::new(),
            sent_pos: 0,
            delivered_pos: 0,
            skipped: 0,
            cleared_partial: false,
            counter: 0,
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Send { kind, len, flags } => {
                let (kind, header, max) = match kind {
                    1 => (Kind::Command, 3, 255),
                    2 => (Kind::Acl, 4, 65535),
                    3 => (Kind::Sco, 3, 255),
                    4 => (Kind::Event, 2, 255),
                    _ => (Kind::Iso, 4, 0x3fff),
                };
                let len = usize::from(len).min(max);
                let mut bytes = vec![0x11, 0x22, 0x33, 0x44];
                bytes.truncate(header);
                // The length field, as the type lays it out.
                match kind {
                    Kind::Command | Kind::Sco => bytes[2] = len as u8,
                    Kind::Event => bytes[1] = len as u8,
                    Kind::Acl => bytes[2..4].copy_from_slice(&(len as u16).to_le_bytes()),
                    Kind::Iso => bytes[2..4].copy_from_slice(&((len as u16) | (u16::from(flags & 3) << 14)).to_le_bytes()),
                }
                for _ in 0..len {
                    b.counter = (b.counter + 1) % 7;
                    bytes.push(b.counter);
                }
                b.put(frame(kind, &bytes), Item::Packet(Packet { kind, bytes }));
                json!({ "sent": len })
            }
            Act::BadType { byte } => {
                // 0, 6 and up: never 1 to 5.
                let byte = if (1..=5).contains(&byte) { 0 } else { byte };
                b.put(vec![byte], Item::Junk);
                json!({ "junk": byte })
            }
            Act::Deliver { n } => {
                let n = if n == 0 { b.wire.len() } else { usize::from(n).min(b.wire.len()) };
                b.deliver(n)?;
                json!({ "delivered": n, "left": b.wire.len() })
            }
            Act::Clear => {
                // What the parser holds is the packet cut by the last delivery, if any.
                let in_packet = b.items.front().is_some_and(|w| w.start < b.delivered_pos && matches!(w.item, Item::Packet(_)));
                if !b.planted {
                    b.parser.clear();
                }
                b.wire.clear();
                b.items.clear();
                b.sent_pos = b.delivered_pos;
                b.cleared_partial |= in_packet;
                json!({ "cleared": true, "partial": in_packet })
            }
        })
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "wire": b.wire.len(), "items": b.items.len(), "skipped": b.skipped }))
    }
}

pub struct H4Test;

impl Test for H4Test {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "bt-h4".into(),
            description: Some("emu_vmm::bt::h4::Parser: HCI packets of the five types, bytes split anywhere, junk between, a close".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["h4".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("h4", H4Host)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for kind in 1..=5 {
            for len in [0, 1, 20, 255] {
                c.push(Choice::exact(Act::Send { kind, len, flags: 0 }).weight(2));
            }
        }
        c.push(Choice::exact(Act::Send { kind: 2, len: 1000, flags: 0 }));
        c.push(Choice::exact(Act::Send { kind: 5, len: 9, flags: 3 }));
        c.push(Choice::exact(Act::Send { kind: 5, len: 300, flags: 1 }));
        for byte in [0, 6, 0xff] {
            c.push(Choice::exact(Act::BadType { byte }));
        }
        c.push(Choice::exact(Act::Clear));
        for n in [0, 1, 2, 3, 4, 5, 17, 300] {
            c.push(Choice::exact(Act::Deliver { n }).weight(4));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("h4", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
