//! The MC146818 CMOS real-time clock at ports `0x70` (index, bit 7 masks NMI) and `0x71`
//! (data), on ISA IRQ 8.
//!
//! The time is the host's wall clock when the board was built, carried forward by the guest's
//! time ([`GuestNanos`]), so it stops with a frozen guest clock and agrees with the PIT and the
//! PM timer, as the arm64 board's PL031 follows the guest clock's lead. A guest that sets the
//! clock moves its offset, never the host's: as on QEMU, register B's SET bit stops the clock
//! and makes the time registers plain bytes, and clearing it sets the clock from them once, so a
//! date written field by field never passes through an impossible one (January 31 to February
//! 15 by way of February 31).
//!
//! What a Linux x86_64 kernel does with it (`mc146818_get_time`): wait while register A's
//! update-in-progress bit is set, read seconds through year (and the century byte), read
//! register B for BCD or binary and 12- or 24-hour, and decode. `rtc-cmos` later enables the
//! update, alarm and periodic interrupts; their flags in register C are computed when read or
//! when [`Rtc::poll`] runs, which says when to call it next ([`Rtc::set_waker`] says when a
//! guest write moved that time). The other CMOS bytes are plain RAM.
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use super::pio::{GuestNanos, PioDevice, Waker};
use crate::irq::IrqLine;

pub const RTC_INDEX: u16 = 0x70;
pub const RTC_DATA: u16 = 0x71;
/// The ISA IRQ the RTC raises.
pub const RTC_IRQ: u8 = 8;

const SEC: u8 = 0x00;
const SEC_ALARM: u8 = 0x01;
const MIN: u8 = 0x02;
const MIN_ALARM: u8 = 0x03;
const HOUR: u8 = 0x04;
const HOUR_ALARM: u8 = 0x05;
const WDAY: u8 = 0x06;
const MDAY: u8 = 0x07;
const MONTH: u8 = 0x08;
const YEAR: u8 = 0x09;
const REG_A: u8 = 0x0a;
const REG_B: u8 = 0x0b;
const REG_C: u8 = 0x0c;
const REG_D: u8 = 0x0d;
/// The century byte (`FADT.CENTURY` names it where a firmware sets it; QEMU's too).
const CENTURY: u8 = 0x32;

/// The alarm's day of the month and its month, which the FADT names for a guest that may sleep: with them an alarm can be up to a year
/// ahead. 0, as they start, is any.
pub const MDAY_ALARM: u8 = 0x7d;
pub const MONTH_ALARM: u8 = 0x7e;

const A_UIP: u8 = 0x80;
const B_SET: u8 = 0x80;
const B_PIE: u8 = 0x40;
const B_AIE: u8 = 0x20;
const B_UIE: u8 = 0x10;
const B_DM_BINARY: u8 = 0x04;
const B_24H: u8 = 0x02;
const C_IRQF: u8 = 0x80;
const C_PF: u8 = 0x40;
const C_AF: u8 = 0x20;
const C_UF: u8 = 0x10;
const D_VRT: u8 = 0x80;

const NS: i128 = 1_000_000_000;
/// Seconds in a day.
const DAY: i64 = 86_400;
/// How far ahead an alarm is looked for, in days.
const YEAR_DAYS: i64 = 366;
/// How long before each second's update register A reports it in progress (the MC146818's
/// 244 us window), in nanoseconds.
const UIP_NS: i128 = 244_000;

/// A civil date and time, UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Civil {
    year: i64,
    month: u8,
    mday: u8,
    hour: u8,
    min: u8,
    sec: u8,
    /// 1 = Sunday, as the RTC counts.
    wday: u8,
}

/// Days since 1970-01-01 → (year, month, day): Howard Hinnant's `civil_from_days`.
fn civil_from_days(z: i64) -> (i64, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The days in `month` (1–12) of `year`, Gregorian.
fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// (year, month, day) → days since 1970-01-01: `days_from_civil`.
fn days_from_civil(y: i64, m: u8, d: u8) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * if m > 2 { m - 3 } else { m + 9 } + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

impl Civil {
    fn from_unix(secs: i64) -> Civil {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (year, month, mday) = civil_from_days(days);
        Civil {
            year,
            month,
            mday,
            hour: (rem / 3600) as u8,
            min: (rem / 60 % 60) as u8,
            sec: (rem % 60) as u8,
            wday: ((days + 4).rem_euclid(7) + 1) as u8,
        }
    }

    fn to_unix(self) -> i64 {
        days_from_civil(self.year, self.month.clamp(1, 12), self.mday.clamp(1, 31)) * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.min) * 60
            + i64::from(self.sec)
    }
}

fn to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

fn from_bcd(v: u8) -> u8 {
    (v >> 4) * 10 + (v & 0xf)
}

struct State {
    index: u8,
    ram: [u8; 128],
    /// Unix time in nanoseconds at guest time zero.
    base_ns: i128,
    /// Guest wall time the interrupt flags were last brought up to date at.
    seen_ns: i128,
    /// The level last driven on IRQ 8.
    level: bool,
    /// The latest guest time read: a reading behind it counts as no time passed.
    last_now: u64,
}

impl State {
    /// `raw`, read under the state lock, clamped to never go back.
    fn now(&mut self, raw: u64) -> u64 {
        self.last_now = self.last_now.max(raw);
        self.last_now
    }

    /// Unix time in nanoseconds at guest time `now`.
    fn wall(&self, now: u64) -> i128 {
        self.base_ns + i128::from(now)
    }

    /// Whether register B's SET bit stops the clock.
    fn set(&self) -> bool {
        self.ram[usize::from(REG_B)] & B_SET != 0
    }

    /// Sets the clock to show `unix_ns` at guest time `now`. Flags for the jump aren't raised:
    /// interrupts count from the new time.
    fn move_to(&mut self, unix_ns: i128, now: u64) {
        self.base_ns = unix_ns - i128::from(now);
        self.seen_ns = unix_ns;
    }

    /// Time register `reg` of `c`, encoded as register B says.
    fn encode_field(&self, reg: u8, c: &Civil) -> u8 {
        match reg {
            SEC => self.encode(c.sec),
            MIN => self.encode(c.min),
            HOUR => self.encode_hour(c.hour),
            WDAY => self.encode(c.wday),
            MDAY => self.encode(c.mday),
            MONTH => self.encode(c.month),
            YEAR => self.encode(c.year.rem_euclid(100) as u8),
            CENTURY => self.encode(c.year.div_euclid(100).clamp(0, 99) as u8),
            _ => 0,
        }
    }

    /// Stores `c` in the time registers' bytes, as the clock reads while stopped.
    fn store_time(&mut self, c: &Civil) {
        for reg in [SEC, MIN, HOUR, WDAY, MDAY, MONTH, YEAR, CENTURY] {
            self.ram[usize::from(reg)] = self.encode_field(reg, c);
        }
    }

    /// The time the stored bytes say, each field held in range and the day within its month.
    fn stored_time(&self) -> Civil {
        let r = |reg: u8| self.ram[usize::from(reg)];
        let year = i64::from(self.decode(r(CENTURY)).min(99)) * 100 + i64::from(self.decode(r(YEAR)).min(99));
        let month = self.decode(r(MONTH)).clamp(1, 12);
        Civil {
            year,
            month,
            mday: self.decode(r(MDAY)).clamp(1, days_in_month(year, month)),
            hour: self.decode_hour(r(HOUR)).min(23),
            min: self.decode(r(MIN)).min(59),
            sec: self.decode(r(SEC)).min(59),
            wday: self.decode(r(WDAY)),
        }
    }

    /// The guest time [`Rtc::poll`] asks to be called at next, from guest time `now`.
    fn next_deadline(&self, now: u64) -> Option<u64> {
        let wall = self.wall(now);
        let b = self.ram[usize::from(REG_B)];
        let mut next: Option<i128> = None;
        if b & (B_UIE | B_AIE) != 0 {
            next = Some((wall.div_euclid(NS) + 1) * NS);
        }
        if b & B_PIE != 0
            && let Some(p) = self.period_ns()
        {
            let t = (wall.div_euclid(p) + 1) * p;
            next = Some(next.map_or(t, |n| n.min(t)));
        }
        next.and_then(|n| u64::try_from(n - self.base_ns).ok())
    }

    fn binary(&self) -> bool {
        self.ram[usize::from(REG_B)] & B_DM_BINARY != 0
    }

    fn encode(&self, v: u8) -> u8 {
        if self.binary() { v } else { to_bcd(v) }
    }

    fn decode(&self, v: u8) -> u8 {
        if self.binary() { v } else { from_bcd(v) }
    }

    fn encode_hour(&self, h: u8) -> u8 {
        if self.ram[usize::from(REG_B)] & B_24H != 0 {
            return self.encode(h);
        }
        let h12 = if h.is_multiple_of(12) { 12 } else { h % 12 };
        self.encode(h12) | if h >= 12 { 0x80 } else { 0 }
    }

    fn decode_hour(&self, v: u8) -> u8 {
        if self.ram[usize::from(REG_B)] & B_24H != 0 {
            return self.decode(v);
        }
        let h12 = self.decode(v & 0x7f) % 12;
        if v & 0x80 != 0 { h12 + 12 } else { h12 }
    }

    /// The periodic interrupt's period, from register A's rate select, or none (rate 0).
    fn period_ns(&self) -> Option<i128> {
        let rate = self.ram[usize::from(REG_A)] & 0x0f;
        // Rates 1 and 2 are 256 and 128 Hz; from 3, 32768 Hz >> (rate - 1).
        let hz: i128 = match rate {
            0 => return None,
            1 => 256,
            2 => 128,
            r => 32_768 >> (r - 1),
        };
        Some(NS / hz)
    }

    /// The first second after `from` (Unix time) that the alarm registers match, within a year.
    fn next_alarm(&self, from: i64) -> Option<i64> {
        let field = |reg: u8, now: u8| {
            let a = self.ram[usize::from(reg)];
            // 0b11xxxxxx is "don't care".
            a & 0xc0 == 0xc0 || a == now
        };
        let date = |reg: u8, now: u8| self.ram[usize::from(reg)] == 0 || field(reg, now);
        let after = from + 1;
        let today = after.div_euclid(DAY);
        // The first matching time of a day from its second `start` on.
        let first = |start: i64| {
            let hours = (0..24u8).filter(|&h| field(HOUR_ALARM, self.encode_hour(h)));
            let mins = || (0..60u8).filter(|&m| field(MIN_ALARM, self.encode(m)));
            let secs = || (0..60u8).filter(|&s| field(SEC_ALARM, self.encode(s)));
            hours
                .flat_map(|h| mins().map(move |m| i64::from(h) * 3600 + i64::from(m) * 60))
                .filter(|minute| minute + 59 >= start)
                .find_map(|minute| secs().map(|s| minute + i64::from(s)).find(|&t| t >= start))
        };
        let (rest, whole) = (first(after.rem_euclid(DAY)), first(0)?);
        (today..=today + YEAR_DAYS)
            .filter(|&day| {
                let (_, month, mday) = civil_from_days(day);
                date(MDAY_ALARM, self.encode(mday)) && date(MONTH_ALARM, self.encode(month))
            })
            .find_map(|day| Some(day * DAY + if day == today { rest? } else { whole }))
    }

    /// Sets register C's flags for what happened between `seen_ns` and `wall`: a second's update
    /// ended (UF, and AF when the alarm matches the new second) or a periodic interval passed.
    fn catch_up(&mut self, wall: i128) {
        if wall <= self.seen_ns {
            return;
        }
        let mut c = 0;
        let b = self.ram[usize::from(REG_B)];
        if b & B_SET == 0 && wall.div_euclid(NS) > self.seen_ns.div_euclid(NS) {
            c |= C_UF;
            let secs = |ns: i128| i64::try_from(ns.div_euclid(NS)).unwrap_or(0);
            let (from, to) = (secs(self.seen_ns), secs(wall));
            let flagged = self.ram[usize::from(REG_C)] & C_AF != 0;
            if !flagged && self.next_alarm(from).is_some_and(|at| at <= to) {
                c |= C_AF;
            }
        }
        if let Some(p) = self.period_ns()
            && wall.div_euclid(p) > self.seen_ns.div_euclid(p)
        {
            c |= C_PF;
        }
        self.seen_ns = wall;
        let reg_c = &mut self.ram[usize::from(REG_C)];
        *reg_c |= c;
        if *reg_c & b & (C_PF | C_AF | C_UF) != 0 {
            *reg_c |= C_IRQF;
        }
    }
}

pub struct Rtc {
    state: Mutex<State>,
    time: Arc<dyn GuestNanos>,
    irq: Arc<dyn IrqLine>,
    waker: Mutex<Option<Waker>>,
}

impl Rtc {
    /// An RTC showing the host's wall time now, carried forward by `time`, raising `irq`.
    pub fn new(time: Arc<dyn GuestNanos>, irq: Arc<dyn IrqLine>) -> Rtc {
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
        Rtc::at(time, irq, unix)
    }

    /// An RTC showing `unix_ns` (nanoseconds since the Unix epoch) now.
    pub fn at(time: Arc<dyn GuestNanos>, irq: Arc<dyn IrqLine>, unix_ns: i128) -> Rtc {
        let mut ram = [0u8; 128];
        // Register A: the 32.768 kHz divider running, no periodic rate; B: 24-hour BCD, as a
        // BIOS leaves it; D: the battery is good.
        ram[usize::from(REG_A)] = 0x26;
        ram[usize::from(REG_B)] = B_24H;
        ram[usize::from(REG_D)] = D_VRT;
        let base_ns = unix_ns - i128::from(time.now_ns());
        let state = State { index: 0, ram, base_ns, seen_ns: unix_ns, level: false, last_now: 0 };
        Rtc { state: Mutex::new(state), time, irq, waker: Mutex::new(None) }
    }

    /// Called after a guest write that changed [`Rtc::poll`]'s answer: the update, alarm or
    /// periodic interrupt enabled or disabled, a new periodic rate, or the time set.
    pub fn set_waker(&self, waker: Waker) {
        *self.waker.lock().unwrap_or_else(|p| p.into_inner()) = Some(waker);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Brings register C up to date, raising IRQ 8 for an enabled event, and returns the guest
    /// time ([`GuestNanos`]) to call again at: the next second while the update or alarm
    /// interrupt is enabled, the next periodic interval while that one is; `None` otherwise.
    pub fn poll(&self) -> Option<u64> {
        let mut s = self.lock();
        let now = s.now(self.time.now_ns());
        let wall = s.wall(now);
        s.catch_up(wall);
        self.update(&mut s);
        s.next_deadline(now)
    }

    /// How far the alarm is, in nanoseconds of guest time: 0 once it went off, until the guest has seen it. `None`: it is off.
    pub fn next_alarm_ns(&self) -> Option<u64> {
        let mut s = self.lock();
        let now = s.now(self.time.now_ns());
        let wall = s.wall(now);
        s.catch_up(wall);
        self.update(&mut s);
        if s.ram[usize::from(REG_B)] & (B_AIE | B_SET) != B_AIE {
            return None;
        }
        if s.ram[usize::from(REG_C)] & C_AF != 0 {
            return Some(0);
        }
        let at = s.next_alarm(i64::try_from(wall.div_euclid(NS)).ok()?)?;
        u64::try_from(i128::from(at) * NS - wall).ok()
    }

    fn update(&self, s: &mut State) {
        let level = s.ram[usize::from(REG_C)] & C_IRQF != 0;
        if level != s.level {
            s.level = level;
            self.irq.set(level);
        }
    }

    fn read_reg(&self, s: &mut State, reg: u8, now: u64) -> u8 {
        let wall = s.wall(now);
        match reg {
            // While SET is on the clock is stopped: the time reads as the bytes stored.
            SEC | MIN | HOUR | WDAY | MDAY | MONTH | YEAR | CENTURY if s.set() => s.ram[usize::from(reg)],
            SEC | MIN | HOUR | WDAY | MDAY | MONTH | YEAR | CENTURY => {
                let c = Civil::from_unix(i64::try_from(wall.div_euclid(NS)).unwrap_or(0));
                s.encode_field(reg, &c)
            }
            REG_A => {
                let in_update = !s.set() && wall.rem_euclid(NS) >= NS - UIP_NS;
                s.ram[usize::from(REG_A)] & !A_UIP | if in_update { A_UIP } else { 0 }
            }
            REG_C => {
                s.catch_up(wall);
                let v = s.ram[usize::from(REG_C)];
                s.ram[usize::from(REG_C)] = 0;
                self.update(s);
                v
            }
            _ => s.ram[usize::from(reg & 0x7f)],
        }
    }

    /// A write to a register, as QEMU's `cmos_ioport_write` does it: while register B's SET is
    /// on, the time registers are plain bytes and the clock is stopped; clearing SET sets the
    /// clock from them, once. A time field written with SET off applies at once, the day of the
    /// month held within the month so no field rolls another over.
    fn write_reg(&self, s: &mut State, reg: u8, v: u8, now: u64) {
        let wall = s.wall(now);
        // What passed before this write counts by the rate, alarm and mode it passed under, whether
        // or not a poll saw it, and interrupts this write enables count from now.
        s.catch_up(wall);
        self.update(s);
        match reg {
            // The day of the week follows the date when the clock runs.
            WDAY if !s.set() => {}
            SEC | MIN | HOUR | WDAY | MDAY | MONTH | YEAR | CENTURY if s.set() => s.ram[usize::from(reg)] = v,
            SEC | MIN | HOUR | MDAY | MONTH | YEAR | CENTURY => {
                let secs = wall.div_euclid(NS);
                let c = Civil::from_unix(i64::try_from(secs).unwrap_or(0));
                s.store_time(&c);
                s.ram[usize::from(reg)] = v;
                let to = s.stored_time().to_unix();
                s.move_to(i128::from(to) * NS + wall.rem_euclid(NS), now);
            }
            REG_A => s.ram[usize::from(REG_A)] = v & !A_UIP,
            REG_B => {
                // SET stops the update cycle, so the update interrupt cannot stay enabled (the
                // MC146818 datasheet; QEMU clears UIE the same way).
                let v = if v & B_SET != 0 { v & !B_UIE } else { v };
                let was_set = s.set();
                if v & B_SET != 0 && !was_set {
                    // Stop the clock where it is: its fields become the stored bytes.
                    let c = Civil::from_unix(i64::try_from(wall.div_euclid(NS)).unwrap_or(0));
                    s.store_time(&c);
                } else if v & B_SET == 0 && was_set {
                    // Start it from the stored bytes (in the mode they were written in), keeping
                    // the running second's fraction, as QEMU does.
                    let to = s.stored_time().to_unix();
                    s.move_to(i128::from(to) * NS + wall.rem_euclid(NS), now);
                }
                s.ram[usize::from(REG_B)] = v;
                let c_reg = s.ram[usize::from(REG_C)];
                if c_reg & v & (C_PF | C_AF | C_UF) == 0 {
                    s.ram[usize::from(REG_C)] &= !C_IRQF;
                } else {
                    s.ram[usize::from(REG_C)] |= C_IRQF;
                }
                self.update(s);
            }
            REG_C | REG_D => {}
            _ => s.ram[usize::from(reg & 0x7f)] = v,
        }
    }
}

impl PioDevice for Rtc {
    fn read(&self, port: u16, data: &mut [u8]) {
        let mut s = self.lock();
        let now = s.now(self.time.now_ns());
        let v = match port {
            RTC_DATA => {
                let reg = s.index;
                self.read_reg(&mut s, reg, now)
            }
            // The index port is write-only.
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
            let before = s.next_deadline(now);
            match port {
                // Bit 7 is the NMI mask: there is no NMI source on this board to mask.
                RTC_INDEX => s.index = v & 0x7f,
                RTC_DATA => {
                    let reg = s.index;
                    self.write_reg(&mut s, reg, v, now);
                }
                _ => {}
            }
            s.next_deadline(now) != before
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

    /// 2026-12-06 23:59:58.5 UTC, a Sunday.
    const T0: i128 = 1_796_601_598_500_000_000;

    struct Board {
        bus: PioBus,
        time: Arc<ManualNanos>,
        irq: Arc<CountLine>,
        rtc: Arc<Rtc>,
    }

    fn board() -> Board {
        let time = Arc::new(ManualNanos::default());
        let irq = Arc::new(CountLine::default());
        let rtc = Arc::new(Rtc::at(time.clone(), irq.clone(), T0));
        let mut bus = PioBus::new();
        bus.insert(RTC_INDEX, 2, rtc.clone());
        Board { bus, time, irq, rtc }
    }

    fn cmos_read(b: &Board, reg: u8) -> u8 {
        b.bus.write(RTC_INDEX, &[0x80 | reg]);
        let mut d = [0u8];
        b.bus.read(RTC_DATA, &mut d);
        d[0]
    }

    fn cmos_write(b: &Board, reg: u8, v: u8) {
        b.bus.write(RTC_INDEX, &[0x80 | reg]);
        b.bus.write(RTC_DATA, &[v]);
    }

    /// `mc146818_get_time` (drivers/rtc/rtc-mc146818-lib.c): spin while UIP is set, then read
    /// every field and decode by register B.
    fn linux_read(b: &Board) -> (u16, u8, u8, u8, u8, u8) {
        let mut spins = 0;
        while cmos_read(b, REG_A) & A_UIP != 0 {
            b.time.advance(10_000);
            spins += 1;
            assert!(spins < 100, "UIP never clears");
        }
        let raw = [SEC, MIN, HOUR, MDAY, MONTH, YEAR, CENTURY].map(|r| cmos_read(b, r));
        let ctrl = cmos_read(b, REG_B);
        let d = |v: u8| if ctrl & B_DM_BINARY != 0 { v } else { from_bcd(v) };
        let year = u16::from(d(raw[6])) * 100 + u16::from(d(raw[5]));
        (year, d(raw[4]), d(raw[3]), d(raw[2]), d(raw[1]), d(raw[0]))
    }

    #[test]
    fn calendar_conversions_round_trip() {
        for days in [-1, 0, 59, 365, 10_957, 20_793, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days, "{y}-{m}-{d}");
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        let c = Civil::from_unix((T0 / NS) as i64);
        assert_eq!((c.year, c.month, c.mday, c.hour, c.min, c.sec, c.wday), (2026, 12, 6, 23, 59, 58, 1));
    }

    #[test]
    fn reads_the_time_in_bcd_and_binary() {
        let b = board();
        assert_eq!(cmos_read(&b, REG_D), D_VRT);
        assert_eq!(cmos_read(&b, SEC), 0x58);
        assert_eq!(cmos_read(&b, HOUR), 0x23);
        assert_eq!(cmos_read(&b, WDAY), 1);
        assert_eq!(linux_read(&b), (2026, 12, 6, 23, 59, 58));
        cmos_write(&b, REG_B, B_24H | B_DM_BINARY);
        assert_eq!(cmos_read(&b, SEC), 58);
        assert_eq!(linux_read(&b), (2026, 12, 6, 23, 59, 58));
        cmos_write(&b, REG_B, 0); // 12-hour BCD: 11 PM
        assert_eq!(cmos_read(&b, HOUR), 0x80 | 0x11);
    }

    #[test]
    fn update_in_progress_covers_the_end_of_each_second_and_the_read_waits_it_out() {
        let b = board();
        assert_eq!(cmos_read(&b, REG_A) & A_UIP, 0);
        b.time.advance(1_499_800_000); // 200 us before midnight
        assert_eq!(cmos_read(&b, REG_A), A_UIP | 0x26);
        // The guest's read spins past the update and sees the new second: midnight, next day.
        assert_eq!(linux_read(&b), (2026, 12, 7, 0, 0, 0));
        assert_eq!(cmos_read(&b, WDAY), 2);
    }

    #[test]
    fn time_follows_the_guest_clock_and_setting_it_moves_only_the_offset() {
        let b = board();
        b.time.advance(3 * 1_000_000_000);
        assert_eq!(linux_read(&b), (2026, 12, 7, 0, 0, 1));
        // `mc146818_set_time`: SET, write the fields, clear SET.
        cmos_write(&b, REG_B, B_24H | B_SET);
        for (reg, v) in [(YEAR, 0x30), (MONTH, 0x01), (MDAY, 0x02), (HOUR, 0x03), (MIN, 0x04), (SEC, 0x05)] {
            cmos_write(&b, reg, v);
        }
        cmos_write(&b, REG_B, B_24H);
        assert_eq!(linux_read(&b), (2030, 1, 2, 3, 4, 5));
        b.time.advance(60 * 1_000_000_000);
        assert_eq!(linux_read(&b), (2030, 1, 2, 3, 5, 5));
        // CMOS RAM beyond the clock is plain storage.
        cmos_write(&b, 0x40, 0xa5);
        assert_eq!(cmos_read(&b, 0x40), 0xa5);
    }

    /// `cmos_set_alarm` writes the date too where the FADT names its bytes.
    #[test]
    fn an_alarm_says_how_far_it_is_up_to_a_year() {
        let b = board(); // 2026-12-06 23:59:58.5
        let s = 1_000_000_000;
        let day = 86_400 * s;
        let set = |fields: &[(u8, u8)]| fields.iter().for_each(|&(reg, v)| cmos_write(&b, reg, v));
        set(&[(HOUR_ALARM, 0x23), (MIN_ALARM, 0x59), (SEC_ALARM, 0x59)]);
        assert_eq!(b.rtc.next_alarm_ns(), None, "its interrupt is off");
        cmos_write(&b, REG_B, B_24H | B_AIE);
        assert_eq!(b.rtc.next_alarm_ns(), Some(s / 2));
        cmos_write(&b, SEC_ALARM, 0x58);
        assert_eq!(b.rtc.next_alarm_ns(), Some(day - s / 2), "this second is past");
        set(&[(MDAY_ALARM, 0x09), (MONTH_ALARM, 0x12)]);
        assert_eq!(b.rtc.next_alarm_ns(), Some(3 * day - s / 2));
        cmos_write(&b, MONTH_ALARM, 0x01);
        assert_eq!(b.rtc.next_alarm_ns(), Some(34 * day - s / 2));
        cmos_write(&b, MONTH_ALARM, 0x13);
        assert_eq!(b.rtc.next_alarm_ns(), None, "no such month");
        // The day alone, two days on: the days before pass without it.
        set(&[(MDAY_ALARM, 0x08), (MONTH_ALARM, 0xff)]);
        b.time.advance(2 * day - s);
        assert_eq!(b.rtc.next_alarm_ns(), Some(s / 2));
        assert_eq!(cmos_read(&b, REG_C) & C_AF, 0);
        b.time.advance(s);
        assert_eq!(b.rtc.next_alarm_ns(), Some(0), "due until the guest has seen it");
        assert!(b.irq.level());
        assert_eq!(cmos_read(&b, REG_C) & C_AF, C_AF);
        assert_eq!(b.rtc.next_alarm_ns(), Some(31 * day - s / 2), "the 8th of January");
    }

    /// What passed before a write is flagged by the rate and alarm it passed under, though no poll
    /// ran in between: nothing is armed, so none was due. Found by the Tear model `x86-timers`.
    #[test]
    fn a_new_rate_or_alarm_does_not_change_what_already_passed() {
        let b = board();
        // A period of the power-on rate (976 us) passes; then a slower rate, and its interrupt on.
        b.time.advance(1_000_000);
        cmos_write(&b, REG_A, 0x2f);
        cmos_write(&b, REG_B, B_24H | B_PIE);
        assert_eq!(cmos_read(&b, REG_C), C_IRQF | C_PF, "the period that passed is flagged");
        // 23:59:59 begins, and only then the alarm is set to it: it is a day off, not due.
        let b = board();
        b.time.advance(600_000_000);
        for (reg, v) in [(SEC_ALARM, 0x59), (MIN_ALARM, 0xff), (HOUR_ALARM, 0xff)] {
            cmos_write(&b, reg, v);
        }
        cmos_write(&b, REG_B, B_24H | B_AIE);
        assert_eq!(cmos_read(&b, REG_C) & (C_IRQF | C_AF), 0, "the second began before the alarm was set");
        // Off again, with the alarm's second three seconds before the next access.
        cmos_write(&b, REG_B, B_24H);
        b.time.advance(63_000_000_000);
        assert_eq!(cmos_read(&b, REG_C) & C_AF, C_AF, "the alarm matched a while ago");
    }

    #[test]
    fn update_and_periodic_interrupts_raise_irq_8_until_c_is_read() {
        let b = board();
        cmos_write(&b, REG_B, B_24H | B_UIE);
        let next = b.rtc.poll().expect("UIE armed");
        assert_eq!(next, 500_000_000, "the next second");
        assert!(!b.irq.level());
        b.time.advance(next);
        b.rtc.poll();
        assert!(b.irq.level());
        // PF is flagged whether or not PIE is on: register A's power-on rate (6) is running.
        assert_eq!(cmos_read(&b, REG_C), C_IRQF | C_UF | C_PF);
        assert!(!b.irq.level());
        assert_eq!(cmos_read(&b, REG_C), 0);
        // 1024 Hz periodic (rate 6).
        cmos_write(&b, REG_A, 0x26);
        cmos_write(&b, REG_B, B_24H | B_PIE);
        let next = b.rtc.poll().expect("PIE armed");
        assert!(next - b.time.now_ns() <= 976_563, "{next}");
        b.time.advance(next - b.time.now_ns());
        b.rtc.poll();
        assert_eq!(cmos_read(&b, REG_C) & (C_IRQF | C_PF), C_IRQF | C_PF);
        cmos_write(&b, REG_B, B_24H);
        assert_eq!(b.rtc.poll(), None);
        assert_eq!(b.irq.calls(), b.irq.transitions());
    }

    #[test]
    fn the_alarm_fires_at_the_matching_second() {
        let b = board();
        cmos_write(&b, REG_A, 0x20); // no periodic rate
        cmos_write(&b, SEC_ALARM, 0x00);
        cmos_write(&b, MIN_ALARM, 0xc0); // don't care
        cmos_write(&b, HOUR_ALARM, 0x00);
        cmos_write(&b, REG_B, B_24H | B_AIE);
        b.time.advance(b.rtc.poll().expect("AIE armed")); // 23:59:59
        b.rtc.poll();
        assert!(!b.irq.level());
        assert_eq!(cmos_read(&b, REG_C), C_UF);
        b.time.advance(1_000_000_000); // midnight
        b.rtc.poll();
        assert!(b.irq.level());
        assert_eq!(cmos_read(&b, REG_C), C_IRQF | C_AF | C_UF);
    }

    /// Unix nanoseconds at `y-m-d h:mi:se` UTC, plus half a second.
    fn unix(y: i64, m: u8, d: u8, h: i64, mi: i64, se: i64) -> i128 {
        i128::from(days_from_civil(y, m, d) * 86_400 + h * 3600 + mi * 60 + se) * NS + NS / 2
    }

    fn board_at(unix_ns: i128) -> Board {
        let time = Arc::new(ManualNanos::default());
        let irq = Arc::new(CountLine::default());
        let rtc = Arc::new(Rtc::at(time.clone(), irq.clone(), unix_ns));
        let mut bus = PioBus::new();
        bus.insert(RTC_INDEX, 2, rtc.clone());
        Board { bus, time, irq, rtc }
    }

    /// `mc146818_set_time` (drivers/rtc/rtc-mc146818-lib.c): SET on, year, month, day, hour,
    /// minute, second (and the century byte), SET off.
    fn linux_set(b: &Board, (year, month, day, h, m, s): (u16, u8, u8, u8, u8, u8)) {
        let ctrl = cmos_read(b, REG_B);
        cmos_write(b, REG_B, ctrl | B_SET);
        let e = |v: u8| if ctrl & B_DM_BINARY != 0 { v } else { to_bcd(v) };
        let fields =
            [(YEAR, (year % 100) as u8), (MONTH, month), (MDAY, day), (HOUR, h), (MIN, m), (SEC, s), (CENTURY, (year / 100) as u8)];
        for (reg, v) in fields {
            cmos_write(b, reg, e(v));
        }
        cmos_write(b, REG_B, ctrl & !B_SET);
    }

    #[test]
    fn setting_february_15_from_january_31_lands_on_february_15() {
        let b = board_at(unix(2026, 1, 31, 12, 0, 0));
        linux_set(&b, (2026, 2, 15, 8, 30, 0));
        assert_eq!(linux_read(&b), (2026, 2, 15, 8, 30, 0));
        assert_eq!(cmos_read(&b, WDAY), 1, "a Sunday");
        // A month written alone with SET off holds the day within February, not March 3.
        let b = board_at(unix(2026, 1, 31, 12, 0, 0));
        cmos_write(&b, MONTH, 0x02);
        assert_eq!(linux_read(&b), (2026, 2, 28, 12, 0, 0));
    }

    #[test]
    fn february_29_of_a_leap_year_set_from_a_common_year_stays() {
        let b = board_at(unix(2027, 1, 31, 12, 0, 0));
        linux_set(&b, (2028, 2, 29, 23, 59, 30));
        assert_eq!(linux_read(&b), (2028, 2, 29, 23, 59, 30));
        b.time.advance(30 * 1_000_000_000);
        assert_eq!(linux_read(&b), (2028, 3, 1, 0, 0, 0));
    }

    #[test]
    fn the_clock_stands_still_while_set_is_on() {
        let b = board();
        cmos_write(&b, REG_B, B_24H | B_SET);
        b.time.advance(5 * 1_000_000_000);
        assert_eq!(cmos_read(&b, SEC), 0x58, "frozen at the second SET stopped it");
        assert_eq!(cmos_read(&b, REG_A) & A_UIP, 0);
        cmos_write(&b, MIN, 0x30);
        assert_eq!(cmos_read(&b, MIN), 0x30, "a field written reads back as written");
        cmos_write(&b, REG_B, B_24H);
        // Running again from the bytes: 23:30:58.5, the five seconds under SET not counted.
        assert_eq!(linux_read(&b), (2026, 12, 6, 23, 30, 58));
        b.time.advance(1_000_000_000);
        assert_eq!(linux_read(&b), (2026, 12, 6, 23, 30, 59));
    }

    #[test]
    fn a_write_that_moves_the_next_deadline_wakes_the_machine() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let b = board();
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        b.rtc.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        let woke = || woke.load(Ordering::SeqCst);
        cmos_write(&b, 0x40, 0xa5);
        cmos_write(&b, REG_A, 0x26);
        assert_eq!(woke(), 0, "RAM and an unchanged rate move nothing");
        cmos_write(&b, REG_B, B_24H | B_UIE);
        assert_eq!(woke(), 1, "UIE on");
        cmos_write(&b, REG_B, B_24H | B_UIE | B_PIE);
        assert_eq!(woke(), 2, "PIE on: the 1024 Hz period comes first");
        cmos_write(&b, REG_A, 0x2f);
        assert_eq!(woke(), 3, "a slower rate");
        cmos_write(&b, REG_B, B_24H);
        assert_eq!(woke(), 4, "all off");
        assert_eq!(b.rtc.poll(), None);
    }

    #[test]
    fn a_field_written_with_set_off_keeps_the_second_that_just_ended() {
        let b = board();
        cmos_write(&b, REG_B, B_24H | B_UIE);
        // 23:59:58.5 -> 23:59:59.1 with no poll in between.
        b.time.advance(600_000_000);
        cmos_write(&b, MIN, 0x59);
        assert!(b.irq.level(), "IRQ 8 for the second that ended");
        assert_eq!(cmos_read(&b, REG_C) & C_UF, C_UF);
        assert_eq!(linux_read(&b), (2026, 12, 6, 23, 59, 59));
    }

    #[test]
    fn set_going_high_clears_uie() {
        let b = board();
        cmos_write(&b, REG_B, B_24H | B_UIE);
        assert!(b.rtc.poll().is_some());
        cmos_write(&b, REG_B, B_24H | B_UIE | B_SET);
        assert_eq!(cmos_read(&b, REG_B), B_24H | B_SET, "UIE reads back clear");
        cmos_write(&b, REG_A, 0x20); // no periodic rate
        assert_eq!(b.rtc.poll(), None, "nothing to call back for while SET is on");
        // The normal set-time path still sets the clock.
        cmos_write(&b, REG_B, B_24H);
        linux_set(&b, (2030, 1, 2, 3, 4, 5));
        assert_eq!(linux_read(&b), (2030, 1, 2, 3, 4, 5));
    }
}
