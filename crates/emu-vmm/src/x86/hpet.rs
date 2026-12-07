//! The HPET (IA-PC HPET Specification 1.0a) at [`HPET_BASE`](super::layout::HPET_BASE): a 64-bit
//! main counter at 100 MHz and [`HPET_TIMERS`] comparators, each one-shot or periodic, edge or
//! level, 32- or 64-bit, raising an IOAPIC input. Legacy replacement routes timer 0 to GSI 2 (ISA
//! IRQ 0 through the MADT's override) and timer 1 to GSI 8 (the RTC's IRQ), as the kernel expects
//! when it uses the HPET in place of the PIT and RTC.
//!
//! Time is the guest's, read through [`GuestNanos`] (the [`GuestClock`] in a machine, so a frozen
//! or stepped guest clock stops or moves the counter), never a sleep: the model only answers what
//! is due at the time it is asked. A machine drives it with [`Hpet::poll`], which fires what is
//! due and says when (in guest nanoseconds) to poll next, and [`Hpet::set_waker`], which tells it a
//! guest write changed that schedule.
//!
//! Register semantics follow QEMU's `hpet.c` where the specification leaves room (a comparator
//! write in periodic mode sets the period, and the comparator too only with `VAL_SET`; a periodic
//! timer that missed periods fires once and skips ahead).
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::layout::HPET_TIMERS;
use crate::bus::{MmioDevice, le_value, set_le};
use crate::clock::GuestClock;
use crate::irq::IrqLine;

/// The register window's length.
pub const HPET_SIZE: u64 = 0x400;
/// The counter's tick, in femtoseconds: 10 ns, 100 MHz (QEMU's).
pub const PERIOD_FS: u64 = 10_000_000;
const FS_PER_NS: u128 = 1_000_000;
const VENDOR: u64 = 0x8086;
const REVISION: u64 = 1;
/// The IOAPIC inputs a timer may be routed to: 2, 8 and 16–23 (QEMU's `pc` board).
pub const INT_ROUTE_CAP: u32 = 0x00ff_0104;
/// Legacy replacement's inputs for timers 0 and 1.
pub const LEGACY_GSI: [usize; 2] = [2, 8];

const GCAP_ID: u64 = 0x000;
const GEN_CONF: u64 = 0x010;
const GINTR_STA: u64 = 0x020;
const MAIN_COUNTER: u64 = 0x0f0;
const TIMER_BASE: u64 = 0x100;
const TIMER_STRIDE: u64 = 0x20;
const TN_CONF: u64 = 0x00;
const TN_CMP: u64 = 0x08;

const ENABLE_CNF: u64 = 1 << 0;
const LEG_RT_CNF: u64 = 1 << 1;

const TN_INT_LEVEL: u64 = 1 << 1;
const TN_INT_ENB: u64 = 1 << 2;
const TN_PERIODIC: u64 = 1 << 3;
const TN_PER_INT_CAP: u64 = 1 << 4;
const TN_SIZE_CAP: u64 = 1 << 5;
const TN_VAL_SET: u64 = 1 << 6;
const TN_32BIT: u64 = 1 << 8;
const TN_ROUTE_SHIFT: u32 = 9;
const TN_ROUTE: u64 = 0x1f << TN_ROUTE_SHIFT;
/// Writable configuration bits (no FSB delivery is offered).
const TN_WRITABLE: u64 = TN_INT_LEVEL | TN_INT_ENB | TN_PERIODIC | TN_VAL_SET | TN_32BIT | TN_ROUTE;

const N: usize = HPET_TIMERS as usize;

/// The guest's time in nanoseconds, from any fixed origin.
pub trait GuestNanos: Send + Sync {
    fn now_ns(&self) -> u64;
}

impl GuestNanos for GuestClock {
    /// The host's monotonic clock moved by however far the guest's clock leads it (freezes,
    /// steps and rates, #187). The two are separate reads, so while the clock is frozen or runs
    /// at another rate this can step back by the time between them; [`Hpet`] clamps what it
    /// reads to never go back.
    fn now_ns(&self) -> u64 {
        sim_hostclock::mono_ns().saturating_add_signed(self.lead_ns())
    }
}

#[derive(Clone, Copy, Default)]
struct Timer {
    config: u64,
    cmp: u64,
    period: u64,
    /// The counter when this timer was last checked: a match in `(from, now]` fires it.
    from: u64,
    /// The input a level interrupt holds raised.
    asserted: Option<usize>,
}

impl Timer {
    fn mask(&self) -> u64 {
        if self.config & TN_32BIT != 0 { u32::MAX.into() } else { u64::MAX }
    }
}

struct State {
    config: u64,
    isr: u64,
    /// The counter's value at `enabled_at` (or now, while halted).
    counter: u64,
    enabled_at: u64,
    timers: [Timer; N],
    /// The latest time read: a reading behind it (two threads' reads landing out of order, or
    /// the guest clock's own jitter) is taken as no time passed, so the counter never runs back.
    last_now: u64,
}

/// A line change to make once the state lock is released.
type Action = (usize, bool);

impl State {
    /// `raw`, read under the state lock, clamped to never go back.
    fn now(&mut self, raw: u64) -> u64 {
        self.last_now = self.last_now.max(raw);
        self.last_now
    }

    fn enabled(&self) -> bool {
        self.config & ENABLE_CNF != 0
    }

    fn counter(&self, now: u64) -> u64 {
        if !self.enabled() {
            return self.counter;
        }
        let ticks = u128::from(now.saturating_sub(self.enabled_at)) * FS_PER_NS / u128::from(PERIOD_FS);
        self.counter.wrapping_add(ticks as u64)
    }

    fn route(&self, n: usize) -> usize {
        if self.config & LEG_RT_CNF != 0 && n < LEGACY_GSI.len() {
            LEGACY_GSI[n]
        } else {
            ((self.timers[n].config & TN_ROUTE) >> TN_ROUTE_SHIFT) as usize
        }
    }

    /// Fires every timer whose comparator the counter passed since its last check.
    fn sync(&mut self, now: u64, out: &mut Vec<Action>) {
        let c = self.counter(now);
        for n in 0..N {
            let t = self.timers[n];
            let mask = t.mask();
            let to_cmp = t.cmp.wrapping_sub(t.from) & mask;
            let to_now = c.wrapping_sub(t.from) & mask;
            if self.enabled() && t.config & TN_INT_ENB != 0 && to_cmp != 0 && to_cmp <= to_now {
                self.fire(n, c, out);
            }
            self.timers[n].from = c;
        }
    }

    fn fire(&mut self, n: usize, c: u64, out: &mut Vec<Action>) {
        let t = &mut self.timers[n];
        let mask = t.mask();
        if t.config & TN_PERIODIC != 0 && t.period & mask != 0 {
            // Skip ahead past the counter, firing once for any periods missed.
            let period = t.period & mask;
            let late = c.wrapping_sub(t.cmp) & mask;
            t.cmp = t.cmp.wrapping_add((late / period + 1).wrapping_mul(period)) & mask;
        }
        if t.config & TN_INT_LEVEL != 0 {
            self.isr |= 1 << n;
        } else {
            let gsi = self.route(n);
            out.push((gsi, true));
            out.push((gsi, false));
        }
    }

    /// Raises or lowers each level timer's line to match its status bit and configuration.
    fn update_lines(&mut self, out: &mut Vec<Action>) {
        for n in 0..N {
            let t = self.timers[n];
            let want = (self.enabled() && t.config & TN_INT_ENB != 0 && t.config & TN_INT_LEVEL != 0 && self.isr & (1 << n) != 0)
                .then(|| self.route(n));
            if want != t.asserted {
                if let Some(old) = t.asserted {
                    out.push((old, false));
                }
                if let Some(new) = want {
                    out.push((new, true));
                }
                self.timers[n].asserted = want;
            }
        }
    }

    /// When the next timer comes due, in guest nanoseconds.
    fn next_deadline(&self, now: u64) -> Option<u64> {
        if !self.enabled() {
            return None;
        }
        let c = self.counter(now);
        let ns_per_tick = u128::from(PERIOD_FS) / FS_PER_NS;
        self.timers
            .iter()
            .filter(|t| t.config & TN_INT_ENB != 0)
            .map(|t| {
                let mask = t.mask();
                let ticks = match t.cmp.wrapping_sub(c) & mask {
                    // Just matched: next at the wrap.
                    0 => u128::from(mask) + 1,
                    d => u128::from(d),
                };
                // The counter reaches the comparator at the start of that tick.
                let into_tick = u128::from(now.saturating_sub(self.enabled_at)) % ns_per_tick;
                let ns = ticks * ns_per_tick - into_tick;
                now.saturating_add(u64::try_from(ns).unwrap_or(u64::MAX))
            })
            .min()
    }

    fn read(&self, reg: u64, now: u64) -> u64 {
        match reg {
            GCAP_ID => REVISION | (u64::from(HPET_TIMERS) - 1) << 8 | 1 << 13 | 1 << 15 | VENDOR << 16 | PERIOD_FS << 32,
            GEN_CONF => self.config,
            GINTR_STA => self.isr,
            MAIN_COUNTER => self.counter(now),
            r if r >= TIMER_BASE && r < TIMER_BASE + TIMER_STRIDE * N as u64 => {
                let t = &self.timers[((r - TIMER_BASE) / TIMER_STRIDE) as usize];
                match (r - TIMER_BASE) % TIMER_STRIDE {
                    TN_CONF => t.config | TN_PER_INT_CAP | TN_SIZE_CAP | u64::from(INT_ROUTE_CAP) << 32,
                    TN_CMP => t.cmp,
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    /// Writes the bits of `mask` in register `reg` with `val` at time `now` (synced already).
    fn write(&mut self, reg: u64, val: u64, mask: u64, now: u64) {
        let merge = |old: u64| (old & !mask) | (val & mask);
        match reg {
            GEN_CONF => {
                let c = self.counter(now);
                self.config = merge(self.config) & (ENABLE_CNF | LEG_RT_CNF);
                self.counter = c;
                self.enabled_at = now;
            }
            GINTR_STA => self.isr &= !(val & mask),
            MAIN_COUNTER => {
                self.counter = merge(self.counter(now));
                self.enabled_at = now;
                for t in &mut self.timers {
                    t.from = self.counter;
                }
            }
            r if r >= TIMER_BASE && r < TIMER_BASE + TIMER_STRIDE * N as u64 => {
                let n = ((r - TIMER_BASE) / TIMER_STRIDE) as usize;
                let t = &mut self.timers[n];
                match (r - TIMER_BASE) % TIMER_STRIDE {
                    TN_CONF => {
                        t.config = merge(t.config) & TN_WRITABLE;
                        if t.config & TN_32BIT != 0 {
                            t.cmp &= u64::from(u32::MAX);
                            t.period &= u64::from(u32::MAX);
                        }
                        if t.config & TN_INT_LEVEL == 0 {
                            self.isr &= !(1 << n);
                        }
                    }
                    TN_CMP => {
                        let width = t.mask();
                        if t.config & TN_PERIODIC == 0 || t.config & TN_VAL_SET != 0 {
                            t.cmp = merge(t.cmp) & width;
                        }
                        t.period = merge(t.period) & width;
                        t.config &= !TN_VAL_SET;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// The HPET block. Its inputs are lines into the IOAPIC, indexed by GSI.
pub struct Hpet {
    state: Mutex<State>,
    /// Held from computing line changes until they are made, so they reach the lines in the
    /// order the state changed: a guest's status clear can't be overtaken by an earlier raise
    /// and leave a level line stuck high. Taken before `state`, and released after it.
    lines: Mutex<()>,
    clock: Arc<dyn GuestNanos>,
    gsis: Vec<Arc<dyn IrqLine>>,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hpet {
    /// A halted HPET reading time from `clock`, raising `gsis[n]` for IOAPIC input `n` (a board
    /// passes `ioapic.gsi(n)` for every input, or its own line where a PIC shares one).
    pub fn new(clock: Arc<dyn GuestNanos>, gsis: Vec<Arc<dyn IrqLine>>) -> Hpet {
        Hpet {
            state: Mutex::new(State { config: 0, isr: 0, counter: 0, enabled_at: 0, timers: [Timer::default(); N], last_now: 0 }),
            lines: Mutex::new(()),
            clock,
            gsis,
            waker: Mutex::new(None),
        }
    }

    /// Called after a guest write that may have changed [`Hpet::poll`]'s answer.
    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        *locked(&self.waker) = Some(waker);
    }

    /// Fires every timer that came due, and returns the guest time (in [`GuestNanos`]'s
    /// nanoseconds) to poll again at, or `None` while no timer is armed.
    pub fn poll(&self) -> Option<u64> {
        let mut out = Vec::new();
        let _lines = locked(&self.lines);
        let next = {
            let mut s = locked(&self.state);
            let now = s.now(self.clock.now_ns());
            s.sync(now, &mut out);
            s.update_lines(&mut out);
            s.next_deadline(now)
        };
        self.apply(out);
        next
    }

    /// Drives lines outside the state lock (an IOAPIC delivers while it is called), under the
    /// lines lock the caller holds.
    fn apply(&self, out: Vec<Action>) {
        for (gsi, level) in out {
            if let Some(line) = self.gsis.get(gsi) {
                line.set(level);
            }
        }
    }
}

/// The 64-bit register an access falls in, the access's shift within it and its byte mask.
fn split(offset: u64, len: usize) -> (u64, u32, u64) {
    let shift = ((offset & 7) * 8) as u32;
    let bytes = if len >= 8 { u64::MAX } else { (1u64 << (len * 8)) - 1 };
    (offset & !7, shift, bytes << shift)
}

impl MmioDevice for Hpet {
    fn read(&self, offset: u64, data: &mut [u8]) {
        let (reg, shift, _) = split(offset, data.len());
        let v = {
            let mut s = locked(&self.state);
            let now = s.now(self.clock.now_ns());
            s.read(reg, now)
        };
        set_le(data, v >> shift);
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let (reg, shift, mask) = split(offset, data.len());
        let val = le_value(data) << shift;
        let mut out = Vec::new();
        {
            let _lines = locked(&self.lines);
            {
                let mut s = locked(&self.state);
                let now = s.now(self.clock.now_ns());
                s.sync(now, &mut out);
                s.write(reg, val, mask, now);
                s.update_lines(&mut out);
            }
            self.apply(out);
        }
        let waker = locked(&self.waker).clone();
        if let Some(wake) = waker {
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use super::super::inject::Recorder;
    use super::super::ioapic::Ioapic;
    use super::super::layout::IOAPIC_GSIS;
    use super::*;

    #[derive(Default)]
    struct FakeClock(AtomicU64);

    impl GuestNanos for FakeClock {
        fn now_ns(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    impl FakeClock {
        fn advance(&self, ns: u64) {
            self.0.fetch_add(ns, Ordering::SeqCst);
        }

        /// Moves the clock back by `ns`: a reading taken earlier and used late.
        fn rewind(&self, ns: u64) {
            self.0.fetch_sub(ns, Ordering::SeqCst);
        }
    }

    struct Rig {
        clock: Arc<FakeClock>,
        ioapic: Arc<Ioapic>,
        rec: Arc<Recorder>,
        hpet: Hpet,
    }

    /// An HPET into an IOAPIC whose input `n` is unmasked with vector `0x30 + n`; the inputs in
    /// `level` are level-triggered.
    fn rig(level: &[u8]) -> Rig {
        let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
        let rec = Arc::new(Recorder::default());
        let ioapic = Arc::new(Ioapic::new(rec.clone()));
        for n in 0..IOAPIC_GSIS as u8 {
            let trigger = if level.contains(&n) { 1 << 15 } else { 0 };
            ioapic.write(0, &[0x10 + 2 * n]);
            ioapic.write(0x10, &((0x30 + u32::from(n)) | trigger).to_le_bytes());
        }
        let gsis = (0..IOAPIC_GSIS).map(|n| ioapic.gsi(n)).collect();
        let hpet = Hpet::new(clock.clone(), gsis);
        Rig { clock, ioapic, rec, hpet }
    }

    fn r64(h: &Hpet, off: u64) -> u64 {
        let mut b = [0u8; 8];
        h.read(off, &mut b);
        u64::from_le_bytes(b)
    }

    fn r32(h: &Hpet, off: u64) -> u32 {
        let mut b = [0u8; 4];
        h.read(off, &mut b);
        u32::from_le_bytes(b)
    }

    fn w32(h: &Hpet, off: u64, v: u32) {
        h.write(off, &v.to_le_bytes());
    }

    fn w64(h: &Hpet, off: u64, v: u64) {
        h.write(off, &v.to_le_bytes());
    }

    fn conf(n: u64) -> u64 {
        TIMER_BASE + n * TIMER_STRIDE + TN_CONF
    }

    fn cmp(n: u64) -> u64 {
        TIMER_BASE + n * TIMER_STRIDE + TN_CMP
    }

    #[test]
    fn capabilities_say_what_linux_reads() {
        let r = rig(&[]);
        let cap = r64(&r.hpet, GCAP_ID);
        assert_eq!(cap & 0xff, 1, "revision");
        assert_eq!((cap >> 8) & 0x1f, 2, "three timers");
        assert_ne!(cap & (1 << 13), 0, "64-bit counter");
        assert_ne!(cap & (1 << 15), 0, "legacy replacement");
        assert_eq!((cap >> 16) & 0xffff, 0x8086);
        assert_eq!(r32(&r.hpet, GCAP_ID + 4), 10_000_000, "10 ns period, read as the high dword");
        for n in 0..3 {
            let c = r64(&r.hpet, conf(n));
            assert_ne!(c & TN_PER_INT_CAP, 0);
            assert_ne!(c & TN_SIZE_CAP, 0);
            assert_eq!(c >> 32, u64::from(INT_ROUTE_CAP));
            // Capability bits are read-only.
            w64(&r.hpet, conf(n), 0);
            assert_eq!(r64(&r.hpet, conf(n)) >> 32, u64::from(INT_ROUTE_CAP));
        }
    }

    #[test]
    fn the_counter_runs_only_while_enabled() {
        let r = rig(&[]);
        r.clock.advance(5_000);
        assert_eq!(r64(&r.hpet, MAIN_COUNTER), 0);
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        r.clock.advance(1_000);
        assert_eq!(r64(&r.hpet, MAIN_COUNTER), 100, "100 ticks of 10 ns");
        w32(&r.hpet, GEN_CONF, 0);
        r.clock.advance(1_000_000);
        assert_eq!(r64(&r.hpet, MAIN_COUNTER), 100, "halted");
        w64(&r.hpet, MAIN_COUNTER, 0xffff_fff0);
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        r.clock.advance(200);
        assert_eq!(r64(&r.hpet, MAIN_COUNTER), 0x1_0000_0004);
        assert_eq!(r32(&r.hpet, MAIN_COUNTER + 4), 1);
        assert!(r.hpet.poll().is_none(), "no timer armed");
    }

    #[test]
    fn a_one_shot_comparator_fires_once_through_the_ioapic() {
        let r = rig(&[]);
        // Linux's one-shot setup: 32-bit mode, routed to input 20, edge.
        w64(&r.hpet, conf(2), TN_INT_ENB | TN_32BIT | 20 << TN_ROUTE_SHIFT);
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        r.clock.advance(1_000);
        let now = r32(&r.hpet, MAIN_COUNTER);
        w32(&r.hpet, cmp(2), now + 1_000);
        let at = r.hpet.poll().expect("a timer is armed");
        assert_eq!(at, r.clock.now_ns() + 10_000);
        r.clock.advance(9_999);
        assert_eq!(r.hpet.poll(), Some(at));
        assert!(r.rec.take().is_empty());
        r.clock.advance(1);
        let next = r.hpet.poll().expect("a timer is armed");
        assert_eq!(r.rec.take(), vec![0x30 + 20]);
        // Next match is the 32-bit counter's wrap, about 43 s on.
        assert_eq!(next - r.clock.now_ns(), (1 << 32) * 10);
        r.clock.advance(1_000_000);
        r.hpet.poll();
        assert!(r.rec.take().is_empty());
    }

    #[test]
    fn a_periodic_comparator_fires_every_period_and_skips_missed_ones() {
        let r = rig(&[]);
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        // Linux's periodic setup: comparator with VAL_SET, then the period.
        w64(&r.hpet, conf(0), TN_INT_ENB | TN_PERIODIC | TN_VAL_SET | TN_32BIT | 2 << TN_ROUTE_SHIFT);
        let now = r32(&r.hpet, MAIN_COUNTER);
        w32(&r.hpet, cmp(0), now + 100);
        w32(&r.hpet, cmp(0), 100);
        assert_eq!(r64(&r.hpet, conf(0)) & TN_VAL_SET, 0, "VAL_SET clears on the write");
        for _ in 0..3 {
            r.clock.advance(1_000);
            r.hpet.poll();
            assert_eq!(r.rec.take(), vec![0x30 + 2]);
        }
        assert_eq!(r32(&r.hpet, cmp(0)), now + 400);
        // 3.5 periods late: one interrupt, the comparator past the counter.
        r.clock.advance(3_500);
        let next = r.hpet.poll().expect("a timer is armed");
        assert_eq!(r.rec.take(), vec![0x30 + 2]);
        assert_eq!(r32(&r.hpet, cmp(0)), now + 700);
        assert_eq!(next - r.clock.now_ns(), 500);
        // Disabling the interrupt stops it.
        w64(&r.hpet, conf(0), TN_PERIODIC | TN_32BIT);
        r.clock.advance(10_000);
        assert!(r.hpet.poll().is_none());
        assert!(r.rec.take().is_empty());
    }

    #[test]
    fn a_level_timer_holds_its_line_until_the_status_bit_is_cleared() {
        let r = rig(&[16]);
        w64(&r.hpet, conf(1), TN_INT_ENB | TN_INT_LEVEL | 16 << TN_ROUTE_SHIFT);
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        w64(&r.hpet, cmp(1), 10);
        r.clock.advance(100);
        r.hpet.poll();
        assert_eq!(r.rec.take(), vec![0x30 + 16]);
        assert_eq!(r64(&r.hpet, GINTR_STA), 1 << 1);
        // Still raised at EOI: delivered again.
        r.ioapic.eoi(0x30 + 16);
        assert_eq!(r.rec.take(), vec![0x30 + 16]);
        // Status cleared, then EOI: nothing more.
        w64(&r.hpet, GINTR_STA, 1 << 1);
        assert_eq!(r64(&r.hpet, GINTR_STA), 0);
        r.ioapic.eoi(0x30 + 16);
        assert!(r.rec.take().is_empty());
    }

    #[test]
    fn legacy_replacement_routes_timer_0_to_gsi_2_and_timer_1_to_gsi_8() {
        let r = rig(&[]);
        for n in 0..2 {
            w64(&r.hpet, conf(n), TN_INT_ENB | 20 << TN_ROUTE_SHIFT);
            w64(&r.hpet, cmp(n), 10);
        }
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        r.clock.advance(1_000);
        r.hpet.poll();
        assert_eq!(r.rec.take(), vec![0x30 + 20, 0x30 + 20], "without it, the route field");
        w32(&r.hpet, GEN_CONF, (ENABLE_CNF | LEG_RT_CNF) as u32);
        for n in 0..2 {
            w64(&r.hpet, cmp(n), r64(&r.hpet, MAIN_COUNTER) + 10);
        }
        r.clock.advance(1_000);
        r.hpet.poll();
        assert_eq!(r.rec.take(), vec![0x30 + 2, 0x30 + 8]);
    }

    #[test]
    fn a_guest_write_wakes_the_driver() {
        let r = rig(&[]);
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        r.hpet.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        assert_eq!(woke.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_reading_behind_the_last_one_fires_nothing_and_the_counter_never_runs_back() {
        let r = rig(&[]);
        w64(&r.hpet, conf(2), TN_INT_ENB | TN_32BIT | 20 << TN_ROUTE_SHIFT);
        w64(&r.hpet, conf(0), TN_INT_ENB | TN_PERIODIC | TN_VAL_SET | TN_32BIT | 2 << TN_ROUTE_SHIFT);
        w32(&r.hpet, GEN_CONF, ENABLE_CNF as u32);
        r.clock.advance(1_000);
        let now = r32(&r.hpet, MAIN_COUNTER);
        // A vCPU arms both comparators at T + 50 ns...
        w32(&r.hpet, cmp(2), now + 1_000);
        w32(&r.hpet, cmp(0), now + 1_000);
        w32(&r.hpet, cmp(0), 1_000);
        let counter = r64(&r.hpet, MAIN_COUNTER);
        // ...then a poll that read T runs: the comparators are ahead, so nothing is due.
        r.clock.rewind(50);
        assert!(r.hpet.poll().is_some());
        assert!(r.rec.take().is_empty(), "nothing fired early");
        assert_eq!(r32(&r.hpet, cmp(0)), now + 1_000, "the periodic comparator stayed put");
        assert_eq!(r64(&r.hpet, MAIN_COUNTER), counter, "the counter did not run back");
        // Time catching up past the comparators fires each once.
        r.clock.advance(50 + 10_000);
        r.hpet.poll();
        let mut fired = r.rec.take();
        fired.sort_unstable();
        assert_eq!(fired, vec![0x30 + 2, 0x30 + 20]);
        assert_eq!(r32(&r.hpet, cmp(0)), now + 2_000);
    }

    /// A line that records each level it is set to, and holds the first raise until `release`
    /// fires or a timeout passes.
    struct SlowLine {
        levels: Mutex<Vec<bool>>,
        raising: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl IrqLine for SlowLine {
        fn set(&self, level: bool) {
            if level && locked(&self.levels).is_empty() {
                let _ = self.raising.send(());
                let _ = locked(&self.release).recv_timeout(std::time::Duration::from_millis(300));
            }
            locked(&self.levels).push(level);
        }
    }

    #[test]
    fn a_status_clear_is_not_overtaken_by_an_earlier_raise() {
        let (raising_tx, raising_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let line = Arc::new(SlowLine { levels: Mutex::new(Vec::new()), raising: raising_tx, release: Mutex::new(release_rx) });
        let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
        let gsis = (0..IOAPIC_GSIS).map(|_| line.clone() as Arc<dyn IrqLine>).collect();
        let hpet = Arc::new(Hpet::new(clock.clone(), gsis));
        w64(&hpet, conf(1), TN_INT_ENB | TN_INT_LEVEL | 16 << TN_ROUTE_SHIFT);
        w32(&hpet, GEN_CONF, ENABLE_CNF as u32);
        w64(&hpet, cmp(1), 10);
        clock.advance(100);
        // The poll fires the timer and stalls while it raises the line; the guest clears the
        // status meanwhile. Without ordering the clear's lowering lands first and the late raise
        // leaves the line high; with it the clear waits for the raise.
        let poller = {
            let hpet = hpet.clone();
            std::thread::spawn(move || hpet.poll())
        };
        raising_rx.recv().expect("the poll raises the line");
        let clearer = {
            let hpet = hpet.clone();
            std::thread::spawn(move || {
                w64(&hpet, GINTR_STA, 1 << 1);
                let _ = release_tx.send(());
            })
        };
        poller.join().expect("poll");
        clearer.join().expect("clear");
        assert_eq!(*locked(&line.levels), vec![true, false], "raised, then lowered: the line ends low");
    }

    #[test]
    fn the_guest_clock_drives_the_counter() {
        let clock = Arc::new(GuestClock::new());
        let a = clock.now_ns();
        assert!(clock.now_ns() >= a, "monotonic, with no lead while unbound");
    }
}
