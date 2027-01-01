//! `others_acted` in a result (#6419): what other clients did to the device since this caller's last call on it.
//! A person in the desktop and an agent over MCP often share one device with no lease, and an agent that isn't
//! told takes the person's tap for a fault of the app.
//!
//! What is noted is what a recording's events track holds (`record::events::track_of`): input, and what
//! changes the device or its apps, whether it came through the dispatcher or as the desktop's own input
//! ([`note_input`]). The record is `sim_core::device_activity`'s, in `<state dir>/activity/`, which every simee
//! process shares. A finger that drags is one action, its `down`.
//!
//! Who a caller is: the `owner` it names, in any process; else the client the
//! MCP server calls for ([`as_client`]); else its connection to `simee serve`; else this process. Input by a program outside simee isn't seen.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device_activity::{Actor, News, Store};
use sim_core::device_lease_store::{now_ms, process_id};

use crate::methods::Session;
use crate::params::str_param;

/// The key of a result that has news.
pub const KEY: &str = "others_acted";

thread_local! {
    /// The client a front end that serves several makes this thread's calls for ([`as_client`]).
    static CLIENT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Runs `f` with the calls it makes as `client`'s: the MCP server's, one of many in its process.
pub fn as_client<T>(client: &str, f: impl FnOnce() -> T) -> T {
    let before = CLIENT.replace(Some(client.to_owned()));
    let out = f();
    CLIENT.set(before);
    out
}

/// What a connection to `simee serve` is called: it says nothing of itself.
const CONNECTION: &str = "simee-client";

static NAME: OnceLock<&'static str> = OnceLock::new();

/// What other clients read this process as where a call names neither an owner nor a client.
pub fn name_process(name: &'static str) {
    let _ = NAME.set(name);
}

fn process_name() -> &'static str {
    NAME.get().copied().unwrap_or("simee")
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// The record a test's thread uses; none: nothing is noted, so a test never touches the user's state.
    static TEST_STORE: Cell<Option<&'static Store>> = const { Cell::new(None) };
}

/// Sets the record this thread's calls use in a test.
#[cfg(any(test, feature = "testing"))]
pub fn use_test_store(store: Option<&'static Store>) {
    TEST_STORE.set(store);
}

pub fn store() -> Option<&'static Store> {
    #[cfg(any(test, feature = "testing"))]
    if crate::under_test() {
        return TEST_STORE.get();
    }
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    STORE.get_or_init(|| crate::state_dir().map(|d| Store::new(d.join("activity")))).as_ref()
}

/// Who a call is by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    id: String,
    owner: Option<String>,
    name: String,
}

impl Caller {
    fn of(s: &Session, p: &Value) -> Caller {
        let process = process_id();
        let (id, name) = match (CLIENT.with_borrow(Clone::clone), s.lease.id()) {
            (Some(client), _) => (format!("{process}#{client}"), client),
            (None, Some(conn)) => (format!("{conn}"), CONNECTION.to_owned()),
            (None, None) => (format!("{process}"), process_name().to_owned()),
        };
        Caller { id, owner: str_param(p, "owner").filter(|o| !o.is_empty()).map(str::to_owned), name }
    }

    fn actor(&self) -> Actor<'_> {
        Actor { id: &self.id, owner: self.owner.as_deref(), name: &self.name }
    }
}

/// Where each caller that names no owner is in a device's record.
static PLACES: Mutex<Option<HashMap<(String, String), u64>>> = Mutex::new(None);
/// The most places held: a server's connections come and go.
const PLACES_MAX: usize = 4096;

fn place(caller: &Caller, device: &str) -> Option<u64> {
    let places = PLACES.lock().unwrap_or_else(PoisonError::into_inner);
    places.as_ref()?.get(&(caller.id.clone(), device.to_owned())).copied()
}

fn set_place(caller: &Caller, device: &str, at: u64) {
    let mut places = PLACES.lock().unwrap_or_else(PoisonError::into_inner);
    let places = places.get_or_insert_default();
    if places.len() >= PLACES_MAX {
        places.clear();
    }
    places.insert((caller.id.clone(), device.to_owned()), at);
}

/// What was in front of a device, as far as one of a caller's results said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Front {
    app: Option<String>,
    /// `screen_identity`'s key.
    screen: Option<String>,
}

impl Front {
    /// What the result of `method` says is in front, or nothing.
    fn in_result(method: &str, p: &Value, result: &Value) -> Front {
        let text = |v: &Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_owned);
        match method {
            "launch" => Front { app: text(&p["bundle_id"]), screen: None },
            "foreground" => Front { app: text(&result["bundle_id"]), screen: None },
            "observe" => Front { app: text(&result["primary_window"]["app"]), screen: text(&result["screen_identity"]["key"]) },
            _ => Front::default(),
        }
    }
}

/// What each caller last saw in front of a device.
static SEEN: Mutex<Option<HashMap<(String, String), Front>>> = Mutex::new(None);

/// What `caller` saw in front before, with `now` kept for the next time where it says anything.
fn seen(caller: &Caller, device: &str, now: &Front) -> Front {
    let who = caller.owner.clone().unwrap_or_else(|| caller.id.clone());
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let seen = seen.get_or_insert_default();
    if seen.len() >= PLACES_MAX {
        seen.clear();
    }
    let key = (who, device.to_owned());
    let before = seen.get(&key).cloned().unwrap_or_default();
    if *now != Front::default() {
        seen.insert(key, now.clone());
    }
    before
}

/// How long the device a name stands for is remembered: `booted` and a simulator's name can change.
const NAMED_FOR: Duration = Duration::from_secs(2);

/// The device a call names, as leases key it. A device's own id is looked up once.
fn device(s: &mut Session, p: &Value) -> Option<String> {
    static KNOWN: Mutex<Option<HashMap<String, (String, Instant)>>> = Mutex::new(None);
    let named = str_param(p, "device").unwrap_or("booted");
    if sim_core::device::is_udid(named) {
        return Some(named.to_ascii_lowercase());
    }
    let asked = format!("{named}\n{}\n{}", str_param(p, "platform").unwrap_or_default(), str_param(p, "set").unwrap_or_default());
    if let Some((key, at)) = KNOWN.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|k| k.get(&asked))
        && (key == named || at.elapsed() < NAMED_FOR)
    {
        return Some(key.clone());
    }
    let key = crate::lease::device_key(s, p).ok()?;
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let known = known.get_or_insert_default();
    if known.len() >= PLACES_MAX {
        known.clear();
    }
    known.insert(asked, (key.clone(), Instant::now()));
    Some(key)
}

/// Whether the call is an action others want to hear of.
fn acts(method: &str, p: &Value) -> bool {
    crate::record::events::track_of(method).is_some()
        && !crate::catalog::call_effect(method, p).is_some_and(crate::catalog::Effect::read_only)
        && !is_drag_on(method, p)
}

/// A finger already down that moves or lifts.
fn is_drag_on(kind: &str, args: &Value) -> bool {
    matches!(kind, "touch" | "pointer" | "stylus" | "touchpad") && matches!(str_param(args, "phase"), Some("move" | "up" | "cancel"))
}

thread_local! {
    /// How many calls this thread is inside of: one a method makes is its caller's.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Who the outermost call on this thread is by.
    static CURRENT: RefCell<Option<Caller>> = const { RefCell::new(None) };
}

/// A call from its start to its end.
pub struct Call(Option<Caller>);

impl Drop for Call {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
        if self.0.is_some() {
            CURRENT.set(None);
        }
    }
}

/// Begins the call `p`: nothing is told or noted for one inside another, or one that names no device.
pub fn begin(s: &Session, method: &str, p: &Value) -> Call {
    let outermost = DEPTH.replace(DEPTH.get() + 1) == 0 && !crate::lease::inside();
    let wanted = outermost && store().is_some() && crate::lease::takes_device(method);
    let caller = wanted.then(|| Caller::of(s, p));
    if caller.is_some() {
        CURRENT.set(caller.clone());
    }
    Call(caller)
}

impl Call {
    /// Ends the call: what it did is noted, and its result has what others did. A result that can't hold a key
    /// (nothing, a list) leaves the news for the caller's next one.
    pub fn end(self, s: &mut Session, method: &str, p: &Value, result: Result<Value, String>) -> Result<Value, String> {
        let (Some(caller), Some(store)) = (&self.0, store()) else { return result };
        let Ok(mut value) = result else { return result };
        // A device that is gone has nothing to say of who used it.
        if method == "delete" {
            if let Some(device) = device(s, p) {
                store.forget(&device);
            }
            return Ok(value);
        }
        let Some(device) = device(s, p) else { return Ok(value) };
        let news = settle(store, caller, &device, acts(method, p).then_some(method), value.is_object(), now_ms());
        let mut front = Front::in_result(method, p, &value);
        let before = seen(caller, &device, &front);
        if news.others.is_empty() {
            return Ok(value);
        }
        // A caller that knows what was in front hears whether it still is. Only here, as it is a read.
        if front.app.is_none() && before.app.is_some() {
            let mut ask = json!({"device": device});
            for key in ["platform", "set"] {
                if let Some(v) = p.get(key) {
                    ask[key] = v.clone();
                }
            }
            if let Ok(now) = crate::methods::call(s, "foreground", &ask) {
                front = Front::in_result("foreground", &ask, &now);
                seen(caller, &device, &front);
            }
        }
        if let Some(o) = value.as_object_mut() {
            o.insert(KEY.into(), to_json(&news, method, &before, &front));
        }
        Ok(value)
    }
}

/// `{by: [{who, actions, last, ago_ms}], more?, app_changed?, screen_changed?}`.
fn to_json(news: &News, method: &str, before: &Front, now: &Front) -> Value {
    let mut out = json!({"by": news.others});
    if news.more {
        out["more"] = json!(true);
    }
    // The caller's own launch changed it.
    if method == "launch" {
        return out;
    }
    for (key, before, now) in [("app_changed", &before.app, &now.app), ("screen_changed", &before.screen, &now.screen)] {
        if let (Some(before), Some(now)) = (before, now) {
            out[key] = json!(before != now);
        }
    }
    out
}

/// What `caller` is told at the end of a call that `did` something, or nothing. Without `tell` its place stays
/// before the news there is.
fn settle(store: &Store, caller: &Caller, device: &str, did: Option<&str>, tell: bool, now: u64) -> News {
    let me = caller.actor();
    let (record, before, place) = if did.is_some() || caller.owner.is_some() {
        let noted = store.update(device, |a| {
            let before = caller.owner.as_deref().map_or_else(|| place(caller, device), |o| a.place_of(o));
            let news = before.map(|b| a.since(me, b, now)).unwrap_or_default();
            if let Some(what) = did {
                a.note(me, what, now);
            }
            let caught_up = tell || news.others.is_empty();
            if let Some(owner) = caller.owner.as_deref()
                && caught_up
                && a.place_of(owner) != Some(a.next())
            {
                a.told(owner, now);
            }
            (news, before, a.next())
        });
        let Ok(noted) = noted else { return News::default() };
        noted
    } else {
        let a = store.read(device);
        let before = place(caller, device);
        (before.map(|b| a.since(me, b, now)).unwrap_or_default(), before, a.next())
    };
    if caller.owner.is_none() && (tell || record.others.is_empty()) && before != Some(place) {
        set_place(caller, device, place);
    }
    if tell { record } else { News::default() }
}

/// Input a front end sent with no call (the desktop's clicks and keys): noted on a thread of its own, as the
/// front end is drawing.
pub fn note_input(device: &str, kind: &str, args: &Value) {
    if is_drag_on(kind, args) || store().is_none() {
        return;
    }
    static QUEUE: OnceLock<mpsc::Sender<(String, String, u64)>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(String, String, u64)>();
        let run = move || {
            let id = process_id().to_string();
            for (device, kind, at) in rx {
                let me = Actor { id: &id, owner: None, name: process_name() };
                if let Some(store) = store() {
                    let _ = store.update(&device, |a| a.note(me, &kind, at));
                }
            }
        };
        let _ = std::thread::Builder::new().name("simee-others".into()).spawn(run);
        tx
    });
    let key = if sim_core::device::is_udid(device) { device.to_ascii_lowercase() } else { device.to_owned() };
    let _ = queue.send((key, kind.to_owned(), now_ms()));
}

/// The longest `device_lease {action: wait}` waits.
const WAIT_MAX_S: f64 = 600.0;

/// `wait`'s `quiet_s` (5) and `timeout_s` (60).
pub fn wait_options(p: &Value) -> Result<(Duration, Duration), String> {
    let secs = |key: &str, default: f64| match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(Duration::from_secs_f64(default)),
        Some(v) => match v.as_f64().filter(|n| (0.1..=WAIT_MAX_S).contains(n)) {
            Some(n) => Ok(Duration::from_secs_f64(n)),
            None => Err(format!("{key} must be 0.1 to {WAIT_MAX_S} seconds")),
        },
    };
    Ok((secs("quiet_s", 5.0)?, secs("timeout_s", 60.0)?))
}

/// `device_lease {action: wait}`: returns once no other client has acted on the device for `quiet_s`.
pub fn wait(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (quiet, timeout) = wait_options(p)?;
    let caller = CURRENT.with_borrow(Clone::clone).unwrap_or_else(|| Caller::of(s, p));
    let device = crate::lease::device_key(s, p)?;
    let store = store().ok_or("unsupported: simee has no state directory here, so it can't tell what other clients do")?;
    let mut out = wait_on(&|| store.read(&device).last_by_others(caller.actor()), &now_ms, &std::thread::sleep, quiet, timeout);
    (out["device"], out["action"]) = (json!(device), json!("wait"));
    Ok(out)
}

fn wait_on(last: &dyn Fn() -> Option<u64>, now: &dyn Fn() -> u64, sleep: &dyn Fn(Duration), quiet: Duration, timeout: Duration) -> Value {
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let began = now();
    loop {
        let (at, last) = (now(), last());
        let waited = at.saturating_sub(began);
        let idle = last.map(|l| at.saturating_sub(l));
        let left = idle.map_or(0, |i| ms(quiet).saturating_sub(i));
        if left == 0 || waited >= ms(timeout) || sim_api_core::progress::call_canceled() {
            return json!({"quiet": left == 0, "waited_ms": waited, "last_action_ms_ago": idle});
        }
        sleep(Duration::from_millis(left.min(ms(timeout) - waited).clamp(10, 250)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_until_the_others_are_quiet() {
        let clock = Cell::new(10_000u64);
        let now = || clock.get();
        let sleep = |d: Duration| clock.set(clock.get() + d.as_millis() as u64);
        let secs = Duration::from_secs;
        let wait = |last: &dyn Fn() -> Option<u64>, timeout| wait_on(last, &now, &sleep, secs(5), timeout);
        assert_eq!(wait(&|| None, secs(60)), json!({"quiet": true, "waited_ms": 0, "last_action_ms_ago": null}));
        // Somebody who taps every second until 20 s, as the clock goes.
        let busy = || Some(clock.get().min(20_000) / 1000 * 1000);
        let done = wait(&busy, secs(60));
        assert_eq!((&done["quiet"], &done["waited_ms"], &done["last_action_ms_ago"]), (&json!(true), &json!(15_000), &json!(5_000)));
        clock.set(10_000);
        let gave_up = wait(&busy, secs(3));
        assert_eq!((&gave_up["quiet"], &gave_up["waited_ms"]), (&json!(false), &json!(3_000)));
    }
}
