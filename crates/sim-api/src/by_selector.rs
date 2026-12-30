//! Gestures aimed at an element instead of a point (#4767): `tap`, `type`, `swipe`, `scroll` and
//! `drag_and_drop` take a selector, read the screen, and send the same call in pixels.
//!
//! - **`selector`** (`tap`, `type`; `drag_and_drop`'s `from` and `to` are one in place of a point) is
//!   an object of the keys a plan step takes (`text`, `elementId`, `testTag`, `container`, `index`,
//!   ...), found by the same resolver (`sim_core::selector`): AutoMobile's rules, the default there
//!   too. `search_ms` looks again until the element shows (AutoMobile's `searchUntil`).
//! - **`tap`** presses the element's clickable owner, off the keyboard and any window over it.
//!   `ensure_checked` reads the toggle first: one already in that state isn't tapped (`skipped:
//!   already-checked`), and one that is tapped is read again (AutoMobile's 750 ms of polls) until it
//!   flipped, an error when it didn't. A row whose one toggle is inside it counts as that toggle.
//! - **After a `launch`** by this process, the first `tap` (or `type`'s) on an iOS device is held
//!   until its target has kept its place for [`HOLD_MS`] (#5927), and says so in `after_launch`.
//! - **`type`** taps the field unless it has the focus already, waits for the focus, then types: text
//!   never goes to whatever else had it.
//! - **`swipe`** and **`scroll`** take `direction`, across 80% of the `container` or of the
//!   scrollable `sim_core::selector::scroll_search` picks (AutoMobile's `getSwipeWithinBounds` and
//!   auto target), and with `look_for` go on until the element shows (its `lookFor`).
//!
//! An element that isn't there, or a selector that names several when it asked for one, sends
//! nothing. The call made in pixels is the ordinary one (`act_around`'s waits, the events a recording
//! keeps, the backend asked for), so a selector adds a read, never a second way to send a gesture.
//! The read is `observe`'s, of the main display; on Android it takes the call's `backend`.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::{Node, ObserveFrame};
use sim_core::a11y::{Bounds, Role};
use sim_core::platform::Platform;
use sim_core::selector::scroll_search::{self, Direction, Ended, Limits, Move, Surface};
use sim_core::selector::stable_tap::same_place;
use sim_core::selector::{self as lookup, Intent, Query, Resolved};

use crate::act_around::{Found, with_found};
use crate::params::{opt_bool, opt_u64, str_param};
use crate::reader_press::{self, Aim, Takes, with_aim};

/// The methods that take an element.
pub(crate) const METHODS: [&str; 5] = ["tap", "type", "swipe", "scroll", "drag_and_drop"];

/// The parameters this module reads and the call in pixels doesn't have.
const PARAMS: [&str; 9] =
    ["selector", "search_ms", "ensure_checked", "direction", "container", "look_for", "max_swipes", "max_time_ms", "max_unchanged_swipes"];

/// The longest `search_ms` (AutoMobile's `searchUntil.duration`).
const MAX_SEARCH_MS: u64 = 12_000;
/// Pause between two looks for an element.
pub(crate) const POLL_MS: u64 = 100;
/// The waits between the reads that judge `ensure_checked` after the tap (AutoMobile's
/// `ENSURE_CHECKED_POLL_BACKOFF_MS`).
const CHECKED_POLLS_MS: [u64; 4] = [50, 100, 200, 400];
/// How long `ensure_checked` presses an iOS switch: the 10 ms of a plain tap often doesn't flip one
/// (iOS 27.2's Settings, measured), 80 ms does.
const SWITCH_HOLD_MS: u64 = 80;
/// How long a tapped field has to take the focus.
const FOCUS_MS: u64 = 3_000;
/// How long the first element tapped after an iOS `launch` must keep its place. For about half a second
/// after an app can first be read it may drop a touch, or move its rows (iOS 27.2's Settings, #5927).
const HOLD_MS: u64 = 500;
/// The most the time between two reads counts for: a read that takes longer means the app was busy, and
/// says nothing of where its rows were meanwhile. That makes the hold 0.6 to 0.8 s of real time, which it
/// takes: in 24 launches of Settings the rows moved 0.3 to 1 s after the first read on an iPad and 0.2 to
/// 0.8 s on an iPhone (iOS 27.2), and 500 ms of plain time ends before that in 10 of 24 and 2 of 24.
const HOLD_GAP_MS: u64 = 200;
/// The longest that tap is held. It is sent then all the same.
const HOLD_LIMIT_MS: u64 = 4_000;
/// How long after a launch a first tap is still held: an app this long up is ready.
const LAUNCH_FRESH: Duration = Duration::from_secs(30);
/// When this process last launched an app on each iOS device (its UDID in lower case, as leases have it) whose first tap hasn't come.
static LAUNCHED: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

/// An app was launched on the iOS device `udid`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "only a Mac launches on iOS"))]
pub(crate) fn launched(udid: &str) {
    LAUNCHED.lock().unwrap_or_else(PoisonError::into_inner).insert(udid.to_ascii_lowercase(), Instant::now());
}

/// Whether the next tap on `udid` is the first after a launch not long before `now`. True once.
fn take_launch(udid: &str, now: Instant) -> bool {
    let at = LAUNCHED.lock().unwrap_or_else(PoisonError::into_inner).remove(&udid.to_ascii_lowercase());
    at.is_some_and(|at| now.saturating_duration_since(at) < LAUNCH_FRESH)
}

/// How long a search's swipe takes: slow, so the list doesn't fling past the element.
const SEARCH_SWIPE_MS: u64 = 600;
/// How much of the container one swipe covers.
pub(crate) const SWIPE_TRAVEL: f64 = 0.8;

fn given<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).filter(|v| !v.is_null())
}

/// Whether `v`, an end of a drag, names an element instead of a point.
fn end_is_selector(v: Option<&Value>) -> bool {
    v.and_then(Value::as_object).is_some_and(|o| !o.is_empty() && !o.contains_key("x") && !o.contains_key("y"))
}

/// Whether the call aims at an element.
pub(crate) fn wanted(method: &str, p: &Value) -> bool {
    METHODS.contains(&method)
        && (PARAMS.iter().any(|k| given(p, k).is_some())
            || method == "drag_and_drop" && (end_is_selector(p.get("from")) || end_is_selector(p.get("to"))))
}

/// Whether everything the call aims at is an element: a drag may go from one to a point.
pub(crate) fn only_elements(method: &str, p: &Value) -> bool {
    wanted(method, p) && (method != "drag_and_drop" || end_is_selector(p.get("from")) && end_is_selector(p.get("to")))
}

/// A gesture in pixels has them all: one with neither says both ways to aim it.
pub(crate) fn check_points(method: &str, p: &Value) -> Result<(), String> {
    let (points, element): (&[&str], _) = match method {
        "tap" => (&["x", "y"], "`selector`, the element to tap"),
        "swipe" => (&["x1", "y1", "x2", "y2"], "`direction` or `edge`"),
        "scroll" => (&["x", "y"], "`direction`"),
        _ => return Ok(()),
    };
    if points.iter().all(|k| given(p, k).is_some()) {
        return Ok(());
    }
    let names: Vec<String> = points.iter().map(|k| format!("`{k}`")).collect();
    Err(format!("`{method}` needs {} in pixels, or {element}", names.join(", ")))
}

/// A selector and how to name it in an error.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub(crate) query: Query,
    pub(crate) name: String,
}

impl Target {
    pub(crate) fn read(key: &str, v: &Value) -> Result<Target, String> {
        let map = v.as_object().ok_or_else(|| format!("`{key}` is a selector, an object such as {{\"text\": \"Settings\"}}"))?;
        let query = Query::from_json(map).map_err(|e| format!("`{key}`: {e}"))?;
        Ok(Target { query, name: v.to_string() })
    }

    pub(crate) fn of(key: &str, p: &Value) -> Result<Option<Target>, String> {
        given(p, key).map(|v| Target::read(key, v)).transpose()
    }
}

/// One end of a drag.
#[derive(Clone, Debug)]
enum End {
    /// As the call gave it.
    Point,
    Element(Box<Target>),
}

/// What a call asked for.
#[derive(Clone, Debug)]
enum Ask {
    Tap { target: Target, search_ms: u64, checked: Option<bool> },
    Type { target: Target, search_ms: u64 },
    Drag { from: End, to: End, search_ms: u64 },
    Swipe { direction: Direction, container: Option<Target>, look_for: Option<Box<(Target, Limits)>> },
}

/// The parameters of `method` that are for an element, read; nothing touches the device.
fn ask(method: &str, p: &Value) -> Result<Ask, String> {
    if !matches!(str_param(p, "display"), None | Some("main" | "active")) || given(p, "panel") == Some(&Value::Bool(true)) {
        return Err("an element is found on the device's main display: give pixels for another `display`, or for `panel`".into());
    }
    let takes: &[&str] = match method {
        "tap" => &["selector", "search_ms", "ensure_checked"],
        "type" => &["selector", "search_ms"],
        "drag_and_drop" => &["search_ms"],
        _ => &["direction", "container", "look_for", "max_swipes", "max_time_ms", "max_unchanged_swipes"],
    };
    if let Some(other) = PARAMS.iter().find(|k| given(p, k).is_some() && !takes.contains(k)) {
        return Err(format!("`{method}` takes no `{other}`"));
    }
    let instead = |points: &[&str], of: &str| match points.iter().find(|k| given(p, k).is_some()) {
        Some(k) => Err(format!("give `{of}` or pixels (`{k}`), not both")),
        None => Ok(()),
    };
    let search_ms = opt_u64(p, "search_ms").unwrap_or(0);
    if search_ms > MAX_SEARCH_MS {
        return Err(format!("`search_ms` is at most {MAX_SEARCH_MS}"));
    }
    match method {
        "tap" | "type" => {
            let Some(target) = Target::of("selector", p)? else {
                return Err("`search_ms` and `ensure_checked` go with `selector`, the element they are about".into());
            };
            if method == "type" {
                return Ok(Ask::Type { target, search_ms });
            }
            instead(&["x", "y"], "selector")?;
            let checked = opt_bool(p, "ensure_checked")?;
            if checked.is_some() && given(p, "retry_if_no_change") == Some(&Value::Bool(true)) {
                return Err("`ensure_checked` reads the toggle itself: a second tap (`retry_if_no_change`) would flip it back".into());
            }
            Ok(Ask::Tap { target, search_ms, checked })
        }
        "drag_and_drop" => {
            let end = |key: &str| match p.get(key) {
                v if end_is_selector(v) => Target::read(key, v.unwrap_or(&Value::Null)).map(|t| End::Element(Box::new(t))),
                _ => Ok(End::Point),
            };
            let (from, to) = (end("from")?, end("to")?);
            if matches!((&from, &to), (End::Point, End::Point)) {
                return Err("`search_ms` goes with an element as `from` or `to`".into());
            }
            Ok(Ask::Drag { from, to, search_ms })
        }
        _ => {
            let direction = str_param(p, "direction").ok_or("give `direction` (up, down, left or right), or pixels")?;
            let direction =
                Direction::parse(direction).ok_or_else(|| format!("`direction` is up, down, left or right, not `{direction}`"))?;
            instead(&["x1", "y1", "x2", "y2", "x", "y", "dx", "dy", "edge"], "direction")?;
            let look_for = Target::of("look_for", p)?;
            let caps = ["max_swipes", "max_time_ms", "max_unchanged_swipes"];
            if let (None, Some(k)) = (&look_for, caps.iter().find(|k| given(p, k).is_some())) {
                return Err(format!("`{k}` limits a search: give `look_for`, the element to scroll to"));
            }
            if look_for.is_some() && given(p, "duration_ms").is_some() {
                return Err("`duration_ms` is a single swipe's: a search (`look_for`) times its own".into());
            }
            if look_for.is_some() && given(p, "return").is_some() {
                return Err("`return` is a single swipe's: a search (`look_for`) only goes on".into());
            }
            let count = |k: &str| -> Result<Option<u32>, String> {
                match given(p, k) {
                    None => Ok(None),
                    Some(v) => v
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .filter(|n| *n > 0)
                        .map(Some)
                        .ok_or_else(|| format!("`{k}` is a count from 1")),
                }
            };
            let default = Limits::default();
            let limits = Limits {
                max_swipes: count("max_swipes")?,
                max_time_ms: count("max_time_ms")?.map_or(default.max_time_ms, u64::from),
                max_unchanged: count("max_unchanged_swipes")?.unwrap_or(default.max_unchanged),
            };
            Ok(Ask::Swipe { direction, container: Target::of("container", p)?, look_for: look_for.map(|t| Box::new((t, limits))) })
        }
    }
}

/// The call without this module's parameters.
fn stripped(p: &Value) -> Map<String, Value> {
    let mut o = p.as_object().cloned().unwrap_or_default();
    o.retain(|k, _| !PARAMS.contains(&k.as_str()));
    o
}

/// The call in pixels with stand-in points, for a check of its other parameters before anything is
/// read. An error is this module's own refusal.
pub(crate) fn stand_in(method: &str, p: &Value) -> Result<Value, String> {
    let ask = ask(method, p)?;
    let mut call = stripped(p);
    let point = json!({"x": 1, "y": 1});
    match ask {
        Ask::Tap { .. } => put_point(&mut call, (1, 1)),
        Ask::Type { .. } => {}
        Ask::Drag { from, to, .. } => {
            for (k, end) in [("from", from), ("to", to)] {
                if let End::Element(_) = end {
                    call.insert(k.into(), point.clone());
                }
            }
        }
        Ask::Swipe { direction, .. } => {
            put_stroke(method, &mut call, &Move { direction, x: 2, y: 2, dx: 2, dy: 2 });
        }
    }
    Ok(Value::Object(call))
}

fn put_point(call: &mut Map<String, Value>, (x, y): (i64, i64)) {
    call.insert("x".into(), json!(x));
    call.insert("y".into(), json!(y));
}

/// `swipe`'s ends (the finger moves about the center) or `scroll`'s point and distance.
fn put_stroke(method: &str, call: &mut Map<String, Value>, m: &Move) {
    let args = if method == "swipe" {
        json!({"x1": m.x - m.dx / 2, "y1": m.y - m.dy / 2, "x2": m.x + m.dx / 2, "y2": m.y + m.dy / 2})
    } else {
        json!({"x": m.x, "y": m.y, "dx": m.dx, "dy": m.dy})
    };
    if let Value::Object(args) = args {
        call.extend(args);
    }
}

/// The device a call runs on: its screen, its gestures and the time.
pub(crate) trait Io {
    /// `observe`'s answer.
    fn observe(&mut self) -> Result<Value, String>;
    /// Sends `method` with a call in pixels.
    fn send(&mut self, method: &str, call: Value) -> Result<Value, String>;
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
    /// Whether the caller asked to stop.
    fn canceled(&mut self) -> bool;
    /// Whether this tap is the first since this process launched an app here. Asking uses it up.
    fn just_launched(&mut self) -> bool {
        false
    }
    /// Whether a screen reader runs, asked of the device where a read couldn't say.
    fn reader_runs(&mut self) -> Result<bool, String> {
        Err("the device can't be asked".into())
    }
}

/// The session's device, through `route`: the method table past the lease and the unpark.
pub(crate) struct Live<'a> {
    pub session: &'a mut crate::Session,
    pub platform: Platform,
    pub params: &'a Value,
    pub route: fn(&mut crate::Session, &str, &Value) -> Result<Value, String>,
    pub started: Instant,
    /// Whether the call's `backend` is its reads' on every platform (`wait_for`), not only on Android.
    pub reads_only: bool,
}

impl Io for Live<'_> {
    fn observe(&mut self) -> Result<Value, String> {
        let mut p = Map::new();
        // iOS's reader has one path; its `type` reads `backend` as its own.
        let backend = (self.platform == Platform::Android || self.reads_only).then_some("backend");
        let set = (self.platform == Platform::Ios).then_some("set");
        for k in ["device", "platform"].into_iter().chain(backend).chain(set) {
            if let Some(v) = given(self.params, k) {
                p.insert(k.into(), v.clone());
            }
        }
        (self.route)(self.session, "observe", &Value::Object(p))
    }

    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        (self.route)(self.session, method, &call)
    }

    fn now_ms(&mut self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn canceled(&mut self) -> bool {
        crate::act_around::canceled()
    }

    fn just_launched(&mut self) -> bool {
        self.platform == Platform::Ios
            && crate::lease::device_key(self.session, self.params).is_ok_and(|udid| take_launch(&udid, Instant::now()))
    }

    fn reader_runs(&mut self) -> Result<bool, String> {
        let (platform, udid) = crate::methods::resolve(self.session, self.params)?;
        reader_press::runs(self.session, platform, &udid, self.params)
    }
}

/// How many of the screen's texts an answer or an error names.
pub(crate) const SHOWN: usize = 12;

/// Runs a call [`wanted`] says is for an element.
pub(crate) fn run(io: &mut dyn Io, platform: Platform, method: &str, p: &Value) -> Result<Value, String> {
    let ask = ask(method, p)?;
    // The rest of the call is checked before the screen is read for it.
    crate::refuse_early::refuse(platform, method, &stand_in(method, p)?)?;
    let call = stripped(p);
    match ask {
        Ask::Tap { target, search_ms, checked: None } => {
            let seen = look(io, &target, search_ms, Goal::Tap);
            let (seen, held) = hold(io, &target, Goal::Tap, seen)?;
            let answer = tap(io, call, &seen)?;
            Ok(with_held(with_target(answer, seen.at), held))
        }
        Ask::Tap { target, search_ms, checked: Some(want) } => ensure_checked(io, call, &target, search_ms, want),
        Ask::Type { target, search_ms } => type_into(io, platform, call, &target, search_ms),
        Ask::Drag { from, to, search_ms } => drag(io, call, from, to, search_ms),
        Ask::Swipe { direction, container, look_for: None } => {
            let frame = parsed(&io.observe()?)?;
            let bounds =
                scroll_search::pick_container(&frame, direction, container.as_ref().map(|c| &c.query), None).map_err(
                    |e| match &container {
                        Some(c) => format!("the container: {}", lookup_error(&c.name, &elsewhere(&frame, &c.query, e))),
                        None => format!("the container: {}", lookup_error("", &e)),
                    },
                )?;
            let stroke = scroll_search::plan_move(bounds, direction, SWIPE_TRAVEL);
            let mut call = call;
            put_stroke(method, &mut call, &stroke);
            let answer = io.send(method, Value::Object(call))?;
            Ok(with_target(answer, json!({"container": bounds_json(bounds)})))
        }
        Ask::Swipe { direction, container, look_for: Some(search_for) } => {
            let (target, limits) = *search_for;
            search(io, method, call, direction, container, target, limits)
        }
    }
}

// ---- Finding ---------------------------------------------------------------------------------

/// The screen an element was found in, and where.
struct Seen {
    frame: Value,
    typed: ObserveFrame,
    point: (i64, i64),
    bounds: Bounds,
    /// `target` in the answer.
    at: Value,
    /// The node a screen reader's press goes to, when one takes the touches.
    window: i64,
    key: String,
}

pub(crate) fn parsed(frame: &Value) -> Result<ObserveFrame, String> {
    ObserveFrame::from_value(frame)
}

pub(crate) fn lookup_error(name: &str, e: &lookup::Error) -> String {
    match e {
        lookup::Error::NotFound => format!("no element matches {name}"),
        other => format!("selector {name}: {other}"),
    }
}

fn bounds_json(b: sim_core::a11y::Bounds) -> Value {
    json!({"x": b.x, "y": b.y, "width": b.width, "height": b.height})
}

/// What the answer says of a found element: where the gesture lands, and how observe names the node.
pub(crate) fn describe(found: &Resolved<'_>, (x, y): (i64, i64)) -> Value {
    let n = found.matched;
    let mut v = json!({"x": x, "y": y, "window": found.window, "key": found.node.key, "bounds": bounds_json(found.bounds)});
    let texts = [("label", n.label.as_deref()), ("identifier", n.identifier.as_deref())];
    for (k, t) in texts {
        if let Some(t) = t.filter(|t| !t.is_empty()) {
            v[k] = json!(t);
        }
    }
    // Two matches to AutoMobile, which refuses the same `unique` selector (#4580).
    if !found.merged.is_empty() {
        v["merged"] = found.merged.iter().map(|n| json!(n.key)).collect();
    }
    v
}

/// A miss of `q` in `frame`, naming the display that has it when that isn't the main one: a drag and a
/// swipe go where a tap does. [`lookup::resolve`] says so of a tap by itself.
fn elsewhere(frame: &ObserveFrame, q: &Query, e: lookup::Error) -> lookup::Error {
    match e {
        lookup::Error::NotFound => lookup::other_display(frame, q).map_or(e, lookup::Error::OtherDisplay),
        e => e,
    }
}

/// Why an element can't be aimed at.
#[derive(Debug)]
struct Miss {
    why: String,
    /// It is on the screen, under something else.
    covered: bool,
}

impl From<String> for Miss {
    fn from(why: String) -> Self {
        Miss { why, covered: false }
    }
}

impl From<Miss> for String {
    fn from(miss: Miss) -> Self {
        miss.why
    }
}

/// Reads the screen until `target` is on it, for `search_ms` (0: one look). A selector that can't be
/// used, or that names several where it asked for one, won't change by waiting.
fn look(io: &mut dyn Io, target: &Target, search_ms: u64, goal: Goal) -> Result<Seen, Miss> {
    let start = io.now_ms();
    loop {
        reader_press::note(Takes::No);
        let frame = io.observe()?;
        let typed = parsed(&frame)?;
        let (mut absent, mut covered) = (false, false);
        let missed = match pick(&typed, &target.query, goal) {
            Ok(found) => match found.tap_point(&typed) {
                Ok(point) => {
                    let at = describe(&found, point);
                    let (bounds, window, key) = (found.bounds, found.window, found.node.key.clone());
                    return Ok(Seen { point, bounds, at, window, key, frame, typed });
                }
                Err(why) => {
                    covered = why.starts_with(sim_core::a11y::ios_act::COVERED);
                    format!("selector {}: {why}", target.name)
                }
            },
            Err(e @ (lookup::Error::Invalid(_) | lookup::Error::Ambiguous { .. })) => return Err(lookup_error(&target.name, &e).into()),
            Err(e) => {
                let e = elsewhere(&typed, &target.query, e);
                absent = matches!(e, lookup::Error::NotFound);
                lookup_error(&target.name, &e)
            }
        };
        let spent = io.now_ms().saturating_sub(start);
        if spent >= search_ms {
            let waited = if search_ms > 0 { format!(" within {search_ms} ms") } else { String::new() };
            let hidden = if absent { hidden_content(&typed) } else { String::new() };
            return Err(Miss { why: format!("{missed}{waited}; nothing was sent. {}{hidden}", on_screen(&typed)), covered });
        }
        if io.canceled() {
            return Err(format!("{}: canceled while looking for {}", sim_android::ui::NOT_SENT, target.name).into());
        }
        io.sleep_ms(POLL_MS.min(search_ms - spent));
    }
}

/// `seen`, found again until it has kept its place for [`HOLD_MS`] when this is the first tap after a
/// launch, with what the answer says of that. Past [`HOLD_LIMIT_MS`] the tap goes where the element was
/// last seen, `held_still: false`; one that is gone or covered by then is a miss as ever. One covered
/// at first is waited for too: while an app opens, the home screen can still be over it (#5917).
fn hold(io: &mut dyn Io, target: &Target, goal: Goal, first: Result<Seen, Miss>) -> Result<(Seen, Option<Value>), String> {
    if first.as_ref().is_err_and(|miss| !miss.covered) || !io.just_launched() {
        return Ok((first?, None));
    }
    let start = io.now_ms();
    let (mut seen, mut kept_ms, mut reads) = (first, 0, 0u32);
    loop {
        if io.canceled() {
            return Err(format!("{}: canceled while waiting for {} to hold still", sim_android::ui::NOT_SENT, target.name));
        }
        let read_at = io.now_ms();
        let waited = read_at.saturating_sub(start);
        let still = seen.is_ok() && kept_ms >= HOLD_MS;
        if still || waited >= HOLD_LIMIT_MS {
            return Ok((seen?, Some(json!({"held_still": still, "waited_ms": waited, "reads": reads}))));
        }
        io.sleep_ms(POLL_MS);
        let next = look(io, target, 0, goal);
        reads += 1;
        let kept = matches!((&seen, &next), (Ok(a), Ok(b)) if same_place(a.bounds, b.bounds));
        kept_ms = if kept { kept_ms + io.now_ms().saturating_sub(read_at).min(HOLD_GAP_MS) } else { 0 };
        seen = next;
    }
}

fn with_held(mut answer: Value, held: Option<Value>) -> Value {
    if let Some(held) = held {
        answer["after_launch"] = held;
    }
    answer
}

/// The texts of the main display a person can see, so a miss says what was there instead.
pub(crate) fn texts_on_screen(frame: &ObserveFrame) -> Vec<String> {
    let mut texts: Vec<String> = Vec::new();
    for n in lookup::nodes_on_screen(frame) {
        let Some(label) = n.label.as_deref().map(str::trim).filter(|l| !l.is_empty()) else { continue };
        let short: String = label.chars().take(40).collect();
        if !texts.contains(&short) {
            texts.push(short);
        }
    }
    texts
}

/// The first of those texts, for an error.
fn on_screen(frame: &ObserveFrame) -> String {
    let texts = texts_on_screen(frame);
    if texts.is_empty() {
        return "The screen lists no text".into();
    }
    let more = texts.len().saturating_sub(SHOWN);
    let texts: Vec<String> = texts.iter().take(SHOWN).map(|t| format!("{t:?}")).collect();
    let more = if more > 0 { format!(" and {more} more") } else { String::new() };
    format!("On screen: {}{more}", texts.join(", "))
}

/// Where an element that wasn't found may be all the same: the parts of the screen whose content the
/// tree likely lacks (`hidden_regions`, #4474). Empty when there is none.
fn hidden_content(frame: &ObserveFrame) -> String {
    let regions: Vec<String> = frame
        .hidden_regions
        .iter()
        .map(|r| format!("{}x{} at ({}, {}) in window {}", r.bounds.width, r.bounds.height, r.bounds.x, r.bounds.y, r.window))
        .collect();
    if regions.is_empty() {
        return String::new();
    }
    format!(". It may be in content accessibility can't see (hidden_regions: {}): take a screenshot and aim in pixels", regions.join("; "))
}

/// `answer` with where the gesture went: `null` (a gesture with nothing to say) becomes an object.
fn with_target(answer: Value, at: Value) -> Value {
    let mut o = match answer {
        Value::Object(o) => o,
        _ => Map::new(),
    };
    o.insert("target".into(), at);
    Value::Object(o)
}

// ---- The gestures ----------------------------------------------------------------------------

/// Taps where `seen` found the element: every tap by selector is this one. The screen it was found in is the one a retry
/// judges by, and with a screen reader on the element is pressed the reader's way, once (`reader_press`).
fn tap(io: &mut dyn Io, mut call: Map<String, Value>, seen: &Seen) -> Result<Value, String> {
    put_point(&mut call, seen.point);
    let aim = Aim::of(&seen.typed, seen.window, &seen.key);
    with_found(Found::of(&seen.frame), || with_aim(aim, || io.send("tap", Value::Object(call))))
}

/// The toggle a resolved element is, by the box to press: itself, the one inside it (a settings row
/// holds its switch), or the one around it (SwiftUI's switch holds its label, as a button).
fn toggle<'a>(frame: &'a ObserveFrame, found: &Resolved<'a>) -> Result<&'a Node, String> {
    let is_toggle = |n: &&Node| n.checked.is_some();
    // iOS nests the knob's switch in the row's: the innermost is what a tap flips.
    let innermost = |n: &'a Node| n.walk().into_iter().rfind(|n| is_toggle(n) && n.bounds.is_some()).unwrap_or(n);
    if let Some(n) = [found.node, found.matched].into_iter().find(is_toggle) {
        return Ok(innermost(n));
    }
    let inside = outermost_toggles(found.node);
    match inside.as_slice() {
        [one] => return Ok(innermost(one)),
        [] => {}
        several => return Err(format!("it holds {} toggles: name one of them", several.len())),
    }
    let root = frame.windows.iter().find(|w| w.id == found.window).and_then(|w| w.root.as_ref());
    let around = root.into_iter().flat_map(Node::walk).filter(is_toggle).find(|t| t.walk().iter().any(|n| n.key == found.node.key));
    around
        .map(innermost)
        .ok_or_else(|| "it is not a toggle, and holds none (`ensure_checked` needs a switch, checkbox or radio button)".to_owned())
}

/// The toggles under `n` that aren't inside another.
fn outermost_toggles(n: &Node) -> Vec<&Node> {
    if n.checked.is_some() { vec![n] } else { n.children.iter().flat_map(outermost_toggles).collect() }
}

/// The toggle's state in `frame`; `None` when it isn't found there.
fn checked_in(frame: &ObserveFrame, target: &Target) -> Option<bool> {
    let found = lookup::resolve(frame, &target.query, Intent::Tap).ok()?;
    toggle(frame, &found).ok()?.checked
}

pub(crate) fn ensure_checked(
    io: &mut dyn Io,
    mut call: Map<String, Value>,
    target: &Target,
    search_ms: u64,
    want: bool,
) -> Result<Value, String> {
    let seen = look(io, target, search_ms, Goal::Tap);
    let (mut seen, held) = hold(io, target, Goal::Tap, seen)?;
    let found = lookup::resolve(&seen.typed, &target.query, Intent::Tap).map_err(|e| lookup_error(&target.name, &e))?;
    let knob = toggle(&seen.typed, &found).map_err(|e| format!("selector {}: {e}; nothing was sent", target.name))?;
    if knob.checked == Some(want) {
        return Ok(with_held(json!({"skipped": "already-checked", "checked": want, "target": seen.at}), held));
    }
    // On iOS only the switch itself flips; Android's row and switch both do.
    if seen.typed.platform == "ios" {
        let (x, y) = lookup::press_point(&seen.typed, found.window, &knob.key)
            .map_err(|e| format!("selector {}: its switch can't be pressed: {e}; nothing was sent", target.name))?;
        seen.point = (x, y);
        let knob = knob.key.clone();
        seen.key = knob;
        seen.at["x"] = json!(x);
        seen.at["y"] = json!(y);
        call.entry("hold_ms").or_insert(json!(SWITCH_HOLD_MS));
    }
    let answer = tap(io, call, &seen)?;
    let mut now = None;
    for pause in CHECKED_POLLS_MS {
        io.sleep_ms(pause);
        // A read that failed says nothing of the toggle: the next one may.
        now = io.observe().ok().and_then(|f| parsed(&f).ok()).and_then(|f| checked_in(&f, target)).or(now);
        if now == Some(want) {
            let mut answer = with_target(answer, seen.at);
            answer["checked"] = json!(want);
            return Ok(with_held(answer, held));
        }
    }
    let state = now.map_or_else(|| "not on screen".to_owned(), |c| format!("checked: {c}"));
    Err(format!(
        "selector {}: the toggle was tapped, but it is {state} (wanted checked: {want}); observe before tapping again",
        target.name
    ))
}

/// Whether the field `key` names has the input focus, or one now where it was tapped (a search bar
/// that opens as another field).
pub(crate) fn has_focus(frame: &ObserveFrame, key: &str, (x, y): (i64, i64)) -> bool {
    let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) else { return false };
    let focused = |n: &&Node| n.focused == Some(true);
    frame.windows.iter().filter_map(|w| w.root.as_ref()).flat_map(Node::walk).any(|n| {
        n.key == key && n.walk().iter().any(focused)
            || focused(&n) && n.role == Role::TextField && n.bounds.is_some_and(|b| b.contains(x, y))
    })
}

/// What a lookup is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Goal {
    Tap,
    /// To type into: the first text field among the matches, since a row or a caption can have the
    /// field's name too; else the best match. An `index` or `unique` picks among all that match.
    Field,
    Inspect,
}

pub(crate) fn pick<'a>(frame: &'a ObserveFrame, q: &Query, goal: Goal) -> Result<Resolved<'a>, lookup::Error> {
    if goal == Goal::Field
        && let Some(field) = lookup::resolve_field(frame, q)
    {
        return Ok(field);
    }
    lookup::resolve(frame, q, if goal == Goal::Inspect { Intent::Inspect } else { Intent::Tap })
}

fn type_into(io: &mut dyn Io, platform: Platform, call: Map<String, Value>, target: &Target, search_ms: u64) -> Result<Value, String> {
    let (mut alerts, mut held) = (None, None);
    let mut seen = match look(io, target, search_ms, Goal::Field) {
        Ok(seen) => seen,
        covered => {
            let seen;
            (seen, held) = hold(io, target, Goal::Field, covered)?;
            seen
        }
    };
    let mut key = seen.at["key"].as_str().unwrap_or_default().to_owned();
    if !has_focus(&seen.typed, &key, seen.point) {
        if held.is_none() {
            (seen, held) = hold(io, target, Goal::Field, Ok(seen))?;
        }
        seen.at["key"].as_str().unwrap_or_default().clone_into(&mut key);
        let keys: &[&str] = if platform == Platform::Android {
            &["device", "platform", "system_alerts"]
        } else {
            &["device", "platform", "system_alerts", "set", "repair"]
        };
        let press: Map<String, Value> = keys.iter().filter_map(|k| call.get(*k).map(|v| ((*k).to_owned(), v.clone()))).collect();
        // What the tap did about system alerts (#4785) is said beside what the typing did.
        alerts = tap(io, press, &seen)?.get("system_alerts").cloned();
        let start = io.now_ms();
        // The field can move as the keyboard comes up, so it is found again in each read.
        while !io.observe().ok().and_then(|f| parsed(&f).ok()).is_some_and(|f| {
            has_focus(&f, &key, seen.point) || pick(&f, &target.query, Goal::Field).is_ok_and(|r| has_focus(&f, &r.node.key, seen.point))
        }) {
            if io.canceled() || io.now_ms().saturating_sub(start) >= FOCUS_MS {
                return Err(format!(
                    "selector {}: it was tapped but didn't take the input focus within {FOCUS_MS} ms; nothing was typed",
                    target.name
                ));
            }
            io.sleep_ms(POLL_MS);
        }
    }
    let answer = io.send("type", Value::Object(call))?;
    let mut answer = with_target(answer, seen.at);
    if let Some(alerts) = alerts {
        answer["focus_system_alerts"] = alerts;
    }
    Ok(with_held(answer, held))
}

fn drag(io: &mut dyn Io, mut call: Map<String, Value>, from: End, to: End, search_ms: u64) -> Result<Value, String> {
    let ends = [("from", from), ("to", to)];
    // Each is waited for in turn; the points come from one last read that holds them both.
    let mut last = None;
    for (_, end) in &ends {
        if let End::Element(t) = end {
            last = Some(look(io, t, search_ms, Goal::Inspect)?);
        }
    }
    let frame = last.ok_or("a drag by selector names an element")?.typed;
    let mut at = Map::new();
    for (key, end) in ends {
        if let End::Element(t) = end {
            let found = lookup::resolve(&frame, &t.query, Intent::Inspect)
                .map_err(|e| format!("{}; nothing was sent", lookup_error(&t.name, &e)))?;
            let point = found.tap_point(&frame).map_err(|e| format!("selector {}: {e}; nothing was sent", t.name))?;
            call.insert(key.into(), json!({"x": point.0, "y": point.1}));
            at.insert(key.into(), describe(&found, point));
        }
    }
    let answer = io.send("drag_and_drop", Value::Object(call))?;
    Ok(with_target(answer, Value::Object(at)))
}

/// The scroll search's device.
struct Probe<'a> {
    io: &'a mut dyn Io,
    method: &'a str,
    call: Map<String, Value>,
}

impl Surface for Probe<'_> {
    fn observe(&mut self) -> Result<ObserveFrame, String> {
        parsed(&self.io.observe()?)
    }

    fn swipe(&mut self, mv: &Move) -> Result<(), String> {
        let mut call = self.call.clone();
        put_stroke(self.method, &mut call, mv);
        if self.method == "swipe" {
            call.insert("duration_ms".into(), json!(SEARCH_SWIPE_MS));
        }
        self.io.send(self.method, Value::Object(call)).map(drop)
    }

    fn now_ms(&mut self) -> u64 {
        self.io.now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.io.sleep_ms(ms);
    }

    fn canceled(&mut self) -> bool {
        self.io.canceled()
    }
}

fn search(
    io: &mut dyn Io,
    method: &str,
    call: Map<String, Value>,
    direction: Direction,
    container: Option<Target>,
    target: Target,
    limits: Limits,
) -> Result<Value, String> {
    let req = scroll_search::Request { target: target.query, direction, container: container.map(|c| c.query), limits };
    let what = format!("element {}", target.name);
    let moved = |n: u32| if n > 0 { format!(" ({n} swipes were sent: the screen has scrolled)") } else { String::new() };
    let report = scroll_search::search(&mut Probe { io, method, call }, &req)
        .map_err(|f| format!("look_for {}: {}{}", target.name, f.message, moved(f.swipes)))?;
    match &report.ended {
        Ended::Found(_) => Ok(report.to_json()),
        Ended::Canceled => Err(format!("canceled while looking for {what}{}", moved(report.swipes))),
        Ended::Missed(_) => Err(report.miss_message(&req, &what).unwrap_or_else(|| format!("no {what}"))),
    }
}

/// Scrolls until `target` shows (`set_ui_state`). iOS's `scroll` keeps its finger off a shown
/// keyboard, which its `swipe` doesn't.
pub(crate) fn scroll_to(
    io: &mut dyn Io,
    platform: Platform,
    call: Map<String, Value>,
    direction: Direction,
    target: Target,
    limits: Limits,
) -> Result<(), String> {
    let method = if platform == Platform::Ios { "scroll" } else { "swipe" };
    search(io, method, call, direction, None, target, limits).map(drop)
}

#[cfg(test)]
#[path = "by_selector_tests.rs"]
pub(crate) mod tests;
