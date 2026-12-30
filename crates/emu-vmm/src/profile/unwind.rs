//! A frame-pointer stack walk of a stopped vCPU, read from guest memory through its own page
//! tables.
//!
//! AAPCS64 frame records: x29 (FP) points at a 16-byte record `{ caller's FP, return address }`,
//! so the chain from x29 gives each caller's return address. The arm64 kernel always keeps the
//! chain; native code built without frame pointers breaks it, and its stack ends early. A leaf function that made no record of its own still has x29 at its caller's record,
//! so its caller is missed and the next one up shown: the same as `perf`'s and simpleperf's
//! frame-pointer mode.
//!
//! What bounds the walk, as the kernel's own unwinder does (`arch/arm64/kernel/stacktrace.c`):
//! a depth limit; a record must be 8-byte aligned and translate to guest RAM; and FP must move
//! up the stack, except across [`MAX_STACK_SWITCHES`] switches between stacks (an interrupt or
//! overflow stack back to the task's), so a cycle in a corrupt chain ends instead of looping. A
//! zero FP or return address ends the chain (the kernel's final record has both zero).
//!
//! What differs between architectures is a [`Space`]: how an address translates and where a frame
//! pointer's record is. arm64's is [`Translation`], x86-64's is in [`super::x86`].

use sim_trace::profile::Stop;

use super::mmu::{PhysMem, Translation};

/// The frames a walk reads at most, the leaf included.
pub const MAX_DEPTH: usize = 128;
/// How many times FP may move down (a switch to another stack) in one walk.
pub const MAX_STACK_SWITCHES: u32 = 2;

/// The address space of a stopped vCPU, and its frame records.
pub trait Space {
    /// The guest physical address `va` is at; `None` when it isn't mapped.
    fn translate(&self, mem: &impl PhysMem, va: u64) -> Option<u64>;

    /// A code or frame address without the authentication code or tag the guest put in it.
    fn strip(&self, va: u64) -> u64 {
        va
    }

    /// Where the frame pointer `fp` says the caller's frame pointer and the return address are.
    fn record(&self, fp: u64) -> Result<(u64, u64), Stop> {
        if fp & 7 != 0 {
            return Err(Stop::BadFrame);
        }
        Ok((fp, fp.checked_add(8).ok_or(Stop::Unmapped)?))
    }
}

impl Space for Translation {
    fn translate(&self, mem: &impl PhysMem, va: u64) -> Option<u64> {
        Translation::translate(self, mem, va).ok()
    }

    fn strip(&self, va: u64) -> u64 {
        Translation::strip(self, va)
    }
}

/// A one-entry cache of the last page translated: a walk's records are mostly on one page.
struct LastPage {
    va_page: u64,
    ipa_page: u64,
    valid: bool,
}

/// The smallest granule: a cached translation is good for this much whatever the granule.
const PAGE: u64 = 4096;

impl LastPage {
    fn read(&mut self, space: &impl Space, mem: &impl PhysMem, va: u64) -> Option<u64> {
        let page = va & !(PAGE - 1);
        if !self.valid || self.va_page != page {
            self.ipa_page = space.translate(mem, page)?;
            self.va_page = page;
            self.valid = true;
        }
        mem.read_u64(self.ipa_page + (va - page))
    }
}

/// The stack from `pc` and the FP chain at `fp`: the PC first, then each return address. Both
/// are stripped of pointer authentication codes and tags.
pub fn unwind(space: &impl Space, mem: &impl PhysMem, pc: u64, fp: u64, max_depth: usize) -> (Vec<u64>, Stop) {
    let max_depth = max_depth.clamp(1, MAX_DEPTH);
    let mut pcs = Vec::with_capacity(16.min(max_depth));
    pcs.push(space.strip(pc));
    let mut fp = space.strip(fp);
    let mut switches = 0;
    let mut cache = LastPage { va_page: 0, ipa_page: 0, valid: false };
    loop {
        if fp == 0 {
            return (pcs, Stop::End);
        }
        if pcs.len() >= max_depth {
            return (pcs, Stop::Depth);
        }
        let (next_at, ret_at) = match space.record(fp) {
            Ok(at) => at,
            Err(stop) => return (pcs, stop),
        };
        let (Some(next), Some(ret)) = (cache.read(space, mem, next_at), cache.read(space, mem, ret_at)) else {
            return (pcs, Stop::Unmapped);
        };
        let (next, ret) = (space.strip(next), space.strip(ret));
        if ret == 0 {
            return (pcs, Stop::End);
        }
        pcs.push(ret);
        if next != 0 && next <= fp {
            switches += 1;
            if switches > MAX_STACK_SWITCHES || next == fp {
                return (pcs, Stop::BadFrame);
            }
        }
        fp = next;
    }
}

#[cfg(test)]
mod tests {
    use super::super::mmu::testing::*;
    use super::*;

    /// A kernel stack at `STACK` (two 4K pages) and a process's at `USER_STACK`, mapped.
    const STACK: u64 = 0xffff_ffc0_1000_0000;
    const USER_STACK: u64 = 0x0000_007f_ff00_0000;
    const STACK_IPA: u64 = RAM_BASE + 0x10_0000;
    const USER_IPA: u64 = RAM_BASE + 0x20_0000;

    fn setup() -> (Tables, Translation) {
        let mut t = Tables::new(12, 48);
        let (root0, root1) = (t.page(), t.page());
        t.map_page(root1, STACK, STACK_IPA);
        t.map_page(root1, STACK + 0x1000, STACK_IPA + 0x1000);
        t.map_page(root0, USER_STACK, USER_IPA);
        (t, Translation { sctlr: 1, tcr: TCR_4K_48, ttbr0: root0, ttbr1: root1 })
    }

    /// Writes a frame record at stack offset `at`: `{ fp, lr }`.
    fn record(t: &Tables, base_ipa: u64, at: u64, fp: u64, lr: u64) {
        t.write_u64(base_ipa + at, fp);
        t.write_u64(base_ipa + at + 8, lr);
    }

    #[test]
    fn the_chain_gives_each_callers_return_address_up_to_the_final_record() {
        let (t, regs) = setup();
        // leaf (pc) <- a (0x...100) <- b (0x...200) <- final record.
        record(&t, STACK_IPA, 0x100, STACK + 0x200, 0xffff_ffc0_0801_0104);
        record(&t, STACK_IPA, 0x200, STACK + 0x1300, 0xffff_ffc0_0801_0208);
        // Across the page boundary, with a PAC on the return address.
        record(&t, STACK_IPA, 0x1300, 0, 0x003c_ffc0_0801_0308 | 1 << 55);
        let (pcs, stop) = unwind(&regs, &t.ram, 0xffff_ffc0_0801_0000, STACK + 0x100, MAX_DEPTH);
        assert_eq!(pcs, [0xffff_ffc0_0801_0000, 0xffff_ffc0_0801_0104, 0xffff_ffc0_0801_0208, 0xffff_ffc0_0801_0308]);
        assert_eq!(stop, Stop::End);
    }

    #[test]
    fn a_user_stack_walks_through_ttbr0() {
        let (t, regs) = setup();
        record(&t, USER_IPA, 0x40, USER_STACK + 0x80, 0x7000_0104);
        record(&t, USER_IPA, 0x80, 0, 0);
        let (pcs, stop) = unwind(&regs, &t.ram, 0x7000_0010, USER_STACK + 0x40, MAX_DEPTH);
        assert_eq!((pcs, stop), (vec![0x7000_0010, 0x7000_0104], Stop::End), "a zero return address ends it");
    }

    #[test]
    fn bad_pointers_end_the_walk_with_what_it_had() {
        let (t, regs) = setup();
        // Misaligned.
        assert_eq!(unwind(&regs, &t.ram, 1, STACK + 4, MAX_DEPTH), (vec![1], Stop::BadFrame));
        // Unmapped.
        assert_eq!(unwind(&regs, &t.ram, 1, STACK + 0x10_0000, MAX_DEPTH), (vec![1], Stop::Unmapped));
        assert_eq!(unwind(&regs, &t.ram, 1, 0x00ff_0000_0000_0008, MAX_DEPTH), (vec![1], Stop::Unmapped), "outside both halves");
        // A record pointing at itself.
        record(&t, STACK_IPA, 0x100, STACK + 0x100, 0xffff_ffc0_0801_0104);
        assert_eq!(unwind(&regs, &t.ram, 1, STACK + 0x100, MAX_DEPTH).1, Stop::BadFrame);
        // Record at the very top of the address space: fp + 8 must not wrap.
        assert_eq!(unwind(&regs, &t.ram, 1, !7, MAX_DEPTH).1, Stop::Unmapped);
    }

    #[test]
    fn a_cycle_ends_after_the_stack_switches_allowed() {
        let (t, regs) = setup();
        // 0x100 -> 0x200 -> 0x100 ...: FP moves down once per lap.
        record(&t, STACK_IPA, 0x100, STACK + 0x200, 0xffff_ffc0_0801_0104);
        record(&t, STACK_IPA, 0x200, STACK + 0x100, 0xffff_ffc0_0801_0208);
        let (pcs, stop) = unwind(&regs, &t.ram, 1, STACK + 0x100, MAX_DEPTH);
        assert_eq!(stop, Stop::BadFrame);
        assert_eq!(pcs.len(), 1 + 2 * (MAX_STACK_SWITCHES as usize + 1));
    }

    #[test]
    fn one_switch_to_a_lower_stack_is_followed() {
        let (t, regs) = setup();
        // An interrupt stack's record at 0x1800 whose caller is the task stack's at 0x100.
        record(&t, STACK_IPA, 0x1800, STACK + 0x100, 0xffff_ffc0_0801_0104);
        record(&t, STACK_IPA, 0x100, 0, 0xffff_ffc0_0801_0208);
        let (pcs, stop) = unwind(&regs, &t.ram, 1, STACK + 0x1800, MAX_DEPTH);
        assert_eq!((pcs.len(), stop), (3, Stop::End));
    }

    #[test]
    fn the_depth_limit_cuts_a_long_chain() {
        let (t, regs) = setup();
        for i in 0..200u64 {
            record(&t, STACK_IPA, i * 16, STACK + (i + 1) * 16, 0xffff_ffc0_0801_0000 + i * 4);
        }
        let (pcs, stop) = unwind(&regs, &t.ram, 1, STACK, 10);
        assert_eq!((pcs.len(), stop), (10, Stop::Depth));
        let (pcs, stop) = unwind(&regs, &t.ram, 1, STACK, 10_000);
        assert_eq!((pcs.len(), stop), (MAX_DEPTH, Stop::Depth), "the limit itself is bounded");
        assert_eq!(unwind(&regs, &t.ram, 1, STACK, 0).0.len(), 1, "the PC is always there");
    }
}
