//! `x86-shootdown`: page table changes across vCPUs, as a kernel makes them, on simee's own x86-64 CPU (#4835): no vCPU uses an old
//! entry once it has answered the change's interrupt.
//!
//! Three vCPUs in two address spaces with a PCID each. One changes an entry in memory, drops what it has of it, and interrupts the
//! others, who drop it and answer. The TLB, the upper levels that a vCPU keeps of its walks and the walk itself are the interpreter's
//! (`emu_x86soft::tear::View`), the interrupt goes through its mailbox and local APIC (`Steps`), and which entries an instruction
//! drops is what `emu_x86walk::tlb` says. No threads: a replay is exact. Not covered: the TLB of translated code, which is compared
//! with a plain one in `emu-x86run`'s `area/model.rs` and runs in `emu-x86soft`'s `invalidate_smp` and `smp` tests, and a vCPU
//! that sleeps (`x86-smp`).
//!
//! Actions: `Change { v, space, slot, how }` (vCPU `v` begins one, if none is under way), `Step { v }` (its next step: of the change,
//! or of taking an interrupt), `Load { v, at, write }`, `Switch { v }` (to the other address space, keeping the PCID's entries unless they
//! were left to be dropped now), `Quiet` (everyone takes steps until the change is over, then every address is read everywhere).
//!
//! `--plant-bug` (`answer-first`): a vCPU answers the interrupt and drops its entries a step later.
//!
//! Invariants: `stale`: an access goes where the tables say, or where they said before a change that the vCPU hasn't answered yet;
//! `over`: a change ends once everyone has taken their steps.

use std::sync::{Arc, Mutex, PoisonError};

use emu_hvf::GuestRam;
use emu_x86run::Memory;
use emu_x86soft::tear::{Letter, MAIL, Steps, Took, View};
use emu_x86walk::tlb::{Flush, current_pcid, invlpg, invpcid, mov_cr3};
use emu_x86walk::{
    Access, By, CR0_PG, CR0_WP, CR4_PAE, CR4_PCIDE, CR4_PGE, Cpu, EFER_NXE, GLOBAL, Operation, PAGE_SIZE, PRESENT, Paging, WRITABLE,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "answer-first";
const CPUS: usize = 3;
const SPACES: usize = 2;
const VECTOR: u8 = 0xfd;
/// The tables and little else: each run clears it.
const RAM: u64 = 1 << 16;
const CR4: u64 = CR4_PAE | CR4_PGE | CR4_PCIDE;
/// CR3's bit that keeps the PCID's entries.
const KEEP: u64 = 1 << 63;

/// The addresses in use: two small pages, two places in 2 MiB that are one page or many, and a page that all spaces have.
const ADDRESSES: [u64; 5] = [0x0000, 0x1000, 0x20_0000, 0x20_5000, 0xffff_8000_0000_0000];
/// Tables of one space, each a page: PML4, PDPT, PD, the small pages' table and that of the 2 MiB.
const EACH: u64 = 5;
/// The tables that all spaces have: PDPT, PD, page table.
const SHARED: u64 = 0x1000 * (1 + EACH * SPACES as u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Slot {
    /// One of the two small pages goes elsewhere.
    Small(usize),
    /// Or nowhere.
    Unmap(usize),
    /// The 2 MiB are one page now, a new one.
    Large,
    /// They are small pages now, new ones.
    Split,
    /// The page that all spaces have.
    Global,
}

/// How a vCPU drops what it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum How {
    /// INVLPG in the space itself, INVPCID for one address from the other.
    Page,
    /// INVPCID for all of the PCID, or for everything if the page is global.
    Context,
    /// In the space itself INVLPG. In the other nothing until its next load of CR3, which then drops the PCID's.
    Late,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// What the next change is of. Apart from who makes it and how: Tear sends all choices at every step, which was nearly all of a run's time.
    Aim {
        space: usize,
        slot: Slot,
    },
    Change {
        v: usize,
        how: How,
    },
    Step {
        v: usize,
    },
    Load {
        v: usize,
        at: usize,
        write: bool,
    },
    Switch {
        v: usize,
    },
    Quiet,
}

/// Where each address of a space goes. `None` is a page fault.
type Map = [[Option<u64>; ADDRESSES.len()]; SPACES];

/// A step of the vCPU that makes a change.
#[derive(Clone, Copy, Debug)]
enum Part {
    Drop,
    Leave(usize),
    Ring(usize),
}

struct Change {
    space: usize,
    slot: Slot,
    how: How,
    before: Map,
    answered: [bool; CPUS],
    by: usize,
    left: Vec<Part>,
}

struct Vcpu {
    steps: Steps,
    view: View<'static>,
    space: usize,
    /// Its request word had mail.
    mail: bool,
    /// Spaces whose entries go at the next load of CR3.
    late: [bool; SPACES],
    /// With the planted bug: what it has answered for and not dropped.
    owes: Option<(usize, Slot, How)>,
}

/// Guest memory for one run. [`View`] borrows it, and a run has nobody to borrow from, so it is never freed but used again.
struct Ram(&'static Memory);

static FREE: Mutex<Vec<&'static Memory>> = Mutex::new(Vec::new());

impl Ram {
    fn new() -> Ram {
        let free = FREE.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let ram = Ram(free.unwrap_or_else(|| Box::leak(Box::new(Memory::new(Arc::new(GuestRam::new(0, RAM).expect("RAM")))))));
        assert!(ram.0.write(0, &[0; RAM as usize]));
        ram
    }

    fn set(&self, table: u64, index: u64, entry: u64) {
        assert!(self.0.write(table + index * 8, &entry.to_le_bytes()), "the tables are in RAM");
    }
}

impl Drop for Ram {
    fn drop(&mut self) {
        FREE.lock().unwrap_or_else(PoisonError::into_inner).push(self.0);
    }
}

fn table(space: usize, n: u64) -> u64 {
    0x1000 * (1 + EACH * space as u64 + n)
}

fn cr3(space: usize) -> u64 {
    table(space, 0) | (space as u64 + 1)
}

pub struct Rig {
    // Before the memory that they borrow.
    cpus: Vec<Vcpu>,
    ram: Ram,
    now: Map,
    change: Option<Change>,
    /// The space and the slot of the next change.
    aim: (usize, Slot),
    /// The pages of data are nowhere: only their addresses count, and each is new.
    pages: u64,
    bug: bool,
}

type Outcome = Result<(), Failure>;

impl Rig {
    fn new(bug: bool) -> Rig {
        let ram = Ram::new();
        const TABLE: u64 = PRESENT | WRITABLE;
        for space in 0..SPACES {
            ram.set(table(space, 0), 0, table(space, 1) | TABLE);
            ram.set(table(space, 0), 256, SHARED | TABLE);
            ram.set(table(space, 1), 0, table(space, 2) | TABLE);
            ram.set(table(space, 2), 0, table(space, 3) | TABLE);
        }
        ram.set(SHARED, 0, (SHARED + 0x1000) | TABLE);
        ram.set(SHARED + 0x1000, 0, (SHARED + 0x2000) | TABLE);
        let cpus = (0..CPUS).map(|v| {
            let mut steps = Steps::new(v as u32);
            if v != 0 {
                steps.leave(Letter::Start(1));
                steps.collect();
            }
            steps.open();
            Vcpu { steps, view: View::new(ram.0), space: v % SPACES, mail: false, late: [false; SPACES], owes: None }
        });
        let cpus = cpus.collect();
        let mut rig = Rig { cpus, ram, now: Map::default(), change: None, aim: (0, Slot::Small(0)), pages: 0, bug };
        for space in 0..SPACES {
            for slot in [Slot::Small(0), Slot::Small(1), Slot::Large, Slot::Global] {
                rig.write(space, slot);
            }
        }
        rig
    }

    /// Puts the slot's new entries in the tables.
    fn write(&mut self, space: usize, slot: Slot) {
        const PAGE: u64 = PRESENT | WRITABLE;
        self.pages += 1;
        // 2 MiB of their own for each change.
        let new = (0x100 + self.pages) << 21;
        match slot {
            Slot::Small(n) => {
                self.ram.set(table(space, 3), n as u64, new | PAGE);
                self.now[space][n] = Some(new);
            }
            Slot::Unmap(n) => {
                self.ram.set(table(space, 3), n as u64, 0);
                self.now[space][n] = None;
            }
            Slot::Large => {
                self.ram.set(table(space, 2), 1, new | PAGE | PAGE_SIZE);
                (self.now[space][2], self.now[space][3]) = (Some(new), Some(new + 0x5000));
            }
            Slot::Split => {
                // Of the two places in use, the other way round.
                self.ram.set(table(space, 4), 0, (new + 0x5000) | PAGE);
                self.ram.set(table(space, 4), 5, new | PAGE);
                self.ram.set(table(space, 2), 1, table(space, 4) | PAGE);
                (self.now[space][2], self.now[space][3]) = (Some(new + 0x5000), Some(new));
            }
            Slot::Global => {
                self.ram.set(SHARED + 0x2000, 0, new | PAGE | GLOBAL);
                self.now.iter_mut().for_each(|map| map[4] = Some(new));
            }
        }
    }

    /// vCPU `v` drops what it may have of the slot.
    fn drop_entries(&mut self, v: usize, space: usize, slot: Slot, how: How) {
        let cpu = &mut self.cpus[v];
        let own = current_pcid(cr3(cpu.space), CR4);
        let theirs = current_pcid(cr3(space), CR4);
        let with = |kind, va| invpcid(kind, theirs.into(), va, CR4, false).expect("a good descriptor");
        let whats: Vec<Flush> = match slot {
            Slot::Global if how == How::Context => vec![with(2, 0)],
            // INVPCID for an address leaves global pages, INVLPG doesn't.
            Slot::Global => vec![invlpg(ADDRESSES[4], own)],
            _ if how == How::Context => vec![with(1, 0)],
            _ if how == How::Late && cpu.space != space => {
                cpu.late[space] = true;
                vec![]
            }
            _ => {
                let places: &[u64] = match slot {
                    Slot::Small(n) | Slot::Unmap(n) => &ADDRESSES[n..=n],
                    // One address of a large page is enough, but not one of many small ones.
                    Slot::Split => &ADDRESSES[2..3],
                    _ => &ADDRESSES[2..4],
                };
                places.iter().map(|va| if cpu.space == space { invlpg(*va, own) } else { with(0, *va) }).collect()
            }
        };
        whats.into_iter().for_each(|what| cpu.view.flush(what));
    }

    fn change(&mut self, v: usize, space: usize, slot: Slot, how: How) {
        let before = self.now;
        // Small pages again: each address has its own entry.
        let was_split = matches!(slot, Slot::Split) && before[space][2] > before[space][3];
        if was_split {
            return;
        }
        self.write(space, slot);
        let others = (1..CPUS).map(|n| (v + n) % CPUS).flat_map(|t| [Part::Leave(t), Part::Ring(t)]);
        let mut left: Vec<Part> = std::iter::once(Part::Drop).chain(others).collect();
        left.reverse();
        self.change = Some(Change { space, slot, how, before, answered: [false; CPUS], by: v, left });
    }

    fn answer(&mut self, v: usize) {
        if let Some(change) = &mut self.change {
            change.answered[v] = true;
        }
        self.end();
    }

    fn end(&mut self) {
        if self.change.as_ref().is_some_and(|c| c.left.is_empty() && c.answered == [true; CPUS]) {
            self.change = None;
        }
    }

    fn step(&mut self, v: usize) -> Outcome {
        if let Some((space, slot, how)) = self.cpus[v].owes.take() {
            self.drop_entries(v, space, slot, how);
            return Ok(());
        }
        // Whoever makes the change does nothing else until all are told.
        if let Some(change) = self.change.as_mut().filter(|c| c.by == v)
            && let Some(part) = change.left.pop()
        {
            let (space, slot, how) = (change.space, change.slot, change.how);
            match part {
                Part::Drop => {
                    self.drop_entries(v, space, slot, how);
                    self.answer(v);
                }
                Part::Leave(t) => self.cpus[t].steps.leave(Letter::Interrupt { vector: VECTOR, level: false }),
                Part::Ring(t) => self.cpus[t].steps.bell().set(MAIL),
            }
            self.end();
            return Ok(());
        }
        let cpu = &mut self.cpus[v];
        if std::mem::take(&mut cpu.mail) {
            cpu.steps.collect();
        } else if cpu.steps.bell().look().is_none() {
            cpu.mail = cpu.steps.bell().take() & MAIL != 0;
        } else if let Some(Took::Interrupt { .. }) = cpu.steps.take() {
            let Some(change) = &self.change else {
                return Err(Failure::assert("over", format!("vCPU {v} is interrupted after the change")));
            };
            let what = (change.space, change.slot, change.how);
            if self.bug {
                self.cpus[v].owes = Some(what);
            } else {
                self.drop_entries(v, what.0, what.1, what.2);
            }
            self.answer(v);
        }
        Ok(())
    }

    fn load(&mut self, v: usize, at: usize, write: bool) -> Outcome {
        let cpu = &mut self.cpus[v];
        let space = cpu.space;
        let cr3 = cr3(space);
        let paging = Paging::new(Cpu { physical_bits: 40, huge_pages: true }, CR0_PG | CR0_WP, cr3, CR4, EFER_NXE, 0);
        let access = Access { kind: if write { Operation::Write } else { Operation::Read }, by: By::Supervisor };
        let went = cpu.view.translate(&paging, current_pcid(cr3, CR4), ADDRESSES[at], access);
        let before = self.change.as_ref().filter(|c| !c.answered[v]).map(|c| c.before[space][at]);
        if went == self.now[space][at] || Some(went) == before {
            return Ok(());
        }
        let text = format!("vCPU {v} went from {:#x} to {went:x?}, and the tables say {:x?}", ADDRESSES[at], self.now[space][at]);
        Err(Failure::assert("stale", text))
    }

    fn switch(&mut self, v: usize) {
        let cpu = &mut self.cpus[v];
        cpu.space = (cpu.space + 1) % SPACES;
        let keep = if std::mem::take(&mut cpu.late[cpu.space]) { 0 } else { KEEP };
        cpu.view.flush(mov_cr3(cr3(cpu.space) | keep, CR4));
    }

    fn quiet(&mut self) -> Outcome {
        for _ in 0..20 {
            (0..CPUS).try_for_each(|v| self.step(v))?;
        }
        if let Some(change) = &self.change {
            return Err(Failure::assert("over", format!("answered: {:?}, steps left: {:?}", change.answered, change.left)));
        }
        for v in 0..CPUS {
            for _ in 0..SPACES {
                (0..ADDRESSES.len()).try_for_each(|at| self.load(v, at, false))?;
                self.switch(v);
            }
        }
        Ok(())
    }

    fn act(&mut self, action: Act) -> Outcome {
        match action {
            Act::Aim { space, slot } => self.aim = (space, slot),
            Act::Change { v, how } if self.change.is_none() && self.cpus[v].owes.is_none() => self.change(v, self.aim.0, self.aim.1, how),
            Act::Change { .. } => {}
            Act::Step { v } => self.step(v)?,
            Act::Load { v, at, write } => self.load(v, at, write)?,
            Act::Switch { v } => self.switch(v),
            Act::Quiet => self.quiet()?,
        }
        Ok(())
    }
}

pub struct ShootdownHost;

impl Host for ShootdownHost {
    type App = Rig;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Rig, Failure> {
        Ok(Rig::new(ctx.bug.as_deref() == Some(BUG)))
    }

    fn act(&self, rig: &mut Rig, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        rig.act(action)?;
        Ok(Value::Null)
    }

    fn observe(&self, rig: &Rig, _ctx: &HostCtx) -> Option<Value> {
        let change = rig.change.as_ref().map(|c| format!("{:?} of space {} by {:?}, answered: {:?}", c.slot, c.space, c.by, c.answered));
        Some(json!({ "change": change, "spaces": rig.cpus.iter().map(|c| c.space).collect::<Vec<_>>() }))
    }
}

pub struct X86ShootdownTest;

impl Test for X86ShootdownTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-shootdown".into(),
            description: Some("page table changes across vCPUs on simee's own x86-64 CPU: its TLB, its walk and its interrupts".into()),
            max_steps: Some(80),
            bug: Some(BUG.into()),
            hosts: vec!["shootdown".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("shootdown", ShootdownHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Quiet).weight(20)];
        for v in 0..CPUS {
            c.push(Choice::exact(Act::Step { v }).weight(150));
            c.push(Choice::exact(Act::Switch { v }).weight(20));
            for at in 0..ADDRESSES.len() {
                c.push(Choice::exact(Act::Load { v, at, write: false }).weight(15));
                c.push(Choice::exact(Act::Load { v, at, write: true }).weight(5));
            }
            for how in [How::Page, How::Context, How::Late] {
                c.push(Choice::exact(Act::Change { v, how }).weight(12));
            }
        }
        for space in 0..SPACES {
            for slot in [Slot::Small(0), Slot::Small(1), Slot::Unmap(0), Slot::Large, Slot::Split, Slot::Global] {
                c.push(Choice::exact(Act::Aim { space, slot }).weight(6));
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("shootdown", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
