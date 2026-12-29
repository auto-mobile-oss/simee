//! `x86-timers`: the x86 board's timer thread (`emu_vmm::x86::machine::Timers`) over the real PIT,
//! RTC and HPET, with a clock moved by hand (#4819).
//!
//! The model is the thread's loop: it calls the real `Timers::poll_once`, sleeps to the time that
//! answers (for ever, on `None`), and polls again there or when a device's waker rang. A twin of the
//! three devices gets the same guest accesses and is polled every [`STEP`] instead, so it needs
//! neither a deadline nor a wake: whatever it raises, the thread must have raised, no later. No
//! threads: a replay is exact. Not covered: the condition variable `Timers::run` sleeps on (its unit
//! test does), the guest clock's freeze and rate, and periods too short to serve one by one
//! (`crates/emu-ticks`, proved).
//!
//! Actions: `Pit { reload, periodic }`, `PitMode` (a mode without its count: disarmed),
//! `Hpet { n, ticks, periodic, level }`, `HpetOff { n }`, `HpetRun { on }`, `HpetRestart` (halted, back
//! to 0, running), `HpetAck`, `RtcPeriodic { rate }`, `RtcUpdate`, `RtcAlarm { secs }`, `RtcOff`,
//! `RtcAck`, `Advance { us }`, `Stop`.
//!
//! `--plant-bug` (`lost-wake`): a wake that finds the thread asleep with nothing armed is lost.
//!
//! Invariants: `delivery`: each line rises as often as the twin's and ends at its level; `late`: none
//! rises after the twin's; `early`: the n-th interrupt of a PIT or HPET timer is no earlier than n
//! periods after it was armed, and a disarmed one raises nothing; `spin`: a poll never asks for
//! another at once; `stopped`: after a stop, `run` returns and nothing rises.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use emu_vmm::bus::MmioDevice;
use emu_vmm::irq::IrqLine;
use emu_vmm::x86::hpet::Hpet;
use emu_vmm::x86::machine::{Poll, Timers};
use emu_vmm::x86::pio::{GuestNanos, PioDevice};
use emu_vmm::x86::pit::Pit;
use emu_vmm::x86::rtc::Rtc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "lost-wake";
/// How often the twin is polled: under the shortest period the actions arm.
const STEP: u64 = 50_000;
/// Half past a second, so an update isn't due at once.
const T0: i128 = 1_796_601_598_500_000_000;

const PIT_HZ: u64 = 1_193_182;
const PIT_CMD: u16 = 0x43;
const HPET_GSI: usize = 20;
const HPET_CONF: u64 = 0x10;
const HPET_STATUS: u64 = 0x20;
const HPET_COUNTER: u64 = 0xf0;
const RTC_A: u8 = 0x0a;
const RTC_B: u8 = 0x0b;
const RTC_C: u8 = 0x0c;
const RTC_24H: u8 = 0x02;

/// The lines: the PIT's, the RTC's and two HPET timers'.
const PIT: usize = 0;
const RTC: usize = 1;
const HPET: usize = 2;
const LINES: usize = 4;
const NAMES: [&str; LINES] = ["PIT", "RTC", "HPET 0", "HPET 1"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Pit { reload: u16, periodic: bool },
    PitMode,
    Hpet { n: u8, ticks: u32, periodic: bool, level: bool },
    HpetOff { n: u8 },
    HpetRun { on: bool },
    HpetRestart,
    HpetAck,
    RtcPeriodic { rate: u8 },
    RtcUpdate,
    RtcAlarm { secs: u8 },
    RtcOff,
    RtcAck,
    Advance { us: u64 },
    Stop,
}

#[derive(Default)]
struct Clock(AtomicU64);

impl GuestNanos for Clock {
    fn now_ns(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// An interrupt line and when it rose.
struct Line {
    clock: Arc<Clock>,
    level: AtomicBool,
    rises: Mutex<Vec<u64>>,
}

impl IrqLine for Line {
    fn set(&self, level: bool) {
        if level && !self.level.swap(level, Ordering::SeqCst) {
            self.rises.lock().expect("rises").push(self.clock.now_ns());
        }
        self.level.store(level, Ordering::SeqCst);
    }
}

struct Nowhere;

impl IrqLine for Nowhere {
    fn set(&self, _level: bool) {}
}

/// The three devices and their lines.
struct Board {
    pit: Arc<Pit>,
    rtc: Arc<Rtc>,
    hpet: Arc<Hpet>,
    lines: [Arc<Line>; LINES],
}

impl Board {
    fn new(clock: &Arc<Clock>) -> Board {
        let lines: [Arc<Line>; LINES] =
            std::array::from_fn(|_| Arc::new(Line { clock: clock.clone(), level: AtomicBool::new(false), rises: Mutex::default() }));
        let mut gsis: Vec<Arc<dyn IrqLine>> = (0..24).map(|_| Arc::new(Nowhere) as Arc<dyn IrqLine>).collect();
        for (gsi, line) in gsis[HPET_GSI..].iter_mut().zip(&lines[HPET..HPET + 2]) {
            *gsi = line.clone();
        }
        Board {
            pit: Arc::new(Pit::new(clock.clone(), lines[PIT].clone())),
            rtc: Arc::new(Rtc::at(clock.clone(), lines[RTC].clone(), T0)),
            hpet: Arc::new(Hpet::new(clock.clone(), gsis)),
            lines,
        }
    }

    fn polls(&self) -> Vec<Poll> {
        let (pit, rtc, hpet) = (self.pit.clone(), self.rtc.clone(), self.hpet.clone());
        vec![Arc::new(move || pit.poll()), Arc::new(move || rtc.poll()), Arc::new(move || hpet.poll())]
    }

    fn cmos(&self, reg: u8, v: u8) {
        self.rtc.write(0x70, &[reg]);
        self.rtc.write(0x71, &[v]);
    }

    fn cmos_read(&self, reg: u8) -> u8 {
        let mut d = [0];
        self.rtc.write(0x70, &[reg]);
        self.rtc.read(0x71, &mut d);
        d[0]
    }

    fn hpet_read(&self, reg: u64) -> u64 {
        let mut d = [0; 8];
        self.hpet.read(reg, &mut d);
        u64::from_le_bytes(d)
    }

    /// The guest accesses of an action.
    fn guest(&self, act: &Act) {
        let hpet = |reg: u64, v: u64| self.hpet.write(reg, &v.to_le_bytes());
        let conf = |n: u8| 0x100 + 0x20 * u64::from(n);
        match *act {
            Act::Pit { reload, periodic } => {
                // Channel 0, low byte then high, mode 2 or 0.
                self.pit.write(PIT_CMD, &[if periodic { 0x34 } else { 0x30 }]);
                for b in reload.to_le_bytes() {
                    self.pit.write(0x40, &[b]);
                }
            }
            Act::PitMode => self.pit.write(PIT_CMD, &[0x34]),
            Act::Hpet { n, ticks, periodic, level } => {
                let route = (HPET_GSI as u64 + u64::from(n)) << 9;
                let flags = 1 << 2 | u64::from(level) << 1 | if periodic { 1 << 3 | 1 << 6 } else { 0 };
                let at = self.hpet_read(HPET_COUNTER) + u64::from(ticks);
                hpet(conf(n), flags | route);
                hpet(conf(n) + 8, at);
                if periodic {
                    hpet(conf(n) + 8, u64::from(ticks));
                }
            }
            Act::HpetOff { n } => hpet(conf(n), 0),
            Act::HpetRun { on } => hpet(HPET_CONF, u64::from(on)),
            Act::HpetRestart => {
                hpet(HPET_CONF, 0);
                hpet(HPET_COUNTER, 0);
                hpet(HPET_CONF, 1);
            }
            Act::HpetAck => hpet(HPET_STATUS, 3),
            Act::RtcPeriodic { rate } => {
                self.cmos(RTC_A, 0x20 | rate);
                self.cmos(RTC_B, RTC_24H | 0x40);
            }
            Act::RtcUpdate => self.cmos(RTC_B, RTC_24H | 0x10),
            Act::RtcAlarm { secs } => {
                let bcd = self.cmos_read(0);
                let at = (bcd / 16 * 10 + bcd % 16 + secs) % 60;
                self.cmos(1, at / 10 * 16 + at % 10);
                // Any minute, any hour.
                self.cmos(3, 0xff);
                self.cmos(5, 0xff);
                self.cmos(RTC_B, RTC_24H | 0x20);
            }
            Act::RtcOff => self.cmos(RTC_B, RTC_24H),
            Act::RtcAck => {
                self.cmos_read(RTC_C);
            }
            Act::Advance { .. } | Act::Stop => {}
        }
    }
}

/// A PIT or HPET timer as the guest armed it: when, its period in ns (rounded down) and how often it
/// has fired since.
#[derive(Clone, Copy)]
struct Armed {
    at: u64,
    period: u64,
    fired: u64,
}

pub struct Timing {
    clock: Arc<Clock>,
    board: Board,
    twin: Board,
    timers: Arc<Timers>,
    /// When the sleeping thread wakes by itself.
    until: Option<u64>,
    armed: [Option<Armed>; LINES],
    hpet_on: bool,
    stopped: bool,
    bug: bool,
    /// A poll answered a deadline that isn't after now.
    spun: bool,
}

impl Timing {
    fn new(bug: bool) -> Timing {
        let clock = Arc::new(Clock::default());
        let (board, twin) = (Board::new(&clock), Board::new(&clock));
        let timers = Arc::new(Timers::new(clock.clone(), board.polls()));
        board.pit.set_waker(timers.waker());
        board.rtc.set_waker(timers.waker());
        board.hpet.set_waker(timers.waker());
        let mut t =
            Timing { clock, board, twin, timers, until: None, armed: [None; LINES], hpet_on: false, stopped: false, bug, spun: false };
        t.poll();
        t
    }

    fn now(&self) -> u64 {
        self.clock.now_ns()
    }

    /// The thread's turn: polls, then sleeps to what that answers.
    fn poll(&mut self) {
        self.until = self.timers.poll_once().map(|d| self.now() + d.as_nanos() as u64);
        if self.until == Some(self.now()) {
            self.spun = true;
            self.until = Some(self.now() + 1);
        }
    }

    fn poll_twin(&self) {
        self.twin.pit.poll();
        self.twin.rtc.poll();
        self.twin.hpet.poll();
    }

    fn advance(&mut self, ns: u64) {
        let end = self.now() + ns;
        let mut twin_at = self.now() + STEP;
        while self.now() < end {
            let wake = self.until.filter(|_| !self.stopped).unwrap_or(u64::MAX);
            let next = end.min(twin_at).min(wake.max(self.now()));
            self.clock.0.store(next, Ordering::SeqCst);
            if wake <= next {
                self.poll();
            }
            if next == twin_at || next == end {
                self.poll_twin();
                twin_at = next + STEP;
            }
        }
    }

    fn arm(&mut self, act: &Act) {
        let armed = |at, period| Some(Armed { at, period, fired: 0 });
        match *act {
            Act::Pit { reload, .. } => self.armed[PIT] = armed(self.now(), u64::from(reload) * 1_000_000_000 / PIT_HZ),
            Act::PitMode => self.armed[PIT] = None,
            // The counter is read as whole ticks: it may be one closer than it looks.
            Act::Hpet { n, ticks, .. } => {
                self.armed[HPET + usize::from(n)] = armed(self.now().saturating_sub(10), u64::from(ticks) * 10);
            }
            Act::HpetOff { n } => self.armed[HPET + usize::from(n)] = None,
            Act::HpetRun { on } => self.hpet_on = on,
            Act::HpetRestart => self.hpet_on = true,
            _ => {}
        }
    }

    fn step(&mut self, act: &Act) {
        match *act {
            Act::Advance { us } => self.advance(us * 1000),
            Act::Stop => {
                self.timers.stop();
                self.timers.run();
                self.stopped = true;
            }
            _ => {
                self.board.guest(act);
                self.twin.guest(act);
                self.arm(act);
                let asleep = self.until.is_none();
                if self.timers.take_wake() && !self.stopped && !(self.bug && asleep) {
                    self.poll();
                }
                self.poll_twin();
            }
        }
    }

    fn check(&mut self, guest: bool) -> Result<usize, Failure> {
        if self.spun {
            return Err(Failure::assert("spin", format!("a deadline of now ({})", self.now())));
        }
        let mut rose = 0;
        for (i, name) in NAMES.iter().enumerate() {
            let of = |b: &Board| std::mem::take(&mut *b.lines[i].rises.lock().expect("rises"));
            let (got, due) = (of(&self.board), of(&self.twin));
            rose += got.len();
            if self.stopped {
                // A guest write may still raise what was due as it lands; the thread raises nothing.
                continue;
            }
            if got.len() != due.len() {
                return Err(Failure::assert("delivery", format!("{name} rose at {got:?}, due by {due:?} (now {})", self.now())));
            }
            let level = |b: &Board| b.lines[i].level.load(Ordering::SeqCst);
            if level(&self.board) != level(&self.twin) {
                return Err(Failure::assert("delivery", format!("{name} is {}, due {}", level(&self.board), level(&self.twin))));
            }
            if let Some((g, d)) = got.iter().zip(&due).find(|(g, d)| g > d) {
                return Err(Failure::assert("late", format!("{name} rose at {g}, due by {d}")));
            }
            // A level line with its status still set rises again when the guest turns the HPET back on.
            if i == RTC || (guest && i == HPET + 1) {
                continue;
            }
            for t in got {
                let Some(a) = self.armed[i].as_mut().filter(|_| i == PIT || self.hpet_on) else {
                    return Err(Failure::assert("early", format!("{name} rose at {t}, disarmed")));
                };
                a.fired += 1;
                let from = a.at + a.fired * a.period;
                if t < from {
                    return Err(Failure::assert("early", format!("{name} rose at {t}, its interrupt {} is due at {from}", a.fired)));
                }
            }
        }
        Ok(rose)
    }
}

pub struct TimingHost;

impl Host for TimingHost {
    type App = Timing;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Timing, Failure> {
        Ok(Timing::new(ctx.bug.as_deref() == Some(BUG)))
    }

    fn act(&self, t: &mut Timing, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        t.step(&action);
        let guest = !matches!(action, Act::Advance { .. });
        let rose = t.check(guest)?;
        if t.stopped && rose != 0 && !guest {
            return Err(Failure::assert("stopped", format!("{rose} interrupts after the stop")));
        }
        Ok(json!({ "rose": rose }))
    }

    fn observe(&self, t: &Timing, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "now": t.now(), "until": t.until, "stopped": t.stopped }))
    }
}

pub struct X86TimersTest;

impl Test for X86TimersTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-timers".into(),
            description: Some("emu_vmm::x86::machine::Timers over the real PIT, RTC and HPET, against a twin polled all the time".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["timers".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("timers", TimingHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::PitMode),
            Choice::exact(Act::HpetRun { on: true }).weight(6),
            Choice::exact(Act::HpetRun { on: false }),
            Choice::exact(Act::HpetRestart),
            Choice::exact(Act::HpetAck).weight(3),
            Choice::exact(Act::RtcUpdate),
            Choice::exact(Act::RtcOff).weight(2),
            Choice::exact(Act::RtcAck).weight(3),
            Choice::exact(Act::Stop),
        ];
        for periodic in [false, true] {
            // 251 µs, 10 ms and 55 ms, the longest.
            for reload in [300, 11_932, 0xffff] {
                c.push(Choice::exact(Act::Pit { reload, periodic }));
            }
            // 170 µs, 4 ms and 300 ms: past the thread's longest sleep.
            for ticks in [17_000, 400_000, 30_000_000] {
                for n in 0..2 {
                    c.push(Choice::exact(Act::Hpet { n, ticks, periodic, level: n == 1 }));
                }
            }
        }
        for n in 0..2 {
            c.push(Choice::exact(Act::HpetOff { n }));
        }
        // 122 µs, 976 µs and 500 ms.
        for rate in [3, 6, 15] {
            c.push(Choice::exact(Act::RtcPeriodic { rate }));
        }
        for secs in [1, 2] {
            c.push(Choice::exact(Act::RtcAlarm { secs }));
        }
        for (us, weight) in [(7, 3), (130, 4), (1_000, 4), (4_300, 4), (60_000, 3), (1_100_000, 1)] {
            c.push(Choice::exact(Act::Advance { us }).weight(weight));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("timers", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
