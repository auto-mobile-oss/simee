//! Where a vCPU's host time goes around translated code: how often it came out and why, and how
//! long from coming out until it went in again (`EMU_ARM_TRANSLATE_PROFILE=1`, #6235).
//!
//! Off by default: each exit then costs one branch. On, a few host counter reads and a table
//! update per exit.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hasher};

use emu_a64gen::Reason;

/// The host's fine clock: the virtual counter on arm64, which a thread reads without a call.
#[cfg(target_arch = "aarch64")]
pub(crate) fn ticks() -> u64 {
    let now: u64;
    // SAFETY: reads a register EL0 may read on Linux and macOS.
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) now, options(nomem, nostack)) };
    now
}

#[cfg(not(target_arch = "aarch64"))]
pub(crate) fn ticks() -> u64 {
    0
}

#[cfg(target_arch = "aarch64")]
fn frequency() -> u64 {
    let hz: u64;
    // SAFETY: reads a register EL0 may read on Linux and macOS.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack)) };
    hz.max(1)
}

#[cfg(not(target_arch = "aarch64"))]
fn frequency() -> u64 {
    1
}

/// A multiplying hash: the tables are read on every exit, and SipHash would be most of what a
/// profile costs.
#[derive(Default)]
struct Quick(u64);

impl Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type Table<K> = HashMap<K, Total, BuildHasherDefault<Quick>>;

/// What the exit was, for the table: the reason and, for the interpreter's instruction, what
/// kind it is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Exit {
    /// Which branch: `emu_a64gen::NEXT_RETURN` and the others.
    Next(u16),
    Link,
    Budget,
    Svc,
    Eret,
    /// The interpreter ran this kind of instruction (`Class`'s name, a system register's number).
    Interpret(&'static str, u16),
    Miss {
        view: u32,
        write: bool,
    },
    /// Every exit that is not one of these: no block at the PC, a fetch that faults.
    Other,
}

impl Exit {
    pub(crate) fn of(reason: Reason) -> Exit {
        match reason {
            Reason::Next => Exit::Next(0),
            Reason::Link => Exit::Link,
            Reason::Budget => Exit::Budget,
            Reason::Svc => Exit::Svc,
            Reason::Eret => Exit::Eret,
            Reason::Interpret => Exit::Interpret("", 0),
            Reason::Miss { view, write } => Exit::Miss { view, write },
        }
    }

    fn name(self) -> String {
        match self {
            Exit::Next(kind) => format!("next-{}", ["return", "indirect", "call", "direct"][usize::from(kind & 3)]),
            Exit::Link => "link".into(),
            Exit::Budget => "budget".into(),
            Exit::Svc => "svc".into(),
            Exit::Eret => "eret".into(),
            Exit::Interpret(class, 0) => format!("interpret-{class}"),
            Exit::Interpret(class, r) => {
                format!("interpret-{class}-{}:{}:{}:{}:{}", r >> 14, (r >> 11) & 7, (r >> 7) & 15, (r >> 3) & 15, r & 7)
            }
            Exit::Miss { view, write } => {
                format!("miss-el{}{}-{}", if view == 0 { 0 } else { 1 }, if view == 2 { "pan" } else { "" }, if write { "w" } else { "r" })
            }
            Exit::Other => "other".into(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Total {
    count: u64,
    ticks: u64,
}

/// One exit whose time is still running.
struct Open {
    exit: Exit,
    at: u64,
    pc: u64,
    el: u8,
}

#[derive(Default)]
pub(crate) struct Profile {
    by_exit: Table<(Exit, u8)>,
    by_pc: Table<(u64, u8)>,
    open: Option<Open>,
    /// Ticks inside translated code (and the gate), and how many times it was entered.
    inside: Total,
    entered_at: u64,
    /// Ticks in the interpreter's `step`, and the guest instructions that made.
    stepped: Total,
}

impl Profile {
    /// An exit has just come out of translated code, at the guest `pc` at level `el`.
    pub(crate) fn came_out(&mut self, exit: Exit, pc: u64, el: u8) {
        let now = ticks();
        self.inside.count += 1;
        self.inside.ticks += now.wrapping_sub(self.entered_at);
        self.open = Some(Open { exit, at: now, pc, el });
    }

    /// Something other than translated code has run: the exit's time so far goes to it.
    pub(crate) fn closed(&mut self) {
        let Some(open) = self.open.take() else { return };
        let spent = ticks().wrapping_sub(open.at);
        self.add(open.exit, open.pc, open.el, spent);
    }

    /// Translated code is about to be entered.
    pub(crate) fn entering(&mut self) {
        self.closed();
        self.entered_at = ticks();
    }

    /// The interpreter is about to run the instruction at `pc`: an exit the caller made starts
    /// here when translated code wasn't just left.
    pub(crate) fn interpreting(&mut self, pc: u64, el: u8) {
        if self.open.is_none() {
            self.open = Some(Open { exit: Exit::Other, at: ticks(), pc, el });
        }
    }

    /// The instruction the interpreter runs is of this kind. An exit that says only that it is
    /// the interpreter's (or that nothing said) takes the kind; a miss keeps its name.
    pub(crate) fn classed(&mut self, class: &'static str, register: u16) {
        if let Some(open) = &mut self.open
            && matches!(open.exit, Exit::Interpret(..) | Exit::Other)
        {
            open.exit = Exit::Interpret(class, register);
        }
    }

    /// The exit's place is the interpreter's step of one instruction that took this long.
    pub(crate) fn stepped(&mut self, ticks: u64) {
        self.stepped.count += 1;
        self.stepped.ticks += ticks;
    }

    fn add(&mut self, exit: Exit, pc: u64, el: u8, spent: u64) {
        for total in [self.by_exit.entry((exit, el)).or_default(), self.by_pc.entry((pc, el)).or_default()] {
            total.count += 1;
            total.ticks += spent;
        }
    }

    /// The table: exits by kind and level, the busiest addresses, in milliseconds of host time.
    pub(crate) fn report(&self) -> String {
        let hz = frequency() as f64;
        let ms = |ticks: u64| ticks as f64 * 1e3 / hz;
        let mut out = format!(
            "profile: in translated code {:.0} ms over {} entries, interpreter steps {:.0} ms over {}",
            ms(self.inside.ticks),
            self.inside.count,
            ms(self.stepped.ticks),
            self.stepped.count
        );
        let mut rows: Vec<_> = self.by_exit.iter().collect();
        rows.sort_unstable_by_key(|a| std::cmp::Reverse(a.1.ticks));
        let all: u64 = rows.iter().map(|(_, t)| t.ticks).sum();
        let _ = write!(out, "; exits {:.0} ms total", ms(all));
        for ((exit, el), total) in rows.into_iter().take(40) {
            let _ = write!(out, "\n  exit el{el} {}: {} x, {:.0} ms", exit.name(), total.count, ms(total.ticks));
        }
        let mut places: Vec<_> = self.by_pc.iter().collect();
        places.sort_unstable_by_key(|a| std::cmp::Reverse(a.1.ticks));
        for ((pc, el), total) in places.into_iter().take(30) {
            let _ = write!(out, "\n  at el{el} {pc:#x}: {} x, {:.0} ms", total.count, ms(total.ticks));
        }
        out
    }
}
