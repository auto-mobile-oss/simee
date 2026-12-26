//! How a case ended on an engine, and the slot of guest memory it ran in.

use emu_x86cpu::{Fpu, Segment, Table, rflags};

use crate::case::{Case, NAMES, hex};
use crate::layout::{self, FILL, PAGE, PAGES, Page, Ram, control};
use crate::monitor;

/// Why a case stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Delivered through the IDT. The `int3` that fills the code pages ends a case with vector 3, and
    /// RIP after it.
    Vector {
        vector: u8,
        code: Option<u32>,
        /// CR2, for a page fault.
        address: Option<u64>,
    },
    /// `hlt`; RIP is after it.
    Halt,
    /// A triple fault. The registers mean nothing.
    Shutdown,
    /// Still running after the engine's limit. The registers mean nothing.
    Hang,
    /// The engine can't run it.
    Unsupported(String),
    /// The engine failed: a mistake in it, whatever the other one says.
    Panic(String),
}

/// The registers a system instruction changes. Only for a case that ran alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct System {
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    pub gdt: Table,
    pub idt: Table,
    pub ldt: Segment,
    pub tr: Segment,
    /// DR0 to DR3, DR6 and DR7.
    pub dr: [u64; 6],
    /// STAR, LSTAR, CSTAR, FMASK, KERNEL_GS_BASE, SYSENTER_CS, SYSENTER_ESP, SYSENTER_EIP and PAT.
    pub msrs: [u64; 9],
    pub cr8: u64,
    /// DS, ES, FS and GS whole, as [`visible`] has them: what the CPU read of the descriptor and keeps to itself.
    pub data: [Segment; 4],
}

/// A data segment register without what nothing can read: one that isn't there has only its selector. Some CPUs clear
/// the rest when a null selector is loaded, some keep it. FS and GS keep a base even so, which [`Outcome`] has. Nor is
/// there the granularity of a limit that needs none: the limit is in bytes, and KVM on an EPYC 9V74 doesn't say how it was written.
pub fn visible(s: Segment) -> Segment {
    const GRANULARITY: u16 = 1 << 15;
    match s.present() {
        true if s.limit < 1 << 20 => Segment { attrs: s.attrs & !GRANULARITY, ..s },
        true => s,
        false => Segment { selector: s.selector, ..Segment::default() },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub end: End,
    pub gpr: [u64; 16],
    pub rip: u64,
    pub rflags: u64,
    /// es cs ss ds fs gs.
    pub selectors: [u16; 6],
    pub fs_base: u64,
    pub gs_base: u64,
    pub fpu: Fpu,
    /// The bytes that differ from before the case, as runs in address order.
    pub writes: Vec<(u64, Vec<u8>)>,
    /// What it wrote to ports, in order.
    pub ports: Vec<(u16, Vec<u8>)>,
    pub system: Option<Box<System>>,
    /// KVM ran an instruction of it in software: this isn't the CPU's answer.
    pub emulated: bool,
}

/// What every port reads as, on every engine: a byte that depends on the port.
pub fn port_value(port: u16, into: &mut [u8]) {
    into.iter_mut().enumerate().for_each(|(i, b)| *b = (port as u8).wrapping_mul(29).wrapping_add(i as u8) ^ 0xa5);
}

impl Outcome {
    /// Nothing but how it ended.
    pub fn only(end: End) -> Outcome {
        Outcome {
            end,
            gpr: [0; 16],
            rip: 0,
            rflags: 0,
            selectors: [0; 6],
            fs_base: 0,
            gs_base: 0,
            fpu: Fpu([0; 512]),
            writes: Vec::new(),
            ports: Vec::new(),
            system: None,
            emulated: false,
        }
    }

    /// What it left at `at`, in a page the case can reach.
    pub fn byte(&self, case: &Case, at: u64) -> Option<u8> {
        let at = layout::home(at);
        let run = self.writes.iter().find(|(from, bytes)| at.wrapping_sub(*from) < bytes.len() as u64);
        run.map(|(from, bytes)| bytes[(at - from) as usize]).or_else(|| case.byte(at))
    }

    /// Whether it ended with an invalid opcode.
    pub fn is_undefined(&self) -> bool {
        matches!(self.end, End::Vector { vector: emu_x86cpu::vector::UD, .. })
    }
}

/// One line for a report.
impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.end {
            End::Vector { vector: 3, .. } => write!(f, "ran")?,
            End::Vector { vector, code, address } => {
                write!(f, "vector {vector}")?;
                code.map_or(Ok(()), |c| write!(f, " code {c:x}"))?;
                address.map_or(Ok(()), |a| write!(f, " address {a:x}"))?;
            }
            other => write!(f, "{other:?}")?,
        }
        write!(f, "; rip={:x} flags={:x}", self.rip, self.rflags)?;
        for (name, value) in NAMES.iter().zip(self.gpr).filter(|(_, v)| *v != 0) {
            write!(f, " {name}={value:x}")?;
        }
        for (at, bytes) in &self.writes {
            write!(f, " mem={at:x}:{}", hex(bytes))?;
        }
        if self.emulated {
            write!(f, "; KVM emulated an instruction")?;
        }
        Ok(())
    }
}

impl Outcome {
    /// Whether the case may have written anywhere in memory: with paging off or other page tables it saw all of it
    /// as its own, and a shutdown or a hang doesn't say what came before.
    pub fn left_its_slot(&self, slot: u64) -> bool {
        match &self.end {
            End::Vector { .. } | End::Halt => {
                self.system.as_ref().is_some_and(|s| {
                    // `ltr` marked a descriptor busy.
                    let table = s.tr.selector != layout::selector::TSS;
                    table || (s.cr0, s.cr3, s.cr4) != (crate::case::CR0, layout::cr3(slot), crate::case::CR4)
                })
            }
            _ => true,
        }
    }
}

/// A slot's memory, put back between cases by touching only what the last one changed.
pub struct Slot {
    /// Physical.
    pub at: u64,
    /// The pages the last case brought bytes for.
    patched: [bool; PAGES.len()],
    /// The last case's code.
    code: (u64, usize),
}

impl Slot {
    pub fn new(n: u64) -> Slot {
        Slot { at: layout::slot(n), patched: [false; PAGES.len()], code: (0, 0) }
    }

    /// Calls `f` with each piece of `[at, at + len)` inside one page: the page's number, the offset in
    /// it and in the range. What isn't mapped is left out.
    fn pieces(at: u64, len: usize, mut f: impl FnMut(usize, usize, std::ops::Range<usize>)) {
        let mut done = 0;
        while done < len {
            let here = at.wrapping_add(done as u64);
            let offset = (here % PAGE) as usize;
            let part = (len - done).min(PAGE as usize - offset);
            if let Some((n, _)) = Page::at(here) {
                f(n, offset, done..done + part);
            }
            done += part;
        }
    }

    /// Puts the last case's changes back and this case's code and memory in.
    pub fn fill<R: Ram>(&mut self, ram: &mut R, case: &Case) {
        for (n, page) in PAGES.iter().enumerate().filter(|(_, p)| p.rights != layout::Rights::Code) {
            let dirty = page.dirty(ram, self.at);
            if dirty {
                page.clean(ram, self.at);
            }
            if dirty || std::mem::take(&mut self.patched[n]) {
                ram.write(self.at + page.frame, page.initial(n));
            }
        }
        let (at, len) = std::mem::replace(&mut self.code, (case.at, case.code.len()));
        let fill = [FILL; PAGE as usize];
        Slot::pieces(at, len, |n, offset, range| ram.write(self.at + PAGES[n].frame + offset as u64, &fill[..range.len()]));
        Slot::pieces(case.at, case.code.len(), |n, offset, range| {
            ram.write(self.at + PAGES[n].frame + offset as u64, &case.code[range]);
        });
        for (at, bytes) in &case.memory {
            Slot::pieces(*at, bytes.len(), |n, offset, range| {
                if PAGES[n].rights != layout::Rights::Code {
                    self.patched[n] = true;
                    ram.write(self.at + PAGES[n].frame + offset as u64, &bytes[range]);
                }
            });
        }
    }

    /// Writes the registers where the monitor loads them.
    pub fn load<R: Ram>(&self, ram: &mut R, case: &Case) {
        let mut control = [0; control::FPU as usize + 512];
        let mut put = |at: u64, bytes: &[u8]| control[at as usize..][..bytes.len()].copy_from_slice(bytes);
        put(control::CR3, &layout::cr3(self.at).to_le_bytes());
        put(control::FS_BASE, &case.fs_base.to_le_bytes());
        put(control::GS_BASE, &case.gs_base.to_le_bytes());
        for (n, selector) in case.data.iter().enumerate() {
            put(control::SELECTORS + 2 * n as u64, &selector.to_le_bytes());
        }
        let frame = [case.at, case.code_selector().into(), case.rflags, case.gpr[4], case.stack_selector().into()];
        for (n, value) in frame.iter().enumerate() {
            put(control::FRAME + 8 * n as u64, &value.to_le_bytes());
        }
        for (n, value) in case.gpr.iter().enumerate() {
            put(control::GPR + 8 * n as u64, &value.to_le_bytes());
        }
        put(control::FPU, &case.fpu.0);
        ram.write(self.at, &control);
    }

    /// Reads the record the monitor left, but for the memory.
    pub fn record<R: Ram>(&self, ram: &R) -> Outcome {
        let mut b = [0; (control::TOP - control::END_FPU) as usize];
        ram.read(self.at + control::END_FPU, &mut b);
        let word = |at: u64| u64::from_le_bytes(std::array::from_fn(|i| b[(at - control::END_FPU) as usize + i]));
        // From the top down: SS, RSP, RFLAGS, CS, RIP, the error code if the vector has one, the vector,
        // then r15 to rax without rsp.
        const PUSHED: u64 = 5 + 1 + 15;
        let has_code = word(control::END_RSP) & 0xfff == control::TOP - 8 * (PUSHED + 1);
        let top = |n: u64| word(control::TOP - 8 * n);
        let below = 5 + u64::from(has_code);
        let vector = top(below + 1) as u8;
        // Index in encoding order of each register, as pushed: r15 down to r8, rdi, rsi, rbp, rbx, rdx, rcx, rax.
        const ORDER: [usize; 15] = [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 3, 2, 1, 0];
        let mut gpr = [0; 16];
        ORDER.iter().enumerate().for_each(|(n, &r)| gpr[r] = top(below + 2 + n as u64));
        gpr[4] = top(2);
        let selectors = word(control::END_SELECTORS).to_le_bytes();
        let selector = |n: usize| u16::from_le_bytes([selectors[2 * n], selectors[2 * n + 1]]);
        Outcome {
            end: End::Vector {
                vector,
                code: has_code.then(|| top(6) as u32),
                address: (vector == emu_x86cpu::vector::PF).then(|| word(control::END_CR2)),
            },
            gpr,
            rip: top(5),
            rflags: top(3) & rflags::DEFINED,
            // Stored as ds, es, fs, gs.
            selectors: [selector(1), top(4) as u16, top(1) as u16, selector(0), selector(2), selector(3)],
            fs_base: word(control::END_FS_BASE),
            gs_base: word(control::END_GS_BASE),
            fpu: Fpu(std::array::from_fn(|i| b[i])),
            writes: Vec::new(),
            ports: Vec::new(),
            system: None,
            emulated: false,
        }
    }

    /// CR0 and CR4 as the case left them, from what they are once the monitor is done. Its record is another case's, or nobody's,
    /// where these can't come of it: with paging off its code runs too, as something else, and writes where it likes.
    pub fn controls<R: Ram>(&self, ram: &R, now: (u64, u64)) -> (u64, u64) {
        let (cr0, cr4) = (ram.word(self.at + control::END_CR0), ram.word(self.at + control::END_CR4));
        if monitor::usable(cr0, cr4) == now { (cr0, cr4) } else { now }
    }

    /// The bytes `case` changed, given that it ran in this slot since [`Slot::fill`].
    pub fn writes<R: Ram>(&self, ram: &R, case: &Case) -> Vec<(u64, Vec<u8>)> {
        let mut out: Vec<(u64, Vec<u8>)> = Vec::new();
        for (n, page) in PAGES.iter().enumerate().filter(|(_, p)| p.writable()) {
            if !page.dirty(ram, self.at) {
                continue;
            }
            let mut before = *page.initial(n);
            for (at, bytes) in &case.memory {
                Slot::pieces(*at, bytes.len(), |to, offset, range| {
                    if to == n {
                        before[offset..offset + range.len()].copy_from_slice(&bytes[range]);
                    }
                });
            }
            let mut after = [0; PAGE as usize];
            ram.read(self.at + page.frame, &mut after);
            if before == after {
                continue;
            }
            for (offset, _) in before.iter().zip(&after).enumerate().filter(|(_, (a, b))| a != b) {
                let at = page.linear + offset as u64;
                match out.last_mut() {
                    Some((start, run)) if *start + run.len() as u64 == at => run.push(after[offset]),
                    _ => out.push((at, vec![after[offset]])),
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use emu_x86dec::Mode;

    use super::*;

    #[test]
    fn a_record_that_the_monitor_did_not_make_is_not_believed() {
        let mut ram = vec![0; layout::ram_len(1) as usize];
        let slot = Slot::new(0);
        let (usual, paging) = ((crate::case::CR0, crate::case::CR4), 1 << 31);
        ram.set_word(slot.at + control::END_CR0, usual.0 | 8);
        ram.set_word(slot.at + control::END_CR4, usual.1);
        assert_eq!(slot.controls(&ram, usual), (usual.0 | 8, usual.1), "TS, which the monitor cleared");
        assert_eq!(slot.controls(&ram, (usual.0 & !paging, usual.1)), (usual.0 & !paging, usual.1));
    }

    #[test]
    fn a_limit_below_a_mebibyte_has_no_granularity_to_see() {
        let s = |limit, attrs| Segment { selector: 0x10, attrs, limit, base: 0 };
        assert_eq!(visible(s(0xfff, 0xb097)), s(0xfff, 0x3097));
        assert_eq!(visible(s(0x10_0fff, 0xb097)), s(0x10_0fff, 0xb097));
    }

    #[test]
    fn a_slot_shows_what_changed_and_is_as_new_for_the_next_case() {
        let mut ram = vec![0; layout::ram_len(1) as usize];
        layout::build(&mut ram, 1);
        let fresh = ram.clone();
        let mut slot = Slot::new(0);
        let mut case = Case::new(Mode::Bits64, false);
        // Code across two pages, and memory across two, the end of the last past what is mapped.
        case.at = 0x1fff;
        case.code = vec![0x90, 0x90];
        case.memory = vec![(0x4ffe, vec![1, 2, 3, 4]), (0x6fff, vec![9, 9])];
        slot.fill(&mut ram, &case);
        assert_eq!((ram[(slot.at + 0x5fff) as usize], ram[(slot.at + 0x6000) as usize]), (0x90, 0x90));
        assert_eq!(slot.writes(&ram, &case), []);
        // A write through the page tables sets the dirty bit; so do we.
        let b = PAGES[3];
        let entry = slot.at + 0x4000 + 8 * 5;
        let dirty = ram.word(entry) | emu_x86walk::DIRTY;
        ram.set_word(entry, dirty);
        ram[(slot.at + b.frame) as usize] = 0xaa;
        ram[(slot.at + b.frame) as usize + 1] = 4;
        let there = b.initial(3)[0x10];
        ram[(slot.at + b.frame) as usize + 0x10] = !there;
        assert_eq!(slot.writes(&ram, &case), [(0x5000, vec![0xaa]), (0x5010, vec![!there])]);
        slot.fill(&mut ram, &Case::new(Mode::Bits64, false));
        assert!(ram == fresh);
    }
}
