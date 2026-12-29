//! `device_lease` (#2461) and the gate every mutating call on a device passes: who may change the
//! device, and in what order. The state machine is `sim_core::device_lease`; this is its one
//! process-wide table, the method that drives it, and [`admit`], which `methods::call` runs before
//! a mutating call.
//!
//! A lease only refuses other owners: with none held on a device nothing changes for any client.
//! A caller is the holder when it names the lease's `owner` on the call (every method takes
//! `owner`, as it takes `set`), or, on a socket connection, when it is the connection that took
//! the lease. A lease taken without `persist` ends when its connection closes (or its process
//! exits), and every lease ends at its ttl.
//!
//! The table is shared by every simee process of the user (#3334): `<state dir>/leases/` holds it
//! under a file lock (`sim_core::device_lease_store`), so a desktop, a `simee serve`, the CLI and an
//! in-process MCP server agree. With no state directory, or when the file can't be used, a process
//! keeps a table of its own and says nothing: a lease is advisory. With no lease held, a gated call
//! costs one `stat`.

use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::{Value, json};
use sim_core::device_lease::{self, Caller, ConnId, Holder, Leases};
use sim_core::device_lease_store::{Store, UpdateError, now_ms};

use crate::device_queue::{self, Ticket};
use crate::methods::Session;
use crate::params::str_param;

pub const METHODS: &[&str] = &["device_lease"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The table this process keeps when the shared one can't be used.
static LOCAL: Mutex<Leases> = Mutex::new(Leases::new());

#[cfg(not(test))]
fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    STORE.get_or_init(|| crate::state_dir().map(|d| Store::new(d.join("leases")))).as_ref()
}

#[cfg(test)]
thread_local! {
    /// The shared table a test's thread uses; none: the process's own, so a test never touches the
    /// user's state.
    static TEST_STORE: std::cell::Cell<Option<&'static Store>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn store() -> Option<&'static Store> {
    TEST_STORE.with(std::cell::Cell::get)
}

/// Runs `f` on the lease table: the shared one, or this process's own when that can't be read.
/// When `f` ran but the shared table couldn't take its result, that is an error: another process
/// wouldn't see the change, so it is never reported as made.
fn with_table<T>(f: impl FnOnce(&mut Leases) -> T) -> Result<T, String> {
    let mut f = Some(f);
    if let Some(store) = store() {
        match store.update(|t| f.take().expect("runs once")(t)) {
            Ok(v) => return Ok(v),
            Err(UpdateError::Unwritten(e)) => return Err(format!("lease_table_unavailable: {}: {e}", store.dir().display())),
            Err(UpdateError::Unavailable(_)) => {}
        }
    }
    let f = f.expect("the shared table failed before f ran");
    Ok(f(&mut LOCAL.lock().unwrap_or_else(|e| e.into_inner())))
}

/// Whether no lease can be held, as far as the cheapest look says (one `stat` of the shared table).
fn vacant() -> bool {
    match store() {
        Some(s) => s.is_vacant(),
        None => LOCAL.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
    }
}

/// How many devices are leased now.
pub(crate) fn active() -> Result<usize, String> {
    if vacant() { Ok(0) } else { with_table(|t| t.active(sim_core::device_lease_store::now_ms())) }
}

/// A session's place in the lease table: a socket connection's identity, whose close ends the
/// leases and observations it holds. A session made with no connection (the CLI in-process, MCP,
/// the desktop) has none, and is the holder only by naming the `owner`.
#[derive(Default)]
pub(crate) struct Conn(Option<ConnId>);

impl Conn {
    /// Gives the session a connection identity: a socket connection's session, made by the server.
    pub(crate) fn bind(&mut self) {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        // Registered before the connection can be in the table: a process that never binds one
        // (the CLI, an MCP call) leaves no liveness file. When it can't register, the session stays
        // unbound, holding by `owner` only: it never claims a lease other processes would drop.
        if store().is_some_and(|s| s.register().is_err()) {
            return;
        }
        self.0 = Some(sim_core::device_lease_store::connection(NEXT.fetch_add(1, Ordering::Relaxed)));
    }

    pub(crate) fn id(&self) -> Option<ConnId> {
        self.0
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(id) = self.0
            && !vacant()
        {
            let _ = with_table(|t| t.drop_conn(id));
        }
    }
}

fn holder_json(h: &Holder, now: u64) -> Value {
    json!({"owner": h.owner, "expires_in_s": h.expires_ms.saturating_sub(now).div_ceil(1000), "persist": h.conn.is_none()})
}

/// The device a call names, as the lease table and the queue key it: its resolved id. `resolve`
/// hands an iOS query back as written, so a simulator's name or `booted` is looked up here (a
/// UDID is not: it keys itself, lowercased).
fn key_of(s: &mut Session, p: &Value) -> Result<String, String> {
    let (platform, id) = crate::methods::resolve(s, p)?;
    if platform != sim_core::platform::Platform::Ios {
        return Ok(id);
    }
    if sim_core::device::is_udid(&id) {
        return Ok(id.to_ascii_lowercase());
    }
    crate::methods::pick_simulator(&simulators(s)?, &id).map(|u| u.to_ascii_lowercase())
}

#[cfg(not(test))]
fn simulators(s: &mut Session) -> Result<Vec<sim_core::device::DeviceInfo>, String> {
    crate::ios::selection_infos(&mut s.ios)
}

#[cfg(test)]
thread_local! {
    /// The simulators a test's thread has (there is no simulator service on Linux).
    static SIMULATORS: std::cell::RefCell<Vec<sim_core::device::DeviceInfo>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn simulators(_: &mut Session) -> Result<Vec<sim_core::device::DeviceInfo>, String> {
    Ok(SIMULATORS.with(|s| s.borrow().clone()))
}

/// The key a lease on the device `p` names has (#2463: what `awake` records priors under).
pub(crate) fn device_key(s: &mut Session, p: &Value) -> Result<String, String> {
    key_of(s, p)
}

/// The owner holding the lease on `device` (a key from [`device_key`]) now.
pub(crate) fn holder(device: &str) -> Option<String> {
    if vacant() {
        return None;
    }
    with_table(|t| t.status(device, now_ms()).holder.map(|h| h.owner)).ok().flatten()
}

/// Every lease held now, from one read of the table: what a list of devices shows.
pub(crate) struct Held {
    /// `None`: the table can't be read.
    by_device: Option<BTreeMap<String, Holder>>,
    now: u64,
}

pub(crate) fn all_held() -> Held {
    let now = now_ms();
    Held { by_device: if vacant() { Some(BTreeMap::new()) } else { with_table(|t| t.holders(now)).ok() }, now }
}

#[cfg(test)]
impl Held {
    /// A table in which each device has the owner beside it.
    pub(crate) fn of(rows: &[(&str, &str)]) -> Held {
        let holder = |owner: &str| Holder { owner: owner.to_owned(), conn: None, expires_ms: u64::MAX };
        Held { by_device: Some(rows.iter().map(|(d, o)| ((*d).to_owned(), holder(o))).collect()), now: 0 }
    }

    pub(crate) fn unreadable() -> Held {
        Held { by_device: None, now: 0 }
    }
}

impl Held {
    /// The holder of the device a row of `platform` calls `id`.
    fn holder(&self, platform: &Value, id: &str) -> Option<&Holder> {
        let by_device = self.by_device.as_ref()?;
        if platform == "ios" { by_device.get(&id.to_ascii_lowercase()) } else { by_device.get(id) }
    }

    /// Who holds it: `None` when nobody does, an error when the table can't be read.
    pub(crate) fn owner(&self, platform: &Value, id: &str) -> Result<Option<&str>, ()> {
        if self.by_device.is_none() { Err(()) } else { Ok(self.holder(platform, id).map(|h| h.owner.as_str())) }
    }

    /// Whether anyone holds it (with a table that can't be read, everything is held).
    pub(crate) fn holds(&self, platform: &Value, id: &str) -> bool {
        self.by_device.is_none() || self.holder(platform, id).is_some()
    }

    /// Puts `lease` on a device's row whose id is under `id`: its holder, or null. A table that can't
    /// be read adds nothing.
    pub(crate) fn put(&self, row: &mut Value, id: &str) {
        let (true, Some(device)) = (self.by_device.is_some(), row[id].as_str()) else { return };
        let lease = self.holder(&row["platform"], device).map(|h| {
            let mut lease = holder_json(h, self.now);
            if let Some(session) = h.owner.strip_prefix(crate::session_broker::OWNER) {
                lease["session"] = json!(session);
            }
            lease
        });
        row["lease"] = json!(lease);
    }
}

/// The owner whose lease on `device` goes on once this process has exited: [`holder`], but for a lease
/// one of its own connections holds.
#[cfg(unix)]
pub(crate) fn holder_after_exit(device: &str) -> Option<String> {
    if vacant() {
        return None;
    }
    let mine = device_lease::conn_process(sim_core::device_lease_store::connection(0));
    let holder = with_table(|t| t.status(device, now_ms()).holder).ok().flatten()?;
    holder.conn.is_none_or(|c| device_lease::conn_process(c) != mine).then_some(holder.owner)
}

/// Extends the device lease under a broker session (#5119), or takes it again when it ended. An error
/// when another owner has the device.
pub(crate) fn keep_session(lease: &crate::session_broker::Lease) -> Result<(), String> {
    with_table(|t| {
        let now = now_ms();
        match t.renew(&lease.device, &lease.owner, lease.ttl_ms, now) {
            Err(device_lease::Refusal::NoLease) => t.acquire(&lease.device, &lease.owner, None, lease.ttl_ms, now),
            renewed => renewed,
        }
        .map(|_| ())
        .map_err(|r| r.message(&lease.device))
    })?
}

/// `device_lease {device, action?(status), owner?, ttl_s?(60), persist?(false)}`. A lease that
/// ends here (`release`, or `force` replacing another owner) gets back what its owner changed
/// with `screen_awake` and `appearance` (#2463) before this answers: `restored` lists it. An
/// `acquire` puts back what a lease ended by its ttl or its connection changed first, so the new
/// holder's changes are never undone by the maintainer's later restore.
pub fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let mut out = call_table(s, p)?;
    match str_param(p, "action") {
        Some("release" | "force") => out["restored"] = Value::Array(crate::awake::settle(s)),
        Some("acquire") => crate::awake::log_failed(&crate::awake::settle(s)),
        _ => {}
    }
    Ok(out)
}

fn call_table(s: &mut Session, p: &Value) -> Result<Value, String> {
    let action = str_param(p, "action").unwrap_or("status");
    let owner = str_param(p, "owner").filter(|o| !o.is_empty());
    let need_owner = || owner.ok_or_else(|| format!("device_lease {action} needs `owner`: the name that holds the lease"));
    let ttl =
        || device_lease::ttl_ms(p.get("ttl_s").filter(|v| !v.is_null()).map(|v| v.as_f64().ok_or("ttl_s must be a number")).transpose()?);
    let conn = s.lease.id();
    // Without a connection of its own a lease can only end by ttl or release.
    let bound = if p.get("persist").and_then(Value::as_bool).unwrap_or(false) { None } else { conn };
    let device = key_of(s, p)?;
    with_table(|table| table_action(table, action, &device, now_ms(), conn, bound, need_owner, ttl))?
}

/// `device_lease` for a minute on a device no backend knows.
#[cfg(all(test, unix))]
pub(crate) fn act_in_test(action: &str, device: &str, owner: &str) {
    with_table(|t| table_action(t, action, device, now_ms(), None, None, || Ok(owner), || Ok(60_000))).expect("table").expect(action);
}

/// Whether somebody could lease the device now: tried, and given up again.
#[cfg(all(test, unix))]
pub(crate) fn table_test_acquire(platform: sim_core::platform::Platform, id: &str) -> Result<(), String> {
    let key = if platform == sim_core::platform::Platform::Ios { id.to_ascii_lowercase() } else { id.to_owned() };
    with_table(|t| {
        t.acquire(&key, "an-intruder", None, 60_000, now_ms()).map_err(|r| r.message(&key))?;
        t.release(&key, "an-intruder", now_ms()).map(drop).map_err(|r| r.message(&key))
    })?
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn table_action<'o>(
    table: &mut Leases,
    action: &str,
    device: &str,
    now: u64,
    conn: Option<ConnId>,
    bound: Option<ConnId>,
    need_owner: impl Fn() -> Result<&'o str, String>,
    ttl: impl Fn() -> Result<u64, String>,
) -> Result<Value, String> {
    let refused = |r: device_lease::Refusal| r.message(device);
    match action {
        "status" => {
            let st = table.status(device, now);
            Ok(
                json!({"device": device, "action": action, "held": st.holder.is_some(), "holder": st.holder.as_ref().map(|h| holder_json(h, now)),
                "observers": st.observers, "observing": false}),
            )
        }
        "acquire" => {
            let h = table.acquire(device, need_owner()?, bound, ttl()?, now).map_err(refused)?;
            Ok(json!({"device": device, "action": action, "held": true, "holder": holder_json(&h, now)}))
        }
        "renew" => {
            let h = table.renew(device, need_owner()?, ttl()?, now).map_err(refused)?;
            Ok(json!({"device": device, "action": action, "held": true, "holder": holder_json(&h, now)}))
        }
        "release" => {
            let released = table.release(device, need_owner()?, now).map_err(refused)?;
            Ok(json!({"device": device, "action": action, "held": false, "released": released}))
        }
        "force" => {
            let (h, previous) = table.force(device, need_owner()?, bound, ttl()?, now);
            Ok(json!({"device": device, "action": action, "held": true, "holder": holder_json(&h, now),
                "previous": previous.map(|p| holder_json(&p, now))}))
        }
        "observe" | "unobserve" => {
            let conn = conn.ok_or("observers attach to a socket connection (`simee serve`): this session has none")?;
            let observing = action == "observe";
            if observing {
                table.observe(device, conn).map_err(refused)?;
            } else {
                table.unobserve(device, conn);
            }
            let st = table.status(device, now);
            Ok(
                json!({"device": device, "action": action, "held": st.holder.is_some(), "holder": st.holder.as_ref().map(|h| holder_json(h, now)),
                "observers": st.observers, "observing": observing}),
            )
        }
        other => Err(format!("unknown action `{other}`: acquire, renew, release, force, observe, unobserve or status")),
    }
}

/// Whether `method` takes the device it works on as its `device` parameter. Computed once.
pub(crate) fn takes_device(method: &str) -> bool {
    static TAKING: OnceLock<HashSet<&'static str>> = OnceLock::new();
    let names_device =
        |params: &str| params.split(',').any(|w| w.trim().split(|c: char| !(c.is_alphanumeric() || c == '_')).next() == Some("device"));
    TAKING
        .get_or_init(|| {
            crate::methods::METHODS
                .iter()
                // `prototype_export`'s device says whose record on the host to read.
                .filter(|(m, params, _)| !matches!(*m, "create" | "import" | "prototype_export") && names_device(params))
                .map(|(m, _, _)| *m)
                .collect()
        })
        .contains(method)
}

/// The calls that run one at a time per device, in arrival order: the short input methods, whose
/// order is the point (a tap then a type). Everything else (long-running methods, `exec`/`spawn`,
/// streams, windowed reads, installs) is never queued, so one can't park the rest; the lease still
/// refuses other owners' mutating calls to any of them. Listed in docs/api.md.
pub(crate) const ORDERED: &[&str] = &[
    "tap",
    "swipe",
    "scroll",
    "touch",
    "button",
    "type",
    "key",
    "select",
    "rotate",
    "fold",
    "touchpad",
    "stylus",
    "rotary",
    "remote_swipe",
    "pointer",
    "pinch",
    "multi_touch",
    "drag_path",
    "drag_and_drop",
    "act",
    "set_ui_state",
    "notification",
    "navigate_to",
    "explore",
    "share_sheet",
    "global_action",
    "clipboard_set",
];

thread_local! {
    /// How many admitted calls this thread is inside of (or authorized to act as, [`trusted`]).
    static INSIDE: Cell<u32> = const { Cell::new(0) };
}

/// Marks its thread as inside an admitted call while it lives: calls made from it (a method calling
/// another through `methods::call`) were authorized by the outer one, and pass.
struct Inside;

impl Inside {
    fn enter() -> Inside {
        INSIDE.with(|n| n.set(n.get() + 1));
        Inside
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        INSIDE.with(|n| n.set(n.get() - 1));
    }
}

/// Runs `f` as part of the admitted call that started the thread it runs on (a route player's
/// thread sends fixes for a call the gate already passed): its calls skip the gate.
pub(crate) fn trusted<T>(f: impl FnOnce() -> T) -> T {
    let _inside = Inside::enter();
    f()
}

/// Who the call on this thread acts as: the connection it came on and the `owner` it names.
pub(crate) type Acting = (Option<ConnId>, Option<String>);

thread_local! {
    static ACTING: std::cell::RefCell<Acting> = const { std::cell::RefCell::new((None, None)) };
}

/// Puts the caller before the call it is inside of back when dropped.
pub(crate) struct ActingAs(Acting);

impl Drop for ActingAs {
    fn drop(&mut self) {
        ACTING.with(|a| *a.borrow_mut() = std::mem::take(&mut self.0));
    }
}

/// The call on this thread is `conn`'s and names `owner` until the guard goes: what [`hold_for_undo`]
/// tells the caller's own lease by. A call inside another that names no owner acts as the outer one.
pub(crate) fn acting(conn: Option<ConnId>, owner: Option<&str>) -> ActingAs {
    ACTING.with(|a| {
        let mut a = a.borrow_mut();
        let now = (conn.or(a.0), owner.map(str::to_owned).or_else(|| a.1.clone()));
        ActingAs(std::mem::replace(&mut a, now))
    })
}

/// Who the call on this thread acts as, for the thread that does its work ([`acting`]).
pub(crate) fn acting_now() -> Acting {
    ACTING.with(|a| a.borrow().clone())
}

/// How long the lease of an undo lasts without [`UndoLease::keep`]: a process that dies holds a
/// device no longer than this.
const UNDO_TTL_MS: u64 = 120_000;

/// The owner of this process's [`UndoLease`]s.
fn undo_owner() -> String {
    format!("simee-undo-{}", std::process::id())
}

/// A device a canceled call shuts down again: nobody else can take its lease, nor boot it through
/// simee, until this goes.
pub(crate) struct UndoLease {
    key: String,
    /// Whose call it undoes.
    acting: Acting,
    /// Taken for the undo, so given up after it; else the caller's own.
    taken: bool,
}

impl UndoLease {
    /// Holds it for another [`UNDO_TTL_MS`], also when the caller has given its own lease up since; `Err`
    /// says who has it now.
    pub(crate) fn keep(&mut self) -> Result<(), String> {
        self.taken |= hold(&self.key, &self.acting)?;
        Ok(())
    }
}

impl Drop for UndoLease {
    fn drop(&mut self) {
        if self.taken {
            let _ = with_table(|t| t.release(&self.key, &undo_owner(), now_ms()).map(drop));
        }
    }
}

/// The device `id` of `platform` held for the undo of a canceled call (#6042), in one step with the look
/// at who holds it: `Err` says who else does, and then the device is theirs and left as it is. The caller's own
/// lease ([`acting`]) is enough, extended to last the undo.
pub(crate) fn hold_for_undo(platform: sim_core::platform::Platform, id: &str) -> Result<UndoLease, String> {
    let key = if platform == sim_core::platform::Platform::Ios { id.to_ascii_lowercase() } else { id.to_owned() };
    let acting = acting_now();
    let taken = hold(&key, &acting)?;
    Ok(UndoLease { key, acting, taken })
}

/// Holds `key` for the undo of a call of `acting`: whether it was taken for that.
fn hold(key: &str, (conn, owner): &Acting) -> Result<bool, String> {
    let me = undo_owner();
    with_table(|t| {
        let now = now_ms();
        match t.status(key, now).holder {
            Some(h) if h.owner != me => {
                if owner.as_deref() != Some(h.owner.as_str()) && (h.conn.is_none() || h.conn != *conn) {
                    return Err(format!("`{}` holds its lease", h.owner));
                }
                if h.expires_ms < now.saturating_add(UNDO_TTL_MS) {
                    let _ = t.renew(key, &h.owner, UNDO_TTL_MS, now);
                }
                Ok(false)
            }
            _ => t.acquire(key, &me, None, UNDO_TTL_MS, now).map(|_| true).map_err(|r| r.message(key)),
        }
    })
    .map_err(|e| format!("who holds its lease can't be told ({e})"))?
}

/// What a mutating call holds while it runs: its place in its device's queue, if it has one.
pub(crate) struct Admitted(#[allow(dead_code)] Option<Ticket<'static>>, #[allow(dead_code)] Option<Inside>);

/// The gate before a call: a read passes at once; a mutating call on a device (by its effect in
/// the catalog, an unclassified method counting as one) is refused when another owner holds the
/// device's lease; an [`ORDERED`] one then waits its turn behind the earlier ones on that device.
/// The returned value holds the turn until the call ends.
pub(crate) fn admit(s: &mut Session, method: &str, p: &Value) -> Result<Admitted, String> {
    let pass = || Ok(Admitted(None, None));
    if INSIDE.with(Cell::get) > 0 {
        return pass();
    }
    if crate::catalog::call_effect(method, p).is_some_and(crate::catalog::Effect::read_only)
        || is_method(method)
        || crate::highlight::is_method(method)
        || !takes_device(method)
    {
        return pass();
    }
    let leased = if vacant() {
        false
    } else {
        with_table(|t| {
            t.sweep(now_ms());
            !t.is_empty()
        })?
    };
    let queued = ORDERED.contains(&method);
    if !leased && !queued {
        return pass();
    }
    // A resolved id keys the lease; with nothing leased the name as given keys the queue, so a call
    // pays no lookup (`resolve` lists devices, and an iOS name lists simulators).
    let named = str_param(p, "device").unwrap_or("booted");
    let key = if leased { key_of(s, p).unwrap_or_else(|_| named.to_owned()) } else { named.to_owned() };
    let caller = Caller { conn: s.lease.id(), owner: str_param(p, "owner") };
    let check = |key: &str| with_table(|t| t.check(key, caller, true, now_ms()))?.map_err(|r| r.message(key));
    if leased {
        check(&key)?;
    }
    if !queued {
        return Ok(Admitted(None, Some(Inside::enter())));
    }
    let ticket = device_queue::QUEUE.enter(&key, device_queue::MAX_WAIT)?;
    // The lease may have been taken while this call waited its turn.
    if !vacant() {
        check(&key)?;
    }
    Ok(Admitted(Some(ticket), Some(Inside::enter())))
}

/// `p` without the `owner` that named the lease holder: the gate has read it, and no method but
/// `device_lease`, `session_open` and `sessions` takes one (`storage`'s strict parameter check rejects it).
pub(crate) fn without_owner<'a>(method: &str, p: &'a Value) -> std::borrow::Cow<'a, Value> {
    if is_method(method) || matches!(method, "session_open" | "sessions") || p.get("owner").is_none() {
        return std::borrow::Cow::Borrowed(p);
    }
    let mut rest = p.clone();
    if let Some(o) = rest.as_object_mut() {
        o.remove("owner");
    }
    std::borrow::Cow::Owned(rest)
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
    fn an_undo_leaves_another_owners_device_and_keeps_others_off_its_own() {
        use sim_core::platform::Platform::{Android, Ios};
        let act = |action: &str, device: &str, owner: &str| {
            with_table(|t| table_action(t, action, device, now_ms(), None, None, || Ok(owner), || Ok(60_000))).expect("table")
        };
        // Nobody's: held until the undo ends, so nobody takes it in between.
        let mut undo = hold_for_undo(Android, "undo-free").expect("free");
        assert!(act("acquire", "undo-free", "b").expect_err("held").starts_with("device_owned_by_other: "));
        undo.keep().expect("still");
        drop(undo);
        act("acquire", "undo-free", "b").expect("free again");
        // Another's: left to it, whatever case an iOS UDID is written in.
        let e = hold_for_undo(Android, "undo-free").map(drop).expect_err("b's");
        assert_eq!(e, "`b` holds its lease");
        act("acquire", "undo-ios", "b").expect("free");
        assert!(hold_for_undo(Ios, "UNDO-IOS").is_err());
        // The caller's own, named on the call or on the one it is inside of: kept by it after the undo.
        let _outer = acting(None, Some("b"));
        let _inner = acting(None, None);
        let mut undo = hold_for_undo(Android, "undo-free").expect("its own");
        assert_eq!(holder("undo-free").as_deref(), Some("b"));
        // One given up while the undo goes on is held by it, unless somebody else was first.
        act("release", "undo-free", "b").expect("given up");
        undo.keep().expect("held");
        assert!(act("acquire", "undo-free", "c").is_err());
        drop(undo);
        let mut undo = hold_for_undo(Ios, "undo-ios").expect("its own");
        act("release", "undo-ios", "b").expect("given up");
        act("acquire", "undo-ios", "c").expect("free");
        assert_eq!(undo.keep(), Err("`c` holds its lease".to_owned()));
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

    /// `reset` with no `action` (a status read), and `appearance` and `content_size` with no value, read the device, so
    /// another owner's lease doesn't refuse them; `reset apply` and `appearance dark` it still does (#4207).
    #[test]
    fn a_lease_lets_the_status_reads_of_reset_and_appearance_through() {
        let d = udid(21);
        let (mut a, mut b) = (Session::default(), Session::default());
        lease(&mut a, &d, "acquire", "alice").expect("acquire");
        for (method, params) in [
            ("reset", json!({"device": d})),
            ("reset", json!({"device": d, "action": "status"})),
            ("appearance", json!({"device": d})),
            ("content_size", json!({"device": d})),
        ] {
            let e = call(&mut b, method, &params).expect_err("no simulator on this host");
            assert!(!e.contains("device_owned_by_other"), "{method}: {e}");
        }
        for (method, params) in [
            ("reset", json!({"device": d, "action": "apply"})),
            ("appearance", json!({"device": d, "mode": "dark"})),
            ("appearance", json!({"device": d, "follow_host": true})),
            ("content_size", json!({"device": d, "size": "large"})),
        ] {
            let e = call(&mut b, method, &params).expect_err("held");
            assert!(e.starts_with("device_owned_by_other:"), "{method}: {e}");
        }
        lease(&mut a, &d, "release", "alice").expect("release");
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

    /// A session whose Android side has no AVDs and no running emulators, whatever this host has:
    /// names and `booted` resolve against the fake simulators alone.
    fn no_avds(root: &std::path::Path) -> Session {
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: None, avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        Session::with_android(android)
    }

    fn simulator(udid: &str, name: &str) -> sim_core::device::DeviceInfo {
        sim_core::device::DeviceInfo {
            udid: udid.to_owned(),
            name: name.to_owned(),
            state: sim_core::device::DeviceState::Booted,
            runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-18-0".into(),
            device_type_id: "com.apple.CoreSimulator.SimDeviceType.iPhone-16".into(),
            available: true,
            platform: sim_core::platform::Platform::Ios,
            form_factor: None,
            sub_platform: None,
            runner: None,
            physical: false,
        }
    }

    /// A lease taken by a simulator's name holds against a call naming it by UDID, `booted` or the
    /// UDID in another case, and the other way round.
    #[test]
    fn an_ios_lease_holds_whatever_name_reaches_the_simulator() {
        let d = udid(10);
        SIMULATORS.with(|s| *s.borrow_mut() = vec![simulator(&d.to_uppercase(), "Lease Phone")]);
        let root = sim_core::scratch::Scratch::new("sa-lease-noavd");
        let (mut a, mut b) = (no_avds(&root), no_avds(&root));
        let got = lease(&mut a, "Lease Phone", "acquire", "alice").expect("acquire by name");
        assert_eq!(got["device"], json!(d));
        for query in [d.clone(), d.to_uppercase(), "booted".to_owned(), "Lease Phone".to_owned()] {
            let e = tap(&mut b, &query, None);
            assert!(e.starts_with("device_owned_by_other:"), "{query}: {e}");
        }
        assert!(!tap(&mut b, &d, Some("alice")).contains("device_owned_by_other"));
        // Taken by UDID, refused by name.
        lease(&mut a, &d, "release", "alice").expect("release");
        lease(&mut a, &d, "acquire", "alice").expect("acquire by udid");
        assert!(tap(&mut b, "Lease Phone", None).starts_with("device_owned_by_other:"));
        lease(&mut a, &d, "release", "alice").expect("release");
    }

    /// The owner that named the holder is not a parameter of the method it reaches: `reclaim`
    /// (strict about its keys) still runs, and a nested call inside an admitted call isn't refused.
    #[test]
    fn owner_is_stripped_after_the_gate_reads_it() {
        let p = json!({"device": "x", "owner": "ci"});
        assert_eq!(*without_owner("tap", &p), json!({"device": "x"}));
        for takes_one in ["device_lease", "session_open", "sessions"] {
            assert_eq!(*without_owner(takes_one, &p), p);
        }
        let e = call(&mut Session::default(), "reclaim", &json!({"owner": "ci"})).err().unwrap_or_default();
        assert!(!e.contains("owner"), "{e}");
    }

    /// A call made inside an admitted one, and one a player thread sends for it, skip the gate.
    #[test]
    fn calls_inside_an_admitted_call_are_not_refused() {
        let d = udid(11);
        let (mut a, mut b) = (Session::default(), Session::default());
        lease(&mut a, &d, "acquire", "alice").expect("acquire");
        let p = json!({"device": d, "x": 1, "y": 1});
        assert!(admit(&mut b, "tap", &p).is_err());
        let _outer = admit(&mut a, "location", &json!({"device": d, "owner": "alice", "latitude": 1, "longitude": 1})).expect("holder");
        assert!(admit(&mut b, "tap", &p).is_ok(), "a nested call is authorized by the outer one");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(admit(&mut Session::default(), "tap", &p).is_err());
                trusted(|| assert!(admit(&mut Session::default(), "tap", &p).is_ok()));
            });
        });
    }

    /// Only the short input methods queue: a long-running or streaming one never holds a device's turn.
    #[test]
    fn only_input_methods_are_ordered() {
        for m in ORDERED {
            assert_eq!(crate::catalog::group(m), Some(crate::catalog::Group::Input), "{m}");
            assert!(takes_device(m), "{m}");
        }
        let d = udid(12);
        let mut s = Session::default();
        let held = admit(&mut s, "tap", &json!({"device": d})).expect("tap");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut other = Session::default();
                for m in ["exec", "spawn", "install", "fault", "startup_time", "scene_play", "db_exec", "app_import", "method_trace"] {
                    drop(admit(&mut other, m, &json!({"device": d})).unwrap_or_else(|e| panic!("{m} waited: {e}")));
                }
            });
        });
        drop(held);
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
        assert!(!takes_device("prototype_export"), "it reads and writes only the host");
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

    /// The multi-client run (#2461): three socket clients and an in-process session (what the
    /// desktop and an in-process MCP server are) on one device share the process's one table: take,
    /// renew, refuse, expire, force, and the turn a mutating call holds.
    #[test]
    fn many_clients_share_one_table_through_lease_renew_expiry_force_and_serialization() {
        let d = udid(9);
        let path = crate::transport::test_endpoint(&format!("simee-lease-e2e-{}.sock", std::process::id()));
        crate::serve_in_background(path.clone()).expect("bind");
        let (mut a, mut b, mut c) = (
            crate::Client::connect(&path).expect("a"),
            crate::Client::connect(&path).expect("b"),
            crate::Client::connect(&path).expect("c"),
        );
        let mut local = Session::default();
        let tap = json!({"device": d, "x": 1, "y": 1});
        let refused = |e: &str, who: &str| e.starts_with("device_owned_by_other:") && e.contains(&format!("`{who}`"));

        // A takes a short lease; every other client, socket or in-process, is refused naming A.
        let got = a.call("device_lease", &json!({"device": d, "action": "acquire", "owner": "alice", "ttl_s": 2})).expect("acquire");
        assert_eq!(got["holder"]["owner"], "alice");
        let e = b.call("tap", &tap).expect_err("refused");
        assert!(refused(&e, "alice"), "{e}");
        let e = call(&mut local, "tap", &tap).expect_err("the in-process session is refused too");
        assert!(refused(&e, "alice"), "{e}");
        // The lease table is one: the in-process session reads the holder a socket client took.
        let seen = call(&mut local, "device_lease", &json!({"device": d})).expect("status");
        assert_eq!(seen["holder"]["owner"], "alice");
        // Another owner can neither take, renew nor release it.
        for action in ["acquire", "renew", "release"] {
            let e = c.call("device_lease", &json!({"device": d, "action": action, "owner": "carol"})).expect_err(action);
            assert!(refused(&e, "alice"), "{action}: {e}");
        }
        // A renews it for a long time, past the first ttl, so it is still A's.
        a.call("device_lease", &json!({"device": d, "action": "renew", "owner": "alice", "ttl_s": 30})).expect("renew");
        std::thread::sleep(Duration::from_millis(2500));
        let e = b.call("tap", &tap).expect_err("still leased");
        assert!(refused(&e, "alice"), "{e}");

        // B forces it over; A is refused, naming B.
        let forced = b.call("device_lease", &json!({"device": d, "action": "force", "owner": "bob", "ttl_s": 1})).expect("force");
        assert_eq!(forced["previous"]["owner"], "alice");
        let e = a.call("tap", &tap).expect_err("refused");
        assert!(refused(&e, "bob"), "{e}");
        // B's lease lapses at its ttl with no timer: the next call finds the device free.
        std::thread::sleep(Duration::from_millis(1500));
        let e = a.call("tap", &tap).expect_err("no simulator on this host");
        assert!(!e.starts_with("device_"), "{e}");
        let e = call(&mut local, "tap", &tap).expect_err("no simulator on this host");
        assert!(!e.starts_with("device_"), "{e}");

        // Serialization: while one call holds the device's turn, a tap from each of two clients
        // waits (neither answers), and both run once it ends.
        let mut s = Session::default();
        let turn = admit(&mut s, "tap", &tap).expect("the first call's turn");
        let (tx, rx) = std::sync::mpsc::channel();
        let waiters: Vec<_> = [a, b]
            .into_iter()
            .enumerate()
            .map(|(i, mut client)| {
                let (tx, tap) = (tx.clone(), tap.clone());
                std::thread::spawn(move || {
                    let r = client.call("tap", &tap);
                    tx.send(i).expect("send");
                    r
                })
            })
            .collect();
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "a tap ran while another held the device");
        drop(turn);
        for w in waiters {
            let e = w.join().expect("thread").expect_err("no simulator on this host");
            assert!(!e.starts_with("device_"), "{e}");
        }
        drop(c);
        std::fs::remove_file(path).ok();
    }

    /// Makes this test's thread use the shared table in `dir`.
    fn share(dir: &std::path::Path) {
        TEST_STORE.with(|t| t.set(Some(Box::leak(Box::new(Store::new(dir))))));
    }

    /// The other process of the cross-process test: a `simee serve` stand-in that takes a lease on
    /// its connection and holds it until it is killed.
    #[test]
    fn lease_holder_child() {
        let Ok(dir) = std::env::var("SIMEE_LEASE_CHILD_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        share(&dir);
        let mut s = Session::default();
        s.lease.bind();
        call(&mut s, "device_lease", &json!({"device": udid(20), "action": "acquire", "owner": "server", "ttl_s": 300})).expect("acquire");
        std::fs::write(dir.join("ready"), "").expect("ready");
        std::thread::sleep(Duration::from_secs(120));
    }

    /// Two processes, one lease (#3334): a `simee serve` stand-in holds it, and an in-process
    /// session is refused naming the holder, can't renew or release it, and takes it over with
    /// `force`; when the holder crashes, its lease is gone with it.
    #[test]
    fn two_processes_share_one_lease() {
        if std::env::var_os("SIMEE_LEASE_CHILD_DIR").is_some() {
            return;
        }
        let dir = sim_core::scratch::Scratch::new("sa-lease-procs");
        share(dir.path());
        let spawn = || {
            std::process::Command::new(std::env::current_exe().expect("exe"))
                .args(["--exact", "lease::tests::lease_holder_child", "--test-threads=1"])
                .env("SIMEE_LEASE_CHILD_DIR", dir.path())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn")
        };
        let wait_ready = || {
            let ready = dir.path().join("ready");
            for _ in 0..2000 {
                if ready.exists() {
                    return std::fs::remove_file(ready).expect("clear");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("the other process never took its lease");
        };
        let d = udid(20);
        let mut server = spawn();
        wait_ready();
        let mut mine = Session::default();
        let refused = |e: String| e.starts_with("device_owned_by_other:") && e.contains("`server`");
        assert!(refused(lease(&mut mine, &d, "acquire", "desktop").expect_err("held")));
        assert!(refused(tap(&mut mine, &d, None)));
        assert!(refused(lease(&mut mine, &d, "renew", "desktop").expect_err("not the holder")));
        assert!(refused(lease(&mut mine, &d, "release", "desktop").expect_err("not the holder")));
        assert_eq!(call(&mut mine, "device_lease", &json!({"device": d})).expect("status")["holder"]["owner"], "server");
        // Forced over, the other process's owner is the one refused.
        let forced = lease(&mut mine, &d, "force", "desktop").expect("force");
        assert_eq!(forced["previous"]["owner"], "server");
        assert!(lease(&mut mine, &d, "release", "desktop").is_ok());
        // A crashed holder (killed, so it closes nothing) frees its lease.
        server.kill().expect("kill");
        server.wait().expect("wait");
        std::fs::remove_file(dir.path().join("ready")).ok();
        let mut server = spawn();
        wait_ready();
        assert!(refused(lease(&mut mine, &d, "acquire", "desktop").expect_err("held")));
        server.kill().expect("kill");
        server.wait().expect("wait");
        lease(&mut mine, &d, "acquire", "desktop").expect("the dead process's lease is gone");
        lease(&mut mine, &d, "release", "desktop").expect("release");
        TEST_STORE.with(|t| t.set(None));
    }

    /// With no lease held anywhere, the gate reads no file but one `stat`; a store that can't be
    /// used (a file where its directory should be) leaves the process its own table.
    #[test]
    fn an_unusable_shared_table_falls_back_to_the_process_table() {
        let dir = sim_core::scratch::Scratch::new("sa-lease-fallback");
        let blocked = dir.path().join("leases");
        std::fs::write(&blocked, "a file, not a directory").expect("write");
        share(&blocked);
        let d = udid(21);
        let (mut a, mut b) = (Session::default(), Session::default());
        lease(&mut a, &d, "acquire", "alice").expect("acquire");
        assert!(lease(&mut b, &d, "acquire", "bob").expect_err("held").contains("`alice`"));
        lease(&mut a, &d, "release", "alice").expect("release");
        TEST_STORE.with(|t| t.set(None));
    }

    /// A shared table that can't take a write never reports the change as made.
    #[cfg(unix)]
    #[test]
    fn a_lease_the_table_cannot_record_is_not_reported_held() {
        use std::os::unix::fs::PermissionsExt;
        let dir = sim_core::scratch::Scratch::new("sa-lease-readonly");
        share(dir.path());
        let d = udid(22);
        let mut s = Session::default();
        lease(&mut s, &d, "acquire", "alice").expect("acquire");
        lease(&mut s, &d, "release", "alice").expect("release");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let writable = std::fs::File::create(dir.path().join("probe")).is_ok();
        let r = lease(&mut s, &d, "acquire", "alice");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod back");
        TEST_STORE.with(|t| t.set(None));
        if !writable {
            let e = r.expect_err("not recorded, so not held");
            assert!(e.starts_with("lease_table_unavailable:"), "{e}");
        }
    }
}
