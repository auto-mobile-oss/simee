//! Device leases (#2461): who may mutate a device. A lease gives one owner exclusive control for a
//! ttl; other callers' mutating calls are refused naming the holder, their reads still work, and a
//! caller can attach as a read-only observer. With no lease held nothing is refused: a lease only
//! refuses other owners. Pure state with an injected clock (milliseconds since any fixed start), so
//! expiry, renewal and takeover are tested without sleeping; `sim-api`'s dispatcher keeps one
//! [`Leases`] per server process and asks [`Leases::check`] before each call on a leased device.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The ttl a lease gets when the call gives none.
pub const DEFAULT_TTL_MS: u64 = 60_000;
/// The longest ttl a lease may ask for.
pub const MAX_TTL_MS: u64 = 3_600_000;
/// The most observers one device has attached.
pub const MAX_OBSERVERS: usize = 32;

/// A connection (one socket client, one MCP worker): a lease taken without `persist` ends with it.
pub type ConnId = u64;

/// The process a connection belongs to: the high half of its id. Leases shared between processes
/// (`device_lease_store`) name a connection by process and number, so two processes' first
/// connections differ.
pub const fn conn_process(conn: ConnId) -> u32 {
    (conn >> 32) as u32
}

/// The id of connection `n` of the process `process`.
pub const fn conn_id(process: u32, n: u32) -> ConnId {
    ((process as u64) << 32) | n as u64
}

/// Who is calling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller<'a> {
    /// The socket connection the call arrived on; `None` for a caller with no connection of its
    /// own (the CLI in-process, MCP), which is the holder only by naming the `owner`.
    pub conn: Option<ConnId>,
    /// The `owner` the call names, which acts as that owner whatever connection it arrives on.
    pub owner: Option<&'a str>,
}

/// The holder of a lease.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub owner: String,
    /// The connection whose close ends the lease; `None`: only the ttl or a release does.
    pub conn: Option<ConnId>,
    pub expires_ms: u64,
}

/// Why a call was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Another owner holds the device.
    Owned { holder: String, expires_in_ms: u64 },
    /// The caller is an observer of a leased device and may only read.
    Observer { holder: String, expires_in_ms: u64 },
    /// Renewing or releasing a lease the caller does not hold.
    NotHolder { holder: String, expires_in_ms: u64 },
    /// Renewing a lease nobody holds (it expired or was never taken).
    NoLease,
    /// The device has [`MAX_OBSERVERS`] attached.
    TooManyObservers,
}

impl Refusal {
    /// The error text of the refusal on `device`: its first word is the stable code.
    pub fn message(&self, device: &str) -> String {
        match self {
            Refusal::Owned { holder, expires_in_ms } => format!(
                "device_owned_by_other: {device} is leased by `{holder}` (expires in {}s); wait for it to end, or take it over with \
                 `simee device-lease <device> force` (API: `device_lease` with action `force`)",
                expires_in_ms.div_ceil(1000)
            ),
            Refusal::Observer { holder, expires_in_ms } => format!(
                "device_observer_read_only: {device} is leased by `{holder}` (expires in {}s) and this client is an observer: \
                 reads only",
                expires_in_ms.div_ceil(1000)
            ),
            Refusal::NotHolder { holder, expires_in_ms } => format!(
                "device_owned_by_other: {device} is leased by `{holder}` (expires in {}s), not by this owner",
                expires_in_ms.div_ceil(1000)
            ),
            Refusal::NoLease => format!("device_not_leased: nobody holds a lease on {device} (it expired or was never taken)"),
            Refusal::TooManyObservers => format!("device_observers_full: {device} has {MAX_OBSERVERS} observers already"),
        }
    }
}

/// The state of one device's lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub holder: Option<Holder>,
    pub observers: usize,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    holder: Option<Holder>,
    observers: BTreeSet<ConnId>,
}

/// Every device's lease, by device id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leases {
    devices: BTreeMap<String, Entry>,
}

impl Default for Leases {
    fn default() -> Leases {
        Leases::new()
    }
}

/// A ttl in milliseconds from `ttl_s` (seconds; none: [`DEFAULT_TTL_MS`]), or why it is not one.
pub fn ttl_ms(ttl_s: Option<f64>) -> Result<u64, String> {
    let Some(s) = ttl_s else { return Ok(DEFAULT_TTL_MS) };
    if !s.is_finite() || s <= 0.0 || s * 1000.0 > MAX_TTL_MS as f64 {
        return Err(format!("ttl_s must be above 0 and at most {}", MAX_TTL_MS / 1000));
    }
    Ok((s * 1000.0).ceil() as u64)
}

impl Leases {
    /// No leases.
    pub const fn new() -> Leases {
        Leases { devices: BTreeMap::new() }
    }

    /// Whether no device has a lease or an observer (an expired lease not yet swept counts).
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// How many devices have a holder whose lease hasn't expired.
    pub fn active(&self, now: u64) -> usize {
        self.devices.values().filter(|e| e.holder.as_ref().is_some_and(|h| h.expires_ms > now)).count()
    }

    /// Every device whose lease hasn't expired, with its holder.
    pub fn holders(&self, now: u64) -> BTreeMap<String, Holder> {
        self.devices.iter().filter_map(|(d, e)| Some((d.clone(), e.holder.clone().filter(|h| h.expires_ms > now)?))).collect()
    }

    /// Drops every expired holder, and the entries left with no holder and no observer, so a
    /// stale lease stops costing every call a device lookup.
    pub fn sweep(&mut self, now: u64) {
        for e in self.devices.values_mut() {
            if e.holder.as_ref().is_some_and(|h| h.expires_ms <= now) {
                e.holder = None;
            }
        }
        self.devices.retain(|_, e| e.holder.is_some() || !e.observers.is_empty());
    }

    /// The entry of `device` with an expired holder dropped.
    fn live(&mut self, device: &str, now: u64) -> Option<&mut Entry> {
        let entry = self.devices.get_mut(device)?;
        if entry.holder.as_ref().is_some_and(|h| h.expires_ms <= now) {
            entry.holder = None;
        }
        Some(entry)
    }

    fn tidy(&mut self, device: &str) {
        if self.devices.get(device).is_some_and(|e| e.holder.is_none() && e.observers.is_empty()) {
            self.devices.remove(device);
        }
    }

    fn held_by(holder: &Holder, caller: Caller<'_>) -> bool {
        caller.owner == Some(holder.owner.as_str()) || (holder.conn.is_some() && holder.conn == caller.conn)
    }

    fn remaining(h: &Holder, now: u64) -> u64 {
        h.expires_ms.saturating_sub(now)
    }

    /// Takes the lease for `owner`: refused while another owner holds it; the holder asking again
    /// renews (and rebinds the connection). `conn` is `None` for a lease that outlives the connection.
    pub fn acquire(&mut self, device: &str, owner: &str, conn: Option<ConnId>, ttl_ms: u64, now: u64) -> Result<Holder, Refusal> {
        self.live(device, now);
        let entry = self.devices.entry(device.to_owned()).or_default();
        if let Some(h) = &entry.holder
            && h.owner != owner
        {
            return Err(Refusal::Owned { holder: h.owner.clone(), expires_in_ms: Self::remaining(h, now) });
        }
        let holder = Holder { owner: owner.to_owned(), conn, expires_ms: now.saturating_add(ttl_ms) };
        entry.holder = Some(holder.clone());
        Ok(holder)
    }

    /// Extends the holder's lease to `ttl_ms` from now.
    pub fn renew(&mut self, device: &str, owner: &str, ttl_ms: u64, now: u64) -> Result<Holder, Refusal> {
        let holder = self.live(device, now).and_then(|e| e.holder.as_mut()).ok_or(Refusal::NoLease)?;
        if holder.owner != owner {
            return Err(Refusal::NotHolder { holder: holder.owner.clone(), expires_in_ms: Self::remaining(holder, now) });
        }
        holder.expires_ms = now.saturating_add(ttl_ms);
        Ok(holder.clone())
    }

    /// Gives the lease up; `Ok(false)` when nobody held it.
    pub fn release(&mut self, device: &str, owner: &str, now: u64) -> Result<bool, Refusal> {
        let Some(entry) = self.live(device, now) else { return Ok(false) };
        match &entry.holder {
            Some(h) if h.owner != owner => {
                return Err(Refusal::NotHolder { holder: h.owner.clone(), expires_in_ms: Self::remaining(h, now) });
            }
            Some(_) => entry.holder = None,
            None => return Ok(false),
        }
        self.tidy(device);
        Ok(true)
    }

    /// Takes the lease from whoever holds it; returns the holder it replaced.
    pub fn force(&mut self, device: &str, owner: &str, conn: Option<ConnId>, ttl_ms: u64, now: u64) -> (Holder, Option<Holder>) {
        self.live(device, now);
        let entry = self.devices.entry(device.to_owned()).or_default();
        let holder = Holder { owner: owner.to_owned(), conn, expires_ms: now.saturating_add(ttl_ms) };
        let previous = entry.holder.replace(holder.clone());
        (holder, previous)
    }

    /// Attaches `conn` as a read-only observer of the device.
    pub fn observe(&mut self, device: &str, conn: ConnId) -> Result<(), Refusal> {
        let entry = self.devices.entry(device.to_owned()).or_default();
        if !entry.observers.contains(&conn) && entry.observers.len() >= MAX_OBSERVERS {
            return Err(Refusal::TooManyObservers);
        }
        entry.observers.insert(conn);
        Ok(())
    }

    /// Detaches an observer; whether it was attached.
    pub fn unobserve(&mut self, device: &str, conn: ConnId) -> bool {
        let was = self.devices.get_mut(device).is_some_and(|e| e.observers.remove(&conn));
        self.tidy(device);
        was
    }

    /// The device's lease and observers.
    pub fn status(&mut self, device: &str, now: u64) -> Status {
        let status = self.live(device, now).map(|e| Status { holder: e.holder.clone(), observers: e.observers.len() });
        self.tidy(device);
        status.unwrap_or(Status { holder: None, observers: 0 })
    }

    /// Ends what the connections `dead` names held (a process that exited without closing them):
    /// their leases and observations, as [`Leases::drop_conn`] does for one. Returns the devices
    /// whose lease ended.
    pub fn drop_where(&mut self, mut dead: impl FnMut(ConnId) -> bool) -> Vec<String> {
        let mut ended = Vec::new();
        for (device, entry) in &mut self.devices {
            entry.observers.retain(|c| !dead(*c));
            if entry.holder.as_ref().is_some_and(|h| h.conn.is_some_and(&mut dead)) {
                entry.holder = None;
                ended.push(device.clone());
            }
        }
        self.devices.retain(|_, e| e.holder.is_some() || !e.observers.is_empty());
        ended
    }

    /// Every connection a holder or an observer names.
    pub fn conns(&self) -> BTreeSet<ConnId> {
        self.devices.values().flat_map(|e| e.holder.iter().filter_map(|h| h.conn).chain(e.observers.iter().copied())).collect()
    }

    /// Ends what a closed connection held: its leases (those bound to it) and observations.
    /// Returns the devices whose lease ended.
    pub fn drop_conn(&mut self, conn: ConnId) -> Vec<String> {
        let mut ended = Vec::new();
        for (device, entry) in &mut self.devices {
            entry.observers.remove(&conn);
            if entry.holder.as_ref().is_some_and(|h| h.conn == Some(conn)) {
                entry.holder = None;
                ended.push(device.clone());
            }
        }
        self.devices.retain(|_, e| e.holder.is_some() || !e.observers.is_empty());
        ended
    }

    /// Whether `caller` may make a call on `device`: reads always, a mutation unless another owner
    /// holds a live lease. No lease: always.
    pub fn check(&mut self, device: &str, caller: Caller<'_>, mutating: bool, now: u64) -> Result<(), Refusal> {
        if !mutating {
            return Ok(());
        }
        let Some(entry) = self.live(device, now) else { return Ok(()) };
        let Some(h) = &entry.holder else { return Ok(()) };
        if Self::held_by(h, caller) {
            return Ok(());
        }
        let (holder, expires_in_ms) = (h.owner.clone(), Self::remaining(h, now));
        if caller.conn.is_some_and(|c| entry.observers.contains(&c)) {
            Err(Refusal::Observer { holder, expires_in_ms })
        } else {
            Err(Refusal::Owned { holder, expires_in_ms })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "dev-1";

    fn caller(conn: ConnId, owner: Option<&str>) -> Caller<'_> {
        Caller { conn: Some(conn), owner }
    }

    #[test]
    fn no_lease_refuses_nobody() {
        let mut l = Leases::default();
        assert_eq!(l.check(D, caller(1, None), true, 0), Ok(()));
        assert_eq!(l.status(D, 0), Status { holder: None, observers: 0 });
    }

    #[test]
    fn holders_are_the_leases_that_have_not_expired() {
        let mut l = Leases::default();
        l.acquire("a", "alice", None, 1_000, 0).expect("a");
        l.acquire("b", "bob", Some(7), 5_000, 0).expect("b");
        l.observe("c", 9).expect("an observer is no holder");
        let at = |l: &Leases, now| l.holders(now).into_iter().map(|(d, h)| format!("{d}={}", h.owner)).collect::<Vec<_>>();
        assert_eq!(at(&l, 10), ["a=alice", "b=bob"]);
        assert_eq!(at(&l, 1_000), ["b=bob"]);
    }

    #[test]
    fn a_lease_refuses_other_owners_mutations_and_names_the_holder() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 10_000, 0).expect("acquire");
        assert_eq!(l.check(D, caller(1, None), true, 1), Ok(()));
        assert_eq!(l.check(D, caller(2, Some("alice")), true, 1), Ok(()));
        let refused = l.check(D, caller(2, None), true, 1_000).expect_err("refused");
        assert_eq!(refused, Refusal::Owned { holder: "alice".into(), expires_in_ms: 9_000 });
        assert!(refused.message(D).starts_with("device_owned_by_other: dev-1 is leased by `alice` (expires in 9s)"));
        assert_eq!(l.check(D, caller(2, Some("bob")), true, 1), Err(Refusal::Owned { holder: "alice".into(), expires_in_ms: 9_999 }));
        // Reads are never refused.
        assert_eq!(l.check(D, caller(2, None), false, 1), Ok(()));
        // A caller with no connection is the holder only by naming it.
        assert!(l.check(D, Caller { conn: None, owner: None }, true, 1).is_err());
        assert_eq!(l.check(D, Caller { conn: None, owner: Some("alice") }, true, 1), Ok(()));
        // Another device is untouched.
        assert_eq!(l.check("dev-2", caller(2, None), true, 1), Ok(()));
    }

    #[test]
    fn a_lease_expires_at_its_ttl() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 1_000, 0).expect("acquire");
        assert!(l.check(D, caller(2, None), true, 999).is_err());
        assert_eq!(l.check(D, caller(2, None), true, 1_000), Ok(()));
        assert_eq!(l.status(D, 1_000).holder, None);
        // Another owner may take it now.
        l.acquire(D, "bob", Some(2), 1_000, 1_000).expect("bob");
    }

    #[test]
    fn renew_extends_from_now_and_only_for_the_holder() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 1_000, 0).expect("acquire");
        let h = l.renew(D, "alice", 5_000, 900).expect("renew");
        assert_eq!(h.expires_ms, 5_900);
        assert!(l.check(D, caller(2, None), true, 5_000).is_err());
        assert_eq!(l.renew(D, "bob", 1_000, 1_000), Err(Refusal::NotHolder { holder: "alice".into(), expires_in_ms: 4_900 }));
        // An expired lease can't be renewed: it must be taken again.
        assert_eq!(l.renew(D, "alice", 1_000, 6_000), Err(Refusal::NoLease));
        assert_eq!(l.renew("other", "alice", 1_000, 0), Err(Refusal::NoLease));
    }

    #[test]
    fn acquiring_again_as_the_holder_renews_and_as_another_is_refused() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 1_000, 0).expect("acquire");
        let again = l.acquire(D, "alice", Some(2), 3_000, 500).expect("again");
        assert_eq!((again.conn, again.expires_ms), (Some(2), 3_500));
        assert_eq!(l.acquire(D, "bob", Some(3), 1_000, 600), Err(Refusal::Owned { holder: "alice".into(), expires_in_ms: 2_900 }));
    }

    #[test]
    fn release_frees_the_device_for_the_holder_only() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 10_000, 0).expect("acquire");
        assert!(matches!(l.release(D, "bob", 1), Err(Refusal::NotHolder { .. })));
        assert_eq!(l.release(D, "alice", 1), Ok(true));
        assert_eq!(l.release(D, "alice", 1), Ok(false));
        assert_eq!(l.check(D, caller(2, None), true, 1), Ok(()));
    }

    #[test]
    fn force_takes_over_and_reports_the_previous_holder() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 10_000, 0).expect("acquire");
        let (now_held, previous) = l.force(D, "bob", Some(2), 10_000, 5);
        assert_eq!(now_held.owner, "bob");
        assert_eq!(previous.map(|h| h.owner), Some("alice".to_owned()));
        assert!(l.check(D, caller(1, Some("alice")), true, 6).is_err());
        assert_eq!(l.check(D, caller(2, None), true, 6), Ok(()));
        // Forcing a free device just takes it.
        let (_, none) = l.force("dev-2", "bob", None, 1_000, 0);
        assert_eq!(none, None);
    }

    #[test]
    fn a_closed_connection_ends_its_lease_but_not_a_persistent_one() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 10_000, 0).expect("acquire");
        l.acquire("dev-2", "alice", None, 10_000, 0).expect("persistent");
        assert_eq!(l.drop_conn(1), vec![D.to_owned()]);
        assert_eq!(l.check(D, caller(2, None), true, 1), Ok(()));
        assert!(l.check("dev-2", caller(2, None), true, 1).is_err());
        assert!(l.drop_conn(1).is_empty());
    }

    #[test]
    fn observers_read_but_do_not_mutate_a_leased_device() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(1), 10_000, 0).expect("acquire");
        l.observe(D, 7).expect("observe");
        assert_eq!(l.status(D, 0).observers, 1);
        assert_eq!(l.check(D, caller(7, None), false, 1), Ok(()));
        assert!(matches!(l.check(D, caller(7, None), true, 1), Err(Refusal::Observer { .. })));
        assert!(l.check(D, caller(7, None), true, 1).expect_err("observer").message(D).starts_with("device_observer_read_only"));
        // An unleased device doesn't refuse an observer.
        l.release(D, "alice", 2).expect("release");
        assert_eq!(l.check(D, caller(7, None), true, 3), Ok(()));
        // Dropping the connection detaches it.
        l.drop_conn(7);
        assert_eq!(l.status(D, 3).observers, 0);
        assert!(!l.unobserve(D, 7));
    }

    #[test]
    fn observers_are_bounded() {
        let mut l = Leases::default();
        for c in 0..MAX_OBSERVERS as u64 {
            l.observe(D, c).expect("observe");
        }
        assert_eq!(l.observe(D, 99), Err(Refusal::TooManyObservers));
        assert_eq!(l.observe(D, 0), Ok(()));
        assert!(l.unobserve(D, 0));
        assert_eq!(l.observe(D, 99), Ok(()));
    }

    #[test]
    fn ttls_are_bounded() {
        assert_eq!(ttl_ms(None), Ok(DEFAULT_TTL_MS));
        assert_eq!(ttl_ms(Some(1.5)), Ok(1_500));
        assert!(ttl_ms(Some(0.0)).is_err() && ttl_ms(Some(-1.0)).is_err() && ttl_ms(Some(f64::NAN)).is_err());
        assert!(ttl_ms(Some(3601.0)).is_err());
        assert_eq!(ttl_ms(Some(3600.0)), Ok(MAX_TTL_MS));
    }

    #[test]
    fn sweep_drops_expired_leases_and_keeps_live_ones_and_observers() {
        let mut l = Leases::new();
        l.acquire("old", "a", None, 10, 0).expect("acquire");
        l.acquire("live", "a", None, 1000, 0).expect("acquire");
        l.acquire("watched", "a", None, 10, 0).expect("acquire");
        l.observe("watched", 7).expect("observe");
        l.sweep(500);
        assert_eq!(l.status("old", 500).holder, None);
        assert!(l.status("live", 500).holder.is_some());
        assert_eq!((l.status("watched", 500).holder, l.status("watched", 500).observers), (None, 1));
        l.unobserve("watched", 7);
        l.sweep(500);
        l.sweep(2000);
        assert!(l.is_empty());
    }

    #[test]
    fn dead_connections_lose_their_leases_and_observations() {
        let mut l = Leases::default();
        let (live, dead) = (conn_id(1, 1), conn_id(2, 1));
        l.acquire("a", "alice", Some(dead), 10_000, 0).expect("a");
        l.acquire("b", "bob", Some(live), 10_000, 0).expect("b");
        l.acquire("c", "carol", None, 10_000, 0).expect("persisting");
        l.observe("b", dead).expect("observe");
        assert_eq!(l.conns(), [live, dead].into());
        assert_eq!(l.drop_where(|c| conn_process(c) == 2), vec!["a".to_owned()]);
        assert_eq!(l.status("a", 1).holder, None);
        assert_eq!(l.status("b", 1).observers, 0);
        assert_eq!(l.status("b", 1).holder.map(|h| h.owner), Some("bob".into()));
        assert_eq!(l.status("c", 1).holder.map(|h| h.owner), Some("carol".into()), "a lease with no connection lasts to its ttl");
        assert_eq!(conn_process(conn_id(7, 9)), 7);
    }

    #[test]
    fn the_table_round_trips_through_json() {
        let mut l = Leases::default();
        l.acquire(D, "alice", Some(conn_id(3, 4)), 10_000, 5).expect("acquire");
        l.observe(D, conn_id(5, 1)).expect("observe");
        let back: Leases = serde_json::from_str(&serde_json::to_string(&l).expect("write")).expect("read");
        assert_eq!(back, l);
    }
}
