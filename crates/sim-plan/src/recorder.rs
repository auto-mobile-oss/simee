//! `record_calls` (#4783): the calls made on a device as a plan `plan_run` runs again, AutoMobile's
//! `recordToolCalls` (`ToolCallRecorder.ts`, commit 963ff67910). The pure half: a call that worked goes
//! in with [`Recorder::note`], and [`Recorder::plan`] writes the YAML.
//!
//! - A call aimed at an element keeps its selector, after a step that waits for that element: a replay
//!   has none of the time the caller took between calls.
//! - A point is kept as a fraction of the screen (`coordinateSpace: normalized`), so it lands on the
//!   same part of a screen of another size.
//! - A call a plan has no step for, and an option its step can't hold, is a warning, never dropped in
//!   silence.

use std::fmt::Write as _;

use serde_json::{Map, Value, json};
use sim_core::platform::Platform;

use crate::plan::PlanPlatform;

/// How long a replay waits for an element before the step that acts on it, unless the call waited longer.
const WAIT_MS: u64 = 5000;

/// The largest parameter a plan keeps, as JSON: AutoMobile's `MAX_RECORDED_PARAM_BYTES`.
const MAX_PARAM_BYTES: usize = 64 * 1024;

/// The most steps a recording holds: it lives in memory until it is ended.
const MAX_STEPS: usize = 2000;

/// The most warnings a recording lists.
const MAX_WARNINGS: usize = 100;

/// A press this long (milliseconds) is a long press of `tapAt`, as AutoMobile takes it.
const LONG_PRESS_MS: u64 = 500;

/// Parameters that say how a call finds its device or waits, not what it does there.
const ROUTING: &[&str] = &[
    "device",
    "platform",
    "set",
    "owner",
    "backend",
    "repair",
    "frame",
    "search_ms",
    "wait_settled",
    "system_alerts",
    "mode",
    "restore_clipboard",
    "clipboard_settle_ms",
    "wait_alive_ms",
    "poll_ms",
    "via",
];

/// One step of the plan.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub tool: &'static str,
    pub params: Map<String, Value>,
}

/// The steps of one call, with the options they leave out.
#[derive(Clone, Debug, Default, PartialEq)]
struct Steps {
    steps: Vec<Step>,
    left_out: Vec<String>,
}

/// A call's parameters, taken as its step reads them.
struct Args(Map<String, Value>);

impl Args {
    fn take(&mut self, key: &str) -> Option<Value> {
        self.0.remove(key).filter(|v| !v.is_null())
    }

    fn text(&mut self, key: &str) -> Option<String> {
        self.take(key)?.as_str().map(str::to_owned)
    }

    fn selector(&mut self, key: &str) -> Option<Map<String, Value>> {
        match self.take(key)? {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }

    fn done(self, steps: Vec<Step>) -> Steps {
        // An option that is off changes nothing.
        let left = self.0.into_iter().filter(|(k, v)| !ROUTING.contains(&k.as_str()) && !v.is_null() && *v != json!(false));
        Steps { steps, left_out: left.map(|(k, _)| k).collect() }
    }
}

fn one(tool: &'static str, params: Value) -> Step {
    let Value::Object(params) = params else { unreachable!("a step's parameters are an object") };
    Step { tool, params }
}

/// The step that waits for what the next one acts on.
fn wait(selector: &Map<String, Value>, search_ms: u64) -> Step {
    let mut target = selector.clone();
    target.insert("timeout".into(), json!(search_ms.max(WAIT_MS)));
    one("observe", json!({"waitFor": target}))
}

/// `(x, y)` in pixels as fractions of `screen`, to four places: a tenth of a pixel on a phone.
fn fraction(args: &mut Args, (xk, yk): (&str, &str), screen: Option<(u32, u32)>) -> Result<Value, String> {
    let (Some(x), Some(y)) = (args.take(xk).and_then(|v| v.as_f64()), args.take(yk).and_then(|v| v.as_f64())) else {
        return Err("it names no point".into());
    };
    let (w, h) = screen.filter(|(w, h)| *w > 0 && *h > 0).ok_or("the size of the screen its point is on could not be read")?;
    let part = |v: f64, side: u32| ((v / f64::from(side)).clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    Ok(json!({"x": part(x, w), "y": part(y, h)}))
}

/// `method` with `args`, on a device of `platform` whose screen is `screen` pixels, as plan steps; or
/// why a plan can't hold it.
fn steps(method: &str, args: &Map<String, Value>, platform: Platform, screen: Option<(u32, u32)>) -> Result<Steps, String> {
    let mut a = Args(args.clone());
    if let Some(d) = a.text("display").filter(|d| !matches!(d.as_str(), "main" | "active")) {
        return Err(format!("a plan runs on the main display, not `{d}`"));
    }
    if a.take("panel") == Some(json!(true)) {
        return Err("a plan runs on the app's screen, not on `panel`".into());
    }
    let search_ms = args.get("search_ms").and_then(Value::as_u64).unwrap_or(0);
    let out = match method {
        "tap" => {
            let hold = a.take("hold_ms").and_then(|v| v.as_u64()).filter(|ms| *ms > 0);
            // Only [`crate::touches`] says it: no call taps twice.
            let double = a.take("double") == Some(json!(true));
            if let Some(selector) = a.selector("selector") {
                let mut tap = selector.clone();
                if let Some(ms) = hold {
                    tap.insert("action".into(), json!("longPress"));
                    tap.insert("duration".into(), json!(ms));
                }
                if double {
                    tap.insert("action".into(), json!("doubleTap"));
                }
                if a.take("retry_if_no_change") == Some(json!(true)) {
                    tap.insert("retryIfNoChange".into(), json!(true));
                }
                if let Some(on) = a.take("ensure_checked") {
                    tap.insert("ensureChecked".into(), on);
                }
                vec![wait(&selector, search_ms), Step { tool: "tapOn", params: tap }]
            } else {
                let mut tap = fraction(&mut a, ("x", "y"), screen)?;
                tap["coordinateSpace"] = json!("normalized");
                if double {
                    tap["action"] = json!("doubleTap");
                }
                match hold {
                    Some(ms) if ms >= LONG_PRESS_MS => {
                        tap["action"] = json!("longPress");
                        tap["durationMs"] = json!(ms);
                    }
                    Some(ms) => a.0.extend([("hold_ms".to_owned(), json!(ms))]),
                    None => {}
                }
                vec![one("tapAt", tap)]
            }
        }
        "swipe" | "scroll" if a.0.contains_key("direction") => {
            let mut step = Map::new();
            let mut out = Vec::new();
            step.insert("direction".into(), json!(a.text("direction")));
            if method == "scroll" {
                step.insert("gestureType".into(), json!("scrollTowardsDirection"));
            }
            if let Some(container) = a.selector("container") {
                out.push(wait(&container, search_ms));
                step.insert("container".into(), Value::Object(container));
            }
            if let Some(mut look_for) = a.selector("look_for") {
                for (key, limit) in
                    [("max_swipes", "maxSwipes"), ("max_time_ms", "maxTime"), ("max_unchanged_swipes", "maxUnchangedSwipes")]
                {
                    if let Some(n) = a.take(key) {
                        look_for.insert(limit.into(), n);
                    }
                }
                step.insert("lookFor".into(), Value::Object(look_for));
            }
            out.push(Step { tool: "swipeOn", params: step });
            out
        }
        "swipe" if a.0.get("edge").is_some_and(|e| !e.is_null()) => return Err("a plan has no step for a swipe from an edge".into()),
        "swipe" => {
            let mut step = json!({"from": fraction(&mut a, ("x1", "y1"), screen)?, "to": fraction(&mut a, ("x2", "y2"), screen)?});
            step["coordinateSpace"] = json!("normalized");
            if let Some(ms) = a.take("duration_ms") {
                step["durationMs"] = ms;
            }
            vec![one("swipeAt", step)]
        }
        "scroll" => return Err("a plan scrolls by `direction`, not by pixels".into()),
        "pinch" => {
            let mut step = Map::new();
            for (from, to) in [("direction", "direction"), ("scale", "scale"), ("duration_ms", "duration")] {
                if let Some(v) = a.take(from) {
                    step.insert(to.into(), v);
                }
            }
            vec![Step { tool: "pinchOn", params: step }]
        }
        "type" => {
            let text = a.text("text").filter(|t| !t.is_empty()).ok_or("it typed nothing")?;
            let operation = if a.take("clear") == Some(json!(true)) { "replace" } else { "insert" };
            let mut step = json!({"commands": [{"action": "type", "text": text, "operation": operation}]});
            let selector = a.selector("selector");
            if let Some(selector) = &selector {
                step["selector"] = Value::Object(selector.clone());
            }
            selector.iter().map(|s| wait(s, search_ms)).chain([one("sendKeys", step)]).collect()
        }
        "key" => {
            if let Some(k) =
                ["modifiers", "long_press", "hold_ms"].iter().find(|k| a.0.get(**k).is_some_and(|v| *v != json!(false) && !v.is_null()))
            {
                return Err(format!("a plan's keys take no `{k}`"));
            }
            let code = a.take("android_keycode").and_then(|v| v.as_str().map(str::to_owned).or_else(|| Some(v.as_u64()?.to_string())));
            let usage = match code {
                Some(code) => sim_core::keys::keycode(&code).ok().and_then(sim_core::keys::hid_usage),
                None => a.take("usage").and_then(|v| u32::try_from(v.as_u64()?).ok()),
            };
            let key = usage.and_then(sim_core::keys::plan_key).ok_or("a plan has no name for that key")?;
            vec![one("sendKeys", json!({"commands": [{"action": "key", "key": key}]}))]
        }
        "button" | "global_action" => {
            let name = a.text(if method == "button" { "button" } else { "action" }).unwrap_or_default();
            let button = match name.as_str() {
                "play-pause" if method == "button" => "playPause",
                "volume-up" => "volume_up",
                "volume-down" => "volume_down",
                n @ ("home" | "back" | "recents" | "menu") => n,
                n @ ("lock" | "power" | "siri" | "action" | "up" | "down" | "left" | "right" | "select") if method == "button" => n,
                other => return Err(format!("a plan has no name for `{other}`")),
            };
            let mut step = json!({"button": button});
            if let Some(ms) = a.take("hold_ms") {
                step["durationMs"] = ms;
            }
            vec![one("pressButton", step)]
        }
        "ime_action" => vec![one("imeAction", json!({"action": a.text("action")}))],
        "open_url" => {
            if a.take("secret") == Some(json!(true)) {
                return Err(
                    "its link is marked `secret`, and a plan would hold it: write the step with a `${name}` from the plan's params".into(),
                );
            }
            vec![one("openLink", json!({"url": a.text("url")}))]
        }
        "launch" => {
            // `launch` restarts a running app unless told not to; a plan's `launchApp` does not.
            let cold = a.take("restart") != Some(json!(false));
            vec![one("launchApp", json!({"appId": a.text("bundle_id"), "coldBoot": cold}))]
        }
        "terminate" => vec![one("terminateApp", json!({"appId": a.text("bundle_id")}))],
        "rotate" => {
            let to = match platform {
                Platform::Ios => a.text("orientation"),
                Platform::Android => match a.take("user_rotation").and_then(|v| v.as_u64()) {
                    Some(n) => {
                        let names = ["portrait", "landscape-left", "portrait-upside-down", "landscape-right"];
                        Some(names.get(n as usize).ok_or("it names no rotation")?.to_string())
                    }
                    None => None,
                },
            };
            let mut step = to.map_or_else(|| json!({}), |o| json!({"orientation": o}));
            if let (Platform::Android, Some(lock)) = (platform, a.take("lock")) {
                step["lockOrientation"] = lock;
            }
            vec![one("rotate", step)]
        }
        "wait_for" => {
            let selector = a.selector("selector");
            let asked = a.text("for");
            let timeout = a.take("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(WAIT_MS);
            match (selector, asked.as_deref()) {
                (Some(s), None | Some("appear")) => vec![wait(&s, timeout)],
                (_, asked) => return Err(format!("a plan waits for an element to appear, not for `{}`", asked.unwrap_or("stable"))),
            }
        }
        "plan_run" | "plan_suite" => return Err("it ran a plan of its own: run that one beside this".into()),
        _ => return Err("a plan has no step for it".into()),
    };
    Ok(a.done(out))
}

/// A recording under way.
#[derive(Clone, Debug)]
pub struct Recorder {
    name: Option<String>,
    platform: PlanPlatform,
    steps: Vec<Step>,
    /// The calls the steps came from.
    calls: usize,
    warnings: Vec<String>,
    full: bool,
}

impl Recorder {
    pub fn new(name: Option<String>, platform: PlanPlatform) -> Self {
        Recorder { name, platform, steps: Vec::new(), calls: 0, warnings: Vec::new(), full: false }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn steps(&self) -> usize {
        self.steps.len()
    }

    /// The tool of the last step.
    pub fn last_tool(&self) -> Option<&'static str> {
        self.steps.last().map(|s| s.tool)
    }

    pub fn calls(&self) -> usize {
        self.calls
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Something done on the device that no step holds.
    pub fn left_out(&mut self, what: String) {
        self.warn(what);
    }

    fn warn(&mut self, warning: String) {
        match self.warnings.len() {
            n if n < MAX_WARNINGS => self.warnings.push(warning),
            MAX_WARNINGS => self.warnings.push("more calls were left out or changed: only the first are listed".into()),
            _ => {}
        }
    }

    /// Adds a call that worked, or a warning that says why not.
    pub fn note(&mut self, method: &str, args: &Map<String, Value>, screen: Option<(u32, u32)>) {
        if self.full {
            return;
        }
        if self.steps.len() >= MAX_STEPS {
            self.full = true;
            self.warn(format!("nothing after step {} was recorded: a recording holds {MAX_STEPS} steps", self.steps.len()));
            return;
        }
        let platform = if self.platform == PlanPlatform::Android { Platform::Android } else { Platform::Ios };
        let big = args.iter().find(|(_, v)| v.to_string().len() > MAX_PARAM_BYTES).map(|(k, _)| k);
        let recorded = match big {
            Some(k) => Err(format!("`{k}` is larger than {MAX_PARAM_BYTES} bytes")),
            None => steps(method, args, platform, screen),
        };
        match recorded {
            Ok(s) => {
                self.steps.extend(s.steps);
                self.calls += 1;
                if !s.left_out.is_empty() {
                    let names: Vec<String> = s.left_out.iter().map(|k| format!("`{k}`")).collect();
                    self.warn(format!("step {} ({method}) was recorded without {}", self.steps.len(), names.join(", ")));
                }
            }
            Err(why) => self.warn(format!("{method} was not recorded (after step {}): {why}", self.steps.len())),
        }
    }

    /// The plan, called `name`, else what `begin` called it, else `unnamed`; or why there is none.
    pub fn plan(&self, name: Option<&str>, unnamed: &str) -> Result<(String, String), String> {
        if self.steps.is_empty() {
            let mut e = "no call was recorded that a plan has a step for".to_owned();
            if !self.warnings.is_empty() {
                let _ = write!(e, ": {}", self.warnings.join("; "));
            }
            return Err(e);
        }
        let name = name.or(self.name.as_deref()).unwrap_or(unnamed).to_owned();
        // JSON's strings and flow collections are YAML's.
        let mut yaml = String::from("# Recorded by simee's record_calls; run it with plan_run.\n");
        let _ = writeln!(yaml, "name: {}", json!(name));
        let _ = writeln!(yaml, "description: {}", json!(format!("{} calls recorded as {} steps", self.calls, self.steps.len())));
        let _ = writeln!(yaml, "platform: {}", self.platform.as_str());
        yaml.push_str("steps:\n");
        for s in &self.steps {
            let _ = writeln!(yaml, "  - tool: {}", s.tool);
            for (k, v) in &s.params {
                let _ = writeln!(yaml, "    {k}: {v}");
            }
        }
        Ok((name, yaml))
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;
