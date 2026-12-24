//! `kvm-slots`: the table of KVM memory slots (`emu_kvm::slots::Slots`, `crates/emu-kvm/src/slots.rs`)
//! as the GPU maps and unmaps blobs in any order, with calls the kernel fails (#4821).
//!
//! The kernel is a fake that holds what `KVM_SET_USER_MEMORY_REGION` would: a slot number names one
//! range until it is deleted, and it refuses a number in use, one past the limit and ranges that
//! overlap. The table must never make it refuse, and must know after each call what it holds. No
//! threads: a replay is exact. Not covered: the renderer's side (`virtio::gpu`), which frees a blob's
//! host memory after its unmap.
//!
//! Actions: `Map { at, pages, fails }`, `Unmap { at, pages, fails }`, `Reset` (a new VM and table).
//!
//! `--plant-bug` (`freed-too-soon`): a slot the kernel failed to delete is taken as free.
//!
//! Invariants: `kernel`: the kernel is never asked for what it refuses; `table`: the table maps
//! exactly what doesn't overlap while a slot is free, unmaps exactly what is mapped, and a failed
//! call changes neither; `peak`: the most slots in use at once is counted.

use std::collections::BTreeMap;

use emu_kvm::slots::{SlotError, Slots};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "freed-too-soon";
const LIMIT: u32 = 4;
const PAGE: u64 = 0x1000;
/// The window blobs go in, in pages, and where it starts.
const WINDOW: u64 = 8;
const BASE: u64 = 0x1_0000_0000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Map { at: u64, pages: u64, fails: bool },
    Unmap { at: u64, pages: u64, fails: bool },
    Reset,
}

/// Why the fake kernel didn't.
#[derive(Debug, PartialEq, Eq)]
enum Errno {
    /// The action said so.
    NoMemory,
    /// The table asked for what no kernel takes.
    Refused(String),
}

pub struct Machine {
    slots: Slots,
    /// What the kernel holds: slot number to `(address, length)`.
    kernel: BTreeMap<u32, (u64, u64)>,
    peak: usize,
    bug: bool,
}

impl Machine {
    fn new(bug: bool) -> Machine {
        Machine { slots: Slots::new(LIMIT), kernel: BTreeMap::new(), peak: 0, bug }
    }

    fn map(&mut self, gpa: u64, len: u64, fails: bool) -> Result<(), Failure> {
        let overlaps = self.kernel.values().any(|&(g, l)| gpa < g + l && g < gpa + len);
        let due = !overlaps && self.kernel.len() < LIMIT as usize;
        let kernel = &mut self.kernel;
        let got = self.slots.map(gpa, len, |slot| {
            if slot >= LIMIT || overlaps {
                return Err(Errno::Refused(format!("slot {slot} at {gpa:#x} (+{len:#x})")));
            }
            if let Some(&(g, l)) = kernel.get(&slot) {
                return Err(Errno::Refused(format!("slot {slot} is at {g:#x} (+{l:#x})")));
            }
            if fails {
                return Err(Errno::NoMemory);
            }
            kernel.insert(slot, (gpa, len));
            Ok(())
        });
        self.expect("map", got, due, fails)
    }

    fn unmap(&mut self, gpa: u64, len: u64, fails: bool) -> Result<(), Failure> {
        let due = self.kernel.values().any(|&r| r == (gpa, len));
        let (kernel, bug) = (&mut self.kernel, self.bug);
        let got = self.slots.unmap(gpa, len, |slot| {
            if kernel.get(&slot) != Some(&(gpa, len)) {
                return Err(Errno::Refused(format!("deleting slot {slot}, not at {gpa:#x} (+{len:#x})")));
            }
            if fails {
                return if bug { Ok(()) } else { Err(Errno::NoMemory) };
            }
            kernel.remove(&slot);
            Ok(())
        });
        if bug && fails && got.is_ok() {
            return Ok(());
        }
        self.expect("unmap", got, due, fails)
    }

    fn expect(&mut self, what: &str, got: Result<(), SlotError<Errno>>, due: bool, fails: bool) -> Result<(), Failure> {
        if let Err(SlotError::Kernel(Errno::Refused(why))) = got {
            return Err(Failure::assert("kernel", format!("{what}: {why}")));
        }
        let right = match &got {
            Ok(()) => due && !fails,
            Err(SlotError::Kernel(_)) => due && fails,
            Err(SlotError::Refused(_)) => !due,
        };
        if !right {
            return Err(Failure::assert("table", format!("{what} answered {got:?} with {:x?} mapped", self.kernel)));
        }
        self.peak = self.peak.max(self.kernel.len());
        if self.slots.peak() != self.peak {
            return Err(Failure::assert("peak", format!("{} in use at once at most, counted {}", self.peak, self.slots.peak())));
        }
        Ok(())
    }
}

pub struct MachineHost;

impl Host for MachineHost {
    type App = Machine;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Machine, Failure> {
        Ok(Machine::new(ctx.bug.as_deref() == Some(BUG)))
    }

    fn act(&self, m: &mut Machine, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Map { at, pages, fails } => m.map(BASE + at * PAGE, pages * PAGE, fails)?,
            Act::Unmap { at, pages, fails } => m.unmap(BASE + at * PAGE, pages * PAGE, fails)?,
            Act::Reset => *m = Machine::new(m.bug),
        }
        Ok(json!({ "mapped": m.kernel.len() }))
    }

    fn observe(&self, m: &Machine, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "kernel": m.kernel.iter().map(|(s, (g, l))| (s, (g - BASE) / PAGE, l / PAGE)).collect::<Vec<_>>() }))
    }
}

pub struct KvmSlotsTest;

impl Test for KvmSlotsTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "kvm-slots".into(),
            description: Some("emu_kvm::slots::Slots under blobs mapped and unmapped in any order, with calls the kernel fails".into()),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            hosts: vec!["machine".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("machine", MachineHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Reset)];
        for at in 0..WINDOW {
            for pages in [1, 2, 3] {
                for (fails, weight) in [(false, 4), (true, 1)] {
                    c.push(Choice::exact(Act::Map { at, pages, fails }).weight(weight));
                    c.push(Choice::exact(Act::Unmap { at, pages, fails }).weight(weight));
                }
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("machine", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
