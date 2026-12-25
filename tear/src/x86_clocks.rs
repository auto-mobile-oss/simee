//! `x86-clocks`: `emu_vmm::clock::PairedClock`, which keeps an x86 guest's kvm-clock beside its time
//! stamp counter while the guest clock is frozen, stepped and rated on KVM (#4824). Pure, so a replay
//! is exact.
//!
//! The model plays KVM and `hv/kvm_x86.rs`: a host counter, a guest counter that is the host's less an
//! offset, and a kvm-clock that always runs, by a rate up to 100 ppm off the counter's, until it is
//! set. `Hold` stops the vCPUs and reads both; `Release` moves the counter's offset (freezing out the
//! time held, and a step's jump on top) and sets kvm-clock from the pair.
//!
//! Invariants, on what the guest can read (nothing while it is held):
//! - `never-back`: neither clock reads less than the guest has read.
//! - `together`: from where the two were at the first hold, kvm-clock is behind the counter by no more
//!   than they drifted apart since the last release, and ahead of it by no more than they did in all the
//!   time the guest ran. However many changes there were, they add nothing.
//!
//! `--plant-bug` releases the counter and leaves kvm-clock running, so a freeze leaks into it.

use emu_vmm::clock::PairedClock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "kvm-clock-left-running";
/// Ticks a second, not a whole number of them a nanosecond.
const FREQ: u64 = 2_300_000_000;
const HOST0: u64 = 7_000 * FREQ;
const NS: u64 = 1_000_000_000;
/// What rounding a reading to a nanosecond may cost, twice.
const ROUNDING: i128 = 4;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Hold,
    /// The guest goes on where it was held, `jump_us` later (a step, or a fast rate's quantum).
    Release {
        jump_us: u64,
    },
    /// Host time passes.
    Pass {
        us: u64,
    },
    /// The host's idea of the counter's rate changes, as its time daemon corrects it.
    Drift {
        ppm: i32,
    },
}

pub struct Bench {
    pair: PairedClock,
    host: u64,
    offset: u64,
    /// kvm-clock, in 1/1,000,000 ns, and how far off the counter's rate it runs.
    kvm: u128,
    ppm: i32,
    held: Option<u64>,
    /// The most the guest has read of its counter and of kvm-clock.
    read: (u64, u64),
    /// Nanoseconds the clocks can have drifted apart since the last release, and since the first hold.
    drift: (i128, i128),
    /// kvm-clock less the counter's time at the first hold, or before it at the start.
    base: i128,
    paired: bool,
    planted: bool,
}

fn ns(ticks: u64) -> u64 {
    (u128::from(ticks) * u128::from(NS) / u128::from(FREQ)) as u64
}

impl Bench {
    fn guest(&self) -> u64 {
        self.host.wrapping_sub(self.offset)
    }

    fn kvm_ns(&self) -> u64 {
        (self.kvm / 1_000_000) as u64
    }

    fn ahead(&self) -> i128 {
        i128::from(self.kvm_ns()) - i128::from(ns(self.guest()))
    }

    fn check(&mut self) -> Result<(), Failure> {
        let (counter, kvm) = (self.guest(), self.kvm_ns());
        if counter < self.read.0 || kvm < self.read.1 {
            return Err(Failure::assert("never-back", format!("the guest had read {:?} and reads {:?}", self.read, (counter, kvm))));
        }
        self.read = (counter, kvm);
        let ahead = self.ahead() - self.base;
        if ahead < -self.drift.0 - ROUNDING || ahead > self.drift.1 + ROUNDING {
            return Err(Failure::assert(
                "together",
                format!("kvm-clock is {ahead} ns ahead of the counter; drift explains {} behind to {} ahead", self.drift.0, self.drift.1),
            ));
        }
        Ok(())
    }
}

pub struct ClocksHost;

impl Host for ClocksHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        // The guest has run for 3 s; its kvm-clock began a little before its counter.
        let kvm = 3 * NS + 12_345;
        Ok(Bench {
            pair: PairedClock::default(),
            host: HOST0 + 3 * FREQ,
            offset: HOST0,
            kvm: u128::from(kvm) * 1_000_000,
            ppm: 0,
            held: None,
            read: (3 * FREQ, kvm),
            drift: (0, 0),
            base: 12_345,
            paired: false,
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Hold if b.held.is_none() => {
                let guest = b.guest();
                b.pair.held(guest, b.kvm_ns());
                if !std::mem::replace(&mut b.paired, true) {
                    (b.base, b.drift) = (b.ahead(), (0, 0));
                }
                b.held = Some(guest);
            }
            Act::Release { jump_us } => {
                if let Some(at) = b.held.take() {
                    let guest = at + jump_us * (FREQ / 1_000_000);
                    // A guest stepped past the host's counter has an offset below zero, as the TSC's wraps.
                    b.offset = b.host.wrapping_sub(guest);
                    if !b.planted {
                        b.kvm = u128::from(b.pair.at(guest, FREQ)) * 1_000_000;
                    }
                    b.drift.0 = 0;
                }
            }
            Act::Pass { us } => {
                b.host += us * (FREQ / 1_000_000);
                b.kvm += u128::from(us) * 1_000 * (1_000_000 + i128::from(b.ppm)) as u128;
                if b.held.is_none() {
                    let apart = i128::from(us) * i128::from(b.ppm.abs()) / 1_000 + 1;
                    b.drift.0 += apart;
                    b.drift.1 += apart;
                }
            }
            Act::Drift { ppm } => b.ppm = ppm,
            Act::Hold => {}
        }
        if b.held.is_none() {
            b.check()?;
        }
        Ok(json!({ "held": b.held.is_some(), "counter": b.guest(), "kvm": b.kvm_ns() }))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "held": b.held.is_some(), "read": [b.read.0, b.read.1], "ppm": b.ppm }))
    }
}

pub struct X86ClocksTest;

impl Test for X86ClocksTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "x86-clocks".into(),
            description: Some("emu_vmm::clock::PairedClock: an x86 guest's kvm-clock stays with its TSC over freezes and steps".into()),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            hosts: vec!["x86-clocks".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("x86-clocks", ClocksHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Hold).weight(6)];
        for jump_us in [0, 0, 1, 9_000, 14_000_000, 3_600_000_000] {
            c.push(Choice::exact(Act::Release { jump_us }).weight(2));
        }
        for us in [1, 50, 1_000, 10_000, 5_000_000] {
            c.push(Choice::exact(Act::Pass { us }).weight(2));
        }
        for ppm in [-100, 0, 100] {
            c.push(Choice::exact(Act::Drift { ppm }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("x86-clocks", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
