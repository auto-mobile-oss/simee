//! A vCPU's CPU interface (IHI 0069, "The GIC CPU interface", the `ICC_*` system registers), and
//! with it the SGIs and PPIs its redistributor holds.

use crate::bank::{Bank, Candidate, PRIORITY_MASK, best};
use crate::distributor::{CTLR_GROUP0, CTLR_GROUP1};
use crate::{Distributor, GenericTimers, PHYSICAL_TIMER_INTID, SPURIOUS, Sgi, VIRTUAL_TIMER_INTID};

/// The lowest binary points 5 bits of priority allow.
const BPR0_MIN: u8 = 2;
const BPR1_MIN: u8 = 3;
/// `ICC_CTLR_EL1`'s fixed fields: 5 priority bits, 16-bit INTIDs, affinity 3, SGI range selectors.
const CTLR_FIXED: u64 = 4 << 8 | 1 << 15 | 1 << 18;
/// `ICC_SRE_EL1`: system registers, with no IRQ or FIQ bypass.
const SRE: u64 = 7;

/// A vCPU's redistributor and CPU interface. The fields are public to save and restore it; no
/// function panics for any value of them.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub struct Cpu {
    /// `Aff3.Aff2.Aff1.Aff0` of `MPIDR_EL1`.
    pub affinity: u32,
    /// `GICR_TYPER.Processor_Number`.
    pub number: u16,
    /// The last redistributor of the contiguous ones.
    pub last: bool,
    /// The SGIs and PPIs.
    pub private: Bank,
    /// `GICR_WAKER.ProcessorSleep`: nothing is signaled.
    pub asleep: bool,
    /// `ICC_PMR_EL1`.
    pub pmr: u8,
    pub bpr0: u8,
    pub bpr1: u8,
    /// `ICC_CTLR_EL1.CBPR` and `.EOImode`.
    pub cbpr: bool,
    pub eoimode: bool,
    pub igrpen0: bool,
    pub igrpen1: bool,
    /// The active priorities of each group: bit `i` is priority `8 i`.
    pub ap0r: u32,
    pub ap1r: u32,
}

/// An `ICC_*` register.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum IccReg {
    Pmr,
    Iar0,
    Eoir0,
    Hppir0,
    Bpr0,
    Ap0r0,
    Ap1r0,
    Dir,
    Rpr,
    Sgi1r,
    Asgi1r,
    Sgi0r,
    Iar1,
    Eoir1,
    Hppir1,
    Bpr1,
    Ctlr,
    Sre,
    Igrpen0,
    Igrpen1,
}

impl IccReg {
    /// The register an `MRS` or `MSR` names. `AP0R1` to `AP1R3` are not here: 5 bits of priority
    /// have none, so they are undefined.
    pub fn decode(op0: u8, op1: u8, crn: u8, crm: u8, op2: u8) -> Option<IccReg> {
        if op0 != 3 || op1 != 0 {
            return None;
        }
        if crn == 4 {
            return if crm == 6 && op2 == 0 { Some(IccReg::Pmr) } else { None };
        }
        if crn != 12 {
            return None;
        }
        match (crm, op2) {
            (8, 0) => Some(IccReg::Iar0),
            (8, 1) => Some(IccReg::Eoir0),
            (8, 2) => Some(IccReg::Hppir0),
            (8, 3) => Some(IccReg::Bpr0),
            (8, 4) => Some(IccReg::Ap0r0),
            (9, 0) => Some(IccReg::Ap1r0),
            (11, 1) => Some(IccReg::Dir),
            (11, 3) => Some(IccReg::Rpr),
            (11, 5) => Some(IccReg::Sgi1r),
            (11, 6) => Some(IccReg::Asgi1r),
            (11, 7) => Some(IccReg::Sgi0r),
            (12, 0) => Some(IccReg::Iar1),
            (12, 1) => Some(IccReg::Eoir1),
            (12, 2) => Some(IccReg::Hppir1),
            (12, 3) => Some(IccReg::Bpr1),
            (12, 4) => Some(IccReg::Ctlr),
            (12, 5) => Some(IccReg::Sre),
            (12, 6) => Some(IccReg::Igrpen0),
            (12, 7) => Some(IccReg::Igrpen1),
            _ => None,
        }
    }
}

/// What a register write asks of the caller.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum IccEffect {
    None,
    /// Give it to every vCPU it [`targets`](Sgi::targets), this one too.
    Send(Sgi),
}

/// The number of `word`'s lowest set bit; 32 for 0.
fn lowest_bit(word: u32) -> u32 {
    let mut i = 0u32;
    while i < 32 {
        if word & (1u32 << i) != 0 {
            return i;
        }
        i += 1;
    }
    32
}

/// The bits of a priority that decide preemption: those above the binary point.
fn above_point(point: u8) -> u8 {
    (0xffu32 << (point % 9)) as u8
}

impl Cpu {
    /// The vCPU with this affinity after reset: asleep, everything off. `last`: its redistributor is
    /// the last one.
    pub const fn new(number: u16, affinity: u32, last: bool) -> Cpu {
        Cpu {
            affinity,
            number,
            last,
            private: Bank::new(0xffff),
            asleep: true,
            pmr: 0,
            bpr0: BPR0_MIN,
            bpr1: BPR1_MIN,
            cbpr: false,
            eoimode: false,
            igrpen0: false,
            igrpen1: false,
            ap0r: 0,
            ap1r: 0,
        }
    }

    /// A device of this vCPU drives PPI `intid` (16 to 31); other INTIDs are ignored.
    pub fn set_ppi(&mut self, intid: u32, high: bool) {
        if intid >= 16 && intid < 32 {
            self.private.set_line(intid, high);
        }
    }

    /// Sets the two timers' lines as they are at physical count `count`.
    pub fn update_timers(&mut self, timers: &GenericTimers, count: u64) {
        let virtual_count = timers.virtual_count(count);
        self.set_ppi(VIRTUAL_TIMER_INTID, timers.virt.line(virtual_count));
        self.set_ppi(PHYSICAL_TIMER_INTID, timers.phys.line(count));
    }

    /// An SGI that [`targets`](Sgi::targets) this vCPU: pending, if the INTID is in its group.
    pub fn receive_sgi(&mut self, s: Sgi) {
        let bit = 1u32 << (s.intid % 16);
        if (self.private.group & bit != 0) == s.group1 {
            self.private.latched |= bit;
        }
    }

    /// The highest priority interrupt pending for this vCPU, in an enabled group, whether or not the
    /// priority mask and what is active let it through.
    pub fn highest_pending(&self, d: &Distributor) -> Option<Candidate> {
        if self.asleep {
            return None;
        }
        let group0 = self.igrpen0 && d.ctlr & CTLR_GROUP0 != 0;
        let group1 = self.igrpen1 && d.ctlr & CTLR_GROUP1 != 0;
        let mut found = best(&self.private, 0, self.private.candidates(group0, group1), None);
        let mut w = 0u32;
        while w < 8 {
            let b = &d.spis[w as usize];
            let mask = b.candidates(group0, group1) & d.routed(w, self.affinity);
            found = best(b, 32 + 32 * w, mask, found);
            w += 1;
        }
        found
    }

    /// The running priority: that of the highest active one, 0xff when none is.
    pub fn running_priority(&self) -> u8 {
        let n = lowest_bit(self.ap0r | self.ap1r);
        if n >= 32 { 0xff } else { (n as u8) * 8 }
    }

    /// The group priority: the part of `priority` that preempts, for an interrupt of this group.
    pub fn group_priority(&self, priority: u8, group1: bool) -> u8 {
        let mask = if group1 && !self.cbpr { above_point(self.bpr1) } else { above_point((self.bpr0 % 8) + 1) };
        priority & mask & PRIORITY_MASK
    }

    /// Whether the priority mask and what is active let `c` interrupt.
    pub fn admits(&self, c: Candidate) -> bool {
        c.priority < self.pmr && self.group_priority(c.priority, c.group1) < self.running_priority()
    }

    /// The interrupt to signal now: an IRQ for group 1, an FIQ for group 0.
    pub fn signal(&self, d: &Distributor) -> Option<Candidate> {
        match self.highest_pending(d) {
            Some(c) => {
                if self.admits(c) {
                    Some(c)
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// `ICC_IAR0_EL1` or `ICC_IAR1_EL1`: takes the signaled interrupt of that group, which becomes
    /// active; [`SPURIOUS`] when there is none.
    pub fn acknowledge(&mut self, d: &mut Distributor, group1: bool) -> u32 {
        match self.signal(d) {
            Some(c) => {
                if c.group1 != group1 {
                    return SPURIOUS;
                }
                let running = self.group_priority(c.priority, group1);
                let bit = 1u32 << (running / 8);
                if group1 {
                    self.ap1r |= bit;
                } else {
                    self.ap0r |= bit;
                }
                if c.intid < 32 {
                    let own = 1u32 << c.intid;
                    self.private.active |= own;
                    self.private.latched &= !own;
                } else {
                    d.activate(c.intid);
                }
                c.intid
            }
            None => SPURIOUS,
        }
    }

    /// `ICC_EOIR0_EL1` or `ICC_EOIR1_EL1`: drops the highest active priority, if it is this group's,
    /// and with `EOImode` 0 deactivates `intid`. The special INTIDs 1020 to 1023 do nothing.
    pub fn end_of_interrupt(&mut self, d: &mut Distributor, intid: u32, group1: bool) {
        if intid >= 1020 && intid < 1024 {
            return;
        }
        let n = lowest_bit(self.ap0r | self.ap1r);
        if n >= 32 {
            return;
        }
        let bit = 1u32 << n;
        if group1 {
            if self.ap1r & bit == 0 {
                return;
            }
            self.ap1r &= !bit;
        } else {
            if self.ap0r & bit == 0 {
                return;
            }
            self.ap0r &= !bit;
        }
        if !self.eoimode {
            self.deactivate(d, intid);
        }
    }

    /// Ends the active state of `intid`.
    pub fn deactivate(&mut self, d: &mut Distributor, intid: u32) {
        if intid < 32 {
            self.private.active &= !(1u32 << intid);
        } else {
            d.deactivate(intid);
        }
    }

    fn highest_of(&self, d: &Distributor, group1: bool) -> u32 {
        match self.highest_pending(d) {
            Some(c) => {
                if c.group1 == group1 {
                    c.intid
                } else {
                    SPURIOUS
                }
            }
            None => SPURIOUS,
        }
    }

    /// An `MRS`; `None` for a write-only register, which is undefined. Reading an `IAR` takes the
    /// interrupt.
    pub fn icc_read(&mut self, d: &mut Distributor, reg: IccReg) -> Option<u64> {
        let value = match reg {
            IccReg::Pmr => self.pmr as u64,
            IccReg::Iar0 => self.acknowledge(d, false) as u64,
            IccReg::Iar1 => self.acknowledge(d, true) as u64,
            IccReg::Hppir0 => self.highest_of(d, false) as u64,
            IccReg::Hppir1 => self.highest_of(d, true) as u64,
            IccReg::Bpr0 => self.bpr0 as u64,
            IccReg::Bpr1 => (if self.cbpr { self.bpr0 } else { self.bpr1 }) as u64,
            IccReg::Ap0r0 => self.ap0r as u64,
            IccReg::Ap1r0 => self.ap1r as u64,
            IccReg::Rpr => self.running_priority() as u64,
            IccReg::Ctlr => {
                let cbpr = if self.cbpr { 1u64 } else { 0 };
                let eoimode = if self.eoimode { 2u64 } else { 0 };
                CTLR_FIXED | cbpr | eoimode
            }
            IccReg::Sre => SRE,
            IccReg::Igrpen0 => {
                if self.igrpen0 {
                    1
                } else {
                    0
                }
            }
            IccReg::Igrpen1 => {
                if self.igrpen1 {
                    1
                } else {
                    0
                }
            }
            IccReg::Eoir0 | IccReg::Eoir1 | IccReg::Dir | IccReg::Sgi0r | IccReg::Sgi1r | IccReg::Asgi1r => {
                return None;
            }
        };
        Some(value)
    }

    /// An `MSR`; `None` for a read-only register, which is undefined.
    pub fn icc_write(&mut self, d: &mut Distributor, reg: IccReg, value: u64) -> Option<IccEffect> {
        let low = value as u8;
        // INTIDs are the low 24 bits of EOIR and DIR.
        let intid = (value & 0xff_ffff) as u32;
        match reg {
            IccReg::Pmr => self.pmr = low & PRIORITY_MASK,
            IccReg::Eoir0 => self.end_of_interrupt(d, intid, false),
            IccReg::Eoir1 => self.end_of_interrupt(d, intid, true),
            IccReg::Dir => {
                if self.eoimode {
                    self.deactivate(d, intid);
                }
            }
            IccReg::Bpr0 => {
                let point = low % 8;
                self.bpr0 = if point < BPR0_MIN { BPR0_MIN } else { point };
            }
            IccReg::Bpr1 => {
                let point = low % 8;
                if !self.cbpr {
                    self.bpr1 = if point < BPR1_MIN { BPR1_MIN } else { point };
                }
            }
            IccReg::Ap0r0 => self.ap0r = value as u32,
            IccReg::Ap1r0 => self.ap1r = value as u32,
            IccReg::Sgi1r => return Some(IccEffect::Send(Sgi::decode(value, true))),
            IccReg::Sgi0r => return Some(IccEffect::Send(Sgi::decode(value, false))),
            // The other Security state's group 1, and there is none.
            IccReg::Asgi1r => {}
            IccReg::Ctlr => {
                self.cbpr = value & 1 != 0;
                self.eoimode = value & 2 != 0;
            }
            IccReg::Sre => {}
            IccReg::Igrpen0 => self.igrpen0 = value & 1 != 0,
            IccReg::Igrpen1 => self.igrpen1 = value & 1 != 0,
            IccReg::Iar0 | IccReg::Iar1 | IccReg::Hppir0 | IccReg::Hppir1 | IccReg::Rpr => return None,
        }
        Some(IccEffect::None)
    }
}
