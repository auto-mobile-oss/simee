//! Plan steps mapped to simee method calls (#2467).
//!
//! A [`Call`] names a method of `sim-api`'s table and its arguments, minus the `device` the runner
//! adds. AutoMobile steps address the screen by selector or by direction where simee's input
//! methods take pixels, so a call may carry a [`Resolve`]: what the runner reads off the device
//! (the `a11y_tree`, the `screen` size) to fill in the coordinates before it sends the call. Keys
//! of a step the mapping does not use are listed in [`MappedStep::ignored`], never dropped quietly.

use serde_json::{Map, Value, json};

use super::{MAX_RETRIES, Plan, PlanError, PlanPlatform, Pos, Step, invalid, unsupported};

/// What the runner works out before it can send a call.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolve {
    /// Tap (or hold) the center of the element a selector (`text`, `textAny`, `id`, ...) finds in
    /// the `a11y_tree`: fills `x` and `y`. With `stable` (AutoMobile's `preTapStability`, Android
    /// only; elsewhere the runner taps as without it), the element is read again until two reads in a row agree on its bounds.
    /// With `retry` (AutoMobile's `retryIfNoChange`, alone or turned on by `ensureTap` with `stable`),
    /// the runner asks the tap to tap once more when it changed nothing (`retry_if_no_change`); a
    /// `doubleTap`'s first call carries it and the runner retries the pair. Where the device isn't
    /// Android the key is left off the call.
    /// With `checked` (AutoMobile's `ensureChecked`, #5109) the element is a toggle and the call is
    /// `tap`'s own lookup with `ensure_checked`: no coordinates are filled in.
    /// With `field` (`sendKeys`) it is the field that text is to be typed in, looked up as `type` does (#5113).
    /// An element that isn't there is looked for again for `search_ms` (AutoMobile's `searchUntil`, #5122).
    Element { selector: Map<String, Value>, stable: bool, retry: bool, checked: Option<bool>, field: bool, search_ms: u64 },
    /// Poll `observe` until the selector matches (with `gone`, until nothing on screen does), at most
    /// `timeout_ms`; the call is the poll. With `shown` (`textEquals`, `textContains`) one of the
    /// matches, or with an empty selector anything on screen, has to show that text (#5120).
    Wait { selector: Map<String, Value>, timeout_ms: u64, gone: bool, shown: Option<Shown> },
    /// A swipe or scroll in `direction` across the screen, or across the element `container`
    /// finds, or across the scrollable a swipe that way moves unless `screen` (AutoMobile's
    /// `autoTarget: false`) says the whole screen (#5123); with `look_for`, repeated until that selector shows (#4461). Fills the method's
    /// coordinates. For `swipe`, `direction` is the way the finger moves; for `scroll`, the way the
    /// content scrolls (AutoMobile's `scrollTowardsDirection`). The limits of a search are
    /// AutoMobile's `lookFor.maxSwipes`, `maxTime` and `maxUnchangedSwipes` (`None`: its
    /// defaults: no cap on swipes, 15 s, 2 swipes with no change at an end); a step's own
    /// `maxSwipes` is the swipe cap when `lookFor` has none.
    Gesture {
        direction: String,
        container: Option<Map<String, Value>>,
        screen: bool,
        look_for: Option<Map<String, Value>>,
        max_swipes: Option<u32>,
        max_time_ms: Option<u64>,
        max_unchanged: Option<u32>,
    },
    /// Fill `shapes[0].bounds` (`x`, `y`, `width`, `height`) with the bounds of the element the
    /// selector finds in the `a11y_tree`: `highlight` circles an element, not a point.
    ShapeBounds { selector: Map<String, Value> },
    /// The call's points (`x`, `y`, or a swipe's `x1`, `y1`, `x2`, `y2`) are in `space`: turn them into
    /// pixels of the screen the step runs on (`tapAt`, `swipeAt`, #4783).
    Points { space: Space },
}

/// The text an element has to show: what a person reads in it, not its description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub text: String,
    /// The whole text in its own case; else a part of it, in any case.
    pub exact: bool,
}

/// What a `tapAt` or `swipeAt` step's coordinates count: AutoMobile's `coordinateSpace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    /// `absolute`, the default: Android's pixels, iOS's points.
    Native,
    /// 0 to 1 across the screen.
    Normalized,
    /// 0 to 100 across the screen.
    Percent,
}

impl Space {
    /// `v` along a side of `side` pixels, `scale` pixels to a point on iOS (1 on Android), as the
    /// pixel it names; the far edge is the last pixel.
    pub fn pixel(self, v: f64, side: i64, scale: f64) -> i64 {
        let px = match self {
            Space::Native => return (v * scale).round() as i64,
            Space::Normalized => v * side as f64,
            Space::Percent => v / 100.0 * side as f64,
        };
        (px.round() as i64).clamp(0, (side - 1).max(0))
    }
}

/// One call of a `sim-api` method.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub method: &'static str,
    pub args: Map<String, Value>,
    pub resolve: Option<Resolve>,
}

/// The device a plan runs on, as the runner knows it: what a plan can't say itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Target {
    /// Used when the step, its device and the plan name no platform.
    pub platform: Option<PlanPlatform>,
    /// The device's display is landscape in its natural orientation (a tablet, Automotive): on
    /// Android `user_rotation` 0 is then landscape, so `rotate` maps the plan's orientation name
    /// to the rotation that gives it.
    pub landscape_natural: bool,
}

/// A step and the calls that run it, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct MappedStep {
    /// The step's index in the plan.
    pub index: usize,
    pub at: Pos,
    pub tool: String,
    pub label: Option<String>,
    pub optional: bool,
    /// Extra attempts after a failure.
    pub retries: u32,
    /// Literal checks on the step's output, as the plan wrote them.
    pub expect: Option<super::Expect>,
    /// `expectations`: checks on the screen after the calls, as the plan wrote them.
    pub expectations: Vec<Value>,
    /// `expectation: fail`: the step's outcome is inverted.
    pub expect_fail: bool,
    pub device: Option<String>,
    /// What must hold for the step to run (`when:`, an included plan's `requires:`); a false guard
    /// skips it.
    pub guards: Vec<super::Guard>,
    /// The included plan file the step came from; `None` for the plan itself.
    pub source: Option<String>,
    pub calls: Vec<Call>,
    /// A `criticalSection`: what it waits for and the steps it runs under the lock (no `calls`).
    pub section: Option<Section>,
    /// Parameters of the step no call uses.
    pub ignored: Vec<String>,
}

/// AutoMobile's `criticalSection`, mapped: the devices that reach a section with the same `lock`
/// meet at a barrier of `device_count`, then each device runs its `steps` holding the lock, one
/// device at a time.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub lock: String,
    pub device_count: u32,
    /// How long a device waits at the barrier before it fails.
    pub timeout_ms: u64,
    /// The nested steps, mapped like the top level; their `index` is the position in the section.
    pub steps: Vec<MappedStep>,
}

/// The longest `lookFor.maxTime` a plan may ask for: an hour.
const MAX_SEARCH_TIME_MS: u64 = 3_600_000;

/// How long a device waits at a barrier without a `timeout`: AutoMobile's `BARRIER_TIMEOUT_MS`.
pub const DEFAULT_BARRIER_TIMEOUT_MS: u64 = 30_000;

/// The longest `timeout` AutoMobile accepts: the largest delay `setTimeout` honors.
const MAX_BARRIER_TIMEOUT_MS: u64 = 2_147_483_647;

fn call(method: &'static str, args: Map<String, Value>) -> Call {
    Call { method, args, resolve: None }
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// The platform a step runs on: its own `platform`, else its device's, else the plan's, else the
/// target's (the platform of the device the runner drives).
fn platform(plan: &Plan, step: &Step, target: Target) -> Option<PlanPlatform> {
    step.params
        .get("platform")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .or_else(|| step.device.as_ref().and_then(|d| plan.devices.iter().find(|x| &x.label == d)).and_then(|d| d.platform))
        .or(plan.platform)
        .or(target.platform)
}

/// A step's parameters, consumed as the mapping reads them.
struct Params<'a> {
    step: &'a Step,
    left: Map<String, Value>,
    /// Fields inside a parameter that the mapping does not use, as `commands[1].key`.
    extra: Vec<String>,
}

impl<'a> Params<'a> {
    fn new(step: &'a Step) -> Self {
        let mut left = step.params.clone();
        left.remove("device");
        // A step's `platform` picks the call shape ([`platform`]); it is no tool parameter.
        left.remove("platform");
        Params { step, left, extra: Vec::new() }
    }

    fn bad(&self, message: impl std::fmt::Display) -> PlanError {
        invalid(self.step.at, format!("step `{}`: {message}", self.step.tool))
    }

    fn take(&mut self, keys: &[&str]) -> Option<Value> {
        let mut found = None;
        for k in keys {
            let v = self.left.remove(*k);
            if found.is_none() && v.as_ref().is_some_and(|v| !v.is_null()) {
                found = v;
            }
        }
        found
    }

    fn text(&mut self, keys: &[&str]) -> Result<Option<String>, PlanError> {
        match self.take(keys) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(Value::Number(n)) => Ok(Some(n.to_string())),
            Some(_) => Err(self.bad(format!("`{}` is text", keys[0]))),
        }
    }

    fn need_text(&mut self, keys: &[&str]) -> Result<String, PlanError> {
        self.text(keys)?.filter(|s| !s.is_empty()).ok_or_else(|| self.bad(format!("needs `{}`", keys[0])))
    }

    fn flag(&mut self, keys: &[&str]) -> Result<Option<bool>, PlanError> {
        match self.take(keys) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(b)),
            Some(_) => Err(self.bad(format!("`{}` is true or false", keys[0]))),
        }
    }

    /// A number, or a `${placeholder}` the runner fills in (kept as written).
    fn number(&mut self, keys: &[&str]) -> Result<Option<Value>, PlanError> {
        match self.take(keys) {
            None => Ok(None),
            Some(v @ Value::Number(_)) => Ok(Some(v)),
            Some(Value::String(s)) if s.starts_with("${") && s.ends_with('}') => Ok(Some(Value::String(s))),
            Some(_) => Err(self.bad(format!("`{}` is a number", keys[0]))),
        }
    }

    /// A selector: the `selector` mapping, else the selector keys written beside the tool. The
    /// keys that say how it compares (`exactText`, `caseSensitive`, `match`, `index`,
    /// `selectionStrategy`, `container`, `sibling`) go with it wherever they are written, as AutoMobile's `tapOn` takes them.
    fn selector(&mut self) -> Result<Map<String, Value>, PlanError> {
        let mut out = match self.take(&["selector"]) {
            Some(Value::Object(m)) => m,
            Some(_) => return Err(self.bad("`selector` is a mapping")),
            None => {
                let mut m = Map::new();
                for k in SELECTOR_KEYS {
                    if let Some(v) = self.take(&[k]) {
                        m.insert((*k).to_string(), v);
                    }
                }
                m
            }
        };
        // `sibling: {<selector>}` names an element by itself: the clickable one beside its anchor.
        if !out.is_empty() || self.left.get("sibling").is_some_and(Value::is_object) {
            for k in SELECTOR_MODIFIERS {
                if let Some(v) = self.take(&[k]) {
                    out.entry((*k).to_string()).or_insert(v);
                }
            }
        }
        Ok(out)
    }

    fn selector_field(&mut self, key: &str) -> Result<Option<Map<String, Value>>, PlanError> {
        match self.take(&[key]) {
            None => Ok(None),
            Some(Value::Object(m)) => Ok(Some(m)),
            Some(_) => Err(self.bad(format!("`{key}` is a mapping"))),
        }
    }

    fn finish(self, calls: Vec<Call>, index: usize) -> MappedStep {
        let s = self.step;
        MappedStep {
            index,
            at: s.at,
            tool: s.tool.clone(),
            label: s.label.clone(),
            optional: s.optional,
            retries: s.retries,
            expect: s.expect.clone(),
            expectations: s.expectations.clone(),
            expect_fail: s.expect_fail,
            device: s.device.clone(),
            guards: s.guards.clone(),
            source: s.source.clone(),
            calls,
            section: None,
            ignored: self.left.keys().cloned().chain(self.extra).collect(),
        }
    }
}

/// The keys a tool may carry beside the tool name to say which element it means.
const SELECTOR_KEYS: &[&str] = &["text", "textAny", "id", "elementId", "resourceId", "contentDescription", "testTag", "className"];

/// The other keys AutoMobile's `tapOn` takes (`tapSchemas.ts`) and those its runners add. One the
/// mapping doesn't use is reported in [`MappedStep::ignored`]; any other key is a mistake, which
/// AutoMobile's strict schema refuses too (#4855).
const TAP_KEYS: &[&str] = &[
    "x",
    "y",
    "action",
    "duration",
    "durationMs",
    "display",
    "layer",
    "subtext",
    "searchUntil",
    "preTapStability",
    "retryIfNoChange",
    "ensureTap",
    "settleTimeoutMs",
    "ensureChecked",
    "scrollableContainer",
    "pointer",
    "image",
    "accessibilityLink",
    "includeExtras",
    "deviceId",
    "session",
    "sessionUuid",
    "keepScreenAwake",
];

/// The keys beside a selector that say how it compares and which of its matches it means.
const SELECTOR_MODIFIERS: &[&str] = &["exactText", "caseSensitive", "match", "index", "selectionStrategy", "container", "sibling"];

/// How long a step looks for its element, and the least and most a plan may ask for: AutoMobile's
/// `SEARCH_UNTIL_DEFAULT_MS`, `_MIN_MS` and `_MAX_MS`.
const SEARCH_MS: u64 = 1500;
const SEARCH_RANGE_MS: (f64, f64) = (100.0, 12_000.0);

const DIRECTIONS: &[&str] = &["up", "down", "left", "right"];

/// Tools with no simee method, and why.
const UNSUPPORTED: &[(&str, &str)] = &[
    ("barrier", "simee has no cross-device barrier: a plan synchronizes devices in the runner"),
    ("getDeviceState", "no single method reads AutoMobile's device state bundle"),
    ("setNotificationPolicy", "simee has no notification policy method"),
    ("getNotificationPolicy", "simee has no notification policy method"),
    ("setAppPermissions", "map it to `privacy` per permission: not done yet"),
    ("getAppPermissions", "simee has no permission listing method"),
    ("dragAndDrop", "dragAndDrop addresses elements by selector: not mapped yet"),
];

/// Map one step.
pub(super) fn map_step(plan: &Plan, target: Target, index: usize, step: &Step) -> Result<MappedStep, PlanError> {
    let mut p = Params::new(step);
    if let Some((key, written)) = step.late.first_key_value() {
        let wants = if *key == "optional" { "true or false".to_owned() } else { format!("a whole number from 0 to {MAX_RETRIES}") };
        return Err(p.bad(format!("`{key}` is {wants}, and `{written}` has no such value")));
    }
    if step.tool == "criticalSection" {
        let section = critical_section(plan, target, &mut p)?;
        let mut mapped = p.finish(Vec::new(), index);
        mapped.section = Some(section);
        return Ok(mapped);
    }
    let calls = match step.tool.as_str() {
        "launchApp" => launch(plan, target, &mut p)?,
        "terminateApp" => {
            let id = p.need_text(&["appId", "bundleId", "packageName"])?;
            vec![call("terminate", object(json!({"bundle_id": id})))]
        }
        "tapOn" | "tapOnText" => tap(plan, target, &mut p)?,
        "tapAt" => tap_at(&mut p)?,
        "swipeAt" => swipe_at(&mut p)?,
        "observe" => observe(&mut p)?,
        "inputText" => input_text(plan, target, &mut p)?,
        "sendKeys" => send_keys(&mut p)?,
        "pressButton" => press_button(&mut p)?,
        "imeAction" => {
            let action = p.need_text(&["action", "imeAction"])?;
            ime_key(&p, &action)?.into_iter().collect()
        }
        "homeScreen" => vec![call("button", object(json!({"button": "home"})))],
        "openLink" => {
            let url = p.need_text(&["url", "link"])?;
            vec![call("open_url", object(json!({"url": url})))]
        }
        "rotate" => rotate(plan, target, &mut p)?,
        "scroll" => gesture("scroll", &mut p)?,
        "swipeOn" | "swipeOnScreen" => {
            // AutoMobile's swipeOn moves the finger toward `direction`, unless the plan asks for
            // the content to scroll that way.
            let method = match p.text(&["gestureType"])?.as_deref() {
                None | Some("swipeFingerTowardsDirection") => "swipe",
                Some("scrollTowardsDirection") => "scroll",
                Some(other) => {
                    return Err(p.bad(format!("`gestureType` is swipeFingerTowardsDirection or scrollTowardsDirection, not `{other}`")));
                }
            };
            // AutoMobile renames the old `swipeOnScreen` to a `swipeOn` with `autoTarget: false`.
            if step.tool == "swipeOnScreen" {
                p.left.entry("autoTarget").or_insert(false.into());
            }
            gesture(method, &mut p)?
        }
        "pinchOn" => pinch(&mut p)?,
        "auditAccessibility" => audit(&mut p)?,
        "setDeviceState" => set_device_state(&mut p)?,
        "highlight" => highlight(&mut p)?,
        "include" => {
            let path = step.include.as_deref().unwrap_or_default();
            return Err(unsupported(
                step.at,
                "include",
                format!("`include: {path}` is not expanded: read the plan with `Plan::load`, or call `expand_includes` first"),
            ));
        }
        tool => {
            let why = UNSUPPORTED.iter().find(|(t, _)| *t == tool).map_or("simee has no method for it", |(_, w)| w);
            return Err(unsupported(step.at, tool, format!("tool `{tool}` is not supported: {why}")));
        }
    };
    Ok(p.finish(calls, index))
}

/// AutoMobile's `criticalSection` (`criticalSectionTools.ts`, commit `c3d9a7e29f`): `lock`, a
/// `deviceCount` of at least 1, an optional `timeout` and the nested `steps` (parsed with the plan).
fn critical_section(plan: &Plan, target: Target, p: &mut Params) -> Result<Section, PlanError> {
    let whole = |p: &Params, key: &str, v: &Value, min: u64, max: u64| -> Result<u64, PlanError> {
        v.as_u64().filter(|n| (min..=max).contains(n)).ok_or_else(|| p.bad(format!("`{key}` is a whole number from {min} to {max}")))
    };
    let lock = p.need_text(&["lock"])?;
    let count = p.take(&["deviceCount"]).ok_or_else(|| p.bad("needs `deviceCount`"))?;
    let device_count = whole(p, "deviceCount", &count, 1, u64::from(u32::MAX))? as u32;
    let timeout_ms = match p.take(&["timeout"]) {
        None => DEFAULT_BARRIER_TIMEOUT_MS,
        Some(t) => whole(p, "timeout", &t, 1, MAX_BARRIER_TIMEOUT_MS)?,
    };
    if p.step.retries > 0 {
        return Err(p.bad("is not retried: a second arrival at the lock would never meet the other devices"));
    }
    p.take(&["steps"]);
    if let Some(e) = &p.step.nested_error {
        return Err(e.clone());
    }
    let steps = p.step.nested.iter().enumerate().map(|(i, s)| map_step(plan, target, i, s)).collect::<Result<_, _>>()?;
    Ok(Section { lock, device_count, timeout_ms, steps })
}

/// AutoMobile's `setDeviceState` with `deviceCondition.vehicle.motion`: the properties it sets, in
/// its order (`MOTION_TARGETS` in `src/features/deviceCondition/vehicleStateInjectors.ts`):
/// gear, speed (m/s), parking brake. AutoMobile also renews a speed stream every 4 s while
/// driving, because its injection through adb decays; simee's `vehicle` sets the property in the
/// HAL, which holds the value until changed, so one set each is enough. Every other
/// `deviceCondition` kind (the status bar, the clock, the network, `vehicle.nightMode`, ...) has
/// no single method and stays unsupported, naming the kind.
fn set_device_state(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let at = p.step.at;
    let no = |what: String| {
        unsupported(
            at,
            "setDeviceState",
            format!("setDeviceState with {what} is not supported: only `deviceCondition.vehicle.motion` (driving or parked) is mapped"),
        )
    };
    let Some(Value::Object(mut cond)) = p.take(&["deviceCondition"]) else {
        return Err(p.bad("needs a `deviceCondition` mapping"));
    };
    let Some(Value::Object(mut vehicle)) = cond.remove("vehicle") else {
        let kinds: Vec<&str> = cond.keys().map(String::as_str).collect();
        return Err(no(format!("`deviceCondition.{}`", kinds.join("`, `"))));
    };
    if let Some(kind) = cond.keys().next() {
        return Err(no(format!("`deviceCondition.{kind}` beside `vehicle`")));
    }
    let motion = vehicle.remove("motion");
    if let Some(kind) = vehicle.keys().next() {
        return Err(no(format!("`deviceCondition.vehicle.{kind}`")));
    }
    let values: [(&str, &str); 3] = match motion.as_ref().and_then(Value::as_str) {
        Some("parked") => [("GEAR_SELECTION", "4"), ("PERF_VEHICLE_SPEED", "0.0"), ("PARKING_BRAKE_ON", "1")],
        Some("driving") => [("GEAR_SELECTION", "8"), ("PERF_VEHICLE_SPEED", "10.0"), ("PARKING_BRAKE_ON", "0")],
        Some("unset") => {
            return Err(no(
                "`deviceCondition.vehicle.motion: unset` (simee does not remember the values read before the first change)".into()
            ));
        }
        _ => return Err(p.bad("`deviceCondition.vehicle.motion` is driving or parked")),
    };
    Ok(values.iter().map(|(property, value)| call("vehicle", object(json!({"property": property, "value": value})))).collect())
}

/// AutoMobile's `highlight`: a red hand-drawn circle around the element its selector finds
/// (`text`, `elementId`, or `selector`), or around an explicit `shape` bounds. The other keys
/// (`timeoutMs`, `description`, ...) stay in `ignored`: simee's
/// `highlight` has no equivalent.
fn highlight(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let selector = p.selector()?;
    let shape = p.take(&["shape"]);
    let mut shape = match shape {
        None => Map::new(),
        Some(Value::Object(m)) => m,
        Some(_) => return Err(p.bad("`shape` is a mapping")),
    };
    if selector.is_empty() == shape.is_empty() {
        return Err(p.bad("needs a selector or a `shape`, not both"));
    }
    shape.entry("type").or_insert_with(|| json!("hand_drawn_circle"));
    let resolve = (!selector.is_empty()).then_some(Resolve::ShapeBounds { selector });
    Ok(vec![Call { method: "highlight", args: object(json!({"shapes": [shape]})), resolve }])
}

fn launch(plan: &Plan, target: Target, p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let id = p.need_text(&["appId", "bundleId", "packageName"])?;
    let cold = p.flag(&["coldBoot"])?.unwrap_or(false);
    let clear = p.flag(&["clearAppData"])?.unwrap_or(false);
    let mut calls = Vec::new();
    if clear {
        // Both stop the app first. `pm clear` wipes its data dir; an iOS simulator's app keeps its grants (#4890).
        let args = match platform(plan, p.step, target) {
            Some(x) if x != PlanPlatform::Android => json!({"bundle_id": id}),
            _ => json!({"path": format!("data/data/{id}"), "pm_clear": true}),
        };
        calls.push(call("clear_container", object(args)));
    }
    // `launch` restarts by default; a plan's plain launch keeps a running app, so say so.
    calls.push(call("launch", object(json!({"bundle_id": id, "restart": cold}))));
    Ok(calls)
}

fn rotate(plan: &Plan, target: Target, p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let mut args = Map::new();
    let Some(o) = p.text(&["orientation"])? else {
        // A plain turn: Android turns 90° clockwise, iOS to its next orientation.
        return Ok(vec![call("rotate", args)]);
    };
    let known = ["portrait", "landscape", "portrait-upside-down", "landscape-left", "landscape-right"];
    if !known.contains(&o.as_str()) && !o.starts_with("${") {
        return Err(p.bad(format!("`orientation` is portrait or landscape, not `{o}`")));
    }
    match platform(plan, p.step, target) {
        // Android's rotate takes no `orientation`: it sets the user rotation and, as AutoMobile
        // does unless `lockOrientation: false`, turns auto-rotate off so the sensor keeps it.
        Some(PlanPlatform::Android) => {
            // `user_rotation` counts quarter turns from the natural orientation, so on a
            // landscape-natural device (a tablet, Automotive) the portrait names move to 1 and 3
            // (the windowing service's own table).
            let side = match (o.as_str(), target.landscape_natural) {
                ("portrait", false) | ("landscape" | "landscape-left", true) => 0,
                ("landscape" | "landscape-left", false) | ("portrait", true) => 1,
                ("portrait-upside-down", false) | ("landscape-right", true) => 2,
                ("landscape-right", false) | ("portrait-upside-down", true) => 3,
                _ => return Err(p.bad("on Android `orientation` is written out, not a placeholder")),
            };
            let lock = p.flag(&["lockOrientation"])?.unwrap_or(true);
            args.insert("user_rotation".into(), side.into());
            args.insert("lock".into(), lock.into());
        }
        Some(_) => {
            args.insert("orientation".into(), o.into());
        }
        None => {
            return Err(unsupported(
                p.step.at,
                "rotate",
                "rotate with `orientation` needs a `platform` (the step's, its device's, the plan's or the target device's): Android sets `user_rotation`, iOS `orientation`",
            ));
        }
    }
    Ok(vec![call("rotate", args)])
}

fn tap(plan: &Plan, target: Target, p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let x = p.number(&["x"])?;
    let y = p.number(&["y"])?;
    let duration = p.number(&["duration"])?;
    if matches!(duration, Some(Value::String(_))) {
        return Err(p.bad("`duration` is a number of milliseconds written out, not a placeholder"));
    }
    let held = duration.as_ref().and_then(Value::as_f64).is_some_and(|d| d > 0.0);
    // AutoMobile: a positive duration without an action is a long press; with `tap`, an error.
    let action = match p.text(&["action"])? {
        None if held => "longPress".to_string(),
        None => "tap".to_string(),
        Some(a) if a == "tap" && held => return Err(p.bad("a positive `duration` needs `action: longPress`, not `tap`")),
        Some(a) => a,
    };
    let selector = p.selector()?;
    // AutoMobile reads `preTapStability` of a `tapOn` on Android only: its iOS strategy never runs it, and
    // a tap at `x` and `y` is another tool that doesn't take the key. Elsewhere the key stays unread, in
    // the step's `ignored`, and the tap goes as it would without it.
    //
    // `ensureChecked` (#5109): `tap` finds the toggle, taps it once at most and checks it, so the keys
    // about a second tap or a wait before the first are left unread beside it.
    let checked = if selector.is_empty() || action != "tap" { None } else { p.flag(&["ensureChecked"])? };
    let reads_stable =
        checked.is_none() && !selector.is_empty() && platform(plan, p.step, target).is_none_or(|x| x == PlanPlatform::Android);
    let stable = if reads_stable { p.flag(&["preTapStability"])?.unwrap_or(false) } else { false };
    // AutoMobile's `ensureTap: true` replaces both keys, whatever the step set them to
    // (`TapExecution.ts:223-225`); `false` is as absent. It reads the key where it reads
    // `preTapStability`. `retryIfNoChange` stands on its own as written where `ensureTap` doesn't
    // turn it on (`TapExecution.ts:788-789` reads `options.retryIfNoChange`). A double tap takes the
    // wait before its first tap and the retry of the pair after its second.
    let ensure = if reads_stable { p.flag(&["ensureTap"])?.unwrap_or(false) } else { false };
    let retry_key = if reads_stable { p.flag(&["retryIfNoChange"])?.unwrap_or(false) } else { false };
    let stable = stable || ensure;
    let retry = ensure || retry_key;
    if let Some(key) = p.left.keys().find(|k| !TAP_KEYS.contains(&k.as_str()) && !SELECTOR_MODIFIERS.contains(&k.as_str())) {
        return Err(p.bad(format!("has no key `{key}` (the selector's keys are {})", SELECTOR_KEYS.join(", "))));
    }
    let mut args = Map::new();
    let mut resolve = None;
    match (x, y) {
        (Some(x), Some(y)) if selector.is_empty() => {
            args.insert("x".into(), x);
            args.insert("y".into(), y);
        }
        (None, None) if !selector.is_empty() => {
            let search_ms = search_until(p)?;
            resolve = Some(Resolve::Element { selector, stable, retry, checked, field: false, search_ms });
        }
        (None, None) => return Err(p.bad("needs a selector (`text`, `id`, ...) or `x` and `y`")),
        _ => return Err(p.bad("takes a selector, or both `x` and `y`")),
    }
    let taps = match action.as_str() {
        "tap" => 1,
        "doubleTap" => 2,
        "longPress" => {
            let ms = duration.unwrap_or_else(|| 1000.into());
            args.insert("hold_ms".into(), ms);
            1
        }
        other => {
            return Err(unsupported(
                p.step.at,
                "tapOn",
                format!("tapOn action `{other}` is not supported: simee taps and holds at a point"),
            ));
        }
    };
    // A double tap's two calls must land inside the platform's double-tap window, with a gap the runner
    // keeps (Android's detector wants 40 ms or more): only the first waits for the element to hold still.
    Ok((0..taps)
        .map(|i| {
            let resolve = match &resolve {
                Some(Resolve::Element { selector, .. }) if i > 0 => Some(Resolve::Element {
                    selector: selector.clone(),
                    stable: false,
                    retry: false,
                    checked: None,
                    field: false,
                    search_ms: 0,
                }),
                other => other.clone(),
            };
            Call { method: "tap", args: args.clone(), resolve }
        })
        .collect())
}

/// `searchUntil: {duration}` of a `tapOn`, in milliseconds.
fn search_until(p: &mut Params) -> Result<u64, PlanError> {
    let Some(until) = p.selector_field("searchUntil")? else { return Ok(SEARCH_MS) };
    match until.get("duration").filter(|d| !d.is_null()) {
        None => Ok(SEARCH_MS),
        Some(d) => d
            .as_f64()
            .map(|ms| ms.clamp(SEARCH_RANGE_MS.0, SEARCH_RANGE_MS.1) as u64)
            .ok_or_else(|| p.bad("`searchUntil.duration` is a number of milliseconds")),
    }
}

/// `coordinateSpace` of a `tapAt` or `swipeAt`; a point on another display than the main one is refused.
fn space(p: &mut Params) -> Result<Space, PlanError> {
    if let Some(d) = p.text(&["display"])?.filter(|d| !matches!(d.as_str(), "active" | "main")) {
        return Err(unsupported(
            p.step.at,
            &p.step.tool,
            format!("{} on `display: {d}` is not supported: a plan runs on the main display", p.step.tool),
        ));
    }
    match p.text(&["coordinateSpace"])?.as_deref() {
        None | Some("absolute") => Ok(Space::Native),
        Some("normalized") => Ok(Space::Normalized),
        Some("percent") => Ok(Space::Percent),
        Some(other) => Err(p.bad(format!("`coordinateSpace` is absolute, normalized or percent, not `{other}`"))),
    }
}

/// A coordinate, checked against its space when it is written out.
fn coordinate(p: &Params, key: &str, v: Option<Value>, space: Space) -> Result<Value, PlanError> {
    let v = v.ok_or_else(|| p.bad(format!("needs `{key}`")))?;
    let most = match space {
        Space::Native => f64::MAX,
        Space::Normalized => 1.0,
        Space::Percent => 100.0,
    };
    match v.as_f64() {
        Some(n) if !(0.0..=most).contains(&n) => Err(p.bad(match space {
            Space::Native => format!("`{key}` is 0 or more"),
            _ => format!("`{key}` is 0 to {most}"),
        })),
        _ => Ok(v),
    }
}

/// AutoMobile's `tapAt`: a tap, double tap or long press (`durationMs`, 1000 by default) at a point.
fn tap_at(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let space = space(p)?;
    let mut args = Map::new();
    for key in ["x", "y"] {
        let v = p.number(&[key])?;
        args.insert(key.into(), coordinate(p, key, v, space)?);
    }
    let held = p.number(&["durationMs"])?;
    let taps = match p.text(&["action"])?.as_deref() {
        None | Some("tap") if held.is_some() => return Err(p.bad("`durationMs` goes with `action: longPress`")),
        None | Some("tap") => 1,
        Some("doubleTap") => 2,
        Some("longPress") => {
            args.insert("hold_ms".into(), held.unwrap_or_else(|| 1000.into()));
            1
        }
        Some(other) => return Err(p.bad(format!("`action` is tap, longPress or doubleTap, not `{other}`"))),
    };
    let tap = Call { method: "tap", args, resolve: Some(Resolve::Points { space }) };
    Ok(vec![tap; taps])
}

/// AutoMobile's `swipeAt`: one stroke `from` a point `to` another.
fn swipe_at(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let space = space(p)?;
    let mut args = Map::new();
    for (end, xk, yk) in [("from", "x1", "y1"), ("to", "x2", "y2")] {
        let point = p.selector_field(end)?.ok_or_else(|| p.bad(format!("needs `{end}`: {{x, y}}")))?;
        for (axis, key) in [("x", xk), ("y", yk)] {
            let v = point.get(axis).filter(|v| v.is_number() || v.as_str().is_some_and(|s| s.starts_with("${"))).cloned();
            args.insert(key.into(), coordinate(p, &format!("{end}.{axis}"), v, space)?);
        }
    }
    if let Some(ms) = p.number(&["durationMs"])? {
        args.insert("duration_ms".into(), ms);
    }
    Ok(vec![Call { method: "swipe", args, resolve: Some(Resolve::Points { space }) }])
}

fn observe(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let wait = match p.take(&["waitFor"]) {
        None => None,
        Some(Value::Object(mut m)) => {
            let timeout_ms = match m.remove("timeout") {
                None => 5000,
                Some(Value::Number(n)) if n.as_u64().is_some() => n.as_u64().unwrap_or(5000),
                Some(_) => return Err(p.bad("`waitFor.timeout` is a number of milliseconds")),
            };
            if m.is_empty() {
                return Err(p.bad("`waitFor` names an element (`text`, `textAny`, `id`, ...)"));
            }
            // AutoMobile's wait for an element to go: `absent` holds its selector.
            let gone = m.remove("absent");
            let mut selector = match gone.clone() {
                None => m,
                Some(Value::Object(s)) if m.is_empty() && !s.is_empty() => s,
                Some(_) => return Err(p.bad("`waitFor.absent` is a selector, with no other key beside it but `timeout`")),
            };
            if let Some(how) = selector.remove("textMatch") {
                selector.insert("match".into(), how);
            }
            Some(Resolve::Wait { selector, timeout_ms, gone: gone.is_some(), shown: None })
        }
        Some(_) => return Err(p.bad("`waitFor` is a mapping")),
    };
    Ok(vec![Call { method: "observe", args: Map::new(), resolve: wait }])
}

/// AutoMobile's import replaces a field's text on every platform but iOS, where it inserts.
fn replaces(plan: &Plan, target: Target, step: &Step) -> bool {
    platform(plan, step, target) != Some(PlanPlatform::Ios)
}

fn input_text(plan: &Plan, target: Target, p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let text = p.need_text(&["text", "value"])?;
    let clear = p.flag(&["clearText", "clear"])?.or_else(|| replaces(plan, target, p.step).then_some(true));
    let ime = p.text(&["imeAction"])?;
    let mut args = object(json!({"text": text}));
    if let Some(c) = clear {
        args.insert("clear".into(), c.into());
    }
    let mut calls = vec![call("type", args)];
    if let Some(action) = ime
        && let Some(k) = ime_key(p, &action)?
    {
        calls.push(k);
    }
    Ok(calls)
}

/// AutoMobile's `sendKeys`: focus the `selector`'s field, then its `commands` in order. A `clear`
/// empties the field before the `type` after it; a `type` inserts, or with `operation: replace`
/// empties the field first.
fn send_keys(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let selector = p.selector()?;
    let Some(Value::Array(commands)) = p.take(&["commands"]) else {
        return Err(p.bad("needs a `commands` list"));
    };
    let mut calls = Vec::new();
    if !selector.is_empty() {
        calls.push(Call {
            method: "tap",
            args: Map::new(),
            resolve: Some(Resolve::Element { selector, stable: false, retry: false, checked: None, field: true, search_ms: SEARCH_MS }),
        });
    }
    let mut clear = false;
    for (i, c) in commands.iter().enumerate() {
        let field = |k: &str| c.get(k).and_then(Value::as_str);
        let action = field("action");
        let used: &[&str] = match action {
            Some("type") => &["action", "text", "operation"],
            Some("key") => &["action", "key"],
            _ => &["action"],
        };
        if let Some(fields) = c.as_object() {
            p.extra.extend(fields.keys().filter(|k| !used.contains(&k.as_str())).map(|k| format!("commands[{i}].{k}")));
        }
        match action {
            Some("clear") => clear = true,
            Some("type") => {
                let text = field("text").filter(|t| !t.is_empty()).ok_or_else(|| p.bad("a `type` command needs `text`"))?;
                let replace = match field("operation") {
                    Some("replace") => true,
                    Some("insert") | None => false,
                    Some(other) => return Err(p.bad(format!("`operation` is insert or replace, not `{other}`"))),
                };
                let mut args = object(json!({"text": text}));
                if clear || replace {
                    args.insert("clear".into(), true.into());
                }
                calls.push(call("type", args));
                clear = false;
            }
            Some("key") => {
                let key = field("key").ok_or_else(|| p.bad("a `key` command needs `key`"))?;
                match sim_core::keys::plan_usage(key) {
                    Some(usage) => calls.push(call("key", object(json!({"usage": usage})))),
                    None => calls.extend(ime_key(p, key)?),
                }
            }
            _ => return Err(p.bad("a command's `action` is type, key or clear")),
        }
    }
    if clear {
        return Err(unsupported(
            p.step.at,
            "sendKeys",
            "sendKeys `clear` with no `type` after it is not supported: simee clears a field as it types",
        ));
    }
    Ok(calls)
}

/// The IME action key is the Return key (HID usage 0x28); `next` moves on with Tab (0x2b).
fn ime_key(p: &Params, action: &str) -> Result<Option<Call>, PlanError> {
    let usage = match action {
        "done" | "go" | "search" | "send" => 0x28,
        "next" => 0x2b,
        "none" => return Ok(None),
        other => {
            return Err(unsupported(
                p.step.at,
                &p.step.tool,
                format!("{} `imeAction: {other}` is not supported (done, go, search, send, next)", p.step.tool),
            ));
        }
    };
    Ok(Some(call("key", object(json!({"usage": usage})))))
}

fn press_button(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let b = p.need_text(&["button"])?;
    let button = match b.as_str() {
        "home" | "back" | "menu" | "recents" => b.as_str(),
        "recent" => "recents",
        "volume_up" | "volume-up" => "volume-up",
        "volume_down" | "volume-down" => "volume-down",
        "power" | "lock" => "lock",
        // The iPhone's Siri and Action buttons, and a TV remote's.
        "siri" | "action" | "up" | "down" | "left" | "right" | "select" => b.as_str(),
        "playPause" => "play-pause",
        other => {
            return Err(unsupported(
                p.step.at,
                "pressButton",
                format!(
                    "pressButton `{other}` is not supported (home, back, menu, recents, volume_up, volume_down, power, siri, action, up, down, left, right, select, playPause)"
                ),
            ));
        }
    };
    let mut args = object(json!({"button": button}));
    if let Some(ms) = p.number(&["durationMs"])? {
        args.insert("hold_ms".into(), ms);
    }
    Ok(vec![call("button", args)])
}

fn gesture(method: &'static str, p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let direction = p.need_text(&["direction"])?;
    if !DIRECTIONS.contains(&direction.as_str()) && !direction.starts_with("${") {
        return Err(p.bad(format!("`direction` is up, down, left or right, not `{direction}`")));
    }
    let mut container = p.selector_field("container")?;
    // AutoMobile's older flat container keys.
    for (key, field) in [("containerElementId", "elementId"), ("containerText", "text")] {
        if let Some(v) = p.text(&[key])? {
            container.get_or_insert_with(Map::new).entry(field).or_insert(v.into());
        }
    }
    let screen = p.flag(&["autoTarget"])? == Some(false);
    let mut look_for = p.selector_field("lookFor")?;
    // The limits of the search are written inside `lookFor` and are not part of the selector.
    let mut limit = |p: &Params, key: &str, max: u64| -> Result<Option<u64>, PlanError> {
        let Some(v) = look_for.as_mut().and_then(|m| m.remove(key)).filter(|v| !v.is_null()) else { return Ok(None) };
        v.as_u64()
            .filter(|n| (1..=max).contains(n))
            .map(Some)
            .ok_or_else(|| p.bad(format!("`lookFor.{key}` is a whole number from 1 to {max}")))
    };
    let look_swipes = limit(p, "maxSwipes", u64::from(u32::MAX))?;
    let max_time_ms = limit(p, "maxTime", MAX_SEARCH_TIME_MS)?;
    let max_unchanged = limit(p, "maxUnchangedSwipes", u64::from(u32::MAX))?.map(|n| n as u32);
    let max_swipes = match p.number(&["maxSwipes", "maxScrolls"])? {
        Some(Value::Number(n)) => Some(n.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| p.bad("`maxSwipes` is a count"))?),
        Some(_) => return Err(p.bad("`maxSwipes` is a count written out, not a placeholder")),
        None => None,
    };
    let max_swipes = look_swipes.map(|n| n as u32).or(max_swipes);
    Ok(vec![Call {
        method,
        args: Map::new(),
        resolve: Some(Resolve::Gesture { direction, container, screen, look_for, max_swipes, max_time_ms, max_unchanged }),
    }])
}

fn pinch(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    let mut args = Map::new();
    if let Some(d) = p.text(&["direction"])? {
        if !["in", "out"].contains(&d.as_str()) && !d.starts_with("${") {
            return Err(p.bad(format!("`direction` is in or out, not `{d}`")));
        }
        args.insert("direction".into(), d.into());
    }
    if let Some(s) = p.number(&["scale"])? {
        args.insert("scale".into(), s);
    }
    if let Some(ms) = p.number(&["duration"])? {
        args.insert("duration_ms".into(), ms);
    }
    Ok(vec![call("pinch", args)])
}

fn audit(p: &mut Params) -> Result<Vec<Call>, PlanError> {
    match p.need_text(&["auditType"])?.as_str() {
        "contrast" => Ok(vec![call("contrast_check", Map::new())]),
        other => Err(unsupported(
            p.step.at,
            "auditAccessibility",
            format!("auditAccessibility `{other}` is not supported: simee checks contrast only (`contrast_check`)"),
        )),
    }
}
