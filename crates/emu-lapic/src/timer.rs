//! The timer (SDM vol. 3A, 11.5.4) as arithmetic over a time the caller gives: nothing here reads a
//! clock. [`Timer::advance`] says whether it expired by then, [`Timer::next_expiry`] when it will.

/// The caller's two clocks, read together.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Time {
    /// The timer's input clock before the divider: the core crystal clock of CPUID leaf 15H, or the
    /// bus clock. It must not go backwards; if it does, the count holds still until it catches up.
    pub ticks: u64,
    /// The guest's time-stamp counter, which the guest may set to anything.
    pub tsc: u64,
}

/// The LVT timer entry's mode, bits 18:17.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Mode {
    OneShot,
    Periodic,
    TscDeadline,
    /// 11B: the timer stays stopped.
    Reserved,
}

/// When the timer next expires.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Wake {
    /// When [`Time::ticks`] reaches this.
    Ticks(u64),
    /// When [`Time::tsc`] reaches this.
    Tsc(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Timer {
    /// The initial count register.
    pub initial: u32,
    /// The divide configuration register.
    pub divide: u32,
    /// The count at `start`; 0 when the timer is stopped.
    pub count: u32,
    /// The [`Time::ticks`] `count` is as of.
    pub start: u64,
    /// `IA32_TSC_DEADLINE`; 0 when disarmed.
    pub deadline: u64,
}

/// The divide configuration's writable bits; bit 2 is reserved.
pub const DIVIDE_BITS: u32 = 0b1011;

pub fn mode(lvt: u32) -> Mode {
    let m = (lvt >> 17) & 3;
    if m == 0 {
        Mode::OneShot
    } else if m == 1 {
        Mode::Periodic
    } else if m == 2 {
        Mode::TscDeadline
    } else {
        Mode::Reserved
    }
}

/// Whether `mode` counts the initial count down.
pub fn counts(mode: Mode) -> bool {
    matches!(mode, Mode::OneShot | Mode::Periodic)
}

/// What the divide configuration divides by (SDM figure 11-10): bits 3, 1 and 0 as a number count 2,
/// 4, up to 128, and then 1.
pub fn divisor(divide: u32) -> u64 {
    let n = ((divide >> 1) & 4) | (divide & 3);
    if n == 0 {
        2
    } else if n == 1 {
        4
    } else if n == 2 {
        8
    } else if n == 3 {
        16
    } else if n == 4 {
        32
    } else if n == 5 {
        64
    } else if n == 6 {
        128
    } else {
        1
    }
}

impl Timer {
    /// Stopped, every register 0.
    pub fn reset() -> Timer {
        Timer { initial: 0, divide: 0, count: 0, start: 0, deadline: 0 }
    }

    /// The timer's counts from `start` to `ticks`.
    pub fn elapsed(&self, ticks: u64) -> u64 {
        ticks.saturating_sub(self.start) / divisor(self.divide)
    }

    /// The current count register at `ticks`.
    pub fn current(&self, mode: Mode, ticks: u64) -> u32 {
        if self.count == 0 || !counts(mode) {
            return 0;
        }
        let gone = self.elapsed(ticks);
        if gone < self.count as u64 {
            return self.count - gone as u32;
        }
        match mode {
            Mode::Periodic => self.reloaded(gone - self.count as u64),
            _ => 0,
        }
    }

    /// The count `past` counts after a periodic timer reached 0 and loaded its initial count again.
    pub fn reloaded(&self, past: u64) -> u32 {
        if self.initial == 0 { 0 } else { self.initial - (past % self.initial as u64) as u32 }
    }

    /// Brings the timer up to `now`: whether it expired since the last call. A periodic timer that
    /// expired several times says so once, as its interrupt is one IRR bit.
    pub fn advance(&mut self, mode: Mode, now: Time) -> bool {
        match mode {
            Mode::TscDeadline => {
                if self.deadline == 0 || now.tsc < self.deadline {
                    return false;
                }
                self.deadline = 0;
                true
            }
            Mode::Reserved => false,
            Mode::OneShot | Mode::Periodic => {
                let gone = self.elapsed(now.ticks);
                if self.count == 0 || gone < self.count as u64 {
                    return false;
                }
                self.count = self.current(mode, now.ticks);
                // Whole counts only, so the part of one under way isn't lost.
                self.start += gone * divisor(self.divide);
                true
            }
        }
    }

    /// When the timer expires next, if it is running.
    pub fn next_expiry(&self, mode: Mode) -> Option<Wake> {
        match mode {
            Mode::TscDeadline => {
                if self.deadline == 0 {
                    None
                } else {
                    Some(Wake::Tsc(self.deadline))
                }
            }
            Mode::Reserved => None,
            Mode::OneShot | Mode::Periodic => {
                if self.count == 0 {
                    None
                } else {
                    let span = self.count as u64 * divisor(self.divide);
                    Some(Wake::Ticks(self.start.saturating_add(span)))
                }
            }
        }
    }

    /// The guest writes the initial count: the count starts again from it, or stops for 0. In
    /// TSC-deadline mode the write is ignored (SDM 11.5.4.1).
    pub fn set_initial(&mut self, mode: Mode, initial: u32, ticks: u64) {
        if counts(mode) {
            self.initial = initial;
            self.count = initial;
            self.start = ticks;
        }
    }

    /// The guest writes the divide configuration: the count goes on from where it is, at the new
    /// rate. Call after [`advance`](Self::advance), or an expiry not seen yet is lost.
    pub fn set_divide(&mut self, mode: Mode, divide: u32, ticks: u64) {
        self.count = self.current(mode, ticks);
        self.start = ticks;
        self.divide = divide & DIVIDE_BITS;
    }

    /// The guest changes the timer's mode. Going to or from TSC-deadline mode disarms the timer
    /// (SDM 11.5.4.1); one-shot and periodic share a count that goes on.
    pub fn change_mode(&mut self, from: Mode, to: Mode) {
        if !counts(from) || !counts(to) {
            self.count = 0;
        }
        if !matches!((from, to), (Mode::TscDeadline, Mode::TscDeadline)) {
            self.deadline = 0;
        }
    }

    /// The guest writes `IA32_TSC_DEADLINE`: 0 disarms. Ignored outside TSC-deadline mode.
    pub fn set_deadline(&mut self, mode: Mode, deadline: u64) {
        if matches!(mode, Mode::TscDeadline) {
            self.deadline = deadline;
        }
    }
}
