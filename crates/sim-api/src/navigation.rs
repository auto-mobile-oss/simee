//! `nav_graph`, `navigate_to` and `explore` (#4035): an app's screens, learned from what its
//! accessibility tree shows, with no code in the app (AutoMobile's `getNavigationGraph`,
//! `navigateTo` and `explore`). The model is `sim_core::screen_graph` and the choice of what to
//! press `sim_core::explore`; here is what reads the screen, sends the calls and keeps the files.
//!
//! - **Learning.** `explore` presses its way through an app. `nav_graph {action: "record"}` learns
//!   from the caller's own calls instead: each that can change the screen ([`METHODS`]) is read
//!   around, so it takes the time of two or three reads longer.
//! - **Files.** One graph per platform and app, `<state dir>/nav/screens/<platform>-<app>.json`,
//!   shared by devices and processes. A device being recorded has a mark under `recording/` there, so
//!   the CLI's own process per call records too.
//! - **Going somewhere.** `navigate_to` takes the cheapest known way, a step at a time: it reads
//!   where each step ended, and plans again from there when that isn't where it should have.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::ObserveFrame;
use sim_core::explore::{Candidate, Mode, Strategy, Tried, back_button, candidates};
use sim_core::platform::Platform;
use sim_core::screen_graph::{Graph, METHODS, Sighting, Step, route_may_lag, selector_at, selector_for, sight};
use sim_core::selector::scroll_search::{Direction, Limits};

use crate::by_selector::{Io, Target, parsed, scroll_to};
use crate::params::{opt_bool, opt_u64, str_param};

/// The pause before a screen is read after a call, and between two reads that must agree.
const START_MS: u64 = 300;
const POLL_MS: u64 = 150;
/// How long a screen has to stop changing.
const SETTLE_MS: u64 = 4_000;
/// How long a call's screen may keep the last one's route before that is taken as its own: AutoMobile's
/// SDK sends its events every 500 ms.
const ROUTE_MS: u64 = 1_200;
/// How long a started app has to come to the front, and how long another may stay there first.
const LAUNCH_MS: u64 = 15_000;
const COVERED_MS: u64 = 3_000;
/// AutoMobile's limits: `navigate_to`'s whole call, and the search for a step's element.
const NAVIGATE_MS: u64 = 30_000;
const SEARCH: Limits = Limits { max_swipes: Some(8), max_time_ms: 10_000, max_unchanged: 2 };
const MAX_STEPS: usize = 40;
/// `explore`'s defaults and AutoMobile's stops.
const INTERACTIONS: u64 = 50;
const MAX_INTERACTIONS: u64 = 1_000;
const EXPLORE_MS: u64 = 300_000;
const MAX_EXPLORE_MS: u64 = 3_600_000;
const RESET_EVERY: u64 = 15;
const MAX_FAILED: u32 = 5;
const MAX_BACKS: u32 = 5;
const MAX_OUTSIDE: u32 = 5;
/// How many of a dry run's elements are named.
const PLANNED: usize = 20;

pub(crate) fn is_method(method: &str) -> bool {
    matches!(method, "nav_graph" | "navigate_to" | "explore")
}

// ---- Files -----------------------------------------------------------------------------------

/// Where the graphs are.
#[derive(Clone, Debug)]
pub(crate) struct Store(PathBuf);

/// One read, change and write of a graph at a time in this process.
static WRITING: Mutex<()> = Mutex::new(());

fn file_name(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect()
}

impl Store {
    pub(crate) fn of_state_dir() -> Result<Store, String> {
        sim_core::state_dir::state_dir()
            .map(|d| Store(d.join("nav").join("screens")))
            .ok_or_else(|| "simee has no state directory to keep a graph in: set SIMEE_STATE_DIR".into())
    }

    fn path(&self, platform: Platform, app: &str) -> PathBuf {
        self.0.join(format!("{}-{}.json", platform.as_str(), file_name(app)))
    }

    fn read(&self, platform: Platform, app: &str) -> Result<Graph, String> {
        let path = self.path(platform, app);
        match std::fs::read_to_string(&path) {
            Ok(text) => Graph::parse(&text).map_err(|e| format!("{}: {e}; `nav_graph` with action clear starts over", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Graph::new(app)),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn change<T>(&self, platform: Platform, app: &str, f: impl FnOnce(&mut Graph) -> T) -> Result<T, String> {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut g = self.read(platform, app)?;
        let out = f(&mut g);
        sim_core::private_file::write(&self.path(platform, app), g.to_json().as_bytes())?;
        Ok(out)
    }

    fn clear(&self, platform: Platform, app: &str) -> Result<(), String> {
        remove(&self.path(platform, app))
    }

    fn mark(&self, device: &str) -> PathBuf {
        self.0.join("recording").join(file_name(device))
    }

    fn recording(&self, device: &str) -> bool {
        self.mark(device).exists()
    }

    fn set_recording(&self, device: &str, on: bool) -> Result<(), String> {
        if on { sim_core::private_file::write(&self.mark(device), b"") } else { remove(&self.mark(device)) }
    }

    /// Whether any device is recorded: what a call pays when none is.
    fn any_recording(&self) -> bool {
        std::fs::read_dir(self.0.join("recording")).is_ok_and(|mut d| d.next().is_some())
    }
}

fn remove(path: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

// ---- Recording the caller's calls --------------------------------------------------------------

thread_local! {
    /// A call made by one being recorded, or by `navigate_to` or `explore`, is part of that one.
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

struct Inside(bool);

impl Inside {
    fn enter() -> Inside {
        Inside(INSIDE.replace(true))
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        INSIDE.set(self.0);
    }
}

/// Whether the call is one to record: `device` answers the device's key, asked for only when some
/// device is recorded.
pub(crate) fn recorded(method: &str, device: impl FnOnce() -> Option<String>) -> Option<Store> {
    if INSIDE.get() || !METHODS.contains(&method) {
        return None;
    }
    let store = Store::of_state_dir().ok().filter(Store::any_recording)?;
    device().filter(|d| store.recording(d)).map(|_| store)
}

/// Sends the call and keeps where it led. A read that fails loses the record, never the call.
pub(crate) fn send_recorded(io: &mut dyn Io, platform: Platform, store: Store, method: &str, p: &Value) -> Result<Value, String> {
    let _inside = Inside::enter();
    let mut nav = Nav { io, platform, params: p.clone(), store, keys: None };
    let before = nav.look().ok();
    let answer = nav.io.send(method, p.clone())?;
    if let Err(e) = nav.led_to(before.as_ref(), method, p) {
        sim_core::serve_log::warn("sim_api", &format!("simee: nav_graph: {method} wasn't recorded: {e}"));
    }
    Ok(answer)
}

// ---- The device and its graph ------------------------------------------------------------------

struct Nav<'a> {
    io: &'a mut dyn Io,
    platform: Platform,
    /// The caller's, for the device every call names.
    params: Value,
    store: Store,
    /// The top of the keyboard in the last read, if one was shown.
    keys: Option<i64>,
}

/// The files' clock is the host's: a call's own time says nothing to the next one.
fn wall_now() -> u64 {
    u64::try_from(crate::ios_logs::wall_ms()).unwrap_or(0)
}

/// A screen that stopped changing.
struct Seen {
    frame: ObserveFrame,
    at: Option<Sighting>,
    /// The top of a keyboard over it.
    keys: Option<i64>,
}

impl Seen {
    fn app(&self) -> &str {
        self.at.as_ref().map_or("", |s| &s.app)
    }

    /// What can be pressed or scrolled without touching the keyboard.
    fn candidates(&self) -> Vec<Candidate> {
        let mut all = candidates(&self.frame);
        let Some(top) = self.keys.and_then(|top| i32::try_from(top).ok()) else { return all };
        all.retain_mut(|c| {
            if c.scrolls {
                c.bounds.height = c.bounds.height.min(top - c.bounds.y);
            }
            c.bounds.height > 0 && c.bounds.center().1 < top
        });
        all
    }
}

impl Nav<'_> {
    fn device_params(&self) -> Map<String, Value> {
        let keep = ["device", "platform", "set"];
        keep.iter().filter_map(|k| self.params.get(*k).filter(|v| !v.is_null()).map(|v| ((*k).to_owned(), v.clone()))).collect()
    }

    fn send(&mut self, method: &str, params: &Map<String, Value>) -> Result<Value, String> {
        let mut call = self.device_params();
        call.extend(params.clone());
        self.io.send(method, Value::Object(call))
    }

    /// Reads the screen. Android's activity is the one `foreground` names: a frame's own is the last
    /// window event's, which is gone once the keyboard or the system UI has had one.
    fn look(&mut self) -> Result<ObserveFrame, String> {
        let raw = self.io.observe()?;
        self.keys = sim_a11y::keyboard::top(&raw);
        let mut frame = parsed(&raw)?;
        if self.platform == Platform::Android
            && let Ok(front) = self.send("foreground", &Map::new())
        {
            let shown = sight(&frame).map(|s| s.app);
            let front = front["bundle_id"].as_str().zip(front["activity"].as_str()).filter(|(app, _)| shown.as_deref() == Some(*app));
            frame.foreground_activity = front.map(|(app, class)| format!("{app}/{}", class.strip_prefix(app).unwrap_or(class)));
        }
        Ok(frame)
    }

    /// Reads until two reads in a row show one screen, or time is up.
    fn settled(&mut self) -> Result<Seen, String> {
        let start = self.io.now_ms();
        let mut last: Option<Sighting> = None;
        loop {
            let frame = self.look()?;
            let at = sight(&frame);
            let still = at.is_some() && at == last;
            if still || self.io.now_ms().saturating_sub(start) >= SETTLE_MS {
                return Ok(Seen { frame, at, keys: self.keys });
            }
            last = at;
            self.io.sleep_ms(POLL_MS);
        }
    }

    /// Reads where a call that was just sent led, and keeps it. Answers the screen and its id when the
    /// app in front has one.
    fn led_to(&mut self, before: Option<&ObserveFrame>, method: &str, p: &Value) -> Result<(Seen, Option<String>), String> {
        let (sent, before_at) = (self.io.now_ms(), before.and_then(sight));
        self.io.sleep_ms(START_MS);
        let mut seen = self.settled()?;
        while before_at.as_ref().zip(seen.at.as_ref()).is_some_and(|(b, now)| route_may_lag(b, now))
            && self.io.now_ms().saturating_sub(sent) < ROUTE_MS
        {
            self.io.sleep_ms(POLL_MS);
            seen = self.settled()?;
        }
        let Some(at) = seen.at.clone() else { return Ok((seen, None)) };
        let from = before_at.filter(|s| s.app == at.app);
        let (method, params) = before.map_or_else(|| (method.to_owned(), p.clone()), |f| by_name(f, method, p));
        let now = wall_now();
        let id = self.store.change(self.platform, &at.app, |g| {
            let from = from.as_ref().map(|s| g.see(s, false, now));
            let known = g.find(&at).map(str::to_owned);
            let id = g.see(&at, from.is_none() || from != known, now);
            match from.filter(|f| *f != id) {
                Some(from) => drop(g.record(&from, &id, &method, &params, now)),
                None if method == "launch" => g.start = Some(id.clone()),
                None => {}
            }
            id
        })?;
        Ok((seen, Some(id)))
    }

    /// Brings `app` to the front, started again, and waits for a screen of it. Android brings the app's
    /// task forward as it is, with another package's screen on top when the app had opened one
    /// (Settings' search): that one is closed with Back.
    fn launch(&mut self, app: &str) -> Result<(Seen, String), String> {
        let p = json!({"bundle_id": app, "restart": true});
        self.send("launch", p.as_object().unwrap_or(&Map::new()))?;
        let start = self.io.now_ms();
        let mut tries = 0;
        loop {
            let (seen, id) = self.led_to(None, "launch", &p)?;
            let covered = seen.at.is_some();
            if let Some(id) = id
                && seen.app() == app
            {
                return Ok((seen, id));
            }
            let waited = self.io.now_ms().saturating_sub(start);
            if self.platform == Platform::Android && waited >= COVERED_MS * (tries + 1) {
                tries += 1;
                // Back closes what is over the app. With nothing over it, or after that, Back may have
                // closed the app itself: it is launched again.
                match self.back(None).filter(|_| covered && tries % 2 == 1) {
                    Some((method, params)) => self.send(&method, &params)?,
                    None => self.send("launch", p.as_object().unwrap_or(&Map::new()))?,
                };
            }
            if waited >= LAUNCH_MS {
                return Err(format!("{app} was launched, and isn't in front {} s later", LAUNCH_MS / 1000));
            }
        }
    }

    /// The platform's way back from the screen in `frame`.
    fn back(&self, frame: Option<&ObserveFrame>) -> Option<(String, Map<String, Value>)> {
        let (method, params) = match (self.platform, frame) {
            (Platform::Android, _) => ("button", json!({"button": "back"})),
            (Platform::Ios, None) => ("tap", json!({"selector": {"elementId": "BackButton"}})),
            (Platform::Ios, Some(f)) => ("tap", json!({"selector": back_button(f)?})),
        };
        params.as_object().map(|p| (method.to_owned(), p.clone()))
    }

    /// Sends one step of a path; an element that isn't on the screen is scrolled to.
    fn step(&mut self, step: &Step) -> Result<(), String> {
        let Err(missed) = self.send(&step.method, &step.params) else { return Ok(()) };
        let selector = step.params.get("selector").filter(|_| step.method == "tap" && missed.contains("no element matches"));
        let Some(selector) = selector else { return Err(missed) };
        let target = Target::of("selector", &json!({"selector": selector}))?.ok_or_else(|| missed.clone())?;
        // The search turns round at the end by itself.
        let (platform, call) = (self.platform, self.device_params());
        scroll_to(self.io, platform, call, Direction::Down, target, SEARCH).map_err(|_| missed)?;
        self.send(&step.method, &step.params).map(drop)
    }
}

/// A gesture at a point or a node's key as one at the element there: what still finds it on another
/// screen size or after a restart.
fn by_name(frame: &ObserveFrame, method: &str, p: &Value) -> (String, Value) {
    let tap = |selector: Value| {
        let mut params = json!({"selector": selector});
        if let Some(ms) = p.get("hold_ms").filter(|v| !v.is_null()) {
            params["hold_ms"] = ms.clone();
        }
        ("tap".to_owned(), params)
    };
    let found = match method {
        "tap" => p["x"].as_f64().zip(p["y"].as_f64()).and_then(|(x, y)| selector_at(frame, x, y)),
        "act" if p["action"] == "click" => {
            let roots = frame.windows.iter().filter(|w| p["window"].as_i64() == Some(w.id)).filter_map(|w| w.root.as_ref());
            roots.flat_map(|r| r.walk()).find(|n| p["key"] == json!(n.key)).and_then(|n| selector_for(frame, n))
        }
        _ => None,
    };
    found.map_or_else(|| (method.to_owned(), p.clone()), tap)
}

// ---- nav_graph ---------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Read,
    Record,
    Stop,
    Clear,
}

/// What a call asks for, read; nothing touches the device.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Request {
    Graph { action: Action, app: Option<String> },
    To { screen: Option<String>, via: Option<u64>, app: Option<String>, timeout_ms: u64 },
    Explore(Box<Explore>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Explore {
    app: Option<String>,
    max: u64,
    timeout_ms: u64,
    strategy: Strategy,
    mode: Mode,
    /// Start the app again after this many interactions.
    reset_every: Option<u64>,
    dry_run: bool,
}

fn within(p: &Value, key: &str, default: u64, max: u64) -> Result<u64, String> {
    match opt_u64(p, key) {
        None if p.get(key).is_none_or(Value::is_null) => Ok(default),
        Some(n) if (1..=max).contains(&n) => Ok(n),
        _ => Err(format!("`{key}` is 1 to {max}")),
    }
}

impl Request {
    pub(crate) fn parse(method: &str, p: &Value) -> Result<Request, String> {
        let app = str_param(p, "bundle_id").map(str::to_owned);
        if app.as_deref().is_some_and(str::is_empty) {
            return Err("`bundle_id` is empty".into());
        }
        match method {
            "nav_graph" => {
                let action = match str_param(p, "action").unwrap_or("read") {
                    "read" => Action::Read,
                    "record" => Action::Record,
                    "stop" => Action::Stop,
                    "clear" => Action::Clear,
                    other => return Err(format!("`action` is read, record, stop or clear, not `{other}`")),
                };
                if app.is_some() && matches!(action, Action::Record | Action::Stop) {
                    return Err("a recording is a device's, whatever app is in front: leave out `bundle_id`".into());
                }
                Ok(Request::Graph { action, app })
            }
            "navigate_to" => {
                let screen = str_param(p, "screen").map(str::to_owned);
                let via = opt_u64(p, "via");
                match (&screen, via) {
                    (Some(_), Some(_)) => return Err("give `screen` or `via`, not both: a transition says where it leads".into()),
                    (None, None) => return Err("give `screen`, an id `nav_graph` lists, or `via`, a transition's id".into()),
                    _ => {}
                }
                Ok(Request::To { screen, via, app, timeout_ms: within(p, "timeout_ms", NAVIGATE_MS, 300_000)? })
            }
            _ => {
                let strategy = str_param(p, "strategy");
                let mode = str_param(p, "mode");
                let reset = opt_bool(p, "reset")?.unwrap_or(false);
                if !reset && p.get("reset_every").is_some_and(|v| !v.is_null()) {
                    return Err("`reset_every` goes with `reset: true`".into());
                }
                Ok(Request::Explore(Box::new(Explore {
                    app,
                    max: within(p, "max_interactions", INTERACTIONS, MAX_INTERACTIONS)?,
                    timeout_ms: within(p, "timeout_ms", EXPLORE_MS, MAX_EXPLORE_MS)?,
                    strategy: match strategy {
                        None => Strategy::default(),
                        Some(s) => Strategy::parse(s).ok_or_else(|| format!("`strategy` is {}, not `{s}`", Strategy::NAMES))?,
                    },
                    mode: match mode {
                        None => Mode::default(),
                        Some(m) => Mode::parse(m).ok_or_else(|| format!("`mode` is {}, not `{m}`", Mode::NAMES))?,
                    },
                    reset_every: if reset { Some(within(p, "reset_every", RESET_EVERY, MAX_INTERACTIONS)?) } else { None },
                    dry_run: opt_bool(p, "dry_run")?.unwrap_or(false),
                })))
            }
        }
    }
}

/// Runs the call. `device` is the device's key, which a recording is filed under.
pub(crate) fn run(io: &mut dyn Io, platform: Platform, store: Store, device: &str, p: &Value, req: Request) -> Result<Value, String> {
    let _inside = Inside::enter();
    let mut nav = Nav { io, platform, params: p.clone(), store, keys: None };
    match req {
        Request::Graph { action, app } => nav_graph(&mut nav, device, action, app),
        Request::To { screen, via, app, timeout_ms } => navigate_to(&mut nav, screen, via, app, timeout_ms),
        Request::Explore(e) => explore(&mut nav, &e),
    }
}

fn nav_graph(nav: &mut Nav<'_>, device: &str, action: Action, app: Option<String>) -> Result<Value, String> {
    if matches!(action, Action::Record | Action::Stop) {
        nav.store.set_recording(device, action == Action::Record)?;
    }
    let front = match &app {
        // A graph can be read with its app elsewhere, or no device to read.
        Some(_) => nav.look().ok().and_then(|f| sight(&f)),
        None => sight(&nav.look()?),
    };
    let app = match app.or_else(|| front.as_ref().map(|s| s.app.clone())) {
        Some(app) => app,
        None => return Err("no app is in front: give `bundle_id`, the app whose screens to answer".into()),
    };
    if action == Action::Clear {
        nav.store.clear(nav.platform, &app)?;
    }
    let g = nav.store.read(nav.platform, &app)?;
    let current = front.filter(|s| s.app == app).and_then(|s| g.find(&s).map(str::to_owned));
    let screens: Vec<Value> = g
        .screens
        .iter()
        .map(|(id, s)| {
            json!({"id": id, "source": s.source, "activity": s.activity, "visits": s.visits,
                "first_seen_ms": s.first_seen_ms, "last_seen_ms": s.last_seen_ms})
        })
        .collect();
    let transitions: Vec<Value> = g.transitions.iter().map(|t| json!(t)).collect();
    Ok(json!({"app": app, "current": current, "start": g.start, "recording": nav.store.recording(device),
        "screens": screens, "transitions": transitions}))
}

// ---- navigate_to -------------------------------------------------------------------------------

/// How a run to a screen ended.
struct Trip {
    /// The screen it ended on.
    at: Option<String>,
    path: Vec<String>,
    steps: usize,
    error: Option<String>,
}

fn navigate_to(nav: &mut Nav<'_>, screen: Option<String>, via: Option<u64>, app: Option<String>, timeout_ms: u64) -> Result<Value, String> {
    let start = nav.io.now_ms();
    let seen = nav.settled()?;
    let app = match app {
        Some(app) => app,
        None if seen.at.is_some() => seen.app().to_owned(),
        None => return Err("no app is in front: give `bundle_id`, the app to go to a screen of".into()),
    };
    let g = nav.store.read(nav.platform, &app)?;
    if g.screens.is_empty() {
        return Err(format!("no screen of {app} is known yet: `explore` it, or `nav_graph` with action record and use it"));
    }
    let target = match (&screen, via) {
        (Some(s), _) if g.screens.contains_key(s) => s.clone(),
        (Some(s), _) => {
            let known: Vec<&str> = g.screens.keys().map(String::as_str).collect();
            return Err(format!("no screen `{s}` of {app} is known. Known: {}", known.join(", ")));
        }
        (None, Some(id)) => g.transition(id).map(|t| t.to.clone()).ok_or_else(|| format!("{app} has no transition {id}"))?,
        (None, None) => return Err("give `screen`".into()),
    };
    let trip = travel(nav, &app, &target, via, start.saturating_add(timeout_ms), Some(seen))?;
    let mut out = json!({"reached": trip.error.is_none(), "screen": target, "current": trip.at, "path": trip.path, "steps": trip.steps,
        "duration_ms": nav.io.now_ms().saturating_sub(start)});
    if let Some(e) = trip.error {
        out["error"] = json!(e);
    }
    Ok(out)
}

/// Goes to `target`, or with `via` to where that transition starts and then through it alone.
fn travel(nav: &mut Nav<'_>, app: &str, target: &str, via: Option<u64>, until_ms: u64, first: Option<Seen>) -> Result<Trip, String> {
    let mut trip = Trip { at: None, path: Vec::new(), steps: 0, error: None };
    let mut tried: BTreeSet<String> = BTreeSet::new();
    let mut seen = match first {
        Some(s) => s,
        None => nav.settled()?,
    };
    let mut launched = false;
    loop {
        if seen.app() != app {
            if launched {
                trip.error = Some(format!("{app} left the front for {}", if seen.app().is_empty() { "no app" } else { seen.app() }));
                return Ok(trip);
            }
            launched = true;
            seen = nav.launch(app)?.0;
            trip.steps += 1;
        }
        let Some(at) = seen.at.clone() else { continue };
        let now = wall_now();
        let here = nav.store.change(nav.platform, app, |g| g.see(&at, false, now))?;
        if trip.path.last() != Some(&here) {
            trip.path.push(here.clone());
        }
        trip.at = Some(here.clone());
        if via.is_none() && here == target {
            return Ok(trip);
        }
        if nav.io.canceled() || nav.io.now_ms() >= until_ms || trip.steps >= MAX_STEPS {
            let why = if nav.io.canceled() { "canceled".to_owned() } else { format!("out of time after {} steps", trip.steps) };
            trip.error = Some(format!("{why}, on `{here}`"));
            return Ok(trip);
        }
        let g = nav.store.read(nav.platform, app)?;
        let goal = via.and_then(|id| g.transition(id)).cloned();
        let last = goal.as_ref().filter(|t| t.from == here);
        let step = match (last, &goal) {
            (Some(t), _) if !t.replayable => {
                trip.error = Some(format!("transition {} can't be replayed: what was typed or linked isn't kept", t.id));
                return Ok(trip);
            }
            (Some(t), _) => {
                Some(Step { from: t.from.clone(), to: t.to.clone(), method: t.method.clone(), params: t.params.clone(), id: Some(t.id) })
            }
            (None, goal) => {
                let to = goal.as_ref().map_or(target, |t| t.from.as_str());
                g.path(&here, to, &tried, nav.back(None).as_ref(), true).and_then(|p| p.into_iter().next())
            }
        };
        let Some(step) = step else {
            trip.error = Some(format!("no known way from `{here}` to `{target}` is left to try"));
            return Ok(trip);
        };
        trip.steps += 1;
        let sent = nav.step(&step);
        let failed = sent.as_ref().err().cloned();
        let (after, id) = nav.led_to(sent.is_ok().then_some(&seen.frame), &step.method, &json!(step.params))?;
        seen = after;
        if id.as_deref() != Some(step.to.as_str()) {
            tried.insert(step.key());
            if let Some(t) = step.id {
                nav.store.change(nav.platform, app, |g| g.failed(t))?;
            }
        }
        if last.is_some() {
            trip.path.extend(id.clone().filter(|i| Some(i) != trip.path.last()));
            trip.at = id.clone();
            if id.as_deref() != Some(step.to.as_str()) {
                let ended = id.as_deref().map_or_else(|| "outside the app".to_owned(), |i| format!("on `{i}`"));
                trip.error = Some(failed.unwrap_or_else(|| format!("the transition ended {ended}, not on `{}`", step.to)));
            }
            return Ok(trip);
        }
    }
}

// ---- explore -----------------------------------------------------------------------------------

/// A prompt over the app, answered as an exploring person would: AutoMobile allows a permission and
/// closes the rest.
fn answer_alert(nav: &mut Nav<'_>, frame: &ObserveFrame) -> bool {
    let asks = |w: &sim_core::a11y::wire::Window| {
        w.kind == "alert" || w.app.as_deref().is_some_and(|a| a.contains("permissioncontroller") || a.contains("packageinstaller"))
    };
    if !frame.windows.iter().any(|w| asks(w) && w.root.is_some()) {
        return false;
    }
    let press = |by: &str| json!({"press": by}).as_object().cloned().unwrap_or_default();
    ["accept", "deny"].iter().any(|by| nav.send("system_alert", &press(by)).is_ok())
}

fn explore(nav: &mut Nav<'_>, e: &Explore) -> Result<Value, String> {
    let start = nav.io.now_ms();
    let mut seen = nav.settled()?;
    let app = match &e.app {
        Some(app) => app.clone(),
        None if seen.at.is_some() => seen.app().to_owned(),
        None => return Err("no app is in front: give `bundle_id`, the app to explore".into()),
    };
    // Read before the launch, which may find a screen of its own.
    let before = nav.store.read(nav.platform, &app)?;
    if seen.app() != app && !e.dry_run {
        seen = nav.launch(&app)?.0;
    }
    if e.dry_run {
        return dry_run(nav, e, &app, &seen);
    }
    if e.mode == Mode::Validate {
        return validate(nav, e, &app, &before, start);
    }
    let until = start.saturating_add(e.timeout_ms);
    let mut tried = Tried::default();
    let mut path: Vec<String> = Vec::new();
    let (mut done, mut failed, mut backs, mut outside, mut since_reset) = (0u64, 0u32, 0u32, 0u32, 0u64);
    let mut alerts = 0u32;
    // A keyboard that was told to go and stayed isn't told again.
    let mut keyboard_stays = false;
    let stop = loop {
        if nav.io.canceled() {
            break "canceled".to_owned();
        }
        if done >= e.max {
            break format!("{done} interactions made");
        }
        if nav.io.now_ms() >= until {
            break format!("{} ms passed", e.timeout_ms);
        }
        if failed >= MAX_FAILED {
            break format!("{failed} presses in a row failed");
        }
        // A prompt that comes back each time isn't answered for ever.
        if alerts < MAX_OUTSIDE && answer_alert(nav, &seen.frame) {
            alerts += 1;
            nav.io.sleep_ms(START_MS);
            seen = nav.settled()?;
            continue;
        }
        if seen.app() != app {
            outside += 1;
            if outside > MAX_OUTSIDE {
                break format!(
                    "left the app {outside} times in a row, last for {}",
                    if seen.app().is_empty() { "no app" } else { seen.app() }
                );
            }
            // Back closes what the last press opened; a restart is for what that doesn't bring back.
            seen = match nav.back(Some(&seen.frame)).filter(|_| outside == 1) {
                Some((method, params)) if nav.send(&method, &params).is_ok() => nav.led_to(None, &method, &json!(params))?.0,
                _ => match nav.launch(&app) {
                    Ok((again, _)) => again,
                    Err(e) => break e,
                },
            };
            continue;
        }
        // It covers what is under it, so it is put away first. Android's only: iOS's goes by connecting a
        // hardware keyboard, which would stay connected.
        if seen.keys.is_none() {
            keyboard_stays = false;
        } else if nav.platform == Platform::Android && !keyboard_stays {
            keyboard_stays = true;
            if nav.send("keyboard", json!({"hide": true}).as_object().unwrap_or(&Map::new())).is_ok() {
                seen = nav.settled()?;
                continue;
            }
        }
        let Some(at) = seen.at.clone() else { continue };
        let now = wall_now();
        let here = nav.store.change(nav.platform, &app, |g| g.see(&at, false, now))?;
        if !path.contains(&here) {
            path.push(here.clone());
        }
        if e.reset_every.is_some_and(|n| since_reset >= n) {
            since_reset = 0;
            seen = match nav.launch(&app) {
                Ok((again, _)) => again,
                Err(e) => break e,
            };
            continue;
        }
        let all = seen.candidates();
        tried.saw(&all);
        let Some(pick) = tried.rank(&here, &all, e.strategy, e.mode).first().map(|(c, _)| (*c).clone()) else {
            // Nothing left here: back the way it came, unless this is where the app starts.
            let start_screen = nav.store.read(nav.platform, &app)?.start;
            backs += 1;
            if start_screen.as_deref() == Some(here.as_str()) || backs > MAX_BACKS {
                break "everything found was tried".to_owned();
            }
            seen = match nav.back(Some(&seen.frame)) {
                Some((method, params)) if nav.send(&method, &params).is_ok() => nav.led_to(Some(&seen.frame), &method, &json!(params))?.0,
                _ => match nav.launch(&app) {
                    Ok((again, _)) => again,
                    Err(e) => break e,
                },
            };
            continue;
        };
        crate::progress::call_progress(&format!("{done} of {} interactions, {} screens", e.max, path.len()));
        let (method, params) = press(&pick);
        match nav.send(&method, &params) {
            Ok(_) => {
                let (after, _) = nav.led_to(Some(&seen.frame), &method, &json!(params))?;
                let changed = after.app() != app || after.at != seen.at || pick.scrolls && after.candidates() != all;
                tried.pressed(&here, &pick, changed);
                (failed, backs, done, since_reset) = (0, 0, done + 1, since_reset + 1);
                if after.app() == app {
                    outside = 0;
                }
                seen = after;
            }
            Err(_) => {
                tried.pressed(&here, &pick, false);
                failed += 1;
                seen = nav.settled()?;
            }
        }
    };
    let after = nav.store.read(nav.platform, &app)?;
    let (pressed, found) = tried.coverage();
    let new: Vec<&String> = after.screens.keys().filter(|s| !before.screens.contains_key(*s)).collect();
    Ok(json!({"app": app, "stopped": stop, "interactions": done, "screens": path, "new_screens": new,
        "new_transitions": after.transitions.len().saturating_sub(before.transitions.len()),
        "coverage": {"pressed": pressed, "found": found, "percent": (pressed * 100).checked_div(found).unwrap_or(0)},
        "current": seen.at.filter(|s| s.app == app).and_then(|s| after.find(&s).map(str::to_owned)),
        "duration_ms": nav.io.now_ms().saturating_sub(start)}))
}

/// The call that presses or scrolls `c`.
fn press(c: &Candidate) -> (String, Map<String, Value>) {
    let (x, y) = c.bounds.center();
    let (method, params) = if c.scrolls {
        let reach = c.bounds.height / 3;
        ("swipe", json!({"x1": x, "y1": y + reach, "x2": x, "y2": y - reach}))
    } else {
        match &c.selector {
            Some(s) => ("tap", json!({"selector": s})),
            None => ("tap", json!({"x": x, "y": y})),
        }
    };
    (method.to_owned(), params.as_object().cloned().unwrap_or_default())
}

/// What a run would press first on the screen in front; nothing is sent.
fn dry_run(nav: &mut Nav<'_>, e: &Explore, app: &str, seen: &Seen) -> Result<Value, String> {
    if seen.app() != app {
        return Err(format!("`dry_run` reads the screen in front, which is {}'s, not {app}'s: launch it first", seen.app()));
    }
    let g = nav.store.read(nav.platform, app)?;
    let here = seen.at.as_ref().and_then(|s| g.find(s).map(str::to_owned));
    let all = seen.candidates();
    let tried = Tried::default();
    let plan: Vec<Value> = tried
        .rank("", &all, e.strategy, e.mode)
        .into_iter()
        .take(PLANNED)
        .map(|(c, score)| {
            let (method, params) = press(c);
            let leads = g.transitions.iter().find(|t| Some(&t.from) == here.as_ref() && t.method == method && t.params == params);
            json!({"method": method, "params": params, "label": c.label, "score": score.total, "leads_to": leads.map(|t| &t.to)})
        })
        .collect();
    Ok(json!({"app": app, "dry_run": true, "current": here, "found": all.len(), "plan": plan}))
}

/// Goes through each transition that can be replayed, and says which still lead where they did.
fn validate(nav: &mut Nav<'_>, e: &Explore, app: &str, g: &Graph, start: u64) -> Result<Value, String> {
    let known: Vec<_> = g.transitions.iter().filter(|t| t.replayable && t.method != "launch").cloned().collect();
    if known.is_empty() {
        return Err(format!("no transition of {app} is known to validate: `explore` it with mode hybrid first"));
    }
    let until = start.saturating_add(e.timeout_ms);
    let mut results = Vec::new();
    let mut stop = "every known transition was tried".to_owned();
    for t in &known {
        if nav.io.canceled() || nav.io.now_ms() >= until || results.len() as u64 >= e.max {
            stop = format!("{} of {} transitions tried", results.len(), known.len());
            break;
        }
        crate::progress::call_progress(&format!("{} of {} transitions", results.len(), known.len()));
        let trip = travel(nav, app, &t.to, Some(t.id), until, None)?;
        let mut r = json!({"id": t.id, "from": t.from, "to": t.to, "holds": trip.error.is_none(), "ended": trip.at});
        if let Some(e) = trip.error {
            r["error"] = json!(e);
        }
        results.push(r);
    }
    let holds = results.iter().filter(|r| r["holds"] == json!(true)).count();
    Ok(json!({"app": app, "stopped": stop, "interactions": results.len(), "holds": holds, "transitions": results,
        "duration_ms": nav.io.now_ms().saturating_sub(start)}))
}

#[cfg(test)]
#[path = "navigation_tests.rs"]
mod tests;
