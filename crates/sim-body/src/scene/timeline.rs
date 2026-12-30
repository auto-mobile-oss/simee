//! Scripted runs of the 3D scene (#254): a timeline of steps, each a `scene_set` change with a
//! start time and a duration, planned into the calls a runner makes. Pure data and arithmetic: the
//! plan is a function of the script alone, so a script plays, and records, the same way twice. The
//! runner (`sim-api`'s `scene_play`) owns the clock and sleeps until each call's time; the
//! desktop follows the scene and eases each change over the call's `duration_ms`.
//!
//! A script is `{name?, device?, steps: [...]}`. A step takes any of `scene_set`'s changes (`view`,
//! `yaw`, `pitch`, `zoom`, `pan_x`, `pan_y`, `one_to_one`, `flip`, `spin`, `hinge`, `reset`) plus:
//!
//! - `duration_ms`: how long the change takes (default [`DEFAULT_STEP_MS`], at most
//!   [`MAX_STEP_MS`]); the step ends then.
//! - `at_ms`: when it starts, from the script's start. Without it a step starts when the one
//!   before it ends, or, with `with_previous`, when that one starts: a flip while folding is a
//!   `hinge` step and a `flip` step, the second `with_previous`.
//! - `ease`: how the change follows time (`linear`, `in_out_cubic`, `out_cubic`, `in_cubic`; see
//!   [`super::Ease`]), the call's `ease`; without it the desktop picks its own.
//! - `wait_ms`: a step that changes nothing and only takes that long (a pause).
//! - `device`: the device the step's `flip`, `spin` and `hinge` are for (else the script's, else
//!   the call's), so several devices can take turns in one script.
//! - `lens_mm`, `focus`, `focus_mm` and `f_number` (#2156): the camera's lens, part of the step's
//!   `scene_set` call, easing with the camera: a step that moves `focus` (`screen`, `device`) or
//!   `focus_mm` over its duration is a focus pull, and one that moves `lens_mm` at a fixed framing
//!   a dolly zoom.
//! - `studio` (#2157): `{key?, fill?, rim?, key_yaw?, key_pitch?}`, the studio light, part of the
//!   step's `scene_set` call: it eases over the step like the camera.
//! - `environment` and `finish`: the backdrop and the case color, the existing `environment` and
//!   `device_finish` methods called when the step starts (they don't ease; a finish is a color
//!   name or `#rrggbb`, or an object of `device_finish`'s parameters). Both are for a device, like
//!   `flip`.
//!
//! Steps that change the device's own state with real effects (`hinge` folds the guest through
//! `fold`) go through `scene_set`; purely visual ones (camera, `flip`) never touch the guest.

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Ease, HINGE_LIMIT_DEG, MAX_DURATION_MS, View};

/// A step's duration when it gives none.
pub const DEFAULT_STEP_MS: u32 = 1_000;
/// The longest one step takes: what a single `scene_set` may ask the view to take.
pub const MAX_STEP_MS: u32 = MAX_DURATION_MS;
/// Most steps a script has.
pub const MAX_STEPS: usize = 256;
/// The longest a whole script runs, milliseconds (ten minutes).
pub const MAX_TOTAL_MS: u64 = 600_000;

/// A script: what `scene_play` is given as `script`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Script {
    #[serde(default)]
    pub name: Option<String>,
    /// The device steps without their own act on.
    #[serde(default)]
    pub device: Option<String>,
    pub steps: Vec<Step>,
}

/// One step: a change of the scene starting at a time and taking a while.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub at_ms: Option<u32>,
    #[serde(default)]
    pub with_previous: bool,
    pub duration_ms: Option<u32>,
    pub ease: Option<String>,
    pub wait_ms: Option<u32>,
    pub device: Option<String>,
    #[serde(default)]
    pub reset: bool,
    pub view: Option<String>,
    pub yaw: Option<f64>,
    pub pitch: Option<f64>,
    pub zoom: Option<f64>,
    pub pan_x: Option<f64>,
    pub pan_y: Option<f64>,
    pub one_to_one: Option<f64>,
    pub lens_mm: Option<f64>,
    pub focus: Option<String>,
    pub focus_mm: Option<f64>,
    pub f_number: Option<f64>,
    pub flip: Option<bool>,
    pub spin: Option<i64>,
    pub hinge: Option<f64>,
    pub studio: Option<Value>,
    pub environment: Option<Value>,
    pub finish: Option<Value>,
}

/// The changes a step can make: its fields besides the timing (`at_ms`, `duration_ms`, `ease`,
/// `wait_ms`, `with_previous`, `device`). A demo clip's `scene` steps name one (#3605).
pub const KINDS: &[&str] = &[
    "reset",
    "view",
    "yaw",
    "pitch",
    "zoom",
    "pan_x",
    "pan_y",
    "one_to_one",
    "lens_mm",
    "focus",
    "focus_mm",
    "f_number",
    "flip",
    "spin",
    "hinge",
    "studio",
    "environment",
    "finish",
];

/// The method a planned call makes.
pub const SCENE_SET: &str = "scene_set";
pub const ENVIRONMENT: &str = "environment";
pub const DEVICE_FINISH: &str = "device_finish";

/// The parameters of `environment` a step may name (#2157); `sim-api` tests this list against the method table.
pub const ENVIRONMENT_KEYS: &[&str] = &[
    "device",
    "name",
    "time_of_day",
    "weather",
    "intensity",
    "coating",
    "brightness",
    "heading",
    "cloud_cover",
    "tilt",
    "roll",
    "polarized",
    "cadence",
    "hold",
    "paused",
    "motion_time",
    "render_quality",
    "platform",
];
/// The parameters of `device_finish` a step may name.
pub const DEVICE_FINISH_KEYS: &[&str] = &["device", "finish", "body", "bodies", "platform", "form_factor", "set"];

/// One call the runner makes: `scene_set`'s parameters at a time.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    /// The method to call: [`SCENE_SET`], else [`ENVIRONMENT`] or [`DEVICE_FINISH`] (#2157).
    pub method: &'static str,
    /// Milliseconds from the script's start.
    pub at_ms: u64,
    /// The step this came from (0-based), for progress.
    pub step: usize,
    /// The method's parameters (`scene_set`'s carry `duration_ms` and the device).
    pub params: Value,
}

/// A script planned: its calls in time order and how long it runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub name: String,
    pub actions: Vec<Action>,
    /// When the last step ends.
    pub total_ms: u64,
    pub steps: usize,
    /// Each step's `(start_ms, end_ms)`, in script order: a pause has a span and no action.
    pub spans: Vec<(u64, u64)>,
}

impl Plan {
    /// The devices the plan names (the script's default and each step's), in first-use order.
    pub fn devices(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for d in self.actions.iter().filter_map(|a| a.params["device"].as_str()) {
            if !out.iter().any(|x| x == d) {
                out.push(d.to_owned());
            }
        }
        out
    }
}

/// Parses a script from JSON, saying what is wrong with it.
pub fn parse(v: &Value) -> Result<Script, String> {
    // A bare array of steps is a script with no header.
    let v = if v.is_array() { json!({"steps": v}) } else { v.clone() };
    serde_json::from_value(v).map_err(|e| format!("script: {e}"))
}

/// Plans `script`: validates every step and lays them on the timeline. `device` is the call's,
/// for steps and a script that name none.
pub fn plan(script: &Script, device: Option<&str>) -> Result<Plan, String> {
    if script.steps.is_empty() {
        return Err("script: `steps` is empty".into());
    }
    if script.steps.len() > MAX_STEPS {
        return Err(format!("script: {} steps, at most {MAX_STEPS}", script.steps.len()));
    }
    let default_device = script.device.as_deref().or(device);
    let (mut prev_start, mut prev_end) = (0u64, 0u64);
    let mut total = 0u64;
    let mut actions = Vec::new();
    let mut spans = Vec::with_capacity(script.steps.len());
    for (i, s) in script.steps.iter().enumerate() {
        let at = |m: String| format!("step {}: {m}", i + 1);
        let start = match (s.at_ms, s.with_previous) {
            (Some(_), true) => return Err(at("`at_ms` and `with_previous` both set; give one".into())),
            (Some(t), false) => u64::from(t),
            (None, true) => prev_start,
            (None, false) => prev_end,
        };
        let params = changes(s, default_device).map_err(at)?;
        let calls = calls(s, default_device).map_err(at)?;
        let still = params.is_empty() && calls.is_empty();
        let ms = match (s.wait_ms, s.duration_ms, still) {
            (Some(_), Some(_), _) => return Err(at("`wait_ms` and `duration_ms` both set; give one".into())),
            (Some(w), None, true) => u64::from(w),
            (Some(_), None, false) => return Err(at("`wait_ms` is a pause: it takes no change".into())),
            (None, Some(d), _) if d > MAX_STEP_MS => {
                return Err(at(format!("`duration_ms` {d} is over the {MAX_STEP_MS} a step may take")));
            }
            (None, Some(d), _) => u64::from(d),
            (None, None, _) => u64::from(DEFAULT_STEP_MS),
        };
        if let Some(e) = &s.ease {
            if still {
                return Err(at("`ease` is for a change; a pause takes none".into()));
            }
            Ease::parse_or_explain(e).map_err(at)?;
        }
        if !params.is_empty() {
            let mut p = params;
            p.insert("duration_ms".into(), json!(ms));
            if let Some(e) = s.ease.as_deref().and_then(Ease::parse) {
                p.insert("ease".into(), json!(e.name()));
            }
            actions.push(Action { method: SCENE_SET, at_ms: start, step: i, params: Value::Object(p) });
        }
        for (method, params) in calls {
            actions.push(Action { method, at_ms: start, step: i, params });
        }
        prev_start = start;
        prev_end = start + ms;
        spans.push((start, prev_end));
        total = total.max(prev_end);
        if total > MAX_TOTAL_MS {
            return Err(at(format!("the script runs past {} s", MAX_TOTAL_MS / 1000)));
        }
    }
    // Stable: steps starting together keep their script order.
    actions.sort_by_key(|a| a.at_ms);
    Ok(Plan { name: script.name.clone().unwrap_or_else(|| "script".into()), actions, total_ms: total, steps: script.steps.len(), spans })
}

/// The calls a step makes besides `scene_set`: its `environment` and its `finish`, for its device.
fn calls(s: &Step, default_device: Option<&str>) -> Result<Vec<(&'static str, Value)>, String> {
    let mut out = Vec::new();
    if s.environment.is_none() && s.finish.is_none() {
        return Ok(out);
    }
    let device = s
        .device
        .as_deref()
        .or(default_device)
        .ok_or("`environment` and `finish` are for a device: name `device` on the step, the script or the call")?;
    let object = |k: &str, v: &Value| -> Result<Map<String, Value>, String> {
        let mut m = match v {
            Value::Object(m) => m.clone(),
            // A finish by name: `"finish": "#336699"`.
            Value::String(t) if k == "finish" => Map::from_iter([("finish".to_owned(), json!(t))]),
            _ => {
                return Err(format!(
                    "`{k}` is an object of the `{}` method's parameters",
                    if k == "finish" { DEVICE_FINISH } else { ENVIRONMENT }
                ));
            }
        };
        if k == "finish" && !m.contains_key("finish") {
            return Err("`finish` names a finish: a color name or `#rrggbb`, or `{\"finish\": ...}`".into());
        }
        if m.is_empty() {
            return Err(format!("`{k}` is empty"));
        }
        let (method, keys) = if k == "finish" { (DEVICE_FINISH, DEVICE_FINISH_KEYS) } else { (ENVIRONMENT, ENVIRONMENT_KEYS) };
        if let Some(bad) = m.keys().find(|n| !keys.contains(&n.as_str())) {
            return Err(format!("`{k}` has no `{bad}`: `{method}` takes {}", keys.join(", ")));
        }
        m.entry("device").or_insert_with(|| json!(device));
        Ok(m)
    };
    if let Some(v) = &s.environment {
        out.push((ENVIRONMENT, Value::Object(object("environment", v)?)));
    }
    if let Some(v) = &s.finish {
        out.push((DEVICE_FINISH, Value::Object(object("finish", v)?)));
    }
    Ok(out)
}

/// A step's `scene_set` parameters (no duration yet); empty for a pause.
fn changes(s: &Step, default_device: Option<&str>) -> Result<Map<String, Value>, String> {
    let mut m = Map::new();
    if s.reset {
        m.insert("reset".into(), json!(true));
    }
    if let Some(v) = &s.view {
        if View::parse(v).is_none() {
            let names: Vec<&str> = View::ALL.iter().map(|v| v.name()).collect();
            return Err(format!("unknown view `{v}`; the views are {}", names.join(", ")));
        }
        m.insert("view".into(), json!(v));
    }
    let nums = [
        ("yaw", s.yaw),
        ("pitch", s.pitch),
        ("zoom", s.zoom),
        ("pan_x", s.pan_x),
        ("pan_y", s.pan_y),
        ("one_to_one", s.one_to_one),
        ("hinge", s.hinge),
        ("lens_mm", s.lens_mm),
        ("focus_mm", s.focus_mm),
        ("f_number", s.f_number),
    ];
    for (k, v) in nums {
        let Some(v) = v else { continue };
        if !v.is_finite() {
            return Err(format!("`{k}` must be a finite number"));
        }
        m.insert(k.into(), json!(v));
    }
    if let Some(h) = s.hinge
        && !(0.0..=f64::from(HINGE_LIMIT_DEG)).contains(&h)
    {
        return Err(format!("`hinge` {h} is outside 0 to {HINGE_LIMIT_DEG} degrees"));
    }
    super::parse_focus(s.focus.as_deref(), s.focus_mm)?;
    if let Some(f) = &s.focus {
        m.insert("focus".into(), json!(f));
    }
    if let Some(f) = s.flip {
        m.insert("flip".into(), json!(f));
    }
    if let Some(n) = s.spin {
        m.insert("spin".into(), json!(n));
    }
    if let Some(v) = &s.studio {
        let e = super::StudioEdit::parse(v)?;
        if e.is_empty() {
            return Err("`studio` changes nothing: give `key`, `fill`, `rim`, `key_yaw` or `key_pitch`".into());
        }
        m.insert("studio".into(), v.clone());
    }
    let for_device = s.flip.is_some() || s.spin.is_some() || s.hinge.is_some();
    if for_device {
        let d = s
            .device
            .as_deref()
            .or(default_device)
            .ok_or("`flip`, `spin` and `hinge` are for a device: name `device` on the step, the script or the call")?;
        m.insert("device".into(), json!(d));
    }
    Ok(m)
}

/// The names of the built-in demos.
pub const DEMOS: [&str; 4] = ["phone_tour", "foldable_tour", "dual_screen", "row"];

/// A built-in demo by name (`-` and `_` alike). `devices` is the row's devices, in turn (the
/// others use the first, or the call's).
pub fn demo(name: &str, devices: &[String]) -> Option<Script> {
    let key = name.trim().to_ascii_lowercase().replace('-', "_");
    let step = |s: Step| s;
    let mut steps: Vec<Step> = Vec::new();
    let view = |v: &str, ms: u32| step(Step { view: Some(v.into()), duration_ms: Some(ms), ..Step::default() });
    let hinge = |a: f64, ms: u32| step(Step { hinge: Some(a), duration_ms: Some(ms), ..Step::default() });
    let flip = |f: bool, ms: u32| step(Step { flip: Some(f), duration_ms: Some(ms), ..Step::default() });
    let spin = |n: i64, ms: u32| step(Step { spin: Some(n), duration_ms: Some(ms), ..Step::default() });
    let pause = |ms: u32| step(Step { wait_ms: Some(ms), ..Step::default() });
    let with = |mut s: Step| {
        s.with_previous = true;
        s
    };
    match key.as_str() {
        "phone_tour" => steps.extend([
            step(Step { reset: true, duration_ms: Some(400), ..Step::default() }),
            view("front", 1200),
            view("three_quarter", 1200),
            spin(1, 1500),
            pause(300),
            spin(0, 1500),
            flip(true, 1800),
            pause(500),
            flip(false, 1800),
            view("face", 1200),
            view("three_quarter", 1200),
        ]),
        "foldable_tour" => steps.extend([
            step(Step { reset: true, duration_ms: Some(400), ..Step::default() }),
            view("front", 1200),
            hinge(0.0, 1500),
            pause(400),
            hinge(90.0, 2000),
            pause(400),
            // Flip while folding: the hinge opens flat as the body turns over.
            hinge(180.0, 2500),
            with(flip(true, 2500)),
            pause(400),
            hinge(90.0, 2000),
            with(flip(false, 2000)),
            hinge(0.0, 2000),
            view("three_quarter", 1200),
        ]),
        "dual_screen" => steps.extend([
            step(Step { reset: true, duration_ms: Some(400), ..Step::default() }),
            view("front", 1200),
            hinge(0.0, 1500),
            hinge(100.0, 2000),
            hinge(177.0, 2000),
            // Dual-screen: through the tent and all the way back, flipping as it goes.
            hinge(270.0, 2500),
            with(view("three_quarter", 2500)),
            hinge(360.0, 2500),
            with(flip(true, 2500)),
            hinge(177.0, 2500),
            with(flip(false, 2500)),
            hinge(0.0, 2000),
        ]),
        "row" => {
            // Each device in turn takes a quarter turn, a flip and back; the camera pulls out first.
            let ds: Vec<String> = devices.to_vec();
            steps.push(step(Step { reset: true, view: Some("front".into()), zoom: Some(-0.5), duration_ms: Some(800), ..Step::default() }));
            for d in &ds {
                let on = |mut s: Step| {
                    s.device = Some(d.clone());
                    s
                };
                steps.extend([on(spin(1, 1200)), on(flip(true, 1500)), on(flip(false, 1500)), on(spin(0, 1200))]);
            }
            steps.push(view("three_quarter", 1000));
        }
        _ => return None,
    }
    Some(Script { name: Some(key), device: None, steps })
}

#[cfg(test)]
mod tests;
