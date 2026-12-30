//! `loss`: the broker's device-loss detector `sim_core::broker::loss` (#3569), fed one discovery
//! sweep at a time on a clock the model keeps. Three devices are candidates: an emulator and a
//! USB-attached phone (both listed by the Android source) and an iOS simulator (its own source).
//!
//! Each device has a view (`Present`, `Absent`, `Transitional`: booting, offline), a source can
//! fail (its listing is empty and the sweep says the source did not succeed), a device can be
//! reserved (`intentional`: the broker is stopping it), take a new incarnation, or leave the
//! candidates. `Sweep` folds the current picture into the tracker; `Tick` moves the clock.
//!
//! The model keeps its own restatement of the module's rules 1-5 (docs in `loss.rs`) per device:
//! counted misses, the transitional episode's start, the simulator's absence start, whether a
//! loss was reported. After each sweep the losses `observe` returned must be exactly the ones
//! those rules call for, with the reason the rules name:
//! - `confirmed-only-after-threshold` (rules 3-5): a `Misses` loss needs 3 counted misses with no
//!   presence between them; `Immediate` only for the USB phone on a complete adb listing; a
//!   budget reason only at or past its 60 s; and a transitional device is held before that.
//! - `confirmed-at-threshold` (rules 3-5): the loss is confirmed on the sweep that meets its
//!   threshold or budget, not later.
//! - `presence-resets` (rule 1): a present device holds no miss streak and no reported loss.
//! - `source-failure-is-not-a-miss` (rule 2): a failed listing neither advances nor resets a
//!   device's streak (the simulator's absence budget may still end).
//! - `withheld-while-reserved` (intentional rule): a reserved device is never reported, its misses
//!   still count, and the first sweep after the reservation ends reports it if still gone.
//! - `once`: a reported loss is not reported again until presence, a new incarnation or leaving.
//!
//! A passing run does not prove the rules are the right ones, only that the code matches this
//! restatement; the Android-restarting flag (`adb_restarting`) and the other iOS sources aren't
//! driven.
//!
//! `--plant-bug` counts a failed listing as a miss: the sweep says the failed source succeeded.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::broker::loss::{
    Candidate, Loss, LossReason, MISS_THRESHOLD, MISSING_SIMULATOR_BUDGET_MS, OFFLINE_BUDGET_MS, Source, State, Sweep, observe,
};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "failed-listing-is-a-miss";
const NAMES: [&str; 3] = ["emulator-5554", "R5CT10ABCDE", "sim-held"];
const SOURCES: [Source; 2] = [Source::Android, Source::IosSimulator];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum View {
    Present,
    Absent,
    Transitional,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Show {
        dev: usize,
        view: View,
    },
    /// A source's listing fails (`on`) or works again.
    Fail {
        src: usize,
        on: bool,
    },
    /// The broker starts or ends stopping a device on purpose.
    Reserve {
        dev: usize,
        on: bool,
    },
    NewIncarnation {
        dev: usize,
    },
    /// The device joins or leaves the candidates (a session or pool holds it or not).
    Hold {
        dev: usize,
        on: bool,
    },
    Tick {
        ms: u64,
    },
    Sweep,
}

/// What a device's rules say, kept by the model.
#[derive(Clone, Default)]
struct Dev {
    view: Option<View>,
    incarnation: u32,
    held: bool,
    reserved: bool,
    seen_incarnation: Option<u32>,
    misses: u32,
    since: Option<u64>,
    missing: Option<u64>,
    confirmed: bool,
}

pub struct Bench {
    state: State,
    now: u64,
    devs: Vec<Dev>,
    failed: BTreeSet<usize>,
    planted: bool,
}

pub struct LossHost;

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn source_of(dev: usize) -> usize {
    usize::from(dev == 2)
}

fn candidate(dev: usize, d: &Dev) -> Candidate {
    let c = Candidate::new(NAMES[dev], SOURCES[source_of(dev)]).incarnation(format!("boot-{}", d.incarnation));
    if dev == 1 { c.usb_physical() } else { c }
}

impl Dev {
    fn reset(&mut self) {
        self.misses = 0;
        self.since = None;
        self.missing = None;
        self.confirmed = false;
    }
}

impl Bench {
    /// What the rules call for from `dev` on this sweep, as (due, reported): the reason its
    /// threshold or budget is met, and whether that is reported (not while reserved). The model's
    /// own counters move with it.
    fn expect(&mut self, dev: usize) -> (Option<LossReason>, Option<LossReason>) {
        let now = self.now;
        let failed = self.failed.contains(&source_of(dev));
        let d = &mut self.devs[dev];
        if !d.held || d.seen_incarnation.is_some_and(|i| i != d.incarnation) {
            d.reset();
        }
        d.seen_incarnation = d.held.then_some(d.incarnation);
        if !d.held {
            return (None, None);
        }
        let view = d.view.unwrap_or(View::Present);
        let due = if view == View::Present && !failed {
            d.reset();
            return (None, None);
        } else if d.confirmed {
            d.misses = 0;
            return (None, None);
        } else if failed {
            (dev == 2 && d.missing.is_some_and(|at| now - at >= MISSING_SIMULATOR_BUDGET_MS)).then_some(LossReason::MissingBudget)
        } else if view == View::Transitional {
            let since = *d.since.get_or_insert(now);
            (now - since >= OFFLINE_BUDGET_MS).then_some(LossReason::OfflineBudget)
        } else if dev == 2 && now - *d.missing.get_or_insert(now) >= MISSING_SIMULATOR_BUDGET_MS {
            Some(LossReason::MissingBudget)
        } else if dev == 1 {
            Some(LossReason::Immediate)
        } else {
            d.misses = (d.misses + 1).min(MISS_THRESHOLD);
            (d.misses >= MISS_THRESHOLD).then_some(LossReason::Misses)
        };
        if due.is_none() {
            return (None, None);
        }
        d.misses = MISS_THRESHOLD;
        if d.reserved {
            return (due, None);
        }
        d.confirmed = true;
        (due, due)
    }
}

impl Host for LossHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let dev = Dev { held: true, ..Dev::default() };
        Ok(Bench { state: State::new(), now: 0, devs: vec![dev; 3], failed: BTreeSet::new(), planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Act::Show { dev, view } => b.devs[dev].view = Some(view),
            Act::Fail { src, on } => {
                if on {
                    b.failed.insert(src);
                } else {
                    b.failed.remove(&src);
                }
            }
            Act::Reserve { dev, on } => b.devs[dev].reserved = on,
            Act::NewIncarnation { dev } => b.devs[dev].incarnation += 1,
            Act::Hold { dev, on } => b.devs[dev].held = on,
            Act::Tick { ms } => b.now += ms,
            Act::Sweep => return sweep(b),
        }
        Ok(json!({ "ok": true }))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        let misses: Vec<Option<u32>> = NAMES.iter().map(|n| b.state.misses(n)).collect();
        Some(json!({ "now": b.now, "misses": misses, "failed": b.failed }))
    }
}

fn sweep(b: &mut Bench) -> Result<Value, Failure> {
    let mut sw = Sweep::default();
    for (dev, d) in b.devs.iter().enumerate() {
        if d.held {
            sw.candidates.push(candidate(dev, d));
        }
        let down = b.failed.contains(&source_of(dev));
        match d.view.unwrap_or(View::Present) {
            View::Present if !down => drop(sw.booted.insert(NAMES[dev].into())),
            View::Transitional if !down => drop(sw.transitional.insert(NAMES[dev].into())),
            _ => {}
        }
        if d.reserved {
            sw.intentional.insert(NAMES[dev].into());
        }
    }
    for (i, src) in SOURCES.iter().enumerate() {
        if b.planted || !b.failed.contains(&i) {
            sw.succeeded.insert(*src);
        }
    }
    if !b.failed.contains(&0) {
        let listed = (0..2).filter(|i| b.devs[*i].view == Some(View::Transitional)).map(|i| NAMES[i].to_owned()).collect();
        sw.listed_non_device = Some(listed);
    }

    let before: Vec<Option<u32>> = NAMES.iter().map(|n| b.state.misses(n)).collect();
    let kept: Vec<bool> = b.devs.iter().map(|d| d.held && d.seen_incarnation == Some(d.incarnation) && !d.confirmed).collect();
    let was_confirmed: Vec<bool> = b.devs.iter().map(|d| d.confirmed).collect();
    let (due, expected): (Vec<_>, Vec<_>) = (0..3).map(|dev| b.expect(dev)).unzip();
    let (state, losses) = observe(std::mem::take(&mut b.state), &sw, b.now);
    b.state = state;
    let got: BTreeMap<&str, &Loss> = losses.iter().map(|l| (l.device_id.as_str(), l)).collect();
    if got.len() != losses.len() {
        return Err(breach("once", format!("one sweep reported a device twice: {losses:?}")));
    }

    for dev in 0..3 {
        let name = NAMES[dev];
        let d = &b.devs[dev];
        let failed = b.failed.contains(&source_of(dev));
        match (got.get(name), expected[dev]) {
            (Some(l), Some(want)) if l.reason == want => {}
            (Some(l), Some(want)) => {
                return Err(breach(
                    "confirmed-only-after-threshold",
                    format!("{name}: reported {:?} after {} misses, the rules say {want:?} (now {})", l.reason, l.misses, b.now),
                ));
            }
            (Some(l), None) => {
                let rule = if d.reserved {
                    "withheld-while-reserved"
                } else if failed {
                    "source-failure-is-not-a-miss"
                } else if was_confirmed[dev] {
                    "once"
                } else {
                    "confirmed-only-after-threshold"
                };
                return Err(breach(
                    rule,
                    format!("{name}: reported {:?} ({} misses) at {} ms, the rules call for none", l.reason, l.misses, b.now),
                ));
            }
            (None, Some(want)) => {
                return Err(breach("confirmed-at-threshold", format!("{name}: {want:?} is due at {} ms and wasn't reported", b.now)));
            }
            (None, None) => {}
        }
        let present = d.held && d.view.unwrap_or(View::Present) == View::Present && !failed;
        if present && (b.state.misses(name).is_some() || b.state.is_confirmed(name)) {
            return Err(breach(
                "presence-resets",
                format!("{name} is present but holds misses {:?}, confirmed {}", b.state.misses(name), b.state.is_confirmed(name)),
            ));
        }
        if failed && kept[dev] && due[dev].is_none() && b.state.misses(name) != before[dev] {
            return Err(breach(
                "source-failure-is-not-a-miss",
                format!("{name}: a failed listing moved the miss count from {:?} to {:?}", before[dev], b.state.misses(name)),
            ));
        }
    }
    Ok(json!({ "losses": losses.iter().map(|l| format!("{}:{:?}", l.device_id, l.reason)).collect::<Vec<_>>() }))
}

pub struct LossTest;

impl Test for LossTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "loss".into(),
            description: Some("sim_core::broker::loss: sweeps, failed listings, transitional states, reservations, incarnations".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["loss".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("loss", LossHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for dev in 0..3 {
            for view in [View::Present, View::Absent, View::Transitional] {
                c.push(Choice::exact(Act::Show { dev, view }));
            }
            c.push(Choice::exact(Act::Show { dev, view: View::Absent }).weight(2));
            for on in [true, false] {
                c.push(Choice::exact(Act::Reserve { dev, on }));
                c.push(Choice::exact(Act::Hold { dev, on }));
            }
            c.push(Choice::exact(Act::NewIncarnation { dev }));
        }
        for src in 0..2 {
            for on in [true, false] {
                c.push(Choice::exact(Act::Fail { src, on }).weight(2));
            }
        }
        for ms in [1_000, 5_000, 30_000, 60_000] {
            c.push(Choice::exact(Act::Tick { ms }));
        }
        c.push(Choice::exact(Act::Sweep).weight(14));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("loss", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
