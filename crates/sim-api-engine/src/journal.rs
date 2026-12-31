//! The mutation journal (#2462): `journal`, `journal_revert`, and the hook `methods::call` runs
//! around a setter. Under a `device_lease`, a journaled setter reads the value it replaces before it
//! runs and records it (`sim_core::journal`: the first prior wins); when the lease ends (`release`,
//! `force`, its connection closing, its ttl) or `journal_revert` runs, the priors go back, newest
//! first, each compared against the device before it is written.
//!
//! Which setters journal is [`COVERAGE`]: data, one row per method. `rotate` records how the device was
//! held, on both platforms (Android by its accelerometer, turned back by quarters). The prior
//! reader of Android's `settings` (`put` and `delete`, #2444) is its own `get` on the path the
//! setter runs on (`backend` is passed through, so a native setter reads natively and a stock one
//! over adb). A revert tries the path the setter ran on and falls back to `auto` when that path
//! has gone, and each row says which ran. The setters whose state is read whole (`locale`,
//! `privacy`, ...) are `journal_facets`' groups: read before and again after, whether the setter
//! worked or stopped part way, and only what moved is recorded. A setter whose earlier value no
//! platform tells is listed with the reason (`Coverage::Unreadable`): a test keeps the table
//! covering every setter the journal's design names, so none is forgotten.
//!
//! The journal lives in the server process, as leases do: nothing is kept across a restart.

use std::cell::Cell;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Value, json};
use sim_core::journal::{Change, Decision, Entry, Journal, Prior, State, Superseded};
use sim_core::platform::Platform;
use sim_core::rotation::Rotation;

use crate::journal_facets;
use crate::params::{opt_bool, opt_u64, str_param};
use crate::session::Session;

pub const METHODS: &[&str] = &["journal", "journal_revert"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How a method that changes a device takes part in the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// Records its prior (kind, and the reader that reads it).
    Journaled(&'static str, &'static str),
    /// Not journaled: the device doesn't say what it replaces, for this reason.
    Unreadable(&'static str),
}

/// Every setter the journal's design names and where it stands. A method that journals reads its
/// prior with the method named as its reader (a read half of its own).
pub const COVERAGE: &[(&str, Coverage)] = &[
    ("settings", Coverage::Journaled("setting:<namespace>:<key>", "settings get")),
    ("locale", Coverage::Journaled("locale:<language|locale|app_language|time_zone|rtl|hour_cycle>", "locale")),
    (
        "location",
        Coverage::Unreadable(
            "neither CoreSimulator nor the emulator's console says which location is set: set the one you want at the end",
        ),
    ),
    ("status_bar", Coverage::Journaled("status_bar", "status_bar")),
    ("clear_status_bar", Coverage::Journaled("status_bar", "status_bar")),
    ("network_shape", Coverage::Journaled("network", "network_state")),
    ("network_clear", Coverage::Journaled("network", "network_state")),
    ("privacy", Coverage::Journaled("privacy:<service>", "privacy read")),
    ("ime", Coverage::Journaled("ime:<current|enabled>", "ime current")),
    ("rotate", Coverage::Journaled("turn, or setting:system:<accelerometer_rotation|user_rotation>", "settings get")),
    ("system", Coverage::Journaled("system:dnd, or setting:<system|global>:<key>", "system")),
    ("display_profile", Coverage::Journaled("display_profile:<cutout|nav_mode|force_dark>", "display_profile")),
    ("app_links", Coverage::Journaled("app_links", "app_links get")),
    ("setprop", Coverage::Journaled("property:<key>", "getprop")),
    ("clock", Coverage::Journaled("clock", "clock")),
    ("screen_lock", Coverage::Journaled("screen_lock", "screen_lock set in this process")),
];

static JOURNAL: Mutex<Journal> = Mutex::new(Journal::new());

pub fn journal() -> MutexGuard<'static, Journal> {
    JOURNAL.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// Set while a revert runs on this thread: the setters it calls record nothing.
    pub static REVERTING: Cell<bool> = const { Cell::new(false) };
}

/// Sets [`REVERTING`] while it lives, and clears it on drop, a panic included.
pub struct Reverting;

impl Reverting {
    pub fn enter() -> Reverting {
        REVERTING.with(|r| r.set(true));
        Reverting
    }
}

impl Drop for Reverting {
    fn drop(&mut self) {
        REVERTING.with(|r| r.set(false));
    }
}

/// Milliseconds on this process's monotonic clock: what the retry backoff is measured on.
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(std::time::Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Whether any entry waits on a lease's end: the maintainer keeps looking while one does.
pub fn waits() -> bool {
    !journal().lapsed(|_| None).is_empty()
}

/// A setter's prior, read before it ran: one [`Item`] per setting it can change.
pub struct Pending {
    device: String,
    owner: String,
    method: &'static str,
    items: Vec<Item>,
    delete: bool,
    /// The group ([`journal_facets`]) read again after the setter, and its target.
    group: Option<Value>,
}

/// One journaled setting of a setter: its kind and key, what it held, and how to address it.
struct Item {
    kind: String,
    key: String,
    prior: Prior,
    target: Value,
}

/// How a device is held: Android's degrees clockwise by its accelerometer, iOS's orientation name.
const TURN: &str = "turn";
pub const ENABLED: &str = "ime:enabled";
pub const CURRENT: &str = "ime:current";
const ROTATION_LOCK: &str = "accelerometer_rotation";
const USER_ROTATION: &str = "user_rotation";
/// SystemUI's own gate on its demo mode, which `status_bar` turns on.
const DEMO_ALLOWED: &str = "sysui_demo_allowed";
const IME_DEFAULT: &str = "default_input_method";

/// Before a setter: reads the value it will replace, when the device is leased. `None` for any
/// other call.
pub fn before(s: &mut Session, method: &str, p: &Value) -> Option<Pending> {
    if REVERTING.with(Cell::get) {
        return None;
    }
    let method = match method {
        "settings" if matches!(str_param(p, "action"), Some("put" | "delete")) => "settings",
        "ime" if matches!(str_param(p, "action"), Some("set" | "enable" | "disable" | "reset")) => "ime",
        "rotate" => "rotate",
        "status_bar" | "clear_status_bar" | "network_shape" | "network_clear" | "locale" | "privacy" | "system" | "display_profile"
        | "app_links" | "setprop" | "clock" | "screen_lock" => COVERAGE.iter().find(|(m, _)| *m == method)?.0,
        _ => return None,
    };
    let device = crate::lease::device_key(s, p).ok()?;
    let owner = crate::lease::holder(&device)?;
    let (platform, id) = crate::table::resolve(s, p).ok()?;
    let turns = method == "rotate" && matches!(crate::android_display_profile::rotation_request(p), Ok(None));
    let mut base = json!({"device": id, "platform": platform.as_str()});
    if let Some(set) = p.get("set").filter(|set| !set.is_null()) {
        base["set"] = set.clone();
    } else if platform == Platform::Ios
        && let Ok(Some(set)) = s.ios.set()
    {
        // The lease can end on another session's thread, whose default set may differ.
        base["set"] = json!(set);
    }
    let group = journal_facets::target(method, p, &base);
    if platform != Platform::Android && !turns && group.is_none() {
        return None;
    }
    if turns {
        let prior = match crate::lease::trusted(|| turn_now(s, &base)) {
            Ok(held) => Prior::Value(held),
            Err(why) => Prior::Unobservable(why),
        };
        let item = Item { kind: TURN.into(), key: TURN.into(), prior, target: base };
        return Some(Pending { device, owner, method, items: vec![item], delete: false, group: None });
    }
    if let Some(user) = p.get("user").filter(|u| !u.is_null()) {
        base["user"] = user.clone();
    }
    // The prior is read on the path the setter runs on (`rotate` has only adb's).
    let mut backend = json!({});
    if let Some(b) = p.get("backend").filter(|b| !b.is_null()) {
        backend["backend"] = b.clone();
    }
    let with = |extra: Value| {
        let mut q = base.clone();
        for (k, v) in extra.as_object().into_iter().chain(backend.as_object()).flatten() {
            q[k] = v.clone();
        }
        q
    };
    let setting = |s: &mut Session, ns: &str, key: &str| {
        let mut target = base.clone();
        target["namespace"] = json!(ns);
        target["key"] = json!(key);
        let read = with(json!({"action": "get", "namespace": ns, "key": key}));
        let prior = match crate::table::call(s, "settings", &read) {
            Ok(got) => Prior::from_read(got["value"].as_str().map(str::to_owned)),
            Err(why) => Prior::Unobservable(why),
        };
        Item { kind: format!("setting:{ns}:{key}"), key: key.to_owned(), prior, target }
    };
    let mut delete = false;
    let mut items = match method {
        _ if platform != Platform::Android => Vec::new(),
        // Demo mode needs this row, and leaving it off again is what the session found.
        "status_bar" if p.get("read").is_some_and(|r| r == true) => return None,
        "status_bar" => vec![setting(s, "global", DEMO_ALLOWED)],
        "system" => {
            let req = sim_core::device_system::SystemRequest::parse(p).ok()?;
            req.puts().iter().map(|(ns, key, _)| setting(s, ns.as_str(), key)).collect()
        }
        _ if group.is_some() => Vec::new(),
        "clear_status_bar" | "locale" | "network_shape" | "network_clear" | "privacy" | "display_profile" | "app_links" | "setprop"
        | "clock" | "screen_lock" => return None,
        "settings" => {
            let (ns, key) = (str_param(p, "namespace")?, str_param(p, "key")?);
            delete = str_param(p, "action") == Some("delete");
            vec![setting(s, ns, key)]
        }
        "rotate" => {
            let (lock, user) = crate::android_display_profile::rotation_request(p).ok()??;
            let mut items = Vec::new();
            if user.is_some() {
                items.push(setting(s, "system", USER_ROTATION));
            }
            if lock.is_some() {
                items.push(setting(s, "system", ROTATION_LOCK));
            }
            items
        }
        _ => {
            let read = with(json!({"action": "current"}));
            let (current, enabled) = match crate::table::call(s, "ime", &read) {
                Ok(got) => (
                    Prior::from_read(got["current"].as_str().map(str::to_owned)),
                    joined(&got["enabled"])
                        .map_or_else(|| Prior::Unobservable("`ime current` didn't list the enabled methods".into()), Prior::Value),
                ),
                Err(why) => (Prior::Unobservable(why.clone()), Prior::Unobservable(why)),
            };
            // The enabled item carries the prior default: its revert enables the prior set, selects
            // that default, and only then disables the rest (disabling the lease's own default
            // first would let Android pick one).
            let mut target = base.clone();
            if let Prior::Value(id) = &current {
                target["default"] = json!(id);
            }
            vec![
                Item { kind: CURRENT.into(), key: "current".into(), prior: current, target: base },
                Item { kind: ENABLED.into(), key: "enabled".into(), prior: enabled, target },
            ]
        }
    };
    if let Some(target) = &group {
        items.extend(group_items(s, target, str_param(p, "backend")));
    }
    if items.is_empty() && group.is_none() {
        return None;
    }
    Some(Pending { device, owner, method, items, delete, group })
}

/// Every facet of `target`'s group as it is now; one unreadable item when the device can't say.
fn group_items(s: &mut Session, target: &Value, path: Option<&str>) -> Vec<Item> {
    match crate::lease::trusted(|| journal_facets::read(s, target, path)) {
        Ok((facets, _)) => facets
            .into_iter()
            .map(|f| Item { prior: journal_facets::lost(&f).unwrap_or(f.prior), kind: f.kind, key: f.key, target: target.clone() })
            .collect(),
        Err(why) => {
            let group = target["group"].as_str().unwrap_or_default().to_owned();
            vec![Item { key: group.clone(), kind: group, prior: Prior::Unobservable(why), target: target.clone() }]
        }
    }
}

/// Records what a setter whose state is read whole changed: `pending`'s items read again, the ones
/// that moved kept, and one that is back where an open entry's own prior was only updated.
fn record_moved(s: &mut Session, pending: Pending, made: Option<&Value>) {
    let used = made.and_then(|m| m["backend_used"].as_str()).map(str::to_owned);
    let path = used.as_deref();
    let now = match &pending.group {
        Some(target) => match crate::lease::trusted(|| journal_facets::read(s, target, path)) {
            Ok((facets, _)) => facets,
            // The setter failed and the device doesn't answer: nothing to say it changed.
            Err(_) if made.is_none() => return,
            Err(_) => Vec::new(),
        },
        None => Vec::new(),
    };
    let after = |s: &mut Session, item: &Item| -> Prior {
        if item.target.get("group").is_some() {
            return now.iter().find(|f| f.kind == item.kind && f.key == item.key).map_or(Prior::Absent, |f| f.prior.clone());
        }
        let mut q = item.target.clone();
        q["action"] = json!("get");
        match crate::lease::trusted(|| crate::table::call(s, "settings", &q)) {
            Ok(got) => Prior::from_read(got["value"].as_str().map(str::to_owned)),
            Err(why) => Prior::Unobservable(why),
        }
    };
    let moved: Vec<(Item, Prior)> = pending
        .items
        .into_iter()
        .map(|item| {
            let now = after(s, &item);
            (item, now)
        })
        .collect();
    let all = moved.iter().position(|(item, now)| item.kind == journal_facets::ALL && item.prior != *now);
    let mut moved = moved;
    if let Some(all) = all {
        // iOS's row for every service moved: it goes back whole, with what each service read.
        let services: serde_json::Map<String, Value> = moved
            .iter()
            .filter_map(|(item, _)| match &item.prior {
                Prior::Value(state) => Some((item.kind.strip_prefix("privacy:")?.to_owned(), json!(state))),
                _ => None,
            })
            .filter(|(name, _)| name != "all")
            .collect();
        moved = vec![moved.swap_remove(all)];
        moved[0].0.target["services"] = Value::Object(services);
    }
    let open = |item: &Item| {
        journal()
            .entries(&pending.device)
            .iter()
            .any(|e| e.state.open() && e.owner == pending.owner && e.kind == item.kind && e.key == item.key)
    };
    for (item, now) in moved {
        // An item that couldn't be read before is recorded when the setter worked: a lease's end
        // then says it can't be put back.
        let unknown = matches!(item.prior, Prior::Unobservable(_));
        if (item.prior == now && !open(&item)) || (unknown && made.is_none()) {
            continue;
        }
        journal().record(Change {
            device: &pending.device,
            owner: &pending.owner,
            kind: &item.kind,
            key: &item.key,
            method: pending.method,
            backend_used: path,
            prior: item.prior,
            applied: if let Prior::Value(v) = now { Some(v) } else { None },
            target: item.target,
        });
    }
    crate::awake::maintain();
}

/// How `target` is held now: iOS's orientation, or an Android device's turn from its accelerometer
/// (the display's own rotation stays when the app in front doesn't turn).
fn turn_now(s: &mut Session, target: &Value) -> Result<String, String> {
    if target["platform"] == "ios" {
        return crate::ios::turn_now(&mut s.ios, target).map(str::to_owned);
    }
    let mut q = target.clone();
    q["name"] = json!("acceleration");
    let got = crate::table::call(s, "sensor", &q)?;
    let axis = |i: usize| got["values"][i].as_f64().unwrap_or(f64::NAN);
    let held = Rotation::from_gravity(axis(0), axis(1)).ok_or("the device lies flat: it has no side to go back to")?;
    Ok(held.degrees().to_string())
}

/// Turns `target` from `now` to `back`: at once on iOS, by quarters clockwise on Android.
fn turn_back(s: &mut Session, target: &Value, back: &str, now: &str) -> Result<(), String> {
    let mut q = target.clone();
    if target["platform"] == "ios" {
        q["orientation"] = json!(back);
        return crate::table::call(s, "rotate", &q).map(drop);
    }
    let quarters = |d: &str| d.parse().ok().and_then(Rotation::from_degrees).map(Rotation::quarters).ok_or(format!("`{d}` isn't a turn"));
    for _ in 0..(4 + quarters(back)? - quarters(now)?) % 4 {
        crate::table::call(s, "rotate", &q)?;
    }
    Ok(())
}

/// An `enabled` array as the journal keeps it: the ids, sorted, joined with `:` as Android does.
fn joined(list: &Value) -> Option<String> {
    let mut ids: Vec<&str> = list.as_array()?.iter().filter_map(Value::as_str).collect();
    ids.sort_unstable();
    Some(ids.join(":"))
}

/// The value the device read back for `item`, from its setter's answer.
fn applied(pending: &Pending, item: &Item, made: &Value) -> Option<String> {
    match (pending.method, item.kind.as_str()) {
        ("ime", ENABLED) => joined(&made["enabled"]),
        ("ime", _) => made["current"].as_str().map(str::to_owned),
        // iOS says the orientation; Android's console turns a quarter clockwise, whatever the display shows.
        ("rotate", TURN) => made["orientation"].as_str().map(str::to_owned).or_else(|| match &item.prior {
            Prior::Value(was) => Some(Rotation::from_degrees(was.parse().ok()?)?.clockwise().degrees().to_string()),
            _ => None,
        }),
        ("rotate", _) if item.key == ROTATION_LOCK => made["locked"].as_bool().map(|l| if l { "0" } else { "1" }.to_owned()),
        ("rotate", _) => made[USER_ROTATION].as_u64().map(|r| r.to_string()),
        _ => (!pending.delete).then(|| made["value"].as_str().map(str::to_owned)).flatten(),
    }
}

/// After a setter: records `pending` when the setter worked (one whose state is read whole, also
/// what it had changed when it failed part way).
pub fn after(s: &mut Session, pending: Option<Pending>, result: &Result<Value, String>) {
    let pending = match pending {
        Some(p) if p.group.is_some() || p.method == "system" => return record_moved(s, p, result.as_ref().ok()),
        other => other,
    };
    let (Some(pending), Ok(made)) = (pending, result) else { return };
    // A call whose work was already done changed nothing: there is no change to put back (#4205).
    if sim_core::already::is_already(made) {
        return;
    }
    for item in &pending.items {
        let applied = applied(&pending, item, made);
        journal().record(Change {
            device: &pending.device,
            owner: &pending.owner,
            kind: &item.kind,
            key: &item.key,
            method: pending.method,
            backend_used: made["backend_used"].as_str(),
            prior: item.prior.clone(),
            applied,
            target: item.target.clone(),
        });
    }
    crate::awake::maintain();
}

pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let device = crate::lease::device_key(s, p)?;
    let holder = crate::lease::holder(&device);
    if method == "journal" {
        let reveal = opt_bool(p, "reveal")?.unwrap_or(false);
        let entries: Vec<Value> = journal().entries(&device).iter().map(|e| e.to_json(reveal)).collect();
        let dirty: Vec<&Value> =
            entries.iter().filter(|e| matches!(e["state"].as_str(), Some("revert_failed" | "diverged" | "abandoned"))).collect();
        let covered = |c: fn(&Coverage) -> bool| COVERAGE.iter().filter(|(_, how)| c(how)).map(|(m, _)| *m).collect::<Vec<_>>();
        let why_not: serde_json::Map<String, Value> = COVERAGE
            .iter()
            .filter_map(|(m, how)| if let Coverage::Unreadable(why) = how { Some(((*m).to_owned(), json!(why))) } else { None })
            .collect();
        return Ok(json!({"device": device, "holder": holder, "count": entries.len(), "dirty": !dirty.is_empty(), "entries": entries,
            "journaled": covered(|c| matches!(c, Coverage::Journaled(..))), "not_journaled": covered(|c| matches!(c, Coverage::Unreadable(_))), "why_not": why_not}));
    }
    let plan = journal().plan(&device, None, opt_u64(p, "to_seq"), None);
    let steps = revert(s, plan);
    let reverted = steps.iter().filter(|r| r["outcome"] == "reverted").count();
    Ok(json!({"device": device, "reverted": reverted, "steps": steps}))
}

/// Puts `plan`'s entries back, one row each. Calls are made as part of the call that asked.
fn revert(s: &mut Session, plan: Vec<Entry>) -> Vec<Value> {
    let _reverting = Reverting::enter();
    plan.iter().map(|e| revert_one(s, e)).collect()
}

pub fn revert_one(s: &mut Session, e: &Entry) -> Value {
    let step = |state: State, outcome: &str, used: Option<&str>, error: Option<String>| {
        // A failure waits and is retried a few times, then is abandoned (sim_core::journal::MAX_ATTEMPTS).
        let state = match state {
            State::RevertFailed => journal().failed(e.seq, now_ms()),
            done => {
                journal().mark(e.seq, done);
                done
            }
        };
        let mut row = json!({"seq": e.seq, "kind": e.kind, "key": e.key, "outcome": outcome, "state": state.name(), "backend_used": used});
        if let Some(error) = error {
            row["error"] = json!(error);
        }
        row
    };
    // A newer owner's open entry on the same setting takes this one's prior (or this one diverged):
    // the device is not asked, since its value is that owner's.
    if let Some(over) = journal().supersede(e.seq) {
        let (state, outcome) = match over {
            Superseded::HandedDown(_) => (State::Reverted, "superseded"),
            Superseded::Diverged(_) => (State::Diverged, "diverged"),
        };
        return json!({"seq": e.seq, "kind": e.kind, "key": e.key, "outcome": outcome, "state": state.name(), "backend_used": null});
    }
    // The path the setter ran on first; `auto` if that one has gone.
    let tries: Vec<Option<&str>> = vec![e.backend_used.as_deref(), None];
    let mut last = String::new();
    for path in tries {
        let (current, used) = match crate::lease::trusted(|| read_now(s, e, path)) {
            Ok(got) => got,
            Err(why) => {
                last = why;
                continue;
            }
        };
        let used = used.as_deref();
        return match sim_core::journal::decide(e, current.as_deref()) {
            Decision::AlreadyBack => step(State::Reverted, "reverted", used, None),
            Decision::Diverged => step(State::Diverged, "diverged", used, None),
            Decision::Unrevertable(why) => step(State::Abandoned, "revert_failed", used, Some(format!("the prior is unknown: {why}"))),
            Decision::Write(back) => match crate::lease::trusted(|| write_back(s, e, path, back, current.as_deref())) {
                Ok(done) => step(State::Reverted, "reverted", done.as_deref().or(used), None),
                Err(why) => step(State::RevertFailed, "revert_failed", used, Some(why)),
            },
        };
    }
    step(State::RevertFailed, "revert_failed", None, Some(last))
}

/// `e`'s target as a call to its own method: `action`, the path to run on, and extra parameters.
fn request(e: &Entry, action: &str, path: Option<&str>, extra: Option<(&str, Value)>) -> Value {
    let mut q = e.target.clone();
    q["action"] = json!(action);
    if let Some(path) = path {
        q["backend"] = json!(path);
    }
    if let Some((k, v)) = extra {
        q[k] = v;
    }
    q
}

/// What the device holds now for `e` and the path that answered: the setting's value, the default
/// input method, or the enabled set (sorted, joined with `:`).
fn read_now(s: &mut Session, e: &Entry, path: Option<&str>) -> Result<(Option<String>, Option<String>), String> {
    let used = |got: &Value| got["backend_used"].as_str().map(str::to_owned);
    if e.kind == TURN {
        return Ok((Some(turn_now(s, &e.target)?), None));
    }
    if e.target.get("group").is_some() {
        return journal_facets::read_one(s, &e.kind, &e.key, &e.target, path);
    }
    if e.kind == CURRENT || e.kind == ENABLED {
        let got = crate::table::call(s, "ime", &request(e, "current", path, None))?;
        let value = if e.kind == CURRENT {
            got["current"].as_str().map(str::to_owned)
        } else {
            Some(joined(&got["enabled"]).ok_or("`ime current` didn't list the enabled methods")?)
        };
        return Ok((value, used(&got)));
    }
    let got = crate::table::call(s, "settings", &request(e, "get", path, None))?;
    Ok((got["value"].as_str().map(str::to_owned), used(&got)))
}

/// Puts `back` in place of `current` (`None`: nothing, so the setting is deleted) and answers the
/// path that did it.
fn write_back(
    s: &mut Session,
    e: &Entry,
    path: Option<&str>,
    back: Option<String>,
    current: Option<&str>,
) -> Result<Option<String>, String> {
    let used = |got: &Value| got["backend_used"].as_str().map(str::to_owned);
    if e.target.get("group").is_some() {
        return journal_facets::write(s, &e.kind, &e.target, path, back.as_deref());
    }
    let mut done = None;
    match e.kind.as_str() {
        TURN => turn_back(s, &e.target, back.as_deref().unwrap_or_default(), current.unwrap_or_default())?,
        ENABLED => {
            let split =
                |list: Option<&str>| list.unwrap_or_default().split(':').filter(|i| !i.is_empty()).map(str::to_owned).collect::<Vec<_>>();
            let (want, now) = (split(back.as_deref()), split(current));
            let ime = |s: &mut Session, action: &str, id: &str| {
                crate::table::call(s, "ime", &request(e, action, path, Some(("id", json!(id))))).map(|got| used(&got))
            };
            for id in want.iter().filter(|i| !now.contains(i)) {
                done = ime(s, "enable", id)?.or(done);
            }
            if let Some(default) = e.target["default"].as_str().filter(|d| want.iter().any(|i| i == d)) {
                done = ime(s, "set", default)?.or(done);
            }
            for id in now.iter().filter(|i| !want.contains(i)) {
                done = ime(s, "disable", id)?.or(done);
            }
        }
        CURRENT => {
            let got = match back {
                Some(id) => crate::table::call(s, "ime", &request(e, "set", path, Some(("id", json!(id)))))?,
                // `ime` can't leave the default unset: the setting goes.
                None => {
                    let mut q = request(e, "delete", path, None);
                    q["namespace"] = json!("secure");
                    q["key"] = json!(IME_DEFAULT);
                    crate::table::call(s, "settings", &q)?
                }
            };
            done = used(&got);
        }
        _ => {
            let write = match back {
                Some(v) => request(e, "put", path, Some(("value", json!(v)))),
                None => request(e, "delete", path, None),
            };
            done = used(&crate::table::call(s, "settings", &write)?);
        }
    }
    Ok(done)
}

/// Puts back what leases that ended changed, for the device keys `device` picks: one row per
/// device, in the shape of `awake`'s (`{device, restored: [kinds], unfollowed: false, error?}`).
/// `holder` says who holds a device's lease.
pub fn settle_where(s: &mut Session, device: impl Fn(&str) -> bool, holder: impl Fn(&str) -> Option<String>) -> Vec<Value> {
    let lapsed = journal().lapsed(holder);
    let mut rows = Vec::new();
    for (key, owner) in lapsed.into_iter().filter(|(d, _)| device(d)) {
        let plan = journal().plan(&key, Some(&owner), None, Some(now_ms()));
        if plan.is_empty() {
            continue;
        }
        // A device that was deleted has nothing to put back and never will: drop what waits on it.
        let target = &plan[0].target;
        if crate::table::resolve(s, target).is_err() {
            let dropped = journal().forget_device(&key, &owner);
            rows.push(
                json!({"device": key, "restored": [], "unfollowed": false, "dropped": dropped, "error": "the device no longer exists"}),
            );
            continue;
        }
        let steps = revert(s, plan);
        journal().forget_closed(&key, &owner);
        let ok = |r: &&Value| r["outcome"] == "reverted";
        let mut row =
            json!({"device": key, "restored": steps.iter().filter(ok).map(|r| r["kind"].clone()).collect::<Vec<_>>(), "unfollowed": false});
        let failed: Vec<String> = steps
            .iter()
            .filter(|r| !ok(r) && r["outcome"] == "revert_failed")
            .map(|r| format!("{}: {}", r["kind"].as_str().unwrap_or(""), r["error"].as_str().unwrap_or("")))
            .collect();
        if !failed.is_empty() {
            row["error"] = json!(failed.join("; "));
        }
        let diverged = steps.iter().filter(|r| r["outcome"] == "diverged").count();
        if diverged > 0 {
            row["diverged"] = json!(diverged);
        }
        rows.push(row);
    }
    rows
}
