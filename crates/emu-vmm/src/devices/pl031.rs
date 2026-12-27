//! ARM PL031 real-time clock: seconds since the epoch, from the host clock moved by however far
//! the guest's clock leads it ([`GuestClock::lead_ns`]: steps, freezes and rates, #187), so the
//! wall time the guest reads at boot and after a suspend agrees with its counter.
//!
//! Its alarm wakes a sleeping guest: the interrupt is raised once the time in the match register has come. A thread
//! watches for that while one is set.
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::bus::{MmioDevice, le_value, set_le};
use crate::clock::GuestClock;
use crate::irq::IrqLine;

const DR: u64 = 0x00;
const MR: u64 = 0x04;
const LR: u64 = 0x08;
const CR: u64 = 0x0c;
const IMSC: u64 = 0x10;
const RIS: u64 = 0x14;
const MIS: u64 = 0x18;
const ICR: u64 = 0x1c;
const ID: [u8; 8] = [0x31, 0x10, 0x04, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

#[derive(Default)]
struct State {
    /// RTC = the guest's wall time + offset (set by writing LR).
    offset: i64,
    mr: u32,
    imsc: u32,
    /// The match register's time is still to come.
    armed: bool,
    /// It came: the raw interrupt status.
    due: bool,
    /// A thread watches the alarm.
    watched: bool,
}

/// How often the alarm is looked at. The register counts seconds, and the guest's clock may step at any time.
const WATCH: Duration = Duration::from_millis(100);

pub struct Pl031 {
    state: Mutex<State>,
    irq: Option<Arc<dyn IrqLine>>,
    /// Itself, for the thread that watches the alarm.
    this: Weak<Pl031>,
    clock: Option<Arc<GuestClock>>,
    /// The host's wall time in seconds: [`host_secs`] outside tests.
    wall: fn() -> i64,
}

impl Default for Pl031 {
    fn default() -> Pl031 {
        Pl031 { state: Mutex::default(), irq: None, this: Weak::new(), clock: None, wall: host_secs }
    }
}

fn host_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Pl031 {
    /// The board's RTC: its time follows `clock`'s and its alarm raises `irq`.
    pub fn new(clock: Arc<GuestClock>, irq: Arc<dyn IrqLine>) -> Arc<Pl031> {
        let rtc = Arc::new_cyclic(|this| Pl031 { irq: Some(irq), this: this.clone(), ..Pl031::with_clock(clock.clone()) });
        let this = Arc::downgrade(&rtc);
        clock.set_alarm(Box::new(move || this.upgrade()?.next_alarm_ns()));
        rtc
    }

    /// An RTC whose time follows `clock`'s.
    pub fn with_clock(clock: Arc<GuestClock>) -> Pl031 {
        Pl031 { clock: Some(clock), ..Pl031::default() }
    }

    /// This RTC reading the host's wall time from `wall`, so a test moves it by hand.
    #[cfg(test)]
    fn with_wall(self, wall: fn() -> i64) -> Pl031 {
        Pl031 { wall, ..self }
    }

    /// The guest's wall time in seconds: the host's, moved by the guest clock's lead.
    fn now(&self) -> i64 {
        let lead = self.clock.as_ref().map_or(0, |c| c.lead_ns().div_euclid(1_000_000_000));
        (self.wall)() + lead
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Arms the alarm for the match register's time, unless that is past: the register compares for
    /// equality, 32 bits wide, so half of all times are ahead.
    fn arm(&self, s: &mut State) {
        s.armed = s.mr.wrapping_sub((self.now() + s.offset) as u32) < 1 << 31;
        if !s.armed || s.watched || self.irq.is_none() {
            return;
        }
        let this = self.this.clone();
        let watch = move || {
            crate::device_thread();
            while this.upgrade().is_some_and(|rtc| rtc.watch()) {
                std::thread::sleep(WATCH);
            }
        };
        match std::thread::Builder::new().name("rtc-alarm".into()).spawn(watch) {
            Ok(_) => s.watched = true,
            Err(e) => eprintln!("emu: no thread for the clock's alarm: {e}"),
        }
    }

    /// How far the alarm is that raises the interrupt: 0 once it has come and the guest hasn't seen to it yet.
    fn next_alarm_ns(&self) -> Option<u64> {
        let s = self.lock();
        let secs = s.mr.wrapping_sub((self.now() + s.offset) as u32);
        if s.due && s.imsc != 0 {
            return Some(0);
        }
        (s.armed && s.imsc != 0).then(|| if secs < 1 << 31 { u64::from(secs) * 1_000_000_000 } else { 0 })
    }

    /// Raises an alarm whose time has come. Whether one is still to come.
    fn watch(&self) -> bool {
        let mut s = self.lock();
        if s.armed && ((self.now() + s.offset) as u32).wrapping_sub(s.mr) < 1 << 31 {
            s.armed = false;
            s.due = true;
            self.drive(&s);
        }
        s.watched = s.armed;
        s.armed
    }

    fn drive(&self, s: &State) {
        if let Some(irq) = &self.irq {
            irq.set(s.due && s.imsc != 0);
        }
    }
}

impl MmioDevice for Pl031 {
    fn read(&self, offset: u64, data: &mut [u8]) {
        let s = self.lock();
        let v: u32 = match offset {
            DR => (self.now() + s.offset) as u32,
            MR => s.mr,
            LR => (self.now() + s.offset) as u32,
            CR => 1,
            IMSC => s.imsc,
            RIS => u32::from(s.due),
            MIS => u32::from(s.due) & s.imsc,
            0xfe0..=0xffc => u32::from(ID[((offset - 0xfe0) / 4) as usize]),
            _ => 0,
        };
        set_le(data, u64::from(v));
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let v = le_value(data) as u32;
        let mut s = self.lock();
        match offset {
            LR => {
                s.offset = i64::from(v) - self.now();
                if s.armed {
                    self.arm(&mut s);
                }
            }
            MR => {
                s.mr = v;
                self.arm(&mut s);
            }
            IMSC => {
                s.imsc = v & 1;
                self.drive(&s);
            }
            ICR if v & 1 != 0 => {
                s.due = false;
                self.drive(&s);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_host_time_and_honors_load() {
        let rtc = Pl031::default();
        let mut b = [0u8; 4];
        rtc.read(DR, &mut b);
        let now = u32::from_le_bytes(b) as i64;
        assert!((now - host_secs()).abs() <= 1);
        rtc.write(LR, &1000u32.to_le_bytes());
        rtc.read(DR, &mut b);
        assert!((u32::from_le_bytes(b) as i64 - 1000).abs() <= 1);
    }

    /// As Linux's driver sets one: the match register, then the interrupt mask; its handler clears it.
    #[test]
    fn the_alarm_raises_the_interrupt_when_its_time_comes() {
        let line = Arc::new(crate::irq::TestLine::default());
        let rtc = Pl031::new(Arc::new(GuestClock::new()), line.clone());
        let read = |reg| {
            let mut b = [0u8; 4];
            rtc.read(reg, &mut b);
            u32::from_le_bytes(b)
        };
        let write = |reg, v: u32| rtc.write(reg, &v.to_le_bytes());
        let until_due = || {
            let start = std::time::Instant::now();
            while read(RIS) == 0 {
                assert!(start.elapsed() < Duration::from_secs(60), "the alarm didn't come");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        write(IMSC, 1);
        write(MR, read(DR) - 1);
        assert!(!rtc.lock().armed, "a time that has passed isn't waited for");
        for _ in 0..2 {
            let at = read(DR) + 1;
            write(MR, at);
            until_due();
            assert!(read(DR) >= at);
            assert_eq!((read(MIS), line.level()), (1, true));
            assert_eq!(rtc.next_alarm_ns(), Some(0), "the guest is about to wake for it");
            write(IMSC, 0);
            assert_eq!((read(RIS), read(MIS), line.level()), (1, 0, false), "masked");
            write(IMSC, 1);
            write(ICR, 1);
            assert_eq!((read(RIS), line.level()), (0, false), "cleared");
        }
        assert_eq!(rtc.next_alarm_ns(), None);
        // A new match replaces one that hasn't come.
        write(MR, read(DR) + 1000);
        let ahead = rtc.next_alarm_ns().expect("set") / 1_000_000_000;
        assert!((990..=1000).contains(&ahead), "{ahead} s");
        write(IMSC, 0);
        assert_eq!(rtc.next_alarm_ns(), None, "masked, it wakes nobody");
        write(IMSC, 1);
        write(MR, read(DR) + 1);
        until_due();
    }

    /// The fake host time both the guest clock's backend and the RTC's wall read, in ns.
    /// Only `the_wall_clock_follows_the_guests_clock` uses it.
    static FAKE_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000_000_000_000);
    /// The fake wall time when `FAKE_NS` is 0, in seconds.
    const FAKE_EPOCH: i64 = 1_700_000_000;

    fn fake_wall() -> i64 {
        FAKE_EPOCH + (FAKE_NS.load(std::sync::atomic::Ordering::SeqCst) / 1_000_000_000) as i64
    }

    /// Moves the host's ticks and its wall time on together, as real time passing does.
    fn advance(secs: u64) {
        FAKE_NS.fetch_add(secs * 1_000_000_000, std::sync::atomic::Ordering::SeqCst);
    }

    struct Host;

    impl crate::clock::ClockBackend for Host {
        fn host_ticks(&self) -> u64 {
            FAKE_NS.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn freq_hz(&self) -> u64 {
            1_000_000_000
        }
        fn kick_all(&self) {}
        fn apply_offset(&self, _: u64) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn the_wall_clock_follows_the_guests_clock() {
        let clock = Arc::new(GuestClock::new());
        clock.bind(Arc::new(Host), 0);
        let rtc = Pl031::with_clock(clock.clone()).with_wall(fake_wall);
        let read = |reg| {
            let mut b = [0u8; 4];
            rtc.read(reg, &mut b);
            i64::from(u32::from_le_bytes(b))
        };
        assert!((read(DR) - fake_wall()).abs() <= 1);
        clock.step(3_600_000_000_000).expect("applied");
        assert!((read(DR) - fake_wall() - 3600).abs() <= 1, "a step of 1 h moves the wall clock 1 h");
        // A time the guest loads is kept relative to its own wall time.
        rtc.write(LR, &1000u32.to_le_bytes());
        assert!((read(DR) - 1000).abs() <= 1);
        // Running, 2 s of host time move it 2 s.
        let running = read(DR);
        advance(2);
        assert!((read(DR) - running - 2).abs() <= 1, "running: {running} -> {}", read(DR));
        clock.freeze().expect("applied");
        let frozen = read(DR);
        // Frozen, the same 2 s move it by a rounding at most, either way.
        advance(2);
        assert!((read(DR) - frozen).abs() <= 1, "frozen: {frozen} -> {}", read(DR));
        // Resumed, it moves again from where it stopped.
        clock.resume().expect("applied");
        advance(2);
        assert!((read(DR) - frozen - 2).abs() <= 1, "resumed: {frozen} -> {}", read(DR));
    }
}
