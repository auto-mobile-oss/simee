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
use crate::params::str_param;
use crate::session::Session;

/// What the owner of a session's lease starts with; its id follows.
pub const OWNER: &str = "session:";

pub const METHODS: &[&str] = &["device_lease"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The table this process keeps when the shared one can't be used.
static LOCAL: Mutex<Leases> = Mutex::new(Leases::new());

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// The shared table a test's thread uses; none: the process's own, so a test never touches the
    /// user's state.
    pub static TEST_STORE: std::cell::Cell<Option<&'static Store>> = const { std::cell::Cell::new(None) };
}

fn store() -> Option<&'static Store> {
    #[cfg(any(test, feature = "testing"))]
    if crate::under_test() {
        return TEST_STORE.with(std::cell::Cell::get);
    }
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    STORE.get_or_init(|| crate::state_dir().map(|d| Store::new(d.join("leases")))).as_ref()
}

/// The table this thread's tests use, for the threads that work for it.
#[cfg(any(test, feature = "testing"))]
pub fn test_table() -> Option<&'static Store> {
    store()
}

/// Puts this thread on `table` (none: the process's own).
#[cfg(any(test, feature = "testing"))]
pub fn use_table_in_test(table: Option<&'static Store>) {
    TEST_STORE.set(table);
}

/// Which table this thread uses: one, but for tests.
pub fn table_id() -> usize {
    #[cfg(any(test, feature = "testing"))]
    if crate::under_test() {
        return store().map_or(0, |s| std::ptr::from_ref(s).addr());
    }
    0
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
pub fn active() -> Result<usize, String> {
    if vacant() { Ok(0) } else { with_table(|t| t.active(sim_core::device_lease_store::now_ms())) }
}

/// A session's place in the lease table: a socket connection's identity, whose close ends the
/// leases and observations it holds. A session made with no connection (the CLI in-process, MCP,
/// the desktop) has none, and is the holder only by naming the `owner`.
#[derive(Default)]
pub struct Conn(Option<ConnId>);

impl Conn {
    /// Gives the session a connection identity: a socket connection's session, made by the server.
    pub fn bind(&mut self) {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        // Registered before the connection can be in the table: a process that never binds one
        // (the CLI, an MCP call) leaves no liveness file. When it can't register, the session stays
        // unbound, holding by `owner` only: it never claims a lease other processes would drop.
        if store().is_some_and(|s| s.register().is_err()) {
            return;
        }
        self.0 = Some(sim_core::device_lease_store::connection(NEXT.fetch_add(1, Ordering::Relaxed)));
    }

    pub fn id(&self) -> Option<ConnId> {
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
    let (platform, id) = crate::table::resolve(s, p)?;
    if platform != sim_core::platform::Platform::Ios {
        return Ok(id);
    }
    if sim_core::device::is_udid(&id) {
        return Ok(id.to_ascii_lowercase());
    }
    crate::methods::pick_simulator(&simulators(s)?, &id).map(|u| u.to_ascii_lowercase())
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// The simulators a test's thread has (there is no simulator service on Linux).
    pub static SIMULATORS: std::cell::RefCell<Vec<sim_core::device::DeviceInfo>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn simulators(s: &mut Session) -> Result<Vec<sim_core::device::DeviceInfo>, String> {
    #[cfg(any(test, feature = "testing"))]
    if crate::under_test() {
        return Ok(SIMULATORS.with(|s| s.borrow().clone()));
    }
    crate::ios::selection_infos(&mut s.ios)
}

/// The key a lease on the device `p` names has (#2463: what `awake` records priors under).
pub fn device_key(s: &mut Session, p: &Value) -> Result<String, String> {
    key_of(s, p)
}

/// The owner holding the lease on `device` (a key from [`device_key`]) now.
pub fn holder(device: &str) -> Option<String> {
    if vacant() {
        return None;
    }
    with_table(|t| t.status(device, now_ms()).holder.map(|h| h.owner)).ok().flatten()
}

/// Every lease held now, from one read of the table: what a list of devices shows.
pub struct Held {
    /// `None`: the table can't be read.
    by_device: Option<BTreeMap<String, Holder>>,
    now: u64,
}

pub fn all_held() -> Held {
    let now = now_ms();
    Held { by_device: if vacant() { Some(BTreeMap::new()) } else { with_table(|t| t.holders(now)).ok() }, now }
}

#[cfg(any(test, feature = "testing"))]
impl Held {
    /// A table in which each device has the owner beside it.
    pub fn of(rows: &[(&str, &str)]) -> Held {
        let holder = |owner: &str| Holder { owner: owner.to_owned(), conn: None, expires_ms: u64::MAX };
        Held { by_device: Some(rows.iter().map(|(d, o)| ((*d).to_owned(), holder(o))).collect()), now: 0 }
    }

    pub fn unreadable() -> Held {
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
    #[allow(clippy::result_unit_err, reason = "the one error is that the table can't be read")]
    pub fn owner(&self, platform: &Value, id: &str) -> Result<Option<&str>, ()> {
        if self.by_device.is_none() { Err(()) } else { Ok(self.holder(platform, id).map(|h| h.owner.as_str())) }
    }

    /// Whether anyone holds it (with a table that can't be read, everything is held).
    pub fn holds(&self, platform: &Value, id: &str) -> bool {
        self.by_device.is_none() || self.holder(platform, id).is_some()
    }

    /// Puts `lease` on a device's row whose id is under `id`: its holder, or null. A table that can't
    /// be read adds nothing.
    pub fn put(&self, row: &mut Value, id: &str) {
        let (true, Some(device)) = (self.by_device.is_some(), row[id].as_str()) else { return };
        let lease = self.holder(&row["platform"], device).map(|h| {
            let mut lease = holder_json(h, self.now);
            if let Some(session) = h.owner.strip_prefix(OWNER) {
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
pub fn holder_after_exit(device: &str) -> Option<String> {
    if vacant() {
        return None;
    }
    let mine = device_lease::conn_process(sim_core::device_lease_store::connection(0));
    let holder = with_table(|t| t.status(device, now_ms()).holder).ok().flatten()?;
    holder.conn.is_none_or(|c| device_lease::conn_process(c) != mine).then_some(holder.owner)
}

/// Extends the device lease under a broker session (#5119), or takes it again when it ended. An error
/// when another owner has the device.
pub fn keep_session(device: &str, owner: &str, ttl_ms: u64) -> Result<(), String> {
    with_table(|t| {
        let now = now_ms();
        match t.renew(device, owner, ttl_ms, now) {
            Err(device_lease::Refusal::NoLease) => t.acquire(device, owner, None, ttl_ms, now),
            renewed => renewed,
        }
        .map(|_| ())
        .map_err(|r| r.message(device))
    })?
}

/// `device_lease {device, action?(status), owner?, ttl_s?(60), persist?(false)}`. A lease that
/// ends here (`release`, or `force` replacing another owner) gets back what its owner changed
/// with `screen_awake` and `appearance` (#2463) before this answers: `restored` lists it. An
/// `acquire` puts back what a lease ended by its ttl or its connection changed first, so the new
/// holder's changes are never undone by the maintainer's later restore.
pub fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    if str_param(p, "action") == Some("wait") {
        return crate::others::wait(s, p);
    }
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
#[cfg(all(any(test, feature = "testing"), unix))]
pub fn act_in_test(action: &str, device: &str, owner: &str) {
    with_table(|t| table_action(t, action, device, now_ms(), None, None, || Ok(owner), || Ok(60_000))).expect("table").expect(action);
}

/// Whether somebody could lease the device now: tried, and given up again.
#[cfg(all(any(test, feature = "testing"), unix))]
pub fn table_test_acquire(platform: sim_core::platform::Platform, id: &str) -> Result<(), String> {
    let key = key(platform, id);
    with_table(|t| {
        t.acquire(&key, "an-intruder", None, 60_000, now_ms()).map_err(|r| r.message(&key))?;
        t.release(&key, "an-intruder", now_ms()).map(drop).map_err(|r| r.message(&key))
    })?
}

#[allow(clippy::too_many_arguments)]
pub fn table_action<'o>(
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
            let holder = table.undo(device, now).or(st.holder);
            Ok(json!({"device": device, "action": action, "held": holder.is_some(), "holder": holder.as_ref().map(|h| holder_json(h, now)),
                "observers": st.observers, "observing": false}))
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
            let (h, previous) = table.force(device, need_owner()?, bound, ttl()?, now).map_err(refused)?;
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
        other => Err(format!("unknown action `{other}`: acquire, renew, release, force, observe, unobserve, wait or status")),
    }
}

/// Whether `method` takes the device it works on as its `device` parameter. Computed once.
pub fn takes_device(method: &str) -> bool {
    static TAKING: OnceLock<HashSet<&'static str>> = OnceLock::new();
    let names_device =
        |params: &str| params.split(',').any(|w| w.trim().split(|c: char| !(c.is_alphanumeric() || c == '_')).next() == Some("device"));
    TAKING
        .get_or_init(|| {
            crate::table::methods()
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
pub const ORDERED: &[&str] = &[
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
    "fold_stress",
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
pub fn trusted<T>(f: impl FnOnce() -> T) -> T {
    let _inside = Inside::enter();
    f()
}

/// Whether this thread is inside an admitted call, or works for one ([`trusted`]).
pub(crate) fn inside() -> bool {
    INSIDE.with(Cell::get) > 0
}

/// Who the call on this thread acts as: the connection it came on and the `owner` it names.
pub type Acting = (Option<ConnId>, Option<String>);

thread_local! {
    static ACTING: std::cell::RefCell<Acting> = const { std::cell::RefCell::new((None, None)) };
}

/// Puts the caller before the call it is inside of back when dropped.
pub struct ActingAs(Acting);

impl Drop for ActingAs {
    fn drop(&mut self) {
        ACTING.with(|a| *a.borrow_mut() = std::mem::take(&mut self.0));
    }
}

/// The call on this thread is `conn`'s and names `owner` until the guard goes: what [`begin_undo`]
/// tells the caller's own lease by. A call inside another that names no owner acts as the outer one.
pub fn acting(conn: Option<ConnId>, owner: Option<&str>) -> ActingAs {
    ACTING.with(|a| {
        let mut a = a.borrow_mut();
        let now = (conn.or(a.0), owner.map(str::to_owned).or_else(|| a.1.clone()));
        ActingAs(std::mem::replace(&mut a, now))
    })
}

/// Who the call on this thread acts as, for the thread that does its work ([`acting`]).
pub fn acting_now() -> Acting {
    ACTING.with(|a| a.borrow().clone())
}

/// How the table keys the device `id` of `platform`.
pub fn key(platform: sim_core::platform::Platform, id: &str) -> String {
    if platform == sim_core::platform::Platform::Ios { id.to_ascii_lowercase() } else { id.to_owned() }
}

/// What the owner of a process's undos starts with.
const UNDO: &str = "simee-undo-";

/// The owner of this process's undos ([`crate::undo`]).
fn undo_owner() -> String {
    format!("{UNDO}{}", std::process::id())
}

/// The refusal of a call on `device` when its `holder`, as `device_lease` answers it, is an undo.
pub fn undoing_by(device: &str, holder: &str) -> Option<String> {
    holder.starts_with(UNDO).then(|| device_lease::Refusal::Undoing { by: holder.to_owned() }.message(device))
}

/// Gives the device `key` to the undo of the call on this thread ([`acting`]), in one step with the look at
/// its lease: `Err` says who else holds that. It ends with [`end_undo`], after `limit`, or with this process.
pub fn begin_undo(key: &str, limit: std::time::Duration) -> Result<(), String> {
    let (conn, owner) = acting_now();
    let caller = Caller { conn, owner: owner.as_deref() };
    // A process that can't say it lives has the limit alone.
    let process = store().is_none_or(|s| s.register().is_ok()).then(|| sim_core::device_lease_store::connection(0));
    let ttl = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
    with_table(|t| t.begin_undo(key, &undo_owner(), process, caller, ttl, now_ms()))
        .map_err(|e| format!("who holds its lease can't be told ({e})"))?
        .map_err(|theirs| format!("`{theirs}` holds its lease"))
}

/// This process's undo is done with the device `key`; whether every table says so now.
pub fn end_undo(key: &str) -> bool {
    let end = |t: &mut Leases| t.end_undo(key, &undo_owner());
    // Begun here where the shared table couldn't be read then.
    end(&mut LOCAL.lock().unwrap_or_else(|e| e.into_inner()));
    store().is_none_or(|s| s.update(end).is_ok())
}

/// The refusal of a call on the device `key` while an undo has it.
pub fn undoing(key: &str) -> Option<String> {
    if vacant() {
        return None;
    }
    let by = with_table(|t| t.undo(key, now_ms())).ok().flatten()?.owner;
    Some(device_lease::Refusal::Undoing { by }.message(key))
}

/// What a mutating call holds while it runs: its place in its device's queue, if it has one.
pub struct Admitted(#[allow(dead_code)] Option<Ticket<'static>>, #[allow(dead_code)] Option<Inside>);

/// The gate before a call: a read passes at once; a mutating call on a device (by its effect in
/// the catalog, an unclassified method counting as one) is refused when another owner holds the
/// device's lease or an undo has the device ([`crate::undo`]); an [`ORDERED`] one then waits its turn behind
/// the earlier ones on that device. The returned value holds the turn until the call ends.
pub fn admit(s: &mut Session, method: &str, p: &Value) -> Result<Admitted, String> {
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
    let check = |key: &str| {
        let now = now_ms();
        let undo = crate::undo::is_on_this_thread(key)?;
        with_table(|t| if undo { t.check_lease(key, caller, true, now) } else { t.check(key, caller, true, now) })?
            .map_err(|r| r.message(key))
    };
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
/// `device_lease`, `session_open`, `sessions` and `android_test` (for its installs) takes one (`storage`'s strict parameter check rejects it).
pub fn without_owner<'a>(method: &str, p: &'a Value) -> std::borrow::Cow<'a, Value> {
    if is_method(method) || matches!(method, "session_open" | "sessions" | "android_test") || p.get("owner").is_none() {
        return std::borrow::Cow::Borrowed(p);
    }
    let mut rest = p.clone();
    if let Some(o) = rest.as_object_mut() {
        o.remove("owner");
    }
    std::borrow::Cow::Owned(rest)
}
