//! The generic timer of EL0 and EL1 (Arm ARM, "The Generic Timer") over a count the caller gives:
//! nothing here reads a clock. `count` is the physical counter, `CNTPCT_EL0`; the virtual one is it
//! less [`GenericTimers::offset`].

const CTL_ENABLE: u32 = 1 << 0;
const CTL_IMASK: u32 = 1 << 1;
const CTL_ISTATUS: u32 = 1 << 2;

/// One timer. Every `count` here is the counter this timer compares with.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub struct Timer {
    /// The enable and mask bits of `CNTx_CTL_EL0`.
    pub ctl: u32,
    /// `CNTx_CVAL_EL0`.
    pub cval: u64,
}

impl Default for Timer {
    fn default() -> Timer {
        Timer::new()
    }
}

impl Timer {
    pub const fn new() -> Timer {
        Timer { ctl: 0, cval: 0 }
    }

    /// Enabled, and the counter has reached the compare value.
    pub fn status(&self, count: u64) -> bool {
        self.ctl & CTL_ENABLE != 0 && count >= self.cval
    }

    /// The interrupt line.
    pub fn line(&self, count: u64) -> bool {
        self.status(count) && self.ctl & CTL_IMASK == 0
    }

    pub fn read_ctl(&self, count: u64) -> u32 {
        let status = if self.status(count) { CTL_ISTATUS } else { 0 };
        self.ctl & (CTL_ENABLE | CTL_IMASK) | status
    }

    pub fn write_ctl(&mut self, value: u32) {
        self.ctl = value & (CTL_ENABLE | CTL_IMASK);
    }

    /// `CNTx_TVAL_EL0`: the compare value less the counter, in 32 bits.
    pub fn read_tval(&self, count: u64) -> u32 {
        self.cval.wrapping_sub(count) as u32
    }

    /// Sets the compare value `value`, signed, after the counter.
    pub fn write_tval(&mut self, count: u64, value: u32) {
        self.cval = count.wrapping_add(value as i32 as i64 as u64);
    }

    /// How many counts until the line rises; `None` while it is up, masked or the timer off.
    pub fn ticks_until_line(&self, count: u64) -> Option<u64> {
        if self.ctl & (CTL_ENABLE | CTL_IMASK) == CTL_ENABLE && count < self.cval { Some(self.cval - count) } else { None }
    }
}

/// A trapped access to a timer register.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum TimerReg {
    Frequency,
    PhysicalCount,
    VirtualCount,
    PhysicalTval,
    PhysicalCtl,
    PhysicalCval,
    VirtualTval,
    VirtualCtl,
    VirtualCval,
}

impl TimerReg {
    /// The register an `MRS` or `MSR` names.
    pub fn decode(op0: u8, op1: u8, crn: u8, crm: u8, op2: u8) -> Option<TimerReg> {
        if op0 != 3 || op1 != 3 || crn != 14 {
            return None;
        }
        match (crm, op2) {
            (0, 0) => Some(TimerReg::Frequency),
            (0, 1) => Some(TimerReg::PhysicalCount),
            (0, 2) => Some(TimerReg::VirtualCount),
            (2, 0) => Some(TimerReg::PhysicalTval),
            (2, 1) => Some(TimerReg::PhysicalCtl),
            (2, 2) => Some(TimerReg::PhysicalCval),
            (3, 0) => Some(TimerReg::VirtualTval),
            (3, 1) => Some(TimerReg::VirtualCtl),
            (3, 2) => Some(TimerReg::VirtualCval),
            _ => None,
        }
    }
}

/// A vCPU's two timers. Whether EL0 may reach them (`CNTKCTL_EL1`) is the CPU's business.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub struct GenericTimers {
    /// `CNTV_*`.
    pub virt: Timer,
    /// `CNTP_*`.
    pub phys: Timer,
    /// `CNTVOFF_EL2`: the physical count less the virtual one.
    pub offset: u64,
}

impl GenericTimers {
    pub const fn new(offset: u64) -> GenericTimers {
        GenericTimers { virt: Timer::new(), phys: Timer::new(), offset }
    }

    pub fn virtual_count(&self, count: u64) -> u64 {
        count.wrapping_sub(self.offset)
    }

    /// An `MRS`, at physical count `count` of a counter of `frequency` hertz.
    pub fn read(&self, reg: TimerReg, count: u64, frequency: u32) -> u64 {
        let virtual_count = self.virtual_count(count);
        match reg {
            TimerReg::Frequency => frequency as u64,
            TimerReg::PhysicalCount => count,
            TimerReg::VirtualCount => virtual_count,
            TimerReg::PhysicalTval => self.phys.read_tval(count) as u64,
            TimerReg::PhysicalCtl => self.phys.read_ctl(count) as u64,
            TimerReg::PhysicalCval => self.phys.cval,
            TimerReg::VirtualTval => self.virt.read_tval(virtual_count) as u64,
            TimerReg::VirtualCtl => self.virt.read_ctl(virtual_count) as u64,
            TimerReg::VirtualCval => self.virt.cval,
        }
    }

    /// An `MSR`; `false` for a register EL1 can't write, which is undefined.
    pub fn write(&mut self, reg: TimerReg, count: u64, value: u64) -> bool {
        let virtual_count = self.virtual_count(count);
        match reg {
            TimerReg::Frequency | TimerReg::PhysicalCount | TimerReg::VirtualCount => return false,
            TimerReg::PhysicalTval => self.phys.write_tval(count, value as u32),
            TimerReg::PhysicalCtl => self.phys.write_ctl(value as u32),
            TimerReg::PhysicalCval => self.phys.cval = value,
            TimerReg::VirtualTval => self.virt.write_tval(virtual_count, value as u32),
            TimerReg::VirtualCtl => self.virt.write_ctl(value as u32),
            TimerReg::VirtualCval => self.virt.cval = value,
        }
        true
    }

    /// How many counts until one of the lines rises: when to wake the vCPU. `None` when neither will.
    pub fn ticks_until_interrupt(&self, count: u64) -> Option<u64> {
        let v = self.virt.ticks_until_line(self.virtual_count(count));
        let p = self.phys.ticks_until_line(count);
        match (v, p) {
            (Some(a), Some(b)) => Some(if a < b { a } else { b }),
            (Some(a), None) => Some(a),
            (None, b) => b,
        }
    }
}
