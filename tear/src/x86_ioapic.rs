//! `x86-ioapic`: interrupts from a device's line to the guest's handler and back, through the real I/O
//! APIC (`emu_vmm::x86::ioapic::Ioapic`), on a hypervisor that delivers like KVM (#4817).
//!
//! `emu-ioapic`'s proofs cover one input's step. This model covers the round trip: the message the
//! IOAPIC sends lands later, a vector already waiting in the local APIC swallows a second one, and the
//! end of an interrupt comes back only for a vector the IOAPIC announced (`Inject::route`), after
//! devices have had time to move their lines. The guest is one CPU whose driver masks, moves vectors
//! and changes trigger modes the way Linux does: masked while it writes, and no new vector while an
//! EOI is outstanding. No threads: a replay is exact. Not covered: several CPUs and destinations,
//! inputs that share a vector, and the hypervisor's own local APIC.
//!
//! Actions: `Rise { pin }`, `Fall { pin }` (a device's line), `Land { n }` (a message on its way
//! reaches the local APIC, in any order), `Take` (the CPU starts the best waiting vector), `Ack` (the
//! running handler has its device lower a level line), `End` (its EOI, which leaves for the VMM),
//! `Exit` (the VMM gets it), `Mask`, `Unmask`, `Move { pin }` (the other vector), `Trigger { pin }`
//! (edge to level and back), `Direct { pin }` (the EOI register, as Linux clears an input), `Settle`
//! (unmask all, then handle until nothing is left).
//!
//! `--plant-bug` (`no-resend`): what the IOAPIC sends again at an EOI is lost.
//!
//! Invariants: `served`: a raised, unmasked level line has its interrupt on the way or in service, with
//! an EOI that will come back; `stuck`: so does every input that waits for an EOI; `edge`: a rising edge
//! sends once, at once or when unmasked; `once`: a level input sends nothing while it waits for an
//! EOI; `masked`: a masked input sends nothing; `quiet`: with every interrupt handled and every device
//! acknowledged, nothing is left, after no more handler runs than there was work.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};

use emu_vmm::bus::MmioDevice;
use emu_vmm::irq::IrqLine;
use emu_vmm::x86::inject::{Inject, Interrupt};
use emu_vmm::x86::ioapic::Ioapic;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "no-resend";
const PINS: usize = 3;
/// The IOAPIC inputs in use, and each one's two vectors: a priority class of its own.
const GSI: [u8; PINS] = [4, 9, 23];
const VECTORS: [[u8; 2]; PINS] = [[0x31, 0x32], [0x41, 0x42], [0x51, 0x52]];

const IOREGSEL: u64 = 0x00;
const IOWIN: u64 = 0x10;
const EOI: u64 = 0x40;
const REMOTE_IRR: u32 = 1 << 14;
const LEVEL: u32 = 1 << 15;
const MASKED: u32 = 1 << 16;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Rise { pin: usize },
    Fall { pin: usize },
    Land { n: usize },
    Take,
    Ack,
    End,
    Exit,
    Mask { pin: usize },
    Unmask { pin: usize },
    Move { pin: usize },
    Trigger { pin: usize },
    Direct { pin: usize },
    Settle,
}

/// What the IOAPIC hands to the hypervisor.
#[derive(Default)]
struct Wire {
    /// Messages sent and not landed.
    sent: Vec<u8>,
    /// Messages sent since the last check.
    new: Vec<u8>,
    /// The level-triggered vector each input announced.
    routes: [Option<u8>; PINS],
}

#[derive(Default)]
struct Hypervisor(Mutex<Wire>);

impl Hypervisor {
    fn wire(&self) -> MutexGuard<'_, Wire> {
        self.0.lock().expect("wire")
    }
}

impl Inject for Hypervisor {
    /// Always yes, like KVM's. `x86-ioapic-refused` has a CPU that says no.
    fn inject(&self, irq: Interrupt) -> bool {
        let mut w = self.wire();
        w.sent.push(irq.vector);
        w.new.push(irq.vector);
        true
    }

    fn route(&self, pin: u32, irq: Option<Interrupt>) {
        let pin = GSI.iter().position(|&g| u32::from(g) == pin).expect("an input in use");
        self.wire().routes[pin] = irq.map(|i| i.vector);
    }
}

/// Whether an edge input has a rising edge it hasn't sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owed {
    No,
    Yes,
    /// The input became edge-triggered with its line up: sending that once is allowed.
    Maybe,
}

fn pin_of(vector: u8) -> usize {
    VECTORS.iter().position(|v| v.contains(&vector)).expect("a vector in use")
}

pub struct Board {
    ioapic: Arc<Ioapic>,
    hv: Arc<Hypervisor>,
    lines: Vec<Arc<dyn IrqLine>>,
    up: [bool; PINS],
    owed: [Owed; PINS],
    /// The local APIC: vectors waiting and in service.
    irr: BTreeSet<u8>,
    isr: BTreeSet<u8>,
    /// An EOI that has left the local APIC and not reached the IOAPIC. The CPU is out of the guest.
    eoi: Option<u8>,
    bug: bool,
}

impl Board {
    fn new(bug: bool) -> Board {
        let hv = Arc::new(Hypervisor::default());
        let ioapic = Arc::new(Ioapic::new(hv.clone()));
        let lines = GSI.iter().map(|&g| ioapic.gsi(u32::from(g))).collect();
        let mut b = Board {
            ioapic,
            hv,
            lines,
            up: [false; PINS],
            owed: [Owed::No; PINS],
            irr: BTreeSet::new(),
            isr: BTreeSet::new(),
            eoi: None,
            bug,
        };
        // The first input edge-triggered, the others level.
        for (pin, v) in VECTORS.iter().enumerate() {
            b.program(pin, u32::from(v[0]) | if pin == 0 { 0 } else { LEVEL });
        }
        b
    }

    // The guest's register accesses.

    fn write(&self, reg: u8, v: u32) {
        self.ioapic.write(IOREGSEL, &[reg]);
        self.ioapic.write(IOWIN, &v.to_le_bytes());
    }

    /// The low half of an input's entry.
    fn entry(&self, pin: usize) -> u32 {
        let mut d = [0; 4];
        self.ioapic.write(IOREGSEL, &[0x10 + 2 * GSI[pin]]);
        self.ioapic.read(IOWIN, &mut d);
        u32::from_le_bytes(d)
    }

    fn low(&self, pin: usize, v: u32) {
        self.write(0x10 + 2 * GSI[pin], v);
    }

    fn program(&mut self, pin: usize, low: u32) {
        self.write(0x11 + 2 * GSI[pin], 0);
        self.low(pin, low);
    }

    /// Changes an entry the way Linux does: masked first, then what `new` makes of it, then as
    /// masked as it was.
    fn change(&mut self, pin: usize, new: impl FnOnce(&mut Board, u32) -> u32) {
        let was = self.entry(pin);
        self.low(pin, was | MASKED);
        let v = new(self, was);
        self.program(pin, v | MASKED);
        self.low(pin, (v & !MASKED) | (was & MASKED));
    }

    // The devices, the local APIC and the handler.

    fn set(&mut self, pin: usize, level: bool) {
        self.up[pin] = level;
        self.lines[pin].set(level);
    }

    fn land(&mut self, n: usize) {
        let mut w = self.hv.wire();
        if !w.sent.is_empty() {
            let n = n % w.sent.len();
            self.irr.insert(w.sent.remove(n));
        }
    }

    /// The vector the CPU would start now: the highest waiting, if its class is above what runs.
    fn next(&self) -> Option<u8> {
        let v = *self.irr.last()?;
        self.isr.last().is_none_or(|r| v >> 4 > r >> 4).then_some(v)
    }

    fn take(&mut self) {
        if let Some(v) = self.next() {
            self.irr.remove(&v);
            self.isr.insert(v);
        }
    }

    fn ack(&mut self) {
        if let Some(&v) = self.isr.last() {
            let pin = pin_of(v);
            if self.entry(pin) & LEVEL != 0 {
                self.set(pin, false);
            }
        }
    }

    /// The handler's EOI. KVM leaves the guest with it when a route has the vector.
    fn end(&mut self) {
        if let Some(v) = self.isr.pop_last() {
            self.eoi = self.hv.wire().routes.contains(&Some(v)).then_some(v);
        }
    }

    fn exit(&mut self) {
        if let Some(v) = self.eoi.take() {
            let before = self.hv.wire().sent.len();
            self.ioapic.eoi(v);
            if self.bug {
                self.hv.wire().sent.truncate(before);
            }
        }
    }

    /// Unmasks everything and handles interrupts until none is left; how many it handled.
    fn settle(&mut self) -> Result<usize, Failure> {
        for pin in 0..PINS {
            self.low(pin, self.entry(pin) & !MASKED);
        }
        // One in service, one waiting and one on the way for each vector, and one sent again.
        let most = 4 * 2 * PINS;
        for handled in 0..=most {
            while !self.hv.wire().sent.is_empty() {
                self.land(0);
            }
            self.take();
            if self.isr.is_empty() {
                return Ok(handled);
            }
            self.ack();
            self.end();
            self.exit();
        }
        Err(Failure::assert("quiet", format!("still interrupting after {most} handlers")))
    }

    fn step(&mut self, act: &Act) -> Result<(), Failure> {
        match *act {
            Act::Rise { pin } => self.set(pin, true),
            Act::Fall { pin } => self.set(pin, false),
            Act::Land { n } => self.land(n),
            Act::Take => self.take(),
            Act::Ack => self.ack(),
            Act::End => self.end(),
            Act::Exit => self.exit(),
            Act::Mask { pin } => self.low(pin, self.entry(pin) | MASKED),
            Act::Unmask { pin } => self.low(pin, self.entry(pin) & !MASKED),
            Act::Move { pin } => self.change(pin, |b, was| {
                if b.entry(pin) & REMOTE_IRR != 0 {
                    return was;
                }
                let v = VECTORS[pin];
                let other = if was & 0xff == u32::from(v[0]) { v[1] } else { v[0] };
                (was & !0xff) | u32::from(other)
            }),
            Act::Trigger { pin } => self.change(pin, |_, was| was ^ LEVEL),
            Act::Direct { pin } => self.change(pin, |b, was| {
                b.ioapic.write(EOI, &(was & 0xff).to_le_bytes());
                was
            }),
            Act::Settle => {
                self.settle()?;
            }
        }
        Ok(())
    }

    /// Whether `vector` is on its way, waiting or in service, or its EOI is on the way back.
    fn alive(&self, vector: u8) -> bool {
        self.hv.wire().sent.contains(&vector) || self.irr.contains(&vector) || self.isr.contains(&vector) || self.eoi == Some(vector)
    }
}

/// An input before an action.
#[derive(Clone, Copy)]
struct Before {
    entry: u32,
    up: bool,
    /// The EOI on its way to the IOAPIC is this input's.
    ending: bool,
}

impl Board {
    fn before(&self) -> [Before; PINS] {
        std::array::from_fn(|pin| {
            let entry = self.entry(pin);
            Before { entry, up: self.up[pin], ending: self.eoi == Some((entry & 0xff) as u8) }
        })
    }

    fn check(&mut self, act: &Act, was: [Before; PINS]) -> Result<usize, Failure> {
        let new = std::mem::take(&mut self.hv.wire().new);
        for (pin, was) in was.iter().enumerate() {
            let sent = new.iter().filter(|&&v| pin_of(v) == pin).count();
            let e = self.entry(pin);
            let (level, masked, vector) = (e & LEVEL != 0, e & MASKED != 0, (e & 0xff) as u8);
            let name = format!("input {}", GSI[pin]);
            if masked && sent != 0 {
                return Err(Failure::assert("masked", format!("{name} sent {sent} while masked")));
            }
            if level {
                self.owed[pin] = Owed::No;
                let returns = self.alive(vector) && self.hv.wire().routes[pin] == Some(vector);
                if e & REMOTE_IRR != 0 && !returns {
                    return Err(Failure::assert("stuck", format!("{name} waits for an EOI of {vector:#x} that can't come")));
                }
                if self.up[pin] && !masked && (e & REMOTE_IRR == 0 || !returns) {
                    return Err(Failure::assert("served", format!("{name} is raised, and {vector:#x} is nowhere")));
                }
                // Only an EOI ends the wait: the handler's, once it is out, or the register's.
                let waited = was.entry & (LEVEL | REMOTE_IRR) == LEVEL | REMOTE_IRR;
                let ended = match *act {
                    Act::Settle => true,
                    Act::Direct { pin: p } if p == pin => true,
                    Act::Exit => was.ending,
                    _ => false,
                };
                if waited && !ended && sent != 0 {
                    return Err(Failure::assert("once", format!("{name} sent {sent} more before its EOI")));
                }
                continue;
            }
            if matches!(act, Act::Settle) {
                // Every edge owed is sent as the inputs are unmasked.
                if sent > 1 || (sent == 1 && self.owed[pin] == Owed::No) || (sent == 0 && self.owed[pin] == Owed::Yes) {
                    return Err(Failure::assert("edge", format!("{name} sent {sent}, owed {:?}", self.owed[pin])));
                }
                self.owed[pin] = Owed::No;
                continue;
            }
            if was.entry & LEVEL != 0 && was.up {
                self.owed[pin] = Owed::Maybe;
            }
            if self.up[pin] && !was.up {
                self.owed[pin] = Owed::Yes;
            }
            let right = match self.owed[pin] {
                _ if masked => sent == 0,
                Owed::No => sent == 0,
                Owed::Yes => sent == 1,
                Owed::Maybe => sent <= 1,
            };
            if !right {
                return Err(Failure::assert("edge", format!("{name} sent {sent}, owed {:?}", self.owed[pin])));
            }
            if !masked {
                self.owed[pin] = Owed::No;
            }
        }
        if matches!(act, Act::Settle) {
            let waiting = (0..PINS).any(|pin| self.entry(pin) & REMOTE_IRR != 0 || (self.entry(pin) & LEVEL != 0 && self.up[pin]));
            if waiting || !self.irr.is_empty() || !self.hv.wire().sent.is_empty() || self.eoi.is_some() {
                return Err(Failure::assert("quiet", "work is left with nothing to interrupt for it".to_string()));
            }
        }
        Ok(new.len())
    }
}

pub struct IoapicHost;

impl Host for IoapicHost {
    type App = Board;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Board, Failure> {
        Ok(Board::new(ctx.bug.as_deref() == Some(BUG)))
    }

    fn act(&self, b: &mut Board, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let mut run = |act: &Act| {
            let was = b.before();
            b.step(act)?;
            b.check(act, was)
        };
        // The CPU runs no guest code before the VMM has seen its exit; a device may move first.
        let device = matches!(action, Act::Rise { .. } | Act::Fall { .. } | Act::Land { .. } | Act::Exit);
        let sent = if device { 0 } else { run(&Act::Exit)? } + run(&action)?;
        Ok(json!({ "sent": sent }))
    }

    fn observe(&self, b: &Board, _ctx: &HostCtx) -> Option<Value> {
        let entries: Vec<String> = (0..PINS).map(|pin| format!("{:#x}", b.entry(pin))).collect();
        Some(json!({ "entries": entries, "up": b.up, "irr": b.irr, "isr": b.isr, "sent": b.hv.wire().sent }))
    }
}

pub struct X86IoapicTest;

impl Test for X86IoapicTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-ioapic".into(),
            description: Some("emu_vmm::x86::ioapic::Ioapic between device lines and a local APIC that answers like KVM's".into()),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            hosts: vec!["ioapic".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ioapic", IoapicHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Land { n: 0 }).weight(8),
            Choice::exact(Act::Land { n: 1 }).weight(3),
            Choice::exact(Act::Take).weight(10),
            Choice::exact(Act::Ack).weight(6),
            Choice::exact(Act::End).weight(8),
            Choice::exact(Act::Exit).weight(3),
            Choice::exact(Act::Settle),
        ];
        for pin in 0..PINS {
            c.push(Choice::exact(Act::Rise { pin }).weight(5));
            c.push(Choice::exact(Act::Fall { pin }).weight(3));
            c.push(Choice::exact(Act::Mask { pin }));
            c.push(Choice::exact(Act::Unmask { pin }).weight(2));
            c.push(Choice::exact(Act::Move { pin }));
            c.push(Choice::exact(Act::Trigger { pin }));
            c.push(Choice::exact(Act::Direct { pin }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("ioapic", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
