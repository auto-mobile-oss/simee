//! One sample of a stopped x86-64 vCPU: its registers, and its stack through its own page tables
//! (`emu-x86walk`, the walk proved in Lean).
//!
//! A frame record is `{ caller's RBP, return address }` at RBP, the layout arm64's has at x29, so the
//! walk is [`unwind`]'s. The kernel marks an interrupt's or a system call's entry by leaving RBP at
//! its saved registers with bit 0 set (Linux's `ENCODE_FRAME_POINTER`): the walk goes on from the
//! RIP and RBP saved there. Code built without frame pointers ends a stack early.
use emu_x86walk::{Access, By, CR0_PG, CR4_SMAP, Cpu, Memory, Operation, Outcome, Paging, physical, walk};
use sim_trace::profile::{Mode, Sample, Stop};

use super::mmu::PhysMem;
use super::unwind::{MAX_DEPTH, Space, unwind};

/// EFER.LMA: the vCPU is in long mode.
const EFER_LMA: u64 = 1 << 10;
/// Where Linux's `struct pt_regs` has RBP and RIP.
const SAVED_RBP: u64 = 4 * 8;
const SAVED_RIP: u64 = 16 * 8;

/// The registers a sample reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Regs {
    pub rip: u64,
    pub rbp: u64,
    /// CPL 3.
    pub user: bool,
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
}

/// The address space of a vCPU in long mode, as a reader that ignores access rights sees it.
struct LongMode(Paging);

/// Reads the tables and leaves them as they are: the accessed bits stay the guest's.
struct Tables<'a, M>(&'a M);

impl<M: PhysMem> Memory for Tables<'_, M> {
    fn read(&mut self, address: u64) -> Option<u64> {
        self.0.read_u64(address)
    }

    fn compare_exchange(&mut self, _address: u64, _old: u64, _new: u64) -> bool {
        true
    }
}

impl LongMode {
    /// `None` before long mode's paging is on.
    fn of(r: &Regs) -> Option<LongMode> {
        if r.cr0 & CR0_PG == 0 || r.efer & EFER_LMA == 0 {
            return None;
        }
        // Reserved bits are the guest's to get right: no physical address is too wide here.
        let cpu = Cpu { physical_bits: 52, huge_pages: true };
        Some(LongMode(Paging::new(cpu, r.cr0, r.cr3, r.cr4 & !CR4_SMAP, r.efer, 0)))
    }
}

impl Space for LongMode {
    fn translate(&self, mem: &impl PhysMem, va: u64) -> Option<u64> {
        match walk(&mut Tables(mem), &self.0, va, Access { kind: Operation::Read, by: By::Supervisor }) {
            Outcome::Mapped(page) => Some(physical(page, va)),
            _ => None,
        }
    }

    fn record(&self, fp: u64) -> Result<(u64, u64), Stop> {
        let kernel = fp >> 63 != 0;
        let (base, rbp, rip) = match fp & 7 {
            0 => (fp, 0, 8),
            1 if kernel => (fp - 1, SAVED_RBP, SAVED_RIP),
            _ => return Err(Stop::BadFrame),
        };
        let at = |offset| base.checked_add(offset).ok_or(Stop::Unmapped);
        Ok((at(rbp)?, at(rip)?))
    }
}

/// A sample of vCPU `vcpu` at `ts_ns`; `None`: it is halted, so idle.
pub fn sample(mem: &impl PhysMem, vcpu: u32, ts_ns: u64, regs: Option<Regs>) -> Sample {
    let Some(r) = regs else {
        return Sample { ts_ns, vcpu, mode: Mode::Idle, pcs: Vec::new(), stop: Stop::NotWalked };
    };
    let (pcs, stop) = match LongMode::of(&r) {
        Some(space) => unwind(&space, mem, r.rip, r.rbp, MAX_DEPTH),
        None => (vec![r.rip], Stop::NotWalked),
    };
    Sample { ts_ns, vcpu, mode: if r.user { Mode::User } else { Mode::Kernel }, pcs, stop }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    const STACK: u64 = 0xffff_c900_0010_0000;
    const TEXT: u64 = 0xffff_ffff_8100_0000;
    const PRESENT: u64 = 1;
    const LARGE: u64 = 1 << 7;

    /// Memory by address, with 4-level tables from CR3 0x1000.
    #[derive(Default)]
    struct Ram(RefCell<BTreeMap<u64, u64>>);

    impl PhysMem for Ram {
        fn read_u64(&self, a: u64) -> Option<u64> {
            (a < 0x100_0000).then(|| self.0.borrow().get(&a).copied().unwrap_or(0))
        }
    }

    impl Ram {
        fn put(&self, a: u64, v: u64) {
            self.0.borrow_mut().insert(a, v);
        }

        /// Maps the 2 MiB page of `va` at `frame`, its tables at `tables` and the page after.
        fn map(&self, va: u64, frame: u64, tables: u64) {
            let slot = |table: u64, shift: u32| table + (va >> shift & 0x1ff) * 8;
            self.put(slot(0x1000, 39), tables | PRESENT);
            self.put(slot(tables, 30), (tables + 0x1000) | PRESENT);
            self.put(slot(tables + 0x1000, 21), frame | LARGE | PRESENT);
        }
    }

    /// A kernel stack at STACK, in the 2 MiB page at 0x20_0000.
    fn kernel() -> (Ram, Regs) {
        let ram = Ram::default();
        ram.map(STACK, 0x20_0000, 0x2000);
        let r = Regs { rip: TEXT, rbp: STACK + 0x100, cr0: CR0_PG | 1, cr3: 0x1000, cr4: CR4_SMAP, efer: EFER_LMA, ..Regs::default() };
        (ram, r)
    }

    fn at(va: u64) -> u64 {
        0x20_0000 + (va & 0x1f_ffff)
    }

    #[test]
    fn the_rbp_chain_gives_each_caller() {
        let (ram, r) = kernel();
        ram.put(at(STACK + 0x100), STACK + 0x200);
        ram.put(at(STACK + 0x108), TEXT + 0x10);
        ram.put(at(STACK + 0x200), 0);
        ram.put(at(STACK + 0x208), TEXT + 0x20);
        let s = sample(&ram, 2, 7, Some(r));
        assert_eq!((s.vcpu, s.ts_ns, s.mode, s.stop), (2, 7, Mode::Kernel, Stop::End));
        assert_eq!(s.pcs, [TEXT, TEXT + 0x10, TEXT + 0x20]);
    }

    #[test]
    fn an_interrupts_saved_registers_lead_on_to_what_it_interrupted() {
        let (ram, r) = kernel();
        let saved = STACK + 0x300;
        ram.put(at(STACK + 0x100), saved | 1);
        ram.put(at(STACK + 0x108), TEXT + 0x10);
        ram.put(at(saved + SAVED_RBP), STACK + 0x500);
        ram.put(at(saved + SAVED_RIP), TEXT + 0x9000);
        ram.put(at(STACK + 0x508), TEXT + 0x30);
        let s = sample(&ram, 0, 0, Some(r));
        assert_eq!(s.pcs, [TEXT, TEXT + 0x10, TEXT + 0x9000, TEXT + 0x30]);
        assert_eq!(s.stop, Stop::End);
    }

    #[test]
    fn a_bad_frame_pointer_ends_the_walk_and_leaves_the_tables_alone() {
        let (ram, r) = kernel();
        let before = ram.0.borrow().clone();
        assert_eq!(sample(&ram, 0, 0, Some(Regs { rbp: STACK + 0x102, ..r })).stop, Stop::BadFrame);
        // Not the kernel's mark in a process's half.
        assert_eq!(sample(&ram, 0, 0, Some(Regs { rbp: 0x7000_0001, user: true, ..r })).stop, Stop::BadFrame);
        assert_eq!(sample(&ram, 0, 0, Some(Regs { rbp: 0x7000_0000, user: true, ..r })).stop, Stop::Unmapped);
        // Not canonical, and the last address there is.
        assert_eq!(sample(&ram, 0, 0, Some(Regs { rbp: 1 << 60, ..r })).stop, Stop::Unmapped);
        assert_eq!(sample(&ram, 0, 0, Some(Regs { rbp: u64::MAX - 7, ..r })).stop, Stop::Unmapped);
        sample(&ram, 0, 0, Some(r));
        assert_eq!(*ram.0.borrow(), before, "no accessed bit is set");
    }

    #[test]
    fn a_halted_vcpu_is_idle_and_one_without_paging_has_only_its_rip() {
        let (ram, r) = kernel();
        let idle = sample(&ram, 1, 0, None);
        assert_eq!((idle.mode, idle.pcs.len()), (Mode::Idle, 0));
        let early = sample(&ram, 1, 0, Some(Regs { cr0: 1, ..r }));
        assert_eq!((early.pcs, early.stop), (vec![TEXT], Stop::NotWalked));
    }
}
