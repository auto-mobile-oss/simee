//! `x86-apic-timer`: the timer of simee's own local APIC (`emu_lapic::Lapic`), with a vCPU that looks at it only when the guest
//! touches it and when `Lapic::next_timer` said (#4831).
//!
//! `emu-lapic`'s proofs say what one step does. This model has the steps after each other: a guest that changes the mode, the mask, the
//! vector, the divider, the count, the deadline and its TSC at any time, and a sleeper that plans its wake anew after each, as
//! `emu_x86soft`'s `Vcpu::set_timer` does. The reference counts every tick and knows nothing of wakes. No threads: a replay is exact.
//! Not covered: the thread that rings a vCPU in the guest (`emu_x86soft`'s `Alarm`, its unit tests do) and times near the counters' ends
//! (proved).
//!
//! Actions: `Lvt { mode, masked, vector }`, `Initial { count }`, `Divide { conf }`, `Deadline { ahead }` (in TSC counts, may be past),
//! `Disarm`, `Tsc { by }` (the guest moves its TSC), `Advance { ticks }`, `Read`, `Take` (the interrupt, and its EOI).
//!
//! `--plant-bug` (`stale-plan`): a wake that is planned stays at its time, whatever the guest writes.
//!
//! Invariants: `delivery`: after each tick the APIC has the interrupts that the reference has, so none is lost, late, early or sent
//! twice; `count`: the current count and the deadline read as the reference's; `spin`: a wake doesn't leave another due at once.

use emu_lapic::{BASE_ENABLE, Effect, Lapic, Time, Wake};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "stale-plan";
/// The TSC's counts for each tick.
const RATIO: u64 = 3;
const T0: u64 = 1000;
/// Of two priority classes.
const VECTORS: [u8; 2] = [0x31, 0x52];
/// The divide configuration's values here, and what they divide by (SDM figure 13-10).
const DIVIDERS: [(u32, u32); 4] = [(0b1011, 1), (0b0000, 2), (0b0011, 16), (0b1010, 128)];

const SVR: u16 = 0xf0;
const LVT_TIMER: u16 = 0x320;
const INITIAL: u16 = 0x380;
const CURRENT: u16 = 0x390;
const DIVIDE: u16 = 0x3e0;
const MASKED: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    OneShot,
    Periodic,
    TscDeadline,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Lvt { mode: Mode, masked: bool, vector: usize },
    Initial { count: u32 },
    Divide { conf: usize },
    Deadline { ahead: i64 },
    Disarm,
    Tsc { by: i64 },
    Advance { ticks: u32 },
    Read,
    Take,
}

/// The timer as the manual tells it (SDM 13.5.4), a tick at a time.
struct Reference {
    mode: Mode,
    masked: bool,
    vector: u8,
    initial: u32,
    divisor: u32,
    count: u32,
    /// Ticks into the count under way.
    part: u32,
    deadline: u64,
    requested: Vec<u8>,
}

impl Reference {
    fn expire(&mut self) {
        if !self.masked && !self.requested.contains(&self.vector) {
            self.requested.push(self.vector);
        }
    }

    fn look_at_tsc(&mut self, tsc: u64) {
        if self.deadline != 0 && tsc >= self.deadline {
            self.deadline = 0;
            self.expire();
        }
    }

    fn tick(&mut self, tsc: u64) {
        self.look_at_tsc(tsc);
        if self.count == 0 {
            return;
        }
        self.part += 1;
        if self.part < self.divisor {
            return;
        }
        self.part = 0;
        self.count -= 1;
        if self.count == 0 {
            if self.mode == Mode::Periodic {
                self.count = self.initial;
            }
            self.expire();
        }
    }

    fn guest(&mut self, act: &Act, tsc: u64) {
        match *act {
            Act::Lvt { mode, masked, vector } => {
                // A count goes on between one-shot and periodic mode. The deadline's mode shares nothing with them.
                if (mode == Mode::TscDeadline) != (self.mode == Mode::TscDeadline) {
                    (self.count, self.deadline) = (0, 0);
                }
                (self.mode, self.masked, self.vector) = (mode, masked, VECTORS[vector]);
            }
            Act::Initial { count } if self.mode != Mode::TscDeadline => (self.initial, self.count, self.part) = (count, count, 0),
            Act::Divide { conf } => (self.divisor, self.part) = (DIVIDERS[conf].1, 0),
            Act::Deadline { ahead } if self.mode == Mode::TscDeadline => self.deadline = tsc.wrapping_add_signed(ahead),
            Act::Disarm if self.mode == Mode::TscDeadline => self.deadline = 0,
            _ => {}
        }
        self.look_at_tsc(tsc);
    }
}

pub struct Timer {
    lapic: Lapic,
    reference: Reference,
    ticks: u64,
    offset: u64,
    plan: Option<Wake>,
    bug: bool,
}

impl Timer {
    fn new(bug: bool) -> Timer {
        let mut lapic = Lapic::new(0, true);
        lapic.base |= BASE_ENABLE;
        let reference = Reference {
            mode: Mode::OneShot,
            masked: true,
            vector: VECTORS[0],
            initial: 0,
            divisor: 2,
            count: 0,
            part: 0,
            deadline: 0,
            requested: Vec::new(),
        };
        let mut t = Timer { lapic, reference, ticks: T0, offset: 0, plan: None, bug };
        t.write(SVR, 0x1ff);
        t.write(LVT_TIMER, MASKED | u32::from(VECTORS[0]));
        t
    }

    fn now(&self) -> Time {
        Time { ticks: self.ticks, tsc: (self.ticks * RATIO).wrapping_add(self.offset) }
    }

    fn write(&mut self, offset: u16, value: u32) {
        let now = self.now();
        let effect = self.lapic.mmio_write(offset, value, now);
        debug_assert!(matches!(effect, Effect::None), "no other CPU has to do with the timer");
    }

    fn is_due(&self) -> bool {
        match self.plan {
            None => false,
            Some(Wake::Ticks(ticks)) => self.now().ticks >= ticks,
            Some(Wake::Tsc(tsc)) => self.now().tsc >= tsc,
        }
    }

    /// The vCPU's turn: looks at the timer if its time has come, and plans the next look.
    fn wake(&mut self) -> Result<(), Failure> {
        if !self.is_due() {
            return Ok(());
        }
        self.lapic.advance(self.now());
        self.plan = self.lapic.next_timer();
        if self.is_due() {
            return Err(Failure::assert("spin", format!("due again at once, at {}", self.ticks)));
        }
        Ok(())
    }

    fn check(&self) -> Result<(), Failure> {
        let (has, due) = (self.lapic.pending(), self.reference.requested.iter().copied().max());
        if has != due {
            return Err(Failure::assert("delivery", format!("the APIC has {has:x?}, due {due:x?} (tick {})", self.ticks)));
        }
        Ok(())
    }

    fn step(&mut self, act: &Act) -> Result<(), Failure> {
        let now = self.now();
        match *act {
            Act::Lvt { mode, masked, vector } => {
                let mode = [Mode::OneShot, Mode::Periodic, Mode::TscDeadline].iter().position(|m| *m == mode).expect("one of them");
                self.write(LVT_TIMER, (mode as u32) << 17 | if masked { MASKED } else { 0 } | u32::from(VECTORS[vector]));
            }
            Act::Initial { count } => self.write(INITIAL, count),
            Act::Divide { conf } => self.write(DIVIDE, DIVIDERS[conf].0),
            Act::Deadline { ahead } => self.lapic.set_tsc_deadline(now.tsc.wrapping_add_signed(ahead), now),
            Act::Disarm => self.lapic.set_tsc_deadline(0, now),
            Act::Tsc { by } => self.offset = self.offset.wrapping_add_signed(by),
            Act::Advance { ticks } => {
                for _ in 0..ticks {
                    self.ticks += 1;
                    self.reference.tick(self.now().tsc);
                    self.wake()?;
                    self.check()?;
                }
                return Ok(());
            }
            Act::Read => {
                let has = (self.lapic.mmio_read(CURRENT, now), self.lapic.tsc_deadline(now));
                let due = (self.reference.count, self.reference.deadline);
                if has != due {
                    return Err(Failure::assert("count", format!("count and deadline read as {has:?}, due {due:?} (tick {})", self.ticks)));
                }
            }
            Act::Take => {
                if let Some(vector) = self.lapic.acknowledge() {
                    self.lapic.eoi();
                    self.reference.requested.retain(|v| *v != vector);
                }
            }
        }
        self.reference.guest(act, self.now().tsc);
        if !(self.bug && self.plan.is_some()) {
            self.plan = self.lapic.next_timer();
        }
        self.wake()?;
        self.check()
    }
}

pub struct TimerHost;

impl Host for TimerHost {
    type App = Timer;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Timer, Failure> {
        Ok(Timer::new(ctx.bug.as_deref() == Some(BUG)))
    }

    fn act(&self, t: &mut Timer, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        t.step(&action)?;
        Ok(json!({ "pending": t.lapic.pending() }))
    }

    fn observe(&self, t: &Timer, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "tick": t.ticks, "count": t.reference.count, "deadline": t.reference.deadline }))
    }
}

pub struct X86ApicTimerTest;

impl Test for X86ApicTimerTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-apic-timer".into(),
            description: Some("emu_lapic::Lapic's timer, looked at only when it asks to be, against one that counts every tick".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            hosts: vec!["timer".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("timer", TimerHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::Disarm),
            Choice::exact(Act::Read).weight(3),
            Choice::exact(Act::Take).weight(8),
            Choice::exact(Act::Tsc { by: 700 }),
            Choice::exact(Act::Tsc { by: -700 }),
        ];
        for mode in [Mode::OneShot, Mode::Periodic, Mode::TscDeadline] {
            for vector in 0..VECTORS.len() {
                c.push(Choice::exact(Act::Lvt { mode, masked: false, vector }).weight(3));
                c.push(Choice::exact(Act::Lvt { mode, masked: true, vector }));
            }
        }
        for count in [0, 1, 7, 100] {
            c.push(Choice::exact(Act::Initial { count }).weight(4));
        }
        for conf in 0..DIVIDERS.len() {
            c.push(Choice::exact(Act::Divide { conf }));
        }
        for ahead in [-5, 0, 1, 50, 900] {
            c.push(Choice::exact(Act::Deadline { ahead }).weight(3));
        }
        for (ticks, weight) in [(1, 4), (6, 4), (33, 4), (400, 4), (3000, 2)] {
            c.push(Choice::exact(Act::Advance { ticks }).weight(weight));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("timer", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
