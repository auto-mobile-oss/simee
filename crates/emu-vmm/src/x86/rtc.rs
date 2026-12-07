//! The MC146818 CMOS real-time clock at ports `0x70` (index, bit 7 masks NMI) and `0x71`
//! (data), on ISA IRQ 8.
//!
//! The time is the host's wall clock when the board was built, carried forward by the guest's
//! time ([`GuestNanos`]), so it stops with a frozen guest clock and agrees with the PIT and the
//! PM timer, as the arm64 board's PL031 follows the guest clock's lead. A guest that sets the
//! clock moves its offset, never the host's.
//!
//! What a Linux x86_64 kernel does with it (`mc146818_get_time`): wait while register A's
//! update-in-progress bit is set, read seconds through year (and the century byte), read
//! register B for BCD or binary and 12- or 24-hour, and decode. `rtc-cmos` later enables the
//! update, alarm and periodic interrupts; their flags in register C are computed when read or
//! when [`Rtc::poll`] runs, which says when to call it next. The other CMOS bytes are plain RAM.
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use super::pio::{GuestNanos, PioDevice};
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
}

impl State {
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

    fn alarm_matches(&self, c: &Civil) -> bool {
        let field = |reg: u8, now: u8| {
            let a = self.ram[usize::from(reg)];
            // 0b11xxxxxx is "don't care".
            a & 0xc0 == 0xc0 || a == now
        };
        field(SEC_ALARM, self.encode(c.sec)) && field(MIN_ALARM, self.encode(c.min)) && field(HOUR_ALARM, self.encode_hour(c.hour))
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
            let secs = i64::try_from(wall.div_euclid(NS)).unwrap_or(0);
            if self.alarm_matches(&Civil::from_unix(secs)) {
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
        Rtc { state: Mutex::new(State { index: 0, ram, base_ns, seen_ns: unix_ns, level: false }), time, irq }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn wall(&self, s: &State) -> i128 {
        s.base_ns + i128::from(self.time.now_ns())
    }

    /// Brings register C up to date, raising IRQ 8 for an enabled event, and returns the guest
    /// time ([`GuestNanos`]) to call again at: the next second while the update or alarm
    /// interrupt is enabled, the next periodic interval while that one is; `None` otherwise.
    pub fn poll(&self) -> Option<u64> {
        let mut s = self.lock();
        let wall = self.wall(&s);
        s.catch_up(wall);
        self.update(&mut s);
        let b = s.ram[usize::from(REG_B)];
        let mut next: Option<i128> = None;
        if b & (B_UIE | B_AIE) != 0 {
            next = Some((wall.div_euclid(NS) + 1) * NS);
        }
        if b & B_PIE != 0
            && let Some(p) = s.period_ns()
        {
            let t = (wall.div_euclid(p) + 1) * p;
            next = Some(next.map_or(t, |n| n.min(t)));
        }
        next.and_then(|n| u64::try_from(n - s.base_ns).ok())
    }

    fn update(&self, s: &mut State) {
        let level = s.ram[usize::from(REG_C)] & C_IRQF != 0;
        if level != s.level {
            s.level = level;
            self.irq.set(level);
        }
    }

    fn read_reg(&self, s: &mut State, reg: u8) -> u8 {
        let wall = self.wall(s);
        let secs = i64::try_from(wall.div_euclid(NS)).unwrap_or(0);
        let c = Civil::from_unix(secs);
        match reg {
            SEC => s.encode(c.sec),
            MIN => s.encode(c.min),
            HOUR => s.encode_hour(c.hour),
            WDAY => s.encode(c.wday),
            MDAY => s.encode(c.mday),
            MONTH => s.encode(c.month),
            YEAR => s.encode(c.year.rem_euclid(100) as u8),
            CENTURY => s.encode(c.year.div_euclid(100).clamp(0, 99) as u8),
            REG_A => {
                let in_update = s.ram[usize::from(REG_B)] & B_SET == 0 && wall.rem_euclid(NS) >= NS - UIP_NS;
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

    fn write_reg(&self, s: &mut State, reg: u8, v: u8) {
        let wall = self.wall(s);
        let secs = i64::try_from(wall.div_euclid(NS)).unwrap_or(0);
        let mut c = Civil::from_unix(secs);
        match reg {
            SEC => c.sec = s.decode(v).min(59),
            MIN => c.min = s.decode(v).min(59),
            HOUR => c.hour = s.decode_hour(v).min(23),
            MDAY => c.mday = s.decode(v),
            MONTH => c.month = s.decode(v),
            YEAR => c.year = c.year.div_euclid(100) * 100 + i64::from(s.decode(v)),
            CENTURY => c.year = i64::from(s.decode(v)) * 100 + c.year.rem_euclid(100),
            // The day of the week follows the date here.
            WDAY => return,
            REG_A => {
                s.ram[usize::from(REG_A)] = v & !A_UIP;
                return;
            }
            REG_B => {
                // Interrupts enabled from here on count from now, not from boot.
                s.catch_up(wall);
                s.ram[usize::from(REG_B)] = v;
                let c_reg = s.ram[usize::from(REG_C)];
                if c_reg & v & (C_PF | C_AF | C_UF) == 0 {
                    s.ram[usize::from(REG_C)] &= !C_IRQF;
                } else {
                    s.ram[usize::from(REG_C)] |= C_IRQF;
                }
                self.update(s);
                return;
            }
            REG_C | REG_D => return,
            _ => {
                s.ram[usize::from(reg & 0x7f)] = v;
                return;
            }
        }
        let moved = i128::from(c.to_unix() - secs) * NS;
        s.base_ns += moved;
        s.seen_ns += moved;
    }
}

impl PioDevice for Rtc {
    fn read(&self, port: u16, data: &mut [u8]) {
        let mut s = self.lock();
        let v = match port {
            RTC_DATA => {
                let reg = s.index;
                self.read_reg(&mut s, reg)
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
        let mut s = self.lock();
        match port {
            // Bit 7 is the NMI mask: there is no NMI source on this board to mask.
            RTC_INDEX => s.index = v & 0x7f,
            RTC_DATA => {
                let reg = s.index;
                self.write_reg(&mut s, reg, v);
            }
            _ => {}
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
}
