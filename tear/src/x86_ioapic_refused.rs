//! `x86-ioapic-refused`: level interrupts that no CPU takes, through the real I/O APIC
//! (`emu_vmm::x86::ioapic::Ioapic`), and what others do before it hears of that (#4830).
//!
//! simee's own CPU says whether a local APIC took a message. The IOAPIC asks without its lock, so between a
//! CPU's no and the IOAPIC acting on it, devices move lines and vCPUs write entries, turn their APIC on, take
//! interrupts and end them. `Then` puts such an event into the gap of the next refused message: the injector
//! runs it before it answers. An event that sends a message which is refused too has a gap of its own inside
//! the first; `Return` ends one. No threads: a replay is exact. Not covered: two gaps that overlap without one
//! being inside the other, inputs that share a vector or change theirs, and messages that land late
//! (`x86-ioapic`).
//!
//! Actions: `Now { ev }`, `Then { ev }`, `Return`. Events: `On`, `Off` (the CPU's APIC), `Up { pin }`,
//! `Down { pin }` (a device sets its line, again or anew), `Write { pin }` (the entry as it was),
//! `Mask { pin }`, `Unmask { pin }`, `Trigger { pin }` (level to edge or back), `Retrigger { pin }` (to edge and
//! back), `Take` (the CPU starts the best waiting vector), `End` (its EOI).
//!
//! `--plant-bug` (`wrong-no`): the CPU says no to a message it took.
//!
//! Invariants: `served`: a level line that is up and unmasked, and was set, written or ended with the APIC on,
//! has its interrupt waiting or in service, and its input waits for the EOI; `ended`: an input waits for the
//! EOI of the interrupt that a CPU took, so that EOI isn't ignored; `stuck`: no input waits for one that no CPU
//! has; `spin`: no more messages than line changes, entry writes and EOIs.

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use emu_vmm::bus::MmioDevice;
use emu_vmm::x86::inject::{Inject, Interrupt};
use emu_vmm::x86::ioapic::Ioapic;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "wrong-no";
const PINS: usize = 2;
/// The IOAPIC inputs in use, and each one's vector.
const GSI: [u8; PINS] = [9, 23];
const VECTORS: [u8; PINS] = [0x41, 0x51];

const IOREGSEL: u64 = 0x00;
const IOWIN: u64 = 0x10;
const REMOTE_IRR: u32 = 1 << 14;
const LEVEL: u32 = 1 << 15;
const MASKED: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Ev {
    On,
    Off,
    Up { pin: usize },
    Down { pin: usize },
    Write { pin: usize },
    Mask { pin: usize },
    Unmask { pin: usize },
    Trigger { pin: usize },
    Retrigger { pin: usize },
    Take,
    End,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Act {
    Now { ev: Ev },
    Then { ev: Ev },
    Return,
}

/// The CPU, and what the model expects of the IOAPIC.
#[derive(Default)]
struct Cpu {
    on: bool,
    /// The local APIC: vectors waiting and in service, and those whose EOI it reports.
    irr: BTreeSet<u8>,
    isr: BTreeSet<u8>,
    level: BTreeSet<u8>,
    /// What happens in the gaps to come; `None` ends one.
    gaps: VecDeque<Option<Ev>>,
    up: [bool; PINS],
    /// The input's interrupt has to be with the CPU.
    due: [bool; PINS],
    /// The CPU took the input's last level interrupt, and its EOI hasn't come.
    held: [bool; PINS],
    /// Messages, and what may send one.
    sent: usize,
    causes: usize,
}

#[derive(Default)]
pub struct Machine {
    ioapic: OnceLock<Weak<Ioapic>>,
    cpu: Mutex<Cpu>,
    bug: bool,
}

impl Inject for Machine {
    fn inject(&self, irq: Interrupt) -> bool {
        let pin = VECTORS.iter().position(|&v| v == irq.vector).expect("a vector in use");
        let mut cpu = self.cpu();
        cpu.sent += 1;
        if cpu.sent > cpu.causes {
            // `spin` fails; a yes ends it.
            return true;
        }
        if cpu.on {
            cpu.irr.insert(irq.vector);
            if irq.level {
                cpu.level.insert(irq.vector);
                cpu.held[pin] = true;
            } else {
                cpu.level.remove(&irq.vector);
            }
            return !self.bug;
        }
        drop(cpu);
        while let Some(ev) = self.next_in_gap() {
            self.run(ev);
        }
        false
    }
}

impl Machine {
    /// Not held over a call into the IOAPIC, which may come back here.
    fn cpu(&self) -> MutexGuard<'_, Cpu> {
        self.cpu.lock().expect("cpu")
    }

    fn next_in_gap(&self) -> Option<Ev> {
        self.cpu().gaps.pop_front().flatten()
    }

    fn ioapic(&self) -> Arc<Ioapic> {
        self.ioapic.get().and_then(Weak::upgrade).expect("the IOAPIC")
    }

    /// The low half of an input's entry.
    fn entry(&self, pin: usize) -> u32 {
        let (io, mut d) = (self.ioapic(), [0; 4]);
        io.write(IOREGSEL, &[0x10 + 2 * GSI[pin]]);
        io.read(IOWIN, &mut d);
        u32::from_le_bytes(d)
    }

    /// Something that sends the input's interrupt if its line is up: with the APIC on, the CPU has it from here on.
    fn cause(&self, pin: usize, entry: u32) {
        let mut cpu = self.cpu();
        cpu.causes += 1;
        if entry & LEVEL == 0 {
            // An edge has no EOI.
            cpu.held[pin] = false;
        }
        if entry & LEVEL == 0 || entry & MASKED != 0 || !cpu.up[pin] {
            cpu.due[pin] = false;
        } else if cpu.on {
            cpu.due[pin] = true;
        }
    }

    fn write(&self, pin: usize, entry: u32) {
        self.cause(pin, entry);
        let io = self.ioapic();
        io.write(IOREGSEL, &[0x10 + 2 * GSI[pin]]);
        io.write(IOWIN, &entry.to_le_bytes());
    }

    fn set(&self, pin: usize, up: bool) {
        self.cpu().up[pin] = up;
        self.cause(pin, self.entry(pin));
        self.ioapic().set_irq(usize::from(GSI[pin]), up);
    }

    fn end(&self) {
        let Some(v) = self.cpu().isr.pop_last() else { return };
        if !self.cpu().level.contains(&v) {
            return;
        }
        let pin = VECTORS.iter().position(|&x| x == v).expect("a vector in use");
        let entry = self.entry(pin);
        let mut cpu = self.cpu();
        cpu.causes += 1;
        // An input that doesn't wait has nothing to end.
        if entry & REMOTE_IRR != 0 {
            cpu.held[pin] = false;
            cpu.due[pin] = cpu.on && cpu.up[pin] && entry & MASKED == 0;
        }
        drop(cpu);
        self.ioapic().eoi(v);
    }

    fn run(&self, ev: Ev) {
        match ev {
            Ev::On => self.cpu().on = true,
            Ev::Off => {
                let mut cpu = self.cpu();
                cpu.on = false;
                // What it has it keeps; what is still to be sent, nobody takes.
                for pin in 0..PINS {
                    cpu.due[pin] &= cpu.held[pin];
                }
            }
            Ev::Up { pin } => self.set(pin, true),
            Ev::Down { pin } => self.set(pin, false),
            Ev::Write { pin } => self.write(pin, self.entry(pin)),
            Ev::Mask { pin } => self.write(pin, self.entry(pin) | MASKED),
            Ev::Unmask { pin } => self.write(pin, self.entry(pin) & !MASKED),
            Ev::Trigger { pin } => self.write(pin, self.entry(pin) ^ LEVEL),
            Ev::Retrigger { pin } => {
                self.write(pin, self.entry(pin) & !LEVEL);
                self.write(pin, self.entry(pin) | LEVEL);
            }
            Ev::Take => {
                let mut cpu = self.cpu();
                if let Some(&v) = cpu.irr.last()
                    && cpu.isr.last().is_none_or(|r| v >> 4 > r >> 4)
                {
                    cpu.irr.remove(&v);
                    cpu.isr.insert(v);
                }
            }
            Ev::End => self.end(),
        }
    }

    fn check(&self) -> Result<usize, Failure> {
        for (pin, v) in VECTORS.iter().enumerate() {
            let waits = self.entry(pin) & REMOTE_IRR != 0;
            let cpu = self.cpu();
            let has = cpu.irr.contains(v) || cpu.isr.contains(v);
            let name = format!("input {}", GSI[pin]);
            if cpu.held[pin] && !waits {
                return Err(Failure::assert("ended", format!("{name} doesn't wait for the EOI of {v:#x}, which a CPU took")));
            }
            if cpu.due[pin] && !(waits && has) {
                return Err(Failure::assert("served", format!("{name} is raised with the APIC on, and {v:#x} is nowhere")));
            }
            if waits && !(cpu.held[pin] && has) {
                return Err(Failure::assert("stuck", format!("{name} waits for an EOI of {v:#x} that can't come")));
            }
        }
        let mut cpu = self.cpu();
        let (sent, causes) = (std::mem::take(&mut cpu.sent), std::mem::take(&mut cpu.causes));
        if sent > causes {
            return Err(Failure::assert("spin", format!("{sent} messages for {causes} causes")));
        }
        Ok(sent)
    }
}

pub struct Board {
    /// The machine has it weakly.
    _ioapic: Arc<Ioapic>,
    machine: Arc<Machine>,
}

impl Board {
    fn new(bug: bool) -> Board {
        let machine = Arc::new(Machine { bug, ..Machine::default() });
        let ioapic = Arc::new(Ioapic::new(machine.clone()));
        machine.ioapic.set(Arc::downgrade(&ioapic)).expect("set once");
        for (pin, &v) in VECTORS.iter().enumerate() {
            machine.write(pin, u32::from(v) | LEVEL);
        }
        Board { _ioapic: ioapic, machine }
    }
}

pub struct RefusedHost;

impl Host for RefusedHost {
    type App = Board;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Board, Failure> {
        Ok(Board::new(ctx.bug.as_deref() == Some(BUG)))
    }

    fn act(&self, b: &mut Board, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Now { ev } => b.machine.run(ev),
            Act::Then { ev } => b.machine.cpu().gaps.push_back(Some(ev)),
            Act::Return => b.machine.cpu().gaps.push_back(None),
        }
        Ok(json!({ "sent": b.machine.check()? }))
    }

    fn observe(&self, b: &Board, _ctx: &HostCtx) -> Option<Value> {
        let entries: Vec<String> = (0..PINS).map(|pin| format!("{:#x}", b.machine.entry(pin))).collect();
        let cpu = b.machine.cpu();
        Some(json!({ "entries": entries, "on": cpu.on, "up": cpu.up, "irr": cpu.irr, "isr": cpu.isr, "gaps": cpu.gaps }))
    }
}

pub struct X86IoapicRefusedTest;

impl Test for X86IoapicRefusedTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-ioapic-refused".into(),
            description: Some("emu_vmm::x86::ioapic::Ioapic with a CPU that refuses, and others acting before it hears of that".into()),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            hosts: vec!["ioapic".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ioapic", RefusedHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut evs = vec![(Ev::On, 6), (Ev::Off, 5), (Ev::Take, 5), (Ev::End, 5)];
        for pin in 0..PINS {
            evs.extend([
                (Ev::Up { pin }, 4),
                (Ev::Down { pin }, 2),
                (Ev::Write { pin }, 3),
                (Ev::Mask { pin }, 1),
                (Ev::Unmask { pin }, 2),
                (Ev::Trigger { pin }, 1),
                (Ev::Retrigger { pin }, 2),
            ]);
        }
        let mut c = vec![Choice::exact(Act::Return).weight(4)];
        for (ev, weight) in evs {
            c.push(Choice::exact(Act::Now { ev }).weight(weight));
            c.push(Choice::exact(Act::Then { ev }).weight(weight));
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
