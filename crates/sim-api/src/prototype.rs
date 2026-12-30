//! `prototype` (#2529): a prototype spec shown, patched, dismissed and inspected on a device, through
//! CtrlProxy's WebSocket protocol on Android (#3330) and the prototype agent in an app on an iOS
//! simulator (`show_prototype`, `patch_prototype`, `dismiss_prototype`, `inspect_prototypes`), with the
//! spec checked by `sim_prototype`'s validator before anything is sent and every landed spec kept in
//! its revision store.
//!
//! One [`Link`] per device lives in the process's [`State`] for that device, shared by every session
//! (an MCP client's calls run on several, #4874), opened on the first call that needs the device: over
//! an `adb forward` on Android, on iOS to the agent the last `prototype_launch` of this process
//! inserted. A dead connection is reported and dropped, never replayed: the request may have run, and
//! the next call connects afresh. `status` answers from the host's own records; `await_event` reads the
//! prototype's pushed events, kept in `sim_prototype`'s per-prototype buffers so each is delivered once.
//!
//! `simulate` (#4049) steps a prototype's clock, delivers a platform event or queues the next platform
//! call's outcome; `save`, `list_saved`, `delete_saved` and `clear_storage` keep prototypes on the device
//! (#2530; the first three on Android only), and `assets` on `show` and `save` sends the files a spec
//! names first.
//!
//! `media` (#4055) lists, reads, adds and removes a prototype's device media items; `simulate` of a pick or a
//! capture puts the files its result names on the device the same way.
//!
//! `define_backend`, `clear_backend`, `backend_log`, `publish` and `mock_backends` on `show` (#2532) keep the
//! mock backends its requests and channels may name, in this process ([`host::mocks`]).
//!
//! `serve` and `stop` (#2533) run a web page of the device's prototypes that follows them ([`preview`]).
//!
//! `device: host-art` (#5769) shows it as an app of its own on this host's ART instead ([`host_art`]): the same
//! requests and answers over the socket its process was started with.
//!
//! There is one path per platform (native: the socket). `adb` and `simctl` have no command that shows or
//! patches a prototype, so `backend: stock` answers unsupported.

use std::collections::{BTreeSet, HashMap};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sim_android::ctrlproxy::{Client, Reply, Timeouts};
use sim_android::{Android, Device};
use sim_core::ctrlproxy::{Incoming, Request};
use sim_core::platform::Platform;
use sim_core::spans::span;
use sim_prototype::conflict::parse_patch_reply;
use sim_prototype::events::{EventFilter, EventKey, PrototypeEvent};
use sim_prototype::media_item;
use sim_prototype::media_upload::Refusal;
use sim_prototype::mock::MockBackendDefinition;
use sim_prototype::patch::{PatchOptions, apply_patch, patch_touches_state};
use sim_prototype::revisions::{Operation, Patched, Platform as ShownOn, Revision, Shown};
use sim_prototype::simulate::PUSH_EVENT;
use sim_prototype::{ValidationOptions, validate_spec, validate_value};

use crate::params::{need_str, str_param};

mod assets;
mod host;
pub(crate) mod host_art;
mod kept;
mod link;
mod media;
mod preview;

use assets::{Asset, assets, upload};
pub(crate) use assets::{app_files, images};
use host::Host;
use host::mocks::{self, Mocks};
pub(crate) use kept::{Kept, kept};
use link::{Link, LinkError};

/// How long `await_event` waits when `timeout_ms` doesn't say.
const AWAIT_DEFAULT: Duration = Duration::from_secs(10);
/// The longest `timeout_ms` an `await_event` takes.
const AWAIT_MAX: Duration = Duration::from_secs(300);

/// How long a wait holds the device's state before it lets another call in: an event to await often
/// follows a patch made from a second call.
const AWAIT_SLICE: Duration = Duration::from_millis(200);
/// How long a read holds the device's state while a call or a channel made for a prototype is under
/// way, and while none is: what a server sent waits that long for the device.
const HOST_SLICE: Duration = Duration::from_millis(20);
const HOST_IDLE_SLICE: Duration = Duration::from_millis(50);
/// How long the state is free between two slices, so a waiting call gets it.
const AWAIT_YIELD: Duration = Duration::from_millis(5);

/// What `backend: stock` answers on Android.
const STOCK_UNSUPPORTED: &str = "prototype has no stock path: adb has no command that shows, patches or inspects a prototype; \
     they exist only in CtrlProxy's WebSocket protocol (the CtrlProxy app on the device, built by `scripts/ondevice-build.sh android`)";
/// What `backend: stock` answers on iOS.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const IOS_STOCK_UNSUPPORTED: &str = "prototype has no stock path: `simctl` has no command that shows, patches or inspects a prototype; \
     they exist only in the prototype agent that `prototype_launch` inserts into an app";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Show,
    Patch,
    Dismiss,
    Status,
    Inspect,
    AwaitEvent,
    Simulate,
    Save,
    ListSaved,
    DeleteSaved,
    ClearStorage,
    DefineBackend,
    ClearBackend,
    BackendLog,
    Publish,
    Media,
    Serve,
    Stop,
}

/// Every action, by its name.
const ACTIONS: [(&str, Action); 18] = [
    ("show", Action::Show),
    ("patch", Action::Patch),
    ("dismiss", Action::Dismiss),
    ("status", Action::Status),
    ("inspect", Action::Inspect),
    ("await_event", Action::AwaitEvent),
    ("simulate", Action::Simulate),
    ("save", Action::Save),
    ("list_saved", Action::ListSaved),
    ("delete_saved", Action::DeleteSaved),
    ("clear_storage", Action::ClearStorage),
    ("define_backend", Action::DefineBackend),
    ("clear_backend", Action::ClearBackend),
    ("backend_log", Action::BackendLog),
    ("publish", Action::Publish),
    ("media", Action::Media),
    ("serve", Action::Serve),
    ("stop", Action::Stop),
];

/// What `simulate` sends.
#[derive(Clone, Debug)]
enum Injection {
    Clock(u64),
    Event(String, Value),
    Outcome(String, Value),
    /// A pick or a capture that these files answer.
    Files(String, Vec<media::HostFile>),
}

/// What is asked of a mock backend.
#[derive(Clone, Debug, PartialEq)]
enum Mocked {
    Clear,
    Log(u64),
    Publish(String, Value),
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
    inject: Option<Injection>,
    assets: Vec<Asset>,
    label: Option<String>,
    icon: Option<String>,
    pin: bool,
    /// A `show` that starts over even when the prototype is on screen.
    reset: bool,
    /// The mock backends to define, by id.
    backends: Vec<(String, MockBackendDefinition)>,
    /// The mock backend an action is on, and what is asked of it.
    mocked: Option<(String, Mocked)>,
    media: Option<media::Ask>,
    /// The app of its own a push goes to, running or not (#4093).
    app: Option<String>,
}

impl Plan {
    /// The app, the prototype and the push of a `simulate` that names an app.
    fn app_push(&self) -> Option<(&str, &str, &Value)> {
        match (&self.app, &self.id, &self.inject) {
            (Some(app), Some(id), Some(Injection::Event(_, push))) => Some((app, id, push)),
            _ => None,
        }
    }
}

/// What a push to an app of the prototype's own answers.
fn pushed(app: &str, id: &str, answer: &Value) -> Value {
    json!({"id": id, "bundle_id": app, "delivered": PUSH_EVENT, "simulated": true, "handled": answer["handled"], "delivery": answer["delivery"]})
}

/// How often a connection that shows a prototype is read between calls, and for how long. CtrlProxy pings
/// every 15 s, closes a connection that answered none for 60 s, and dismisses what it showed.
const KEEP_EVERY: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(5) };
const KEEP_WAIT: Duration = Duration::from_millis(20);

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
    clients: HashMap<String, Link>,
    /// The shown prototypes whose spec asks the host to make calls or keep channels.
    hosted: BTreeSet<String>,
    /// What is done for them, on the open connection.
    host: Option<Host>,
    /// Whether [`keep`] runs for the device.
    kept: bool,
    /// The mock backends their requests and channels may name.
    mocks: Mocks,
    /// The images last sent to the device, for the web preview.
    images: Vec<assets::Image>,
    preview: Option<preview::Preview>,
}

impl State {
    /// Whether `device` shows a prototype over an open connection.
    fn shows(&self, device: &str) -> bool {
        self.clients.contains_key(device) && self.shown.get(device).is_some_and(|ids| !ids.is_empty())
    }

    /// Whether a prototype shown on `device` may ask the host for something.
    fn wants_host(&self, device: &str) -> bool {
        self.shown.get(device).is_some_and(|ids| ids.iter().any(|id| self.hosted.contains(id)))
    }

    /// Takes note of what `id`'s spec, now on `device`, asks of the host, and stops what prototypes
    /// it took the place of had started.
    fn note_host(&mut self, device: &str, id: &str, spec: &Value) {
        if sim_prototype::host::uses_host(spec) {
            self.hosted.insert(id.to_owned());
            self.start_host();
        } else {
            self.hosted.remove(id);
        }
        if let Some(host) = self.host.as_mut() {
            let shown = self.shown.get(device);
            host.cancel(|prototype| shown.is_none_or(|ids| !ids.contains(prototype)));
        }
    }

    /// The host's side of the open connection.
    fn start_host(&mut self) -> &mut Host {
        self.host.get_or_insert_with(|| Host::new(self.mocks.clone()))
    }

    /// Keeps `client` as `device`'s connection: a test's, or one a caller opened itself.
    #[cfg(test)]
    pub(crate) fn adopt(&mut self, device: &str, client: impl Into<Link>) {
        self.clients.insert(device.to_owned(), client.into());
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
        (
            |_: &mut ()| Ok(plan),
            |_: &mut (), plan: Plan| match plan.app_push() {
                Some((app, id, push)) => {
                    let answer = d.adb(android)?.prototype_push(app, id, &push.to_string()).map_err(|e| format!("prototype: {e}"))?;
                    Ok(pushed(app, id, &answer))
                }
                None => run_shared(&shared, &d.info.udid, &plan, || connect(android, d)),
            },
        ),
        (|_: &mut ()| Ok(()), |_: &mut (), ()| Err::<Value, String>(STOCK_UNSUPPORTED.into())),
    )
}

/// The prototype agents this process inserted: per simulator, the last launch's.
#[cfg(target_os = "macos")]
static AGENTS: LazyLock<Mutex<HashMap<String, Launched>>> = LazyLock::new(Mutex::default);

/// An app `prototype_launch` started, and how to reach the agent in it.
#[cfg(target_os = "macos")]
#[derive(Clone, Debug)]
pub(crate) struct Launched {
    pub bundle: String,
    pub port: u16,
    pub token: String,
    /// The app's data container on this Mac, when it was found.
    pub container: Option<std::path::PathBuf>,
}

/// Records that `app` runs on simulator `udid` with the agent in it: `prototype` talks to it from now on.
#[cfg(target_os = "macos")]
pub(crate) fn launched(udid: &str, app: Launched) {
    lock(&AGENTS).insert(udid.to_owned(), app);
    // The connection is to the last app's agent, which went with it or shows behind this one.
    let shared = device_state(udid);
    let mut state = lock(&shared);
    state.clients.remove(udid);
    state.shown.remove(udid);
    state.host = None;
}

/// `prototype` on an iOS simulator. `push` sends an app an APNs payload.
#[cfg(target_os = "macos")]
pub(crate) fn call_ios(udid: &str, p: &Value, push: impl Fn(&str, &Value) -> Result<(), String>) -> Result<Value, String> {
    let plan = parse(p)?;
    if str_param(p, "backend") == Some("stock") {
        return Err(IOS_STOCK_UNSUPPORTED.into());
    }
    refuse_saving(&plan)?;
    let shared = device_state(udid);
    crate::backend::run(
        "prototype",
        Platform::Ios,
        p,
        &mut (),
        |_| None,
        (
            |_: &mut ()| Ok(plan),
            |_: &mut (), plan: Plan| match plan.app_push() {
                Some((app, id, data)) if !reaches(&shared, udid, app) => {
                    let payload = sim_prototype::simulate::apns(id, data, &push_id()).map_err(|e| format!("prototype: {e}"))?;
                    push(app, &payload).map_err(|e| format!("prototype: {e}"))?;
                    Ok(pushed(app, id, &json!({"handled": false, "delivery": "notification"})))
                }
                _ => run_shared(&shared, udid, &plan, || connect_agent(udid)),
            },
        ),
        (|_: &mut ()| Ok(()), |_: &mut (), ()| Err::<Value, String>(IOS_STOCK_UNSUPPORTED.into())),
    )
}

/// Whether the agent of the last app launched on `udid` is `app`'s and answers.
#[cfg(target_os = "macos")]
fn reaches(shared: &Mutex<State>, udid: &str, app: &str) -> bool {
    if !lock(&AGENTS).get(udid).is_some_and(|a| a.bundle == app) {
        return false;
    }
    // A kept connection may be one to an app that has quit: ask over a fresh one.
    let Ok(client) = connect_agent(udid) else { return false };
    lock(shared).clients.insert(udid.to_owned(), client);
    true
}

/// A name for one push's notification.
#[cfg(target_os = "macos")]
fn push_id() -> String {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("push-{:x}-{:x}-{n}", now_ms(), std::process::id())
}

/// An iOS prototype lives in the app the agent is in: there is no home for one that is kept.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn refuse_saving(plan: &Plan) -> Result<(), String> {
    match plan.action {
        Action::Save | Action::ListSaved | Action::DeleteSaved => Err(format!(
            "prototype: `{}` is Android only: an iOS prototype is drawn inside the app `prototype_launch` started and none is kept without it",
            action_name(plan.action)
        )),
        _ => Ok(()),
    }
}

/// A connection to the agent in the app this process last launched with one on `udid`.
#[cfg(target_os = "macos")]
fn connect_agent(udid: &str) -> Result<Link, String> {
    let app = lock(&AGENTS).get(udid).cloned().ok_or(
        "prototype: no app here has the prototype agent: start yours with `prototype_launch` first, from the same server \
         (`simee serve` or `simee mcp`)",
    )?;
    let t = Timeouts::default();
    let agent = link::Agent::connect(app.port, &app.token, t.connect, t.call).map_err(|e| {
        format!(
            "prototype: the prototype agent in {} doesn't answer ({e}): if the app has quit, start it with `prototype_launch` again",
            app.bundle
        )
    })?;
    Ok(Link::Agent(Box::new(agent.in_container(app.container.as_deref()))))
}

fn parse(p: &Value) -> Result<Plan, String> {
    let name = need_str(p, "action")?;
    let action = ACTIONS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, a)| *a)
        .ok_or_else(|| format!("prototype: unknown action `{name}` ({})", ACTIONS.map(|(n, _)| n).join(", ")))?;
    let present = |key: &str| p.get(key).is_some_and(|v| !v.is_null());
    let id = str_param(p, "id").map(str::to_owned);
    let flag = |key: &str| match p.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("prototype: `{key}` must be true or false")),
    };
    let all = flag("all")?;
    let only: &[(&str, &[Action])] = &[
        ("spec", &[Action::Show, Action::Save]),
        ("patch", &[Action::Patch]),
        ("base_revision", &[Action::Patch]),
        ("all", &[Action::Dismiss]),
        ("timeout_ms", &[Action::AwaitEvent]),
        ("name", &[Action::AwaitEvent]),
        ("kind", &[Action::AwaitEvent]),
        ("after_sequence", &[Action::AwaitEvent]),
        ("advance_time_ms", &[Action::Simulate]),
        ("event", &[Action::Simulate]),
        ("data", &[Action::Simulate]),
        ("call", &[Action::Simulate]),
        ("outcome", &[Action::Simulate]),
        ("bundle_id", &[Action::Simulate]),
        ("assets", &[Action::Show, Action::Save]),
        ("label", &[Action::Save]),
        ("icon", &[Action::Save]),
        ("pin", &[Action::Save]),
        ("mock_backends", &[Action::Show]),
        ("reset", &[Action::Show]),
        ("backend_id", &[Action::DefineBackend, Action::ClearBackend, Action::BackendLog, Action::Publish]),
        ("definition", &[Action::DefineBackend]),
        ("since", &[Action::BackendLog]),
        ("room", &[Action::Publish]),
        ("frame", &[Action::Publish]),
        ("op", &[Action::Media]),
        ("files", &[Action::Media]),
        ("into", &[Action::Media]),
        ("item", &[Action::Media]),
        ("path", &[Action::Media]),
    ];
    for (key, actions) in only {
        if present(key) && !actions.contains(&action) {
            return Err(format!(
                "prototype: `{key}` is for `action: {}` only",
                actions.iter().map(|a| action_name(*a)).collect::<Vec<_>>().join("`, `")
            ));
        }
    }
    let mut plan = Plan {
        action,
        id,
        spec: None,
        ops: None,
        base_revision: None,
        wait: AWAIT_DEFAULT,
        filter: EventFilter::default(),
        inject: None,
        assets: Vec::new(),
        label: None,
        icon: None,
        pin: false,
        reset: false,
        backends: Vec::new(),
        mocked: None,
        media: None,
        app: None,
    };
    match action {
        Action::Show | Action::Save => {
            if plan.id.is_some() {
                return Err(format!("prototype: `{name}` takes the id from the spec's own `id`, not `id`"));
            }
            let spec = p.get("spec").filter(|v| !v.is_null()).ok_or_else(|| format!("prototype: `{name}` needs `spec`"))?;
            plan.spec = Some(load_spec(spec, action == Action::Save)?);
            if let Some(why) = plan.spec.as_ref().and_then(media_item::literal_in_spec) {
                return Err(format!("prototype: invalid spec at {why}"));
            }
            plan.assets = assets(p.get("assets"))?;
            match p.get("mock_backends") {
                None | Some(Value::Null) => {}
                Some(Value::Object(all)) => plan.backends = mocks::check(all).map_err(|e| format!("prototype: {e}"))?,
                Some(_) => return Err("prototype: `mock_backends` is an object, {backend_id: definition}".into()),
            }
            plan.pin = flag("pin")?;
            plan.reset = flag("reset")?;
            plan.label = str_param(p, "label").map(str::to_owned);
            if plan.label.as_ref().is_some_and(|l| l.is_empty() || l.encode_utf16().count() > 120) {
                return Err("prototype: `label` is 1 to 120 characters".into());
            }
            plan.icon = str_param(p, "icon").map(str::to_owned);
            if let Some(icon) = &plan.icon
                && !plan.assets.iter().any(|a| a.id == *icon && a.kind.mime.starts_with("image/"))
            {
                return Err(format!("prototype: `icon` names an image given in this call's `assets`; `{icon}` isn't one"));
            }
        }
        Action::Patch => {
            plan.id.as_ref().ok_or("prototype: `patch` needs `id`, the prototype it patches")?;
            let ops = p.get("patch").filter(|v| v.is_array()).ok_or("prototype: `patch` needs `patch`, an array of ops")?;
            if let Some(why) = media_item::literal_in_ops(ops) {
                return Err(format!("prototype: {why}"));
            }
            plan.ops = Some(ops.clone());
            plan.base_revision = whole(p, "base_revision")?;
        }
        Action::Dismiss => {
            if plan.id.is_some() == all {
                return Err("prototype: `dismiss` needs exactly one of `id` and `all: true`".into());
            }
        }
        Action::Status | Action::Serve => {}
        Action::Stop => {
            if plan.id.is_some() {
                let why = "prototype: `stop` ends the device's preview server and takes no `id`; `dismiss` takes a prototype away";
                return Err(sim_core::error_detail::coded("bad_request", why));
            }
        }
        Action::Inspect | Action::ListSaved => {
            if plan.id.is_some() {
                return Err(format!("prototype: `{name}` lists every prototype; `id` is for the other actions"));
            }
        }
        Action::DeleteSaved | Action::ClearStorage => {
            plan.id.as_ref().ok_or_else(|| format!("prototype: `{name}` needs `id`, the prototype's"))?;
        }
        Action::DefineBackend | Action::ClearBackend | Action::BackendLog | Action::Publish => {
            if plan.id.is_some() {
                return Err(format!("prototype: `{name}` takes the backend's `backend_id`, not `id`"));
            }
            let backend = str_param(p, "backend_id").ok_or_else(|| format!("prototype: `{name}` needs `backend_id`"))?.to_owned();
            let ask = match action {
                Action::ClearBackend => Mocked::Clear,
                Action::BackendLog => Mocked::Log(whole(p, "since")?.unwrap_or(0)),
                Action::Publish => {
                    let room = str_param(p, "room").filter(|r| r.starts_with('/')).ok_or("prototype: `publish` needs `room`, a path")?;
                    Mocked::Publish(room.to_owned(), p.get("frame").ok_or("prototype: `publish` needs `frame`")?.clone())
                }
                _ => {
                    let given = p.get("definition").filter(|v| !v.is_null()).ok_or("prototype: `define_backend` needs `definition`")?;
                    let all = Map::from_iter([(backend, definition(given)?)]);
                    plan.backends = mocks::check(&all).map_err(|e| format!("prototype: {e}"))?;
                    return Ok(plan);
                }
            };
            plan.mocked = Some((backend, ask));
        }
        Action::Simulate => {
            plan.id.as_ref().ok_or("prototype: `simulate` needs `id`, the prototype it reaches")?;
            plan.inject = Some(injection(p)?);
            plan.app = str_param(p, "bundle_id").map(str::to_owned);
            let push = matches!(&plan.inject, Some(Injection::Event(event, _)) if event == PUSH_EVENT);
            if plan.app.is_some() && !push {
                return Err(format!("prototype: `bundle_id`, an app of the prototype's own, goes with `event: {PUSH_EVENT}` only"));
            }
        }
        Action::Media => {
            plan.id.as_ref().ok_or("prototype: `media` needs `id`, the prototype whose items these are")?;
            plan.media = Some(media::ask(p)?);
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
    ACTIONS.iter().find(|(_, a)| *a == action).map_or("", |(n, _)| n)
}

/// What `simulate` is asked to send: exactly one of a clock step, an event and a call's outcome.
fn injection(p: &Value) -> Result<Injection, String> {
    let given = |key: &str| p.get(key).filter(|v| !v.is_null());
    let ms = whole(p, "advance_time_ms")?;
    let (event, call) = (str_param(p, "event"), str_param(p, "call"));
    if event.is_none() && given("data").is_some() {
        return Err("prototype: `data` goes with `event`".into());
    }
    if call.is_none() && given("outcome").is_some() {
        return Err("prototype: `outcome` goes with `call`".into());
    }
    let out = match (ms, event, call) {
        (Some(ms), None, None) if (1..=sim_prototype::simulate::MAX_ADVANCE_MS).contains(&ms) => return Ok(Injection::Clock(ms)),
        (Some(_), None, None) => {
            return Err(format!("prototype: `advance_time_ms` is 1 to {}", sim_prototype::simulate::MAX_ADVANCE_MS));
        }
        (None, Some(event), None) => {
            let data = given("data").ok_or("prototype: `event` needs `data`, its payload (an object)")?;
            sim_prototype::simulate::check_event(event, data).map(|()| Injection::Event(event.to_owned(), data.clone()))
        }
        (None, None, Some(call)) => {
            let outcome = given("outcome").ok_or("prototype: `call` needs `outcome`, {result} or {error: {code, message?}}")?;
            sim_prototype::simulate::check_outcome(call, outcome).map_err(|e| format!("prototype: {e}"))?;
            if let Some(result) = outcome.get("result").filter(|_| media_item::most_files(call).is_some()) {
                let files = media_item::result_files(call, result).map_err(|e| format!("prototype: {e}"))?;
                return Ok(Injection::Files(call.to_owned(), media::read(&files)?));
            }
            Ok(Injection::Outcome(call.to_owned(), outcome.clone()))
        }
        _ => {
            return Err(
                "prototype: `simulate` needs exactly one of `advance_time_ms`, `event` (with `data`) and `call` (with `outcome`)".into()
            );
        }
    };
    out.map_err(|e| format!("prototype: {e}"))
}

/// A whole-number parameter: absent or null is `None`, anything else that isn't one is refused.
fn whole(p: &Value, key: &str) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("prototype: `{key}` must be a whole number")),
    }
}

/// The spec as an object, validated: an inline object, JSON text, or the path of a file with it.
/// `large` is the 4 MiB budget of a prototype that opens in an activity, as a saved one does; the
/// overlay `show` draws in takes 1 MiB.
pub(crate) fn load_spec(v: &Value, large: bool) -> Result<Value, String> {
    let options = ValidationOptions { large_budget: large, ..ValidationOptions::default() };
    let invalid = |e: sim_prototype::ValidationError| format!("prototype: invalid spec at {}: {}", e.path, e.message);
    match v {
        Value::Object(_) => {
            validate_value(v, &options).map_err(invalid)?;
            Ok(v.clone())
        }
        Value::String(s) => {
            let text = if s.trim_start().starts_with('{') {
                s.clone()
            } else {
                std::fs::read_to_string(s).map_err(|e| format!("prototype: can't read the spec file {s}: {e}"))?
            };
            validate_spec(&text, &options).map_err(invalid)?;
            serde_json::from_str(&text).map_err(|e| format!("prototype: the spec isn't JSON: {e}"))
        }
        _ => Err("prototype: `spec` is an object, JSON text or the path of a spec file".into()),
    }
}

/// A mock backend's definition: an object, JSON text or the path of a file.
fn definition(v: &Value) -> Result<Value, String> {
    let Some(s) = v.as_str() else { return Ok(v.clone()) };
    let text = if s.trim_start().starts_with('{') {
        s.to_owned()
    } else {
        std::fs::read_to_string(s).map_err(|e| format!("prototype: can't read the definition file {s}: {e}"))?
    };
    serde_json::from_str(&text).map_err(|e| format!("prototype: the definition isn't JSON: {e}"))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A WebSocket to the device's CtrlProxy over `adb forward` on a free host port.
fn connect(android: &Android, d: &Device) -> Result<Link, String> {
    let adb = d.adb_stock(android)?;
    let port =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|l| l.local_addr()).map_err(|e| format!("no free host port: {e}"))?.port();
    Client::connect_forwarded(&adb, port, None, Timeouts::default())
        .map(Link::from)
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
fn run_shared(shared: &Arc<Mutex<State>>, device: &str, plan: &Plan, connect: impl Fn() -> Result<Link, String>) -> Result<Value, String> {
    if plan.action != Action::AwaitEvent {
        let mut state = lock(shared);
        let answer = run(&mut state, device, plan.clone(), connect, now_ms());
        if let Some(host) = state.host.as_mut().filter(|h| !h.pumped) {
            host.pumped = true;
            let (shared, device, serial) = (shared.clone(), device.to_owned(), host.serial);
            std::thread::spawn(move || pump(&shared, &device, serial));
        }
        if !state.kept && state.shows(device) {
            state.kept = true;
            let (shared, device) = (shared.clone(), device.to_owned());
            std::thread::spawn(move || keep(&shared, &device));
        }
        return answer;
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

/// Reads `device`'s connection between calls for as long as it shows a prototype. That answers the device's
/// pings, without which it closes the connection and takes the prototype off the screen. [`pump`] does it
/// more often while a prototype asks for the host.
fn keep(shared: &Mutex<State>, device: &str) {
    loop {
        std::thread::sleep(KEEP_EVERY);
        let mut state = lock(shared);
        if !state.shows(device) {
            state.kept = false;
            return;
        }
        if state.host.is_none() {
            serve(&mut state, device, KEEP_WAIT);
        }
    }
}

/// Serves the prototypes on `device` between calls: reads what they ask of the host and sends what
/// came of it, until none asks for anything or the connection `serial` names is gone.
fn pump(shared: &Mutex<State>, device: &str, serial: u64) {
    loop {
        {
            let mut state = lock(shared);
            let Some(host) = state.host.as_ref().filter(|h| h.serial == serial) else { return };
            let slice = if host.busy() { HOST_SLICE } else { HOST_IDLE_SLICE };
            if !host.busy() && !state.wants_host(device) {
                state.host = None;
                return;
            }
            serve(&mut state, device, slice);
        }
        std::thread::sleep(AWAIT_YIELD);
    }
}

/// One round of [`pump`]: a wait of up to `slice` for the device, and every frame that is ready.
fn serve(state: &mut State, device: &str, slice: Duration) {
    let Some(mut client) = state.clients.remove(device) else {
        state.host = None;
        return;
    };
    let mut wait = slice;
    for _ in 0..PENDING_FRAMES {
        match client.next_event(wait) {
            Ok(None) | Err(LinkError::Failed(_)) => break,
            Ok(Some(frame)) => on_frame(state, device, frame),
            Err(LinkError::Dead(_)) => {
                state.host = None;
                return;
            }
        }
        wait = PENDING_WAIT;
    }
    if answer_host(state, &mut client) {
        state.clients.insert(device.to_owned(), client);
    }
}

/// Sends the device what its prototypes' calls and channels gave. False when the connection is gone.
fn answer_host(state: &mut State, client: &mut Link) -> bool {
    let frames = state.host.as_mut().map(Host::frames).unwrap_or_default();
    for frame in frames {
        if let Err(LinkError::Dead(_)) = client.push(&frame) {
            state.host = None;
            return false;
        }
    }
    true
}

/// A frame the device sent unasked: a prototype's event is kept, what it asks of the host is done.
fn on_frame(state: &mut State, device: &str, frame: Incoming) {
    let Incoming::Message { kind, body, .. } = frame else { return };
    if kind == "prototype_event" {
        record_event(state, device, &body);
    } else if sim_prototype::host::is_for_host(&kind) {
        state.start_host().handle(&kind, &body);
    }
}

/// Runs one call on `device`'s state, opening the connection with `connect` when it needs one.
fn run(state: &mut State, device: &str, plan: Plan, connect: impl FnOnce() -> Result<Link, String>, now_ms: u64) -> Result<Value, String> {
    // One connection serves every message of a call, files included.
    let mut connect = Some(connect);
    let mut connect = || connect.take().map_or_else(|| Err("prototype: the connection was lost during the call".into()), |c| c());
    let recorded = matches!(plan.action, Action::Show | Action::Patch);
    let media = matches!(plan.action, Action::Media);
    let answer = match plan.action {
        Action::Media => media::run(state, device, plan, &mut connect, now_ms),
        Action::Status => status(state, device, plan.id.as_deref()),
        Action::Show => show(state, device, plan, connect, now_ms),
        Action::Patch => patch(state, device, plan, connect, now_ms),
        Action::Dismiss => dismiss(state, device, plan, connect),
        Action::Inspect => {
            let reply = exchange(state, device, connect, Request::new("inspect_prototypes", json!({})).map_err(|e| e.to_string())?)?;
            Ok(Value::Object(reply.body))
        }
        Action::Serve => preview::serve(state, device, plan.id.as_deref()),
        Action::Stop => Ok(preview::stop(state)),
        Action::Simulate => simulate(state, device, plan, connect),
        Action::Save => save(state, device, plan, connect),
        Action::ListSaved => {
            let body = send(state, device, connect, "list_saved_prototypes", json!({}))?;
            Ok(json!({"saved": body.get("savedPrototypes").cloned().unwrap_or_else(|| json!([]))}))
        }
        Action::DeleteSaved => {
            send(state, device, connect, "delete_saved_prototype", json!({"id": plan.id}))?;
            Ok(json!({"id": plan.id, "deleted": true}))
        }
        Action::ClearStorage => {
            let body = send(state, device, connect, "clear_prototype_storage", json!({"id": plan.id}))?;
            Ok(json!({"id": plan.id, "cleared": body.get("cleared").cloned().unwrap_or(json!(0))}))
        }
        Action::AwaitEvent => await_event(state, device, plan, connect),
        Action::DefineBackend | Action::ClearBackend | Action::BackendLog | Action::Publish => {
            mocked(&state.mocks, plan).map_err(|e| format!("prototype: {e}"))
        }
    };
    let answer = answer.map(|mut answer| {
        if recorded && let Some(link) = state.clients.get(device) {
            answer["via"] = json!(link.via());
        }
        answer
    });
    // `media {op: inject, into}` patches the spec, and then answers its revision.
    let patched = media && answer.as_ref().is_ok_and(|a| a.get("revision").is_some());
    if let Some(preview) = state.preview.as_ref().filter(|_| recorded || patched) {
        // A refused patch too: it may have recorded what the device holds.
        preview.changed();
    }
    answer
}

/// An action on a mock backend, which is this process's alone: the device isn't asked.
fn mocked(mocks: &Mocks, plan: Plan) -> Result<Value, String> {
    let Some((id, ask)) = plan.mocked else {
        let id = plan.backends.first().map(|(id, _)| id.clone()).ok_or("there is no backend to define")?;
        mocks.define(plan.backends)?;
        return Ok(json!({"backend": mocks.describe(&id)?}));
    };
    let origin = sim_prototype::mock::origin(&id);
    Ok(match ask {
        Mocked::Clear => json!({"backend": {"id": id, "origin": origin, "cleared": mocks.clear(&id)}}),
        Mocked::Log(since) => json!({"backend_log": mocks.log(&id, since)?}),
        Mocked::Publish(room, frame) => json!({"backend": {"id": id, "origin": origin, "delivered": mocks.publish(&id, &room, &frame)?}}),
    })
}

/// One request of `kind`, and the fields of its reply.
fn send(
    state: &mut State,
    device: &str,
    connect: impl FnOnce() -> Result<Link, String>,
    kind: &'static str,
    fields: Value,
) -> Result<Map<String, Value>, String> {
    exchange(state, device, connect, Request::new(kind, fields).map_err(|e| e.to_string())?).map(|r| r.body)
}

fn simulate(state: &mut State, device: &str, plan: Plan, mut connect: impl FnMut() -> Result<Link, String>) -> Result<Value, String> {
    let id = plan.id;
    match plan.inject.ok_or("prototype: `simulate` has nothing to send")? {
        Injection::Clock(ms) => {
            let (mut advanced, mut fired) = (0, None);
            for step in sim_prototype::simulate::advance_steps(ms) {
                let body = send(state, device, &mut connect, "advance_prototype_clock", json!({"id": id, "advanceTimeMs": step}))
                    .map_err(|e| if advanced == 0 { e } else { format!("{e} (the clock had stepped {advanced} of {ms} ms by then)") })?;
                advanced += step;
                if let Some(n) = body.get("fired").and_then(Value::as_u64) {
                    fired = Some(fired.unwrap_or(0) + n);
                }
            }
            Ok(json!({"id": id, "advanced_ms": ms, "fired": fired, "simulated": true}))
        }
        Injection::Event(event, data) => {
            let push = event == PUSH_EVENT;
            let body = send(state, device, connect, "simulate_prototype_platform", json!({"id": id, "event": event, "data": data}))?;
            let mut out = json!({"id": id, "delivered": event, "simulated": true});
            if push {
                out["handled"] = body.get("pushHandled").cloned().unwrap_or(Value::Null);
                out["delivery"] = body.get("pushDelivery").cloned().unwrap_or(Value::Null);
            }
            Ok(out)
        }
        Injection::Outcome(call, outcome) => {
            send(state, device, connect, "queue_prototype_call_outcome", json!({"id": id, "call": call, "outcome": outcome}))?;
            Ok(json!({"id": id, "queued": call, "simulated": true}))
        }
        Injection::Files(call, files) => media::answer_with(state, device, &id.unwrap_or_default(), &call, &files, &mut connect),
    }
}

/// Saves a spec on the device, with a home-screen shortcut when `pin` asks for one.
fn save(state: &mut State, device: &str, plan: Plan, mut connect: impl FnMut() -> Result<Link, String>) -> Result<Value, String> {
    let spec = plan.spec.ok_or("prototype: `save` needs `spec`")?;
    let id = spec.get("id").and_then(Value::as_str).ok_or("prototype: the spec has no `id`")?.to_owned();
    let uploaded = upload(state, device, &plan.assets, &mut connect)?;
    let mut fields = json!({"spec": spec, "label": plan.label.as_deref().unwrap_or(&id)});
    if let Some(icon) = &plan.icon {
        fields["icon"] = json!(icon);
    }
    let body = send(state, device, &mut connect, "save_prototype", fields)?;
    let mut out = json!({"id": id, "saved": body.get("saved"), "uploaded": uploaded.ids});
    uploaded.note(&mut out);
    if plan.pin {
        let saved = body.get("saved").and_then(|s| s.get("id")).and_then(Value::as_str).unwrap_or(&id);
        let mut fields = json!({"id": saved});
        if let Some(icon) = &plan.icon {
            fields["icon"] = json!(icon);
        }
        // Saved by now, so a launcher that won't pin is told, not a failed save.
        match send(state, device, &mut connect, "pin_saved_prototype", fields) {
            Ok(body) => out["pin"] = body.get("pin").cloned().unwrap_or(Value::Null),
            Err(e) => out["pin_error"] = json!(e.strip_prefix("prototype: ").unwrap_or(&e)),
        }
    }
    Ok(out)
}

/// `device`'s connection when it still answers. One that closed since the last call (the emulator or
/// CtrlProxy restarted) is dropped: nothing was sent on it, so a new one loses nothing.
fn live(state: &mut State, device: &str) -> Option<Link> {
    let mut client = state.clients.remove(device)?;
    for _ in 0..PENDING_FRAMES {
        match client.next_event(PENDING_WAIT) {
            Ok(None) => return Some(client),
            Ok(Some(frame)) => on_frame(state, device, frame),
            Err(LinkError::Dead(_)) => {
                state.host = None;
                return None;
            }
            Err(_) => return Some(client),
        }
    }
    Some(client)
}

/// [`live`], or a new connection from `connect`. What this server showed may be gone with the old
/// one, so the device is asked which of it is still there.
fn open(state: &mut State, device: &str, connect: impl FnOnce() -> Result<Link, String>) -> Result<Link, String> {
    if let Some(client) = live(state, device) {
        return Ok(client);
    }
    let mut client = connect()?;
    if state.shown.get(device).is_some_and(|ids| !ids.is_empty())
        && let Ok(request) = Request::new("inspect_prototypes", json!({}))
        && let Ok(reply) = client.answer(request)
        && reply.refusal().is_none()
        && let Some(there) = reply.body.get("prototypes").and_then(Value::as_array)
        && let Some(ids) = state.shown.get_mut(device)
    {
        ids.retain(|id| there.iter().any(|p| p["id"] == id.as_str()));
    }
    if state.wants_host(device) {
        state.start_host();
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
        "supported_commands": connection.map(|c| c.supported().to_vec()),
        "prototypes": prototypes,
        "mock_backends": state.mocks.ids(),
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
    mut connect: impl FnMut() -> Result<Link, String>,
    now_ms: u64,
) -> Result<Value, String> {
    let spec = plan.spec.ok_or("prototype: `show` needs `spec`")?;
    let id = spec.get("id").and_then(Value::as_str).ok_or("prototype: the spec has no `id`")?.to_owned();
    state.mocks.define(plan.backends).map_err(|e| format!("prototype: {e}"))?;
    // A new showing starts a new event sequence; events of the old one never reach a wait.
    state.events.buffer(&event_key(device, &id)).start_epoch();
    let uploaded = upload(state, device, &plan.assets, &mut connect)?;
    let mut body = json!({"spec": spec});
    if plan.reset {
        body["reset"] = json!(true);
    }
    let request = Request::new("show_prototype", body).map_err(|e| e.to_string())?;
    let reply = exchange(state, device, &mut connect, request)?;
    let key = store_key(device, &id);
    state.revisions.record_show(&key, &spec, Shown { platform: shown_on(state, device), ..Shown::default() }, now_ms);
    let on_ios = shown_on(state, device) == Some(ShownOn::Ios);
    let shown = state.shown.entry(device.to_owned()).or_default();
    if on_ios {
        // The agent holds one prototype: this one took the last one's place.
        shown.clear();
    }
    shown.insert(id.clone());
    state.note_host(device, &id, &spec);
    let revision = state.revisions.revision(&key, None, None).map_err(|e| e.to_string())?.revision;
    let mut out = json!({"id": id, "revision": revision, "device": Value::Object(reply.body)});
    if !uploaded.ids.is_empty() {
        out["uploaded"] = json!(uploaded.ids);
        uploaded.note(&mut out);
    }
    Ok(out)
}

fn patch(
    state: &mut State,
    device: &str,
    plan: Plan,
    connect: impl FnOnce() -> Result<Link, String>,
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
    let patched = span("patch.check", || {
        let patched = apply_patch(&latest.spec, &ops, PatchOptions { skip_state_tests: true })
            .map_err(|e| format!("prototype: the patch fails at {}: {}{}", e.path, e.message, needs_show(&ops)))?;
        validate_value(&patched, &ValidationOptions::default())
            .map_err(|e| format!("prototype: the patched spec is invalid at {}: {}", e.path, e.message))?;
        Ok::<_, String>(patched)
    })?;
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
    let mut open_once = || connect.take().map_or_else(|| Err("prototype: the connection was lost during the call".into()), |c| c());
    let mut asked_again = false;
    let landed = loop {
        let base = plan.base_revision.map(|_| known.unwrap_or(0));
        let request = request(base)?;
        let reply = span("patch.app", || answer(state, device, &mut open_once, request))?;
        let fields = parse_patch_reply(&Value::Object(reply.body.clone()));
        let Some(why) = reply.refusal() else { break fields.revision };
        let Some(conflict) = fields.conflict.filter(|c| c.data.is_none()) else {
            return Err(format!("prototype: {}: {why}", peer(state, device)));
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
        let held = Patched { platform: shown_on(state, device), device_revision: Some(conflict.revision), session: None };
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
    state.revisions.record_patch(&key, &patched, Patched { platform: shown_on(state, device), device_revision, session: None }, now_ms);
    state.note_host(device, &id, &patched);
    let revision = state.revisions.revision(&key, None, None).map_err(|e| e.to_string())?.revision;
    Ok(json!({"id": id, "revision": revision, "device_revision": landed}))
}

/// What to do about a patch of a part that only a new showing can change; nothing for one of the others.
fn needs_show(ops: &Value) -> &'static str {
    let live =
        |path: &str| ["/data", "/state"].iter().any(|p| path.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')));
    let all = ops.as_array().into_iter().flatten().filter_map(|op| op["path"].as_str());
    if all.into_iter().all(live) {
        ""
    } else {
        ". Only /data, /state and whole nodes (replaceNode) change while a prototype is shown: `show` the changed spec, which starts it again with its spec's state"
    }
}

/// The state `device` holds for prototype `id`, without the secure keys (it never says those);
/// `None` when its answer has none.
fn held_state(
    state: &mut State,
    device: &str,
    id: &str,
    connect: impl FnOnce() -> Result<Link, String>,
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

fn dismiss(state: &mut State, device: &str, plan: Plan, connect: impl FnOnce() -> Result<Link, String>) -> Result<Value, String> {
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
        state.hosted.remove(id);
        if let Some(host) = state.host.as_mut() {
            host.cancel(|prototype| prototype == id);
        }
    }
    Ok(json!({"dismissed": gone}))
}

fn await_event(state: &mut State, device: &str, plan: Plan, connect: impl FnOnce() -> Result<Link, String>) -> Result<Value, String> {
    let id = plan.id.ok_or("prototype: `await_event` needs `id`")?;
    let shown = |state: &State| match state.shown.get(device) {
        Some(ids) if ids.contains(&id) => Ok(()),
        _ => Err(format!("prototype: \"{id}\" isn't shown on this device by this server; `show` it first")),
    };
    shown(state)?;
    let key = event_key(device, &id);
    let started = Instant::now();
    let end = started + plan.wait;
    let mut client: Option<Link> = None;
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
        // What a server sends a channel goes on to the device while this waits.
        let slice = if state.host.is_some() { left.min(HOST_SLICE) } else { left };
        match reading.next_event(slice) {
            Ok(frame) => {
                if let Some(frame) = frame {
                    on_frame(state, device, frame);
                }
                answer_host(state, reading);
            }
            Err(e @ LinkError::Dead(_)) => {
                // Dead: dropped with the local, never put back, so the next call connects afresh.
                client = None;
                state.host = None;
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

pub(crate) fn event_json(event: &PrototypeEvent) -> Value {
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

fn lost(e: &LinkError) -> String {
    format!("prototype: {e}. The connection was dropped and nothing was replayed (the request may have run); the next call connects afresh")
}

/// One request on an Android device's CtrlProxy connection, for another module's method.
pub(crate) fn ask(android: &Android, d: &Device, request: Request) -> Result<Map<String, Value>, String> {
    let shared = device_state(&d.info.udid);
    exchange(&mut lock(&shared), &d.info.udid, || connect(android, d), request)
        .map(|r| r.body)
        .map_err(|e| e.strip_prefix("prototype: ").unwrap_or(&e).to_owned())
}

/// Who answers on `device`'s connection.
fn peer(state: &State, device: &str) -> &'static str {
    state.clients.get(device).map_or("the device", Link::name)
}

fn shown_on(state: &State, device: &str) -> Option<ShownOn> {
    state.clients.get(device).map(Link::shown_on)
}

/// Sends `request` on `device`'s connection (opened with `connect` when there is none) and waits
/// for its reply. A connection that broke is dropped and reported.
fn exchange(state: &mut State, device: &str, connect: impl FnOnce() -> Result<Link, String>, request: Request) -> Result<Reply, String> {
    let reply = answer(state, device, connect, request)?;
    match reply.refusal() {
        Some(why) => {
            // A refused media file names its reason in the shared vocabulary too.
            let code = reply.body.get("mediaCode").and_then(Value::as_str);
            let code = code.filter(|c| Refusal::from_code(c).is_some() || media_item::REFUSALS.contains(c));
            let code = code.map(|c| format!(" ({c})")).unwrap_or_default();
            Err(format!("prototype: {}: {why}{code}", peer(state, device)))
        }
        None => Ok(reply),
    }
}

/// [`exchange`] that also returns a refusal's reply, for what it says beside the reason.
fn answer(state: &mut State, device: &str, connect: impl FnOnce() -> Result<Link, String>, request: Request) -> Result<Reply, String> {
    let mut client = open(state, device, connect)?;
    if let Some(why) = client.lacks(request.kind) {
        state.clients.insert(device.to_owned(), client);
        return Err(format!("prototype: {why}"));
    }
    let outcome = client.answer(request);
    for frame in client.take_events() {
        on_frame(state, device, frame);
    }
    match outcome {
        Err(e @ LinkError::Dead(_)) => {
            state.host = None;
            Err(lost(&e))
        }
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
