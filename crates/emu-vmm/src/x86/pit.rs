//! The 8254 programmable interval timer at ports `0x40`–`0x43`, and the PC's system control port
//! B at `0x61` that gates its channel 2 and reads channel 2's output.
//!
//! What a Linux x86_64 kernel does with it: calibrate the TSC against channel 2 (`0x61` gate on,
//! mode 0, count down, poll `0x61` bit 5 or the count's high byte), and, until the HPET or the
//! local APIC timer takes over, run channel 0 as the periodic tick on IRQ 0. Modes 0, 2 and 3 are
//! modeled; 1 and 5 (hardware-retriggered) count as mode 0, 4 (software strobe) too. BCD counting
//! is recorded in the status byte but counted in binary (Linux never sets it).
//!
//! The counter is computed from [`GuestNanos`] at each read, so nothing ticks between accesses:
//! channel 0's interrupt is raised by [`Pit::poll`], which says when to call it next, and
//! [`Pit::set_waker`] tells the machine when a guest write moved that time. The time is read
//! under the state lock and clamped to never go back, so two vCPUs' accesses count in order.
use std::sync::{Arc, Mutex, MutexGuard};

use super::pio::{GuestNanos, PioDevice, Waker, ns_to_ticks, ticks_to_ns};
use crate::irq::IrqLine;

/// The PIT's input clock, in hertz.
pub const PIT_HZ: u64 = 1_193_182;
/// Channel 0..2 data ports and the mode/command port.
pub const PIT_BASE: u16 = 0x40;
pub const PIT_CMD: u16 = 0x43;
/// System control port B: bit 0 channel 2's gate, bit 1 speaker data, bit 4 the refresh toggle,
/// bit 5 channel 2's output.
pub const PORT_B: u16 = 0x61;

const ACCESS_LATCH: u8 = 0;
const ACCESS_LO: u8 = 1;
const ACCESS_HI: u8 = 2;
const ACCESS_LOHI: u8 = 3;

#[derive(Clone, Copy)]
struct Channel {
    mode: u8,
    access: u8,
    bcd: bool,
    /// The count loaded, 1..=65536 (a written 0 is 65536).
    reload: u64,
    /// Whether a full count was written since the mode was set.
    armed: bool,
    /// The low byte of a lo/hi count write, while the high byte is awaited.
    pending_lo: Option<u8>,
    /// Whether the next lo/hi read returns the high byte.
    read_hi: bool,
    /// A latched count, and whether its low byte was read already.
    latch: Option<(u16, bool)>,
    status: Option<u8>,
    gate: bool,
    /// Ticks counted before `since`, and the guest time counting (re)started, while it runs.
    base: u64,
    since: Option<u64>,
    /// Periods (mode 0: terminal counts) already signaled on the interrupt line.
    fired: u64,
}

impl Channel {
    fn new(gate: bool) -> Channel {
        Channel {
            mode: 0,
            access: ACCESS_LOHI,
            bcd: false,
            reload: 0x1_0000,
            armed: false,
            pending_lo: None,
            read_hi: false,
            latch: None,
            status: None,
            gate,
            base: 0,
            since: None,
            fired: 0,
        }
    }

    /// The mode as counted: 6 and 7 are 2 and 3; 1, 4 and 5 behave as 0 here.
    fn kind(&self) -> u8 {
        match self.mode {
            2 | 6 => 2,
            3 | 7 => 3,
            _ => 0,
        }
    }

    fn elapsed(&self, now: u64) -> u64 {
        self.base + self.since.map_or(0, |s| ns_to_ticks(now.saturating_sub(s), PIT_HZ))
    }

    fn count(&self, now: u64) -> u16 {
        if !self.armed {
            return 0;
        }
        let e = self.elapsed(now);
        let r = self.reload;
        let v = match self.kind() {
            0 => (r as i64 - e as i64).rem_euclid(0x1_0000) as u64,
            2 => r - e % r,
            _ => {
                // Square wave: the counter steps by two through each half period.
                let hi = r.div_ceil(2);
                let pos = e % r;
                let step = if pos < hi { pos } else { pos - hi };
                r.saturating_sub(2 * step) & !1
            }
        };
        v as u16
    }

    fn out(&self, now: u64) -> bool {
        if !self.armed {
            // After a control word: mode 0's output goes low, the others' high.
            return self.kind() != 0;
        }
        let e = self.elapsed(now);
        let r = self.reload;
        match self.kind() {
            0 => e >= r,
            // Gate low forces modes 2 and 3 high.
            _ if !self.gate => true,
            2 => r < 2 || r - e % r != 1,
            _ => e % r < r.div_ceil(2),
        }
    }

    /// Periods completed: mode 0's one terminal count, modes 2 and 3's every reload.
    fn periods(&self, now: u64) -> u64 {
        if !self.armed {
            return 0;
        }
        let e = self.elapsed(now);
        match self.kind() {
            0 => u64::from(e >= self.reload),
            _ => e / self.reload,
        }
    }

    /// Guest time of the next period end, while counting.
    fn next_edge(&self, now: u64) -> Option<u64> {
        let since = self.since?;
        if !self.armed {
            return None;
        }
        let target = match self.kind() {
            0 if self.fired > 0 => return None,
            0 => self.reload,
            _ => (self.fired + 1) * self.reload,
        };
        let more = target.saturating_sub(self.base);
        Some(since.saturating_add(ticks_to_ns(more, PIT_HZ)).max(now))
    }

    fn status_byte(&self, now: u64) -> u8 {
        u8::from(self.out(now)) << 7 | u8::from(!self.armed) << 6 | self.access << 4 | (self.mode & 7) << 1 | u8::from(self.bcd)
    }

    fn load(&mut self, count: u16, now: u64) {
        self.reload = if count == 0 { 0x1_0000 } else { u64::from(count) };
        self.armed = true;
        self.base = 0;
        self.fired = 0;
        self.since = self.gate.then_some(now);
    }

    fn set_gate(&mut self, gate: bool, now: u64) {
        if gate == self.gate {
            return;
        }
        if gate {
            if self.kind() != 0 {
                // A rising gate reloads modes 2 and 3.
                self.base = 0;
                self.fired = 0;
            }
            self.since = Some(now);
        } else {
            self.base = self.elapsed(now);
            self.since = None;
        }
        self.gate = gate;
    }
}

struct State {
    ch: [Channel; 3],
    speaker: bool,
    /// The latest time read: a reading behind it counts as no time passed.
    last_now: u64,
}

impl State {
    /// `raw`, read under the state lock, clamped to never go back.
    fn now(&mut self, raw: u64) -> u64 {
        self.last_now = self.last_now.max(raw);
        self.last_now
    }
}

pub struct Pit {
    state: Mutex<State>,
    time: Arc<dyn GuestNanos>,
    irq0: Arc<dyn IrqLine>,
    waker: Mutex<Option<Waker>>,
}

impl Pit {
    /// A PIT counting `time`, channel 0's output on `irq0` (ISA IRQ 0). Channels 0 and 1 are
    /// gated on; channel 2 waits for port B.
    pub fn new(time: Arc<dyn GuestNanos>, irq0: Arc<dyn IrqLine>) -> Pit {
        let ch = [Channel::new(true), Channel::new(true), Channel::new(false)];
        Pit { state: Mutex::new(State { ch, speaker: false, last_now: 0 }), time, irq0, waker: Mutex::new(None) }
    }

    /// Called after a guest write that changed channel 0's next deadline (a new count or mode).
    pub fn set_waker(&self, waker: Waker) {
        *self.waker.lock().unwrap_or_else(|p| p.into_inner()) = Some(waker);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Raises IRQ 0 (an edge) when channel 0 completed a period since the last call, and returns
    /// the guest time ([`GuestNanos`]) to call again at, `None` while channel 0 isn't counting.
    pub fn poll(&self) -> Option<u64> {
        let (fire, next) = {
            let mut s = self.lock();
            let now = s.now(self.time.now_ns());
            let c = &mut s.ch[0];
            let periods = c.periods(now);
            let fire = periods > c.fired;
            c.fired = c.fired.max(periods);
            (fire, c.next_edge(now))
        };
        if fire {
            self.irq0.set(true);
            self.irq0.set(false);
        }
        next
    }

    fn command(s: &mut State, v: u8, now: u64) {
        let sel = v >> 6;
        if sel == 3 {
            // Read-back: bit 5 clear latches counts, bit 4 clear latches status, bits 1-3 pick.
            for (i, c) in s.ch.iter_mut().enumerate() {
                if v & (2 << i) == 0 {
                    continue;
                }
                if v & 0x10 == 0 && c.status.is_none() {
                    c.status = Some(c.status_byte(now));
                }
                if v & 0x20 == 0 && c.latch.is_none() {
                    c.latch = Some((c.count(now), false));
                }
            }
            return;
        }
        let c = &mut s.ch[usize::from(sel)];
        let access = (v >> 4) & 3;
        if access == ACCESS_LATCH {
            if c.latch.is_none() {
                c.latch = Some((c.count(now), false));
            }
            return;
        }
        c.access = access;
        c.mode = (v >> 1) & 7;
        c.bcd = v & 1 != 0;
        c.armed = false;
        c.pending_lo = None;
        c.read_hi = false;
        c.latch = None;
        c.since = None;
        c.base = 0;
        c.fired = 0;
    }

    fn write_count(c: &mut Channel, v: u8, now: u64) {
        match c.access {
            ACCESS_LO => c.load(u16::from(v), now),
            ACCESS_HI => c.load(u16::from(v) << 8, now),
            _ => match c.pending_lo.take() {
                None => {
                    c.pending_lo = Some(v);
                    // Mode 0 stops counting at the first byte of a new count.
                    if c.kind() == 0 && c.armed {
                        c.base = c.elapsed(now);
                        c.since = None;
                    }
                }
                Some(lo) => c.load(u16::from_le_bytes([lo, v]), now),
            },
        }
    }

    fn read_count(c: &mut Channel, now: u64) -> u8 {
        if let Some(st) = c.status.take() {
            return st;
        }
        let (value, latched) = match c.latch {
            Some((v, _)) => (v, true),
            None => (c.count(now), false),
        };
        let [lo, hi] = value.to_le_bytes();
        match c.access {
            ACCESS_LO | ACCESS_HI => {
                c.latch = None;
                if c.access == ACCESS_LO { lo } else { hi }
            }
            _ => {
                let lo_done = c.latch.map_or(c.read_hi, |(_, done)| done);
                if latched {
                    c.latch = if lo_done { None } else { Some((value, true)) };
                } else {
                    c.read_hi = !lo_done;
                }
                if lo_done { hi } else { lo }
            }
        }
    }
}

impl PioDevice for Pit {
    fn read(&self, port: u16, data: &mut [u8]) {
        let mut s = self.lock();
        let now = s.now(self.time.now_ns());
        let v = match port {
            0x40..=0x42 => Self::read_count(&mut s.ch[usize::from(port - PIT_BASE)], now),
            PORT_B => {
                let c2 = &s.ch[2];
                // The DRAM refresh request toggles every 15.085 us; BIOS-era delay loops watch it.
                let refresh = (now / 15_085) & 1 == 1;
                u8::from(c2.gate) | u8::from(s.speaker) << 1 | u8::from(refresh) << 4 | u8::from(c2.out(now)) << 5
            }
            // The command port is write-only.
            _ => 0xff,
        };
        data.fill(0);
        if let Some(b) = data.first_mut() {
            *b = v;
        }
    }

    fn write(&self, port: u16, data: &[u8]) {
        let Some(&v) = data.first() else { return };
        let moved = {
            let mut s = self.lock();
            let now = s.now(self.time.now_ns());
            let before = s.ch[0].next_edge(now);
            match port {
                0x40..=0x42 => Self::write_count(&mut s.ch[usize::from(port - PIT_BASE)], v, now),
                PIT_CMD => Self::command(&mut s, v, now),
                PORT_B => {
                    s.speaker = v & 2 != 0;
                    s.ch[2].set_gate(v & 1 != 0, now);
                }
                _ => {}
            }
            s.ch[0].next_edge(now) != before
        };
        if moved {
            let waker = self.waker.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if let Some(wake) = waker {
                wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irq::CountLine;
    use crate::x86::pio::{ManualNanos, PioBus};

    struct Board {
        bus: PioBus,
        time: Arc<ManualNanos>,
        irq: Arc<CountLine>,
        pit: Arc<Pit>,
    }

    fn board() -> Board {
        let time = Arc::new(ManualNanos::default());
        let irq = Arc::new(CountLine::default());
        let pit = Arc::new(Pit::new(time.clone(), irq.clone()));
        let mut bus = PioBus::new();
        bus.insert(PIT_BASE, 4, pit.clone());
        bus.insert(PORT_B, 1, pit.clone());
        Board { bus, time, irq, pit }
    }

    fn inb(b: &Board, port: u16) -> u8 {
        let mut d = [0u8];
        b.bus.read(port, &mut d);
        d[0]
    }

    fn outb(b: &Board, port: u16, v: u8) {
        b.bus.write(port, &[v]);
    }

    /// `pit_calibrate_tsc` (arch/x86/kernel/tsc.c): gate channel 2 on with the speaker off,
    /// mode 0, a 50 ms count, then spin until port B's bit 5 (channel 2's output) rises.
    #[test]
    fn channel_2_calibration_through_port_b() {
        let b = board();
        let latch = (PIT_HZ / 20) as u16; // CAL_MS = 50
        outb(&b, PORT_B, (inb(&b, PORT_B) & !0x02) | 0x01);
        outb(&b, PIT_CMD, 0xb0);
        outb(&b, 0x42, latch as u8);
        outb(&b, 0x42, (latch >> 8) as u8);
        assert_eq!(inb(&b, PORT_B) & 0x21, 0x01, "gate on, output low while counting");
        b.time.advance(49_000_000);
        assert_eq!(inb(&b, PORT_B) & 0x20, 0);
        b.time.advance(1_000_000);
        assert_eq!(inb(&b, PORT_B) & 0x20, 0x20, "terminal count after 50 ms");
    }

    /// `quick_pit_calibrate`: count 0xffff in mode 0 and read the count back, low byte then high,
    /// watching the high byte step down once every 256 ticks.
    #[test]
    fn quick_calibration_reads_the_live_count_lo_then_hi() {
        let b = board();
        outb(&b, PORT_B, (inb(&b, PORT_B) & !0x02) | 0x01);
        outb(&b, PIT_CMD, 0xb0);
        outb(&b, 0x42, 0xff);
        outb(&b, 0x42, 0xff);
        let read = |b: &Board| u16::from_le_bytes([inb(b, 0x42), inb(b, 0x42)]);
        assert_eq!(read(&b), 0xffff);
        b.time.advance(ticks_to_ns(256, PIT_HZ));
        assert_eq!(read(&b), 0xffff - 256);
        b.time.advance(ticks_to_ns(0x1_0000, PIT_HZ));
        assert_eq!(read(&b), 0xffff - 256, "mode 0 wraps past zero and keeps counting");
    }

    #[test]
    fn gate_off_pauses_mode_0_and_a_latch_freezes_the_read() {
        let b = board();
        outb(&b, PORT_B, 1);
        outb(&b, PIT_CMD, 0xb0);
        outb(&b, 0x42, 0x00);
        outb(&b, 0x42, 0x10); // 0x1000
        b.time.advance(ticks_to_ns(0x100, PIT_HZ));
        outb(&b, PORT_B, 0);
        b.time.advance(1_000_000);
        outb(&b, PIT_CMD, 0x80); // latch channel 2
        b.time.advance(ticks_to_ns(0x10, PIT_HZ));
        assert_eq!(u16::from_le_bytes([inb(&b, 0x42), inb(&b, 0x42)]), 0x0f00);
        outb(&b, PORT_B, 1);
        b.time.advance(ticks_to_ns(0x100, PIT_HZ));
        assert_eq!(u16::from_le_bytes([inb(&b, 0x42), inb(&b, 0x42)]), 0x0e00);
    }

    /// Read-back status: output, null count, access, mode.
    #[test]
    fn read_back_latches_the_status() {
        let b = board();
        outb(&b, PIT_CMD, 0x34); // channel 0, lo/hi, mode 2
        outb(&b, PIT_CMD, 0xe2); // read back status of channel 0
        assert_eq!(inb(&b, 0x40), 0x80 | 0x40 | 0x30 | 0x04);
        outb(&b, 0x40, 0x10);
        outb(&b, 0x40, 0x00);
        outb(&b, PIT_CMD, 0xe2);
        assert_eq!(inb(&b, 0x40), 0x80 | 0x30 | 0x04, "count loaded: null count clear");
    }

    /// The kernel's periodic tick (`init_pit_timer`): channel 0, mode 2, LATCH = PIT_HZ / HZ.
    #[test]
    fn channel_0_in_mode_2_raises_irq_0_each_period() {
        let b = board();
        let latch = PIT_HZ.div_ceil(1000) as u16;
        outb(&b, PIT_CMD, 0x34);
        outb(&b, 0x40, latch as u8);
        outb(&b, 0x40, (latch >> 8) as u8);
        let first = b.pit.poll().expect("counting");
        assert_eq!(b.irq.transitions(), 0);
        assert!((999_000..=1_001_000).contains(&first), "{first}");
        b.time.advance(first);
        let second = b.pit.poll().expect("counting");
        assert_eq!(b.irq.transitions(), 2, "one edge");
        assert!(second > first);
        // Late polls coalesce into one edge.
        b.time.advance(10 * first);
        b.pit.poll();
        assert_eq!(b.irq.transitions(), 4);
        // A one-shot (mode 0) fires once and then needs no more polls.
        outb(&b, PIT_CMD, 0x30);
        outb(&b, 0x40, 0x10);
        outb(&b, 0x40, 0x00);
        assert!(b.pit.poll().is_some());
        b.time.advance(ticks_to_ns(0x10, PIT_HZ));
        assert_eq!(b.pit.poll(), None);
        assert_eq!(b.irq.transitions(), 6);
    }

    #[test]
    fn mode_3_is_a_square_wave_on_channel_2() {
        let b = board();
        outb(&b, PORT_B, 1);
        outb(&b, PIT_CMD, 0xb6); // channel 2, lo/hi, mode 3
        outb(&b, 0x42, 100);
        outb(&b, 0x42, 0);
        assert_eq!(inb(&b, PORT_B) & 0x20, 0x20);
        b.time.advance(ticks_to_ns(60, PIT_HZ));
        assert_eq!(inb(&b, PORT_B) & 0x20, 0);
        b.time.advance(ticks_to_ns(40, PIT_HZ));
        assert_eq!(inb(&b, PORT_B) & 0x20, 0x20);
    }

    /// A new channel 0 count or mode wakes the machine to poll again; channel 2 and port B,
    /// which raise no interrupt, don't.
    #[test]
    fn a_write_that_moves_channel_0s_deadline_wakes_the_machine() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let b = board();
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        b.pit.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        let woke = || woke.load(Ordering::SeqCst);
        outb(&b, PORT_B, 1);
        outb(&b, PIT_CMD, 0xb0);
        outb(&b, 0x42, 0x10);
        outb(&b, 0x42, 0x00);
        assert_eq!(woke(), 0, "channel 2 raises nothing");
        outb(&b, PIT_CMD, 0x34);
        outb(&b, 0x40, 0x10);
        assert_eq!(woke(), 0, "half a count changes nothing yet");
        outb(&b, 0x40, 0x00);
        assert_eq!(woke(), 1, "a full count arms channel 0");
        outb(&b, PIT_CMD, 0x00); // latch channel 0: the deadline stays
        assert_eq!(u16::from_le_bytes([inb(&b, 0x40), inb(&b, 0x40)]), 0x10);
        assert_eq!(woke(), 1);
        outb(&b, PIT_CMD, 0x34); // a new mode disarms it
        assert_eq!(woke(), 2);
    }

    /// A reading behind the last one counts as no time passed: the count never runs back.
    #[test]
    fn the_count_never_runs_back_when_the_clock_does() {
        let b = board();
        outb(&b, PIT_CMD, 0x34);
        outb(&b, 0x40, 0x00);
        outb(&b, 0x40, 0x10);
        b.time.advance(ticks_to_ns(0x100, PIT_HZ));
        let read = |b: &Board| u16::from_le_bytes([inb(b, 0x40), inb(b, 0x40)]);
        assert_eq!(read(&b), 0x0f00);
        b.time.0.fetch_sub(ticks_to_ns(0x80, PIT_HZ), std::sync::atomic::Ordering::SeqCst);
        assert_eq!(read(&b), 0x0f00);
    }
}
