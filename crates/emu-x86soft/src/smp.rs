//! Starting and resetting vCPUs: INIT and startup IPIs (SDM 10.4.4).

use emu_x86cpu::{Activity, CpuState, Msrs, seg};

/// The most vCPUs a machine has: local APIC ID 255 is everybody's in xAPIC mode (SDM 13.6.2.1).
pub(crate) const MOST: usize = 255;

/// NMI, INIT and startup IPIs that a vCPU hasn't taken yet, as it finds them: the INIT, and then the others.
///
/// An INIT makes the CPU forget what came before it. So of a startup IPI and an INIT that wait together it matters which was
/// first: a CPU takes a startup IPI only while it waits for one, which it does after the INIT (SDM table 11-1, note 1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Orders(pub u32);

/// With the vector in the low bits.
const STARTED: u32 = 1 << 8;
const NMI: u32 = 1 << 9;
const INIT: u32 = 1 << 10;
/// A second NMI.
const AGAIN: u32 = 1 << 11;

impl Orders {
    pub fn init(self) -> Orders {
        Orders(INIT)
    }

    /// Two are kept: a CPU that has none runs the first one's handler while the second waits (SDM 7.7.1). More are lost there too.
    pub fn nmi(self) -> Orders {
        Orders(self.0 | if self.0 & NMI == 0 { NMI } else { AGAIN })
    }

    /// Of several startup IPIs, the first: the CPU runs when the others come. A kernel sends two.
    pub fn start(self, vector: u8) -> Orders {
        if self.0 & STARTED != 0 { self } else { Orders(self.0 | STARTED | u32::from(vector)) }
    }

    pub fn has_init(self) -> bool {
        self.0 & INIT != 0
    }

    pub fn nmis(self) -> u8 {
        u8::from(self.0 & NMI != 0) + u8::from(self.0 & AGAIN != 0)
    }

    pub fn start_page(self) -> Option<u8> {
        (self.0 & STARTED != 0).then_some(self.0 as u8)
    }

    /// Does to the registers what the INIT and the startup IPI do. True after an INIT: the TLB is empty then.
    pub fn apply(self, s: &mut CpuState, bsp: bool) -> bool {
        if self.has_init() {
            init(s, bsp);
        }
        if let Some(page) = self.start_page() {
            start(s, page);
        }
        self.has_init()
    }
}

/// INIT: as after a reset, but for what SDM table 11-1 says it keeps. The boot CPU runs, the others wait.
fn init(old: &mut CpuState, bsp: bool) {
    let mut s = CpuState::reset(bsp);
    s.fpu = old.fpu.clone();
    // CD and NW stay as they were.
    const CACHES: u64 = 3 << 29;
    s.cr0 = s.cr0 & !CACHES | old.cr0 & CACHES;
    // The MSRs stay, but for EFER.
    s.msr = Msrs { efer: s.msr.efer, ..old.msr };
    *old = s;
}

/// A startup IPI: real mode at page `page` of the first MiB. Only a CPU that waits for one takes it (SDM 10.4.4.1).
fn start(s: &mut CpuState, page: u8) {
    if s.activity != Activity::WaitForSipi {
        return;
    }
    let cs = &mut s.seg[seg::CS];
    cs.selector = u16::from(page) << 8;
    cs.base = u64::from(page) << 12;
    s.rip = 0;
    s.activity = Activity::Running;
}

#[cfg(test)]
mod tests {
    use emu_x86cpu::{cr0, efer};

    use super::*;

    #[test]
    fn what_a_cpu_takes_depends_on_the_order() {
        let none = Orders::default();
        let at = |orders: Orders, bsp| {
            let mut s = CpuState::reset(true);
            s.rip = 0x1234;
            let flushed = orders.apply(&mut s, bsp);
            assert_eq!(flushed, orders.has_init());
            (s.activity, s.seg[seg::CS].base + s.rip)
        };
        let waits = (Activity::WaitForSipi, 0xffff_fff0);
        assert_eq!(at(none.init().start(0x9a).start(0x9b), false), (Activity::Running, 0x9_a000), "the first of two");
        assert_eq!(at(none.start(0x9a), false), (Activity::Running, 0xffff_0000 + 0x1234), "it runs already");
        assert_eq!(at(none.start(0x9a).init(), false), waits, "sent to a CPU that ran");
        assert_eq!(at(none.start(0x9a).init().start(0x9b), false), (Activity::Running, 0x9_b000));
        assert_eq!(at(none.init().start(0x9a).init(), false), waits);
        assert_eq!(at(none.init().start(0x9a), true), (Activity::Running, 0xffff_fff0), "the boot CPU waits for none");
        assert_eq!([none.nmi().init(), none.init().nmi().start(1), none.nmi().nmi().nmi()].map(Orders::nmis), [0, 1, 2]);
    }

    #[test]
    fn an_init_keeps_what_the_manual_says() {
        let mut s = CpuState::reset(false);
        s.activity = Activity::Halted;
        s.fpu.0[160] = 7;
        (s.cr0, s.cr3, s.msr.efer, s.msr.star, s.gpr[3]) = (cr0::PE | cr0::PG, 0x1000, efer::LMA, 5, 9);
        s.msr.tsc_offset = 77;
        s.blocked.nmi = true;
        Orders::default().init().apply(&mut s, false);
        assert_eq!((s.cr0, s.cr3, s.msr.efer, s.gpr[3], s.blocked.nmi), (cr0::ET, 0, 0, 0, false));
        assert_eq!((s.fpu.0[160], s.msr.star, s.msr.tsc_offset, s.activity), (7, 5, 77, Activity::WaitForSipi));
    }
}
