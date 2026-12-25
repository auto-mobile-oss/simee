//! `prototype` on Android (#3330): a prototype spec shown, patched, dismissed and inspected on a
//! device through CtrlProxy's WebSocket protocol (`show_prototype`, `patch_prototype`,
//! `dismiss_prototype`, `inspect_prototypes`), with the spec checked by `sim_prototype`'s validator
//! before anything is sent and every landed spec kept in its revision store.
//!
//! One [`sim_android::ctrlproxy::Client`] per device lives in the process's [`State`] for that device,
//! shared by every session (an MCP client's calls run on several, #4874), opened over
//! an `adb forward` on the first call that needs the device. A dead connection is reported and
//! dropped, never replayed: the request may have run, and the next call connects afresh. `status`
//! answers from the host's own records; `await_event` reads the prototype's pushed events, kept in
//! `sim_prototype`'s per-prototype buffers so each is delivered once.
//!
//! There is one path (native: the WebSocket). `adb` has no command that shows or patches a
//! prototype, so `backend: stock` answers unsupported.

use std::collections::{BTreeSet, HashMap};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sim_android::ctrlproxy::{Client, Error as CtrlError, Reply, Timeouts};
use sim_android::{Android, Device};
use sim_core::ctrlproxy::{Incoming, Request};
use sim_core::platform::Platform;
use sim_prototype::conflict::parse_patch_reply;
use sim_prototype::events::{EventFilter, EventKey, PrototypeEvent};
use sim_prototype::patch::{PatchOptions, apply_patch, patch_touches_state};
use sim_prototype::revisions::{Operation, Patched, Platform as ShownOn, Revision, Shown};
use sim_prototype::{ValidationOptions, validate_spec, validate_value};

use crate::params::{need_str, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["prototype"];

/// How long `await_event` waits when `timeout_ms` doesn't say.
const AWAIT_DEFAULT: Duration = Duration::from_secs(10);
/// The longest `timeout_ms` an `await_event` takes.
const AWAIT_MAX: Duration = Duration::from_secs(300);

/// How long a wait holds the device's state before it lets another call in: an event to await often
/// follows a patch made from a second call.
const AWAIT_SLICE: Duration = Duration::from_millis(200);
/// How long the state is free between two slices, so a waiting call gets it.
const AWAIT_YIELD: Duration = Duration::from_millis(5);

/// What `backend: stock` answers.
const STOCK_UNSUPPORTED: &str = "prototype has no stock path: adb has no command that shows, patches or inspects a prototype; \
     they exist only in CtrlProxy's WebSocket protocol (the CtrlProxy app on the device, built by `scripts/ondevice-build.sh android`)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Show,
    Patch,
    Dismiss,
    Status,
    Inspect,
    AwaitEvent,
}

/// One call's parameters, read and checked before the device is touched.
#[derive(Clone, Debug)]
struct Plan {
    action: Action,
    id: Option<String>,
    spec: Option<Value>,
    ops: Option<Value>,
    base_revision: Option<u64>,
    wait: Duration,
    filter: EventFilter,
}

/// How long a kept connection is read for what came since the last call, and how many frames of it.
const PENDING_WAIT: Duration = Duration::from_millis(1);
const PENDING_FRAMES: usize = 256;

/// Each device's records, for the life of the process.
static DEVICES: LazyLock<Mutex<HashMap<String, Arc<Mutex<State>>>>> = LazyLock::new(Mutex::default);

fn device_state(device: &str) -> Arc<Mutex<State>> {
    lock(&DEVICES).entry(device.to_owned()).or_default().clone()
}

/// The records are whole between calls, so a panic elsewhere doesn't spoil them.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The prototype records of a device: revisions and events per device and prototype, which
/// prototypes are shown where, and the open connections.
#[derive(Default)]
pub(crate) struct State {
    revisions: sim_prototype::revisions::Revisions,
    events: sim_prototype::events::EventBuffers,
    shown: HashMap<String, BTreeSet<String>>,
    clients: HashMap<String, Client>,
}

impl State {
    /// Keeps `client` as `device`'s connection: a test's, or one a caller opened itself.
    #[cfg(test)]
    pub(crate) fn adopt(&mut self, device: &str, client: Client) {
        self.clients.insert(device.to_owned(), client);
    }
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let plan = parse(p)?;
    if str_param(p, "backend") == Some("stock") {
        return Err(STOCK_UNSUPPORTED.into());
    }
    let shared = device_state(&d.info.udid);
    crate::backend::run(
        "prototype",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| Ok(plan), |_: &mut (), plan: Plan| run_shared(&shared, &d.info.udid, &plan, || connect(android, d))),
        (|_: &mut ()| Ok(()), |_: &mut (), ()| Err::<Value, String>(STOCK_UNSUPPORTED.into())),
    )
}

fn parse(p: &Value) -> Result<Plan, String> {
    let action = match need_str(p, "action")? {
        "show" => Action::Show,
        "patch" => Action::Patch,
        "dismiss" => Action::Dismiss,
        "status" => Action::Status,
        "inspect" => Action::Inspect,
        "await_event" => Action::AwaitEvent,
        other => return Err(format!("prototype: unknown action `{other}` (show, patch, dismiss, status, inspect or await_event)")),
    };
    let present = |key: &str| p.get(key).is_some_and(|v| !v.is_null());
    let id = str_param(p, "id").map(str::to_owned);
    let all = match p.get("all") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("prototype: `all` must be true or false".into()),
    };
    let only: &[(&str, &[Action])] = &[
        ("spec", &[Action::Show]),
        ("patch", &[Action::Patch]),
        ("base_revision", &[Action::Patch]),
        ("all", &[Action::Dismiss]),
        ("timeout_ms", &[Action::AwaitEvent]),
        ("name", &[Action::AwaitEvent]),
        ("kind", &[Action::AwaitEvent]),
        ("after_sequence", &[Action::AwaitEvent]),
    ];
    for (key, actions) in only {
        if present(key) && !actions.contains(&action) {
            return Err(format!(
                "prototype: `{key}` is for `action: {}` only",
                actions.iter().map(|a| action_name(*a)).collect::<Vec<_>>().join("`, `")
            ));
        }
    }
    let mut plan = Plan { action, id, spec: None, ops: None, base_revision: None, wait: AWAIT_DEFAULT, filter: EventFilter::default() };
    match action {
        Action::Show => {
            if plan.id.is_some() {
                return Err("prototype: `show` takes the id from the spec's own `id`, not `id`".into());
            }
            plan.spec = Some(load_spec(p.get("spec").filter(|v| !v.is_null()).ok_or("prototype: `show` needs `spec`")?)?);
        }
        Action::Patch => {
            plan.id.as_ref().ok_or("prototype: `patch` needs `id`, the prototype it patches")?;
            let ops = p.get("patch").filter(|v| v.is_array()).ok_or("prototype: `patch` needs `patch`, an array of ops")?;
            plan.ops = Some(ops.clone());
            plan.base_revision = whole(p, "base_revision")?;
        }
        Action::Dismiss => {
            if plan.id.is_some() == all {
                return Err("prototype: `dismiss` needs exactly one of `id` and `all: true`".into());
            }
        }
        Action::Status => {}
        Action::Inspect => {
            if plan.id.is_some() {
                return Err("prototype: `inspect` lists every prototype the device shows; `id` is for the other actions".into());
            }
        }
        Action::AwaitEvent => {
            plan.id.as_ref().ok_or("prototype: `await_event` needs `id`, the prototype whose events it waits for")?;
            if let Some(ms) = whole(p, "timeout_ms")? {
                plan.wait = Duration::from_millis(ms).min(AWAIT_MAX);
            }
            plan.filter = EventFilter {
                after_sequence: whole(p, "after_sequence")?,
                name: str_param(p, "name").map(str::to_owned),
                kind: str_param(p, "kind").map(str::to_owned),
            };
        }
    }
    Ok(plan)
}

fn action_name(action: Action) -> &'static str {
    match action {
        Action::Show => "show",
        Action::Patch => "patch",
        Action::Dismiss => "dismiss",
        Action::Status => "status",
        Action::Inspect => "inspect",
        Action::AwaitEvent => "await_event",
    }
}

/// A whole-number parameter: absent or null is `None`, anything else that isn't one is refused.
fn whole(p: &Value, key: &str) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("prototype: `{key}` must be a whole number")),
    }
}

/// The spec as an object, validated: an inline object, JSON text, or the path of a file with it.
fn load_spec(v: &Value) -> Result<Value, String> {
    let invalid = |e: sim_prototype::ValidationError| format!("prototype: invalid spec at {}: {}", e.path, e.message);
    match v {
        Value::Object(_) => {
            validate_value(v, &ValidationOptions::default()).map_err(invalid)?;
            Ok(v.clone())
        }
        Value::String(s) => {
            let text = if s.trim_start().starts_with('{') {
                s.clone()
            } else {
                std::fs::read_to_string(s).map_err(|e| format!("prototype: can't read the spec file {s}: {e}"))?
            };
            validate_spec(&text, &ValidationOptions::default()).map_err(invalid)?;
            serde_json::from_str(&text).map_err(|e| format!("prototype: the spec isn't JSON: {e}"))
        }
        _ => Err("prototype: `spec` is an object, JSON text or the path of a spec file".into()),
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A WebSocket to the device's CtrlProxy over `adb forward` on a free host port.
fn connect(android: &Android, d: &Device) -> Result<Client, String> {
    let adb = d.adb_stock(android)?;
    let port =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|l| l.local_addr()).map_err(|e| format!("no free host port: {e}"))?.port();
    Client::connect_forwarded(&adb, port, None, Timeouts::default())
        .map_err(|e| format!("{e}; is the CtrlProxy app running on the device (`scripts/ondevice-build.sh android`)?"))
}

/// The store key of a prototype on a device: the same id on two devices has two histories.
fn store_key(device: &str, id: &str) -> String {
    format!("{device}/{id}")
}

fn event_key(device: &str, id: &str) -> EventKey {
    EventKey { session: None, device: device.to_owned(), prototype: id.to_owned() }
}

/// [`run`] on state other calls use too. A wait takes it in slices, so a `patch`, a `status` or a
/// `dismiss` from another call runs while it waits.
fn run_shared(shared: &Mutex<State>, device: &str, plan: &Plan, connect: impl Fn() -> Result<Client, String>) -> Result<Value, String> {
    if plan.action != Action::AwaitEvent {
        return run(&mut lock(shared), device, plan.clone(), connect, now_ms());
    }
    let started = Instant::now();
    loop {
        let left = plan.wait.saturating_sub(started.elapsed());
        let slice = Plan { wait: left.min(AWAIT_SLICE), ..plan.clone() };
        let mut answer = run(&mut lock(shared), device, slice, &connect, now_ms())?;
        if answer["timed_out"] == false || left <= AWAIT_SLICE || crate::call_canceled() {
            answer["waited_ms"] = json!(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
            return Ok(answer);
        }
        std::thread::sleep(AWAIT_YIELD);
    }
}

/// Runs one call on `device`'s state, opening the connection with `connect` when it needs one.
fn run(
    state: &mut State,
    device: &str,
    plan: Plan,
    connect: impl FnOnce() -> Result<Client, String>,
    now_ms: u64,
) -> Result<Value, String> {
    match plan.action {
        Action::Status => status(state, device, plan.id.as_deref()),
        Action::Show => show(state, device, plan, connect, now_ms),
        Action::Patch => patch(state, device, plan, connect, now_ms),
        Action::Dismiss => dismiss(state, device, plan, connect),
        Action::Inspect => {
            let reply = exchange(state, device, connect, Request::new("inspect_prototypes", json!({})).map_err(|e| e.to_string())?)?;
            Ok(Value::Object(reply.body))
        }
        Action::AwaitEvent => await_event(state, device, plan, connect),
    }
}

/// `device`'s connection when it still answers. One that closed since the last call (the emulator or
/// CtrlProxy restarted) is dropped: nothing was sent on it, so a new one loses nothing.
fn live(state: &mut State, device: &str) -> Option<Client> {
    let mut client = state.clients.remove(device)?;
    for _ in 0..PENDING_FRAMES {
        match client.next_event(PENDING_WAIT) {
            Ok(None) => return Some(client),
            Ok(Some(Incoming::Message { kind, body, .. })) if kind == "prototype_event" => record_event(state, device, &body),
            Ok(Some(_)) => {}
            Err(CtrlError::Closed(_) | CtrlError::Io(_)) => return None,
            Err(_) => return Some(client),
        }
    }
    Some(client)
}

/// [`live`], or a new connection from `connect`. What this server showed may be gone with the old
/// one, so the device is asked which of it is still there.
fn open(state: &mut State, device: &str, connect: impl FnOnce() -> Result<Client, String>) -> Result<Client, String> {
    if let Some(client) = live(state, device) {
        return Ok(client);
    }
    let mut client = connect()?;
    if state.shown.get(device).is_some_and(|ids| !ids.is_empty())
        && let Ok(reply) = Request::new("inspect_prototypes", json!({})).map_err(CtrlError::from).and_then(|r| client.call(r))
        && let Some(there) = reply.body.get("prototypes").and_then(Value::as_array)
        && let Some(ids) = state.shown.get_mut(device)
    {
        ids.retain(|id| there.iter().any(|p| p["id"] == id.as_str()));
    }
    Ok(client)
}

fn status(state: &mut State, device: &str, id: Option<&str>) -> Result<Value, String> {
    if let Some(client) = live(state, device) {
        state.clients.insert(device.to_owned(), client);
    }
    let connected = state.clients.contains_key(device);
    let ids: Vec<String> = match id {
        Some(id) => vec![id.to_owned()],
        None => state.shown.get(device).map(|ids| ids.iter().cloned().collect()).unwrap_or_default(),
    };
    let mut prototypes = Vec::new();
    for id in ids {
        let kept = state
            .revisions
            .history(&store_key(device, &id), None)
            .map_err(|e| format!("prototype: {}", e.to_string().replace(&format!("{device}/"), "")))?;
        let counts = state.events.get(&event_key(device, &id)).map(|b| b.status());
        prototypes.push(json!({
            "id": id,
            "shown": connected && state.shown.get(device).is_some_and(|ids| ids.contains(&id)),
            "revision": kept.last().map(|r| r.revision),
            "revisions": kept.iter().map(|r| revision_json(r)).collect::<Vec<_>>(),
            "events": counts.map(|c| json!({"pending": c.pending, "last_sequence": c.last_sequence, "dropped": c.dropped})),
        }));
    }
    let connection = state.clients.get(device);
    Ok(json!({
        "device": device,
        "connected": connection.is_some(),
        "supported_commands": connection.map(|c| c.supported_commands().to_vec()),
        "prototypes": prototypes,
    }))
}

fn revision_json(r: &Revision) -> Value {
    json!({
        "revision": r.revision,
        "operation": match r.operation { Operation::Show => "show", Operation::Patch => "patch" },
        "device_revision": r.device_revision,
        "time_ms": r.time_ms,
        "bytes": r.bytes,
    })
}

fn show(
    state: &mut State,
    device: &str,
    plan: Plan,
    connect: impl FnOnce() -> Result<Client, String>,
    now_ms: u64,
) -> Result<Value, String> {
    let spec = plan.spec.ok_or("prototype: `show` needs `spec`")?;
    let id = spec.get("id").and_then(Value::as_str).ok_or("prototype: the spec has no `id`")?.to_owned();
    // A new showing starts a new event sequence; events of the old one never reach a wait.
    state.events.buffer(&event_key(device, &id)).start_epoch();
    let request = Request::new("show_prototype", json!({"spec": spec})).map_err(|e| e.to_string())?;
    let reply = exchange(state, device, connect, request)?;
    let key = store_key(device, &id);
    state.revisions.record_show(&key, &spec, Shown { platform: Some(ShownOn::Android), ..Shown::default() }, now_ms);
    state.shown.entry(device.to_owned()).or_default().insert(id.clone());
    let revision = state.revisions.revision(&key, None, None).map_err(|e| e.to_string())?.revision;
    Ok(json!({"id": id, "revision": revision, "device": Value::Object(reply.body)}))
}

fn patch(
    state: &mut State,
    device: &str,
    plan: Plan,
    connect: impl FnOnce() -> Result<Client, String>,
    now_ms: u64,
) -> Result<Value, String> {
    let id = plan.id.ok_or("prototype: `patch` needs `id`")?;
    let ops = plan.ops.ok_or("prototype: `patch` needs `patch`")?;
    let key = store_key(device, &id);
    let latest = state.revisions.revision(&key, None, None).map_err(|e| unkeyed(&e.to_string(), device))?.clone();
    if let Some(base) = plan.base_revision {
        // A base that was never kept or has been evicted is told so; a kept one that isn't the latest is stale.
        let kept = state.revisions.revision(&key, Some(base), None).map_err(|e| unkeyed(&e.to_string(), device))?;
        if kept.revision != latest.revision {
            return Err(format!(
                "prototype: stale `base_revision` {base}: \"{id}\" is at revision {} now. Read it with `status`, rebuild the patch on it and send that revision",
                latest.revision
            ));
        }
    } else if patch_touches_state(&ops) {
        return Err(format!(
            "prototype: a patch of /state needs `base_revision`, the revision it was built on (\"{id}\" is at {})",
            latest.revision
        ));
    }
    // Checked here, so a patch the device would refuse never leaves the host.
    let patched = apply_patch(&latest.spec, &ops, PatchOptions { skip_state_tests: true })
        .map_err(|e| format!("prototype: the patch fails at {}: {}", e.path, e.message))?;
    validate_value(&patched, &ValidationOptions::default())
        .map_err(|e| format!("prototype: the patched spec is invalid at {}: {}", e.path, e.message))?;
    let request = |base: Option<u64>| {
        let mut fields = json!({"id": id, "ops": ops});
        if let Some(base) = base {
            fields["baseRevision"] = json!(base);
        }
        Request::new("patch_prototype", fields).map_err(|e| e.to_string())
    };
    // The device numbers its own revisions and a show's reply doesn't say which one it made. Older
    // than any (0) gets the number back in a conflict. A conflict names only the keys the patch
    // touches and no secure one, so what else changed is read before its number is built on.
    let mut known = latest.device_revision;
    let mut connect = Some(connect);
    let mut open_once = || connect.take().map_or_else(|| Err("prototype: the connection to CtrlProxy is gone".into()), |c| c());
    let mut asked_again = false;
    let landed = loop {
        let base = plan.base_revision.map(|_| known.unwrap_or(0));
        let reply = answer(state, device, &mut open_once, request(base)?)?;
        let fields = parse_patch_reply(&Value::Object(reply.body.clone()));
        let Some(why) = reply.refusal() else { break fields.revision };
        let Some(conflict) = fields.conflict.filter(|c| c.data.is_none()) else {
            return Err(format!("prototype: CtrlProxy: {why}"));
        };
        let held = held_state(state, device, &id, &mut open_once)?;
        let mut changed = conflict.state;
        changed.extend(held.unwrap_or_default());
        changed.retain(|name, value| !same(&latest.spec["state"][name.as_str()], value));
        let secure = secure_keys(&latest.spec, &ops);
        if changed.is_empty() && secure.is_empty() && !asked_again {
            // Nothing was changed on the device, so the patch is built on what is there.
            known = Some(conflict.revision);
            asked_again = true;
            continue;
        }
        // What the device holds becomes the latest revision, for the next patch to be built on.
        let mut spec = latest.spec.clone();
        for (name, value) in &changed {
            spec["state"][name] = value.clone();
        }
        let held = Patched { platform: Some(ShownOn::Android), device_revision: Some(conflict.revision), session: None };
        state.revisions.record_patch(&key, &spec, held, now_ms);
        let revision = state.revisions.revision(&key, None, None).map_err(|e| e.to_string())?.revision;
        let what = if secure.is_empty() {
            format!("\"{id}\"'s state changed on the device since that revision, to {}", Value::Object(changed))
        } else {
            let also = if changed.is_empty() { String::new() } else { format!("; its state is also {} now", Value::Object(changed)) };
            format!("{} may hold what the user typed: it is stored securely, so the device doesn't say{also}", secure.join(", "))
        };
        return Err(format!("prototype: {what}. That is revision {revision}: rebuild the patch on it and send it as `base_revision`"));
    };
    // A number further on than this patch's own means something else changed in between: the next
    // patch is built on the last revision whose state is known, and so finds out.
    let device_revision = match (known, landed) {
        (Some(known), Some(landed)) if landed == known + 1 => Some(landed),
        (known, _) => known,
    };
    state.revisions.record_patch(&key, &patched, Patched { platform: Some(ShownOn::Android), device_revision, session: None }, now_ms);
    let revision = state.revisions.revision(&key, None, None).map_err(|e| e.to_string())?.revision;
    Ok(json!({"id": id, "revision": revision, "device_revision": landed}))
}

/// The state `device` holds for prototype `id`, without the secure keys (it never says those);
/// `None` when its answer has none.
fn held_state(
    state: &mut State,
    device: &str,
    id: &str,
    connect: impl FnOnce() -> Result<Client, String>,
) -> Result<Option<Map<String, Value>>, String> {
    let reply = exchange(state, device, connect, Request::new("inspect_prototypes", json!({})).map_err(|e| e.to_string())?)?;
    let there = reply.body.get("prototypes").and_then(Value::as_array);
    Ok(there.and_then(|all| all.iter().find(|p| p["id"] == id)).and_then(|p| p["state"].as_object()).cloned())
}

/// The `/state` keys `ops` touch that `spec` keeps in secure storage.
fn secure_keys(spec: &Value, ops: &Value) -> Vec<String> {
    let secure = spec["storage"]["secure"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let paths: Vec<&str> = ops.as_array().into_iter().flatten().filter_map(|op| op["path"].as_str()).collect();
    secure
        .filter_map(|entry| entry.strip_prefix("state:"))
        .filter(|name| {
            let own = format!("/state/{}", name.replace('~', "~0").replace('/', "~1"));
            paths
                .iter()
                .any(|p| *p == "/state" || p.strip_prefix(own.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
        })
        .map(str::to_owned)
        .collect()
}

/// Whether two state values are the same one, whichever way a number is written.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (a, b) => a == b,
    }
}

/// A store error without the device prefix of its key.
fn unkeyed(text: &str, device: &str) -> String {
    format!("prototype: {}", text.replace(&format!("{device}/"), ""))
}

fn dismiss(state: &mut State, device: &str, plan: Plan, connect: impl FnOnce() -> Result<Client, String>) -> Result<Value, String> {
    let fields = match &plan.id {
        Some(id) => json!({"id": id}),
        None => json!({"all": true}),
    };
    exchange(state, device, connect, Request::new("dismiss_prototype", fields).map_err(|e| e.to_string())?)?;
    let gone: Vec<String> = match plan.id {
        Some(id) => state.shown.get_mut(device).map(|ids| ids.remove(&id)).filter(|had| *had).map(|_| vec![id]).unwrap_or_default(),
        None => state.shown.remove(device).map(|ids| ids.into_iter().collect()).unwrap_or_default(),
    };
    for id in &gone {
        state.events.release(&event_key(device, id));
    }
    Ok(json!({"dismissed": gone}))
}

fn await_event(state: &mut State, device: &str, plan: Plan, connect: impl FnOnce() -> Result<Client, String>) -> Result<Value, String> {
    let id = plan.id.ok_or("prototype: `await_event` needs `id`")?;
    let shown = |state: &State| match state.shown.get(device) {
        Some(ids) if ids.contains(&id) => Ok(()),
        _ => Err(format!("prototype: \"{id}\" isn't shown on this device by this server; `show` it first")),
    };
    shown(state)?;
    let key = event_key(device, &id);
    let started = Instant::now();
    let end = started + plan.wait;
    let mut client: Option<Client> = None;
    let mut connect = Some(connect);
    let answer = loop {
        if let Some(event) = state.events.buffer(&key).take(&plan.filter) {
            break Ok(event_json(&event));
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break Ok(Value::Null);
        }
        let reading = match client.as_mut() {
            Some(reading) => reading,
            None => {
                let opened = open(state, device, connect.take().ok_or("prototype: the connection was already tried")?)?;
                if let Err(gone) = shown(state) {
                    state.clients.insert(device.to_owned(), opened);
                    return Err(gone);
                }
                // Opening may have read a waiting event into the buffer: look there first.
                client = Some(opened);
                continue;
            }
        };
        match reading.next_event(left) {
            Ok(Some(Incoming::Message { kind, body, .. })) if kind == "prototype_event" => record_event(state, device, &body),
            Ok(_) => {}
            Err(e @ (CtrlError::Closed(_) | CtrlError::Io(_))) => {
                // Dead: dropped with the local, never put back, so the next call connects afresh.
                client = None;
                break Err(lost(&e));
            }
            Err(e) => {
                state.clients.extend(client.take().map(|c| (device.to_owned(), c)));
                return Err(format!("prototype: {e}"));
            }
        }
    };
    state.clients.extend(client.map(|c| (device.to_owned(), c)));
    let answer = answer?;
    Ok(
        json!({"id": id, "event": answer, "timed_out": answer.is_null(), "waited_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)}),
    )
}

fn event_json(event: &PrototypeEvent) -> Value {
    json!({"sequence": event.sequence, "kind": event.kind, "name": event.name, "payload": event.payload})
}

/// Keeps a `prototype_event` frame in its prototype's buffer.
fn record_event(state: &mut State, device: &str, body: &Map<String, Value>) {
    let (Some(id), Some(sequence), Some(kind)) =
        (body.get("id").and_then(Value::as_str), body.get("sequence").and_then(Value::as_u64), body.get("kind").and_then(Value::as_str))
    else {
        return;
    };
    let event = PrototypeEvent {
        sequence,
        kind: kind.to_owned(),
        name: body.get("name").and_then(Value::as_str).map(str::to_owned),
        payload: body.get("payload").cloned().unwrap_or(Value::Null),
    };
    state.events.buffer(&event_key(device, id)).push(event);
}

fn lost(e: &CtrlError) -> String {
    format!("prototype: {e}. The connection was dropped and nothing was replayed (the request may have run); the next call connects afresh")
}

/// One request on the device's CtrlProxy connection, for another module's method.
pub(crate) fn ask(android: &Android, d: &Device, request: Request) -> Result<Map<String, Value>, String> {
    let shared = device_state(&d.info.udid);
    exchange(&mut lock(&shared), &d.info.udid, || connect(android, d), request)
        .map(|r| r.body)
        .map_err(|e| e.strip_prefix("prototype: ").unwrap_or(&e).to_owned())
}

/// Sends `request` on `device`'s connection (opened with `connect` when there is none) and waits
/// for its reply. A connection that broke is dropped and reported.
fn exchange(state: &mut State, device: &str, connect: impl FnOnce() -> Result<Client, String>, request: Request) -> Result<Reply, String> {
    let reply = answer(state, device, connect, request)?;
    match reply.refusal() {
        Some(why) => Err(format!("prototype: CtrlProxy: {why}")),
        None => Ok(reply),
    }
}

/// [`exchange`] that also returns a refusal's reply, for what it says beside the reason.
fn answer(state: &mut State, device: &str, connect: impl FnOnce() -> Result<Client, String>, request: Request) -> Result<Reply, String> {
    let mut client = open(state, device, connect)?;
    let supported = client.supported_commands();
    if !supported.is_empty() && !supported.iter().any(|c| c == request.kind) {
        let kind = request.kind;
        state.clients.insert(device.to_owned(), client);
        return Err(format!("prototype: this CtrlProxy doesn't decode `{kind}`: update the CtrlProxy app on the device"));
    }
    let outcome = client.answer(request);
    for event in client.take_events() {
        if let Incoming::Message { kind, body, .. } = event
            && kind == "prototype_event"
        {
            record_event(state, device, &body);
        }
    }
    match outcome {
        Err(e @ (CtrlError::Closed(_) | CtrlError::Io(_))) => Err(lost(&e)),
        Err(e) => {
            state.clients.insert(device.to_owned(), client);
            Err(format!("prototype: {e}"))
        }
        Ok(reply) => {
            state.clients.insert(device.to_owned(), client);
            Ok(reply)
        }
    }
}

#[cfg(test)]
mod tests;
