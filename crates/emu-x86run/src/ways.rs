//! For the stubs lab: what an entry of translated code finds in the vector registers and what it leaves, by the reason it was left.
//! Only with `EMU_X86_COUNT`.

use std::arch::asm;
use std::fmt::Write;

use emu_x86cpu::offset;
use emu_x86gen::area;

use crate::area::{Area, own};

const REASONS: usize = 11;
const NAMES: [&str; REASONS] = ["?", "miss", "poll", "interpret", "exit", "indirect", "indirect poll", "fault", "kept", "leave", "refused"];
const XMM: usize = area::STATE + offset::FPU + 160;
const MXCSR: usize = area::STATE + offset::FPU + 24;

/// By the reason of the exit.
#[derive(Clone, Copy, Debug, Default)]
struct Way {
    left: u64,
    /// `go` went on by itself.
    again: u64,
    /// Since the entry, a block with SSE instructions ran; one that writes XMM did; MXCSR changed.
    used: u64,
    written: u64,
    /// One that may change MXCSR did.
    computed: u64,
    mxcsr: u64,
    /// By how many registers were written: 1 to 2, 3 to 4, 5 to 8, more.
    registers: [u64; 4],
    /// Of the next entries: Rust had left all sixteen XMM registers as they were at the exit; only the last eight.
    kept: u64,
    kept_high: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Ways {
    by: [Way; REASONS],
    last: usize,
    entries: u64,
    /// The way in loads MXCSR, and the way out loads the host's back.
    loads: u64,
    restores: u64,
    /// The upper halves of the YMM registers are in use at an entry (XGETBV with ECX = 1).
    uppers: u64,
    mxcsr_in: u32,
    /// How often Rust had changed each XMM register between two entries.
    changed: [u64; 16],
}

impl Ways {
    pub fn new() -> Option<Box<Ways>> {
        std::env::var("EMU_X86_COUNT").is_ok_and(|v| v != "0").then(Box::default)
    }

    pub fn report(&self) -> String {
        let mut t = String::new();
        let _ = writeln!(t, "{:>14} entries: {} load MXCSR, {} exits load it back, {} with upper halves in use", self.entries, self.loads, self.restores, self.uppers);
        let _ = writeln!(t, "{:>14} at an entry Rust had changed xmm0 to 15: {:?}", "", self.changed);
        for (way, name) in self.by.iter().zip(NAMES).filter(|(w, _)| w.left != 0) {
            let _ = writeln!(
                t,
                "{:>14} way out: {name}; {} went on in place; SSE used {}, XMM written {} (1-2 {}, 3-4 {}, 5-8 {}, 9-16 {}), may change MXCSR {}, MXCSR changed {}; at the next entry Rust had kept all XMM {}, the high eight {}",
                way.left, way.again, way.used, way.written, way.registers[0], way.registers[1], way.registers[2], way.registers[3], way.computed, way.mxcsr, way.kept, way.kept_high
            );
        }
        t
    }
}

impl Area {
    /// Right before the entry, which loads all of it again.
    #[inline(always)]
    pub(crate) fn count_in(&mut self) {
        if self.ways.is_some() {
            self.count_in_now();
        }
    }

    #[inline(never)]
    fn count_in_now(&mut self) {
        #[repr(C, align(16))]
        struct Now([u64; 32]);
        let mut now = std::mem::MaybeUninit::<Now>::uninit();
        // SAFETY: stores to a local.
        unsafe {
            asm!(".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15", "movaps [{0} + 16 * \\n], xmm\\n", ".endr", in(reg) now.as_mut_ptr(), options(nostack, preserves_flags));
        }
        // SAFETY: all of it was stored.
        let now = unsafe { now.assume_init() };
        let mut host = 0u32;
        // SAFETY: stores to a local.
        unsafe { asm!("stmxcsr [{0}]", in(reg) &mut host, options(nostack, preserves_flags)) };
        let uppers = crate::sys::tracks_x87_cached() && {
            let low: u32;
            // SAFETY: the CPU has XGETBV with ECX = 1, as was just asked.
            unsafe { asm!("xgetbv", in("ecx") 1, out("eax") low, out("edx") _, options(nomem, nostack, preserves_flags)) };
            low & 4 != 0
        };
        let changed = (0..16).filter(|i| now.0[2 * i] != self.get(XMM + 16 * i) || now.0[2 * i + 1] != self.get(XMM + 16 * i + 8)).fold(0u16, |m, i| m | 1 << i);
        let guest = self.get32(MXCSR);
        self.put(area::VECTOR_USED, 0);
        self.put(area::VECTOR_WRITTEN, 0);
        self.put(area::VECTOR_WRITTEN + 8, 0);
        let Some(w) = &mut self.ways else { return };
        w.entries += 1;
        w.uppers += u64::from(uppers);
        w.loads += u64::from(host != guest);
        w.mxcsr_in = guest;
        let last = &mut w.by[w.last];
        last.kept_high += u64::from(changed >> 8 == 0);
        last.kept += u64::from(changed == 0);
        for (i, n) in w.changed.iter_mut().enumerate() {
            *n += u64::from(changed >> i & 1);
        }
    }

    /// Right behind the exit.
    #[inline(always)]
    pub(crate) fn count_out(&mut self) {
        if self.ways.is_some() {
            self.count_out_now();
        }
    }

    #[inline(never)]
    fn count_out_now(&mut self) {
        let why = self.get32(own::REASON) as usize;
        let used = self.get32(area::VECTOR_USED) != 0;
        let computed = self.get32(area::VECTOR_USED + 4) != 0;
        let written = [0, 8].iter().map(|i| self.get(area::VECTOR_WRITTEN + i).count_ones()).sum::<u32>();
        let (guest, host) = (self.get32(MXCSR), self.get32(own::HOST_MXCSR));
        let from = self.base().wrapping_add(XMM);
        let Some(w) = &mut self.ways else { return };
        w.last = why;
        w.restores += u64::from((guest ^ host) & 0xffc0 != 0);
        let changed = guest != w.mxcsr_in;
        let way = &mut w.by[why];
        way.left += 1;
        way.used += u64::from(used);
        way.computed += u64::from(computed);
        way.written += u64::from(written != 0);
        way.mxcsr += u64::from(changed);
        match written {
            0 => {}
            1..=2 => way.registers[0] += 1,
            3..=4 => way.registers[1] += 1,
            5..=8 => way.registers[2] += 1,
            _ => way.registers[3] += 1,
        }
        // As the exit left them, whatever this used.
        // SAFETY: loads the state's XMM registers, which every function may change.
        unsafe {
            asm!(".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15", "movaps xmm\\n, [{0} + 16 * \\n]", ".endr", in(reg) from,
                 out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
                 out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _, out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
                 options(nostack, preserves_flags, readonly));
        }
    }

    pub(crate) fn count_again(&mut self) {
        let why = self.get32(own::REASON) as usize;
        if let Some(w) = &mut self.ways {
            w.by[why].again += 1;
        }
    }
}
