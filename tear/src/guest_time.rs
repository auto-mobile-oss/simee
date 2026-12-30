//! `guest-time`: `emu_proto::guest_time::GuestTime`, the guest clock's schedule, frozen, sped up,
//! stepped and rebased by the VMM's park, unpark and time-travel commands. Pure, so the model
//! needs no threads and a replay is exact.
//!
//! The model plays the VMM: it holds the host counter, and a command carries the `floor` the
//! VMM would read off the guest's counter when it holds the vCPUs (the model's own time, or a
//! few ticks ahead of it: a counter that ran on past the schedule). The counter is in
//! nanoseconds (1 GHz), the 10 ms quantum is 10,000,000 ticks, and host steps land on both
//! sides of it.
//!
//! Invariants:
//! - `monotonic`: after `Freeze`, `SetRate`, `Advance`, `Resume` and `HostTick`, the guest's
//!   counter is at or above everything the guest read before, and at or above the command's
//!   `floor`. `Rebase` is the exception: it follows the offset the counter really has, so it
//!   may move the model back; it checks `guest_at(h) == h - offset` at rate 1, not frozen.
//! - `frozen-is-flat`: while frozen, `guest_at` is one value at every host time.
//! - `inverse`: for `g > guest_at(h)` and not frozen, `t = host_reaching(g, h)` has
//!   `guest_at(t) >= g` and `guest_at(t - 1) < g`; frozen gives `None`.
//! - `release-never-back`: `release(h, held)` is `Now` only when `guest_at(h) >= held` and the
//!   schedule isn't holding, with the offset that makes the counter read `guest_at(h)`; an
//!   `At(t)` is never before `h`, and at a slow rate `holds_at` and `next_change` agree.
//!
//! `--plant-bug` gives the clock no floor (`reanchor` without its `.max(floor)`): every command
//! passes a floor of 0.

use emu_proto::guest_time::{GuestTime, MAX_RATE_PPM, MIN_RATE_PPM, PPM, QUANTUM_NS, Rate, Release};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "no-floor";
/// The counter's frequency: one tick a nanosecond.
const FREQ: u64 = 1_000_000_000;
const HOST0: u64 = 1_000_000_000_000;
const BOOT_OFFSET: u64 = 400_000_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// `ahead`: how many ticks past the schedule the counter read when the vCPUs were held.
    Freeze {
        ahead: u32,
    },
    Resume,
    SetRate {
        ppm: u64,
        ahead: u32,
    },
    Advance {
        ms: u32,
        ahead: u32,
    },
    /// The counter's real offset puts the guest `ms` behind (`back`) or ahead of the schedule.
    Rebase {
        back: bool,
        ms: u32,
    },
    HostTick {
        ticks: u64,
    },
}

pub struct Bench {
    t: GuestTime,
    host: u64,
    /// The highest counter value the guest has seen.
    read: u64,
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn floor(&self, ahead: u32) -> u64 {
        if self.planted { 0 } else { self.t.guest_at(self.host).saturating_add(u64::from(ahead)) }
    }

    /// The counter the VMM reads when it holds the vCPUs `ahead` ticks past the schedule.
    fn counter(&self, ahead: u32) -> u64 {
        self.t.guest_at(self.host).saturating_add(u64::from(ahead))
    }

    fn check(&mut self, what: &str, exempt_monotonic: bool, floor: u64, flat_from: Option<u64>) -> Result<(), Failure> {
        let (t, host) = (&self.t, self.host);
        let now = t.guest_at(host);
        if !exempt_monotonic {
            if now < self.read {
                return Err(breach("monotonic", format!("{what}: the counter reads {now}, the guest had read {}", self.read)));
            }
            if now < floor {
                return Err(breach("monotonic", format!("{what}: the counter reads {now}, below the floor {floor}")));
            }
        }
        if let Some(was) = flat_from
            && now != was
        {
            return Err(breach("frozen-is-flat", format!("{what}: frozen at {was}, now {now}")));
        }
        self.read = now;

        let frozen = matches!(t.mode(), emu_proto::guest_time::Mode::Frozen(_));
        if frozen {
            for dh in [1, QUANTUM_NS - 1, QUANTUM_NS, 7 * QUANTUM_NS + 3, 1 << 40] {
                let later = t.guest_at(host.saturating_add(dh));
                if later != now {
                    return Err(breach("frozen-is-flat", format!("{what}: {now} at {host}, {later} at +{dh}")));
                }
            }
        }

        let gq = u128::from(rate_of(t).ppm()) * u128::from(QUANTUM_NS) / u128::from(PPM);
        for d in [1, 2, 1_000, gq as u64 / 2 + 1, gq as u64 - gq as u64 % 3 + 1, gq as u64 + 1, 3 * gq as u64 + 5] {
            let g = now.saturating_add(d.max(1));
            match t.host_reaching(g, host) {
                None if frozen => {}
                None => return Err(breach("inverse", format!("{what}: running, host_reaching({g}) is None"))),
                Some(_) if frozen => return Err(breach("inverse", format!("{what}: frozen, host_reaching({g}) is Some"))),
                Some(at) => {
                    if at <= host || t.guest_at(at) < g || t.guest_at(at - 1) >= g {
                        return Err(breach(
                            "inverse",
                            format!(
                                "{what}: host_reaching({g}, {host}) = {at}: guest_at({at}) = {}, guest_at({}) = {}",
                                t.guest_at(at),
                                at - 1,
                                t.guest_at(at - 1)
                            ),
                        ));
                    }
                }
            }
        }

        for held in [self.read, now.saturating_add(1), now.saturating_add(QUANTUM_NS / 3)] {
            let at_host = |r: &Release| format!("{what}: release({host}, {held}) = {r:?}");
            let r = t.release(host, held);
            match r {
                Release::Frozen if frozen => {}
                Release::Frozen => return Err(breach("release-never-back", at_host(&r))),
                Release::Now { offset } => {
                    if frozen || now < held || t.holds_at(host) || offset != host.wrapping_sub(now) {
                        return Err(breach("release-never-back", at_host(&r)));
                    }
                }
                Release::At(at) => {
                    if frozen || at < host {
                        return Err(breach("release-never-back", at_host(&r)));
                    }
                    if now < held {
                        if at != u64::MAX && t.guest_at(at) < held {
                            return Err(breach("release-never-back", format!("{}: the counter is {} then", at_host(&r), t.guest_at(at))));
                        }
                    } else if !t.holds_at(host) || at <= host {
                        return Err(breach("release-never-back", at_host(&r)));
                    }
                }
            }
        }
        if !frozen {
            match (t.holds_at(host), t.next_change(host)) {
                (_, Some(next)) if next <= host => {
                    return Err(breach("release-never-back", format!("{what}: next_change({host}) = {next}")));
                }
                (true, Some(next)) if t.holds_at(next) => {
                    return Err(breach("release-never-back", format!("{what}: held at {host} and still at its next change {next}")));
                }
                (true, None) => return Err(breach("release-never-back", format!("{what}: held at {host} with no next change"))),
                _ => {}
            }
        }
        Ok(())
    }
}

fn rate_of(t: &GuestTime) -> Rate {
    match t.mode() {
        emu_proto::guest_time::Mode::Running(r) | emu_proto::guest_time::Mode::Frozen(r) => r,
    }
}

pub struct GuestTimeHost;

impl Host for GuestTimeHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let t = GuestTime::new(FREQ, HOST0, BOOT_OFFSET);
        let read = t.guest_at(HOST0);
        Ok(Bench { t, host: HOST0, read, planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let host = b.host;
        let frozen_at = matches!(b.t.mode(), emu_proto::guest_time::Mode::Frozen(_)).then(|| b.t.guest_at(host));
        let (what, exempt, floor, flat) = match action {
            Act::Freeze { ahead } => {
                let counter = b.counter(ahead);
                let floor = b.floor(ahead);
                b.t.freeze(host, floor);
                ("freeze", false, counter, None)
            }
            Act::Resume => {
                b.t.resume(host);
                ("resume", false, 0, None)
            }
            Act::SetRate { ppm, ahead } => {
                let counter = b.counter(ahead);
                let floor = b.floor(ahead);
                let rate = Rate::from_ppm(ppm).map_err(|e| breach("model", e))?;
                b.t.set_rate(rate, host, floor);
                // A frozen clock only keeps the rate for its resume.
                ("set-rate", false, if frozen_at.is_some() { 0 } else { counter }, frozen_at)
            }
            Act::Advance { ms, ahead } => {
                let counter = b.counter(ahead);
                let floor = b.floor(ahead);
                let ticks = u64::from(ms) * 1_000_000;
                let before = counter;
                b.t.advance(ticks, host, floor);
                let now = b.t.guest_at(host);
                if !b.planted && now != before.saturating_add(ticks) {
                    return Err(breach("monotonic", format!("advance by {ticks} from {before}: the counter reads {now}")));
                }
                ("advance", false, counter, None)
            }
            Act::Rebase { back, ms } => {
                let now = b.t.guest_at(host);
                let by = u64::from(ms) * 1_000_000;
                let target = if back { now.saturating_sub(by) } else { now.saturating_add(by) };
                b.t.rebase(host, host.wrapping_sub(target));
                if b.t.guest_at(host) != target || !b.t.is_plain() {
                    return Err(breach("monotonic", format!("rebase to {target}: the counter reads {}", b.t.guest_at(host))));
                }
                // The counter is what the guest reads from here, whatever it read before.
                b.read = target;
                ("rebase", true, 0, None)
            }
            Act::HostTick { ticks } => {
                b.host = host.saturating_add(ticks);
                ("host-tick", false, 0, frozen_at)
            }
        };
        let after = b.t.guest_at(b.host);
        b.check(what, exempt, floor, flat)?;
        Ok(json!({ "host": b.host, "guest": after, "mode": format!("{:?}", b.t.mode()) }))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "host": b.host, "guest": b.t.guest_at(b.host), "read": b.read, "plain": b.t.is_plain() }))
    }
}

pub struct GuestTimeTest;

impl Test for GuestTimeTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "guest-time".into(),
            description: Some(
                "the guest clock's freeze, rate, advance and rebase: monotonic, flat while frozen, host_reaching and release".into(),
            ),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["guest-time".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("guest-time", GuestTimeHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for ahead in [0, 0, 3, 4_000_000] {
            c.push(Choice::exact(Act::Freeze { ahead }));
            c.push(Choice::exact(Act::Advance { ms: 250, ahead }));
        }
        c.push(Choice::exact(Act::Resume).weight(3));
        c.push(Choice::exact(Act::Advance { ms: 1, ahead: 0 }));
        for ppm in [MIN_RATE_PPM, PPM / 2, PPM, 2 * PPM, 10 * PPM, MAX_RATE_PPM] {
            for ahead in [0, 5] {
                c.push(Choice::exact(Act::SetRate { ppm, ahead }));
            }
        }
        for (back, ms) in [(true, 0), (true, 40), (false, 7), (true, 3_000)] {
            c.push(Choice::exact(Act::Rebase { back, ms }));
        }
        for ticks in [1, QUANTUM_NS - 1, QUANTUM_NS, QUANTUM_NS + 1, 3 * QUANTUM_NS / 2, 25_000_000, 1_000_000_000] {
            c.push(Choice::exact(Act::HostTick { ticks }).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("guest-time", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
