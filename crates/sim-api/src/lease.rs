//! `device_lease` (#2461) and the gate every mutating call on a device passes: who may change the
//! device, and in what order. The state machine is `sim_core::device_lease`; this is its one
//! process-wide table, the method that drives it, and [`admit`], which `methods::call` runs before
//! a mutating call.
//!
//! A lease only refuses other owners: with none held on a device nothing changes for any client.
//! A caller is the holder when it names the lease's `owner` on the call (every method takes
//! `owner`, as it takes `set`), or, on a socket connection, when it is the connection that took
//! the lease. Leases and observers live in the server process and end with it; a lease taken
//! without `persist` ends when its connection closes, and every lease ends at its ttl.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use serde_json::{Value, json};
use sim_core::device_lease::{self, Caller, ConnId, Holder, Leases};

use crate::device_queue::{self, Ticket};
use crate::methods::Session;
use crate::params::str_param;

pub const METHODS: &[&str] = &["device_lease"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

static LEASES: Mutex<Leases> = Mutex::new(Leases::new());

fn leases() -> MutexGuard<'static, Leases> {
    LEASES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Milliseconds on this process's monotonic clock.
fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    u64::try_from(START.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// A session's place in the lease table: a socket connection's identity, whose close ends the
/// leases and observations it holds. A session made with no connection (the CLI in-process, MCP,
/// the desktop) has none, and is the holder only by naming the `owner`.
#[derive(Default)]
pub(crate) struct Conn(Option<ConnId>);

impl Conn {
    /// Gives the session a connection identity: a socket connection's session, made by the server.
    pub(crate) fn bind(&mut self) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.0 = Some(NEXT.fetch_add(1, Ordering::Relaxed));
    }

    pub(crate) fn id(&self) -> Option<ConnId> {
        self.0
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            leases().drop_conn(id);
        }
    }
}

fn holder_json(h: &Holder, now: u64) -> Value {
    json!({"owner": h.owner, "expires_in_s": h.expires_ms.saturating_sub(now).div_ceil(1000), "persist": h.conn.is_none()})
}

/// The device a call names, as the lease table keys it: its resolved id.
fn key_of(s: &mut Session, p: &Value) -> Result<String, String> {
    crate::methods::resolve(s, p).map(|(_, id)| id)
}

/// `device_lease {device, action?(status), owner?, ttl_s?(60), persist?(false)}`.
pub fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let action = str_param(p, "action").unwrap_or("status");
    let owner = str_param(p, "owner").filter(|o| !o.is_empty());
    let need_owner = || owner.ok_or_else(|| format!("device_lease {action} needs `owner`: the name that holds the lease"));
    let ttl =
        || device_lease::ttl_ms(p.get("ttl_s").filter(|v| !v.is_null()).map(|v| v.as_f64().ok_or("ttl_s must be a number")).transpose()?);
    let conn = s.lease.id();
    // Without a connection of its own a lease can only end by ttl or release.
    let bound = if p.get("persist").and_then(Value::as_bool).unwrap_or(false) { None } else { conn };
    let device = key_of(s, p)?;
    let now = now_ms();
    let mut table = leases();
    let refused = |r: device_lease::Refusal| r.message(&device);
    match action {
        "status" => {
            let st = table.status(&device, now);
            Ok(
                json!({"device": device, "action": action, "held": st.holder.is_some(), "holder": st.holder.as_ref().map(|h| holder_json(h, now)),
                "observers": st.observers, "observing": false}),
            )
        }
        "acquire" => {
            let h = table.acquire(&device, need_owner()?, bound, ttl()?, now).map_err(refused)?;
            Ok(json!({"device": device, "action": action, "held": true, "holder": holder_json(&h, now)}))
        }
        "renew" => {
            let h = table.renew(&device, need_owner()?, ttl()?, now).map_err(refused)?;
            Ok(json!({"device": device, "action": action, "held": true, "holder": holder_json(&h, now)}))
        }
        "release" => {
            let released = table.release(&device, need_owner()?, now).map_err(refused)?;
            Ok(json!({"device": device, "action": action, "held": false, "released": released}))
        }
        "force" => {
            let (h, previous) = table.force(&device, need_owner()?, bound, ttl()?, now);
            Ok(json!({"device": device, "action": action, "held": true, "holder": holder_json(&h, now),
                "previous": previous.map(|p| holder_json(&p, now))}))
        }
        "observe" | "unobserve" => {
            let conn = conn.ok_or("observers attach to a socket connection (`simee serve`): this session has none")?;
            let observing = action == "observe";
            if observing {
                table.observe(&device, conn).map_err(refused)?;
            } else {
                table.unobserve(&device, conn);
            }
            let st = table.status(&device, now);
            Ok(
                json!({"device": device, "action": action, "held": st.holder.is_some(), "holder": st.holder.as_ref().map(|h| holder_json(h, now)),
                "observers": st.observers, "observing": observing}),
            )
        }
        other => Err(format!("unknown action `{other}`: acquire, renew, release, force, observe, unobserve or status")),
    }
}

/// Whether `method` takes the device it works on as its `device` parameter.
fn takes_device(method: &str) -> bool {
    let names_device =
        |params: &str| params.split(',').any(|w| w.trim().split(|c: char| !(c.is_alphanumeric() || c == '_')).next() == Some("device"));
    !matches!(method, "create" | "import") && crate::methods::METHODS.iter().any(|(m, params, _)| *m == method && names_device(params))
}

/// What a mutating call holds while it runs: its place in its device's queue.
pub(crate) struct Admitted(#[allow(dead_code)] Option<Ticket<'static>>);

/// The gate before a call: a read passes at once; a mutating call on a device (by its effect in
/// the catalog, an unclassified method counting as one) is refused when another owner holds the
/// device's lease, then waits its turn behind the earlier mutating calls on that device. The
/// returned value holds the turn until the call ends.
pub(crate) fn admit(s: &mut Session, method: &str, p: &Value) -> Result<Admitted, String> {
    let pass = Ok(Admitted(None));
    if is_method(method) || !takes_device(method) {
        return pass;
    }
    if crate::catalog::call_effect(method, p).is_some_and(crate::catalog::Effect::read_only) {
        return pass;
    }
    let named = str_param(p, "device").unwrap_or("booted");
    let leased = !leases().is_empty();
    // A resolved id keys the lease; the name as given keys the queue when nothing is leased, so a
    // call pays no lookup (`resolve` lists devices).
    let key = if leased { key_of(s, p).unwrap_or_else(|_| named.to_owned()) } else { named.to_owned() };
    let caller = Caller { conn: s.lease.id(), owner: str_param(p, "owner") };
    let check = |key: &str| leases().check(key, caller, true, now_ms()).map_err(|r| r.message(key));
    if leased {
        check(&key)?;
    }
    let ticket = device_queue::QUEUE.enter(&key, device_queue::MAX_WAIT)?;
    // The lease may have been taken while this call waited its turn.
    if !leases().is_empty() {
        check(&key)?;
    }
    Ok(Admitted(Some(ticket)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::methods::call;
    use std::time::Duration;

    /// A device id that resolves with no lookup (a simulator's UDID), one per test: the lease
    /// table is the process's, and tests run side by side.
    fn udid(n: u8) -> String {
        format!("00000000-0000-4000-8000-0000000000{n:02}")
    }

    fn lease(s: &mut Session, device: &str, action: &str, owner: &str) -> Result<Value, String> {
        call(s, "device_lease", &json!({"device": device, "action": action, "owner": owner, "ttl_s": 30}))
    }

    /// What a tap on `device` answers: the gate's refusal, or (with no simulator here) its own error.
    fn tap(s: &mut Session, device: &str, owner: Option<&str>) -> String {
        let mut p = json!({"device": device, "x": 1, "y": 1});
        if let Some(o) = owner {
            p["owner"] = json!(o);
        }
        call(s, "tap", &p).expect_err("no simulator on this host")
    }

    #[test]
    fn a_device_nobody_leased_refuses_no_one() {
        let d = udid(1);
        let mut s = Session::default();
        assert!(!tap(&mut s, &d, None).contains("device_owned_by_other"));
        let status = call(&mut s, "device_lease", &json!({"device": d})).expect("status");
        assert_eq!((status["held"].clone(), status["holder"].clone()), (json!(false), Value::Null));
    }

    #[test]
    fn a_lease_refuses_mutations_from_other_owners_and_naming_the_holder() {
        let d = udid(2);
        let (mut a, mut b) = (Session::default(), Session::default());
        let got = lease(&mut a, &d, "acquire", "alice").expect("acquire");
        assert_eq!((got["held"].clone(), got["holder"]["owner"].clone()), (json!(true), json!("alice")));
        // Another session, no owner, and another owner: refused with the holder's name.
        for owner in [None, Some("bob")] {
            let e = tap(&mut b, &d, owner);
            assert!(e.starts_with("device_owned_by_other:") && e.contains("`alice`") && e.contains("expires in"), "{e}");
        }
        // The holder, by owner, and reads, pass the gate.
        assert!(!tap(&mut b, &d, Some("alice")).contains("device_owned_by_other"));
        let e = call(&mut b, "info", &json!({"device": d})).expect_err("no simulator on this host");
        assert!(!e.contains("device_owned_by_other"), "{e}");
        // Another owner can't take it, can't release or renew it, and can read its status.
        assert!(lease(&mut b, &d, "acquire", "bob").expect_err("held").contains("`alice`"));
        assert!(lease(&mut b, &d, "release", "bob").expect_err("not bob's").starts_with("device_owned_by_other"));
        assert!(lease(&mut b, &d, "renew", "bob").is_err());
        let status = call(&mut b, "device_lease", &json!({"device": d})).expect("status");
        assert_eq!(status["holder"]["owner"], "alice");
        // Released, it refuses nobody.
        assert_eq!(lease(&mut a, &d, "release", "alice").expect("release")["released"], true);
        assert!(!tap(&mut b, &d, None).contains("device_owned_by_other"));
    }

    #[test]
    fn force_takes_the_device_over() {
        let d = udid(3);
        let (mut a, mut b) = (Session::default(), Session::default());
        lease(&mut a, &d, "acquire", "alice").expect("acquire");
        let forced = lease(&mut b, &d, "force", "bob").expect("force");
        assert_eq!((forced["holder"]["owner"].clone(), forced["previous"]["owner"].clone()), (json!("bob"), json!("alice")));
        assert!(tap(&mut a, &d, Some("alice")).starts_with("device_owned_by_other:"));
        assert!(!tap(&mut b, &d, Some("bob")).contains("device_owned_by_other"));
        lease(&mut b, &d, "release", "bob").expect("release");
    }

    #[test]
    fn a_lease_ends_at_its_ttl() {
        let d = udid(4);
        let (mut a, mut b) = (Session::default(), Session::default());
        call(&mut a, "device_lease", &json!({"device": d, "action": "acquire", "owner": "alice", "ttl_s": 0.05})).expect("acquire");
        assert!(tap(&mut b, &d, None).starts_with("device_owned_by_other:"));
        std::thread::sleep(Duration::from_millis(120));
        assert!(!tap(&mut b, &d, None).contains("device_owned_by_other"));
        assert_eq!(call(&mut b, "device_lease", &json!({"device": d})).expect("status")["held"], false);
    }

    #[test]
    fn parameters_are_checked() {
        let d = udid(5);
        let mut s = Session::default();
        assert!(call(&mut s, "device_lease", &json!({"device": d, "action": "acquire"})).expect_err("owner").contains("needs `owner`"));
        assert!(
            call(&mut s, "device_lease", &json!({"device": d, "action": "grab", "owner": "a"}))
                .expect_err("action")
                .contains("unknown action")
        );
        assert!(call(&mut s, "device_lease", &json!({"device": d, "action": "acquire", "owner": "a", "ttl_s": 0})).is_err());
        assert!(call(&mut s, "device_lease", &json!({"device": d, "action": "acquire", "owner": "a", "ttl_s": 99999})).is_err());
        // Observers need a connection of their own.
        assert!(
            call(&mut s, "device_lease", &json!({"device": d, "action": "observe"}))
                .expect_err("no connection")
                .contains("socket connection")
        );
    }

    #[test]
    fn a_method_without_a_device_is_never_gated() {
        assert!(!takes_device("farm_ceiling") && !takes_device("create") && !takes_device("devices"));
        assert!(takes_device("tap") && takes_device("boot") && takes_device("device_lease"));
    }

    /// A mutating call holds its device's turn until it ends; a call it makes itself passes, one
    /// from elsewhere waits, and a read never does.
    #[test]
    fn a_mutating_call_holds_its_devices_turn() {
        let d = udid(8);
        let p = json!({"device": d, "x": 1, "y": 1});
        let mut s = Session::default();
        let outer = admit(&mut s, "tap", &p).expect("first");
        // A call made from inside it (the same thread) passes; so does a read, anywhere.
        let inner = admit(&mut s, "tap", &p).expect("re-entrant");
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut other = Session::default();
                    drop(admit(&mut other, "info", &json!({"device": d})).expect("a read doesn't wait"));
                    let waiting = device_queue::QUEUE.enter(&d, Duration::from_millis(50)).map(drop);
                    assert!(waiting.expect_err("held by the first call").starts_with("device_busy"));
                })
                .join()
                .expect("thread");
        });
        drop((inner, outer));
        drop(admit(&mut s, "tap", &p).expect("free again"));
    }

    /// Two clients of one server, over its socket: the lease of one connection refuses the other,
    /// an observer reads but doesn't mutate, naming the owner acts as the holder, and the
    /// holder's closing the connection frees the device.
    #[test]
    fn two_clients_of_one_server_share_one_lease_table() {
        let d = udid(6);
        let path = crate::transport::test_endpoint(&format!("simee-lease-test-{}.sock", std::process::id()));
        crate::serve_in_background(path.clone()).expect("bind");
        let mut a = crate::Client::connect(&path).expect("a");
        let mut b = crate::Client::connect(&path).expect("b");
        a.call("device_lease", &json!({"device": d, "action": "acquire", "owner": "alice"})).expect("acquire");
        // The holder's own connection needs no owner; the other is refused naming the holder.
        let mine = a.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("no simulator");
        assert!(!mine.contains("device_owned_by_other"), "{mine}");
        let theirs = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("refused");
        assert!(theirs.starts_with("device_owned_by_other:") && theirs.contains("`alice`"), "{theirs}");
        // A read from the other client passes; an observer's mutation says it's read-only.
        let read = b.call("info", &json!({"device": d})).expect_err("no simulator");
        assert!(!read.contains("device_owned_by_other"), "{read}");
        let seen = b.call("device_lease", &json!({"device": d, "action": "observe"})).expect("observe");
        assert_eq!((seen["observers"].clone(), seen["observing"].clone()), (json!(1), json!(true)));
        let observed = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("read only");
        assert!(observed.starts_with("device_observer_read_only:"), "{observed}");
        let by_name = b.call("tap", &json!({"device": d, "x": 1, "y": 1, "owner": "alice"})).expect_err("no simulator");
        assert!(!by_name.contains("device_owned_by_other") && !by_name.contains("read_only"), "{by_name}");
        // The holder's connection closing ends its lease.
        drop(a);
        let mut freed = String::new();
        for _ in 0..200 {
            freed = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("no simulator");
            if !freed.starts_with("device_") {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(!freed.starts_with("device_"), "the closed connection's lease still held: {freed}");
        drop(b);
        std::fs::remove_file(path).ok();
    }

    /// A lease taken with `persist` outlives its connection, until its ttl or a release.
    #[test]
    fn a_persistent_lease_outlives_its_connection() {
        let d = udid(7);
        let path = crate::transport::test_endpoint(&format!("simee-lease-persist-{}.sock", std::process::id()));
        crate::serve_in_background(path.clone()).expect("bind");
        {
            let mut a = crate::Client::connect(&path).expect("a");
            a.call("device_lease", &json!({"device": d, "action": "acquire", "owner": "ci", "persist": true})).expect("acquire");
        }
        std::thread::sleep(Duration::from_millis(200));
        let mut b = crate::Client::connect(&path).expect("b");
        let e = b.call("tap", &json!({"device": d, "x": 1, "y": 1})).expect_err("refused");
        assert!(e.starts_with("device_owned_by_other:") && e.contains("`ci`"), "{e}");
        b.call("device_lease", &json!({"device": d, "action": "release", "owner": "ci"})).expect("release");
        std::fs::remove_file(path).ok();
    }
}
