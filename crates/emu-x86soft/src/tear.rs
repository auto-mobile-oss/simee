//! A vCPU's parts for the Tear models: the steps of its loop around its mailbox one at a time ([`Steps`], `tear/src/x86smp.rs`), which are
//! what a sender does and what the vCPU does between two instructions, going to sleep included; and its way to memory ([`View`]).

use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU32};

use emu_lapic::{BASE_ENABLE, Delivery, Lapic, SVR_ENABLE};
use emu_x86cpu::{Activity, CpuState, Event, rflags, seg};
use emu_x86run::{Doorbell, Memory};
use emu_x86walk::{Access, Outcome, Paging, physical, tlb::Flush, walk};

use crate::irq::Irq;
use crate::mailbox::{Mail, request};
use crate::mmu::{Shortcuts, Tlb};

/// The bits of the request word that a sender sets.
pub const STOP: u32 = request::STOP;
pub const MAIL: u32 = request::MAIL;
pub const TIMER: u32 = request::TIMER;
/// One of the runtime's own.
pub const SILENT: u32 = 1 << 31;

/// What one thread leaves for a vCPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Letter {
    Interrupt { vector: u8, level: bool },
    Nmi,
    Init,
    Start(u8),
}

/// What a vCPU took before an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Took {
    /// And whether an I/O APIC hears of its end.
    Interrupt {
        vector: u8,
        level: bool,
    },
    Nmi,
}

/// One vCPU, its mail, and its request word with the runtime's own bits, as an area has it.
pub struct Steps {
    mail: Mail,
    irq: Irq,
    state: CpuState,
    word: AtomicU32,
    asleep: AtomicBool,
    bsp: bool,
}

impl Steps {
    pub fn new(cpu: u32) -> Steps {
        let bsp = cpu == 0;
        let lapic = Lapic::new(cpu, bsp);
        let mut state = CpuState::reset(bsp);
        if !bsp {
            state.activity = Activity::WaitForSipi;
        }
        Steps { mail: Mail::new(&lapic), irq: Irq::new(lapic), state, word: AtomicU32::new(0), asleep: AtomicBool::new(false), bsp }
    }

    /// Its request word, and whether it sleeps.
    pub fn bell(&self) -> Doorbell<'_> {
        Doorbell { word: &self.word, asleep: &self.asleep, silent: SILENT }
    }

    /// The word, as the kernel reads it to compare.
    pub fn word(&self) -> u32 {
        self.word.load(SeqCst)
    }

    /// A sender's first step. [`MAIL`] comes next.
    pub fn leave(&self, letter: Letter) {
        let left = match letter {
            Letter::Interrupt { vector, level } => self.mail.leave(Delivery::Fixed, vector, level),
            Letter::Nmi => self.mail.leave(Delivery::Nmi, 0, false),
            Letter::Init => self.mail.leave(Delivery::Init, 0, false),
            Letter::Start(page) => self.mail.leave(Delivery::StartUp, page, false),
        };
        debug_assert!(left, "the CPU takes all of these");
    }

    /// Does what the mail says.
    pub fn collect(&mut self) {
        let orders = self.irq.collect(&self.mail);
        orders.apply(&mut self.state, self.bsp);
    }

    /// The interrupt before the next instruction, whose handler is over at once.
    pub fn take(&mut self) -> Option<Took> {
        if self.waits_for_start() {
            return None;
        }
        let took = match self.irq.take(&self.state)? {
            Event::Interrupt(vector) => {
                let ended = self.irq.change().eoi();
                Took::Interrupt { vector, level: ended.is_some_and(|e| e.vector == vector && e.broadcast) }
            }
            _ => Took::Nmi,
        };
        self.state.activity = Activity::Running;
        Some(took)
    }

    /// The guest's program turns interrupts on, in the APIC and in the CPU.
    pub fn open(&mut self) {
        let lapic = self.irq.change();
        lapic.base |= BASE_ENABLE;
        lapic.svr |= SVR_ENABLE;
        self.irq.publish(&self.mail);
        self.state.rflags |= rflags::IF;
    }

    pub fn halt(&mut self) {
        self.state.activity = Activity::Halted;
    }

    pub fn runs(&self) -> bool {
        self.state.activity == Activity::Running
    }

    pub fn waits_for_start(&self) -> bool {
        self.state.activity == Activity::WaitForSipi
    }

    /// Where its code is.
    pub fn base(&self) -> u64 {
        self.state.seg[seg::CS].base
    }
}

/// A vCPU's way to guest memory, as the interpreter goes it (`Bus::page` and `Bus::flush`) without devices and without translated code:
/// its TLB, the upper levels that it keeps of its walks, and the walk. For `tear/src/x86_shootdown.rs`.
pub struct View<'a> {
    memory: &'a Memory,
    tlb: Tlb,
    shortcuts: Shortcuts<'a>,
}

impl<'a> View<'a> {
    pub fn new(memory: &'a Memory) -> View<'a> {
        View { memory, tlb: Tlb::new(), shortcuts: Shortcuts::new() }
    }

    /// Where an access to `va` goes, or `None` for a page fault.
    pub fn translate(&mut self, paging: &Paging, pcid: u16, va: u64, access: Access) -> Option<u64> {
        if let Some(page) = self.tlb.usable(va, pcid, paging, access) {
            return Some(physical(page, va));
        }
        let page = self.shortcuts.find(self.memory, paging, va, access).or_else(|| {
            loop {
                match walk(&mut &*self.memory, paging, va, access) {
                    Outcome::Mapped(page) => return Some(page),
                    Outcome::Again => {}
                    _ => return None,
                }
            }
        })?;
        self.tlb.insert(va, pcid, page);
        Some(physical(page, va))
    }

    /// What the instruction that invalidates `what` does.
    pub fn flush(&mut self, what: Flush) {
        self.tlb.flush(what);
        self.shortcuts.forget();
    }
}
