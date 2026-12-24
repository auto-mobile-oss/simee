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
use crate::methods::Session;
use crate::params::{opt_bool, opt_u64, str_param};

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
    ("screen_lock", Coverage::Journaled("screen_lock", "what screen_lock set in this process")),
];

static JOURNAL: Mutex<Journal> = Mutex::new(Journal::new());

fn journal() -> MutexGuard<'static, Journal> {
    JOURNAL.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// Set while a revert runs on this thread: the setters it calls record nothing.
    static REVERTING: Cell<bool> = const { Cell::new(false) };
}

/// Sets [`REVERTING`] while it lives, and clears it on drop, a panic included.
struct Reverting;

impl Reverting {
    fn enter() -> Reverting {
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
pub(crate) fn waits() -> bool {
    !journal().lapsed(|_| None).is_empty()
}

/// A setter's prior, read before it ran: one [`Item`] per setting it can change.
pub(crate) struct Pending {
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
const ENABLED: &str = "ime:enabled";
const CURRENT: &str = "ime:current";
const ROTATION_LOCK: &str = "accelerometer_rotation";
const USER_ROTATION: &str = "user_rotation";
/// SystemUI's own gate on its demo mode, which `status_bar` turns on.
const DEMO_ALLOWED: &str = "sysui_demo_allowed";
const IME_DEFAULT: &str = "default_input_method";

/// Before a setter: reads the value it will replace, when the device is leased. `None` for any
/// other call.
pub(crate) fn before(s: &mut Session, method: &str, p: &Value) -> Option<Pending> {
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
    let (platform, id) = crate::methods::resolve(s, p).ok()?;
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
        let prior = match crate::methods::call(s, "settings", &read) {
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
            let (current, enabled) = match crate::methods::call(s, "ime", &read) {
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
        match crate::lease::trusted(|| crate::methods::call(s, "settings", &q)) {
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
    let got = crate::methods::call(s, "sensor", &q)?;
    let axis = |i: usize| got["values"][i].as_f64().unwrap_or(f64::NAN);
    let held = Rotation::from_gravity(axis(0), axis(1)).ok_or("the device lies flat: it has no side to go back to")?;
    Ok(held.degrees().to_string())
}

/// Turns `target` from `now` to `back`: at once on iOS, by quarters clockwise on Android.
fn turn_back(s: &mut Session, target: &Value, back: &str, now: &str) -> Result<(), String> {
    let mut q = target.clone();
    if target["platform"] == "ios" {
        q["orientation"] = json!(back);
        return crate::methods::call(s, "rotate", &q).map(drop);
    }
    let quarters = |d: &str| d.parse().ok().and_then(Rotation::from_degrees).map(Rotation::quarters).ok_or(format!("`{d}` isn't a turn"));
    for _ in 0..(4 + quarters(back)? - quarters(now)?) % 4 {
        crate::methods::call(s, "rotate", &q)?;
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
pub(crate) fn after(s: &mut Session, pending: Option<Pending>, result: &Result<Value, String>) {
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

fn revert_one(s: &mut Session, e: &Entry) -> Value {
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
        let got = crate::methods::call(s, "ime", &request(e, "current", path, None))?;
        let value = if e.kind == CURRENT {
            got["current"].as_str().map(str::to_owned)
        } else {
            Some(joined(&got["enabled"]).ok_or("`ime current` didn't list the enabled methods")?)
        };
        return Ok((value, used(&got)));
    }
    let got = crate::methods::call(s, "settings", &request(e, "get", path, None))?;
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
                crate::methods::call(s, "ime", &request(e, action, path, Some(("id", json!(id))))).map(|got| used(&got))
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
                Some(id) => crate::methods::call(s, "ime", &request(e, "set", path, Some(("id", json!(id)))))?,
                // `ime` can't leave the default unset: the setting goes.
                None => {
                    let mut q = request(e, "delete", path, None);
                    q["namespace"] = json!("secure");
                    q["key"] = json!(IME_DEFAULT);
                    crate::methods::call(s, "settings", &q)?
                }
            };
            done = used(&got);
        }
        _ => {
            let write = match back {
                Some(v) => request(e, "put", path, Some(("value", json!(v)))),
                None => request(e, "delete", path, None),
            };
            done = used(&crate::methods::call(s, "settings", &write)?);
        }
    }
    Ok(done)
}

/// Puts back what leases that ended changed, for the device keys `device` picks: one row per
/// device, in the shape of `awake`'s (`{device, restored: [kinds], unfollowed: false, error?}`).
/// `holder` says who holds a device's lease.
pub(crate) fn settle_where(s: &mut Session, device: impl Fn(&str) -> bool, holder: impl Fn(&str) -> Option<String>) -> Vec<Value> {
    let lapsed = journal().lapsed(holder);
    let mut rows = Vec::new();
    for (key, owner) in lapsed.into_iter().filter(|(d, _)| device(d)) {
        let plan = journal().plan(&key, Some(&owner), None, Some(now_ms()));
        if plan.is_empty() {
            continue;
        }
        // A device that was deleted has nothing to put back and never will: drop what waits on it.
        let target = &plan[0].target;
        if crate::methods::resolve(s, target).is_err() {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::methods::call;
    use sim_android::testing::{FakeAdb, FakeEmulator, FakeSettingsAgent, fake_adb, fake_emulator};

    /// An Android session whose device has simee's settings agent running (the native path, with
    /// state of its own), under the test's own scratch directory.
    fn session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator, FakeSettingsAgent) {
        let root = sim_core::scratch::Scratch::short(&format!("sa-jrnl-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        // One device name per test: the lease table is the process's, and tests run side by side.
        let name = format!("phone-{tag}");
        android.create(&name, "system-images;android-36;google_apis;x86_64", None).expect("create");
        NAME.with(|n| *n.borrow_mut() = name.clone());
        let agent = FakeSettingsAgent::start();
        let adb = fake_adb(&android);
        let emulator = fake_emulator(&android, &name);
        adb.forward_to(agent.port);
        let dex = android.env.avd_home.with_file_name("simee-settings.dex");
        std::fs::write(&dex, b"dex").expect("dex");
        android.settings_agent_dex = Some(dex);
        (Session::with_android(android), root, adb, emulator, agent)
    }

    thread_local! {
        static NAME: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }

    fn run(s: &mut Session, method: &str, mut p: Value) -> Result<Value, String> {
        p["device"] = json!(NAME.with(|n| n.borrow().clone()));
        p["owner"] = json!("alice");
        p["platform"] = json!("android");
        call(s, method, &p)
    }

    fn put(s: &mut Session, key: &str, value: &str, extra: Value) -> Result<Value, String> {
        let mut p = json!({"action": "put", "namespace": "global", "key": key, "value": value, "owner": "alice"});
        for (k, v) in extra.as_object().into_iter().flatten() {
            p[k] = v.clone();
        }
        run(s, "settings", p)
    }

    fn get(s: &mut Session, key: &str) -> Value {
        run(s, "settings", json!({"action": "get", "namespace": "global", "key": key})).expect("get")["value"].clone()
    }

    /// Takes the lease the test's device is changed under, and keeps the maintainer from settling it.
    fn lease(s: &mut Session) {
        run(s, "device_lease", json!({"action": "acquire", "owner": "alice", "ttl_s": 600})).expect("acquire");
        let key = crate::lease::device_key(s, &json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android"})).expect("key");
        crate::awake::own_key_for_test(&key);
    }

    #[test]
    fn coverage_names_each_setter_once_and_every_journaled_one_has_a_reader() {
        let mut seen = std::collections::BTreeSet::new();
        for (method, how) in COVERAGE {
            assert!(seen.insert(*method), "{method} twice");
            if let Coverage::Journaled(_, reader) = how {
                let (reads, action) = reader.split_once(' ').unwrap_or((reader, ""));
                assert!(crate::methods::METHODS.iter().any(|(m, ..)| m == &reads), "{method}'s reader {reads} isn't a method ({action})");
            }
        }
        for (method, _) in COVERAGE {
            assert!(
                crate::methods::METHODS.iter().any(|(m, ..)| m == method),
                "{method} is not a method: a rename leaves the journal's table behind"
            );
        }
    }

    const LATIN: &str = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
    const CUSTOM: &str = "com.example.ime/.Service";

    fn ime(s: &mut Session, action: &str, id: Option<&str>) -> Result<Value, String> {
        run(s, "ime", json!({"action": action, "id": id}))
    }

    fn secure(s: &mut Session, key: &str, value: &str) {
        run(s, "settings", json!({"action": "put", "namespace": "secure", "key": key, "value": value})).expect("seed");
    }

    #[test]
    fn a_call_that_answers_already_is_not_recorded_as_a_change() {
        let (mut s, root, _adb, _emulator, _agent) = session("already");
        lease(&mut s);
        let p = json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android", "owner": "alice",
            "action": "put", "namespace": "global", "key": "k", "value": "1"});
        let entries = |s: &mut Session| run(s, "journal", json!({})).expect("journal")["count"].clone();
        let pending = before(&mut s, "settings", &p).expect("a leased setter's prior");
        after(&mut s, Some(pending), &Ok(sim_core::already::answer()));
        assert_eq!(entries(&mut s), json!(0), "nothing was changed");
        let pending = before(&mut s, "settings", &p).expect("prior");
        after(&mut s, Some(pending), &Ok(json!({"value": "1"})));
        assert_eq!(entries(&mut s), json!(1), "a real change is");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A setter read whole before and after: the first prior wins over two changes, a change that
    /// came to nothing isn't recorded, and the revert puts the conditions and airplane mode back.
    #[test]
    fn network_conditions_go_back_to_what_the_lease_found() {
        let (mut s, root, _adb, _emulator, _agent) = session("network");
        let profile = |s: &mut Session| run(s, "network_state", json!({})).expect("state")["profile"].clone();
        run(&mut s, "network_shape", json!({"latency_ms": 40})).expect("before the lease");
        let found = profile(&mut s);
        lease(&mut s);
        run(&mut s, "network_shape", json!({"latency_ms": 40})).expect("the same");
        assert_eq!(run(&mut s, "journal", json!({})).expect("journal")["count"], 0, "nothing moved");
        run(&mut s, "network_shape", json!({"preset": "3g", "offline": true})).expect("shape");
        run(&mut s, "network_clear", json!({})).expect("clear");
        let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
        assert_eq!((&shown["count"], &shown["entries"][0]["kind"]), (&json!(1), &json!("network")), "{shown}");
        assert_ne!(profile(&mut s), found);
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        assert_eq!(out["reverted"], 1, "{out}");
        assert_eq!(profile(&mut s), found);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_setter_whose_prior_nothing_tells_says_why_it_is_not_journaled() {
        let (mut s, root, _adb, _emulator, _agent) = session("whynot");
        let listed = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!(listed["not_journaled"], json!(["location"]), "{listed}");
        assert!(listed["why_not"]["location"].as_str().is_some_and(|w| w.contains("which location")), "{listed}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn coverage_lists_ime_and_rotate_as_journaled() {
        let how = |m: &str| COVERAGE.iter().find(|(name, _)| *name == m).map(|(_, c)| *c);
        for method in ["ime", "rotate"] {
            assert!(matches!(how(method), Some(Coverage::Journaled(..))), "{method}: {:?}", how(method));
        }
        let (mut s, root, _adb, _emulator, _agent) = session("coverage");
        let listed = run(&mut s, "journal", json!({})).expect("journal");
        let names = |k: &str| listed[k].as_array().expect(k).iter().filter_map(Value::as_str).collect::<Vec<_>>();
        assert!(["ime", "rotate"].iter().all(|m| names("journaled").contains(m) && !names("not_journaled").contains(m)), "{listed}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_ime_change_is_reverted_to_the_prior_enabled_set_and_default() {
        let (mut s, root, _adb, _emulator, _agent) = session("ime");
        secure(&mut s, "default_input_method", LATIN);
        lease(&mut s);
        ime(&mut s, "enable", Some(CUSTOM)).expect("enable");
        ime(&mut s, "set", Some(CUSTOM)).expect("set");
        let now = ime(&mut s, "current", None).expect("current");
        assert_eq!((&now["current"], now["enabled"].as_array().map(Vec::len)), (&json!(CUSTOM), Some(2)), "{now}");
        let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
        let entry = |kind: &str| shown["entries"].as_array().expect("entries").iter().find(|e| e["kind"] == kind).cloned().expect(kind);
        assert_eq!(shown["count"], 2, "{shown}");
        assert_eq!(entry("ime:current")["prior"], json!({"value": LATIN}), "{shown}");
        assert_eq!(entry("ime:enabled")["prior"], json!({"value": LATIN}), "{shown}");
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        assert_eq!(out["reverted"], 2, "{out}");
        let back = ime(&mut s, "current", None).expect("current");
        assert_eq!((&back["current"], &back["enabled"]), (&json!(LATIN), &json!([LATIN])), "{back}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_lease_that_disables_its_own_default_keyboard_reverts_to_the_prior_one_exactly() {
        let (mut s, root, _adb, _emulator, _agent) = session("imeown");
        secure(&mut s, "default_input_method", LATIN);
        lease(&mut s);
        ime(&mut s, "enable", Some(CUSTOM)).expect("enable");
        ime(&mut s, "set", Some(CUSTOM)).expect("set");
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        let rows: Vec<(&Value, &Value)> = out["steps"].as_array().expect("steps").iter().map(|r| (&r["kind"], &r["outcome"])).collect();
        assert_eq!(rows, [(&json!(ENABLED), &json!("reverted")), (&json!(CURRENT), &json!("reverted"))], "{out}");
        let back = ime(&mut s, "current", None).expect("current");
        assert_eq!((&back["current"], &back["enabled"]), (&json!(LATIN), &json!([LATIN])), "{back}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_ime_that_was_disabled_is_enabled_again_by_the_revert() {
        let (mut s, root, _adb, _emulator, _agent) = session("imeoff");
        lease(&mut s);
        ime(&mut s, "disable", Some(LATIN)).expect("disable");
        assert_eq!(ime(&mut s, "current", None).expect("current")["enabled"], json!([]));
        let released = run(&mut s, "device_lease", json!({"action": "release", "owner": "alice"})).expect("release");
        assert!(released["restored"].to_string().contains("ime:enabled"), "{released}");
        assert_eq!(ime(&mut s, "current", None).expect("current")["enabled"], json!([LATIN]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_ime_call_that_fails_records_nothing() {
        let (mut s, root, _adb, _emulator, _agent) = session("imefail");
        lease(&mut s);
        let refused = ime(&mut s, "enable", Some("com.example.nope/.Gone"));
        assert!(refused.is_err(), "{refused:?}");
        let listed = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!(listed["count"], 0, "{listed}");
        // Reads and an unleased device journal nothing either.
        ime(&mut s, "list", None).expect("list");
        assert_eq!(run(&mut s, "journal", json!({})).expect("journal")["count"], 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// `rotate`'s own call reads its settings back over adb, which the fake adb can't store, so
    /// these run the hook around it: the prior is read, the device turns, the call's answer is recorded.
    fn rotate_hook(s: &mut Session, p: Value) -> Option<Pending> {
        let mut p = p;
        p["device"] = json!(NAME.with(|n| n.borrow().clone()));
        p["platform"] = json!("android");
        before(s, "rotate", &p)
    }

    fn system(s: &mut Session, key: &str, value: &str) {
        run(s, "settings", json!({"action": "put", "namespace": "system", "key": key, "value": value})).expect("put");
    }

    #[test]
    fn a_rotation_lock_and_turn_are_reverted_to_the_prior_pair() {
        let (mut s, root, _adb, _emulator, _agent) = session("rotate");
        system(&mut s, "accelerometer_rotation", "1");
        system(&mut s, "user_rotation", "0");
        lease(&mut s);
        let pending = rotate_hook(&mut s, json!({"lock": true, "user_rotation": 1}));
        {
            let _device = Reverting::enter();
            system(&mut s, "accelerometer_rotation", "0");
            system(&mut s, "user_rotation", "1");
        }
        after(&mut s, pending, &Ok(json!({"locked": true, "user_rotation": 1})));
        let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
        let rows: Vec<(&Value, &Value, &Value)> =
            shown["entries"].as_array().expect("entries").iter().map(|e| (&e["kind"], &e["prior"], &e["applied"])).collect();
        assert_eq!(
            rows,
            [
                (&json!("setting:system:user_rotation"), &json!({"value": "0"}), &json!({"value": "1"})),
                (&json!("setting:system:accelerometer_rotation"), &json!({"value": "1"}), &json!({"value": "0"})),
            ],
            "{shown}"
        );
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        assert_eq!(out["reverted"], 2, "{out}");
        let read = |s: &mut Session, k: &str| {
            run(s, "settings", json!({"action": "get", "namespace": "system", "key": k})).expect("get")["value"].clone()
        };
        assert_eq!((read(&mut s, "accelerometer_rotation"), read(&mut s, "user_rotation")), (json!("1"), json!("0")));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn plain_turns_are_put_back_to_the_side_the_device_was_held_on() {
        let (mut s, root, _adb, _emulator, _agent) = session("turn");
        let held = |s: &mut Session| run(s, "sensor", json!({"name": "acceleration"})).expect("sensor")["values"].clone();
        run(&mut s, "rotate", json!({})).expect("before the lease");
        let before = held(&mut s);
        lease(&mut s);
        run(&mut s, "rotate", json!({})).expect("rotate");
        run(&mut s, "rotate", json!({})).expect("rotate");
        assert_ne!(held(&mut s), before);
        let shown = run(&mut s, "journal", json!({"reveal": true})).expect("journal");
        let rows: Vec<_> = shown["entries"].as_array().expect("entries").iter().map(|e| (&e["kind"], &e["prior"], &e["applied"])).collect();
        assert_eq!(rows, [(&json!("turn"), &json!({"value": "90"}), &json!({"value": "270"}))], "{shown}");
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        assert_eq!((out["reverted"].clone(), held(&mut s)), (json!(1), before), "{out}");
        // A turn someone else made since is theirs.
        run(&mut s, "rotate", json!({})).expect("rotate");
        {
            let _other = Reverting::enter();
            run(&mut s, "rotate", json!({})).expect("someone else's");
        }
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        assert_eq!(out["steps"][0]["outcome"], "diverged", "{out}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_rotate_that_fails_or_changes_no_lock_records_nothing() {
        let (mut s, root, _adb, _emulator, _agent) = session("rotnone");
        lease(&mut s);
        let pending = rotate_hook(&mut s, json!({"lock": true}));
        assert!(pending.is_some(), "a lock change is read");
        after(&mut s, pending, &Err("the rotation lock reads None after setting it true".into()));
        assert_eq!(run(&mut s, "journal", json!({})).expect("journal")["count"], 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_put_under_a_lease_is_reverted_by_journal_revert_newest_first() {
        let (mut s, root, _adb, _emulator, agent) = session("revert");
        lease(&mut s);
        put(&mut s, "simee_a", "1", json!({})).expect("a");
        put(&mut s, "simee_a", "2", json!({})).expect("a again: the first prior stays");
        put(&mut s, "simee_b", "x", json!({})).expect("b");
        let listed = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!(listed["count"], 2, "{listed}");
        assert_eq!(listed["entries"][0]["backend_used"], "native");
        assert!(!listed.to_string().contains(r#""1""#) && listed["entries"][0]["prior"]["redacted"] == true, "redacted: {listed}");
        let shown = run(&mut s, "journal", json!({"reveal": true})).expect("reveal");
        assert_eq!(shown["entries"][0]["applied"], json!({"value": "2"}), "{shown}");
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        let steps: Vec<(&Value, &Value)> = out["steps"].as_array().expect("steps").iter().map(|r| (&r["key"], &r["outcome"])).collect();
        assert_eq!(steps, [(&json!("simee_b"), &json!("reverted")), (&json!("simee_a"), &json!("reverted"))], "{out}");
        assert_eq!(out["steps"][0]["backend_used"], "native");
        assert_eq!((get(&mut s, "simee_a"), get(&mut s, "simee_b")), (Value::Null, Value::Null), "both put back to absent");
        let again = run(&mut s, "journal_revert", json!({})).expect("again");
        assert_eq!(again["steps"], json!([]), "nothing left to do");
        drop(agent);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_value_someone_else_changed_since_is_left_alone() {
        let (mut s, root, _adb, _emulator, agent) = session("diverged");
        lease(&mut s);
        put(&mut s, "simee_c", "mine", json!({})).expect("put");
        // Another tool changes it behind the lease: the agent's own table, as the guest's would be.
        for (row, value) in agent.rows.lock().expect("rows").iter_mut() {
            if row.2 == "simee_c" {
                *value = "theirs".into();
            }
        }
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        assert_eq!(out["steps"][0]["outcome"], "diverged", "{out}");
        assert_eq!(out["reverted"], 0);
        assert_eq!(get(&mut s, "simee_c"), json!("theirs"), "left alone");
        let listed = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!((&listed["dirty"], &listed["entries"][0]["state"]), (&json!(true), &json!("diverged")), "{listed}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn releasing_the_lease_reverts_what_it_changed_and_says_so() {
        let (mut s, root, _adb, _emulator, _agent) = session("release");
        lease(&mut s);
        put(&mut s, "simee_d", "7", json!({})).expect("put");
        assert_eq!(get(&mut s, "simee_d"), json!("7"));
        let released = run(&mut s, "device_lease", json!({"action": "release", "owner": "alice"})).expect("release");
        let rows: Vec<&Value> = released["restored"].as_array().expect("restored").iter().collect();
        assert!(rows.iter().any(|r| r["restored"] == json!(["setting:global:simee_d"])), "{released}");
        assert_eq!(get(&mut s, "simee_d"), Value::Null);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn nothing_is_journaled_without_a_lease_or_for_a_read() {
        let (mut s, root, _adb, _emulator, _agent) = session("nolease");
        let made = run(&mut s, "settings", json!({"action": "put", "namespace": "global", "key": "simee_e", "value": "1"}));
        assert!(made.is_ok(), "{made:?}");
        let listed = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!(listed["count"], 0, "{listed}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stock_setter_reads_its_prior_over_adb() {
        let (mut s, root, adb, _emulator, _agent) = session("stock");
        lease(&mut s);
        // The fake adb's `settings put` stores nothing, so the setter's own read-back refuses it and
        // nothing is journaled; what this pins is the prior being read on the setter's own path.
        let refused = put(&mut s, "simee_f", "1", json!({"backend": "stock"}));
        assert!(refused.is_err(), "{refused:?}");
        assert!(adb.calls().iter().any(|c| c.contains("settings") && c.contains("get") && c.contains("simee_f")), "{:?}", adb.calls());
        let listed = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!(listed["count"], 0, "a setter that failed leaves no entry: {listed}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A lapsed owner's entry is settled while the next holder's newer entry covers the same
    /// setting: the device is left as the new holder has it, and his revert puts the lapsed owner's
    /// prior back (#3746).
    #[test]
    fn a_lapsed_owners_change_is_undone_with_the_next_holders() {
        let (mut s, root, _adb, _emulator, _agent) = session("stacked");
        lease(&mut s);
        put(&mut s, "simee_s", "1", json!({})).expect("alice puts");
        let key =
            crate::lease::device_key(&mut s, &json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android"})).expect("key");
        let alice = journal().entries(&key).remove(0);
        {
            // The next holder's change: a write the journal didn't make, then his entry.
            let _device = Reverting::enter();
            put(&mut s, "simee_s", "2", json!({})).expect("bob writes");
        }
        journal().record(Change {
            device: &key,
            owner: "bob",
            kind: &alice.kind,
            key: &alice.key,
            method: "settings",
            backend_used: alice.backend_used.as_deref(),
            prior: Prior::Value("1".into()),
            applied: Some("2".into()),
            target: alice.target.clone(),
        });
        let row = revert_one(&mut s, &alice);
        assert_eq!((&row["outcome"], &row["state"]), (&json!("superseded"), &json!("reverted")), "{row}");
        assert_eq!(get(&mut s, "simee_s"), json!("2"), "settling alice's entry writes nothing");
        let out = run(&mut s, "journal_revert", json!({})).expect("revert");
        assert_eq!(out["reverted"], 1, "{out}");
        assert_eq!(get(&mut s, "simee_s"), Value::Null, "bob's revert puts back what alice found");
        let _ = std::fs::remove_dir_all(root);
    }

    /// An entry whose revert can't work (its namespace is refused by the device) is retried after a
    /// delay, not at once, then abandoned and reported by `journal`; it stops the maintainer.
    #[test]
    fn a_revert_that_keeps_failing_backs_off_then_is_abandoned() {
        let (mut s, root, _adb, _emulator, _agent) = session("abandon");
        lease(&mut s);
        put(&mut s, "simee_g", "1", json!({})).expect("put");
        // Break the entry's address so every revert fails on the device.
        let key =
            crate::lease::device_key(&mut s, &json!({"device": NAME.with(|n| n.borrow().clone()), "platform": "android"})).expect("key");
        {
            let mut j = journal();
            let e = j.entries(&key).remove(0);
            j.forget_device(&key, "alice");
            let mut target = e.target.clone();
            target["namespace"] = json!("bogus");
            j.record(sim_core::journal::Change {
                device: &key,
                owner: "alice",
                kind: &e.kind,
                key: &e.key,
                method: "settings",
                backend_used: e.backend_used.as_deref(),
                prior: e.prior.clone(),
                applied: e.applied.clone(),
                target,
            });
        }
        run(&mut s, "device_lease", json!({"action": "release", "owner": "alice"})).expect("release");
        let after_release = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!(after_release["entries"][0]["state"], "revert_failed", "{after_release}");
        assert_eq!(after_release["entries"][0]["attempts"], 1, "{after_release}");
        // Inside its backoff a lease-end settle leaves it alone.
        settle_where(&mut s, |d| d == key, crate::lease::holder);
        let waiting = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!(waiting["entries"][0]["attempts"], 1, "backing off: {waiting}");
        for _ in 1..sim_core::journal::MAX_ATTEMPTS {
            run(&mut s, "journal_revert", json!({})).expect("revert on demand");
        }
        let done = run(&mut s, "journal", json!({})).expect("journal");
        assert_eq!((&done["entries"][0]["state"], &done["dirty"]), (&json!("abandoned"), &json!(true)), "{done}");
        assert!(!waits_for(&key), "nothing waits on it: the maintainer can stop");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_deleted_devices_entries_are_dropped_not_retried() {
        let key = "journal-test-gone-device";
        crate::awake::own_key_for_test(key);
        journal().record(sim_core::journal::Change {
            device: key,
            owner: "alice",
            kind: "setting:global:k",
            key: "k",
            method: "settings",
            backend_used: None,
            prior: Prior::Absent,
            applied: Some("1".into()),
            target: json!({"device": "no-such-avd", "platform": "android", "namespace": "global", "key": "k"}),
        });
        let mut s = Session::default();
        let rows = settle_where(&mut s, |d| d == key, crate::lease::holder);
        assert_eq!(rows[0]["dropped"], 1, "{rows:?}");
        assert!(journal().entries(key).is_empty());
        assert!(!waits_for(key));
    }

    /// Whether an entry on `device` still waits on a lease's end.
    fn waits_for(device: &str) -> bool {
        journal().lapsed(|_| None).iter().any(|(d, _)| d == device)
    }

    #[test]
    fn the_revert_flag_clears_when_a_revert_panics() {
        let caught = std::panic::catch_unwind(|| {
            let _reverting = Reverting::enter();
            assert!(REVERTING.with(Cell::get));
            panic!("a revert died");
        });
        assert!(caught.is_err());
        assert!(!REVERTING.with(Cell::get), "the setters after it journal again");
    }
}
