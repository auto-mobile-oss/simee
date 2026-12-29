//! `lease-conns`: `sim_core::device_lease::Leases`, the table under the session broker's leases,
//! driven directly (pure, the clock passed in) with the parts the `lease` model leaves out: `force`,
//! observers, a closed connection (`drop_conn`) and a dead process's connections (`drop_where`).
//!
//! The model keeps its own table of what the replies must have made of each device: the holder
//! (owner, connection or none, end) and the observers. A lease past its ttl stays in both tables
//! until a call that looks at the device drops it (`live()`: acquire, renew, release, force,
//! check, status) or a `Sweep` runs, so each call meets expired holders the way the store's calls do
//! (it runs only `drop_where` before one). The reference decides liveness by `expires_ms > now` at
//! each call, then checks the reply and the table after it. Two devices, three owners' connections and a pool of 32 filler observers
//! that fills a device to `MAX_OBSERVERS`.
//!
//! Actions: `Acquire` (bound to a connection or not, a ttl of 1 s or 60 s), `Renew`, `Release`,
//! `Force`, `Observe`, `Unobserve`, `Fill`, `DropConn`, `Tick`, `Sweep` and `Check`.
//!
//! Invariant `one-holder`: the holder after a call is the one the replies made it, before and after
//! a `force` (which returns the holder it replaced). Invariant `expired-refuses-nobody`: a lease
//! past its ttl never refuses an acquire, a force or a mutation. Invariant `dropped-conn-gone`: after
//! `drop_conn`, no holder or observer names that connection, a lease bound to another connection
//! (a renew by `acquire` rebinds it) or to none survives, an expired holder bound to it still counts as
//! ended, and `drop_where` over the same connection
//! ends in the same table with the same devices. Invariant `observers-capped`: a refused `observe`
//! changes nothing.
//!
//! `--plant-bug` (`drop-keeps-observers`) is the model's copy of a `drop_conn` that ends the lease
//! but leaves the connection in the device's observers: it attaches the connection again after.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::device_lease::{Caller, ConnId, Leases, MAX_OBSERVERS, Refusal};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "drop-keeps-observers";
const DEVICES: [&str; 2] = ["emulator-5554", "emulator-5556"];
const OWNERS: [&str; 2] = ["x", "y"];
const CONNS: [ConnId; 3] = [1, 2, 3];
/// The first of the filler connections that fill a device's observers.
const FILL: ConnId = 100;
const START_MS: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Act {
    /// `conn` is the index into the connections; `bound` makes the lease end with it.
    Acquire {
        dev: u8,
        owner: u8,
        conn: u8,
        bound: bool,
        long: bool,
    },
    Renew {
        dev: u8,
        owner: u8,
        long: bool,
    },
    Release {
        dev: u8,
        owner: u8,
    },
    Force {
        dev: u8,
        owner: u8,
        conn: u8,
        bound: bool,
    },
    Observe {
        dev: u8,
        conn: u8,
    },
    Unobserve {
        dev: u8,
        conn: u8,
    },
    /// Attaches the 32 filler connections, to meet `MAX_OBSERVERS`.
    Fill {
        dev: u8,
    },
    /// `conn` 3 is a filler (connection 100).
    DropConn {
        conn: u8,
    },
    Tick {
        ms: u32,
    },
    /// `Leases::sweep`: drops every expired holder.
    Sweep,
    Check {
        dev: u8,
        owner: Option<u8>,
        conn: Option<u8>,
        mutating: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Held {
    owner: &'static str,
    conn: Option<ConnId>,
    expires_ms: u64,
}

#[derive(Clone, Default)]
struct Dev {
    holder: Option<Held>,
    observers: BTreeSet<ConnId>,
}

pub struct Table {
    real: Leases,
    reference: BTreeMap<&'static str, Dev>,
    now: u64,
    planted: bool,
}

pub struct LeaseConnsHost;

fn conn_of(i: u8) -> ConnId {
    CONNS.get(usize::from(i)).copied().unwrap_or(FILL)
}

fn ttl(long: bool) -> u64 {
    if long { 60_000 } else { 1_000 }
}

type Breach = (&'static str, String);

impl Table {
    fn dev(&mut self, i: u8) -> &mut Dev {
        self.reference.entry(DEVICES[usize::from(i) % 2]).or_default()
    }

    /// The device's holder as a call that looks at it finds it: one past its ttl is dropped.
    fn live(&mut self, i: u8) -> Option<Held> {
        let now = self.now;
        let d = self.dev(i);
        if d.holder.as_ref().is_some_and(|h| h.expires_ms <= now) {
            d.holder = None;
        }
        d.holder.clone()
    }

    fn sweep(&mut self) {
        self.real.sweep(self.now);
        let now = self.now;
        for d in self.reference.values_mut() {
            if d.holder.as_ref().is_some_and(|h| h.expires_ms <= now) {
                d.holder = None;
            }
        }
    }

    fn step(&mut self, act: Act) -> Result<(), Breach> {
        let now = self.now;
        match act {
            Act::Tick { ms } => self.now += u64::from(ms),
            Act::Sweep => self.sweep(),
            Act::Acquire { dev, owner, conn, bound, long } => {
                let (device, owner) = (DEVICES[usize::from(dev) % 2], OWNERS[usize::from(owner) % 2]);
                let conn = bound.then(|| conn_of(conn));
                let held = self.live(dev);
                let reply = self.real.acquire(device, owner, conn, ttl(long), now);
                match (&held, reply) {
                    (Some(h), Ok(_)) if h.owner != owner => {
                        return Err(("one-holder", format!("{owner} was granted {device} while {} held it", h.owner)));
                    }
                    (Some(h), Err(e)) if h.owner == owner => {
                        return Err(("one-holder", format!("{owner}, the holder, was refused its own acquire: {e:?}")));
                    }
                    (None, Err(e)) => {
                        return Err(("expired-refuses-nobody", format!("{owner} was refused {device} with no live lease: {e:?}")));
                    }
                    (_, Ok(_)) => self.dev(dev).holder = Some(Held { owner, conn, expires_ms: now + ttl(long) }),
                    (_, Err(_)) => {}
                }
            }
            Act::Renew { dev, owner, long } => {
                let (device, owner) = (DEVICES[usize::from(dev) % 2], OWNERS[usize::from(owner) % 2]);
                let held = self.live(dev);
                let reply = self.real.renew(device, owner, ttl(long), now);
                match (held, reply) {
                    (Some(h), Ok(_)) if h.owner == owner => {
                        self.dev(dev).holder = Some(Held { expires_ms: now + ttl(long), ..h });
                    }
                    (None, Err(Refusal::NoLease)) => {}
                    (Some(h), Err(Refusal::NotHolder { .. })) if h.owner != owner => {}
                    (h, r) => return Err(("one-holder", format!("renew by {owner} with holder {h:?} answered {r:?}"))),
                }
            }
            Act::Release { dev, owner } => {
                let (device, owner) = (DEVICES[usize::from(dev) % 2], OWNERS[usize::from(owner) % 2]);
                let held = self.live(dev);
                let reply = self.real.release(device, owner, now);
                match (held, reply) {
                    (Some(h), Ok(true)) if h.owner == owner => self.dev(dev).holder = None,
                    (None, Ok(false)) => {}
                    (Some(h), Err(Refusal::NotHolder { .. })) if h.owner != owner => {}
                    (h, r) => return Err(("one-holder", format!("release by {owner} with holder {h:?} answered {r:?}"))),
                }
            }
            Act::Force { dev, owner, conn, bound } => {
                let (device, owner) = (DEVICES[usize::from(dev) % 2], OWNERS[usize::from(owner) % 2]);
                let conn = bound.then(|| conn_of(conn));
                let held = self.live(dev);
                let (new, previous) = self.real.force(device, owner, conn, ttl(true), now).expect("no undo in this model");
                let was = previous.map(|p| (p.owner, p.conn, p.expires_ms));
                if was != held.map(|h| (h.owner.to_owned(), h.conn, h.expires_ms)) {
                    return Err(("one-holder", format!("force of {device} replaced {was:?}, which isn't who held it")));
                }
                if (new.owner.as_str(), new.conn) != (owner, conn) {
                    return Err(("one-holder", format!("force by {owner} answered the holder {new:?}")));
                }
                self.dev(dev).holder = Some(Held { owner, conn, expires_ms: now + ttl(true) });
            }
            Act::Observe { dev, conn } => {
                let (device, c) = (DEVICES[usize::from(dev) % 2], conn_of(conn));
                let full = {
                    let d = self.dev(dev);
                    !d.observers.contains(&c) && d.observers.len() >= MAX_OBSERVERS
                };
                let reply = self.real.observe(device, c);
                match (full, reply) {
                    (true, Err(Refusal::TooManyObservers)) => {}
                    (false, Ok(())) => {
                        self.dev(dev).observers.insert(c);
                    }
                    (full, r) => return Err(("observers-capped", format!("observe by {c} with a full table {full} answered {r:?}"))),
                }
            }
            Act::Unobserve { dev, conn } => {
                let (device, c) = (DEVICES[usize::from(dev) % 2], conn_of(conn));
                let was = self.dev(dev).observers.remove(&c);
                if self.real.unobserve(device, c) != was {
                    return Err(("observers-capped", format!("unobserve of {c} on {device} disagreed with the reference: {was}")));
                }
            }
            Act::Fill { dev } => {
                let device = DEVICES[usize::from(dev) % 2];
                for c in FILL..FILL + MAX_OBSERVERS as u64 {
                    let full = {
                        let d = self.dev(dev);
                        !d.observers.contains(&c) && d.observers.len() >= MAX_OBSERVERS
                    };
                    match (full, self.real.observe(device, c)) {
                        (true, Err(Refusal::TooManyObservers)) => {}
                        (false, Ok(())) => {
                            self.dev(dev).observers.insert(c);
                        }
                        (full, r) => return Err(("observers-capped", format!("fill by {c} with a full table {full} answered {r:?}"))),
                    }
                }
            }
            Act::DropConn { conn } => self.drop_conn(conn_of(conn))?,
            Act::Check { dev, owner, conn, mutating } => {
                let device = DEVICES[usize::from(dev) % 2];
                let owner = owner.map(|o| OWNERS[usize::from(o) % 2]);
                let conn = conn.map(conn_of);
                // A read doesn't look at the device, so it leaves an expired holder where it is.
                let holder = if mutating { self.live(dev) } else { self.dev(dev).holder.clone() };
                let observing = conn.is_some_and(|c| self.dev(dev).observers.contains(&c));
                let reply = self.real.check(device, Caller { conn, owner }, mutating, now);
                let allowed = !mutating || holder.as_ref().is_none_or(|h| owner == Some(h.owner) || (h.conn.is_some() && h.conn == conn));
                match (allowed, observing, &reply) {
                    (true, _, Ok(())) | (false, true, Err(Refusal::Observer { .. })) | (false, false, Err(Refusal::Owned { .. })) => {}
                    (true, ..) if holder.is_none() => {
                        return Err(("expired-refuses-nobody", format!("a call on {device} with no live lease was refused: {reply:?}")));
                    }
                    _ => {
                        return Err((
                            "one-holder",
                            format!("check on {device} by {owner:?}/{conn:?} (holder {holder:?}) answered {reply:?}"),
                        ));
                    }
                }
            }
        }
        self.agree()
    }

    fn drop_conn(&mut self, c: ConnId) -> Result<(), Breach> {
        let mut twin = self.real.clone();
        let observed: Vec<&'static str> = self.reference.iter().filter(|(_, d)| d.observers.contains(&c)).map(|(k, _)| *k).collect();
        let mut want: Vec<String> = Vec::new();
        for (device, d) in &mut self.reference {
            d.observers.remove(&c);
            if d.holder.as_ref().is_some_and(|h| h.conn == Some(c)) {
                d.holder = None;
                want.push((*device).to_owned());
            }
        }
        let mut ended = self.real.drop_conn(c);
        if self.planted {
            // A drop that ended the leases and forgot the observers.
            for device in observed {
                let _ = self.real.observe(device, c);
            }
        }
        let mut twin_ended = twin.drop_where(|x| x == c);
        ended.sort();
        twin_ended.sort();
        want.sort();
        if ended != want {
            return Err(("dropped-conn-gone", format!("dropping {c} ended the leases of {ended:?}; the ones bound to it are {want:?}")));
        }
        if self.real.conns().contains(&c) {
            return Err(("dropped-conn-gone", format!("after dropping {c}, the table still names it: {:?}", self.real.conns())));
        }
        if twin_ended != ended || twin != self.real {
            return Err(("dropped-conn-gone", format!("drop_where and drop_conn of {c} ended in different tables")));
        }
        Ok(())
    }

    /// The real table against the reference: every device's holder and observers, every connection named.
    fn agree(&mut self) -> Result<(), Breach> {
        let now = self.now;
        for (i, device) in DEVICES.iter().enumerate() {
            // A copy: `status` drops an expired holder, which the reference keeps until a call does.
            let mut copy = self.real.clone();
            let status = copy.status(device, now);
            let d = self.dev(i as u8).clone();
            let got = status.holder.map(|h| (h.owner, h.conn, h.expires_ms));
            let want = d.holder.filter(|h| h.expires_ms > now).map(|h| (h.owner.to_owned(), h.conn, h.expires_ms));
            if got != want {
                return Err(("one-holder", format!("{device}'s holder is {got:?}; the replies made it {want:?}")));
            }
            let mut seen = BTreeSet::new();
            for c in CONNS.iter().copied().chain(FILL..FILL + MAX_OBSERVERS as u64) {
                if copy.unobserve(device, c) {
                    seen.insert(c);
                }
            }
            if seen != d.observers {
                return Err(("observers-capped", format!("{device}'s observers are {seen:?}; the replies made them {:?}", d.observers)));
            }
        }
        let named: BTreeSet<ConnId> =
            self.reference.values().flat_map(|d| d.holder.iter().filter_map(|h| h.conn).chain(d.observers.iter().copied())).collect();
        if self.real.conns() != named {
            return Err(("dropped-conn-gone", format!("the table names {:?}; the replies leave {named:?}", self.real.conns())));
        }
        Ok(())
    }
}

impl Host for LeaseConnsHost {
    type App = Table;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Table, Failure> {
        Ok(Table { real: Leases::new(), reference: BTreeMap::new(), now: START_MS, planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, app: &mut Table, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match app.step(action) {
            Ok(()) => json!({"act": format!("{action:?}")}),
            Err((name, msg)) => json!({"act": format!("{action:?}"), "breach": {"name": name, "msg": msg}}),
        })
    }

    fn observe(&self, app: &Table, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({"now": app.now, "conns": app.real.conns().len()}))
    }
}

pub struct LeaseConnsTest;

impl Test for LeaseConnsTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "lease-conns".into(),
            description: Some("sim_core's device_lease table: force, observers, drop_conn and drop_where".into()),
            max_steps: Some(14),
            bug: Some(BUG.into()),
            hosts: vec!["table".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("table", LeaseConnsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for ms in [1_000, 1_500, 90_000] {
            c.push(Choice::exact(Act::Tick { ms }));
        }
        c.push(Choice::exact(Act::Sweep));
        for dev in 0..2u8 {
            c.push(Choice::exact(Act::Fill { dev }));
            for conn in 0..4u8 {
                c.push(Choice::exact(Act::Observe { dev, conn }).weight(2));
                c.push(Choice::exact(Act::Unobserve { dev, conn }));
            }
            for owner in 0..2u8 {
                c.push(Choice::exact(Act::Release { dev, owner }));
                for long in [false, true] {
                    c.push(Choice::exact(Act::Renew { dev, owner, long }));
                }
                for conn in 0..3u8 {
                    c.push(Choice::exact(Act::Force { dev, owner, conn, bound: true }));
                    for long in [false, true] {
                        c.push(Choice::exact(Act::Acquire { dev, owner, conn, bound: true, long }).weight(2));
                    }
                }
                c.push(Choice::exact(Act::Force { dev, owner, conn: 0, bound: false }));
                c.push(Choice::exact(Act::Acquire { dev, owner, conn: 0, bound: false, long: true }));
                for conn in [None, Some(0), Some(1)] {
                    c.push(Choice::exact(Act::Check { dev, owner: Some(owner), conn, mutating: true }));
                }
                c.push(Choice::exact(Act::Check { dev, owner: Some(owner), conn: None, mutating: false }));
            }
            for conn in [None, Some(0), Some(1), Some(2)] {
                c.push(Choice::exact(Act::Check { dev, owner: None, conn, mutating: true }));
            }
        }
        for conn in 0..4u8 {
            c.push(Choice::exact(Act::DropConn { conn }).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("table", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        let b = &reply["breach"];
        if let (Some(name), Some(msg)) = (b["name"].as_str(), b["msg"].as_str()) {
            return Err(Failure::assert(name.to_owned(), msg));
        }
        Ok(())
    }
}
